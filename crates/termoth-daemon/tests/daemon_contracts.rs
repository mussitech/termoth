#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
#[cfg(unix)]
use std::io::{BufRead, BufReader};
#[cfg(unix)]
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

#[cfg(unix)]
use interprocess::local_socket::GenericFilePath;
#[cfg(not(unix))]
use interprocess::local_socket::GenericNamespaced;
use interprocess::local_socket::tokio::prelude::*;
use termoth_daemon::{
    DaemonClient, DaemonConfig, DaemonError, DaemonEvent, DaemonIdentity, DaemonServer,
    IpcEndpoint, IpcListener, MAX_COLS, StoreConfig, read_framed, write_framed,
};
#[cfg(unix)]
use termoth_protocol::FindStep;
use termoth_protocol::{
    AppPresence, ClientMessage, DaemonMessage, Envelope, EnvelopeHeader, FrameHeader, Lane,
    MAX_FRAME_BYTES, PROTOCOL_MAJOR, PROTOCOL_MINOR, PaneId, SpawnPaneRequest, TerminalSize,
};
use termoth_store::{NOT_KEPT, Store};
use termoth_vt::{RenderDirtyKind, RenderFrameDelta};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(tag: &str) -> Result<Self, Box<dyn Error>> {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tmd-{}-{seq}-{tag}", std::process::id()));
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn apply_delta_to_screen(screen: &mut BTreeMap<i32, String>, delta: &RenderFrameDelta) {
    if delta.dirty == RenderDirtyKind::Full {
        screen.clear();
    }
    for row in &delta.dirty_rows {
        let text: String = row.runs.iter().map(|r| r.text.as_str()).collect();
        screen.insert(row.viewport_y, text);
    }
}

fn screen_contains(screen: &BTreeMap<i32, String>, needle: &str) -> bool {
    screen.values().any(|line| line.contains(needle))
}

fn frame_contains(delta: &RenderFrameDelta, needle: &str) -> bool {
    delta.dirty_rows.iter().any(|row| {
        let line: String = row.runs.iter().map(|r| r.text.as_str()).collect();
        line.contains(needle)
    })
}

async fn wait_for_screen_marker(
    client: &mut DaemonClient,
    pane_id: PaneId,
    screen: &mut BTreeMap<i32, String>,
    needle: &str,
    timeout: Duration,
) -> Result<(), Box<dyn Error>> {
    if screen_contains(screen, needle) {
        return Ok(());
    }

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "timed out waiting for marker `{needle}` in rendered deltas (rows: {screen:?})"
            )
            .into());
        }

        let maybe_event = tokio::time::timeout(remaining, client.recv_event())
            .await
            .map_err(|_| {
                format!(
                    "timed out waiting for marker `{needle}` in rendered deltas (rows: {screen:?})"
                )
            })?;

        let Some(event) = maybe_event else {
            return Err(format!(
                "daemon disconnected before marker `{needle}` appeared (rows: {screen:?})"
            )
            .into());
        };

        if let DaemonEvent::RenderDelta {
            pane_id: ev_pane,
            seq,
            delta,
        } = event
            && ev_pane == pane_id
        {
            // Release credit immediately so the daemon emits subsequent coalesced deltas.
            client.frame_ack(pane_id, seq).await?;
            apply_delta_to_screen(screen, &delta);
            if screen_contains(screen, needle) {
                return Ok(());
            }
        }
    }
}

fn interactive_shell_request(size: TerminalSize) -> SpawnPaneRequest {
    #[cfg(unix)]
    {
        SpawnPaneRequest {
            cwd: None,
            shell: Some("/bin/sh".to_owned()),
            args: Vec::new(),
            env: Vec::new(),
            size,
        }
    }

    #[cfg(not(unix))]
    {
        SpawnPaneRequest {
            cwd: None,
            shell: Some("cmd.exe".to_owned()),
            args: vec![
                "/Q".to_owned(),
                "/K".to_owned(),
                "chcp 65001 >nul".to_owned(),
            ],
            env: Vec::new(),
            size,
        }
    }
}

/// Takes the next frame and says whether it marks a selected match.
#[cfg(unix)]
async fn next_frame_marked(client: &mut DaemonClient) -> Result<bool, Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let event = tokio::time::timeout_at(deadline, client.recv_event())
            .await
            .map_err(|_| "timed out waiting for a frame")?
            .ok_or("daemon disconnected")?;
        if let DaemonEvent::RenderDelta {
            pane_id,
            seq,
            delta,
        } = event
        {
            client.frame_ack(pane_id, seq).await?;
            return Ok(delta.find.is_some());
        }
    }
}

/// Takes frames until one marks a selected match, or with `marked` false until one marks none.
#[cfg(unix)]
async fn wait_for_mark(client: &mut DaemonClient, marked: bool) -> Result<(), Box<dyn Error>> {
    while next_frame_marked(client).await? != marked {}
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_that_copies_and_exits_still_copies() -> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("clip")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let config = DaemonConfig::new(endpoint.clone(), StoreConfig::InMemory);
    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let _server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    let size = TerminalSize {
        cols: 80,
        rows: 24,
        pixel_width: 800,
        pixel_height: 480,
    };
    let mut client = DaemonClient::connect(&endpoint).await?;
    client.accept_clipboard_writes().await?;
    // Two writes in a row, so that the second waits for its turn when the program ends.
    let script = r"read go; printf '\033]52;c;Zmlyc3Q=\007'; printf '\033]52;c;c2Vjb25k\007'";
    let request = SpawnPaneRequest {
        cwd: None,
        shell: Some("/bin/sh".to_owned()),
        args: vec!["-c".to_owned(), script.to_owned()],
        env: Vec::new(),
        size,
    };
    let pane_id = client.spawn_pane(request, None).await?;
    client.attach_pane(pane_id, size).await?;
    client.send_input(pane_id, b"\n".to_vec()).await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut copied = None;
    loop {
        let event = tokio::time::timeout_at(deadline, client.recv_event())
            .await?
            .ok_or("the daemon left before the pane closed")?;
        match event {
            DaemonEvent::ClipboardWrite { text, .. } => copied = Some(text),
            DaemonEvent::PaneClosed { .. } => break,
            _ => {}
        }
    }
    assert_eq!(copied.as_deref(), Some("second"));
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_selected_match_is_marked_only_in_the_window_that_searches()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("f")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let config = DaemonConfig::new(endpoint.clone(), StoreConfig::InMemory);
    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let _server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    let size = TerminalSize {
        cols: 80,
        rows: 24,
        pixel_width: 800,
        pixel_height: 480,
    };
    let mut first = DaemonClient::connect(&endpoint).await?;
    let mut second = DaemonClient::connect(&endpoint).await?;
    let request = SpawnPaneRequest {
        cwd: None,
        shell: Some("/bin/sh".to_owned()),
        args: vec!["-c".to_owned(), "echo needle; exec sleep 600".to_owned()],
        env: Vec::new(),
        size,
    };
    let pane_id = first.spawn_pane(request, None).await?;
    let mut screen = BTreeMap::new();
    let attached = first.attach_pane(pane_id, size).await?;
    apply_delta_to_screen(&mut screen, &attached.frame);
    let timeout = Duration::from_secs(10);
    wait_for_screen_marker(&mut first, pane_id, &mut screen, "needle", timeout).await?;
    second.attach_pane(pane_id, size).await?;

    let query = || "needle".to_owned();
    let step = FindStep::Nearest;
    // A search that was closed, or whose window left, leaves no mark for the next one.
    for leaves in [false, true] {
        first.find_in_pane(pane_id, query(), true, step).await?;
        wait_for_mark(&mut first, true).await?;
        if leaves {
            first.detach_pane(pane_id).await?;
        } else {
            let closed = String::new();
            first.find_in_pane(pane_id, closed, true, step).await?;
        }
        let absent = "absent".to_owned();
        second.find_in_pane(pane_id, absent, true, step).await?;
        assert!(!next_frame_marked(&mut second).await?);
    }
    first.attach_pane(pane_id, size).await?;
    first.find_in_pane(pane_id, query(), true, step).await?;
    wait_for_mark(&mut first, true).await?;
    // The same match as the other window had: the frame still has to come.
    second.find_in_pane(pane_id, query(), true, step).await?;
    wait_for_mark(&mut second, true).await?;
    wait_for_mark(&mut first, false).await?;
    // A window that attaches while another searches gets no mark.
    let third = DaemonClient::connect(&endpoint).await?;
    let snapshot = third.attach_pane(pane_id, size).await?;
    assert!(snapshot.frame.find.is_none());

    first.close_pane(pane_id, true).await?;
    Ok(())
}

async fn connect_raw_local_socket(
    endpoint: &IpcEndpoint,
) -> Result<LocalSocketStream, Box<dyn Error>> {
    #[cfg(unix)]
    {
        let path = endpoint
            .unix_path()
            .ok_or("expected Unix socket path on Unix target")?;
        let name = path.to_fs_name::<GenericFilePath>()?;
        Ok(LocalSocketStream::connect(name).await?)
    }

    #[cfg(not(unix))]
    {
        let name = endpoint.pipe_name().to_ns_name::<GenericNamespaced>()?;
        Ok(LocalSocketStream::connect(name).await?)
    }
}

/// A hook run in a pane reads which pane it is from its environment, so a value from elsewhere
/// (an outer pane's, sent along by a client) must never get through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pane_is_told_its_own_id_over_any_other_value() -> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("id")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let mut config = DaemonConfig::new(endpoint.clone(), StoreConfig::InMemory);
    config.pty_grace_period_ms = 500;
    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    let size = TerminalSize {
        cols: 80,
        rows: 24,
        pixel_width: 800,
        pixel_height: 480,
    };
    let mut request = interactive_shell_request(size);
    request.env.extend([
        ("TERMOTH_PANE_ID".to_owned(), "999".to_owned()),
        ("TERMOTH_PANE_INSTANCE".to_owned(), "999".to_owned()),
    ]);
    let mut client = DaemonClient::connect(&endpoint).await?;
    let instance = client.daemon_info().await?.instance_id.ok_or("instance")?;
    let pane_id = client.spawn_pane(request, None).await?;
    let attached = client.attach_pane(pane_id, size).await?;
    let mut screen = BTreeMap::new();
    apply_delta_to_screen(&mut screen, &attached.frame);

    // The echo of the command never holds the marker.
    #[cfg(unix)]
    let command =
        b"printf '%s%s=%s:%s;\\n' PANE_ ID \"$TERMOTH_PANE_ID\" \"$TERMOTH_PANE_INSTANCE\"\n"
            .to_vec();
    #[cfg(not(unix))]
    let command = b"echo PANE^_ID=%TERMOTH_PANE_ID%:%TERMOTH_PANE_INSTANCE%;\r".to_vec();
    client.send_input(pane_id, command).await?;
    wait_for_screen_marker(
        &mut client,
        pane_id,
        &mut screen,
        &format!("PANE_ID={}:{instance};", pane_id.0),
        Duration::from_secs(10),
    )
    .await?;

    client.shutdown().await?;
    drop(client);
    tokio::time::timeout(Duration::from_secs(10), server_task).await???;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_client_detach_reattach_survival_and_vt_pty_contract() -> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("s")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");

    let mut config = DaemonConfig::new(endpoint.clone(), StoreConfig::Path(db_path));
    config.pty_grace_period_ms = 500;

    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    let size = TerminalSize {
        cols: 80,
        rows: 24,
        pixel_width: 800,
        pixel_height: 480,
    };

    // Client 1: connect, verify protocol version, spawn real interactive PTY/VT pane, attach.
    let mut client1 = DaemonClient::connect(&endpoint).await?;
    assert_eq!(client1.ping().await?, (PROTOCOL_MAJOR, PROTOCOL_MINOR));
    let identity = client1.daemon_info().await?;
    assert_eq!(identity.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    assert!(identity.instance_id.is_some());

    let pane_id = client1
        .spawn_pane(
            interactive_shell_request(size),
            Some("session-1".to_owned()),
        )
        .await?;

    let (daemon_pid, pane_pids) = client1.list_pane_pids().await?;
    assert_eq!(daemon_pid, std::process::id());
    assert!(
        pane_pids
            .iter()
            .any(|info| info.pane_id == pane_id && info.shell_pid.is_some())
    );

    let attached1 = client1.attach_pane(pane_id, size).await?;
    assert_eq!(attached1.pane_id, pane_id);
    assert_eq!(attached1.frame.dirty, RenderDirtyKind::Full);
    // On Windows cmd.exe titles its own console, possibly before this attach.
    #[cfg(unix)]
    assert_eq!(attached1.summary.title.as_deref(), Some("session-1"));

    let mut screen1 = BTreeMap::new();
    apply_delta_to_screen(&mut screen1, &attached1.frame);

    // Emit a split UTF-8 marker so command echo cannot falsely satisfy the printed output check.
    let marker1 = "TERMOTH_M1_SURVIVE_\u{00e9}\u{2713}";
    #[cfg(unix)]
    let cmd1 = b"printf '%s%s\\n' 'TERMOTH_M1_' 'SURVIVE_\xc3\xa9\xe2\x9c\x93'\n".to_vec();
    #[cfg(not(unix))]
    let cmd1 = b"echo TERMOTH_M1_^SURVIVE_\xc3\xa9\xe2\x9c\x93\r".to_vec();

    client1.send_input(pane_id, cmd1).await?;
    wait_for_screen_marker(
        &mut client1,
        pane_id,
        &mut screen1,
        marker1,
        Duration::from_secs(10),
    )
    .await?;

    // Drop client 1 completely: pane MUST survive in termothd with its authoritative VT state.
    drop(client1);

    // The next client tells a tagged pane from the others, until it is closed.
    let client = DaemonClient::connect(&endpoint).await?;
    let shell = interactive_shell_request(size);
    let other = DaemonClient::connect(&endpoint).await?;
    // Asked twice at once, a tag still has one pane.
    let (tagged, again) = tokio::join!(
        client.spawn_pane_tagged(shell.clone(), u64::MAX),
        other.spawn_pane_tagged(shell, u64::MAX),
    );
    let tagged = tagged?;
    assert_eq!(again?, tagged);
    drop(other);
    drop(client);
    let client = DaemonClient::connect(&endpoint).await?;
    assert_eq!(client.list_pane_tags().await?, [(tagged, u64::MAX)]);
    client.close_pane(tagged, true).await?;
    assert_eq!(client.list_pane_tags().await?, []);
    drop(client);

    // Client 2: reconnect, verify pane is still live, reattach, verify snapshot retained marker 1.
    let mut client2 = DaemonClient::connect(&endpoint).await?;
    let live_panes = client2.list_panes().await?;
    assert!(
        live_panes.iter().any(|p| p.pane_id == pane_id),
        "expected pane {pane_id} to survive client 1 disconnect (list: {live_panes:?})"
    );

    let attached2 = client2.attach_pane(pane_id, size).await?;
    assert_eq!(attached2.pane_id, pane_id);
    assert_eq!(attached2.frame.dirty, RenderDirtyKind::Full);
    assert!(
        frame_contains(&attached2.frame, marker1),
        "reattach full snapshot lost prior rendered marker `{marker1}`"
    );

    let mut screen2 = BTreeMap::new();
    apply_delta_to_screen(&mut screen2, &attached2.frame);

    // Send a second live command through client 2 and verify live rendered delta delivery.
    let marker2 = "TERMOTH_M1_REATTACH_OK";
    #[cfg(unix)]
    let cmd2 = b"printf '%s%s\\n' 'TERMOTH_M1_' 'REATTACH_OK'\n".to_vec();
    #[cfg(not(unix))]
    let cmd2 = b"echo TERMOTH_M1_^REATTACH_OK\r".to_vec();

    client2.send_input(pane_id, cmd2).await?;
    wait_for_screen_marker(
        &mut client2,
        pane_id,
        &mut screen2,
        marker2,
        Duration::from_secs(10),
    )
    .await?;

    // Verify no-op resize succeeds cleanly, grid resize delivers a Full delta at the new
    // dimensions, and pixel-only resize updates VT pixel geometry cleanly.
    client2.resize_pane(pane_id, size).await?;
    let resized = TerminalSize {
        cols: 100,
        rows: 30,
        pixel_width: 1000,
        pixel_height: 600,
    };
    client2.resize_pane(pane_id, resized).await?;
    let resize_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = resize_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("timed out waiting for Full RenderDelta after resize".into());
        }
        let maybe_event = tokio::time::timeout(remaining, client2.recv_event())
            .await
            .map_err(|_| "timed out waiting for Full RenderDelta after resize")?;
        let Some(event) = maybe_event else {
            return Err("daemon disconnected before Full RenderDelta after resize".into());
        };
        if let DaemonEvent::RenderDelta {
            pane_id: ev_pane,
            seq,
            delta,
        } = event
            && ev_pane == pane_id
        {
            client2.frame_ack(pane_id, seq).await?;
            if delta.cols == resized.cols && delta.rows == resized.rows {
                assert_eq!(
                    delta.dirty,
                    RenderDirtyKind::Full,
                    "first delta after grid resize must be a clean Full frame"
                );
                break;
            }
        }
    }
    let pixel_only = TerminalSize {
        pixel_width: 2000,
        pixel_height: 1200,
        ..resized
    };
    client2.resize_pane(pane_id, pixel_only).await?;

    // Attaching with `0x0` preserves the live pane dimensions without forcing a stale resize
    // while still returning an authoritative Full snapshot.
    let no_resize_attach = client2
        .attach_pane(
            pane_id,
            TerminalSize {
                cols: 0,
                rows: 0,
                pixel_width: 0,
                pixel_height: 0,
            },
        )
        .await?;
    assert_eq!(no_resize_attach.frame.dirty, RenderDirtyKind::Full);
    assert_eq!(no_resize_attach.frame.cols, pixel_only.cols);
    assert_eq!(no_resize_attach.frame.rows, pixel_only.rows);
    assert_eq!(no_resize_attach.summary.size, pixel_only);

    // Cleanly close pane and verify it disappears from live pane listings.
    let _exit_code = client2.close_pane(pane_id, false).await?;
    let after_close = client2.list_panes().await?;
    assert!(
        !after_close.iter().any(|p| p.pane_id == pane_id),
        "closed pane {pane_id} still listed: {after_close:?}"
    );

    // Graceful daemon shutdown + socket cleanup verification.
    client2.shutdown().await?;
    drop(client2);

    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .map_err(|_| "timed out waiting for DaemonServer shutdown")???;

    #[cfg(unix)]
    if let Some(sock_path) = endpoint.unix_path() {
        assert!(
            !sock_path.exists(),
            "expected Unix socket file `{}` to be removed on clean shutdown",
            sock_path.display()
        );
    }

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn security_boundary_ipc_permissions_hostile_frames_and_osc9_redaction()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("sec")?;
    let sock_dir = tmp.path().join("r");
    let sock_path = sock_dir.join("d.sock");
    let endpoint = IpcEndpoint::from_path(&sock_path);
    let db_path = tmp.path().join("db").join("state.db");

    let mut config = DaemonConfig::new(endpoint.clone(), StoreConfig::Path(db_path.clone()));
    config.pty_grace_period_ms = 500;

    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    // (a) Unix owner-only IPC permissions (`0o700` dir, `0o600` socket), live-socket hijack
    //     protection (`AlreadyRunning`), and symlink refusal.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};

        let dir_meta = fs::symlink_metadata(&sock_dir)?;
        assert!(!dir_meta.file_type().is_symlink());
        assert_eq!(
            dir_meta.permissions().mode() & 0o7777,
            0o700,
            "IPC socket directory must enforce exact 0o700 permissions"
        );

        let sock_meta = fs::symlink_metadata(&sock_path)?;
        assert!(!sock_meta.file_type().is_symlink());
        assert!(sock_meta.file_type().is_socket());
        assert_eq!(
            sock_meta.permissions().mode() & 0o7777,
            0o600,
            "IPC socket file must enforce exact 0o600 permissions"
        );

        // Attempting to bind a second daemon onto a live socket must fail with AlreadyRunning
        // without unlinking the live socket.
        let dup_res =
            DaemonServer::bind(DaemonConfig::new(endpoint.clone(), StoreConfig::InMemory)).await;
        assert!(
            matches!(dup_res, Err(DaemonError::AlreadyRunning(_))),
            "expected AlreadyRunning on live socket re-bind, got {dup_res:?}"
        );

        // Symlink on socket path must be refused fail-closed.
        let symlink_sock = sock_dir.join("sym.sock");
        std::os::unix::fs::symlink(&sock_path, &symlink_sock)?;
        let sym_res = DaemonServer::bind(DaemonConfig::new(
            IpcEndpoint::from_path(&symlink_sock),
            StoreConfig::InMemory,
        ))
        .await;
        assert!(
            matches!(sym_res, Err(DaemonError::UnsafeSocketPath { .. })),
            "expected UnsafeSocketPath for symlinked socket path, got {sym_res:?}"
        );

        // Overlong Unix socket path (> 100-byte sun_path safety limit) must be refused before bind.
        let long_sock = sock_dir.join(format!("{}.sock", "a".repeat(110)));
        let long_res = DaemonServer::bind(DaemonConfig::new(
            IpcEndpoint::from_path(&long_sock),
            StoreConfig::InMemory,
        ))
        .await;
        assert!(
            matches!(long_res, Err(DaemonError::UnsafeSocketPath { .. })),
            "expected UnsafeSocketPath for overlong Unix socket path, got {long_res:?}"
        );
    }

    // (a-win) Windows named pipe duplicate-bind rejection (`FILE_FLAG_FIRST_PIPE_INSTANCE`),
    //         owner/DACL client verification, and traversal/remote-UNC refusal.
    #[cfg(windows)]
    {
        let dup_res =
            DaemonServer::bind(DaemonConfig::new(endpoint.clone(), StoreConfig::InMemory)).await;
        assert!(
            matches!(dup_res, Err(DaemonError::AlreadyRunning(_))),
            "expected AlreadyRunning on live Windows named pipe re-bind, got {dup_res:?}"
        );
        for bad_arg in ["..", ".", r"\\.\pipe\..", r"\\remote-host\pipe\termoth"] {
            assert!(
                matches!(
                    IpcEndpoint::from_arg(bad_arg),
                    Err(DaemonError::InvalidEndpoint { .. })
                ),
                "expected InvalidEndpoint for `{bad_arg}`"
            );
        }
    }

    // Connect a healthy client BEFORE launching rogue frame attacks, detaching its event stream
    // so RPC calls and event draining run without borrow conflicts.
    let mut healthy = DaemonClient::connect(&endpoint).await?;
    let healthy_events = healthy
        .take_events()
        .ok_or("expected initial DaemonEventStream from take_events")?;
    #[cfg(unix)]
    let mut healthy_events = healthy_events;
    #[cfg(not(unix))]
    drop(healthy_events);
    assert_eq!(healthy.ping().await?, (PROTOCOL_MAJOR, PROTOCOL_MINOR));

    // Reject invalid terminal dimensions consistently (`0` and `> MAX_COLS`).
    let bad_zero_spawn = healthy
        .spawn_pane(
            interactive_shell_request(TerminalSize {
                cols: 0,
                rows: 24,
                pixel_width: 0,
                pixel_height: 0,
            }),
            None,
        )
        .await;
    assert!(
        matches!(bad_zero_spawn, Err(DaemonError::Remote { .. })),
        "expected remote rejection for cols=0 spawn, got {bad_zero_spawn:?}"
    );
    let bad_huge_spawn = healthy
        .spawn_pane(
            interactive_shell_request(TerminalSize {
                cols: MAX_COLS + 1,
                rows: 24,
                pixel_width: 0,
                pixel_height: 0,
            }),
            None,
        )
        .await;
    assert!(
        matches!(bad_huge_spawn, Err(DaemonError::Remote { .. })),
        "expected remote rejection for oversized cols spawn, got {bad_huge_spawn:?}"
    );

    // A pane that cannot have the directory it asked for reports the one it started in.
    let home = tmp.path().join("pane-home");
    fs::create_dir_all(&home)?;
    let mut request = interactive_shell_request(TerminalSize {
        cols: 80,
        rows: 24,
        pixel_width: 0,
        pixel_height: 0,
    });
    request.cwd = Some(tmp.path().join("gone").to_string_lossy().into_owned());
    let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    request.env = vec![(home_var.to_owned(), home.to_string_lossy().into_owned())];
    let fallback_pane = healthy.spawn_pane(request, None).await?;
    let summaries = healthy.list_panes().await?;
    let reported = summaries
        .iter()
        .find(|pane| pane.pane_id == fallback_pane)
        .and_then(|pane| pane.cwd.as_deref());
    assert!(
        reported.is_some_and(|cwd| cwd.ends_with("pane-home")),
        "expected the default directory, got {reported:?}"
    );
    healthy.close_pane(fallback_pane, true).await?;

    // (b1) Rogue client 1: sends oversized frame header (> MAX_FRAME_BYTES) — must be rejected
    //      and disconnected without allocating or crashing termothd.
    {
        let mut rogue_oversized = connect_raw_local_socket(&endpoint).await?;
        let oversized_len = u32::try_from(MAX_FRAME_BYTES + 1)?;
        let mut hostile_bytes = [0u8; 21];
        hostile_bytes[..4].copy_from_slice(&oversized_len.to_le_bytes());
        hostile_bytes[4] = Lane::ControlInput.as_u8();
        rogue_oversized.write_all(&hostile_bytes).await?;
        rogue_oversized.flush().await?;

        let mut sink = [0u8; 16];
        let read_res =
            tokio::time::timeout(Duration::from_secs(5), rogue_oversized.read(&mut sink))
                .await
                .map_err(|_| "rogue oversized client was not disconnected promptly")?;
        assert!(
            matches!(read_res, Ok(0) | Err(_)),
            "expected disconnect for oversized frame header, got {read_res:?}"
        );
    }

    // (b2) Rogue client 2: sends valid frame length with invalid MAGIC bytes — must be rejected
    //      before payload allocation/decoding without disrupting termothd.
    {
        let mut rogue_magic = connect_raw_local_socket(&endpoint).await?;
        let hdr = FrameHeader::new(32, Lane::ControlInput)?;
        let mut bad_env = EnvelopeHeader::new(1);
        bad_env.magic = *b"NOPE";
        let mut buf = Vec::with_capacity(5 + 32);
        buf.extend_from_slice(&hdr.encode());
        buf.extend_from_slice(&bad_env.encode());
        buf.extend_from_slice(&[0u8; 16]);
        rogue_magic.write_all(&buf).await?;
        rogue_magic.flush().await?;

        let mut sink = [0u8; 16];
        let read_res = tokio::time::timeout(Duration::from_secs(5), rogue_magic.read(&mut sink))
            .await
            .map_err(|_| "rogue bad-magic client was not disconnected promptly")?;
        assert!(
            matches!(read_res, Ok(0) | Err(_)),
            "expected disconnect for bad magic header, got {read_res:?}"
        );
    }

    // Healthy client must remain completely unaffected after hostile frames.
    assert_eq!(healthy.ping().await?, (PROTOCOL_MAJOR, PROTOCOL_MINOR));

    // (c) Synthetic secrets emitted via OSC 9 notification must be redacted live, and the
    //     notification text must not be stored.
    // Assemble synthetic fixtures dynamically so hygiene scanners never mistake them for live keys.
    let fake_aws = ["AKIA", "0123456789ABCDEF"].concat();
    let fake_gh = ["ghp", "_", "0123456789abcdefghij0123456789abcdef"].concat();

    #[cfg(unix)]
    {
        use termoth_redact::sha256_prefix4;

        let expected_aws_tag =
            format!("[REDACTED:aws_key:{}]", sha256_prefix4(fake_aws.as_bytes()));
        let expected_gh_tag = format!(
            "[REDACTED:github_token:{}]",
            sha256_prefix4(fake_gh.as_bytes())
        );
        let size = TerminalSize {
            cols: 80,
            rows: 24,
            pixel_width: 800,
            pixel_height: 480,
        };
        let osc9_pane = healthy
            .spawn_pane(interactive_shell_request(size), None)
            .await?;
        let _attached = healthy.attach_pane(osc9_pane, size).await?;

        let cmd = format!(
            "printf '\\033]9;Alert %s %s\\007OSC9_DONE_SENTINEL\\n' '{fake_aws}' '{fake_gh}'\n"
        );
        healthy.send_input(osc9_pane, cmd.into_bytes()).await?;

        // Wait deterministically for the redacted OSC 9 hook event from the pane actor.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut saw_redacted_hook = false;
        while !saw_redacted_hook {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err("timed out waiting for OSC 9 HookEventNotice".into());
            }
            let maybe_ev = tokio::time::timeout(remaining, healthy_events.recv())
                .await
                .map_err(|_| "timed out waiting for OSC 9 HookEventNotice")?;
            let Some(ev) = maybe_ev else {
                return Err("daemon disconnected before OSC 9 HookEventNotice arrived".into());
            };
            match ev {
                DaemonEvent::RenderDelta { pane_id, seq, .. } if pane_id == osc9_pane => {
                    healthy.frame_ack(pane_id, seq).await?;
                }
                DaemonEvent::HookEventNotice(notice)
                    if notice.pane_id == osc9_pane && notice.hook_name == "osc9" =>
                {
                    assert!(!notice.detail.contains(&fake_aws));
                    assert!(!notice.detail.contains(&fake_gh));
                    assert!(notice.detail.contains(&expected_aws_tag));
                    assert!(notice.detail.contains(&expected_gh_tag));
                    saw_redacted_hook = true;
                }
                _ => {}
            }
        }
    }

    // Shutdown flushes all queued SQLite writes deterministically before `serve_until` returns.
    healthy.shutdown().await?;
    drop(healthy);

    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .map_err(|_| "timed out waiting for DaemonServer shutdown")???;

    // On Windows, inbox ConPTY strips iTerm2 OSC 9 text notifications on the PTY wire; verify the
    // exact GhosttyPane -> daemon effect processor -> SQLite store boundary directly.
    #[cfg(not(unix))]
    {
        use termoth_daemon::{PaneEffectState, StoreHandle, process_vt_effects_to_store};
        use termoth_protocol::PaneStatus;
        use termoth_redact::Redactor;
        use termoth_vt::{GhosttyPane, GridSizePx, VtEngine};

        let store_handle = StoreHandle::open(&StoreConfig::Path(db_path.clone()))?;
        let redactor = Redactor::new()?;
        let mut vt = GhosttyPane::new(GridSizePx::new(80, 24, 10, 20))?;
        let seq = format!("\x1b]9;Alert {fake_aws} {fake_gh}\x07");
        let report = vt.feed(seq.as_bytes())?;

        let mut title = None;
        let mut cwd = None;
        let mut status = PaneStatus::Working;
        let mut last_exit = None;
        let mut effect_state = PaneEffectState {
            title: &mut title,
            cwd: &mut cwd,
            status: &mut status,
            last_exit_code: &mut last_exit,
        };
        let outcome = process_vt_effects_to_store(
            PaneId(1),
            &report.effects,
            &redactor,
            &store_handle,
            &mut effect_state,
        );
        assert!(
            outcome
                .hook_notices
                .iter()
                .any(|n| n.hook_name == "osc9" && !n.detail.contains(&fake_aws)),
            "expected redacted osc9 hook notice"
        );
        store_handle.flush().await?;
    }

    // Reopen SQLite directly: the OSC 9 notification is recorded without its text.
    let store = Store::open(&db_path)?;
    let notifications = store.list_notifications(20)?;
    let osc9_row = notifications
        .iter()
        .find(|n| n.source == "osc9")
        .ok_or_else(|| {
            format!("expected persisted osc9 notification in store, got {notifications:?}")
        })?;
    assert_eq!(osc9_row.body_redacted, NOT_KEPT);
    assert_eq!(osc9_row.title_redacted, NOT_KEPT);

    Ok(())
}

/// A daemon built before `DaemonInfo` drops the connection when it receives it, so the client must
/// stop at the `Pong` minor version and stay connected.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn older_daemon_reports_no_version_and_keeps_the_connection() -> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("old")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let listener = IpcListener::bind(endpoint.clone()).await?;
    let old_daemon = tokio::spawn(async move {
        let mut stream = listener.accept().await?;
        // Answers four pings and fails on anything else.
        for _ in 0..4 {
            let Some((lane, env)) = read_framed::<_, ClientMessage>(&mut stream).await? else {
                break;
            };
            if env.payload != ClientMessage::Ping {
                return Err(DaemonError::InvalidRequest("expected ping"));
            }
            let pong = DaemonMessage::Pong {
                proto_major: PROTOCOL_MAJOR,
                proto_minor: 3,
            };
            write_framed(&mut stream, lane, &Envelope::new(env.req_id, pong)).await?;
        }
        Ok(())
    });

    let client = DaemonClient::connect(&endpoint).await?;
    assert_eq!(client.daemon_info().await?, DaemonIdentity::default());
    assert_eq!(client.ping().await?, (PROTOCOL_MAJOR, 3));
    assert_eq!(client.list_mthop_resumable().await?, None);
    let session = termoth_protocol::MthopResumeRequest {
        key: 1,
        last_used_at_ms: 1,
    };
    let size = termoth_protocol::TerminalSize {
        cols: 80,
        rows: 24,
        pixel_width: 0,
        pixel_height: 0,
    };
    assert_eq!(client.resume_mthop_session(session, size).await?, None);
    old_daemon.await??;
    Ok(())
}

/// An app that quits must never take the terminals from another one; a command line client is
/// not an app.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_last_app_can_shut_the_daemon_down() -> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("apps")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");
    let server = DaemonServer::bind(DaemonConfig::new(
        endpoint.clone(),
        StoreConfig::Path(db_path),
    ))
    .await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    let command_line = DaemonClient::connect(&endpoint).await?;
    command_line.ping().await?;
    let first = DaemonClient::connect(&endpoint).await?;
    let second = DaemonClient::connect(&endpoint).await?;
    assert_eq!(
        first.app_presence(AppPresence::Join).await?,
        Some((0, false))
    );
    assert_eq!(
        second.app_presence(AppPresence::Join).await?,
        Some((1, false))
    );

    assert_eq!(
        first.app_presence(AppPresence::ShutdownIfLast).await?,
        Some((1, false))
    );
    command_line.ping().await?;

    assert_eq!(
        second.app_presence(AppPresence::ShutdownIfLast).await?,
        Some((0, true))
    );
    server_task.await??;
    Ok(())
}

/// Set only in the re-executed test process that plays the application.
#[cfg(unix)]
const LAUNCHER_DIR_ENV: &str = "TERMOTH_TEST_LAUNCHER_DIR";

/// Starts `termothd` the way the app does, then waits to be signalled. A no-op in a normal run.
#[cfg(unix)]
#[test]
fn detached_daemon_launcher() -> Result<(), Box<dyn Error>> {
    let Some(dir) = std::env::var_os(LAUNCHER_DIR_ENV).map(PathBuf::from) else {
        return Ok(());
    };
    let binary = Path::new(env!("CARGO_BIN_EXE_termothd"));
    let mut command = termoth_daemon::detached_daemon_command(binary, &dir);
    // Only stdout differs from the app: its log tells the test that the daemon is listening.
    let daemon = command
        .arg("--socket")
        .arg(dir.join("r").join("d.sock"))
        .arg("--db")
        .arg(dir.join("db").join("state.db"))
        .stdout(Stdio::inherit())
        .spawn()?;
    println!("\nlaunched-daemon={}", daemon.id());
    std::io::stdin().read_line(&mut String::new())?;
    Ok(())
}

/// Runs `script` in `/bin/sh` with `pid` as `$1`, returning what it printed.
#[cfg(unix)]
fn sh_with_pid(script: &str, pid: u32) -> Result<String, Box<dyn Error>> {
    // `kill` reads 0 and 1 as "my group" and "every process".
    if pid <= 1 {
        return Err(format!("refusing to act on pid {pid}").into());
    }
    let out = Command::new("/bin/sh")
        .args(["-c", script, "sh", &pid.to_string()])
        .output()?;
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

/// Kills the daemon this test started if the test ends before shutting it down.
#[cfg(unix)]
struct DaemonKillGuard(Option<u32>);

#[cfg(unix)]
impl Drop for DaemonKillGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = sh_with_pid("kill -s KILL \"$1\"", pid);
        }
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn detached_daemon_outlives_launcher_signals_and_panes_keep_defaults()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("d")?;
    let mut launcher = Command::new(std::env::current_exe()?)
        .args(["detached_daemon_launcher", "--exact", "--nocapture"])
        .env(LAUNCHER_DIR_ENV, tmp.path())
        .env("HOME", tmp.path())
        .env("XDG_RUNTIME_DIR", tmp.path())
        .env("XDG_CONFIG_HOME", tmp.path())
        .env("XDG_DATA_HOME", tmp.path())
        .env("XDG_STATE_HOME", tmp.path())
        .env("RUST_LOG", "info")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let launcher_pid = launcher.id();
    let stdout = launcher.stdout.take().ok_or("launcher stdout not piped")?;

    // Keeps draining after the test stops listening, so the daemon's log never hits a closed pipe.
    let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = line_tx.send(line);
        }
    });
    let mut daemon = DaemonKillGuard(None);
    let mut listening = false;
    while daemon.0.is_none() || !listening {
        let line = line_rx.recv_timeout(Duration::from_secs(30))?;
        if let Some((_, pid)) = line.split_once("launched-daemon=") {
            daemon.0 = Some(pid.trim().parse()?);
        }
        listening |= line.contains("termothd listening");
    }
    let daemon_pid = daemon.0.ok_or("daemon pid missing")?;

    let group = sh_with_pid("ps -o pgid= -p \"$1\"", daemon_pid)?;
    assert_eq!(
        group,
        daemon_pid.to_string(),
        "daemon must lead its own group"
    );

    // Interrupt and hang up the launcher's whole group, as its terminal would.
    sh_with_pid(
        "kill -s INT -- \"-$1\"; kill -s HUP -- \"-$1\"",
        launcher_pid,
    )?;
    drop(launcher.stdin.take());
    let status = launcher.wait()?;
    assert!(
        status.signal().is_some(),
        "launcher not signalled: {status}"
    );
    // A terminal may also hang up each process still attached to it.
    sh_with_pid("kill -s HUP \"$1\"", daemon_pid)?;

    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let mut client = DaemonClient::connect(&endpoint).await?;
    assert_eq!(client.ping().await?, (PROTOCOL_MAJOR, PROTOCOL_MINOR));

    let size = TerminalSize {
        cols: 80,
        rows: 24,
        pixel_width: 800,
        pixel_height: 480,
    };
    let pane_id = client
        .spawn_pane(interactive_shell_request(size), None)
        .await?;
    let attached = client.attach_pane(pane_id, size).await?;
    let mut screen = BTreeMap::new();
    apply_delta_to_screen(&mut screen, &attached.frame);
    // A child that inherited an ignored signal would survive and report 0.
    for (signal, marker) in [("INT", "status=130"), ("HUP", "status=129")] {
        let input = format!("sh -c 'kill -s {signal} $$'\necho status=$?\n");
        client.send_input(pane_id, input.into_bytes()).await?;
        wait_for_screen_marker(
            &mut client,
            pane_id,
            &mut screen,
            marker,
            Duration::from_secs(10),
        )
        .await?;
    }

    client.shutdown().await?;
    // The log closes only when the daemon has exited.
    loop {
        match line_rx.recv_timeout(Duration::from_secs(30)) {
            Ok(_) => {}
            Err(RecvTimeoutError::Disconnected) => break,
            Err(err @ RecvTimeoutError::Timeout) => return Err(err.into()),
        }
    }
    daemon.0 = None;
    Ok(())
}

/// A test that fails, or a daemon that panics, drops its runtime with panes still open. The drop
/// waits for the blocking threads, so a pane left running would hold it forever.
#[test]
fn a_runtime_dropped_with_an_open_pane_ends() -> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("drop")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    // The sender is kept: dropping it would shut the server down and close the pane properly.
    let _shutdown_tx = runtime.block_on(async {
        let config = DaemonConfig::new(endpoint.clone(), StoreConfig::InMemory);
        let server = DaemonServer::bind(config).await?;
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        tokio::spawn(server.serve_until(shutdown_rx));
        let mut client = DaemonClient::connect(&endpoint).await?;
        let size = TerminalSize {
            cols: 80,
            rows: 24,
            pixel_width: 800,
            pixel_height: 480,
        };
        // A pane that has gone quiet: later output would end its reader and hide the defect.
        let mut request = interactive_shell_request(size);
        #[cfg(unix)]
        let args = ["-c", "printf QUIET; exec cat"];
        #[cfg(not(unix))]
        let args = ["/Q", "/C", "echo QUIET& pause >nul"];
        request.args = args.map(str::to_owned).to_vec();
        let pane_id = client.spawn_pane(request, None).await?;
        let mut screen = BTreeMap::new();
        apply_delta_to_screen(&mut screen, &client.attach_pane(pane_id, size).await?.frame);
        wait_for_screen_marker(
            &mut client,
            pane_id,
            &mut screen,
            "QUIET",
            Duration::from_secs(10),
        )
        .await?;
        Ok::<_, Box<dyn Error>>(shutdown_tx)
    })?;

    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(runtime);
        let _ = dropped_tx.send(());
    });
    dropped_rx
        .recv_timeout(Duration::from_secs(30))
        .map_err(|_| "dropping the runtime did not end with a pane open")?;
    Ok(())
}
