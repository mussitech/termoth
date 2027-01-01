use std::collections::{BTreeMap, BTreeSet};

use termoth_vt::{
    CellRun, CursorSnapshot, CursorStyle, DirtyRow, KeyEncoder, KeyEventInput, KeyModeState,
    KittyDelta, KittyImageData, KittyImageFormat, KittyPlacement, RenderColors, RenderDirtyKind,
    RenderFrameDelta, ScrollPosition, SemanticKind, SemanticPromptKind, VtError,
};
use thiserror::Error;

/// Maximum RGBA texture memory budget retained per viewport's Kitty image cache (256 MiB).
pub const MAX_UI_KITTY_VRAM_BYTES: usize = 256 * 1024 * 1024;

/// Maximum pixel width or height accepted for a single Kitty image (matches `termoth-vt`).
pub const MAX_UI_KITTY_DIM: u32 = 8192;

/// Maximum number of decoded Kitty images retained in a single viewport cache.
pub const MAX_UI_KITTY_IMAGES: usize = 1024;

/// Maximum number of visible Kitty placements retained in a single viewport.
pub const MAX_UI_KITTY_PLACEMENTS: usize = 2048;

/// Maximum visible viewport columns accepted by [`TerminalViewport`].
pub const MAX_VIEWPORT_COLS: u16 = 1024;

/// Maximum visible viewport rows accepted by [`TerminalViewport`].
pub const MAX_VIEWPORT_ROWS: u16 = 512;

/// Maximum total UTF-8 text + hyperlink bytes retained across a viewport's `grid_rows` (16 MiB).
pub const MAX_VIEWPORT_TEXT_BYTES: usize = 16 * 1024 * 1024;

/// Exit codes remembered for command blocks scrolled out of view.
const MAX_REMEMBERED_EXIT_CODES: usize = 512;

/// Errors returned by [`TerminalViewport`] operations.
#[derive(Debug, Error)]
pub enum ViewportError {
    /// Underlying `libghostty-vt` key encoder initialization or encoding failure.
    #[error("key encoder error: {0}")]
    KeyEncoder(#[from] VtError),
    /// Viewport dimensions are zero or exceed the configured sanity caps.
    #[error(
        "invalid viewport dimensions {cols}x{rows} (allowed: 1..={MAX_VIEWPORT_COLS} cols, 1..={MAX_VIEWPORT_ROWS} rows)"
    )]
    InvalidDimensions { cols: u16, rows: u16 },
}

fn validate_dimensions(cols: u16, rows: u16) -> Result<(), ViewportError> {
    if cols == 0 || rows == 0 || cols > MAX_VIEWPORT_COLS || rows > MAX_VIEWPORT_ROWS {
        return Err(ViewportError::InvalidDimensions { cols, rows });
    }
    Ok(())
}

fn run_retained_bytes(run: &CellRun) -> usize {
    run.text
        .len()
        .saturating_add(run.hyperlink.as_ref().map_or(0, String::len))
}

/// Owned snapshot of a single visible row inside [`TerminalViewport`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ViewportRow {
    pub row_id: [u64; 2],
    pub soft_wrapped: bool,
    pub wrap_continuation: bool,
    pub semantic_prompt: Option<SemanticPromptKind>,
    pub runs: Vec<CellRun>,
}

impl ViewportRow {
    /// Constructs an empty default row.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Reconstructs the row's visible text by concatenating all cell runs.
    #[must_use]
    pub fn text(&self) -> String {
        let cap: usize = self
            .runs
            .iter()
            .fold(0usize, |acc, r| acc.saturating_add(r.text.len()));
        let mut out = String::with_capacity(cap);
        for run in &self.runs {
            out.push_str(&run.text);
        }
        out
    }

    /// Reconstructs the row's visible text with trailing ASCII spaces stripped.
    #[must_use]
    pub fn trimmed_text(&self) -> String {
        self.text().trim_end_matches(' ').to_owned()
    }

    /// Returns `true` if this row contains any non-blank visible text.
    #[must_use]
    pub fn has_visible_content(&self) -> bool {
        self.runs
            .iter()
            .any(|run| run.text.bytes().any(|b| b != b' '))
    }

    fn retained_bytes(&self) -> usize {
        self.runs.iter().fold(0usize, |acc, run| {
            acc.saturating_add(run_retained_bytes(run))
        })
    }

    fn from_dirty_bounded(dirty: &DirtyRow, budget: usize) -> (Self, usize) {
        let mut used: usize = 0;
        let max_runs = dirty.runs.len().min(usize::from(MAX_VIEWPORT_COLS));
        let mut runs = Vec::with_capacity(max_runs);

        for run in dirty.runs.iter().take(max_runs) {
            let remaining = budget.saturating_sub(used);
            let text_len = run.text.len();
            let link_len = run.hyperlink.as_ref().map_or(0, String::len);
            let run_total = text_len.saturating_add(link_len);

            if run_total <= remaining {
                runs.push(run.clone());
                used = used.saturating_add(run_total);
                continue;
            }

            if text_len <= remaining {
                // Retain visible text and drop hyperlink rather than keeping a truncated URI.
                let mut trimmed = run.clone();
                trimmed.hyperlink = None;
                runs.push(trimmed);
                used = used.saturating_add(text_len);
                continue;
            }

            if remaining > 0 {
                let cut = run.text.floor_char_boundary(remaining);
                if cut > 0 {
                    let mut trimmed = run.clone();
                    trimmed.text.truncate(cut);
                    trimmed.hyperlink = None;
                    runs.push(trimmed);
                    used = used.saturating_add(cut);
                }
            }
            break;
        }

        (
            Self {
                row_id: dirty.row_id,
                soft_wrapped: dirty.soft_wrapped,
                wrap_continuation: dirty.wrap_continuation,
                semantic_prompt: dirty.semantic_prompt,
                runs,
            },
            used,
        )
    }
}

/// Active cursor state mirrored for painting in the viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ViewportCursor {
    pub row: u16,
    pub col: u16,
    pub in_viewport: bool,
    pub visible: bool,
    pub blinking: bool,
    pub wide_tail: bool,
    pub password_input: bool,
    pub shape: CursorStyle,
}

impl ViewportCursor {
    fn from_snapshot(snapshot: CursorSnapshot, cols: u16, rows: u16) -> Self {
        let (row, col, in_viewport) = match snapshot.pos {
            Some(pos) if pos.row < rows && pos.col < cols => (pos.row, pos.col, true),
            _ => (0, 0, false),
        };
        Self {
            row,
            col,
            in_viewport,
            visible: snapshot.visible && in_viewport,
            blinking: snapshot.blinking,
            wide_tail: snapshot.wide_tail,
            password_input: snapshot.password_input,
            shape: snapshot.style,
        }
    }
}

/// Visible OSC 133 semantic command block span used to render flat `2px` left rails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBlockMarker {
    /// First visible viewport row belonging to this block (inclusive).
    pub start_row: u16,
    /// Last visible viewport row belonging to this block (inclusive).
    pub end_row: u16,
    /// Prompt kind that opened this command block.
    pub prompt_kind: SemanticPromptKind,
    /// Whether any visible row in this block contains shell input cells.
    pub has_input: bool,
    /// Whether any visible row in this block contains command output cells.
    pub has_output: bool,
    /// Optional exit code attached from OSC 133;D.
    pub exit_code: Option<i32>,
}

/// Owned decoded Kitty RGBA8 image cached in the UI viewport mirror.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedKittyImage {
    pub image_id: u32,
    pub image_number: u32,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub source_format: KittyImageFormat,
    pub rgba_pixels: Vec<u8>,
    pub last_used_tick: u64,
}

impl CachedKittyImage {
    /// Exact decoded RGBA byte footprint of this cached image.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.rgba_pixels.len()
    }
}

/// Thin UI-side mirror of a single terminal pane's visible viewport.
///
/// Keeps zero scrollback history (which remains owned by the daemon/VT pane),
/// applies incremental [`RenderFrameDelta`] frames, bounds cached Kitty RGBA
/// payloads via strict O(log N) LRU eviction (default `256 MiB`, with
/// [`Self::evict_all_images`] for zero-GPU hidden panes), and owns a stateless
/// [`KeyEncoder`] for 0-RTT local keystroke encoding.
#[derive(Debug)]
pub struct TerminalViewport {
    cols: u16,
    rows: u16,
    grid_rows: Vec<ViewportRow>,
    retained_text_bytes: usize,
    cursor: ViewportCursor,
    colors: RenderColors,
    key_mode_state: KeyModeState,
    alt_screen: bool,
    synchronized_output: bool,
    command_blocks: Vec<CommandBlockMarker>,
    /// By the id of a block's prompt row, with its text: a reused id never gets another's code.
    exit_codes: BTreeMap<[u64; 2], (String, i32)>,
    scroll: Option<ScrollPosition>,
    kitty_cache: BTreeMap<u32, CachedKittyImage>,
    kitty_lru: BTreeSet<(u64, u32)>,
    kitty_cached_bytes: usize,
    kitty_max_bytes: usize,
    kitty_lru_tick: u64,
    kitty_placements: Vec<KittyPlacement>,
    kitty_storage_generation: u64,
    kitty_placements_generation: u64,
    kitty_needs_resync: bool,
    key_encoder: KeyEncoder,
}

impl TerminalViewport {
    /// Creates a new viewport mirror with the default `256 MiB` Kitty RGBA cache budget.
    pub fn new(cols: u16, rows: u16) -> Result<Self, ViewportError> {
        Self::with_kitty_budget(cols, rows, MAX_UI_KITTY_VRAM_BYTES)
    }

    /// Creates a new viewport mirror with an explicit Kitty RGBA cache byte budget.
    pub fn with_kitty_budget(
        cols: u16,
        rows: u16,
        kitty_max_bytes: usize,
    ) -> Result<Self, ViewportError> {
        validate_dimensions(cols, rows)?;
        let mut key_encoder = KeyEncoder::new()?;
        let key_mode_state = KeyModeState::default();
        key_encoder.apply_mode_state(&key_mode_state)?;
        let row_count = usize::from(rows);
        Ok(Self {
            cols,
            rows,
            grid_rows: vec![ViewportRow::empty(); row_count],
            retained_text_bytes: 0,
            cursor: ViewportCursor::default(),
            colors: RenderColors::default(),
            key_mode_state,
            alt_screen: false,
            synchronized_output: false,
            command_blocks: Vec::new(),
            exit_codes: BTreeMap::new(),
            scroll: None,
            kitty_cache: BTreeMap::new(),
            kitty_lru: BTreeSet::new(),
            kitty_cached_bytes: 0,
            kitty_max_bytes,
            kitty_lru_tick: 0,
            kitty_placements: Vec::new(),
            kitty_storage_generation: 0,
            kitty_placements_generation: 0,
            kitty_needs_resync: false,
            key_encoder,
        })
    }

    /// Current viewport column count.
    #[must_use]
    pub const fn cols(&self) -> u16 {
        self.cols
    }

    /// Current viewport row count.
    #[must_use]
    pub const fn rows(&self) -> u16 {
        self.rows
    }

    /// Owned visible viewport rows (`len == rows`).
    #[must_use]
    pub fn grid_rows(&self) -> &[ViewportRow] {
        &self.grid_rows
    }

    /// Total UTF-8 text and hyperlink bytes currently retained across `grid_rows`.
    #[must_use]
    pub const fn retained_text_bytes(&self) -> usize {
        self.retained_text_bytes
    }

    /// Returns a single visible row by 0-based viewport row index.
    #[must_use]
    pub fn row(&self, row_index: u16) -> Option<&ViewportRow> {
        self.grid_rows.get(usize::from(row_index))
    }

    /// Active mirrored cursor state.
    #[must_use]
    pub const fn cursor(&self) -> ViewportCursor {
        self.cursor
    }

    /// Active default terminal foreground/background/cursor colors from the latest frame.
    #[must_use]
    pub const fn colors(&self) -> RenderColors {
        self.colors
    }

    /// Current keyboard and input mode snapshot synced into the local [`KeyEncoder`].
    #[must_use]
    pub const fn key_mode_state(&self) -> KeyModeState {
        self.key_mode_state
    }

    /// Whether the alternate screen buffer is active.
    #[must_use]
    pub const fn alt_screen(&self) -> bool {
        self.alt_screen
    }

    /// Whether DEC 2026 synchronized output hold is currently active.
    #[must_use]
    pub const fn synchronized_output(&self) -> bool {
        self.synchronized_output
    }

    /// Visible OSC 133 semantic command block markers derived from the active viewport rows.
    #[must_use]
    pub fn command_blocks(&self) -> &[CommandBlockMarker] {
        &self.command_blocks
    }

    /// Where the viewport sits in the history; `None` from a daemon too old to scroll.
    #[must_use]
    pub const fn scroll(&self) -> Option<ScrollPosition> {
        self.scroll
    }

    /// Whether the view is above the newest row.
    #[must_use]
    pub fn scrolled_back(&self) -> bool {
        self.scroll
            .is_some_and(|scroll| scroll.offset_from_bottom > 0)
    }

    /// Visible Kitty graphics placements sorted by `(layer, z_index)`.
    #[must_use]
    pub fn kitty_placements(&self) -> &[KittyPlacement] {
        &self.kitty_placements
    }

    /// Looks up a cached decoded Kitty RGBA image by `image_id`.
    #[must_use]
    pub fn cached_kitty_image(&self, image_id: u32) -> Option<&CachedKittyImage> {
        self.kitty_cache.get(&image_id)
    }

    /// Number of Kitty RGBA images currently retained in this viewport cache.
    #[must_use]
    pub fn cached_kitty_image_count(&self) -> usize {
        self.kitty_cache.len()
    }

    /// Total decoded RGBA bytes currently retained in this viewport's Kitty image cache.
    #[must_use]
    pub const fn cached_kitty_bytes(&self) -> usize {
        self.kitty_cached_bytes
    }

    /// Configured maximum RGBA byte budget for this viewport's Kitty image cache.
    #[must_use]
    pub const fn kitty_vram_budget_bytes(&self) -> usize {
        self.kitty_max_bytes
    }

    /// Last applied Kitty graphics storage generation counter.
    #[must_use]
    pub const fn kitty_storage_generation(&self) -> u64 {
        self.kitty_storage_generation
    }

    /// Last applied Kitty graphics placements generation counter.
    #[must_use]
    pub const fn kitty_placements_generation(&self) -> u64 {
        self.kitty_placements_generation
    }

    /// Returns `true` after [`Self::evict_all_images`] until a full Kitty graphics resync is applied.
    #[must_use]
    pub const fn needs_kitty_resync(&self) -> bool {
        self.kitty_needs_resync
    }

    /// Applies an incremental [`RenderFrameDelta`] produced by `termoth-vt`:
    /// - validates viewport bounds and syncs changed [`KeyModeState`] before mutating state,
    /// - resizes the owned row grid when `delta.cols` or `delta.rows` changes,
    /// - clears stale rows on [`RenderDirtyKind::Full`],
    /// - deduplicates and patches dirty rows in-bounds within [`MAX_VIEWPORT_TEXT_BYTES`],
    /// - updates cursor, colors, alt-screen, synchronized output, and OSC 133 command blocks,
    /// - updates Kitty placements and evicts unreferenced/LRU images within budget.
    pub fn apply_delta(&mut self, delta: &RenderFrameDelta) -> Result<(), ViewportError> {
        let mut next_modes = self.key_mode_state;
        next_modes.synchronized_output = delta.synchronized_output;
        self.apply_delta_inner(delta, next_modes)
    }

    /// Applies a [`RenderFrameDelta`] together with an updated [`KeyModeState`] snapshot.
    pub fn apply_delta_with_modes(
        &mut self,
        delta: &RenderFrameDelta,
        modes: KeyModeState,
    ) -> Result<(), ViewportError> {
        let mut next_modes = modes;
        next_modes.synchronized_output = delta.synchronized_output;
        self.apply_delta_inner(delta, next_modes)
    }

    /// Synchronizes keyboard and input mode flags directly into the local 0-RTT [`KeyEncoder`].
    pub fn sync_key_modes(&mut self, modes: KeyModeState) -> Result<(), ViewportError> {
        if modes != self.key_mode_state {
            self.key_encoder.apply_mode_state(&modes)?;
            self.key_mode_state = modes;
        }
        Ok(())
    }

    /// Encodes a local UI keyboard event into VT/Kitty bytes at 0-RTT using the synced [`KeyEncoder`].
    pub fn encode_key(&mut self, input: &KeyEventInput<'_>) -> Result<Vec<u8>, ViewportError> {
        Ok(self.key_encoder.encode(input)?)
    }

    /// Attaches an OSC 133;D exit code to the latest visible command block, if any. Scrolled
    /// back, the latest command is not the one on screen, so the code is not shown at all.
    pub fn set_latest_command_exit_code(&mut self, exit_code: Option<i32>) {
        if self.scrolled_back() {
            return;
        }
        let Some(last) = self.command_blocks.last_mut() else {
            return;
        };
        last.exit_code = exit_code;
        let Some(row) = self.grid_rows.get(usize::from(last.start_row)) else {
            return;
        };
        if row.row_id == [0, 0] {
            return;
        }
        match exit_code {
            Some(code) => {
                self.exit_codes
                    .insert(row.row_id, (row.trimmed_text(), code));
                if self.exit_codes.len() > MAX_REMEMBERED_EXIT_CODES {
                    self.exit_codes.pop_first();
                }
            }
            None => {
                self.exit_codes.remove(&row.row_id);
            }
        }
    }

    /// Immediately drops all cached Kitty RGBA images and visible placements, bringing
    /// cached VRAM byte usage to `0` for zero-GPU hidden tabs and background panes, and
    /// marks the viewport as needing a full Kitty graphics resync when shown again.
    pub fn evict_all_images(&mut self) {
        self.kitty_cache.clear();
        self.kitty_lru.clear();
        self.kitty_cached_bytes = 0;
        self.kitty_placements.clear();
        self.kitty_storage_generation = 0;
        self.kitty_placements_generation = 0;
        self.kitty_needs_resync = true;
    }

    /// Applies a full Kitty graphics resync snapshot (e.g. after [`Self::evict_all_images`]
    /// when a hidden pane becomes visible again) and clears [`Self::needs_kitty_resync`].
    pub fn apply_kitty_resync(&mut self, kitty: &KittyDelta) {
        self.apply_kitty_state(kitty, true);
    }

    fn apply_delta_inner(
        &mut self,
        delta: &RenderFrameDelta,
        next_modes: KeyModeState,
    ) -> Result<(), ViewportError> {
        // 1. Perform all fallible validation and FFI mode updates BEFORE mutating any state.
        validate_dimensions(delta.cols, delta.rows)?;
        if next_modes != self.key_mode_state {
            self.key_encoder.apply_mode_state(&next_modes)?;
        }

        // 2. Commit validated updates atomically (infallible below this line).
        self.key_mode_state = next_modes;

        let resized = delta.cols != self.cols || delta.rows != self.rows;
        let prev_alt_screen = self.alt_screen;
        let cleared_grid = delta.dirty == RenderDirtyKind::Full || resized;

        // Less history than before means it was erased or reflowed: row ids may come again.
        let history_shrank = self
            .scroll
            .zip(delta.scroll)
            .is_some_and(|(before, now)| now.total_rows < before.total_rows);
        if resized || history_shrank {
            self.exit_codes.clear();
        }
        self.scroll = delta.scroll;

        if resized {
            self.cols = delta.cols;
            self.rows = delta.rows;
            let new_len = usize::from(delta.rows);
            let prev_cap = self.grid_rows.capacity();
            self.grid_rows.resize_with(new_len, ViewportRow::empty);
            if prev_cap > new_len.saturating_mul(2) {
                self.grid_rows.shrink_to_fit();
            }
        }

        if cleared_grid {
            for row in &mut self.grid_rows {
                *row = ViewportRow::empty();
            }
            self.retained_text_bytes = 0;
        }

        if delta.dirty != RenderDirtyKind::Clean {
            // Deduplicate dirty_rows by viewport_y (keep last occurrence per row) before cloning.
            let row_limit = self.grid_rows.len();
            let mut latest_dirty_by_row: BTreeMap<usize, usize> = BTreeMap::new();
            for (idx, dirty) in delta.dirty_rows.iter().enumerate() {
                if let Ok(row_idx) = usize::try_from(dirty.viewport_y)
                    && row_idx < row_limit
                {
                    latest_dirty_by_row.insert(row_idx, idx);
                }
            }

            for (row_idx, dirty_idx) in latest_dirty_by_row {
                let Some(dirty) = delta.dirty_rows.get(dirty_idx) else {
                    continue;
                };
                let old_bytes = self
                    .grid_rows
                    .get(row_idx)
                    .map_or(0, ViewportRow::retained_bytes);
                let base_bytes = self.retained_text_bytes.saturating_sub(old_bytes);
                let row_budget = MAX_VIEWPORT_TEXT_BYTES.saturating_sub(base_bytes);
                let (new_row, new_bytes) = ViewportRow::from_dirty_bounded(dirty, row_budget);
                if let Some(slot) = self.grid_rows.get_mut(row_idx) {
                    *slot = new_row;
                    self.retained_text_bytes = base_bytes.saturating_add(new_bytes);
                }
            }
        }

        self.cursor = ViewportCursor::from_snapshot(delta.cursor, self.cols, self.rows);
        self.colors = delta.colors;
        self.alt_screen = delta.active_screen_alt;
        self.synchronized_output = delta.synchronized_output;

        if self.alt_screen {
            self.command_blocks.clear();
        } else if resized || delta.dirty != RenderDirtyKind::Clean || prev_alt_screen {
            self.rebuild_command_blocks();
        }

        self.apply_kitty_delta(&delta.kitty);
        Ok(())
    }

    fn apply_kitty_delta(&mut self, kitty: &KittyDelta) {
        if !kitty.changed {
            return;
        }
        self.apply_kitty_state(kitty, false);
    }

    fn apply_kitty_state(&mut self, kitty: &KittyDelta, force_clear_resync: bool) {
        self.kitty_storage_generation = kitty.storage_generation;
        self.kitty_placements_generation = kitty.placements_generation;

        let placement_count = kitty.placements.len().min(MAX_UI_KITTY_PLACEMENTS);
        if kitty.placements.len() > MAX_UI_KITTY_PLACEMENTS {
            tracing::debug!(
                incoming = kitty.placements.len(),
                cap = MAX_UI_KITTY_PLACEMENTS,
                "truncating Kitty placements to viewport cap"
            );
        }
        self.kitty_placements.clear();
        self.kitty_placements
            .extend(kitty.placements.iter().take(placement_count).cloned());

        let referenced_ids: BTreeSet<u32> =
            self.kitty_placements.iter().map(|p| p.image_id).collect();

        // 1. Evict any cached image no longer referenced by any visible placement.
        let unreferenced: Vec<u32> = self
            .kitty_cache
            .keys()
            .copied()
            .filter(|id| !referenced_ids.contains(id))
            .collect();
        for id in unreferenced {
            let _ = self.remove_kitty_image(id);
        }

        // 2. Refresh LRU timestamps for surviving referenced entries in O(log N).
        for id in &referenced_ids {
            if let Some(entry) = self.kitty_cache.get_mut(id) {
                let old_tick = entry.last_used_tick;
                self.kitty_lru_tick = self.kitty_lru_tick.saturating_add(1);
                entry.last_used_tick = self.kitty_lru_tick;
                self.kitty_lru.remove(&(old_tick, *id));
                self.kitty_lru.insert((self.kitty_lru_tick, *id));
            }
        }

        // 3. Insert or replace incoming RGBA images within byte and entry count budgets.
        let mut provided_ids: BTreeSet<u32> = BTreeSet::new();
        for img in &kitty.images {
            if !referenced_ids.contains(&img.image_id) {
                continue;
            }
            provided_ids.insert(img.image_id);
            self.insert_kitty_image(img);
        }

        if force_clear_resync
            || (self.kitty_needs_resync
                && referenced_ids
                    .iter()
                    .all(|id| provided_ids.contains(id) || self.kitty_cache.contains_key(id)))
        {
            self.kitty_needs_resync = false;
        }
    }

    fn remove_kitty_image(&mut self, image_id: u32) -> Option<CachedKittyImage> {
        let removed = self.kitty_cache.remove(&image_id)?;
        self.kitty_lru.remove(&(removed.last_used_tick, image_id));
        self.kitty_cached_bytes = self.kitty_cached_bytes.saturating_sub(removed.byte_len());
        Some(removed)
    }

    fn evict_lru_kitty_image(&mut self) -> bool {
        let Some((_tick, lru_id)) = self.kitty_lru.pop_first() else {
            return false;
        };
        if let Some(evicted) = self.kitty_cache.remove(&lru_id) {
            self.kitty_cached_bytes = self.kitty_cached_bytes.saturating_sub(evicted.byte_len());
            true
        } else {
            false
        }
    }

    fn insert_kitty_image(&mut self, img: &KittyImageData) {
        let incoming_bytes = img.rgba_pixels.len();
        let expected_bytes = usize::try_from(img.width).ok().and_then(|w| {
            usize::try_from(img.height)
                .ok()
                .and_then(|h| w.checked_mul(h))
                .and_then(|n| n.checked_mul(4))
        });

        if img.width == 0
            || img.height == 0
            || img.width > MAX_UI_KITTY_DIM
            || img.height > MAX_UI_KITTY_DIM
            || incoming_bytes == 0
            || expected_bytes != Some(incoming_bytes)
        {
            tracing::debug!(
                image_id = img.image_id,
                width = img.width,
                height = img.height,
                incoming_bytes,
                "skipping Kitty image with invalid dimensions or RGBA buffer length"
            );
            return;
        }

        // Check budget BEFORE removing any existing entry so an oversized replacement
        // never destroys a valid cached image for the same image_id.
        if incoming_bytes > self.kitty_max_bytes {
            tracing::debug!(
                image_id = img.image_id,
                incoming_bytes,
                budget_bytes = self.kitty_max_bytes,
                "skipping Kitty image exceeding viewport VRAM budget"
            );
            return;
        }

        let max_retained_before_insert = self.kitty_max_bytes.saturating_sub(incoming_bytes);

        // Account for the replaced image's bytes and slot before evicting LRU peers.
        let _ = self.remove_kitty_image(img.image_id);

        while self.kitty_cached_bytes > max_retained_before_insert
            || self.kitty_cache.len() >= MAX_UI_KITTY_IMAGES
        {
            if !self.evict_lru_kitty_image() {
                break;
            }
        }

        let Some(next_cached_bytes) = self.kitty_cached_bytes.checked_add(incoming_bytes) else {
            return;
        };
        if next_cached_bytes > self.kitty_max_bytes || self.kitty_cache.len() >= MAX_UI_KITTY_IMAGES
        {
            return;
        }

        self.kitty_lru_tick = self.kitty_lru_tick.saturating_add(1);
        self.kitty_cached_bytes = next_cached_bytes;
        self.kitty_lru.insert((self.kitty_lru_tick, img.image_id));
        self.kitty_cache.insert(
            img.image_id,
            CachedKittyImage {
                image_id: img.image_id,
                image_number: img.image_number,
                generation: img.generation,
                width: img.width,
                height: img.height,
                source_format: img.source_format,
                rgba_pixels: img.rgba_pixels.clone(),
                last_used_tick: self.kitty_lru_tick,
            },
        );
    }

    fn rebuild_command_blocks(&mut self) {
        self.command_blocks.clear();
        if self.alt_screen {
            return;
        }

        let mut active: Option<CommandBlockMarker> = None;
        for (idx, row) in self.grid_rows.iter().enumerate() {
            let Ok(row_u16) = u16::try_from(idx) else {
                break;
            };
            let has_prompt_run = row.runs.iter().any(|r| r.semantic == SemanticKind::Prompt);
            let has_input_run = row.runs.iter().any(|r| r.semantic == SemanticKind::Input);
            let has_output_run = row
                .runs
                .iter()
                .any(|r| r.semantic == SemanticKind::Output && r.text.bytes().any(|b| b != b' '));

            let starts_new_prompt = row.semantic_prompt == Some(SemanticPromptKind::Primary)
                || (row.semantic_prompt.is_none()
                    && has_prompt_run
                    && active.as_ref().is_none_or(|b| b.has_output));

            if starts_new_prompt {
                if let Some(finished) = active.take() {
                    self.command_blocks.push(finished);
                }
                let exit_code = self
                    .exit_codes
                    .get(&row.row_id)
                    .and_then(|(text, code)| (*text == row.trimmed_text()).then_some(*code));
                active = Some(CommandBlockMarker {
                    start_row: row_u16,
                    end_row: row_u16,
                    prompt_kind: SemanticPromptKind::Primary,
                    has_input: has_input_run,
                    has_output: has_output_run,
                    exit_code,
                });
            } else if let Some(block) = active.as_mut()
                && (matches!(
                    row.semantic_prompt,
                    Some(
                        SemanticPromptKind::Continuation
                            | SemanticPromptKind::Right
                            | SemanticPromptKind::Secondary
                    )
                ) || has_prompt_run
                    || has_input_run
                    || has_output_run)
            {
                block.end_row = row_u16;
                block.has_input |= has_input_run;
                block.has_output |= has_output_run;
            }
        }

        if let Some(finished) = active {
            self.command_blocks.push(finished);
        }
    }
}
