//! Which programs a person started in a shell's terminal, told from the shell's own helpers.

use std::collections::HashMap;

/// A program a person started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub name: String,
    /// Another user's, as one started with `sudo` is: ending the terminal may leave it running.
    pub may_stay: bool,
}

/// What runs under one terminal's first process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellJobs {
    /// The name of that process, which need not be a shell.
    pub leader: String,
    pub job: Option<Job>,
}

/// A process of a terminal's session.
#[cfg(unix)]
pub(crate) struct Member {
    pub(crate) pid: u32,
    pub(crate) group: libc::pid_t,
    pub(crate) session: libc::pid_t,
}

/// What an input or output of a process is.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stream {
    /// The terminal of its session.
    Terminal,
    File,
    /// A pipe, a socket, a device such as `/dev/null`, or nothing.
    Other,
    /// The OS will not tell.
    Hidden,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Clone, Copy)]
pub(crate) struct Holds {
    pub(crate) foreign: bool,
    pub(crate) foreground: bool,
    pub(crate) input: Stream,
    pub(crate) output: Stream,
}

/// What runs under each of `shells`, read in one pass. A shell is left out when it cannot be read,
/// and all of them where the OS has no sessions. Never reads arguments or environment.
///
/// A job is a process in front at the terminal; one of another user; or one whose output is the
/// terminal, or that reads it and writes a file. A prompt's background workers answer through
/// pipes or write nowhere, so an idle shell has none. In doubt it is not a job: closing the
/// terminal ends it either way.
#[must_use]
pub fn shell_jobs(shells: &[u32]) -> HashMap<u32, ShellJobs> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        read(shells)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = shells;
        HashMap::new()
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn read(shells: &[u32]) -> HashMap<u32, ShellJobs> {
    let leaders: Vec<libc::pid_t> = shells
        .iter()
        .filter_map(|&pid| libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 1))
        .collect();
    let members = crate::sys::session_members(&leaders);
    leaders
        .into_iter()
        .filter_map(|leader| {
            let shell = u32::try_from(leader).ok()?;
            members.iter().find(|member| member.pid == shell)?;
            let found = ShellJobs {
                leader: crate::sys::member_name(shell)?,
                job: job_of(leader, shell, &members),
            };
            Some((shell, found))
        })
        .collect()
}

/// The one job to name: another user's first, then the one in front.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn job_of(leader: libc::pid_t, shell: u32, members: &[Member]) -> Option<Job> {
    let held: Vec<(&Member, Holds)> = members
        .iter()
        .filter(|member| member.session == leader && member.pid != shell)
        .filter_map(|member| Some((member, crate::sys::member_holds(member)?)))
        .collect();
    let mut jobs: Vec<(u8, bool, u32)> = held
        .iter()
        .filter_map(|&(member, holds)| {
            // The shell's own group has its command substitutions, whoever they run as.
            let apart = member.group != leader;
            let rank = if apart && holds.foreign {
                0
            } else if apart && holds.foreground {
                1
            } else if holds.foreign {
                return None;
            } else {
                // A pipeline reads the terminal in one process and writes the file in another.
                let with_it = |test: fn(Holds) -> bool| {
                    held.iter().any(|&(other, its)| {
                        (other.pid == member.pid || (apart && other.group == member.group))
                            && test(its)
                    })
                };
                let shows = holds.output == Stream::Terminal || holds.input == Stream::Hidden;
                let saves = with_it(|its| its.input == Stream::Terminal)
                    && with_it(|its| its.output == Stream::File);
                if !(shows || saves) {
                    return None;
                }
                2
            };
            let follower = libc::pid_t::try_from(member.pid) != Ok(member.group);
            Some((rank, follower, member.pid))
        })
        .collect();
    jobs.sort_unstable();
    jobs.into_iter().find_map(|(rank, _, pid)| {
        Some(Job {
            name: crate::sys::member_name(pid)?,
            may_stay: rank == 0,
        })
    })
}
