//! Turns the watch files of the user's workflow packs into pending asks.
//!
//! A pack is data: its commands are never run, its caps are only reported, and an ask built from
//! it is always an informational [`PendingAskPriority::P3Decision`] that names the pack and
//! carries no approval id, digest or pane.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use termoth_protocol::{
    ApprovalRiskLevel, MAX_PENDING_ASKS, MAX_PROTOCOL_TAG_BYTES, PackStatus, PackSummary,
    PendingAskPriority, PendingAskSource, PendingAskSummary,
};
use termoth_redact::Redactor;

use crate::AdapterError;
use crate::fs_guard::{
    read_bounded_utf8_file_under, redact_single_line_unbounded, truncate_utf8,
    validate_real_directory,
};
use crate::packs::{LoadedPack, PackWatchFile, WatchFileKind, load_packs_from_dir};
use crate::work_state::{
    MAX_MARKDOWN_BYTES, MAX_WORK_STATE_ITEMS_PER_SECTION, parse_decisions_markdown,
    parse_work_state_markdown,
};

/// File lookups per scan (one per watch entry and root, whatever the outcome), split evenly
/// between the loaded packs.
pub const MAX_PACK_SCAN_LOOKUPS: usize = 4096;
/// Bytes of watched files read per scan, split evenly between the loaded packs.
pub const MAX_PACK_SCAN_BYTES: usize = 2 * 1024 * 1024;
/// Asks kept per scan across all packs.
pub const MAX_PACK_ASKS: usize = 64;
/// Asks kept per pack, so one pack cannot crowd out the others.
pub const MAX_PACK_ASKS_PER_PACK: usize = 16;

const MAX_ASK_TITLE_BYTES: usize = 512;
const MAX_ASK_DETAIL_BYTES: usize = 2 * 1024;
const MAX_SUMMARY_TEXT_BYTES: usize = 512;

/// Outcome of one pass over the packs directory and the watch files it names.
#[derive(Debug, Clone, Default)]
pub struct PackScan {
    /// Loaded and invalid pack files, in filename order.
    pub packs: Vec<PackSummary>,
    pub asks: Vec<PendingAskSummary>,
}

struct Scanner<'a> {
    roots: Vec<&'a PathBuf>,
    /// Decision files the caller already reads, skipped here to avoid listing them twice.
    builtin_decision_files: &'a [&'a str],
    observed_at_ms: u64,
    redactor: &'a Redactor,
}

/// What one pack may still use of the scan, and what came out of it.
#[derive(Default)]
struct Share {
    lookups_left: usize,
    bytes_left: usize,
    seen: HashSet<String>,
    asks: Vec<PendingAskSummary>,
    /// A file held more entries than its parser returns, so counts are lower bounds.
    capped: bool,
    problem: Option<String>,
}

/// Bounds `text`, ending it in an ellipsis when something was cut.
fn cut(text: &str, max_bytes: usize) -> String {
    const MARK: &str = "…";
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let kept = truncate_utf8(text, max_bytes.saturating_sub(MARK.len()));
    format!("{kept}{MARK}")
}

fn same_ignoring_case(a: &Path, b: &Path) -> bool {
    let fold = |part: Component<'_>| part.as_os_str().to_ascii_lowercase();
    a.components().map(fold).eq(b.components().map(fold))
}

/// Loads the packs in `packs_dir` and reads their watch files under each of `roots`.
///
/// A broken pack is listed as invalid and never hides the others. A refused watch file is noted
/// on its pack; a missing one is simply not pending.
pub fn scan_packs(
    packs_dir: &Path,
    roots: &[PathBuf],
    builtin_decision_files: &[&str],
    observed_at_ms: u64,
    redactor: &Redactor,
) -> PackScan {
    let clean = |raw: &str| {
        cut(
            &redact_single_line_unbounded(raw, redactor),
            MAX_SUMMARY_TEXT_BYTES,
        )
    };
    let invalid = |file_name: &str, reason: &str| PackSummary {
        file_name: clean(file_name),
        status: PackStatus::Invalid,
        id: String::new(),
        name: String::new(),
        version: String::new(),
        detail: clean(reason),
        day_limit: None,
        night_limit: None,
    };

    let mut scan = PackScan::default();
    let directory = match load_packs_from_dir(packs_dir) {
        Ok(directory) => directory,
        Err(err) => {
            scan.packs.push(invalid("", &err.to_string()));
            return scan;
        }
    };

    let scanner = Scanner {
        // A root that is itself a link is skipped, as for the built-in decision files.
        roots: roots
            .iter()
            .filter(|root| validate_real_directory(root).is_ok())
            .collect(),
        builtin_decision_files,
        observed_at_ms,
        redactor,
    };
    let pack_count = directory.packs.len().max(1);
    let mut hidden = 0usize;
    let mut capped = false;
    let mut entries: Vec<(String, PackSummary)> = Vec::new();
    for LoadedPack { file_name, pack } in directory.packs {
        let id = clean(&pack.pack.id);
        let mut share = Share {
            lookups_left: MAX_PACK_SCAN_LOOKUPS / pack_count,
            bytes_left: (MAX_PACK_SCAN_BYTES / pack_count).min(MAX_MARKDOWN_BYTES),
            ..Share::default()
        };
        for (index, watch) in pack.watch_files.iter().enumerate() {
            if let Err(reason) = scanner.read_watch(&id, watch, &mut share) {
                share
                    .problem
                    .get_or_insert_with(|| format!("watch_files[{index}]: {reason}"));
            }
        }

        let room = MAX_PACK_ASKS.saturating_sub(scan.asks.len());
        let kept = share.asks.len().min(room).min(MAX_PACK_ASKS_PER_PACK);
        let dropped = share.asks.len().saturating_sub(kept);
        hidden = hidden.saturating_add(dropped);
        capped |= share.capped;
        scan.asks.extend(share.asks.into_iter().take(kept));

        let mut notes: Vec<String> = share.problem.into_iter().collect();
        if dropped > 0 {
            let at_least = if share.capped { "at least " } else { "" };
            notes.push(format!("asks not shown: {at_least}{dropped}"));
        }
        let caps = pack.agent_caps.unwrap_or_default();
        entries.push((
            file_name.clone(),
            PackSummary {
                file_name: clean(&file_name),
                status: PackStatus::Loaded,
                id,
                name: clean(&pack.pack.name),
                version: clean(&pack.pack.version),
                detail: clean(&notes.join("; ")),
                day_limit: caps.day_limit,
                night_limit: caps.night_limit,
            },
        ));
    }
    if hidden > 0 {
        let at_least = if capped { "at least " } else { "" };
        // First, so that it is the last pack line a full list would cut.
        scan.asks.insert(
            0,
            notice_ask(
                "overflow",
                format!("Workflow packs: {at_least}{hidden} more not shown"),
                "Open the watched files to see the rest.",
                observed_at_ms,
            ),
        );
    }
    for error in directory.errors {
        let summary = invalid(&error.file_name, &error.reason);
        entries.push((error.file_name, summary));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    scan.packs = entries.into_iter().map(|(_, summary)| summary).collect();
    scan
}

/// An informational line about the packs themselves, never tied to anything answerable.
#[must_use]
pub fn notice_ask(
    key: &str,
    title: String,
    detail: &str,
    observed_at_ms: u64,
) -> PendingAskSummary {
    pack_ask(
        format!("pack:notice:{key}"),
        title,
        detail.to_owned(),
        observed_at_ms,
    )
}

fn pack_ask(
    ask_id: String,
    title: String,
    detail: String,
    observed_at_ms: u64,
) -> PendingAskSummary {
    PendingAskSummary {
        ask_id,
        priority: PendingAskPriority::P3Decision,
        source: PendingAskSource::DecisionFile,
        pane_id: None,
        approval_id: None,
        payload_sha256: None,
        title,
        detail,
        risk_level: ApprovalRiskLevel::Normal,
        created_at_ms: observed_at_ms,
    }
}

impl Scanner<'_> {
    fn read_watch(
        &self,
        pack_id: &str,
        watch: &PackWatchFile,
        share: &mut Share,
    ) -> Result<(), String> {
        let relative: PathBuf = Path::new(&watch.path)
            .components()
            .filter(|part| !matches!(part, Component::CurDir))
            .collect();

        let mut refused = None;
        for &root in &self.roots {
            let path = root.join(&relative);
            // Case-insensitive disks open one file under several spellings.
            let builtin = self.roots.iter().any(|other| {
                self.builtin_decision_files
                    .iter()
                    .any(|name| same_ignoring_case(&path, &other.join(name)))
            });
            if builtin {
                continue;
            }
            if share.lookups_left == 0 || share.bytes_left == 0 {
                return Err("not all read: this pack used its share of the scan".to_owned());
            }
            share.lookups_left -= 1;
            let mut spent = 0;
            let read = read_bounded_utf8_file_under(root, &relative, share.bytes_left, &mut spent);
            share.bytes_left = share.bytes_left.saturating_sub(spent);
            match read {
                Ok(content) => self.parse(pack_id, watch.kind, &path, &content, share),
                Err(AdapterError::Io(ref err)) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => refused = Some(err.to_string()),
            }
        }
        refused.map_or(Ok(()), Err)
    }

    fn parse(
        &self,
        pack_id: &str,
        kind: WatchFileKind,
        path: &Path,
        content: &str,
        share: &mut Share,
    ) {
        let (found, parser_cap): (Vec<(String, String)>, usize) = match kind {
            WatchFileKind::Decisions => (
                parse_decisions_markdown(content, "pack", self.observed_at_ms, self.redactor)
                    .into_iter()
                    .map(|ask| (ask.title, ask.detail))
                    .collect(),
                MAX_PENDING_ASKS,
            ),
            WatchFileKind::WorkState => (
                parse_work_state_markdown(content, self.redactor)
                    .decisions_pending
                    .into_iter()
                    .map(|item| (item.clone(), item))
                    .collect(),
                MAX_WORK_STATE_ITEMS_PER_SECTION,
            ),
        };
        share.capped |= found.len() >= parser_cap;
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let file_name = cut(
            &redact_single_line_unbounded(&file_name, self.redactor),
            MAX_PROTOCOL_TAG_BYTES,
        );

        for (title, detail) in found {
            // From the content, not the line: ticking one item leaves the other ids alone.
            let ask_id = format!(
                "pack:{:016x}:{:016x}",
                hash_of(&(pack_id, path)),
                hash_of(&(&title, &detail))
            );
            if !share.seen.insert(ask_id.clone()) {
                continue;
            }
            let title = format!("[pack {pack_id}] {title}");
            let detail = format!("From workflow pack {pack_id}, {file_name}: {detail}");
            share.asks.push(pack_ask(
                ask_id,
                cut(&title, MAX_ASK_TITLE_BYTES),
                cut(&detail, MAX_ASK_DETAIL_BYTES),
                self.observed_at_ms,
            ));
        }
    }
}

fn hash_of(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}
