#![forbid(unsafe_code)]

//! Cross-platform native GPUI desktop terminal shell for Termoth.
//!
//! Combines:
//! - [`runtime`]: dedicated Tokio runtime global (`TokioRuntimeGlobal`) and non-blocking
//!   `termoth-daemon` bridge with sibling `termothd` auto-start and embedded server fallback.
//! - [`git_bridge`]: background `termoth-git` watcher/inspector bridge pumping live
//!   [`termoth_git::RepoSnapshot`] updates over a bounded `async_channel`.
//! - [`chrome`]: canonical Termoth desktop chrome (`42px` integrated titlebar + tab strip +
//!   `32px` pill dock, `244px` collapsible Projects & Workspaces sidebar, `26px` status footer,
//!   interactive `1px`/`8px` split-tree dividers, 100% opaque `Cmd/Ctrl+K` command palette, and
//!   100% opaque `Cmd/Ctrl+F` terminal find bar).
//! - [`workspace_view`]: root GPUI [`WorkspaceView`] entity orchestrating workspace state,
//!   keyboard shortcuts, 0-RTT local VT key encoding, and live viewport rendering.

pub mod chrome;
pub mod git_bridge;
pub mod runtime;
pub mod workspace_view;
