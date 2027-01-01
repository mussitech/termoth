use std::borrow::Cow;
use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use termoth_redact::{Redactor, is_unsafe_invisible_or_control};

use crate::AdapterError;

/// Returns `true` for Unicode control characters, BiDi override/isolate characters,
/// Unicode format (`Cf`), line/paragraph separators (`U+2028`/`U+2029`), variation-selector,
/// tag, and default-ignorable invisible filler characters.
pub(crate) fn is_disallowed_control(ch: char) -> bool {
    is_unsafe_invisible_or_control(ch) || matches!(ch, '\u{2028}' | '\u{2029}')
}

fn reject_parent_dir_and_control_bytes(path: &Path) -> Result<(), AdapterError> {
    if path
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
    {
        return Err(AdapterError::UnsafePath {
            reason: "path must not contain '..' traversal segments",
        });
    }

    if let Some(raw) = path.to_str() {
        if raw.chars().any(is_disallowed_control) {
            return Err(AdapterError::UnsafePath {
                reason: "path must not contain NUL or control characters",
            });
        }
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;

            if path
                .as_os_str()
                .as_bytes()
                .iter()
                .any(|&b| b == 0 || b.is_ascii_control())
            {
                return Err(AdapterError::UnsafePath {
                    reason: "path must not contain NUL or control bytes",
                });
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;

            if path
                .as_os_str()
                .encode_wide()
                .any(|unit| unit == 0 || unit < 0x20 || unit == 0x7F)
            {
                return Err(AdapterError::UnsafePath {
                    reason: "path must not contain NUL or control units",
                });
            }
        }
    }

    Ok(())
}

/// Validates that `path` is an absolute path on a local filesystem (rejecting
/// relative paths, missing file names, `..` traversal, control bytes, and Windows
/// UNC/device prefixes).
pub(crate) fn validate_absolute_local_path(path: &Path) -> Result<(), AdapterError> {
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        return Err(AdapterError::UnsafePath {
            reason: "path must include a non-empty file name",
        });
    }
    if !path.is_absolute() {
        return Err(AdapterError::UnsafePath {
            reason: "path must be absolute",
        });
    }
    reject_parent_dir_and_control_bytes(path)?;
    #[cfg(windows)]
    {
        use std::path::Prefix;

        if let Some(raw) = path.to_str()
            && (raw.starts_with(r"\\") || raw.starts_with("//"))
        {
            return Err(AdapterError::UnsafePath {
                reason: "UNC and device paths are not permitted",
            });
        }
        let is_local_disk = matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        );
        if !is_local_disk {
            return Err(AdapterError::UnsafePath {
                reason: "path must reside on a local disk",
            });
        }
    }
    Ok(())
}

/// Validates that `dir` is an absolute local directory path (without requiring it to exist).
pub(crate) fn validate_absolute_local_dir_path(dir: &Path) -> Result<(), AdapterError> {
    if dir.as_os_str().is_empty() || !dir.is_absolute() {
        return Err(AdapterError::UnsafePath {
            reason: "directory path must be absolute",
        });
    }
    reject_parent_dir_and_control_bytes(dir)?;
    #[cfg(windows)]
    {
        use std::path::Prefix;

        if let Some(raw) = dir.to_str()
            && (raw.starts_with(r"\\") || raw.starts_with("//"))
        {
            return Err(AdapterError::UnsafePath {
                reason: "UNC and device paths are not permitted",
            });
        }
        let is_local_disk = matches!(
            dir.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        );
        if !is_local_disk {
            return Err(AdapterError::UnsafePath {
                reason: "directory path must reside on a local disk",
            });
        }
    }
    Ok(())
}

#[cfg(windows)]
fn is_reparse_point(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &Metadata) -> bool {
    false
}

/// Verifies `path` exists as a regular non-symlink file (and non-reparse-point on Windows).
pub(crate) fn validate_regular_file_not_symlink(path: &Path) -> Result<Metadata, AdapterError> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || is_reparse_point(&meta) {
        return Err(AdapterError::UnsafePath {
            reason: "symlinks and reparse points are not permitted",
        });
    }
    if !meta.file_type().is_file() {
        return Err(AdapterError::UnsafePath {
            reason: "path is not a regular file",
        });
    }
    Ok(meta)
}

/// Verifies `dir` exists as a real non-symlink directory (and non-reparse-point on Windows).
pub(crate) fn validate_real_dir_not_symlink(dir: &Path) -> Result<Metadata, AdapterError> {
    // A trailing separator or `/.` would make the lookup follow a link. Windows looks up `dir` as
    // given, since without the separator `ws \` would name `ws`; a link spelled with one is not
    // proven to be refused there.
    #[cfg(unix)]
    let dir = dir.components().as_path();
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || is_reparse_point(&meta) {
        return Err(AdapterError::UnsafePath {
            reason: "symlinks and reparse points are not permitted",
        });
    }
    if !meta.file_type().is_dir() {
        return Err(AdapterError::UnsafePath {
            reason: "path is not a directory",
        });
    }
    Ok(meta)
}

/// Validates that `dir` is an absolute local path resolving to a real non-symlink directory
/// (rejecting `..` traversal, control characters, UNC/device paths, Unix symlinks, and
/// Windows NTFS reparse points).
pub fn validate_real_directory(dir: &Path) -> Result<(), AdapterError> {
    validate_absolute_local_dir_path(dir)?;
    let _ = validate_real_dir_not_symlink(dir)?;
    Ok(())
}

/// Whether a component ends in a dot or a space. Win32 drops them, so without the `\\?\` prefix
/// such a path would open a different directory.
pub(crate) fn has_trailing_dot_or_space(path: &Path) -> bool {
    path.components().any(|part| {
        matches!(part, Component::Normal(name)
            if matches!(name.as_encoded_bytes().last(), Some(b'.' | b' ')))
    })
}

/// The directory `root` names, following links, so that everything under it can be checked as
/// under any other real directory.
pub(crate) fn resolve_root_directory(root: &Path) -> Result<PathBuf, AdapterError> {
    validate_absolute_local_dir_path(root)?;
    let resolved = fs::canonicalize(root)?;
    // Windows resolves to a `\\?\C:\` path, which the checks would take for a network one.
    #[cfg(windows)]
    let resolved = match resolved.to_str().and_then(|raw| raw.strip_prefix(r"\\?\")) {
        Some(plain) if plain.as_bytes().get(1) == Some(&b':') => PathBuf::from(plain),
        _ => resolved,
    };
    if cfg!(windows) && has_trailing_dot_or_space(&resolved) {
        return Err(AdapterError::UnsafePath {
            reason: "directory names must not end in a dot or a space",
        });
    }
    validate_real_directory(&resolved)?;
    Ok(resolved)
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct UnixFileIdentity {
    pub(crate) dev: u64,
    pub(crate) ino: u64,
}

#[cfg(unix)]
pub(crate) fn unix_file_identity(meta: &Metadata) -> UnixFileIdentity {
    use std::os::unix::fs::MetadataExt;

    UnixFileIdentity {
        dev: meta.dev(),
        ino: meta.ino(),
    }
}

/// Names one file however its path is spelled: a case-insensitive disk opens `A.md` and `a.md`
/// as the same file, a case-sensitive one does not.
#[cfg(unix)]
pub(crate) type FileKey = UnixFileIdentity;

/// The resolved path, which Windows returns in the casing stored on disk.
#[cfg(not(unix))]
pub(crate) type FileKey = PathBuf;

fn file_key(path: &Path, meta: &Metadata) -> Result<FileKey, AdapterError> {
    #[cfg(unix)]
    {
        let _ = path;
        Ok(unix_file_identity(meta))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        Ok(fs::canonicalize(path)?)
    }
}

fn open_readonly_no_follow(path: &Path) -> Result<File, AdapterError> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }

    opts.open(path).map_err(|err| {
        #[cfg(unix)]
        if err.raw_os_error() == Some(libc::ELOOP) {
            return AdapterError::UnsafePath {
                reason: "symlinks and reparse points are not permitted",
            };
        }
        AdapterError::Io(err)
    })
}

/// Opens an existing regular non-symlink, non-reparse file without following symlinks
/// or blocking on FIFOs, verifying handle metadata and Unix `(dev, ino)` consistency.
pub(crate) fn open_verified_regular_file(path: &Path) -> Result<(File, Metadata), AdapterError> {
    let pre_meta = validate_regular_file_not_symlink(path)?;
    let file = open_readonly_no_follow(path)?;
    let open_meta = file.metadata()?;

    if open_meta.file_type().is_symlink() || is_reparse_point(&open_meta) {
        return Err(AdapterError::UnsafePath {
            reason: "symlinks and reparse points are not permitted",
        });
    }
    if !open_meta.is_file() {
        return Err(AdapterError::UnsafePath {
            reason: "opened path is not a regular file",
        });
    }

    #[cfg(unix)]
    if unix_file_identity(&open_meta) != unix_file_identity(&pre_meta) {
        return Err(AdapterError::UnsafePath {
            reason: "file changed concurrently while opening",
        });
    }

    #[cfg(not(unix))]
    let _ = pre_meta;

    Ok((file, open_meta))
}

/// Reads a regular non-symlink UTF-8 file strictly bounded to `max_bytes`.
pub(crate) fn read_bounded_utf8_file(
    path: &Path,
    max_bytes: usize,
) -> Result<String, AdapterError> {
    let (file, open_meta) = open_verified_regular_file(path)?;
    read_open_utf8_file(file, &open_meta, max_bytes, &mut 0)
}

fn read_open_utf8_file(
    file: File,
    open_meta: &Metadata,
    max_bytes: usize,
    spent: &mut usize,
) -> Result<String, AdapterError> {
    let max_u64 = max_bytes as u64;
    if open_meta.len() > max_u64 {
        return Err(AdapterError::FileTooLarge {
            actual: open_meta.len(),
            max: max_bytes,
        });
    }

    let initial_cap = usize::try_from(open_meta.len()).unwrap_or(0).min(max_bytes);
    let mut buf = Vec::with_capacity(initial_cap);
    let read_limit = max_u64.saturating_add(1);
    let read = file.take(read_limit).read_to_end(&mut buf);
    *spent = spent.saturating_add(buf.len());
    read?;
    if buf.len() > max_bytes {
        return Err(AdapterError::FileTooLarge {
            actual: buf.len() as u64,
            max: max_bytes,
        });
    }

    String::from_utf8(buf)
        .map_err(|_| AdapterError::Io(std::io::Error::new(ErrorKind::InvalidData, "invalid UTF-8")))
}

/// Joins `relative` onto `root`, requiring the root and every directory on the way to be a real
/// directory, so no symlink can lead the path outside `root`.
fn checked_path_under(root: &Path, relative: &Path) -> Result<PathBuf, AdapterError> {
    validate_real_directory(root)?;
    let mut path = root.to_path_buf();
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(AdapterError::UnsafePath {
                reason: "path must stay inside its root",
            });
        };
        path.push(name);
        if parts.peek().is_some() {
            validate_real_dir_not_symlink(&path)?;
        }
    }
    Ok(path)
}

/// Identity and size of the regular file at `relative` under `root`, without opening it.
pub(crate) fn stat_file_under(
    root: &Path,
    relative: &Path,
) -> Result<(FileKey, u64), AdapterError> {
    let path = checked_path_under(root, relative)?;
    let meta = validate_regular_file_not_symlink(&path)?;
    Ok((file_key(&path, &meta)?, meta.len()))
}

/// [`read_bounded_utf8_file`] for a path that must stay under `root`, checked at read time.
/// `spent` grows by every byte read, also when the result is an error.
///
/// Unix also refuses hard-linked files, since they can name a file outside the root, and compares
/// the file identity after the read. Windows only repeats the link and reparse-point checks after
/// the read: hard links are accepted there, and a directory swapped for a link and back during the
/// read goes unnoticed.
pub(crate) fn read_bounded_utf8_file_under(
    root: &Path,
    relative: &Path,
    max_bytes: usize,
    spent: &mut usize,
) -> Result<String, AdapterError> {
    let path = checked_path_under(root, relative)?;
    let (file, open_meta) = open_verified_regular_file(&path)?;
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&open_meta) > 1 {
        return Err(AdapterError::UnsafePath {
            reason: "hard-linked files are not permitted",
        });
    }
    let content = read_open_utf8_file(file, &open_meta, max_bytes, spent)?;
    // A directory swapped for a symlink between the check and the open is caught here: the
    // symlink-free path must still name the file that was read.
    checked_path_under(root, relative)?;
    let after = validate_regular_file_not_symlink(&path)?;
    #[cfg(unix)]
    if unix_file_identity(&after) != unix_file_identity(&open_meta) {
        return Err(AdapterError::UnsafePath {
            reason: "file changed concurrently while reading",
        });
    }
    #[cfg(not(unix))]
    let _ = after;
    Ok(content)
}

/// Truncates `input` safely to at most `max_bytes` on a valid UTF-8 character boundary.
pub(crate) fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let end = input.floor_char_boundary(max_bytes);
    input.get(..end).unwrap_or("")
}

/// Collapses whitespace into single spaces and strips disallowed control, BiDi, format,
/// variation-selector, tag, and invisible filler characters.
pub(crate) fn sanitize_single_line(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(256));
    let mut pending_space = false;
    for ch in input.chars() {
        if is_disallowed_control(ch) && ch != '\n' && ch != '\t' {
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

/// Redacts `raw` across ANSI CSI/OSC/DCS/APC/PM/SOS escape-stripped, line-normalized, and
/// boundary-normalized views via `termoth-redact`'s linear-time span-union engine.
///
/// When `preserve_newlines` is `true`, delegates to
/// [`Redactor::redact_and_sanitize_preserving_lf`] so exact literal `\n` counts are preserved
/// across unredacted and redacted spans without turning bare `\r`/`U+0085`/`U+2028`/`U+2029`
/// into extra output lines.
pub(crate) fn redact_multiline_clean<'a>(
    raw: &'a str,
    redactor: &Redactor,
    preserve_newlines: bool,
) -> Cow<'a, str> {
    if preserve_newlines {
        redactor.redact_and_sanitize_preserving_lf(raw)
    } else {
        Cow::Owned(redactor.redact_and_sanitize(raw, false, usize::MAX))
    }
}

/// Redacts `raw` via `termoth-redact`'s escape-aware multi-pass span-union engine and collapses
/// whitespace into a clean, trimmed single line without truncating.
pub(crate) fn redact_single_line_unbounded(raw: &str, redactor: &Redactor) -> String {
    let sanitized = redactor.redact_and_sanitize(raw, true, usize::MAX);
    sanitize_single_line(&sanitized)
}

/// Redacts `raw` via `termoth-redact`'s escape-aware multi-pass span-union engine, collapses
/// whitespace into a clean, trimmed single line, and bounds the result to `max_bytes`.
pub(crate) fn redact_single_line(raw: &str, redactor: &Redactor, max_bytes: usize) -> String {
    let final_text = redact_single_line_unbounded(raw, redactor);
    truncate_utf8(&final_text, max_bytes).to_owned()
}

/// Redacts `raw` via `termoth-redact`'s escape-aware multi-pass span-union engine (preserving
/// `\n` and `\t` while stripping ANSI escapes and disallowed controls/BiDi/invisibles), trims
/// surrounding whitespace, and bounds the result to `max_bytes`.
pub(crate) fn redact_text_bounded(raw: &str, redactor: &Redactor, max_bytes: usize) -> String {
    let clean = redactor.redact_and_sanitize(raw, false, usize::MAX);
    truncate_utf8(clean.trim(), max_bytes).to_owned()
}

/// Parses an epoch millisecond/second value or ISO-8601 UTC/offset timestamp into epoch ms.
pub(crate) fn parse_timestamp_ms(value: Option<&serde_json::Value>) -> u64 {
    let Some(val) = value else {
        return 0;
    };
    if let Some(num) = val.as_u64() {
        return normalize_epoch_num(num);
    }
    if let Some(num) = val.as_i64() {
        return u64::try_from(num).map_or(0, normalize_epoch_num);
    }
    if let Some(num) = val.as_f64() {
        if num.is_finite() && num >= 0.0 {
            let secs_or_ms = num as u64;
            return if secs_or_ms < 10_000_000_000 {
                (num * 1000.0) as u64
            } else {
                secs_or_ms
            };
        }
        return 0;
    }
    if let Some(text) = val.as_str() {
        let trimmed = text.trim();
        if !trimmed.is_empty()
            && trimmed.bytes().all(|b| b.is_ascii_digit())
            && let Ok(num) = trimmed.parse::<u64>()
        {
            return normalize_epoch_num(num);
        }
        return parse_iso8601_to_ms(trimmed).unwrap_or(0);
    }
    0
}

const fn normalize_epoch_num(raw: u64) -> u64 {
    // Timestamps below 10^10 are Unix seconds (valid until year 2286); convert to ms.
    if raw > 0 && raw < 10_000_000_000 {
        raw.saturating_mul(1000)
    } else {
        raw
    }
}

fn parse_ascii_digits_u32(slice: &str) -> Option<u32> {
    if slice.is_empty() || !slice.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    slice.parse().ok()
}

fn parse_ascii_digits_i64(slice: &str) -> Option<i64> {
    if slice.is_empty() || !slice.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    slice.parse().ok()
}

const fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

const fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Minimal pure-Rust ISO-8601 parser (`YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM]`) returning epoch ms.
fn parse_iso8601_to_ms(input: &str) -> Option<u64> {
    let bytes = input.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let sep = *bytes.get(10)?;
    if *bytes.get(4)? != b'-'
        || *bytes.get(7)? != b'-'
        || (sep != b'T' && sep != b't' && sep != b' ')
        || *bytes.get(13)? != b':'
        || *bytes.get(16)? != b':'
    {
        return None;
    }

    let year = parse_ascii_digits_i64(input.get(0..4)?)?;
    let month = parse_ascii_digits_u32(input.get(5..7)?)?;
    let day = parse_ascii_digits_u32(input.get(8..10)?)?;
    let hour = parse_ascii_digits_u32(input.get(11..13)?)?;
    let minute = parse_ascii_digits_u32(input.get(14..16)?)?;
    let second = parse_ascii_digits_u32(input.get(17..19)?)?;

    let max_day = days_in_month(year, month);
    if max_day == 0 || day == 0 || day > max_day || hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    let mut rest = input.get(19..)?;
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len == 0 {
            return None;
        }
        let frac = after_dot.get(..digits_len)?;
        let mut scaled = 0i64;
        for idx in 0..3 {
            let digit = frac
                .as_bytes()
                .get(idx)
                .map_or(0, |b| i64::from(b.saturating_sub(b'0')));
            scaled = scaled * 10 + digit;
        }
        millis = scaled;
        rest = after_dot.get(digits_len..)?;
    }

    let offset_secs: i64 = if rest.is_empty() || rest == "Z" || rest == "z" {
        0
    } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign = if rest.starts_with('+') { 1i64 } else { -1i64 };
        if rest.as_bytes().get(3) != Some(&b':') {
            return None;
        }
        let off_h = parse_ascii_digits_i64(rest.get(1..3)?)?;
        let off_m = parse_ascii_digits_i64(rest.get(4..6)?)?;
        if off_h > 23 || off_m > 59 {
            return None;
        }
        sign * (off_h * 3600 + off_m * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second.min(59)))?
        .checked_sub(offset_secs)?;
    let total_ms = secs.checked_mul(1000)?.checked_add(millis)?;
    u64::try_from(total_ms).ok()
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + (day as i64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
