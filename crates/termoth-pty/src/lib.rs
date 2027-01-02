//! Cross-platform pseudoterminal (PTY) session management for Termoth.
//!
//! Provides:
//! - [`PtySession`] and decoupled [`PtyWriter`] handles with bounded byte-budget backpressure
//!   ([`BoundedOutputQueue`]) so input writes (`Ctrl+C`, resize) never block when output is paused.
//! - A single-close Drain-on-Close lifecycle state machine ([`PtyState`]) preventing double-close
//!   corruption and ConPTY `ClosePseudoConsole` deadlocks across macOS, Linux, and Windows.
//! - Non-blocking cross-platform shell discovery ([`discover_shells`], [`default_shell`]).
//! - A [`process_exists`] check by id that reads nothing else about the process, and
//!   [`process_lineage_reader`] for one process's parent and start time, and [`process_cwd`] for
//!   the folder it is in.
//! - [`shell_jobs`]: the programs a person started in each terminal, on macOS and Linux.
//! - On macOS and Linux, [`process_groups`] and [`process_name`], and the process readers of
//!   the resource monitor. Nothing here reads a
//!   process's arguments or environment.
//! - Redacted [`PtyConfig`] debug formatting and nested agent environment scrubbing.

#![deny(unsafe_code)]

mod error;
mod jobs;
mod queue;
mod session;
mod shell;
mod shell_integration;
// Minimal OS process-control and interruptible PTY reader `unsafe` is strictly confined to `sys.rs`.
#[allow(unsafe_code)]
mod sys;
mod types;

pub use error::PtyError;
pub use jobs::{Job, ShellJobs, shell_jobs};
pub use queue::{BoundedOutputQueue, PtyRead};
pub use session::{PtySession, PtyWriter, default_working_dir};
pub use shell::{
    ListedShell, ShellInfo, ShellKind, default_shell, discover_shells, is_executable_file,
    listed_shells,
};
pub use shell_integration::{
    SHELL_INTEGRATION_ENV_KEY, StagedShellIntegration, is_shell_integration_disabled_value,
    stage_shell_integration_in,
};
#[cfg(target_os = "linux")]
pub use sys::process_start_ticks;
pub use sys::{ProcessLineage, process_cwd, process_exists, process_lineage_reader};
#[cfg(target_os = "macos")]
pub use sys::{ProcessUsage, process_ids, process_path, process_usage};
#[cfg(target_os = "macos")]
pub use sys::{executable_name, name_of_executable};
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use sys::{may_read_terminal, process_groups, process_name};
#[cfg(target_os = "linux")]
pub use sys::{process_label, process_label_for};
pub use types::{
    BackpressureStats, DEFAULT_GRACE_PERIOD_MS, DEFAULT_HIGH_WATER_BYTES, DEFAULT_LOW_WATER_BYTES,
    ExitStatus, INHERITED_AGENT_SESSION_ENV_VARS, PANE_ID_ENV, PANE_INSTANCE_ENV, PtyConfig,
    PtySize, PtyState, is_scrubbed_nested_agent_env_key,
};
