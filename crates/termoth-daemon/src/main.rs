#![forbid(unsafe_code)]

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use termoth_daemon::{DaemonConfig, DaemonError, DaemonServer, IpcEndpoint, StoreConfig};
use tokio::sync::oneshot;
use tracing_subscriber::EnvFilter;

fn main() -> ExitCode {
    init_tracing();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("termothd: failed to initialize async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(run_from_args()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("termothd: {err}");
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

async fn run_from_args() -> Result<(), DaemonError> {
    let mut socket_override: Option<IpcEndpoint> = None;
    let mut db_override: Option<PathBuf> = None;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => {
                let Some(val) = args.next() else {
                    return Err(DaemonError::InvalidEndpoint {
                        endpoint: String::new(),
                        reason: "--socket requires a path or pipe name",
                    });
                };
                socket_override = Some(IpcEndpoint::from_arg(&val)?);
            }
            "--db" => {
                let Some(val) = args.next() else {
                    return Err(DaemonError::InvalidEndpoint {
                        endpoint: String::new(),
                        reason: "--db requires a filesystem path",
                    });
                };
                db_override = Some(PathBuf::from(val));
            }
            "-h" | "--help" => {
                println!(
                    "termothd - persistent headless terminal daemon\n\n\
                     USAGE:\n  termothd [--socket <path>] [--db <path>]"
                );
                return Ok(());
            }
            other => {
                return Err(DaemonError::InvalidEndpoint {
                    endpoint: other.to_owned(),
                    reason: "unknown argument (expected --socket <path> or --db <path>)",
                });
            }
        }
    }

    let endpoint = match socket_override {
        Some(ep) => ep,
        None => termoth_daemon::default_ipc_endpoint()?,
    };
    let store = match db_override {
        Some(path) => StoreConfig::Path(path),
        None => StoreConfig::Default,
    };

    let config = DaemonConfig::new(endpoint, store);
    let server = DaemonServer::bind(config).await?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    tokio::spawn(wait_for_termination_signal(shutdown_tx));
    server.serve_until(shutdown_rx).await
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
