//! Holds the text of a grid row to its columns, whatever the fonts drawing it advance.

use std::sync::Arc;

use gpui::{
    LineLayout, Pixels, ShapedGlyph, ShapedLine, ShapedRun, SharedString, TextRun, Window, point,
    px,
};
use termoth_vt::{CellRun, RunCells};

use crate::cells::walk_cells;

/// How far, in pixels, a glyph may land from its column before it is moved there.
const DRIFT: f32 = 0.5;

/// Where a cell's text starts in the text of a line, and its column.
pub(super) type Cell = (usize, u16);

/// Adds the cells of one cell run, whose text starts at `base` in the line, to `cells`. A run
/// that does not say where its cells are is held together as one.
pub(super) fn push_cells(run: &CellRun, base: usize, cells: &mut Vec<Cell>) {
    if run.cells == RunCells::Unmarked {
        cells.push((base, run.start_col));
        return;
    }
    walk_cells(run, |cell| cells.push((base + cell.at, cell.col)));
}

/// Whether the character is written from right to left.
fn is_right_to_left(ch: char) -> bool {
    matches!(
        ch,
        '\u{0590}'..='\u{08FF}'
            | '\u{200F}'
            | '\u{202B}'
            | '\u{202E}'
            | '\u{2067}'
            | '\u{FB1D}'..='\u{FDFF}'
            | '\u{FE70}'..='\u{FEFC}'
            | '\u{10800}'..='\u{10FFF}'
            | '\u{1E800}'..='\u{1EFFF}'
    )
}

/// Whether the character is an accent stacked on its letter. Its glyph may sit a little left of
/// the letter's without being drawn before it, so it does not say where a cell starts.
fn is_stacked_accent(ch: char) -> bool {
    matches!(
        ch,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
            // Cyrillic and Thai.
            | '\u{0483}'..='\u{0487}'
            | '\u{0E31}'
            | '\u{0E34}'..='\u{0E3A}'
            | '\u{0E47}'..='\u{0E4E}'
    )
}

/// Where a stretch of a shaped line has to move to stay on the grid: the byte its text starts
/// at, and how far its glyphs go.
type Shift = (usize, f32);

/// Where the leftmost and the rightmost of some glyphs landed.
type Span = (f32, f32);

fn joined((left, right): Span, (other_left, other_right): Span) -> Span {
    (left.min(other_left), right.max(other_right))
}

/// Cells that can only move together: where their text starts, the column of the first, and
/// where their glyphs landed.
struct Group {
    at: usize,
    col: u16,
    span: Span,
}

/// The cells of a line, those drawn out of the order of their text held together: in some
/// scripts the vowel sign of one cell is drawn before the letter of the cell ahead of it. A cell
/// with no glyph of its own, as in a ligature, stays with the one before it.
fn groups(cells: &[Cell], xs: &[Option<Span>]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for (i, &(at, col)) in cells.iter().enumerate() {
        let end = cells.get(i + 1).map_or(xs.len(), |&(next, _)| next);
        let glyphs = xs.get(at..end).into_iter().flatten().flatten();
        let Some(span) = glyphs.copied().reduce(joined) else {
            continue;
        };
        let mut group = Group { at, col, span };
        // Each group is joined at most once, so a line costs no more than its length.
        while let Some(before) = groups.pop_if(|before| group.span.0 < before.span.1 - DRIFT) {
            group = Group {
                span: joined(before.span, group.span),
                ..before
            };
        }
        groups.push(group);
    }
    groups
}

/// The shifts a shaped line needs, one for each group at which it leaves the grid. `xs` holds,
/// by byte of the text, where the glyphs starting there landed. A group starts at the leftmost
/// of all its glyphs: a vowel sign may be drawn before the letter it is typed after.
fn shifts(cells: &[Cell], xs: &[Option<Span>], cell_w: f32) -> Vec<Shift> {
    let Some(&(first_at, first_col)) = cells.first() else {
        return Vec::new();
    };
    let mut shifts = Vec::new();
    let mut anchor: Option<(f32, u16)> = None;
    for Group { at, col, span } in groups(cells, xs) {
        let x = span.0;
        // A first cell with no glyph to go by leaves the line's own start as the anchor.
        if anchor.is_none() && at != first_at {
            anchor = Some((0.0, first_col));
        }
        if let Some((from_x, from_col)) = anchor {
            let expected = f32::from(col.saturating_sub(from_col)) * cell_w;
            if (x - from_x - expected).abs() <= DRIFT {
                continue;
            }
            let column_x = f32::from(col.saturating_sub(first_col)) * cell_w;
            shifts.push((at, column_x - x));
        }
        anchor = Some((x, col));
    }
    shifts
}

/// The same line with each glyph moved as the stretch of text it comes from says. `shifts` is in
/// text order; the text before the first one stays.
fn shifted(line: &LineLayout, shifts: &[Shift]) -> LineLayout {
    let shift_of = |index: usize| {
        let after = shifts.partition_point(|&(at, _)| at <= index);
        let shift = after.checked_sub(1).and_then(|i| shifts.get(i));
        px(shift.map_or(0.0, |&(_, by)| by))
    };
    let moved = |glyph: &ShapedGlyph| ShapedGlyph {
        position: point(glyph.position.x + shift_of(glyph.index), glyph.position.y),
        ..glyph.clone()
    };
    LineLayout {
        font_size: line.font_size,
        width: line.width + shift_of(line.len),
        ascent: line.ascent,
        descent: line.descent,
        runs: line
            .runs
            .iter()
            .map(|run| ShapedRun {
                font_id: run.font_id,
                glyphs: run.glyphs.iter().map(moved).collect(),
            })
            .collect(),
        len: line.len,
    }
}

/// Shapes a line of cells with every glyph on its column, and gives the column the line starts
/// at. A line with right-to-left text is left as shaped: moved apart, it would not be in reading
/// order.
pub(super) fn shape_on_grid(
    text: SharedString,
    runs: &[TextRun],
    cells: &[Cell],
    font_size: Pixels,
    cell_w: Pixels,
    window: &Window,
) -> Option<(u16, ShapedLine)> {
    let &(_, first_col) = cells.first()?;
    let mut line = window.text_system().shape_line(text, font_size, runs, None);
    if line.text.chars().any(is_right_to_left) {
        return Some((first_col, line));
    }
    let mut xs = vec![None; line.text.len()];
    for glyph in line.runs.iter().flat_map(|run| run.glyphs.iter()) {
        let rest = line.text.get(glyph.index..).unwrap_or_default();
        if !rest.starts_with(is_stacked_accent)
            && let Some(x) = xs.get_mut(glyph.index)
        {
            let at = glyph.position.x.as_f32();
            *x = Some(x.map_or((at, at), |span| joined(span, (at, at))));
        }
    }
    let shifts = shifts(cells, &xs, cell_w.as_f32());
    if !shifts.is_empty() {
        // The layout is shared with GPUI's cache, so the moved one is this line's own.
        let layout = shifted(&line, &shifts);
        *line = Arc::new(layout);
    }
    Some((first_col, line))
}
