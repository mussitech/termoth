use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read};
use std::path::Path;

use termoth_redact::Redactor;

use crate::AdapterError;

/// Validates that `path` is an absolute path on a local filesystem (rejecting
/// relative paths, missing file names, and Windows UNC/device prefixes).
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
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};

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
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};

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

/// Reads a regular non-symlink UTF-8 file strictly bounded to `max_bytes`.
pub(crate) fn read_bounded_utf8_file(
    path: &Path,
    max_bytes: usize,
) -> Result<String, AdapterError> {
    let pre_meta = validate_regular_file_not_symlink(path)?;
    let max_u64 = max_bytes as u64;
    if pre_meta.len() > max_u64 {
        return Err(AdapterError::FileTooLarge {
            actual: pre_meta.len(),
            max: max_bytes,
        });
    }

    let file = File::open(path)?;
    let open_meta = file.metadata()?;
    if !open_meta.file_type().is_file() || is_reparse_point(&open_meta) {
        return Err(AdapterError::UnsafePath {
            reason: "opened path is not a regular file",
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if open_meta.ino() != pre_meta.ino() || open_meta.dev() != pre_meta.dev() {
            return Err(AdapterError::UnsafePath {
                reason: "file changed concurrently while opening",
            });
        }
    }
    if open_meta.len() > max_u64 {
        return Err(AdapterError::FileTooLarge {
            actual: open_meta.len(),
            max: max_bytes,
        });
    }

    let initial_cap = usize::try_from(open_meta.len()).unwrap_or(0).min(max_bytes);
    let mut buf = Vec::with_capacity(initial_cap);
    let read_limit = max_u64.saturating_add(1);
    file.take(read_limit).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(AdapterError::FileTooLarge {
            actual: buf.len() as u64,
            max: max_bytes,
        });
    }

    String::from_utf8(buf)
        .map_err(|_| AdapterError::Io(std::io::Error::new(ErrorKind::InvalidData, "invalid UTF-8")))
}

/// Truncates `input` safely to at most `max_bytes` on a valid UTF-8 character boundary.
pub(crate) fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let end = input.floor_char_boundary(max_bytes);
    input.get(..end).unwrap_or("")
}

/// Collapses whitespace into single spaces and strips ASCII control bytes.
pub(crate) fn sanitize_single_line(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(256));
    let mut pending_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if ch.is_control() {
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

/// Redacts `raw` first (so truncation can never split a secret past regex detection),
/// normalizes into a control-char-free single line, and bounds to `max_bytes`.
pub(crate) fn redact_single_line(raw: &str, redactor: &Redactor, max_bytes: usize) -> String {
    let redacted = redactor.redact(raw);
    let clean = sanitize_single_line(redacted.as_ref());
    truncate_utf8(&clean, max_bytes).to_owned()
}

/// Redacts `raw` first, strips non-newline control bytes, and bounds to `max_bytes`.
pub(crate) fn redact_text_bounded(raw: &str, redactor: &Redactor, max_bytes: usize) -> String {
    let redacted = redactor.redact(raw);
    let mut clean = String::with_capacity(redacted.len().min(max_bytes));
    for ch in redacted.chars() {
        if ch.is_control() && ch != '\n' && ch != '\t' {
            continue;
        }
        clean.push(ch);
    }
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
        if let Ok(num) = trimmed.parse::<u64>() {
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

    let year: i64 = input.get(0..4)?.parse().ok()?;
    let month: u32 = input.get(5..7)?.parse().ok()?;
    let day: u32 = input.get(8..10)?.parse().ok()?;
    let hour: u32 = input.get(11..13)?.parse().ok()?;
    let minute: u32 = input.get(14..16)?.parse().ok()?;
    let second: u32 = input.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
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
        let off_h: i64 = rest.get(1..3)?.parse().ok()?;
        let off_m: i64 = rest.get(4..6)?.parse().ok()?;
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
