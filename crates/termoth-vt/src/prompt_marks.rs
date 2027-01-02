//! Which exit code belongs to which prompt row.
//!
//! Every prompt is followed by a tracked reference, which the terminal moves with its row through
//! scrolling, reflow and discarded history, and empties when the row is gone.

use crate::types::{PromptExitCode, SemanticEventKind, SemanticPromptKind};
use core::ptr;
use termoth_vt_sys::{
    GHOSTTY_POINT_TAG_ACTIVE, GHOSTTY_POINT_TAG_SCREEN, GHOSTTY_POINT_TAG_VIEWPORT,
    GHOSTTY_SUCCESS, GhosttyGridRef, GhosttyPoint, GhosttyPointCoordinate, GhosttyPointTag,
    GhosttyPointValue, GhosttyTerminal, GhosttyTrackedGridRef, ghostty_terminal_grid_ref,
    ghostty_terminal_grid_ref_track, ghostty_tracked_grid_ref_free, ghostty_tracked_grid_ref_point,
    ghostty_tracked_grid_ref_snapshot,
};

/// Most recent prompts followed. The terminal visits every reference for each row it reflows.
const MAX_PROMPT_MARKS: usize = 256;

/// A row's identity until the next terminal update.
type RowAddress = (*mut core::ffi::c_void, u16);

fn first_cell(tag: GhosttyPointTag, y: u32) -> GhosttyPoint {
    cell(tag, 0, y)
}

fn cell(tag: GhosttyPointTag, x: u16, y: u32) -> GhosttyPoint {
    GhosttyPoint {
        tag,
        value: GhosttyPointValue {
            coordinate: GhosttyPointCoordinate { x, y },
        },
    }
}

/// An owned tracked reference; null when the terminal could not create one.
pub(crate) struct TrackedRow(GhosttyTrackedGridRef);

impl TrackedRow {
    /// # Safety
    /// `terminal` must be live. Allowed inside a terminal callback, which may not write to the
    /// terminal but may read and track it.
    unsafe fn at_active_row(terminal: GhosttyTerminal, y: u16) -> Self {
        // SAFETY: forwarded from the caller.
        unsafe { Self::at(terminal, GHOSTTY_POINT_TAG_ACTIVE, u32::from(y)) }
    }

    /// # Safety
    /// As [`TrackedRow::at_active_row`].
    pub(crate) unsafe fn at(terminal: GhosttyTerminal, tag: GhosttyPointTag, y: u32) -> Self {
        // SAFETY: forwarded from the caller.
        unsafe { Self::at_cell(terminal, tag, 0, y) }
    }

    /// As [`TrackedRow::at`], on the cell in column `x`: the terminal moves it with its text,
    /// also when a new width breaks the lines elsewhere.
    ///
    /// # Safety
    /// As [`TrackedRow::at_active_row`].
    pub(crate) unsafe fn at_cell(
        terminal: GhosttyTerminal,
        tag: GhosttyPointTag,
        x: u16,
        y: u32,
    ) -> Self {
        let mut raw: GhosttyTrackedGridRef = ptr::null_mut();
        let point = cell(tag, x, y);
        // SAFETY: `terminal` is live; on failure `raw` stays or is set to null, which every
        // tracked reference function accepts.
        let _ = unsafe { ghostty_terminal_grid_ref_track(terminal, point, &raw mut raw) };
        Self(raw)
    }

    /// Where the row is now, counted from the oldest retained one; `None` once it is gone.
    pub(crate) fn screen_row(&self) -> Option<u32> {
        self.screen_cell().map(|(_, row)| row)
    }

    /// The column and row where the cell is now, as [`TrackedRow::screen_row`] counts rows.
    pub(crate) fn screen_cell(&self) -> Option<(u16, u32)> {
        let mut at = GhosttyPointCoordinate::default();
        // SAFETY: the handle is owned and not freed.
        let res = unsafe {
            ghostty_tracked_grid_ref_point(self.0, GHOSTTY_POINT_TAG_SCREEN, &raw mut at)
        };
        (res == GHOSTTY_SUCCESS).then_some((at.x, at.y))
    }

    /// `None` once the row was erased or discarded.
    fn address(&self) -> Option<RowAddress> {
        let mut at = GhosttyGridRef::default();
        // SAFETY: the handle is owned and not freed; `at` is only compared, never dereferenced.
        let res = unsafe { ghostty_tracked_grid_ref_snapshot(self.0, &raw mut at) };
        (res == GHOSTTY_SUCCESS).then_some((at.node, at.y))
    }
}

impl Drop for TrackedRow {
    fn drop(&mut self) {
        // SAFETY: exclusively owned handle, freed once, before the allocator it came from. It may
        // outlive its terminal, and may be null.
        unsafe { ghostty_tracked_grid_ref_free(self.0) };
    }
}

struct PromptMark {
    row: TrackedRow,
    /// A command started since this prompt, and has not ended.
    running: bool,
    exit_code: Option<i32>,
}

/// The latest prompts, oldest first. The last one is always the last prompt seen, even when its
/// row is gone, so that the end of its command is never credited to the one before.
#[derive(Default)]
pub(crate) struct PromptMarks(Vec<PromptMark>);

impl PromptMarks {
    /// # Safety
    /// As [`TrackedRow::at_active_row`]; `cursor_y` is the cursor's row in the active area.
    pub(crate) unsafe fn record(
        &mut self,
        terminal: GhosttyTerminal,
        cursor_y: u16,
        kind: SemanticEventKind,
        prompt_kind: SemanticPromptKind,
        exit_code: Option<i32>,
    ) {
        match kind {
            SemanticEventKind::PromptStart if prompt_kind == SemanticPromptKind::Primary => {
                // SAFETY: forwarded from the caller.
                let row = unsafe { TrackedRow::at_active_row(terminal, cursor_y) };
                let here = row.address();
                // A prompt drawn over an older one replaces it.
                self.0.retain(|mark| {
                    let at = mark.row.address();
                    at.is_some() && at != here
                });
                if self.0.len() >= MAX_PROMPT_MARKS {
                    self.0.remove(0);
                }
                self.0.push(PromptMark {
                    row,
                    running: false,
                    exit_code: None,
                });
            }
            SemanticEventKind::OutputStart => {
                if let Some(mark) = self.0.last_mut() {
                    mark.running = true;
                    mark.exit_code = None;
                }
            }
            // Without a start, as after an empty line, no command ended.
            SemanticEventKind::CommandEnd => {
                if let Some(mark) = self.0.last_mut()
                    && core::mem::take(&mut mark.running)
                {
                    mark.exit_code = exit_code;
                }
            }
            SemanticEventKind::PromptStart | SemanticEventKind::InputStart => {}
        }
    }

    /// The first row of the prompt that waits for a command, as [`TrackedRow::screen_row`]
    /// counts them.
    pub(crate) fn waiting_prompt_row(&self) -> Option<u32> {
        let mark = self.0.last()?;
        if mark.running || mark.exit_code.is_some() {
            return None;
        }
        mark.row.screen_row()
    }

    /// The codes of the prompts among the `rows` visible ones.
    ///
    /// # Safety
    /// `terminal` must be live and the one the marks were recorded from.
    pub(crate) unsafe fn visible_exit_codes(
        &self,
        terminal: GhosttyTerminal,
        rows: u16,
    ) -> Vec<PromptExitCode> {
        if self.0.iter().all(|mark| mark.exit_code.is_none()) {
            return Vec::new();
        }
        let marks: Vec<(RowAddress, Option<i32>)> = self
            .0
            .iter()
            .filter_map(|mark| Some((mark.row.address()?, mark.exit_code)))
            .collect();
        let mut codes = Vec::new();
        for row in 0..rows {
            let mut at = GhosttyGridRef::default();
            let point = first_cell(GHOSTTY_POINT_TAG_VIEWPORT, u32::from(row));
            // SAFETY: `terminal` is live; `at` is only compared, before any terminal update.
            let res = unsafe { ghostty_terminal_grid_ref(terminal, point, &raw mut at) };
            if res != GHOSTTY_SUCCESS {
                continue;
            }
            let mut here = marks.iter().filter(|(mark, _)| *mark == (at.node, at.y));
            // Two prompts on one row, as when the row between them was deleted: whose code it is
            // cannot be told.
            if let (Some((_, Some(code))), None) = (here.next(), here.next()) {
                codes.push(PromptExitCode { row, code: *code });
            }
        }
        codes
    }
}
