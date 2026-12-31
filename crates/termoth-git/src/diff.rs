use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use gix::bstr::{BString, ByteSlice};
use gix::diff::blob::platform::prepare_diff::{Error as PrepareDiffError, Operation};
use gix::diff::blob::platform::resource::ByteLinesWithoutTerminator;
use gix::diff::blob::unified_diff::{ConsumeHunk, ContextSize, DiffLineKind, HunkHeader};
use gix::diff::blob::{InternedInput, ResourceKind, UnifiedDiff, diff_with_slider_heuristics};
use gix::objs::tree::EntryKind;
use gix::status::index_worktree::BuiltinSubmoduleStatus;
use gix::status::plumbing::index_as_worktree::traits::FastEq;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::plumbing::index_as_worktree_with_renames::{Entry, Sorting, VisitEntry};
use termoth_redact::Redactor;

use crate::inspector::discover_repo;
use crate::types::{
    DiffHunk, DiffOptions, FileDiff, GitError, MAX_DIFF_BYTES, MAX_DIFF_LINES, WorktreeDiff,
};

/// Upper bound on a single blob side loaded into the in-memory diff engine (8 MiB).
const MAX_FILE_DIFF_INPUT_BYTES: usize = 8 * 1024 * 1024;

/// Computes a bounded unified diff for modified tracked files in the worktree
/// containing `path`, using pure-Rust `gix` blob diffing.
///
/// Output is strictly capped at `min(options.max_lines, MAX_DIFF_LINES)` lines
/// and `min(options.max_bytes, MAX_DIFF_BYTES)` bytes. When
/// `options.redact_secrets` is `true` (the default), both blob sides are passed
/// through [`termoth_redact::Redactor`] prior to diffing and truncation so
/// multi-line or truncated secrets can never leak in unified output.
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

    let max_lines = options.max_lines.min(MAX_DIFF_LINES);
    let max_bytes = options.max_bytes.min(MAX_DIFF_BYTES);
    let redactor = if options.redact_secrets {
        Some(Redactor::new()?)
    } else {
        None
    };

    let modified_entries = collect_modified_worktree_entries(&repo)?;
    if modified_entries.is_empty() {
        return Ok(WorktreeDiff {
            files: Vec::new(),
            unified_text: String::new(),
            line_count: 0,
            byte_len: 0,
            truncated: false,
            omitted_files: 0,
        });
    }

    let mut resource_cache = repo
        .diff_resource_cache(
            gix::diff::blob::pipeline::Mode::ToGit,
            gix::diff::blob::pipeline::WorktreeRoots {
                old_root: None,
                new_root: Some(workdir.clone()),
            },
        )
        .map_err(|err| GitError::Repository {
            context: "diff_resource_cache",
            detail: err.to_string(),
        })?;

    let mut files = Vec::new();
    let mut unified_text = String::new();
    let mut line_count: usize = 0;
    let mut byte_len: usize = 0;
    let mut truncated = false;
    let mut omitted_files: usize = 0;

    for (idx, modified) in modified_entries.iter().enumerate() {
        if line_count >= max_lines || byte_len >= max_bytes {
            truncated = true;
            omitted_files = omitted_files.saturating_add(modified_entries.len() - idx);
            break;
        }

        let display_path = modified.rela_path.to_str_lossy().into_owned();
        let Some(new_mode) = resolve_worktree_entry_kind(&workdir, modified) else {
            continue;
        };

        resource_cache
            .set_resource(
                modified.old_id,
                modified.old_mode,
                modified.rela_path.as_bstr(),
                ResourceKind::OldOrSource,
                &repo.objects,
            )
            .map_err(|err| GitError::Diff {
                path: display_path.clone(),
                detail: err.to_string(),
            })?;

        resource_cache
            .set_resource(
                gix::ObjectId::null(repo.object_hash()),
                new_mode,
                modified.rela_path.as_bstr(),
                ResourceKind::NewOrDestination,
                &repo.objects,
            )
            .map_err(|err| GitError::Diff {
                path: display_path.clone(),
                detail: err.to_string(),
            })?;

        let prepare_result = resource_cache.prepare_diff();
        match prepare_result {
            Ok(outcome) => match outcome.operation {
                Operation::SourceOrDestinationIsBinary => {
                    let marker =
                        format!("Binary files a/{display_path} and b/{display_path} differ");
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
                            omitted_files =
                                omitted_files.saturating_add(modified_entries.len() - idx - 1);
                            resource_cache.clear_resource_cache_keep_allocation();
                            break;
                        }
                    }
                }
                Operation::ExternalCommand { .. } => {}
                Operation::InternalDiff { algorithm } => {
                    let old_raw = outcome.old.data.as_slice().unwrap_or_default();
                    let new_raw = outcome.new.data.as_slice().unwrap_or_default();

                    if old_raw.len() > MAX_FILE_DIFF_INPUT_BYTES
                        || new_raw.len() > MAX_FILE_DIFF_INPUT_BYTES
                    {
                        truncated = true;
                        omitted_files = omitted_files.saturating_add(1);
                        resource_cache.clear_resource_cache_keep_allocation();
                        continue;
                    }

                    let (old_bytes, new_bytes) =
                        redact_blob_pair(old_raw, new_raw, redactor.as_ref());
                    let input = InternedInput::new(
                        ByteLinesWithoutTerminator::new(old_bytes.as_ref()),
                        ByteLinesWithoutTerminator::new(new_bytes.as_ref()),
                    );
                    let diff = diff_with_slider_heuristics(algorithm, &input);

                    let header_old = format!("--- a/{display_path}");
                    let header_new = if modified.is_removed {
                        "+++ /dev/null".to_owned()
                    } else {
                        format!("+++ b/{display_path}")
                    };

                    let collector = BoundedHunkCollector {
                        header_old,
                        header_new,
                        header_emitted: false,
                        hunks: Vec::new(),
                        unified_text: &mut unified_text,
                        line_count: &mut line_count,
                        byte_len: &mut byte_len,
                        max_lines,
                        max_bytes,
                        truncated: false,
                    };

                    let outcome = UnifiedDiff::new(
                        &diff,
                        &input,
                        collector,
                        ContextSize::symmetrical(options.context_lines),
                    )
                    .consume()
                    .map_err(|err| GitError::Diff {
                        path: display_path.clone(),
                        detail: err.to_string(),
                    })?;

                    if outcome.header_emitted {
                        files.push(FileDiff {
                            path: display_path,
                            is_binary: false,
                            hunks: outcome.hunks,
                        });
                    }

                    if outcome.truncated {
                        truncated = true;
                        if !outcome.header_emitted {
                            omitted_files = omitted_files.saturating_add(1);
                        }
                        if outcome.header_emitted || line_count > 0 || byte_len > 0 {
                            omitted_files =
                                omitted_files.saturating_add(modified_entries.len() - idx - 1);
                            resource_cache.clear_resource_cache_keep_allocation();
                            break;
                        }
                    }
                }
            },
            Err(err) => {
                if !matches!(err.error(), PrepareDiffError::SourceAndDestinationRemoved) {
                    resource_cache.clear_resource_cache_keep_allocation();
                    return Err(GitError::Diff {
                        path: display_path,
                        detail: err.to_string(),
                    });
                }
            }
        }

        resource_cache.clear_resource_cache_keep_allocation();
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

fn collect_modified_worktree_entries(
    repo: &gix::Repository,
) -> Result<Vec<ModifiedEntry>, GitError> {
    let index = repo.index_or_empty().map_err(|err| GitError::Repository {
        context: "index_or_empty",
        detail: err.to_string(),
    })?;

    let mut collector = ModifiedEntryCollector {
        entries: Vec::new(),
    };
    let should_interrupt = AtomicBool::new(false);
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

    repo.index_worktree_status(
        &index,
        std::iter::empty::<&gix::bstr::BStr>(),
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
    )
    .map_err(|err| GitError::Repository {
        context: "index_worktree_status",
        detail: err.to_string(),
    })?;

    Ok(collector.entries)
}

struct ModifiedEntryCollector {
    entries: Vec<ModifiedEntry>,
}

impl<'index> VisitEntry<'index> for ModifiedEntryCollector {
    type ContentChange = ();
    type SubmoduleStatus = gix::submodule::Status;

    fn visit_entry(&mut self, entry: Entry<'index, Self::ContentChange, Self::SubmoduleStatus>) {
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

fn resolve_worktree_entry_kind(workdir: &Path, modified: &ModifiedEntry) -> Option<EntryKind> {
    if modified.is_removed {
        return Some(modified.old_mode);
    }
    let rel_path = gix::path::from_bstr(modified.rela_path.as_bstr()).ok()?;
    let full_path = workdir.join(rel_path);
    match fs::symlink_metadata(&full_path) {
        Ok(meta) if meta.file_type().is_symlink() => Some(EntryKind::Link),
        Ok(meta) if meta.file_type().is_file() => match modified.old_mode {
            EntryKind::Blob | EntryKind::BlobExecutable => Some(modified.old_mode),
            _ => Some(EntryKind::Blob),
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => Some(modified.old_mode),
        _ => None,
    }
}

fn redact_blob_pair<'a>(
    old_raw: &'a [u8],
    new_raw: &'a [u8],
    redactor: Option<&Redactor>,
) -> (Cow<'a, [u8]>, Cow<'a, [u8]>) {
    let Some(redactor) = redactor else {
        return (Cow::Borrowed(old_raw), Cow::Borrowed(new_raw));
    };

    let old_text = String::from_utf8_lossy(old_raw);
    let new_text = String::from_utf8_lossy(new_raw);
    let old_redacted = redactor.redact(old_text.as_ref()).into_owned().into_bytes();
    let new_redacted = redactor.redact(new_text.as_ref()).into_owned().into_bytes();
    (Cow::Owned(old_redacted), Cow::Owned(new_redacted))
}

struct BoundedHunkCollector<'a> {
    header_old: String,
    header_new: String,
    header_emitted: bool,
    hunks: Vec<DiffHunk>,
    unified_text: &'a mut String,
    line_count: &'a mut usize,
    byte_len: &'a mut usize,
    max_lines: usize,
    max_bytes: usize,
    truncated: bool,
}

struct BoundedHunkOutcome {
    header_emitted: bool,
    hunks: Vec<DiffHunk>,
    truncated: bool,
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
}

impl ConsumeHunk for BoundedHunkCollector<'_> {
    type Out = BoundedHunkOutcome;

    fn consume_hunk(
        &mut self,
        header: HunkHeader,
        lines: &[(DiffLineKind, &[u8])],
    ) -> io::Result<()> {
        if self.truncated {
            return Ok(());
        }

        let hunk_header = header.to_string();
        let first_line = lines
            .first()
            .map(|&(kind, content)| format_diff_line(kind, content));
        let first_line_count = usize::from(first_line.is_some());
        let first_line_bytes = first_line
            .as_ref()
            .map_or(0, |line| line.len().saturating_add(1));

        if !self.header_emitted {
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
                self.truncated = true;
                return Ok(());
            }

            let old_hdr = self.header_old.clone();
            let new_hdr = self.header_new.clone();
            self.push_line(&old_hdr);
            self.push_line(&new_hdr);
            self.header_emitted = true;
        } else {
            let needed_lines = 1usize.saturating_add(first_line_count);
            let needed_bytes = hunk_header
                .len()
                .saturating_add(1)
                .saturating_add(first_line_bytes);
            if !self.can_fit(needed_lines, needed_bytes) {
                self.truncated = true;
                return Ok(());
            }
        }

        self.push_line(&hunk_header);

        let mut emitted_lines = Vec::with_capacity(lines.len());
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
                self.truncated = true;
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

        Ok(())
    }

    fn finish(self) -> Self::Out {
        BoundedHunkOutcome {
            header_emitted: self.header_emitted,
            hunks: self.hunks,
            truncated: self.truncated,
        }
    }
}

fn format_diff_line(kind: DiffLineKind, content: &[u8]) -> String {
    let text = String::from_utf8_lossy(content);
    let mut out = String::with_capacity(text.len().saturating_add(1));
    out.push(kind.to_prefix());
    for ch in text.chars() {
        if ch != '\r' && ch != '\n' {
            out.push(ch);
        }
    }
    out
}
