use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use gix::bstr::{BStr, BString, ByteSlice};
use gix::diff::blob::platform::resource::ByteLinesWithoutTerminator;
use gix::diff::blob::unified_diff::{ConsumeHunk, ContextSize, DiffLineKind, HunkHeader};
use gix::diff::blob::{Algorithm, InternedInput, UnifiedDiff, diff_with_slider_heuristics};
use gix::objs::Find as _;
use gix::objs::tree::EntryKind;
use gix::status::index_worktree::BuiltinSubmoduleStatus;
use gix::status::plumbing::index_as_worktree::traits::FastEq;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::plumbing::index_as_worktree_with_renames::{Entry, Sorting, VisitEntry};
use termoth_redact::{Redactor, RiskClassifier};

use crate::inspector::discover_repo;
use crate::types::{
    DEFAULT_STATUS_ENTRY_LIMIT, DiffHunk, DiffOptions, FileDiff, GitError, MAX_DIFF_BYTES,
    MAX_DIFF_LINES, WorktreeDiff,
};

/// Upper bound on a single blob side loaded into the in-memory diff engine (8 MiB).
const MAX_FILE_DIFF_INPUT_BYTES: usize = 8 * 1024 * 1024;

/// Maximum number of modified tracked entries scanned during a single `worktree_diff` call.
const MAX_DIFF_SCANNED_FILES: usize = 1_024;

/// Total input/skipped-file byte budget across a single `worktree_diff` call (32 MiB)
/// so huge numbers of oversized or modified files cannot stall CPU or disk I/O.
const MAX_DIFF_TOTAL_INPUT_BYTES: usize = 32 * 1024 * 1024;

/// Byte prefix length inspected for NUL bytes to classify binary content (matches Git's 8 KiB probe).
const BINARY_SNIFF_BYTES: usize = 8 * 1024;

/// Computes a bounded unified diff for modified tracked files in the worktree
/// containing `path`, using pure-Rust `gix` blob diffing.
///
/// Output is strictly capped at `min(options.max_lines, MAX_DIFF_LINES)` lines
/// and `min(options.max_bytes, MAX_DIFF_BYTES)` bytes. When
/// `options.redact_secrets` is `true` (the default), sensitive file paths
/// (such as `.env`, `.ssh/*`, `.aws/*`, and private keys) are omitted without
/// reading their contents, paths are sanitized and secret-redacted, and both
/// blob sides are passed through [`termoth_redact::Redactor`] prior to diffing
/// and truncation so multi-line or truncated secrets can never leak in output.
pub fn worktree_diff(
    path: impl AsRef<Path>,
    options: &DiffOptions,
) -> Result<WorktreeDiff, GitError> {
    let repo = discover_repo(path.as_ref())?;
    let Some(workdir) = repo.workdir().map(Path::to_path_buf) else {
        return Err(GitError::BareRepository {
            path: repo.git_dir().to_path_buf(),
        });
    };
    let canonical_workdir = fs::canonicalize(&workdir).map_err(|err| GitError::Repository {
        context: "canonicalize_workdir",
        detail: err.to_string(),
    })?;

    let max_lines = options.max_lines.min(MAX_DIFF_LINES);
    let max_bytes = options.max_bytes.min(MAX_DIFF_BYTES);
    let redactor = if options.redact_secrets {
        Some(Redactor::new()?)
    } else {
        None
    };
    let risk_classifier = if options.redact_secrets {
        Some(RiskClassifier::new()?)
    } else {
        None
    };

    let collected = collect_modified_worktree_entries(&repo, DEFAULT_STATUS_ENTRY_LIMIT)?;
    if collected.entries.is_empty() && !collected.truncated {
        return Ok(WorktreeDiff {
            files: Vec::new(),
            unified_text: String::new(),
            line_count: 0,
            byte_len: 0,
            truncated: false,
            omitted_files: 0,
        });
    }

    let mut files = Vec::new();
    let mut unified_text = String::new();
    let mut line_count: usize = 0;
    let mut byte_len: usize = 0;
    let mut truncated = collected.truncated;
    let mut omitted_files: usize = usize::from(collected.truncated);
    let mut scanned_files: usize = 0;
    let mut total_budget_bytes: usize = 0;

    for (idx, modified) in collected.entries.iter().enumerate() {
        if line_count >= max_lines || byte_len >= max_bytes {
            truncated = true;
            omitted_files = omitted_files.saturating_add(collected.entries.len() - idx);
            break;
        }
        if scanned_files >= MAX_DIFF_SCANNED_FILES
            || total_budget_bytes >= MAX_DIFF_TOTAL_INPUT_BYTES
        {
            truncated = true;
            omitted_files = omitted_files.saturating_add(collected.entries.len() - idx);
            break;
        }
        scanned_files = scanned_files.saturating_add(1);

        let raw_rel_str = modified.rela_path.to_str_lossy();
        let display_path = format_display_path(raw_rel_str.as_ref(), redactor.as_ref());

        let Some(rel_path) = validate_rel_path(modified.rela_path.as_bstr()) else {
            omitted_files = omitted_files.saturating_add(1);
            continue;
        };

        if let Some(classifier) = risk_classifier.as_ref()
            && classifier
                .classify_path_write(raw_rel_str.as_ref())
                .requires_approval()
        {
            omitted_files = omitted_files.saturating_add(1);
            let marker = format!("{display_path}: [sensitive file diff omitted]");
            let needed_bytes = marker.len().saturating_add(1);
            if line_count.saturating_add(1) <= max_lines
                && byte_len.saturating_add(needed_bytes) <= max_bytes
            {
                unified_text.push_str(&marker);
                unified_text.push('\n');
                line_count += 1;
                byte_len += needed_bytes;
            } else {
                truncated = true;
                if line_count > 0 || byte_len > 0 {
                    omitted_files = omitted_files.saturating_add(collected.entries.len() - idx - 1);
                    break;
                }
            }
            continue;
        }

        // Skip tracked symlinks to avoid following links or exposing symlink targets as file blobs.
        if modified.old_mode == EntryKind::Link {
            omitted_files = omitted_files.saturating_add(1);
            continue;
        }

        let mut old_raw = match read_bounded_old_blob(&repo, modified.old_id) {
            Ok(OldBlob::Bytes(bytes)) => {
                total_budget_bytes = total_budget_bytes.saturating_add(bytes.len());
                bytes
            }
            Ok(OldBlob::Oversized) => {
                total_budget_bytes = total_budget_bytes.saturating_add(MAX_FILE_DIFF_INPUT_BYTES);
                truncated = true;
                omitted_files = omitted_files.saturating_add(1);
                continue;
            }
            Ok(OldBlob::NonBlob | OldBlob::Missing) => continue,
            Err(detail) => {
                return Err(GitError::Diff {
                    path: display_path,
                    detail: sanitize_error_detail(&detail, redactor.as_ref()),
                });
            }
        };

        let (mut new_raw, effectively_removed) = if modified.is_removed {
            (Vec::new(), true)
        } else {
            match read_contained_worktree_file(&workdir, &canonical_workdir, &rel_path) {
                Ok(WorktreeFile::Bytes(bytes)) => {
                    total_budget_bytes = total_budget_bytes.saturating_add(bytes.len());
                    (bytes, false)
                }
                Ok(WorktreeFile::Removed) => (Vec::new(), true),
                Ok(WorktreeFile::Oversized) => {
                    old_raw.clear();
                    drop(old_raw);
                    total_budget_bytes =
                        total_budget_bytes.saturating_add(MAX_FILE_DIFF_INPUT_BYTES);
                    truncated = true;
                    omitted_files = omitted_files.saturating_add(1);
                    continue;
                }
                Ok(WorktreeFile::SkippedUnsafeOrNonFile) => {
                    old_raw.clear();
                    drop(old_raw);
                    omitted_files = omitted_files.saturating_add(1);
                    continue;
                }
                Err(err) => {
                    old_raw.clear();
                    drop(old_raw);
                    return Err(GitError::Diff {
                        path: display_path,
                        detail: sanitize_error_detail(&err.to_string(), redactor.as_ref()),
                    });
                }
            }
        };

        if old_raw == new_raw {
            old_raw.clear();
            new_raw.clear();
            continue;
        }

        if is_binary_buffer(&old_raw) || is_binary_buffer(&new_raw) {
            old_raw.clear();
            new_raw.clear();
            drop(old_raw);
            drop(new_raw);

            let marker = format!("Binary files a/{display_path} and b/{display_path} differ");
            let needed_bytes = marker.len().saturating_add(1);
            if line_count.saturating_add(1) <= max_lines
                && byte_len.saturating_add(needed_bytes) <= max_bytes
            {
                unified_text.push_str(&marker);
                unified_text.push('\n');
                line_count += 1;
                byte_len += needed_bytes;
                files.push(FileDiff {
                    path: display_path,
                    is_binary: true,
                    hunks: Vec::new(),
                });
            } else {
                truncated = true;
                omitted_files = omitted_files.saturating_add(1);
                if line_count > 0 || byte_len > 0 {
                    omitted_files = omitted_files.saturating_add(collected.entries.len() - idx - 1);
                    break;
                }
            }
            continue;
        }

        let (old_bytes, new_bytes) = if let Some(redactor) = redactor.as_ref() {
            let old_redacted = redact_bytes(&old_raw, redactor);
            old_raw.clear();
            drop(old_raw);
            let new_redacted = redact_bytes(&new_raw, redactor);
            new_raw.clear();
            drop(new_raw);
            (old_redacted, new_redacted)
        } else {
            (old_raw, new_raw)
        };

        let input = InternedInput::new(
            ByteLinesWithoutTerminator::new(old_bytes.as_slice()),
            ByteLinesWithoutTerminator::new(new_bytes.as_slice()),
        );
        let diff = diff_with_slider_heuristics(Algorithm::Histogram, &input);

        let header_old = format!("--- a/{display_path}");
        let header_new = if effectively_removed {
            "+++ /dev/null".to_owned()
        } else {
            format!("+++ b/{display_path}")
        };

        let mut header_emitted = false;
        let mut hunks = Vec::new();
        let mut file_truncated = false;

        let collector = BoundedHunkCollector {
            header_old,
            header_new,
            header_emitted: &mut header_emitted,
            hunks: &mut hunks,
            unified_text: &mut unified_text,
            line_count: &mut line_count,
            byte_len: &mut byte_len,
            max_lines,
            max_bytes,
            truncated: &mut file_truncated,
        };

        let consume_res = UnifiedDiff::new(
            &diff,
            &input,
            collector,
            ContextSize::symmetrical(options.context_lines),
        )
        .consume();

        drop(diff);
        drop(input);
        drop(old_bytes);
        drop(new_bytes);

        match consume_res {
            Ok(()) => {}
            Err(_) if file_truncated => {}
            Err(err) => {
                return Err(GitError::Diff {
                    path: display_path,
                    detail: sanitize_error_detail(&err.to_string(), redactor.as_ref()),
                });
            }
        }

        if header_emitted {
            files.push(FileDiff {
                path: display_path,
                is_binary: false,
                hunks,
            });
        }

        if file_truncated {
            truncated = true;
            if !header_emitted {
                omitted_files = omitted_files.saturating_add(1);
            }
            if header_emitted || line_count > 0 || byte_len > 0 {
                omitted_files = omitted_files.saturating_add(collected.entries.len() - idx - 1);
                break;
            }
        }
    }

    Ok(WorktreeDiff {
        files,
        unified_text,
        line_count,
        byte_len,
        truncated,
        omitted_files,
    })
}

struct ModifiedEntry {
    rela_path: BString,
    old_id: gix::ObjectId,
    old_mode: EntryKind,
    is_removed: bool,
}

struct CollectedModifiedEntries {
    entries: Vec<ModifiedEntry>,
    truncated: bool,
}

fn collect_modified_worktree_entries(
    repo: &gix::Repository,
    limit: usize,
) -> Result<CollectedModifiedEntries, GitError> {
    let index = repo.index_or_empty().map_err(|err| GitError::Repository {
        context: "index_or_empty",
        detail: err.to_string(),
    })?;

    let should_interrupt = AtomicBool::new(false);
    let hit_limit = AtomicBool::new(false);
    let mut collector = ModifiedEntryCollector {
        entries: Vec::new(),
        limit,
        should_interrupt: &should_interrupt,
        hit_limit: &hit_limit,
    };
    let mut progress = gix::progress::Discard;

    let submodule = BuiltinSubmoduleStatus::new(
        repo.clone().into_sync(),
        gix::status::Submodule::Given {
            ignore: gix::submodule::config::Ignore::All,
            check_dirty: false,
        },
    )
    .map_err(|err| GitError::Repository {
        context: "submodule_status",
        detail: err.to_string(),
    })?;

    let status_res = repo.index_worktree_status(
        &index,
        std::iter::empty::<&BStr>(),
        &mut collector,
        FastEq,
        submodule,
        &mut progress,
        &should_interrupt,
        gix::status::index_worktree::Options {
            sorting: Some(Sorting::ByPathCaseSensitive),
            dirwalk_options: None,
            rewrites: None,
            thread_limit: Some(1),
        },
    );

    let truncated = hit_limit.load(Ordering::Acquire);
    if let Err(err) = status_res
        && !truncated
    {
        return Err(GitError::Repository {
            context: "index_worktree_status",
            detail: err.to_string(),
        });
    }

    Ok(CollectedModifiedEntries {
        entries: collector.entries,
        truncated,
    })
}

struct ModifiedEntryCollector<'a> {
    entries: Vec<ModifiedEntry>,
    limit: usize,
    should_interrupt: &'a AtomicBool,
    hit_limit: &'a AtomicBool,
}

impl<'index> VisitEntry<'index> for ModifiedEntryCollector<'_> {
    type ContentChange = ();
    type SubmoduleStatus = gix::submodule::Status;

    fn visit_entry(&mut self, entry: Entry<'index, Self::ContentChange, Self::SubmoduleStatus>) {
        if self.hit_limit.load(Ordering::Relaxed) {
            return;
        }
        if let Entry::Modification {
            entry,
            rela_path,
            status,
            ..
        } = entry
        {
            if matches!(status, EntryStatus::NeedsUpdate(_)) {
                return;
            }
            let Some(old_mode) = index_mode_to_entry_kind(entry.mode) else {
                return;
            };
            if self.entries.len() >= self.limit {
                self.hit_limit.store(true, Ordering::Release);
                self.should_interrupt.store(true, Ordering::Release);
                return;
            }
            let is_removed = matches!(status, EntryStatus::Change(Change::Removed));
            self.entries.push(ModifiedEntry {
                rela_path: rela_path.to_owned(),
                old_id: entry.id,
                old_mode,
                is_removed,
            });
        }
    }
}

fn index_mode_to_entry_kind(mode: gix::index::entry::Mode) -> Option<EntryKind> {
    if mode == gix::index::entry::Mode::FILE {
        Some(EntryKind::Blob)
    } else if mode == gix::index::entry::Mode::FILE_EXECUTABLE {
        Some(EntryKind::BlobExecutable)
    } else if mode == gix::index::entry::Mode::SYMLINK {
        Some(EntryKind::Link)
    } else {
        None
    }
}

/// Validates that a repository-relative git path contains only `Component::Normal` segments
/// (no `..`, no `.`, no root/prefix components, and no NUL bytes).
fn validate_rel_path(rela_path: &BStr) -> Option<PathBuf> {
    if rela_path.is_empty() || rela_path.contains(&0) {
        return None;
    }
    let rel = gix::path::from_bstr(rela_path).ok()?;
    let mut clean = PathBuf::new();
    let mut count = 0usize;
    for component in rel.components() {
        match component {
            Component::Normal(seg) if !seg.is_empty() => {
                clean.push(seg);
                count += 1;
            }
            _ => return None,
        }
    }
    (count > 0).then_some(clean)
}

enum OldBlob {
    Bytes(Vec<u8>),
    Oversized,
    NonBlob,
    Missing,
}

/// Checks the ODB object header size BEFORE decompressing or allocating blob bytes.
fn read_bounded_old_blob(repo: &gix::Repository, old_id: gix::ObjectId) -> Result<OldBlob, String> {
    if old_id.is_null() || old_id == gix::ObjectId::empty_blob(old_id.kind()) {
        return Ok(OldBlob::Bytes(Vec::new()));
    }

    let Some(header) = repo
        .try_find_header(old_id)
        .map_err(|err| err.to_string())?
    else {
        return Ok(OldBlob::Missing);
    };

    if header.kind() != gix::objs::Kind::Blob {
        return Ok(OldBlob::NonBlob);
    }

    if header.size() > MAX_FILE_DIFF_INPUT_BYTES as u64 {
        return Ok(OldBlob::Oversized);
    }

    let capacity = usize::try_from(header.size())
        .unwrap_or(MAX_FILE_DIFF_INPUT_BYTES)
        .min(MAX_FILE_DIFF_INPUT_BYTES);
    let mut buf = Vec::with_capacity(capacity);
    let found_kind = match repo
        .objects
        .try_find(&old_id, &mut buf)
        .map_err(|err| err.to_string())?
    {
        Some(obj) => obj.kind,
        None => return Ok(OldBlob::Missing),
    };

    if found_kind != gix::objs::Kind::Blob {
        buf.clear();
        return Ok(OldBlob::NonBlob);
    }
    if buf.len() > MAX_FILE_DIFF_INPUT_BYTES {
        buf.clear();
        return Ok(OldBlob::Oversized);
    }

    Ok(OldBlob::Bytes(buf))
}

enum WorktreeFile {
    Bytes(Vec<u8>),
    Removed,
    Oversized,
    SkippedUnsafeOrNonFile,
}

/// Walks every path component beneath `workdir` verifying no intermediate or final symlink /
/// reparse point exists, confirms canonical containment inside `canonical_workdir`, verifies the
/// opened handle matches the validated regular file, and reads at most `MAX_FILE_DIFF_INPUT_BYTES`.
fn read_contained_worktree_file(
    workdir: &Path,
    canonical_workdir: &Path,
    rel_path: &Path,
) -> io::Result<WorktreeFile> {
    let components: Vec<_> = rel_path.components().collect();
    if components.is_empty() {
        return Ok(WorktreeFile::SkippedUnsafeOrNonFile);
    }

    let mut current = workdir.to_path_buf();
    let last_idx = components.len() - 1;

    for (idx, component) in components.into_iter().enumerate() {
        let Component::Normal(seg) = component else {
            return Ok(WorktreeFile::SkippedUnsafeOrNonFile);
        };
        current.push(seg);

        let meta = match fs::symlink_metadata(&current) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(WorktreeFile::Removed),
            Err(err) => return Err(err),
        };

        if is_symlink_or_reparse(&meta) {
            return Ok(WorktreeFile::SkippedUnsafeOrNonFile);
        }

        if idx < last_idx {
            if !meta.file_type().is_dir() {
                return Ok(WorktreeFile::SkippedUnsafeOrNonFile);
            }
            continue;
        }

        if !meta.file_type().is_file() {
            return Ok(WorktreeFile::SkippedUnsafeOrNonFile);
        }
        if meta.len() > MAX_FILE_DIFF_INPUT_BYTES as u64 {
            return Ok(WorktreeFile::Oversized);
        }

        let canonical_target = match fs::canonicalize(&current) {
            Ok(path) => path,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(WorktreeFile::Removed),
            Err(err) => return Err(err),
        };
        if canonical_target == canonical_workdir || !canonical_target.starts_with(canonical_workdir)
        {
            return Ok(WorktreeFile::SkippedUnsafeOrNonFile);
        }

        let file = match open_worktree_file(&canonical_target) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(WorktreeFile::Removed),
            Err(err) => return Err(err),
        };

        let opened_meta = file.metadata()?;
        if !opened_meta.is_file()
            || is_symlink_or_reparse(&opened_meta)
            || !same_file_identity(&meta, &opened_meta)
        {
            return Ok(WorktreeFile::SkippedUnsafeOrNonFile);
        }
        if opened_meta.len() > MAX_FILE_DIFF_INPUT_BYTES as u64 {
            return Ok(WorktreeFile::Oversized);
        }

        let capacity = usize::try_from(opened_meta.len())
            .unwrap_or(MAX_FILE_DIFF_INPUT_BYTES)
            .min(MAX_FILE_DIFF_INPUT_BYTES);
        let mut buf = Vec::with_capacity(capacity);
        let read_limit = (MAX_FILE_DIFF_INPUT_BYTES as u64).saturating_add(1);
        file.take(read_limit).read_to_end(&mut buf)?;
        if buf.len() > MAX_FILE_DIFF_INPUT_BYTES {
            buf.clear();
            return Ok(WorktreeFile::Oversized);
        }

        return Ok(WorktreeFile::Bytes(buf));
    }

    Ok(WorktreeFile::SkippedUnsafeOrNonFile)
}

#[cfg(windows)]
fn open_worktree_file(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    // Prevent following a symlink or junction swapped into place after `canonicalize`,
    // so `file.metadata()` exposes `FILE_ATTRIBUTE_REPARSE_POINT` and is rejected.
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(not(windows))]
fn open_worktree_file(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(windows)]
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &fs::Metadata) -> bool {
    false
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || is_reparse_point(meta)
}

#[cfg(unix)]
fn same_file_identity(lstat_meta: &fs::Metadata, fstat_meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    lstat_meta.dev() == fstat_meta.dev() && lstat_meta.ino() == fstat_meta.ino()
}

#[cfg(not(unix))]
fn same_file_identity(_lstat_meta: &fs::Metadata, _fstat_meta: &fs::Metadata) -> bool {
    // On Windows, `open_worktree_file` opens with `FILE_FLAG_OPEN_REPARSE_POINT` so any
    // symlink/junction swapped in after `canonicalize` surfaces `FILE_ATTRIBUTE_REPARSE_POINT`
    // on `opened_meta` and is rejected by `is_symlink_or_reparse`.
    true
}

fn is_binary_buffer(bytes: &[u8]) -> bool {
    let probe_len = bytes.len().min(BINARY_SNIFF_BYTES);
    bytes
        .get(..probe_len)
        .is_some_and(|slice| slice.contains(&0))
}

fn redact_bytes(raw: &[u8], redactor: &Redactor) -> Vec<u8> {
    let text = String::from_utf8_lossy(raw);
    redactor.redact(text.as_ref()).into_owned().into_bytes()
}

/// Redacts secrets (when enabled) and escapes control characters (`\r`, `\n`, `\t`,
/// ASCII C0/DEL, C1 controls such as `\x1b`/`\u{9b}`), Unicode line separators, and
/// Unicode Bidi override/isolate/mark characters so filenames cannot inject fake diff
/// headers, terminal escape sequences, or Trojan-Source visual spoofing.
fn format_display_path(raw: &str, redactor: Option<&Redactor>) -> String {
    match redactor {
        Some(redactor) => {
            let redacted = redactor.redact(raw);
            escape_control_chars(redacted.as_ref())
        }
        None => escape_control_chars(raw),
    }
}

fn sanitize_error_detail(detail: &str, redactor: Option<&Redactor>) -> String {
    format_display_path(detail, redactor)
}

fn escape_control_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(&mut out, "\\x{:02x}", c as u32);
            }
            '\u{2028}'
            | '\u{2029}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{061C}' => {
                let _ = write!(&mut out, "\\u{{{:04x}}}", ch as u32);
            }
            _ => out.push(ch),
        }
    }
    out
}

struct BoundedHunkCollector<'a> {
    header_old: String,
    header_new: String,
    header_emitted: &'a mut bool,
    hunks: &'a mut Vec<DiffHunk>,
    unified_text: &'a mut String,
    line_count: &'a mut usize,
    byte_len: &'a mut usize,
    max_lines: usize,
    max_bytes: usize,
    truncated: &'a mut bool,
}

impl BoundedHunkCollector<'_> {
    fn can_fit(&self, lines: usize, bytes: usize) -> bool {
        self.line_count.saturating_add(lines) <= self.max_lines
            && self.byte_len.saturating_add(bytes) <= self.max_bytes
    }

    fn push_line(&mut self, line: &str) {
        self.unified_text.push_str(line);
        self.unified_text.push('\n');
        *self.line_count += 1;
        *self.byte_len += line.len() + 1;
    }

    fn stop_truncated(&mut self) -> io::Error {
        *self.truncated = true;
        io::Error::from(io::ErrorKind::WriteZero)
    }
}

impl ConsumeHunk for BoundedHunkCollector<'_> {
    type Out = ();

    fn consume_hunk(
        &mut self,
        header: HunkHeader,
        lines: &[(DiffLineKind, &[u8])],
    ) -> io::Result<()> {
        if *self.truncated {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }

        let hunk_header = header.to_string();
        let first_line = lines
            .first()
            .map(|&(kind, content)| format_diff_line(kind, content));
        let first_line_count = usize::from(first_line.is_some());
        let first_line_bytes = first_line
            .as_ref()
            .map_or(0, |line| line.len().saturating_add(1));

        if !*self.header_emitted {
            let needed_lines = 2usize.saturating_add(1).saturating_add(first_line_count);
            let needed_bytes = self
                .header_old
                .len()
                .saturating_add(1)
                .saturating_add(self.header_new.len())
                .saturating_add(1)
                .saturating_add(hunk_header.len())
                .saturating_add(1)
                .saturating_add(first_line_bytes);

            if !self.can_fit(needed_lines, needed_bytes) {
                return Err(self.stop_truncated());
            }

            let old_hdr = self.header_old.clone();
            let new_hdr = self.header_new.clone();
            self.push_line(&old_hdr);
            self.push_line(&new_hdr);
            *self.header_emitted = true;
        } else {
            let needed_lines = 1usize.saturating_add(first_line_count);
            let needed_bytes = hunk_header
                .len()
                .saturating_add(1)
                .saturating_add(first_line_bytes);
            if !self.can_fit(needed_lines, needed_bytes) {
                return Err(self.stop_truncated());
            }
        }

        self.push_line(&hunk_header);

        let remaining_lines = self.max_lines.saturating_sub(*self.line_count);
        let mut emitted_lines = Vec::with_capacity(lines.len().min(remaining_lines));
        for (idx, &(kind, content)) in lines.iter().enumerate() {
            let formatted = if idx == 0
                && let Some(preformatted) = first_line.as_ref()
            {
                preformatted.clone()
            } else {
                format_diff_line(kind, content)
            };

            let line_bytes = formatted.len().saturating_add(1);
            if !self.can_fit(1, line_bytes) {
                *self.truncated = true;
                break;
            }
            self.push_line(&formatted);
            emitted_lines.push(formatted);
        }

        self.hunks.push(DiffHunk {
            old_start: header.before_hunk_start,
            old_lines: header.before_hunk_len,
            new_start: header.after_hunk_start,
            new_lines: header.after_hunk_len,
            header: hunk_header,
            lines: emitted_lines,
        });

        if *self.truncated {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }

        Ok(())
    }

    fn finish(self) -> Self::Out {}
}

fn format_diff_line(kind: DiffLineKind, content: &[u8]) -> String {
    let text = String::from_utf8_lossy(content);
    let mut out = String::with_capacity(text.len().saturating_add(1));
    out.push(kind.to_prefix());
    for ch in text.chars() {
        match ch {
            '\r' | '\n' => {}
            '\t' => out.push('\t'),
            c if c.is_control() => {
                let _ = write!(&mut out, "\\x{:02x}", c as u32);
            }
            '\u{2028}' | '\u{2029}' => {
                let _ = write!(&mut out, "\\u{{{:04x}}}", ch as u32);
            }
            _ => out.push(ch),
        }
    }
    out
}
