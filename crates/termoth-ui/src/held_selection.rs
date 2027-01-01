//! A selection that stays on its text while the view moves over the history.
//!
//! It keeps a copy of every row it covers, also those scrolled off screen, so that what is copied
//! is what was highlighted.

use std::collections::BTreeMap;

use termoth_vt::CellRun;

use crate::selection::{GridPoint, SelectionMode, TerminalSelection};
use crate::viewport::ViewportRow;

/// Most rows one selection holds.
const MAX_HELD_ROWS: i64 = 10_000;
/// Most memory their text and styles take.
const MAX_HELD_BYTES: usize = 32 * 1024 * 1024;
/// Rows tried as the landmark when the history moved under a selection.
const MAX_LANDMARKS: usize = 64;

/// A cell, with its row counted from the oldest retained row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct HistoryPoint {
    pub(crate) row: i64,
    pub(crate) col: u16,
}

/// The rows on screen and the history row of the first one.
#[derive(Clone, Copy)]
pub(crate) struct Screen<'a> {
    pub(crate) first: i64,
    pub(crate) rows: &'a [ViewportRow],
}

impl<'a> Screen<'a> {
    pub(crate) fn get(self, row: i64) -> Option<&'a ViewportRow> {
        self.rows
            .get(usize::try_from(row.checked_sub(self.first)?).ok()?)
    }

    pub(crate) fn point(self, at: GridPoint) -> HistoryPoint {
        HistoryPoint {
            row: self.first + i64::from(at.row),
            col: at.col,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct HeldSelection {
    pub(crate) anchor: HistoryPoint,
    pub(crate) head: HistoryPoint,
    pub(crate) mode: SelectionMode,
    /// `false` for a press that has not been dragged: nothing is selected yet.
    pub(crate) active: bool,
    /// The word a double click took, which a drag keeps whole.
    pub(crate) word: Option<(HistoryPoint, HistoryPoint)>,
    rows: BTreeMap<i64, ViewportRow>,
}

impl HeldSelection {
    /// `None` when a covered row is not on screen.
    pub(crate) fn new(
        anchor: HistoryPoint,
        head: HistoryPoint,
        mode: SelectionMode,
        screen: Screen<'_>,
    ) -> Option<Self> {
        let mut held = Self {
            anchor,
            head,
            mode,
            active: false,
            word: None,
            rows: BTreeMap::new(),
        };
        held.set(anchor, head, screen).then_some(held)
    }

    /// Moves the ends. Refused, and nothing changes, when a row between them is neither on screen
    /// nor already held, as its text is unknown, or when the selection would be too large.
    pub(crate) fn set(
        &mut self,
        anchor: HistoryPoint,
        head: HistoryPoint,
        screen: Screen<'_>,
    ) -> bool {
        let (top, bottom) = (anchor.row.min(head.row), anchor.row.max(head.row));
        if bottom - top >= MAX_HELD_ROWS {
            return false;
        }
        let bytes = (top..=bottom).try_fold(0_usize, |sum, row| {
            let held = screen.get(row).or_else(|| self.rows.get(&row))?;
            let runs = held.runs.len().saturating_mul(size_of::<CellRun>());
            Some(
                sum.saturating_add(held.retained_bytes())
                    .saturating_add(runs),
            )
        });
        if bytes.is_none_or(|bytes| bytes > MAX_HELD_BYTES) {
            return false;
        }
        self.rows.retain(|row, _| (top..=bottom).contains(row));
        for row in top..=bottom {
            if let Some(now) = screen.get(row) {
                self.rows.insert(row, now.clone());
            }
        }
        self.anchor = anchor;
        self.head = head;
        true
    }

    /// Checks the held rows against a new frame. A row rewritten while the view stood still is
    /// taken as it now reads. `false` when the selected text cannot be told apart any more.
    pub(crate) fn follow(&mut self, screen: Screen<'_>, view_moved: bool) -> bool {
        if !self.fits(screen, 0, view_moved) {
            let Some(shift) = self.find_shift(screen) else {
                return false;
            };
            self.shift(shift);
        }
        for (row, held) in &mut self.rows {
            if let Some(now) = screen.get(*row)
                && held != now
            {
                held.clone_from(now);
            }
        }
        true
    }

    fn fits(&self, screen: Screen<'_>, shift: i64, exact: bool) -> bool {
        self.rows.iter().all(|(row, held)| {
            screen.get(row + shift).is_none_or(|now| {
                held.row_id == now.row_id
                    && (held.runs == now.runs || (!exact && now.row_id != [0, 0]))
            })
        })
    }

    /// How far the held text moved, as when the oldest history is discarded.
    fn find_shift(&self, screen: Screen<'_>) -> Option<i64> {
        self.rows
            .iter()
            .take(MAX_LANDMARKS)
            .find_map(|(row, held)| {
                screen
                    .rows
                    .iter()
                    .zip(screen.first..)
                    .find_map(|(now, at)| {
                        let shift = at - row;
                        (held.row_id == now.row_id
                            && held.runs == now.runs
                            && self.fits(screen, shift, true))
                        .then_some(shift)
                    })
            })
    }

    fn shift(&mut self, by: i64) {
        self.anchor.row += by;
        self.head.row += by;
        if let Some((start, end)) = self.word.as_mut() {
            start.row += by;
            end.row += by;
        }
        self.rows = core::mem::take(&mut self.rows)
            .into_iter()
            .map(|(row, held)| (row + by, held))
            .collect();
    }

    /// The selection counted from its first held row.
    fn relative(&self) -> TerminalSelection {
        let top = self.anchor.row.min(self.head.row);
        let point = |at: HistoryPoint| {
            GridPoint::new(u16::try_from(at.row - top).unwrap_or(u16::MAX), at.col)
        };
        TerminalSelection::new(point(self.anchor), point(self.head), self.mode)
    }

    /// Screen rows and inclusive columns to highlight.
    pub(crate) fn highlight<'a>(
        &'a self,
        screen: Screen<'a>,
        cols: u16,
    ) -> impl Iterator<Item = (u16, u16, u16)> + 'a {
        let selection = self.relative();
        let top = self.anchor.row.min(self.head.row);
        screen
            .rows
            .iter()
            .zip(0u16..)
            .filter_map(move |(now, screen_row)| {
                let row = screen.first + i64::from(screen_row);
                if !self.active || self.rows.get(&row) != Some(now) {
                    return None;
                }
                let (low, high) = selection.columns(u16::try_from(row - top).ok()?, cols)?;
                Some((screen_row, low, high))
            })
    }

    /// The selected text, `None` when nothing is selected.
    pub(crate) fn text(&self, cols: u16) -> Option<String> {
        if !self.active {
            return None;
        }
        let rows: Vec<&ViewportRow> = self.rows.values().collect();
        Some(self.relative().extract_rows(&rows, cols))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use termoth_vt::{CellRun, CellStyle, RunCells, SemanticKind};

    fn row(id: u64, text: &str) -> ViewportRow {
        ViewportRow {
            row_id: [id, 1],
            runs: vec![CellRun {
                start_col: 0,
                cell_span: u16::try_from(text.len()).unwrap_or(u16::MAX),
                text: text.to_owned(),
                style: CellStyle::default(),
                hyperlink: None,
                semantic: SemanticKind::Output,
                selected: false,
                cells: RunCells::Unmarked,
            }],
            ..ViewportRow::empty()
        }
    }

    #[test]
    fn a_selection_copies_its_own_text_wherever_the_view_goes() {
        let history = [
            row(1, "one"),
            row(2, "two"),
            row(3, "three"),
            row(4, "four"),
        ];
        let screen = |first: usize| Screen {
            first: i64::try_from(first).unwrap_or(0),
            rows: history.get(first..first + 2).unwrap_or_default(),
        };
        let at = |row: i64, col: u16| HistoryPoint { row, col };
        let Some(mut held) =
            HeldSelection::new(at(2, 0), at(3, 3), SelectionMode::Normal, screen(2))
        else {
            return assert!(screen(2).get(2).is_none(), "selection refused");
        };
        held.active = true;

        // Scrolled so that nothing selected is on screen: nothing lights up, the copy holds.
        assert!(held.follow(screen(0), true));
        assert_eq!(held.highlight(screen(0), 10).count(), 0);
        assert_eq!(held.text(10).as_deref(), Some("three\nfour"));
        // A drag cannot reach over rows it never saw.
        let far = Screen {
            first: 9,
            rows: &history,
        };
        assert!(!held.set(at(2, 0), at(12, 0), far));

        // Other text where the selected one was: dropped, never shown over it.
        let other = [row(7, "six"), row(8, "seven")];
        assert!(!held.follow(
            Screen {
                first: 2,
                rows: &other
            },
            true
        ));
    }
}
