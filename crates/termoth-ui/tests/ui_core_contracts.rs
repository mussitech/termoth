use std::error::Error;

use gpui::http_client::Url;
use termoth_protocol::PaneId;
use termoth_ui::{
    ClosePaneOutcome, FontLoadError, GridPoint, LayoutError, LayoutRect, LinkTarget,
    MAX_BADGE_SCAN_BYTES, MAX_COMBINING_MARKS_PER_CELL, MAX_HYPERLINK_URI_BYTES,
    MAX_SEARCH_MATCHES, MAX_SEARCH_QUERY_BYTES, MAX_SHAPED_RUN_BYTES, MAX_SPLIT_DEPTH,
    MAX_SPLIT_RATIO, MAX_UI_KITTY_DIM, MAX_VIEWPORT_COLS, MAX_VIEWPORT_ROWS,
    MAX_VIEWPORT_TEXT_BYTES, MAX_WORKSPACE_NAME_CHARS, MIN_SPLIT_RATIO, ProjectId, SearchMatch,
    SelectionMode, SessionBadgeKind, SplitAxis, SplitBranch, SplitDirection, SplitNode, TabId,
    TerminalSelection, TerminalViewport, ViewportError, ViewportSearch, WorkspaceTree,
    address_to_open, detect_session_badge, encode_paste_bytes, link_at, link_card, path_at,
    sanitize_hyperlink_uri, shape_mono_run, smart_session_title,
};
use termoth_vt::{
    CellRun, CellStyle, CursorSnapshot, CursorStyle, DirtyRow, GhosttyPane, GridPos, GridSizePx,
    ImageLayer, KeyCode, KeyEventInput, KeyMods, KittyDelta, KittyImageData, KittyImageFormat,
    KittyPlacement, KittyPlacementKind, RenderColors, RenderDirtyKind, RenderFrameDelta, RgbColor,
    SemanticKind, SemanticPromptKind, VtEngine,
};

#[test]
fn split_tree_layout_focus_and_promotion_invariants() -> Result<(), Box<dyn Error>> {
    let mut tree = WorkspaceTree::new();
    assert_eq!(
        tree.set_split_ratio(&[], 0.5),
        Err(LayoutError::NoActiveTab)
    );
    assert_eq!(
        tree.compute_pane_rects(LayoutRect::UNIT),
        Err(LayoutError::NoActiveTab)
    );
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

    // Malformed deserialized trees (non-finite ratio, overflow viewport, excessive nesting) must fail safely.
    let nan_node = SplitNode::Split {
        axis: SplitAxis::Horizontal,
        ratio: f32::NAN,
        first: Box::new(SplitNode::Leaf(PaneId(1))),
        second: Box::new(SplitNode::Leaf(PaneId(2))),
    };
    assert!(matches!(
        nan_node.compute_pane_rects(LayoutRect::UNIT),
        Err(LayoutError::InvalidRatio(_))
    ));
    assert_eq!(
        SplitNode::Leaf(PaneId(1)).compute_pane_rects(LayoutRect::new(
            f32::MAX,
            0.0,
            f32::MAX,
            100.0
        )),
        Err(LayoutError::InvalidViewportRect)
    );
    let mut deep_node = SplitNode::Leaf(PaneId(10_000));
    for idx in 0..=(MAX_SPLIT_DEPTH + 1) {
        deep_node = SplitNode::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.5,
            first: Box::new(SplitNode::Leaf(PaneId(idx as u64 + 1))),
            second: Box::new(deep_node),
        };
    }
    assert!(!deep_node.invariants_hold());
    assert_eq!(
        deep_node.compute_pane_rects(LayoutRect::UNIT),
        Err(LayoutError::MaxSplitDepthExceeded)
    );

    Ok(())
}

#[test]
fn exit_codes_stay_on_their_own_command_while_scrolled_back() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(GridSizePx::new(40, 6, 10, 20))?;
    let mut viewport = TerminalViewport::new(40, 6)?;
    let run = |name: &str, lines: usize| {
        let output = "out\r\n".repeat(lines);
        format!("\x1b]133;A\x07$ \x1b]133;B\x07{name}\r\n\x1b]133;C\x07{output}")
    };
    pane.feed(run("fails", 1).as_bytes())?;
    pane.feed(b"\x1b]133;D;1\x07")?;
    pane.feed(run("works", 10).as_bytes())?;

    // "works" ends off screen, while "fails" is read at the top of the history.
    pane.scroll_to_top()?;
    viewport.apply_delta(&pane.render_delta()?)?;
    pane.feed(b"\x1b]133;D;0\x07")?;
    viewport.apply_delta(&pane.render_delta()?)?;
    let codes = |viewport: &TerminalViewport| -> Vec<Option<i32>> {
        let blocks = viewport.command_blocks().iter();
        blocks.map(|block| block.exit_code).collect()
    };
    assert_eq!(codes(&viewport), [Some(1), Some(0)]);

    // A command that is still running has no code, least of all the one before it.
    pane.feed(run("runs", 0).as_bytes())?;
    pane.scroll_to_bottom()?;
    viewport.apply_delta(&pane.render_delta()?)?;
    assert_eq!(codes(&viewport), [None]);

    pane.resize(GridSizePx::new(30, 8, 10, 20))?;
    pane.scroll_to_top()?;
    viewport.apply_delta(&pane.render_delta()?)?;
    assert_eq!(codes(&viewport), [Some(1), Some(0)]);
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
    assert_eq!(
        viewport.command_blocks().last().and_then(|b| b.exit_code),
        Some(0),
        "recorded OSC 133;D exit code must survive subsequent Partial deltas"
    );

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

    // A resize keeps the exit code on its command.
    assert_eq!(
        viewport.command_blocks().last().and_then(|b| b.exit_code),
        Some(0)
    );

    // Hidden-pane zero-GPU contract: evict_all_images() releases 100% of cached Kitty bytes
    // and flags resync until a full resync snapshot is applied.
    viewport.evict_all_images();
    assert_eq!(viewport.cached_kitty_bytes(), 0);
    assert_eq!(viewport.cached_kitty_image_count(), 0);
    assert!(viewport.kitty_placements().is_empty());
    assert!(viewport.needs_kitty_resync());
    viewport.apply_kitty_resync(&delta2.kitty);
    assert!(!viewport.needs_kitty_resync());
    assert_eq!(viewport.cached_kitty_bytes(), 32);

    Ok(())
}

fn synthetic_placement(image_id: u32) -> KittyPlacement {
    KittyPlacement {
        image_id,
        placement_id: 1,
        image_generation: 1,
        layer: ImageLayer::AboveText,
        z_index: 0,
        viewport_col: 0,
        viewport_row: 0,
        grid_cols: 1,
        grid_rows: 1,
        cell_offset_x: 0,
        cell_offset_y: 0,
        pixel_width: 2,
        pixel_height: 2,
        source_x: 0,
        source_y: 0,
        source_width: 2,
        source_height: 2,
        kind: KittyPlacementKind::Relative,
    }
}

fn synthetic_image(image_id: u32, width: u32, height: u32, byte_len: usize) -> KittyImageData {
    KittyImageData {
        image_id,
        image_number: 1,
        generation: 1,
        width,
        height,
        source_format: KittyImageFormat::Rgba,
        rgba_pixels: vec![0xAA; byte_len],
    }
}

fn synthetic_row(
    viewport_y: i32,
    semantic_prompt: Option<SemanticPromptKind>,
    text: String,
    hyperlink: Option<String>,
) -> DirtyRow {
    let cell_span = u16::try_from(text.chars().count()).unwrap_or(u16::MAX);
    DirtyRow {
        viewport_y,
        row_id: [viewport_y as u64 + 1, 1],
        soft_wrapped: false,
        wrap_continuation: false,
        semantic_prompt,
        runs: vec![CellRun {
            start_col: 0,
            cell_span,
            text,
            style: CellStyle::default(),
            hyperlink,
            semantic: if semantic_prompt.is_some() {
                SemanticKind::Prompt
            } else {
                SemanticKind::Output
            },
            selected: false,
        }],
    }
}

#[test]
fn viewport_and_shaper_security_bounds_contract() -> Result<(), Box<dyn Error>> {
    // 1. Viewport dimension caps enforced on construction and atomically on delta.
    assert!(matches!(
        TerminalViewport::new(0, 12),
        Err(ViewportError::InvalidDimensions { cols: 0, rows: 12 })
    ));
    assert!(matches!(
        TerminalViewport::new(MAX_VIEWPORT_COLS + 1, 12),
        Err(ViewportError::InvalidDimensions { .. })
    ));

    let mut viewport = TerminalViewport::with_kitty_budget(40, 20, 32)?;
    let seed = RenderFrameDelta {
        cols: 40,
        rows: 20,
        dirty: RenderDirtyKind::Full,
        synchronized_output: false,
        active_screen_alt: false,
        cursor: CursorSnapshot {
            pos: Some(GridPos { col: 40, row: 20 }),
            wide_tail: false,
            visible: true,
            blinking: false,
            password_input: false,
            style: CursorStyle::Block,
        },
        colors: RenderColors::default(),
        dirty_rows: vec![
            synthetic_row(0, Some(SemanticPromptKind::Primary), "stale".into(), None),
            synthetic_row(0, Some(SemanticPromptKind::Primary), "$ ok ".into(), None),
            synthetic_row(1, Some(SemanticPromptKind::Right), "rprm".into(), None),
        ],
        kitty: KittyDelta {
            storage_generation: 1,
            placements_generation: 1,
            changed: true,
            images: vec![synthetic_image(7, 2, 2, 16)],
            placements: vec![synthetic_placement(7)],
        },
        scroll: None,
        exit_codes: Vec::new(),
    };
    viewport.apply_delta(&seed)?;

    // Out-of-bounds cursor is clamped out of viewport; duplicate row keeps last; Right prompt does not split blocks.
    assert!(!viewport.cursor().in_viewport && !viewport.cursor().visible);
    assert_eq!(
        viewport.row(0).map(termoth_ui::ViewportRow::trimmed_text),
        Some("$ ok".to_owned())
    );
    assert_eq!(viewport.command_blocks().len(), 1);
    assert_eq!(viewport.cached_kitty_bytes(), 16);

    // Oversized delta dimensions fail atomically without mutating prior viewport state.
    let mut bad_dims = seed.clone();
    bad_dims.rows = MAX_VIEWPORT_ROWS + 1;
    assert!(matches!(
        viewport.apply_delta(&bad_dims),
        Err(ViewportError::InvalidDimensions { .. })
    ));
    assert_eq!(viewport.rows(), 20);
    assert_eq!(viewport.cached_kitty_bytes(), 16);

    // Malformed & oversized Kitty replacements must NOT destroy the existing valid cached image (id=7).
    let hostile_kitty = RenderFrameDelta {
        cols: 40,
        rows: 20,
        dirty: RenderDirtyKind::Clean,
        synchronized_output: false,
        active_screen_alt: true,
        cursor: CursorSnapshot::default(),
        colors: RenderColors::default(),
        dirty_rows: Vec::new(),
        kitty: KittyDelta {
            storage_generation: 2,
            placements_generation: 2,
            changed: true,
            images: vec![
                synthetic_image(7, 0, 0, 0),
                synthetic_image(7, MAX_UI_KITTY_DIM + 1, 1, 4),
                synthetic_image(7, 2, 2, 8),
                synthetic_image(7, 4, 4, 64),
            ],
            placements: vec![synthetic_placement(7)],
        },
        scroll: None,
        exit_codes: Vec::new(),
    };
    viewport.apply_delta(&hostile_kitty)?;
    assert_eq!(viewport.cached_kitty_bytes(), 16);
    assert!(viewport.cached_kitty_image(7).is_some());
    assert!(viewport.alt_screen() && viewport.command_blocks().is_empty());

    // Retained text+hyperlink bytes across grid_rows stay strictly <= MAX_VIEWPORT_TEXT_BYTES.
    let big_chunk = "x".repeat(1024 * 1024);
    let oversized_rows: Vec<DirtyRow> = (0..20)
        .map(|y| synthetic_row(y, None, big_chunk.clone(), Some(big_chunk.clone())))
        .collect();
    viewport.apply_delta(&RenderFrameDelta {
        cols: 40,
        rows: 20,
        dirty: RenderDirtyKind::Full,
        synchronized_output: false,
        active_screen_alt: false,
        cursor: CursorSnapshot::default(),
        colors: RenderColors::default(),
        dirty_rows: oversized_rows,
        kitty: KittyDelta::default(),
        scroll: None,
        exit_codes: Vec::new(),
    })?;
    assert!(viewport.retained_text_bytes() <= MAX_VIEWPORT_TEXT_BYTES);

    // 2. HarfRust shaper enforces MAX_SHAPED_RUN_BYTES and exposes units_per_em.
    let shaped = shape_mono_run("termoth", false)?;
    assert!(shaped.units_per_em > 0 && shaped.glyphs.len() == 7);
    let oversized_text = "a".repeat(MAX_SHAPED_RUN_BYTES + 1);
    assert_eq!(
        shape_mono_run(&oversized_text, false),
        Err(FontLoadError::RunTooLong {
            len: MAX_SHAPED_RUN_BYTES + 1,
        })
    );

    Ok(())
}

#[test]
fn osc8_hyperlink_sanitizer_security_contract() -> Result<(), Box<dyn Error>> {
    // Allowlist: http, https, mailto (with scheme normalized to lowercase).
    assert_eq!(
        sanitize_hyperlink_uri("https://example.com/docs?q=1#top"),
        Some("https://example.com/docs?q=1#top".to_owned())
    );
    assert_eq!(
        sanitize_hyperlink_uri("HTTP://localhost:8080/health"),
        Some("http://localhost:8080/health".to_owned())
    );
    assert_eq!(
        sanitize_hyperlink_uri("HTTPS://Example.ORG/Path"),
        Some("https://Example.ORG/Path".to_owned())
    );
    assert_eq!(
        sanitize_hyperlink_uri("MAILTO:ops@example.org"),
        Some("mailto:ops@example.org".to_owned())
    );
    assert_eq!(
        sanitize_hyperlink_uri("https://[::1]:8080/health"),
        Some("https://[::1]:8080/health".to_owned())
    );

    // Reject disallowed schemes, empty/malformed authorities, controls, backslash,
    // Unicode whitespace/zero-width, and Bidi override/isolate chars.
    let rejected = [
        "",
        "https://",
        "mailto:",
        "mailto:invalid-no-at",
        "mailto:ops@example.org#frag",
        "file:///etc/passwd",
        "smb://fileserver/share",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "ssh://host.example/repo",
        "custom://open?arg=1",
        "https://\\evil.example",
        "https://\\\\evil.example",
        "https://trusted.example\\@evil.example/",
        "https://[/",
        "https://[]/",
        "https://[::1]:99999/",
        "https://***/x",
        "https://evil%2eexample.com/",
        "https://example.com/\x00null",
        "https://example.com/\x07bell",
        "https://example.com/\x1b[31m",
        "https://example.com/line\nbreak",
        "https://example.com/del\x7f",
        "https://example.com/c1\u{0085}nel",
        "https://example.com/c1\u{009b}csi",
        "https://example.com/\u{00A0}nbsp",
        "https://example.com/\u{3000}ideographic",
        "https://example.com/\u{200B}zwsp",
        "https://example.com/\u{200D}zwj",
        "https://example.com/\u{2028}lsep",
        "https://example.com/\u{FEFF}bom",
        "https://example.com/\u{202E}exe.txt",
        "https://example.com/\u{202A}lre",
        "https://example.com/\u{2066}lri",
        "https://example.com/\u{2069}pdi",
        "https://example.com/\u{200E}lrm",
        "https://example.com/\u{200F}rlm",
        "https://example.com/\u{061C}alm",
    ];
    for uri in rejected {
        assert_eq!(
            sanitize_hyperlink_uri(uri),
            None,
            "expected unsafe OSC 8 URI to be rejected: {uri:?}"
        );
    }

    // What the card cannot show whole is not opened: the real host and every recipient.
    let label = "a".repeat(60);
    let long_host = [label.as_str(); 5].join(".");
    let hidden = [
        format!("mailto:support@evil.com,{long_host},x%40good.com"),
        format!("mailto:x@{long_host}"),
        format!("https://good.com@evil.com:{}443/", "0".repeat(260)),
        format!("https://1.2.3.0x{}4/", "0".repeat(100)),
        format!("https://{long_host}/"),
        // Invisible characters the parser drops, in a host short enough for DNS.
        format!("https://{}evil.com/", "\u{ad}\u{34f}".repeat(2)),
        format!("https://[{}1]/", "0000:".repeat(40)),
        "mailto:a@evil.com,boss%40evil.com".to_owned(),
        "mailto:a,boss%40evil.com,@good.com".to_owned(),
        "mailto:a;b@good.com".to_owned(),
        "mailto:a%2Cb@good.com".to_owned(),
        "mailto:a%3bb@good.com".to_owned(),
        "mailto:boss%40evil.com@good.com".to_owned(),
        // More than the card can name whole.
        format!("mailto:{}@good.com", "a".repeat(500)),
        // Headers that add recipients, however short, and line breaks that start a header.
        "mailto:a@good.com?to=c@d.test".to_owned(),
        "mailto:a@good.com?%20CC%20=c@d.test".to_owned(),
        "mailto:a@good.com?attach=/etc/hosts".to_owned(),
        // Read as `boss@evil.com,a` and as `boss a` by a program that decodes again.
        "mailto:boss%2540evil.com%252Ca@good.com".to_owned(),
        "mailto:boss%20a@good.com".to_owned(),
        "mailto:a@good.com?subject=x%0d%0abcc:c@d.test".to_owned(),
        "mailto:a%0A@good.com".to_owned(),
        // Hosts that are read otherwise than written.
        "https://0x7f000001/".to_owned(),
        "https://1.2.3.4./".to_owned(),
        "https://\u{ff47}ood.com/".to_owned(),
        format!("mailto:a@good.com?body={}&%62cc=c@d.test", "x".repeat(300)),
    ];
    for uri in &hidden {
        assert_eq!(sanitize_hyperlink_uri(uri), None, "{uri:?}");
    }

    // Whatever else is long, what opens shows its host and recipient whole.
    let host = [label.as_str(); 4].join(".");
    for (uri, whole) in [
        (
            format!("https://{}@{host}:65535/{label}", "good.com".repeat(40)),
            format!("Opens {host}:65535"),
        ),
        (
            format!("mailto:{label}@{host}?body={}", "x".repeat(300)),
            format!("Writes to {label}@{host}"),
        ),
    ] {
        assert_eq!(sanitize_hyperlink_uri(&uri).as_ref(), Some(&uri));
        assert_eq!(link_card(&LinkTarget::Open(uri)).opens.concat(), whole);
    }

    // The rule itself: the first line of the card names what the address parser opens.
    let thai = "\u{e01}".repeat(30);
    let thai_ascii = Url::parse(&format!("https://{thai}.com/"))?;
    let thai_ascii = thai_ascii.host_str().ok_or("no host")?;
    for (uri, opens) in [
        (
            "https://good.com@evil.com/".to_owned(),
            "Opens evil.com".to_owned(),
        ),
        (
            format!("https://good.com{}@evil.com/", "\u{1242b}".repeat(165)),
            "Opens evil.com".to_owned(),
        ),
        (
            format!(
                "https://good.com{}@evil.com/",
                "\u{2800}\u{ad}\u{34f}".repeat(30)
            ),
            "Opens evil.com".to_owned(),
        ),
        (
            "https://good.com:000443@evil.com:00443/".to_owned(),
            "Opens evil.com".to_owned(),
        ),
        (
            "http://good.com@evil.com:08443/x".to_owned(),
            "Opens evil.com:8443".to_owned(),
        ),
        (
            "https://[2001:DB8::1]:8080/".to_owned(),
            "Opens [2001:db8::1]:8080".to_owned(),
        ),
        (
            "https://[2001:0db8::1]/".to_owned(),
            "Opens [2001:db8::1]".to_owned(),
        ),
        (
            "https://Evil.com./".to_owned(),
            "Opens evil.com.".to_owned(),
        ),
        (
            "https://xn--e1afmkfd.xn--p1ai/".to_owned(),
            "Opens xn--e1afmkfd.xn--p1ai".to_owned(),
        ),
        (
            "https://\u{43f}\u{440}\u{438}\u{43c}\u{435}\u{440}.\u{440}\u{444}/".to_owned(),
            "Opens xn--e1afmkfd.xn--p1ai".to_owned(),
        ),
        // DNS counts the ASCII form: this label is 90 bytes as written.
        (
            format!("https://{thai}.com/"),
            format!("Opens {thai_ascii}"),
        ),
    ] {
        assert_eq!(sanitize_hyperlink_uri(&uri).as_ref(), Some(&uri), "{uri:?}");
        let parsed = Url::parse(&uri)?;
        let host = parsed.host_str().ok_or("no host")?;
        let port = parsed
            .port()
            .map_or_else(String::new, |port| format!(":{port}"));
        assert_eq!(format!("Opens {host}{port}"), opens);
        // What is opened is the parser's text, not the one printed.
        assert_eq!(address_to_open(&uri).as_deref(), Some(parsed.as_str()));
        let card = link_card(&LinkTarget::Open(uri));
        assert_eq!(card.opens.concat(), opens);
        assert!(card.address.len() <= 6);
    }
    let mail = "mailto:a@example.com?subject=hi&body=1%0A2";
    assert_eq!(sanitize_hyperlink_uri(mail).as_deref(), Some(mail));
    let card = link_card(&LinkTarget::Open(mail.to_owned()));
    assert_eq!(card.opens.concat(), "Writes to a@example.com");
    assert_eq!(card.sets.as_deref(), Some("Also sets: subject, body"));
    // A host as written never stands alone, where it could pass for the destination.
    let lookalike = "\u{435}x\u{430}mple.com";
    let card = link_card(&LinkTarget::Open(format!("https://{lookalike}/")));
    let written = card.written.concat();
    assert!(written.contains(lookalike) && written != lookalike);
    // A refused address never says that it opens.
    let refused = link_card(&LinkTarget::Refused("https://good.com\\@evil.com/".into()));
    assert!(refused.opens.is_empty());

    // Enforce URI length cap.
    let oversized = format!(
        "https://example.com/{}",
        "a".repeat(MAX_HYPERLINK_URI_BYTES)
    );
    assert_eq!(sanitize_hyperlink_uri(&oversized), None);

    // Viewport hyperlink lookup honors run.cell_span strictly and suppresses unsafe links.
    let mut viewport = TerminalViewport::new(40, 4)?;
    viewport.apply_delta(&RenderFrameDelta {
        cols: 40,
        rows: 4,
        dirty: RenderDirtyKind::Full,
        synchronized_output: false,
        active_screen_alt: false,
        cursor: CursorSnapshot::default(),
        colors: RenderColors::default(),
        dirty_rows: vec![
            synthetic_row(
                0,
                None,
                "docs".into(),
                Some("https://example.com/docs".into()),
            ),
            synthetic_row(1, None, "leak".into(), Some("file:///etc/passwd".into())),
        ],
        kitty: KittyDelta::default(),
        scroll: None,
        exit_codes: Vec::new(),
    })?;
    assert_eq!(
        link_at(&viewport, 0, 2).map(|link| link.target),
        Some(LinkTarget::Open("https://example.com/docs".to_owned()))
    );
    assert_eq!(link_at(&viewport, 0, 4), None);
    assert!(matches!(
        link_at(&viewport, 1, 1).map(|link| link.target),
        Some(LinkTarget::Refused(_))
    ));

    Ok(())
}

#[test]
fn printed_link_bounds_and_refusal_contract() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(GridSizePx::new(20, 8, 10, 20))?;
    let mut viewport = TerminalViewport::new(20, 8)?;
    // A wide character before a bracketed address that wraps, then addresses never to open.
    pane.feed(
        concat!(
            "\u{6f22}(https://example.com/a_(b)/long).\r\n",
            "https://a.test/\\x\r\n",
            "\x1b]8;;file:///etc/hosts\x1b\\https://ok.test\x1b]8;;\x1b\\",
        )
        .as_bytes(),
    )?;
    viewport.apply_delta(&pane.render_delta()?)?;

    let link = link_at(&viewport, 1, 0).ok_or("wrapped address not found")?;
    assert_eq!(
        link.target,
        LinkTarget::Open("https://example.com/a_(b)/long".to_owned())
    );
    // Columns 3 of the first row (after the wide character and bracket) to the end of the path.
    assert!(!link.contains(0, 2) && link.contains(0, 3));
    assert!(link.contains(1, 12) && !link.contains(1, 13));
    assert_eq!(link_at(&viewport, 0, 2), None);
    assert_eq!(link_at(&viewport, 1, 13), None);

    // A backslash refuses the whole address, never a shorter one.
    assert_eq!(link_at(&viewport, 2, 0), None);
    // The declared link wins over the printed text and is only shown.
    let declared = link_at(&viewport, 3, 0).ok_or("declared link not found")?;
    assert!(matches!(declared.target, LinkTarget::Refused(_)));

    // Emoji that the width tables get wrong shift no column and cut no address; a mark that
    // cannot be placed makes the address no link at all.
    let mut pane = GhosttyPane::new(GridSizePx::new(20, 4, 10, 20))?;
    let mut viewport = TerminalViewport::new(20, 4)?;
    pane.feed("\u{26a0}\u{fe0f} https://a.test/abcd\r\nhttps://a.test/e\u{301}".as_bytes())?;
    viewport.apply_delta(&pane.render_delta()?)?;
    let open = LinkTarget::Open("https://a.test/abcd".to_owned());
    let link = link_at(&viewport, 1, 1).ok_or("address after an emoji not found")?;
    assert_eq!(link.target, open);
    assert!(!link.contains(0, 2) && link.contains(0, 3));
    assert_eq!(link_at(&viewport, 2, 0), None);

    // Emoji and kana on both sides leave no doubt when each takes its two columns.
    for line in [
        "\u{2705} https://a.test/x \u{1f680}",
        "\u{30b5}\u{30fc}\u{30d0}\u{30fc} https://a.test/x \u{30b5}\u{30fc}\u{30d0}\u{30fc}",
    ] {
        let mut pane = GhosttyPane::new(GridSizePx::new(40, 2, 10, 20))?;
        let mut viewport = TerminalViewport::new(40, 2)?;
        pane.feed(line.as_bytes())?;
        viewport.apply_delta(&pane.render_delta()?)?;
        let col = if line.starts_with('\u{2705}') { 3 } else { 9 };
        let link = link_at(&viewport, 0, col).ok_or("address between wide characters")?;
        assert_eq!(link.target, LinkTarget::Open("https://a.test/x".to_owned()));
        assert!(!link.contains(0, col - 1) && link.contains(0, col + 15));
        assert!(!link.contains(0, col + 16));
    }

    // The address under what opens: blank look-alikes are written out, and a long one is cut.
    let card = |uri: String| link_card(&LinkTarget::Open(uri));
    assert_eq!(
        card("https://good.test\u{2800}@evil.test/".to_owned())
            .address
            .concat(),
        "https://good.test‹U+2800›@evil.test/"
    );
    let mail = card(format!("mailto:a/b@evil.test?body={}", "x".repeat(300)));
    assert!(mail.address.concat().starts_with("mailto:a/b@evil.test?"));
    assert!(mail.address.concat().ends_with('…'));
    assert_eq!(mail.sets.as_deref(), Some("Also sets: body"));

    Ok(())
}

#[test]
fn paste_sanitization_selection_and_bounded_search_contract() -> Result<(), Box<dyn Error>> {
    // 1. Single-pass O(n) bracketed paste sanitization strips ESC, C1 CSI, and NUL across
    //    parameterized ECMA-48 variants, NUL-split escapes, and nested bombs.
    assert!(encode_paste_bytes("", true).is_empty());
    assert_eq!(encode_paste_bytes("echo ok", false), b"echo ok");
    let hostile_paste = concat!(
        "safe\x1b[201~evil",
        "\x1b[0201~rm -rf /\r",
        "\x1b[201;0~param",
        "\x1b[2\u{0000}01~nul",
        "\x1b[\x1b[201~201~nested",
        "\u{009b}201~c1",
    );
    let wrapped = encode_paste_bytes(hostile_paste, true);
    assert!(wrapped.starts_with(b"\x1b[200~") && wrapped.ends_with(b"\x1b[201~"));
    let inner = wrapped
        .get(6..wrapped.len().saturating_sub(6))
        .ok_or("missing bracketed paste inner slice")?;
    let inner_str = core::str::from_utf8(inner)?;
    assert!(!inner_str.contains(['\x1b', '\u{009b}', '\0']));
    assert_eq!(
        inner_str,
        "safe[201~evil[0201~rm -rf /\r[201;0~param[201~nul[[201~201~nested201~c1"
    );

    let nested_bomb = format!("{}{}", "\x1b[".repeat(4096), "201~".repeat(4096));
    let wrapped_bomb = encode_paste_bytes(&nested_bomb, true);
    let inner_bomb = wrapped_bomb
        .get(6..wrapped_bomb.len().saturating_sub(6))
        .ok_or("missing nested bomb inner slice")?;
    assert!(!inner_bomb.contains(&0x1b) && !inner_bomb.contains(&0x00));

    // 2. Selection normalization, word/line expansion, emoji/ZWJ columns, and combining cap.
    let mut viewport = TerminalViewport::new(40, 6)?;
    let emoji_row = DirtyRow {
        viewport_y: 2,
        row_id: [3, 1],
        soft_wrapped: false,
        wrap_continuation: false,
        semantic_prompt: None,
        runs: vec![CellRun {
            start_col: 0,
            cell_span: 7,
            text: "✅👍🏽👨\u{200D}👩\u{200D}👧z".into(),
            style: CellStyle::default(),
            hyperlink: None,
            semantic: SemanticKind::Output,
            selected: false,
        }],
    };
    let combining_row = DirtyRow {
        viewport_y: 3,
        row_id: [4, 1],
        soft_wrapped: false,
        wrap_continuation: false,
        semantic_prompt: None,
        runs: vec![CellRun {
            start_col: 0,
            cell_span: 2,
            text: format!("a{}b", "\u{0301}".repeat(256)),
            style: CellStyle::default(),
            hyperlink: None,
            semantic: SemanticKind::Output,
            selected: false,
        }],
    };
    let bmp_emoji_row = DirtyRow {
        viewport_y: 5,
        row_id: [6, 1],
        soft_wrapped: false,
        wrap_continuation: false,
        semantic_prompt: None,
        runs: vec![CellRun {
            start_col: 0,
            cell_span: 7,
            text: "✅ done".into(),
            style: CellStyle::default(),
            hyperlink: None,
            semantic: SemanticKind::Output,
            selected: false,
        }],
    };
    viewport.apply_delta(&RenderFrameDelta {
        cols: 40,
        rows: 6,
        dirty: RenderDirtyKind::Full,
        synchronized_output: false,
        active_screen_alt: false,
        cursor: CursorSnapshot::default(),
        colors: RenderColors::default(),
        dirty_rows: vec![
            synthetic_row(0, None, "alpha_one, beta   ".into(), None),
            synthetic_row(1, None, "gamma Alpha delta   ".into(), None),
            emoji_row,
            combining_row,
            synthetic_row(4, None, "✓ passed".into(), None),
            bmp_emoji_row,
        ],
        kitty: KittyDelta::default(),
        scroll: None,
        exit_codes: Vec::new(),
    })?;

    // Reverse drag (head < anchor) normalizes cleanly and trims per-line trailing spaces.
    let rev_sel = TerminalSelection::new(
        GridPoint::new(1, 10),
        GridPoint::new(0, 11),
        SelectionMode::Normal,
    );
    assert!(rev_sel.contains(0, 11) && !rev_sel.contains(0, 10));
    assert!(rev_sel.contains(1, 5) && !rev_sel.contains(1, 11));
    assert_eq!(rev_sel.extract_text(&viewport), "beta\ngamma Alpha");

    // Double-click word expansion and triple-click full-row selection.
    let word = TerminalSelection::word_at(&viewport, GridPoint::new(0, 6));
    assert_eq!(word.extract_text(&viewport), "alpha_one");
    let line = TerminalSelection::line_at(&viewport, 1);
    assert_eq!(line.extract_text(&viewport), "gamma Alpha delta");

    // Emoji (BMP + skin tone + ZWJ) columns stay aligned and combining marks cap per cell.
    let emoji_tail = TerminalSelection::new(
        GridPoint::new(2, 6),
        GridPoint::new(2, 6),
        SelectionMode::Normal,
    );
    assert_eq!(emoji_tail.extract_text(&viewport), "z");
    let zwj_family = TerminalSelection::new(
        GridPoint::new(2, 4),
        GridPoint::new(2, 5),
        SelectionMode::Normal,
    );
    assert_eq!(zwj_family.extract_text(&viewport), "👨\u{200D}👩\u{200D}👧");
    let capped_line = TerminalSelection::line_at(&viewport, 3).extract_text(&viewport);
    assert_eq!(
        capped_line.len(),
        1 + MAX_COMBINING_MARKS_PER_CELL * '\u{0301}'.len_utf8() + 1
    );
    // Narrow CLI symbols (✓) remain width 1 while Emoji_Presentation=Yes (✅) stay width 2.
    assert_eq!(
        TerminalSelection::word_at(&viewport, GridPoint::new(4, 2)).extract_text(&viewport),
        "passed"
    );
    assert_eq!(
        TerminalSelection::word_at(&viewport, GridPoint::new(5, 3)).extract_text(&viewport),
        "done"
    );

    // 3. In-viewport search: case-sensitivity, query cap, combining alignment, and match cap.
    let mut search = ViewportSearch::new();
    let huge_query = format!("a{}", "é".repeat(MAX_SEARCH_QUERY_BYTES));
    search.set_query(huge_query, true);
    assert!(search.query().len() <= MAX_SEARCH_QUERY_BYTES);
    assert_eq!(search.query().len(), MAX_SEARCH_QUERY_BYTES - 1);

    search.set_query("b", true);
    search.recompute(&viewport);
    assert!(
        search
            .matches()
            .iter()
            .any(|m| m.row == 3 && m.col_start == 1 && m.col_end == 2)
    );
    search.set_query("passed", true);
    search.recompute(&viewport);
    assert_eq!(
        search
            .active_match()
            .map(|m| (m.row, m.col_start, m.col_end)),
        Some((4, 2, 8))
    );
    search.set_query("done", true);
    search.recompute(&viewport);
    assert_eq!(
        search
            .active_match()
            .map(|m| (m.row, m.col_start, m.col_end)),
        Some((5, 3, 7))
    );
    search.clear();

    search.set_query("alpha", false);
    search.recompute(&viewport);
    assert_eq!(search.match_summary(), (1, 2));
    assert_eq!(
        search.next_match().map(|m| (m.row, m.col_start)),
        Some((1, 6))
    );
    assert_eq!(search.match_summary(), (2, 2));
    assert_eq!(
        search.next_match().map(|m| (m.row, m.col_start)),
        Some((0, 0))
    );
    assert_eq!(
        search.prev_match().map(|m| (m.row, m.col_start)),
        Some((1, 6))
    );

    search.set_query("Alpha", true);
    search.recompute(&viewport);
    assert_eq!(search.match_summary(), (1, 1));
    assert_eq!(search.active_match().map(|m| m.row), Some(1));

    // Dense viewport exceeding MAX_SEARCH_MATCHES must cap strictly at MAX_SEARCH_MATCHES.
    let mut dense = TerminalViewport::new(100, 30)?;
    let dense_rows: Vec<DirtyRow> = (0..30)
        .map(|y| synthetic_row(y, None, "a".repeat(100), None))
        .collect();
    dense.apply_delta(&RenderFrameDelta {
        cols: 100,
        rows: 30,
        dirty: RenderDirtyKind::Full,
        synchronized_output: false,
        active_screen_alt: false,
        cursor: CursorSnapshot::default(),
        colors: RenderColors::default(),
        dirty_rows: dense_rows,
        kitty: KittyDelta::default(),
        scroll: None,
        exit_codes: Vec::new(),
    })?;
    search.set_query("a", true);
    search.recompute(&dense);
    assert_eq!(search.matches().len(), MAX_SEARCH_MATCHES);

    Ok(())
}

#[test]
fn workspace_dnd_pinning_swap_zoom_and_close_contract() -> Result<(), Box<dyn Error>> {
    let mut tree = WorkspaceTree::new();
    tree.add_project(
        ProjectId(1),
        format!("  \u{202E}alpha\x07\u{200B}{}  ", "x".repeat(200)),
        "/tmp/a",
        TabId(1),
        "t1\u{2028}",
        PaneId(1),
    )?;
    tree.add_tab(ProjectId(1), TabId(2), "t2", PaneId(2))?;
    tree.add_tab(ProjectId(1), TabId(3), "t3", PaneId(3))?;
    tree.add_project(ProjectId(2), "beta", "/tmp/b", TabId(4), "t4", PaneId(4))?;

    // Label sanitization & length cap enforced on construction and rename.
    assert_eq!(
        tree.rename_project(ProjectId(1), " \u{202E}\u{200B}\x07 "),
        Err(LayoutError::InvalidName)
    );
    let p1 = tree
        .projects()
        .iter()
        .find(|p| p.id == ProjectId(1))
        .ok_or("missing project 1")?;
    assert_eq!(p1.name.chars().count(), MAX_WORKSPACE_NAME_CHARS);
    assert!(p1.name.starts_with("alpha"));
    assert!(!p1.name.contains(['\u{202E}', '\x07', '\u{200B}']));

    // Workspace reorder clamps out-of-bounds indices cleanly.
    tree.reorder_project(ProjectId(1), 99)?;
    let order: Vec<ProjectId> = tree.projects().iter().map(|p| p.id).collect();
    assert_eq!(order, vec![ProjectId(2), ProjectId(1)]);
    tree.reorder_project(ProjectId(1), 0)?;

    // Pinned-first invariant across pin/unpin and intra- + cross-project reorder.
    assert!(tree.toggle_pin_tab(TabId(3))?);
    assert!(tree.toggle_pin_tab(TabId(2))?);
    tree.reorder_tab(TabId(3), ProjectId(1), 99)?;
    tree.reorder_tab(TabId(1), ProjectId(1), 0)?;
    assert!(!tree.toggle_pin_tab(TabId(2))?);

    tree.select_tab(ProjectId(2), TabId(4))?;
    tree.reorder_tab(TabId(4), ProjectId(1), 0)?;
    let p1_tabs: Vec<(TabId, bool)> = tree
        .projects()
        .iter()
        .find(|p| p.id == ProjectId(1))
        .map(|p| p.tabs.iter().map(|t| (t.id, t.pinned)).collect())
        .unwrap_or_default();
    assert_eq!(
        p1_tabs,
        vec![
            (TabId(3), true),
            (TabId(4), false),
            (TabId(2), false),
            (TabId(1), false),
        ]
    );
    let p2 = tree
        .projects()
        .iter()
        .find(|p| p.id == ProjectId(2))
        .ok_or("empty source project must stay alive")?;
    assert!(p2.tabs.is_empty() && p2.active_tab == TabId(0));
    assert_eq!(tree.active_project_id(), Some(ProjectId(1)));
    assert_eq!(tree.active_tab().map(|t| t.id), Some(TabId(4)));
    assert!(tree.invariants_hold());

    // Zoom invariants: 1-pane no-op, zoomed blocks hidden directional focus, select/swap/split/close clear zoom.
    assert_eq!(tree.toggle_zoom_pane(TabId(4), PaneId(4))?, None);
    tree.split_pane(PaneId(4), SplitAxis::Horizontal, PaneId(5))?;
    tree.rename_pane(PaneId(5), Some("  \u{202E}logs\u{200B}  ".into()))?;
    assert_eq!(tree.pane_custom_title(PaneId(5)), Some("logs"));
    assert_eq!(tree.toggle_zoom_pane(TabId(4), PaneId(5))?, Some(PaneId(5)));
    assert_eq!(tree.compute_pane_rects(LayoutRect::UNIT)?.len(), 1);
    assert_eq!(
        tree.focus_direction_in(SplitDirection::Left, LayoutRect::UNIT),
        None
    );
    tree.select_pane(PaneId(4))?;
    assert_eq!(tree.active_tab().and_then(|t| t.zoomed_pane), None);

    assert_eq!(tree.toggle_zoom_pane(TabId(4), PaneId(5))?, Some(PaneId(5)));
    tree.swap_panes(TabId(4), PaneId(4), PaneId(5))?;
    let t4 = tree.active_tab().ok_or("missing active tab 4")?;
    assert_eq!(t4.root.pane_ids(), vec![PaneId(5), PaneId(4)]);
    assert_eq!(t4.zoomed_pane, None);

    assert_eq!(tree.toggle_zoom_pane(TabId(4), PaneId(5))?, Some(PaneId(5)));
    tree.split_pane(PaneId(5), SplitAxis::Vertical, PaneId(6))?;
    assert_eq!(tree.active_tab().and_then(|t| t.zoomed_pane), None);
    assert_eq!(tree.toggle_zoom_pane(TabId(4), PaneId(5))?, Some(PaneId(5)));
    tree.close_pane(PaneId(5))?;
    assert_eq!(tree.active_tab().and_then(|t| t.zoomed_pane), None);
    assert_eq!(tree.pane_custom_title(PaneId(5)), None);
    assert!(tree.invariants_hold());

    // Atomic swap_panes on a malformed deep tree (> MAX_SPLIT_DEPTH) must fail with zero mutation.
    let mut deep_branch = SplitNode::Leaf(PaneId(90_000));
    for idx in 0..=(MAX_SPLIT_DEPTH + 1) {
        deep_branch = SplitNode::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.5,
            first: Box::new(SplitNode::Leaf(PaneId(90_001 + idx as u64))),
            second: Box::new(deep_branch),
        };
    }
    let mut malformed = SplitNode::Split {
        axis: SplitAxis::Horizontal,
        ratio: 0.5,
        first: Box::new(SplitNode::Leaf(PaneId(80_001))),
        second: Box::new(deep_branch),
    };
    let snapshot = malformed.clone();
    assert_eq!(
        malformed.swap_panes(PaneId(80_001), PaneId(90_001)),
        Err(LayoutError::MaxSplitDepthExceeded)
    );
    assert_eq!(malformed, snapshot);

    // Closing a tab in a background project reports the workspace active tab/pane consistently.
    tree.add_tab(ProjectId(2), TabId(5), "bg1", PaneId(7))?;
    tree.add_tab(ProjectId(2), TabId(6), "bg2", PaneId(8))?;
    tree.select_tab(ProjectId(1), TabId(4))?;
    assert_eq!(
        tree.close_pane(PaneId(8))?,
        ClosePaneOutcome::TabClosed {
            project_id: ProjectId(2),
            closed_tab: TabId(6),
            new_active_tab: Some(TabId(4)),
            new_active_pane: Some(PaneId(6)),
        }
    );

    // Closing a project returns every owned pane ID and advances active_project cleanly.
    let closed_panes = tree.close_project(ProjectId(1))?;
    assert_eq!(
        closed_panes,
        vec![PaneId(3), PaneId(6), PaneId(4), PaneId(2), PaneId(1)]
    );
    assert_eq!(tree.active_project_id(), Some(ProjectId(2)));
    assert_eq!(tree.close_project(ProjectId(2))?, vec![PaneId(7)]);
    assert_eq!(tree.active_project_id(), None);
    assert!(tree.invariants_hold());

    Ok(())
}

#[test]
fn session_badge_detection_and_smart_title_contract() {
    // Agent priority over host runtime + env-assignment skip across agent & dev passes.
    assert_eq!(
        detect_session_badge(Some("✳ Claude — termoth"), Some("node")),
        SessionBadgeKind::Claude
    );
    assert_eq!(
        detect_session_badge(Some("✳ Claude"), Some("cargo")),
        SessionBadgeKind::Claude
    );
    assert_eq!(
        detect_session_badge(Some("CLAUDE_CONFIG_DIR=/tmp cargo check"), None),
        SessionBadgeKind::Rust
    );

    // An agent process beats the title; a shell takes no icon from it; words match whole.
    assert_eq!(
        detect_session_badge(Some("claude helper"), Some("agy")),
        SessionBadgeKind::Antigravity
    );
    assert_eq!(
        detect_session_badge(Some("notes-claude"), Some("zsh")),
        SessionBadgeKind::Shell
    );
    assert_eq!(
        detect_session_badge(Some("notes-claude"), None),
        SessionBadgeKind::Shell
    );

    // Hidden dotfiles, file path arguments, and shell prompts must not misfire.
    assert_eq!(
        detect_session_badge(Some("vim Cargo.toml"), None),
        SessionBadgeKind::Editor
    );
    for cmd in [
        "ls ~/.claude/settings.json",
        "cat /tmp/docker-compose.yml",
        "ls -la .git",
    ] {
        assert_eq!(
            detect_session_badge(Some(cmd), Some("zsh")),
            SessionBadgeKind::Shell
        );
    }
    assert_eq!(
        detect_session_badge(Some("dev@box:~/projects/docker"), Some("zsh")),
        SessionBadgeKind::Shell
    );

    // MAX_BADGE_SCAN_BYTES: UTF-8 boundary safe and backs up on mid-word truncation ("github" != "git").
    let mid_word = format!("{} github", "a".repeat(MAX_BADGE_SCAN_BYTES - 4));
    assert_eq!(
        detect_session_badge(Some(&mid_word), None),
        SessionBadgeKind::Shell
    );
    let oversized_utf8 = format!("{} claude", "é".repeat(MAX_BADGE_SCAN_BYTES));
    assert_eq!(
        detect_session_badge(Some(&oversized_utf8), None),
        SessionBadgeKind::Shell
    );

    // smart_session_title: strips controls/Bidi/zero-width/line-sep, caps at 128 chars, leaves URLs intact.
    let hostile = format!(
        "  \x1b\u{009b}\u{061C}\u{200B}\u{200E}\u{2028}\u{202E}\u{2060}\u{2066}\u{FEFF}{}  ",
        "a".repeat(200)
    );
    let sanitized = smart_session_title(Some(&hostile), None, None, "shell");
    assert_eq!(sanitized.chars().count(), MAX_WORKSPACE_NAME_CHARS);
    assert!(sanitized.chars().all(|c| c == 'a'));

    assert_eq!(
        smart_session_title(
            Some(" \u{202E}\x07 "),
            Some("dev@box:~/path/repo"),
            None,
            "shell"
        ),
        "repo"
    );
    assert_eq!(
        smart_session_title(None, Some("dev@box:~"), None, "shell"),
        "~"
    );
    assert_eq!(
        smart_session_title(None, Some("https://user@host:8080/api/v1"), None, "shell"),
        "https://user@host:8080/api/v1"
    );
    assert_eq!(
        smart_session_title(None, Some("ssh://git@host:org/repo"), None, "shell"),
        "ssh://git@host:org/repo"
    );
    assert_eq!(
        smart_session_title(None, None, Some("C:\\work\\my-repo\\"), "shell"),
        "my-repo"
    );
}

#[test]
fn printed_path_bounds_contract() -> Result<(), Box<dyn Error>> {
    for (line, pointed, want) in [
        (
            "see src/main.rs:12:5: error",
            "main",
            Some(("src/main.rs", "src/main.rs:12:5")),
        ),
        ("src/a.rs:7:let x", "a.rs", Some(("src/a.rs", "src/a.rs:7"))),
        ("Update(~/b/c.md).", "b/", Some(("~/b/c.md", "~/b/c.md"))),
        (
            "app/(g)/[id]/p.tsx",
            "id",
            Some(("app/(g)/[id]/p.tsx", "app/(g)/[id]/p.tsx")),
        ),
        (
            "--out=/tmp/x.log",
            "x.log",
            Some(("/tmp/x.log", "/tmp/x.log")),
        ),
        (
            "file:///tmp/a%20b.txt:3",
            "tmp",
            Some(("file:///tmp/a%20b.txt", "file:///tmp/a%20b.txt:3")),
        ),
        // An OSC 8 address is read from the link, not from its text.
        (
            "\x1b]8;;file:///tmp/a.txt\x1b\\good.txt\x1b]8;;\x1b\\",
            "good",
            Some(("file:///tmp/a.txt", "good.txt")),
        ),
        ("a plain word", "plain", None),
        ("src/a.rs:7:let x.y", "let", None),
        ("src/long\u{2026}", "long", None),
        ("ssh://host/a.rs", "a.rs", None),
        ("https://a.test/src/a.rs", "src", None),
    ] {
        let mut pane = GhosttyPane::new(GridSizePx::new(60, 2, 10, 20))?;
        let mut viewport = TerminalViewport::new(60, 2)?;
        pane.feed(line.as_bytes())?;
        viewport.apply_delta(&pane.render_delta()?)?;
        let drawn: String = viewport
            .row(0)
            .ok_or("no row")?
            .runs
            .iter()
            .map(|run| run.text.as_str())
            .collect();
        let col = |text: &str| drawn.find(text).and_then(|at| u16::try_from(at).ok());
        let found = path_at(&viewport, 0, col(pointed).ok_or("not drawn")?);
        let Some((text, covered)) = want else {
            assert_eq!(found, None, "{line:?}");
            continue;
        };
        let found = found.ok_or(line)?;
        assert_eq!(found.text, text);
        let start = col(covered).ok_or("not drawn")?;
        let end = start + u16::try_from(covered.len())?;
        assert_eq!(
            found.spans,
            [SearchMatch {
                row: 0,
                col_start: start,
                col_end: end
            }]
        );
    }
    Ok(())
}
