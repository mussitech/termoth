#![forbid(unsafe_code)]
// The default endpoint is a named pipe on Windows, which no environment variable can isolate.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use termoth_app::runtime::{DaemonBridge, DaemonStamp, DaemonUiEvent};
use termoth_daemon::{DaemonClient, DaemonConfig, DaemonServer, StoreConfig, default_ipc_endpoint};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const CHILD_ENV: &str = "TERMOTH_TEST_RECONNECT_CHILD";
const DEADLINE: Duration = Duration::from_secs(30);
/// Long enough for the wait to have looked for a daemon at least once.
const NO_DAEMON_WINDOW: Duration = Duration::from_secs(3);

struct TempHome(PathBuf);

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The app finds its daemon through the environment, so the test runs again in a process with
/// its own.
#[test]
fn a_lost_daemon_is_awaited_and_never_started() -> TestResult {
    if std::env::var_os(CHILD_ENV).is_some() {
        return tokio::runtime::Runtime::new()?.block_on(lose_and_find_the_daemon());
    }
    let home = TempHome(std::env::temp_dir().join(format!("trc-{}", std::process::id())));
    std::fs::create_dir_all(&home.0)?;
    let status = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "a_lost_daemon_is_awaited_and_never_started",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .env("HOME", &home.0)
        .env("XDG_RUNTIME_DIR", &home.0)
        .status()?;
    assert!(status.success());
    Ok(())
}

async fn start_daemon() -> Result<(oneshot::Sender<()>, JoinHandle<()>), Box<dyn std::error::Error>>
{
    let config = DaemonConfig::new(default_ipc_endpoint()?, StoreConfig::InMemory);
    let server = DaemonServer::bind(config).await?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let _ = server.serve_until(shutdown_rx).await;
    });
    Ok((shutdown_tx, task))
}

/// The next change of the connection itself; control-plane updates are skipped.
async fn next_change(
    events: &async_channel::Receiver<DaemonUiEvent>,
) -> Result<DaemonUiEvent, async_channel::RecvError> {
    loop {
        let event = events.recv().await?;
        if matches!(
            event,
            DaemonUiEvent::Connected { .. }
                | DaemonUiEvent::ConnectionFailed { .. }
                | DaemonUiEvent::Disconnected { .. }
        ) {
            return Ok(event);
        }
    }
}

async fn connected(
    bridge: &DaemonBridge,
    events: &async_channel::Receiver<DaemonUiEvent>,
) -> Result<DaemonStamp, Box<dyn std::error::Error>> {
    match tokio::time::timeout(DEADLINE, next_change(events)).await?? {
        DaemonUiEvent::Connected {
            daemon,
            embedded,
            connection_generation,
            ..
        } => {
            assert!(!embedded);
            assert!(bridge.accept_connection(connection_generation));
            Ok(daemon)
        }
        other => Err(format!("expected Connected, got {other:?}").into()),
    }
}

async fn lose_and_find_the_daemon() -> TestResult {
    let (shutdown, server) = start_daemon().await?;
    let (bridge, events) = DaemonBridge::start(tokio::runtime::Handle::current());
    let first = connected(&bridge, &events).await?;

    let _ = shutdown.send(());
    tokio::time::timeout(DEADLINE, server).await??;
    let lost = match tokio::time::timeout(DEADLINE, next_change(&events)).await?? {
        DaemonUiEvent::Disconnected {
            connection_generation,
        } => connection_generation,
        other => return Err(format!("expected Disconnected, got {other:?}").into()),
    };

    bridge.wait_for_daemon(lost);
    let early = tokio::time::timeout(NO_DAEMON_WINDOW, next_change(&events)).await;
    assert!(early.is_err(), "waiting reported {early:?} with no daemon");
    assert!(
        DaemonClient::connect_default().await.is_err(),
        "waiting started a daemon"
    );

    let (shutdown, server) = start_daemon().await?;
    let second = connected(&bridge, &events).await?;
    assert_ne!(first.instance_id, second.instance_id);

    drop(bridge);
    let _ = shutdown.send(());
    tokio::time::timeout(DEADLINE, server).await??;
    Ok(())
}
