#![forbid(unsafe_code)]

//! Permanent GPUI UI core foundation for Termoth.
//!
//! Provides:
//! - [`TermothTheme`]: complete GPUI theme conversion over all 12 official dark
//!   palette tokens, 4 cursor attention states, tonal elevation top-rim speculars,
//!   opaque overlay shadow stacks, chrome geometry, and reduced-motion timings.
//! - [`fonts`]: 8 embedded static TTF faces (`Figtree` v2.0.3 + `JetBrains Mono`
//!   v2.304, SIL OFL 1.1) with [`load_bundled_fonts`].
//! - [`layout`]: pure-Rust binary split tree and workspace/project/tab state
//!   machine with geometric pane layout and directional focus navigation.
//! - [`viewport`]: thin [`TerminalViewport`] mirror over `termoth-vt` deltas with
//!   bounded LRU Kitty RGBA caching, zero-GPU hidden-pane eviction, OSC 133 command
//!   block markers, and 0-RTT local [`termoth_vt::KeyEncoder`] input encoding.

pub mod fonts;
pub mod layout;
pub mod theme;
pub mod viewport;

pub use fonts::{
    BUNDLED_FONT_FACES, FontLoadError, MAX_SHAPED_RUN_BYTES, MONO_FONT_FAMILY, ShapedGlyph,
    ShapedRun, UI_FONT_FAMILY, bundled_font_blobs, load_bundled_fonts, mono_font, shape_mono_run,
    tabular_nums_features, ui_font,
};
pub use layout::{
    ClosePaneOutcome, DEFAULT_SPLIT_RATIO, LayoutError, LayoutRect, MAX_SPLIT_DEPTH,
    MAX_SPLIT_RATIO, MIN_SPLIT_RATIO, PaneRect, ProjectId, ProjectState, SplitAxis, SplitBranch,
    SplitDirection, SplitNode, TabId, TabState, WorkspaceTree,
};
pub use theme::{
    TOP_RIM_CHROME_ALPHA, TOP_RIM_OVERLAY_ALPHA, TermothTheme, ThemeCursorPresentation,
    ThemeGeometry, ThemeMotion, ThemePalette, color_to_hsla, rgb_to_hsla,
};
pub use viewport::{
    CachedKittyImage, CommandBlockMarker, MAX_UI_KITTY_DIM, MAX_UI_KITTY_IMAGES,
    MAX_UI_KITTY_PLACEMENTS, MAX_UI_KITTY_VRAM_BYTES, MAX_VIEWPORT_COLS, MAX_VIEWPORT_ROWS,
    MAX_VIEWPORT_TEXT_BYTES, TerminalViewport, ViewportCursor, ViewportError, ViewportRow,
};

/// Creates a desktop GPUI [`gpui::Application`] wired to the active OS platform backend.
#[must_use]
pub fn create_application() -> gpui::Application {
    gpui_platform::application()
}

/// Creates a headless GPUI [`gpui::Application`] backed by the active OS platform.
#[must_use]
pub fn create_headless_application() -> gpui::Application {
    gpui_platform::headless()
}
