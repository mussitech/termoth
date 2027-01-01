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

use self::client::Client;
use super::package::source_state;
use super::{
    copy_if_changed, create_private_dir, load_vt_manifest, non_empty_env, resolve_windows_bin_dir,
    unpredictable_suffix, workspace_root,
};

const USAGE: &str = "usage: cargo xtask bench [--target-dir <dir>] [--json]";
const PANE_CHILD_FLAG: &str = "--pane-child";

const START_SAMPLES: usize = 20;
const ECHO_SAMPLES: usize = 200;
const STREAM_SAMPLES: usize = 10;
const HOOK_SAMPLES: usize = 30;
const PANE_MEMORY_SAMPLES: usize = 5;
const MEMORY_PANES: usize = 8;

const STREAM_LINE_BYTES: usize = 66;
const STREAM_LINES: usize = 8 * 1024 * 1024 / STREAM_LINE_BYTES;
// Cursor columns that tell what the pane has printed. Stream lines are shorter than both.
const READY_COLUMN: usize = 70;
const DONE_COLUMN: usize = 75;
const ECHOES_PER_LINE: u64 = 60;
const STREAM_ID: &str = "output_8_mib";

const BUILD_LIMIT: Duration = Duration::from_secs(30 * 60);
const DAEMON_LIFETIME: Duration = Duration::from_secs(180);
const CONNECT_LIMIT: Duration = Duration::from_secs(10);
const STOP_LIMIT: Duration = Duration::from_secs(10);
const TOOL_LIMIT: Duration = Duration::from_secs(30);

/// Longest socket path every supported Unix accepts.
const MAX_SOCKET_PATH_BYTES: usize = 100;

pub(super) fn cmd_bench(args: &[String]) -> Result<(), Box<dyn Error>> {
    let mut target_dir = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            PANE_CHILD_FLAG => return pane_child(),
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
    let source = source_state(&root, &target_dir);
    let binaries = build(&root, &target_dir)?;
    let results = measure(&binaries)?;

    let report = Report { source, results };
    if json {
        println!("{}", report.to_json());
    } else {
        print!("{}", report.to_table());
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
        format!("{}\r\n", "x".repeat(STREAM_LINE_BYTES - 2)).repeat(STREAM_LINES),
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
}

fn build(root: &Path, target_dir: &Path) -> Result<Binaries, Box<dyn Error>> {
    eprintln!("bench: building release binaries...");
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
        .arg("--target-dir")
        .arg(target_dir);
    // Compiler output is dropped because it names local paths.
    let (status, _) = run_bounded(cargo, &[], BUILD_LIMIT, "cargo build")?;
    if !status.success() {
        return Err("release build failed; run `cargo build --release` to see why".into());
    }

    let profile_dir = target_dir.join("release");
    if cfg!(windows) {
        let bin_dir = resolve_windows_bin_dir(&load_vt_manifest(root)?, None)
            .map_err(|_| "libghostty-vt is not cached; run `cargo xtask fetch-vt` first")?;
        copy_if_changed(
            &bin_dir.join("ghostty-vt.dll"),
            &profile_dir.join("ghostty-vt.dll"),
        )
        .map_err(|_| "could not stage ghostty-vt.dll beside the release binaries")?;
    }
    let binary = |name: &str| profile_dir.join(format!("{name}{}", env::consts::EXE_SUFFIX));
    Ok(Binaries {
        daemon: binary("termothd"),
        cli: binary("termoth"),
        hook: binary("termoth-hook"),
        pane: env::current_exe()?,
    })
}

/// Private temporary directory holding everything one daemon may read or write.
#[derive(Debug)]
struct Sandbox {
    dir: PathBuf,
    endpoint: String,
}

impl Sandbox {
    const SUBDIRS: [&str; 5] = ["home", "run", "state", "tmp", "mthop"];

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
            let socket = socket
                .to_str()
                .filter(|path| path.len() <= MAX_SOCKET_PATH_BYTES)
                .ok_or("temporary directory path is too long or not UTF-8; shorten TMPDIR")?;
            socket.to_owned()
        };
        let failed = |err: io::Error| format!("temporary directory failed ({:?})", err.kind());
        create_private_dir(&dir).map_err(failed)?;
        // Owned from here on, so a failure below still removes it.
        let sandbox = Self { dir, endpoint };
        for name in Self::SUBDIRS {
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
        if let Err(err) = fs::remove_dir_all(&self.dir)
            && err.kind() != io::ErrorKind::NotFound
        {
            eprintln!(
                "bench: a temporary `tb-*` directory was left behind ({:?})",
                err.kind()
            );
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

fn wait_exit(child: &Mutex<Child>, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if !matches!(lock(child).try_wait(), Ok(None)) {
            return true;
        }
        thread::sleep(Duration::from_millis(1));
    }
    false
}

/// One running benchmark daemon. Dropping it stops the process and removes its directory.
#[derive(Debug)]
struct Daemon {
    child: Arc<Mutex<Child>>,
    // Closing this channel ends the watchdog.
    _watchdog: mpsc::Sender<()>,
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
        // Killing the daemon ends any read still waiting on it.
        thread::spawn(move || {
            if stopped.recv_timeout(DAEMON_LIFETIME) == Err(mpsc::RecvTimeoutError::Timeout) {
                let _ = lock(&watched).kill();
            }
        });
        let daemon = Self {
            child,
            _watchdog: watchdog,
            sandbox,
        };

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
        if pid != u64::from(daemon.pid()) {
            return Err("connected to a daemon the benchmark did not start".into());
        }
        Ok((daemon, client, elapsed))
    }

    fn pid(&self) -> u32 {
        lock(&self.child).id()
    }

    /// Asks the daemon to close its panes and exit; kills it if it does not.
    fn shut_down(&self) -> bool {
        if !matches!(lock(&self.child).try_wait(), Ok(None)) {
            return true;
        }
        let asked = Client::connect(&self.sandbox.endpoint)
            .is_ok_and(|mut client| client.shutdown().is_ok());
        if asked && wait_exit(&self.child, STOP_LIMIT) {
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

/// Runs a process to completion, killing it after `limit`, and returns its standard output.
fn run_bounded(
    mut command: Command,
    input: &[u8],
    limit: Duration,
    label: &str,
) -> Result<(ExitStatus, Vec<u8>), Box<dyn Error>> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("could not start {label} ({:?})", err.kind()))?;
    let (done, output) = mpsc::channel();
    if let Some(mut stdout) = child.stdout.take() {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = stdout.read_to_end(&mut bytes);
            let _ = done.send(read.map(|_| bytes));
        });
    }
    let written = child
        .stdin
        .take()
        .map_or(Ok(()), |mut stdin| stdin.write_all(input));
    let output = output.recv_timeout(limit);
    if output.is_err() || written.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    written.map_err(|err| format!("could not write to {label} ({:?})", err.kind()))?;
    let bytes = output.map_err(|_| format!("{label} timed out"))??;
    Ok((status, bytes))
}

/// Resident memory of a process in MiB.
fn resident_mib(pid: u32) -> Result<f64, Box<dyn Error>> {
    let (command, unit_bytes) = if cfg!(windows) {
        let system_root = env::var_os("SystemRoot").ok_or("SystemRoot is unset")?;
        let mut command = Command::new(
            PathBuf::from(system_root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
        );
        command.args(["-NoProfile", "-NonInteractive", "-Command"]);
        command.arg(format!("(Get-Process -Id {pid}).WorkingSet64"));
        (command, 1.0)
    } else {
        let mut command = Command::new("ps");
        command.args(["-o", "rss=", "-p"]).arg(pid.to_string());
        (command, 1024.0)
    };
    let (status, output) = run_bounded(command, &[], TOOL_LIMIT, "the memory query")?;
    let value: f64 = String::from_utf8_lossy(&output).trim().parse()?;
    if !status.success() {
        return Err("the memory query failed".into());
    }
    Ok(value * unit_bytes / (1024.0 * 1024.0))
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Opens an attached pane running [`pane_child`] and waits until it answers.
fn open_pane(daemon: &Daemon, client: &mut Client, program: &Path) -> Result<u64, Box<dyn Error>> {
    let program = program.to_str().ok_or("xtask path is not UTF-8")?;
    let cwd = daemon.sandbox.dir.join("home");
    let cwd = cwd.to_str().ok_or("temporary directory is not UTF-8")?;
    let pane = client.spawn_pane(program, &["bench", PANE_CHILD_FLAG], cwd)?;
    client.attach(pane)?;
    client.input(pane, b"ready\r")?;
    client.wait_for_cursor(READY_COLUMN as u64)?;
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
    let echoes = measure_echo(&mut client, pane)?;
    let streams = measure_stream(&mut client, pane)?;
    let hooks = measure_hook(&daemon, binaries, pane)?;
    drop(client);
    daemon.stop()?;

    Ok(vec![
        Metric::new(
            "cold_start",
            "daemon cold start to first reply",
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
fn measure_echo(client: &mut Client, pane: u64) -> Result<Vec<f64>, Box<dyn Error>> {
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

fn measure_stream(client: &mut Client, pane: u64) -> Result<Vec<f64>, Box<dyn Error>> {
    let mut samples = Vec::new();
    for _ in 0..STREAM_SAMPLES {
        let started = Instant::now();
        client.input(pane, b"go\r")?;
        client.wait_for_cursor(DONE_COLUMN as u64)?;
        samples.push(millis(started.elapsed()));
        client.input(pane, b"\r")?;
        client.wait_for_cursor(0)?;
    }
    Ok(samples)
}

fn measure_hook(
    daemon: &Daemon,
    binaries: &Binaries,
    pane: u64,
) -> Result<Vec<f64>, Box<dyn Error>> {
    let run = || -> Result<f64, Box<dyn Error>> {
        let mut hook = daemon.sandbox.command(&binaries.hook);
        hook.args(["--agent", "claude", "--event", "Notification"])
            .arg("--pane-id")
            .arg(pane.to_string())
            .arg("--socket")
            .arg(&daemon.sandbox.endpoint);
        let started = Instant::now();
        let (status, _) = run_bounded(
            hook,
            br#"{"hook_event_name":"Notification","message":"bench"}"#,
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
    let (status, output) = run_bounded(query, &[], TOOL_LIMIT, "termoth hooks")?;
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

const NOT_COVERED: &str = "app startup, frame rate, key-to-pixel latency, GPU rendering";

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

    /// The source state as `(name, value)` pairs, such as `commit` and `tree`.
    fn source_fields(&self) -> impl Iterator<Item = (&str, &str)> {
        self.source.lines().filter_map(|line| line.split_once(' '))
    }

    fn to_table(&self) -> String {
        let mut out = format!(
            "\nTermoth bench\nos {}\narch {}\nprofile release\n{}\n",
            env::consts::OS,
            env::consts::ARCH,
            self.source
        );
        out.push_str(&format!(
            "{:<38} {:>7} {:>10} {:>10}  {}\n",
            "measurement", "samples", "median", "p95", "unit"
        ));
        for metric in &self.results {
            out.push_str(&format!(
                "{:<38} {:>7} {:>10.2} {:>10.2}  {}\n",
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
        out.push_str(&format!("\nNot covered: {NOT_COVERED}.\n"));
        out
    }

    fn to_json(&self) -> String {
        // Every string here is fixed text, a number or `git` output: nothing needs escaping.
        let source: String = self
            .source_fields()
            .map(|(name, value)| format!("\"{name}\":\"{value}\","))
            .collect();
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
            "{{\"os\":\"{}\",\"arch\":\"{}\",\"profile\":\"release\",{source}{rate}\"results\":[{}]}}",
            env::consts::OS,
            env::consts::ARCH,
            results.join(",")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn benchmark_processes_locate_everything_inside_their_sandbox() {
        let dir = env::temp_dir().join("sandbox");
        let vars = isolated_env(&dir);
        for required in [
            "HOME",
            "USERPROFILE",
            "LOCALAPPDATA",
            "XDG_RUNTIME_DIR",
            "XDG_STATE_HOME",
            "MTHOP_HOME",
        ] {
            assert!(vars.iter().any(|(name, _)| *name == required), "{required}");
        }
        for (name, value) in vars {
            if !["PATH", "SHELL", "SystemRoot"].contains(&name) {
                assert!(Path::new(&value).starts_with(&dir), "{name}");
            }
        }
    }
}
