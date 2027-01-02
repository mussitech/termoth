use termoth_protocol::FindMatch;
use termoth_vt::{FindLine, find_fold};

use crate::cells::walk_cells;
use crate::scroll::first_row;
use crate::viewport::{TerminalViewport, ViewportRow};

/// Maximum UTF-8 byte length accepted for an OSC 8 hyperlink URI.
pub const MAX_HYPERLINK_URI_BYTES: usize = 2048;

/// Maximum number of in-viewport search matches retained per query.
pub const MAX_SEARCH_MATCHES: usize = 2048;

/// Maximum UTF-8 byte length accepted by [`ViewportSearch::set_query`].
pub const MAX_SEARCH_QUERY_BYTES: usize = 4096;

/// Maximum number of combining, variation, skin-tone, or ZWJ-joined code points
/// retained per display cell when extracting or searching terminal rows.
pub const MAX_COMBINING_MARKS_PER_CELL: usize = 8;

/// Maximum UTF-8 byte length returned by [`TerminalSelection::extract_text`].
pub const MAX_SELECTION_EXTRACT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum UTF-8 byte length accepted by [`encode_paste_bytes`].
pub const MAX_PASTE_BYTES: usize = 4 * 1024 * 1024;

const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";

/// Zero-indexed `(row, col)` cell coordinate inside a visible [`TerminalViewport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct GridPoint {
    pub row: u16,
    pub col: u16,
}

impl GridPoint {
    /// Creates a new grid coordinate.
    #[must_use]
    pub const fn new(row: u16, col: u16) -> Self {
        Self { row, col }
    }
}

/// Granularity of an active terminal text selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SelectionMode {
    /// Character/cell-level drag selection.
    #[default]
    Normal,
    /// Double-click word-boundary selection.
    Word,
    /// Triple-click full-row selection.
    Line,
    /// A rectangle of cells, each row its own line.
    Block,
}

/// Active viewport selection bounded by an anchor and head [`GridPoint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalSelection {
    pub anchor: GridPoint,
    pub head: GridPoint,
    pub mode: SelectionMode,
}

impl TerminalSelection {
    /// Creates a selection with explicit anchor, head, and mode.
    #[must_use]
    pub const fn new(anchor: GridPoint, head: GridPoint, mode: SelectionMode) -> Self {
        Self { anchor, head, mode }
    }

    /// Returns `(start, end)` inclusive endpoints ordered top-to-bottom, left-to-right.
    #[must_use]
    pub fn normalized(&self) -> (GridPoint, GridPoint) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// The columns of a rectangle, whichever corner it was drawn from.
    fn block_columns(&self) -> (u16, u16) {
        let (a, b) = (self.anchor.col, self.head.col);
        (a.min(b), a.max(b))
    }

    /// Returns `true` when the cell at `(row, col)` falls inside this selection.
    #[must_use]
    pub fn contains(&self, row: u16, col: u16) -> bool {
        let (start, end) = self.normalized();
        if row < start.row || row > end.row {
            return false;
        }
        if self.mode == SelectionMode::Line {
            return true;
        }
        if self.mode == SelectionMode::Block {
            let (left, right) = self.block_columns();
            return col >= left && col <= right;
        }
        if start.row == end.row {
            col >= start.col && col <= end.col
        } else if row == start.row {
            col >= start.col
        } else if row == end.row {
            col <= end.col
        } else {
            true
        }
    }

    /// Inclusive columns selected on `row` of a grid `cols` wide, if any of it is.
    pub(crate) fn columns(&self, row: u16, cols: u16) -> Option<(u16, u16)> {
        let (start, end) = self.normalized();
        if row < start.row || row > end.row {
            return None;
        }
        let max_col = cols.checked_sub(1)?;
        if self.mode == SelectionMode::Block {
            let (left, right) = self.block_columns();
            return Some((left.min(max_col), right.min(max_col)));
        }
        let whole = self.mode == SelectionMode::Line;
        let low = if !whole && row == start.row {
            start.col.min(max_col)
        } else {
            0
        };
        let high = if !whole && row == end.row {
            end.col.min(max_col)
        } else {
            max_col
        };
        Some((low, high))
    }

    /// Builds a double-click word selection expanded around `point` within `viewport`.
    #[must_use]
    pub fn word_at(viewport: &TerminalViewport, point: GridPoint) -> Self {
        let max_row = viewport.rows().saturating_sub(1);
        let max_col = viewport.cols().saturating_sub(1);
        let row = point.row.min(max_row);
        let col = point.col.min(max_col);

        let Some(vp_row) = viewport.row(row) else {
            let clamped = GridPoint::new(row, col);
            return Self::new(clamped, clamped, SelectionMode::Word);
        };

        let cols = viewport.cols();
        let grid_chars = row_column_chars(vp_row, cols);
        let target_idx = usize::from(col);
        let Some(&target_ch) = grid_chars.get(target_idx) else {
            let clamped = GridPoint::new(row, col);
            return Self::new(clamped, clamped, SelectionMode::Word);
        };
        let target_class = classify_word_char(target_ch);

        let mut start_idx = target_idx;
        while start_idx > 0 {
            let prev = start_idx - 1;
            if grid_chars
                .get(prev)
                .is_some_and(|ch| classify_word_char(*ch) == target_class)
            {
                start_idx = prev;
            } else {
                break;
            }
        }

        let mut end_idx = target_idx;
        while end_idx + 1 < grid_chars.len() {
            let next = end_idx + 1;
            if grid_chars
                .get(next)
                .is_some_and(|ch| classify_word_char(*ch) == target_class)
            {
                end_idx = next;
            } else {
                break;
            }
        }

        let start_col = u16::try_from(start_idx).unwrap_or(max_col);
        let end_col = u16::try_from(end_idx).unwrap_or(max_col);
        Self::new(
            GridPoint::new(row, start_col),
            GridPoint::new(row, end_col),
            SelectionMode::Word,
        )
    }

    /// Builds a triple-click full-row selection for `row` within `viewport`.
    #[must_use]
    pub fn line_at(viewport: &TerminalViewport, row: u16) -> Self {
        let clamped_row = row.min(viewport.rows().saturating_sub(1));
        let max_col = viewport.cols().saturating_sub(1);
        Self::new(
            GridPoint::new(clamped_row, 0),
            GridPoint::new(clamped_row, max_col),
            SelectionMode::Line,
        )
    }

    /// Extracts selected visible text from `viewport`, bounded by
    /// [`MAX_SELECTION_EXTRACT_BYTES`] with trailing ASCII whitespace trimmed per line.
    #[must_use]
    pub fn extract_text(&self, viewport: &TerminalViewport) -> String {
        let rows: Vec<&ViewportRow> = viewport.grid_rows().iter().collect();
        self.extract_rows(&rows, viewport.cols())
    }

    /// [`Self::extract_text`] over rows held apart from a viewport.
    pub(crate) fn extract_rows(&self, rows: &[&ViewportRow], cols: u16) -> String {
        let Some(max_row) = u16::try_from(rows.len()).unwrap_or(u16::MAX).checked_sub(1) else {
            return String::new();
        };
        if cols == 0 {
            return String::new();
        }

        let (start, end) = self.normalized();
        let start_row = start.row.min(max_row);
        let end_row = end.row.min(max_row);

        let mut out = String::new();

        for row_idx in start_row..=end_row {
            let Some(&row) = rows.get(usize::from(row_idx)) else {
                continue;
            };

            let clamped = Self::new(
                GridPoint::new(start_row, start.col),
                GridPoint::new(end_row, end.col),
                self.mode,
            );
            let Some((col_lo, col_hi)) = clamped.columns(row_idx, cols) else {
                continue;
            };

            let mut line = String::new();
            let mut cursor_col = col_lo;

            for cell in row_cells(row, cols) {
                if cell.col_end <= col_lo || cell.col_start > col_hi {
                    continue;
                }
                if cell.col_start > cursor_col {
                    let gap = usize::from(cell.col_start.saturating_sub(cursor_col));
                    let remaining = MAX_SELECTION_EXTRACT_BYTES
                        .saturating_sub(out.len().saturating_add(line.len()));
                    let spaces = gap.min(remaining);
                    for _ in 0..spaces {
                        line.push(' ');
                    }
                }
                let ch_len = cell.ch.len_utf8();
                if out.len().saturating_add(line.len()).saturating_add(ch_len)
                    > MAX_SELECTION_EXTRACT_BYTES
                {
                    break;
                }
                line.push(cell.ch);
                cursor_col = cursor_col.max(cell.col_end);
            }

            let join_wrapped =
                row.soft_wrapped && row_idx < end_row && self.mode != SelectionMode::Block;
            let piece = if join_wrapped {
                line.as_str()
            } else {
                line.trim_end_matches(' ')
            };

            let remaining = MAX_SELECTION_EXTRACT_BYTES.saturating_sub(out.len());
            if remaining == 0 {
                break;
            }
            if piece.len() <= remaining {
                out.push_str(piece);
            } else {
                let cut = piece.floor_char_boundary(remaining);
                if let Some(prefix) = piece.get(..cut) {
                    out.push_str(prefix);
                }
                break;
            }

            if row_idx < end_row && !join_wrapped {
                if out.len() >= MAX_SELECTION_EXTRACT_BYTES {
                    break;
                }
                out.push('\n');
            }
        }

        out
    }
}

/// Validates and normalizes an untrusted OSC 8 hyperlink URI.
///
/// Enforces a strict scheme allowlist (`http://`, `https://`, `mailto:` only),
/// rejects C0/C1 control characters, backslashes, Unicode whitespace, zero-width
/// and Bidi override/isolate characters, and enforces [`MAX_HYPERLINK_URI_BYTES`] and the DNS
/// limits. Refuses a host that reads otherwise than it is written, what the card of a link
/// could not name whole, and a `mailto:` address with more than one recipient.
#[must_use]
pub fn sanitize_hyperlink_uri(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > MAX_HYPERLINK_URI_BYTES {
        return None;
    }

    for ch in raw.chars() {
        if is_forbidden_uri_char(ch) {
            return None;
        }
    }

    let (scheme, rest) = if let Some(rest) = strip_ascii_prefix(raw, "https://") {
        ("https://", rest)
    } else if let Some(rest) = strip_ascii_prefix(raw, "http://") {
        ("http://", rest)
    } else {
        ("mailto:", strip_ascii_prefix(raw, "mailto:")?)
    };

    if scheme == "mailto:" && !has_one_mail_recipient(rest) {
        return None;
    }

    let mut normalized = String::with_capacity(scheme.len().saturating_add(rest.len()));
    normalized.push_str(scheme);
    normalized.push_str(rest);
    crate::links::destination(&normalized)
        .is_some_and(|to| fits_dns(&to.host))
        .then_some(normalized)
}

/// Whether `text` holds a control character other than tab and the line breaks `\r` and `\n`.
#[must_use]
pub fn paste_has_controls(text: &str) -> bool {
    text.chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\n' | '\r'))
}

/// Whether the person is asked before `text` is pasted: it holds control characters, or the
/// program did not ask for bracketed paste and so reads every line break as a key.
#[must_use]
pub fn paste_needs_warning(text: &str, bracketed_paste: bool) -> bool {
    paste_has_controls(text)
        || (!bracketed_paste && text.contains(['\r', '\n', '\u{2028}', '\u{2029}']))
}

/// Encodes clipboard paste text for PTY transmission, wrapping in bracketed paste
/// (`\x1b[200~...\x1b[201~`) when `bracketed_paste` is enabled. In either mode no control
/// character but tab and the line breaks is sent, so pasted text can neither break out of the
/// brackets nor interrupt the program (`^C`).
#[must_use]
pub fn encode_paste_bytes(text: &str, bracketed_paste: bool) -> Vec<u8> {
    if text.is_empty() {
        return Vec::new();
    }

    let bounded = if text.len() > MAX_PASTE_BYTES {
        let cut = text.floor_char_boundary(MAX_PASTE_BYTES);
        text.get(..cut).unwrap_or("")
    } else {
        text
    };
    if bounded.is_empty() {
        return Vec::new();
    }

    let sanitized = sendable_paste(bounded, bracketed_paste);
    if !bracketed_paste {
        return sanitized.into_bytes();
    }

    let mut out = Vec::with_capacity(
        BRACKETED_PASTE_START
            .len()
            .saturating_add(sanitized.len())
            .saturating_add(BRACKETED_PASTE_END.len()),
    );
    out.extend_from_slice(BRACKETED_PASTE_START);
    out.extend_from_slice(sanitized.as_bytes());
    out.extend_from_slice(BRACKETED_PASTE_END);
    out
}

/// A single in-viewport search match span (`[col_start, col_end)` half-open columns).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SearchMatch {
    pub row: u16,
    /// Inclusive starting column index.
    pub col_start: u16,
    /// Exclusive ending column index.
    pub col_end: u16,
}

impl SearchMatch {
    /// Returns `true` when `(row, col)` lies inside this match span.
    #[must_use]
    pub const fn contains(self, row: u16, col: u16) -> bool {
        self.row == row && col >= self.col_start && col < self.col_end
    }
}

/// Which match is marked as the chosen one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Chosen {
    /// One of the visible ones, moved by [`ViewportSearch::next_match`].
    #[default]
    Visible,
    /// The one the daemon selected in the whole history, where the last frame has it; none
    /// while `false`, until the daemon has answered for what is typed.
    History(bool),
}

/// Bounded in-viewport text search state with active match navigation.
///
/// Holds the query, which is private: `Debug` does not show it.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ViewportSearch {
    query: String,
    case_sensitive: bool,
    /// One span for each row a match covers.
    matches: Vec<SearchMatch>,
    /// Where in `matches` each match begins.
    starts: Vec<usize>,
    active_index: Option<usize>,
    chosen: Chosen,
}

impl std::fmt::Debug for ViewportSearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewportSearch")
            .field("query_len", &self.query.len())
            .field("matches", &self.starts.len())
            .field("active_index", &self.active_index)
            .finish_non_exhaustive()
    }
}

/// The characters of a row as the daemon's search reads them: every column up to `cols`, without
/// the blank left at the end of a row by a wide character that wrapped to `next`.
fn search_cells(row: &ViewportRow, next: Option<&ViewportRow>, cols: u16) -> Vec<(u16, u16, char)> {
    let mut out = Vec::with_capacity(usize::from(cols));
    let mut prev_col = 0;
    for cell in row_cells(row, cols) {
        out.extend((prev_col..cell.col_start).map(|col| (col, col.saturating_add(1), ' ')));
        out.push((cell.col_start, cell.col_end, cell.ch));
        prev_col = prev_col.max(cell.col_end);
    }
    out.extend((prev_col..cols).map(|col| (col, col.saturating_add(1), ' ')));
    let wide_follows = row.soft_wrapped
        && next.is_some_and(|next| {
            row_cells(next, cols)
                .first()
                .is_some_and(|cell| cell.col_start == 0 && cell.col_end > 1)
        });
    if wide_follows
        && out
            .last()
            .is_some_and(|&(col, _, ch)| ch == ' ' && col.saturating_add(1) == cols)
    {
        out.pop();
    }
    out
}

impl ViewportSearch {
    /// Creates an empty search state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Current query string.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Whether matching is case-sensitive.
    #[must_use]
    pub const fn case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    /// The spans of the matches found in the visible viewport, one for each row a match covers
    /// (matches capped at [`MAX_SEARCH_MATCHES`]).
    #[must_use]
    pub fn matches(&self) -> &[SearchMatch] {
        &self.matches
    }

    /// Zero-based index of the currently highlighted match, if any.
    #[must_use]
    pub const fn active_index(&self) -> Option<usize> {
        self.active_index
    }

    /// Currently highlighted [`SearchMatch`], if any.
    #[must_use]
    pub fn active_match(&self) -> Option<SearchMatch> {
        self.active_index.and_then(|idx| self.first_span(idx))
    }

    fn first_span(&self, index: usize) -> Option<SearchMatch> {
        self.matches.get(*self.starts.get(index)?).copied()
    }

    /// Marks the daemon's selected match instead of one of the visible ones.
    pub fn follow_history(&mut self, selected: bool) {
        self.chosen = Chosen::History(selected);
    }

    /// Goes back to marking one of the visible matches.
    pub fn follow_visible(&mut self) {
        self.chosen = Chosen::Visible;
    }

    /// The spans to draw over `viewport`, and whether each is of the chosen match.
    #[must_use]
    pub fn highlights(&self, viewport: &TerminalViewport) -> Vec<(SearchMatch, bool)> {
        match self.chosen {
            Chosen::Visible => {
                let active = self.active_index.map(|index| {
                    let end = self.starts.get(index + 1).copied();
                    self.starts.get(index).copied().unwrap_or(0)..end.unwrap_or(self.matches.len())
                });
                self.matches
                    .iter()
                    .enumerate()
                    .map(|(at, span)| (*span, active.as_ref().is_some_and(|a| a.contains(&at))))
                    .collect()
            }
            Chosen::History(selected) => {
                let chosen = viewport
                    .find_mark()
                    .filter(|_| selected)
                    .map_or_else(Vec::new, |hit| self.spans_of(hit, viewport));
                let covered = |span: &SearchMatch| {
                    chosen.iter().any(|c| {
                        c.row == span.row
                            && c.col_start < span.col_end
                            && span.col_start < c.col_end
                    })
                };
                self.matches
                    .iter()
                    .filter(|span| !covered(span))
                    .map(|span| (*span, false))
                    .chain(chosen.iter().map(|span| (*span, true)))
                    .collect()
            }
        }
    }

    /// The visible part of `hit`. Empty when the text there is no longer part of the query: a
    /// program drew over it.
    fn spans_of(&self, hit: FindMatch, viewport: &TerminalViewport) -> Vec<SearchMatch> {
        let Some(position) = viewport.scroll() else {
            return Vec::new();
        };
        let (cols, rows) = (viewport.cols(), viewport.grid_rows());
        let top = first_row(position, viewport.rows());
        let mut spans = Vec::new();
        let mut text = String::new();
        for (screen, row) in (0..viewport.rows()).zip(rows) {
            let at = top.saturating_add(u32::from(screen));
            if at < hit.row || at > hit.end_row {
                continue;
            }
            let col_start = if at == hit.row { hit.col } else { 0 };
            let col_end = if at == hit.end_row {
                hit.end_col.min(cols)
            } else {
                cols
            };
            let next = rows.get(usize::from(screen) + 1);
            text.extend(
                search_cells(row, next, cols)
                    .into_iter()
                    .filter(|&(col, ..)| col >= col_start && col < col_end)
                    .map(|(.., ch)| ch),
            );
            spans.push(SearchMatch {
                row: screen,
                col_start,
                col_end,
            });
        }
        let text = find_fold(&text, self.case_sensitive);
        let needle = find_fold(&self.query, self.case_sensitive);
        let whole = hit.row >= top && hit.end_row < top.saturating_add(u32::from(viewport.rows()));
        let same = if whole {
            text.contains(&needle)
        } else {
            needle.contains(&text)
        };
        if same { spans } else { Vec::new() }
    }

    /// Returns `(active_1_based, total_matches)` for compact UI counters (`(0, 0)` when empty).
    #[must_use]
    pub fn match_summary(&self) -> (usize, usize) {
        let total = self.starts.len();
        if total == 0 {
            return (0, 0);
        }
        let current = self
            .active_index
            .map_or(1, |idx| idx.min(total - 1).saturating_add(1));
        (current, total)
    }

    /// Updates the query (truncated cleanly on a UTF-8 boundary to [`MAX_SEARCH_QUERY_BYTES`])
    /// and case-sensitivity flag without recomputing until [`Self::recompute`].
    pub fn set_query(&mut self, query: impl Into<String>, case_sensitive: bool) {
        let mut bounded = query.into();
        if bounded.len() > MAX_SEARCH_QUERY_BYTES {
            let cut = bounded.floor_char_boundary(MAX_SEARCH_QUERY_BYTES);
            bounded.truncate(cut);
        }
        self.query = bounded;
        self.case_sensitive = case_sensitive;
        if self.query.is_empty() {
            self.clear_matches();
            self.chosen = Chosen::Visible;
        }
    }

    /// Clears the active query and all matches.
    pub fn clear(&mut self) {
        self.query.clear();
        self.clear_matches();
        self.chosen = Chosen::Visible;
    }

    fn clear_matches(&mut self) {
        self.matches.clear();
        self.starts.clear();
        self.active_index = None;
    }

    /// Advances to the next match (wrapping around) and returns it.
    pub fn next_match(&mut self) -> Option<SearchMatch> {
        let len = self.starts.len();
        if len == 0 {
            self.active_index = None;
            return None;
        }
        let next = self.active_index.map_or(0, |idx| (idx + 1) % len);
        self.active_index = Some(next);
        self.first_span(next)
    }

    /// Moves to the previous match (wrapping around) and returns it.
    pub fn prev_match(&mut self) -> Option<SearchMatch> {
        let len = self.starts.len();
        if len == 0 {
            self.active_index = None;
            return None;
        }
        let prev = self
            .active_index
            .map_or(len - 1, |idx| if idx == 0 { len - 1 } else { idx - 1 });
        self.active_index = Some(prev);
        self.first_span(prev)
    }

    /// Recomputes all visible viewport matches for the current query, strictly capped
    /// at [`MAX_SEARCH_MATCHES`]. A match goes over soft-wrapped rows, as in the daemon's search.
    pub fn recompute(&mut self, viewport: &TerminalViewport) {
        self.matches.clear();
        self.starts.clear();
        let needle = find_fold(&self.query, self.case_sensitive);
        if needle.is_empty() {
            self.active_index = None;
            return;
        }

        let cols = viewport.cols();
        let rows = viewport.grid_rows();
        let mut line = FindLine::new(self.case_sensitive);
        for (row_idx, row) in rows.iter().enumerate() {
            if self.starts.len() >= MAX_SEARCH_MATCHES {
                break;
            }
            let Ok(row_u16) = u16::try_from(row_idx) else {
                break;
            };
            let next = rows.get(row_idx + 1);
            for (col_start, col_end, ch) in search_cells(row, next, cols) {
                line.push(ch, (row_u16, col_start, col_end));
            }
            if row.soft_wrapped && next.is_some() {
                continue;
            }
            self.collect_line_matches(&line, cols, &needle);
            line.clear();
        }

        if self.starts.is_empty() {
            self.active_index = None;
        } else {
            self.active_index = Some(
                self.active_index
                    .map_or(0, |idx| idx.min(self.starts.len() - 1)),
            );
        }
    }

    fn collect_line_matches(&mut self, line: &FindLine<(u16, u16, u16)>, cols: u16, needle: &str) {
        for ((row, col, _), (end_row, _, end_col)) in line.matches(needle) {
            if self.starts.len() >= MAX_SEARCH_MATCHES {
                break;
            }
            self.starts.push(self.matches.len());
            self.matches.extend((row..=end_row).map(|at| SearchMatch {
                row: at,
                col_start: if at == row { col } else { 0 },
                col_end: if at == end_row { end_col } else { cols },
            }));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PositionedCell {
    col_start: u16,
    col_end: u16,
    ch: char,
    is_combining: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordCharClass {
    Word,
    Whitespace,
    Punctuation,
}

fn classify_word_char(ch: char) -> WordCharClass {
    if ch.is_alphanumeric() || ch == '_' {
        WordCharClass::Word
    } else if ch.is_whitespace() {
        WordCharClass::Whitespace
    } else {
        WordCharClass::Punctuation
    }
}

fn row_cells(row: &ViewportRow, cols: u16) -> Vec<PositionedCell> {
    let mut cells = Vec::new();
    for run in &row.runs {
        walk_cells(run, |cell| {
            if cell.col >= cols {
                return;
            }
            let col_end = cell.col.saturating_add(cell.width).min(cols);
            let col_end = col_end.max(cell.col.saturating_add(1));
            let chars = cell.text.chars().take(1 + MAX_COMBINING_MARKS_PER_CELL);
            cells.extend(chars.enumerate().map(|(index, ch)| PositionedCell {
                col_start: cell.col,
                col_end,
                ch,
                is_combining: index > 0,
            }));
        });
    }
    cells
}

fn row_column_chars(row: &ViewportRow, cols: u16) -> Vec<char> {
    let mut line = vec![' '; usize::from(cols)];
    for cell in row_cells(row, cols) {
        if cell.is_combining {
            continue;
        }
        for col in cell.col_start..cell.col_end {
            if let Some(slot) = line.get_mut(usize::from(col)) {
                *slot = cell.ch;
            }
        }
    }
    line
}

pub(crate) fn strip_ascii_prefix<'a>(input: &'a str, ascii_lower_prefix: &str) -> Option<&'a str> {
    let prefix_len = ascii_lower_prefix.len();
    let head = input.get(..prefix_len)?;
    if head.eq_ignore_ascii_case(ascii_lower_prefix) {
        input.get(prefix_len..)
    } else {
        None
    }
}

fn is_forbidden_uri_char(ch: char) -> bool {
    let cp = u32::from(ch);
    // Reject C0/C1 controls, DEL, backslash, all Unicode whitespace, zero-width/BOM,
    // line/paragraph separators, and Unicode Bidi override/isolate controls.
    cp <= 0x20
        || cp == 0x7F
        || (0x80..=0x9F).contains(&cp)
        || ch == '\\'
        || ch.is_whitespace()
        || matches!(
            ch,
            '\u{061C}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// DNS limits, on the ASCII form of a host. A longer name reaches no one.
const MAX_HOST_BYTES: usize = 253;
const MAX_HOST_LABEL_BYTES: usize = 63;

fn fits_dns(host: &str) -> bool {
    host.len() <= MAX_HOST_BYTES
        && host
            .split('.')
            .all(|label| label.len() <= MAX_HOST_LABEL_BYTES)
}

/// A mail program reads `%62cc` as `bcc`, so the parts of an address are read decoded.
fn percent_decoded(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        let escaped =
            after
                .split_at_checked(2)
                .filter(|_| byte == b'%')
                .and_then(|(hex, after)| {
                    let hex = core::str::from_utf8(hex).ok()?;
                    Some((u8::from_str_radix(hex, 16).ok()?, after))
                });
        let (byte, after) = escaped.unwrap_or((byte, after));
        bytes.push(byte);
        rest = after;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The headers after the `?` of a mail address, decoded.
pub(crate) fn mail_fields(query: &str) -> impl Iterator<Item = (String, String)> {
    query.split('&').map(|field| {
        let (name, value) = field.split_once('=').unwrap_or((field, ""));
        (percent_decoded(name), percent_decoded(value))
    })
}

fn breaks_line(text: &str) -> bool {
    text.contains(['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}'])
}

/// One recipient: no list, nothing a mail program would decode into one (once or twice, or into
/// a blank), no header but a subject and a body (others add recipients or files), and no line
/// break outside the body, which could start another header.
fn has_one_mail_recipient(rest: &str) -> bool {
    if rest.contains('#') {
        return false;
    }
    let (address, query) = rest.split_once('?').unwrap_or((rest, ""));
    let decoded_later = address.to_ascii_lowercase();
    if address.contains([',', ';'])
        || ["%40", "%2c", "%3b", "%25", "%20"]
            .iter()
            .any(|code| decoded_later.contains(code))
        || breaks_line(&percent_decoded(address))
    {
        return false;
    }
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.contains(['@', '%'])
        && mail_fields(query).all(|(name, value)| {
            name.eq_ignore_ascii_case("body")
                || (name.eq_ignore_ascii_case("subject") && !breaks_line(&value))
                || (name.is_empty() && value.is_empty())
        })
}

/// A control character a paste never sends: any of C0, DEL and C1 but tab and the line breaks.
fn is_unpasteable(ch: char) -> bool {
    ch.is_control() && !matches!(ch, '\t' | '\n' | '\r' | '\u{85}')
}

/// `input` as it may be sent: nothing in it can interrupt a line editor or end a bracketed
/// paste. `NEL` becomes a line feed, and without bracketed paste a `\r\n` is one Enter.
fn sendable_paste(input: &str, bracketed_paste: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().filter(|&ch| !is_unpasteable(ch)).peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' if !bracketed_paste && chars.peek() == Some(&'\n') => {
                chars.next();
                out.push('\r');
            }
            '\u{85}' => out.push('\n'),
            _ => out.push(ch),
        }
    }
    out
}
