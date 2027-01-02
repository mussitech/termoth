//! End to end: text sent by an agent or a shell reaches neither the database files nor the log.
//!
//! Its own test binary, because it installs the process-wide log subscriber.

#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rusqlite::Connection;
use serde_json::json;
use termoth_daemon::{
    DaemonClient, DaemonConfig, DaemonEvent, DaemonEventStream, DaemonServer, IpcEndpoint,
    StoreConfig,
};
use termoth_hook::{HookAgent, HookRunOptions, compute_payload_sha256, execute_hook_bytes};
use termoth_protocol::{
    ApprovalDecision, ApprovalId, ApprovalRequest, ApprovalRiskLevel, HookDetailKind,
    HookEventNotice, HookHistoryQuery, PaneId, SpawnPaneRequest, SubmitApprovalRequest,
    TerminalSize,
};
use termoth_store::{
    ApprovalOutcome, ApprovalRiskLevel as StoredRiskLevel, CURRENT_SCHEMA_VERSION, NOT_KEPT,
    NotificationSeverity, PaneStatus, Store,
};
use tokio::sync::oneshot;
use tracing_subscriber::EnvFilter;

/// Fake, and shaped so that no redaction pattern matches it.
const MARKER: &str = "zqleak7marker";

const WAIT: Duration = Duration::from_secs(10);

const SIZE: TerminalSize = TerminalSize {
    cols: 80,
    rows: 24,
    pixel_width: 800,
    pixel_height: 480,
};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    fn text(&self) -> String {
        let bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The first file under `dir` that holds the marker.
fn file_with_marker(dir: &Path) -> Result<Option<PathBuf>, Box<dyn Error>> {
    let mut checked = 0_usize;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let Ok(bytes) = fs::read(&path) else {
            // The lock file cannot be read while it is held on Windows.
            continue;
        };
        checked += 1;
        if bytes
            .windows(MARKER.len())
            .any(|window| window == MARKER.as_bytes())
        {
            return Ok(Some(path));
        }
    }
    assert!(checked > 0, "no database file was read");
    Ok(None)
}

fn assert_no_marker_on_disk(dir: &Path) -> Result<(), Box<dyn Error>> {
    if let Some(path) = file_with_marker(dir)? {
        panic!("marker found in {}", path.display());
    }
    Ok(())
}

async fn next_approval(events: &mut DaemonEventStream) -> Result<ApprovalRequest, Box<dyn Error>> {
    loop {
        let event = tokio::time::timeout(WAIT, events.recv())
            .await?
            .ok_or("daemon disconnected")?;
        if let DaemonEvent::ApprovalRequest(request) = event {
            return Ok(request);
        }
    }
}

/// Types a line that emits OSC 133 command marks carrying the marker, a title, a working
/// directory and a notification, then waits for the notification.
#[cfg(unix)]
async fn run_marked_command(
    client: &DaemonClient,
    events: &mut DaemonEventStream,
    pane_id: PaneId,
) -> Result<(), Box<dyn Error>> {
    let _attached = client.attach_pane(pane_id, SIZE).await?;
    let line = format!(
        "printf '\\033]133;C;cmdline=%s\\007\\033]133;D;0\\007\\033]0;%s\\007\
         \\033]7;file://localhost/%s\\007\\033]9;%s\\007' \
         {MARKER} {MARKER} {MARKER} {MARKER}\n"
    );
    client.send_input(pane_id, line.into_bytes()).await?;
    loop {
        let event = tokio::time::timeout(WAIT, events.recv())
            .await?
            .ok_or("daemon disconnected")?;
        match event {
            DaemonEvent::RenderDelta { pane_id, seq, .. } => {
                client.frame_ack(pane_id, seq).await?;
            }
            DaemonEvent::HookEventNotice(notice) if notice.hook_name == "osc9" => return Ok(()),
            _ => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_text_from_an_agent_or_a_shell_reaches_the_database_or_the_log()
-> Result<(), Box<dyn Error>> {
    let log = Log::default();
    let sink = log.clone();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new(
            "info,termoth_daemon=trace,termoth_store=trace,termoth_pty=trace,termoth_vt=trace,\
             termoth_hook=trace,termoth_timeline=trace",
        ))
        .with_writer(move || sink.clone())
        .try_init()
        .map_err(|err| err.to_string())?;
    tracing::info!("log capture started");

    let tmp = TempDir(std::env::temp_dir().join(format!("tmc-{}-disk", std::process::id())));
    let endpoint = IpcEndpoint::from_path(tmp.0.join("r").join("d.sock"));
    let db_dir = tmp.0.join("db");
    let db_path = db_dir.join("state.db");
    let pane_dir = tmp.0.join(MARKER);
    fs::create_dir_all(&pane_dir)?;

    let mut config = DaemonConfig::new(endpoint.clone(), StoreConfig::Path(db_path.clone()));
    config.pty_grace_period_ms = 500;
    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    let mut client = DaemonClient::connect(&endpoint).await?;
    let mut events = client.take_events().ok_or("expected events")?;

    let pane_id = client
        .spawn_pane(
            SpawnPaneRequest {
                cwd: Some(pane_dir.to_string_lossy().into_owned()),
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.to_owned()),
                args: Vec::new(),
                env: vec![("TERMOTH_TEST_VALUE".to_owned(), MARKER.to_owned())],
                size: SIZE,
            },
            Some(format!("title {MARKER}")),
        )
        .await?;
    #[cfg(unix)]
    run_marked_command(&client, &mut events, pane_id).await?;

    // Approvals through the real hook: a described command, a file path, an unknown tool whose
    // input is kept as JSON, and a bare command. The first is denied with a reason, the others
    // are approved.
    // Redacted everywhere else, and kept byte for byte for the open approval.
    let secret = format!("PASSWORD={MARKER}");
    let exact = format!("{secret} deploy --password {MARKER}\r\n\t\u{202e}\u{200b}");
    let payloads = [
        json!({
            "hook_event_name": "PermissionRequest",
            "cwd": format!("/tmp/{MARKER}"),
            "tool_name": "Bash",
            "tool_input": {
                "command": exact.clone(),
                "description": format!("use {MARKER}"),
            },
        }),
        json!({
            "hook_event_name": "PermissionRequest",
            "tool_name": "Write",
            "tool_input": { "file_path": format!("/tmp/{MARKER}"), "content": MARKER },
        }),
        json!({
            "hook_event_name": "PermissionRequest",
            "tool_name": MARKER,
            "tool_input": { MARKER: MARKER },
        }),
        json!({
            "hook_event_name": "PermissionRequest",
            "tool_name": "Bash",
            "tool_input": { "command": format!("echo {MARKER}") },
        }),
    ];
    for (index, payload) in payloads.into_iter().enumerate() {
        let stdin = serde_json::to_vec(&payload)?;
        let digest = compute_payload_sha256(&stdin);
        let mut options = HookRunOptions::new(HookAgent::Claude);
        options.endpoint = Some(endpoint.clone());
        options.timeout_ms = 30_000;
        let hook = tokio::spawn(async move { execute_hook_bytes(&stdin, &options).await });
        let request = next_approval(&mut events).await?;
        if index == 0 {
            let id = request.approval_id;
            let answer = client.exact_command(id, digest).await?.ok_or("not kept")?;
            assert!(answer.is_complete());
            let words: Vec<&str> = answer
                .parts
                .iter()
                .flat_map(|part| part.words.iter().map(|word| word.expose()))
                .collect();
            assert!(words == [exact.as_str()]);
            assert!(!format!("{answer:?}").contains(MARKER));
            // The redactor knows the assignment; it does not know `--password <value>`.
            assert!(request.redacted_command.contains("PASSWORD=[REDACTED:"));
            assert!(!request.redacted_command.contains(&secret));
            // Neither another digest nor another id gets it.
            let other = compute_payload_sha256(b"another approval");
            assert!(client.exact_command(id, other).await.is_err());
            let next = ApprovalId(id.0 + 1);
            assert!(client.exact_command(next, digest).await.is_err());
        }
        let decision = if index == 0 {
            ApprovalDecision::Deny
        } else {
            ApprovalDecision::Approve
        };
        let ack = client
            .resolve_approval_as_person(
                request.approval_id,
                digest,
                decision,
                Some(format!("reason {MARKER}")),
            )
            .await?;
        assert!(ack.applied);
        tokio::time::timeout(WAIT, hook).await??;
        let gone = client.exact_command(request.approval_id, digest).await;
        assert!(gone.is_err());
    }

    // Every field of a direct submission, refused by the person.
    let submitter = DaemonClient::connect(&endpoint).await?;
    let submission = tokio::spawn(async move {
        submitter
            .submit_approval(SubmitApprovalRequest {
                pane_id: Some(pane_id),
                agent_kind: MARKER.to_owned(),
                hook_event: MARKER.to_owned(),
                summary: format!("{MARKER} {MARKER}"),
                redacted_command: MARKER.to_owned(),
                payload_sha256: compute_payload_sha256(b"direct"),
                risk_level: ApprovalRiskLevel::Normal,
                reason: MARKER.to_owned(),
                timeout_ms: 30_000,
            })
            .await
    });
    let request = next_approval(&mut events).await?;
    let digest = compute_payload_sha256(b"direct");
    let ack = client
        .resolve_approval_as_person(request.approval_id, digest, ApprovalDecision::Deny, None)
        .await?;
    assert!(ack.applied);
    let _refused = tokio::time::timeout(WAIT, submission).await??;

    // The exact command goes when its pane closes.
    let stdin = serde_json::to_vec(&json!({
        "hook_event_name": "PermissionRequest",
        "tool_name": "Bash",
        "tool_input": { "command": format!("echo {MARKER}") },
    }))?;
    let digest = compute_payload_sha256(&stdin);
    let mut options = HookRunOptions::new(HookAgent::Claude);
    options.endpoint = Some(endpoint.clone());
    options.pane_id = Some(pane_id);
    options.timeout_ms = 30_000;
    let hook = tokio::spawn(async move { execute_hook_bytes(&stdin, &options).await });
    let id = next_approval(&mut events).await?.approval_id;
    assert!(client.exact_command(id, digest).await?.is_some());
    client.close_pane(pane_id, true).await?;
    assert!(client.exact_command(id, digest).await.is_err());
    tokio::time::timeout(WAIT, hook).await??;

    for hook_name in [
        format!("{MARKER}:{MARKER}"),
        MARKER.to_owned(),
        "claude:PostToolUse".to_owned(),
    ] {
        client
            .emit_hook_event(HookEventNotice {
                pane_id: PaneId(7),
                hook_name,
                detail: format!("Bash: {MARKER}"),
                timestamp_ms: 1_767_158_600_000,
            })
            .await?;
    }

    // While the daemon runs, the readers still show the text.
    let hooks = client.list_hook_events(Some(100)).await?;
    assert!(
        hooks
            .iter()
            .any(|ev| ev.outcome.is_some() && ev.detail.contains(MARKER))
    );
    assert!(
        hooks
            .iter()
            .any(|ev| ev.outcome.is_none() && ev.hook_name == MARKER)
    );
    // The unknown tool name is held in memory like the rest of the text.
    let history = client
        .list_hook_history(HookHistoryQuery::default())
        .await?
        .ok_or("expected hook history")?;
    assert!(history.events.iter().any(|entry| {
        entry.tool.as_ref().is_some_and(|tool| tool.0 == MARKER) && entry.risk_level.is_some()
    }));
    for kind in [HookDetailKind::Command, HookDetailKind::Description] {
        assert!(history.events.iter().any(|entry| {
            entry.tool.as_ref().is_some_and(|tool| tool.0 == "Bash") && entry.detail_kind == kind
        }));
    }
    let timeline = client.list_timeline(None, 100).await?;
    assert!(timeline.iter().any(|ev| ev.summary.contains(MARKER)));

    // The write-ahead log still exists here, and is merged into the database by the shutdown.
    assert_no_marker_on_disk(&db_dir)?;
    client.shutdown().await?;
    drop(client);
    tokio::time::timeout(WAIT, server_task).await???;
    assert_no_marker_on_disk(&db_dir)?;

    // A new daemon on the same database says the text was not kept.
    let server = DaemonServer::bind(DaemonConfig::new(
        endpoint.clone(),
        StoreConfig::Path(db_path.clone()),
    ))
    .await?;
    let (_restart_tx, restart_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(restart_rx).await });
    let client = DaemonClient::connect(&endpoint).await?;
    let hooks = client.list_hook_events(Some(100)).await?;
    assert!(!hooks.is_empty());
    assert!(hooks.iter().all(|ev| ev.detail.ends_with(NOT_KEPT)));
    let history = client
        .list_hook_history(HookHistoryQuery::default())
        .await?
        .ok_or("expected hook history")?;
    assert!(history.events.iter().all(|entry| {
        entry.instance_id.is_none()
            && entry.tool.is_none()
            && entry.risk_level.is_none()
            && entry.detail_kind == HookDetailKind::Unknown
    }));
    let timeline = client.list_timeline(None, 100).await?;
    assert!(!timeline.is_empty());
    assert!(timeline.iter().all(|ev| ev.summary.ends_with(NOT_KEPT)));
    // The rows of the earlier run name no pane of this one, though its numbers start over.
    assert!(timeline.iter().all(|ev| ev.pane_id.is_none()));
    assert!(client.list_timeline(Some(pane_id), 100).await?.is_empty());
    client.shutdown().await?;
    drop(client);
    tokio::time::timeout(WAIT, server_task).await???;

    // Each kind of record was really written.
    let store = Store::open(&db_path)?;
    assert!(store.get_approval(4)?.is_some());
    #[cfg(unix)]
    {
        let blocks = store.list_command_blocks(&pane_id.to_string(), 10)?;
        assert!(!blocks.is_empty());
        assert!(
            blocks
                .iter()
                .all(|block| block.command_redacted == NOT_KEPT)
        );
        assert!(!store.list_notifications(10)?.is_empty());
    }
    drop(store);

    let log = log.text();
    assert!(log.contains("log capture started"));
    assert!(!log.contains(MARKER), "marker found in the log");
    Ok(())
}

/// Rows as earlier versions wrote them, with the marker in every column that held text from an
/// agent or a shell. The file also has a value that is not UTF-8 and a trigger that would copy
/// the text elsewhere.
fn write_old_rows(db_path: &Path) -> Result<(), Box<dyn Error>> {
    drop(Store::open(db_path)?);
    let raw = Connection::open(db_path)?;
    raw.execute_batch(&format!(
        "INSERT INTO projects VALUES ('default', 'Default', '.', NULL, 0, 10, 10);
         INSERT INTO workspaces
             VALUES ('default', 'default', 'Default', '{{}}', 'pane-1', 10, 10);
         INSERT INTO panes VALUES
             ('pane-1', 'default', '{MARKER}', '/{MARKER}', '{MARKER}', 'exited', 3, 20, 21, 22);
         INSERT INTO command_blocks VALUES (5, 'pane-1', '{MARKER}', '/{MARKER}', 2, 30, 31);
         INSERT INTO notifications
             VALUES (6, 'pane-1', 'osc777', 'info', '{MARKER}', '{MARKER}', 40, 41, NULL);
         INSERT INTO approvals VALUES
             (7, 1, '{MARKER}', '{MARKER}', 'Bash: {MARKER}', '{MARKER}',
              CAST('0123456789abcdef0123456789abcdef' AS BLOB), 'critical',
              '{MARKER}', 'denied', '{MARKER}', 50, 60, 55);
         INSERT INTO timeline_events VALUES
             (8, 'approval-res-55-1', 1, 'user', 'approval', 'Bash {MARKER}', 'denied: {MARKER}',
              NULL, '/{MARKER}', 1, 2, 55),
             (9, 'hook-56-2', 1, 'hook', 'hook', '{MARKER}', '{MARKER}', NULL, NULL, 0, 0, 56);
         INSERT INTO hook_events VALUES
             (10, 1, 'claude', 'claude:PostToolUse', 'Bash: {MARKER}', 0, 12, NULL, 70),
             (11, 1, '{MARKER}', '{MARKER}', CAST(x'ff' AS TEXT) || '{MARKER}', NULL, NULL,
              '{MARKER}', 71);
         CREATE TABLE copied (text TEXT);
         CREATE TRIGGER copy_text BEFORE UPDATE ON panes
             BEGIN INSERT INTO copied VALUES (OLD.title); END;
         PRAGMA user_version = 2;"
    ))?;
    Ok(())
}

async fn start_and_stop(dir: &Path, db_path: &Path) -> Result<(), Box<dyn Error>> {
    let endpoint = IpcEndpoint::from_path(dir.join("r").join("d.sock"));
    let config = DaemonConfig::new(endpoint.clone(), StoreConfig::Path(db_path.to_path_buf()));
    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });
    let client = DaemonClient::connect(&endpoint).await?;
    assert_eq!(client.list_hook_events(Some(100)).await?.len(), 2);
    client.shutdown().await?;
    drop(client);
    tokio::time::timeout(WAIT, server_task).await???;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_stored_by_an_older_version_is_gone_after_a_start() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir(std::env::temp_dir().join(format!("tmc-{}-old", std::process::id())));
    let db_dir = tmp.0.join("db");
    let db_path = db_dir.join("state.db");
    write_old_rows(&db_path)?;

    // A reader that holds its snapshot keeps the first run from emptying the log, so the database
    // file keeps the old rows. The daemon still starts and answers.
    let reader = Connection::open(&db_path)?;
    reader.execute_batch("BEGIN; SELECT * FROM panes;")?;
    start_and_stop(&tmp.0, &db_path).await?;
    reader.execute_batch("COMMIT")?;
    let version: i32 = reader.pragma_query_one(None, "user_version")?;
    assert!(version < CURRENT_SCHEMA_VERSION);
    // The reader stays open: closing the last connection would empty the log by itself.
    assert!(
        file_with_marker(&db_dir)?.is_some(),
        "the interrupted run was expected to leave text behind"
    );

    start_and_stop(&tmp.0, &db_path).await?;
    assert_no_marker_on_disk(&db_dir)?;
    drop(reader);

    let store = Store::open(&db_path)?;
    assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);

    let pane = store.get_pane("pane-1")?.ok_or("pane")?;
    assert_eq!(
        (pane.title.as_str(), pane.cwd.as_str(), pane.shell.as_str()),
        (NOT_KEPT, NOT_KEPT, NOT_KEPT)
    );
    assert_eq!(
        (pane.status, pane.exit_code, pane.closed_at_ms),
        (PaneStatus::Exited, Some(3), Some(22))
    );
    let block = store.list_command_blocks("pane-1", 10)?.remove(0);
    assert_eq!(
        (block.id, block.command_redacted.as_str(), block.exit_code),
        (5, NOT_KEPT, Some(2))
    );
    let notification = store.list_notifications(10)?.remove(0);
    assert_eq!(
        (notification.source.as_str(), notification.severity),
        ("osc777", NotificationSeverity::Info)
    );
    assert_eq!(notification.read_at_ms, Some(41));

    let approval = store.get_approval(7)?.ok_or("approval")?;
    assert_eq!(approval.agent_kind, "other");
    assert_eq!(approval.summary, format!("Bash: {NOT_KEPT}"));
    assert_eq!(approval.resolution_reason, None);
    assert_eq!(
        (
            approval.pane_id,
            approval.payload_sha256,
            approval.risk_level
        ),
        (Some(1), [0; 32], StoredRiskLevel::Critical)
    );
    assert_eq!(
        (approval.outcome, approval.resolved_at_ms),
        (Some(ApprovalOutcome::Denied), Some(55))
    );

    let timeline = store.list_timeline_events(None, 10)?;
    assert_eq!(timeline[0].event_id, "approval-res-55-1");
    assert_eq!(timeline[0].title, "Bash");
    assert_eq!(timeline[0].body, format!("denied: {NOT_KEPT}"));
    assert_eq!(
        (timeline[0].diff_additions, timeline[0].diff_deletions),
        (1, 2)
    );
    assert_eq!(timeline[1].body, NOT_KEPT);

    let hooks = store.list_hook_events(10)?;
    assert_eq!(hooks[1].hook_name, "claude:PostToolUse");
    assert_eq!(hooks[1].detail, format!("Bash: {NOT_KEPT}"));
    assert_eq!(hooks[1].duration_ms, Some(12));
    Ok(())
}
