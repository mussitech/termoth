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
    FileKey, read_bounded_utf8_file, read_bounded_utf8_file_under, redact_single_line_unbounded,
    resolve_root_directory, stat_file_under, truncate_utf8, validate_real_directory,
};
use crate::packs::{LoadedPack, WatchFileKind, load_packs_from_dir};
use crate::work_state::{
    MAX_MARKDOWN_BYTES, MAX_WORK_STATE_ITEMS_PER_SECTION, parse_decisions_markdown,
    parse_work_state_markdown,
};

// The limits of one scan, shared by all packs and roots in turns.

/// File lookups per scan, one per watch entry and root, whatever the outcome.
pub const MAX_PACK_SCAN_LOOKUPS: usize = 4096;
/// Bytes of watched files read per scan, at most [`MAX_MARKDOWN_BYTES`] each.
pub const MAX_PACK_SCAN_BYTES: usize = 2 * 1024 * 1024;
/// Asks kept per scan. Notices do not count.
pub const MAX_PACK_ASKS: usize = 64;

const MAX_ASK_TITLE_BYTES: usize = 512;
const MAX_ASK_DETAIL_BYTES: usize = 2 * 1024;
const MAX_SUMMARY_TEXT_BYTES: usize = 512;
const MAX_WATCH_PATH_COMPONENTS: usize = 16;

/// Outcome of one pass over the packs directory and the watch files it names.
#[derive(Debug, Clone, Default)]
pub struct PackScan {
    /// Loaded and invalid pack files, in filename order.
    pub packs: Vec<PackSummary>,
    /// Notices first, then the asks in turns, so that cutting the end is fair to
    /// every pack and root. A stable sort by [`PackAsk::group`] lists them by pack and root.
    pub asks: Vec<PackAsk>,
    /// The notice that counts the asks not shown says "at least".
    pub at_least: bool,
}

#[derive(Debug, Clone)]
pub struct PackAsk {
    /// Roots, as given, that name the directory the line comes from. Empty for a line about the
    /// packs themselves.
    pub roots: Vec<PathBuf>,
    /// Pack and root of an ask, `(0, 0)` for a notice.
    pub group: (usize, usize),
    pub summary: PendingAskSummary,
}

impl From<PendingAskSummary> for PackAsk {
    fn from(summary: PendingAskSummary) -> Self {
        Self {
            roots: Vec::new(),
            group: (0, 0),
            summary,
        }
    }
}

/// A directory to scan and the roots that resolve to it.
struct Root {
    directory: PathBuf,
    names: Vec<PathBuf>,
}

/// The decision files the caller reads itself, by path and by identity: an atomic save changes
/// the identity, another spelling changes the path.
#[derive(Default)]
struct Builtin {
    paths: HashSet<PathBuf>,
    keys: HashSet<FileKey>,
}

/// What one pack could not read or show.
#[derive(Default)]
struct Share {
    seen: HashSet<String>,
    /// A file held more entries than its parser returns, so counts are lower bounds.
    capped: bool,
    /// Lookups ran out before every watch entry was checked.
    unchecked: bool,
    /// Files that exist and were refused or did not fit.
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

/// One watch entry under one root.
#[derive(Clone, Copy)]
struct Lookup {
    pack: usize,
    root: usize,
    watch: usize,
}

/// A watch file that exists and waits for its turn to be read.
struct Candidate {
    at: Lookup,
    kind: WatchFileKind,
    relative: PathBuf,
    len: usize,
    /// The caller lists its items: it is read only to report a failure.
    builtin: bool,
}

/// Merges `groups` of `(cost, item)` so that the group that has asked for the least goes next.
/// Wherever a limit cuts the result, each group has had an equal part or all it asked for.
fn fair<T>(groups: Vec<Vec<(usize, T)>>) -> Vec<(usize, T)> {
    let mut items: Vec<(usize, usize, usize, T)> = groups
        .into_iter()
        .enumerate()
        .flat_map(|(group, items)| {
            let mut asked = 0usize;
            items.into_iter().map(move |(cost, item)| {
                asked = asked.saturating_add(cost);
                (asked, group, cost, item)
            })
        })
        .collect();
    items.sort_by_key(|&(asked, group, ..)| (asked, group));
    items
        .into_iter()
        .map(|(_, _, cost, item)| (cost, item))
        .collect()
}

/// `count` and `noun`, in the plural when the count asks for it.
#[must_use]
pub fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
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
    let notice = |key: &str, title: String, detail: &str| {
        PackAsk::from(notice_ask(key, title, detail, observed_at_ms))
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

    // Without a watch file there is nothing to look at under any root.
    let watching = directory
        .packs
        .iter()
        .any(|loaded| !loaded.pack.watch_files.is_empty());
    let roots = if watching { roots } else { &[] };
    let Resolved {
        roots,
        builtin,
        refused,
    } = resolve_roots(roots, builtin_decision_files);
    let ids: Vec<String> = directory
        .packs
        .iter()
        .map(|loaded| clean(&loaded.pack.pack.id))
        .collect();
    let parser = Parser {
        observed_at_ms,
        redactor,
    };
    let (found, shares) = parser.read_packs(&directory.packs, &ids, &roots, &builtin);

    let totals: Vec<usize> = found
        .iter()
        .map(|roots| roots.iter().map(Vec::len).sum())
        .collect();
    let queues = found
        .into_iter()
        .enumerate()
        .map(|(pack, roots)| {
            fair(
                roots
                    .into_iter()
                    .enumerate()
                    .map(|(root, asks)| {
                        asks.into_iter()
                            .map(|summary| (1, (pack, root, summary)))
                            .collect()
                    })
                    .collect(),
            )
        })
        .collect();
    let mut kept = fair(queues);
    kept.truncate(MAX_PACK_ASKS);

    let mut entries: Vec<(String, PackSummary)> = Vec::new();
    let (mut hidden, mut partial, mut unchecked) = (0usize, false, false);
    let (mut unread, mut unread_packs) = (0usize, Vec::new());
    for (index, ((loaded, id), (share, total))) in directory
        .packs
        .into_iter()
        .zip(ids)
        .zip(shares.into_iter().zip(totals))
        .enumerate()
    {
        let shown = kept.iter().filter(|(_, ask)| ask.0 == index).count();
        let dropped = total.saturating_sub(shown);
        let at_least = share.capped || share.unchecked || share.unread > 0;
        hidden = hidden.saturating_add(dropped);
        partial |= at_least;
        unchecked |= share.unchecked;
        let mut detail: Vec<String> = share.problem.into_iter().collect();
        if share.unread > 0 {
            unread = unread.saturating_add(share.unread);
            unread_packs.push((id.clone(), detail.join("; ")));
        }
        if share.unchecked {
            detail.push("not all watched files were checked".to_owned());
        }
        if dropped > 0 {
            let at_least = if at_least { "at least " } else { "" };
            detail.push(format!("asks not shown: {at_least}{dropped}"));
        }
        let caps = loaded.pack.agent_caps.unwrap_or_default();
        let summary = PackSummary {
            file_name: clean(&loaded.file_name),
            status: PackStatus::Loaded,
            id,
            name: clean(&loaded.pack.pack.name),
            version: clean(&loaded.pack.pack.version),
            detail: clean(&detail.join("; ")),
            day_limit: caps.day_limit,
            night_limit: caps.night_limit,
        };
        entries.push((loaded.file_name, summary));
    }

    scan.at_least = hidden > 0 && partial;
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
                "Workflow packs: {} not loaded",
                counted(directory.errors.len(), "pack file")
            ),
            "Check the files in the packs directory with `termoth pack list`.",
        ));
    }
    if let Some((names, reason)) = refused {
        let title = format!(
            "Workflow packs: {} not read",
            counted(names.len(), "watched folder")
        );
        let mut line = notice("folders", title, &clean(&reason));
        line.roots = names;
        scan.asks.push(line);
    }
    if unchecked {
        scan.asks.push(notice(
            "unchecked",
            "Workflow packs: not all watched files were checked".to_owned(),
            "Close some panes or remove watch files from the packs.",
        ));
    }
    if let Some((id, reason)) = unread_packs.first() {
        let files = counted(unread, "watched file");
        let (title, detail) = if unread_packs.len() == 1 {
            (
                format!("Workflow packs: {id} has {files} not read"),
                reason.clone(),
            )
        } else {
            let reasons: Vec<String> = unread_packs
                .iter()
                .map(|(id, reason)| format!("{id}: {reason}"))
                .collect();
            let packs = unread_packs.len();
            (
                format!("Workflow packs: {files} not read in {packs} packs"),
                reasons.join("; "),
            )
        };
        scan.asks.push(notice("unread", title, &clean(&detail)));
    }
    scan.asks
        .extend(kept.into_iter().map(|(_, (pack, root, summary))| {
            PackAsk {
                roots: roots
                    .get(root)
                    .map(|root| root.names.clone())
                    .unwrap_or_default(),
                group: (pack + 1, root + 1),
                summary,
            }
        }));

    for error in directory.errors {
        let summary = invalid(&error.file_name, &error.reason);
        entries.push((error.file_name, summary));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    scan.packs = entries.into_iter().map(|(_, summary)| summary).collect();
    scan
}

/// The roots of one scan, as [`resolve_roots`] found them.
struct Resolved {
    roots: Vec<Root>,
    builtin: Builtin,
    /// Roots that exist and were refused, with the first reason.
    refused: Option<(Vec<PathBuf>, String)>,
}

/// Resolves each root, once per directory, and names the built-in decision files in it.
fn resolve_roots(roots: &[PathBuf], builtin_decision_files: &[&str]) -> Resolved {
    let mut resolved: Vec<Root> = Vec::new();
    let mut builtin = Builtin::default();
    let mut refused: Option<(Vec<PathBuf>, String)> = None;
    for name in roots {
        let directory = match resolve_root_directory(name) {
            Ok(directory) => directory,
            Err(AdapterError::Io(ref err)) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => {
                refused
                    .get_or_insert_with(|| (Vec::new(), err.to_string()))
                    .0
                    .push(name.clone());
                continue;
            }
        };
        // The caller reads its own files only under a root that is not itself a link.
        if validate_real_directory(name).is_ok() {
            for file in builtin_decision_files {
                builtin.paths.insert(directory.join(file));
                if let Ok((key, _)) = stat_file_under(&directory, Path::new(file)) {
                    builtin.keys.insert(key);
                }
            }
        }
        match resolved.iter_mut().find(|root| root.directory == directory) {
            Some(root) => root.names.push(name.clone()),
            None => resolved.push(Root {
                directory,
                names: vec![name.clone()],
            }),
        }
    }
    Resolved {
        roots: resolved,
        builtin,
        refused,
    }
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

/// Asks per pack, then per root.
type Found = Vec<Vec<Vec<PendingAskSummary>>>;

struct Parser<'a> {
    observed_at_ms: u64,
    redactor: &'a Redactor,
}

impl Parser<'_> {
    /// Looks up and reads the watch files of all packs, each limit shared between the packs and,
    /// inside a pack, between the roots.
    fn read_packs(
        &self,
        packs: &[LoadedPack],
        ids: &[String],
        roots: &[Root],
        builtin: &Builtin,
    ) -> (Found, Vec<Share>) {
        let mut shares: Vec<Share> = packs.iter().map(|_| Share::default()).collect();
        let mut found: Found = vec![vec![Vec::new(); roots.len()]; packs.len()];
        let lookups = fair(
            packs
                .iter()
                .enumerate()
                .map(|(pack, loaded)| {
                    fair(
                        (0..roots.len())
                            .map(|root| {
                                (0..loaded.pack.watch_files.len())
                                    .map(|watch| (1, Lookup { pack, root, watch }))
                                    .collect()
                            })
                            .collect(),
                    )
                })
                .collect(),
        );

        let mut queues: Vec<Vec<Vec<(usize, Candidate)>>> = packs
            .iter()
            .map(|_| roots.iter().map(|_| Vec::new()).collect())
            .collect();
        let (mut opened_paths, mut opened_keys) = (HashSet::new(), HashSet::new());
        for (turn, (_, at)) in lookups.into_iter().enumerate() {
            let (Some(loaded), Some(root), Some(share), Some(queue)) = (
                packs.get(at.pack),
                roots.get(at.root),
                shares.get_mut(at.pack),
                queues
                    .get_mut(at.pack)
                    .and_then(|roots| roots.get_mut(at.root)),
            ) else {
                continue;
            };
            if turn >= MAX_PACK_SCAN_LOOKUPS {
                share.unchecked = true;
                continue;
            }
            let Some(watch) = loaded.pack.watch_files.get(at.watch) else {
                continue;
            };
            let relative: PathBuf = Path::new(&watch.path)
                .components()
                .filter(|part| !matches!(part, Component::CurDir))
                .collect();
            if relative.components().count() > MAX_WATCH_PATH_COMPONENTS {
                share.skip(at.watch, "the path has too many components");
                continue;
            }
            match stat_file_under(&root.directory, &relative) {
                Ok((key, len)) => {
                    let path = root.directory.join(&relative);
                    let listed = builtin.paths.contains(&path) || builtin.keys.contains(&key);
                    // A pack reads one file once, however many entries and roots name it.
                    if !opened_paths.insert((at.pack, path)) || !opened_keys.insert((at.pack, key))
                    {
                        continue;
                    }
                    let len = usize::try_from(len).unwrap_or(usize::MAX);
                    if len > MAX_MARKDOWN_BYTES {
                        share.skip(at.watch, "larger than a watched file may be");
                        continue;
                    }
                    let candidate = Candidate {
                        at,
                        kind: watch.kind,
                        relative,
                        len,
                        builtin: listed,
                    };
                    queue.push((len, candidate));
                }
                Err(AdapterError::Io(ref err)) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => share.skip(at.watch, &err.to_string()),
            }
        }

        let files = fair(queues.into_iter().map(fair).collect());
        // What the sizes at lookup leave unclaimed is all that files may grow into, so that a
        // growing file takes no one's turn.
        let mut spare = files.iter().fold(MAX_PACK_SCAN_BYTES, |left, &(len, _)| {
            left.checked_sub(len).unwrap_or(left)
        });
        let mut bytes_left = MAX_PACK_SCAN_BYTES;
        for (_, file) in files {
            let at = file.at;
            let (Some(id), Some(root), Some(share), Some(asks)) = (
                ids.get(at.pack),
                roots.get(at.root),
                shares.get_mut(at.pack),
                found
                    .get_mut(at.pack)
                    .and_then(|roots| roots.get_mut(at.root)),
            ) else {
                continue;
            };
            if file.len > bytes_left {
                share.skip(at.watch, "over the bytes one scan may read");
                continue;
            }
            let path = root.directory.join(&file.relative);
            let mut spent = 0;
            let limit = file
                .len
                .saturating_add(spare)
                .min(MAX_MARKDOWN_BYTES)
                .min(bytes_left);
            let read = if file.builtin {
                spent = file.len;
                read_bounded_utf8_file(&path, MAX_MARKDOWN_BYTES)
            } else {
                read_bounded_utf8_file_under(&root.directory, &file.relative, limit, &mut spent)
            };
            spare = spare.saturating_sub(spent.saturating_sub(file.len));
            bytes_left = bytes_left.saturating_sub(spent);
            match read {
                Ok(_) if file.builtin => {}
                Ok(content) => self.parse(id, file.kind, &path, &content, share, asks),
                Err(AdapterError::Io(ref err)) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => share.skip(at.watch, &err.to_string()),
            }
        }
        (found, shares)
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
