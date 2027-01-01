//! The link under the pointer: an OSC 8 hyperlink, or an address printed as plain text.
//!
//! Only the asked cell is looked at, over at most [`MAX_HYPERLINK_URI_BYTES`] cells each way,
//! so nothing is scanned or kept while no one points at the terminal.

use core::fmt;
use core::net::Ipv6Addr;
use std::path::PathBuf;

use gpui::http_client::Url;
use termoth_redact::{TextPiece, display_pieces};
use termoth_vt::CellRun;

use crate::selection::{
    MAX_HYPERLINK_URI_BYTES, SearchMatch, mail_fields, sanitize_hyperlink_uri, strip_ascii_prefix,
};
use crate::viewport::TerminalViewport;

const SCHEMES: [&str; 3] = ["https://", "http://", "mailto:"];
pub(crate) const CARD_WIDTH: f32 = 320.0;
// Columns of JetBrains Mono (0.6em each) inside the card's 302px: at 13px for what opens, at
// 12px for the rest. Every line is broken here and drawn at a fixed height, so no character
// can make the card taller. With these limits the card stays under 400px.
const OPEN_COLS: usize = 38;
const DETAIL_COLS: usize = 41;
/// Columns left free before a continued line, so that it never reads as a line of its own.
pub(crate) const CONTINUED_INDENT: usize = 2;
const MAX_OPEN_LINES: usize = 12;
const MAX_WRITTEN_LINES: usize = 2;
pub(crate) const MAX_ADDRESS_LINES: usize = 6;

/// What activating a link would do.
#[derive(Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// A sanitized address that may be opened.
    Open(String),
    /// An OSC 8 address the sanitizer refuses. It is only shown, never opened.
    Refused(String),
    /// A file or folder that was found on this machine.
    File(FileLink),
}

impl LinkTarget {
    /// Whether activating the link does anything.
    pub(crate) const fn opens(&self) -> bool {
        !matches!(self, Self::Refused(_))
    }
}

/// What a click on a path does. It is decided on the real path, never on the printed one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAction {
    /// Opens the file in its default app.
    Open,
    OpenFolder,
    /// Selects it in the file manager. Nothing is opened or run.
    Reveal,
}

/// Something on this disk that a printed path leads to.
#[derive(Clone, PartialEq, Eq)]
pub struct FileLink {
    /// The path after every symbolic link.
    pub path: PathBuf,
    pub action: FileAction,
}

/// Never prints the path, as [`LinkTarget`].
impl fmt::Debug for FileLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileLink")
            .field("action", &self.action)
            .finish_non_exhaustive()
    }
}

/// Text that may name a file, and the cells of it. It is a link only once the file was found.
#[derive(Clone, PartialEq, Eq)]
pub struct PathText {
    /// A path or a `file://` address, without its `:line:col`.
    pub text: String,
    pub spans: Vec<SearchMatch>,
}

/// Never prints the path, as [`LinkTarget`].
impl fmt::Debug for PathText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PathText")
            .field("text_len", &self.text.len())
            .finish_non_exhaustive()
    }
}

/// Never prints the address: terminal output may carry private links.
impl fmt::Debug for LinkTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, uri) = match self {
            Self::Open(uri) => ("Open", uri),
            Self::Refused(uri) => ("Refused", uri),
            Self::File(file) => return file.fmt(f),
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

/// The lines of the card of a link, in the order they are drawn.
#[derive(Clone, PartialEq, Eq)]
pub struct LinkCard {
    /// What opening does (`Opens host`, `Writes to user@domain`), whole and in ASCII. Empty for
    /// an address that is not opened.
    pub opens: Vec<String>,
    /// `Written as host`, for a host with characters outside ASCII.
    pub written: Vec<String>,
    /// The headers a `mailto:` address fills in.
    pub sets: Option<String>,
    /// The full address, cut with `…` after a few lines.
    pub address: Vec<String>,
}

/// Never prints the address, as [`LinkTarget`].
impl fmt::Debug for LinkCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkCard")
            .field("address_lines", &self.address.len())
            .finish_non_exhaustive()
    }
}

/// Where an address leads.
pub(crate) struct Destination<'a> {
    /// The host as the address parser reads it: ASCII, punycode where needed.
    pub(crate) host: String,
    /// The address as the parser writes it: what is opened.
    address: String,
    written: &'a str,
    opens: Vec<String>,
}

/// The address to hand to the system for `raw`: the parser's own text, whose host is the one
/// that was checked and shown, so that no other parser has to read `raw` again.
#[must_use]
pub fn address_to_open(raw: &str) -> Option<String> {
    let checked = sanitize_hyperlink_uri(raw)?;
    destination(&checked).map(|to| to.address)
}

/// `None` when the written host is not the one the parser reads (letter case, punycode and
/// the spelling of an IPv6 address aside) or has no letter or digit, or when what opens does
/// not fit the card whole.
pub(crate) fn destination(uri: &str) -> Option<Destination<'_>> {
    let (mail, rest) = match strip_ascii_prefix(uri, "mailto:") {
        Some(rest) => (true, rest),
        None => {
            let rest = SCHEMES
                .iter()
                .find_map(|scheme| strip_ascii_prefix(uri, scheme))?;
            (false, rest)
        }
    };
    // A `/` or `#` may come before the `@` of a mail address, so only `?` ends it.
    let ends: &[char] = if mail { &['?'] } else { &['/', '?', '#'] };
    let authority = rest.split(|ch| ends.contains(&ch)).next()?;
    let (user, host_port) = authority
        .rsplit_once('@')
        .map_or((None, authority), |(user, host)| (Some(user), host));
    let (written, url) = if mail {
        (host_port, Url::parse(&format!("https://{host_port}/")))
    } else {
        let end = if host_port.starts_with('[') {
            host_port.find(']')? + 1
        } else {
            host_port.find(':').unwrap_or(host_port.len())
        };
        let (written, port) = host_port.split_at_checked(end)?;
        // `:` and at most five digits; the parser checks that they are digits in range.
        if !port.is_empty() && !(port.starts_with(':') && (2..=6).contains(&port.len())) {
            return None;
        }
        (written, Url::parse(uri))
    };
    let url = url.ok()?;
    let host = url.host_str()?;
    let same = if let Some(address) = ipv6(written) {
        ipv6(host) == Some(address)
    } else if !written.chars().any(char::is_alphanumeric) {
        false
    } else if written.is_ascii() {
        written.eq_ignore_ascii_case(host)
    } else {
        idna::domain_to_unicode(host).0 == written.to_lowercase()
    };
    if !same {
        return None;
    }
    let text = match (mail, url.port()) {
        (true, _) => format!("Writes to {}@{host}", user?),
        (false, Some(port)) => format!("Opens {host}:{port}"),
        (false, None) => format!("Opens {host}"),
    };
    let address = if mail {
        let after = rest.get(authority.len()..)?;
        Url::parse(&format!("mailto:{}@{host}{after}", user?))
            .ok()?
            .into()
    } else {
        url.as_str().to_owned()
    };
    let (opens, cut) = wrap(drawn(&text, |_| false), OPEN_COLS, MAX_OPEN_LINES);
    (!cut).then(|| Destination {
        host: host.to_owned(),
        address,
        written,
        opens,
    })
}

/// The address of a bracketed IPv6 host.
fn ipv6(host: &str) -> Option<Ipv6Addr> {
    host.strip_prefix('[')?.strip_suffix(']')?.parse().ok()
}

/// What the card says about `target` before it is opened.
#[must_use]
pub fn link_card(target: &LinkTarget) -> LinkCard {
    link_card_within(target, MAX_ADDRESS_LINES)
}

/// [`link_card`] with at most `address_lines` lines of the address.
pub(crate) fn link_card_within(target: &LinkTarget, address_lines: usize) -> LinkCard {
    let (uri, to) = match target {
        LinkTarget::Open(uri) => (uri, destination(uri)),
        LinkTarget::Refused(uri) => (uri, None),
        LinkTarget::File(file) => {
            return LinkCard {
                opens: file_line(file).unwrap_or_default(),
                written: Vec::new(),
                sets: None,
                address: wrap(
                    drawn(&file.path.to_string_lossy(), plain_letter),
                    DETAIL_COLS,
                    address_lines,
                )
                .0,
            };
        }
    };
    let host = to.as_ref().map_or("", |to| to.written);
    let written = if host.is_ascii() {
        Vec::new()
    } else {
        // Never the host alone: a look-alike would read as where the link goes.
        let text = format!("Written as {host}");
        wrap(drawn(&text, |_| true), DETAIL_COLS, MAX_WRITTEN_LINES).0
    };
    let sets = to.as_ref().and_then(|_| sets_line(uri));
    // Outside ASCII only letters and numbers are drawn: those of the host, and those of a
    // known width. Any other character could pass for one it is not.
    let address = drawn(uri, |ch| {
        plain_letter(ch) || (ch.is_alphanumeric() && host.contains(ch))
    });
    LinkCard {
        written,
        sets,
        address: wrap(address, DETAIL_COLS, address_lines).0,
        opens: to.map_or_else(Vec::new, |to| to.opens),
    }
}

/// A letter or number whose width is known, so that it reads as what it is.
fn plain_letter(ch: char) -> bool {
    ch.is_alphanumeric() && certain_width(ch).is_some()
}

/// What a click does and the name of the file. `None` when the name does not fit whole: the end
/// left out could be the part that matters.
pub(crate) fn file_line(file: &FileLink) -> Option<Vec<String>> {
    let does = match file.action {
        FileAction::Open => "Open",
        FileAction::OpenFolder => "Open folder",
        FileAction::Reveal if cfg!(target_os = "macos") => "Show in Finder:",
        FileAction::Reveal if cfg!(windows) => "Show in Explorer:",
        FileAction::Reveal => "Show in file manager:",
    };
    let name = file.path.file_name().unwrap_or(file.path.as_os_str());
    let text = format!("{does} {}", name.to_string_lossy());
    let (lines, cut) = wrap(drawn(&text, plain_letter), OPEN_COLS, MAX_OPEN_LINES);
    (!cut).then_some(lines)
}

fn sets_line(uri: &str) -> Option<String> {
    let query = strip_ascii_prefix(uri, "mailto:")?.split_once('?')?.1;
    let mut names: Vec<String> = Vec::new();
    for (name, _) in mail_fields(query) {
        let name = name.to_ascii_lowercase();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty() {
        return None;
    }
    let text = format!("Also sets: {}", names.join(", "));
    wrap(drawn(&text, |_| false), DETAIL_COLS, 1).0.pop()
}

/// `text` as the pieces to draw, each with its columns. A character that is hidden, right to
/// left, or outside ASCII and not one `keeps`, is written out as `‹U+XXXX›`.
fn drawn(text: &str, keeps: impl Fn(char) -> bool) -> Vec<(String, usize)> {
    let mark = |ch: char| {
        let mark = format!("‹U+{:04X}›", u32::from(ch));
        let cols = mark.chars().count();
        (mark, cols)
    };
    let mut out = Vec::new();
    for piece in display_pieces(text) {
        match piece {
            TextPiece::Text(plain) => out.extend(plain.chars().map(|ch| {
                if ch == ' ' || ch.is_ascii_graphic() {
                    (ch.to_string(), 1)
                } else if !ch.is_ascii() && keeps(ch) {
                    (ch.to_string(), usize::from(certain_width(ch).unwrap_or(2)))
                } else {
                    mark(ch)
                }
            })),
            TextPiece::Marked { ch, .. } => out.push(mark(ch)),
            TextPiece::LineBreak => out.push(mark('\n')),
        }
    }
    out
}

/// At most `max_lines` lines of `cols` columns, those after the first [`CONTINUED_INDENT`]
/// shorter, and whether anything was left out; the last line then ends in `…`.
fn wrap(pieces: Vec<(String, usize)>, cols: usize, max_lines: usize) -> (Vec<String>, bool) {
    let join = |line: &[(String, usize)]| line.iter().map(|(text, _)| text.as_str()).collect();
    let mut lines: Vec<String> = Vec::new();
    let mut line: Vec<(String, usize)> = Vec::new();
    let mut used = 0;
    for (text, width) in pieces {
        let cols = if lines.is_empty() {
            cols
        } else {
            cols - CONTINUED_INDENT
        };
        if used + width > cols {
            if lines.len() + 1 == max_lines {
                while used >= cols {
                    used -= line.pop().map_or(used, |(_, width)| width);
                }
                line.push(("…".to_owned(), 1));
                lines.push(join(&line));
                return (lines, true);
            }
            lines.push(join(&line));
            line.clear();
            used = 0;
        }
        used += width;
        line.push((text, width));
    }
    if !line.is_empty() {
        lines.push(join(&line));
    }
    (lines, false)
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

/// The cells of a line between two blanks or other ends of an address.
struct Word {
    line: Vec<Glyph>,
    start: usize,
    end: usize,
    /// The asked cell.
    at: usize,
}

/// The word covering `(row, col)`, across soft-wrapped rows.
fn word_at(viewport: &TerminalViewport, row: u16, col: u16) -> Option<Word> {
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
    Some(Word {
        line,
        start,
        end,
        at,
    })
}

fn spans_of(glyphs: &[Glyph]) -> Vec<SearchMatch> {
    let mut spans = Vec::new();
    for glyph in glyphs {
        push_span(&mut spans, glyph.row, glyph.col_start, glyph.col_end);
    }
    spans
}

/// An `http`, `https` or `mailto` address printed as text.
fn printed_link(viewport: &TerminalViewport, row: u16, col: u16) -> Option<ViewportLink> {
    let Word {
        line,
        start,
        end,
        at,
    } = word_at(viewport, row, col)?;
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
        let spans = spans_of(address);
        return Some(ViewportLink { target, spans });
    }
    None
}

const FILE_SCHEME: &str = "file://";

const fn separates(ch: char) -> bool {
    ch == '/' || (cfg!(windows) && ch == '\\')
}

/// Characters of `text` that are the path, and those with the `:line:col` after it. What follows
/// another `:` is not part of it, as in `file:12:the line`.
fn path_lens(text: &[char]) -> (usize, usize) {
    let is_uri = starts_with_file_scheme(text);
    let mut from = if is_uri { FILE_SCHEME.len() } else { 0 };
    let drive = from + usize::from(is_uri);
    if cfg!(windows)
        && text.get(drive).is_some_and(char::is_ascii_alphabetic)
        && text.get(drive + 1) == Some(&':')
    {
        from = drive + 2;
    }
    let ends = |ch: &char| *ch == ':' || (is_uri && matches!(ch, '?' | '#'));
    let rest = text.get(from..).unwrap_or_default();
    let path = from + rest.iter().position(ends).unwrap_or(rest.len());
    let mut all = path;
    for _ in 0..2 {
        let after = text.get(all..).unwrap_or_default();
        let digits = after
            .iter()
            .skip(1)
            .take_while(|ch| ch.is_ascii_digit())
            .count();
        if after.first() != Some(&':') || digits == 0 {
            break;
        }
        all += 1 + digits;
    }
    (path, all)
}

fn starts_with_file_scheme(text: &[char]) -> bool {
    text.len() > FILE_SCHEME.len()
        && FILE_SCHEME
            .chars()
            .zip(text)
            .all(|(want, ch)| ch.eq_ignore_ascii_case(&want))
}

/// The text covering `(row, col)` that may name a file: an OSC 8 `file:` address, or a printed
/// path or `file://` address. The disk is not looked at here.
#[must_use]
pub fn path_at(viewport: &TerminalViewport, row: u16, col: u16) -> Option<PathText> {
    match link_at(viewport, row, col) {
        Some(ViewportLink {
            target: LinkTarget::Refused(raw),
            spans,
        }) => {
            let chars: Vec<char> = raw.chars().collect();
            let path = chars.get(..path_lens(&chars).0)?;
            return starts_with_file_scheme(path).then(|| PathText {
                text: path.iter().collect(),
                spans,
            });
        }
        Some(_) => return None,
        None => {}
    }

    let Word {
        line,
        start,
        end,
        at,
    } = word_at(viewport, row, col)?;
    let word = line.get(start..end)?;
    let at = at - start;
    let parts = |g: &Glyph| matches!(g.ch, '=' | ',' | ';' | '\'' | '*');
    let mut from = word.get(..at)?.iter().rposition(parts).map_or(0, |i| i + 1);
    // `Update(src/main.rs)` holds a path; the brackets of `app/(group)/page.tsx` are part of one.
    for (index, glyph) in word.iter().enumerate().take(at).skip(from) {
        if separates(glyph.ch) {
            break;
        }
        if matches!(glyph.ch, '(' | '[' | '{') {
            from = index + 1;
        }
    }
    let rest = word.get(from..)?;
    let rest = rest.get(..rest.iter().position(parts).unwrap_or(rest.len()))?;
    let rest = rest.get(..address_len(rest, false))?;
    let chars: Vec<char> = rest.iter().map(|g| g.ch).collect();
    let (path, all) = path_lens(&chars);
    let found = rest.get(..all)?;
    let text: String = chars.get(..path)?.iter().collect();

    let in_other_address = !starts_with_file_scheme(&chars)
        && word
            .windows(3)
            .any(|three| three.iter().map(|g| g.ch).eq("://".chars()));
    // A bare word is not a path, even when a folder has that name.
    let path_like = all > path || text.chars().any(|ch| separates(ch) || ch == '.');
    (from + all > at
        && !in_other_address
        && path_like
        && text.len() <= MAX_HYPERLINK_URI_BYTES
        && text.chars().any(char::is_alphanumeric)
        // As for an address: cut by what printed it, or in doubt.
        && found.iter().all(|g| g.certain && g.ch != '…'))
    .then(|| PathText {
        text,
        spans: spans_of(found),
    })
}
