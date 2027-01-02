#![forbid(unsafe_code)]

mod pack;

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use termoth_daemon::{
    DaemonClient, DaemonConfig, DaemonError, IpcEndpoint, MAX_QUEUED_INPUT_BYTES, StoreConfig,
    default_ipc_endpoint, init_tracing, normalize_local_cwd, run_daemon_process,
    shutdown_daemon_runtime,
};
use termoth_protocol::{
    ASK_ME_REFUSAL, ASK_ME_REFUSAL_FOR_COMMAND_LINE, ApprovalDecision, ApprovalId,
    ApprovalRiskLevel, HookEventSummary, MthopPeerStatus, MthopPeerSummary, PaneId, PaneStatus,
    PaneSummary, PendingAskPriority, PendingAskSource, PendingAskSummary, SHA256_HEX_LEN,
    SpawnPaneRequest, TerminalSize, TimelineActor, TimelineDiffOrigin, TimelineEventSummary,
    decode_sha256_hex, encode_sha256_hex,
};
use termoth_redact::{Redactor, strip_terminal_escapes_and_invisibles};

const DEFAULT_LIST_LIMIT: u32 = 50;
/// How long `ctl spawn` waits on the filesystem to check `--cwd`.
const CWD_CHECK_WAIT: Duration = Duration::from_secs(1);

#[derive(Debug, Parser)]
#[command(
    name = "termoth",
    version,
    about = "Control CLI and persistent headless daemon launcher for Termoth"
)]
struct Cli {
    #[command(subcommand)]
    command: TopCommand,
}

#[derive(Debug, Subcommand)]
enum TopCommand {
    /// Run the persistent headless terminal daemon (termothd) until terminated.
    Daemon(DaemonArgs),
    /// Send control commands to a running termothd instance.
    Ctl(CtlArgs),
    /// List or CAS-resolve pending user-attention asks (P0..P3).
    Asks(AsksArgs),
    /// List recent redacted hook events recorded by termothd.
    Hooks(HooksArgs),
    /// Show live read-only mthop v5 peers and unread/reply counters.
    Mthop(MthopArgs),
    /// List recent redacted activity timeline events.
    Timeline(TimelineArgs),
    /// Inspect TOML workflow packs (read-only, no daemon needed).
    Pack(pack::PackArgs),
}

#[derive(Debug, Args)]
struct DaemonArgs {
    /// Override the Unix socket path or Windows named pipe endpoint.
    #[arg(long)]
    socket: Option<String>,
    /// Override the SQLite state database path.
    #[arg(long)]
    db: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct CtlArgs {
    /// Override the Unix socket path or Windows named pipe endpoint.
    #[arg(long)]
    socket: Option<String>,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    json: bool,
    #[command(subcommand)]
    action: CtlAction,
}

#[derive(Debug, Args)]
struct AsksArgs {
    /// Override the Unix socket path or Windows named pipe endpoint.
    #[arg(long, global = true)]
    socket: Option<String>,
    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    action: Option<AsksAction>,
}

#[derive(Debug, Subcommand)]
enum AsksAction {
    /// List pending asks ordered P0..P3 (default when no subcommand is given).
    List,
    /// Approve a pending CAS approval request by ID and exact 64-hex SHA-256 digest.
    ///
    /// Refused at the "Ask me" level, and from the terminal that asked.
    Approve {
        /// Target approval ID (e.g. `1` or `approval-1`).
        #[arg(value_parser = parse_approval_id)]
        approval_id: ApprovalId,
        /// Exact 64-character hexadecimal SHA-256 digest of the approved payload.
        #[arg(long, value_parser = parse_sha256_hex)]
        sha256: [u8; 32],
    },
    /// Deny a pending CAS approval request by ID and exact 64-hex SHA-256 digest.
    Deny {
        /// Target approval ID (e.g. `1` or `approval-1`).
        #[arg(value_parser = parse_approval_id)]
        approval_id: ApprovalId,
        /// Exact 64-character hexadecimal SHA-256 digest of the denied payload.
        #[arg(long, value_parser = parse_sha256_hex)]
        sha256: [u8; 32],
        /// Optional denial reason surfaced to the waiting hook (redacted by termothd).
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Debug, Args)]
struct HooksArgs {
    /// Override the Unix socket path or Windows named pipe endpoint.
    #[arg(long)]
    socket: Option<String>,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    json: bool,
    /// Maximum number of recent hook events to display.
    #[arg(long, default_value_t = DEFAULT_LIST_LIMIT)]
    limit: u32,
}

#[derive(Debug, Args)]
struct MthopArgs {
    /// Override the Unix socket path or Windows named pipe endpoint.
    #[arg(long)]
    socket: Option<String>,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct TimelineArgs {
    /// Override the Unix socket path or Windows named pipe endpoint.
    #[arg(long)]
    socket: Option<String>,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    json: bool,
    /// Filter timeline events to a single pane ID (e.g. `1` or `pane-1`).
    #[arg(long, value_parser = parse_pane_id)]
    pane: Option<PaneId>,
    /// Maximum number of recent timeline events to display.
    #[arg(long, default_value_t = DEFAULT_LIST_LIMIT)]
    limit: u32,
}

#[derive(Debug, Subcommand)]
enum CtlAction {
    /// Check daemon liveness and protocol version.
    Ping,
    /// List all live daemon-managed terminal panes.
    List,
    /// Spawn a new persistent terminal pane.
    Spawn {
        /// Shell or executable path to spawn (defaults to auto-discovered user shell).
        #[arg(long)]
        shell: Option<String>,
        /// Working directory for the spawned process; a relative path starts from the current
        /// directory. An unusable directory prints a warning and opens the default one. A path that
        /// is empty, ends in whitespace or is not valid UTF-8 is refused.
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Initial terminal column width.
        #[arg(long, default_value_t = 80)]
        cols: u16,
        /// Initial terminal row height.
        #[arg(long, default_value_t = 24)]
        rows: u16,
        /// Optional initial pane title (redacted before storage/broadcast).
        #[arg(long)]
        title: Option<String>,
    },
    /// Send UTF-8/raw input bytes to a running pane (supports `--stdin` or `-` to avoid argv exposure).
    Send {
        /// Target pane ID (e.g. `1` or `pane-1`).
        #[arg(value_parser = parse_pane_id)]
        pane_id: PaneId,
        /// Text bytes to write into the pane's PTY input stream, or `-` to read from stdin.
        #[arg(required_unless_present = "stdin")]
        text: Option<String>,
        /// Read raw input bytes from stdin instead of command-line arguments.
        #[arg(long, conflicts_with = "text")]
        stdin: bool,
    },
    /// Resize a running pane's grid dimensions.
    Resize {
        /// Target pane ID (e.g. `1` or `pane-1`).
        #[arg(value_parser = parse_pane_id)]
        pane_id: PaneId,
        /// New column width.
        #[arg(long)]
        cols: u16,
        /// New row height.
        #[arg(long)]
        rows: u16,
    },
    /// Close a running pane through the Drain-on-Close lifecycle.
    Close {
        /// Target pane ID (e.g. `1` or `pane-1`).
        #[arg(value_parser = parse_pane_id)]
        pane_id: PaneId,
        /// Use a shortened grace period before force-killing unresponsive processes.
        #[arg(long)]
        force: bool,
    },
    /// Request graceful shutdown of the running daemon and all its panes.
    Shutdown,
}

/// The command line is no old app, so it is not told to restart one.
fn without_app_hint(error: DaemonError) -> DaemonError {
    match error {
        DaemonError::Remote { code, message } if message == ASK_ME_REFUSAL => DaemonError::Remote {
            code,
            message: ASK_ME_REFUSAL_FOR_COMMAND_LINE.to_owned(),
        },
        other => other,
    }
}

fn parse_pane_id(raw: &str) -> Result<PaneId, String> {
    let trimmed = raw.trim();
    let numeric = trimmed.strip_prefix("pane-").unwrap_or(trimmed);
    let id = numeric
        .parse::<u64>()
        .map_err(|_| format!("invalid pane id `{raw}` (expected integer or `pane-<id>`)"))?;
    if id == 0 {
        return Err("pane id must be greater than zero".to_owned());
    }
    Ok(PaneId(id))
}

fn parse_approval_id(raw: &str) -> Result<ApprovalId, String> {
    let trimmed = raw.trim();
    let numeric = trimmed.strip_prefix("approval-").unwrap_or(trimmed);
    let id = numeric.parse::<u64>().map_err(|_| {
        format!("invalid approval id `{raw}` (expected positive integer or `approval-<id>`)")
    })?;
    if id == 0 {
        return Err("approval id must be greater than zero".to_owned());
    }
    Ok(ApprovalId(id))
}

/// Strictly parses a 64-character hexadecimal SHA-256 digest into `[u8; 32]` without panicking.
fn parse_sha256_hex(raw: &str) -> Result<[u8; 32], String> {
    let bytes = raw.as_bytes();
    if bytes.len() != SHA256_HEX_LEN {
        return Err(format!(
            "invalid --sha256 length: expected exactly {SHA256_HEX_LEN} hex characters, got {}",
            bytes.len()
        ));
    }

    decode_sha256_hex(raw).map_err(|_| {
        "invalid --sha256: contains non-hexadecimal character (expected 0-9, a-f, A-F)".to_owned()
    })
}

fn format_sha256_hex(digest: &[u8; 32]) -> String {
    encode_sha256_hex(digest)
}

/// Failure of any subcommand, printed once on stderr by `main`.
#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error(transparent)]
    Daemon(#[from] DaemonError),
    #[error(transparent)]
    Pack(#[from] pack::PackError),
    #[error("cannot use --cwd: {0}")]
    Cwd(io::Error),
}

/// Prints a clap usage error, help or version and returns clap's exit code.
///
/// Usage errors quote the raw arguments (for example a hostile file name expanded
/// by a shell glob). Help and version are printed by clap.
fn report_parse_error(err: &clap::Error) -> ExitCode {
    let is_help = err.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand;
    // A closed stdout or stderr leaves nowhere to report a write failure to, so
    // it is discarded, as clap does, and the exit code still stands.
    let _ = if err.use_stderr() && !is_help {
        write!(io::stderr(), "{}", render_usage_error(err))
    } else {
        err.print()
    };
    u8::try_from(err.exit_code()).map_or(ExitCode::FAILURE, ExitCode::from)
}

/// Renders a usage error with clap's layout but with no raw argument in it.
///
/// The command line is parsed again with every argument redacted and collapsed to
/// one line, so a value cannot forge output lines or echo a token. If cleaning
/// changes what is wrong with the command line, a generic message is used.
fn render_usage_error(err: &clap::Error) -> String {
    let cleaned = Redactor::new().ok().and_then(|redactor| {
        let args = std::env::args_os()
            .map(|arg| redactor.redact_and_sanitize(&arg.to_string_lossy(), true, usize::MAX));
        Cli::try_parse_from(args).err()
    });
    match cleaned {
        Some(cleaned) if cleaned.kind() == err.kind() => {
            sanitize_json_text(&cleaned.render().to_string())
        }
        _ => "error: invalid arguments\n\nFor more information, try '--help'.\n".to_owned(),
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => return report_parse_error(&err),
    };

    let is_daemon = matches!(cli.command, TopCommand::Daemon(_));
    if is_daemon {
        init_tracing();
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!(
                "termoth: failed to initialize async runtime: {}",
                sanitize_terminal_text(&err.to_string())
            );
            return ExitCode::FAILURE;
        }
    };

    let result = runtime.block_on(dispatch(cli));
    if is_daemon {
        shutdown_daemon_runtime(runtime);
    }
    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("termoth: {}", sanitize_terminal_text(&err.to_string()));
            ExitCode::FAILURE
        }
    }
}

async fn dispatch(cli: Cli) -> Result<ExitCode, CliError> {
    match cli.command {
        TopCommand::Pack(args) => return Ok(pack::run(args)?),
        TopCommand::Daemon(args) => run_daemon(args).await,
        TopCommand::Ctl(args) => return run_ctl(args).await.map(|()| ExitCode::SUCCESS),
        TopCommand::Asks(args) => run_asks(args).await,
        TopCommand::Hooks(args) => run_hooks(args).await,
        TopCommand::Mthop(args) => run_mthop(args).await,
        TopCommand::Timeline(args) => run_timeline(args).await,
    }?;
    Ok(ExitCode::SUCCESS)
}

async fn run_daemon(args: DaemonArgs) -> Result<(), DaemonError> {
    let endpoint = resolve_endpoint(args.socket.as_deref())?;
    let store = match args.db {
        Some(path) => StoreConfig::Path(path),
        None => StoreConfig::Default,
    };

    let config = DaemonConfig::new(endpoint, store)
        .with_default_mthop()
        .with_default_packs();
    run_daemon_process(config).await
}

async fn run_asks(args: AsksArgs) -> Result<(), DaemonError> {
    let endpoint = resolve_endpoint(args.socket.as_deref())?;
    let client = DaemonClient::connect(&endpoint).await?;

    match args.action.unwrap_or(AsksAction::List) {
        AsksAction::List => {
            let asks = client.list_pending_asks().await?;
            if args.json {
                let rows: Vec<PendingAskJson> =
                    asks.into_iter().map(PendingAskJson::from).collect();
                print_json(&rows)?;
            } else if asks.is_empty() {
                println!("no pending asks");
            } else {
                for ask in asks {
                    let id_col = ask
                        .approval_id
                        .map_or_else(|| sanitize_terminal_text(&ask.ask_id), |id| id.to_string());
                    let source_col = match ask.pane_id {
                        Some(pane) => format!("{}({pane})", format_ask_source(ask.source)),
                        None => format_ask_source(ask.source).to_owned(),
                    };
                    let title = sanitize_terminal_text(&ask.title);
                    let detail = sanitize_terminal_text(&ask.detail);
                    let summary = if detail.is_empty() || detail == title {
                        title
                    } else if title.is_empty() {
                        detail
                    } else {
                        format!("{title} | {detail}")
                    };
                    let sha_col = ask
                        .payload_sha256
                        .as_ref()
                        .map_or_else(|| "-".to_owned(), format_sha256_hex);
                    println!(
                        "{id_col}\t{}\t{}\t{source_col}\t{summary}\t{sha_col}",
                        format_priority(ask.priority),
                        format_risk(ask.risk_level),
                    );
                }
            }
        }
        AsksAction::Approve {
            approval_id,
            sha256,
        } => {
            // Termoth sets it in every terminal of its own.
            let pane = std::env::var("TERMOTH_PANE_ID")
                .ok()
                .and_then(|value| parse_pane_id(&value).ok());
            if let Some(pane) = pane {
                client.declare_pane(pane).await?;
            }
            let ack = client
                .resolve_approval(approval_id, sha256, ApprovalDecision::Approve, None)
                .await
                .map_err(without_app_hint)?;
            if args.json {
                print_json(&ResolveAskJson {
                    ok: true,
                    approval_id: ack.approval_id.0,
                    label: ack.approval_id.to_string(),
                    decision: "approve",
                    applied: ack.applied,
                    reason: ack.reason.as_deref().map(sanitize_json_text),
                })?;
            } else {
                println!("approved {}", ack.approval_id);
            }
        }
        AsksAction::Deny {
            approval_id,
            sha256,
            reason,
        } => {
            let ack = client
                .resolve_approval(approval_id, sha256, ApprovalDecision::Deny, reason)
                .await?;
            if args.json {
                print_json(&ResolveAskJson {
                    ok: true,
                    approval_id: ack.approval_id.0,
                    label: ack.approval_id.to_string(),
                    decision: "deny",
                    applied: ack.applied,
                    reason: ack.reason.as_deref().map(sanitize_json_text),
                })?;
            } else {
                match ack.reason.as_deref() {
                    Some(text) if !text.is_empty() => {
                        println!(
                            "denied {} ({})",
                            ack.approval_id,
                            sanitize_terminal_text(text)
                        );
                    }
                    _ => println!("denied {}", ack.approval_id),
                }
            }
        }
    }

    Ok(())
}

async fn run_hooks(args: HooksArgs) -> Result<(), DaemonError> {
    let endpoint = resolve_endpoint(args.socket.as_deref())?;
    let client = DaemonClient::connect(&endpoint).await?;
    let events = client.list_hook_events(Some(args.limit)).await?;
    let decided: HashMap<u64, String> = client
        .approval_decisions(args.limit)
        .await?
        .into_iter()
        .map(|record| (record.hook_event_id, record.decider.label()))
        .collect();

    if args.json {
        let rows: Vec<HookEventJson> = events
            .into_iter()
            .map(|ev| {
                let decided_by = decided.get(&ev.hook_event_id).cloned();
                HookEventJson {
                    decided_by,
                    ..HookEventJson::from(ev)
                }
            })
            .collect();
        print_json(&rows)?;
    } else if events.is_empty() {
        println!("no hook events");
    } else {
        for ev in events {
            let pane = ev
                .pane_id
                .map_or_else(|| "-".to_owned(), |id| id.to_string());
            let outcome = ev
                .outcome
                .as_deref()
                .map(sanitize_terminal_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "-".to_owned());
            // Beside the outcome it belongs to, so the columns stay as they were.
            let outcome = match decided.get(&ev.hook_event_id) {
                Some(by) => format!("{outcome} ({by})"),
                None => outcome,
            };
            println!(
                "{}\t{pane}\t{}\t{}\t{outcome}\t{}",
                ev.created_at_ms,
                sanitize_terminal_text(&ev.agent_kind),
                sanitize_terminal_text(&ev.hook_name),
                sanitize_terminal_text(&ev.detail),
            );
        }
    }

    Ok(())
}

async fn run_mthop(args: MthopArgs) -> Result<(), DaemonError> {
    let endpoint = resolve_endpoint(args.socket.as_deref())?;
    let client = DaemonClient::connect(&endpoint).await?;
    let peers = client.list_mthop_peers().await?;

    if args.json {
        let rows: Vec<MthopPeerJson> = peers.into_iter().map(MthopPeerJson::from).collect();
        print_json(&rows)?;
    } else if peers.is_empty() {
        println!("no mthop peers");
    } else {
        for peer in peers {
            let agent = peer
                .agent
                .as_deref()
                .map(sanitize_terminal_text)
                .unwrap_or_else(|| "-".to_owned());
            println!(
                "{}\t{agent}\t{}\tpending={}\treply={}\tlast_used_ms={}",
                sanitize_terminal_text(&peer.name),
                format_mthop_status(peer.status),
                peer.pending_messages,
                peer.needs_reply_count,
                peer.last_used_at_ms,
            );
        }
    }

    Ok(())
}

async fn run_timeline(args: TimelineArgs) -> Result<(), DaemonError> {
    let endpoint = resolve_endpoint(args.socket.as_deref())?;
    let client = DaemonClient::connect(&endpoint).await?;
    let events = client.list_timeline(args.pane, args.limit).await?;

    if args.json {
        let rows: Vec<TimelineEventJson> =
            events.into_iter().map(TimelineEventJson::from).collect();
        print_json(&rows)?;
    } else if events.is_empty() {
        println!("no timeline events");
    } else {
        for ev in events {
            let pane = ev
                .pane_id
                .map_or_else(|| "-".to_owned(), |id| id.to_string());
            let diff = ev.diff_origin.map_or("-", format_diff_origin);
            println!(
                "{}\t{pane}\t{}\t{}\t{diff}\t{}",
                ev.timestamp_ms,
                format_actor(ev.actor),
                sanitize_terminal_text(&ev.kind),
                sanitize_terminal_text(&ev.summary),
            );
        }
    }

    Ok(())
}

async fn run_ctl(args: CtlArgs) -> Result<(), CliError> {
    let endpoint = resolve_endpoint(args.socket.as_deref())?;
    let client = DaemonClient::connect(&endpoint).await?;

    match args.action {
        CtlAction::Ping => {
            let (major, minor) = client.ping().await?;
            if args.json {
                #[derive(Serialize)]
                struct PongJson {
                    ok: bool,
                    proto_major: u16,
                    proto_minor: u16,
                }
                print_json(&PongJson {
                    ok: true,
                    proto_major: major,
                    proto_minor: minor,
                })?;
            } else {
                println!("pong (protocol {major}.{minor})");
            }
        }
        CtlAction::List => {
            let panes = client.list_panes().await?;
            if args.json {
                let rows: Vec<PaneJson> = panes.into_iter().map(PaneJson::from).collect();
                print_json(&rows)?;
            } else if panes.is_empty() {
                println!("no active panes");
            } else {
                for pane in panes {
                    let title = pane
                        .title
                        .as_deref()
                        .map(sanitize_terminal_text)
                        .unwrap_or_else(|| "-".to_owned());
                    let cwd = pane
                        .cwd
                        .as_deref()
                        .map(sanitize_terminal_text)
                        .unwrap_or_else(|| "-".to_owned());
                    println!(
                        "{}\t{}\t{}x{}\t{}\t{}",
                        pane.pane_id,
                        format_status(pane.status),
                        pane.size.cols,
                        pane.size.rows,
                        title,
                        cwd,
                    );
                }
            }
        }
        CtlAction::Spawn {
            shell,
            cwd,
            cols,
            rows,
            title,
        } => {
            let cwd = cwd.map(cwd_to_send).transpose()?;
            let warning = cwd.as_deref().and_then(cwd_warning);
            let request = SpawnPaneRequest {
                cwd,
                shell,
                args: Vec::new(),
                env: Vec::new(),
                size: TerminalSize {
                    cols,
                    rows,
                    pixel_width: 0,
                    pixel_height: 0,
                },
            };
            let pane_id = client.spawn_pane(request, title).await?;
            if args.json {
                #[derive(Serialize)]
                struct SpawnJson {
                    pane_id: u64,
                    label: String,
                }
                print_json(&SpawnJson {
                    pane_id: pane_id.0,
                    label: pane_id.to_string(),
                })?;
            } else {
                println!("{pane_id}");
            }
            if let Some(warning) = warning {
                // A closed stderr must not change the exit code.
                let _ = writeln!(io::stderr(), "termoth: warning: {warning}");
            }
        }
        CtlAction::Send {
            pane_id,
            text,
            stdin,
        } => {
            // Never log or echo raw input bytes to stdout/stderr.
            let payload = if stdin || text.as_deref() == Some("-") {
                read_bounded_stdin()?
            } else {
                text.unwrap_or_default().into_bytes()
            };
            let bytes_len = payload.len();
            client.send_input(pane_id, payload).await?;
            if args.json {
                #[derive(Serialize)]
                struct SendJson {
                    ok: bool,
                    pane_id: u64,
                    bytes_sent: usize,
                }
                print_json(&SendJson {
                    ok: true,
                    pane_id: pane_id.0,
                    bytes_sent: bytes_len,
                })?;
            } else {
                println!("sent {bytes_len} byte(s) to {pane_id}");
            }
        }
        CtlAction::Resize {
            pane_id,
            cols,
            rows,
        } => {
            let size = TerminalSize {
                cols,
                rows,
                pixel_width: 0,
                pixel_height: 0,
            };
            client.resize_pane(pane_id, size).await?;
            if args.json {
                #[derive(Serialize)]
                struct ResizeJson {
                    ok: bool,
                    pane_id: u64,
                    cols: u16,
                    rows: u16,
                }
                print_json(&ResizeJson {
                    ok: true,
                    pane_id: pane_id.0,
                    cols,
                    rows,
                })?;
            } else {
                println!("resized {pane_id} to {cols}x{rows}");
            }
        }
        CtlAction::Close { pane_id, force } => {
            let exit_code = client.close_pane(pane_id, force).await?;
            if args.json {
                #[derive(Serialize)]
                struct CloseJson {
                    ok: bool,
                    pane_id: u64,
                    exit_code: Option<i32>,
                }
                print_json(&CloseJson {
                    ok: true,
                    pane_id: pane_id.0,
                    exit_code,
                })?;
            } else {
                match exit_code {
                    Some(code) => println!("closed {pane_id} (exit={code})"),
                    None => println!("closed {pane_id}"),
                }
            }
        }
        CtlAction::Shutdown => {
            client.shutdown().await?;
            if args.json {
                #[derive(Serialize)]
                struct ShutdownJson {
                    ok: bool,
                }
                print_json(&ShutdownJson { ok: true })?;
            } else {
                println!("shutdown acknowledged");
            }
        }
    }

    Ok(())
}

fn read_bounded_stdin() -> Result<Vec<u8>, DaemonError> {
    let cap = u64::try_from(MAX_QUEUED_INPUT_BYTES).unwrap_or(u64::MAX);
    let mut buf = Vec::new();
    io::stdin()
        .take(cap.saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() > MAX_QUEUED_INPUT_BYTES {
        return Err(DaemonError::LimitExceeded(
            "stdin input exceeds maximum per-pane queued input byte limit",
        ));
    }
    Ok(buf)
}

/// `--cwd` as the daemon is to receive it. A `file://` URI goes as it is; a path is made
/// absolute against this process's current directory, which the daemon does not share.
fn cwd_to_send(dir: PathBuf) -> Result<String, CliError> {
    let is_uri = dir.to_str().is_some_and(|dir| {
        let head = dir.trim_start().get(..7);
        head.is_some_and(|head| head.eq_ignore_ascii_case("file://"))
    });
    let dir = if is_uri {
        dir
    } else {
        std::path::absolute(dir).map_err(CliError::Cwd)?
    };
    let refuse = |why: &str| CliError::Cwd(io::Error::other(why.to_owned()));
    let sent = dir
        .into_os_string()
        .into_string()
        .map_err(|_| refuse("the path is not valid UTF-8"))?;
    // The daemon trims what it gets, which can name another directory.
    let trimmed = if is_uri {
        sent.trim_end() != sent
    } else {
        normalize_local_cwd(&sent).is_some_and(|used| used != sent)
    };
    if trimmed {
        return Err(refuse(
            "the daemon drops the whitespace at the end of this path",
        ));
    }
    Ok(sent)
}

/// What to tell the caller when the pane is not going to open in `sent`, judged as the
/// daemon judges it: by [`normalize_local_cwd`] and then by whether it is a directory.
fn cwd_warning(sent: &str) -> Option<String> {
    let is_dir = match normalize_local_cwd(sent) {
        None => Some(false),
        Some(dir) => {
            // On its own thread, so that a stalled mount does not hold the command.
            let (tx, rx) = mpsc::channel();
            let _ = std::thread::Builder::new().spawn(move || {
                let _ = tx.send(std::fs::metadata(dir).is_ok_and(|meta| meta.is_dir()));
            });
            rx.recv_timeout(CWD_CHECK_WAIT).ok()
        }
    };
    let outcome = match is_dir {
        Some(true) => return None,
        Some(false) => "is not a usable directory; the pane opens in the default directory",
        None => "could not be checked; the pane may open in the default directory",
    };
    let shown = Redactor::new().map_or_else(
        |_| "(not shown)".to_owned(),
        |redactor| redactor.redact_and_sanitize(sent, true, usize::MAX),
    );
    Some(format!("--cwd {shown} {outcome}"))
}

/// Strips ANSI CSI/OSC escape sequences, C0/C1 controls, Unicode BiDi overrides, and
/// default-ignorable invisibles and collapses line breaks/tabs to spaces so untrusted text
/// cannot inject escape sequences or forge columns in human CLI output or stderr.
fn sanitize_terminal_text(input: &str) -> String {
    strip_terminal_escapes_and_invisibles(input, true)
}

/// Strips ANSI CSI/OSC escape sequences, C0/C1 controls (including raw C1 `U+009B`),
/// Unicode BiDi overrides, and default-ignorable invisibles while preserving normalized `\n`
/// for machine-readable `--json` string fields.
fn sanitize_json_text(input: &str) -> String {
    strip_terminal_escapes_and_invisibles(input, false)
}

#[derive(Serialize)]
struct PaneJson {
    pane_id: u64,
    label: String,
    status: String,
    title: Option<String>,
    cwd: Option<String>,
    cols: u16,
    rows: u16,
}

impl From<PaneSummary> for PaneJson {
    fn from(summary: PaneSummary) -> Self {
        Self {
            pane_id: summary.pane_id.0,
            label: summary.pane_id.to_string(),
            status: format_status(summary.status),
            title: summary.title.as_deref().map(sanitize_json_text),
            cwd: summary.cwd.as_deref().map(sanitize_json_text),
            cols: summary.size.cols,
            rows: summary.size.rows,
        }
    }
}

#[derive(Serialize)]
struct PendingAskJson {
    ask_id: String,
    priority: &'static str,
    source: &'static str,
    pane_id: Option<u64>,
    approval_id: Option<u64>,
    payload_sha256: Option<String>,
    title: String,
    detail: String,
    risk_level: &'static str,
    created_at_ms: u64,
}

impl From<PendingAskSummary> for PendingAskJson {
    fn from(ask: PendingAskSummary) -> Self {
        Self {
            ask_id: sanitize_json_text(&ask.ask_id),
            priority: format_priority(ask.priority),
            source: format_ask_source(ask.source),
            pane_id: ask.pane_id.map(|id| id.0),
            approval_id: ask.approval_id.map(|id| id.0),
            payload_sha256: ask.payload_sha256.as_ref().map(format_sha256_hex),
            title: sanitize_json_text(&ask.title),
            detail: sanitize_json_text(&ask.detail),
            risk_level: format_risk(ask.risk_level),
            created_at_ms: ask.created_at_ms,
        }
    }
}

#[derive(Serialize)]
struct ResolveAskJson {
    ok: bool,
    approval_id: u64,
    label: String,
    decision: &'static str,
    applied: bool,
    reason: Option<String>,
}

#[derive(Serialize)]
struct MthopPeerJson {
    name: String,
    agent: Option<String>,
    status: &'static str,
    pending_messages: u32,
    needs_reply_count: u32,
    last_used_at_ms: u64,
}

impl From<MthopPeerSummary> for MthopPeerJson {
    fn from(peer: MthopPeerSummary) -> Self {
        Self {
            name: sanitize_json_text(&peer.name),
            agent: peer.agent.as_deref().map(sanitize_json_text),
            status: format_mthop_status(peer.status),
            pending_messages: peer.pending_messages,
            needs_reply_count: peer.needs_reply_count,
            last_used_at_ms: peer.last_used_at_ms,
        }
    }
}

#[derive(Serialize)]
struct TimelineEventJson {
    event_id: String,
    pane_id: Option<u64>,
    actor: &'static str,
    kind: String,
    summary: String,
    diff_origin: Option<&'static str>,
    timestamp_ms: u64,
}

impl From<TimelineEventSummary> for TimelineEventJson {
    fn from(ev: TimelineEventSummary) -> Self {
        Self {
            event_id: sanitize_json_text(&ev.event_id),
            pane_id: ev.pane_id.map(|id| id.0),
            actor: format_actor(ev.actor),
            kind: sanitize_json_text(&ev.kind),
            summary: sanitize_json_text(&ev.summary),
            diff_origin: ev.diff_origin.map(format_diff_origin),
            timestamp_ms: ev.timestamp_ms,
        }
    }
}

#[derive(Serialize)]
struct HookEventJson {
    hook_event_id: u64,
    pane_id: Option<u64>,
    agent_kind: String,
    hook_name: String,
    detail: String,
    outcome: Option<String>,
    exit_code: Option<i32>,
    duration_ms: Option<u64>,
    created_at_ms: u64,
    decided_by: Option<String>,
}

impl From<HookEventSummary> for HookEventJson {
    fn from(ev: HookEventSummary) -> Self {
        Self {
            hook_event_id: ev.hook_event_id,
            pane_id: ev.pane_id.map(|id| id.0),
            agent_kind: sanitize_json_text(&ev.agent_kind),
            hook_name: sanitize_json_text(&ev.hook_name),
            detail: sanitize_json_text(&ev.detail),
            outcome: ev.outcome.as_deref().map(sanitize_json_text),
            exit_code: ev.exit_code,
            duration_ms: ev.duration_ms,
            created_at_ms: ev.created_at_ms,
            decided_by: None,
        }
    }
}

fn format_status(status: PaneStatus) -> String {
    match status {
        PaneStatus::Working => "working".to_owned(),
        PaneStatus::NeedsYou => "needs_you".to_owned(),
        PaneStatus::Idle => "idle".to_owned(),
        PaneStatus::Stuck => "stuck".to_owned(),
        PaneStatus::Exited { code } => format!("exited({code})"),
    }
}

const fn format_priority(priority: PendingAskPriority) -> &'static str {
    match priority {
        PendingAskPriority::P0Critical => "P0",
        PendingAskPriority::P1Approval => "P1",
        PendingAskPriority::P2Reply => "P2",
        PendingAskPriority::P3Decision => "P3",
    }
}

const fn format_ask_source(source: PendingAskSource) -> &'static str {
    match source {
        PendingAskSource::HookApproval => "hook",
        PendingAskSource::MthopMessage => "mthop",
        PendingAskSource::DecisionFile => "decision",
        PendingAskSource::SystemAlert => "system",
    }
}

const fn format_risk(risk: ApprovalRiskLevel) -> &'static str {
    match risk {
        ApprovalRiskLevel::Normal => "normal",
        ApprovalRiskLevel::Elevated => "elevated",
        ApprovalRiskLevel::Critical => "critical",
    }
}

const fn format_mthop_status(status: MthopPeerStatus) -> &'static str {
    match status {
        MthopPeerStatus::Online => "online",
        MthopPeerStatus::Listening => "listening",
        MthopPeerStatus::Limited => "limited",
        MthopPeerStatus::Offline => "offline",
    }
}

const fn format_actor(actor: TimelineActor) -> &'static str {
    match actor {
        TimelineActor::User => "user",
        TimelineActor::Claude => "claude",
        TimelineActor::Codex => "codex",
        TimelineActor::Agy => "agy",
        TimelineActor::Subagent => "subagent",
        TimelineActor::Hook => "hook",
        TimelineActor::System => "system",
    }
}

const fn format_diff_origin(origin: TimelineDiffOrigin) -> &'static str {
    match origin {
        TimelineDiffOrigin::ToolExact => "tool_exact",
        TimelineDiffOrigin::WorktreeDelta => "worktree_delta",
    }
}

fn resolve_endpoint(socket_override: Option<&str>) -> Result<IpcEndpoint, DaemonError> {
    match socket_override {
        Some(raw) => IpcEndpoint::from_arg(raw),
        None => default_ipc_endpoint(),
    }
}

fn print_json<T: Serialize>(value: &T) -> Result<(), DaemonError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| DaemonError::Io(std::io::Error::other(err.to_string())))?;
    println!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // A script acts in the directory it named, so no other one may be opened in silence.
    #[cfg(unix)]
    #[test]
    fn spawn_cwd_is_never_swapped_for_another_directory() -> Result<(), CliError> {
        assert!(cwd_to_send("/work/project ".into()).is_err());
        assert!(cwd_to_send("file:///work/project ".into()).is_err());
        let uri = "file://localhost/work/a%20";
        assert_eq!(cwd_to_send(uri.into())?, uri);
        let relative = PathBuf::from(cwd_to_send("project".into())?);
        assert!(relative.is_absolute() && relative.ends_with("project"));
        Ok(())
    }

    #[test]
    fn sha256_hex_parser_accepts_valid_64_hex_and_rejects_malformed_inputs()
    -> Result<(), Box<dyn std::error::Error>> {
        let lower = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let upper = "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";
        let decoded_lower = parse_sha256_hex(lower)?;
        let decoded_upper = parse_sha256_hex(upper)?;
        assert_eq!(decoded_lower, decoded_upper);
        assert_eq!(format_sha256_hex(&decoded_lower), lower);

        // Reject wrong lengths, 0x prefix, whitespace, non-hex ASCII, and non-ASCII bytes.
        for bad in [
            "",
            "deadbeef",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0",
            "0x0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcd",
            " 123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "g123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert!(
                parse_sha256_hex(bad).is_err(),
                "expected parse_sha256_hex to reject `{bad}`"
            );
        }

        // Verify approval ID parser and clap subcommand wiring.
        assert_eq!(parse_approval_id("7")?, ApprovalId(7));
        assert_eq!(parse_approval_id("approval-42")?, ApprovalId(42));
        assert!(parse_approval_id("0").is_err());
        assert!(parse_approval_id("approval-0").is_err());

        let parsed_approve = Cli::try_parse_from([
            "termoth",
            "asks",
            "approve",
            "approval-3",
            "--sha256",
            lower,
            "--json",
        ])?;
        assert!(matches!(
            parsed_approve.command,
            TopCommand::Asks(AsksArgs {
                json: true,
                action: Some(AsksAction::Approve {
                    approval_id: ApprovalId(3),
                    sha256,
                }),
                ..
            }) if sha256 == decoded_lower
        ));

        let parsed_deny = Cli::try_parse_from([
            "termoth",
            "asks",
            "deny",
            "5",
            "--sha256",
            upper,
            "--reason",
            "blocked by policy",
        ])?;
        assert!(matches!(
            parsed_deny.command,
            TopCommand::Asks(AsksArgs {
                action: Some(AsksAction::Deny {
                    approval_id: ApprovalId(5),
                    sha256,
                    reason: Some(ref r),
                }),
                ..
            }) if sha256 == decoded_upper && r == "blocked by policy"
        ));

        assert!(
            Cli::try_parse_from(["termoth", "asks", "approve", "1", "--sha256", "bad"]).is_err()
        );
        let parsed_default_asks = Cli::try_parse_from(["termoth", "asks", "--json"])?;
        assert!(matches!(
            parsed_default_asks.command,
            TopCommand::Asks(AsksArgs {
                json: true,
                action: None,
                ..
            })
        ));
        let parsed_hooks = Cli::try_parse_from(["termoth", "hooks", "--limit", "10"])?;
        assert!(matches!(
            parsed_hooks.command,
            TopCommand::Hooks(HooksArgs { limit: 10, .. })
        ));
        let parsed_mthop = Cli::try_parse_from(["termoth", "mthop", "--json"])?;
        assert!(matches!(
            parsed_mthop.command,
            TopCommand::Mthop(MthopArgs { json: true, .. })
        ));
        let parsed_timeline =
            Cli::try_parse_from(["termoth", "timeline", "--pane", "pane-9", "--limit", "25"])?;
        assert!(matches!(
            parsed_timeline.command,
            TopCommand::Timeline(TimelineArgs {
                pane: Some(PaneId(9)),
                limit: 25,
                ..
            })
        ));

        // JSON projections strip C1 (`U+009B`), ANSI CSI, BiDi overrides, and ZWSP invisibles.
        let hook_json = HookEventJson::from(HookEventSummary {
            hook_event_id: 7,
            pane_id: Some(PaneId(1)),
            hook_name: "claude:\u{009B}31mPostToolUse\u{200B}".to_owned(),
            agent_kind: "\x1b[31mclaude\x1b[0m".to_owned(),
            detail: "ok\u{202E}done\u{009B}0m".to_owned(),
            outcome: Some("allow\u{200B}".to_owned()),
            exit_code: Some(0),
            duration_ms: Some(4),
            created_at_ms: 1_767_158_400_000,
        });
        assert_eq!(hook_json.hook_name, "claude:PostToolUse");
        assert_eq!(hook_json.agent_kind, "claude");
        assert_eq!(hook_json.detail, "okdone");
        assert_eq!(hook_json.outcome.as_deref(), Some("allow"));

        Ok(())
    }
}
