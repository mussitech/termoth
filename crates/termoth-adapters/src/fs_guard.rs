use std::borrow::Cow;
use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path};

use termoth_redact::{RedactionFinding, Redactor};

use crate::AdapterError;

/// Returns `true` for Unicode control characters, BiDi override/isolate characters,
/// Unicode format (`Cf`), variation-selector, tag, and default-ignorable invisible
/// filler characters.
pub(crate) fn is_disallowed_control(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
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

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

fn apply_findings_preserving_newlines<'a>(
    input: &'a str,
    findings: &[RedactionFinding],
) -> Cow<'a, str> {
    if findings.is_empty() {
        return Cow::Borrowed(input);
    }

    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    for finding in findings {
        let start = finding.byte_range.start;
        let end = finding.byte_range.end;
        if start < cursor || end > input.len() || start >= end {
            continue;
        }
        let Some(span) = input.get(start..end) else {
            continue;
        };
        if let Some(prefix) = input.get(cursor..start) {
            out.push_str(prefix);
        }
        out.push_str("[REDACTED:");
        out.push_str(&finding.kind);
        out.push(':');
        out.push_str(&finding.hash_prefix);
        out.push(']');
        let newline_count = span.bytes().filter(|&b| b == b'\n').count();
        for _ in 0..newline_count {
            out.push('\n');
        }
        cursor = end;
    }
    if let Some(tail) = input.get(cursor..) {
        out.push_str(tail);
    }
    Cow::Owned(out)
}

fn advance_to_nl_offset(
    chars: &mut std::str::Chars<'_>,
    nl_pos: &mut usize,
    base_pos: &mut usize,
    target_nl: usize,
) -> Option<usize> {
    while *nl_pos < target_nl {
        let ch = chars.next()?;
        let base_step = ch.len_utf8();
        let nl_step = if matches!(ch, '\u{2028}' | '\u{2029}') {
            1
        } else {
            base_step
        };
        *nl_pos += nl_step;
        *base_pos += base_step;
    }
    (*nl_pos == target_nl).then_some(*base_pos)
}

fn apply_line_sep_findings(
    base: &str,
    with_nl_len: usize,
    findings: &[RedactionFinding],
    preserve_newlines: bool,
) -> String {
    let mut out = String::with_capacity(base.len());
    let mut chars = base.chars();
    let mut nl_pos = 0usize;
    let mut base_pos = 0usize;
    let mut cursor = 0usize;

    for finding in findings {
        let start = finding.byte_range.start;
        let end = finding.byte_range.end;
        if start < nl_pos || end > with_nl_len || start >= end {
            continue;
        }
        let Some(base_start) = advance_to_nl_offset(&mut chars, &mut nl_pos, &mut base_pos, start)
        else {
            break;
        };
        let Some(base_end) = advance_to_nl_offset(&mut chars, &mut nl_pos, &mut base_pos, end)
        else {
            break;
        };
        if base_start < cursor || base_start >= base_end {
            continue;
        }
        let Some(span) = base.get(base_start..base_end) else {
            continue;
        };
        if let Some(prefix) = base.get(cursor..base_start) {
            out.push_str(prefix);
        }
        out.push_str("[REDACTED:");
        out.push_str(&finding.kind);
        out.push(':');
        out.push_str(&finding.hash_prefix);
        out.push(']');
        if preserve_newlines {
            let newline_count = span.bytes().filter(|&b| b == b'\n').count();
            for _ in 0..newline_count {
                out.push('\n');
            }
        }
        cursor = base_end;
    }
    if let Some(tail) = base.get(cursor..) {
        out.push_str(tail);
    }
    out
}

/// Runs raw redaction, then strips disallowed invisible/control characters while preserving
/// `\n` and `\t` (running an intermediate collapsed pass with `U+2028`/`U+2029` normalized
/// to `\n` before deleting them so both Unicode-line-separated multiline secrets and
/// intra-token `U+2028`/`U+2029` splits are caught).
///
/// When `preserve_newlines` is `true`, each redacted span emits the exact count of `\n`
/// bytes it covered so caller 1-based line numbers remain accurate.
pub(crate) fn redact_multiline_clean<'a>(
    raw: &'a str,
    redactor: &Redactor,
    preserve_newlines: bool,
) -> Cow<'a, str> {
    let pass1 = {
        let report = redactor.redact_with_report(raw);
        if report.findings.is_empty() {
            Cow::Borrowed(raw)
        } else if preserve_newlines {
            apply_findings_preserving_newlines(raw, &report.findings)
        } else {
            report.text
        }
    };

    let mut has_other_invisible = false;
    let mut has_line_sep = false;
    for ch in pass1.chars() {
        if matches!(ch, '\u{2028}' | '\u{2029}') {
            has_line_sep = true;
        } else if is_disallowed_control(ch) && ch != '\n' && ch != '\t' {
            has_other_invisible = true;
        }
    }

    let base_owned = if has_other_invisible {
        let mut out = String::with_capacity(pass1.len());
        for ch in pass1.chars() {
            if is_disallowed_control(ch) && !matches!(ch, '\n' | '\t' | '\u{2028}' | '\u{2029}') {
                continue;
            }
            out.push(ch);
        }
        Some(out)
    } else {
        None
    };

    let stripped_owned = if has_line_sep {
        let base = base_owned.as_deref().unwrap_or(pass1.as_ref());
        let mut with_nl = String::with_capacity(base.len());
        for ch in base.chars() {
            if matches!(ch, '\u{2028}' | '\u{2029}') {
                with_nl.push('\n');
            } else {
                with_nl.push(ch);
            }
        }
        let after_ls_owned = {
            let ls_report = redactor.redact_collapsed_with_report(&with_nl);
            if ls_report.findings.is_empty() {
                None
            } else {
                Some(apply_line_sep_findings(
                    base,
                    with_nl.len(),
                    &ls_report.findings,
                    preserve_newlines,
                ))
            }
        };
        let src = after_ls_owned.as_deref().unwrap_or(base);
        let mut no_ls = String::with_capacity(src.len());
        for ch in src.chars() {
            if !matches!(ch, '\u{2028}' | '\u{2029}') {
                no_ls.push(ch);
            }
        }
        Some(no_ls)
    } else {
        base_owned
    };

    let pass2_input = stripped_owned.as_deref().unwrap_or(pass1.as_ref());
    let pass2_owned = {
        let report = redactor.redact_collapsed_with_report(pass2_input);
        if report.findings.is_empty() {
            None
        } else if preserve_newlines {
            Some(apply_findings_preserving_newlines(pass2_input, &report.findings).into_owned())
        } else {
            Some(report.text.into_owned())
        }
    };

    if let Some(redacted) = pass2_owned {
        Cow::Owned(redacted)
    } else if let Some(stripped) = stripped_owned {
        Cow::Owned(stripped)
    } else {
        pass1
    }
}

/// Redacts `raw` first (catching multiline secrets such as PEM blocks), strips disallowed
/// invisible/control characters while preserving `\n`/`\t` and runs collapsed redaction
/// (catching invisible-char-split and `U+2028`/`U+2029`-split multiline secrets before
/// newlines collapse into spaces), then normalizes into a single line and runs a final
/// collapsed redaction pass.
pub(crate) fn redact_single_line_unbounded(raw: &str, redactor: &Redactor) -> String {
    let multiline_clean = redact_multiline_clean(raw, redactor, false);
    let clean = sanitize_single_line(multiline_clean.as_ref());
    redactor
        .redact_collapsed_with_report(&clean)
        .text
        .into_owned()
}

/// Redacts `raw` first (catching multiline secrets such as PEM blocks), normalizes into a
/// control-, BiDi-, and zero-width-free single line, re-runs collapsed redaction to catch
/// control-char-split secrets, and bounds the result to `max_bytes`.
pub(crate) fn redact_single_line(raw: &str, redactor: &Redactor, max_bytes: usize) -> String {
    let final_text = redact_single_line_unbounded(raw, redactor);
    truncate_utf8(&final_text, max_bytes).to_owned()
}

/// Redacts `raw` first, strips disallowed control/BiDi characters (preserving `\n` and `\t`),
/// re-runs collapsed redaction to catch control-char-split secrets, and bounds to `max_bytes`.
pub(crate) fn redact_text_bounded(raw: &str, redactor: &Redactor, max_bytes: usize) -> String {
    let clean = redact_multiline_clean(raw, redactor, false);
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
