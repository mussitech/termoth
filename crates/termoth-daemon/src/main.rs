#![forbid(unsafe_code)]

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use termoth_daemon::{
    DaemonConfig, DaemonError, IpcEndpoint, StoreConfig, init_tracing, run_daemon_process,
    shutdown_daemon_runtime,
};

fn main() -> ExitCode {
    init_tracing();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            let safe_err =
                termoth_redact::strip_terminal_escapes_and_invisibles(&err.to_string(), true);
            eprintln!("termothd: failed to initialize async runtime: {safe_err}");
            return ExitCode::FAILURE;
        }
    };

    let result = runtime.block_on(run_from_args());
    shutdown_daemon_runtime(runtime);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let safe_err =
                termoth_redact::strip_terminal_escapes_and_invisibles(&err.to_string(), true);
            eprintln!("termothd: {safe_err}");
            ExitCode::FAILURE
        }
    }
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

    let config = DaemonConfig::new(endpoint, store)
        .with_default_mthop()
        .with_default_packs();
    run_daemon_process(config).await
}
