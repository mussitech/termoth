use crate::allocator::TrackedAllocator;
use crate::capabilities::assert_required_capabilities;
use crate::effects::{OwnedEffectSink, install_callbacks};
use crate::error::{VtError, check_result};
use crate::kitty::KittyGraphicsBridge;
use crate::types::{
    CellRun, CellStyle, CompressionMode, CompressionStatus, CursorSnapshot, CursorStyle, DirtyRow,
    FeedReport, FormatKind, FormatOpts, GridPos, GridSizePx, KeyModeState, KittyImageData,
    MemorySnapshot, RenderColors, RenderDirtyKind, RenderFrameDelta, RgbColor, RowRange, RunCells,
    ScrollPosition, SemanticKind, SemanticPromptKind, SemanticZone, SnapshotRow, UnderlineStyle,
    VtCapabilities, VtEffect,
};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::fmt;
use core::marker::PhantomData;
use core::ptr;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use termoth_vt_sys::{
    GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE, GHOSTTY_CELL_CONTENT_BG_COLOR_RGB,
    GHOSTTY_CELL_DATA_CODEPOINT, GHOSTTY_CELL_DATA_COLOR_PALETTE, GHOSTTY_CELL_DATA_COLOR_RGB,
    GHOSTTY_CELL_DATA_CONTENT_TAG, GHOSTTY_CELL_DATA_HAS_HYPERLINK, GHOSTTY_CELL_DATA_HAS_STYLING,
    GHOSTTY_CELL_DATA_SEMANTIC_CONTENT, GHOSTTY_CELL_DATA_WIDE, GHOSTTY_CELL_SEMANTIC_INPUT,
    GHOSTTY_CELL_SEMANTIC_OUTPUT, GHOSTTY_CELL_SEMANTIC_PROMPT, GHOSTTY_CELL_WIDE_SPACER_HEAD,
    GHOSTTY_CELL_WIDE_SPACER_TAIL, GHOSTTY_CELL_WIDE_WIDE, GHOSTTY_CURSOR_STYLE_BAR,
    GHOSTTY_CURSOR_STYLE_BLOCK, GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW, GHOSTTY_CURSOR_STYLE_UNDERLINE,
    GHOSTTY_FORMATTER_FORMAT_HTML, GHOSTTY_FORMATTER_FORMAT_PLAIN, GHOSTTY_FORMATTER_FORMAT_VT,
    GHOSTTY_FORMATTER_OPT_EMIT, GHOSTTY_FORMATTER_OPT_EXTRAS, GHOSTTY_FORMATTER_OPT_SELECTION,
    GHOSTTY_FORMATTER_OPT_TRIM, GHOSTTY_FORMATTER_OPT_UNWRAP, GHOSTTY_MODE_ALT_ESC_PREFIX,
    GHOSTTY_MODE_BACKARROW_KEY_MODE, GHOSTTY_MODE_BRACKETED_PASTE, GHOSTTY_MODE_CURSOR_KEYS,
    GHOSTTY_MODE_FOCUS_EVENT, GHOSTTY_MODE_GRAPHEME_CLUSTER,
    GHOSTTY_MODE_IGNORE_KEYPAD_WITH_NUMLOCK, GHOSTTY_MODE_KEYPAD_KEYS,
    GHOSTTY_MODE_MOUSE_ALTERNATE_SCROLL, GHOSTTY_MODE_ORIGIN, GHOSTTY_MODE_SYNCHRONIZED_OUTPUT,
    GHOSTTY_NO_VALUE, GHOSTTY_OUT_OF_SPACE, GHOSTTY_POINT_TAG_SCREEN, GHOSTTY_POINT_TAG_VIEWPORT,
    GHOSTTY_RENDER_STATE_DATA_COLORS, GHOSTTY_RENDER_STATE_DATA_COLS,
    GHOSTTY_RENDER_STATE_DATA_CURSOR, GHOSTTY_RENDER_STATE_DATA_DIRTY,
    GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, GHOSTTY_RENDER_STATE_DATA_ROWS,
    GHOSTTY_RENDER_STATE_DIRTY_FALSE, GHOSTTY_RENDER_STATE_DIRTY_FULL,
    GHOSTTY_RENDER_STATE_DIRTY_PARTIAL, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR,
    GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR,
    GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
    GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_HAS_STYLING, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW,
    GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_SELECTED, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
    GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, GHOSTTY_RENDER_STATE_ROW_DATA_ID,
    GHOSTTY_RENDER_STATE_ROW_DATA_RAW, GHOSTTY_RENDER_STATE_ROW_DATA_VIEWPORT_Y,
    GHOSTTY_ROW_DATA_SEMANTIC_PROMPT, GHOSTTY_ROW_DATA_WRAP, GHOSTTY_ROW_DATA_WRAP_CONTINUATION,
    GHOSTTY_ROW_SEMANTIC_NONE, GHOSTTY_ROW_SEMANTIC_PROMPT,
    GHOSTTY_ROW_SEMANTIC_PROMPT_CONTINUATION, GHOSTTY_SGR_UNDERLINE_CURLY,
    GHOSTTY_SGR_UNDERLINE_DASHED, GHOSTTY_SGR_UNDERLINE_DOTTED, GHOSTTY_SGR_UNDERLINE_DOUBLE,
    GHOSTTY_SGR_UNDERLINE_NONE, GHOSTTY_SGR_UNDERLINE_SINGLE, GHOSTTY_STYLE_COLOR_NONE,
    GHOSTTY_STYLE_COLOR_PALETTE, GHOSTTY_STYLE_COLOR_RGB, GHOSTTY_STYLE_FLAG_BLINK,
    GHOSTTY_STYLE_FLAG_BOLD, GHOSTTY_STYLE_FLAG_FAINT, GHOSTTY_STYLE_FLAG_INVERSE,
    GHOSTTY_STYLE_FLAG_INVISIBLE, GHOSTTY_STYLE_FLAG_ITALIC, GHOSTTY_STYLE_FLAG_OVERLINE,
    GHOSTTY_STYLE_FLAG_STRIKETHROUGH, GHOSTTY_SUCCESS, GHOSTTY_TERMINAL_BOUNDARY_GROUND,
    GHOSTTY_TERMINAL_BOUNDARY_OSC_END, GHOSTTY_TERMINAL_COMPRESSION_MODE_FULL,
    GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL, GHOSTTY_TERMINAL_COMPRESSION_RESULT_COMPLETE,
    GHOSTTY_TERMINAL_COMPRESSION_RESULT_PENDING, GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED,
    GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, GHOSTTY_TERMINAL_DATA_COLOR_PALETTE,
    GHOSTTY_TERMINAL_DATA_COLS, GHOSTTY_TERMINAL_DATA_CURSOR_X, GHOSTTY_TERMINAL_DATA_CURSOR_Y,
    GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS, GHOSTTY_TERMINAL_DATA_MEMORY_USAGE,
    GHOSTTY_TERMINAL_DATA_MODE, GHOSTTY_TERMINAL_DATA_MODIFY_OTHER_KEYS_STATE_2,
    GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING, GHOSTTY_TERMINAL_DATA_ROWS,
    GHOSTTY_TERMINAL_DATA_SCROLLBAR, GHOSTTY_TERMINAL_DATA_TOTAL_ROWS,
    GHOSTTY_TERMINAL_DATA_VT_GROUND, GHOSTTY_TERMINAL_DATA_VT_PROCESSING_ERROR,
    GHOSTTY_TERMINAL_OPT_APC_MAX_BYTES, GHOSTTY_TERMINAL_OPT_APC_MAX_BYTES_KITTY,
    GHOSTTY_TERMINAL_OPT_CLIPBOARD_READ, GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE_MAX_BYTES,
    GHOSTTY_TERMINAL_OPT_CONTINUATION_MAX_BYTES, GHOSTTY_TERMINAL_OPT_GLYPH_PROTOCOL,
    GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_FILE,
    GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_SHARED_MEM,
    GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_TEMP_FILE,
    GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT, GHOSTTY_TERMINAL_OPT_MODE_DEFAULT,
    GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, GHOSTTY_TERMINAL_OPT_TITLE_REPORT,
    GHOSTTY_TERMINAL_OPT_UNKNOWN_MAX_BYTES, GHOSTTY_TERMINAL_OPT_XT_CHECKSUM_REPORT,
    GHOSTTY_TERMINAL_SCREEN_ALTERNATE, GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM,
    GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA, GHOSTTY_TERMINAL_SCROLL_VIEWPORT_ROW,
    GHOSTTY_TERMINAL_SCROLL_VIEWPORT_TOP, GhosttyBuffer, GhosttyCell, GhosttyCellContentTag,
    GhosttyCellSemanticContent, GhosttyCellWide, GhosttyColorPaletteIndex, GhosttyColorRgb,
    GhosttyCursorStyle, GhosttyFormatter, GhosttyFormatterExtras, GhosttyFormatterFormat,
    GhosttyGridRef, GhosttyKittyKeyFlags, GhosttyMode, GhosttyPoint, GhosttyPointCoordinate,
    GhosttyPointValue, GhosttyRenderState, GhosttyRenderStateColors, GhosttyRenderStateCursor,
    GhosttyRenderStateDirty, GhosttyRenderStateImageIterator, GhosttyRenderStateRowCells,
    GhosttyRenderStateRowId, GhosttyRenderStateRowIterator, GhosttyRow, GhosttyRowSemanticPrompt,
    GhosttySelection, GhosttySizedStruct, GhosttyStyle, GhosttyStyleColor, GhosttyTerminal,
    GhosttyTerminalCompressionMode, GhosttyTerminalCompressionResult, GhosttyTerminalMemoryUsage,
    GhosttyTerminalModeConfig, GhosttyTerminalScreen, GhosttyTerminalScrollViewport,
    GhosttyTerminalScrollViewportValue, GhosttyTerminalScrollbar, GhosttyTerminalWriteStop,
    ghostty_cell_get, ghostty_formatter_format_buf, ghostty_formatter_free, ghostty_formatter_set,
    ghostty_formatter_terminal_new, ghostty_grid_ref_cell, ghostty_grid_ref_graphemes,
    ghostty_grid_ref_hyperlink_uri, ghostty_grid_ref_row, ghostty_grid_ref_style,
    ghostty_render_state_begin_update, ghostty_render_state_clean, ghostty_render_state_end_update,
    ghostty_render_state_free, ghostty_render_state_get, ghostty_render_state_image_iterator_free,
    ghostty_render_state_image_iterator_new, ghostty_render_state_new,
    ghostty_render_state_row_cells_free, ghostty_render_state_row_cells_get,
    ghostty_render_state_row_cells_new, ghostty_render_state_row_cells_next,
    ghostty_render_state_row_get, ghostty_render_state_row_iterator_free,
    ghostty_render_state_row_iterator_new, ghostty_render_state_row_iterator_next,
    ghostty_render_state_row_iterator_next_dirty, ghostty_row_get, ghostty_style_underline,
    ghostty_terminal_compress, ghostty_terminal_free, ghostty_terminal_get,
    ghostty_terminal_grid_ref, ghostty_terminal_new, ghostty_terminal_reset,
    ghostty_terminal_resize, ghostty_terminal_scroll_viewport, ghostty_terminal_set,
    ghostty_terminal_vt_write, ghostty_terminal_vt_write_until,
};

/// Every way to ask for the mouse (X10, normal, button and any-event tracking).
const MOUSE_TRACKING_OFF: &[u8] = b"\x1b[?9;1000;1002;1003l";
const MAX_CELL_UTF8_BYTES: usize = 4096;
const MAX_CELL_GRAPHEME_CODEPOINTS: usize = 1024;
const MAX_HYPERLINK_URI_BYTES: usize = 16 * 1024;
/// What the rows of one frame may weigh once encoded: the 16 MiB IPC frame limit less 32 KiB for
/// what is around them. Images are no part of it: the daemon gives them what the rows leave. Each
/// row gets an equal share, so rows coalesced from several frames
/// still add up to less. The largest screen (1024x512, one run of one 4-byte character per cell,
/// every colour set) takes 16,726,016 bytes of it.
const FRAME_ROWS_BYTES: usize = 16 * 1024 * 1024 - 32 * 1024;
/// What combining marks and link addresses may add to one frame, within `FRAME_ROWS_BYTES`, so
/// that images keep room beside them. A row of a tall screen may still use enough of its share for
/// one address of the longest kind.
const FRAME_EXTRA_BYTES: usize = 2 * 1024 * 1024;
/// Upper bounds of the encoded size of a run without its text and link, and of what a run of one
/// cluster or wide character adds after the frame.
const RUN_WIRE_BYTES: usize = 30;
const MARK_WIRE_BYTES: usize = 6;
const SCRATCH_SHRINK_THRESHOLD: usize = 1024;
const SCRATCH_BASE_CAPACITY: usize = 256;
const CP_SCRATCH_SHRINK_THRESHOLD: usize = 256;
const CP_SCRATCH_BASE_CAPACITY: usize = 32;

/// Fail-closed security and memory-budget configuration for [`GhosttyPane`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneConfig {
    /// Maximum total bytes retained in Kitty graphics storage (default: 16 MiB).
    pub kitty_image_storage_limit: u64,
    /// Allow Kitty graphics `t=f` file medium reads from host filesystem (default: `false`).
    pub kitty_image_medium_file: bool,
    /// Allow Kitty graphics `t=s` shared memory medium (default: `false`).
    pub kitty_image_medium_shared_mem: bool,
    /// Maximum buffered bytes for generic APC sequences (default: 256 KiB).
    pub apc_max_bytes: usize,
    /// Maximum buffered bytes for Kitty graphics APC payloads (default: 16 MiB).
    pub apc_max_bytes_kitty: usize,
    /// Maximum scrollback allocation in bytes (default: 32 MiB).
    pub scrollback_max_bytes: usize,
    /// Maximum decoded bytes per Kitty clipboard (OSC 5522) write transaction (default: 1 MiB).
    pub clipboard_write_max_bytes: usize,
    /// Maximum retained VT parser continuation bytes (default: 0 = disabled).
    pub continuation_max_bytes: usize,
    /// Maximum retained bytes for unknown OSC/APC sequences (default: 0 = disabled).
    pub unknown_max_bytes: usize,
    /// Maximum output bytes returned by [`VtEngine::format`] (default: 16 MiB).
    pub format_max_bytes: usize,
}

impl Default for PaneConfig {
    fn default() -> Self {
        Self {
            kitty_image_storage_limit: 16 * 1024 * 1024,
            kitty_image_medium_file: false,
            kitty_image_medium_shared_mem: false,
            apc_max_bytes: 256 * 1024,
            apc_max_bytes_kitty: 16 * 1024 * 1024,
            scrollback_max_bytes: 32 * 1024 * 1024,
            clipboard_write_max_bytes: 1024 * 1024,
            continuation_max_bytes: 0,
            unknown_max_bytes: 0,
            format_max_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Safe, engine-agnostic virtual terminal interface implemented by [`GhosttyPane`].
pub trait VtEngine {
    /// Returns the runtime capabilities verified on initialization.
    fn capabilities(&self) -> &VtCapabilities;

    /// Returns the current grid and pixel cell geometry.
    fn grid_size(&self) -> GridSizePx;

    /// Feeds raw PTY output bytes into the VT parser and drains all resulting side effects.
    fn feed(&mut self, bytes: &[u8]) -> Result<FeedReport, VtError>;

    /// Resizes the terminal grid and cell pixel geometry, draining any immediate side effects
    /// (such as Mode 2048 in-band size reports or DEC 2026 render-hold releases).
    fn resize(&mut self, size: GridSizePx) -> Result<Vec<VtEffect>, VtError>;

    /// Performs a full terminal reset (RIS).
    fn reset(&mut self) -> Result<(), VtError>;

    /// Scrolls the viewport by a signed row delta (negative = up into scrollback).
    ///
    /// A scrolled viewport stays on its rows while output arrives. If the history limit discards
    /// them it moves to the oldest retained row. Reaching the bottom follows the output again.
    /// The alternate screen has no history, so scrolling it does nothing.
    fn scroll_viewport(&mut self, delta: i32) -> Result<(), VtError>;

    /// Scrolls the viewport to the top of scrollback history.
    fn scroll_to_top(&mut self) -> Result<(), VtError>;

    /// Scrolls the viewport to the bottom (live active area).
    fn scroll_to_bottom(&mut self) -> Result<(), VtError>;

    /// Scrolls so the first visible row is `row`, counted from the oldest retained row.
    fn scroll_to_row(&mut self, row: u32) -> Result<(), VtError>;

    /// Where the viewport sits in the history.
    fn scroll_position(&self) -> Result<ScrollPosition, VtError>;

    /// Whether the alternate screen, which has no history, is the active one.
    fn alt_screen_active(&self) -> Result<bool, VtError>;

    /// Synchronizes the render state via two-phase update, extracts dirty rows and Kitty graphics
    /// deltas, and explicitly marks the render state clean.
    fn render_delta(&mut self) -> Result<RenderFrameDelta, VtError>;

    /// Captures an owned read-only snapshot of screen rows in `range`.
    fn snapshot_rows(&self, range: RowRange) -> Result<Vec<SnapshotRow>, VtError>;

    /// Formats the active screen according to `opts` (plain text, VT sequences, or HTML).
    fn format(&mut self, opts: &FormatOpts) -> Result<String, VtError>;

    /// Returns OSC 133 semantic zones recorded for this pane.
    fn semantic_zones(&self) -> &[SemanticZone];

    /// Queries current keyboard and input modes for local 0-RTT [`crate::KeyEncoder`] syncing.
    fn key_mode_state(&self) -> Result<KeyModeState, VtError>;

    /// Advances playing Kitty graphics animations and returns the next frame timestamp (ms).
    fn tick_kitty_animations(&mut self, now_ms: u64) -> Result<Option<u64>, VtError>;

    /// Compresses eligible scrollback pages using `ghostty_terminal_compress()`.
    fn compress(&mut self, mode: CompressionMode) -> Result<CompressionStatus, VtError>;

    /// Returns live tracked allocator bytes and `GhosttyTerminalMemoryUsage` telemetry.
    fn memory_snapshot(&self) -> Result<MemorySnapshot, VtError>;
}

/* ---- Private RAII wrappers enforcing deterministic drop ordering ---- */

struct OwnedTerminal(GhosttyTerminal);
impl Drop for OwnedTerminal {
    fn drop(&mut self) {
        // SAFETY: Exclusively owned handle freed prior to `effect_sink` and `allocator`.
        unsafe { ghostty_terminal_free(self.0) };
    }
}

struct OwnedFormatter(GhosttyFormatter);
impl Drop for OwnedFormatter {
    fn drop(&mut self) {
        // SAFETY: Freed prior to `terminal` and `allocator`.
        unsafe { ghostty_formatter_free(self.0) };
    }
}

struct OwnedRenderState(GhosttyRenderState);
impl Drop for OwnedRenderState {
    fn drop(&mut self) {
        // SAFETY: Freed prior to `allocator`.
        unsafe { ghostty_render_state_free(self.0) };
    }
}

struct OwnedRowIter(GhosttyRenderStateRowIterator);
impl Drop for OwnedRowIter {
    fn drop(&mut self) {
        // SAFETY: Freed prior to `render_state` and `allocator`.
        unsafe { ghostty_render_state_row_iterator_free(self.0) };
    }
}

struct OwnedRowCells(GhosttyRenderStateRowCells);
impl Drop for OwnedRowCells {
    fn drop(&mut self) {
        // SAFETY: Freed prior to `render_state` and `allocator`.
        unsafe { ghostty_render_state_row_cells_free(self.0) };
    }
}

struct OwnedImageIter(GhosttyRenderStateImageIterator);
impl Drop for OwnedImageIter {
    fn drop(&mut self) {
        // SAFETY: Freed prior to `render_state` and `allocator`.
        unsafe { ghostty_render_state_image_iterator_free(self.0) };
    }
}

/// Single-owner (`Send`, `!Sync`) virtual terminal pane backed by `libghostty-vt` `1.1.0`.
///
/// Field declaration order guarantees strict teardown safety:
/// `row_cells` -> `row_iter` -> `image_iter` -> `render_state` -> `formatter` ->
/// `terminal` -> `effect_sink` -> `allocator`.
pub struct GhosttyPane {
    /// Before the terminal and the allocator: it holds a tracked reference.
    pub(crate) search: Option<crate::find::Search>,
    /// Changes whenever the rows are laid out again.
    pub(crate) layout: u64,
    row_cells: OwnedRowCells,
    row_iter: OwnedRowIter,
    image_iter: OwnedImageIter,
    render_state: OwnedRenderState,
    formatter: OwnedFormatter,
    terminal: OwnedTerminal,
    effect_sink: OwnedEffectSink,
    allocator: TrackedAllocator,
    capabilities: VtCapabilities,
    config: PaneConfig,
    kitty_bridge: KittyGraphicsBridge,
    grid_size: GridSizePx,
    utf8_scratch: Vec<u8>,
    hyperlink_scratch: Vec<u8>,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: `GhosttyPane` exclusively owns every C handle, its pinned `EffectSink`,
// and its pinned `TrackedAllocator`; no handle is shared across threads (`!Sync`).
unsafe impl Send for GhosttyPane {}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<GhosttyPane>();
};

impl GhosttyPane {
    /// Creates a new `GhosttyPane` with secure fail-closed defaults ([`PaneConfig::default`]).
    ///
    /// Asserts required `libghostty-vt` capabilities via `ghostty_build_info()` on startup.
    pub fn new(size: GridSizePx) -> Result<Self, VtError> {
        Self::with_config(size, PaneConfig::default())
    }

    /// Creates a new `GhosttyPane` backed by a dedicated [`TrackedAllocator`] and explicit [`PaneConfig`].
    ///
    /// Asserts required `libghostty-vt` capabilities via `ghostty_build_info()` on startup.
    pub fn with_config(size: GridSizePx, config: PaneConfig) -> Result<Self, VtError> {
        if size.cols == 0 || size.rows == 0 {
            return Err(VtError::ZeroDimension {
                cols: size.cols,
                rows: size.rows,
            });
        }

        let capabilities = assert_required_capabilities()?;
        let allocator = TrackedAllocator::new();
        let alloc_ptr = allocator.as_ptr();
        let effect_sink = OwnedEffectSink::new(size);

        let mut raw_terminal: GhosttyTerminal = ptr::null_mut();
        // SAFETY: `alloc_ptr` remains valid for the lifetime of `GhosttyPane` (dropped last).
        check_result(
            unsafe { ghostty_terminal_new(alloc_ptr, &raw mut raw_terminal, size.cols, size.rows) },
            "terminal_new",
        )?;
        let terminal = OwnedTerminal(raw_terminal);

        // Enforce fail-closed security defaults and memory budgets before accepting any VT input.
        // SAFETY: `terminal.0` is live and exclusively owned.
        unsafe { apply_pane_config(terminal.0, &config)? };

        // Set initial cell pixel geometry so Kitty graphics and size reports work immediately.
        // SAFETY: `terminal.0` is live and `cols`/`rows` are non-zero.
        check_result(
            unsafe {
                ghostty_terminal_resize(
                    terminal.0,
                    size.cols,
                    size.rows,
                    size.cell_width_px,
                    size.cell_height_px,
                )
            },
            "terminal_resize(init)",
        )?;

        // SAFETY: `effect_sink` is declared after `terminal` and outlives it.
        unsafe { install_callbacks(terminal.0, &effect_sink)? };

        let mut raw_formatter: GhosttyFormatter = ptr::null_mut();
        // SAFETY: `formatter` is declared before `terminal` and `allocator`.
        check_result(
            unsafe {
                ghostty_formatter_terminal_new(alloc_ptr, &raw mut raw_formatter, terminal.0)
            },
            "formatter_terminal_new",
        )?;
        let formatter = OwnedFormatter(raw_formatter);

        let mut raw_render_state: GhosttyRenderState = ptr::null_mut();
        // SAFETY: `render_state` is declared before `allocator`.
        check_result(
            unsafe { ghostty_render_state_new(alloc_ptr, &raw mut raw_render_state) },
            "render_state_new",
        )?;
        let render_state = OwnedRenderState(raw_render_state);

        let mut raw_row_iter: GhosttyRenderStateRowIterator = ptr::null_mut();
        // SAFETY: `row_iter` is declared before `render_state` and `allocator`.
        check_result(
            unsafe { ghostty_render_state_row_iterator_new(alloc_ptr, &raw mut raw_row_iter) },
            "render_state_row_iterator_new",
        )?;
        let row_iter = OwnedRowIter(raw_row_iter);

        let mut raw_row_cells: GhosttyRenderStateRowCells = ptr::null_mut();
        // SAFETY: `row_cells` is declared before `render_state` and `allocator`.
        check_result(
            unsafe { ghostty_render_state_row_cells_new(alloc_ptr, &raw mut raw_row_cells) },
            "render_state_row_cells_new",
        )?;
        let row_cells = OwnedRowCells(raw_row_cells);

        let mut raw_image_iter: GhosttyRenderStateImageIterator = ptr::null_mut();
        // SAFETY: `image_iter` is declared before `render_state` and `allocator`.
        check_result(
            unsafe { ghostty_render_state_image_iterator_new(alloc_ptr, &raw mut raw_image_iter) },
            "render_state_image_iterator_new",
        )?;
        let image_iter = OwnedImageIter(raw_image_iter);

        Ok(Self {
            search: None,
            layout: 0,
            row_cells,
            row_iter,
            image_iter,
            render_state,
            formatter,
            terminal,
            effect_sink,
            allocator,
            capabilities,
            config,
            kitty_bridge: KittyGraphicsBridge::new(),
            grid_size: size,
            utf8_scratch: Vec::with_capacity(64),
            hyperlink_scratch: Vec::with_capacity(128),
            _not_sync: PhantomData,
        })
    }

    /// Returns the active security and memory-budget configuration for this pane.
    #[must_use]
    pub const fn config(&self) -> PaneConfig {
        self.config
    }

    /// Returns the raw terminal handle for crate-internal helpers like [`crate::KeyEncoder::sync_from_pane`].
    pub(crate) fn raw_terminal(&self) -> GhosttyTerminal {
        self.terminal.0
    }

    /// Whether the program asked for the mouse (DEC modes 9, 1000, 1002 or 1003).
    pub fn mouse_tracking(&self) -> Result<bool, VtError> {
        self.query_bool_data(
            GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING,
            "terminal_get(MOUSE_TRACKING)",
        )
    }

    /// Whether the wheel sends arrow keys on the alternate screen (DEC mode 1007, on by default).
    pub fn alternate_scroll(&self) -> Result<bool, VtError> {
        self.query_mode(GHOSTTY_MODE_MOUSE_ALTERNATE_SCROLL)
    }

    /// Looks up a Kitty graphics image by ID and returns its decoded RGBA8 payload if present.
    pub fn kitty_image(&self, image_id: u32) -> Result<Option<KittyImageData>, VtError> {
        // SAFETY: `self.terminal.0` is live and immutably borrowed.
        unsafe { self.kitty_bridge.fetch_image(self.terminal.0, image_id) }
    }

    /// Captures a full viewport [`RenderFrameDelta`] containing every visible viewport row and
    /// all currently placed Kitty graphics images, regardless of prior dirty-state cleanup.
    ///
    /// Intended for instant reattach snapshots (`AttachPane`) without requiring clients to
    /// reconstruct state from historical deltas.
    pub fn render_full_delta(&mut self) -> Result<RenderFrameDelta, VtError> {
        self.render_delta_inner(true)
    }

    fn render_delta_inner(&mut self, force_full: bool) -> Result<RenderFrameDelta, VtError> {
        // Two-phase render-state update: begin reads terminal, end finishes deferred work.
        // SAFETY: Both handles are live and exclusively owned.
        unsafe {
            check_result(
                ghostty_render_state_begin_update(self.render_state.0, self.terminal.0),
                "render_state_begin_update",
            )?;
            check_result(
                ghostty_render_state_end_update(self.render_state.0),
                "render_state_end_update",
            )?;
        }

        let mut cols: u16 = 0;
        let mut rows: u16 = 0;
        let mut dirty_raw: GhosttyRenderStateDirty = GHOSTTY_RENDER_STATE_DIRTY_FALSE;
        let mut cursor_raw = GhosttyRenderStateCursor::init_sized();
        let mut colors_raw = GhosttyRenderStateColors::init_sized();

        // SAFETY: All output pointers match `GhosttyRenderStateData` contracts and sized structs are initialized.
        unsafe {
            check_result(
                ghostty_render_state_get(
                    self.render_state.0,
                    GHOSTTY_RENDER_STATE_DATA_COLS,
                    (&raw mut cols).cast::<c_void>(),
                ),
                "render_state_get(COLS)",
            )?;
            check_result(
                ghostty_render_state_get(
                    self.render_state.0,
                    GHOSTTY_RENDER_STATE_DATA_ROWS,
                    (&raw mut rows).cast::<c_void>(),
                ),
                "render_state_get(ROWS)",
            )?;
            check_result(
                ghostty_render_state_get(
                    self.render_state.0,
                    GHOSTTY_RENDER_STATE_DATA_DIRTY,
                    (&raw mut dirty_raw).cast::<c_void>(),
                ),
                "render_state_get(DIRTY)",
            )?;
            check_result(
                ghostty_render_state_get(
                    self.render_state.0,
                    GHOSTTY_RENDER_STATE_DATA_CURSOR,
                    (&raw mut cursor_raw).cast::<c_void>(),
                ),
                "render_state_get(CURSOR)",
            )?;
            check_result(
                ghostty_render_state_get(
                    self.render_state.0,
                    GHOSTTY_RENDER_STATE_DATA_COLORS,
                    (&raw mut colors_raw).cast::<c_void>(),
                ),
                "render_state_get(COLORS)",
            )?;
        }

        let dirty = if force_full {
            RenderDirtyKind::Full
        } else {
            match dirty_raw {
                GHOSTTY_RENDER_STATE_DIRTY_FALSE => RenderDirtyKind::Clean,
                GHOSTTY_RENDER_STATE_DIRTY_PARTIAL => RenderDirtyKind::Partial,
                GHOSTTY_RENDER_STATE_DIRTY_FULL => RenderDirtyKind::Full,
                _ => RenderDirtyKind::Full,
            }
        };

        let mut dirty_rows = Vec::new();
        if force_full || dirty != RenderDirtyKind::Clean {
            let mut iter_handle = self.row_iter.0;
            // SAFETY: Populates pre-allocated `GhosttyRenderStateRowIterator`.
            check_result(
                unsafe {
                    ghostty_render_state_get(
                        self.render_state.0,
                        GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                        (&raw mut iter_handle).cast::<c_void>(),
                    )
                },
                "render_state_get(ROW_ITERATOR)",
            )?;

            if force_full {
                // SAFETY: `iter_handle` was populated from `self.render_state.0` above.
                while unsafe { ghostty_render_state_row_iterator_next(iter_handle) } {
                    let dirty_row = self.extract_dirty_row(&colors_raw.palette)?;
                    dirty_rows.push(dirty_row);
                }
            } else {
                let mut out_y: u16 = 0;
                // SAFETY: `iter_handle` was populated from `self.render_state.0` above.
                while unsafe {
                    ghostty_render_state_row_iterator_next_dirty(iter_handle, &raw mut out_y)
                } {
                    let dirty_row = self.extract_dirty_row(&colors_raw.palette)?;
                    dirty_rows.push(dirty_row);
                }
            }
        }

        // SAFETY: `terminal`, `render_state`, and `image_iter` are live handles.
        let kitty = unsafe {
            self.kitty_bridge.extract_delta_with_mode(
                self.terminal.0,
                self.render_state.0,
                self.image_iter.0,
                force_full,
            )?
        };

        let synchronized_output = self.query_mode(GHOSTTY_MODE_SYNCHRONIZED_OUTPUT)?;
        let active_screen_alt = self.alt_screen_active()?;
        let scroll = self.scroll_position()?;
        let exit_codes = if active_screen_alt {
            Vec::new()
        } else {
            // SAFETY: the live terminal is the one whose callbacks recorded the marks.
            unsafe {
                self.effect_sink
                    .prompt_marks()
                    .visible_exit_codes(self.terminal.0, rows)
            }
        };

        let find = self.find_mark()?;

        // Explicitly consume dirty flags after all dirty rows and images have been copied out.
        // SAFETY: `self.render_state.0` is live.
        check_result(
            unsafe { ghostty_render_state_clean(self.render_state.0) },
            "render_state_clean",
        )?;

        let cursor = CursorSnapshot {
            pos: cursor_raw.viewport_has_value.then_some(GridPos {
                col: cursor_raw.viewport_x,
                row: cursor_raw.viewport_y,
            }),
            wide_tail: cursor_raw.viewport_has_value && cursor_raw.wide_tail,
            visible: cursor_raw.visible,
            blinking: cursor_raw.blinking,
            password_input: cursor_raw.password_input,
            style: map_cursor_style(cursor_raw.visual_style),
        };

        let colors = RenderColors {
            foreground: colors_raw.foreground.into(),
            background: colors_raw.background.into(),
            cursor: colors_raw
                .cursor_has_value
                .then(|| colors_raw.cursor.into()),
        };

        Ok(RenderFrameDelta {
            cols,
            rows,
            dirty,
            synchronized_output,
            active_screen_alt,
            cursor,
            colors,
            dirty_rows,
            kitty,
            scroll: Some(scroll),
            exit_codes,
            find,
        })
    }

    /// Queries the boolean state of a single ANSI or DEC terminal mode.
    fn query_mode(&self, mode: GhosttyMode) -> Result<bool, VtError> {
        let mut cfg = GhosttyTerminalModeConfig { mode, value: false };
        // SAFETY: `GHOSTTY_TERMINAL_DATA_MODE` reads `cfg.mode` and writes `cfg.value`.
        let res = unsafe {
            ghostty_terminal_get(
                self.terminal.0,
                GHOSTTY_TERMINAL_DATA_MODE,
                (&raw mut cfg).cast::<c_void>(),
            )
        };
        check_result(res, "terminal_get(MODE)")?;
        Ok(cfg.value)
    }

    /// Turns a viewport pinned at the very bottom back into one that follows the output.
    fn follow_if_at_bottom(&mut self) -> Result<(), VtError> {
        if self.scroll_position()?.offset_from_bottom == 0 {
            self.scroll_to_bottom()?;
        }
        Ok(())
    }

    fn query_bool_data(
        &self,
        key: termoth_vt_sys::GhosttyTerminalData,
        context: &'static str,
    ) -> Result<bool, VtError> {
        let mut value = false;
        // SAFETY: Caller supplies a boolean `GhosttyTerminalData` key.
        let res = unsafe {
            ghostty_terminal_get(self.terminal.0, key, (&raw mut value).cast::<c_void>())
        };
        check_result(res, context)?;
        Ok(value)
    }

    /// The address of a cell's link, borrowed from `scratch` so that cells of one run share one
    /// allocation.
    fn read_viewport_hyperlink(
        terminal: GhosttyTerminal,
        scratch: &mut Vec<u8>,
        col: u16,
        viewport_y: i32,
    ) -> Result<Option<Cow<'_, str>>, VtError> {
        let Ok(row_u32) = u32::try_from(viewport_y) else {
            return Ok(None);
        };
        let point = GhosttyPoint {
            tag: GHOSTTY_POINT_TAG_VIEWPORT,
            value: GhosttyPointValue {
                coordinate: GhosttyPointCoordinate { x: col, y: row_u32 },
            },
        };
        let mut grid_ref = GhosttyGridRef::default();
        // SAFETY: the caller passes its live terminal; `grid_ref` is scoped to this function.
        let ref_res = unsafe { ghostty_terminal_grid_ref(terminal, point, &raw mut grid_ref) };
        if ref_res != GHOSTTY_SUCCESS {
            return Ok(None);
        }
        read_grid_ref_hyperlink(&grid_ref, scratch)
    }

    fn extract_dirty_row(&mut self, palette: &[GhosttyColorRgb; 256]) -> Result<DirtyRow, VtError> {
        let mut viewport_y: i32 = 0;
        let mut row_id = GhosttyRenderStateRowId::default();
        let mut raw_row: GhosttyRow = 0;
        let mut cells_handle = self.row_cells.0;

        // SAFETY: `self.row_iter.0` is positioned on a valid row inside `render_state`.
        unsafe {
            check_result(
                ghostty_render_state_row_get(
                    self.row_iter.0,
                    GHOSTTY_RENDER_STATE_ROW_DATA_VIEWPORT_Y,
                    (&raw mut viewport_y).cast::<c_void>(),
                ),
                "render_state_row_get(VIEWPORT_Y)",
            )?;
            check_result(
                ghostty_render_state_row_get(
                    self.row_iter.0,
                    GHOSTTY_RENDER_STATE_ROW_DATA_ID,
                    (&raw mut row_id).cast::<c_void>(),
                ),
                "render_state_row_get(ID)",
            )?;
            check_result(
                ghostty_render_state_row_get(
                    self.row_iter.0,
                    GHOSTTY_RENDER_STATE_ROW_DATA_RAW,
                    (&raw mut raw_row).cast::<c_void>(),
                ),
                "render_state_row_get(RAW)",
            )?;
            check_result(
                ghostty_render_state_row_get(
                    self.row_iter.0,
                    GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                    (&raw mut cells_handle).cast::<c_void>(),
                ),
                "render_state_row_get(CELLS)",
            )?;
        }

        let mut soft_wrapped = false;
        let mut wrap_continuation = false;
        let mut semantic_prompt_raw: GhosttyRowSemanticPrompt = GHOSTTY_ROW_SEMANTIC_NONE;
        // SAFETY: `raw_row` was obtained from `render_state_row_get(RAW)`.
        unsafe {
            check_result(
                ghostty_row_get(
                    raw_row,
                    GHOSTTY_ROW_DATA_WRAP,
                    (&raw mut soft_wrapped).cast::<c_void>(),
                ),
                "row_get(WRAP)",
            )?;
            check_result(
                ghostty_row_get(
                    raw_row,
                    GHOSTTY_ROW_DATA_WRAP_CONTINUATION,
                    (&raw mut wrap_continuation).cast::<c_void>(),
                ),
                "row_get(WRAP_CONTINUATION)",
            )?;
            check_result(
                ghostty_row_get(
                    raw_row,
                    GHOSTTY_ROW_DATA_SEMANTIC_PROMPT,
                    (&raw mut semantic_prompt_raw).cast::<c_void>(),
                ),
                "row_get(SEMANTIC_PROMPT)",
            )?;
        }

        let semantic_prompt = match semantic_prompt_raw {
            GHOSTTY_ROW_SEMANTIC_PROMPT => Some(SemanticPromptKind::Primary),
            GHOSTTY_ROW_SEMANTIC_PROMPT_CONTINUATION => Some(SemanticPromptKind::Continuation),
            _ => None,
        };

        let mut runs: Vec<CellRun> = Vec::new();
        let mut col: u16 = 0;
        // No row keeps more address bytes than its share, so none are copied past it.
        let link_share = FRAME_ROWS_BYTES / usize::from(self.grid_size.rows.max(1));
        let mut link_bytes = 0;

        // SAFETY: `cells_handle` was populated for the current row above.
        while unsafe { ghostty_render_state_row_cells_next(cells_handle) } {
            let current_col = col;
            col = col.saturating_add(1);

            let mut raw_cell: GhosttyCell = 0;
            // SAFETY: `cells_handle` is positioned on a cell.
            check_result(
                unsafe {
                    ghostty_render_state_row_cells_get(
                        cells_handle,
                        GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW,
                        (&raw mut raw_cell).cast::<c_void>(),
                    )
                },
                "row_cells_get(RAW)",
            )?;

            let mut wide_raw: GhosttyCellWide = 0;
            let mut has_hyperlink = false;
            let mut semantic_raw: GhosttyCellSemanticContent = GHOSTTY_CELL_SEMANTIC_OUTPUT;
            // SAFETY: `raw_cell` is a valid packed `GhosttyCell`.
            unsafe {
                check_result(
                    ghostty_cell_get(
                        raw_cell,
                        GHOSTTY_CELL_DATA_WIDE,
                        (&raw mut wide_raw).cast::<c_void>(),
                    ),
                    "cell_get(WIDE)",
                )?;
                check_result(
                    ghostty_cell_get(
                        raw_cell,
                        GHOSTTY_CELL_DATA_HAS_HYPERLINK,
                        (&raw mut has_hyperlink).cast::<c_void>(),
                    ),
                    "cell_get(HAS_HYPERLINK)",
                )?;
                check_result(
                    ghostty_cell_get(
                        raw_cell,
                        GHOSTTY_CELL_DATA_SEMANTIC_CONTENT,
                        (&raw mut semantic_raw).cast::<c_void>(),
                    ),
                    "cell_get(SEMANTIC_CONTENT)",
                )?;
            }

            if matches!(
                wide_raw,
                GHOSTTY_CELL_WIDE_SPACER_TAIL | GHOSTTY_CELL_WIDE_SPACER_HEAD
            ) {
                continue;
            }
            let span: u16 = if wide_raw == GHOSTTY_CELL_WIDE_WIDE {
                2
            } else {
                1
            };

            let mut selected = false;
            let mut has_styling = false;
            // SAFETY: `cells_handle` is positioned on a cell.
            unsafe {
                check_result(
                    ghostty_render_state_row_cells_get(
                        cells_handle,
                        GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_SELECTED,
                        (&raw mut selected).cast::<c_void>(),
                    ),
                    "row_cells_get(SELECTED)",
                )?;
                check_result(
                    ghostty_render_state_row_cells_get(
                        cells_handle,
                        GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_HAS_STYLING,
                        (&raw mut has_styling).cast::<c_void>(),
                    ),
                    "row_cells_get(HAS_STYLING)",
                )?;
            }

            // SAFETY: `cells_handle` is positioned on a cell and both tags read `GhosttyColorRgb`.
            let fg = unsafe {
                read_optional_cell_rgb(cells_handle, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR)?
            };
            // SAFETY: `cells_handle` is positioned on a cell and the tag reads `GhosttyColorRgb`.
            let bg = unsafe {
                read_optional_cell_rgb(cells_handle, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR)?
            };

            let style = if has_styling {
                let mut raw_style = GhosttyStyle::default();
                // SAFETY: `cells_handle` is positioned on a cell.
                check_result(
                    unsafe {
                        ghostty_render_state_row_cells_get(
                            cells_handle,
                            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
                            (&raw mut raw_style).cast::<c_void>(),
                        )
                    },
                    "row_cells_get(STYLE)",
                )?;
                build_cell_style(raw_style, fg, bg, palette)
            } else {
                CellStyle {
                    fg,
                    bg,
                    ..CellStyle::default()
                }
            };

            let hyperlink = if has_hyperlink && link_bytes <= link_share {
                Self::read_viewport_hyperlink(
                    self.terminal.0,
                    &mut self.hyperlink_scratch,
                    current_col,
                    viewport_y,
                )?
            } else {
                None
            };

            let semantic = map_semantic_kind(semantic_raw);

            let text_slice = read_cell_utf8(cells_handle, raw_cell, &mut self.utf8_scratch)?;
            let cell_str = if text_slice.is_empty() {
                " "
            } else {
                text_slice
            };

            let run_count = runs.len();
            append_cell_to_runs(
                &mut runs,
                CellAppend {
                    col: current_col,
                    span,
                    text: cell_str,
                    style,
                    hyperlink: hyperlink.as_deref(),
                    semantic,
                    selected,
                },
            );
            if runs.len() > run_count {
                link_bytes += runs
                    .last()
                    .and_then(|run| run.hyperlink.as_ref())
                    .map_or(0, String::len);
            }
        }

        shrink_scratch_if_oversized(&mut self.utf8_scratch);
        shrink_scratch_if_oversized(&mut self.hyperlink_scratch);
        fit_row(&mut runs, self.grid_size.rows);

        Ok(DirtyRow {
            viewport_y,
            row_id: row_id.bits,
            soft_wrapped,
            wrap_continuation,
            semantic_prompt,
            runs,
        })
    }
}

impl GhosttyPane {
    fn write(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            // SAFETY: `self.terminal.0` is live; callbacks access `self.effect_sink`
            // synchronously while no other reference to `effect_sink` exists.
            unsafe { ghostty_terminal_vt_write(self.terminal.0, bytes.as_ptr(), bytes.len()) };
        }
    }

    /// Reports what the program writes to the clipboard as [`VtEffect::ClipboardWrite`], at most
    /// 256 KiB decoded. Off until asked for. Reading the clipboard stays refused.
    pub fn allow_clipboard_write(&mut self) {
        self.effect_sink.allow_clipboard_write();
    }

    /// Forgets the history and the screen above the cursor's line, or above the prompt that
    /// waits for a command when the shell marks it, as `Cmd+K` does in any terminal. Under a
    /// scroll region only the history goes: the program placed what is on screen. Nothing is sent
    /// to the program. `false`, and nothing changes, on the alternate screen, whose program owns
    /// what is drawn, and while a sequence is half read.
    ///
    /// shortcut: without a marked prompt, of a line wrapped over several rows only the cursor's
    /// stays; keep them all if that is missed.
    pub fn clear_screen_and_history(&mut self) -> Result<bool, VtError> {
        if self.alt_screen_active()?
            || !self.query_bool_data(GHOSTTY_TERMINAL_DATA_VT_GROUND, "terminal_get(VT_GROUND)")?
        {
            return Ok(false);
        }
        let rows = self.query_u16_data(GHOSTTY_TERMINAL_DATA_ROWS, "terminal_get(ROWS)")?;
        if self.scroll_region()? == (0, rows.saturating_sub(1)) {
            let row =
                self.query_u16_data(GHOSTTY_TERMINAL_DATA_CURSOR_Y, "terminal_get(CURSOR_Y)")?;
            let above_screen = self
                .scroll_position()?
                .total_rows
                .saturating_sub(u32::from(rows));
            // A prompt that began in the history keeps only what is on screen of it.
            let keep_from = self
                .effect_sink
                .prompt_marks()
                .waiting_prompt_row()
                .map(|prompt| prompt.saturating_sub(above_screen))
                .and_then(|prompt| u16::try_from(prompt).ok())
                .map_or(row, |prompt| prompt.min(row));
            if keep_from > 0 {
                // Scroll up, then follow the line: no saved cursor or mode is touched.
                self.write(format!("\x1b[{keep_from}S\x1b[{keep_from}A").as_bytes());
            }
        }
        self.write(b"\x1b[3J");
        let _ = self.effect_sink.drain_effects();
        self.layout += 1;
        self.search = None;
        self.scroll_to_bottom()?;
        Ok(true)
    }

    /// The first and last screen rows of the scroll region, found by moving the cursor to both
    /// ends of it and back.
    fn scroll_region(&mut self) -> Result<(u16, u16), VtError> {
        const CURSOR_Y: &str = "terminal_get(CURSOR_Y)";
        let origin = self.query_mode(GHOSTTY_MODE_ORIGIN)?;
        let col = self.query_u16_data(GHOSTTY_TERMINAL_DATA_CURSOR_X, "terminal_get(CURSOR_X)")?;
        let row = self.query_u16_data(GHOSTTY_TERMINAL_DATA_CURSOR_Y, CURSOR_Y)?;
        self.write(b"\x1b[?6h\x1b[H");
        let top = self.query_u16_data(GHOSTTY_TERMINAL_DATA_CURSOR_Y, CURSOR_Y)?;
        self.write(b"\x1b[65535B");
        let bottom = self.query_u16_data(GHOSTTY_TERMINAL_DATA_CURSOR_Y, CURSOR_Y)?;
        let back_to = if origin {
            row.saturating_sub(top)
        } else {
            self.write(b"\x1b[?6l");
            row
        };
        self.write(format!("\x1b[{};{}H", u32::from(back_to) + 1, u32::from(col) + 1).as_bytes());
        Ok((top, bottom))
    }

    /// The history and the screen as text, wrapped lines joined: at most the newest `max_bytes`,
    /// and whether older text was left out.
    pub fn all_text(&mut self, max_bytes: usize) -> Result<(String, bool), VtError> {
        let (mut text, cut_rows) = self.newest_text(max_bytes)?;
        let Some(excess) = text
            .len()
            .checked_sub(max_bytes)
            .filter(|excess| *excess > 0)
        else {
            return Ok((text, cut_rows));
        };
        let mut from = (excess..text.len())
            .find(|at| text.is_char_boundary(*at))
            .unwrap_or(text.len());
        // From a whole line, when one starts within what stays.
        if let Some(line) = text.get(from..).and_then(|rest| rest.find('\n')) {
            from += line + 1;
        }
        Ok((text.split_off(from), true))
    }

    /// The text of the newest rows that hold `max_bytes` or more, or of them all, and whether
    /// rows were left out. Only those are formatted, however long the history is.
    fn newest_text(&mut self, max_bytes: usize) -> Result<(String, bool), VtError> {
        let opts = FormatOpts {
            unwrap: true,
            trim: true,
            ..FormatOpts::default()
        };
        let total = self.scroll_position()?.total_rows.max(1);
        let cols = self.grid_size.cols.max(1);
        // Rows known to be too few, and too many to format.
        let (mut few, mut many) = (0u32, None::<u32>);
        let mut rows = u32::try_from(max_bytes / usize::from(cols))
            .unwrap_or(u32::MAX)
            .clamp(1, total);
        loop {
            let newest = if rows < total {
                Some(self.newest_rows(total, rows)?)
            } else {
                None
            };
            match self.format_selected(&opts, newest.as_ref()) {
                // More than `max_bytes`, so that the cut drops the row the first one continues.
                Ok(text) if rows == total || text.len() > max_bytes => {
                    return Ok((text, rows < total));
                }
                Ok(text) => {
                    if many.is_some_and(|many| many - rows <= 1) {
                        return Ok((text, true));
                    }
                    few = rows;
                }
                Err(VtError::LimitExceeded { .. }) if rows - few > 1 => many = Some(rows),
                Err(err) => return Err(err),
            }
            rows = match many {
                Some(many) => few + (many - few) / 2,
                None => rows.saturating_mul(2).min(total),
            };
        }
    }

    /// The last `rows` of the `total` screen rows, as a selection.
    fn newest_rows(&self, total: u32, rows: u32) -> Result<GhosttySelection, VtError> {
        let at = |x: u16, y: u32| {
            let point = GhosttyPoint {
                tag: GHOSTTY_POINT_TAG_SCREEN,
                value: GhosttyPointValue {
                    coordinate: GhosttyPointCoordinate { x, y },
                },
            };
            let mut grid_ref = GhosttyGridRef::default();
            // SAFETY: `self.terminal.0` is live and `grid_ref` is a sized output.
            let res =
                unsafe { ghostty_terminal_grid_ref(self.terminal.0, point, &raw mut grid_ref) };
            check_result(res, "terminal_grid_ref").map(|()| grid_ref)
        };
        Ok(GhosttySelection {
            start: at(0, total - rows)?,
            end: at(self.grid_size.cols.saturating_sub(1), total - 1)?,
            rectangle: false,
        })
    }

    /// Formats the selection, or with none the whole screen and its history.
    fn format_selected(
        &mut self,
        opts: &FormatOpts,
        selection: Option<&GhosttySelection>,
    ) -> Result<String, VtError> {
        let emit: GhosttyFormatterFormat = match opts.format {
            FormatKind::Plain => GHOSTTY_FORMATTER_FORMAT_PLAIN,
            FormatKind::Vt => GHOSTTY_FORMATTER_FORMAT_VT,
            FormatKind::Html => GHOSTTY_FORMATTER_FORMAT_HTML,
        };
        let unwrap = opts.unwrap;
        let trim = opts.trim;
        let extras: GhosttyFormatterExtras = opts.extras;

        // SAFETY: `self.formatter.0` is live; each option pointer matches `GhosttyFormatterOption`.
        unsafe {
            check_result(
                ghostty_formatter_set(
                    self.formatter.0,
                    GHOSTTY_FORMATTER_OPT_SELECTION,
                    selection.map_or(ptr::null(), |selection| {
                        ptr::from_ref(selection).cast::<c_void>()
                    }),
                ),
                "formatter_set(SELECTION)",
            )?;
            check_result(
                ghostty_formatter_set(
                    self.formatter.0,
                    GHOSTTY_FORMATTER_OPT_EMIT,
                    (&raw const emit).cast::<c_void>(),
                ),
                "formatter_set(EMIT)",
            )?;
            check_result(
                ghostty_formatter_set(
                    self.formatter.0,
                    GHOSTTY_FORMATTER_OPT_UNWRAP,
                    (&raw const unwrap).cast::<c_void>(),
                ),
                "formatter_set(UNWRAP)",
            )?;
            check_result(
                ghostty_formatter_set(
                    self.formatter.0,
                    GHOSTTY_FORMATTER_OPT_TRIM,
                    (&raw const trim).cast::<c_void>(),
                ),
                "formatter_set(TRIM)",
            )?;
            check_result(
                ghostty_formatter_set(
                    self.formatter.0,
                    GHOSTTY_FORMATTER_OPT_EXTRAS,
                    (&raw const extras).cast::<c_void>(),
                ),
                "formatter_set(EXTRAS)",
            )?;
        }

        let mut needed: usize = 0;
        // SAFETY: NULL buffer with 0 length queries required output size.
        let size_res = unsafe {
            ghostty_formatter_format_buf(self.formatter.0, ptr::null_mut(), 0, &raw mut needed)
        };
        if size_res == GHOSTTY_SUCCESS && needed == 0 {
            return Ok(String::new());
        }
        if size_res != GHOSTTY_OUT_OF_SPACE {
            check_result(size_res, "formatter_format_buf(size)")?;
        }
        if needed > self.config.format_max_bytes {
            return Err(VtError::LimitExceeded {
                context: "formatter_format_buf",
            });
        }

        let mut buf = vec![0u8; needed];
        let mut written: usize = 0;
        // SAFETY: `buf` has exact writable capacity `needed`.
        check_result(
            unsafe {
                ghostty_formatter_format_buf(
                    self.formatter.0,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &raw mut written,
                )
            },
            "formatter_format_buf",
        )?;
        buf.truncate(written.min(buf.len()));
        String::from_utf8(buf).map_err(|source| VtError::Utf8 {
            context: "formatter_format_buf",
            source,
        })
    }

    fn query_u16_data(
        &self,
        key: termoth_vt_sys::GhosttyTerminalData,
        context: &'static str,
    ) -> Result<u16, VtError> {
        let mut value: u16 = 0;
        // SAFETY: Caller supplies a `u16` `GhosttyTerminalData` key.
        let res = unsafe {
            ghostty_terminal_get(self.terminal.0, key, (&raw mut value).cast::<c_void>())
        };
        check_result(res, context)?;
        Ok(value)
    }

    /// Writes `bytes`, and turns mouse tracking off where the shell's prompt returns with it still
    /// on: the program that asked is gone, and the shell would read its reports as typed text.
    ///
    /// shortcut: tracking turned on and left on within one call waits for the prompt after the
    /// next command; look for it from the start of the call if that is ever seen.
    fn write_and_settle_mouse(&mut self, bytes: &[u8]) -> Result<(), VtError> {
        let mut rest = bytes;
        while self.mouse_tracking()? {
            let returned = self.effect_sink.prompt_returned();
            if returned
                && self
                    .query_bool_data(GHOSTTY_TERMINAL_DATA_VT_GROUND, "terminal_get(VT_GROUND)")?
            {
                self.write(MOUSE_TRACKING_OFF);
                break;
            }
            if rest.is_empty() {
                // Inside a sequence still: the prompt is remembered for the next call.
                return Ok(());
            }
            let boundary = if returned {
                GHOSTTY_TERMINAL_BOUNDARY_GROUND
            } else {
                GHOSTTY_TERMINAL_BOUNDARY_OSC_END
            };
            let mut stop = GhosttyTerminalWriteStop::init_sized();
            // SAFETY: as in `write`; `stop` is sized and outlives the call.
            let res = unsafe {
                ghostty_terminal_vt_write_until(
                    self.terminal.0,
                    rest.as_ptr(),
                    rest.len(),
                    boundary.cast_unsigned(),
                    &raw mut stop,
                )
            };
            if res != GHOSTTY_NO_VALUE {
                check_result(res, "terminal_vt_write_until")?;
            }
            rest = rest.get(stop.consumed..).unwrap_or_default();
        }
        self.write(rest);
        self.effect_sink.forget_prompt();
        Ok(())
    }
}

impl VtEngine for GhosttyPane {
    fn capabilities(&self) -> &VtCapabilities {
        &self.capabilities
    }

    fn grid_size(&self) -> GridSizePx {
        self.grid_size
    }

    fn feed(&mut self, bytes: &[u8]) -> Result<FeedReport, VtError> {
        self.write_and_settle_mouse(bytes)?;

        if self.effect_sink.take_kitty_reset_pending() {
            self.kitty_bridge.reset();
        }

        let effects = self.effect_sink.drain_effects();
        let synchronized_output = self.query_mode(GHOSTTY_MODE_SYNCHRONIZED_OUTPUT)?;
        let vt_ground =
            self.query_bool_data(GHOSTTY_TERMINAL_DATA_VT_GROUND, "terminal_get(VT_GROUND)")?;
        let processing_error = self.query_bool_data(
            GHOSTTY_TERMINAL_DATA_VT_PROCESSING_ERROR,
            "terminal_get(VT_PROCESSING_ERROR)",
        )?;

        Ok(FeedReport {
            bytes_consumed: bytes.len(),
            effects,
            synchronized_output,
            vt_ground,
            processing_error,
        })
    }

    fn resize(&mut self, size: GridSizePx) -> Result<Vec<VtEffect>, VtError> {
        if size.cols == 0 || size.rows == 0 {
            return Err(VtError::ZeroDimension {
                cols: size.cols,
                rows: size.rows,
            });
        }
        let prev_size = self.grid_size;
        self.grid_size = size;
        self.effect_sink.set_grid_size(size);
        // SAFETY: `self.terminal.0` is live and dimensions are validated non-zero.
        let res = unsafe {
            ghostty_terminal_resize(
                self.terminal.0,
                size.cols,
                size.rows,
                size.cell_width_px,
                size.cell_height_px,
            )
        };
        if let Err(err) = check_result(res, "terminal_resize") {
            self.grid_size = prev_size;
            self.effect_sink.set_grid_size(prev_size);
            let _ = self.effect_sink.drain_effects();
            return Err(err);
        }
        if (prev_size.cols, prev_size.rows) != (size.cols, size.rows) {
            self.layout += 1;
        }
        let effects = self.effect_sink.drain_effects();
        // A reflow can leave a scrolled viewport on the last rows.
        self.follow_if_at_bottom()?;
        Ok(effects)
    }

    fn reset(&mut self) -> Result<(), VtError> {
        // SAFETY: `self.terminal.0` is live.
        unsafe { ghostty_terminal_reset(self.terminal.0) };
        self.layout += 1;
        self.search = None;
        self.effect_sink.clear_state_for_reset();
        let _ = self.effect_sink.drain_effects();
        self.kitty_bridge.reset();
        Ok(())
    }

    fn scroll_viewport(&mut self, delta: i32) -> Result<(), VtError> {
        let total = i32::try_from(self.scroll_position()?.total_rows).unwrap_or(i32::MAX);
        let delta = delta.clamp(-total, total);
        let behavior = GhosttyTerminalScrollViewport {
            tag: GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA,
            value: GhosttyTerminalScrollViewportValue {
                delta: delta as isize,
            },
        };
        // SAFETY: `self.terminal.0` is live; `behavior.value.delta` matches `DELTA` tag.
        let res = unsafe { ghostty_terminal_scroll_viewport(self.terminal.0, behavior) };
        check_result(res, "terminal_scroll_viewport(DELTA)")?;
        self.follow_if_at_bottom()
    }

    fn scroll_to_top(&mut self) -> Result<(), VtError> {
        let behavior = GhosttyTerminalScrollViewport {
            tag: GHOSTTY_TERMINAL_SCROLL_VIEWPORT_TOP,
            value: GhosttyTerminalScrollViewportValue { _padding: [0; 2] },
        };
        // SAFETY: `self.terminal.0` is live.
        let res = unsafe { ghostty_terminal_scroll_viewport(self.terminal.0, behavior) };
        check_result(res, "terminal_scroll_viewport(TOP)")
    }

    fn scroll_to_bottom(&mut self) -> Result<(), VtError> {
        let behavior = GhosttyTerminalScrollViewport {
            tag: GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM,
            value: GhosttyTerminalScrollViewportValue { _padding: [0; 2] },
        };
        // SAFETY: `self.terminal.0` is live.
        let res = unsafe { ghostty_terminal_scroll_viewport(self.terminal.0, behavior) };
        check_result(res, "terminal_scroll_viewport(BOTTOM)")
    }

    fn scroll_to_row(&mut self, row: u32) -> Result<(), VtError> {
        let history = self
            .scroll_position()?
            .total_rows
            .saturating_sub(u32::from(self.grid_size.rows));
        if row >= history {
            return self.scroll_to_bottom();
        }
        let behavior = GhosttyTerminalScrollViewport {
            tag: GHOSTTY_TERMINAL_SCROLL_VIEWPORT_ROW,
            value: GhosttyTerminalScrollViewportValue { row: row as usize },
        };
        // SAFETY: `self.terminal.0` is live; `behavior.value.row` matches `ROW` tag.
        let res = unsafe { ghostty_terminal_scroll_viewport(self.terminal.0, behavior) };
        check_result(res, "terminal_scroll_viewport(ROW)")
    }

    fn scroll_position(&self) -> Result<ScrollPosition, VtError> {
        let mut bar = GhosttyTerminalScrollbar::default();
        // SAFETY: `bar` matches the output type of `GHOSTTY_TERMINAL_DATA_SCROLLBAR`.
        let res = unsafe {
            ghostty_terminal_get(
                self.terminal.0,
                GHOSTTY_TERMINAL_DATA_SCROLLBAR,
                (&raw mut bar).cast::<c_void>(),
            )
        };
        check_result(res, "terminal_get(SCROLLBAR)")?;
        let below = bar.total.saturating_sub(bar.offset).saturating_sub(bar.len);
        Ok(ScrollPosition {
            offset_from_bottom: u32::try_from(below).unwrap_or(u32::MAX),
            total_rows: u32::try_from(bar.total).unwrap_or(u32::MAX),
        })
    }

    fn alt_screen_active(&self) -> Result<bool, VtError> {
        let mut active_screen: GhosttyTerminalScreen = 0;
        // SAFETY: `active_screen` matches `GhosttyTerminalScreen`.
        let res = unsafe {
            ghostty_terminal_get(
                self.terminal.0,
                GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN,
                (&raw mut active_screen).cast::<c_void>(),
            )
        };
        check_result(res, "terminal_get(ACTIVE_SCREEN)")?;
        Ok(active_screen == GHOSTTY_TERMINAL_SCREEN_ALTERNATE)
    }

    fn render_delta(&mut self) -> Result<RenderFrameDelta, VtError> {
        self.render_delta_inner(false)
    }

    fn snapshot_rows(&self, range: RowRange) -> Result<Vec<SnapshotRow>, VtError> {
        let mut total_rows: usize = 0;
        let mut cols: u16 = 0;
        let mut palette = [GhosttyColorRgb::default(); 256];

        // SAFETY: Output pointers match `GhosttyTerminalData` contracts.
        unsafe {
            check_result(
                ghostty_terminal_get(
                    self.terminal.0,
                    GHOSTTY_TERMINAL_DATA_TOTAL_ROWS,
                    (&raw mut total_rows).cast::<c_void>(),
                ),
                "terminal_get(TOTAL_ROWS)",
            )?;
            check_result(
                ghostty_terminal_get(
                    self.terminal.0,
                    GHOSTTY_TERMINAL_DATA_COLS,
                    (&raw mut cols).cast::<c_void>(),
                ),
                "terminal_get(COLS)",
            )?;
            check_result(
                ghostty_terminal_get(
                    self.terminal.0,
                    GHOSTTY_TERMINAL_DATA_COLOR_PALETTE,
                    palette.as_mut_ptr().cast::<c_void>(),
                ),
                "terminal_get(COLOR_PALETTE)",
            )?;
        }

        let max_row = u32::try_from(total_rows).unwrap_or(u32::MAX);
        let start = range.start.min(max_row);
        let end = range.end.min(max_row);
        if start >= end {
            return Ok(Vec::new());
        }

        let mut out = Vec::with_capacity((end - start) as usize);
        let mut cp_buf: Vec<u32> = Vec::with_capacity(16);
        let mut uri_buf: Vec<u8> = Vec::with_capacity(128);

        for row_idx in start..end {
            let mut soft_wrapped = false;
            let mut runs: Vec<CellRun> = Vec::new();
            let mut line_text = String::with_capacity(usize::from(cols));

            for col in 0..cols {
                let point = GhosttyPoint {
                    tag: GHOSTTY_POINT_TAG_SCREEN,
                    value: GhosttyPointValue {
                        coordinate: GhosttyPointCoordinate { x: col, y: row_idx },
                    },
                };
                let mut grid_ref = GhosttyGridRef::default();
                // SAFETY: `self.terminal.0` is immutably borrowed; `grid_ref` is not retained.
                let ref_res =
                    unsafe { ghostty_terminal_grid_ref(self.terminal.0, point, &raw mut grid_ref) };
                if ref_res != GHOSTTY_SUCCESS {
                    break;
                }

                if col == 0 {
                    let mut raw_row: GhosttyRow = 0;
                    // SAFETY: `grid_ref` is valid for this immutable call.
                    unsafe {
                        check_result(
                            ghostty_grid_ref_row(&raw const grid_ref, &raw mut raw_row),
                            "grid_ref_row",
                        )?;
                        check_result(
                            ghostty_row_get(
                                raw_row,
                                GHOSTTY_ROW_DATA_WRAP,
                                (&raw mut soft_wrapped).cast::<c_void>(),
                            ),
                            "row_get(WRAP)",
                        )?;
                    }
                }

                let mut raw_cell: GhosttyCell = 0;
                let mut wide_raw: GhosttyCellWide = 0;
                let mut has_styling = false;
                let mut has_hyperlink = false;
                let mut semantic_raw: GhosttyCellSemanticContent = GHOSTTY_CELL_SEMANTIC_OUTPUT;
                let mut content_tag: GhosttyCellContentTag = 0;

                // SAFETY: `grid_ref` and `raw_cell` are valid.
                unsafe {
                    check_result(
                        ghostty_grid_ref_cell(&raw const grid_ref, &raw mut raw_cell),
                        "grid_ref_cell",
                    )?;
                    check_result(
                        ghostty_cell_get(
                            raw_cell,
                            GHOSTTY_CELL_DATA_WIDE,
                            (&raw mut wide_raw).cast::<c_void>(),
                        ),
                        "cell_get(WIDE)",
                    )?;
                    check_result(
                        ghostty_cell_get(
                            raw_cell,
                            GHOSTTY_CELL_DATA_HAS_STYLING,
                            (&raw mut has_styling).cast::<c_void>(),
                        ),
                        "cell_get(HAS_STYLING)",
                    )?;
                    check_result(
                        ghostty_cell_get(
                            raw_cell,
                            GHOSTTY_CELL_DATA_HAS_HYPERLINK,
                            (&raw mut has_hyperlink).cast::<c_void>(),
                        ),
                        "cell_get(HAS_HYPERLINK)",
                    )?;
                    check_result(
                        ghostty_cell_get(
                            raw_cell,
                            GHOSTTY_CELL_DATA_SEMANTIC_CONTENT,
                            (&raw mut semantic_raw).cast::<c_void>(),
                        ),
                        "cell_get(SEMANTIC_CONTENT)",
                    )?;
                    check_result(
                        ghostty_cell_get(
                            raw_cell,
                            GHOSTTY_CELL_DATA_CONTENT_TAG,
                            (&raw mut content_tag).cast::<c_void>(),
                        ),
                        "cell_get(CONTENT_TAG)",
                    )?;
                }

                if matches!(
                    wide_raw,
                    GHOSTTY_CELL_WIDE_SPACER_TAIL | GHOSTTY_CELL_WIDE_SPACER_HEAD
                ) {
                    continue;
                }
                let span: u16 = if wide_raw == GHOSTTY_CELL_WIDE_WIDE {
                    2
                } else {
                    1
                };

                let style = if has_styling {
                    let mut raw_style = GhosttyStyle::default();
                    // SAFETY: `grid_ref` is valid.
                    check_result(
                        unsafe { ghostty_grid_ref_style(&raw const grid_ref, &raw mut raw_style) },
                        "grid_ref_style",
                    )?;
                    let fg = resolve_style_color(raw_style.fg_color, &palette);
                    let bg = resolve_cell_bg(raw_cell, content_tag, raw_style.bg_color, &palette);
                    build_cell_style(raw_style, fg, bg, &palette)
                } else {
                    let bg = resolve_cell_bg(
                        raw_cell,
                        content_tag,
                        GhosttyStyleColor::default(),
                        &palette,
                    );
                    CellStyle {
                        bg,
                        ..CellStyle::default()
                    }
                };

                let hyperlink = if has_hyperlink {
                    read_grid_ref_hyperlink(&grid_ref, &mut uri_buf)?
                } else {
                    None
                };

                let cell_text = read_grid_ref_grapheme_string(&grid_ref, &mut cp_buf)?;
                let effective = if cell_text.is_empty() {
                    " "
                } else {
                    cell_text.as_str()
                };
                line_text.push_str(effective);

                append_cell_to_runs(
                    &mut runs,
                    CellAppend {
                        col,
                        span,
                        text: effective,
                        style,
                        hyperlink: hyperlink.as_deref(),
                        semantic: map_semantic_kind(semantic_raw),
                        selected: false,
                    },
                );
            }

            let trimmed_text = line_text.trim_end_matches(' ').to_owned();
            out.push(SnapshotRow {
                row_index: row_idx,
                soft_wrapped,
                text: trimmed_text,
                runs,
            });
        }

        Ok(out)
    }

    fn format(&mut self, opts: &FormatOpts) -> Result<String, VtError> {
        self.format_selected(opts, None)
    }

    fn semantic_zones(&self) -> &[SemanticZone] {
        self.effect_sink.semantic_zones()
    }

    fn key_mode_state(&self) -> Result<KeyModeState, VtError> {
        let mut kitty_flags: GhosttyKittyKeyFlags = 0;
        // SAFETY: `kitty_flags` matches `uint8_t` for `KITTY_KEYBOARD_FLAGS`.
        check_result(
            unsafe {
                ghostty_terminal_get(
                    self.terminal.0,
                    GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS,
                    (&raw mut kitty_flags).cast::<c_void>(),
                )
            },
            "terminal_get(KITTY_KEYBOARD_FLAGS)",
        )?;

        Ok(KeyModeState {
            kitty_flags,
            cursor_key_application: self.query_mode(GHOSTTY_MODE_CURSOR_KEYS)?,
            keypad_key_application: self.query_mode(GHOSTTY_MODE_KEYPAD_KEYS)?,
            ignore_keypad_with_numlock: self.query_mode(GHOSTTY_MODE_IGNORE_KEYPAD_WITH_NUMLOCK)?,
            alt_esc_prefix: self.query_mode(GHOSTTY_MODE_ALT_ESC_PREFIX)?,
            backarrow_key_mode: self.query_mode(GHOSTTY_MODE_BACKARROW_KEY_MODE)?,
            modify_other_keys_state_2: self.query_bool_data(
                GHOSTTY_TERMINAL_DATA_MODIFY_OTHER_KEYS_STATE_2,
                "terminal_get(MODIFY_OTHER_KEYS_STATE_2)",
            )?,
            bracketed_paste: self.query_mode(GHOSTTY_MODE_BRACKETED_PASTE)?,
            focus_events: self.query_mode(GHOSTTY_MODE_FOCUS_EVENT)?,
            mouse_tracking: self.query_bool_data(
                GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING,
                "terminal_get(MOUSE_TRACKING)",
            )?,
            synchronized_output: self.query_mode(GHOSTTY_MODE_SYNCHRONIZED_OUTPUT)?,
            grapheme_cluster: self.query_mode(GHOSTTY_MODE_GRAPHEME_CLUSTER)?,
        })
    }

    fn tick_kitty_animations(&mut self, now_ms: u64) -> Result<Option<u64>, VtError> {
        // SAFETY: `self.terminal.0` is live and exclusively borrowed.
        unsafe { self.kitty_bridge.animation_tick(self.terminal.0, now_ms) }
    }

    fn compress(&mut self, mode: CompressionMode) -> Result<CompressionStatus, VtError> {
        let mode_raw: GhosttyTerminalCompressionMode = match mode {
            CompressionMode::Incremental => GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL,
            CompressionMode::Full => GHOSTTY_TERMINAL_COMPRESSION_MODE_FULL,
        };
        let mut status_raw: GhosttyTerminalCompressionResult =
            GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED;
        // SAFETY: `self.terminal.0` is live and exclusively borrowed.
        check_result(
            unsafe { ghostty_terminal_compress(self.terminal.0, mode_raw, &raw mut status_raw) },
            "terminal_compress",
        )?;
        Ok(match status_raw {
            GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED => CompressionStatus::Unsupported,
            GHOSTTY_TERMINAL_COMPRESSION_RESULT_PENDING => CompressionStatus::Pending,
            GHOSTTY_TERMINAL_COMPRESSION_RESULT_COMPLETE => CompressionStatus::Complete,
            _ => CompressionStatus::Complete,
        })
    }

    fn memory_snapshot(&self) -> Result<MemorySnapshot, VtError> {
        let mut usage = GhosttyTerminalMemoryUsage::init_sized();
        // SAFETY: `usage` is a properly initialized sized `GhosttyTerminalMemoryUsage`.
        check_result(
            unsafe {
                ghostty_terminal_get(
                    self.terminal.0,
                    GHOSTTY_TERMINAL_DATA_MEMORY_USAGE,
                    (&raw mut usage).cast::<c_void>(),
                )
            },
            "terminal_get(MEMORY_USAGE)",
        )?;

        Ok(MemorySnapshot {
            tracked_allocator_bytes: self.allocator.live_bytes(),
            compression_supported: usage.compression_supported,
            primary_pages: usage.primary_pages,
            primary_virtual_bytes: usage.primary_virtual_bytes,
            primary_resident_bytes: usage.primary_resident_bytes,
            primary_compressed_pages: usage.primary_compressed_pages,
            primary_compressed_bytes: usage.primary_compressed_bytes,
            primary_image_bytes: usage.primary_image_bytes,
            alternate_pages: usage.alternate_pages,
            alternate_virtual_bytes: usage.alternate_virtual_bytes,
            alternate_resident_bytes: usage.alternate_resident_bytes,
            alternate_compressed_pages: usage.alternate_compressed_pages,
            alternate_compressed_bytes: usage.alternate_compressed_bytes,
            alternate_image_bytes: usage.alternate_image_bytes,
        })
    }
}

impl fmt::Debug for GhosttyPane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GhosttyPane")
            .field("grid_size", &self.grid_size)
            .field("capabilities", &self.capabilities.version)
            .field("tracked_allocator_bytes", &self.allocator.live_bytes())
            .field("effect_sink", &self.effect_sink)
            .finish()
    }
}

/* ---- Internal helpers ---- */

/// Applies fail-closed security defaults and memory budgets to `terminal`.
///
/// Exact C value types are verified against `libghostty-vt` `1.1.0` `terminal.h`:
/// - `KITTY_IMAGE_MEDIUM_FILE` / `KITTY_IMAGE_MEDIUM_SHARED_MEM` / `TITLE_REPORT`
///   / `XT_CHECKSUM_REPORT` / `GLYPH_PROTOCOL` / `RESIZE_PULL_SCROLLBACK`: `*const bool`
/// - `KITTY_IMAGE_MEDIUM_TEMP_FILE`: `*const GhosttyString` (`NULL` disables)
/// - `KITTY_IMAGE_STORAGE_LIMIT`: `*const u64`
/// - `APC_MAX_BYTES` / `APC_MAX_BYTES_KITTY` / `SCROLLBACK_MAX_BYTES`
///   / `CLIPBOARD_WRITE_MAX_BYTES` / `CONTINUATION_MAX_BYTES` / `UNKNOWN_MAX_BYTES`: `*const usize`
/// - `CLIPBOARD_READ`: `GhosttyTerminalClipboardReadFn` (`NULL` disables)
/// - `MODE_DEFAULT`: `*const GhosttyTerminalModeConfig`
unsafe fn apply_pane_config(terminal: GhosttyTerminal, config: &PaneConfig) -> Result<(), VtError> {
    let disabled = false;
    // SAFETY: Caller guarantees `terminal` is valid and every pointer matches `terminal.h`.
    unsafe {
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_FILE,
                (&raw const config.kitty_image_medium_file).cast::<c_void>(),
            ),
            "terminal_set(KITTY_IMAGE_MEDIUM_FILE)",
        )?;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_TEMP_FILE,
                ptr::null(),
            ),
            "terminal_set(KITTY_IMAGE_MEDIUM_TEMP_FILE)",
        )?;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_SHARED_MEM,
                (&raw const config.kitty_image_medium_shared_mem).cast::<c_void>(),
            ),
            "terminal_set(KITTY_IMAGE_MEDIUM_SHARED_MEM)",
        )?;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT,
                (&raw const config.kitty_image_storage_limit).cast::<c_void>(),
            ),
            "terminal_set(KITTY_IMAGE_STORAGE_LIMIT)",
        )?;
        // Set global APC cap first, then protocol-specific Kitty cap so Kitty keeps its budget.
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_APC_MAX_BYTES,
                (&raw const config.apc_max_bytes).cast::<c_void>(),
            ),
            "terminal_set(APC_MAX_BYTES)",
        )?;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_APC_MAX_BYTES_KITTY,
                (&raw const config.apc_max_bytes_kitty).cast::<c_void>(),
            ),
            "terminal_set(APC_MAX_BYTES_KITTY)",
        )?;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
                (&raw const config.scrollback_max_bytes).cast::<c_void>(),
            ),
            "terminal_set(SCROLLBACK_MAX_BYTES)",
        )?;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE_MAX_BYTES,
                (&raw const config.clipboard_write_max_bytes).cast::<c_void>(),
            ),
            "terminal_set(CLIPBOARD_WRITE_MAX_BYTES)",
        )?;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_CONTINUATION_MAX_BYTES,
                (&raw const config.continuation_max_bytes).cast::<c_void>(),
            ),
            "terminal_set(CONTINUATION_MAX_BYTES)",
        )?;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_UNKNOWN_MAX_BYTES,
                (&raw const config.unknown_max_bytes).cast::<c_void>(),
            ),
            "terminal_set(UNKNOWN_MAX_BYTES)",
        )?;
        // Explicitly deny clipboard readback (OSC 52 `?` / OSC 5522 read), title readback,
        // screen checksum readback, and glyph protocol by default.
        check_result(
            ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_CLIPBOARD_READ, ptr::null()),
            "terminal_set(CLIPBOARD_READ=NULL)",
        )?;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_TITLE_REPORT,
                (&raw const disabled).cast::<c_void>(),
            ),
            "terminal_set(TITLE_REPORT=false)",
        )?;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_XT_CHECKSUM_REPORT,
                (&raw const disabled).cast::<c_void>(),
            ),
            "terminal_set(XT_CHECKSUM_REPORT=false)",
        )?;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_GLYPH_PROTOCOL,
                (&raw const disabled).cast::<c_void>(),
            ),
            "terminal_set(GLYPH_PROTOCOL=false)",
        )?;
        // Enable Mode 2027 (Unicode grapheme clustering) by default and across resets so
        // emoji/VS16/ZWJ clusters in modern shell prompts stay width-aligned.
        let grapheme_cluster_default = GhosttyTerminalModeConfig {
            mode: GHOSTTY_MODE_GRAPHEME_CLUSTER,
            value: true,
        };
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_MODE_DEFAULT,
                (&raw const grapheme_cluster_default).cast::<c_void>(),
            ),
            "terminal_set(MODE_DEFAULT=GRAPHEME_CLUSTER)",
        )?;
        // Windows ConPTY maintains its own active screen buffer without scrollback; disable
        // scrollback pull on resize so ConPTY and libghostty-vt agree on active rows.
        #[cfg(windows)]
        check_result(
            ghostty_terminal_set(
                terminal,
                termoth_vt_sys::GHOSTTY_TERMINAL_OPT_RESIZE_PULL_SCROLLBACK,
                (&raw const disabled).cast::<c_void>(),
            ),
            "terminal_set(RESIZE_PULL_SCROLLBACK=false)",
        )?;
    }
    Ok(())
}

fn shrink_scratch_if_oversized(buf: &mut Vec<u8>) {
    if buf.capacity() > SCRATCH_SHRINK_THRESHOLD {
        buf.clear();
        buf.shrink_to(SCRATCH_BASE_CAPACITY);
    }
}

fn shrink_cp_scratch_if_oversized(buf: &mut Vec<u32>) {
    if buf.capacity() > CP_SCRATCH_SHRINK_THRESHOLD {
        buf.clear();
        buf.shrink_to(CP_SCRATCH_BASE_CAPACITY);
    }
}

struct CellAppend<'a> {
    col: u16,
    span: u16,
    text: &'a str,
    style: CellStyle,
    hyperlink: Option<&'a str>,
    semantic: SemanticKind,
    selected: bool,
}

fn append_cell_to_runs(runs: &mut Vec<CellRun>, cell: CellAppend<'_>) {
    // Only cells of one code point and of the same width share a run, so that the columns of
    // every character can be told from the run alone.
    let mut chars = cell.text.chars();
    let cells = match (chars.next(), chars.next(), cell.span) {
        (Some(_), None, 1) => RunCells::Narrow,
        (Some(_), None, _) => RunCells::Wide,
        _ => RunCells::Cluster,
    };
    if let Some(last) = runs.last_mut()
        && cells != RunCells::Cluster
        && last.cells == cells
        && last.start_col.saturating_add(last.cell_span) == cell.col
        && last.style == cell.style
        && last.hyperlink.as_deref() == cell.hyperlink
        && last.semantic == cell.semantic
        && last.selected == cell.selected
    {
        last.text.push_str(cell.text);
        last.cell_span = last.cell_span.saturating_add(cell.span);
        return;
    }

    runs.push(CellRun {
        start_col: cell.col,
        cell_span: cell.span,
        text: cell.text.to_owned(),
        style: cell.style,
        hyperlink: cell.hyperlink.map(str::to_owned),
        semantic: cell.semantic,
        selected: cell.selected,
        cells,
    });
}

/// Keeps a row within its share of the frame limit. Text, colours and styles always stay; past the
/// share, a cell loses its combining marks, then a run its link address.
fn fit_row(runs: &mut [CellRun], rows: u16) {
    let rows = usize::from(rows.max(1));
    let base: usize = runs
        .iter()
        .map(|run| {
            let text = match (run.cells, run.text.chars().next()) {
                (RunCells::Cluster, Some(first)) => first.len_utf8() + MARK_WIRE_BYTES,
                (RunCells::Wide, _) => run.text.len() + MARK_WIRE_BYTES,
                _ => run.text.len(),
            };
            RUN_WIRE_BYTES + text
        })
        .sum();
    let mut spare = (FRAME_ROWS_BYTES / rows)
        .saturating_sub(base)
        .min((FRAME_EXTRA_BYTES / rows).max(MAX_HYPERLINK_URI_BYTES + 3));

    for run in runs.iter_mut() {
        if run.cells != RunCells::Cluster {
            continue;
        }
        let Some(first) = run.text.chars().next() else {
            continue;
        };
        let marks = run.text.len() - first.len_utf8();
        if let Some(left) = spare.checked_sub(marks) {
            spare = left;
        } else {
            run.text.truncate(first.len_utf8());
            run.cells = if run.cell_span == 1 {
                RunCells::Narrow
            } else {
                RunCells::Wide
            };
        }
    }
    for run in runs.iter_mut() {
        let Some(link) = &run.hyperlink else {
            continue;
        };
        // Up to three bytes tell the length of an address.
        if let Some(left) = spare.checked_sub(link.len() + 3) {
            spare = left;
        } else {
            run.hyperlink = None;
        }
    }
}

unsafe fn read_optional_cell_rgb(
    cells: GhosttyRenderStateRowCells,
    key: termoth_vt_sys::GhosttyRenderStateRowCellsData,
) -> Result<Option<RgbColor>, VtError> {
    let mut rgb = GhosttyColorRgb::default();
    // SAFETY: Caller guarantees `cells` is positioned on a cell and `key` yields `GhosttyColorRgb`.
    let res =
        unsafe { ghostty_render_state_row_cells_get(cells, key, (&raw mut rgb).cast::<c_void>()) };
    match res {
        GHOSTTY_SUCCESS => Ok(Some(rgb.into())),
        GHOSTTY_NO_VALUE => Ok(None),
        other => {
            check_result(other, "row_cells_get(COLOR)")?;
            Ok(None)
        }
    }
}

/// The text of the positioned cell. A cell with more than `MAX_CELL_UTF8_BYTES` of it keeps its
/// first character only, so that no output can hold back a frame.
fn read_cell_utf8(
    cells: GhosttyRenderStateRowCells,
    raw_cell: GhosttyCell,
    scratch: &mut Vec<u8>,
) -> Result<&str, VtError> {
    if scratch.len() < 32 {
        scratch.resize(32, 0);
    }
    let mut buf = GhosttyBuffer {
        ptr: scratch.as_mut_ptr(),
        cap: scratch.len(),
        len: 0,
    };
    // SAFETY: `cells` is positioned and `buf` points to `scratch`.
    let res = unsafe {
        ghostty_render_state_row_cells_get(
            cells,
            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
            (&raw mut buf).cast::<c_void>(),
        )
    };
    if res == GHOSTTY_OUT_OF_SPACE {
        if buf.len > MAX_CELL_UTF8_BYTES {
            let mut codepoint: u32 = 0;
            // SAFETY: `raw_cell` is a valid packed `GhosttyCell` and `CODEPOINT` writes a `u32`.
            check_result(
                unsafe {
                    ghostty_cell_get(
                        raw_cell,
                        GHOSTTY_CELL_DATA_CODEPOINT,
                        (&raw mut codepoint).cast::<c_void>(),
                    )
                },
                "cell_get(CODEPOINT)",
            )?;
            let first = char::from_u32(codepoint).unwrap_or(char::REPLACEMENT_CHARACTER);
            return Ok(first.encode_utf8(scratch));
        }
        scratch.resize(buf.len, 0);
        buf.ptr = scratch.as_mut_ptr();
        buf.cap = scratch.len();
        buf.len = 0;
        // SAFETY: `scratch` has been resized to the exact required byte length.
        check_result(
            unsafe {
                ghostty_render_state_row_cells_get(
                    cells,
                    GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
                    (&raw mut buf).cast::<c_void>(),
                )
            },
            "row_cells_get(GRAPHEMES_UTF8 retry)",
        )?;
    } else {
        check_result(res, "row_cells_get(GRAPHEMES_UTF8)")?;
    }

    let valid_len = buf.len.min(scratch.len());
    core::str::from_utf8(&scratch[..valid_len]).map_err(|_| VtError::InvalidValue {
        context: "row_cells_get(GRAPHEMES_UTF8 utf8)",
    })
}

fn read_grid_ref_hyperlink<'a>(
    grid_ref: &GhosttyGridRef,
    scratch: &'a mut Vec<u8>,
) -> Result<Option<Cow<'a, str>>, VtError> {
    let mut needed: usize = 0;
    // SAFETY: `grid_ref` is valid for this query; NULL buffer with 0 len queries required size.
    let res =
        unsafe { ghostty_grid_ref_hyperlink_uri(grid_ref, ptr::null_mut(), 0, &raw mut needed) };
    if res == GHOSTTY_SUCCESS && needed == 0 {
        return Ok(None);
    }
    if res != GHOSTTY_OUT_OF_SPACE {
        check_result(res, "grid_ref_hyperlink_uri(size)")?;
    }
    if needed > MAX_HYPERLINK_URI_BYTES {
        tracing::warn!(
            needed,
            limit = MAX_HYPERLINK_URI_BYTES,
            "skipping oversized OSC 8 hyperlink URI"
        );
        return Ok(None);
    }

    scratch.resize(needed, 0);
    let mut written: usize = 0;
    // SAFETY: `scratch` has exact capacity `needed`.
    check_result(
        unsafe {
            ghostty_grid_ref_hyperlink_uri(
                grid_ref,
                scratch.as_mut_ptr(),
                scratch.len(),
                &raw mut written,
            )
        },
        "grid_ref_hyperlink_uri",
    )?;
    let bytes = &scratch[..written.min(scratch.len())];
    Ok(Some(String::from_utf8_lossy(bytes)))
}

pub(crate) fn read_grid_ref_grapheme_string(
    grid_ref: &GhosttyGridRef,
    cp_buf: &mut Vec<u32>,
) -> Result<String, VtError> {
    if cp_buf.len() < 8 {
        cp_buf.resize(8, 0);
    }
    let mut written: usize = 0;
    // SAFETY: `grid_ref` is valid; `cp_buf` holds `cp_buf.len()` `u32` slots.
    let res = unsafe {
        ghostty_grid_ref_graphemes(
            grid_ref,
            cp_buf.as_mut_ptr(),
            cp_buf.len(),
            &raw mut written,
        )
    };
    if res == GHOSTTY_OUT_OF_SPACE {
        if written > MAX_CELL_GRAPHEME_CODEPOINTS {
            return Err(VtError::LimitExceeded {
                context: "grid_ref_graphemes",
            });
        }
        cp_buf.resize(written, 0);
        // SAFETY: `cp_buf` has been resized to `written`.
        check_result(
            unsafe {
                ghostty_grid_ref_graphemes(
                    grid_ref,
                    cp_buf.as_mut_ptr(),
                    cp_buf.len(),
                    &raw mut written,
                )
            },
            "grid_ref_graphemes(retry)",
        )?;
    } else {
        check_result(res, "grid_ref_graphemes")?;
    }

    let count = written.min(cp_buf.len());
    let mut s = String::with_capacity(count);
    for &cp in &cp_buf[..count] {
        if let Some(ch) = char::from_u32(cp) {
            s.push(ch);
        }
    }
    shrink_cp_scratch_if_oversized(cp_buf);
    Ok(s)
}

fn resolve_style_color(
    color: GhosttyStyleColor,
    palette: &[GhosttyColorRgb; 256],
) -> Option<RgbColor> {
    match c_int::from(color.tag) {
        GHOSTTY_STYLE_COLOR_NONE => None,
        // SAFETY: `tag == PALETTE` guarantees `color.value.palette` is active.
        GHOSTTY_STYLE_COLOR_PALETTE => {
            let idx = unsafe { color.value.palette };
            Some(palette[usize::from(idx)].into())
        }
        // SAFETY: `tag == RGB` guarantees `color.value.rgb` is active.
        GHOSTTY_STYLE_COLOR_RGB => Some(unsafe { color.value.rgb }.into()),
        _ => None,
    }
}

fn resolve_cell_bg(
    raw_cell: GhosttyCell,
    content_tag: GhosttyCellContentTag,
    style_bg: GhosttyStyleColor,
    palette: &[GhosttyColorRgb; 256],
) -> Option<RgbColor> {
    match content_tag {
        GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE => {
            let mut idx: GhosttyColorPaletteIndex = 0;
            // SAFETY: `content_tag == BG_COLOR_PALETTE` guarantees `COLOR_PALETTE` is valid.
            if unsafe {
                ghostty_cell_get(
                    raw_cell,
                    GHOSTTY_CELL_DATA_COLOR_PALETTE,
                    (&raw mut idx).cast::<c_void>(),
                )
            } == GHOSTTY_SUCCESS
            {
                return Some(palette[usize::from(idx)].into());
            }
            None
        }
        GHOSTTY_CELL_CONTENT_BG_COLOR_RGB => {
            let mut rgb = GhosttyColorRgb::default();
            // SAFETY: `content_tag == BG_COLOR_RGB` guarantees `COLOR_RGB` is valid.
            if unsafe {
                ghostty_cell_get(
                    raw_cell,
                    GHOSTTY_CELL_DATA_COLOR_RGB,
                    (&raw mut rgb).cast::<c_void>(),
                )
            } == GHOSTTY_SUCCESS
            {
                return Some(rgb.into());
            }
            None
        }
        _ => resolve_style_color(style_bg, palette),
    }
}

fn build_cell_style(
    raw: GhosttyStyle,
    fg: Option<RgbColor>,
    bg: Option<RgbColor>,
    palette: &[GhosttyColorRgb; 256],
) -> CellStyle {
    let underline = match ghostty_style_underline(raw) {
        GHOSTTY_SGR_UNDERLINE_NONE => UnderlineStyle::None,
        GHOSTTY_SGR_UNDERLINE_SINGLE => UnderlineStyle::Single,
        GHOSTTY_SGR_UNDERLINE_DOUBLE => UnderlineStyle::Double,
        GHOSTTY_SGR_UNDERLINE_CURLY => UnderlineStyle::Curly,
        GHOSTTY_SGR_UNDERLINE_DOTTED => UnderlineStyle::Dotted,
        GHOSTTY_SGR_UNDERLINE_DASHED => UnderlineStyle::Dashed,
        _ => UnderlineStyle::Single,
    };

    CellStyle {
        fg,
        bg,
        underline_color: resolve_style_color(raw.underline_color, palette),
        bold: (raw.flags & GHOSTTY_STYLE_FLAG_BOLD) != 0,
        italic: (raw.flags & GHOSTTY_STYLE_FLAG_ITALIC) != 0,
        faint: (raw.flags & GHOSTTY_STYLE_FLAG_FAINT) != 0,
        blink: (raw.flags & GHOSTTY_STYLE_FLAG_BLINK) != 0,
        inverse: (raw.flags & GHOSTTY_STYLE_FLAG_INVERSE) != 0,
        invisible: (raw.flags & GHOSTTY_STYLE_FLAG_INVISIBLE) != 0,
        strikethrough: (raw.flags & GHOSTTY_STYLE_FLAG_STRIKETHROUGH) != 0,
        overline: (raw.flags & GHOSTTY_STYLE_FLAG_OVERLINE) != 0,
        underline,
    }
}

fn map_semantic_kind(raw: GhosttyCellSemanticContent) -> SemanticKind {
    match raw {
        GHOSTTY_CELL_SEMANTIC_OUTPUT => SemanticKind::Output,
        GHOSTTY_CELL_SEMANTIC_INPUT => SemanticKind::Input,
        GHOSTTY_CELL_SEMANTIC_PROMPT => SemanticKind::Prompt,
        _ => SemanticKind::Output,
    }
}

fn map_cursor_style(raw: GhosttyCursorStyle) -> CursorStyle {
    match raw {
        GHOSTTY_CURSOR_STYLE_BAR => CursorStyle::Bar,
        GHOSTTY_CURSOR_STYLE_BLOCK => CursorStyle::Block,
        GHOSTTY_CURSOR_STYLE_UNDERLINE => CursorStyle::Underline,
        GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW => CursorStyle::BlockHollow,
        _ => CursorStyle::Block,
    }
}
