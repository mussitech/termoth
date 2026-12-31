#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use termoth_daemon::{
    DaemonClient, DaemonConfig, DaemonError, DaemonServer, IpcEndpoint, StoreConfig,
    default_ipc_endpoint,
};
use termoth_protocol::{PaneId, PaneStatus, PaneSummary, SpawnPaneRequest, TerminalSize};
use tokio::sync::oneshot;
use tracing_subscriber::EnvFilter;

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
        /// Working directory for the spawned process.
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
    /// Send UTF-8 text input bytes to a running pane.
    Send {
        /// Target pane ID (e.g. `1` or `pane-1`).
        #[arg(value_parser = parse_pane_id)]
        pane_id: PaneId,
        /// Text bytes to write into the pane's PTY input stream.
        text: String,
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

fn main() -> ExitCode {
    let cli = Cli::parse();

    if matches!(cli.command, TopCommand::Daemon(_)) {
        init_tracing();
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("termoth: failed to initialize async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(dispatch(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("termoth: {err}");
            ExitCode::FAILURE
        }
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

async fn dispatch(cli: Cli) -> Result<(), DaemonError> {
    match cli.command {
        TopCommand::Daemon(args) => run_daemon(args).await,
        TopCommand::Ctl(args) => run_ctl(args).await,
    }
}

async fn run_daemon(args: DaemonArgs) -> Result<(), DaemonError> {
    let endpoint = resolve_endpoint(args.socket.as_deref())?;
    let store = match args.db {
        Some(path) => StoreConfig::Path(path),
        None => StoreConfig::Default,
    };

    let server = DaemonServer::bind(DaemonConfig::new(endpoint, store)).await?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    tokio::spawn(wait_for_termination_signal(shutdown_tx));
    server.serve_until(shutdown_rx).await
}

async fn run_ctl(args: CtlArgs) -> Result<(), DaemonError> {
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
                    println!(
                        "{}\t{}\t{}x{}\t{}\t{}",
                        pane.pane_id,
                        format_status(pane.status),
                        pane.size.cols,
                        pane.size.rows,
                        pane.title.as_deref().unwrap_or("-"),
                        pane.cwd.as_deref().unwrap_or("-"),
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
            let request = SpawnPaneRequest {
                cwd: cwd.map(|p| p.to_string_lossy().into_owned()),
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
        }
        CtlAction::Send { pane_id, text } => {
            // Never log or echo raw input bytes to stdout/stderr.
            let bytes_len = text.len();
            client.send_input(pane_id, text.into_bytes()).await?;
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
            title: summary.title,
            cwd: summary.cwd,
            cols: summary.size.cols,
            rows: summary.size.rows,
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

async fn wait_for_termination_signal(shutdown_tx: oneshot::Sender<()>) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let sigterm = signal(SignalKind::terminate()).ok();
        let ctrl_c = tokio::signal::ctrl_c();
        match sigterm {
            Some(mut term) => {
                tokio::select! {
                    _ = ctrl_c => {}
                    _ = term.recv() => {}
                }
            }
            None => {
                let _ = ctrl_c.await;
            }
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }

    let _ = shutdown_tx.send(());
}
