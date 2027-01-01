//! Refuses staged files that still carry a local build path.

use super::*;

/// `/` or a bare drive such as `C:`: as a needle or a remap source it would match everything.
pub(super) fn is_bare_root(path: &str) -> bool {
    let path = path.trim_end_matches(['/', '\\']);
    path.is_empty() || (path.len() == 2 && path.ends_with(':'))
}

/// One spelling for comparison: `/` for every separator (doubled ones collapsed) and, because
/// Windows paths are case-insensitive, lower case on Windows.
fn fold(bytes: &[u8]) -> Vec<u8> {
    let mut folded = Vec::with_capacity(bytes.len());
    for &byte in bytes {
        let byte = match byte {
            b'\\' => b'/',
            other if cfg!(windows) => other.to_ascii_lowercase(),
            other => other,
        };
        if byte != b'/' || folded.last() != Some(&b'/') {
            folded.push(byte);
        }
    }
    folded
}

/// Decodes UTF-16LE starting `skip` bytes in, as wide Windows strings are stored.
fn narrow(bytes: &[u8], skip: usize) -> Vec<u8> {
    let units: Vec<u16> = bytes
        .get(skip..)
        .unwrap_or_default()
        .chunks_exact(2)
        .filter_map(|pair| <[u8; 2]>::try_from(pair).ok())
        .map(u16::from_le_bytes)
        .collect();
    String::from_utf16_lossy(&units).into_bytes()
}

fn is_name_byte(byte: &u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
}

#[derive(Debug)]
struct Needle {
    bytes: Vec<u8>,
    /// A one-component path such as `/root` is also a common tail of unrelated paths, so the byte
    /// before it must not continue a name. Longer paths start at their own separator: binaries
    /// store strings back to back, and requiring more would hide real leaks.
    check_start: bool,
}

impl Needle {
    fn new(prefix: &str) -> Option<Self> {
        if is_bare_root(prefix) {
            return None;
        }
        let mut bytes = fold(prefix.as_bytes());
        if bytes.last() == Some(&b'/') {
            bytes.pop();
        }
        let after_drive = match bytes.get(1) {
            Some(b':') => bytes.get(2..).unwrap_or_default(),
            _ => bytes.as_slice(),
        };
        let components = after_drive
            .split(|byte| *byte == b'/')
            .filter(|part| !part.is_empty())
            .count();
        Some(Self {
            check_start: components < 2,
            bytes,
        })
    }

    fn matches_at(&self, haystack: &[u8], at: usize) -> bool {
        let starts = haystack
            .get(at..)
            .is_some_and(|rest| rest.starts_with(&self.bytes));
        let ends = !haystack
            .get(at + self.bytes.len())
            .is_some_and(is_name_byte);
        let begins = !self.check_start
            || !at
                .checked_sub(1)
                .and_then(|before| haystack.get(before))
                .is_some_and(is_name_byte);
        starts && ends && begins
    }
}

/// Fails if any file below `tree` contains one of `prefixes` as a path, in 8-bit or UTF-16LE
/// text. Errors name files, never values.
pub(super) fn scan_for_prefixes(tree: &Path, prefixes: &[String]) -> Result<(), Box<dyn Error>> {
    let needles: Vec<Needle> = prefixes
        .iter()
        .filter_map(|prefix| Needle::new(prefix))
        .collect();
    let mut first_bytes = [false; 256];
    for first in needles.iter().filter_map(|needle| needle.bytes.first()) {
        first_bytes[usize::from(*first)] = true;
    }
    let found = |text: Vec<u8>| {
        let text = fold(&text);
        text.iter().enumerate().any(|(at, byte)| {
            first_bytes[usize::from(*byte)]
                && needles.iter().any(|needle| needle.matches_at(&text, at))
        })
    };

    let mut entries = Vec::new();
    collect_entries(tree, "", &mut entries)?;
    entries.sort();
    let mut dirty = Vec::new();
    for relative in entries {
        let path = tree.join(&relative);
        if is_real_dir_not_symlink(&path) {
            continue;
        }
        if !is_regular_file_not_symlink(&path) {
            return Err(format!("unexpected non-regular file in package: {relative}").into());
        }
        let bytes = fs::read(&path)?;
        if found(narrow(&bytes, 0)) || found(narrow(&bytes, 1)) || found(bytes) {
            dirty.push(relative);
        }
    }
    if !dirty.is_empty() {
        return Err(format!(
            "refusing to package: local build paths found in {}",
            dirty.join(", ")
        )
        .into());
    }
    Ok(())
}
