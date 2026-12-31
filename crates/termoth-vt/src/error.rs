use termoth_vt_sys::{
    GHOSTTY_INVALID_VALUE, GHOSTTY_IO_ERROR, GHOSTTY_LIMIT_EXCEEDED, GHOSTTY_NO_VALUE,
    GHOSTTY_OUT_OF_MEMORY, GHOSTTY_OUT_OF_SPACE, GHOSTTY_REJECTED, GHOSTTY_SUCCESS,
    GHOSTTY_UNSUPPORTED, GhosttyResult,
};
use thiserror::Error;

/// Error type returned by [`crate::VtEngine`] and [`crate::KeyEncoder`] operations.
#[derive(Debug, Error)]
pub enum VtError {
    /// Memory allocation failed inside `libghostty-vt`.
    #[error("libghostty-vt out of memory during {context}")]
    OutOfMemory { context: &'static str },

    /// An invalid argument or out-of-range value was rejected by `libghostty-vt`.
    #[error("libghostty-vt invalid value during {context}")]
    InvalidValue { context: &'static str },

    /// A caller buffer was too small for the requested output.
    #[error("libghostty-vt output buffer too small during {context}")]
    OutOfSpace { context: &'static str },

    /// The queried property currently has no value.
    #[error("libghostty-vt returned no value during {context}")]
    NoValue { context: &'static str },

    /// An underlying I/O callback rejected a read or write.
    #[error("libghostty-vt I/O error during {context}")]
    IoError { context: &'static str },

    /// A configured protocol or byte limit was exceeded.
    #[error("libghostty-vt limit exceeded during {context}")]
    LimitExceeded { context: &'static str },

    /// An operation was rejected by a safety check.
    #[error("libghostty-vt rejected operation during {context}")]
    Rejected { context: &'static str },

    /// The linked `libghostty-vt` build does not support this feature or key.
    #[error("libghostty-vt feature or key unsupported during {context}")]
    Unsupported { context: &'static str },

    /// The linked `libghostty-vt` binary returned an unrecognized status code.
    #[error("libghostty-vt returned unknown result code {code} during {context}")]
    UnknownCode { context: &'static str, code: i32 },

    /// The linked `libghostty-vt` library does not satisfy Termoth's required ABI/feature floor.
    #[error("libghostty-vt capability assertion failed: {reason}")]
    CapabilityMissing { reason: String },

    /// Grid dimensions must be non-zero.
    #[error("grid dimensions must be non-zero (got {cols}x{rows})")]
    ZeroDimension { cols: u16, rows: u16 },

    /// UTF-8 decoding failed on terminal text output.
    #[error("invalid UTF-8 returned by libghostty-vt during {context}: {source}")]
    Utf8 {
        context: &'static str,
        #[source]
        source: std::string::FromUtf8Error,
    },
}

pub(crate) fn check_result(result: GhosttyResult, context: &'static str) -> Result<(), VtError> {
    match result {
        GHOSTTY_SUCCESS => Ok(()),
        GHOSTTY_OUT_OF_MEMORY => Err(VtError::OutOfMemory { context }),
        GHOSTTY_INVALID_VALUE => Err(VtError::InvalidValue { context }),
        GHOSTTY_OUT_OF_SPACE => Err(VtError::OutOfSpace { context }),
        GHOSTTY_NO_VALUE => Err(VtError::NoValue { context }),
        GHOSTTY_IO_ERROR => Err(VtError::IoError { context }),
        GHOSTTY_LIMIT_EXCEEDED => Err(VtError::LimitExceeded { context }),
        GHOSTTY_REJECTED => Err(VtError::Rejected { context }),
        GHOSTTY_UNSUPPORTED => Err(VtError::Unsupported { context }),
        other => Err(VtError::UnknownCode {
            context,
            code: other,
        }),
    }
}
