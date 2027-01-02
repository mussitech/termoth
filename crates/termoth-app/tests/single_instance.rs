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

/// On one thread the primary cannot run between two steps of the later start, so asking must not
/// depend on what the primary does meanwhile.
#[test]
fn a_start_after_the_primary_is_sent_to_it_at_once() -> TestResult {
    let dir = TempDir::new("after")?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        assert!(
            start(dir.endpoint()).await?,
            "the first start is the primary"
        );
        assert!(!start(dir.endpoint()).await?, "the second is sent to it");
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

/// Anyone may open a pipe first under the app's name: one with the default, looser DACL stands
/// for another user's.
#[cfg(windows)]
#[test]
fn a_pipe_that_is_not_ours_does_not_keep_the_app_from_starting() -> TestResult {
    use interprocess::local_socket::tokio::prelude::*;
    use interprocess::local_socket::{GenericNamespaced, ListenerOptions};

    let dir = TempDir::new("foreign")?;
    let endpoint = dir.endpoint();
    Runtime::new()?.block_on(async {
        let name = endpoint.pipe_name().to_ns_name::<GenericNamespaced>()?;
        let pipe = ListenerOptions::new().name(name).create_tokio()?;
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok(stream) = pipe.accept().await {
                held.push(stream);
            }
        });

        let claimed = claim(endpoint.clone(), Limits::DEFAULT).await;

        assert!(matches!(claimed, Claim::Unguarded(_)), "{claimed:?}");
        Ok(())
    })
}

/// The same with no instance left free, so its owner cannot be read: here the pipe's only one is
/// taken by a client of its own.
#[cfg(windows)]
#[test]
fn a_busy_pipe_not_verified_as_ours_does_not_keep_the_app_from_starting() -> TestResult {
    use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};

    let dir = TempDir::new("busy")?;
    let endpoint = dir.endpoint();
    let limits = Limits {
        total: Duration::from_millis(300),
        answer: Duration::from_millis(100),
    };
    Runtime::new()?.block_on(async {
        let path = endpoint.to_string();
        let _server = ServerOptions::new().max_instances(1).create(&path)?;
        let _client = ClientOptions::new().open(&path)?;

        let claimed = tokio::time::timeout(Duration::from_secs(5), claim(endpoint, limits)).await?;

        assert!(matches!(claimed, Claim::Unguarded(_)), "{claimed:?}");
        Ok(())
    })
}
