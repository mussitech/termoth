#![forbid(unsafe_code)]

use std::env;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Instant;

use clap::{Parser, error::ErrorKind as ClapErrorKind};
use termoth_daemon::{IpcEndpoint, PANE_ID_ENV, PANE_INSTANCE_ENV, default_ipc_endpoint};
use termoth_hook::{
    DEFAULT_HOOK_TIMEOUT_MS, FAIL_CLOSED_PASSTHROUGH_JSON, HookAgent, HookEventKind,
    HookRunOptions, MAX_HOOK_STDIN_BYTES, execute_hook_bytes_after,
    execute_hook_bytes_with_daemon_wait, pane_of_daemon, read_bounded_stdin,
};
use termoth_protocol::PaneId;

#[derive(Debug, Parser)]
#[command(
    name = "termoth-hook",
    version,
    about = "Fail-closed external agent hook bridge over owner-only Termoth daemon IPC"
)]
struct Cli {
    /// External agent CLI invoking this hook.
    #[arg(long, value_enum, ignore_case = true)]
    agent: HookAgent,
    /// Optional hook event name override (e.g. PermissionRequest, PreToolUse, PostToolUse, Stop, Notification).
    #[arg(long)]
    event: Option<String>,
    /// Optional Termoth pane ID that owns this agent session.
    #[arg(long = "pane-id")]
    pane_id: Option<u64>,
    /// Maximum time to await user approval resolution in milliseconds. Without it, the time set
    /// in Termoth's Settings, else 2 minutes.
    #[arg(long = "timeout-ms")]
    timeout_ms: Option<u64>,
    /// Override the Unix domain socket path or Windows named pipe endpoint.
    #[arg(long)]
    socket: Option<String>,
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            if matches!(
                err.kind(),
                ClapErrorKind::DisplayHelp | ClapErrorKind::DisplayVersion
            ) {
                let _ = err.print();
                return ExitCode::SUCCESS;
            }
            write_stdout_line(FAIL_CLOSED_PASSTHROUGH_JSON);
            return ExitCode::SUCCESS;
        }
    };

    // Fail closed immediately if stdin exceeds MAX_HOOK_STDIN_BYTES or fails to read.
    let raw_stdin = match read_bounded_stdin(io::stdin(), MAX_HOOK_STDIN_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => {
            write_stdout_line(FAIL_CLOSED_PASSTHROUGH_JSON);
            return ExitCode::SUCCESS;
        }
    };

    // Fail closed immediately if an explicit `--socket` override fails endpoint validation
    // (never silently fall back to the default socket when an explicit endpoint was rejected).
    let endpoint = match cli.socket.as_deref() {
        Some(raw) => match IpcEndpoint::from_arg(raw) {
            Ok(ep) => Some(ep),
            Err(_) => {
                write_stdout_line(FAIL_CLOSED_PASSTHROUGH_JSON);
                return ExitCode::SUCCESS;
            }
        },
        None => None,
    };

    let event_override = cli
        .event
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(HookEventKind::parse);

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => {
            write_stdout_line(FAIL_CLOSED_PASSTHROUGH_JSON);
            return ExitCode::SUCCESS;
        }
    };

    // `--pane-id` is taken as given; the environment's pane only from the daemon that set it.
    let started = Instant::now();
    let pane_id = match (resolve_pane_id(cli.pane_id), cli.pane_id) {
        (Some(id), None) => {
            let endpoint = endpoint.clone().or_else(|| default_ipc_endpoint().ok());
            let instance = env::var(PANE_INSTANCE_ENV).ok();
            endpoint.and_then(|endpoint| {
                runtime.block_on(pane_of_daemon(&endpoint, id, instance.as_deref()))
            })
        }
        (id, _) => id,
    };
    let spent = started.elapsed();

    let options = HookRunOptions {
        agent: cli.agent,
        event_override,
        pane_id,
        timeout_ms: cli.timeout_ms.unwrap_or(DEFAULT_HOOK_TIMEOUT_MS),
        endpoint,
    };

    let output = runtime.block_on(async {
        if cli.timeout_ms.is_some() {
            execute_hook_bytes_after(&raw_stdin, &options, spent).await
        } else {
            execute_hook_bytes_with_daemon_wait(&raw_stdin, &options, spent).await
        }
    });
    write_stdout_line(&output);
    ExitCode::SUCCESS
}

fn write_stdout_line(output: &str) {
    if let Err(err) = writeln!(io::stdout().lock(), "{output}")
        && err.kind() != io::ErrorKind::BrokenPipe
    {
        tracing::debug!(error_kind = ?err.kind(), "failed writing hook output to stdout");
    }
}

fn resolve_pane_id(cli_pane_id: Option<u64>) -> Option<PaneId> {
    if let Some(id) = cli_pane_id {
        return (id > 0).then_some(PaneId(id));
    }
    let raw = env::var(PANE_ID_ENV).ok()?;
    let trimmed = raw.trim();
    let numeric = trimmed.strip_prefix("pane-").unwrap_or(trimmed);
    let id = numeric.parse::<u64>().ok()?;
    (id > 0).then_some(PaneId(id))
}
