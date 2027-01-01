//! Runs `mthop forget`, `mthop close` and what only reads, and finds `mthop`. `mthop`'s own commands are the only way
//! Termoth changes what is on the bus. The commands run here are a fixed list, and the program gets its arguments
//! directly, never through a shell string. `mthop resume` is not run here: it needs a terminal, so
//! `mthop_resume` starts it in a new pane.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use termoth_pty::{default_shell, is_executable_file, is_scrubbed_nested_agent_env_key};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, MutexGuard, watch};

/// Long enough for a login shell with a slow profile.
const SHELL_LIMIT: Duration = Duration::from_secs(10);
const COMMAND_LIMIT: Duration = Duration::from_secs(15);
/// How long a request waits for the command before it.
const LOCK_WAIT: Duration = Duration::from_secs(2);
/// For each step that only reads the disk, which a stalled mount can hang.
// shortcut: a hung step keeps its blocking thread; search in a child process if stalled mounts
// turn out to happen.
pub(crate) const LOOKUP_LIMIT: Duration = Duration::from_secs(5);
/// For output still in the pipes after the program ended; something it left behind may hold them.
const DRAIN_GRACE: Duration = Duration::from_millis(500);
/// Kept of each output stream, and one byte more to tell that there was more; the rest is read
/// and dropped.
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const PATH_MARKER: &str = "__TERMOTH_PATH__";
/// Understood alike by zsh, bash, `sh` and fish; the markers set the value apart from whatever the
/// profile prints.
const PRINT_PATH: &str = r#"printf '\n__TERMOTH_PATH__%s__TERMOTH_PATH__\n' "$PATH""#;

#[derive(Debug, Clone, Copy)]
pub(crate) enum MthopCommand<'a> {
    /// `mthop forget -- <names>`.
    Forget(&'a [String]),
    /// `mthop close -- <ids>`.
    Close(&'a [String]),
    /// `mthop --version`.
    Version,
}

impl<'a> MthopCommand<'a> {
    fn args(self) -> impl Iterator<Item = &'a str> {
        let (fixed, values): (&[&str], &[String]) = match self {
            Self::Forget(names) => (&["forget", "--"], names),
            Self::Close(ids) => (&["close", "--"], ids),
            Self::Version => (&["--version"], &[]),
        };
        fixed
            .iter()
            .copied()
            .chain(values.iter().map(String::as_str))
    }
}

/// `major.minor.patch`, and whether it is the release: a pre-release sorts before it.
pub(crate) type Version = (u32, u32, u32, bool);

/// Of `mthop --version`, `major.minor.patch` with an optional pre-release; `None` for anything
/// else.
pub(crate) fn version(output: &Output) -> Option<Version> {
    if !output.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?.trim();
    let (core, pre) = match text.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (text, None),
    };
    let mut parts = core.split('.');
    let mut next = || parts.next()?.parse().ok();
    let version = (next()?, next()?, next()?, pre.is_none());
    (parts.next().is_none() && pre != Some("")).then_some(version)
}

/// A run going on, whose answer goes to all who wait for it.
pub(crate) type Waiting<T> = watch::Receiver<Option<T>>;

/// At most one run at a time of something asked of `mthop`.
#[derive(Debug)]
pub(crate) struct SharedRun<T>(Option<Waiting<T>>);

impl<T> Default for SharedRun<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: Send + Sync + 'static> SharedRun<T> {
    /// The run going on, if any. A closed channel is a run that ended.
    pub(crate) fn join(&self) -> Option<Waiting<T>> {
        self.0.clone().filter(|run| run.has_changed().is_ok())
    }

    /// Starts `run` in a task of its own: a client that leaves does not stop what others wait
    /// for.
    pub(crate) fn start(&mut self, run: impl Future<Output = T> + Send + 'static) -> Waiting<T> {
        let (send, receive) = watch::channel(None);
        self.0 = Some(receive.clone());
        tokio::spawn(async move {
            let _ = send.send(Some(run.await));
        });
        receive
    }
}

/// `None` when the run ended without an answer.
pub(crate) async fn answer_of<T: Clone>(mut run: Waiting<T>) -> Option<T> {
    run.wait_for(Option::is_some).await.ok()?.clone()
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
    #[error("searching your shell's PATH took too long")]
    SlowPath,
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

impl Output {
    /// Whether `stdout` was longer than what is kept, so what is there is not all of it.
    pub(crate) fn stdout_cut(&self) -> bool {
        self.stdout.len() > MAX_OUTPUT_BYTES
    }
}

impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Output")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Program {
    pub(crate) path: PathBuf,
    /// The absolute entries of the login shell's `PATH`: `mthop` needs `node` from it.
    pub(crate) search_path: OsString,
    /// The folder it runs in.
    work_dir: PathBuf,
}

/// When a running program has had its time.
#[derive(Debug, Clone)]
pub(crate) enum Limit {
    After(Duration),
    /// Lets a test end the time itself.
    #[cfg(all(test, unix))]
    Signal(std::sync::Arc<tokio::sync::Notify>),
}

impl Limit {
    async fn expired(&self) {
        match self {
            Self::After(time) => tokio::time::sleep(*time).await,
            #[cfg(all(test, unix))]
            Self::Signal(signal) => signal.notified().await,
        }
    }
}

pub(crate) struct MthopRunner {
    /// `None` for the user's own shell.
    shell: Option<PathBuf>,
    /// What children inherit, before the agent session variables are taken out.
    env: Vec<(OsString, OsString)>,
    command_limit: Limit,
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
            command_limit: Limit::After(COMMAND_LIMIT),
            program: Mutex::new(None),
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn with_shell(
        shell: PathBuf,
        env: Vec<(OsString, OsString)>,
        command_limit: Limit,
    ) -> Self {
        Self {
            shell: Some(shell),
            env,
            command_limit,
            program: Mutex::new(None),
        }
    }

    pub(crate) fn with_command_limit(mut self, limit: Duration) -> Self {
        self.command_limit = Limit::After(limit);
        self
    }

    /// Runs an `mthop` command that only reads. Outside any [`Turn`]: it can take long.
    pub(crate) async fn read_only(
        &self,
        program: &Program,
        args: &[&str],
        mthop_home: &Path,
    ) -> Result<Output, RunError> {
        let mut command = self.command(&program.path, &program.work_dir);
        command
            .args(args)
            .env("PATH", &program.search_path)
            .env("MTHOP_HOME", mthop_home);
        run_bounded(command, &self.command_limit).await
    }

    /// `None` when another command does not end within [`LOCK_WAIT`].
    pub(crate) async fn begin(&self) -> Option<Turn<'_>> {
        let program = tokio::time::timeout(LOCK_WAIT, self.program.lock())
            .await
            .ok()?;
        Some(Turn {
            runner: self,
            program,
        })
    }

    fn command(&self, program: &Path, work_dir: &Path) -> Command {
        let mut command = Command::new(program);
        command.env_clear();
        command.current_dir(work_dir);
        for (key, value) in &self.env {
            if !key.to_str().is_some_and(is_scrubbed_nested_agent_env_key) {
                command.env(key, value);
            }
        }
        command
    }

    /// Looks `mthop` up in the `PATH` of the user's login shell: a program started from the
    /// desktop does not have it.
    pub(crate) async fn find(&self) -> Result<Program, RunError> {
        // shortcut: on Windows `mthop` is a `.cmd` shim, which only `cmd.exe` runs; start `node`
        // with its script once Windows needs this.
        if cfg!(windows) {
            return Err(RunError::Unsupported);
        }
        let shell = self.shell.clone();
        let home = self
            .env
            .iter()
            .find(|(key, _)| key == "HOME")
            .map(|(_, value)| PathBuf::from(value));
        let start = tokio::task::spawn_blocking(move || {
            let shell = shell.or_else(|| default_shell().map(|shell| shell.path))?;
            // Never a folder others can write to: a program may load what it finds where it runs.
            let work_dir = home
                .filter(|home| home.is_absolute() && home.is_dir())
                .unwrap_or_else(|| PathBuf::from("/"));
            Some((shell, work_dir))
        });
        let (shell, work_dir) = tokio::time::timeout(LOOKUP_LIMIT, start)
            .await
            .map_err(|_| RunError::SlowPath)?
            .ok()
            .flatten()
            .ok_or(RunError::NoPath)?;
        let mut command = self.command(&shell, &work_dir);
        // Interactive too: version managers set `PATH` in the profile of interactive shells.
        command.args(["-i", "-l", "-c", PRINT_PATH]);
        let output = run_bounded(command, &Limit::After(SHELL_LIMIT))
            .await
            .map_err(|_| RunError::NoPath)?;
        let text = String::from_utf8_lossy(&output.stdout);
        let search_path = text
            .rsplit_once(PATH_MARKER)
            .and_then(|(head, _)| head.rsplit_once(PATH_MARKER))
            .map(|(_, path)| OsString::from(path))
            .ok_or(RunError::NoPath)?;
        let search = tokio::task::spawn_blocking(move || {
            // A relative or empty entry would be read against the folder the program runs in.
            let dirs: Vec<PathBuf> = std::env::split_paths(&search_path)
                .filter(|dir| dir.is_absolute())
                .collect();
            let path = dirs
                .iter()
                .map(|dir| dir.join("mthop"))
                .find(|path| is_executable_file(path))?;
            let search_path = std::env::join_paths(dirs).ok()?;
            Some(Program {
                path,
                search_path,
                work_dir,
            })
        });
        tokio::time::timeout(LOOKUP_LIMIT, search)
            .await
            .map_err(|_| RunError::SlowPath)?
            .ok()
            .flatten()
            .ok_or(RunError::NotInstalled)
    }
}

impl Turn<'_> {
    /// Has the next run look `mthop` up again.
    pub(crate) fn look_again(&mut self) {
        *self.program = None;
    }

    /// Finds `mthop`, and keeps it until a run fails. A miss is looked up again next time, as it
    /// may get installed.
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
        let mut child = self.runner.command(&program.path, &program.work_dir);
        child
            .args(command.args())
            .env("PATH", &program.search_path)
            .env("MTHOP_HOME", mthop_home);
        let result = run_bounded(child, &self.runner.command_limit).await;
        if !result.as_ref().is_ok_and(|output| output.status.success()) {
            // What was found may be what failed: `mthop` or `node` moved or replaced, which shows
            // as an exit of 126 or 127, or as an error of its own from a `node` too old.
            *self.program = None;
        }
        result
    }
}

/// For the tests that make up a shell and an `mthop`.
#[cfg(all(test, unix))]
pub(crate) mod testing {
    use std::error::Error;
    use std::io::Write as _;
    use std::path::Path;
    use std::process::{Command, Stdio};

    /// Written by a child, so no thread of this process ever holds it open for writing while
    /// another forks, which would make running it fail.
    pub(crate) fn script(path: &Path, body: &str) -> Result<(), Box<dyn Error>> {
        let mut writer = Command::new("/bin/sh")
            .args(["-c", "cat > \"$0\" && chmod +x \"$0\""])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()?;
        let mut input = writer.stdin.take().ok_or("no stdin")?;
        writeln!(input, "#!/bin/sh\n{body}")?;
        drop(input);
        if !writer.wait()?.success() {
            return Err("could not write a script".into());
        }
        Ok(())
    }
}

/// A running program, whose process group is killed whole if this is dropped before the leader
/// was reaped: on a time limit, a dropped or panicking run, or the daemon stopping.
struct Group(Child);

impl Group {
    /// Nothing once the leader was reaped, as its id may name another process by then.
    fn kill(&self) {
        kill_group(self.0.id());
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Runs to the end or to `limit`, with no input and bounded output, in a process group of its own.
async fn run_bounded(mut command: Command, limit: &Limit) -> Result<Output, RunError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    crate::sys::start_isolated(command.as_std_mut());
    let mut group = Group(command.spawn().map_err(|_| RunError::NotStarted)?);
    let (Some(out), Some(err)) = (group.0.stdout.take(), group.0.stderr.take()) else {
        return Err(RunError::NotStarted);
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let ended = {
        let drain = async {
            tokio::join!(keep(out, &mut stdout), keep(err, &mut stderr));
        };
        tokio::pin!(drain);
        let ended = async {
            tokio::select! {
                status = group.0.wait() => (status, false),
                () = &mut drain => (group.0.wait().await, true),
            }
        };
        let ended = tokio::select! {
            ended = ended => Some(ended),
            () = limit.expired() => None,
        };
        match ended {
            Some((status, drained)) => {
                if !drained {
                    let _ = tokio::time::timeout(DRAIN_GRACE, drain).await;
                }
                Some(status)
            }
            None => None,
        }
    };
    match ended {
        Some(Ok(status)) => Ok(Output {
            status,
            stdout,
            stderr,
        }),
        Some(Err(_)) => Err(RunError::NotStarted),
        None => {
            group.kill();
            let _ = group.0.kill().await;
            Err(RunError::TimedOut)
        }
    }
}

async fn keep(mut from: impl AsyncRead + Unpin, into: &mut Vec<u8>) {
    let mut chunk = [0_u8; 4096];
    while let Ok(read @ 1..) = from.read(&mut chunk).await {
        let room = (MAX_OUTPUT_BYTES + 1).saturating_sub(into.len());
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
