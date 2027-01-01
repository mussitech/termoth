//! Holds the text of a grid row to its columns, whatever the fonts drawing it advance.

use core::ops::Range;

use gpui::{Pixels, ShapedLine, SharedString, TextRun, Window};

use crate::selection::char_cell_width;

/// How far, in pixels, a glyph may land from its column before it is shaped apart.
const DRIFT: f32 = 0.5;

/// Where a cell's text starts in the text of a line, and its column.
pub(super) type Cell = (usize, u16);

/// Adds the cells of one cell run, whose text starts at `base` in the line, to `cells`.
pub(super) fn push_cells(text: &str, base: usize, start_col: u16, cells: &mut Vec<Cell>) {
    let mut col = start_col;
    // The cell being read, as its first character and width.
    let mut open: Option<(char, u16)> = None;
    let mut joined = false;
    let mut flag_open = false;
    for (at, ch) in text.char_indices() {
        let flag = matches!(ch, '\u{1F1E6}'..='\u{1F1FF}');
        let width = if flag { 2 } else { char_cell_width(ch) };
        if let Some((first, cell_width)) = open.as_mut()
            && (width == 0 || joined || (flag && flag_open))
        {
            // The emoji form of a narrow symbol takes two cells.
            if ch == '\u{FE0F}' && *cell_width == 1 && !first.is_ascii() {
                *cell_width = 2;
                col = col.saturating_add(1);
            }
            joined = ch == '\u{200D}';
            flag_open = false;
            continue;
        }
        if width == 0 {
            continue;
        }
        cells.push((base + at, col));
        col = col.saturating_add(width);
        open = Some((ch, width));
        joined = false;
        flag_open = flag;
    }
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
/// glyphs all land on their columns is one piece; elsewhere a new one starts at the column.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cut_where_a_glyph_leaves_its_column() {
        // A wide character, a combining mark, a joined emoji and a flag, then plain text.
        let text = "a汉e\u{301}👨\u{200D}👩🇧🇷xy";
        let mut cells = Vec::new();
        push_cells(text, 0, 4, &mut cells);
        let columns: Vec<u16> = cells.iter().map(|&(_, col)| col).collect();
        assert_eq!(columns, [4, 5, 7, 8, 10, 12, 13]);

        // Every fallback glyph advances by something else than its cells, at 8px a cell.
        let mut xs = vec![None; text.len()];
        for (&(at, _), x) in cells.iter().zip([0.0, 8.0, 22.0, 30.0, 47.0, 66.0, 74.0]) {
            xs[at] = Some(x);
        }
        let cut_at: Vec<u16> = breaks(&cells, &xs, 8.0)
            .into_iter()
            .map(|(_, col)| col)
            .collect();
        assert_eq!(cut_at, [7, 10, 12]);
    }
}
