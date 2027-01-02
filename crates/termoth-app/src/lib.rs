#![forbid(unsafe_code)]

//! Cross-platform native GPUI desktop terminal shell for Termoth.
//!
//! Combines:
//! - [`control_plane_state`]: pure-Rust, UI-agnostic mirror of the `termoth-daemon` control plane
//!   (P0..P3 pending asks, `mthop` peers, redacted timeline, hook events, CAS resolution guards).
//! - [`runtime`]: dedicated Tokio runtime global (`TokioRuntimeGlobal`) and non-blocking
//!   `termoth-daemon` bridge with sibling `termothd` auto-start and embedded server fallback.
//! - [`git_bridge`]: background `termoth-git` watcher/inspector bridge pumping live
//!   [`termoth_git::RepoSnapshot`] updates over a bounded `async_channel`.
//! - [`monitor_bridge`]: background `termoth-monitor` CPU/RAM/process-tree telemetry bridge.
//! - [`state_persist`]: owner-only (`0600` in `0700` state dir) atomic JSON persistence for
//!   workspace customization, tab ordering, pinning, and custom names.
//! - [`chrome`]: canonical Termoth desktop chrome (`40px` Window Command Header with sidebar
//!   toggle, hidden-sidebar breadcrumb, centered Command/Search pill, minimalist right tool dock,
//!   and macOS fullscreen gutter collapse; collapsible, resizable Projects & Workspaces sidebar
//!   hosting all session tabs inside borderless workspace accordion sections with direct `+` terminal buttons and
//!   circular tool/agent badges; `26px` split pane usability bars; `26px` status footer with
//!   real-time telemetry pill; 100% opaque Monitor Modal, Context Menus, Command Palette, and
//!   terminal find bar).
//! - [`workspace_view`]: root GPUI [`WorkspaceView`] entity orchestrating workspace state,
//!   keyboard shortcuts, drag-and-drop, and live 120Hz `termoth_ui::TerminalCanvas` panes.

pub mod agent_panes;
pub mod app_model;
pub mod ask_before_closing;
pub mod attention;
pub mod before_save;
pub mod chrome;
pub mod control_plane_state;
pub mod daemon_settings;
pub mod exact_view;
pub mod git_bridge;
pub mod monitor_bridge;
pub mod mthop_notice;
pub mod new_terminals;
pub mod notify;
pub mod notify_windows;
pub mod quote_paths;
pub mod reduced_motion;
pub mod runtime;
pub mod session_memory;
mod settings_link;
pub mod single_instance;
pub mod state_persist;
pub mod system;
pub mod tab_recall;
pub mod terminal_font;
pub mod updates;
pub mod window_frame;
pub mod workspace_view;
