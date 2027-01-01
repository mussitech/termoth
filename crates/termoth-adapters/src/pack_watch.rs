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
    FileKey, read_bounded_utf8_file_under, readable_file_key, redact_single_line_unbounded,
    stat_file_under, truncate_utf8, validate_real_directory,
};
use crate::packs::{LoadedPack, PackWatchFile, WatchFileKind, load_packs_from_dir};
use crate::work_state::{
    MAX_MARKDOWN_BYTES, MAX_WORK_STATE_ITEMS_PER_SECTION, parse_decisions_markdown,
    parse_work_state_markdown,
};

/// File lookups per scan (one per watch entry and root, whatever the outcome), split evenly
/// between the loaded packs. A pack spends its part on one watch entry at a time across all
/// roots.
pub const MAX_PACK_SCAN_LOOKUPS: usize = 4096;
/// Bytes of watched files read per scan, split evenly between the loaded packs, at most
/// [`MAX_MARKDOWN_BYTES`] each. Inside a pack, the root that has asked for the fewest bytes is
/// read first.
pub const MAX_PACK_SCAN_BYTES: usize = 2 * 1024 * 1024;
/// Asks kept per scan across all packs, one per pack in turn. Notices do not count.
pub const MAX_PACK_ASKS: usize = 64;
/// Asks kept per pack, one per root in turn.
pub const MAX_PACK_ASKS_PER_PACK: usize = 16;

const MAX_ASK_TITLE_BYTES: usize = 512;
const MAX_ASK_DETAIL_BYTES: usize = 2 * 1024;
const MAX_SUMMARY_TEXT_BYTES: usize = 512;

/// Outcome of one pass over the packs directory and the watch files it names.
#[derive(Debug, Clone, Default)]
pub struct PackScan {
    /// Loaded and invalid pack files, in filename order.
    pub packs: Vec<PackSummary>,
    /// Notices first, then the asks of each pack.
    pub asks: Vec<PackAsk>,
}

#[derive(Debug, Clone)]
pub struct PackAsk {
    /// Root the watched file was found under, `None` for a notice about the packs themselves.
    pub root: Option<PathBuf>,
    pub summary: PendingAskSummary,
}

struct Scanner<'a> {
    roots: Vec<&'a PathBuf>,
    /// Decision files the caller reads itself, skipped here to avoid listing them twice.
    builtin: HashSet<FileKey>,
    observed_at_ms: u64,
    redactor: &'a Redactor,
}

/// What one pack may still use of the scan, and what it could not read.
#[derive(Default)]
struct Share {
    lookups_left: usize,
    bytes_left: usize,
    seen: HashSet<String>,
    /// A file held more entries than its parser returns, so counts are lower bounds.
    capped: bool,
    /// Watch entries, per root, that were refused or never reached.
    unread: usize,
    problem: Option<String>,
}

impl Share {
    fn skip(&mut self, watch_index: usize, reason: &str) {
        self.unread = self.unread.saturating_add(1);
        self.problem
            .get_or_insert_with(|| format!("watch_files[{watch_index}]: {reason}"));
    }
}

/// A watch file that exists and waits for its turn to be read.
struct Candidate {
    /// Bytes its root has asked for up to and including this file.
    queued: usize,
    root_index: usize,
    watch_index: usize,
    kind: WatchFileKind,
    relative: PathBuf,
    len: usize,
}

/// Merges `groups` one item per group in turn, so that cutting the end of the result is fair to
/// all of them. Each item keeps the index of its group.
fn take_turns<T>(groups: Vec<Vec<T>>) -> Vec<(usize, T)> {
    let mut items: Vec<(usize, usize, T)> = groups
        .into_iter()
        .enumerate()
        .flat_map(|(group, items)| {
            items
                .into_iter()
                .enumerate()
                .map(move |(turn, item)| (turn, group, item))
        })
        .collect();
    items.sort_by_key(|&(turn, group, _)| (turn, group));
    items
        .into_iter()
        .map(|(_, group, item)| (group, item))
        .collect()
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

/// Loads the packs in `packs_dir` and reads their watch files under each of `roots`.
///
/// A broken pack is listed as invalid and never hides the others. A missing watch file is simply
/// not pending; anything else that is not read, loaded or kept is said in a notice.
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
    let notice = |key: &str, title: String, detail: &str| PackAsk {
        root: None,
        summary: notice_ask(key, title, detail, observed_at_ms),
    };

    let mut scan = PackScan::default();
    let directory = match load_packs_from_dir(packs_dir) {
        Ok(directory) => directory,
        Err(err) => {
            let summary = invalid("", &err.to_string());
            scan.asks.push(notice(
                "directory",
                "Workflow packs: the packs directory was not loaded".to_owned(),
                &summary.detail,
            ));
            scan.packs.push(summary);
            return scan;
        }
    };

    // A root that is itself a link is skipped, as for the built-in decision files.
    let roots: Vec<&PathBuf> = roots
        .iter()
        .filter(|root| validate_real_directory(root).is_ok())
        .collect();
    let builtin = roots
        .iter()
        .flat_map(|root| builtin_decision_files.iter().map(|name| root.join(name)))
        .filter_map(|path| readable_file_key(&path, MAX_MARKDOWN_BYTES).ok())
        .collect();
    let scanner = Scanner {
        roots,
        builtin,
        observed_at_ms,
        redactor,
    };

    let pack_count = directory.packs.len().max(1);
    let mut unread_notices = Vec::new();
    let mut entries: Vec<(String, PackSummary)> = Vec::new();
    // Per loaded pack: its asks in turn order, how many it found and whether that is a minimum.
    let mut queues: Vec<Vec<(usize, PendingAskSummary)>> = Vec::new();
    let mut totals: Vec<(usize, bool)> = Vec::new();
    for LoadedPack { file_name, pack } in directory.packs {
        let id = clean(&pack.pack.id);
        let mut share = Share {
            lookups_left: MAX_PACK_SCAN_LOOKUPS / pack_count,
            bytes_left: (MAX_PACK_SCAN_BYTES / pack_count).min(MAX_MARKDOWN_BYTES),
            ..Share::default()
        };
        let mut asks = take_turns(scanner.read_pack(&id, &pack.watch_files, &mut share));
        totals.push((asks.len(), share.capped || share.unread > 0));
        asks.truncate(MAX_PACK_ASKS_PER_PACK);
        queues.push(asks);

        let detail = share
            .problem
            .map(|reason| clean(&reason))
            .unwrap_or_default();
        if share.unread > 0 {
            unread_notices.push(notice(
                &format!("unread:{id}"),
                format!(
                    "Workflow packs: {id} has {} watched files not read",
                    share.unread
                ),
                &detail,
            ));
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
                detail,
                day_limit: caps.day_limit,
                night_limit: caps.night_limit,
            },
        ));
    }

    let mut kept = take_turns(queues);
    kept.truncate(MAX_PACK_ASKS);
    // Back to pack and root order. The sort is stable, so lines keep their file order.
    kept.sort_by_key(|&(pack, (root, _))| (pack, root));

    let mut hidden = 0usize;
    let mut partial = false;
    for (index, ((_, summary), &(total, at_least))) in entries.iter_mut().zip(&totals).enumerate() {
        let shown = kept.iter().filter(|(pack, _)| *pack == index).count();
        let dropped = total.saturating_sub(shown);
        hidden = hidden.saturating_add(dropped);
        partial |= at_least;
        if dropped > 0 {
            let at_least = if at_least { "at least " } else { "" };
            let separator = if summary.detail.is_empty() { "" } else { "; " };
            summary.detail = clean(&format!(
                "{}{separator}asks not shown: {at_least}{dropped}",
                summary.detail
            ));
        }
    }
    if hidden > 0 {
        let at_least = if partial { "at least " } else { "" };
        // First, so that it is the last pack line a full list would cut.
        scan.asks.push(notice(
            "overflow",
            format!("Workflow packs: {at_least}{hidden} more not shown"),
            "Open the watched files to see the rest.",
        ));
    }
    if !directory.errors.is_empty() {
        scan.asks.push(notice(
            "invalid",
            format!(
                "Workflow packs: {} pack files not loaded",
                directory.errors.len()
            ),
            "Check the files in the packs directory with `termoth pack list`.",
        ));
    }
    scan.asks.append(&mut unread_notices);
    scan.asks
        .extend(kept.into_iter().map(|(_, (root, summary))| PackAsk {
            root: scanner.roots.get(root).map(|&root| root.clone()),
            summary,
        }));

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
    /// Reads the watch files of one pack and returns its asks, one list per root.
    fn read_pack(
        &self,
        pack_id: &str,
        watch_files: &[PackWatchFile],
        share: &mut Share,
    ) -> Vec<Vec<PendingAskSummary>> {
        let mut candidates = Vec::new();
        let mut opened = HashSet::new();
        let mut queued = vec![0usize; self.roots.len()];
        for (watch_index, watch) in watch_files.iter().enumerate() {
            let relative: PathBuf = Path::new(&watch.path)
                .components()
                .filter(|part| !matches!(part, Component::CurDir))
                .collect();
            for (root_index, (root, queued)) in self.roots.iter().zip(&mut queued).enumerate() {
                if share.lookups_left == 0 {
                    share.skip(watch_index, "this pack used its file lookups");
                    continue;
                }
                share.lookups_left -= 1;
                match stat_file_under(root, &relative) {
                    Ok((key, len)) => {
                        if self.builtin.contains(&key) || !opened.insert(key) {
                            continue;
                        }
                        let len = usize::try_from(len).unwrap_or(usize::MAX);
                        if len > share.bytes_left {
                            share.skip(watch_index, "larger than this pack may read");
                            continue;
                        }
                        *queued = queued.saturating_add(len);
                        candidates.push(Candidate {
                            queued: *queued,
                            root_index,
                            watch_index,
                            kind: watch.kind,
                            relative: relative.clone(),
                            len,
                        });
                    }
                    Err(AdapterError::Io(ref err)) if err.kind() == ErrorKind::NotFound => {}
                    Err(err) => share.skip(watch_index, &err.to_string()),
                }
            }
        }

        candidates.sort_by_key(|file| (file.queued, file.root_index));
        let mut asks = vec![Vec::new(); self.roots.len()];
        for file in candidates {
            let (Some(root), Some(asks)) = (
                self.roots.get(file.root_index),
                asks.get_mut(file.root_index),
            ) else {
                continue;
            };
            if file.len > share.bytes_left {
                share.skip(file.watch_index, "this pack used its share of the scan");
                continue;
            }
            let mut spent = 0;
            // Bounded by the size it was admitted with, so a growing file takes no one's turn.
            let read = read_bounded_utf8_file_under(root, &file.relative, file.len, &mut spent);
            share.bytes_left = share.bytes_left.saturating_sub(spent);
            match read {
                Ok(content) => {
                    let path = root.join(&file.relative);
                    self.parse(pack_id, file.kind, &path, &content, share, asks);
                }
                Err(AdapterError::Io(ref err)) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => share.skip(file.watch_index, &err.to_string()),
            }
        }
        asks
    }

    fn parse(
        &self,
        pack_id: &str,
        kind: WatchFileKind,
        path: &Path,
        content: &str,
        share: &mut Share,
        asks: &mut Vec<PendingAskSummary>,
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
            asks.push(pack_ask(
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
