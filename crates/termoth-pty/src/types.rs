use crate::error::PtyError;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// Default grace period before force-killing an unresponsive child during close.
pub const DEFAULT_GRACE_PERIOD_MS: u64 = 5_000;

/// Default output queue high-water mark (256 KiB) at which the reader thread pauses.
pub const DEFAULT_HIGH_WATER_BYTES: usize = 256 * 1024;

/// Default output queue low-water mark (64 KiB) at which the reader thread resumes.
pub const DEFAULT_LOW_WATER_BYTES: usize = 64 * 1024;

/// Dimensions of a PTY grid in character cells and optional pixel metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PtySize {
    pub cols: u16,
    pub rows: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

impl PtySize {
    /// Creates a new [`PtySize`] with zeroed pixel dimensions.
    #[must_use]
    pub const fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        }
    }

    /// Validates that both column and row counts are non-zero.
    pub fn validate(self) -> Result<(), PtyError> {
        if self.cols == 0 || self.rows == 0 {
            return Err(PtyError::InvalidConfig(format!(
                "PTY dimensions must be non-zero (got {}x{})",
                self.cols, self.rows
            )));
        }
        Ok(())
    }
}

impl Default for PtySize {
    fn default() -> Self {
        Self::new(80, 24)
    }
}

impl From<PtySize> for portable_pty::PtySize {
    fn from(size: PtySize) -> Self {
        Self {
            rows: size.rows,
            cols: size.cols,
            pixel_width: size.pixel_width,
            pixel_height: size.pixel_height,
        }
    }
}

impl From<portable_pty::PtySize> for PtySize {
    fn from(size: portable_pty::PtySize) -> Self {
        Self {
            cols: size.cols,
            rows: size.rows,
            pixel_width: size.pixel_width,
            pixel_height: size.pixel_height,
        }
    }
}

/// Process exit status reported by a PTY child.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExitStatus {
    pub code: Option<u32>,
    pub signal: Option<String>,
}

impl ExitStatus {
    /// Constructs a normal exit status with a numeric exit code.
    #[must_use]
    pub const fn exited(code: u32) -> Self {
        Self {
            code: Some(code),
            signal: None,
        }
    }

    /// Constructs a signal-terminated exit status.
    #[must_use]
    pub fn signaled(signal: impl Into<String>) -> Self {
        Self {
            code: None,
            signal: Some(signal.into()),
        }
    }

    /// Returns `true` if the process exited cleanly with status code `0` and no signal.
    #[must_use]
    pub const fn success(&self) -> bool {
        self.signal.is_none() && matches!(self.code, Some(0))
    }
}

impl From<portable_pty::ExitStatus> for ExitStatus {
    fn from(status: portable_pty::ExitStatus) -> Self {
        if let Some(sig) = status.signal() {
            Self {
                code: None,
                signal: Some(sig.to_owned()),
            }
        } else {
            Self {
                code: Some(status.exit_code()),
                signal: None,
            }
        }
    }
}

/// Lifecycle state machine for a [`crate::PtySession`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PtyState {
    Spawning,
    Running,
    SoftClosing,
    Draining,
    Killed,
    Exited(ExitStatus),
    Reaped,
}

impl PtyState {
    /// Returns `true` once the session has entered closing, killed, exited, or reaped state.
    #[must_use]
    pub const fn is_closing_or_closed(&self) -> bool {
        matches!(
            self,
            Self::SoftClosing | Self::Draining | Self::Killed | Self::Exited(_) | Self::Reaped
        )
    }

    /// Returns `true` once the child has exited or been fully reaped.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Exited(_) | Self::Reaped)
    }
}

/// Snapshot of bounded output queue occupancy and backpressure activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackpressureStats {
    pub buffered_bytes: usize,
    pub high_water_bytes: usize,
    pub low_water_bytes: usize,
    pub paused: bool,
    pub pause_events: u64,
    pub discarded_during_drain_bytes: u64,
}

/// Configuration for spawning a new [`crate::PtySession`].
///
/// [`fmt::Debug`] is intentionally redacted so environment variable values are never printed
/// to logs or diagnostics.
#[derive(Clone, PartialEq, Eq)]
pub struct PtyConfig {
    /// Program executable to spawn. When `None`, the default shell discovered by
    /// [`crate::discover_shells`] is used.
    pub program: Option<String>,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
    /// Optional working directory for the child process.
    pub cwd: Option<PathBuf>,
    /// Explicit environment variable overrides `(key, value)`.
    pub env: Vec<(String, String)>,
    /// When `true` (default), removes inherited nested coding-agent and launcher session
    /// variables (see [`INHERITED_AGENT_SESSION_ENV_VARS`] and `CLAUDE_CODE_*`) before applying
    /// explicit overrides from [`Self::env`].
    pub clear_inherited_claude_env: bool,
    /// Initial PTY grid size.
    pub size: PtySize,
    /// Grace period in milliseconds before escalating from soft close to force kill.
    pub grace_period_ms: u64,
    /// Upper byte watermark at which the PTY reader thread pauses.
    pub high_water_bytes: usize,
    /// Lower byte watermark at which a paused PTY reader thread resumes.
    pub low_water_bytes: usize,
}

impl Default for PtyConfig {
    fn default() -> Self {
        Self {
            program: None,
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            clear_inherited_claude_env: true,
            size: PtySize::default(),
            grace_period_ms: DEFAULT_GRACE_PERIOD_MS,
            high_water_bytes: DEFAULT_HIGH_WATER_BYTES,
            low_water_bytes: DEFAULT_LOW_WATER_BYTES,
        }
    }
}

impl PtyConfig {
    /// Validates sizes, program string, environment entries, and backpressure watermarks.
    pub fn validate(&self) -> Result<(), PtyError> {
        self.size.validate()?;
        if let Some(program) = &self.program {
            if program.trim().is_empty() {
                return Err(PtyError::InvalidConfig(
                    "program path cannot be empty or whitespace".to_owned(),
                ));
            }
            if program.contains('\0') {
                return Err(PtyError::InvalidConfig(
                    "program path cannot contain NUL bytes".to_owned(),
                ));
            }
        }
        for (key, value) in &self.env {
            if key.is_empty() {
                return Err(PtyError::InvalidConfig(
                    "environment variable key cannot be empty".to_owned(),
                ));
            }
            if key.contains('\0') || key.contains('=') {
                return Err(PtyError::InvalidConfig(
                    "environment variable key cannot contain NUL or '='".to_owned(),
                ));
            }
            if value.contains('\0') {
                return Err(PtyError::InvalidConfig(format!(
                    "environment variable '{key}' value cannot contain NUL"
                )));
            }
        }
        if self.high_water_bytes == 0 {
            return Err(PtyError::InvalidConfig(
                "high_water_bytes must be greater than zero".to_owned(),
            ));
        }
        if self.low_water_bytes > self.high_water_bytes {
            return Err(PtyError::InvalidConfig(format!(
                "low_water_bytes ({}) cannot exceed high_water_bytes ({})",
                self.low_water_bytes, self.high_water_bytes
            )));
        }
        Ok(())
    }
}

impl fmt::Debug for PtyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct RedactedEnv<'a>(&'a [(String, String)]);

        impl fmt::Debug for RedactedEnv<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                let mut list = f.debug_list();
                for (key, _) in self.0 {
                    list.entry(&(key.as_str(), "[REDACTED]"));
                }
                list.finish()
            }
        }

        f.debug_struct("PtyConfig")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("env", &RedactedEnv(&self.env))
            .field(
                "clear_inherited_claude_env",
                &self.clear_inherited_claude_env,
            )
            .field("size", &self.size)
            .field("grace_period_ms", &self.grace_period_ms)
            .field("high_water_bytes", &self.high_water_bytes)
            .field("low_water_bytes", &self.low_water_bytes)
            .finish()
    }
}

/// Names the Termoth pane a process runs in; an agent hook reads it to say which pane asks.
pub const PANE_ID_ENV: &str = "TERMOTH_PANE_ID";

/// Names the daemon that pane is of, as pane ids start over with each one.
pub const PANE_INSTANCE_ENV: &str = "TERMOTH_PANE_INSTANCE";

/// Inherited nested coding-agent, launcher and pane environment variables stripped by default
/// when spawning a fresh PTY shell (before explicit [`PtyConfig::env`] overrides are applied).
pub const INHERITED_AGENT_SESSION_ENV_VARS: &[&str] = &[
    PANE_ID_ENV,
    PANE_INSTANCE_ENV,
    "MTHOP_SESSION",
    "MTHOP_LAUNCHER",
    "ANTIGRAVITY_CONVERSATION_ID",
    "ANTIGRAVITY_AGENT",
    "ANTIGRAVITY_SESSION_ID",
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SSE_PORT",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_THREAD_ID",
    "CODEX_SANDBOX",
    "CODEX_CI",
];

pub(crate) fn is_scrubbed_nested_agent_env_key_bytes(key: &[u8]) -> bool {
    INHERITED_AGENT_SESSION_ENV_VARS
        .iter()
        .any(|known| key.eq_ignore_ascii_case(known.as_bytes()))
        || key
            .get(..12)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"CLAUDE_CODE_"))
}

/// Returns `true` if `key` is an inherited nested agent session variable that should be
/// scrubbed when [`PtyConfig::clear_inherited_claude_env`] is enabled.
#[must_use]
pub fn is_scrubbed_nested_agent_env_key(key: &str) -> bool {
    is_scrubbed_nested_agent_env_key_bytes(key.as_bytes())
}
