#![forbid(unsafe_code)]

use std::env;
use std::io;
use std::process::ExitCode;

use clap::Parser;
use termoth_daemon::IpcEndpoint;
use termoth_hook::{
    DEFAULT_HOOK_TIMEOUT_MS, FAIL_CLOSED_PASSTHROUGH_JSON, HookAgent, HookEventKind,
    HookRunOptions, MAX_HOOK_STDIN_BYTES, execute_hook_bytes, read_bounded_stdin,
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
    /// Maximum time to await user approval resolution in milliseconds.
    #[arg(long = "timeout-ms", default_value_t = DEFAULT_HOOK_TIMEOUT_MS)]
    timeout_ms: u64,
    /// Override the Unix domain socket path or Windows named pipe endpoint.
    #[arg(long)]
    socket: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    // Fail closed immediately if stdin exceeds MAX_HOOK_STDIN_BYTES or fails to read.
    let raw_stdin = match read_bounded_stdin(io::stdin(), MAX_HOOK_STDIN_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => {
            println!("{FAIL_CLOSED_PASSTHROUGH_JSON}");
            return ExitCode::SUCCESS;
        }
    };

    // Fail closed immediately if an explicit `--socket` override fails endpoint validation
    // (never silently fall back to the default socket when an explicit endpoint was rejected).
    let endpoint = match cli.socket.as_deref() {
        Some(raw) => match IpcEndpoint::from_arg(raw) {
            Ok(ep) => Some(ep),
            Err(_) => {
                println!("{FAIL_CLOSED_PASSTHROUGH_JSON}");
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

    let pane_id = resolve_pane_id(cli.pane_id);

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => {
            println!("{FAIL_CLOSED_PASSTHROUGH_JSON}");
            return ExitCode::SUCCESS;
        }
    };

    let options = HookRunOptions {
        agent: cli.agent,
        event_override,
        pane_id,
        timeout_ms: cli.timeout_ms,
        endpoint,
    };

    let output = runtime.block_on(execute_hook_bytes(&raw_stdin, &options));
    println!("{output}");
    ExitCode::SUCCESS
}

fn resolve_pane_id(cli_pane_id: Option<u64>) -> Option<PaneId> {
    if let Some(id) = cli_pane_id {
        return (id > 0).then_some(PaneId(id));
    }
    let raw = env::var("TERMOTH_PANE_ID").ok()?;
    let trimmed = raw.trim();
    let numeric = trimmed.strip_prefix("pane-").unwrap_or(trimmed);
    let id = numeric.parse::<u64>().ok()?;
    (id > 0).then_some(PaneId(id))
}
