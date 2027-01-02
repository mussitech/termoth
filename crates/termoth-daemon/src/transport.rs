use std::collections::HashMap;
#[cfg(unix)]
use std::env;
use std::fmt;
use std::io;
#[cfg(not(unix))]
use std::path::Component;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

#[cfg(unix)]
use interprocess::local_socket::GenericFilePath;
#[cfg(not(unix))]
use interprocess::local_socket::GenericNamespaced;
use interprocess::local_socket::tokio::prelude::*;
use interprocess::local_socket::{ListenerOptions, Name};
use serde::Serialize;
use serde::de::DeserializeOwned;
#[cfg(not(unix))]
use sha2::{Digest, Sha256};
use termoth_protocol::{
    DaemonMessage, ENVELOPE_HEADER_LEN, Envelope, EnvelopeHeader, FRAME_HEADER_LEN, FrameHeader,
    Lane, MAX_FRAME_BYTES, PaneId, ProtocolError, decode_payload, encode_frame,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::mpsc;

use crate::DaemonError;
#[cfg(unix)]
use crate::lock_file::LockFile;

/// Bounded per-connection channel capacity for control & event lanes.
pub(crate) const CONTROL_OUTBOUND_CAPACITY: usize = 64;

/// Bounded per-connection channel capacity for render delta & snapshot lanes.
pub(crate) const RENDER_OUTBOUND_CAPACITY: usize = 64;

/// Maximum time allowed for a client to finish sending a frame once its first header byte arrives.
const FRAME_BODY_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum time allowed for writing or flushing a single outbound frame to a connected client.
const FRAME_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(not(unix))]
const MAX_WINDOWS_PIPE_NAME_LEN: usize = 96;

/// Local IPC endpoint identifying the daemon's Unix domain socket or Windows named pipe.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IpcEndpoint {
    #[cfg(unix)]
    socket_path: PathBuf,
    #[cfg(not(unix))]
    pipe_name: String,
}

impl IpcEndpoint {
    /// Creates an [`IpcEndpoint`] from a filesystem path.
    ///
    /// - On Unix, binds directly to `path` as a Unix domain socket.
    /// - On Windows, derives a deterministic local named pipe (`termoth-<sha256-prefix>`)
    ///   for filesystem paths or strips a leading `\\.\pipe\` prefix if already a safe local pipe
    ///   name.
    #[must_use]
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        #[cfg(unix)]
        {
            Self { socket_path: path }
        }
        #[cfg(not(unix))]
        {
            let raw = path.to_string_lossy();
            Self {
                pipe_name: normalize_windows_pipe_name(&raw),
            }
        }
    }

    /// Parses a CLI `--socket` argument into an [`IpcEndpoint`].
    pub fn from_arg(raw: &str) -> Result<Self, DaemonError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DaemonError::InvalidEndpoint {
                endpoint: raw.to_owned(),
                reason: "endpoint must not be empty",
            });
        }
        if trimmed.contains('\0') {
            return Err(DaemonError::InvalidEndpoint {
                endpoint: raw.to_owned(),
                reason: "endpoint must not contain NUL bytes",
            });
        }

        #[cfg(unix)]
        {
            Ok(Self::from_path(PathBuf::from(trimmed)))
        }

        #[cfg(not(unix))]
        {
            parse_windows_endpoint_arg(trimmed)
        }
    }

    /// Returns the Unix domain socket path when running on Unix platforms.
    #[cfg(unix)]
    #[must_use]
    pub fn unix_path(&self) -> Option<&Path> {
        Some(self.socket_path.as_path())
    }

    /// Returns `None` on non-Unix platforms (Windows uses named pipes).
    #[cfg(not(unix))]
    #[must_use]
    pub fn unix_path(&self) -> Option<&Path> {
        None
    }

    /// Returns the Windows named pipe name when running on non-Unix platforms.
    #[cfg(not(unix))]
    #[must_use]
    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    pub(crate) fn to_local_socket_name(&self) -> Result<Name<'_>, DaemonError> {
        #[cfg(unix)]
        {
            self.socket_path
                .as_path()
                .to_fs_name::<GenericFilePath>()
                .map_err(DaemonError::Io)
        }
        #[cfg(not(unix))]
        {
            validate_windows_pipe_name(&self.pipe_name)?;
            self.pipe_name
                .as_str()
                .to_ns_name::<GenericNamespaced>()
                .map_err(DaemonError::Io)
        }
    }
}

impl fmt::Display for IpcEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(unix)]
        {
            write!(f, "{}", self.socket_path.display())
        }
        #[cfg(not(unix))]
        {
            write!(f, r"\\.\pipe\{}", self.pipe_name)
        }
    }
}

/// Resolves the platform's default owner-only local IPC endpoint for `termothd`.
///
/// - On Unix: `$XDG_RUNTIME_DIR/termoth/termothd.sock` when `XDG_RUNTIME_DIR` is an absolute path,
///   otherwise `$HOME/.termoth/run/termothd.sock` when `HOME` is an absolute path.
/// - On Windows: `\\.\pipe\termoth-<16-hex-sid-hash>` derived strictly from the current process
///   token user SID (`GetTokenInformation(TokenUser)`), never from spoofable environment variables.
pub fn default_ipc_endpoint() -> Result<IpcEndpoint, DaemonError> {
    #[cfg(unix)]
    {
        if let Some(xdg_runtime) = env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            let base = PathBuf::from(xdg_runtime);
            if base.is_absolute() {
                return Ok(IpcEndpoint {
                    socket_path: base.join("termoth").join("termothd.sock"),
                });
            }
        }
        if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            let base = PathBuf::from(home);
            if base.is_absolute() {
                return Ok(IpcEndpoint {
                    socket_path: base.join(".termoth").join("run").join("termothd.sock"),
                });
            }
        }
        Err(DaemonError::MissingRuntimeDir)
    }

    #[cfg(windows)]
    {
        let user_sid = crate::sys::win::current_user_sid_string()?;
        let mut hasher = Sha256::new();
        hasher.update(b"termoth-default-ipc-v2:");
        hasher.update(user_sid.as_bytes());
        let digest = hex::encode(hasher.finalize());
        Ok(IpcEndpoint {
            pipe_name: format!("termoth-{}", &digest[..16]),
        })
    }

    #[cfg(not(any(unix, windows)))]
    {
        Err(DaemonError::MissingRuntimeDir)
    }
}

#[cfg(not(unix))]
fn is_safe_windows_pipe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_WINDOWS_PIPE_NAME_LEN
        && name != "."
        && name != ".."
        && !name.contains("..")
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[cfg(not(unix))]
fn validate_windows_pipe_name(name: &str) -> Result<(), DaemonError> {
    if !is_safe_windows_pipe_name(name) {
        return Err(DaemonError::InvalidEndpoint {
            endpoint: name.to_owned(),
            reason: "Windows named pipe name must be a safe local identifier without traversal or path separators",
        });
    }
    Ok(())
}

#[cfg(not(unix))]
fn hash_windows_pipe_path(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"termoth-pipe-path-v1:");
    hasher.update(raw.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("termoth-{}", &digest[..16])
}

#[cfg(not(unix))]
fn strip_local_pipe_prefix(raw: &str) -> Option<&str> {
    raw.strip_prefix(r"\\.\pipe\")
        .or_else(|| raw.strip_prefix("//./pipe/"))
}

#[cfg(not(unix))]
fn parse_windows_endpoint_arg(trimmed: &str) -> Result<IpcEndpoint, DaemonError> {
    if let Some(stripped) = strip_local_pipe_prefix(trimmed) {
        validate_windows_pipe_name(stripped)?;
        return Ok(IpcEndpoint {
            pipe_name: stripped.to_owned(),
        });
    }

    // Explicitly reject remote UNC/SMB named pipe endpoints (`\\server\pipe\...`).
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err(DaemonError::InvalidEndpoint {
            endpoint: trimmed.to_owned(),
            reason: "remote named pipe endpoints are forbidden; only local `\\\\.\\pipe\\<name>` is allowed",
        });
    }

    // Plain pipe identifier (no path separators or drive prefix): enforce strict safe name rules.
    if !trimmed.contains('\\') && !trimmed.contains('/') && !trimmed.contains(':') {
        validate_windows_pipe_name(trimmed)?;
        return Ok(IpcEndpoint {
            pipe_name: trimmed.to_owned(),
        });
    }

    // Local filesystem path: reject `..` traversal components, then derive a local pipe name.
    if Path::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(DaemonError::InvalidEndpoint {
            endpoint: trimmed.to_owned(),
            reason: "endpoint path must not contain parent-directory traversal (`..`)",
        });
    }

    Ok(IpcEndpoint {
        pipe_name: hash_windows_pipe_path(trimmed),
    })
}

#[cfg(not(unix))]
fn normalize_windows_pipe_name(raw: &str) -> String {
    if let Some(stripped) = strip_local_pipe_prefix(raw) {
        if is_safe_windows_pipe_name(stripped) {
            return stripped.to_owned();
        }
        return hash_windows_pipe_path(raw);
    }

    if !raw.contains('\\')
        && !raw.contains('/')
        && !raw.contains(':')
        && is_safe_windows_pipe_name(raw)
    {
        raw.to_owned()
    } else {
        hash_windows_pipe_path(raw)
    }
}

/// Exclusive ownership of an endpoint before anything listens on it, so a daemon can prepare its
/// state while clients still see no listener.
///
/// On Unix ownership is the lock file `<socket>.lock`. Windows needs no file: a live listener is
/// detected by connecting to it, and of two daemons starting together the database lock, or the
/// exclusive first pipe instance when their databases differ, lets only one listen.
#[derive(Debug)]
pub(crate) struct EndpointClaim {
    endpoint: IpcEndpoint,
    #[cfg(unix)]
    lock: LockFile,
}

impl EndpointClaim {
    /// Fails with [`DaemonError::AlreadyRunning`] when `endpoint` is already owned or served.
    pub(crate) async fn acquire(endpoint: IpcEndpoint) -> Result<Self, DaemonError> {
        #[cfg(unix)]
        {
            let lock = unix_fs::prepare_socket_path(&endpoint.socket_path).await?;
            Ok(Self { endpoint, lock })
        }

        #[cfg(windows)]
        {
            validate_windows_pipe_name(&endpoint.pipe_name)?;
            probe_live_pipe(&endpoint)?;
            Ok(Self { endpoint })
        }

        #[cfg(not(any(unix, windows)))]
        {
            Ok(Self { endpoint })
        }
    }

    /// Creates the owner-only listener, keeping ownership for as long as it lives.
    pub(crate) fn listen(self) -> Result<BoundListener, DaemonError> {
        #[cfg(unix)]
        {
            let Self { endpoint, lock } = self;
            let name = endpoint.to_local_socket_name()?;
            let opts = ListenerOptions::new().name(name).reclaim_name(false);
            #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
            let opts = {
                use interprocess::os::unix::local_socket::ListenerOptionsExt as _;
                opts.mode(0o600)
            };
            let listener = opts.create_tokio().map_err(|err| {
                if err.kind() == io::ErrorKind::AddrInUse {
                    DaemonError::AlreadyRunning(endpoint.to_string())
                } else {
                    DaemonError::ListenFailed {
                        endpoint: endpoint.to_string(),
                        source: err,
                    }
                }
            })?;
            let identity = match unix_fs::harden_socket_file(&endpoint.socket_path) {
                Ok(id) => id,
                Err((err, owned_id)) => {
                    drop(listener);
                    if let Some((dev, ino)) = owned_id {
                        unix_fs::remove_owned_socket(&endpoint.socket_path, dev, ino);
                    }
                    return Err(err);
                }
            };
            Ok(BoundListener {
                listener,
                endpoint,
                socket_identity: Some(identity),
                _endpoint_lock: lock,
            })
        }

        #[cfg(windows)]
        {
            use interprocess::os::windows::local_socket::ListenerOptionsExt as _;

            let Self { endpoint } = self;
            let sd = crate::sys::win::current_user_owner_only_sd()?;
            let name = endpoint.to_local_socket_name()?;
            // `interprocess`'s `PipeListenerOptions::new()` sets `accept_remote: false`
            // (`PIPE_REJECT_REMOTE_CLIENTS`) and `create_tokio()` passes `first: true`
            // (`FILE_FLAG_FIRST_PIPE_INSTANCE`) on the initial pipe instance alongside our
            // protected current-user-SID DACL (`D:P(A;;GA;;;<user-sid>)`).
            let listener = ListenerOptions::new()
                .name(name)
                .security_descriptor(sd)
                .create_tokio()
                .map_err(|err| {
                    if crate::sys::win::is_pipe_already_running_error(&err) {
                        DaemonError::AlreadyRunning(endpoint.to_string())
                    } else {
                        DaemonError::ListenFailed {
                            endpoint: endpoint.to_string(),
                            source: err,
                        }
                    }
                })?;
            Ok(BoundListener { listener, endpoint })
        }

        #[cfg(not(any(unix, windows)))]
        {
            let Self { endpoint } = self;
            let name = endpoint.to_local_socket_name()?;
            let listener = ListenerOptions::new().name(name).create_tokio()?;
            Ok(BoundListener { listener, endpoint })
        }
    }
}

/// Detects a live server without creating a pipe instance of our own.
#[cfg(windows)]
fn probe_live_pipe(endpoint: &IpcEndpoint) -> Result<(), DaemonError> {
    use std::os::windows::fs::OpenOptionsExt as _;

    // Keeps a foreign pipe server from impersonating this process.
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

    match std::fs::OpenOptions::new()
        .read(true)
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(endpoint.to_string())
    {
        Ok(_) => Err(DaemonError::AlreadyRunning(endpoint.to_string())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) if crate::sys::win::is_pipe_already_running_error(&err) => {
            Err(DaemonError::AlreadyRunning(endpoint.to_string()))
        }
        Err(err) => Err(DaemonError::Io(err)),
    }
}

/// Bound local IPC listener that enforces owner-only permissions and safe socket cleanup.
pub(crate) struct BoundListener {
    listener: LocalSocketListener,
    endpoint: IpcEndpoint,
    #[cfg(unix)]
    socket_identity: Option<unix_fs::SocketIdentity>,
    // Declared after `listener` so ownership is released only once the listener is closed.
    #[cfg(unix)]
    _endpoint_lock: LockFile,
}

impl fmt::Debug for BoundListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundListener")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl BoundListener {
    /// Takes ownership of `endpoint` and listens on it at once.
    pub(crate) async fn bind(endpoint: IpcEndpoint) -> Result<Self, DaemonError> {
        // No probe on Windows: it takes the owner's only free pipe instance, and the next one is
        // made once the owner's `accept` wakes, so a start asking right after finds it busy.
        // `listen` validates the name and refuses a second owner by itself.
        #[cfg(windows)]
        let claim = EndpointClaim { endpoint };
        #[cfg(not(windows))]
        let claim = EndpointClaim::acquire(endpoint).await?;
        claim.listen()
    }

    pub(crate) fn endpoint(&self) -> &IpcEndpoint {
        &self.endpoint
    }

    pub(crate) async fn accept(&self) -> io::Result<LocalSocketStream> {
        let stream = self.listener.accept().await?;
        #[cfg(unix)]
        {
            verify_unix_peer_uid(&stream)?;
        }
        Ok(stream)
    }

    /// Removes the Unix socket file only if it still matches the exact `(dev, ino)` bound by this
    /// listener, belongs to the current effective UID, has `nlink == 1`, and is not a symlink.
    pub(crate) fn cleanup_socket(&mut self) {
        #[cfg(unix)]
        if let Some((dev, ino)) = self.socket_identity.take() {
            unix_fs::remove_owned_socket(&self.endpoint.socket_path, dev, ino);
        }
    }
}

impl Drop for BoundListener {
    fn drop(&mut self) {
        self.cleanup_socket();
    }
}

/// Shared handle around [`LocalSocketStream`] enabling concurrent async read and write tasks
/// via `&LocalSocketStream`'s `AsyncRead`/`AsyncWrite` implementations without deprecated `split`.
#[derive(Clone)]
pub(crate) struct SharedStream(Arc<LocalSocketStream>);

impl SharedStream {
    pub(crate) fn new(stream: LocalSocketStream) -> Self {
        Self(Arc::new(stream))
    }
}

impl fmt::Debug for SharedStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedStream").finish_non_exhaustive()
    }
}

impl AsyncRead for SharedStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut inner: &LocalSocketStream = &self.0;
        Pin::new(&mut inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for SharedStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut inner: &LocalSocketStream = &self.0;
        Pin::new(&mut inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut inner: &LocalSocketStream = &self.0;
        Pin::new(&mut inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut inner: &LocalSocketStream = &self.0;
        Pin::new(&mut inner).poll_shutdown(cx)
    }
}

/// Connects to a live `termothd` local IPC endpoint after verifying owner-only endpoint security.
pub(crate) async fn connect_stream(
    endpoint: &IpcEndpoint,
) -> Result<LocalSocketStream, DaemonError> {
    #[cfg(unix)]
    {
        unix_fs::validate_client_socket_path(&endpoint.socket_path)?;
    }
    #[cfg(windows)]
    {
        validate_windows_pipe_name(&endpoint.pipe_name)?;
    }

    let name = endpoint.to_local_socket_name()?;
    let stream = LocalSocketStream::connect(name).await?;

    #[cfg(unix)]
    {
        verify_unix_peer_uid(&stream).map_err(|err| {
            if err.kind() == io::ErrorKind::PermissionDenied {
                DaemonError::UnsafeSocketPath {
                    path: endpoint.socket_path.clone(),
                    reason: "connected IPC daemon peer effective UID does not match current user",
                }
            } else {
                DaemonError::Io(err)
            }
        })?;
    }

    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle as _;

        let handle = match &stream {
            LocalSocketStream::NamedPipe(pipe) => pipe.as_handle(),
        };
        verify_pipe_server(endpoint, handle)?;
    }

    Ok(stream)
}

#[cfg(windows)]
fn verify_pipe_server(
    endpoint: &IpcEndpoint,
    handle: std::os::windows::io::BorrowedHandle<'_>,
) -> Result<(), DaemonError> {
    crate::sys::win::verify_pipe_owner_and_dacl(handle).map_err(|err| {
        if err.kind() == io::ErrorKind::PermissionDenied {
            DaemonError::InvalidEndpoint {
                endpoint: endpoint.to_string(),
                reason: "named pipe server failed owner/DACL security verification",
            }
        } else {
            DaemonError::Io(err)
        }
    })
}

/// [`connect_endpoint`], but a Windows pipe with no free instance is an error at once.
/// `connect_endpoint` waits for one without limit, on a thread that a timeout does not stop.
pub async fn connect_endpoint_without_waiting(
    endpoint: &IpcEndpoint,
) -> Result<impl AsyncRead + AsyncWrite + Unpin + use<>, DaemonError> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle as _;

        validate_windows_pipe_name(&endpoint.pipe_name)?;
        // Opens with `SECURITY_IDENTIFICATION`, so the server cannot impersonate this process.
        let stream =
            tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint.to_string())?;
        verify_pipe_server(endpoint, stream.as_handle())?;
        Ok(stream)
    }

    #[cfg(not(windows))]
    {
        connect_endpoint(endpoint).await
    }
}

/// Whether the [`IpcListener`] at `endpoint` is one of this user's, learned without connecting to
/// it. A Windows pipe shows its owner only to a client that got an instance, so the listener also
/// holds a named mutex, whose owner and DACL are checked here. `true` elsewhere: the socket sits
/// in an owner-only folder.
#[must_use]
pub fn endpoint_holder_is_ours(endpoint: &IpcEndpoint) -> bool {
    #[cfg(windows)]
    {
        crate::sys::win::owner_marker_is_ours(&endpoint.pipe_name)
    }

    #[cfg(not(windows))]
    {
        let _ = endpoint;
        true
    }
}

/// Owner-verified local IPC stream connected to `termothd` over a Unix domain socket or Windows
/// named pipe.
pub struct IpcStream(LocalSocketStream);

impl fmt::Debug for IpcStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IpcStream").finish_non_exhaustive()
    }
}

impl AsyncRead for IpcStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
    }
}

impl AsyncWrite for IpcStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().0).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_shutdown(cx)
    }
}

/// Owner-only local IPC listener enforcing `0o600` in `0o700` on Unix and a protected
/// current-user-SID DACL on Windows, verifying peer identity on every accepted stream.
#[derive(Debug)]
pub struct IpcListener {
    inner: BoundListener,
    /// What [`endpoint_holder_is_ours`] looks for, held as long as the listener.
    #[cfg(windows)]
    _marker: Option<std::os::windows::io::OwnedHandle>,
}

impl IpcListener {
    /// Binds an owner-only local IPC listener at `endpoint`.
    pub async fn bind(endpoint: IpcEndpoint) -> Result<Self, DaemonError> {
        let inner = BoundListener::bind(endpoint).await?;
        #[cfg(windows)]
        let _marker = crate::sys::win::create_owner_marker(&inner.endpoint.pipe_name)
            .inspect_err(|err| {
                tracing::warn!(kind = %err.kind(), "cannot mark the pipe as this user's");
            })
            .ok();
        Ok(Self {
            inner,
            #[cfg(windows)]
            _marker,
        })
    }

    /// Returns the bound local IPC endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &IpcEndpoint {
        self.inner.endpoint()
    }

    /// Accepts the next owner-verified client connection.
    pub async fn accept(&self) -> io::Result<IpcStream> {
        self.inner.accept().await.map(IpcStream)
    }
}

/// Connects to an owner-only local IPC endpoint after verifying endpoint permissions and peer
/// identity (`geteuid` on Unix, current-user-SID owner/DACL on Windows).
pub async fn connect_endpoint(endpoint: &IpcEndpoint) -> Result<IpcStream, DaemonError> {
    connect_stream(endpoint).await.map(IpcStream)
}

/// The process at the other end of an accepted stream, `None` when the OS will not say.
pub(crate) fn peer_pid(stream: &LocalSocketStream) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsFd as _;
        let LocalSocketStream::UdSocket(socket) = stream;
        crate::sys::peer_pid(socket.as_fd())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        u32::try_from(stream.peer_creds().ok()?.pid()?).ok()
    }
    #[cfg(windows)]
    {
        stream.peer_creds().ok()?.pid()
    }
}

#[cfg(unix)]
fn verify_unix_peer_uid(stream: &LocalSocketStream) -> io::Result<()> {
    let expected_uid = crate::sys::effective_uid();
    let creds = stream.peer_creds()?;
    match creds.euid() {
        Some(peer_uid) if peer_uid == expected_uid => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "rejected local IPC peer with mismatched effective UID",
        )),
    }
}

/// Reads and validates one framed [`Envelope`] from an async stream.
///
/// Enforces [`MAX_FRAME_BYTES`], valid [`Lane`], [`termoth_protocol::MAGIC`], and
/// [`termoth_protocol::PROTOCOL_MAJOR`] strictly **before** allocating the variable-length
/// payload buffer so a rogue client cannot trigger unbounded allocations.
///
/// Returns `Ok(None)` on a clean EOF at a frame boundary.
pub async fn read_framed<R, T>(reader: &mut R) -> Result<Option<(Lane, Envelope<T>)>, DaemonError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut header_buf = [0u8; FRAME_HEADER_LEN];
    match reader.read(&mut header_buf[..1]).await {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(err) => return Err(DaemonError::Io(err)),
    }

    // Once the first byte of a frame arrives, enforce a bounded deadline for the remaining bytes
    // so a stalled peer cannot pin the connection task indefinitely mid-frame.
    let read_rest = async {
        reader
            .read_exact(&mut header_buf[1..])
            .await
            .map_err(|err| {
                if err.kind() == io::ErrorKind::UnexpectedEof {
                    DaemonError::Protocol(ProtocolError::TruncatedHeader {
                        expected: FRAME_HEADER_LEN,
                        actual: 1,
                    })
                } else {
                    DaemonError::Io(err)
                }
            })?;

        // Stage 1 pre-allocation check: payload_len <= MAX_FRAME_BYTES and valid Lane.
        let header = FrameHeader::decode(header_buf)?;
        let payload_len =
            usize::try_from(header.payload_len).map_err(|_| ProtocolError::FrameTooLarge {
                len: usize::MAX,
                max: MAX_FRAME_BYTES,
            })?;
        if payload_len < ENVELOPE_HEADER_LEN {
            return Err(DaemonError::Protocol(ProtocolError::TruncatedPayload {
                expected: ENVELOPE_HEADER_LEN,
                actual: payload_len,
            }));
        }

        // Stage 2 pre-allocation check: validate MAGIC and PROTOCOL_MAJOR before allocating body.
        let mut env_buf = [0u8; ENVELOPE_HEADER_LEN];
        reader.read_exact(&mut env_buf).await.map_err(|err| {
            if err.kind() == io::ErrorKind::UnexpectedEof {
                DaemonError::Protocol(ProtocolError::TruncatedPayload {
                    expected: ENVELOPE_HEADER_LEN,
                    actual: 0,
                })
            } else {
                DaemonError::Io(err)
            }
        })?;
        let env_header = EnvelopeHeader::decode(env_buf);
        env_header.validate()?;

        let mut payload = vec![0u8; payload_len];
        payload[..ENVELOPE_HEADER_LEN].copy_from_slice(&env_buf);
        if payload_len > ENVELOPE_HEADER_LEN {
            reader
                .read_exact(&mut payload[ENVELOPE_HEADER_LEN..])
                .await
                .map_err(|err| {
                    if err.kind() == io::ErrorKind::UnexpectedEof {
                        DaemonError::Protocol(ProtocolError::TruncatedPayload {
                            expected: payload_len,
                            actual: ENVELOPE_HEADER_LEN,
                        })
                    } else {
                        DaemonError::Io(err)
                    }
                })?;
        }

        let envelope = decode_payload(header, &payload)?;
        Ok((header.lane, envelope))
    };

    match tokio::time::timeout(FRAME_BODY_READ_TIMEOUT, read_rest).await {
        Ok(res) => res.map(Some),
        Err(_) => Err(DaemonError::Io(io::Error::new(
            io::ErrorKind::TimedOut,
            "timed out waiting for framed IPC payload bytes",
        ))),
    }
}

/// Encodes and writes one framed [`Envelope`] to an async stream and flushes immediately.
pub async fn write_framed<W, T>(
    writer: &mut W,
    lane: Lane,
    envelope: &Envelope<T>,
) -> Result<(), DaemonError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let frame = encode_frame(lane, envelope)?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

/// Result of attempting a non-blocking enqueue onto a client's bounded outbound channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutboundStatus {
    Sent,
    Full,
    Closed,
}

/// The clipboard writes still to be written, the latest of each pane.
type ClipboardSlots = Arc<StdMutex<HashMap<PaneId, Vec<u8>>>>;

fn lock_slots(slots: &ClipboardSlots) -> std::sync::MutexGuard<'_, HashMap<PaneId, Vec<u8>>> {
    slots.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Bounded dual-lane outbound handle for one connected client.
///
/// Uses non-blocking `try_send` so a stalled UI client can never block `termothd` or any other
/// connected client, while prioritizing control/event frames over render deltas.
#[derive(Debug, Clone)]
pub(crate) struct ClientOutbound {
    control_tx: mpsc::Sender<Vec<u8>>,
    render_tx: mpsc::Sender<Vec<u8>>,
    /// Shared with the clones that pane subscriptions hold.
    takes_clipboard: Arc<AtomicBool>,
    clipboard: ClipboardSlots,
    clipboard_ready: mpsc::Sender<()>,
}

pub(crate) struct ClientOutboundReceiver {
    control_rx: mpsc::Receiver<Vec<u8>>,
    render_rx: mpsc::Receiver<Vec<u8>>,
    clipboard: ClipboardSlots,
    clipboard_ready: mpsc::Receiver<()>,
}

impl ClientOutbound {
    pub(crate) fn channel() -> (Self, ClientOutboundReceiver) {
        let (control_tx, control_rx) = mpsc::channel(CONTROL_OUTBOUND_CAPACITY);
        let (render_tx, render_rx) = mpsc::channel(RENDER_OUTBOUND_CAPACITY);
        let (ready_tx, ready_rx) = mpsc::channel(1);
        let clipboard = ClipboardSlots::default();
        (
            Self {
                control_tx,
                render_tx,
                takes_clipboard: Arc::default(),
                clipboard: Arc::clone(&clipboard),
                clipboard_ready: ready_tx,
            },
            ClientOutboundReceiver {
                control_rx,
                render_rx,
                clipboard,
                clipboard_ready: ready_rx,
            },
        )
    }

    pub(crate) fn accept_clipboard_writes(&self) {
        self.takes_clipboard.store(true, Ordering::Relaxed);
    }

    pub(crate) fn takes_clipboard_writes(&self) -> bool {
        self.takes_clipboard.load(Ordering::Relaxed)
    }

    /// Queues a pane's clipboard write behind the control messages, of which it takes no place:
    /// it replaces the one of that pane still waiting. A `PaneClosed` of the pane takes it along.
    pub(crate) fn send_clipboard_write(
        &self,
        pane_id: PaneId,
        msg: DaemonMessage,
    ) -> Result<(), DaemonError> {
        let frame = encode_frame(msg.default_lane(), &Envelope::new(0, msg))?;
        lock_slots(&self.clipboard).insert(pane_id, frame);
        // Full means the writer is already told.
        let _ = self.clipboard_ready.try_send(());
        Ok(())
    }

    pub(crate) fn try_send_message(
        &self,
        req_id: u64,
        msg: DaemonMessage,
    ) -> Result<OutboundStatus, DaemonError> {
        let lane = msg.default_lane();
        let closing = match &msg {
            DaemonMessage::PaneClosed { pane_id, .. } => Some(*pane_id),
            _ => None,
        };
        let mut frame = encode_frame(lane, &Envelope::new(req_id, msg))?;
        let tx = match lane {
            Lane::ControlInput | Lane::EventsHooks => &self.control_tx,
            Lane::RenderDelta | Lane::Snapshot => &self.render_tx,
        };
        let permit = match tx.try_reserve() {
            Ok(permit) => permit,
            Err(mpsc::error::TrySendError::Full(())) => return Ok(OutboundStatus::Full),
            Err(mpsc::error::TrySendError::Closed(())) => return Ok(OutboundStatus::Closed),
        };
        // One queue entry with the close: the client drops a write that names a closed pane.
        if let Some(mut write) =
            closing.and_then(|pane_id| lock_slots(&self.clipboard).remove(&pane_id))
        {
            write.append(&mut frame);
            frame = write;
        }
        permit.send(frame);
        Ok(OutboundStatus::Sent)
    }

    /// Awaits space on the control lane for direct request replies (bounded by a short timeout
    /// so a wedged client still cannot stall connection cleanup).
    pub(crate) async fn send_reply(
        &self,
        req_id: u64,
        msg: DaemonMessage,
    ) -> Result<OutboundStatus, DaemonError> {
        let lane = msg.default_lane();
        let frame = encode_frame(lane, &Envelope::new(req_id, msg))?;
        let tx = match lane {
            Lane::ControlInput | Lane::EventsHooks => &self.control_tx,
            Lane::RenderDelta | Lane::Snapshot => &self.render_tx,
        };
        match tokio::time::timeout(FRAME_WRITE_TIMEOUT, tx.send(frame)).await {
            Ok(Ok(())) => Ok(OutboundStatus::Sent),
            Ok(Err(_)) => Ok(OutboundStatus::Closed),
            Err(_) => Ok(OutboundStatus::Full),
        }
    }
}

impl ClientOutboundReceiver {
    pub(crate) async fn run_writer<W: AsyncWrite + Unpin>(mut self, mut writer: W) {
        loop {
            let frame = tokio::select! {
                biased;
                // A closed lane is skipped, so the other one is still written out.
                Some(frame) = self.control_rx.recv() => frame,
                // Empty when a close has taken the write with it.
                Some(()) = self.clipboard_ready.recv() => lock_slots(&self.clipboard)
                    .drain()
                    .flat_map(|(_, frame)| frame)
                    .collect(),
                Some(frame) = self.render_rx.recv() => frame,
                else => break,
            };

            let write_ok = matches!(
                tokio::time::timeout(FRAME_WRITE_TIMEOUT, writer.write_all(&frame)).await,
                Ok(Ok(()))
            );
            if !write_ok {
                break;
            }
            if self.control_rx.is_empty() && self.render_rx.is_empty() {
                let flush_ok = matches!(
                    tokio::time::timeout(FRAME_WRITE_TIMEOUT, writer.flush()).await,
                    Ok(Ok(()))
                );
                if !flush_ok {
                    break;
                }
            }
        }
        let _ = tokio::time::timeout(Duration::from_millis(250), writer.shutdown()).await;
    }
}

#[cfg(unix)]
mod unix_fs {
    use std::fs::{self, DirBuilder, Metadata, Permissions};
    use std::io::ErrorKind;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use tokio::net::UnixStream;

    use crate::DaemonError;
    use crate::lock_file::LockFile;

    const DIR_MODE_OWNER_ONLY: u32 = 0o700;
    const SOCKET_MODE_OWNER_ONLY: u32 = 0o600;
    const MODE_BITS_MASK: u32 = 0o7777;
    const DIR_DISALLOWED_BITS: u32 = 0o7077;
    const SOCKET_DISALLOWED_BITS: u32 = 0o7177;
    const MAX_UNIX_SOCKET_PATH_BYTES: usize = 100;
    const LIVE_PROBE_TIMEOUT: Duration = Duration::from_millis(150);

    fn is_secure_dir_mode(mode: u32) -> bool {
        let masked = mode & MODE_BITS_MASK;
        (masked & DIR_DISALLOWED_BITS) == 0 && masked == DIR_MODE_OWNER_ONLY
    }

    fn is_secure_socket_mode(mode: u32) -> bool {
        let masked = mode & MODE_BITS_MASK;
        (masked & SOCKET_DISALLOWED_BITS) == 0 && masked == SOCKET_MODE_OWNER_ONLY
    }

    fn validate_basic_socket_path(path: &Path) -> Result<&Path, DaemonError> {
        if path.as_os_str().is_empty() || path.file_name().is_none() {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "socket path must include a file name",
            });
        }
        if !path.is_absolute() {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "socket path must be absolute",
            });
        }
        if path.as_os_str().as_encoded_bytes().len() > MAX_UNIX_SOCKET_PATH_BYTES {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "Unix socket path exceeds 100-byte sun_path safety limit",
            });
        }
        let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "socket path must have a parent directory",
            });
        };
        Ok(parent)
    }

    pub(super) fn validate_client_socket_path(path: &Path) -> Result<(), DaemonError> {
        let parent = validate_basic_socket_path(path)?;
        let euid = crate::sys::effective_uid();

        let parent_meta = fs::symlink_metadata(parent)?;
        if parent_meta.file_type().is_symlink() {
            return Err(DaemonError::UnsafeSocketPath {
                path: parent.to_path_buf(),
                reason: "symlinks are not permitted for IPC socket directory",
            });
        }
        if !parent_meta.file_type().is_dir() {
            return Err(DaemonError::UnsafeSocketPath {
                path: parent.to_path_buf(),
                reason: "IPC socket parent path is not a directory",
            });
        }
        if parent_meta.uid() != euid {
            return Err(DaemonError::UnsafeSocketPath {
                path: parent.to_path_buf(),
                reason: "IPC socket parent directory is not owned by the current effective UID",
            });
        }
        let parent_mode = parent_meta.permissions().mode() & MODE_BITS_MASK;
        if (parent_mode & DIR_DISALLOWED_BITS) != 0 {
            return Err(DaemonError::InsecurePermissions {
                path: parent.to_path_buf(),
                mode: parent_mode,
                expected: DIR_MODE_OWNER_ONLY,
            });
        }

        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "symlinks are not permitted on IPC socket path",
            });
        }
        if !meta.file_type().is_socket() {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "IPC socket path is not a Unix domain socket",
            });
        }
        if meta.uid() != euid {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "IPC socket is not owned by the current effective UID",
            });
        }
        if meta.nlink() != 1 {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "IPC socket has unexpected hard-link count",
            });
        }
        let sock_mode = meta.permissions().mode() & MODE_BITS_MASK;
        if (sock_mode & SOCKET_DISALLOWED_BITS) != 0 {
            return Err(DaemonError::InsecurePermissions {
                path: path.to_path_buf(),
                mode: sock_mode,
                expected: SOCKET_MODE_OWNER_ONLY,
            });
        }

        Ok(())
    }

    fn lock_socket_path(path: &Path) -> Result<LockFile, DaemonError> {
        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        LockFile::try_acquire("endpoint", &PathBuf::from(lock_path))?
            .ok_or_else(|| DaemonError::AlreadyRunning(path.display().to_string()))
    }

    /// Takes ownership of the socket path and clears a stale socket left at it.
    pub(super) async fn prepare_socket_path(path: &Path) -> Result<LockFile, DaemonError> {
        let parent = validate_basic_socket_path(path)?;
        let euid = crate::sys::effective_uid();

        ensure_owner_only_dir(parent, euid)?;
        let lock = lock_socket_path(path)?;

        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(DaemonError::UnsafeSocketPath {
                        path: path.to_path_buf(),
                        reason: "symlinks are not permitted on IPC socket path",
                    });
                }
                if !meta.file_type().is_socket() {
                    return Err(DaemonError::UnsafeSocketPath {
                        path: path.to_path_buf(),
                        reason: "existing entry at IPC socket path is not a Unix domain socket",
                    });
                }
                if meta.uid() != euid {
                    return Err(DaemonError::UnsafeSocketPath {
                        path: path.to_path_buf(),
                        reason: "existing IPC socket is not owned by the current effective UID",
                    });
                }
                if meta.nlink() != 1 {
                    return Err(DaemonError::UnsafeSocketPath {
                        path: path.to_path_buf(),
                        reason: "existing IPC socket has unexpected hard-link count",
                    });
                }
                let expected_identity = (meta.dev(), meta.ino());

                // Stale-socket safe bind probe: connect before unlinking so we never hijack a
                // live termothd instance.
                match tokio::time::timeout(LIVE_PROBE_TIMEOUT, UnixStream::connect(path)).await {
                    Ok(Ok(_live_stream)) => {
                        return Err(DaemonError::AlreadyRunning(path.display().to_string()));
                    }
                    Err(_timed_out) => {
                        return Err(DaemonError::AlreadyRunning(path.display().to_string()));
                    }
                    Ok(Err(err))
                        if matches!(
                            err.kind(),
                            ErrorKind::ConnectionRefused | ErrorKind::NotFound
                        ) =>
                    {
                        // Re-check identity, ownership, link count, and type immediately before
                        // removing the stale socket.
                        match fs::symlink_metadata(path) {
                            Ok(recheck) => {
                                if recheck.file_type().is_symlink()
                                    || !recheck.file_type().is_socket()
                                    || recheck.uid() != euid
                                    || recheck.nlink() != 1
                                    || (recheck.dev(), recheck.ino()) != expected_identity
                                {
                                    return Err(DaemonError::UnsafeSocketPath {
                                        path: path.to_path_buf(),
                                        reason: "IPC socket identity or ownership changed before stale unlink",
                                    });
                                }
                                if let Err(rm_err) = fs::remove_file(path)
                                    && rm_err.kind() != ErrorKind::NotFound
                                {
                                    return Err(DaemonError::Io(rm_err));
                                }
                            }
                            Err(e) if e.kind() == ErrorKind::NotFound => {}
                            Err(e) => return Err(DaemonError::Io(e)),
                        }
                    }
                    Ok(Err(err)) => return Err(DaemonError::Io(err)),
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(DaemonError::Io(err)),
        }

        Ok(lock)
    }

    fn ensure_owner_only_dir(dir: &Path, euid: u32) -> Result<(), DaemonError> {
        match fs::symlink_metadata(dir) {
            Ok(meta) => verify_or_harden_dir(dir, &meta, euid),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                match DirBuilder::new()
                    .recursive(true)
                    .mode(DIR_MODE_OWNER_ONLY)
                    .create(dir)
                {
                    Ok(()) => {}
                    Err(create_err) if create_err.kind() == ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(DaemonError::Io(err)),
                }
                let meta = fs::symlink_metadata(dir)?;
                verify_or_harden_dir(dir, &meta, euid)
            }
            Err(err) => Err(DaemonError::Io(err)),
        }
    }

    fn verify_or_harden_dir(dir: &Path, meta: &Metadata, euid: u32) -> Result<(), DaemonError> {
        if meta.file_type().is_symlink() {
            return Err(DaemonError::UnsafeSocketPath {
                path: dir.to_path_buf(),
                reason: "symlinks are not permitted for IPC socket directory",
            });
        }
        if !meta.file_type().is_dir() {
            return Err(DaemonError::UnsafeSocketPath {
                path: dir.to_path_buf(),
                reason: "IPC socket parent path is not a directory",
            });
        }
        if meta.uid() != euid {
            return Err(DaemonError::UnsafeSocketPath {
                path: dir.to_path_buf(),
                reason: "IPC socket directory is not owned by the current effective UID",
            });
        }
        let mode = meta.permissions().mode() & MODE_BITS_MASK;
        if !is_secure_dir_mode(mode) {
            fs::set_permissions(dir, Permissions::from_mode(DIR_MODE_OWNER_ONLY)).map_err(
                |_| DaemonError::InsecurePermissions {
                    path: dir.to_path_buf(),
                    mode,
                    expected: DIR_MODE_OWNER_ONLY,
                },
            )?;
            let recheck = fs::symlink_metadata(dir)?;
            if recheck.file_type().is_symlink()
                || !recheck.file_type().is_dir()
                || recheck.uid() != euid
            {
                return Err(DaemonError::UnsafeSocketPath {
                    path: dir.to_path_buf(),
                    reason: "IPC socket parent directory changed unexpectedly",
                });
            }
            let verified = recheck.permissions().mode() & MODE_BITS_MASK;
            if !is_secure_dir_mode(verified) {
                return Err(DaemonError::InsecurePermissions {
                    path: dir.to_path_buf(),
                    mode: verified,
                    expected: DIR_MODE_OWNER_ONLY,
                });
            }
        }
        Ok(())
    }

    pub(super) type SocketIdentity = (u64, u64);
    pub(super) type HardenSocketError = (DaemonError, Option<SocketIdentity>);

    /// Hardens the newly bound socket file to `0o600` and verifies ownership (`uid == euid`),
    /// hard-link count (`nlink == 1`), and inode stability.
    ///
    /// On error, returns `Some((dev, ino))` ONLY when this process already verified ownership of
    /// that exact socket inode; never returns an identity for an unverified entry so callers can
    /// never perform a blind unlink.
    pub(super) fn harden_socket_file(path: &Path) -> Result<SocketIdentity, HardenSocketError> {
        let euid = crate::sys::effective_uid();
        let meta = fs::symlink_metadata(path).map_err(|e| (DaemonError::Io(e), None))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
            return Err((
                DaemonError::UnsafeSocketPath {
                    path: path.to_path_buf(),
                    reason: "bound IPC path is not a Unix domain socket",
                },
                None,
            ));
        }
        if meta.uid() != euid {
            return Err((
                DaemonError::UnsafeSocketPath {
                    path: path.to_path_buf(),
                    reason: "bound IPC socket is not owned by the current effective UID",
                },
                None,
            ));
        }
        if meta.nlink() != 1 {
            return Err((
                DaemonError::UnsafeSocketPath {
                    path: path.to_path_buf(),
                    reason: "bound IPC socket has unexpected hard-link count",
                },
                None,
            ));
        }

        let owned_id = (meta.dev(), meta.ino());
        let mode = meta.permissions().mode() & MODE_BITS_MASK;
        if !is_secure_socket_mode(mode) {
            fs::set_permissions(path, Permissions::from_mode(SOCKET_MODE_OWNER_ONLY)).map_err(
                |_| {
                    (
                        DaemonError::InsecurePermissions {
                            path: path.to_path_buf(),
                            mode,
                            expected: SOCKET_MODE_OWNER_ONLY,
                        },
                        Some(owned_id),
                    )
                },
            )?;
        }

        let verified_meta =
            fs::symlink_metadata(path).map_err(|e| (DaemonError::Io(e), Some(owned_id)))?;
        if verified_meta.file_type().is_symlink()
            || !verified_meta.file_type().is_socket()
            || verified_meta.uid() != euid
            || verified_meta.nlink() != 1
            || (verified_meta.dev(), verified_meta.ino()) != owned_id
        {
            return Err((
                DaemonError::UnsafeSocketPath {
                    path: path.to_path_buf(),
                    reason: "bound IPC socket changed unexpectedly during hardening",
                },
                None,
            ));
        }
        let verified_mode = verified_meta.permissions().mode() & MODE_BITS_MASK;
        if !is_secure_socket_mode(verified_mode) {
            return Err((
                DaemonError::InsecurePermissions {
                    path: path.to_path_buf(),
                    mode: verified_mode,
                    expected: SOCKET_MODE_OWNER_ONLY,
                },
                Some(owned_id),
            ));
        }
        Ok(owned_id)
    }

    pub(super) fn remove_owned_socket(path: &Path, expected_dev: u64, expected_ino: u64) {
        let euid = crate::sys::effective_uid();
        if let Ok(meta) = fs::symlink_metadata(path)
            && !meta.file_type().is_symlink()
            && meta.file_type().is_socket()
            && meta.uid() == euid
            && meta.nlink() == 1
            && meta.dev() == expected_dev
            && meta.ino() == expected_ino
        {
            let _ = fs::remove_file(path);
        }
    }
}
