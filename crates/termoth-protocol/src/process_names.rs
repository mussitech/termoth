//! Process names that the monitor and the session badges must read the same way.

/// A coding agent recognised by the name of its process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodingAgent {
    Claude,
    Antigravity,
    Codex,
}

fn base_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    match lower.strip_suffix(".exe") {
        Some(stem) => stem.to_owned(),
        None => lower,
    }
}

impl CodingAgent {
    /// Matches a whole executable name, with or without `.exe`, ignoring ASCII case.
    #[must_use]
    pub fn from_process_name(name: &str) -> Option<Self> {
        match base_name(name).as_str() {
            "claude" => Some(Self::Claude),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }
}

/// Returns `true` if `name` identifies a generic shell or terminal wrapper rather than a
/// user-facing foreground command.
#[must_use]
pub fn is_shell_or_wrapper(name: &str) -> bool {
    matches!(
        base_name(name).as_str(),
        "zsh"
            | "bash"
            | "sh"
            | "dash"
            | "fish"
            | "nu"
            | "pwsh"
            | "powershell"
            | "cmd"
            | "login"
            | "conhost"
            | "openconsole"
            | "script"
    )
}
