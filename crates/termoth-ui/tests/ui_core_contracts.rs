use std::error::Error;

use termoth_protocol::PaneId;
use termoth_ui::{
    ClosePaneOutcome, LayoutError, LayoutRect, MAX_SPLIT_RATIO, MIN_SPLIT_RATIO, ProjectId,
    SplitAxis, SplitBranch, SplitDirection, SplitNode, TabId, TerminalViewport, WorkspaceTree,
};
use termoth_vt::{GhosttyPane, GridSizePx, KeyCode, KeyEventInput, KeyMods, RgbColor, VtEngine};

#[test]
fn split_tree_layout_focus_and_promotion_invariants() -> Result<(), Box<dyn Error>> {
    let mut tree = WorkspaceTree::new();
    tree.add_project(
        ProjectId(1),
        "termoth",
        "/tmp/termoth-workspace",
        TabId(1),
        "main",
        PaneId(1),
    )?;
    assert_eq!(tree.active_pane(), Some(PaneId(1)));
    assert!(tree.invariants_hold());

    // Split horizontally (Pane 1 left | Pane 2 right) then vertically on the right (Pane 2 top / Pane 3 bottom).
    tree.split_pane(PaneId(1), SplitAxis::Horizontal, PaneId(2))?;
    assert_eq!(tree.active_pane(), Some(PaneId(2)));
    tree.split_pane(PaneId(2), SplitAxis::Vertical, PaneId(3))?;
    assert_eq!(tree.active_pane(), Some(PaneId(3)));
    assert!(tree.invariants_hold());

    // Duplicate pane IDs must be rejected without mutating state.
    assert_eq!(
        tree.split_pane(PaneId(1), SplitAxis::Horizontal, PaneId(2)),
        Err(LayoutError::DuplicatePane(PaneId(2)))
    );

    // Ratio validation: reject NaN and infinities, clamp strictly to 0.15..=0.85, reject leaf paths.
    assert!(matches!(
        tree.set_split_ratio(&[], f32::NAN),
        Err(LayoutError::InvalidRatio(_))
    ));
    assert!(matches!(
        tree.set_split_ratio(&[], f32::INFINITY),
        Err(LayoutError::InvalidRatio(_))
    ));
    assert!(matches!(
        tree.set_split_ratio(&[], f32::NEG_INFINITY),
        Err(LayoutError::InvalidRatio(_))
    ));
    assert_eq!(
        tree.set_split_ratio(&[SplitBranch::First], 0.5),
        Err(LayoutError::InvalidSplitPath)
    );
    assert!((tree.set_split_ratio(&[], 0.02)? - MIN_SPLIT_RATIO).abs() < 1e-6);
    assert!((tree.set_split_ratio(&[], 0.99)? - MAX_SPLIT_RATIO).abs() < 1e-6);
    assert!((tree.set_split_ratio(&[], 0.40)? - 0.40).abs() < 1e-6);
    assert!((tree.set_split_ratio(&[SplitBranch::Second], 0.60)? - 0.60).abs() < 1e-6);

    // Geometric tiling contract: 100% area coverage with zero interior overlap.
    let viewport = LayoutRect::new(0.0, 0.0, 1000.0, 500.0);
    let rects = tree.compute_pane_rects(viewport)?;
    assert_eq!(rects.len(), 3);

    let total_area: f32 = rects.iter().map(|p| p.rect.area()).sum();
    assert!((total_area - viewport.area()).abs() < 1e-2);
    for (idx, lhs) in rects.iter().enumerate() {
        for rhs in rects.iter().skip(idx + 1) {
            assert!(
                !lhs.rect.overlaps_interior(rhs.rect, 1e-4),
                "panes {} and {} overlapped: {:?} vs {:?}",
                lhs.pane_id,
                rhs.pane_id,
                lhs.rect,
                rhs.rect
            );
        }
    }

    let rect_for = |id: PaneId| -> Result<LayoutRect, Box<dyn Error>> {
        rects
            .iter()
            .find(|p| p.pane_id == id)
            .map(|p| p.rect)
            .ok_or_else(|| format!("missing rect for {id}").into())
    };
    let r1 = rect_for(PaneId(1))?;
    let r2 = rect_for(PaneId(2))?;
    let r3 = rect_for(PaneId(3))?;
    assert!((r1.width - 400.0).abs() < 1e-2 && (r1.height - 500.0).abs() < 1e-2);
    assert!((r2.x - 400.0).abs() < 1e-2 && (r2.height - 300.0).abs() < 1e-2);
    assert!((r3.y - 300.0).abs() < 1e-2 && (r3.height - 200.0).abs() < 1e-2);

    // Directional focus navigation starting from bottom-right Pane 3.
    assert_eq!(
        tree.focus_direction_in(SplitDirection::Up, viewport),
        Some(PaneId(2))
    );
    assert_eq!(tree.active_pane(), Some(PaneId(2)));
    assert_eq!(
        tree.focus_direction_in(SplitDirection::Left, viewport),
        Some(PaneId(1))
    );
    assert_eq!(tree.active_pane(), Some(PaneId(1)));
    assert_eq!(
        tree.focus_direction_in(SplitDirection::Left, viewport),
        None
    );
    assert_eq!(tree.active_pane(), Some(PaneId(1)));
    assert_eq!(
        tree.focus_direction_in(SplitDirection::Right, viewport),
        Some(PaneId(2))
    );
    assert_eq!(
        tree.focus_direction_in(SplitDirection::Down, viewport),
        Some(PaneId(3))
    );

    // Close active leaf Pane 3 -> sibling Pane 2 is promoted automatically with zero degenerate splits.
    assert_eq!(
        tree.close_pane(PaneId(3))?,
        ClosePaneOutcome::Promoted {
            project_id: ProjectId(1),
            tab_id: TabId(1),
            new_active_pane: PaneId(2),
        }
    );
    assert!(!tree.contains_pane(PaneId(3)));
    assert_eq!(tree.active_pane(), Some(PaneId(2)));
    assert!(tree.invariants_hold());
    let active_tab = tree.active_tab().ok_or("active tab missing after close")?;
    assert_eq!(
        active_tab.root,
        SplitNode::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.40,
            first: Box::new(SplitNode::Leaf(PaneId(1))),
            second: Box::new(SplitNode::Leaf(PaneId(2))),
        }
    );

    // Close Pane 2 -> promotes Pane 1 to root leaf.
    assert_eq!(
        tree.close_pane(PaneId(2))?,
        ClosePaneOutcome::Promoted {
            project_id: ProjectId(1),
            tab_id: TabId(1),
            new_active_pane: PaneId(1),
        }
    );
    assert_eq!(
        tree.active_tab().ok_or("active tab missing")?.root,
        SplitNode::Leaf(PaneId(1))
    );
    assert!(tree.invariants_hold());

    // Close final leaf Pane 1 -> removes empty tab cleanly with zero dangling pointers.
    assert_eq!(
        tree.close_pane(PaneId(1))?,
        ClosePaneOutcome::TabClosed {
            project_id: ProjectId(1),
            closed_tab: TabId(1),
            new_active_tab: None,
            new_active_pane: None,
        }
    );
    assert_eq!(tree.active_pane(), None);
    assert!(tree.projects().is_empty());
    assert!(tree.invariants_hold());

    Ok(())
}

#[test]
fn ghostty_pane_to_viewport_delta_and_kitty_lru_eviction_contract() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(GridSizePx::new(40, 12, 10, 20))?;
    // 32-byte Kitty cache budget holds exactly two 2x2 RGBA8 images (16 bytes each).
    let mut viewport = TerminalViewport::with_kitty_budget(40, 12, 32)?;

    let expected_rgba: [u8; 16] = [
        0xFF, 0x00, 0x00, 0xFF, // red
        0x00, 0xFF, 0x00, 0xFF, // green
        0x00, 0x00, 0xFF, 0xFF, // blue
        0xFF, 0xFF, 0x00, 0xFF, // yellow
    ];

    let initial_stream = concat!(
        "\x1b]133;A\x07$ ",
        "\x1b]133;B\x07echo ok\r\n",
        "\x1b]133;C\x07Hello, \x1b[1;38;2;143;207;125mTermoth\x1b[0m — caf\u{00e9}\r\n",
        "\x1b]133;D;0\x07",
        "\x1b_Ga=T,f=32,s=2,v=2,i=42,c=2,r=1;/wAA/wD/AP8AAP////8A/w==\x1b\\",
        "\x1b[>1u",
    );
    pane.feed(initial_stream.as_bytes())?;

    let delta = pane.render_delta()?;
    let modes = pane.key_mode_state()?;
    viewport.apply_delta_with_modes(&delta, modes)?;

    let row0 = viewport.row(0).ok_or("row 0 missing from viewport")?;
    assert!(row0.trimmed_text().contains("$ echo ok"));

    let row1 = viewport.row(1).ok_or("row 1 missing from viewport")?;
    assert!(row1.trimmed_text().contains("caf\u{00e9}"));
    let styled_run = row1
        .runs
        .iter()
        .find(|r| r.text.contains("Termoth"))
        .ok_or("styled Termoth run missing in viewport row 1")?;
    assert!(styled_run.style.bold);
    assert_eq!(
        styled_run.style.fg,
        Some(RgbColor {
            r: 143,
            g: 207,
            b: 125
        })
    );
    assert!(
        !viewport.command_blocks().is_empty(),
        "expected visible OSC 133 command block marker"
    );

    // Verify 0-RTT local KeyEncoder syncs Kitty disambiguate mode (`CSI > 1 u`).
    let mut ctrl_c = KeyEventInput::press(KeyCode::C, KeyMods::CTRL);
    ctrl_c.unshifted_codepoint = Some('c');
    assert_eq!(viewport.encode_key(&ctrl_c)?, b"\x1b[99;5u");

    // Verify Kitty 2x2 RGBA image caching and byte accounting.
    assert_eq!(viewport.cached_kitty_image_count(), 1);
    assert_eq!(viewport.cached_kitty_bytes(), 16);
    assert_eq!(viewport.kitty_placements().len(), 1);
    let cached = viewport
        .cached_kitty_image(42)
        .ok_or("expected Kitty image 42 in viewport cache")?;
    assert_eq!(cached.width, 2);
    assert_eq!(cached.height, 2);
    assert_eq!(cached.rgba_pixels.as_slice(), &expected_rgba);

    // Feed two more 2x2 RGBA images (43 & 44) to exceed the 32-byte budget and trigger LRU eviction.
    let more_images = concat!(
        "\r\n\x1b_Ga=T,f=32,s=2,v=2,i=43,c=2,r=1;/wAA/wD/AP8AAP////8A/w==\x1b\\",
        "\r\n\x1b_Ga=T,f=32,s=2,v=2,i=44,c=2,r=1;/wAA/wD/AP8AAP////8A/w==\x1b\\",
    );
    pane.feed(more_images.as_bytes())?;
    let delta2 = pane.render_delta()?;
    viewport.apply_delta(&delta2)?;
    assert_eq!(viewport.cached_kitty_bytes(), 32);
    assert_eq!(viewport.cached_kitty_image_count(), 2);
    assert!(
        viewport.cached_kitty_image(42).is_none(),
        "oldest Kitty image 42 must be evicted under 32-byte LRU budget"
    );
    assert!(viewport.cached_kitty_image(43).is_some());
    assert!(viewport.cached_kitty_image(44).is_some());

    // Resize GhosttyPane and verify TerminalViewport resizes and mirrors updated cells cleanly.
    pane.resize(GridSizePx::new(60, 16, 10, 20))?;
    pane.feed(b"\r\nResized ok")?;
    let resize_delta = pane.render_delta()?;
    viewport.apply_delta(&resize_delta)?;
    assert_eq!(viewport.cols(), 60);
    assert_eq!(viewport.rows(), 16);
    assert_eq!(viewport.grid_rows().len(), 16);
    assert!(
        viewport
            .grid_rows()
            .iter()
            .any(|row| row.trimmed_text().contains("Resized ok")),
        "resized viewport must mirror new terminal output"
    );

    // Hidden-pane zero-GPU contract: evict_all_images() releases 100% of cached Kitty bytes.
    viewport.evict_all_images();
    assert_eq!(viewport.cached_kitty_bytes(), 0);
    assert_eq!(viewport.cached_kitty_image_count(), 0);
    assert!(viewport.kitty_placements().is_empty());

    Ok(())
}
