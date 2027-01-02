use std::error::Error;
use termoth_protocol::{FindMatch, FindOutcome, FindStep, MAX_FIND_MATCHES};
use termoth_vt::{
    CompressionMode, FormatKind, FormatOpts, GhosttyPane, GridSizePx, KeyCode, KeyEncoder,
    KeyEventInput, KeyMods, PaneConfig, RenderDirtyKind, RgbColor, RowRange, ScrollPosition,
    SemanticEventKind, SemanticKind, SemanticPromptKind, VtEffect, VtEngine, kitty_key_flags,
};

fn default_grid() -> GridSizePx {
    GridSizePx::new(80, 24, 10, 20)
}

#[test]
fn vt_feed_render_delta_clean_and_formatter_contract() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(default_grid())?;
    assert_eq!(pane.capabilities().major, 1);
    assert!(pane.capabilities().minor >= 1);

    let input = b"Hello, \x1b[1;38;2;255;128;0mTermoth\x1b[0m!\r\nSecond line";
    let report = pane.feed(input)?;
    assert_eq!(report.bytes_consumed, input.len());
    assert!(report.vt_ground);
    assert!(!report.processing_error);

    let delta = pane.render_delta()?;
    assert_eq!(delta.cols, 80);
    assert_eq!(delta.rows, 24);
    assert_ne!(delta.dirty, RenderDirtyKind::Clean);
    assert!(!delta.dirty_rows.is_empty());

    let row0 = delta
        .dirty_rows
        .iter()
        .find(|r| r.viewport_y == 0)
        .ok_or("row 0 missing from dirty_rows")?;
    let styled_run = row0
        .runs
        .iter()
        .find(|r| r.text.contains("Termoth"))
        .ok_or("styled Termoth run missing from row 0")?;
    assert!(styled_run.style.bold);
    assert_eq!(
        styled_run.style.fg,
        Some(RgbColor {
            r: 255,
            g: 128,
            b: 0
        })
    );

    // Explicit clean cycle: second render_delta with no writes must be clean.
    let clean_delta = pane.render_delta()?;
    assert_eq!(clean_delta.dirty, RenderDirtyKind::Clean);
    assert!(clean_delta.dirty_rows.is_empty());

    let plain = pane.format(&FormatOpts {
        format: FormatKind::Plain,
        ..FormatOpts::default()
    })?;
    assert!(plain.contains("Hello, Termoth!"));
    assert!(plain.contains("Second line"));
    assert!(!plain.contains('\x1b'));

    let vt = pane.format(&FormatOpts {
        format: FormatKind::Vt,
        ..FormatOpts::default()
    })?;
    assert!(vt.contains("Termoth"));
    assert!(vt.contains("\x1b["));

    Ok(())
}

#[test]
fn protocol_fidelity_dec2026_dec2027_osc133_osc8_osc7_notifications() -> Result<(), Box<dyn Error>>
{
    let mut pane = GhosttyPane::new(default_grid())?;

    // DEC 2026 synchronized output begin + render hold effect.
    let hold_on = pane.feed(b"\x1b[?2026h")?;
    assert!(hold_on.synchronized_output);
    assert!(
        hold_on
            .effects
            .contains(&VtEffect::RenderHold { held: true })
    );
    let mid_delta = pane.render_delta()?;
    assert!(mid_delta.synchronized_output);

    // DEC 2026 synchronized output end.
    let hold_off = pane.feed(b"\x1b[?2026l")?;
    assert!(!hold_off.synchronized_output);
    assert!(
        hold_off
            .effects
            .contains(&VtEffect::RenderHold { held: false })
    );

    // DEC 2027 grapheme clustering + ZWJ family emoji.
    let zwj = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    let zwj_seq = format!("\x1b[?2027hA{zwj}B\r\n");
    pane.feed(zwj_seq.as_bytes())?;
    assert!(pane.key_mode_state()?.grapheme_cluster);
    let zwj_delta = pane.render_delta()?;
    let row0 = zwj_delta
        .dirty_rows
        .iter()
        .find(|r| r.viewport_y == 0)
        .ok_or("row 0 missing for ZWJ check")?;
    let row0_text: String = row0.runs.iter().map(|r| r.text.as_str()).collect();
    assert!(row0_text.starts_with(&format!("A{zwj}B")));
    let snapshot_row0 = pane.snapshot_rows(RowRange::new(0, 1))?;
    assert_eq!(snapshot_row0.len(), 1);
    assert_eq!(snapshot_row0[0].text, format!("A{zwj}B"));

    // OSC 133 semantic prompt lifecycle + exit code + OSC 8 hyperlink.
    let osc_batch = concat!(
        "\x1b]133;A\x07$ ",
        "\x1b]133;B\x07echo link\r\n",
        "\x1b]133;C\x07\x1b]8;;https://termoth.dev\x07Termoth\x1b]8;;\x07\r\n",
        "\x1b]133;D;42\x07",
        "\x1b]7;file://localhost/tmp/termoth-work\x07",
        "\x1b]9;Build complete\x07",
        "\x1b]777;notify;Termoth;All green\x07",
    );
    let osc_report = pane.feed(osc_batch.as_bytes())?;

    // OSC 7 CWD effect.
    assert!(osc_report.effects.contains(&VtEffect::PwdChanged(
        "file://localhost/tmp/termoth-work".to_owned()
    )));

    // OSC 9 & OSC 777 desktop notification effects.
    assert!(osc_report.effects.contains(&VtEffect::DesktopNotification {
        title: String::new(),
        body: "Build complete".to_owned(),
    }));
    assert!(osc_report.effects.contains(&VtEffect::DesktopNotification {
        title: "Termoth".to_owned(),
        body: "All green".to_owned(),
    }));

    // OSC 133 semantic prompt events + exit code 42.
    assert!(osc_report.effects.iter().any(|e| matches!(
        e,
        VtEffect::SemanticPrompt {
            kind: SemanticEventKind::CommandEnd,
            exit_code: Some(42),
            ..
        }
    )));
    assert!(
        pane.semantic_zones()
            .iter()
            .any(|z| z.kind == SemanticKind::Output && z.exit_code == Some(42))
    );

    // OSC 8 hyperlink extracted in render delta.
    let link_delta = pane.render_delta()?;
    let has_hyperlink = link_delta.dirty_rows.iter().any(|row| {
        row.runs.iter().any(|run| {
            run.text == "Termoth" && run.hyperlink.as_deref() == Some("https://termoth.dev")
        })
    });
    assert!(
        has_hyperlink,
        "expected OSC 8 hyperlink run in render delta"
    );

    Ok(())
}

#[test]
fn kitty_keyboard_encoder_legacy_vs_disambiguate_contract() -> Result<(), Box<dyn Error>> {
    let mut encoder = KeyEncoder::new()?;
    let mut ctrl_c = KeyEventInput::press(KeyCode::C, KeyMods::CTRL);
    ctrl_c.unshifted_codepoint = Some('c');

    // Legacy encoding: Ctrl+C -> ETX (0x03).
    encoder.set_kitty_flags(kitty_key_flags::DISABLED)?;
    let legacy_bytes = encoder.encode(&ctrl_c)?;
    assert_eq!(legacy_bytes, vec![0x03]);

    // Kitty disambiguate mode: Ctrl+C -> CSI 99 ; 5 u.
    encoder.set_kitty_flags(kitty_key_flags::DISAMBIGUATE)?;
    let kitty_bytes = encoder.encode(&ctrl_c)?;
    assert_eq!(kitty_bytes, b"\x1b[99;5u");

    // Verify 0-RTT sync from terminal KeyModeState after CSI > 1 u.
    let mut pane = GhosttyPane::new(default_grid())?;
    pane.feed(b"\x1b[>1u")?;
    let modes = pane.key_mode_state()?;
    assert_ne!(modes.kitty_flags & kitty_key_flags::DISAMBIGUATE, 0);

    let mut remote_encoder = KeyEncoder::new()?;
    remote_encoder.apply_mode_state(&modes)?;
    assert_eq!(remote_encoder.encode(&ctrl_c)?, b"\x1b[99;5u");

    Ok(())
}

#[test]
fn kitty_graphics_placement_pixels_and_generation_contract() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(default_grid())?;

    // 2x2 RGBA pixels: red, green, blue, yellow.
    let expected_rgba: [u8; 16] = [
        0xFF, 0x00, 0x00, 0xFF, // red
        0x00, 0xFF, 0x00, 0xFF, // green
        0x00, 0x00, 0xFF, 0xFF, // blue
        0xFF, 0xFF, 0x00, 0xFF, // yellow
    ];
    let kitty_apc = b"\x1b_Ga=T,f=32,s=2,v=2,i=42,c=2,r=1;/wAA/wD/AP8AAP////8A/w==\x1b\\";
    pane.feed(kitty_apc)?;

    let delta = pane.render_delta()?;
    assert!(delta.kitty.changed);
    assert!(delta.kitty.storage_generation > 0);
    assert!(delta.kitty.placements_generation > 0);
    assert_eq!(delta.kitty.placements.len(), 1);
    assert_eq!(delta.kitty.images.len(), 1);

    let placement = &delta.kitty.placements[0];
    assert_eq!(placement.image_id, 42);
    assert!(placement.image_generation > 0);
    assert_eq!(placement.grid_cols, 2);
    assert_eq!(placement.grid_rows, 1);

    let image = &delta.kitty.images[0];
    assert_eq!(image.image_id, 42);
    assert_eq!(image.width, 2);
    assert_eq!(image.height, 2);
    assert_eq!(image.generation, placement.image_generation);
    assert_eq!(image.rgba_pixels.as_slice(), &expected_rgba);

    // Next frame with no graphics changes must report unchanged with zero pixel re-uploads.
    let steady = pane.render_delta()?;
    assert!(!steady.kitty.changed);
    assert!(steady.kitty.images.is_empty());
    assert_eq!(
        steady.kitty.storage_generation,
        delta.kitty.storage_generation
    );
    assert_eq!(
        steady.kitty.placements_generation,
        delta.kitty.placements_generation
    );

    Ok(())
}

#[test]
fn tracked_allocator_and_scrollback_compression_contract() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(default_grid())?;

    let mut payload = String::new();
    for i in 0..400u32 {
        payload.push_str(&format!(
            "scrollback-line-{i:04} alpha beta gamma delta\r\n"
        ));
    }
    pane.feed(payload.as_bytes())?;

    let before = pane.memory_snapshot()?;
    assert!(before.tracked_allocator_bytes > 0);
    assert!(before.primary_pages >= 1);
    assert!(before.primary_resident_bytes > 0);

    let _status = pane.compress(CompressionMode::Full)?;

    let after = pane.memory_snapshot()?;
    assert!(after.tracked_allocator_bytes > 0);
    assert!(after.primary_pages >= 1);

    // Accessing scrollback after compression must transparently restore logical contents.
    let rows = pane.snapshot_rows(RowRange::new(0, 3))?;
    assert!(!rows.is_empty());
    assert!(rows[0].text.contains("scrollback-line-"));

    Ok(())
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(TABLE[((triple >> 18) & 0x3F) as usize]));
        out.push(char::from(TABLE[((triple >> 12) & 0x3F) as usize]));
        if chunk.len() > 1 {
            out.push(char::from(TABLE[((triple >> 6) & 0x3F) as usize]));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(TABLE[(triple & 0x3F) as usize]));
        } else {
            out.push('=');
        }
    }
    out
}

struct TempFileGuard(std::path::PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn security_fail_closed_clipboard_kitty_medium_and_effect_budget_contract()
-> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(default_grid())?;

    // (a) OSC 52 clipboard read (`?`) must be denied fail-closed by default:
    // no PTY exfiltration reply and no clipboard effect emitted.
    let osc52_read = pane.feed(b"\x1b]52;c;?\x07")?;
    assert!(
        osc52_read.effects.is_empty(),
        "OSC 52 read must be denied by default, got {:?}",
        osc52_read.effects
    );

    // OSC 52 clipboard write must also be denied by default without copying payload bytes.
    let osc52_write = pane.feed(b"\x1b]52;c;c2VjcmV0\x07")?;
    assert!(
        !osc52_write
            .effects
            .iter()
            .any(|e| matches!(e, VtEffect::ClipboardWrite { .. })),
        "default denied clipboard write must not copy payload into EffectSink"
    );

    // Allowed, a write is reported and a read is still refused.
    let mut writable = GhosttyPane::new(default_grid())?;
    writable.allow_clipboard_write();
    let written = writable.feed(b"\x1b]52;c;c2VjcmV0\x07")?;
    assert!(written.effects.iter().any(|e| matches!(
        e,
        VtEffect::ClipboardWrite { entries, .. }
            if entries.iter().any(|entry| entry.data == b"secret")
    )));
    assert!(writable.feed(b"\x1b]52;c;?\x07")?.effects.is_empty());
    // OSC 5522 is answered `DENIED`, so its text is not taken either.
    let kitty_write = writable.feed(
        b"\x1b]5522;type=write\x1b\\\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;c2VjcmV0\x1b\\\x1b]5522;type=wdata\x1b\\",
    )?;
    assert!(
        !kitty_write
            .effects
            .iter()
            .any(|e| matches!(e, VtEffect::ClipboardWrite { .. }))
    );

    // The refusal takes the write back also when it echoes the program's `id`.
    let with_id = writable.feed(
        b"\x1b]5522;type=write:id=a1\x1b\\\x1b]5522;type=wdata:id=a1:mime=dGV4dC9wbGFpbg==;c2VjcmV0\x1b\\\x1b]5522;type=wdata:id=a1\x1b\\",
    )?;
    // Answered at all, so that no write below is a refusal and not a sequence left unread.
    assert!(with_id.effects.iter().any(|e| matches!(
        e,
        VtEffect::WritePty(reply)
            if reply.starts_with(b"\x1b]5522;type=write:status=EPERM:id=a1")
    )));
    assert!(
        !with_id
            .effects
            .iter()
            .any(|e| matches!(e, VtEffect::ClipboardWrite { .. }))
    );

    // (b) Kitty graphics file medium (`t=f`) must be rejected fail-closed even for
    // an existing, valid 1x1 RGBA host file.
    let tmp_path =
        std::env::temp_dir().join(format!("termoth-vt-kitty-deny-{}.rgba", std::process::id()));
    std::fs::write(&tmp_path, [0xFFu8, 0x00, 0x00, 0xFF])?;
    let _guard = TempFileGuard(tmp_path.clone());

    let encoded_path = encode_base64(tmp_path.to_string_lossy().as_bytes());
    let kitty_file_apc = format!("\x1b_Ga=T,t=f,f=32,s=1,v=1,i=99;{encoded_path}\x1b\\");
    pane.feed(kitty_file_apc.as_bytes())?;

    assert!(
        pane.kitty_image(99)?.is_none(),
        "Kitty file-medium image must be rejected fail-closed"
    );
    let kitty_delta = pane.render_delta()?;
    assert!(kitty_delta.kitty.images.is_empty());
    assert!(kitty_delta.kitty.placements.is_empty());

    // (c) EffectSink enforces per-string (8 KiB) and total queue (1 MiB) byte budgets
    // under oversized and flooded OSC notifications without panicking or OOMing.
    let oversized_title = "T".repeat(16 * 1024);
    let oversized_osc = format!("\x1b]2;{oversized_title}\x07\x1b]9;{oversized_title}\x07");
    let oversized_report = pane.feed(oversized_osc.as_bytes())?;
    for effect in &oversized_report.effects {
        match effect {
            VtEffect::TitleChanged(title) => assert!(title.len() <= 8 * 1024),
            VtEffect::DesktopNotification { title, body } => {
                assert!(title.len() <= 8 * 1024);
                assert!(body.len() <= 8 * 1024);
            }
            _ => {}
        }
    }

    let body = "N".repeat(1500);
    let mut flood = String::new();
    for i in 0..1200u32 {
        flood.push_str(&format!("\x1b]777;notify;msg-{i};{body}\x07"));
    }
    let flood_report = pane.feed(flood.as_bytes())?;
    assert!(
        !flood_report.effects.is_empty(),
        "expected bounded desktop notifications from flood"
    );
    assert!(
        flood_report.effects.len() < 1200,
        "expected EffectSink 1 MiB byte budget to evict oldest notifications (got {})",
        flood_report.effects.len()
    );
    let total_payload_bytes: usize = flood_report
        .effects
        .iter()
        .map(|e| match e {
            VtEffect::DesktopNotification { title, body } => title.len() + body.len(),
            _ => 0,
        })
        .sum();
    assert!(
        total_payload_bytes <= 1024 * 1024,
        "total queued effect bytes exceeded 1 MiB budget: {total_payload_bytes}"
    );
    assert_eq!(termoth_vt::callback_panic_count(), 0);

    Ok(())
}

#[test]
fn resize_drains_mode_2048_size_report_and_render_hold_immediately() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(default_grid())?;

    // Enable Mode 2048 in-band size reports and DEC 2026 synchronized output.
    let enable = pane.feed(b"\x1b[?2048h\x1b[?2026h")?;
    assert!(enable.synchronized_output);
    assert!(
        enable
            .effects
            .contains(&VtEffect::WritePty(b"\x1b[48;24;80;480;800t".to_vec())),
        "expected initial Mode 2048 size report on enable, got {:?}",
        enable.effects
    );

    // Resizing must drain the Mode 2048 WritePty reply and RenderHold release immediately
    // without stranding effects until a subsequent `feed()`.
    let resize_effects = pane.resize(GridSizePx::new(120, 40, 10, 20))?;
    assert!(
        resize_effects.contains(&VtEffect::WritePty(b"\x1b[48;40;120;800;1200t".to_vec())),
        "expected Mode 2048 in-band size report immediately on resize, got {resize_effects:?}"
    );
    assert!(
        resize_effects.contains(&VtEffect::RenderHold { held: false }),
        "expected RenderHold release immediately on resize, got {resize_effects:?}"
    );

    // Subsequent empty feed must not re-emit already-drained resize effects.
    let after = pane.feed(b"")?;
    assert!(!after.synchronized_output);
    assert!(after.effects.is_empty());

    Ok(())
}

#[test]
fn osc133_multiline_prompt_resize_blanks_instead_of_duplicating_and_mode_2027_default()
-> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(GridSizePx::new(180, 34, 10, 20))?;

    // 1. Mode 2027 (grapheme clustering) must be active by default without CSI ?2027h
    //    and must persist across terminal reset (RIS).
    assert!(
        pane.key_mode_state()?.grapheme_cluster,
        "Mode 2027 (grapheme_cluster) must be enabled by default"
    );
    let zwj = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    pane.feed(format!("X{zwj}Y\r\n").as_bytes())?;
    let zwj_row = pane.snapshot_rows(RowRange::new(0, 1))?;
    assert_eq!(zwj_row.len(), 1);
    assert_eq!(zwj_row[0].text, format!("X{zwj}Y"));

    pane.reset()?;
    assert!(
        pane.key_mode_state()?.grapheme_cluster,
        "Mode 2027 (grapheme_cluster) default must persist across terminal reset"
    );

    let header_180 = "workspace/termoth [feat/m2-shell-integration] +0 ~2 -0  rust 1.101.0  node 22.14.0  cargo-workspace  status:clean  branch:main  region:local  09:42:15";
    let header_140 =
        "workspace/termoth [feat/m2-shell-integration] +0 ~2 -0  rust 1.101.0  09:42:15";
    assert!(header_180.len() > 140 && header_180.len() < 180);
    assert!(header_140.len() < 140);

    // 2. Negative control: without `redraw=1` in OSC 133;A, `libghostty-vt` keeps
    //    `shell_redraws_prompt = false` and wraps the >140-column header onto extra rows on shrink.
    {
        let mut no_redraw_pane = GhosttyPane::new(GridSizePx::new(180, 34, 10, 20))?;
        let prompt_without_redraw =
            format!("\x1b]133;A;cl=line\x07{header_180}\r\n\u{276F} \x1b]133;B\x07");
        no_redraw_pane.feed(prompt_without_redraw.as_bytes())?;
        let _ = no_redraw_pane.resize(GridSizePx::new(140, 34, 10, 20))?;
        let wrapped_rows = no_redraw_pane.snapshot_rows(RowRange::new(0, 6))?;
        assert!(
            wrapped_rows[0].text.starts_with("workspace/termoth"),
            "without redraw=1, prompt header must remain unblanked on row 0 (got {wrapped_rows:?})"
        );
        assert!(
            wrapped_rows[1].text.contains("09:42:15"),
            "without redraw=1, >140-col prompt header must wrap onto row 1 (got {wrapped_rows:?})"
        );
        assert_eq!(
            wrapped_rows[2].text, "\u{276F}",
            "without redraw=1, second prompt line must be pushed down to row 2 (got {wrapped_rows:?})"
        );
    }

    // 3. Positive contract: with `OSC 133;A;redraw=1;cl=line` .. `OSC 133;B`, `libghostty-vt`
    //    blanks the marked prompt rows before column reflow across 10 full 180 -> 140 -> 180
    //    resize cycles with zero orphaned wrapped rows or duplicated headers.
    let prompt_180 =
        format!("\x1b]133;A;redraw=1;cl=line\x07{header_180}\r\n\u{276F} \x1b]133;B\x07");
    let prompt_140 =
        format!("\x1b]133;A;redraw=1;cl=line\x07{header_140}\r\n\u{276F} \x1b]133;B\x07");
    pane.feed(prompt_180.as_bytes())?;

    let initial_delta = pane.render_delta()?;
    let row0 = initial_delta
        .dirty_rows
        .iter()
        .find(|r| r.viewport_y == 0)
        .ok_or("row 0 missing after initial multi-line prompt")?;
    let row1 = initial_delta
        .dirty_rows
        .iter()
        .find(|r| r.viewport_y == 1)
        .ok_or("row 1 missing after initial multi-line prompt")?;
    assert_eq!(row0.semantic_prompt, Some(SemanticPromptKind::Primary));
    assert_eq!(row1.semantic_prompt, Some(SemanticPromptKind::Continuation));

    for cycle in 0..10u32 {
        // Shrink 180 -> 140: prompt rows must be blanked cleanly before column reflow.
        let _ = pane.resize(GridSizePx::new(140, 34, 10, 20))?;
        let shrunk_delta = pane.render_full_delta()?;
        assert_eq!(shrunk_delta.cols, 140);
        assert_eq!(shrunk_delta.rows, 34);
        let shrunk_rows = pane.snapshot_rows(RowRange::new(0, 8))?;
        assert!(
            shrunk_rows.iter().all(|row| row.text.is_empty()),
            "cycle {cycle}: OSC 133;A;redraw=1 prompt rows must be blanked on 180->140 shrink (got {shrunk_rows:?})"
        );

        // Simulated shell SIGWINCH redraw at 140 columns.
        pane.feed(format!("\r\x1b[1A\x1b[J{prompt_140}").as_bytes())?;
        let redrawn_140 = pane.snapshot_rows(RowRange::new(0, 8))?;
        let occurrences_140 = redrawn_140
            .iter()
            .filter(|row| row.text.contains("workspace/termoth"))
            .count();
        assert_eq!(
            occurrences_140, 1,
            "cycle {cycle}: redrawn 140-col header must appear once (got {redrawn_140:?})"
        );
        assert_eq!(redrawn_140[0].text, header_140);
        assert_eq!(redrawn_140[1].text, "\u{276F}");
        assert!(
            redrawn_140[2..].iter().all(|row| row.text.is_empty()),
            "cycle {cycle}: unexpected orphaned rows after 140-col redraw (got {redrawn_140:?})"
        );

        // Expand 140 -> 180: prompt rows must blank cleanly again before expanding redraw.
        let _ = pane.resize(GridSizePx::new(180, 34, 10, 20))?;
        let expanded_delta = pane.render_full_delta()?;
        assert_eq!(expanded_delta.cols, 180);
        assert_eq!(expanded_delta.rows, 34);
        let expanded_rows = pane.snapshot_rows(RowRange::new(0, 8))?;
        assert!(
            expanded_rows.iter().all(|row| row.text.is_empty()),
            "cycle {cycle}: OSC 133;A;redraw=1 prompt rows must be blanked on 140->180 expand (got {expanded_rows:?})"
        );

        // Simulated shell SIGWINCH redraw at 180 columns.
        pane.feed(format!("\r\x1b[1A\x1b[J{prompt_180}").as_bytes())?;
        let redrawn_180 = pane.snapshot_rows(RowRange::new(0, 8))?;
        let occurrences_180 = redrawn_180
            .iter()
            .filter(|row| row.text.contains("workspace/termoth"))
            .count();
        assert_eq!(
            occurrences_180, 1,
            "cycle {cycle}: redrawn 180-col header must appear once (got {redrawn_180:?})"
        );
        assert_eq!(redrawn_180[0].text, header_180);
        assert_eq!(redrawn_180[1].text, "\u{276F}");
        assert!(
            redrawn_180[2..].iter().all(|row| row.text.is_empty()),
            "cycle {cycle}: unexpected orphaned rows after 180-col redraw (got {redrawn_180:?})"
        );
    }

    Ok(())
}

fn top_row_text(pane: &mut GhosttyPane) -> Result<String, Box<dyn Error>> {
    let delta = pane.render_full_delta()?;
    let row = delta.dirty_rows.first().ok_or("frame without rows")?;
    let text: String = row.runs.iter().map(|run| run.text.as_str()).collect();
    Ok(text.trim_end().to_owned())
}

fn feed_lines(pane: &mut GhosttyPane, count: u32) -> Result<(), Box<dyn Error>> {
    for line in 0..count {
        pane.feed(format!("line {line}\r\n").as_bytes())?;
    }
    Ok(())
}

#[test]
fn vt_scrolled_viewport_stays_on_its_rows() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(default_grid())?;
    feed_lines(&mut pane, 200)?;

    pane.scroll_viewport(-50)?;
    let frame = pane.render_delta()?;
    assert_eq!(frame.scroll, Some(pane.scroll_position()?));
    let reading = top_row_text(&mut pane)?;
    assert_eq!(pane.scroll_position()?.offset_from_bottom, 50);
    feed_lines(&mut pane, 10)?;
    assert_eq!(top_row_text(&mut pane)?, reading);
    assert_eq!(pane.scroll_position()?.offset_from_bottom, 60);

    // Compressed history and the alternate screen keep the place.
    pane.compress(CompressionMode::Full)?;
    assert_eq!(top_row_text(&mut pane)?, reading);
    pane.feed(b"\x1b[?1049h")?;
    pane.scroll_viewport(-5)?;
    assert_eq!(pane.scroll_position()?.offset_from_bottom, 0);
    pane.feed(b"\x1b[?1049l")?;
    assert_eq!(top_row_text(&mut pane)?, reading);

    // Hostile values are clamped, and the bottom follows the output again.
    pane.scroll_viewport(i32::MIN)?;
    assert_eq!(top_row_text(&mut pane)?, "line 0");
    pane.scroll_to_row(u32::MAX)?;
    feed_lines(&mut pane, 3)?;
    assert_eq!(pane.scroll_position()?.offset_from_bottom, 0);

    pane.scroll_viewport(-20)?;
    pane.feed(b"\x1b[3J")?;
    assert_eq!(
        pane.scroll_position()?,
        ScrollPosition {
            offset_from_bottom: 0,
            total_rows: 24
        }
    );
    feed_lines(&mut pane, 30)?;
    assert_eq!(pane.scroll_position()?.offset_from_bottom, 0);
    Ok(())
}

#[test]
fn vt_discarded_history_moves_a_scrolled_viewport_to_the_oldest_row() -> Result<(), Box<dyn Error>>
{
    let config = PaneConfig {
        scrollback_max_bytes: 1,
        ..PaneConfig::default()
    };
    let mut pane = GhosttyPane::with_config(default_grid(), config)?;
    feed_lines(&mut pane, 100)?;
    pane.scroll_viewport(-40)?;
    feed_lines(&mut pane, 50_000)?;
    let position = pane.scroll_position()?;
    assert!(position.total_rows < 50_000);
    assert_eq!(position.offset_from_bottom, position.total_rows - 24);
    Ok(())
}

fn find(
    pane: &mut GhosttyPane,
    query: &str,
    case_sensitive: bool,
    step: FindStep,
) -> Result<(u32, bool, Option<FindMatch>), Box<dyn Error>> {
    assert!(pane.find_start(query, case_sensitive));
    while !pane.find_step()? {}
    match pane.find_select(step)? {
        FindOutcome::Found {
            total,
            more,
            selected,
        } => Ok((total, more, selected)),
        FindOutcome::Stopped => Err("search stopped".into()),
    }
}

fn selected_row(pane: &GhosttyPane, found: Option<FindMatch>) -> Result<String, Box<dyn Error>> {
    let row = found.ok_or("no match selected")?.row;
    let rows = pane.snapshot_rows(RowRange {
        start: row,
        end: row + 1,
    })?;
    Ok(rows.first().ok_or("no such row")?.text.clone())
}

#[test]
fn vt_find_matches_over_a_wrap_with_wide_and_joined_characters() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(GridSizePx::new(20, 4, 10, 20))?;
    pane.feed("abcdefghijklmnopqr\u{754c}Ne\u{301}edle\r\n".as_bytes())?;
    feed_lines(&mut pane, 30)?;

    let (total, _, found) = find(&mut pane, "R\u{754c}ne\u{301}", false, FindStep::Nearest)?;
    assert_eq!(total, 1);
    assert_eq!(
        found,
        Some(FindMatch {
            index: 1,
            row: 0,
            col: 17,
            end_row: 1,
            end_col: 2,
        })
    );
    // The match was out of sight.
    assert_eq!(pane.scroll_position()?.offset_from_bottom, 29);
    assert_eq!(find(&mut pane, "Ne", true, FindStep::Nearest)?.0, 1);
    Ok(())
}

#[test]
fn vt_find_never_points_at_other_text_after_history_moves() -> Result<(), Box<dyn Error>> {
    let config = PaneConfig {
        scrollback_max_bytes: 1,
        ..PaneConfig::default()
    };
    let mut pane = GhosttyPane::with_config(default_grid(), config)?;
    let feed_needles = |pane: &mut GhosttyPane, count: u32| -> Result<(), Box<dyn Error>> {
        for _ in 0..count {
            feed_lines(pane, 50)?;
            pane.feed(b"needle\r\n")?;
        }
        Ok(())
    };
    feed_needles(&mut pane, 400)?;

    // Output that discards old rows while the history is being read.
    assert!(pane.find_start("needle", false));
    assert!(!pane.find_step()?);
    feed_needles(&mut pane, 60)?;
    let (before, _, found) = find(&mut pane, "needle", false, FindStep::Previous)?;
    assert!(before > 1);
    assert_eq!(selected_row(&pane, found)?, "needle");

    feed_needles(&mut pane, 60)?;
    let (_, _, found) = find(&mut pane, "needle", false, FindStep::Previous)?;
    assert_eq!(selected_row(&pane, found)?, "needle");

    pane.resize(GridSizePx::new(5, 24, 10, 20))?;
    let (total, _, found) = find(&mut pane, "needle", false, FindStep::Next)?;
    assert!(total > 0);
    assert_eq!(selected_row(&pane, found)?, "needl");

    pane.feed(b"\x1b[2J\x1b[3J")?;
    assert_eq!(find(&mut pane, "needle", false, FindStep::Next)?.0, 0);
    Ok(())
}

/// A program changes the columns by itself, and a row read at the size asked for would go past its
/// end.
#[test]
fn vt_find_reads_the_columns_the_program_set() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(GridSizePx {
        cols: 100,
        rows: 4,
        cell_width_px: 8,
        cell_height_px: 16,
    })?;
    // Modes 40 and 3: 132 columns, wider than asked for.
    pane.feed(b"\x1b[?40h\x1b[?3h")?;
    pane.feed(format!("{}needle{}", " ".repeat(120), "\r\n".repeat(8)).as_bytes())?;
    let (total, _, found) = find(&mut pane, "needle", true, FindStep::Nearest)?;
    assert_eq!((total, found.map(|found| found.col)), (1, Some(120)));

    // 80 columns, narrower than asked for.
    pane.feed(b"\x1b[?3l")?;
    let (total, _, found) = find(&mut pane, "needle", true, FindStep::Nearest)?;
    assert_eq!((total, found.map(|found| found.col)), (1, Some(40)));
    Ok(())
}

#[test]
fn vt_find_past_the_cap_keeps_the_newest_and_says_there_are_more() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(default_grid())?;
    for _ in 0..200 {
        pane.feed(&[b'x'; 80])?;
    }
    let (total, more, found) = find(&mut pane, "x", false, FindStep::Nearest)?;
    assert_eq!((total, more), (MAX_FIND_MATCHES, true));
    assert!(found.is_some());
    assert!(!pane.find_start(&"x".repeat(4097), false));
    Ok(())
}

/// Any program can print one such cell, and a search must not be switched off by it.
#[test]
fn vt_find_goes_past_a_cell_with_more_marks_than_are_read() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(default_grid())?;
    pane.feed(format!("a{}\r\nneedle\r\n", "\u{301}".repeat(1100)).as_bytes())?;
    assert_eq!(find(&mut pane, "needle", true, FindStep::Nearest)?.0, 1);
    Ok(())
}

#[test]
fn clear_keeps_the_cursor_line_and_leaves_a_full_screen_program_alone() -> Result<(), Box<dyn Error>>
{
    let mut pane = GhosttyPane::new(default_grid())?;
    for line in 0..40 {
        pane.feed(format!("old {line}\r\n").as_bytes())?;
    }
    pane.feed(b"prompt$ ")?;
    let plain = FormatOpts {
        format: FormatKind::Plain,
        ..FormatOpts::default()
    };

    pane.feed(b"\x1b[?1049hfull screen")?;
    assert!(!pane.clear_screen_and_history()?);
    assert!(pane.format(&plain)?.contains("full screen"));
    pane.feed(b"\x1b[?1049l")?;

    assert!(pane.clear_screen_and_history()?);
    let left = pane.format(&plain)?;
    assert!(
        left.contains("prompt$") && !left.contains("old "),
        "{left:?}"
    );

    // A marked prompt stays whole, also one of two lines.
    pane.feed(b"\r\nout\r\n\x1b]133;A\x07top line\r\nprompt2$ ")?;
    assert!(pane.clear_screen_and_history()?);
    let left = pane.format(&plain)?;
    assert!(
        left.contains("top line\nprompt2$") && !left.contains("out"),
        "{left:?}"
    );

    // Under a scroll region only the history goes, and the region stays.
    let mut pane = GhosttyPane::new(default_grid())?;
    for line in 0..40 {
        pane.feed(format!("old {line}\r\n").as_bytes())?;
    }
    pane.feed(b"\x1b[2;5r\x1b[3;4H")?;
    let shown = |pane: &mut GhosttyPane| pane.format(&plain);
    assert!(pane.clear_screen_and_history()?);
    let left = shown(&mut pane)?;
    assert!(
        !left.contains("old 0") && left.contains("old 39"),
        "{left:?}"
    );
    // The cursor is where it was, and the fifth row is still the region's last.
    pane.feed(b"X\x1b[5;1H\nY")?;
    let lines: Vec<String> = shown(&mut pane)?.lines().map(str::to_owned).collect();
    assert_eq!(
        lines.get(4).map(|line| line.starts_with('Y')),
        Some(true),
        "{lines:?}"
    );
    Ok(())
}

#[test]
fn all_text_over_its_limit_is_the_newest_whole_lines_of_all_of_it() -> Result<(), Box<dyn Error>> {
    let mut pane = GhosttyPane::new(default_grid())?;
    // Each line wraps among multi-byte characters and spaces.
    let filler = "\u{e9} \u{65e5}  ".repeat(25);
    for line in 0..400 {
        pane.feed(format!("{line:04} {filler}end\r\n").as_bytes())?;
    }

    let (all, cut) = pane.all_text(usize::MAX)?;
    assert!(!cut);
    assert!(all.starts_with("0000 "));

    let (newest, cut) = pane.all_text(3000)?;
    assert!(cut);
    assert!(newest.len() <= 3000 && newest.len() > 2000);
    assert!(all.ends_with(&newest));
    assert!(newest.starts_with(|first: char| first.is_ascii_digit()));
    Ok(())
}
