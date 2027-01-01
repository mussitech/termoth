//! Safe, idiomatic, memory-tracked Rust virtual terminal engine over `libghostty-vt` `1.1.0`.
//!
//! All raw C pointers and `unsafe` FFI invariants are encapsulated inside this crate:
//! - [`GhosttyPane`] implements [`VtEngine`] as a single-owner (`Send`, `!Sync`) handle with
//!   deterministic teardown ordering and atomic [`TrackedAllocator`] accounting.
//! - [`KeyEncoder`] wraps `GhosttyKeyEncoder` standalone so UI layers can encode Kitty
//!   keyboard input locally at 0-RTT from a [`KeyModeState`] snapshot.
//! - [`MouseEncoder`] wraps `GhosttyMouseEncoder` for whoever owns the [`GhosttyPane`].

mod allocator;
mod capabilities;
mod effects;
mod error;
mod find;
mod key_encoder;
mod kitty;
mod mouse_encoder;
mod pane;
mod prompt_marks;
mod types;

pub use capabilities::query_capabilities;
pub use effects::callback_panic_count;
pub use error::VtError;
pub use find::{FindLine, find_fold};
pub use key_encoder::{
    KeyAction, KeyCode, KeyEncoder, KeyEventInput, KeyMods, OptionAsAlt, kitty_key_flags,
};
pub use mouse_encoder::{MouseAction, MouseButton, MouseEncoder, MouseEvent};
pub use pane::{GhosttyPane, PaneConfig, VtEngine};
pub use types::{
    CellRun, CellStyle, ClipboardEntry, ClipboardLocation, CompressionMode, CompressionStatus,
    CursorSnapshot, CursorStyle, DirtyRow, FeedReport, FormatKind, FormatOpts, GridPos, GridSizePx,
    ImageLayer, KeyModeState, KittyDelta, KittyImageData, KittyImageFormat, KittyPlacement,
    KittyPlacementKind, MemorySnapshot, OptimizeMode, ProgramStatusKind, ProgramStatusState,
    ProgressState, PromptExitCode, RenderColors, RenderDirtyKind, RenderFrameDelta, RgbColor,
    RowRange, RunCells, ScrollPosition, SemanticEventKind, SemanticKind, SemanticPromptKind,
    SemanticZone, SnapshotRow, UnderlineStyle, VtCapabilities, VtEffect,
};
