use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::collections::HashMap;
use std::collections::HashSet;
#[cfg(unix)]
use std::collections::hash_map::Entry;
use std::env;
use std::path::{Path, PathBuf};

/// Classification of a discovered host shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShellKind {
    Zsh,
    Bash,
    Fish,
    Sh,
    PowerShellCore,
    WindowsPowerShell,
    GitBash,
    Wsl,
    Cmd,
    Other,
}

/// Metadata for an available shell discovered on the host system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellInfo {
    pub name: String,
    pub path: PathBuf,
    pub kind: ShellKind,
    pub is_default: bool,
}

/// Discovers installed shells on the current platform without spawning blocking subprocesses.
///
/// The first returned entry (if any) is marked with `is_default = true`.
#[must_use]
pub fn discover_shells() -> Vec<ShellInfo> {
    #[cfg(unix)]
    {
        discover_unix_shells()
    }
    #[cfg(windows)]
    {
        discover_windows_shells()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Vec::new()
    }
}

/// Returns the preferred default shell discovered for the current platform, if available.
#[must_use]
pub fn default_shell() -> Option<ShellInfo> {
    discover_shells().into_iter().next()
}

/// A shell a person may choose for a new terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedShell {
    pub name: String,
    pub path: PathBuf,
    /// The other paths the same shell goes by, such as `/usr/bin/bash` for `/bin/bash`.
    pub also: Vec<PathBuf>,
}

/// What `/etc/shells` may name that is no shell: they refuse a login or run something else.
#[cfg(unix)]
const NOT_SHELLS: [&str; 12] = [
    "nologin",
    "false",
    "true",
    "sync",
    "halt",
    "shutdown",
    "git-shell",
    "scponly",
    "tmux",
    "screen",
    "byobu",
    "zellij",
];

/// The shells a person may choose for a new terminal, found without running any of them: on Unix
/// those of `/etc/shells` that are executable files, on Windows [`discover_shells`]. Only
/// absolute paths. It looks at files, so keep it off a UI thread.
#[must_use]
pub fn listed_shells() -> Vec<ListedShell> {
    #[cfg(unix)]
    {
        // Lossy, so that one stray byte spoils its own line only.
        std::fs::read("/etc/shells")
            .map(|list| shells_in(&String::from_utf8_lossy(&list)))
            .unwrap_or_default()
    }
    #[cfg(not(unix))]
    {
        discover_shells()
            .into_iter()
            .filter(|shell| shell.path.is_absolute())
            .map(|shell| ListedShell {
                name: shell.name,
                path: shell.path,
                also: Vec::new(),
            })
            .collect()
    }
}

/// Two paths of one shell are one entry; `sh` linked to `dash` stays apart, as a shell behaves by
/// the name it is run under.
#[cfg(unix)]
fn shells_in(list: &str) -> Vec<ListedShell> {
    let mut shells: Vec<ListedShell> = Vec::new();
    let mut entries: HashMap<PathBuf, usize> = HashMap::new();
    let real = |folder: &Path| std::fs::canonicalize(folder).unwrap_or_else(|_| folder.into());
    let system_folders = ["/bin", "/usr/bin"].map(|folder| (folder, real(Path::new(folder))));
    for line in list.lines() {
        let path = PathBuf::from(line.split('#').next().unwrap_or_default().trim());
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(folder) = path.parent() else {
            continue;
        };
        if NOT_SHELLS.contains(&name) || !path.is_absolute() || !is_executable_file(&path) {
            continue;
        }
        let folder = real(folder);
        match entries.entry(folder.join(name)) {
            Entry::Occupied(entry) => {
                if let Some(shell) = shells.get_mut(*entry.get()) {
                    shell.also.push(path);
                }
            }
            Entry::Vacant(entry) => {
                // Saved from a list that named it by another path.
                let mut also = vec![folder.join(name)];
                also.extend(
                    system_folders
                        .iter()
                        .filter(|(_, real)| *real == folder)
                        .map(|(spelled, _)| Path::new(spelled).join(name)),
                );
                entry.insert(shells.len());
                shells.push(ListedShell {
                    name: name.to_owned(),
                    path,
                    also,
                });
            }
        }
    }
    shells
}

#[cfg(unix)]
fn discover_unix_shells() -> Vec<ShellInfo> {
    let mut shells = Vec::new();
    let mut seen = HashSet::new();

    if let Some(env_shell) = env::var_os("SHELL").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(env_shell);
        if is_executable_file(&path) {
            let kind = classify_unix_shell(&path);
            let name = unix_shell_display_name(&path, kind);
            push_unique_shell(&mut shells, &mut seen, name, path, kind);
        }
    }

    let candidates: &[(&str, &str, ShellKind, &[&str])] = &[
        (
            "zsh",
            "Zsh",
            ShellKind::Zsh,
            &[
                "/bin/zsh",
                "/usr/bin/zsh",
                "/opt/homebrew/bin/zsh",
                "/usr/local/bin/zsh",
            ],
        ),
        (
            "fish",
            "Fish",
            ShellKind::Fish,
            &[
                "/opt/homebrew/bin/fish",
                "/usr/local/bin/fish",
                "/usr/bin/fish",
                "/bin/fish",
            ],
        ),
        (
            "bash",
            "Bash",
            ShellKind::Bash,
            &[
                "/bin/bash",
                "/usr/bin/bash",
                "/opt/homebrew/bin/bash",
                "/usr/local/bin/bash",
            ],
        ),
        ("sh", "POSIX sh", ShellKind::Sh, &["/bin/sh", "/usr/bin/sh"]),
    ];

    for &(bin_name, display_name, kind, fallbacks) in candidates {
        if let Some(found) = find_in_path(bin_name) {
            push_unique_shell(&mut shells, &mut seen, display_name.to_owned(), found, kind);
            continue;
        }
        for &fallback in fallbacks {
            let path = PathBuf::from(fallback);
            if is_executable_file(&path) {
                push_unique_shell(&mut shells, &mut seen, display_name.to_owned(), path, kind);
                break;
            }
        }
    }

    if let Some(first) = shells.first_mut() {
        first.is_default = true;
    }

    shells
}

#[cfg(unix)]
fn classify_unix_shell(path: &Path) -> ShellKind {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match name.as_str() {
        "zsh" => ShellKind::Zsh,
        "bash" => ShellKind::Bash,
        "fish" => ShellKind::Fish,
        "sh" | "dash" => ShellKind::Sh,
        _ => ShellKind::Other,
    }
}

#[cfg(unix)]
fn unix_shell_display_name(path: &Path, kind: ShellKind) -> String {
    match kind {
        ShellKind::Zsh => "Zsh".to_owned(),
        ShellKind::Bash => "Bash".to_owned(),
        ShellKind::Fish => "Fish".to_owned(),
        ShellKind::Sh => "POSIX sh".to_owned(),
        _ => path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Shell")
            .to_owned(),
    }
}

/// Whether `path` is a file, or a link to one, that may be run.
#[cfg(unix)]
#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    match std::fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111) != 0,
        Err(_) => false,
    }
}

#[cfg(windows)]
fn discover_windows_shells() -> Vec<ShellInfo> {
    let mut shells = Vec::new();
    let mut seen = HashSet::new();

    let system_root = env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let program_files = env::var_os("ProgramFiles")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let program_files_x86 = env::var_os("ProgramFiles(x86)")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let local_app_data = env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);

    // 1. PowerShell 7+ (pwsh.exe)
    let mut pwsh_candidates = Vec::new();
    if let Some(in_path) = find_in_path("pwsh.exe") {
        pwsh_candidates.push(in_path);
    }
    if let Some(pf) = &program_files {
        pwsh_candidates.push(pf.join("PowerShell").join("7").join("pwsh.exe"));
        pwsh_candidates.push(pf.join("PowerShell").join("7-preview").join("pwsh.exe"));
    }
    if let Some(lad) = &local_app_data {
        pwsh_candidates.push(lad.join("Microsoft").join("WindowsApps").join("pwsh.exe"));
    }
    if let Some(path) = first_existing_file(pwsh_candidates) {
        push_unique_shell(
            &mut shells,
            &mut seen,
            "PowerShell 7".to_owned(),
            path,
            ShellKind::PowerShellCore,
        );
    }

    // 2. Windows PowerShell 5.1 (powershell.exe)
    let mut ps_candidates = Vec::new();
    if let Some(in_path) = find_in_path("powershell.exe") {
        ps_candidates.push(in_path);
    }
    ps_candidates.push(
        system_root
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe"),
    );
    if let Some(path) = first_existing_file(ps_candidates) {
        push_unique_shell(
            &mut shells,
            &mut seen,
            "Windows PowerShell".to_owned(),
            path,
            ShellKind::WindowsPowerShell,
        );
    }

    // 3. Git Bash (fast metadata probe only, never spawns bash)
    let mut git_bash_candidates = Vec::new();
    if let Some(pf) = &program_files {
        git_bash_candidates.push(pf.join("Git").join("bin").join("bash.exe"));
        git_bash_candidates.push(pf.join("Git").join("usr").join("bin").join("bash.exe"));
    }
    if let Some(pf86) = &program_files_x86 {
        git_bash_candidates.push(pf86.join("Git").join("bin").join("bash.exe"));
    }
    if let Some(lad) = &local_app_data {
        git_bash_candidates.push(
            lad.join("Programs")
                .join("Git")
                .join("bin")
                .join("bash.exe"),
        );
    }
    if let Some(path) = first_existing_file(git_bash_candidates) {
        push_unique_shell(
            &mut shells,
            &mut seen,
            "Git Bash".to_owned(),
            path,
            ShellKind::GitBash,
        );
    }

    // 4. WSL launcher availability check without spawning wsl.exe.
    let wsl_path = system_root.join("System32").join("wsl.exe");
    if is_executable_file(&wsl_path) {
        push_unique_shell(
            &mut shells,
            &mut seen,
            "WSL".to_owned(),
            wsl_path,
            ShellKind::Wsl,
        );
    }

    // 5. Command Prompt fallback (COMSPEC / cmd.exe)
    let mut cmd_candidates = Vec::new();
    if let Some(comspec) = env::var_os("COMSPEC").filter(|v| !v.is_empty()) {
        cmd_candidates.push(PathBuf::from(comspec));
    }
    cmd_candidates.push(system_root.join("System32").join("cmd.exe"));
    if let Some(path) = first_existing_file(cmd_candidates) {
        push_unique_shell(
            &mut shells,
            &mut seen,
            "Command Prompt".to_owned(),
            path,
            ShellKind::Cmd,
        );
    }

    if let Some(first) = shells.first_mut() {
        first.is_default = true;
    }

    shells
}

#[cfg(windows)]
fn first_existing_file(candidates: Vec<PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|p| is_executable_file(p))
}

/// Whether `path` is a file.
#[cfg(not(unix))]
#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

#[cfg(any(unix, windows))]
fn find_in_path(binary_name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(binary_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(any(unix, windows))]
fn push_unique_shell(
    out: &mut Vec<ShellInfo>,
    seen: &mut HashSet<String>,
    name: String,
    path: PathBuf,
    kind: ShellKind,
) {
    let key = normalize_dedup_key(&path);
    if seen.insert(key) {
        out.push(ShellInfo {
            name,
            path,
            kind,
            is_default: false,
        });
    }
}

#[cfg(any(unix, windows))]
fn normalize_dedup_key(path: &Path) -> String {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = canonical.to_string_lossy();
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text.into_owned()
    }
}
