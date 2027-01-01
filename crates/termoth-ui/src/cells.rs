//! The cells of a run of text: the one walk from its characters to their columns, for drawing,
//! selection and the cursor.

use termoth_vt::{CellRun, RunCells};

/// One cell of a run.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RunCell<'a> {
    /// Where its text starts in the text of the run.
    pub(crate) at: usize,
    pub(crate) text: &'a str,
    pub(crate) col: u16,
    pub(crate) width: u16,
}

/// Hands each cell of `run` to `visit`, as the engine marked it. A run from an older daemon has
/// no mark, and its cells are estimated from the characters.
pub(crate) fn walk_cells<'a>(run: &'a CellRun, mut visit: impl FnMut(RunCell<'a>)) {
    let width = match run.cells {
        RunCells::Narrow => 1,
        RunCells::Wide => 2,
        RunCells::Cluster => {
            visit(RunCell {
                at: 0,
                text: &run.text,
                col: run.start_col,
                width: run.cell_span,
            });
            return;
        }
        RunCells::Unmarked => {
            walk_estimated(run, visit);
            return;
        }
    };
    let mut col = run.start_col;
    for (at, ch) in run.text.char_indices() {
        let text = run.text.get(at..at + ch.len_utf8()).unwrap_or_default();
        visit(RunCell {
            at,
            text,
            col,
            width,
        });
        col = col.saturating_add(width);
    }
}

fn walk_estimated<'a>(run: &'a CellRun, mut visit: impl FnMut(RunCell<'a>)) {
    let mut col = run.start_col;
    // The cell being read and its first character.
    let mut open: Option<(RunCell<'a>, char)> = None;
    let mut joined = false;
    let mut flag_open = false;
    for (at, ch) in run.text.char_indices() {
        let flag = matches!(ch, '\u{1F1E6}'..='\u{1F1FF}');
        let width = if flag { 2 } else { estimated_width(ch) };
        if let Some((cell, first)) = open.as_mut()
            && (width == 0 || joined || (flag && flag_open))
        {
            // The emoji form of a narrow symbol takes two cells.
            if ch == '\u{FE0F}' && cell.width == 1 && !first.is_ascii() {
                cell.width = 2;
                col = col.saturating_add(1);
            }
            joined = ch == '\u{200D}';
            flag_open = false;
            continue;
        }
        if width == 0 {
            continue;
        }
        let next = RunCell {
            at,
            text: "",
            col,
            width,
        };
        if let Some((mut cell, _)) = open.replace((next, ch)) {
            cell.text = run.text.get(cell.at..at).unwrap_or_default();
            visit(cell);
        }
        col = col.saturating_add(width);
        joined = false;
        flag_open = flag;
    }
    if let Some((mut cell, _)) = open {
        cell.text = run.text.get(cell.at..).unwrap_or_default();
        visit(cell);
    }
}

fn estimated_width(ch: char) -> u16 {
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

#[cfg(test)]
mod tests {
    use termoth_vt::{GhosttyPane, GridSizePx, VtEngine};

    use super::*;

    #[test]
    fn every_cell_is_where_the_engine_put_it() -> Result<(), Box<dyn std::error::Error>> {
        for text in [
            "\u{1F195} New",
            "\u{26A0}\u{FE0F} ok",
            "\u{304B}\u{3099}",
            "\u{1112}\u{1161}\u{11AB}",
            "สวัสดี",
            "\u{1F1E7}\u{1F1F7}",
            "1\u{FE0F}\u{20E3}",
            "汉字 ab",
            "👨\u{200D}👩\u{200D}👧",
        ] {
            let mut pane = GhosttyPane::new(GridSizePx::new(40, 4, 10, 20))?;
            pane.feed(text.as_bytes())?;
            let cursor = pane.render_delta()?.cursor.pos.ok_or("no cursor")?;
            pane.feed(b"|")?;
            let frame = pane.render_delta()?;
            let row = frame.dirty_rows.first().ok_or("no row")?;
            let mut end = 0;
            let mut mark = None;
            for run in &row.runs {
                assert_ne!(run.cells, RunCells::Unmarked);
                walk_cells(run, |cell| {
                    // Each cell starts where the one before it ends.
                    assert_eq!(cell.col, end, "{text:?}");
                    end += cell.width;
                    if cell.text == "|" {
                        mark = Some(cell.col);
                    }
                });
            }
            assert_eq!(mark, Some(cursor.col), "{text:?}");
        }
        Ok(())
    }
}
