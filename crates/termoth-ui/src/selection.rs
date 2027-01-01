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

            let join_wrapped = row.soft_wrapped && row_idx < end_row;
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

/// Encodes clipboard paste text for PTY transmission, wrapping in bracketed paste
/// (`\x1b[200~...\x1b[201~`) when `bracketed_paste` is enabled and stripping ESC
/// (`\x1b`), C1 CSI (`\u{009b}`), and NUL (`\0`) in a single linear pass so pasted
/// input cannot break out of bracketed paste mode.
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

    if !bracketed_paste {
        return bounded.as_bytes().to_vec();
    }

    let sanitized = strip_bracketed_paste_escapes(bounded);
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

/// Bounded in-viewport text search state with active match navigation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ViewportSearch {
    query: String,
    case_sensitive: bool,
    matches: Vec<SearchMatch>,
    active_index: Option<usize>,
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

    /// All matches found in the visible viewport (capped at [`MAX_SEARCH_MATCHES`]).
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
        self.active_index
            .and_then(|idx| self.matches.get(idx).copied())
    }

    /// Returns `(active_1_based, total_matches)` for compact UI counters (`(0, 0)` when empty).
    #[must_use]
    pub fn match_summary(&self) -> (usize, usize) {
        let total = self.matches.len();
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
            self.matches.clear();
            self.active_index = None;
        }
    }

    /// Clears the active query and all matches.
    pub fn clear(&mut self) {
        self.query.clear();
        self.matches.clear();
        self.active_index = None;
    }

    /// Advances to the next match (wrapping around) and returns it.
    pub fn next_match(&mut self) -> Option<SearchMatch> {
        let len = self.matches.len();
        if len == 0 {
            self.active_index = None;
            return None;
        }
        let next = self.active_index.map_or(0, |idx| (idx + 1) % len);
        self.active_index = Some(next);
        self.matches.get(next).copied()
    }

    /// Moves to the previous match (wrapping around) and returns it.
    pub fn prev_match(&mut self) -> Option<SearchMatch> {
        let len = self.matches.len();
        if len == 0 {
            self.active_index = None;
            return None;
        }
        let prev = self
            .active_index
            .map_or(len - 1, |idx| if idx == 0 { len - 1 } else { idx - 1 });
        self.active_index = Some(prev);
        self.matches.get(prev).copied()
    }

    /// Recomputes all visible viewport matches for the current query, strictly capped
    /// at [`MAX_SEARCH_MATCHES`].
    pub fn recompute(&mut self, viewport: &TerminalViewport) {
        self.matches.clear();
        if self.query.is_empty() {
            self.active_index = None;
            return;
        }

        let needle = if self.case_sensitive {
            self.query.clone()
        } else {
            self.query.to_lowercase()
        };
        if needle.is_empty() {
            self.active_index = None;
            return;
        }

        let cols = viewport.cols();
        for (row_idx, row) in viewport.grid_rows().iter().enumerate() {
            if self.matches.len() >= MAX_SEARCH_MATCHES {
                break;
            }
            let Ok(row_u16) = u16::try_from(row_idx) else {
                break;
            };
            self.collect_row_matches(row, row_u16, cols, &needle);
        }

        if self.matches.is_empty() {
            self.active_index = None;
        } else {
            self.active_index = Some(
                self.active_index
                    .map_or(0, |idx| idx.min(self.matches.len() - 1)),
            );
        }
    }

    fn collect_row_matches(&mut self, row: &ViewportRow, row_u16: u16, cols: u16, needle: &str) {
        let mut haystack = String::new();
        let mut offsets: Vec<(usize, u16, u16)> = Vec::new();
        let mut prev_col: u16 = 0;

        for cell in row_cells(row, cols) {
            if cell.col_start > prev_col {
                for gap_col in prev_col..cell.col_start {
                    offsets.push((haystack.len(), gap_col, gap_col.saturating_add(1)));
                    haystack.push(' ');
                }
            }
            if self.case_sensitive {
                offsets.push((haystack.len(), cell.col_start, cell.col_end));
                haystack.push(cell.ch);
            } else {
                for lc in cell.ch.to_lowercase() {
                    offsets.push((haystack.len(), cell.col_start, cell.col_end));
                    haystack.push(lc);
                }
            }
            prev_col = prev_col.max(cell.col_end);
        }

        if haystack.is_empty() || offsets.is_empty() {
            return;
        }

        let mut search_from: usize = 0;
        while self.matches.len() < MAX_SEARCH_MATCHES {
            let Some(tail) = haystack.get(search_from..) else {
                break;
            };
            let Some(rel_pos) = tail.find(needle) else {
                break;
            };
            let match_start = search_from.saturating_add(rel_pos);
            let match_end = match_start.saturating_add(needle.len());

            let start_pos = offsets.partition_point(|(byte_off, _, _)| *byte_off < match_start);
            let end_pos = offsets.partition_point(|(byte_off, _, _)| *byte_off < match_end);

            if let (Some(&(_, col_start, _)), Some(&(_, _, col_end))) = (
                offsets.get(start_pos),
                end_pos.checked_sub(1).and_then(|idx| offsets.get(idx)),
            ) && col_end > col_start
            {
                self.matches.push(SearchMatch {
                    row: row_u16,
                    col_start,
                    col_end,
                });
            }

            if match_end <= search_from {
                break;
            }
            search_from = match_end;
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

pub(crate) fn char_cell_width(ch: char) -> u16 {
    let cp = u32::from(ch);
    if matches!(
        cp,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200D
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x1F3FB..=0x1F3FF
            | 0xE0100..=0xE01EF
    ) {
        return 0;
    }
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2329..=0x232A
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        return 2;
    }
    1
}

fn row_cells(row: &ViewportRow, cols: u16) -> Vec<PositionedCell> {
    let mut cells = Vec::new();
    for run in &row.runs {
        let mut col = run.start_col;
        let mut last_start = col;
        let mut last_end = col.saturating_add(1).min(cols);
        let mut has_base_cell = false;
        let mut combining_count: usize = 0;
        let mut after_zwj = false;

        for ch in run.text.chars() {
            let w = char_cell_width(ch);
            if has_base_cell && (w == 0 || after_zwj) {
                after_zwj = ch == '\u{200D}';
                if combining_count < MAX_COMBINING_MARKS_PER_CELL {
                    combining_count += 1;
                    cells.push(PositionedCell {
                        col_start: last_start,
                        col_end: last_end,
                        ch,
                        is_combining: true,
                    });
                }
                continue;
            }
            if w == 0 {
                continue;
            }
            if col >= cols {
                break;
            }
            let end_col = col.saturating_add(w).min(cols);
            let clamped_end = end_col.max(col.saturating_add(1));
            cells.push(PositionedCell {
                col_start: col,
                col_end: clamped_end,
                ch,
                is_combining: false,
            });
            last_start = col;
            last_end = clamped_end;
            col = clamped_end;
            has_base_cell = true;
            combining_count = 0;
            after_zwj = false;
        }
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

fn strip_bracketed_paste_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if !matches!(ch, '\x1b' | '\u{009b}' | '\0') {
            out.push(ch);
        }
    }
    out
}
