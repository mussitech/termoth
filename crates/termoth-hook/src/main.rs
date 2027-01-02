#![forbid(unsafe_code)]

use std::env;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Instant;

use clap::{Parser, error::ErrorKind as ClapErrorKind};
use termoth_daemon::{IpcEndpoint, PANE_ID_ENV, PANE_INSTANCE_ENV, default_ipc_endpoint};
use termoth_hook::{
    Cause, DAEMON_WAIT_TIMEOUT, FAIL_CLOSED_PASSTHROUGH_JSON, HookAgent, HookAnswer, HookEventKind,
    HookRunOptions, MAX_HOOK_STDIN_BYTES, answer_for, pane_of_daemon, read_bounded_stdin,
    run_hook_bytes_from, unsent_answer,
};
use termoth_protocol::PaneId;

/// The exit code Claude Code and Codex read as "block this".
const BLOCK_EXIT_CODE: u8 = 2;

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
    /// in Termoth's Settings, else 2 minutes, and never over 25 seconds for agy. Keep it below the
    /// time the agent gives its hooks.
    #[arg(long = "timeout-ms")]
    timeout_ms: Option<u64>,
    /// Override the Unix domain socket path or Windows named pipe endpoint.
    #[arg(long)]
    socket: Option<String>,
}

fn main() -> ExitCode {
    // The agent's time for the hook runs from here, not from when the payload was read and rated.
    let started = Instant::now();
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            // Help and version go to stdout, a wrong command line to stderr.
            let _ = err.print();
            if !matches!(
                err.kind(),
                ClapErrorKind::DisplayHelp | ClapErrorKind::DisplayVersion
            ) {
                write_stdout_line(FAIL_CLOSED_PASSTHROUGH_JSON);
            }
            return ExitCode::SUCCESS;
        }
    };

    // An explicit `--socket` that fails validation is a setup error: never fall back silently.
    let endpoint = match cli.socket.as_deref() {
        Some(raw) => match IpcEndpoint::from_arg(raw) {
            Ok(ep) => Some(ep),
            Err(err) => {
                write_stderr_line(&format!("termoth-hook: invalid --socket: {err}"));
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
    if matches!(event_override, Some(HookEventKind::Other(_))) {
        write_stderr_line(
            "termoth-hook: unknown --event, so nothing is asked; use PermissionRequest, \
             PreToolUse, PostToolUse, Stop or Notification",
        );
    }

    let mut options = HookRunOptions {
        agent: cli.agent,
        event_override,
        pane_id: None,
        timeout_ms: cli
            .timeout_ms
            .unwrap_or_else(|| cli.agent.default_timeout_ms()),
        endpoint,
    };

    let raw_stdin = read_bounded_stdin(io::stdin().lock(), MAX_HOOK_STDIN_BYTES);
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => {
            let event = options.event_override.unwrap_or(HookEventKind::PreToolUse);
            return finish(answer_for(options.agent, &event, Cause::Failed));
        }
    };
    let Ok(raw_stdin) = raw_stdin else {
        let answer = runtime.block_on(unsent_answer(&[], &options, Cause::Failed));
        return finish_on(runtime, answer);
    };

    // `--pane-id` is taken as given; the environment's pane only from the daemon that set it.
    let asked = Instant::now();
    options.pane_id = match (resolve_pane_id(cli.pane_id), cli.pane_id) {
        (Some(id), None) => {
            let endpoint = options
                .endpoint
                .clone()
                .or_else(|| default_ipc_endpoint().ok());
            let instance = env::var(PANE_INSTANCE_ENV).ok();
            endpoint.and_then(|endpoint| {
                runtime.block_on(pane_of_daemon(&endpoint, id, instance.as_deref()))
            })
        }
        (id, _) => id,
    };
    let pane_check = asked.elapsed();

    let daemon_wait = cli.timeout_ms.is_none().then_some(DAEMON_WAIT_TIMEOUT);
    let answer = runtime.block_on(run_hook_bytes_from(
        &raw_stdin,
        &options,
        started,
        pane_check,
        daemon_wait,
    ));
    finish_on(runtime, answer)
}

/// On Windows a connect to a busy pipe waits on a blocking thread, which dropping the runtime would
/// wait for, so the process would not exit.
fn finish_on(runtime: tokio::runtime::Runtime, answer: HookAnswer) -> ExitCode {
    runtime.shutdown_background();
    finish(answer)
}

fn finish(answer: HookAnswer) -> ExitCode {
    write_stdout_line(&answer.stdout);
    match answer.block_reason {
        Some(reason) => {
            // The exit code blocks whether or not the reason can be written.
            write_stderr_line(&reason);
            ExitCode::from(BLOCK_EXIT_CODE)
        }
        None => ExitCode::SUCCESS,
    }
}

fn write_stderr_line(line: &str) {
    let _ = writeln!(io::stderr().lock(), "{line}");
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
