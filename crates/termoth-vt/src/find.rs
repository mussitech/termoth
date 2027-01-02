//! Search over a pane's whole history, a slice at a time.
//!
//! The engine has its own search (`ghostty_search_*`), not used: it has no case-sensitive mode,
//! folds ASCII only, keeps every match with no limit and reads all new history in one call.
//!
//! Rows above the screen do not change, so they are read once, newest first. Their matches are
//! numbered from where the search began, and a tracked reference on the newest of them keeps the
//! numbers right while old rows are discarded. The screen is read again for every answer.

use std::collections::VecDeque;
use std::ops::Range;

use termoth_protocol::{FindMatch, FindOutcome, FindStep, MAX_FIND_MATCHES, MAX_FIND_QUERY_BYTES};
use termoth_vt_sys::{
    GHOSTTY_CELL_CONTENT_CODEPOINT_GRAPHEME, GHOSTTY_CELL_DATA_CODEPOINT,
    GHOSTTY_CELL_DATA_CONTENT_TAG, GHOSTTY_CELL_DATA_WIDE, GHOSTTY_CELL_WIDE_SPACER_HEAD,
    GHOSTTY_CELL_WIDE_SPACER_TAIL, GHOSTTY_CELL_WIDE_WIDE, GHOSTTY_POINT_TAG_SCREEN,
    GHOSTTY_ROW_DATA_WRAP, GHOSTTY_SUCCESS, GHOSTTY_TERMINAL_DATA_COLS, GHOSTTY_TERMINAL_DATA_ROWS,
    GhosttyCell, GhosttyCellContentTag, GhosttyCellWide, GhosttyGridRef, GhosttyPoint,
    GhosttyPointCoordinate, GhosttyPointValue, GhosttyRow, GhosttyTerminalData, ghostty_cell_get,
    ghostty_grid_ref_cell, ghostty_grid_ref_row, ghostty_row_get, ghostty_terminal_get,
    ghostty_terminal_grid_ref,
};

use crate::error::{VtError, check_result};
use crate::pane::{GhosttyPane, VtEngine, read_grid_ref_grapheme_string};
use crate::prompt_marks::TrackedRow;

/// Cells read by one [`GhosttyPane::find_step`], not counting the rest of a wrapped line.
const SLICE_CELLS: u32 = 16 * 1024;
/// Slices of one wrapped line read together.
/// shortcut: a match across a cut of a line longer than this is missed, until the matcher keeps
/// its state from one slice to the next.
const LINE_SLICES: u32 = 3;
/// Slices one request spends on rows that arrive while it reads, and on starting over. Output
/// that never stops is answered then, as not complete.
const MAX_EXTRA_SLICES: u32 = 256;
/// Slices one request reads at all, some `64` million cells. A longer history is answered as not
/// complete, and the next request reads on.
const MAX_REQUEST_SLICES: u32 = 4096;
/// Matches one request finds gone and drops before it answers.
const MAX_STALE_DROPS: u32 = 64;

/// A match, on rows numbered from where the search began.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Hit {
    row: u64,
    col: u16,
    end_row: u64,
    end_col: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    layout: u64,
    cols: u16,
    rows: u16,
    alt: bool,
}

struct Anchor {
    row: TrackedRow,
    number: u64,
    text: String,
}

/// The selected match, followed through output, discarded history and a new width.
struct Mark {
    index: u32,
    alt: bool,
    first: TrackedRow,
    last: TrackedRow,
}

impl Mark {
    /// `None` once either end is gone.
    fn now(&self) -> Option<FindMatch> {
        let (col, row) = self.first.screen_cell()?;
        let (last_col, end_row) = self.last.screen_cell()?;
        Some(FindMatch {
            index: self.index,
            row,
            col,
            end_row,
            end_col: last_col.saturating_add(1),
        })
    }
}

/// What the terminal holds now, in rows counted from the oldest retained one.
struct View {
    cols: u16,
    rows: u16,
    total: u32,
    /// First row that is not settled history: the screen, and the line that runs into it.
    settled: u32,
    slice: u32,
}

/// One search of a pane. Holds the query, so it has no `Debug`.
pub(crate) struct Search {
    needle: String,
    case_sensitive: bool,
    shape: Option<Shape>,
    anchor: Option<Anchor>,
    /// Number of the oldest retained row.
    base: u64,
    /// History rows `lo..hi` are read.
    lo: u64,
    hi: u64,
    /// Spent of [`MAX_EXTRA_SLICES`] by this request.
    extra_slices: u32,
    /// Spent of [`MAX_REQUEST_SLICES`] by this request.
    slices: u32,
    hits: VecDeque<Hit>,
    /// Row of the newest match left out by [`MAX_FIND_MATCHES`]: older history is not read while
    /// it is retained.
    dropped: Option<u64>,
    selected: Option<(u64, u16)>,
    mark: Option<Mark>,
}

/// Lower case, with the Greek final sigma as the other sigma.
fn lower(ch: char) -> impl Iterator<Item = char> {
    ch.to_lowercase()
        .map(|ch| if ch == '\u{3c2}' { '\u{3c3}' } else { ch })
}

/// `text` as the search compares it.
#[must_use]
pub fn find_fold(text: &str, case_sensitive: bool) -> String {
    if case_sensitive {
        text.to_owned()
    } else {
        text.chars().flat_map(lower).collect()
    }
}

/// A line of the terminal as the search compares it, with the cell of each of its characters.
/// Holds terminal text: `Debug` does not show it.
pub struct FindLine<C> {
    case_sensitive: bool,
    text: String,
    /// Where each character of `text` starts, and its cell.
    cells: Vec<(usize, C)>,
}

impl<C> std::fmt::Debug for FindLine<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FindLine")
            .field("len", &self.text.len())
            .finish_non_exhaustive()
    }
}

impl<C: Copy> FindLine<C> {
    #[must_use]
    pub const fn new(case_sensitive: bool) -> Self {
        Self {
            case_sensitive,
            text: String::new(),
            cells: Vec::new(),
        }
    }

    pub fn push(&mut self, ch: char, cell: C) {
        let mut push = |ch: char| {
            self.cells.push((self.text.len(), cell));
            self.text.push(ch);
        };
        if self.case_sensitive {
            push(ch);
        } else {
            lower(ch).for_each(push);
        }
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cells.clear();
    }

    /// The first and last cell of each match of `needle`, which [`find_fold`] made.
    pub fn matches<'a>(&'a self, needle: &'a str) -> impl Iterator<Item = (C, C)> + 'a {
        let cell_at = |byte: usize| {
            let after = self.cells.partition_point(|cell| cell.0 <= byte);
            after
                .checked_sub(1)
                .and_then(|index| self.cells.get(index))
                .map(|cell| cell.1)
        };
        self.text
            .match_indices(needle)
            .filter_map(move |(start, found)| {
                Some((cell_at(start)?, cell_at(start + found.len() - 1)?))
            })
    }
}

impl GhosttyPane {
    /// Starts a search, or asks again for the one open with the same query. `false` closes it: the
    /// query is empty or longer than [`MAX_FIND_QUERY_BYTES`].
    pub fn find_start(&mut self, query: &str, case_sensitive: bool) -> bool {
        if query.is_empty() || query.len() > MAX_FIND_QUERY_BYTES {
            self.search = None;
            return false;
        }
        let needle = find_fold(query, case_sensitive);
        match &mut self.search {
            Some(search) if search.needle == needle && search.case_sensitive == case_sensitive => {
                search.extra_slices = 0;
                search.slices = 0;
            }
            _ => self.search = Some(Search::new(needle, case_sensitive)),
        }
        true
    }

    /// Reads one slice. `true` once [`Self::find_select`] can answer.
    pub fn find_step(&mut self) -> Result<bool, VtError> {
        let Some(mut search) = self.search.take() else {
            return Ok(true);
        };
        let done = search.step(self);
        self.search = Some(search);
        done
    }

    /// Selects a match, scrolls to it if it is out of sight, and counts the matches.
    pub fn find_select(&mut self, step: FindStep) -> Result<FindOutcome, VtError> {
        let Some(mut search) = self.search.take() else {
            return Ok(FindOutcome::Stopped);
        };
        let outcome = search.select(self, step);
        self.search = Some(search);
        outcome
    }

    pub fn find_close(&mut self) {
        self.search = None;
    }

    /// Where the selected match of the open search is now. `None` without one, on the other
    /// screen, or once its rows are gone.
    pub fn find_mark(&self) -> Result<Option<FindMatch>, VtError> {
        let Some(mark) = self.search.as_ref().and_then(|search| search.mark.as_ref()) else {
            return Ok(None);
        };
        if mark.alt != self.alt_screen_active()? {
            return Ok(None);
        }
        Ok(mark.now())
    }

    /// The columns or rows the terminal has now. A program changes the columns by itself (modes 40
    /// and 3), so the size last asked for is not it.
    fn terminal_size(&self, data: GhosttyTerminalData) -> Result<u16, VtError> {
        let mut size: u16 = 0;
        // SAFETY: the terminal is live, and `COLS` and `ROWS` write a `u16`.
        let res =
            unsafe { ghostty_terminal_get(self.raw_terminal(), data, (&raw mut size).cast()) };
        check_result(res, "terminal_get(COLS/ROWS)")?;
        Ok(size)
    }

    /// `None` when the screen has no such cell.
    fn grid_ref(&self, col: u16, row: u32) -> Option<GhosttyGridRef> {
        let point = GhosttyPoint {
            tag: GHOSTTY_POINT_TAG_SCREEN,
            value: GhosttyPointValue {
                coordinate: GhosttyPointCoordinate { x: col, y: row },
            },
        };
        let mut at = GhosttyGridRef::default();
        // SAFETY: the terminal is live; `at` is read before any terminal update.
        let res = unsafe { ghostty_terminal_grid_ref(self.raw_terminal(), point, &raw mut at) };
        (res == GHOSTTY_SUCCESS).then_some(at)
    }

    /// Whether screen row `row` goes on in the next one.
    fn row_wraps(&self, row: u32) -> Result<bool, VtError> {
        let Some(at) = self.grid_ref(0, row) else {
            return Ok(false);
        };
        let mut raw: GhosttyRow = 0;
        let mut wraps = false;
        // SAFETY: `at` is valid and the outputs match the queried data.
        unsafe {
            check_result(
                ghostty_grid_ref_row(&raw const at, &raw mut raw),
                "grid_ref_row",
            )?;
            check_result(
                ghostty_row_get(raw, GHOSTTY_ROW_DATA_WRAP, (&raw mut wraps).cast()),
                "row_get(WRAP)",
            )?;
        }
        Ok(wraps)
    }

    /// First row of the wrapped line of `row`, looking back at most `limit` rows.
    fn line_start(&self, row: u32, limit: u32) -> Result<u32, VtError> {
        let mut start = row;
        while start > 0 && row - start < limit && self.row_wraps(start - 1)? {
            start -= 1;
        }
        Ok(start)
    }

    /// Calls `each` with the column, width and characters of every cell of screen row `row`.
    fn read_row(
        &self,
        row: u32,
        cols: u16,
        codepoints: &mut Vec<u32>,
        mut each: impl FnMut(u16, u16, char),
    ) -> Result<(), VtError> {
        for col in 0..cols {
            // A lookup for each cell, although it walks the history's pages: a page may be narrower
            // than the terminal, only the lookup checks that, and a reference is read-only.
            let Some(at) = self.grid_ref(col, row) else {
                break;
            };
            let mut cell: GhosttyCell = 0;
            let mut wide: GhosttyCellWide = 0;
            let mut tag: GhosttyCellContentTag = 0;
            let mut codepoint: u32 = 0;
            // SAFETY: `at` comes from a lookup, the terminal is not updated while it is used, and
            // the outputs match the data.
            unsafe {
                check_result(
                    ghostty_grid_ref_cell(&raw const at, &raw mut cell),
                    "grid_ref_cell",
                )?;
                check_result(
                    ghostty_cell_get(cell, GHOSTTY_CELL_DATA_WIDE, (&raw mut wide).cast()),
                    "cell_get(WIDE)",
                )?;
                check_result(
                    ghostty_cell_get(cell, GHOSTTY_CELL_DATA_CONTENT_TAG, (&raw mut tag).cast()),
                    "cell_get(CONTENT_TAG)",
                )?;
                check_result(
                    ghostty_cell_get(
                        cell,
                        GHOSTTY_CELL_DATA_CODEPOINT,
                        (&raw mut codepoint).cast(),
                    ),
                    "cell_get(CODEPOINT)",
                )?;
            }
            let span = match wide {
                GHOSTTY_CELL_WIDE_SPACER_TAIL | GHOSTTY_CELL_WIDE_SPACER_HEAD => continue,
                GHOSTTY_CELL_WIDE_WIDE => 2,
                _ => 1,
            };
            if tag == GHOSTTY_CELL_CONTENT_CODEPOINT_GRAPHEME {
                match read_grid_ref_grapheme_string(&at, codepoints) {
                    Ok(cluster) => cluster.chars().for_each(|ch| each(col, span, ch)),
                    // More marks on one cell than are read: any program can print one, so the
                    // cell keeps only its first character and the search goes on.
                    Err(VtError::LimitExceeded { .. }) => {
                        each(col, span, char::from_u32(codepoint).unwrap_or(' '));
                    }
                    Err(err) => return Err(err),
                }
            } else {
                let ch = char::from_u32(codepoint).filter(|ch| *ch != '\0');
                each(col, span, ch.unwrap_or(' '));
            }
        }
        Ok(())
    }
}

impl Search {
    const fn new(needle: String, case_sensitive: bool) -> Self {
        Self {
            needle,
            case_sensitive,
            shape: None,
            anchor: None,
            base: 0,
            lo: 0,
            hi: 0,
            extra_slices: 0,
            slices: 0,
            hits: VecDeque::new(),
            dropped: None,
            selected: None,
            mark: None,
        }
    }

    /// Puts the numbers right after output, discarded history or a new layout, which starts over.
    fn sync(&mut self, pane: &GhosttyPane) -> Result<View, VtError> {
        let cols = pane.terminal_size(GHOSTTY_TERMINAL_DATA_COLS)?;
        let rows = pane.terminal_size(GHOSTTY_TERMINAL_DATA_ROWS)?;
        let total = pane.scroll_position()?.total_rows;
        let shape = Shape {
            layout: pane.layout,
            cols,
            rows,
            alt: pane.alt_screen_active()?,
        };
        let slice = (SLICE_CELLS / u32::from(cols.max(1))).max(1);
        let history = total.saturating_sub(u32::from(rows));
        let view = View {
            cols,
            rows,
            total,
            settled: pane.line_start(history, slice * LINE_SLICES)?,
            slice,
        };
        let mut codepoints = Vec::new();
        let base = match &self.anchor {
            _ if self.shape != Some(shape) => None,
            // There was no history, so there is nothing to lose.
            None => Some(self.base),
            Some(anchor) => match anchor.row.screen_row() {
                Some(row) if row_text(pane, row, view.cols, &mut codepoints)? == anchor.text => {
                    anchor.number.checked_sub(u64::from(row))
                }
                _ => None,
            },
        };
        match base {
            Some(base) if base + u64::from(view.settled) >= self.hi => {
                self.base = base;
                self.lo = self.lo.max(base);
                self.hi = self.hi.max(base);
                self.hits.retain(|hit| hit.row >= base);
                self.dropped = self.dropped.filter(|row| *row >= base);
            }
            _ => {
                self.shape = Some(shape);
                self.base = 0;
                self.lo = u64::from(view.settled);
                self.hi = self.lo;
                self.extra_slices = self.extra_slices.saturating_add(1);
                self.hits.clear();
                self.dropped = None;
                self.selected = None;
            }
        }
        self.anchor = match view.settled.checked_sub(1) {
            Some(row) => Some(Anchor {
                // SAFETY: the terminal is live and the search is dropped before its allocator.
                row: unsafe { TrackedRow::at(pane.raw_terminal(), GHOSTTY_POINT_TAG_SCREEN, row) },
                number: self.base + u64::from(row),
                text: row_text(pane, row, view.cols, &mut codepoints)?,
            }),
            None => None,
        };
        Ok(view)
    }

    fn step(&mut self, pane: &GhosttyPane) -> Result<bool, VtError> {
        let view = self.sync(pane)?;
        if self.extra_slices >= MAX_EXTRA_SLICES || self.slices >= MAX_REQUEST_SLICES {
            return Ok(true);
        }
        self.slices += 1;
        // Both fit: every number here is at most `base + settled`.
        let row_of = |number: u64, base: u64| u32::try_from(number - base).unwrap_or(u32::MAX);
        if self.lo > self.base && self.dropped.is_none() {
            let end = row_of(self.lo, self.base);
            let start =
                pane.line_start(end.saturating_sub(view.slice), view.slice * LINE_SLICES)?;
            for hit in self.scan(pane, &view, start..end)?.into_iter().rev() {
                self.hits.push_front(hit);
            }
            self.lo = self.base + u64::from(start);
        } else {
            let from = row_of(self.hi, self.base);
            // What is left fits in the last step, which reads it with the screen.
            if view.settled.saturating_sub(from) <= view.slice {
                return Ok(true);
            }
            self.extra_slices += 1;
            let to = from.saturating_add(view.slice);
            let whole = pane.line_start(to, view.slice * LINE_SLICES)?;
            let end = if whole > from { whole } else { to };
            let found = self.scan(pane, &view, from..end)?;
            self.hits.extend(found);
            self.hi = self.base + u64::from(end);
        }
        while self.hits.len() > MAX_FIND_MATCHES as usize {
            self.dropped = self.hits.pop_front().map(|hit| hit.row);
        }
        Ok(false)
    }

    /// The matches in `rows`, which start and end where a line does.
    fn scan(&self, pane: &GhosttyPane, view: &View, rows: Range<u32>) -> Result<Vec<Hit>, VtError> {
        let mut hits = Vec::new();
        let mut line = FindLine::new(self.case_sensitive);
        let mut codepoints = Vec::new();
        for row in rows.clone() {
            let number = self.base + u64::from(row);
            pane.read_row(row, view.cols, &mut codepoints, |col, span, ch| {
                line.push(ch, (number, col, col + span));
            })?;
            if row + 1 < rows.end && pane.row_wraps(row)? {
                continue;
            }
            hits.extend(line.matches(&self.needle).map(|(first, last)| Hit {
                row: first.0,
                col: first.1,
                end_row: last.0,
                end_col: last.2,
            }));
            line.clear();
        }
        Ok(hits)
    }

    /// Whether the text of `hit` is still the query.
    fn still_there(&self, pane: &GhosttyPane, view: &View, hit: Hit) -> Result<bool, VtError> {
        let mut text = String::new();
        let mut codepoints = Vec::new();
        for number in hit.row..=hit.end_row {
            let Ok(row) = u32::try_from(number - self.base) else {
                return Ok(false);
            };
            pane.read_row(row, view.cols, &mut codepoints, |col, _, ch| {
                if (number, col) >= (hit.row, hit.col) && (number, col) < (hit.end_row, hit.end_col)
                {
                    text.push(ch);
                }
            })?;
        }
        Ok(find_fold(&text, self.case_sensitive).contains(&self.needle))
    }

    fn select(&mut self, pane: &mut GhosttyPane, step: FindStep) -> Result<FindOutcome, VtError> {
        let view = self.sync(pane)?;
        // Rows not read by a slice are read with the screen, up to one slice of them.
        let unread = u32::try_from(self.hi - self.base).unwrap_or(view.settled);
        let from = unread.max(view.settled.saturating_sub(view.slice));
        let live = self.scan(pane, &view, from..view.total)?;
        let mut all: Vec<Hit> = self.hits.iter().copied().chain(live).collect();
        let over = all.len().saturating_sub(MAX_FIND_MATCHES as usize);
        all.drain(..over);
        // Also when `MAX_EXTRA_SLICES` left rows out: the next request reads on from there.
        let unfinished = from > unread || self.lo > self.base;
        let more = self.dropped.is_some() || over > 0 || unfinished;

        let position = pane.scroll_position()?;
        let rows = u32::from(view.rows);
        let top = position
            .total_rows
            .saturating_sub(rows)
            .saturating_sub(position.offset_from_bottom);
        let top_number = self.base + u64::from(top);
        let mut stale = 0;
        let (index, hit) = loop {
            let key = |hit: &Hit| (hit.row, hit.col);
            let picked = match (step, self.selected) {
                (FindStep::Next, Some(at)) => all.iter().position(|hit| key(hit) > at).or(Some(0)),
                (FindStep::Previous, Some(at)) => all
                    .iter()
                    .rposition(|hit| key(hit) < at)
                    .or_else(|| all.len().checked_sub(1)),
                _ => all
                    .iter()
                    .position(|hit| hit.row >= top_number)
                    .or_else(|| all.len().checked_sub(1)),
            };
            let Some((index, hit)) = picked.and_then(|index| Some((index, *all.get(index)?)))
            else {
                self.mark = None;
                return Ok(FindOutcome::Found {
                    total: 0,
                    more,
                    selected: None,
                });
            };
            if self.still_there(pane, &view, hit)? {
                break (index, hit);
            }
            all.remove(index);
            self.hits.retain(|other| *other != hit);
            stale += 1;
            // The next request goes on dropping them. The rest are counted but not yet read.
            if stale >= MAX_STALE_DROPS {
                self.mark = None;
                return Ok(FindOutcome::Found {
                    total: u32::try_from(all.len()).unwrap_or(MAX_FIND_MATCHES),
                    more: true,
                    selected: None,
                });
            }
        };
        self.selected = Some((hit.row, hit.col));

        let row = u32::try_from(hit.row - self.base).unwrap_or(u32::MAX);
        let end_row = u32::try_from(hit.end_row - self.base).unwrap_or(u32::MAX);
        let alt = self.shape.is_some_and(|shape| shape.alt);
        let index = u32::try_from(index + 1).unwrap_or(MAX_FIND_MATCHES);
        let terminal = pane.raw_terminal();
        // SAFETY: the terminal is live and the search is dropped before its allocator.
        self.mark = Some(unsafe {
            let tag = GHOSTTY_POINT_TAG_SCREEN;
            let last_col = hit.end_col.saturating_sub(1);
            Mark {
                index,
                alt,
                first: TrackedRow::at_cell(terminal, tag, hit.col, row),
                last: TrackedRow::at_cell(terminal, tag, last_col, end_row),
            }
        });
        if !alt && (row < top || end_row >= top + rows) {
            pane.scroll_to_row(row.saturating_sub(rows / 2))?;
        }
        Ok(FindOutcome::Found {
            total: u32::try_from(all.len()).unwrap_or(MAX_FIND_MATCHES),
            more,
            selected: Some(FindMatch {
                index,
                row,
                col: hit.col,
                end_row,
                end_col: hit.end_col,
            }),
        })
    }
}

fn row_text(
    pane: &GhosttyPane,
    row: u32,
    cols: u16,
    codepoints: &mut Vec<u32>,
) -> Result<String, VtError> {
    let mut text = String::new();
    pane.read_row(row, cols, codepoints, |_, _, ch| text.push(ch))?;
    Ok(text)
}
