//! `cargo xtask bench`: headless measurements of the release binaries.
//!
//! Every daemon gets its own temporary directory, an empty environment that points each location
//! inside it, and an explicit socket (or pipe) and database, so nothing belonging to the user's own
//! Termoth is reachable. Slow results never fail the command.

mod client;

use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use termoth_protocol::PaneId;

use self::client::Client;
use super::package::{source_state_skipping, stage_cached_conpty};
use super::{
    copy_if_changed, create_private_dir, default_host_target, non_empty_env, unpredictable_suffix,
    windows_system32, workspace_root,
};

const USAGE: &str = "usage: cargo xtask bench [--target-dir <dir>] [--json]";
const PANE_CHILD_FLAG: &str = "--pane-child";
const CONPTY_CHILD_FLAG: &str = "--conpty-child";
/// Start of the name of the build directory a checkout gets inside the target directory.
const BUILD_DIR_PREFIX: &str = "bench-build-";

const START_SAMPLES: usize = 20;
const ECHO_SAMPLES: usize = 200;
// No count is below 20, where the nearest-rank p95 would be the maximum.
const STREAM_SAMPLES: usize = 20;
const HOOK_SAMPLES: usize = 30;
const PANE_MEMORY_SAMPLES: usize = 20;
const MEMORY_PANES: usize = 8;

// As the terminal receives it: 64 characters and the CR LF it makes of the pane program's LF.
const STREAM_LINE_BYTES: usize = 66;
const STREAM_LINES: usize = 8 * 1024 * 1024 / STREAM_LINE_BYTES;
// Cursor columns that tell what the pane has printed. Stream lines are shorter than both.
const READY_COLUMN: usize = 70;
const DONE_COLUMN: usize = 75;
const ECHOES_PER_LINE: usize = 60;
const STREAM_ID: &str = "output_8_mib";

const BUILD_LIMIT: Duration = Duration::from_secs(30 * 60);
const MEASUREMENT_LIMIT: Duration = Duration::from_secs(10 * 60);
const CONNECT_LIMIT: Duration = Duration::from_secs(10);
const STOP_LIMIT: Duration = Duration::from_secs(10);
const TOOL_LIMIT: Duration = Duration::from_secs(30);
const REMOVE_LIMIT: Duration = Duration::from_secs(5);

/// Longest socket path every supported Unix accepts.
const MAX_SOCKET_PATH_BYTES: usize = 100;

pub(super) fn cmd_bench(args: &[String]) -> Result<(), Box<dyn Error>> {
    let mut target_dir = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            PANE_CHILD_FLAG => return pane_child(),
            CONPTY_CHILD_FLAG => return conpty_child(Path::new(args.next().ok_or(USAGE)?)),
            "--json" => json = true,
            "--target-dir" => target_dir = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            _ => return Err(USAGE.into()),
        }
    }

    let root = workspace_root()?;
    let target_dir = std::path::absolute(
        target_dir
            .or_else(|| non_empty_env("CARGO_TARGET_DIR").map(PathBuf::from))
            .unwrap_or_else(|| root.join("target")),
    )?;
    let read_source =
        || source_state_skipping(&root, |path| is_bench_output(path, &root, &target_dir));
    let source = read_source();
    // One per checkout: in a shared one, cargo can take another worktree's output for fresh.
    let id = format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes()));
    let id = id.get(..16).unwrap_or(&id);
    let build_dir = target_dir.join(format!("{BUILD_DIR_PREFIX}{id}"));
    let binaries = build(&root, &build_dir)?;
    // The build takes long enough for the checkout to move under it.
    let now = read_source();
    if now != source {
        return Err(match now.contains("unknown") {
            true => "git failed while re-reading the source state; nothing was measured",
            false => "the checkout changed during the build; nothing was measured, run bench again",
        }
        .into());
    }
    let results = measure(&binaries)?;

    let report = Report { source, results };
    if json {
        println!("{}", report.to_json());
    } else {
        print!("{}", report.to_table());
    }
    Ok(())
}

/// Whether an untracked file is what building into `target_dir` leaves there. Only a target
/// directory strictly inside the checkout gets the exception: one that is the checkout, or holds
/// it, would cover source files.
fn is_bench_output(path: &Path, root: &Path, target_dir: &Path) -> bool {
    let (Ok(root), Ok(target)) = (fs::canonicalize(root), fs::canonicalize(target_dir)) else {
        return false;
    };
    if target == root || !target.starts_with(&root) {
        return false;
    }
    let Ok(inside) = path.strip_prefix(&target) else {
        return false;
    };
    let mut parts = inside.components().map(|part| part.as_os_str());
    let Some(first) = parts.next() else {
        return false;
    };
    if parts.next().is_none() {
        // What cargo writes beside the build directories.
        return [
            "CACHEDIR.TAG",
            ".rustc_info.json",
            ".future-incompat-report.json",
        ]
        .iter()
        .any(|name| first == *name);
    }
    // `cargo xtask` builds this program there too when `CARGO_TARGET_DIR` names the directory.
    first
        .to_str()
        .is_some_and(|name| name.starts_with(BUILD_DIR_PREFIX))
        || env::current_exe()
            .and_then(fs::canonicalize)
            .is_ok_and(|exe| exe.starts_with(target.join(first)))
}

/// Stages ConPTY into `work/staged`. A process of its own, so that nothing the extractors print
/// reaches the report or the terminal.
fn conpty_child(work: &Path) -> Result<(), Box<dyn Error>> {
    let staged = work.join("staged");
    fs::create_dir(&staged)?;
    stage_cached_conpty(default_host_target()?, work, &staged)
}

fn stage_conpty(profile_dir: &Path) -> Result<(), Box<dyn Error>> {
    let work = Sandbox::create()?;
    let mut child = Command::new(env::current_exe()?);
    child.args(["bench", CONPTY_CHILD_FLAG]).arg(&work.dir);
    let (status, _) = run_bounded(child, &[], false, MEASUREMENT_LIMIT, "ConPTY staging")?;
    if !status.success() {
        return Err(
            "ConPTY could not be prepared from the verified cache; check that \
                    TERMOTH_CONPTY_NUPKG_URL and TERMOTH_CONPTY_NUPKG_SHA256 are unset and that \
                    `cargo xtask stage-conpty` has run"
                .into(),
        );
    }
    for name in ["conpty.dll", "OpenConsole.exe"] {
        // The cause is dropped because it names local paths.
        copy_if_changed(&work.dir.join("staged").join(name), &profile_dir.join(name)).map_err(
            |_| format!("could not copy {name} into the release folder; it may be in use"),
        )?;
    }
    Ok(())
}

/// Program run inside a benchmark pane instead of a shell, so no shell startup file or history is
/// involved. It answers two line commands and leaves when its terminal closes.
fn pane_child() -> Result<(), Box<dyn Error>> {
    let input = io::stdin();
    let mut output = io::stdout().lock();
    // One buffer written at once, so the pane program is not what the stream measurement times.
    let stream = format!(
        "{}{}",
        format!("{}\n", "x".repeat(STREAM_LINE_BYTES - 2)).repeat(STREAM_LINES),
        "z".repeat(DONE_COLUMN)
    );
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(());
        }
        match line.trim() {
            "ready" => write!(output, "{}", "#".repeat(READY_COLUMN))?,
            "go" => output.write_all(stream.as_bytes())?,
            _ => {}
        }
        output.flush()?;
    }
}

#[derive(Debug)]
struct Binaries {
    daemon: PathBuf,
    cli: PathBuf,
    hook: PathBuf,
    pane: PathBuf,
    /// Holds the copies the paths above point to.
    _copies: Sandbox,
}

/// Copies what gets measured out of the build directory, so that a later build cannot change a run
/// under way.
fn copy_binaries(profile_dir: &Path) -> Result<Binaries, Box<dyn Error>> {
    let copies = Sandbox::create()?;
    let copy = |from: &Path, name: &str| -> Result<PathBuf, Box<dyn Error>> {
        let to = copies.dir.join(name);
        fs::copy(from, &to).map_err(|err| format!("could not copy {name} ({:?})", err.kind()))?;
        Ok(to)
    };
    let binary = |name: &str| {
        let file = format!("{name}{}", env::consts::EXE_SUFFIX);
        copy(&profile_dir.join(&file), &file)
    };
    // Elsewhere `libghostty-vt` is linked statically and the system provides the PTY.
    if cfg!(windows) {
        for name in ["ghostty-vt.dll", "conpty.dll", "OpenConsole.exe"] {
            copy(&profile_dir.join(name), name)?;
        }
    }
    Ok(Binaries {
        daemon: binary("termothd")?,
        cli: binary("termoth")?,
        hook: binary("termoth-hook")?,
        pane: copy(
            &env::current_exe()?,
            &format!("pane{}", env::consts::EXE_SUFFIX),
        )?,
        _copies: copies,
    })
}

fn build(root: &Path, target_dir: &Path) -> Result<Binaries, Box<dyn Error>> {
    eprintln!("bench: building release binaries...");
    // Explicit, so a configured build target cannot leave older binaries to be measured.
    let triple = default_host_target()?;
    let mut cargo = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo
        .current_dir(root)
        .args(["build", "--release", "--locked", "--quiet"])
        .args([
            "-p",
            "termoth-daemon",
            "-p",
            "termoth-cli",
            "-p",
            "termoth-hook",
        ])
        .args([
            "--bin",
            "termothd",
            "--bin",
            "termoth",
            "--bin",
            "termoth-hook",
        ])
        .args(["--target", triple, "--target-dir"])
        .arg(target_dir)
        // Build scripts put runtime libraries beside the build directory's binaries.
        .env("CARGO_BUILD_BUILD_DIR", target_dir);
    // Compiler output is dropped because it names local paths.
    let (status, _) = run_bounded(cargo, &[], false, BUILD_LIMIT, "cargo build")?;
    if !status.success() {
        return Err("release build failed; run `cargo build --release` to see why".into());
    }

    let profile_dir = target_dir.join(triple).join("release");
    if cfg!(windows) {
        stage_conpty(&profile_dir)?;
    }
    copy_binaries(&profile_dir)
}

/// Private temporary directory holding everything one daemon may read or write.
#[derive(Debug)]
struct Sandbox {
    dir: PathBuf,
    endpoint: String,
}

impl Sandbox {
    fn create() -> Result<Self, Box<dyn Error>> {
        // Kept short: a Unix socket path has a small length limit.
        let suffix = unpredictable_suffix();
        let token = suffix
            .get(suffix.len().saturating_sub(16)..)
            .unwrap_or(&suffix);
        let dir = env::temp_dir().join(format!("tb-{token}"));
        let endpoint = if cfg!(windows) {
            format!("termoth-bench-{token}")
        } else {
            let socket = dir.join("run").join("d.sock");
            socket
                .to_str()
                .filter(|path| path.len() <= MAX_SOCKET_PATH_BYTES)
                .ok_or("temporary directory path is too long or not UTF-8; shorten TMPDIR")?
                .to_owned()
        };
        let failed = |err: io::Error| format!("temporary directory failed ({:?})", err.kind());
        create_private_dir(&dir).map_err(failed)?;
        // Owned from here on, so a failure below still removes it.
        let sandbox = Self { dir, endpoint };
        for name in ["home", "run", "state", "tmp", "mthop"] {
            create_private_dir(&sandbox.dir.join(name)).map_err(failed)?;
        }
        Ok(sandbox)
    }

    /// A command whose environment holds nothing of the user's.
    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command.env_clear().envs(isolated_env(&self.dir));
        command.current_dir(self.dir.join("home"));
        command
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // Windows refuses to remove files while a process using them is still exiting.
        let retry = if cfg!(windows) {
            REMOVE_LIMIT
        } else {
            Duration::ZERO
        };
        let deadline = Instant::now() + retry;
        while let Err(err) = fs::remove_dir_all(&self.dir)
            && err.kind() != io::ErrorKind::NotFound
        {
            if Instant::now() >= deadline {
                eprintln!(
                    "bench: a temporary `tb-*` directory was left behind ({:?})",
                    err.kind()
                );
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Every variable the daemon side uses to locate files, each pointing inside `dir`.
fn isolated_env(dir: &Path) -> Vec<(&'static str, OsString)> {
    let mut vars: Vec<(&'static str, OsString)> = [
        ("HOME", "home"),
        ("USERPROFILE", "home"),
        ("APPDATA", "home"),
        ("LOCALAPPDATA", "state"),
        ("XDG_CONFIG_HOME", "home"),
        ("XDG_DATA_HOME", "home"),
        ("XDG_CACHE_HOME", "home"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_RUNTIME_DIR", "run"),
        ("MTHOP_HOME", "mthop"),
        ("TMPDIR", "tmp"),
        ("TEMP", "tmp"),
        ("TMP", "tmp"),
    ]
    .into_iter()
    .map(|(name, sub)| (name, dir.join(sub).into_os_string()))
    .collect();
    if cfg!(windows) {
        if let Some(system_root) = env::var_os("SystemRoot") {
            vars.push(("SystemRoot", system_root));
        }
    } else {
        vars.push(("PATH", "/usr/bin:/bin".into()));
        vars.push(("SHELL", "/bin/sh".into()));
    }
    vars
}

fn lock(child: &Mutex<Child>) -> MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The exit status, or `None` if the process is still running after `limit`.
fn wait_exit(child: &Mutex<Child>, limit: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if let Ok(Some(status)) = lock(child).try_wait() {
            return Some(status);
        }
        thread::sleep(Duration::from_micros(200));
    }
    None
}

/// One running benchmark daemon. Dropping it stops the process and removes its directory.
#[derive(Debug)]
struct Daemon {
    child: Arc<Mutex<Child>>,
    // Each message restarts the watchdog's limit; closing the channel ends it.
    watchdog: mpsc::Sender<()>,
    sandbox: Sandbox,
}

impl Daemon {
    /// Starts a daemon on a fresh sandbox. The duration runs from process creation to the first
    /// answered request.
    fn start(binary: &Path) -> Result<(Self, Client, Duration), Box<dyn Error>> {
        let sandbox = Sandbox::create()?;
        let mut command = sandbox.command(binary);
        command
            .arg("--socket")
            .arg(&sandbox.endpoint)
            .arg("--db")
            .arg(sandbox.dir.join("state").join("state.db"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let started = Instant::now();
        let child = command
            .spawn()
            .map_err(|err| format!("could not start termothd ({:?})", err.kind()))?;
        let child = Arc::new(Mutex::new(child));
        let (watchdog, stopped) = mpsc::channel::<()>();
        let watched = Arc::clone(&child);
        // Owned before the watchdog starts, so a failure to start it still stops the daemon.
        let daemon = Self {
            child,
            watchdog,
            sandbox,
        };
        thread::Builder::new()
            .spawn(move || {
                while stopped.recv_timeout(MEASUREMENT_LIMIT).is_ok() {}
                // Killing the daemon ends any read still waiting on it. Does nothing once it
                // exited.
                let _ = lock(&watched).kill();
            })
            .map_err(|err| {
                // Killed outright: asking it to stop could wait with nothing to end the wait.
                let mut child = lock(&daemon.child);
                let _ = child.kill();
                let _ = child.wait();
                format!("could not start a thread ({:?})", err.kind())
            })?;

        let mut client = loop {
            match Client::connect(&daemon.sandbox.endpoint) {
                Ok(client) => break client,
                Err(err) if started.elapsed() >= CONNECT_LIMIT => {
                    return Err(format!("termothd accepted no client ({:?})", err.kind()).into());
                }
                Err(_) => {}
            }
            if !matches!(lock(&daemon.child).try_wait(), Ok(None)) {
                return Err("termothd exited during startup".into());
            }
            thread::sleep(Duration::from_micros(200));
        };
        let pid = client.daemon_pid()?;
        let elapsed = started.elapsed();
        if pid != daemon.pid() {
            return Err("connected to a daemon the benchmark did not start".into());
        }
        Ok((daemon, client, elapsed))
    }

    fn pid(&self) -> u32 {
        lock(&self.child).id()
    }

    /// Gives the next measurement on this daemon a full limit of its own.
    fn renew_limit(&self) {
        let _ = self.watchdog.send(());
    }

    /// Asks the daemon to close its panes and exit; kills it if it does not.
    fn shut_down(&self) -> bool {
        if !matches!(lock(&self.child).try_wait(), Ok(None)) {
            return true;
        }
        // Only the daemon started here is ever told to shut down.
        let asked = Client::connect(&self.sandbox.endpoint).is_ok_and(|mut client| {
            client.daemon_pid().is_ok_and(|pid| pid == self.pid()) && client.shutdown().is_ok()
        });
        if asked && wait_exit(&self.child, STOP_LIMIT).is_some() {
            return true;
        }
        let mut child = lock(&self.child);
        let _ = child.kill();
        let _ = child.wait();
        false
    }

    fn stop(self) -> Result<(), Box<dyn Error>> {
        if self.shut_down() {
            Ok(())
        } else {
            Err("termothd did not stop when asked and was killed".into())
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// Runs a process to completion, killing it after `limit`. Returns its standard output if
/// `capture` is set; otherwise the output is discarded without a pipe.
fn run_bounded(
    mut command: Command,
    input: &[u8],
    capture: bool,
    limit: Duration,
    label: &str,
) -> Result<(ExitStatus, Vec<u8>), Box<dyn Error>> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(if capture {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("could not start {label} ({:?})", err.kind()))?;
    let mut output = None;
    if let Some(mut stdout) = child.stdout.take() {
        let (done, received) = mpsc::channel();
        let reader = thread::Builder::new().spawn(move || {
            let mut bytes = Vec::new();
            let read = stdout.read_to_end(&mut bytes);
            let _ = done.send(read.map(|_| bytes));
        });
        if let Err(err) = reader {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("could not start a thread ({:?})", err.kind()).into());
        }
        output = Some(received);
    }
    let written = child
        .stdin
        .take()
        .map_or(Ok(()), |mut stdin| stdin.write_all(input));
    let child = Mutex::new(child);
    let status = written
        .as_ref()
        .ok()
        .and_then(|()| wait_exit(&child, limit));
    if status.is_none() {
        let _ = lock(&child).kill();
        let _ = wait_exit(&child, STOP_LIMIT);
    }
    written.map_err(|err| format!("could not write to {label} ({:?})", err.kind()))?;
    let status = status.ok_or_else(|| format!("{label} timed out"))?;
    // Bounded on its own: a process left behind by this one can hold the pipe open.
    let bytes = match output {
        Some(output) => output
            .recv_timeout(STOP_LIMIT)
            .map_err(|_| format!("{label} left its output open"))??,
        None => Vec::new(),
    };
    Ok((status, bytes))
}

/// Resident memory of a process in MiB.
fn resident_mib(pid: u32) -> Result<f64, Box<dyn Error>> {
    if cfg!(target_os = "linux") {
        let status = fs::read_to_string(format!("/proc/{pid}/status"))
            .map_err(|err| format!("the memory query failed ({:?})", err.kind()))?;
        let kib: f64 = status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:")?.trim().strip_suffix("kB"))
            .ok_or("the memory query failed")?
            .trim()
            .parse()?;
        return Ok(kib / 1024.0);
    }
    let (command, unit_bytes) = if cfg!(windows) {
        let mut command =
            Command::new(windows_system32().join(r"WindowsPowerShell\v1.0\powershell.exe"));
        command.args(["-NoProfile", "-NonInteractive", "-Command"]);
        command.arg(format!("(Get-Process -Id {pid}).WorkingSet64"));
        (command, 1.0)
    } else {
        let mut command = Command::new("/bin/ps");
        command.args(["-o", "rss=", "-p"]).arg(pid.to_string());
        (command, 1024.0)
    };
    let (status, output) = run_bounded(command, &[], true, TOOL_LIMIT, "the memory query")?;
    if !status.success() {
        return Err("the memory query failed".into());
    }
    let value: f64 = String::from_utf8_lossy(&output).trim().parse()?;
    Ok(value * unit_bytes / (1024.0 * 1024.0))
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Opens an attached pane running [`pane_child`] and waits until it answers.
fn open_pane(
    daemon: &Daemon,
    client: &mut Client,
    program: &Path,
) -> Result<PaneId, Box<dyn Error>> {
    let program = program.to_str().ok_or("xtask path is not UTF-8")?;
    let cwd = daemon.sandbox.dir.join("home");
    let cwd = cwd.to_str().ok_or("temporary directory is not UTF-8")?;
    let pane = client.spawn_pane(program, &["bench", PANE_CHILD_FLAG], cwd)?;
    client.attach(pane)?;
    client.input(pane, b"ready\r")?;
    client.wait_for_cursor(READY_COLUMN)?;
    client.input(pane, b"\r")?;
    client.wait_for_cursor(0)?;
    Ok(pane)
}

#[derive(Debug)]
struct Metric {
    id: &'static str,
    label: String,
    unit: &'static str,
    samples: Vec<f64>,
}

impl Metric {
    fn new(
        id: &'static str,
        label: impl Into<String>,
        unit: &'static str,
        mut samples: Vec<f64>,
    ) -> Self {
        samples.sort_by(f64::total_cmp);
        Self {
            id,
            label: label.into(),
            unit,
            samples,
        }
    }

    fn median(&self) -> f64 {
        let len = self.samples.len();
        let at = |i: usize| self.samples.get(i).copied().unwrap_or(f64::NAN);
        f64::midpoint(at(len.saturating_sub(1) / 2), at(len / 2))
    }

    /// Nearest-rank 95th percentile.
    fn p95(&self) -> f64 {
        let rank = (self.samples.len() * 95).div_ceil(100);
        self.samples
            .get(rank.saturating_sub(1))
            .copied()
            .unwrap_or(f64::NAN)
    }
}

fn measure(binaries: &Binaries) -> Result<Vec<Metric>, Box<dyn Error>> {
    eprintln!("bench: measuring...");
    // The first launch of a freshly built binary pays one-off operating system checks.
    Daemon::start(&binaries.daemon)?.0.stop()?;

    let mut starts = Vec::new();
    let mut idle_memory = Vec::new();
    for _ in 0..START_SAMPLES {
        let (daemon, client, elapsed) = Daemon::start(&binaries.daemon)?;
        starts.push(millis(elapsed));
        idle_memory.push(resident_mib(daemon.pid())?);
        drop(client);
        daemon.stop()?;
    }

    let mut pane_memory = Vec::new();
    for _ in 0..PANE_MEMORY_SAMPLES {
        let (daemon, mut client, _) = Daemon::start(&binaries.daemon)?;
        for _ in 0..MEMORY_PANES {
            open_pane(&daemon, &mut client, &binaries.pane)?;
        }
        pane_memory.push(resident_mib(daemon.pid())?);
        drop(client);
        daemon.stop()?;
    }

    let (daemon, mut client, _) = Daemon::start(&binaries.daemon)?;
    let pane = open_pane(&daemon, &mut client, &binaries.pane)?;
    daemon.renew_limit();
    let echoes = measure_echo(&mut client, pane)?;
    daemon.renew_limit();
    let streams = measure_stream(&mut client, pane)?;
    daemon.renew_limit();
    let hooks = measure_hook(&daemon, binaries, pane)?;
    drop(client);
    daemon.stop()?;

    Ok(vec![
        Metric::new(
            "daemon_start",
            "daemon start to first reply (warm cache)",
            "ms",
            starts,
        ),
        Metric::new(
            "echo_round_trip",
            "input to echoed cursor update",
            "ms",
            echoes,
        ),
        Metric::new(STREAM_ID, "8 MiB output through PTY and VT", "ms", streams),
        Metric::new("hook_run", "termoth-hook start to exit", "ms", hooks),
        Metric::new("memory_idle", "daemon memory, no panes", "MiB", idle_memory),
        Metric::new(
            "memory_panes",
            format!("daemon memory, {MEMORY_PANES} idle panes"),
            "MiB",
            pane_memory,
        ),
    ])
}

/// Types one character at a time; the terminal line discipline echoes it.
fn measure_echo(client: &mut Client, pane: PaneId) -> Result<Vec<f64>, Box<dyn Error>> {
    let mut samples = Vec::new();
    let mut column = 0;
    while samples.len() < ECHO_SAMPLES {
        column += 1;
        let started = Instant::now();
        client.input(pane, b"a")?;
        client.wait_for_cursor(column)?;
        samples.push(millis(started.elapsed()));
        if column == ECHOES_PER_LINE || samples.len() == ECHO_SAMPLES {
            client.input(pane, b"\r")?;
            client.wait_for_cursor(0)?;
            column = 0;
        }
    }
    Ok(samples)
}

fn measure_stream(client: &mut Client, pane: PaneId) -> Result<Vec<f64>, Box<dyn Error>> {
    let mut samples = Vec::new();
    for _ in 0..STREAM_SAMPLES {
        let started = Instant::now();
        client.input(pane, b"go\r")?;
        client.wait_for_cursor(DONE_COLUMN)?;
        samples.push(millis(started.elapsed()));
        client.input(pane, b"\r")?;
        client.wait_for_cursor(0)?;
    }
    Ok(samples)
}

fn measure_hook(
    daemon: &Daemon,
    binaries: &Binaries,
    pane: PaneId,
) -> Result<Vec<f64>, Box<dyn Error>> {
    let run = || -> Result<f64, Box<dyn Error>> {
        let mut hook = daemon.sandbox.command(&binaries.hook);
        hook.args(["--agent", "claude", "--event", "Notification"])
            .arg("--pane-id")
            .arg(pane.0.to_string())
            .arg("--socket")
            .arg(&daemon.sandbox.endpoint);
        let started = Instant::now();
        let (status, _) = run_bounded(
            hook,
            br#"{"hook_event_name":"Notification","message":"bench"}"#,
            true,
            TOOL_LIMIT,
            "termoth-hook",
        )?;
        let elapsed = millis(started.elapsed());
        if !status.success() {
            return Err("termoth-hook failed".into());
        }
        Ok(elapsed)
    };
    run()?; // Warm-up, not counted.
    let samples = (0..HOOK_SAMPLES)
        .map(|_| run())
        .collect::<Result<Vec<_>, _>>()?;

    // The hook exits successfully even when delivery fails, so count what the daemon recorded.
    let mut query = daemon.sandbox.command(&binaries.cli);
    query
        .args(["hooks", "--json", "--limit", "1000", "--socket"])
        .arg(&daemon.sandbox.endpoint);
    let (status, output) = run_bounded(query, &[], true, TOOL_LIMIT, "termoth hooks")?;
    let recorded = String::from_utf8_lossy(&output)
        .matches("\"hook_event_id\"")
        .count();
    if !status.success() || recorded != HOOK_SAMPLES + 1 {
        return Err(format!(
            "the daemon recorded {recorded} of {} hook events",
            HOOK_SAMPLES + 1
        )
        .into());
    }
    Ok(samples)
}

const NOT_COVERED: [&str; 4] = [
    "app startup",
    "frame rate",
    "key-to-pixel latency",
    "GPU rendering",
];

/// Build of this program, which decodes the daemon's frames inside the timed sections.
const CLIENT_BUILD: &str = if cfg!(debug_assertions) {
    "debug"
} else {
    "release"
};

/// What the commit and tree lines cannot tell about the measured code.
fn source_note(source: &str) -> Option<&'static str> {
    if source.contains("unknown") {
        Some(
            "git could not describe the source: the measured code is not identified, and changes \
             during the build cannot be ruled out",
        )
    } else if source.contains("tree dirty") {
        Some(
            "uncommitted changes: the commit alone does not identify the measured code, and \
             edits made during the build cannot be detected unless they moved the commit",
        )
    } else {
        None
    }
}

#[derive(Debug)]
struct Report {
    source: String,
    results: Vec<Metric>,
}

impl Report {
    /// Stream size over the median time it took, in MiB/s.
    fn output_rate(&self) -> Option<f64> {
        let mib = (STREAM_LINES * STREAM_LINE_BYTES) as f64 / (1024.0 * 1024.0);
        let stream = self.results.iter().find(|m| m.id == STREAM_ID)?;
        Some(mib * 1000.0 / stream.median())
    }

    fn to_table(&self) -> String {
        let mut out = format!(
            "\nTermoth bench\nos {}\narch {}\nprofile release\nmeasuring client {CLIENT_BUILD} build\n{}",
            env::consts::OS,
            env::consts::ARCH,
            self.source
        );
        if let Some(note) = source_note(&self.source) {
            out.push_str(&format!("note: {note}\n"));
        }
        out.push('\n');
        out.push_str(&format!(
            "{:<42} {:>7} {:>10} {:>10}  {}\n",
            "measurement", "samples", "median", "p95", "unit"
        ));
        for metric in &self.results {
            out.push_str(&format!(
                "{:<42} {:>7} {:>10.2} {:>10.2}  {}\n",
                metric.label,
                metric.samples.len(),
                metric.median(),
                metric.p95(),
                metric.unit
            ));
        }
        if let Some(rate) = self.output_rate() {
            out.push_str(&format!(
                "\nOutput throughput at the median time: {rate:.1} MiB/s\n"
            ));
        }
        out.push_str(&format!("\nNot covered: {}.\n", NOT_COVERED.join(", ")));
        out
    }

    fn to_json(&self) -> String {
        // Every string here is fixed text, a number or `git` output: nothing needs escaping.
        let source: String = self
            .source
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(name, value)| format!("\"{name}\":\"{value}\","))
            .collect();
        let note = source_note(&self.source)
            .map_or_else(String::new, |note| format!("\"source_note\":\"{note}\","));
        let results: Vec<String> = self
            .results
            .iter()
            .map(|m| {
                format!(
                    "{{\"id\":\"{}\",\"unit\":\"{}\",\"samples\":{},\"median\":{:.3},\"p95\":{:.3}}}",
                    m.id,
                    m.unit,
                    m.samples.len(),
                    m.median(),
                    m.p95()
                )
            })
            .collect();
        let rate = self.output_rate().map_or_else(String::new, |rate| {
            format!("\"output_mib_per_s\":{rate:.1},")
        });
        format!(
            "{{\"os\":\"{}\",\"arch\":\"{}\",\"profile\":\"release\",\"client_build\":\"{CLIENT_BUILD}\",{source}{note}{rate}\"not_covered\":[\"{}\"],\"results\":[{}]}}",
            env::consts::OS,
            env::consts::ARCH,
            NOT_COVERED.join("\",\""),
            results.join(",")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_build_output_inside_the_checkout_is_left_out_of_the_tree_state()
    -> Result<(), Box<dyn Error>> {
        let dir = env::temp_dir().join(format!("tb-test-{}", unpredictable_suffix()));
        // Named like a build folder, which a target directory above the checkout must not match.
        fs::create_dir_all(dir.join("release").join("out"))?;
        let dir = fs::canonicalize(dir)?;
        let root = dir.join("release");
        for target in [&root, &dir] {
            for file in ["src/new.rs", "bench-build-0/new.rs", "CACHEDIR.TAG"] {
                assert!(!is_bench_output(&root.join(file), &root, target), "{file}");
            }
        }
        let out = root.join("out");
        for file in ["bench-build-0/termothd", ".future-incompat-report.json"] {
            assert!(is_bench_output(&out.join(file), &root, &out), "{file}");
        }
        for file in [
            "new.rs",
            "release/new.rs",
            "x86_64-unknown-linux-gnu/new.rs",
        ] {
            assert!(!is_bench_output(&out.join(file), &root, &out), "{file}");
        }
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn benchmark_processes_locate_everything_inside_their_sandbox() {
        let dir = env::temp_dir().join("sandbox");
        for (name, value) in isolated_env(&dir) {
            if !["PATH", "SHELL", "SystemRoot"].contains(&name) {
                assert!(Path::new(&value).starts_with(&dir), "{name}");
            }
        }
    }
}
