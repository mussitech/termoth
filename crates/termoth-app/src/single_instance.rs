//! One app process for each pair of state and runtime folders.
//!
//! The primary owns an owner-only local endpoint, as the daemon does: on Unix a socket in the
//! runtime folder, named after the state folder, behind a lock file; on Windows a named pipe.
//! The system frees it when the process dies. A later start sends one byte, "come to the
//! front", waits for the answer and ends. Nothing else crosses: no path, command or text.

use std::path::Path;
use std::time::Duration;

use termoth_daemon::{
    DaemonError, IpcEndpoint, IpcListener, IpcStream, connect_endpoint_without_waiting,
    default_ipc_endpoint, endpoint_holder_is_ours,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, timeout};

use crate::state_persist::default_ui_state_path;

const ACTIVATE: u8 = b'A';
const ACTIVATED: u8 = b'K';
/// Longest the primary waits for the other side of one connection.
const PEER_TIMEOUT: Duration = Duration::from_millis(500);
const RETRY_DELAY: Duration = Duration::from_millis(100);

/// A request for the window: answer `true` at once when this process stays, `false` when it is on
/// its way out. Never wait for the window to come forward: starts that queue up would give up.
pub type ActivateRequest = oneshot::Sender<bool>;

/// How long the two sides wait.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// A later start stops asking after this long; a request already sent is still waited for.
    pub total: Duration,
    /// One request waits this long for its answer.
    pub answer: Duration,
}

impl Limits {
    /// Long enough for a primary that is still starting, or quitting, to be ready or gone.
    pub const DEFAULT: Self = Self {
        total: Duration::from_secs(10),
        answer: Duration::from_secs(2),
    };
}

/// What this start is.
#[derive(Debug)]
pub enum Claim {
    /// The only one: [`serve`] the listener for as long as the app runs.
    Primary(IpcListener),
    /// Another one runs and has come to the front: end.
    Activated,
    /// Another one of this user's holds the claim and did not answer: say so and end.
    Unanswered,
    /// The lock or the endpoint cannot be used here: start all the same.
    Unguarded(DaemonError),
}

/// The endpoint of the state and runtime folders of this environment. `None` when either is
/// unknown, and then nothing is guarded.
#[must_use]
pub fn default_endpoint() -> Option<IpcEndpoint> {
    let state = default_ui_state_path().ok()?;
    let daemon = default_ipc_endpoint().ok()?;
    endpoint_for(state.parent()?, &daemon)
}

#[cfg(unix)]
fn endpoint_for(state_dir: &Path, daemon: &IpcEndpoint) -> Option<IpcEndpoint> {
    // FNV-1a: two builds, as around an update, must derive the same name.
    let hash = state_dir
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    // No longer than the daemon's socket name, so the path fits where that one does.
    let name = format!("app-{:08x}", hash >> 32);
    let runtime_dir = daemon.unix_path()?.parent()?;
    Some(IpcEndpoint::from_path(runtime_dir.join(name)))
}

/// Windows has no runtime folder: the daemon's pipe, one for each user, stands for it. The pipe
/// name is a hash of the whole path.
#[cfg(not(unix))]
fn endpoint_for(state_dir: &Path, daemon: &IpcEndpoint) -> Option<IpcEndpoint> {
    Some(IpcEndpoint::from_path(state_dir.join(daemon.pipe_name())))
}

/// Takes the claim, or asks whoever holds it to come to the front. A holder that is starting or
/// ending is waited for, and the claim taken once it is free. No new attempt starts after
/// `limits.total`, and one under way has its own `limits.answer`.
pub async fn claim(endpoint: IpcEndpoint, limits: Limits) -> Claim {
    let deadline = Instant::now() + limits.total;
    loop {
        match IpcListener::bind(endpoint.clone()).await {
            Ok(listener) => return Claim::Primary(listener),
            Err(DaemonError::AlreadyRunning(_)) => {}
            Err(err) => return Claim::Unguarded(err),
        }
        match timeout(limits.answer, ask(&endpoint)).await {
            Ok(Ok(true)) => return Claim::Activated,
            // Busy, gone or not ready yet: look again.
            Ok(Err(err)) if is_not_ours(&err) => return Claim::Unguarded(err),
            _ => {}
        }
        if Instant::now() >= deadline {
            break;
        }
        sleep(RETRY_DELAY).await;
    }
    // Anyone may hold the name and keep it busy: only a holder known to be this user's stops the
    // start.
    if endpoint_holder_is_ours(&endpoint) {
        Claim::Unanswered
    } else {
        Claim::Unguarded(DaemonError::InvalidEndpoint {
            endpoint: endpoint.to_string(),
            reason: "the holder did not answer and is not verified as this user's",
        })
    }
}

/// Whether the holder answered with an acknowledgement; an error when it could not be reached.
async fn ask(endpoint: &IpcEndpoint) -> Result<bool, DaemonError> {
    let mut stream = connect_endpoint_without_waiting(endpoint).await?;
    let mut answer = [0];
    Ok(stream.write_all(&[ACTIVATE]).await.is_ok()
        && stream.read_exact(&mut answer).await.is_ok()
        && answer == [ACTIVATED])
}

/// A pipe another user owns, or opened to others, is no instance of this app: waiting for it
/// would let that user keep the app from starting.
#[cfg(windows)]
fn is_not_ours(err: &DaemonError) -> bool {
    match err {
        // The owner or DACL check.
        DaemonError::InvalidEndpoint { .. } => true,
        DaemonError::Io(err) => err.kind() == std::io::ErrorKind::PermissionDenied,
        _ => false,
    }
}

/// The socket sits in an owner-only folder, and a starting primary's is not yet closed to others
/// for a moment: every failure is worth another look.
#[cfg(not(windows))]
fn is_not_ours(_: &DaemonError) -> bool {
    false
}

/// Passes each request to come to the front on to `requests`, one at a time, until the app drops
/// the receiver.
pub async fn serve(
    listener: IpcListener,
    requests: async_channel::Sender<ActivateRequest>,
    answer_limit: Duration,
) {
    while !requests.is_closed() {
        match listener.accept().await {
            Ok(stream) => answer(stream, &requests, answer_limit).await,
            Err(err) => {
                tracing::debug!(kind = %err.kind(), "refused a connection from another start");
                sleep(RETRY_DELAY).await;
            }
        }
    }
}

async fn answer(
    mut stream: IpcStream,
    requests: &async_channel::Sender<ActivateRequest>,
    answer_limit: Duration,
) {
    let mut request = [0];
    let read = timeout(PEER_TIMEOUT, stream.read_exact(&mut request)).await;
    if !matches!(read, Ok(Ok(_))) || request != [ACTIVATE] {
        return;
    }
    let (reply, activated) = oneshot::channel();
    let front = async { requests.send(reply).await.is_ok() && activated.await == Ok(true) };
    if !matches!(timeout(answer_limit, front).await, Ok(true)) {
        return;
    }
    if stream.write_all(&[ACTIVATED]).await.is_ok() {
        // Until the other side has read it and hung up: closing a pipe first can lose it.
        let _ = timeout(PEER_TIMEOUT, stream.read(&mut request)).await;
    }
}
