use std::env;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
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
    Lane, MAX_FRAME_BYTES, ProtocolError, decode_payload, encode_frame,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::mpsc;

use crate::DaemonError;

/// Bounded per-connection channel capacity for control & event lanes.
pub(crate) const CONTROL_OUTBOUND_CAPACITY: usize = 64;

/// Bounded per-connection channel capacity for render delta & snapshot lanes.
pub(crate) const RENDER_OUTBOUND_CAPACITY: usize = 64;

/// Maximum time allowed for a client to finish sending a frame once its first header byte arrives.
const FRAME_BODY_READ_TIMEOUT: Duration = Duration::from_secs(15);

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
    ///   for filesystem paths or strips a leading `\\.\pipe\` prefix if already a pipe name.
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
        Ok(Self::from_path(PathBuf::from(trimmed)))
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
/// - On Windows: `\\.\pipe\termoth-<16-hex-user-hash>` derived from the current user's local
///   profile identity.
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

    #[cfg(not(unix))]
    {
        let mut hasher = Sha256::new();
        hasher.update(b"termoth-default-ipc-v1:");
        let mut any = false;
        for key in ["USERDOMAIN", "USERNAME", "LOCALAPPDATA", "USERPROFILE"] {
            if let Some(val) = env::var_os(key).filter(|v| !v.is_empty()) {
                hasher.update(key.as_bytes());
                hasher.update(b"=");
                hasher.update(val.to_string_lossy().as_bytes());
                hasher.update(b"\n");
                any = true;
            }
        }
        if !any {
            return Err(DaemonError::MissingRuntimeDir);
        }
        let digest = hex::encode(hasher.finalize());
        Ok(IpcEndpoint {
            pipe_name: format!("termoth-{}", &digest[..16]),
        })
    }
}

#[cfg(not(unix))]
fn normalize_windows_pipe_name(raw: &str) -> String {
    let stripped = raw
        .strip_prefix(r"\\.\pipe\")
        .or_else(|| raw.strip_prefix("//./pipe/"))
        .unwrap_or(raw);

    let is_plain_pipe = !stripped.is_empty()
        && stripped.len() <= 96
        && stripped
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if is_plain_pipe {
        stripped.to_owned()
    } else {
        let mut hasher = Sha256::new();
        hasher.update(b"termoth-pipe-path-v1:");
        hasher.update(raw.as_bytes());
        let digest = hex::encode(hasher.finalize());
        format!("termoth-{}", &digest[..16])
    }
}

/// Bound local IPC listener that enforces owner-only permissions and safe socket cleanup.
pub(crate) struct BoundListener {
    listener: LocalSocketListener,
    endpoint: IpcEndpoint,
    #[cfg(unix)]
    socket_identity: Option<(u64, u64)>,
}

impl fmt::Debug for BoundListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundListener")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl BoundListener {
    /// Binds a local IPC listener with owner-only filesystem security and stale-socket detection.
    pub(crate) async fn bind(endpoint: IpcEndpoint) -> Result<Self, DaemonError> {
        #[cfg(unix)]
        {
            unix_fs::prepare_socket_path(&endpoint.socket_path).await?;
            let name = endpoint.to_local_socket_name()?;
            let listener = ListenerOptions::new()
                .name(name)
                .reclaim_name(false)
                .create_tokio()?;
            let identity = match unix_fs::harden_socket_file(&endpoint.socket_path) {
                Ok(id) => id,
                Err(err) => {
                    drop(listener);
                    let _ = unix_fs::remove_unowned_socket_on_bind_error(&endpoint.socket_path);
                    return Err(err);
                }
            };
            Ok(Self {
                listener,
                endpoint,
                socket_identity: Some(identity),
            })
        }

        #[cfg(not(unix))]
        {
            let name = endpoint.to_local_socket_name()?;
            let listener = ListenerOptions::new().name(name).create_tokio()?;
            Ok(Self { listener, endpoint })
        }
    }

    pub(crate) fn endpoint(&self) -> &IpcEndpoint {
        &self.endpoint
    }

    pub(crate) async fn accept(&self) -> io::Result<LocalSocketStream> {
        self.listener.accept().await
    }

    /// Removes the Unix socket file only if it still matches the exact `(dev, ino)` bound by this
    /// listener and is not a symlink.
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

/// Connects to a live `termothd` local IPC endpoint.
pub(crate) async fn connect_stream(
    endpoint: &IpcEndpoint,
) -> Result<LocalSocketStream, DaemonError> {
    #[cfg(unix)]
    {
        unix_fs::validate_client_socket_path(&endpoint.socket_path)?;
    }
    let name = endpoint.to_local_socket_name()?;
    let stream = LocalSocketStream::connect(name).await?;
    Ok(stream)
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

/// Bounded dual-lane outbound handle for one connected client.
///
/// Uses non-blocking `try_send` so a stalled UI client can never block `termothd` or any other
/// connected client, while prioritizing control/event frames over render deltas.
#[derive(Debug, Clone)]
pub(crate) struct ClientOutbound {
    control_tx: mpsc::Sender<Vec<u8>>,
    render_tx: mpsc::Sender<Vec<u8>>,
}

pub(crate) struct ClientOutboundReceiver {
    control_rx: mpsc::Receiver<Vec<u8>>,
    render_rx: mpsc::Receiver<Vec<u8>>,
}

impl ClientOutbound {
    pub(crate) fn channel() -> (Self, ClientOutboundReceiver) {
        let (control_tx, control_rx) = mpsc::channel(CONTROL_OUTBOUND_CAPACITY);
        let (render_tx, render_rx) = mpsc::channel(RENDER_OUTBOUND_CAPACITY);
        (
            Self {
                control_tx,
                render_tx,
            },
            ClientOutboundReceiver {
                control_rx,
                render_rx,
            },
        )
    }

    pub(crate) fn try_send_message(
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
        match tx.try_send(frame) {
            Ok(()) => Ok(OutboundStatus::Sent),
            Err(mpsc::error::TrySendError::Full(_)) => Ok(OutboundStatus::Full),
            Err(mpsc::error::TrySendError::Closed(_)) => Ok(OutboundStatus::Closed),
        }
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
        match tokio::time::timeout(Duration::from_secs(5), tx.send(frame)).await {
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
                maybe_ctrl = self.control_rx.recv() => match maybe_ctrl {
                    Some(frame) => frame,
                    None => break,
                },
                maybe_render = self.render_rx.recv() => match maybe_render {
                    Some(frame) => frame,
                    None => break,
                },
            };

            if writer.write_all(&frame).await.is_err() {
                break;
            }
            if self.control_rx.is_empty()
                && self.render_rx.is_empty()
                && writer.flush().await.is_err()
            {
                break;
            }
        }
        let _ = writer.shutdown().await;
    }
}

#[cfg(unix)]
mod unix_fs {
    use std::fs::{self, DirBuilder, Metadata, Permissions};
    use std::io::ErrorKind;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
    use std::path::Path;
    use std::time::Duration;

    use tokio::net::UnixStream;

    use crate::DaemonError;

    const DIR_MODE_OWNER_ONLY: u32 = 0o700;
    const SOCKET_MODE_OWNER_ONLY: u32 = 0o600;
    const MODE_BITS_MASK: u32 = 0o7777;
    const DIR_DISALLOWED_BITS: u32 = 0o7077;
    const SOCKET_DISALLOWED_BITS: u32 = 0o7177;
    const LIVE_PROBE_TIMEOUT: Duration = Duration::from_millis(150);

    fn is_secure_dir_mode(mode: u32) -> bool {
        let masked = mode & MODE_BITS_MASK;
        (masked & DIR_DISALLOWED_BITS) == 0 && masked == DIR_MODE_OWNER_ONLY
    }

    fn is_secure_socket_mode(mode: u32) -> bool {
        let masked = mode & MODE_BITS_MASK;
        (masked & SOCKET_DISALLOWED_BITS) == 0 && masked == SOCKET_MODE_OWNER_ONLY
    }

    pub(super) fn validate_client_socket_path(path: &Path) -> Result<(), DaemonError> {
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
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "symlinks are not permitted on IPC socket path",
            });
        }
        Ok(())
    }

    pub(super) async fn prepare_socket_path(path: &Path) -> Result<(), DaemonError> {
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
        let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "socket path must have a parent directory",
            });
        };

        ensure_owner_only_dir(parent)?;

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
                        // Re-check symlink_metadata immediately before removing the stale socket.
                        match fs::symlink_metadata(path) {
                            Ok(recheck) => {
                                if recheck.file_type().is_symlink()
                                    || !recheck.file_type().is_socket()
                                {
                                    return Err(DaemonError::UnsafeSocketPath {
                                        path: path.to_path_buf(),
                                        reason: "IPC socket path changed unexpectedly before unlink",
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

        Ok(())
    }

    fn ensure_owner_only_dir(dir: &Path) -> Result<(), DaemonError> {
        match fs::symlink_metadata(dir) {
            Ok(meta) => verify_or_harden_dir(dir, &meta),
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
                verify_or_harden_dir(dir, &meta)
            }
            Err(err) => Err(DaemonError::Io(err)),
        }
    }

    fn verify_or_harden_dir(dir: &Path, meta: &Metadata) -> Result<(), DaemonError> {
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
            if recheck.file_type().is_symlink() || !recheck.file_type().is_dir() {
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

    pub(super) fn harden_socket_file(path: &Path) -> Result<(u64, u64), DaemonError> {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "bound IPC path is not a Unix domain socket",
            });
        }

        let mode = meta.permissions().mode() & MODE_BITS_MASK;
        if !is_secure_socket_mode(mode) {
            fs::set_permissions(path, Permissions::from_mode(SOCKET_MODE_OWNER_ONLY)).map_err(
                |_| DaemonError::InsecurePermissions {
                    path: path.to_path_buf(),
                    mode,
                    expected: SOCKET_MODE_OWNER_ONLY,
                },
            )?;
        }

        let verified_meta = fs::symlink_metadata(path)?;
        if verified_meta.file_type().is_symlink() || !verified_meta.file_type().is_socket() {
            return Err(DaemonError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason: "bound IPC socket changed unexpectedly during hardening",
            });
        }
        let verified_mode = verified_meta.permissions().mode() & MODE_BITS_MASK;
        if !is_secure_socket_mode(verified_mode) {
            return Err(DaemonError::InsecurePermissions {
                path: path.to_path_buf(),
                mode: verified_mode,
                expected: SOCKET_MODE_OWNER_ONLY,
            });
        }
        Ok((verified_meta.dev(), verified_meta.ino()))
    }

    pub(super) fn remove_unowned_socket_on_bind_error(path: &Path) -> std::io::Result<()> {
        if let Ok(meta) = fs::symlink_metadata(path)
            && !meta.file_type().is_symlink()
            && meta.file_type().is_socket()
        {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }

    pub(super) fn remove_owned_socket(path: &Path, expected_dev: u64, expected_ino: u64) {
        if let Ok(meta) = fs::symlink_metadata(path)
            && !meta.file_type().is_symlink()
            && meta.file_type().is_socket()
            && meta.dev() == expected_dev
            && meta.ino() == expected_ino
        {
            let _ = fs::remove_file(path);
        }
    }
}
