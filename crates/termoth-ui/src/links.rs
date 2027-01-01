//! The link under the pointer: an OSC 8 hyperlink, or an address printed as plain text.
//!
//! Only the asked cell is looked at, over at most [`MAX_HYPERLINK_URI_BYTES`] cells each way,
//! so nothing is scanned or kept while no one points at the terminal.

use core::fmt;

use gpui::http_client::Url;
use termoth_redact::{TextPiece, display_pieces};
use termoth_vt::CellRun;

use crate::selection::{
    MAX_HYPERLINK_URI_BYTES, SearchMatch, char_cell_width, sanitize_hyperlink_uri,
    strip_ascii_prefix,
};
use crate::viewport::TerminalViewport;

const SCHEMES: [&str; 3] = ["https://", "http://", "mailto:"];
/// Columns of an address shown whole; a longer one is cut around its host. Counted after hidden
/// characters are written out, so the card stays bounded.
const MAX_DISPLAY_COLS: usize = 200;
const MAX_DISPLAY_USER_COLS: usize = 24;
/// Columns of a host, port included, which is shown whole: a link whose host needs more is not
/// opened. Any DNS name in plain characters fits.
const MAX_DISPLAY_HOST_COLS: usize = 260;
/// Columns of a mail address before its `@`, shown whole in the same way.
const MAX_DISPLAY_LOCAL_COLS: usize = 64;
const MAX_DISPLAY_NOTE_COLS: usize = 80;
/// Repeats of one hidden character from which they are counted.
const COUNTED_MARKS: usize = 8;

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

/// What the card of a link says about its address.
#[derive(Clone, PartialEq, Eq)]
pub struct LinkText {
    /// The address, hidden and right-to-left characters written out as `‹U+XXXX›`. A long one
    /// keeps its host (and the user of a mail address) whole and cuts the rest with `…`.
    pub address: String,
    /// The headers of a `mailto:` address whose end was cut.
    pub headers: Option<String>,
    /// For a host with characters outside ASCII: the name it really is.
    pub host: Option<String>,
}

/// Never prints the address, as [`LinkTarget`].
impl fmt::Debug for LinkText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkText")
            .field("address_len", &self.address.len())
            .finish_non_exhaustive()
    }
}

struct Address<'a> {
    scheme: &'a str,
    mail: bool,
    user: Option<&'a str>,
    /// With its port.
    host: &'a str,
    tail: &'a str,
}

fn split_address(uri: &str) -> Option<Address<'_>> {
    let (scheme, rest) = SCHEMES.iter().find_map(|scheme| {
        let rest = strip_ascii_prefix(uri, scheme)?;
        Some((uri.get(..scheme.len())?, rest))
    })?;
    let mail = scheme.eq_ignore_ascii_case("mailto:");
    // A `/` or `#` may come before the `@` of a mail address, so only `?` ends it.
    let delimiters: &[char] = if mail { &['?'] } else { &['/', '?', '#'] };
    let end = rest.find(delimiters).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at_checked(end).unwrap_or((rest, ""));
    let (user, host) = match authority.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, authority),
    };
    Some(Address {
        scheme,
        mail,
        user,
        host,
        tail,
    })
}

/// Whether the card of `uri` shows its host, and every mail recipient, whole. The sanitizer
/// refuses an address for which it does not.
pub(crate) fn shows_whole(uri: &str) -> bool {
    let Some(address) = split_address(uri) else {
        return false;
    };
    if columns(&shown(address.host)) > MAX_DISPLAY_HOST_COLS {
        return false;
    }
    if address.mail {
        address
            .user
            .is_none_or(|user| columns(&shown(user)) <= MAX_DISPLAY_LOCAL_COLS)
            // Headers can add recipients, which only an address shown whole lets a person read.
            && (columns(&shown(uri)) <= MAX_DISPLAY_COLS
                || !field_names(address.tail)
                    .any(|name| matches!(name.as_str(), "to" | "cc" | "bcc")))
    } else {
        // The name given under a host outside ASCII is shown whole too.
        address.host.is_ascii()
            || ascii_host(uri).is_none_or(|real| real.len() <= MAX_DISPLAY_HOST_COLS)
    }
}

/// The address as a person reads it before opening.
#[must_use]
pub fn link_display_text(uri: &str) -> LinkText {
    let Some(Address {
        scheme,
        mail,
        user,
        host,
        tail,
    }) = split_address(uri)
    else {
        return LinkText {
            address: keep_start(&shown(uri), MAX_DISPLAY_COLS),
            headers: None,
            host: None,
        };
    };

    let full = shown(uri);
    let mut headers = None;
    let address = if columns(&full) <= MAX_DISPLAY_COLS {
        full.concat()
    } else {
        let mut out = shown(scheme).concat();
        if let Some(user) = user {
            let user_cols = if mail {
                MAX_DISPLAY_LOCAL_COLS
            } else {
                MAX_DISPLAY_USER_COLS
            };
            out.push_str(&keep_start(&shown(user), user_cols));
            out.push('@');
        }
        out.push_str(&keep_end(&shown(host), MAX_DISPLAY_HOST_COLS));
        let room = MAX_DISPLAY_COLS
            .saturating_sub(out.chars().count())
            .max(MAX_DISPLAY_USER_COLS);
        let tail_shown = shown(tail);
        if mail && columns(&tail_shown) > room {
            headers = header_names(tail);
        }
        out.push_str(&keep_start(&tail_shown, room));
        out
    };
    LinkText {
        address,
        headers,
        host: host_note(mail, uri, host),
    }
}

/// `text` as the pieces to draw, one per character or written-out mark.
fn shown(text: &str) -> Vec<String> {
    fn flush(out: &mut Vec<String>, held: &mut Option<(char, usize)>) {
        let Some((ch, count)) = held.take() else {
            return;
        };
        let code = u32::from(ch);
        if count >= COUNTED_MARKS {
            out.push(format!("‹U+{code:04X} ×{count}›"));
        } else {
            out.extend((0..count).map(|_| format!("‹U+{code:04X}›")));
        }
    }
    let mut out = Vec::new();
    let mut held: Option<(char, usize)> = None;
    for piece in display_pieces(text) {
        let marked = match piece {
            TextPiece::Marked { ch, .. } => Some(ch),
            TextPiece::LineBreak => Some('\n'),
            TextPiece::Text(_) => None,
        };
        match (marked, &mut held) {
            (Some(ch), Some((last, count))) if *last == ch => *count += 1,
            (Some(ch), _) => {
                flush(&mut out, &mut held);
                held = Some((ch, 1));
            }
            (None, _) => flush(&mut out, &mut held),
        }
        if let TextPiece::Text(plain) = piece {
            out.extend(plain.chars().map(String::from));
        }
    }
    flush(&mut out, &mut held);
    out
}

fn piece_columns(piece: &str) -> usize {
    let mut chars = piece.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => usize::from(char_cell_width(ch).max(1)),
        _ => piece.chars().count(),
    }
}

fn columns(pieces: &[String]) -> usize {
    pieces.iter().map(|piece| piece_columns(piece)).sum()
}

/// How many of `pieces` fit in `max_cols`.
fn fitting<'a>(pieces: impl Iterator<Item = &'a String>, max_cols: usize) -> usize {
    let mut used = 0;
    pieces
        .take_while(|piece| {
            used += piece_columns(piece);
            used <= max_cols
        })
        .count()
}

fn keep_start(pieces: &[String], max_cols: usize) -> String {
    let kept = fitting(pieces.iter(), max_cols);
    let mut out: String = pieces.iter().take(kept).map(String::as_str).collect();
    if kept < pieces.len() {
        out.push('…');
    }
    out
}

/// The end of a host names the site, so the start is what goes.
fn keep_end(pieces: &[String], max_cols: usize) -> String {
    let cut = pieces.len() - fitting(pieces.iter().rev(), max_cols);
    let mut out = String::from(if cut > 0 { "…" } else { "" });
    out.extend(pieces.iter().skip(cut).map(String::as_str));
    out
}

/// A mail program reads `%62cc` as `bcc`, so names are decoded before they are shown.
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

/// The header names of the part of a mail address after its recipient.
fn field_names(tail: &str) -> impl Iterator<Item = String> {
    tail.trim_start_matches('?')
        .split('&')
        .map(|field| percent_decoded(field.split('=').next().unwrap_or_default()).to_lowercase())
}

fn header_names(tail: &str) -> Option<String> {
    let mut names: Vec<String> = Vec::new();
    for name in field_names(tail) {
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    // Recipients first: they are what must not be lost if the list is long.
    names.sort_by_key(|name| !matches!(name.as_str(), "to" | "cc" | "bcc"));
    (!names.is_empty()).then(|| {
        let list = keep_start(&shown(&names.join(", ")), MAX_DISPLAY_NOTE_COLS);
        format!("Also sets: {list}")
    })
}

/// The host of `url` in the form the network uses.
fn ascii_host(url: &str) -> Option<String> {
    Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .filter(|real| real.is_ascii())
}

/// Look-alike letters make one host read as another, so a host outside ASCII is also given in
/// the form the network uses.
fn host_note(mail: bool, uri: &str, host: &str) -> Option<String> {
    if host.is_ascii() {
        return None;
    }
    // Only a plain mail domain reads the same as the host of a web address.
    let plain_domain = host
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '-'));
    let real = if !mail {
        ascii_host(uri)
    } else if plain_domain {
        ascii_host(&format!("https://{host}"))
    } else {
        None
    };
    Some(real.map_or_else(
        || "The host has letters that are not plain ASCII".to_owned(),
        |real| {
            let real = keep_end(&shown(&real), MAX_DISPLAY_HOST_COLS);
            format!("Not only plain letters in the host. It is {real}")
        },
    ))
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
    /// Whether the columns are the ones this character is drawn in.
    certain: bool,
}

/// Whether the text of row `upper` goes on in the row below it.
fn wraps(viewport: &TerminalViewport, upper: u16) -> bool {
    viewport.row(upper).is_some_and(|row| row.soft_wrapped)
        || viewport
            .row(upper.saturating_add(1))
            .is_some_and(|row| row.wrap_continuation)
}

/// Columns of a character that is a cell of its own, of one width in every terminal. `None` for
/// the rest (emoji, marks, joiners): their cells depend on width tables and neighbours.
fn certain_width(ch: char) -> Option<u16> {
    match ch {
        ' '..='~'
        | '\u{A0}'..='\u{AC}'
        | '\u{AE}'..='\u{2FF}'
        | '\u{370}'..='\u{482}'
        | '\u{48A}'..='\u{52F}'
        | '\u{1E00}'..='\u{1FFF}'
        | '\u{2010}'..='\u{2027}'
        | '\u{2190}'..='\u{21FF}'
        | '\u{2500}'..='\u{25FC}'
        | '\u{2713}'..='\u{2718}'
        | '\u{276F}' => Some(1),
        '\u{3001}'..='\u{3029}'
        | '\u{3041}'..='\u{3096}'
        | '\u{30A1}'..='\u{30FA}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{AC00}'..='\u{D7A3}'
        | '\u{FF01}'..='\u{FF60}' => Some(2),
        _ => None,
    }
}

fn total_columns<'a>(widths: impl Iterator<Item = &'a Option<u16>>) -> u32 {
    widths.flatten().map(|&width| u32::from(width)).sum()
}

/// The characters of a run with their columns. The daemon sends the columns of the run, not of
/// each character. No character takes more than two, so a run that has two left for every one of
/// uncertain width leaves no doubt. Otherwise the characters of certain width are placed from its
/// start and from its end, and whatever lies between them shares the columns left, as uncertain.
fn push_run(line: &mut Vec<Glyph>, run: &CellRun, row: u16) {
    let chars: Vec<char> = run.text.chars().collect();
    let mut widths: Vec<Option<u16>> = chars.iter().map(|&ch| certain_width(ch)).collect();
    let span = u32::from(run.cell_span);
    let uncertain = widths.iter().filter(|w| w.is_none()).count();
    let most = usize::try_from(total_columns(widths.iter())).unwrap_or(0) + 2 * uncertain;
    if u32::try_from(most) == Ok(span) {
        for width in &mut widths {
            width.get_or_insert(2);
        }
    }
    let mut head = widths.iter().take_while(|w| w.is_some()).count();
    let mut tail = widths
        .iter()
        .skip(head)
        .rev()
        .take_while(|w| w.is_some())
        .count();
    let head_cols = total_columns(widths.iter().take(head));
    let tail_cols = total_columns(widths.iter().rev().take(tail));
    let fits = if head == chars.len() {
        head_cols == span
    } else {
        head_cols + tail_cols <= span
    };
    if !fits {
        (head, tail) = (0, 0);
    }

    let end = run.start_col.saturating_add(run.cell_span);
    let tail_from = chars.len() - tail;
    let tail_col = end
        .saturating_sub(u16::try_from(total_columns(widths.iter().skip(tail_from))).unwrap_or(0));
    let mut col = run.start_col;
    for (index, (&ch, &width)) in chars.iter().zip(&widths).enumerate() {
        let certain = index < head || index >= tail_from;
        if index == tail_from {
            col = tail_col;
        }
        let col_end = if certain {
            col.saturating_add(width.unwrap_or(1))
        } else {
            tail_col
        };
        line.push(Glyph {
            ch,
            row,
            col_start: col,
            col_end,
            certain,
        });
        if certain {
            col = col_end;
        }
    }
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
            certain: true,
        };
        let mut next_col = 0;
        for run in &vp_row.runs {
            line.extend((next_col..run.start_col).map(blank));
            push_run(&mut line, run, row);
            next_col = next_col.max(run.start_col.saturating_add(run.cell_span));
        }
        // One column short on a wrapped row is where a wide character did not fit: not a break.
        if row != last && cols.saturating_sub(next_col) > 1 {
            line.extend((next_col..cols).map(blank));
        }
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
    if !line.get(at)?.certain || ends_address(line.get(at)?.ch) {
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
        if !starts_scheme(word)
            || (from > start && before.is_some_and(|ch| ch.is_ascii_alphanumeric()))
        {
            from += 1;
            continue;
        }
        // A comma right before another scheme parts two addresses.
        let stop = (1..word.len())
            .find(|&i| {
                word.get(i - 1).is_some_and(|g| g.ch == ',')
                    && word.get(i..).is_some_and(starts_scheme)
            })
            .unwrap_or(word.len());
        let len = address_len(word.get(..stop)?, before == Some('\''));
        if at >= from + len {
            from += len.max(1);
            continue;
        }
        let address = word.get(..len)?;
        // A `…` at the end is an address cut by whatever printed it, and a character without
        // certain columns leaves in doubt what the screen shows.
        if address.last().is_some_and(|g| g.ch == '…') || address.iter().any(|g| !g.certain) {
            return None;
        }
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
