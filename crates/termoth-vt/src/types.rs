use serde::{Deserialize, Serialize};
use termoth_protocol::FindMatch;
use termoth_vt_sys::{GHOSTTY_FORMATTER_EXTRAS_DEFAULT, GhosttyColorRgb};

/// Terminal grid size in cells along with per-cell pixel geometry.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GridSizePx {
    pub cols: u16,
    pub rows: u16,
    pub cell_width_px: u32,
    pub cell_height_px: u32,
}

impl GridSizePx {
    /// Creates a grid size with explicit cell and pixel dimensions.
    #[must_use]
    pub const fn new(cols: u16, rows: u16, cell_width_px: u32, cell_height_px: u32) -> Self {
        Self {
            cols,
            rows,
            cell_width_px,
            cell_height_px,
        }
    }
}

/// Zero-indexed `(col, row)` position within a terminal viewport or active screen.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct GridPos {
    pub col: u16,
    pub row: u16,
}

/// Half-open `[start, end)` range of screen rows (0 = top of scrollback).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct RowRange {
    pub start: u32,
    pub end: u32,
}

impl RowRange {
    /// Creates a half-open row range `[start, end)`.
    #[must_use]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }
}

/// 24-bit RGB color value.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<GhosttyColorRgb> for RgbColor {
    #[inline]
    fn from(c: GhosttyColorRgb) -> Self {
        Self {
            r: c.r,
            g: c.g,
            b: c.b,
        }
    }
}

impl From<RgbColor> for GhosttyColorRgb {
    #[inline]
    fn from(c: RgbColor) -> Self {
        Self {
            r: c.r,
            g: c.g,
            b: c.b,
        }
    }
}

/// Cell underline decoration style.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum UnderlineStyle {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

/// Fully resolved cell style (colors resolved through the active palette).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct CellStyle {
    pub fg: Option<RgbColor>,
    pub bg: Option<RgbColor>,
    pub underline_color: Option<RgbColor>,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub blink: bool,
    pub inverse: bool,
    pub invisible: bool,
    pub strikethrough: bool,
    pub overline: bool,
    pub underline: UnderlineStyle,
}

/// Semantic role of a terminal cell or zone (OSC 133).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SemanticKind {
    #[default]
    Output,
    Input,
    Prompt,
}

/// Which kind of shell prompt was reported by OSC 133.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SemanticPromptKind {
    #[default]
    Primary,
    Right,
    Continuation,
    Secondary,
}

/// Lifecycle step of a shell integration event (OSC 133).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SemanticEventKind {
    PromptStart,
    InputStart,
    OutputStart,
    CommandEnd,
}

/// Contiguous run of cells sharing identical style, hyperlink, selection, and semantic kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellRun {
    pub start_col: u16,
    pub cell_span: u16,
    pub text: String,
    pub style: CellStyle,
    pub hyperlink: Option<String>,
    pub semantic: SemanticKind,
    pub selected: bool,
    /// Not part of the run's own encoding, which older peers read: the daemon sends it after the
    /// frame.
    #[serde(skip)]
    pub cells: RunCells,
}

/// How the text of a [`CellRun`] divides into the cells of the grid.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RunCells {
    /// Not told: an older daemon sends only the columns of the whole run.
    #[default]
    Unmarked,
    /// A cell of one column for each code point.
    Narrow,
    /// A cell of two columns for each code point.
    Wide,
    /// The whole text is one cell.
    Cluster,
}

/// One dirty row captured from the render state during [`crate::VtEngine::render_delta`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirtyRow {
    pub viewport_y: i32,
    pub row_id: [u64; 2],
    pub soft_wrapped: bool,
    pub wrap_continuation: bool,
    pub semantic_prompt: Option<SemanticPromptKind>,
    pub runs: Vec<CellRun>,
}

/// Visual cursor shape.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CursorStyle {
    Bar,
    #[default]
    Block,
    Underline,
    BlockHollow,
}

/// Snapshot of cursor state captured in a render frame.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CursorSnapshot {
    pub pos: Option<GridPos>,
    pub wide_tail: bool,
    pub visible: bool,
    pub blinking: bool,
    pub password_input: bool,
    pub style: CursorStyle,
}

/// Granularity of render-state invalidation.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RenderDirtyKind {
    #[default]
    Clean,
    Partial,
    Full,
}

/// Active default colors for the current frame.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RenderColors {
    pub foreground: RgbColor,
    pub background: RgbColor,
    pub cursor: Option<RgbColor>,
}

/// Where the viewport sits in the history at the moment of a frame.
///
/// The first visible row is `total_rows - rows - offset_from_bottom`, counted from the oldest
/// retained row, where `rows` is the frame's height.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScrollPosition {
    /// Rows between the bottom of the viewport and the newest row; `0` follows the output.
    pub offset_from_bottom: u32,
    /// Retained history rows plus the visible ones.
    pub total_rows: u32,
}

/// The exit code of the command typed at a prompt, by the prompt's first viewport row.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptExitCode {
    pub row: u16,
    pub code: i32,
}

/// Incremental render frame delta produced by [`crate::VtEngine::render_delta`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderFrameDelta {
    pub cols: u16,
    pub rows: u16,
    pub dirty: RenderDirtyKind,
    pub synchronized_output: bool,
    pub active_screen_alt: bool,
    pub cursor: CursorSnapshot,
    pub colors: RenderColors,
    pub dirty_rows: Vec<DirtyRow>,
    pub kitty: KittyDelta,
    /// `None` from a daemon too old to scroll. Not part of this struct's encoding, which older
    /// clients and daemons share: `termoth-daemon` carries it after the frame's bytes.
    #[serde(skip)]
    pub scroll: Option<ScrollPosition>,
    /// Every known exit code of a visible prompt, not only the changed ones. A prompt missing here
    /// has no known result. Travels like `scroll`.
    #[serde(skip)]
    pub exit_codes: Vec<PromptExitCode>,
    /// Where the match selected by the pane's search is in this frame, on rows counted as
    /// `scroll` counts them. Only for who searches. Travels like `scroll`.
    #[serde(skip)]
    pub find: Option<FindMatch>,
}

/// Owned snapshot of one logical screen row (scrollback or active area).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRow {
    pub row_index: u32,
    pub soft_wrapped: bool,
    pub text: String,
    pub runs: Vec<CellRun>,
}

/// Formatter output format.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FormatKind {
    #[default]
    Plain,
    Vt,
    Html,
}

/// Options controlling [`crate::VtEngine::format`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FormatOpts {
    pub format: FormatKind,
    pub unwrap: bool,
    pub trim: bool,
    pub extras: u32,
}

impl Default for FormatOpts {
    fn default() -> Self {
        Self {
            format: FormatKind::Plain,
            unwrap: false,
            trim: true,
            extras: GHOSTTY_FORMATTER_EXTRAS_DEFAULT,
        }
    }
}

/// Semantic zone tracked from OSC 133 shell integration sequences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticZone {
    pub kind: SemanticKind,
    pub start_row: u32,
    pub end_row: u32,
    pub prompt_kind: Option<SemanticPromptKind>,
    pub command: Option<String>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
}

/// Image draw layer relative to terminal cell backgrounds and text.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ImageLayer {
    BelowBackground,
    BelowText,
    AboveText,
}

/// Decoded source pixel format reported by Kitty graphics storage.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KittyImageFormat {
    Rgb,
    Rgba,
    GrayAlpha,
    Gray,
}

/// Owned Kitty graphics image payload normalized to 8-bit RGBA (`width * height * 4` bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KittyImageData {
    pub image_id: u32,
    pub image_number: u32,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub source_format: KittyImageFormat,
    pub rgba_pixels: Vec<u8>,
}

/// Placement category in the render state's Kitty image list.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KittyPlacementKind {
    Virtual,
    Relative,
    Fixed,
}

/// Visible Kitty graphics placement positioned in viewport coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KittyPlacement {
    pub image_id: u32,
    pub placement_id: u32,
    pub image_generation: u64,
    pub layer: ImageLayer,
    pub z_index: i32,
    pub viewport_col: i32,
    pub viewport_row: i32,
    pub grid_cols: u32,
    pub grid_rows: u32,
    pub cell_offset_x: u32,
    pub cell_offset_y: u32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub source_x: u32,
    pub source_y: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub kind: KittyPlacementKind,
}

/// Kitty graphics frame delta synced with render-state and storage generation counters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KittyDelta {
    pub storage_generation: u64,
    pub placements_generation: u64,
    pub changed: bool,
    pub images: Vec<KittyImageData>,
    pub placements: Vec<KittyPlacement>,
}

/// Snapshot of keyboard and input modes needed for 0-RTT local key encoding.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeyModeState {
    pub kitty_flags: u8,
    pub cursor_key_application: bool,
    pub keypad_key_application: bool,
    pub ignore_keypad_with_numlock: bool,
    pub alt_esc_prefix: bool,
    pub backarrow_key_mode: bool,
    pub modify_other_keys_state_2: bool,
    pub bracketed_paste: bool,
    pub focus_events: bool,
    pub mouse_tracking: bool,
    pub synchronized_output: bool,
    pub grapheme_cluster: bool,
}

/// Scrollback compression work mode.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CompressionMode {
    Incremental,
    Full,
}

/// Scheduling status returned by [`crate::VtEngine::compress`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CompressionStatus {
    Unsupported,
    Pending,
    Complete,
}

/// Memory telemetry combining tracked allocator bytes and `GhosttyTerminalMemoryUsage`.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemorySnapshot {
    pub tracked_allocator_bytes: usize,
    pub compression_supported: bool,
    pub primary_pages: u64,
    pub primary_virtual_bytes: u64,
    pub primary_resident_bytes: u64,
    pub primary_compressed_pages: u64,
    pub primary_compressed_bytes: u64,
    pub primary_image_bytes: u64,
    pub alternate_pages: u64,
    pub alternate_virtual_bytes: u64,
    pub alternate_resident_bytes: u64,
    pub alternate_compressed_pages: u64,
    pub alternate_compressed_bytes: u64,
    pub alternate_image_bytes: u64,
}

/// Build optimization level reported by `ghostty_build_info()`.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OptimizeMode {
    Debug,
    ReleaseSafe,
    ReleaseSmall,
    ReleaseFast,
    Unknown(i32),
}

/// Runtime capabilities verified from `ghostty_build_info()` and `ghostty_version()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VtCapabilities {
    pub version: String,
    pub major: usize,
    pub minor: usize,
    pub patch: usize,
    pub optimize: OptimizeMode,
    pub simd: bool,
    pub kitty_graphics: bool,
    pub tmux_control_mode: bool,
    pub snapshot: bool,
    pub formatter: bool,
    pub selection: bool,
    pub search: bool,
    pub render_state: bool,
    pub input_encode: bool,
    pub color: bool,
    pub grid_introspection: bool,
    pub glyph_protocol: bool,
}

/// Progress indicator state (OSC 9;4).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProgressState {
    Remove,
    Set,
    Error,
    Indeterminate,
    Pause,
}

/// Normalized clipboard destination (OSC 52 / OSC 5522 / OSC 1337 Copy).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClipboardLocation {
    Standard,
    Selection,
    Primary,
}

/// One MIME-typed representation in a clipboard write effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardEntry {
    pub mime: String,
    pub data: Vec<u8>,
}

/// Program status state (OSC 7501).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProgramStatusState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    Clear,
}

/// Kind of user action requested when a program is blocked (OSC 7501).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProgramStatusKind {
    None,
    Permission,
    Question,
    Auth,
}

/// Side effect emitted by the terminal while processing VT bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VtEffect {
    WritePty(Vec<u8>),
    Bell,
    TitleChanged(String),
    PwdChanged(String),
    DesktopNotification {
        title: String,
        body: String,
    },
    ProgressReport {
        state: ProgressState,
        progress: Option<u8>,
    },
    RenderHold {
        held: bool,
    },
    SemanticPrompt {
        kind: SemanticEventKind,
        prompt_kind: SemanticPromptKind,
        exit_code: Option<i32>,
        command: Option<String>,
        error: Option<String>,
    },
    ProgramStatus {
        state: ProgramStatusState,
        kind: ProgramStatusKind,
        progress: Option<u8>,
        id: String,
        app: String,
        title: String,
        message: String,
    },
    ClipboardWrite {
        location: ClipboardLocation,
        entries: Vec<ClipboardEntry>,
        name: String,
        granted: bool,
    },
    ResizeWindowRequest {
        rows: u16,
        columns: u16,
    },
    Reset,
}

/// Summary returned by [`crate::VtEngine::feed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedReport {
    pub bytes_consumed: usize,
    pub effects: Vec<VtEffect>,
    pub synchronized_output: bool,
    pub vt_ground: bool,
    pub processing_error: bool,
}
