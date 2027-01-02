//! Which program reads what is typed into a pane, asked when it matters. Names only: never a
//! process's arguments or environment.

use termoth_protocol::is_shell_or_wrapper;

/// A process as far as this rule needs it.
#[derive(Debug, Clone, Copy)]
pub struct FrontProcess {
    pub pid: u32,
    pub parent: Option<u32>,
    pub group: Option<u32>,
    pub start: u64,
}

/// How the system tells what is in front.
#[derive(Debug, Clone, Copy)]
pub enum Front {
    /// The terminal's foreground process group (macOS, Linux).
    Group(u32),
    /// Only the tree of processes (Windows).
    Tree,
}

/// The name of the program that reads the pane's input, from the pane's `first` process. `None`
/// when that is not certain.
///
/// A foreground group is read by its leader. Any other leader than the pane's first process must
/// be alone in it: a shell script and the program it runs share a group, and the program reads.
///
/// A tree is followed from `first` while there is exactly one child, through shells only, as a
/// program's own child is not who reads.
#[must_use]
pub fn program_in_front(
    processes: &[FrontProcess],
    first: u32,
    front: Front,
    name: impl Fn(u32) -> Option<String>,
) -> Option<String> {
    match front {
        Front::Group(group) => {
            let shared = group != first
                && processes
                    .iter()
                    .any(|process| process.pid != group && process.group == Some(group));
            if shared { None } else { name(group) }
        }
        Front::Tree => {
            let mut at = *processes.iter().find(|process| process.pid == first)?;
            // Bounded, as reused ids could make the tree a circle.
            for _ in 0..processes.len() {
                let mut children = processes.iter().filter(|child| {
                    // A parent id outlives its process: an older child is someone else's.
                    child.parent == Some(at.pid)
                        && child.pid != at.pid
                        && child.start >= at.start
                        && name(child.pid)
                            .is_none_or(|name| !name.eq_ignore_ascii_case("conhost.exe"))
                });
                let Some(&child) = children.next() else {
                    return name(at.pid);
                };
                if children.next().is_some() || !is_shell_or_wrapper(&name(at.pid)?) {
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
    // The pane's own first process needs no list.
    let processes: Vec<FrontProcess> = if group == first {
        Vec::new()
    } else {
        termoth_pty::process_groups()
            .into_iter()
            .map(|(pid, group)| FrontProcess {
                pid,
                parent: None,
                group: Some(group),
                start: 0,
            })
            .collect()
    };
    program_in_front(
        &processes,
        first,
        Front::Group(group),
        termoth_pty::process_name,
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
            group: None,
            start: process.start_time(),
        })
        .collect();
    program_in_front(&processes, first, Front::Tree, |pid| {
        let process = system.process(Pid::from_u32(pid))?;
        Some(process.name().to_string_lossy().into_owned())
    })
}

/// No way to ask here.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(crate) fn read(_first: u32, _group: Option<u32>) -> Option<String> {
    None
}
