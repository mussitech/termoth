use std::error::Error;

use termoth_daemon::{PaneSnapshotPayload, encode_pane_snapshot, encode_render_delta};
use termoth_protocol::{MAX_FRAME_BYTES, PaneId, PaneStatus, PaneSummary, TerminalSize};
use termoth_vt::{GhosttyPane, GridSizePx, RenderFrameDelta, VtEngine};

const COLS: u16 = 300;
const ROWS: u16 = 100;

/// A long link over a screen whose style changes on every cell: every cell is a run of its own,
/// and each run carries the address.
#[test]
fn a_screen_of_one_long_link_fits_in_a_frame_and_keeps_its_text() -> Result<(), Box<dyn Error>> {
    let uri = format!("https://example.com/{}", "a".repeat(1900));
    let mut output = format!("\x1b]8;;{uri}\x1b\\");
    output.push_str(&"\x1b[31ma\x1b[32mb".repeat(usize::from(COLS) * usize::from(ROWS) / 2));
    let mut pane = GhosttyPane::new(GridSizePx::new(COLS, ROWS, 10, 20))?;
    pane.feed(output.as_bytes())?;

    let live = pane.render_delta()?;
    assert!(encode_render_delta(&live)?.len() < MAX_FRAME_BYTES);
    assert_text_and_first_link(&live, &uri);

    let attached = PaneSnapshotPayload {
        frame: pane.render_full_delta()?,
        key_mode: pane.key_mode_state()?,
        summary: PaneSummary {
            pane_id: PaneId(1),
            status: PaneStatus::Idle,
            title: None,
            cwd: None,
            size: TerminalSize {
                cols: COLS,
                rows: ROWS,
                pixel_width: 0,
                pixel_height: 0,
            },
        },
    };
    assert!(encode_pane_snapshot(&attached)?.len() < MAX_FRAME_BYTES);
    assert_text_and_first_link(&attached.frame, &uri);
    Ok(())
}

fn assert_text_and_first_link(frame: &RenderFrameDelta, uri: &str) {
    assert_eq!(frame.dirty_rows.len(), usize::from(ROWS));
    let line = "ab".repeat(usize::from(COLS) / 2);
    for row in &frame.dirty_rows {
        let text: String = row.runs.iter().map(|run| run.text.as_str()).collect();
        assert_eq!(text, line);
        assert!(row.runs.iter().all(|run| run.style.fg.is_some()));
        assert_eq!(
            row.runs.first().and_then(|run| run.hyperlink.as_deref()),
            Some(uri)
        );
    }
}
