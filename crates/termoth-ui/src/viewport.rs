use std::collections::{BTreeMap, BTreeSet};

use termoth_vt::{
    CellRun, CursorSnapshot, CursorStyle, DirtyRow, KeyEncoder, KeyEventInput, KeyModeState,
    KittyDelta, KittyImageData, KittyImageFormat, KittyPlacement, RenderColors, RenderDirtyKind,
    RenderFrameDelta, SemanticKind, SemanticPromptKind, VtError,
};
use thiserror::Error;

/// Maximum RGBA texture memory budget retained per viewport's Kitty image cache (256 MiB).
pub const MAX_UI_KITTY_VRAM_BYTES: usize = 256 * 1024 * 1024;

/// Errors returned by [`TerminalViewport`] operations.
#[derive(Debug, Error)]
pub enum ViewportError {
    /// Underlying `libghostty-vt` key encoder initialization or encoding failure.
    #[error("key encoder error: {0}")]
    KeyEncoder(#[from] VtError),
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
        let cap: usize = self.runs.iter().map(|r| r.text.len()).sum();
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

    fn from_dirty(dirty: &DirtyRow) -> Self {
        Self {
            row_id: dirty.row_id,
            soft_wrapped: dirty.soft_wrapped,
            wrap_continuation: dirty.wrap_continuation,
            semantic_prompt: dirty.semantic_prompt,
            runs: dirty.runs.clone(),
        }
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
    fn from_snapshot(snapshot: CursorSnapshot) -> Self {
        let (row, col, in_viewport) = match snapshot.pos {
            Some(pos) => (pos.row, pos.col, true),
            None => (0, 0, false),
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
/// payloads via strict LRU eviction (default `256 MiB`, with [`Self::evict_all_images`]
/// for zero-GPU hidden panes), and owns a stateless [`KeyEncoder`] for 0-RTT local
/// keystroke encoding.
#[derive(Debug)]
pub struct TerminalViewport {
    cols: u16,
    rows: u16,
    grid_rows: Vec<ViewportRow>,
    cursor: ViewportCursor,
    colors: RenderColors,
    key_mode_state: KeyModeState,
    alt_screen: bool,
    synchronized_output: bool,
    command_blocks: Vec<CommandBlockMarker>,
    kitty_cache: BTreeMap<u32, CachedKittyImage>,
    kitty_cached_bytes: usize,
    kitty_max_bytes: usize,
    kitty_lru_tick: u64,
    kitty_placements: Vec<KittyPlacement>,
    kitty_storage_generation: u64,
    kitty_placements_generation: u64,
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
        let key_encoder = KeyEncoder::new()?;
        let row_count = usize::from(rows);
        Ok(Self {
            cols,
            rows,
            grid_rows: vec![ViewportRow::empty(); row_count],
            cursor: ViewportCursor::default(),
            colors: RenderColors::default(),
            key_mode_state: KeyModeState::default(),
            alt_screen: false,
            synchronized_output: false,
            command_blocks: Vec::new(),
            kitty_cache: BTreeMap::new(),
            kitty_cached_bytes: 0,
            kitty_max_bytes,
            kitty_lru_tick: 0,
            kitty_placements: Vec::new(),
            kitty_storage_generation: 0,
            kitty_placements_generation: 0,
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

    /// Applies an incremental [`RenderFrameDelta`] produced by `termoth-vt`:
    /// - resizes the owned row grid when `delta.cols` or `delta.rows` changes,
    /// - clears stale rows on [`RenderDirtyKind::Full`],
    /// - patches every dirty row in-bounds,
    /// - updates cursor, colors, alt-screen, synchronized output, and OSC 133 command blocks,
    /// - updates Kitty placements and evicts unreferenced/LRU images within budget,
    /// - syncs [`KeyModeState`] into the owned [`KeyEncoder`].
    pub fn apply_delta(&mut self, delta: &RenderFrameDelta) -> Result<(), ViewportError> {
        let resized = delta.cols != self.cols || delta.rows != self.rows;
        if resized {
            self.cols = delta.cols;
            self.rows = delta.rows;
            self.grid_rows
                .resize_with(usize::from(delta.rows), ViewportRow::empty);
        }

        if delta.dirty == RenderDirtyKind::Full || resized {
            for row in &mut self.grid_rows {
                *row = ViewportRow::empty();
            }
        }

        if delta.dirty != RenderDirtyKind::Clean {
            for dirty in &delta.dirty_rows {
                if let Ok(row_idx) = usize::try_from(dirty.viewport_y)
                    && let Some(slot) = self.grid_rows.get_mut(row_idx)
                {
                    *slot = ViewportRow::from_dirty(dirty);
                }
            }
            self.rebuild_command_blocks();
        }

        self.cursor = ViewportCursor::from_snapshot(delta.cursor);
        self.colors = delta.colors;
        self.alt_screen = delta.active_screen_alt;
        self.synchronized_output = delta.synchronized_output;

        self.key_mode_state.synchronized_output = delta.synchronized_output;
        self.key_encoder.apply_mode_state(&self.key_mode_state)?;

        self.apply_kitty_delta(&delta.kitty);
        Ok(())
    }

    /// Applies a [`RenderFrameDelta`] together with an updated [`KeyModeState`] snapshot.
    pub fn apply_delta_with_modes(
        &mut self,
        delta: &RenderFrameDelta,
        modes: KeyModeState,
    ) -> Result<(), ViewportError> {
        self.key_mode_state = modes;
        self.apply_delta(delta)
    }

    /// Synchronizes keyboard and input mode flags directly into the local 0-RTT [`KeyEncoder`].
    pub fn sync_key_modes(&mut self, modes: KeyModeState) -> Result<(), ViewportError> {
        self.key_mode_state = modes;
        self.key_encoder.apply_mode_state(&self.key_mode_state)?;
        Ok(())
    }

    /// Encodes a local UI keyboard event into VT/Kitty bytes at 0-RTT using the synced [`KeyEncoder`].
    pub fn encode_key(&mut self, input: &KeyEventInput<'_>) -> Result<Vec<u8>, ViewportError> {
        Ok(self.key_encoder.encode(input)?)
    }

    /// Attaches an OSC 133;D exit code to the latest visible command block, if any.
    pub fn set_latest_command_exit_code(&mut self, exit_code: Option<i32>) {
        if let Some(last) = self.command_blocks.last_mut() {
            last.exit_code = exit_code;
        }
    }

    /// Immediately drops all cached Kitty RGBA images and visible placements, bringing
    /// cached VRAM byte usage to `0` for zero-GPU hidden tabs and background panes.
    pub fn evict_all_images(&mut self) {
        self.kitty_cache.clear();
        self.kitty_cached_bytes = 0;
        self.kitty_placements.clear();
        self.kitty_storage_generation = 0;
        self.kitty_placements_generation = 0;
    }

    fn apply_kitty_delta(&mut self, kitty: &KittyDelta) {
        if !kitty.changed {
            return;
        }

        self.kitty_storage_generation = kitty.storage_generation;
        self.kitty_placements_generation = kitty.placements_generation;
        self.kitty_placements = kitty.placements.clone();

        let referenced_ids: BTreeSet<u32> = kitty.placements.iter().map(|p| p.image_id).collect();

        // 1. Evict any cached image no longer referenced by any visible placement.
        let unreferenced: Vec<u32> = self
            .kitty_cache
            .keys()
            .copied()
            .filter(|id| !referenced_ids.contains(id))
            .collect();
        for id in unreferenced {
            if let Some(removed) = self.kitty_cache.remove(&id) {
                self.kitty_cached_bytes =
                    self.kitty_cached_bytes.saturating_sub(removed.byte_len());
            }
        }

        // 2. Refresh LRU timestamps for surviving referenced entries.
        for id in &referenced_ids {
            if let Some(entry) = self.kitty_cache.get_mut(id) {
                self.kitty_lru_tick = self.kitty_lru_tick.saturating_add(1);
                entry.last_used_tick = self.kitty_lru_tick;
            }
        }

        // 3. Insert or replace incoming RGBA images while strictly respecting `kitty_max_bytes`.
        for img in &kitty.images {
            if !referenced_ids.contains(&img.image_id) {
                continue;
            }
            self.insert_kitty_image(img);
        }
    }

    fn insert_kitty_image(&mut self, img: &KittyImageData) {
        let incoming_bytes = img.rgba_pixels.len();

        if let Some(previous) = self.kitty_cache.remove(&img.image_id) {
            self.kitty_cached_bytes = self.kitty_cached_bytes.saturating_sub(previous.byte_len());
        }

        if incoming_bytes > self.kitty_max_bytes {
            tracing::warn!(
                image_id = img.image_id,
                incoming_bytes,
                budget_bytes = self.kitty_max_bytes,
                "skipping Kitty image exceeding viewport VRAM budget"
            );
            return;
        }

        while self.kitty_cached_bytes.saturating_add(incoming_bytes) > self.kitty_max_bytes {
            let Some(lru_id) = self
                .kitty_cache
                .values()
                .min_by_key(|entry| (entry.last_used_tick, entry.image_id))
                .map(|entry| entry.image_id)
            else {
                break;
            };
            if let Some(evicted) = self.kitty_cache.remove(&lru_id) {
                self.kitty_cached_bytes =
                    self.kitty_cached_bytes.saturating_sub(evicted.byte_len());
            }
        }

        self.kitty_lru_tick = self.kitty_lru_tick.saturating_add(1);
        self.kitty_cached_bytes = self.kitty_cached_bytes.saturating_add(incoming_bytes);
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

            let starts_new_prompt = matches!(
                row.semantic_prompt,
                Some(
                    SemanticPromptKind::Primary
                        | SemanticPromptKind::Right
                        | SemanticPromptKind::Secondary
                )
            ) || (row.semantic_prompt.is_none()
                && has_prompt_run
                && active.as_ref().is_none_or(|b| b.has_output));

            if starts_new_prompt {
                if let Some(finished) = active.take() {
                    self.command_blocks.push(finished);
                }
                let prompt_kind = row.semantic_prompt.unwrap_or(SemanticPromptKind::Primary);
                active = Some(CommandBlockMarker {
                    start_row: row_u16,
                    end_row: row_u16,
                    prompt_kind,
                    has_input: has_input_run,
                    has_output: has_output_run,
                    exit_code: None,
                });
            } else if let Some(block) = active.as_mut()
                && (row.semantic_prompt == Some(SemanticPromptKind::Continuation)
                    || has_prompt_run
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
