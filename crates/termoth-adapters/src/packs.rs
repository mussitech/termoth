use core::fmt;
use std::collections::HashSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use termoth_protocol::MAX_APPROVAL_TIMEOUT_MS;

use crate::AdapterError;
use crate::fs_guard::{
    has_trailing_dot_or_space, is_disallowed_control, read_bounded_utf8_file,
    validate_absolute_local_dir_path, validate_real_dir_not_symlink,
};

/// Maximum file size accepted for a TOML workflow pack manifest (128 KiB).
pub const MAX_PACK_BYTES: usize = 128 * 1024;

/// Maximum number of `[[hooks]]` entries allowed in a single workflow pack.
pub const MAX_PACK_HOOKS: usize = 64;

/// Maximum number of `[[watch_files]]` entries allowed in a single workflow pack.
pub const MAX_PACK_WATCH_FILES: usize = 64;

/// Maximum number of `.toml` packs loaded from a single packs directory.
pub const MAX_PACKS_PER_DIR: usize = 64;

/// Default hook timeout applied when `[[hooks]].timeout_ms` is omitted (30 seconds).
pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 30_000;

/// Maximum allowed hook timeout in milliseconds (aligned with protocol approval cap).
pub const MAX_HOOK_TIMEOUT_MS: u64 = MAX_APPROVAL_TIMEOUT_MS;

const MAX_PACK_ID_BYTES: usize = 64;
const MAX_PACK_NAME_BYTES: usize = 128;
const MAX_PACK_VERSION_BYTES: usize = 32;
const MAX_PACK_DESCRIPTION_BYTES: usize = 512;
const MAX_HOOK_TAG_BYTES: usize = 64;
const MAX_HOOK_COMMAND_BYTES: usize = 4 * 1024;
const MAX_WATCH_PATH_BYTES: usize = 1024;
const MAX_WATCH_PATH_COMPONENTS: usize = 16;

const fn default_hook_timeout_ms() -> u64 {
    DEFAULT_HOOK_TIMEOUT_MS
}

/// Resolves the default user-configured workflow packs directory (`~/.config/termoth/packs`)
/// without creating or mutating any filesystem entries.
pub fn default_packs_dir() -> Result<PathBuf, AdapterError> {
    #[cfg(windows)]
    {
        if let Some(app_data) = non_empty_env_os("APPDATA") {
            let dir = PathBuf::from(app_data);
            validate_absolute_local_dir_path(&dir)?;
            return Ok(dir.join("termoth").join("packs"));
        }
        if let Some(profile) = non_empty_env_os("USERPROFILE") {
            let dir = PathBuf::from(profile);
            validate_absolute_local_dir_path(&dir)?;
            return Ok(dir.join(".config").join("termoth").join("packs"));
        }
        Err(AdapterError::MissingHomeDirectory)
    }

    #[cfg(not(windows))]
    {
        if let Some(xdg) = non_empty_env_os("XDG_CONFIG_HOME") {
            let dir = PathBuf::from(xdg);
            validate_absolute_local_dir_path(&dir)?;
            return Ok(dir.join("termoth").join("packs"));
        }
        if let Some(home) = non_empty_env_os("HOME") {
            let dir = PathBuf::from(home);
            validate_absolute_local_dir_path(&dir)?;
            return Ok(dir.join(".config").join("termoth").join("packs"));
        }
        Err(AdapterError::MissingHomeDirectory)
    }
}

fn non_empty_env_os(name: &str) -> Option<OsString> {
    env::var_os(name).filter(|val| !val.is_empty())
}

/// Metadata header (`[pack]`) of an external TOML workflow pack manifest.
///
/// The free-text `description` is redacted as `description_len` in [`fmt::Debug`]
/// output so diagnostic logs never expose free-form pack descriptions.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackMetadata {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
}

impl fmt::Debug for PackMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PackMetadata")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("version", &self.version)
            .field("description_len", &self.description.len())
            .finish()
    }
}

/// Declarative hook definition (`[[hooks]]`) inside a workflow pack.
///
/// Loading a pack never executes `command`. Raw command text is redacted in
/// [`fmt::Debug`] output so structured logs never leak command arguments.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackHook {
    pub name: String,
    pub event: String,
    pub command: String,
    #[serde(default = "default_hook_timeout_ms")]
    pub timeout_ms: u64,
}

impl fmt::Debug for PackHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PackHook")
            .field("name", &self.name)
            .field("event", &self.event)
            .field("command_len", &self.command.len())
            .field("timeout_ms", &self.timeout_ms)
            .finish()
    }
}

/// Category of markdown state file watched by a workflow pack (`[[watch_files]]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchFileKind {
    WorkState,
    Decisions,
}

/// Watched markdown file entry (`[[watch_files]]`) inside a workflow pack.
///
/// The configured path is redacted in [`fmt::Debug`] output so structured logs
/// never expose local filesystem layout.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackWatchFile {
    pub kind: WatchFileKind,
    pub path: String,
}

impl fmt::Debug for PackWatchFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PackWatchFile")
            .field("kind", &self.kind)
            .field("path_len", &self.path.len())
            .finish()
    }
}

/// Optional concurrency caps (`[agent_caps]`) declared by a workflow pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentCaps {
    pub day_limit: Option<u16>,
    pub night_limit: Option<u16>,
}

/// Validated external TOML workflow pack manifest.
///
/// Uses a compact redacted [`fmt::Debug`] implementation so commands and watch
/// file paths are never printed in diagnostic logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowPack {
    pub pack: PackMetadata,
    #[serde(default)]
    pub hooks: Vec<PackHook>,
    #[serde(default)]
    pub watch_files: Vec<PackWatchFile>,
    #[serde(default)]
    pub agent_caps: Option<AgentCaps>,
}

impl fmt::Debug for WorkflowPack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkflowPack")
            .field("id", &self.pack.id)
            .field("version", &self.pack.version)
            .field("hook_count", &self.hooks.len())
            .field("watch_file_count", &self.watch_files.len())
            .field("agent_caps", &self.agent_caps)
            .finish()
    }
}

/// Parses and validates a TOML workflow pack manifest without executing any hook commands.
pub fn parse_workflow_pack(toml_src: &str) -> Result<WorkflowPack, AdapterError> {
    if toml_src.len() > MAX_PACK_BYTES {
        return Err(AdapterError::FileTooLarge {
            actual: toml_src.len() as u64,
            max: MAX_PACK_BYTES,
        });
    }
    let mut pack: WorkflowPack = toml::from_str(toml_src).map_err(|err| {
        let message = match err.span() {
            Some(span) => {
                let (line, col) = line_col_for_byte_offset(toml_src, span.start);
                format!(
                    "invalid workflow pack TOML at line {line}, column {col} (byte offset {}..{})",
                    span.start, span.end
                )
            }
            None => "invalid workflow pack TOML".to_owned(),
        };
        AdapterError::TomlParse { message }
    })?;
    validate_pack(&mut pack)?;
    Ok(pack)
}

fn line_col_for_byte_offset(src: &str, byte_offset: usize) -> (usize, usize) {
    let clamped = byte_offset.min(src.len());
    let safe_end = src.floor_char_boundary(clamped);
    let prefix = src.get(..safe_end).unwrap_or("");
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let col = match prefix.rfind('\n') {
        Some(nl) => prefix.get(nl + 1..).unwrap_or("").chars().count() + 1,
        None => prefix.chars().count() + 1,
    };
    (line, col)
}

/// Loads and validates a single regular non-symlink `.toml` workflow pack file.
pub fn load_workflow_pack_file(path: &Path) -> Result<WorkflowPack, AdapterError> {
    if !has_pack_extension(path) {
        return Err(AdapterError::InvalidPack {
            reason: "file extension must be .toml".to_owned(),
        });
    }
    let raw = read_bounded_utf8_file(path, MAX_PACK_BYTES)?;
    parse_workflow_pack(&raw)
}

/// A workflow pack file that failed to load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackFileError {
    /// File name inside the packs directory. Untrusted: sanitize before display.
    pub file_name: String,
    /// Why the file was rejected. Never quotes the pack content, but may name
    /// another file: sanitize before display.
    pub reason: String,
}

/// A valid pack and the file it was loaded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedPack {
    /// File name inside the packs directory. Untrusted: sanitize before display.
    pub file_name: String,
    pub pack: WorkflowPack,
}

/// Outcome of loading a packs directory, each list in filename order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackDirectory {
    pub packs: Vec<LoadedPack>,
    pub errors: Vec<PackFileError>,
}

fn has_pack_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
}

/// Loads all `.toml` workflow packs from `dir` in deterministic filename order.
///
/// A missing directory holds no packs. Each file is validated on its own as a
/// regular non-symlink file bounded by [`MAX_PACK_BYTES`], so one bad file is
/// reported in [`PackDirectory::errors`] without hiding the others. Non-`.toml`
/// entries are skipped. A pack id belongs to the first file that declares it;
/// later files with the same id are errors. A symlinked directory, or one holding more than
/// [`MAX_PACKS_PER_DIR`] packs, fails the whole load.
pub fn load_packs_from_dir(dir: &Path) -> Result<PackDirectory, AdapterError> {
    match validate_real_dir_not_symlink(dir) {
        Ok(_) => {}
        Err(AdapterError::Io(err)) if err.kind() == ErrorKind::NotFound => {
            return Ok(PackDirectory::default());
        }
        Err(err) => return Err(err),
    }
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if has_pack_extension(&path) {
            if paths.len() >= MAX_PACKS_PER_DIR {
                return Err(AdapterError::InvalidPack {
                    reason: format!(
                        "packs directory exceeds maximum of {MAX_PACKS_PER_DIR} workflow packs"
                    ),
                });
            }
            paths.push(path);
        }
    }
    paths.sort();

    let mut loaded = PackDirectory::default();
    for path in paths {
        let file_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let reason = match load_workflow_pack_file(&path) {
            Ok(pack) => match loaded.packs.iter().find(|p| p.pack.pack.id == pack.pack.id) {
                Some(first) => format!("duplicate pack id, already taken by {}", first.file_name),
                None => {
                    loaded.packs.push(LoadedPack { file_name, pack });
                    continue;
                }
            },
            Err(err) => err.to_string(),
        };
        loaded.errors.push(PackFileError { file_name, reason });
    }
    Ok(loaded)
}

fn validate_pack(pack: &mut WorkflowPack) -> Result<(), AdapterError> {
    validate_slug(&pack.pack.id, "pack.id", MAX_PACK_ID_BYTES)?;
    validate_non_empty_plain(&pack.pack.name, "pack.name", MAX_PACK_NAME_BYTES)?;
    validate_version(&pack.pack.version)?;
    validate_description(&pack.pack.description)?;

    if pack.hooks.len() > MAX_PACK_HOOKS {
        return Err(AdapterError::InvalidPack {
            reason: format!("hooks count exceeds maximum of {MAX_PACK_HOOKS}"),
        });
    }
    for (idx, hook) in pack.hooks.iter().enumerate() {
        validate_hook(hook, idx)?;
    }

    if pack.watch_files.len() > MAX_PACK_WATCH_FILES {
        return Err(AdapterError::InvalidPack {
            reason: format!("watch_files count exceeds maximum of {MAX_PACK_WATCH_FILES}"),
        });
    }
    for (idx, wf) in pack.watch_files.iter_mut().enumerate() {
        validate_watch_file(wf, idx)?;
    }
    let mut paths = HashSet::new();
    // Exact spelling only: a case-sensitive disk holds `A.md` and `a.md` as two files, and the
    // scan reads each file once however it is spelled.
    for (idx, wf) in pack.watch_files.iter().enumerate() {
        let normalized: PathBuf = Path::new(&wf.path)
            .components()
            .filter(|part| !matches!(part, Component::CurDir))
            .collect();
        if !paths.insert(normalized) {
            return Err(AdapterError::InvalidPack {
                reason: format!("watch_files[{idx}].path is listed twice"),
            });
        }
    }

    Ok(())
}

fn validate_slug(value: &str, field: &str, max_bytes: usize) -> Result<(), AdapterError> {
    if value.is_empty() || value.len() > max_bytes {
        return Err(AdapterError::InvalidPack {
            reason: format!("{field} must be between 1 and {max_bytes} bytes"),
        });
    }
    let Some(first) = value.bytes().next() else {
        return Err(AdapterError::InvalidPack {
            reason: format!("{field} must not be empty"),
        });
    };
    if !first.is_ascii_alphanumeric() {
        return Err(AdapterError::InvalidPack {
            reason: format!("{field} must start with an ASCII letter or digit"),
        });
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(AdapterError::InvalidPack {
            reason: format!("{field} contains disallowed characters"),
        });
    }
    Ok(())
}

fn validate_non_empty_plain(
    value: &str,
    field: &str,
    max_bytes: usize,
) -> Result<(), AdapterError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || value.len() > max_bytes {
        return Err(AdapterError::InvalidPack {
            reason: format!("{field} must be non-empty and at most {max_bytes} bytes"),
        });
    }
    if value.chars().any(is_disallowed_control) {
        return Err(AdapterError::InvalidPack {
            reason: format!("{field} must not contain control or BiDi override characters"),
        });
    }
    Ok(())
}

fn validate_version(value: &str) -> Result<(), AdapterError> {
    if value.is_empty() || value.len() > MAX_PACK_VERSION_BYTES {
        return Err(AdapterError::InvalidPack {
            reason: format!("pack.version must be between 1 and {MAX_PACK_VERSION_BYTES} bytes"),
        });
    }
    if !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(AdapterError::InvalidPack {
            reason: "pack.version must contain only printable ASCII characters".to_owned(),
        });
    }
    Ok(())
}

fn validate_description(value: &str) -> Result<(), AdapterError> {
    if value.len() > MAX_PACK_DESCRIPTION_BYTES {
        return Err(AdapterError::InvalidPack {
            reason: format!("pack.description exceeds {MAX_PACK_DESCRIPTION_BYTES} bytes"),
        });
    }
    if value
        .chars()
        .any(|ch| is_disallowed_control(ch) && ch != '\n' && ch != '\t')
    {
        return Err(AdapterError::InvalidPack {
            reason: "pack.description contains disallowed control or BiDi characters".to_owned(),
        });
    }
    Ok(())
}

fn validate_hook(hook: &PackHook, idx: usize) -> Result<(), AdapterError> {
    validate_non_empty_plain(
        &hook.name,
        &format!("hooks[{idx}].name"),
        MAX_HOOK_TAG_BYTES,
    )?;
    validate_non_empty_plain(
        &hook.event,
        &format!("hooks[{idx}].event"),
        MAX_HOOK_TAG_BYTES,
    )?;
    validate_non_empty_plain(
        &hook.command,
        &format!("hooks[{idx}].command"),
        MAX_HOOK_COMMAND_BYTES,
    )?;
    if hook.timeout_ms == 0 || hook.timeout_ms > MAX_HOOK_TIMEOUT_MS {
        return Err(AdapterError::InvalidPack {
            reason: format!("hooks[{idx}].timeout_ms must be within 1..={MAX_HOOK_TIMEOUT_MS}"),
        });
    }
    Ok(())
}

fn validate_watch_file(wf: &mut PackWatchFile, idx: usize) -> Result<(), AdapterError> {
    validate_non_empty_plain(
        &wf.path,
        &format!("watch_files[{idx}].path"),
        MAX_WATCH_PATH_BYTES,
    )?;
    let trimmed = wf.path.trim();
    if let Some(reason) = unsafe_watch_path_reason(trimmed) {
        return Err(AdapterError::InvalidPack {
            reason: format!("watch_files[{idx}].path {reason}"),
        });
    }
    if trimmed.len() != wf.path.len() {
        wf.path = trimmed.to_owned();
    }
    Ok(())
}

fn unsafe_watch_path_reason(path_str: &str) -> Option<&'static str> {
    if path_str.starts_with('/') || path_str.starts_with('\\') {
        return Some("must be a workspace-relative local path without leading '/' or '\\'");
    }
    if path_str.contains(':') {
        return Some("must not contain ':' (drive specifiers or NTFS alternate data streams)");
    }
    let path = Path::new(path_str);
    if path.is_absolute() {
        return Some("must be a workspace-relative local path");
    }
    for comp in path.components() {
        match comp {
            Component::RootDir | Component::Prefix(_) => {
                return Some("must be a workspace-relative local path");
            }
            Component::ParentDir => {
                return Some("must not contain '..' path traversal");
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    if path_str.split(['/', '\\']).any(|segment| {
        segment
            .strip_prefix("..")
            .is_some_and(|rest| rest.bytes().all(|b| b == b' ' || b == b'.'))
    }) {
        return Some("must not contain '..' path traversal");
    }
    if path_str
        .split(['/', '\\'])
        .any(|segment| has_trailing_dot_or_space(Path::new(segment)))
    {
        return Some("must not contain a component ending in a dot or a space");
    }
    if path_str
        .split(['/', '\\'])
        .filter(|segment| !matches!(*segment, "" | "."))
        .count()
        > MAX_WATCH_PATH_COMPONENTS
    {
        return Some("has too many components");
    }
    if path_str
        .split(['/', '\\'])
        .any(|segment| segment != "." && segment.starts_with('.'))
    {
        return Some("must not name hidden files or directories");
    }
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        return Some("must name a '.md' file");
    }
    None
}
