//! Runs `mthop`'s own commands, the only way Termoth changes what is on the bus. The commands are a
//! fixed list, and the program gets its arguments directly, never through a shell string.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use termoth_pty::{default_shell, is_scrubbed_nested_agent_env_key};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{Mutex, MutexGuard};

/// Long enough for a login shell with a slow profile.
const SHELL_LIMIT: Duration = Duration::from_secs(10);
const COMMAND_LIMIT: Duration = Duration::from_secs(15);
/// For output still in the pipes after the program ended; something it left behind may hold them.
const DRAIN_GRACE: Duration = Duration::from_millis(500);
/// Kept of each output stream; the rest is read and dropped.
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const PATH_MARKER: &str = "__TERMOTH_PATH__";
/// Understood alike by zsh, bash, `sh` and fish; the markers set the value apart from whatever the
/// profile prints.
const PRINT_PATH: &str = r#"printf '\n__TERMOTH_PATH__%s__TERMOTH_PATH__\n' "$PATH""#;

#[derive(Debug, Clone, Copy)]
pub(crate) enum MthopCommand<'a> {
    /// `mthop forget -- <names>`.
    Forget(&'a [String]),
}

impl<'a> MthopCommand<'a> {
    fn args(self) -> impl Iterator<Item = &'a str> {
        let Self::Forget(names) = self;
        ["forget", "--"]
            .into_iter()
            .chain(names.iter().map(String::as_str))
    }
}

/// Why `mthop` gave no result. The texts are shown to the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum RunError {
    #[error("not supported on Windows yet")]
    Unsupported,
    #[error("the login shell did not report its PATH")]
    NoPath,
    #[error("mthop was not found in your shell's PATH")]
    NotInstalled,
    #[error("mthop could not be started")]
    NotStarted,
    #[error("mthop did not finish in time and was stopped")]
    TimedOut,
}

/// What a program printed, not yet redacted.
pub(crate) struct Output {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Output")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
struct Program {
    path: PathBuf,
    /// The login shell's `PATH`: `mthop` needs `node` from it.
    search_path: OsString,
}

pub(crate) struct MthopRunner {
    /// `None` for the user's own shell.
    shell: Option<PathBuf>,
    /// What children inherit, before the agent session variables are taken out.
    env: Vec<(OsString, OsString)>,
    command_limit: Duration,
    /// Where `mthop` was found. Held for a whole [`Turn`], so one command runs at a time.
    program: Mutex<Option<Program>>,
}

/// Without the environment, which holds secrets.
impl std::fmt::Debug for MthopRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MthopRunner").finish_non_exhaustive()
    }
}

/// The right to run `mthop`, until dropped.
#[derive(Debug)]
pub(crate) struct Turn<'a> {
    runner: &'a MthopRunner,
    program: MutexGuard<'a, Option<Program>>,
}

impl MthopRunner {
    pub(crate) fn new() -> Self {
        Self {
            shell: None,
            env: std::env::vars_os().collect(),
            command_limit: COMMAND_LIMIT,
            program: Mutex::new(None),
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn with_shell(
        shell: PathBuf,
        env: Vec<(OsString, OsString)>,
        command_limit: Duration,
    ) -> Self {
        Self {
            shell: Some(shell),
            env,
            command_limit,
            program: Mutex::new(None),
        }
    }

    /// `None` while another command runs.
    pub(crate) fn try_begin(&self) -> Option<Turn<'_>> {
        let program = self.program.try_lock().ok()?;
        Some(Turn {
            runner: self,
            program,
        })
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command.env_clear();
        for (key, value) in &self.env {
            if !key.to_str().is_some_and(is_scrubbed_nested_agent_env_key) {
                command.env(key, value);
            }
        }
        command
    }

    /// Looks `mthop` up in the `PATH` of the user's login shell: a program started from the
    /// desktop does not have it.
    async fn find(&self) -> Result<Program, RunError> {
        // shortcut: on Windows `mthop` is a `.cmd` shim, which only `cmd.exe` runs; start `node`
        // with its script once Windows needs this.
        if cfg!(windows) {
            return Err(RunError::Unsupported);
        }
        let shell = match self.shell.clone() {
            Some(shell) => shell,
            None => tokio::task::spawn_blocking(|| default_shell().map(|shell| shell.path))
                .await
                .ok()
                .flatten()
                .ok_or(RunError::NoPath)?,
        };
        let mut command = self.command(&shell);
        // Interactive too: version managers set `PATH` in the profile of interactive shells.
        command.args(["-i", "-l", "-c", PRINT_PATH]);
        let output = run_bounded(command, SHELL_LIMIT)
            .await
            .map_err(|_| RunError::NoPath)?;
        let text = String::from_utf8_lossy(&output.stdout);
        let search_path = text
            .rsplit_once(PATH_MARKER)
            .and_then(|(head, _)| head.rsplit_once(PATH_MARKER))
            .map(|(_, path)| OsString::from(path))
            .ok_or(RunError::NoPath)?;
        tokio::task::spawn_blocking(move || {
            std::env::split_paths(&search_path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("mthop"))
                .find(|path| is_executable(path))
                .map(|path| Program { path, search_path })
        })
        .await
        .ok()
        .flatten()
        .ok_or(RunError::NotInstalled)
    }
}

impl Turn<'_> {
    /// Finds `mthop`, once. A miss is looked up again next time, as it may get installed.
    pub(crate) async fn locate(&mut self) -> Result<(), RunError> {
        if self.program.is_none() {
            *self.program = Some(self.runner.find().await?);
        }
        Ok(())
    }

    /// Runs `command` on the bus in `mthop_home`.
    pub(crate) async fn run(
        &mut self,
        command: MthopCommand<'_>,
        mthop_home: &Path,
    ) -> Result<Output, RunError> {
        self.locate().await?;
        let program = self.program.as_ref().ok_or(RunError::NotInstalled)?;
        let mut child = self.runner.command(&program.path);
        child
            .args(command.args())
            .env("PATH", &program.search_path)
            .env("MTHOP_HOME", mthop_home)
            .current_dir(mthop_home);
        let result = run_bounded(child, self.runner.command_limit).await;
        if matches!(result, Err(RunError::NotStarted)) {
            // It may have moved, as with an upgrade of `node`.
            *self.program = None;
        }
        result
    }
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Runs to the end or to `limit`, with no input and bounded output, in a process group of its own
/// that is killed whole when the time is up.
async fn run_bounded(mut command: Command, limit: Duration) -> Result<Output, RunError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    crate::sys::start_own_session(command.as_std_mut());
    let mut child = command.spawn().map_err(|_| RunError::NotStarted)?;
    let pid = child.id();
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(RunError::NotStarted);
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let ended = tokio::time::timeout(limit, async {
        let drain = async {
            tokio::join!(keep(out, &mut stdout), keep(err, &mut stderr));
        };
        tokio::pin!(drain);
        tokio::select! {
            status = child.wait() => {
                let _ = tokio::time::timeout(DRAIN_GRACE, drain).await;
                status
            }
            () = &mut drain => child.wait().await,
        }
    })
    .await;
    match ended {
        Ok(Ok(status)) => Ok(Output {
            status,
            stdout,
            stderr,
        }),
        Ok(Err(_)) => Err(RunError::NotStarted),
        Err(_) => {
            kill_group(pid);
            let _ = child.kill().await;
            Err(RunError::TimedOut)
        }
    }
}

async fn keep(mut from: impl AsyncRead + Unpin, into: &mut Vec<u8>) {
    let mut chunk = [0_u8; 4096];
    while let Ok(read @ 1..) = from.read(&mut chunk).await {
        let room = MAX_OUTPUT_BYTES.saturating_sub(into.len());
        into.extend_from_slice(chunk.get(..read.min(room)).unwrap_or_default());
    }
}

/// `pid` leads the group. While any member lives, its id cannot name another group.
fn kill_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid
        .and_then(|pid| i32::try_from(pid).ok())
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    #[cfg(not(unix))]
    let _ = pid;
}
