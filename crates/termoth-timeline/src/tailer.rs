use std::fmt;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::TimelineError;

/// Default maximum byte length of a single JSONL line before it is skipped (256 KiB).
pub const MAX_LINE_BYTES: usize = 256 * 1024;

/// Default maximum number of lines emitted by a single [`JsonlTailer::poll`] call.
pub const MAX_BATCH_LINES: usize = 512;

/// Default maximum number of bytes read from disk during a single [`JsonlTailer::poll`] call (2 MiB).
pub const MAX_READ_BYTES_PER_POLL: usize = 2 * 1024 * 1024;

/// Hard upper ceiling on configurable per-line byte limit (4 MiB).
const HARD_MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Hard upper ceiling on configurable per-poll line batch size.
const HARD_MAX_BATCH_LINES: usize = 4_096;

/// Hard upper ceiling on configurable per-poll disk read budget (16 MiB).
const HARD_MAX_READ_BYTES_PER_POLL: usize = 16 * 1024 * 1024;

/// Stack chunk size used for bounded streaming reads.
const READ_CHUNK_BYTES: usize = 8 * 1024;

/// Bounded reading limits for [`JsonlTailer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailerConfig {
    pub max_line_bytes: usize,
    pub max_batch_lines: usize,
    pub max_read_bytes_per_poll: usize,
}

impl Default for TailerConfig {
    fn default() -> Self {
        Self {
            max_line_bytes: MAX_LINE_BYTES,
            max_batch_lines: MAX_BATCH_LINES,
            max_read_bytes_per_poll: MAX_READ_BYTES_PER_POLL,
        }
    }
}

impl TailerConfig {
    /// Normalizes all bounds so zero limits cannot stall progress and hostile callers
    /// cannot raise memory ceilings past hard safety caps.
    #[must_use]
    pub fn normalized(self) -> Self {
        let max_line_bytes = self.max_line_bytes.clamp(1, HARD_MAX_LINE_BYTES);
        let max_batch_lines = self.max_batch_lines.clamp(1, HARD_MAX_BATCH_LINES);
        // Ensure a single poll budget can always observe a max-length line plus `\r\n`
        // so valid maximum-length lines never starve across polls.
        let min_read_budget = max_line_bytes
            .saturating_add(2)
            .min(HARD_MAX_READ_BYTES_PER_POLL);
        let max_read_bytes_per_poll = self
            .max_read_bytes_per_poll
            .clamp(min_read_budget, HARD_MAX_READ_BYTES_PER_POLL);
        Self {
            max_line_bytes,
            max_batch_lines,
            max_read_bytes_per_poll,
        }
    }
}

/// Platform-aware file identity used to detect log rotation and truncation.
///
/// On Unix, tracks `(dev, ino)` alongside byte length so same-size or larger rotated
/// replacements are detected immediately. On non-Unix platforms, tracks byte length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    pub dev: Option<u64>,
    pub ino: Option<u64>,
    pub len: u64,
}

impl FileIdentity {
    #[cfg(unix)]
    fn from_metadata(meta: &Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: Some(meta.dev()),
            ino: Some(meta.ino()),
            len: meta.len(),
        }
    }

    #[cfg(not(unix))]
    fn from_metadata(meta: &Metadata) -> Self {
        Self {
            dev: None,
            ino: None,
            len: meta.len(),
        }
    }

    fn same_inode(&self, other: &Self) -> bool {
        match (self.dev, self.ino, other.dev, other.ino) {
            (Some(ld), Some(li), Some(rd), Some(ri)) => ld == rd && li == ri,
            _ => true,
        }
    }
}

/// Non-fatal stream diagnostic emitted during [`JsonlTailer::poll`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TailDiagnostic {
    /// A single line exceeded [`TailerConfig::max_line_bytes`] and was skipped through its `\n`.
    SkippedOversizedLine { offset: u64, skipped_bytes: u64 },
}

/// A single newline-terminated line read by [`JsonlTailer`].
///
/// Raw log text is redacted in [`fmt::Debug`] output (printing only `byte_len`)
/// so structured logs never leak unredacted secrets from disk.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailLine {
    pub offset: u64,
    pub raw: String,
}

impl TailLine {
    /// Parses the raw JSONL line into a typed value using `serde_json`.
    pub fn parse_json<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_str(&self.raw)
    }

    /// Parses the raw JSONL line into a dynamic [`serde_json::Value`].
    pub fn parse_value(&self) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::from_str(&self.raw)
    }
}

impl fmt::Debug for TailLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TailLine")
            .field("offset", &self.offset)
            .field("byte_len", &self.raw.len())
            .finish()
    }
}

/// Bounded output batch returned by a single [`JsonlTailer::poll`] call.
#[derive(Clone, PartialEq, Eq)]
pub struct TailBatch {
    pub lines: Vec<TailLine>,
    pub diagnostics: Vec<TailDiagnostic>,
    pub byte_offset: u64,
    pub rotated: bool,
    pub has_more: bool,
}

impl TailBatch {
    fn empty(byte_offset: u64, rotated: bool) -> Self {
        Self {
            lines: Vec::new(),
            diagnostics: Vec::new(),
            byte_offset,
            rotated,
            has_more: false,
        }
    }
}

impl fmt::Debug for TailBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TailBatch")
            .field("line_count", &self.lines.len())
            .field("diagnostics", &self.diagnostics)
            .field("byte_offset", &self.byte_offset)
            .field("rotated", &self.rotated)
            .field("has_more", &self.has_more)
            .finish()
    }
}

/// Incremental, bounded byte-offset JSONL file tailer resilient against huge logs,
/// partial trailing writes, rotation/truncation, oversized single lines, and symlinks.
pub struct JsonlTailer {
    path: PathBuf,
    byte_offset: u64,
    file_identity: Option<FileIdentity>,
    config: TailerConfig,
    skipping_oversized_line: bool,
    oversized_line_start: u64,
    oversized_skipped_bytes: u64,
    missing_after_seen: bool,
}

impl fmt::Debug for JsonlTailer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonlTailer")
            .field("path_len", &self.path.as_os_str().len())
            .field("byte_offset", &self.byte_offset)
            .field("file_identity", &self.file_identity)
            .field("config", &self.config)
            .field("skipping_oversized_line", &self.skipping_oversized_line)
            .finish()
    }
}

impl JsonlTailer {
    /// Creates a new tailer starting at byte offset `0` with default safety bounds.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::with_config(path, TailerConfig::default())
    }

    /// Creates a new tailer starting at byte offset `0` with custom normalized bounds.
    #[must_use]
    pub fn with_config(path: impl Into<PathBuf>, config: TailerConfig) -> Self {
        Self::with_checkpoint(path, 0, None, config)
    }

    /// Creates a tailer restored from a persisted byte offset and optional file identity.
    #[must_use]
    pub fn with_checkpoint(
        path: impl Into<PathBuf>,
        byte_offset: u64,
        file_identity: Option<FileIdentity>,
        config: TailerConfig,
    ) -> Self {
        Self {
            path: path.into(),
            byte_offset,
            file_identity,
            config: config.normalized(),
            skipping_oversized_line: false,
            oversized_line_start: 0,
            oversized_skipped_bytes: 0,
            missing_after_seen: false,
        }
    }

    /// Returns the target JSONL file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the committed byte offset (never advancing past an incomplete trailing line).
    #[must_use]
    pub const fn byte_offset(&self) -> u64 {
        self.byte_offset
    }

    /// Returns the last observed file identity, if the file has been opened.
    #[must_use]
    pub const fn file_identity(&self) -> Option<FileIdentity> {
        self.file_identity
    }

    /// Returns the active normalized tailer bounds.
    #[must_use]
    pub const fn config(&self) -> TailerConfig {
        self.config
    }

    /// Resets the tailer back to byte offset `0` and clears file tracking state.
    pub fn reset(&mut self) {
        self.byte_offset = 0;
        self.file_identity = None;
        self.skipping_oversized_line = false;
        self.oversized_line_start = 0;
        self.oversized_skipped_bytes = 0;
        self.missing_after_seen = false;
    }

    /// Polls the target file once, reading at most `max_read_bytes_per_poll` bytes and
    /// emitting at most `max_batch_lines` newline-terminated lines.
    ///
    /// Returns an empty [`TailBatch`] without error when the target file does not yet exist.
    pub fn poll(&mut self) -> Result<TailBatch, TimelineError> {
        let mut file = match open_regular_file_safely(&self.path)? {
            Some(file) => file,
            None => {
                if self.file_identity.is_some() {
                    self.missing_after_seen = true;
                }
                return Ok(TailBatch::empty(self.byte_offset, false));
            }
        };

        let meta = file.metadata()?;
        verify_opened_regular_file(&meta)?;

        let current_identity = FileIdentity::from_metadata(&meta);
        let file_len = current_identity.len;
        let rotated = match self.file_identity {
            Some(prev) => {
                !prev.same_inode(&current_identity)
                    || file_len < self.byte_offset
                    || self.missing_after_seen
            }
            None => file_len < self.byte_offset,
        };

        if rotated {
            tracing::debug!(
                previous_offset = self.byte_offset,
                new_len = file_len,
                "JSONL tailer detected rotation or truncation; resetting offset to 0"
            );
            self.byte_offset = 0;
            self.skipping_oversized_line = false;
            self.oversized_line_start = 0;
            self.oversized_skipped_bytes = 0;
        }
        self.missing_after_seen = false;
        self.file_identity = Some(current_identity);

        if self.byte_offset >= file_len {
            return Ok(TailBatch::empty(self.byte_offset, rotated));
        }

        file.seek(SeekFrom::Start(self.byte_offset))?;

        let max_line = self.config.max_line_bytes;
        let max_batch = self.config.max_batch_lines;
        let mut read_budget = self.config.max_read_bytes_per_poll;

        let mut chunk_buf = [0u8; READ_CHUNK_BYTES];
        let mut pending_line: Vec<u8> = Vec::new();
        let mut line_start_offset = self.byte_offset;
        let mut stream_pos = self.byte_offset;
        let mut lines = Vec::new();
        let mut diagnostics = Vec::new();
        let mut hit_batch_limit = false;

        while read_budget > 0 && lines.len() < max_batch {
            let to_read = chunk_buf.len().min(read_budget);
            let Some(read_slice) = chunk_buf.get_mut(..to_read) else {
                break;
            };
            let n = match file.read(read_slice) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(TimelineError::Io(err)),
            };

            read_budget = read_budget.saturating_sub(n);
            let Some(chunk) = chunk_buf.get(..n) else {
                break;
            };
            let mut cursor = 0usize;

            while cursor < n {
                if lines.len() >= max_batch {
                    hit_batch_limit = true;
                    break;
                }

                let Some(rest) = chunk.get(cursor..) else {
                    break;
                };

                if self.skipping_oversized_line {
                    if let Some(rel_nl) = rest.iter().position(|&b| b == b'\n') {
                        let consumed = rel_nl.saturating_add(1);
                        self.oversized_skipped_bytes =
                            self.oversized_skipped_bytes.saturating_add(rel_nl as u64);
                        stream_pos = stream_pos.saturating_add(consumed as u64);
                        self.byte_offset = stream_pos;

                        let diag = TailDiagnostic::SkippedOversizedLine {
                            offset: self.oversized_line_start,
                            skipped_bytes: self.oversized_skipped_bytes,
                        };
                        tracing::warn!(
                            offset = self.oversized_line_start,
                            skipped_bytes = self.oversized_skipped_bytes,
                            max_line_bytes = max_line,
                            "skipped oversized JSONL line"
                        );
                        diagnostics.push(diag);

                        self.skipping_oversized_line = false;
                        self.oversized_line_start = 0;
                        self.oversized_skipped_bytes = 0;
                        line_start_offset = stream_pos;
                        cursor = cursor.saturating_add(consumed);
                    } else {
                        let remaining = rest.len();
                        self.oversized_skipped_bytes = self
                            .oversized_skipped_bytes
                            .saturating_add(remaining as u64);
                        stream_pos = stream_pos.saturating_add(remaining as u64);
                        self.byte_offset = stream_pos;
                        cursor = n;
                    }
                    continue;
                }

                if let Some(rel_nl) = rest.iter().position(|&b| b == b'\n') {
                    let Some(segment) = rest.get(..rel_nl) else {
                        break;
                    };
                    let total_line_bytes = pending_line.len().saturating_add(segment.len());
                    let consumed = rel_nl.saturating_add(1);
                    stream_pos = stream_pos.saturating_add(consumed as u64);
                    self.byte_offset = stream_pos;

                    let has_trailing_cr = segment.ends_with(b"\r")
                        || (segment.is_empty() && pending_line.ends_with(b"\r"));
                    let effective_len = if has_trailing_cr {
                        total_line_bytes.saturating_sub(1)
                    } else {
                        total_line_bytes
                    };

                    if effective_len > max_line {
                        pending_line.clear();
                        diagnostics.push(TailDiagnostic::SkippedOversizedLine {
                            offset: line_start_offset,
                            skipped_bytes: total_line_bytes as u64,
                        });
                        tracing::warn!(
                            offset = line_start_offset,
                            skipped_bytes = total_line_bytes,
                            max_line_bytes = max_line,
                            "skipped oversized JSONL line"
                        );
                    } else {
                        pending_line.extend_from_slice(segment);
                        if pending_line.ends_with(b"\r") {
                            pending_line.pop();
                        }
                        let raw = String::from_utf8_lossy(&pending_line).into_owned();
                        pending_line.clear();
                        lines.push(TailLine {
                            offset: line_start_offset,
                            raw,
                        });
                    }

                    line_start_offset = stream_pos;
                    cursor = cursor.saturating_add(consumed);
                } else {
                    let total_line_bytes = pending_line.len().saturating_add(rest.len());
                    stream_pos = stream_pos.saturating_add(rest.len() as u64);

                    // Allow one extra byte when the current tail ends in `\r` so a `\r\n`
                    // split across chunk boundaries does not falsely mark a max-len line oversized.
                    let overflow_threshold = if rest.ends_with(b"\r") {
                        max_line.saturating_add(1)
                    } else {
                        max_line
                    };

                    if total_line_bytes > overflow_threshold {
                        pending_line.clear();
                        self.skipping_oversized_line = true;
                        self.oversized_line_start = line_start_offset;
                        self.oversized_skipped_bytes = total_line_bytes as u64;
                        self.byte_offset = stream_pos;
                    } else {
                        // Incomplete trailing line: retain `self.byte_offset` at `line_start_offset`
                        // until a terminating `\n` arrives on a future poll.
                        pending_line.extend_from_slice(rest);
                    }
                    cursor = n;
                }
            }

            if hit_batch_limit {
                break;
            }
        }

        let hit_read_budget = read_budget == 0;
        let has_more = (hit_batch_limit || hit_read_budget || lines.len() >= max_batch)
            && self.byte_offset < file_len;

        Ok(TailBatch {
            lines,
            diagnostics,
            byte_offset: self.byte_offset,
            rotated,
            has_more,
        })
    }
}

#[cfg(unix)]
fn open_regular_file_safely(path: &Path) -> Result<Option<File>, TimelineError> {
    use std::os::unix::fs::OpenOptionsExt;

    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => Ok(Some(file)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
            tracing::warn!("refused to open symbolic link in JSONL tailer");
            Err(TimelineError::UnsafeFile {
                reason: "target path is a symbolic link",
            })
        }
        Err(err) => Err(TimelineError::Io(err)),
    }
}

#[cfg(windows)]
fn open_regular_file_safely(path: &Path) -> Result<Option<File>, TimelineError> {
    use std::os::windows::fs::OpenOptionsExt;

    // Open reparse points directly instead of following them so `fstat` catches symlinks/junctions.
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => Ok(Some(file)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(TimelineError::Io(err)),
    }
}

#[cfg(not(any(unix, windows)))]
fn open_regular_file_safely(path: &Path) -> Result<Option<File>, TimelineError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(TimelineError::UnsafeFile {
                reason: "target path is a symbolic link",
            });
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(TimelineError::Io(err)),
    }

    match OpenOptions::new().read(true).open(path) {
        Ok(file) => Ok(Some(file)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(TimelineError::Io(err)),
    }
}

#[cfg(windows)]
fn verify_opened_regular_file(meta: &Metadata) -> Result<(), TimelineError> {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || meta.file_type().is_symlink()
    {
        tracing::warn!("refused to tail reparse point or symbolic link");
        return Err(TimelineError::UnsafeFile {
            reason: "target path is a symbolic link or reparse point",
        });
    }
    if !meta.file_type().is_file() {
        tracing::warn!("refused to tail non-regular file");
        return Err(TimelineError::UnsafeFile {
            reason: "target is not a regular file",
        });
    }
    Ok(())
}

#[cfg(not(windows))]
fn verify_opened_regular_file(meta: &Metadata) -> Result<(), TimelineError> {
    if meta.file_type().is_symlink() {
        tracing::warn!("refused to tail symbolic link");
        return Err(TimelineError::UnsafeFile {
            reason: "target path is a symbolic link",
        });
    }
    if !meta.file_type().is_file() {
        tracing::warn!("refused to tail non-regular file");
        return Err(TimelineError::UnsafeFile {
            reason: "target is not a regular file",
        });
    }
    Ok(())
}
