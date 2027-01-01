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

/// Images past the frame limit, printed by a program in a real pane. Unix only: ConPTY does not
/// pass the image sequences through.
#[cfg(unix)]
mod images {
    use std::collections::BTreeMap;
    use std::error::Error;
    use std::fs;
    use std::path::PathBuf;
    use std::time::Duration;

    use termoth_daemon::{
        DaemonClient, DaemonConfig, DaemonError, DaemonEvent, DaemonServer, IpcEndpoint,
        StoreConfig,
    };
    use termoth_protocol::{PaneId, SpawnPaneRequest, TerminalSize};
    use termoth_vt::RenderFrameDelta;
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;

    /// Only ends a run that would never pass.
    const PATIENCE: Duration = Duration::from_secs(120);

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct Seen {
        rows: BTreeMap<i32, String>,
        image: bool,
        placed: bool,
    }

    impl Seen {
        fn apply(&mut self, frame: &RenderFrameDelta) {
            for row in &frame.dirty_rows {
                let text = row.runs.iter().map(|run| run.text.as_str()).collect();
                self.rows.insert(row.viewport_y, text);
            }
            if frame.kitty.changed {
                self.placed = !frame.kitty.placements.is_empty();
                self.image |= frame.kitty.images.iter().any(|img| img.image_id == 7);
            }
        }
    }

    /// A square RGB image of zeros, as a program sends it.
    fn image(side: usize) -> String {
        let mut left = side * side * 4;
        let mut out = String::new();
        let mut keys = format!("a=T,f=24,s={side},v={side},i=7,c=4,r=2,C=1,q=2,");
        while left > 0 {
            let chunk = left.min(4096);
            left -= chunk;
            let more = u8::from(left > 0);
            out.push_str(&format!("\x1b_G{keys}m={more};{}\x1b\\", "A".repeat(chunk)));
            keys.clear();
        }
        out
    }

    async fn watch(
        client: &mut DaemonClient,
        pane: PaneId,
        seen: &mut Seen,
        done: impl Fn(&Seen) -> bool,
    ) -> Result<(), Box<dyn Error>> {
        tokio::time::timeout(PATIENCE, async {
            while !done(seen) {
                match client.recv_event().await.ok_or("daemon disconnected")? {
                    DaemonEvent::RenderDelta { seq, delta, .. } => {
                        client.frame_ack(pane, seq).await?;
                        seen.apply(&delta);
                    }
                    DaemonEvent::Error { code, .. } => return Err(code.into()),
                    _ => {}
                }
            }
            Ok::<(), Box<dyn Error>>(())
        })
        .await?
    }

    struct Run {
        _dir: TempDir,
        endpoint: IpcEndpoint,
        shutdown: oneshot::Sender<()>,
        served: JoinHandle<Result<(), DaemonError>>,
        first: DaemonClient,
        pane: PaneId,
    }

    impl Run {
        async fn end(self) -> Result<(), Box<dyn Error>> {
            self.first.close_pane(self.pane, true).await?;
            let _ = self.shutdown.send(());
            self.served.await??;
            Ok(())
        }
    }

    /// Runs a daemon with one pane and a first client attached. The pane prints `output` once it
    /// reads a line, and then what it is sent.
    async fn start(tag: &str, size: TerminalSize, output: String) -> Result<Run, Box<dyn Error>> {
        let dir = TempDir(std::env::temp_dir().join(format!("tmf-{}-{tag}", std::process::id())));
        fs::create_dir_all(&dir.0)?;
        let file = dir.0.join("output");
        fs::write(&file, output)?;
        let endpoint = IpcEndpoint::from_path(dir.0.join("r").join("d.sock"));
        let server =
            DaemonServer::bind(DaemonConfig::new(endpoint.clone(), StoreConfig::InMemory)).await?;
        let (shutdown, shutdown_rx) = oneshot::channel::<()>();
        let served = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

        let first = DaemonClient::connect(&endpoint).await?;
        let pane = first
            .spawn_pane(
                SpawnPaneRequest {
                    cwd: None,
                    shell: Some("/bin/sh".to_owned()),
                    args: vec![
                        "-c".to_owned(),
                        "read go; cat \"$0\"; exec cat".to_owned(),
                        file.to_string_lossy().into_owned(),
                    ],
                    env: Vec::new(),
                    size,
                },
                None,
            )
            .await?;
        first.attach_pane(pane, size).await?;
        Ok(Run {
            _dir: dir,
            endpoint,
            shutdown,
            served,
            first,
            pane,
        })
    }

    /// What a client attached from the start sees of `output`, and one attached after it.
    async fn printed(
        tag: &str,
        size: TerminalSize,
        output: String,
        done: impl Fn(&Seen) -> bool,
    ) -> Result<(Seen, Seen, RenderFrameDelta), Box<dyn Error>> {
        let mut run = start(tag, size, output).await?;
        let pane = run.pane;
        run.first.send_input(pane, b"\n".to_vec()).await?;
        let mut live = Seen::default();
        watch(&mut run.first, pane, &mut live, &done).await?;

        let mut second = DaemonClient::connect(&run.endpoint).await?;
        let snapshot = second.attach_pane(pane, size).await?.frame;
        let mut attached = Seen::default();
        attached.apply(&snapshot);
        watch(&mut second, pane, &mut attached, &done).await?;

        run.end().await?;
        Ok((live, attached, snapshot))
    }

    /// Reverse video redraws every row and leaves the images as they are. It reaches a client
    /// that has not taken the image yet.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_redraw_of_everything_keeps_an_image_still_owed() -> Result<(), Box<dyn Error>> {
        let size = size(80, 24);
        let mut run = start("redraw", size, image(64)).await?;
        let pane = run.pane;
        // The first client holds its frame back, so that what follows waits for it.
        run.first.send_input(pane, b"g".to_vec()).await?;
        let held = tokio::time::timeout(PATIENCE, async {
            loop {
                match run.first.recv_event().await {
                    Some(DaemonEvent::RenderDelta { seq, .. }) => return Ok(seq),
                    Some(_) => {}
                    None => return Err("daemon disconnected"),
                }
            }
        })
        .await??;
        run.first.send_input(pane, b"\n".to_vec()).await?;

        let mut second = DaemonClient::connect(&run.endpoint).await?;
        let mut other = Seen::default();
        other.apply(&second.attach_pane(pane, size).await?.frame);
        watch(&mut second, pane, &mut other, |seen| seen.placed).await?;
        // The echo of this line shows `RE^[[mDRAWN`, so only the redraw itself has the word.
        second
            .send_input(pane, b"\x1b[?5h\x1b[20;1HRE\x1b[mDRAWN\n".to_vec())
            .await?;
        let redrawn = |seen: &Seen| seen.rows.values().any(|row| row.contains("REDRAWN"));
        watch(&mut second, pane, &mut other, redrawn).await?;

        let mut live = Seen::default();
        run.first.frame_ack(pane, held).await?;
        watch(&mut run.first, pane, &mut live, redrawn).await?;
        assert!(live.image && live.placed);

        run.end().await
    }

    fn size(cols: u16, rows: u16) -> TerminalSize {
        TerminalSize {
            cols,
            rows,
            pixel_width: cols * 8,
            pixel_height: rows * 16,
        }
    }

    /// 2100x2100 is kept by the terminal as RGB and is past the frame limit as RGBA.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_image_over_the_limit_is_left_out_and_the_text_still_goes()
    -> Result<(), Box<dyn Error>> {
        let output = format!("\x1b[2J\x1b[H{}\x1b[5;1HAFTER-IMAGE", image(2100));
        let text = |seen: &Seen| seen.rows.values().any(|row| row.contains("AFTER-IMAGE"));
        let (live, attached, _) = printed("one", size(80, 24), output, text).await?;
        assert!(!live.image && !live.placed);
        assert!(!attached.image && !attached.placed);
        Ok(())
    }

    /// Rows of about 6 MiB and an image of 12 MiB: each fits in a frame, their sum does not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_image_with_no_room_beside_the_rows_follows_them() -> Result<(), Box<dyn Error>> {
        let (cols, rows) = (800, 250);
        let cell = |fg: u8| format!("\x1b[38;2;{fg};1;1;48;2;1;1;200;58;2;1;200;1;4m");
        let pair = format!("{}a{}b", cell(200), cell(100));
        let line = "ab".repeat(usize::from(cols) / 2);
        let output = format!(
            "\x1b[2J\x1b[H{}\x1b[0m\x1b[H{}",
            pair.repeat(usize::from(cols) * usize::from(rows) / 2),
            image(1773),
        );
        let all = |seen: &Seen| {
            seen.image
                && seen.rows.len() == usize::from(rows)
                && seen.rows.values().all(|row| *row == line)
        };
        let (live, attached, snapshot) = printed("sum", size(cols, rows), output, all).await?;
        assert!(live.placed && attached.placed);
        // The snapshot has every row and not the image, which came after it.
        assert_eq!(snapshot.dirty_rows.len(), usize::from(rows));
        assert!(snapshot.kitty.images.is_empty() && snapshot.kitty.placements.is_empty());
        Ok(())
    }
}
