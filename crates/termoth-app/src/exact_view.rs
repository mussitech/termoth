//! The exact command of the one open approval card.
//!
//! This state is the only place the app keeps that unredacted text. It is dropped as soon as
//! [`ExactViewState::sync`] sees that the card is no longer the one on screen. `Debug` prints sizes
//! only, and nothing here has `Display`. The copies are freed, not overwritten: the repo has no
//! zeroizing helper.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{ScrollHandle, UniformListScrollHandle, point, px};
use termoth_protocol::{ApprovalId, ExactCommand};
use termoth_redact::{TextPiece, display_pieces};

/// One approval as the daemon knows it, on one connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExactTarget {
    pub approval_id: ApprovalId,
    pub digest: [u8; 32],
    pub connection_generation: u64,
}

/// The daemon's answer to one request.
#[derive(Debug)]
pub enum ExactReply {
    Command(Box<ExactCommand>),
    /// The daemon has no exact command for this approval.
    Unavailable,
    /// The request itself failed.
    Failed,
}

/// What one stretch of a drawn row is, so that a mark never reads as text of the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanKind {
    Text,
    /// A character drawn as its code point.
    Mark,
    /// A sign added by the screen: the end of a real line, or an empty argument.
    Sign,
}

/// A run of this many spaces is drawn as a mark with its length.
const SPACE_RUN_MARK: usize = 8;
/// A run of this many blank lines is drawn as one mark.
const BLANK_RUN_MARK: usize = 3;
/// A run of this many of the same hidden character is drawn as one mark.
const CHAR_RUN_MARK: usize = 4;
/// Combining marks drawn on one base before the next one is written out.
const MARKS_PER_BASE: usize = 2;

/// What one segment of the command is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentKind {
    /// The payload field the next segments come from.
    Field,
    /// One string of the command, with its place when the field is an argument list.
    Word(Option<usize>),
}

/// One string as it is drawn, before it is wrapped.
#[derive(Clone, PartialEq, Eq)]
pub struct Segment {
    pub kind: SegmentKind,
    pub text: String,
    /// In order, covering all of `text`.
    pub spans: Vec<(Range<usize>, SpanKind)>,
    /// A run of spaces that opens a line stays as it is up to this many.
    kept_indent: usize,
}

impl fmt::Debug for Segment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Segment({} bytes)", self.text.len())
    }
}

/// The places where `text` goes to another line, for whichever program reads it.
#[must_use]
pub fn line_breaks(text: &str) -> usize {
    let mut after_return = false;
    text.chars()
        .filter(|&ch| {
            let pair = after_return && ch == '\n';
            after_return = ch == '\r';
            !pair && matches!(ch, '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
        })
        .count()
}

/// The lines a person approves. An argument list is one line, plus the breaks inside its words;
/// every other string has its own lines, where a last line break starts none.
fn command_lines(command: &ExactCommand) -> usize {
    command
        .parts
        .iter()
        .map(|part| {
            let words = part.words.iter().map(|word| word.expose());
            if part.argv {
                1 + words.map(line_breaks).sum::<usize>()
            } else {
                words
                    .map(|text| {
                        let body = text
                            .strip_suffix("\r\n")
                            .or_else(|| text.strip_suffix('\n'))
                            .unwrap_or(text);
                        1 + line_breaks(body)
                    })
                    .sum()
            }
        })
        .sum()
}

/// One line on screen: a stretch of one segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayRow {
    pub segment: usize,
    pub range: Range<usize>,
}

/// The two places a card can be open. Each scrolls and wraps on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExactSurface {
    AsksHub,
    AgentView,
}

#[derive(Default)]
struct Surface {
    scroll: UniformListScrollHandle,
    /// The rows at the last width drawn.
    wrapped: Option<(f32, Rc<Vec<DisplayRow>>)>,
    /// The advance of each character measured so far.
    widths: HashMap<char, f32>,
    /// How the last frame showed the block, for the paging keys.
    paging: Option<Paging>,
    /// The command was drawn here at least once.
    drawn: bool,
    /// When drawing it first changed the block's height.
    resized_at: Option<Instant>,
    /// What the last frame left off screen.
    out_of_view: Option<OutOfView>,
}

/// Why the last frame did not show the whole command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutOfView {
    /// It is longer than its block.
    Longer,
    /// The list around the block cuts it: all of it, or rows of a command that fits the block.
    ScrolledAway,
}

/// Where the rows of a drawn block are, against the list around it.
#[derive(Clone)]
pub(crate) struct Paging {
    pub list: ScrollHandle,
    pub row_height: f32,
    /// Height of the block's row area that is on screen.
    pub visible: f32,
    /// Height cut off by the list: of the block from its top, and of the row area at its bottom.
    pub hidden_above: f32,
    pub hidden_below: f32,
    /// A page key already moved something by these numbers.
    pub used: bool,
}

/// A command prepared for drawing.
pub struct ExactLines {
    pub segments: Vec<Segment>,
    missing_notice: Option<String>,
    /// Lines of the command itself, however they wrap on screen.
    line_count: usize,
    surfaces: [RefCell<Surface>; 2],
}

impl PartialEq for ExactLines {
    fn eq(&self, other: &Self) -> bool {
        self.segments == other.segments && self.missing_notice == other.missing_notice
    }
}

impl Eq for ExactLines {}

impl fmt::Debug for ExactLines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ExactLines({} segments)", self.segments.len())
    }
}

impl ExactLines {
    fn new(command: &ExactCommand) -> Self {
        let mut segments = Vec::new();
        for part in &command.parts {
            segments.push(drawn(SegmentKind::Field, &part.field));
            for (index, word) in part.words.iter().enumerate() {
                let number = part.argv.then_some(index + 1);
                segments.push(drawn(SegmentKind::Word(number), word.expose()));
            }
        }
        Self {
            segments,
            line_count: command_lines(command),
            missing_notice: (!command.is_complete()).then(|| {
                format!(
                    "INCOMPLETE, NOT THE WHOLE COMMAND: {} bytes not shown, {} arguments left out entirely",
                    command.missing_bytes, command.missing_words
                )
            }),
            surfaces: Default::default(),
        }
    }

    /// How many lines the command has, as the label says it: a command that was cut has at
    /// least what is here.
    #[must_use]
    pub fn lines_label(&self) -> String {
        let count = self.line_count;
        let unit = if count == 1 { "line" } else { "lines" };
        if self.missing_notice.is_some() {
            format!("AT LEAST {count} {unit}")
        } else {
            format!("{count} {unit}")
        }
    }

    /// The warning for a command that was cut, `None` only when all of it is here.
    #[must_use]
    pub fn missing_notice(&self) -> Option<&str> {
        self.missing_notice.as_deref()
    }

    fn surface(&self, surface: ExactSurface) -> &RefCell<Surface> {
        let [hub, agent_view] = &self.surfaces;
        match surface {
            ExactSurface::AsksHub => hub,
            ExactSurface::AgentView => agent_view,
        }
    }

    #[must_use]
    pub fn scroll_handle(&self, surface: ExactSurface) -> UniformListScrollHandle {
        self.surface(surface).borrow().scroll.clone()
    }

    pub(crate) fn set_paging(&self, surface: ExactSurface, paging: Paging) {
        self.surface(surface).borrow_mut().paging = Some(paging);
    }

    pub(crate) fn set_out_of_view(&self, surface: ExactSurface, out: Option<OutOfView>) {
        self.surface(surface).borrow_mut().out_of_view = out;
    }

    #[must_use]
    pub(crate) fn out_of_view(&self, surface: ExactSurface) -> Option<OutOfView> {
        self.surface(surface).borrow().out_of_view
    }

    /// Records a frame of the command; `resized` counts only on the first one.
    pub(crate) fn note_drawn(&self, surface: ExactSurface, resized: Option<Instant>) {
        let mut state = self.surface(surface).borrow_mut();
        if !state.drawn {
            state.drawn = true;
            state.resized_at = resized;
        }
    }

    /// The rows for `width`, wrapped again only when the width changed.
    pub fn rows(
        &self,
        surface: ExactSurface,
        width: f32,
        gutter: f32,
        mut measure: impl FnMut(char) -> f32,
    ) -> Rc<Vec<DisplayRow>> {
        let mut state = self.surface(surface).borrow_mut();
        let Surface {
            wrapped, widths, ..
        } = &mut *state;
        let mut char_width = |ch| *widths.entry(ch).or_insert_with(|| measure(ch));
        // One character of slack, so that rounding never pushes the end of a row out of view.
        let width = width - char_width('m');
        if let Some((held, rows)) = wrapped
            && (*held - width).abs() < 0.5
        {
            return Rc::clone(rows);
        }
        let rows = Rc::new(wrap(&self.segments, width, gutter, char_width));
        *wrapped = Some((width, Rc::clone(&rows)));
        rows
    }
}

/// Splits the segments into lines no wider than `width`, words also giving up `gutter`. Every byte
/// of every segment is in exactly one row, in order.
fn wrap(
    segments: &[Segment],
    width: f32,
    gutter: f32,
    mut char_width: impl FnMut(char) -> f32,
) -> Vec<DisplayRow> {
    let mut rows = Vec::new();
    for (segment, Segment { kind, text, .. }) in segments.iter().enumerate() {
        let limit = match kind {
            SegmentKind::Field => width,
            SegmentKind::Word(_) => width - gutter,
        };
        let (mut start, mut used) = (0, 0.0);
        for (index, ch) in text.char_indices() {
            if ch == '\n' {
                let end = index + 1;
                rows.push(DisplayRow {
                    segment,
                    range: start..end,
                });
                (start, used) = (end, 0.0);
                continue;
            }
            let advance = char_width(ch);
            // A combining mark stays with its base.
            if used + advance > limit && index > start && !is_combining(ch) {
                rows.push(DisplayRow {
                    segment,
                    range: start..index,
                });
                (start, used) = (index, 0.0);
            }
            used += advance;
        }
        if start < text.len() {
            rows.push(DisplayRow {
                segment,
                range: start..text.len(),
            });
        }
    }
    rows
}

/// How many rows start or end below the visible area. `offset_y` is zero or negative.
#[must_use]
pub fn rows_below(rows: usize, row_height: f32, viewport_height: f32, offset_y: f32) -> usize {
    if row_height <= 0.0 {
        return rows;
    }
    let seen = ((viewport_height - offset_y + 0.5) / row_height).floor();
    // `as` saturates, and `seen` is a whole number of rows.
    rows.saturating_sub(seen.max(0.0) as usize)
}

/// What of a block's rows the person cannot see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowsOnScreen {
    /// Rows the block has still to scroll to.
    pub below: usize,
    /// Rows of the block's current view that are off screen, at the top or the bottom.
    pub clipped: usize,
    /// PageDown would move something: the block's rows while at least one is on screen, else the
    /// list around it while the view is cut off at the bottom.
    pub page_down: bool,
}

/// `band` is the part of the row area that is on screen, measured from the top of that area.
#[must_use]
pub fn rows_on_screen(
    rows: usize,
    row_height: f32,
    viewport_height: f32,
    offset_y: f32,
    band: Range<f32>,
) -> RowsOnScreen {
    let below = rows_below(rows, row_height, viewport_height, offset_y);
    // `as` saturates. A row scrolled half out of the block is still part of its view.
    let first = ((0.5 - offset_y) / row_height).floor().max(0.0) as usize;
    let clipped = (first..rows - below)
        .filter(|row| {
            let top = *row as f32 * row_height + offset_y;
            top.max(0.0) < band.start - 0.5
                || (top + row_height).min(viewport_height) > band.end + 0.5
        })
        .count();
    let paged = below > 0 && band.end - band.start >= row_height - 0.5;
    let page_down = paged || viewport_height - band.end > 0.5;
    RowsOnScreen {
        below,
        clipped,
        page_down,
    }
}

fn is_combining(ch: char) -> bool {
    matches!(
        ch,
        '\u{0300}'..='\u{036F}'
            | '\u{0483}'..='\u{0489}'
            | '\u{0E31}'
            | '\u{0E34}'..='\u{0E3A}'
            | '\u{0E47}'..='\u{0E4E}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{2DE0}'..='\u{2DFF}'
            | '\u{302A}'..='\u{302F}'
            | '\u{3099}'..='\u{309A}'
            | '\u{A66F}'..='\u{A672}'
            | '\u{A674}'..='\u{A67D}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

impl Segment {
    fn push(&mut self, kind: SpanKind, piece: &str) {
        if piece.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(piece);
        match self.spans.last_mut() {
            Some((range, last)) if *last == kind => range.end = self.text.len(),
            _ => self.spans.push((start..self.text.len(), kind)),
        }
    }

    fn push_code_points(&mut self, ch: char, count: usize) {
        let code = u32::from(ch);
        if count >= CHAR_RUN_MARK {
            self.push(SpanKind::Mark, &format!("‹U+{code:04X} ×{count}›"));
        } else {
            for _ in 0..count {
                self.push(SpanKind::Mark, &format!("‹U+{code:04X}›"));
            }
        }
    }

    /// One real line: hidden characters written out, long space runs and piled marks counted.
    fn push_line(&mut self, line: &str) {
        let mut hidden: Option<(char, usize)> = None;
        for piece in display_pieces(line) {
            if let TextPiece::Marked { ch, .. } = piece {
                match &mut hidden {
                    Some((held, count)) if *held == ch => *count += 1,
                    _ => {
                        if let Some((held, count)) = hidden.replace((ch, 1)) {
                            self.push_code_points(held, count);
                        }
                    }
                }
                continue;
            }
            if let Some((held, count)) = hidden.take() {
                self.push_code_points(held, count);
            }
            if let TextPiece::Text(plain) = piece {
                self.push_plain(plain);
            }
        }
        if let Some((held, count)) = hidden {
            self.push_code_points(held, count);
        }
    }

    fn push_plain(&mut self, plain: &str) {
        let opens_line = self.text.is_empty() || self.text.ends_with('\n');
        let (mut copied, mut spaces, mut marks) = (0, 0, None::<usize>);
        // The closing `None` ends a run of spaces at the end of the piece.
        let chars = plain.char_indices().map(|(at, ch)| (at, Some(ch)));
        for (at, ch) in chars.chain([(plain.len(), None)]) {
            if ch == Some(' ') {
                spaces += 1;
            } else {
                // Spaces with nothing after them are not indentation.
                let indent =
                    ch.is_some() && opens_line && at == spaces && spaces <= self.kept_indent;
                if spaces >= SPACE_RUN_MARK && !indent {
                    self.push(SpanKind::Text, plain.get(copied..at - spaces).unwrap_or(""));
                    self.push(SpanKind::Mark, &format!("‹space ×{spaces}›"));
                    copied = at;
                    // The mark is not a base the command wrote.
                    marks = None;
                }
                spaces = 0;
            }
            let Some(ch) = ch else { break };
            if !is_combining(ch) {
                marks = Some(0);
                continue;
            }
            match &mut marks {
                Some(count) if *count < MARKS_PER_BASE => *count += 1,
                _ => {
                    self.push(SpanKind::Text, plain.get(copied..at).unwrap_or(""));
                    self.push_code_points(ch, 1);
                    copied = at + ch.len_utf8();
                    marks = None;
                }
            }
        }
        self.push(SpanKind::Text, plain.get(copied..).unwrap_or(""));
    }
}

/// `text` with every character that could hide or reorder something written out, and every long
/// stretch of nothing counted.
fn drawn(kind: SegmentKind, text: &str) -> Segment {
    drawn_indented(kind, text, 0)
}

/// [`drawn`] for text a person reads as text, such as a plan: indentation up to `kept_indent`
/// spaces is left as it is. Above zero, real line breaks get no `↵`, since they are lines here,
/// and a text of nothing but blanks is marked, since it would look empty.
pub(crate) fn drawn_indented(kind: SegmentKind, text: &str, kept_indent: usize) -> Segment {
    let mut out = Segment {
        kind,
        text: String::new(),
        spans: Vec::new(),
        kept_indent,
    };
    let prose = kept_indent > 0;
    if prose && !text.is_empty() && text.chars().all(char::is_whitespace) {
        let unit = if text.bytes().all(|byte| byte == b' ') {
            "space"
        } else {
            "blank"
        };
        let mark = format!("‹{unit} ×{}›", text.chars().count());
        out.push(SpanKind::Mark, &mark);
        return out;
    }
    let line_sign = if prose { "" } else { "↵" };
    let blank = |line: &str| line.bytes().all(|byte| byte == b' ');
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        // The last piece has no line break after it, so it is never part of a blank run.
        if lines.peek().is_some() && blank(line) {
            let mut run = vec![line];
            while let Some(next) = lines.next_if(|next| blank(next)) {
                run.push(next);
                if lines.peek().is_none() {
                    break;
                }
            }
            let tail = if lines.peek().is_none() {
                run.pop()
            } else {
                None
            };
            if run.len() >= BLANK_RUN_MARK {
                let spaces: usize = run.iter().map(|line| line.len()).sum();
                let (count, extra) = (run.len(), format!(", space ×{spaces}"));
                let extra = if spaces == 0 { "" } else { &extra };
                out.push(SpanKind::Mark, &format!("‹blank line ×{count}{extra}›"));
                out.push(SpanKind::Sign, line_sign);
                out.push(SpanKind::Text, "\n");
            } else {
                for line in run {
                    out.push_line(line);
                    out.push(SpanKind::Sign, line_sign);
                    out.push(SpanKind::Text, "\n");
                }
            }
            if let Some(tail) = tail {
                out.push_line(tail);
            }
            continue;
        }
        out.push_line(line);
        if lines.peek().is_some() {
            out.push(SpanKind::Sign, line_sign);
            out.push(SpanKind::Text, "\n");
        }
    }
    if text.is_empty() {
        out.push(SpanKind::Sign, "(empty)");
    }
    out
}

/// What the open card shows in place of the exact command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExactContent {
    Loading,
    Ready(Rc<ExactLines>),
    Unavailable,
    Failed,
}

/// The exact command held for the open card, if any.
#[derive(Debug, Default)]
pub struct ExactViewState {
    held: Option<(ExactTarget, ExactContent)>,
}

impl ExactViewState {
    /// Makes the held command match the card on screen, dropping any other. Returns the target to
    /// request, when it is a new one.
    pub fn sync(&mut self, target: Option<ExactTarget>) -> Option<ExactTarget> {
        if self.held.as_ref().map(|(held, _)| *held) == target {
            return None;
        }
        self.held = target.map(|target| (target, ExactContent::Loading));
        target
    }

    /// Whether `reply` is for the card on screen and still counts. A command also replaces an
    /// earlier failure, which may be the late answer to an older request.
    #[must_use]
    pub fn takes(&self, target: ExactTarget, reply: &ExactReply) -> bool {
        self.held.as_ref().is_some_and(|(held, content)| {
            let waiting = match content {
                ExactContent::Loading => true,
                ExactContent::Ready(_) => false,
                ExactContent::Unavailable | ExactContent::Failed => {
                    matches!(reply, ExactReply::Command(_))
                }
            };
            *held == target && waiting
        })
    }

    /// Takes a reply only if [`Self::takes`] says so.
    pub fn apply(&mut self, target: ExactTarget, reply: ExactReply) {
        if !self.takes(target, &reply) {
            return;
        }
        let Some((_, content)) = self.held.as_mut() else {
            return;
        };
        *content = match reply {
            ExactReply::Command(command) => ExactContent::Ready(Rc::new(ExactLines::new(&command))),
            ExactReply::Unavailable => ExactContent::Unavailable,
            ExactReply::Failed => ExactContent::Failed,
        };
    }

    /// Pages the held command on `surface`: first the block's own rows, then the list around it
    /// while rows are still off screen. One step per drawn frame: a press before the next one is
    /// swallowed. `false` when there is nothing to scroll.
    pub fn scroll_page(&self, surface: ExactSurface, down: bool) -> bool {
        let Some((_, ExactContent::Ready(lines))) = &self.held else {
            return false;
        };
        let mut state = lines.surface(surface).borrow_mut();
        let block = state.scroll.0.borrow().base_handle.clone();
        let Some(paging) = &mut state.paging else {
            return false;
        };
        if paging.used {
            return true;
        }
        let max = block.max_offset().y;
        let offset = block.offset();
        let row = paging.row_height;
        let sign = if down { -1.0 } else { 1.0 };
        let more = if down {
            offset.y > px(0.5) - max
        } else {
            offset.y < px(-0.5)
        };
        if more && paging.visible >= row - 0.5 {
            // By what is on screen, with one row kept, so that no row is jumped over.
            let page = (((paging.visible + 0.5) / row).floor() - 1.0).max(1.0) * row;
            let next = offset.y + px(sign * page);
            block.set_offset(point(offset.x, next.max(-max).min(px(0.0))));
            paging.used = true;
            return true;
        }
        let hidden = if down {
            paging.hidden_below
        } else {
            paging.hidden_above
        };
        if hidden > 0.5 {
            let list = &paging.list;
            let page = (f32::from(list.bounds().size.height) - row).max(row);
            let offset = list.offset();
            let next = offset.y + px(sign * hidden.min(page));
            list.set_offset(point(offset.x, next.max(-list.max_offset().y).min(px(0.0))));
            paging.used = true;
            return true;
        }
        max > px(0.0)
    }

    /// Whether the command, on being drawn, resized its block less than `window` ago.
    #[must_use]
    pub fn resized_within(&self, window: Duration) -> bool {
        let Some((_, ExactContent::Ready(lines))) = &self.held else {
            return false;
        };
        lines.surfaces.iter().any(|surface| {
            let at = surface.borrow().resized_at;
            at.is_some_and(|at| at.elapsed() < window)
        })
    }

    /// The content for `approval_id`, if it is the one held.
    #[must_use]
    pub fn content(&self, approval_id: ApprovalId) -> Option<&ExactContent> {
        self.held
            .as_ref()
            .filter(|(held, _)| held.approval_id == approval_id)
            .map(|(_, content)| content)
    }
}

#[cfg(test)]
mod tests {
    use termoth_protocol::{ExactPart, ExactText};

    use super::*;

    fn target(id: u64) -> ExactTarget {
        ExactTarget {
            approval_id: ApprovalId(id),
            digest: [1; 32],
            connection_generation: 1,
        }
    }

    fn reply(missing_bytes: u64) -> ExactReply {
        ExactReply::Command(Box::new(ExactCommand {
            parts: vec![ExactPart {
                field: "command".to_owned(),
                argv: false,
                words: vec![ExactText::new("ls".to_owned())],
            }],
            missing_bytes,
            missing_words: 0,
        }))
    }

    #[test]
    fn the_approval_counts_the_commands_lines_and_never_fewer() {
        let part = |argv, words: &[&str]| ExactPart {
            field: "command".to_owned(),
            argv,
            words: words
                .iter()
                .map(|word| ExactText::new((*word).to_owned()))
                .collect(),
        };
        let lines = |parts| {
            command_lines(&ExactCommand {
                parts,
                missing_bytes: 0,
                missing_words: 0,
            })
        };
        assert_eq!(lines(vec![part(false, &["ls\n"])]), 1);
        assert_eq!(lines(vec![part(false, &["a\r\nb\rc\u{2028}d"])]), 4);
        assert_eq!(lines(vec![part(true, &["sh", "-c", "a\n", "b"])]), 2);
    }

    #[test]
    fn a_late_reply_is_ignored_and_the_text_goes_with_the_card() {
        let mut view = ExactViewState::default();
        view.sync(Some(target(1)));
        view.sync(Some(target(2)));
        view.apply(target(1), reply(0));
        assert_eq!(view.content(ApprovalId(2)), Some(&ExactContent::Loading));
        assert_eq!(view.content(ApprovalId(1)), None);

        view.apply(target(2), reply(0));
        view.sync(None);
        view.apply(target(2), reply(0));
        assert_eq!(view.content(ApprovalId(2)), None);
    }

    #[test]
    fn a_cut_command_always_carries_its_warning() {
        for (missing_bytes, warned) in [(0, false), (7, true)] {
            let mut view = ExactViewState::default();
            view.sync(Some(target(1)));
            view.apply(target(1), reply(missing_bytes));
            let Some(ExactContent::Ready(lines)) = view.content(ApprovalId(1)) else {
                panic!("no command held");
            };
            assert_eq!(lines.missing_notice().is_some(), warned);
        }
    }

    #[test]
    fn wrapped_rows_lose_nothing_and_a_hidden_tail_is_counted() {
        let word = format!(
            "ls{}; curl x\n\n\n\n\nrm\t\t\t\t a\u{301}\u{301}\u{301}",
            " ".repeat(400)
        );
        let segment = drawn(SegmentKind::Word(None), &word);
        assert_eq!(
            segment.text,
            "ls‹space ×400›; curl x↵\n‹blank line ×4›↵\nrm‹U+0009 ×4› a\u{301}\u{301}‹U+0301›"
        );
        let rows = wrap(std::slice::from_ref(&segment), 10.0, 2.0, |_| 1.0);
        let joined: String = rows
            .iter()
            .filter_map(|row| segment.text.get(row.range.clone()))
            .collect();
        assert_eq!(joined, segment.text);

        assert_eq!(rows_below(rows.len(), 16.0, 32.0, 0.0), rows.len() - 2);
        assert_eq!(rows_below(rows.len(), 16.0, 32.0, -16.0), rows.len() - 3);
        assert_eq!(rows_below(2, 16.0, 32.0, 0.0), 0);
    }

    #[test]
    fn a_second_page_step_waits_for_the_next_frame() {
        let mut view = ExactViewState::default();
        view.sync(Some(target(1)));
        view.apply(target(1), reply(0));
        let Some(ExactContent::Ready(lines)) = view.content(ApprovalId(1)) else {
            panic!("no command held");
        };
        let list = ScrollHandle::new();
        lines.set_paging(
            ExactSurface::AsksHub,
            Paging {
                list: list.clone(),
                row_height: 16.0,
                visible: 0.0,
                hidden_above: 100.0,
                hidden_below: 0.0,
                used: false,
            },
        );
        let start = point(px(0.0), px(-200.0));

        list.set_offset(start);
        assert!(view.scroll_page(ExactSurface::AsksHub, false));
        assert_ne!(list.offset(), start);

        list.set_offset(start);
        assert!(view.scroll_page(ExactSurface::AsksHub, false));
        assert_eq!(list.offset(), start);
    }

    #[test]
    fn a_row_off_screen_is_never_counted_as_shown() {
        // In a view of 10 rows: rows scrolled past, visible band in rows, rows to scroll to,
        // rows clipped.
        // The last column is whether PageDown moves something; the status names PageUp when not.
        for (case, rows, past, top, bottom, below, clipped, page_down) in [
            ("whole block visible", 10, 0, 0, 10, 0, 0, false),
            ("bottom clipped", 10, 0, 0, 4, 0, 6, true),
            ("top clipped", 10, 0, 4, 10, 0, 4, false),
            ("scrolled to the end, clipped", 20, 10, 0, 4, 0, 6, true),
            ("more to scroll, clipped", 20, 0, 0, 4, 10, 6, true),
            ("more to scroll, top clipped", 20, 0, 4, 10, 10, 4, true),
            ("outside, under the list", 10, 0, 0, 0, 0, 10, true),
            ("outside, over the list", 10, 0, 10, 10, 0, 10, false),
            (
                "outside, over the list, more to scroll",
                20,
                0,
                10,
                10,
                10,
                10,
                false,
            ),
        ] {
            let row = 16.0;
            let at = |rows: u16| f32::from(rows) * row;
            assert_eq!(
                rows_on_screen(rows, row, at(10), -at(past), at(top)..at(bottom)),
                RowsOnScreen {
                    below,
                    clipped,
                    page_down
                },
                "{case}"
            );
        }
    }
}
