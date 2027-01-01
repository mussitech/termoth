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
