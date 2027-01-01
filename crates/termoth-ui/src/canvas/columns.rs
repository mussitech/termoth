//! Holds the text of a grid row to its columns, whatever the fonts drawing it advance.

use core::ops::Range;

use gpui::{Pixels, ShapedLine, SharedString, TextRun, Window};
use termoth_vt::{CellRun, RunCells};

use crate::cells::walk_cells;

/// How far, in pixels, a glyph may land from its column before it is shaped apart.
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

/// The cells at which a shaped line has left the grid, where a piece of its own has to start.
/// `xs` holds, by byte of the text, where the glyph starting there landed.
fn breaks(cells: &[Cell], xs: &[Option<f32>], cell_w: f32) -> Vec<Cell> {
    let mut cuts = Vec::new();
    let mut anchor: Option<(f32, u16)> = None;
    for &(at, col) in cells {
        // A ligature has one glyph for several cells.
        let Some(x) = xs.get(at).copied().flatten() else {
            continue;
        };
        if let Some((from_x, from_col)) = anchor {
            let expected = f32::from(col.saturating_sub(from_col)) * cell_w;
            if (x - from_x - expected).abs() <= DRIFT {
                continue;
            }
            cuts.push((at, col));
        }
        anchor = Some((x, col));
    }
    cuts
}

fn runs_within(runs: &[TextRun], range: Range<usize>) -> Vec<TextRun> {
    let mut start = 0;
    let mut within = Vec::new();
    for run in runs {
        let end = start + run.len;
        let len = end.min(range.end).saturating_sub(start.max(range.start));
        if len > 0 {
            within.push(TextRun { len, ..run.clone() });
        }
        start = end;
    }
    within
}

/// Shapes a line of cells and hands each piece to `place` with its first column. A line whose
/// glyphs all land on their columns is one piece; elsewhere a new one starts at the column. A line
/// with right-to-left text is one piece too: cut apart, it would not be in reading order.
pub(super) fn shape_on_grid(
    text: SharedString,
    runs: &[TextRun],
    cells: &[Cell],
    font_size: Pixels,
    cell_w: Pixels,
    window: &Window,
    mut place: impl FnMut(u16, ShapedLine),
) {
    let Some(&(_, first_col)) = cells.first() else {
        return;
    };
    let text_system = window.text_system();
    let whole = text_system.shape_line(text.clone(), font_size, runs, None);
    if text.chars().any(is_right_to_left) {
        place(first_col, whole);
        return;
    }
    let mut xs = vec![None; text.len()];
    for glyph in whole.runs.iter().flat_map(|run| run.glyphs.iter()) {
        if let Some(x) = xs.get_mut(glyph.index) {
            x.get_or_insert(glyph.position.x.as_f32());
        }
    }
    let cuts = breaks(cells, &xs, cell_w.as_f32());
    if cuts.is_empty() {
        place(first_col, whole);
        return;
    }
    let mut from = (0, first_col);
    for to in cuts.into_iter().chain([(text.len(), 0)]) {
        if let Some(piece) = text.get(from.0..to.0) {
            let runs = runs_within(runs, from.0..to.0);
            let piece = SharedString::from(piece.to_owned());
            place(
                from.1,
                text_system.shape_line(piece, font_size, &runs, None),
            );
        }
        from = to;
    }
}
