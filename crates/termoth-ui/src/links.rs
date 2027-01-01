//! The link under the pointer: an OSC 8 hyperlink, or an address printed as plain text.
//!
//! Only the asked cell is looked at, over at most [`MAX_HYPERLINK_URI_BYTES`] cells each way,
//! so nothing is scanned or kept while no one points at the terminal.

use core::fmt;

use crate::selection::{
    MAX_HYPERLINK_URI_BYTES, SearchMatch, row_cells, sanitize_hyperlink_uri, strip_ascii_prefix,
};
use crate::viewport::{TerminalViewport, ViewportRow};

const SCHEMES: [&str; 3] = ["https://", "http://", "mailto:"];
/// Characters of an address shown whole; a longer one is cut around its host.
const MAX_DISPLAY_CHARS: usize = 200;
const MAX_DISPLAY_USER_CHARS: usize = 24;
/// Longer than any DNS name, so a real host is never cut.
const MAX_DISPLAY_HOST_CHARS: usize = 260;

/// What activating a link would do.
#[derive(Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// A sanitized address that may be opened.
    Open(String),
    /// An OSC 8 address the sanitizer refuses. It is only shown, never opened.
    Refused(String),
}

/// Never prints the address: terminal output may carry private links.
impl fmt::Debug for LinkTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, uri) = match self {
            Self::Open(uri) => ("Open", uri),
            Self::Refused(uri) => ("Refused", uri),
        };
        f.debug_struct(kind).field("uri_len", &uri.len()).finish()
    }
}

/// A link and the cells it covers, one half-open span per row and piece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportLink {
    pub target: LinkTarget,
    pub spans: Vec<SearchMatch>,
}

impl ViewportLink {
    /// Whether the cell at `(row, col)` is part of this link.
    #[must_use]
    pub fn contains(&self, row: u16, col: u16) -> bool {
        self.spans.iter().any(|span| span.contains(row, col))
    }
}

/// The link covering `(row, col)`. An OSC 8 link on the cell wins over its printed text.
#[must_use]
pub fn link_at(viewport: &TerminalViewport, row: u16, col: u16) -> Option<ViewportLink> {
    let declared = viewport
        .row(row)?
        .runs
        .iter()
        .find(|run| col >= run.start_col && col < run.start_col.saturating_add(run.cell_span))
        .and_then(|run| run.hyperlink.as_deref())
        .filter(|raw| !raw.is_empty());
    match declared {
        Some(raw) => Some(declared_link(viewport, row, raw)),
        None => printed_link(viewport, row, col),
    }
}

/// The address as a person reads it before opening: the host whole, a long user part or path
/// cut with `…`.
#[must_use]
pub fn link_display_text(uri: &str) -> String {
    if uri.chars().count() <= MAX_DISPLAY_CHARS {
        return uri.to_owned();
    }
    let Some((scheme, rest)) = SCHEMES.iter().find_map(|scheme| {
        let rest = strip_ascii_prefix(uri, scheme)?;
        Some((uri.get(..scheme.len())?, rest))
    }) else {
        return keep_start(uri, MAX_DISPLAY_CHARS);
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at_checked(end).unwrap_or((rest, ""));
    let mut out = scheme.to_owned();
    let host = match authority.rsplit_once('@') {
        Some((user, host)) => {
            out.push_str(&keep_start(user, MAX_DISPLAY_USER_CHARS));
            out.push('@');
            host
        }
        None => authority,
    };
    let excess = host.chars().count().saturating_sub(MAX_DISPLAY_HOST_CHARS);
    if excess > 0 {
        // The end of a host names the site, so the start is what goes.
        out.push('…');
    }
    out.extend(host.chars().skip(excess));
    let room = MAX_DISPLAY_CHARS
        .saturating_sub(out.chars().count())
        .max(MAX_DISPLAY_USER_CHARS);
    out.push_str(&keep_start(tail, room));
    out
}

fn keep_start(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if out.len() < text.len() {
        out.push('…');
    }
    out
}

/// An OSC 8 link: every cell with the same address on the neighbouring rows that carry it.
fn declared_link(viewport: &TerminalViewport, row: u16, raw: &str) -> ViewportLink {
    let carries = |r: u16| {
        viewport.row(r).is_some_and(|vp_row| {
            vp_row
                .runs
                .iter()
                .any(|run| run.hyperlink.as_deref() == Some(raw))
        })
    };
    let mut first = row;
    while first > 0 && carries(first - 1) {
        first -= 1;
    }
    let mut last = row;
    while carries(last.saturating_add(1)) {
        last += 1;
    }

    let mut spans: Vec<SearchMatch> = Vec::new();
    for r in first..=last {
        let runs = viewport.row(r).map_or(&[][..], |vp_row| &vp_row.runs);
        for run in runs {
            if run.hyperlink.as_deref() == Some(raw) {
                let end = run.start_col.saturating_add(run.cell_span);
                push_span(&mut spans, r, run.start_col, end);
            }
        }
    }
    let target = sanitize_hyperlink_uri(raw).map_or_else(
        || {
            let cut = raw.floor_char_boundary(MAX_HYPERLINK_URI_BYTES);
            LinkTarget::Refused(raw.get(..cut).unwrap_or_default().to_owned())
        },
        LinkTarget::Open,
    );
    ViewportLink { target, spans }
}

fn push_span(spans: &mut Vec<SearchMatch>, row: u16, col_start: u16, col_end: u16) {
    match spans.last_mut() {
        Some(last) if last.row == row && last.col_end >= col_start => {
            last.col_end = last.col_end.max(col_end);
        }
        _ => spans.push(SearchMatch {
            row,
            col_start,
            col_end,
        }),
    }
}

#[derive(Clone, Copy)]
struct Glyph {
    ch: char,
    row: u16,
    col_start: u16,
    col_end: u16,
}

/// Whether the text of row `upper` goes on in the row below it.
fn wraps(viewport: &TerminalViewport, upper: u16) -> bool {
    viewport.row(upper).is_some_and(|row| row.soft_wrapped)
        || viewport
            .row(upper.saturating_add(1))
            .is_some_and(|row| row.wrap_continuation)
}

fn starts_wide(row: Option<&ViewportRow>, cols: u16) -> bool {
    row.and_then(|row| row_cells(row, cols).first().copied())
        .is_some_and(|cell| cell.col_end.saturating_sub(cell.col_start) == 2)
}

/// The cells of rows `first..=last` read as one line, blanks included.
fn logical_line(viewport: &TerminalViewport, first: u16, last: u16) -> Vec<Glyph> {
    let cols = viewport.cols();
    let mut line: Vec<Glyph> = Vec::new();
    for row in first..=last {
        let Some(vp_row) = viewport.row(row) else {
            break;
        };
        let blank = |col: u16| Glyph {
            ch: ' ',
            row,
            col_start: col,
            col_end: col.saturating_add(1),
        };
        let mut next_col = 0;
        for cell in row_cells(vp_row, cols) {
            line.extend((next_col..cell.col_start).map(blank));
            line.push(Glyph {
                ch: cell.ch,
                row,
                col_start: cell.col_start,
                col_end: cell.col_end,
            });
            next_col = next_col.max(cell.col_end);
        }
        if row == last {
            continue;
        }
        // A wide character that did not fit leaves the last column blank: not a break.
        let end = if starts_wide(viewport.row(row.saturating_add(1)), cols) {
            cols.saturating_sub(1)
        } else {
            cols
        };
        line.extend((next_col..end).map(blank));
    }
    line
}

/// Characters that never belong to a printed address. Invisible and direction characters are
/// not here: they stay in the address, so the sanitizer refuses it whole.
fn ends_address(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_control()
        || matches!(
            ch,
            '<' | '>'
                | '"'
                | '`'
                | '|'
                | '«'
                | '»'
                | '‘'
                | '’'
                | '“'
                | '”'
                | '\u{2500}'..='\u{259F}'
                | '\u{3001}'..='\u{3011}'
                | '！'
                | '（'
                | '）'
                | '，'
                | '：'
                | '；'
                | '？'
        )
}

fn starts_scheme(glyphs: &[Glyph]) -> bool {
    SCHEMES.iter().any(|scheme| {
        let mut chars = glyphs.iter().map(|g| g.ch);
        scheme.chars().all(|want| {
            chars
                .next()
                .is_some_and(|ch| ch.eq_ignore_ascii_case(&want))
        })
    })
}

/// Length of the address at the start of `word`: it stops at a bracket it did not open (or at
/// the quote that preceded it), and leaves out closing punctuation.
fn address_len(word: &[Glyph], quoted: bool) -> usize {
    let (mut round, mut square, mut curly) = (0_u32, 0_u32, 0_u32);
    let mut len: usize = 0;
    for glyph in word {
        let depth = match glyph.ch {
            '(' | ')' => Some(&mut round),
            '[' | ']' => Some(&mut square),
            '{' | '}' => Some(&mut curly),
            '\'' if quoted => break,
            _ => None,
        };
        if let Some(depth) = depth {
            if matches!(glyph.ch, '(' | '[' | '{') {
                *depth += 1;
            } else if *depth == 0 {
                break;
            } else {
                *depth -= 1;
            }
        }
        len += 1;
    }
    while len
        .checked_sub(1)
        .and_then(|last| word.get(last))
        .is_some_and(|g| {
            matches!(
                g.ch,
                '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' | '(' | '[' | '{'
            )
        })
    {
        len -= 1;
    }
    len
}

/// An `http`, `https` or `mailto` address printed as text, across soft-wrapped rows.
fn printed_link(viewport: &TerminalViewport, row: u16, col: u16) -> Option<ViewportLink> {
    let cols = usize::from(viewport.cols());
    let reach = u16::try_from(MAX_HYPERLINK_URI_BYTES / cols.max(1) + 1).unwrap_or(u16::MAX);
    let mut first = row;
    while first > 0 && row - first < reach && wraps(viewport, first - 1) {
        first -= 1;
    }
    let mut last = row;
    while last.saturating_add(1) < viewport.rows() && last - row < reach && wraps(viewport, last) {
        last += 1;
    }
    // Text that goes on outside the rows read: an address touching that side is incomplete.
    let cut_before = if first > 0 {
        wraps(viewport, first - 1)
    } else {
        viewport.row(0).is_some_and(|r| r.wrap_continuation)
    };
    let cut_after = wraps(viewport, last);

    let line = logical_line(viewport, first, last);
    let at = line
        .iter()
        .position(|g| g.row == row && col >= g.col_start && col < g.col_end)?;
    if ends_address(line.get(at)?.ch) {
        return None;
    }
    let start = line
        .get(..at)?
        .iter()
        .rposition(|g| ends_address(g.ch))
        .map_or(0, |i| i + 1);
    let end = line
        .get(at..)?
        .iter()
        .position(|g| ends_address(g.ch))
        .map_or(line.len(), |i| at + i);
    if (start == 0 && cut_before) || (end == line.len() && cut_after) {
        return None;
    }

    let mut from = start;
    while from <= at {
        let word = line.get(from..end)?;
        let before = from.checked_sub(1).and_then(|i| line.get(i)).map(|g| g.ch);
        if !starts_scheme(word) || (from > start && before.is_some_and(|ch| ch.is_alphanumeric())) {
            from += 1;
            continue;
        }
        let len = address_len(word, before == Some('\''));
        if at >= from + len {
            from += len.max(1);
            continue;
        }
        let address = word.get(..len)?;
        let raw: String = address.iter().map(|g| g.ch).collect();
        let target = LinkTarget::Open(sanitize_hyperlink_uri(&raw)?);
        let mut spans = Vec::new();
        for glyph in address {
            push_span(&mut spans, glyph.row, glyph.col_start, glyph.col_end);
        }
        return Some(ViewportLink { target, spans });
    }
    None
}
