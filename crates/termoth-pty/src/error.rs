use std::io;

/// Errors produced by PTY configuration, spawning, I/O, resizing, and teardown.
///
/// Error messages never include environment variable values or sensitive terminal payloads.
#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    #[error("invalid PTY configuration: {0}")]
    InvalidConfig(String),

    #[error("failed to open PTY pair: {0}")]
    OpenFailed(String),

    #[error("failed to spawn child process '{program}': {reason}")]
    SpawnFailed { program: String, reason: String },

    #[error("failed to resize PTY to {cols}x{rows}: {reason}")]
    ResizeFailed {
        cols: u16,
        rows: u16,
        reason: String,
    },

    #[error("PTY I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("PTY session is closed")]
    Closed,

    #[error("failed to spawn PTY reader thread: {0}")]
    ReaderThreadSpawn(io::Error),

    #[error("child process wait failed: {0}")]
    WaitFailed(io::Error),
}
