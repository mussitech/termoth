//! Which program reads what is typed into a pane, asked when it matters. Names only: never a
//! process's arguments or environment.

use termoth_protocol::{Quoting, is_shell_or_wrapper};

/// A process as far as this rule needs it.
#[derive(Debug, Clone, Copy)]
struct FrontProcess {
    pid: u32,
    #[cfg(any(windows, test))]
    parent: Option<u32>,
    #[cfg(any(not(windows), test))]
    group: Option<u32>,
    #[cfg(any(windows, test))]
    start: u64,
}

/// How the system tells what is in front.
#[derive(Debug, Clone, Copy)]
enum Front {
    /// The terminal's foreground process group (macOS, Linux).
    #[cfg(any(not(windows), test))]
    Group(u32),
    /// Only the tree of processes (Windows).
    #[cfg(any(windows, test))]
    Tree,
}

/// The name of the program that reads the pane's input, from the pane's `first` process. `None`
/// when that is not certain. `hears` says whether what is typed may reach a process, and `by_file`
/// whether its name comes from its program's file: without one, anything may have set the name, so
/// a foreground leader is not named.
///
/// A foreground group is read by its leader. A shell that leads one, other than the pane's first
/// process, must be the only member that may hear and have no way to another place beside it: a
/// script and the program it runs share a group, and the program reads. Beside any other leader, a member that may hear and is a shell of other quoting or a
/// way to another place leaves it unknown.
///
/// A tree is followed from `first` while there is exactly one child, through shells that all
/// quote alike, as a child shell may have a window of its own. It stops at what may be an agent.
fn program_in_front(
    processes: &[FrontProcess],
    first: u32,
    front: Front,
    name: impl Fn(u32) -> Option<String>,
    hears: impl Fn(u32) -> bool,
    by_file: impl Fn(u32) -> bool,
) -> Option<String> {
    #[cfg(all(windows, not(test)))]
    let _ = (hears, by_file);
    match front {
        #[cfg(any(not(windows), test))]
        Front::Group(group) => {
            let leader = name(group).filter(|_| by_file(group))?;
            let mut others = processes
                .iter()
                .filter(|process| process.pid != group && process.group == Some(group));
            // shortcut: the names are those of this moment. A script alone in its group that
            // later execs or starts a shell of other quoting is read by that shell; ask again
            // right before typing if that is ever met.
            let unsure = if group != first && is_shell_or_wrapper(&leader) {
                others.any(|process| {
                    hears(process.pid)
                        || name(process.pid)
                            .is_some_and(|member| termoth_protocol::shows_another_place(&member))
                })
            } else {
                let quoting = Quoting::of_shell(&leader).unwrap_or(Quoting::Posix);
                others.any(|process| {
                    name(process.pid).is_some_and(|member| {
                        let other = Quoting::of_shell(&member).map_or_else(
                            || member.eq_ignore_ascii_case("nu"),
                            |theirs| theirs != quoting,
                        );
                        (other || termoth_protocol::shows_another_place(&member))
                            && hears(process.pid)
                    })
                })
            };
            (!unsure).then_some(leader)
        }
        #[cfg(any(windows, test))]
        Front::Tree => {
            let mut at = *processes.iter().find(|process| process.pid == first)?;
            let mut shells = None;
            // Bounded, as reused ids could make the tree a circle.
            for _ in 0..processes.len() {
                let here = name(at.pid)?;
                // A program's own children are not who reads.
                if termoth_protocol::reads_dropped_paths(&here)
                    || termoth_protocol::may_host_an_agent(&here)
                {
                    return Some(here);
                }
                let quoting = Quoting::of_shell(&here);
                let shell = quoting.is_some()
                    || here.eq_ignore_ascii_case("nu")
                    || here.eq_ignore_ascii_case("nu.exe");
                if shell && *shells.get_or_insert(quoting) != quoting {
                    return None;
                }
                let mut children = processes.iter().filter(|child| {
                    // A parent id outlives its process: an older child is someone else's.
                    child.parent == Some(at.pid)
                        && child.pid != at.pid
                        && child.start >= at.start
                        && name(child.pid)
                            .is_none_or(|name| !name.eq_ignore_ascii_case("conhost.exe"))
                });
                let Some(&child) = children.next() else {
                    return Some(here);
                };
                if children.next().is_some() || !is_shell_or_wrapper(&here) {
                    return None;
                }
                at = child;
            }
            None
        }
    }
}

/// [`program_in_front`] as the system answers now.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn read(first: u32, group: Option<u32>) -> Option<String> {
    let group = group?;
    let processes: Vec<FrontProcess> = termoth_pty::process_groups()
        .into_iter()
        .map(|(pid, group)| FrontProcess {
            pid,
            #[cfg(test)]
            parent: None,
            group: Some(group),
            #[cfg(test)]
            start: 0,
        })
        .collect();
    program_in_front(
        &processes,
        first,
        Front::Group(group),
        termoth_pty::process_name,
        termoth_pty::may_read_terminal,
        // On macOS the kernel's name is that of the file that was run.
        |pid| !cfg!(target_os = "linux") || std::fs::read_link(format!("/proc/{pid}/exe")).is_ok(),
    )
}

/// [`program_in_front`] as the system answers now.
#[cfg(windows)]
pub(crate) fn read(first: u32, _group: Option<u32>) -> Option<String> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

    // On Windows this reads no arguments and no environment.
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, ProcessRefreshKind::new());
    let processes: Vec<FrontProcess> = system
        .processes()
        .iter()
        .map(|(pid, process)| FrontProcess {
            pid: pid.as_u32(),
            parent: process.parent().map(Pid::as_u32),
            start: process.start_time(),
            #[cfg(test)]
            group: None,
        })
        .collect();
    let name = |pid| {
        let process = system.process(Pid::from_u32(pid))?;
        Some(process.name().to_string_lossy().into_owned())
    };
    program_in_front(&processes, first, Front::Tree, name, |_| true, |_| true)
}

/// No way to ask here.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(crate) fn read(_first: u32, _group: Option<u32>) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (pid, parent, group, name); the pane's first process is 10. A name starting with `|`
    /// is of a process whose input is not the terminal, one starting with `?` of a process whose
    /// program's file cannot be read.
    type Case = (
        &'static str,
        &'static [(u32, u32, u32, &'static str)],
        Front,
        Option<&'static str>,
    );

    /// Quoting for the wrong reader lets a crafted name run: who reads is named only when it is
    /// certain.
    #[test]
    fn the_reader_is_named_only_when_certain() {
        use Front::{Group, Tree};
        let cases: &[Case] = &[
            (
                "single shell",
                &[(10, 1, 10, "zsh")],
                Group(10),
                Some("zsh"),
            ),
            (
                "prompt helper and background job",
                &[
                    (10, 1, 10, "zsh"),
                    (11, 10, 10, "|gitstatusd"),
                    (12, 10, 12, "pwsh"),
                ],
                Group(10),
                Some("zsh"),
            ),
            (
                "first shell that ends with another",
                &[(10, 1, 10, "bash"), (11, 10, 10, "pwsh")],
                Group(10),
                None,
            ),
            (
                "first shell with a way elsewhere",
                &[(10, 1, 10, "bash"), (11, 10, 10, "tmux")],
                Group(10),
                None,
            ),
            (
                "nested shell",
                &[(10, 1, 10, "zsh"), (11, 10, 11, "pwsh")],
                Group(11),
                Some("pwsh"),
            ),
            (
                "nested shell with a prompt helper",
                &[
                    (10, 1, 10, "zsh"),
                    (11, 10, 11, "zsh"),
                    (12, 11, 11, "|gitstatusd"),
                ],
                Group(11),
                Some("zsh"),
            ),
            (
                "script running a program",
                &[
                    (10, 1, 10, "zsh"),
                    (11, 10, 11, "bash"),
                    (12, 11, 11, "ssh"),
                ],
                Group(11),
                None,
            ),
            (
                "agent with its helpers",
                &[
                    (10, 1, 10, "zsh"),
                    (11, 10, 11, "claude"),
                    (12, 11, 11, "|caffeinate"),
                    (13, 11, 11, "|docker"),
                    (14, 11, 11, "sh"),
                ],
                Group(11),
                Some("claude"),
            ),
            (
                "editor running ssh",
                &[(10, 1, 10, "zsh"), (11, 10, 11, "vim"), (12, 11, 11, "ssh")],
                Group(11),
                None,
            ),
            ("leader gone", &[(10, 1, 10, "zsh")], Group(99), None),
            (
                "shell with no program file",
                &[(10, 1, 10, "?zsh")],
                Group(10),
                None,
            ),
            (
                "node with no program file",
                &[(10, 1, 10, "zsh"), (11, 10, 11, "?node")],
                Group(11),
                None,
            ),
            (
                "windows single shell",
                &[(10, 1, 0, "pwsh.exe")],
                Tree,
                Some("pwsh.exe"),
            ),
            (
                "windows nested shells that quote alike",
                &[
                    (10, 1, 0, "pwsh.exe"),
                    (11, 10, 0, "powershell.exe"),
                    (12, 10, 0, "conhost.exe"),
                ],
                Tree,
                Some("powershell.exe"),
            ),
            (
                "windows nested shells that quote apart",
                &[(10, 1, 0, "pwsh.exe"), (11, 10, 0, "cmd.exe")],
                Tree,
                None,
            ),
            (
                "windows program in front",
                &[(10, 1, 0, "cmd.exe"), (11, 10, 0, "ssh.exe")],
                Tree,
                Some("ssh.exe"),
            ),
            (
                "windows program with a shell of its own",
                &[
                    (10, 1, 0, "pwsh.exe"),
                    (11, 10, 0, "ssh.exe"),
                    (12, 11, 0, "cmd.exe"),
                ],
                Tree,
                None,
            ),
            (
                "windows agent with children",
                &[
                    (10, 1, 0, "pwsh.exe"),
                    (11, 10, 0, "claude.exe"),
                    (12, 11, 0, "cmd.exe"),
                ],
                Tree,
                Some("claude.exe"),
            ),
            (
                "windows two children",
                &[
                    (10, 1, 0, "pwsh.exe"),
                    (11, 10, 0, "cmd.exe"),
                    (12, 10, 0, "node.exe"),
                ],
                Tree,
                None,
            ),
        ];
        for &(case, rows, front, expected) in cases {
            let processes: Vec<FrontProcess> = rows
                .iter()
                .map(|&(pid, parent, group, _)| FrontProcess {
                    pid,
                    parent: Some(parent),
                    group: Some(group),
                    start: u64::from(pid),
                })
                .collect();
            let raw = |wanted| rows.iter().find(|row| row.0 == wanted).map(|row| row.3);
            let found = program_in_front(
                &processes,
                10,
                front,
                |pid| Some(raw(pid)?.trim_start_matches(['|', '?']).to_owned()),
                |pid| raw(pid).is_some_and(|name| !name.starts_with('|')),
                |pid| raw(pid).is_some_and(|name| !name.starts_with('?')),
            );
            assert_eq!(found.as_deref(), expected, "{case}");
        }
    }
}
