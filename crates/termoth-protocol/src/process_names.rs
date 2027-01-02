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
    /// Matches a whole executable name, with or without `.exe`, ignoring ASCII case. The name may
    /// carry a platform suffix that starts with a known architecture
    /// (`codex-aarch64-apple-darwin`, possibly cut short by the OS).
    #[must_use]
    pub fn from_process_name(name: &str) -> Option<Self> {
        let base = base_name(name);
        let agent = match base.split_once('-') {
            Some((agent, platform))
                if matches!(
                    platform.split('-').next(),
                    Some("aarch64" | "arm64" | "x86_64" | "x64")
                ) =>
            {
                agent
            }
            _ => base.as_str(),
        };
        match agent {
            "claude" => Some(Self::Claude),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }
}

/// Whether what `name` prints may come from another machine, container or session, so that a path
/// in it may not be one of this machine. `tmux` and its like hide what runs inside them.
#[must_use]
pub fn shows_another_place(name: &str) -> bool {
    let base = base_name(name);
    // Some installs link the usual name to a file with a version in its own (`screen-5.0.0`,
    // `socat1`), and the file's name may be the one read.
    let versioned = |stem: &str| {
        base.strip_prefix(stem)
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    matches!(
        base.as_str(),
        "ssh"
            | "slogin"
            | "autossh"
            | "sshpass"
            | "sftp"
            | "mosh"
            | "mosh-client"
            | "et"
            | "tsh"
            | "telnet"
            // As Debian links `telnet`.
            | "telnet.netkit"
            | "inetutils-telnet"
            | "rlogin"
            | "rsh"
            | "plink"
            | "session-manager-plugin"
            // As Linux cuts it.
            | "session-manager"
            | "docker"
            | "docker-compose"
            | "com.docker.cli"
            | "podman"
            | "nerdctl"
            | "kubectl"
            | "oc"
            | "lxc"
            | "incus"
            | "limactl"
            | "multipass"
            | "vagrant"
            | "distrobox"
            | "toolbox"
            | "wsl"
            | "wslhost"
            | "adb"
            | "orb"
            | "orbctl"
            | "container"
            | "fly"
            | "flyctl"
            | "machinectl"
            | "systemd-nspawn"
            | "nsenter"
            | "chroot"
            | "virsh"
            | "minicom"
            | "picocom"
            | "nc"
            | "nc.openbsd"
            | "nc.traditional"
            | "netcat"
            | "gnetcat"
            | "ncat"
            | "socat"
            | "tmux"
            | "screen"
            | "zellij"
            | "dtach"
            | "abduco"
    ) || base.starts_with("tmux:")
        || versioned("screen-")
        || versioned("socat")
}

/// How a shell reads a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quoting {
    /// `sh`, `bash`, `zsh` and `fish` alike.
    Posix,
    PowerShell,
    Cmd,
}

impl Quoting {
    /// `None` for a program that is not a known shell.
    #[must_use]
    pub fn of_shell(program: &str) -> Option<Self> {
        let file = program.rsplit(['/', '\\']).next().unwrap_or_default();
        match base_name(file.trim_start_matches('-')).as_str() {
            "pwsh" | "powershell" => Some(Self::PowerShell),
            "cmd" => Some(Self::Cmd),
            "sh" | "bash" | "zsh" | "fish" | "dash" => Some(Self::Posix),
            _ => None,
        }
    }
}

/// Whether `name` is a coding agent: what is typed into it is read by no shell. An editor is not
/// one, as it may hold a shell or `ssh` on a terminal of its own. The name is that of the program's
/// file: on macOS an agent that is a script reads as its interpreter.
#[must_use]
pub fn reads_dropped_paths(name: &str) -> bool {
    CodingAgent::from_process_name(name).is_some()
        || matches!(base_name(name).as_str(), "gemini" | "aider" | "opencode")
}

/// The name of a Linux process, from the file name of the program it runs and its `comm`. The
/// program's name wins, as a thread may rename itself, unless `comm` is that of an agent: a script
/// run through its shebang (`aider` under `python3`) is only named there. A shell, `busybox` or a way
/// to another place is never taken for an agent, and neither is a `comm` of 15 bytes, which the
/// kernel may have cut. With no program to read, the answer is `comm`, which anything may have
/// set: a name to show, never one to say how typed text is read.
#[must_use]
pub fn linux_process_name(program: Option<String>, comm: Option<String>) -> Option<String> {
    let Some(program) = program else {
        return comm;
    };
    // `busybox` is every program it is linked as, `sh` among them.
    let busybox = program == "busybox";
    match comm {
        Some(comm) if comm.len() < 15 && reads_dropped_paths(&comm) => {
            if busybox || is_shell_or_wrapper(&program) || shows_another_place(&program) {
                Some(program)
            } else {
                Some(comm)
            }
        }
        Some(comm) if busybox => Some(comm),
        _ => (!busybox).then_some(program),
    }
}

/// Whether `name` may be an agent under another name: a JavaScript runtime, or an executable
/// named by its version. Only the app's agent detection can tell.
#[must_use]
pub fn may_host_an_agent(name: &str) -> bool {
    let base = base_name(name);
    let version = base.contains('.') && base.chars().all(|c| c.is_ascii_digit() || c == '.');
    version || matches!(base.as_str(), "node" | "bun" | "deno")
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

#[cfg(test)]
mod tests {
    use super::linux_process_name;

    #[test]
    fn an_agent_comm_never_covers_a_shell_or_another_place() {
        for (program, comm, name) in [
            (Some("python3.12"), Some("aider"), Some("aider")),
            (Some("node"), Some("gemini"), Some("gemini")),
            (Some("node"), Some("MainThread"), Some("node")),
            (Some("bash"), Some("aider"), Some("bash")),
            (Some("dash"), Some("codex"), Some("dash")),
            (Some("ssh"), Some("claude"), Some("ssh")),
            (Some("busybox"), Some("aider"), Some("busybox")),
            (Some("busybox"), Some("sh"), Some("sh")),
            (Some("busybox"), None, None),
            (Some("helper"), Some("codex-x86_64-un"), Some("helper")),
            (Some("vim"), None, Some("vim")),
            (None, Some("aider"), Some("aider")),
            (None, Some("node"), Some("node")),
            (None, Some("vim"), Some("vim")),
        ] {
            let told = linux_process_name(program.map(str::to_owned), comm.map(str::to_owned));
            assert_eq!(told.as_deref(), name, "{program:?} {comm:?}");
        }
    }
}
