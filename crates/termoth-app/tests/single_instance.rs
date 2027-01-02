#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::time::Duration;

use termoth_app::single_instance::{ActivateRequest, Claim, Limits, claim, serve};
use termoth_daemon::{IpcEndpoint, IpcListener};
use tokio::runtime::Runtime;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("tsi-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn endpoint(&self) -> IpcEndpoint {
        IpcEndpoint::from_path(self.0.join("r").join("app"))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A start as the app makes it; `true` for the primary, which answers from then on.
async fn start(endpoint: IpcEndpoint) -> Result<bool, String> {
    match claim(endpoint, Limits::DEFAULT).await {
        Claim::Primary(listener) => {
            let (requests, received) = async_channel::bounded::<ActivateRequest>(1);
            tokio::spawn(serve(listener, requests, Limits::DEFAULT.answer));
            tokio::spawn(async move {
                while let Ok(reply) = received.recv().await {
                    let _ = reply.send(true);
                }
            });
            Ok(true)
        }
        Claim::Activated => Ok(false),
        other => Err(format!("{other:?}")),
    }
}

#[test]
fn two_starts_at_once_give_one_primary() -> TestResult {
    let dir = TempDir::new("two")?;
    Runtime::new()?.block_on(async {
        let first = tokio::spawn(start(dir.endpoint()));
        let second = tokio::spawn(start(dir.endpoint()));
        assert_ne!(first.await??, second.await??, "one primary, one sent to it");
        Ok(())
    })
}

/// What a crash leaves behind: the lock file, no longer locked, and the socket.
#[cfg(unix)]
#[test]
fn what_a_crash_left_does_not_block_the_next_start() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = TempDir::new("stale")?;
    let runtime = dir.0.join("r");
    std::fs::create_dir(&runtime)?;
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700))?;
    std::fs::write(runtime.join("app.lock"), b"")?;
    drop(std::os::unix::net::UnixListener::bind(runtime.join("app"))?);

    let claimed = Runtime::new()?.block_on(claim(dir.endpoint(), Limits::DEFAULT));

    assert!(matches!(claimed, Claim::Primary(_)), "{claimed:?}");
    Ok(())
}

#[test]
fn a_primary_that_never_answers_is_reported() -> TestResult {
    let dir = TempDir::new("mute")?;
    let limits = Limits {
        total: Duration::from_millis(300),
        answer: Duration::from_millis(100),
    };
    Runtime::new()?.block_on(async {
        let _held = IpcListener::bind(dir.endpoint()).await?;
        let claimed = claim(dir.endpoint(), limits).await;
        assert!(matches!(claimed, Claim::Unanswered), "{claimed:?}");
        Ok(())
    })
}
