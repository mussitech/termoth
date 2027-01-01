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
    ApprovalRiskLevel, MAX_PROTOCOL_TAG_BYTES, PackStatus, PackSummary, PendingAskPriority,
    PendingAskSource, PendingAskSummary,
};
use termoth_redact::Redactor;

use crate::AdapterError;
use crate::fs_guard::{
    read_bounded_utf8_file_under, redact_single_line, truncate_utf8, validate_real_directory,
};
use crate::packs::{LoadedPack, PackWatchFile, WatchFileKind, load_packs_from_dir};
use crate::work_state::{MAX_MARKDOWN_BYTES, parse_decisions_markdown, parse_work_state_markdown};

/// Distinct watch paths read across all packs; each is looked up under every root.
pub const MAX_PACK_WATCHED_PATHS: usize = 32;
/// Bytes of watched files parsed per scan. The file that crosses it is the last one read.
pub const MAX_PACK_SCAN_BYTES: usize = 512 * 1024;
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

struct Budget<'a> {
    watched: HashSet<PathBuf>,
    read_files: HashSet<PathBuf>,
    bytes_left: usize,
    roots: Vec<&'a PathBuf>,
    /// Decision files the caller already reads, skipped here to avoid listing them twice.
    builtin_decision_files: &'a [&'a str],
    observed_at_ms: u64,
    redactor: &'a Redactor,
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
    let clean = |raw: &str| redact_single_line(raw, redactor, MAX_SUMMARY_TEXT_BYTES);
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

    let mut budget = Budget {
        watched: HashSet::new(),
        read_files: HashSet::new(),
        bytes_left: MAX_PACK_SCAN_BYTES,
        // A root that is itself a link is skipped, as for the built-in decision files.
        roots: roots
            .iter()
            .filter(|root| validate_real_directory(root).is_ok())
            .collect(),
        builtin_decision_files,
        observed_at_ms,
        redactor,
    };
    let mut entries: Vec<(String, PackSummary)> = Vec::new();
    for LoadedPack { file_name, pack } in directory.packs {
        let id = clean(&pack.pack.id);
        let room = MAX_PACK_ASKS.saturating_sub(scan.asks.len());
        let limit = room.min(MAX_PACK_ASKS_PER_PACK);
        let mut asks = Vec::new();
        let mut problem = None;
        for (index, watch) in pack.watch_files.iter().enumerate() {
            if let Err(reason) = budget.read_watch(&id, watch, limit, &mut asks) {
                problem.get_or_insert_with(|| format!("watch_files[{index}]: {reason}"));
            }
        }
        scan.asks.append(&mut asks);
        let caps = pack.agent_caps.unwrap_or_default();
        entries.push((
            file_name.clone(),
            PackSummary {
                file_name: clean(&file_name),
                status: PackStatus::Loaded,
                id,
                name: clean(&pack.pack.name),
                version: clean(&pack.pack.version),
                detail: problem.map_or_else(String::new, |text| clean(&text)),
                day_limit: caps.day_limit,
                night_limit: caps.night_limit,
            },
        ));
    }
    for error in directory.errors {
        let summary = invalid(&error.file_name, &error.reason);
        entries.push((error.file_name, summary));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    scan.packs = entries.into_iter().map(|(_, summary)| summary).collect();
    scan
}

impl Budget<'_> {
    fn read_watch(
        &mut self,
        pack_id: &str,
        watch: &PackWatchFile,
        limit: usize,
        asks: &mut Vec<PendingAskSummary>,
    ) -> Result<(), String> {
        let relative: PathBuf = Path::new(&watch.path)
            .components()
            .filter(|part| !matches!(part, Component::CurDir))
            .collect();
        if watch.kind == WatchFileKind::Decisions
            && self
                .builtin_decision_files
                .iter()
                .any(|name| relative == Path::new(name))
        {
            return Ok(());
        }
        if !self.watched.contains(&relative) {
            if self.watched.len() >= MAX_PACK_WATCHED_PATHS {
                return Err("not read: too many watch files across packs".to_owned());
            }
            self.watched.insert(relative.clone());
        }

        let mut refused = None;
        for &root in &self.roots {
            if asks.len() >= limit {
                break;
            }
            let path = root.join(&relative);
            if self.read_files.contains(&path) {
                continue;
            }
            if self.bytes_left == 0 {
                return Err("not read: too much watched text".to_owned());
            }
            match read_bounded_utf8_file_under(root, &relative, MAX_MARKDOWN_BYTES) {
                Ok(content) => {
                    self.bytes_left = self.bytes_left.saturating_sub(content.len());
                    let room = limit.saturating_sub(asks.len());
                    asks.extend(
                        self.parse(pack_id, watch.kind, &path, &content)
                            .into_iter()
                            .take(room),
                    );
                    self.read_files.insert(path);
                }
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
    ) -> Vec<PendingAskSummary> {
        let found: Vec<(String, String, String)> = match kind {
            WatchFileKind::Decisions => {
                parse_decisions_markdown(content, "pack", self.observed_at_ms, self.redactor)
                    .into_iter()
                    .map(|ask| (ask.ask_id, ask.title, ask.detail))
                    .collect()
            }
            WatchFileKind::WorkState => parse_work_state_markdown(content, self.redactor)
                .decisions_pending
                .into_iter()
                .enumerate()
                .map(|(index, item)| (index.to_string(), item.clone(), item))
                .collect(),
        };
        let mut hasher = DefaultHasher::new();
        path.hash(&mut hasher);
        let file_key = hasher.finish();
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let file_name = redact_single_line(&file_name, self.redactor, MAX_PROTOCOL_TAG_BYTES);

        found
            .into_iter()
            .map(|(entry_key, title, detail)| {
                let ask_id = format!("pack:{pack_id}:{file_key:016x}:{entry_key}");
                let title = format!("[pack {pack_id}] {title}");
                let detail = format!("From workflow pack {pack_id}, {file_name}: {detail}");
                PendingAskSummary {
                    ask_id: truncate_utf8(&ask_id, MAX_PROTOCOL_TAG_BYTES).to_owned(),
                    priority: PendingAskPriority::P3Decision,
                    source: PendingAskSource::DecisionFile,
                    pane_id: None,
                    approval_id: None,
                    payload_sha256: None,
                    title: truncate_utf8(&title, MAX_ASK_TITLE_BYTES).to_owned(),
                    detail: truncate_utf8(&detail, MAX_ASK_DETAIL_BYTES).to_owned(),
                    risk_level: ApprovalRiskLevel::Normal,
                    created_at_ms: self.observed_at_ms,
                }
            })
            .collect()
    }
}
