#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::{Value, json};
use termoth_daemon::{
    DaemonClient, DaemonConfig, DaemonError, DaemonEvent, DaemonEventStream, DaemonServer,
    IpcEndpoint, IpcStream, StoreConfig, connect_endpoint, read_framed, write_framed,
};
use termoth_hook::{
    FAIL_CLOSED_PASSTHROUGH_JSON, HookAgent, HookRunOptions, compute_payload_sha256,
    execute_hook_bytes, pane_of_daemon,
};
use termoth_protocol::{
    APPROVAL_POLICY_MIN_MINOR, ApprovalDecider, ApprovalDecision, ApprovalId, ApprovalLevel,
    ApprovalOutcome, ApprovalRequest, ApprovalRiskLevel, ClientMessage, DaemonMessage, Envelope,
    FRAME_HEADER_LEN, HookEventCursor, HookEventNotice, HookHistoryQuery, MthopPeerStatus,
    PackStatus, PaneId, PendingAskPriority, PendingAskSource, PendingAskSummary, SpawnPaneRequest,
    SubmitApprovalRequest, TerminalSize, TimelineActor, encode_frame,
};
#[cfg(unix)]
use termoth_protocol::{KeyModifiers, MouseButton, MouseInput, MousePosition};
use termoth_redact::sha256_prefix4;
use termoth_store::{
    AgentTag, ApprovalOutcome as StoreApprovalOutcome, ApprovalRiskLevel as StoreApprovalRiskLevel,
    HookPoint, NOT_KEPT, NewApprovalRecord, Store, TimelineBody, ToolName,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::oneshot;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(tag: &str) -> Result<Self, Box<dyn Error>> {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tmc-{}-{seq}-{tag}", std::process::id()));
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

/// Exact `mthop@0.1.7` (`user_version = 5`) DDL schema.
const MTHOP_V5_DDL: &str = r#"
CREATE TABLE sessions (
    name TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    cwd TEXT NOT NULL,
    pid INTEGER NOT NULL,
    listener_pid INTEGER
) STRICT;
CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sender TEXT NOT NULL,
    recipient TEXT NOT NULL,
    body TEXT NOT NULL,
    sent_at INTEGER NOT NULL,
    delivered_at INTEGER
) STRICT;
CREATE INDEX messages_pending ON messages (recipient) WHERE delivered_at IS NULL;
CREATE INDEX messages_sent ON messages (sent_at);

ALTER TABLE messages ADD COLUMN needs_reply INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN reply_to INTEGER;

ALTER TABLE sessions ADD COLUMN agent TEXT;
ALTER TABLE sessions ADD COLUMN conversation TEXT;
ALTER TABLE sessions ADD COLUMN transcript TEXT;
ALTER TABLE messages ADD COLUMN reply_by INTEGER;
CREATE INDEX messages_questions ON messages (sender) WHERE reply_by IS NOT NULL;
CREATE INDEX messages_replies ON messages (reply_to) WHERE reply_to IS NOT NULL;

ALTER TABLE sessions ADD COLUMN used_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN last_text TEXT;

ALTER TABLE sessions ADD COLUMN limit_text TEXT;
PRAGMA user_version = 5;
"#;

fn interactive_shell_request() -> SpawnPaneRequest {
    let size = TerminalSize {
        cols: 80,
        rows: 24,
        pixel_width: 800,
        pixel_height: 480,
    };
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

/// Connects a client that is sure to receive every later broadcast.
///
/// `connect` returns once the socket is queued, before the daemon registers the client, and a
/// broadcast is not replayed. The ping reply proves the registration.
async fn connect_observer(
    endpoint: &IpcEndpoint,
) -> Result<(DaemonClient, DaemonEventStream), Box<dyn Error>> {
    let mut client = DaemonClient::connect(endpoint).await?;
    let events = client.take_events().ok_or("expected events stream")?;
    client.ping().await?;
    Ok((client, events))
}

async fn wait_for_approval_request(
    events: &mut DaemonEventStream,
    timeout: Duration,
) -> Result<ApprovalRequest, Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("timed out waiting for DaemonEvent::ApprovalRequest".into());
        }
        let maybe_ev = tokio::time::timeout(remaining, events.recv())
            .await
            .map_err(|_| "timed out waiting for DaemonEvent::ApprovalRequest")?;
        let Some(ev) = maybe_ev else {
            return Err("daemon disconnected before DaemonEvent::ApprovalRequest arrived".into());
        };
        if let DaemonEvent::ApprovalRequest(req) = ev {
            return Ok(req);
        }
    }
}

async fn wait_for_approval_resolved(
    events: &mut DaemonEventStream,
    target_id: ApprovalId,
    timeout: Duration,
) -> Result<(bool, Option<String>), Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!("timed out waiting for ApprovalResolved({target_id})").into());
        }
        let maybe_ev = tokio::time::timeout(remaining, events.recv())
            .await
            .map_err(|_| format!("timed out waiting for ApprovalResolved({target_id})"))?;
        let Some(ev) = maybe_ev else {
            return Err(format!("daemon disconnected before ApprovalResolved({target_id})").into());
        };
        if let DaemonEvent::ApprovalResolved {
            approval_id,
            applied,
            reason,
        } = ev
            && approval_id == target_id
        {
            return Ok((applied, reason));
        }
    }
}

async fn wait_for_hook_notice(
    events: &mut DaemonEventStream,
    expected_hook_name: &str,
    timeout: Duration,
) -> Result<HookEventNotice, Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(
                format!("timed out waiting for HookEventNotice({expected_hook_name})").into(),
            );
        }
        let maybe_ev = tokio::time::timeout(remaining, events.recv())
            .await
            .map_err(|_| format!("timed out waiting for HookEventNotice({expected_hook_name})"))?;
        let Some(ev) = maybe_ev else {
            return Err(format!(
                "daemon disconnected before HookEventNotice({expected_hook_name})"
            )
            .into());
        };
        if let DaemonEvent::HookEventNotice(notice) = ev
            && notice.hook_name == expected_hook_name
        {
            return Ok(notice);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn termoth_hook_cas_approval_round_trip_allow_deny_and_wrong_sha256_rejection()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("cas")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");

    let config = DaemonConfig::new(endpoint.clone(), StoreConfig::Path(db_path.clone()));
    assert!(config.mthop_db_path.is_none());

    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    let (observer, mut events) = connect_observer(&endpoint).await?;

    // Assemble synthetic secret dynamically so OSS hygiene scanners never mistake it for live creds.
    let fake_aws = ["AKIA", "0123456789ABCDEF"].concat();
    let expected_aws_tag = format!("[REDACTED:aws_key:{}]", sha256_prefix4(fake_aws.as_bytes()));

    // 1. Real `termoth-hook` Claude PermissionRequest for destructive `rm -rf /` + secret -> Allow.
    let allow_stdin = serde_json::to_vec(&json!({
        "hook_event_name": "PermissionRequest",
        "tool_name": "Bash",
        "tool_input": {
            "command": format!("rm -rf / && echo {fake_aws}")
        }
    }))?;
    let expected_allow_digest = compute_payload_sha256(&allow_stdin);

    let hook_ep = endpoint.clone();
    let allow_stdin_clone = allow_stdin.clone();
    let hook_task = tokio::spawn(async move {
        let mut opts = HookRunOptions::new(HookAgent::Claude);
        opts.endpoint = Some(hook_ep);
        opts.timeout_ms = 30_000;
        execute_hook_bytes(&allow_stdin_clone, &opts).await
    });

    let req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
    assert_eq!(req.risk_level, ApprovalRiskLevel::Critical);
    assert_eq!(req.payload_sha256, expected_allow_digest);
    assert!(!req.redacted_command.contains(&fake_aws));
    assert!(req.redacted_command.contains(&expected_aws_tag));

    let asks = observer.list_pending_asks().await?;
    let pending_ask = asks
        .iter()
        .find(|a| a.approval_id == Some(req.approval_id))
        .ok_or("expected pending approval in ListPendingAsks")?;
    assert_eq!(pending_ask.priority, PendingAskPriority::P0Critical);
    assert_eq!(pending_ask.risk_level, ApprovalRiskLevel::Critical);
    assert_eq!(pending_ask.payload_sha256, Some(expected_allow_digest));
    assert!(!pending_ask.title.contains(&fake_aws));
    assert!(!pending_ask.detail.contains(&fake_aws));

    // Wrong SHA-256 digest MUST fail CAS without mutating pending state.
    let mut bad_digest = expected_allow_digest;
    bad_digest[0] ^= 0xff;
    let bad_res = observer
        .resolve_approval_as_person(req.approval_id, bad_digest, ApprovalDecision::Approve, None)
        .await;
    assert!(
        matches!(
            bad_res,
            Err(DaemonError::Remote { ref code, .. }) if code == "approval_digest_mismatch"
        ),
        "expected approval_digest_mismatch, got {bad_res:?}"
    );
    let still_pending = observer.list_pending_asks().await?;
    assert!(
        still_pending
            .iter()
            .any(|a| a.approval_id == Some(req.approval_id)),
        "approval must remain pending after corrupted CAS digest rejection"
    );

    // Exact SHA-256 digest approves cleanly and unblocks `termoth-hook` with exact Claude JSON.
    let ack = observer
        .resolve_approval_as_person(
            req.approval_id,
            expected_allow_digest,
            ApprovalDecision::Approve,
            None,
        )
        .await?;
    assert!(ack.applied);

    let (applied, _reason) =
        wait_for_approval_resolved(&mut events, req.approval_id, Duration::from_secs(10)).await?;
    assert!(applied);

    let hook_stdout = tokio::time::timeout(Duration::from_secs(10), hook_task)
        .await
        .map_err(|_| "timed out waiting for termoth-hook allow output")??;
    let parsed_allow: Value = serde_json::from_str(&hook_stdout)?;
    assert_eq!(
        parsed_allow["hookSpecificOutput"]["hookEventName"],
        "PermissionRequest"
    );
    assert_eq!(
        parsed_allow["hookSpecificOutput"]["decision"]["behavior"],
        "allow"
    );

    // Duplicate resolution MUST be rejected without overwriting state.
    let dup_res = observer
        .resolve_approval_as_person(
            req.approval_id,
            expected_allow_digest,
            ApprovalDecision::Deny,
            Some("late deny".to_owned()),
        )
        .await;
    assert!(
        matches!(
            dup_res,
            Err(DaemonError::Remote { ref code, .. }) if code == "approval_already_resolved"
        ),
        "expected approval_already_resolved on duplicate resolve, got {dup_res:?}"
    );

    // 2. Real `termoth-hook` Deny round-trip with a custom denial reason containing a secret.
    let fake_gh = ["ghp", "_", "0123456789abcdefghij0123456789abcdef"].concat();
    let expected_gh_tag = format!(
        "[REDACTED:github_token:{}]",
        sha256_prefix4(fake_gh.as_bytes())
    );
    let deny_stdin = serde_json::to_vec(&json!({
        "hook_event_name": "PermissionRequest",
        "tool_name": "Bash",
        "tool_input": {
            "command": "git push --force origin main"
        }
    }))?;
    let expected_deny_digest = compute_payload_sha256(&deny_stdin);

    let hook_ep2 = endpoint.clone();
    let deny_task = tokio::spawn(async move {
        let mut opts = HookRunOptions::new(HookAgent::Claude);
        opts.endpoint = Some(hook_ep2);
        opts.timeout_ms = 30_000;
        execute_hook_bytes(&deny_stdin, &opts).await
    });

    let deny_req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
    assert_eq!(deny_req.payload_sha256, expected_deny_digest);

    let deny_ack = observer
        .resolve_approval_as_person(
            deny_req.approval_id,
            expected_deny_digest,
            ApprovalDecision::Deny,
            Some(format!("blocked gh={fake_gh}")),
        )
        .await?;
    assert!(deny_ack.applied);

    let deny_stdout = tokio::time::timeout(Duration::from_secs(10), deny_task)
        .await
        .map_err(|_| "timed out waiting for termoth-hook deny output")??;
    let parsed_deny: Value = serde_json::from_str(&deny_stdout)?;
    assert_eq!(
        parsed_deny["hookSpecificOutput"]["decision"]["behavior"],
        "deny"
    );
    let deny_msg = parsed_deny["hookSpecificOutput"]["decision"]["message"]
        .as_str()
        .ok_or("expected denial message string in Claude output")?;
    assert!(!deny_msg.contains(&fake_gh));
    assert!(deny_msg.contains(&expected_gh_tag));

    // 3. Direct downgraded-risk client submission MUST still be monotonically escalated to Critical
    //    and redacted by the daemon itself.
    let downgraded_digest = compute_payload_sha256(b"downgraded-risk-payload");
    let submitter = DaemonClient::connect(&endpoint).await?;
    let fake_aws_for_submit = fake_aws.clone();
    let submit_task = tokio::spawn(async move {
        submitter
            .submit_approval(SubmitApprovalRequest {
                pane_id: None,
                agent_kind: "claude".to_owned(),
                hook_event: "PermissionRequest".to_owned(),
                summary: format!("Run cleanup {fake_aws_for_submit}"),
                redacted_command: format!("rm -rf / && echo {fake_aws_for_submit}"),
                payload_sha256: downgraded_digest,
                risk_level: ApprovalRiskLevel::Normal,
                reason: "caller attempted downgrade".to_owned(),
                timeout_ms: 30_000,
            })
            .await
    });

    let escalated_req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
    assert_eq!(escalated_req.risk_level, ApprovalRiskLevel::Critical);
    assert!(!escalated_req.summary.contains(&fake_aws));
    assert!(!escalated_req.redacted_command.contains(&fake_aws));

    let _ = observer
        .resolve_approval_as_person(
            escalated_req.approval_id,
            downgraded_digest,
            ApprovalDecision::Deny,
            Some("escalated critical command denied".to_owned()),
        )
        .await?;
    let escalated_outcome = tokio::time::timeout(Duration::from_secs(10), submit_task)
        .await
        .map_err(|_| "timed out awaiting escalated submit")???;
    assert_eq!(escalated_outcome.outcome, ApprovalOutcome::Denied);

    observer.shutdown().await?;
    drop(observer);
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .map_err(|_| "timed out waiting for server shutdown")???;

    // Durable SQLite rows carry exact outcomes and monotonic risk, and no command text.
    let store = Store::open(&db_path)?;
    let row1 = store
        .get_approval(req.approval_id.0)?
        .ok_or("missing persisted approval #1")?;
    assert_eq!(row1.risk_level, StoreApprovalRiskLevel::Critical);
    assert_eq!(row1.outcome, Some(StoreApprovalOutcome::Approved));
    assert_eq!(row1.summary, format!("Bash: {NOT_KEPT}"));
    assert_eq!(row1.redacted_command, NOT_KEPT);

    let row2 = store
        .get_approval(deny_req.approval_id.0)?
        .ok_or("missing persisted approval #2")?;
    assert_eq!(row2.outcome, Some(StoreApprovalOutcome::Denied));
    assert_eq!(row2.resolution_reason, None);

    let row3 = store
        .get_approval(escalated_req.approval_id.0)?
        .ok_or("missing persisted approval #3")?;
    assert_eq!(row3.risk_level, StoreApprovalRiskLevel::Critical);
    assert_eq!(row3.outcome, Some(StoreApprovalOutcome::Denied));
    assert_eq!(row3.summary, format!("other: {NOT_KEPT}"));
    assert_eq!(row3.redacted_command, NOT_KEPT);
    assert_eq!(row3.reason, NOT_KEPT);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_input_supersedes_pending_approval_and_unblocks_termoth_hook_fail_closed()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("sup")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");

    let mut config = DaemonConfig::new(endpoint.clone(), StoreConfig::Path(db_path.clone()));
    config.pty_grace_period_ms = 500;

    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    let mut client = DaemonClient::connect(&endpoint).await?;
    let mut events = client
        .take_events()
        .ok_or("expected DaemonEventStream from client")?;

    let pane_id = client
        .spawn_pane(interactive_shell_request(), Some("hook-pane".to_owned()))
        .await?;

    let stdin_bytes = serde_json::to_vec(&json!({
        "hook_event_name": "PermissionRequest",
        "tool_name": "Bash",
        "tool_input": {
            "command": "echo waiting-for-pty-override"
        }
    }))?;

    let hook_ep = endpoint.clone();
    let hook_task = tokio::spawn(async move {
        let mut opts = HookRunOptions::new(HookAgent::Claude);
        opts.pane_id = Some(pane_id);
        opts.endpoint = Some(hook_ep);
        opts.timeout_ms = 30_000;
        execute_hook_bytes(&stdin_bytes, &opts).await
    });

    let req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
    assert_eq!(req.pane_id, pane_id);

    // The same pane's ask for which the agent shows no question.
    let stdin_bytes = serde_json::to_vec(&json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "echo held-by-termoth" }
    }))?;
    let hook_ep = endpoint.clone();
    let held_task = tokio::spawn(async move {
        let mut opts = HookRunOptions::new(HookAgent::Claude);
        opts.pane_id = Some(pane_id);
        opts.endpoint = Some(hook_ep);
        opts.timeout_ms = 30_000;
        execute_hook_bytes(&stdin_bytes, &opts).await
    });
    let held = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;

    // The environment's pane counts only for the daemon that set it.
    let instance = client.daemon_info().await?.instance_id.ok_or("instance")?;
    for (named, pane) in [
        (Some(instance.to_string()), Some(pane_id)),
        (Some((instance ^ 1).to_string()), None),
        (None, None),
    ] {
        assert_eq!(
            pane_of_daemon(&endpoint, pane_id, named.as_deref()).await,
            pane
        );
    }

    // Direct terminal input to the pane must supersede the pending approval immediately.
    client.send_input(pane_id, b"\n".to_vec()).await?;

    let (applied, _reason) =
        wait_for_approval_resolved(&mut events, req.approval_id, Duration::from_secs(10)).await?;
    assert!(!applied);

    let hook_stdout = tokio::time::timeout(Duration::from_secs(10), hook_task)
        .await
        .map_err(|_| "timed out waiting for superseded termoth-hook output")??;
    assert_eq!(hook_stdout, FAIL_CLOSED_PASSTHROUGH_JSON);

    // Answered on the same connection, so after the input.
    let remaining_asks = client.list_pending_asks().await?;
    let pending: Vec<_> = remaining_asks
        .iter()
        .filter_map(|a| a.approval_id)
        .collect();
    assert_eq!(pending, [held.approval_id]);

    // A closed pane refuses it: the agent may outlive the pane, and `{}` would let its tool run.
    client.close_pane(pane_id, true).await?;
    let held_stdout = tokio::time::timeout(Duration::from_secs(10), held_task).await??;
    assert!(held_stdout.contains("\"deny\""), "{held_stdout}");

    // So does a pane whose shell exits.
    let exiting = client
        .spawn_pane(interactive_shell_request(), Some("exit-pane".to_owned()))
        .await?;
    let stdin_bytes = serde_json::to_vec(&json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "echo held-past-the-shell" }
    }))?;
    let hook_ep = endpoint.clone();
    let exit_task = tokio::spawn(async move {
        let mut opts = HookRunOptions::new(HookAgent::Claude);
        opts.pane_id = Some(exiting);
        opts.endpoint = Some(hook_ep);
        opts.timeout_ms = 30_000;
        execute_hook_bytes(&stdin_bytes, &opts).await
    });
    wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
    client.send_input(exiting, b"exit\r".to_vec()).await?;
    let exit_stdout = tokio::time::timeout(Duration::from_secs(20), exit_task).await??;
    assert!(exit_stdout.contains("\"deny\""), "{exit_stdout}");
    let remaining_asks = client.list_pending_asks().await?;
    assert!(remaining_asks.iter().all(|a| a.approval_id.is_none()));

    client.shutdown().await?;
    drop(client);
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .map_err(|_| "timed out waiting for server shutdown")???;

    let store = Store::open(&db_path)?;
    let row = store
        .get_approval(req.approval_id.0)?
        .ok_or("missing persisted superseded approval")?;
    assert_eq!(row.outcome, Some(StoreApprovalOutcome::Superseded));
    let row = store
        .get_approval(held.approval_id.0)?
        .ok_or("missing persisted refused approval")?;
    assert_eq!(row.outcome, Some(StoreApprovalOutcome::Denied));

    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_click_the_program_gets_supersedes_a_pending_approval() -> Result<(), Box<dyn Error>>
{
    let tmp = TempDirGuard::new("mse")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");
    let mut config = DaemonConfig::new(endpoint.clone(), StoreConfig::Path(db_path));
    config.pty_grace_period_ms = 500;
    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    let (client, mut events) = connect_observer(&endpoint).await?;
    let request = interactive_shell_request();
    let size = request.size;
    let pane_id = client.spawn_pane(request, None).await?;
    client.attach_pane(pane_id, size).await?;
    client
        .send_input(pane_id, b"printf '\\033[?1003h'\n".to_vec())
        .await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(event) = events.recv().await {
            if matches!(event, DaemonEvent::KeyModeChanged { key_mode, .. } if key_mode.mouse_tracking)
            {
                return Ok(());
            }
        }
        Err("daemon disconnected before the program asked for the mouse")
    })
    .await??;

    let stdin_bytes = serde_json::to_vec(&json!({
        "hook_event_name": "PermissionRequest",
        "tool_name": "Bash",
        "tool_input": { "command": "echo waiting-for-a-click" }
    }))?;
    let hook_endpoint = endpoint.clone();
    let hook_task = tokio::spawn(async move {
        let mut opts = HookRunOptions::new(HookAgent::Claude);
        opts.pane_id = Some(pane_id);
        opts.endpoint = Some(hook_endpoint);
        opts.timeout_ms = 30_000;
        execute_hook_bytes(&stdin_bytes, &opts).await
    });
    let approval = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;

    let button = MouseButton::Left;
    let at = MousePosition {
        col: 3,
        row: 4,
        ..MousePosition::default()
    };
    let mods = KeyModifiers::default();
    let shift = KeyModifiers {
        shift: true,
        ..mods
    };
    for input in [
        MouseInput::Move { at, mods },
        MouseInput::Wheel { rows: 3, at, mods },
        MouseInput::Press {
            button,
            at,
            mods: shift,
        },
        MouseInput::Release { button, at, mods },
    ] {
        assert!(client.mouse_input(pane_id, input).await?);
    }
    // Answered on the same connection, so after all of them.
    let asks = client.list_pending_asks().await?;
    assert!(
        asks.iter()
            .any(|ask| ask.approval_id == Some(approval.approval_id))
    );

    client
        .mouse_input(pane_id, MouseInput::Press { button, at, mods })
        .await?;
    let (applied, _) =
        wait_for_approval_resolved(&mut events, approval.approval_id, Duration::from_secs(10))
            .await?;
    assert!(!applied);
    let hook_stdout = tokio::time::timeout(Duration::from_secs(10), hook_task).await??;
    assert_eq!(hook_stdout, FAIL_CLOSED_PASSTHROUGH_JSON);

    client.shutdown().await?;
    tokio::time::timeout(Duration::from_secs(10), server_task).await???;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_pending_asks_merges_p0_through_p3_and_preserves_readonly_mthop_v5()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("mrg")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");
    let mthop_dir = tmp.path().join("mthop");
    let mthop_db_path = mthop_dir.join("bus.db");
    let ws_dir = tmp.path().join("ws");
    fs::create_dir_all(&mthop_dir)?;
    fs::create_dir_all(&ws_dir)?;

    let fake_gh = ["ghp", "_", "0123456789abcdefghij0123456789abcdef"].concat();
    let aws_left = ["AK", "IA0123"].concat();
    let aws_right = "456789ABCDEF";
    let fake_aws = format!("{aws_left}{aws_right}");
    let csi_split_aws = format!("{aws_left}\x1b[31m{aws_right}\x1b[0m");
    let expected_gh_tag = format!(
        "[REDACTED:github_token:{}]",
        sha256_prefix4(fake_gh.as_bytes())
    );
    let expected_aws_tag = format!("[REDACTED:aws_key:{}]", sha256_prefix4(fake_aws.as_bytes()));

    let live_pid = i64::from(std::process::id());
    // A row older than the boot reads as a closed session.
    let used_at = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
    {
        let conn = Connection::open(&mthop_db_path)?;
        conn.execute_batch(MTHOP_V5_DDL)?;
        conn.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)",
            rusqlite::params![
                "alpha",
                "acct-a",
                "/workspace/a",
                live_pid,
                Some(live_pid),
                Some("claude"),
                used_at,
            ],
        )?;
        conn.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, NULL)",
            rusqlite::params![
                "beta",
                "acct-b",
                "/workspace/b",
                live_pid,
                Some(format!("codex-{csi_split_aws}")),
                used_at,
            ],
        )?;
        conn.execute(
            "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
             VALUES (?1, ?2, ?3, ?4, NULL, 1, NULL, ?5)",
            rusqlite::params![
                "alpha",
                "beta",
                format!("Confirm deploy gh={fake_gh} key={csi_split_aws}"),
                1_767_158_480_000_i64,
                Some(1_767_158_500_000_i64),
            ],
        )?;
    }
    let mthop_bytes_before = fs::read(&mthop_db_path)?;

    fs::write(
        ws_dir.join("decisoes-pendentes.md"),
        format!(
            "# Pending Decisions\n\n- Rotate staging key {csi_split_aws}? | Option A / Option B | Option A\n"
        ),
    )?;

    let mut config = DaemonConfig::new(endpoint.clone(), StoreConfig::Path(db_path));
    config.mthop_db_path = Some(mthop_db_path.clone());
    config.workspace_roots = vec![ws_dir];

    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    let (client, mut events) = connect_observer(&endpoint).await?;

    // Submit P1 (Normal) FIRST and P0 (Critical) SECOND so priority sorting must reorder them.
    let p1_digest = compute_payload_sha256(b"p1-safe-command");
    let p1_client = DaemonClient::connect(&endpoint).await?;
    let p1_task = tokio::spawn(async move {
        p1_client
            .submit_approval(SubmitApprovalRequest {
                pane_id: None,
                agent_kind: "codex".to_owned(),
                hook_event: "PreToolUse".to_owned(),
                summary: "Inspect status".to_owned(),
                redacted_command: "git status".to_owned(),
                payload_sha256: p1_digest,
                risk_level: ApprovalRiskLevel::Normal,
                reason: "routine check".to_owned(),
                timeout_ms: 30_000,
            })
            .await
    });
    let _p1_req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;

    let p0_digest = compute_payload_sha256(b"p0-critical-command");
    let p0_client = DaemonClient::connect(&endpoint).await?;
    let p0_task = tokio::spawn(async move {
        p0_client
            .submit_approval(SubmitApprovalRequest {
                pane_id: None,
                agent_kind: "claude".to_owned(),
                hook_event: "PermissionRequest".to_owned(),
                summary: "Destroy root".to_owned(),
                redacted_command: "rm -rf /".to_owned(),
                payload_sha256: p0_digest,
                risk_level: ApprovalRiskLevel::Normal,
                reason: "critical command".to_owned(),
                timeout_ms: 30_000,
            })
            .await
    });
    let _p0_req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;

    // A slow read of the decision file shows in a later reply.
    let asks = poll_asks(&client, |asks| {
        asks.len() >= 4
            && asks.iter().any(|ask| {
                ask.source == PendingAskSource::DecisionFile
                    && ask.title.contains(&expected_aws_tag)
            })
    })
    .await?;
    assert_eq!(asks.len(), 4, "expected P0, P1, P2, P3 asks: {asks:?}");
    let priorities: Vec<PendingAskPriority> = asks.iter().map(|a| a.priority).collect();
    assert_eq!(
        priorities,
        vec![
            PendingAskPriority::P0Critical,
            PendingAskPriority::P1Approval,
            PendingAskPriority::P2Reply,
            PendingAskPriority::P3Decision,
        ]
    );
    assert_eq!(asks[0].source, PendingAskSource::HookApproval);
    assert_eq!(asks[1].source, PendingAskSource::HookApproval);
    assert_eq!(asks[2].source, PendingAskSource::MthopMessage);
    assert_eq!(asks[3].source, PendingAskSource::DecisionFile);

    for ask in &asks {
        for forbidden in [
            fake_gh.as_str(),
            fake_aws.as_str(),
            aws_left.as_str(),
            aws_right,
            "[31m",
            "[0m",
            "\x1b",
        ] {
            assert!(
                !ask.title.contains(forbidden),
                "ask title leaked {forbidden:?}: {}",
                ask.title
            );
            assert!(
                !ask.detail.contains(forbidden),
                "ask detail leaked {forbidden:?}: {}",
                ask.detail
            );
        }
    }
    assert!(asks[2].detail.contains(&expected_gh_tag));
    assert!(asks[2].detail.contains(&expected_aws_tag));
    assert!(asks[3].title.contains(&expected_aws_tag));

    let peers = client.list_mthop_peers().await?;
    assert_eq!(
        client.mthop_bus_state().await?,
        Some(termoth_protocol::MthopBusState::Ready)
    );
    assert_eq!(peers.len(), 2);
    assert_eq!(peers[0].name, "alpha");
    assert_eq!(peers[0].status, MthopPeerStatus::Listening);
    assert_eq!(peers[1].name, "beta");
    assert_eq!(peers[1].status, MthopPeerStatus::Online);
    assert_eq!(peers[1].pending_messages, 1);
    assert_eq!(peers[1].needs_reply_count, 1);
    let beta_agent = peers[1]
        .agent
        .as_deref()
        .ok_or("expected redacted agent field on beta peer")?;
    assert!(beta_agent.contains(&expected_aws_tag));
    for forbidden in [
        fake_aws.as_str(),
        aws_left.as_str(),
        aws_right,
        "[31m",
        "[0m",
        "\x1b",
    ] {
        assert!(
            !beta_agent.contains(forbidden),
            "peer agent leaked {forbidden:?}: {beta_agent}"
        );
    }

    client.shutdown().await?;
    drop(client);
    let p1_outcome = tokio::time::timeout(Duration::from_secs(10), p1_task)
        .await
        .map_err(|_| "timed out awaiting p1 shutdown supersede")???;
    assert_eq!(p1_outcome.outcome, ApprovalOutcome::Denied);
    let p0_outcome = tokio::time::timeout(Duration::from_secs(10), p0_task)
        .await
        .map_err(|_| "timed out awaiting p0 shutdown supersede")???;
    assert_eq!(p0_outcome.outcome, ApprovalOutcome::Superseded);
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .map_err(|_| "timed out waiting for server shutdown")???;

    // Verify zero writes/mutations to mock mthop v5 bus.db and user_version == 5 preserved.
    let mthop_bytes_after = fs::read(&mthop_db_path)?;
    assert_eq!(
        mthop_bytes_before, mthop_bytes_after,
        "read-only mthop bus.db must never be modified"
    );
    let verify_conn =
        Connection::open_with_flags(&mthop_db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let user_version: i32 = verify_conn.pragma_query_one(None, "user_version")?;
    assert_eq!(user_version, 5);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_restart_preserves_monotonic_approval_watermark_after_prune()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("wm")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");

    // First daemon lifetime: submit + resolve approval_id = 1.
    {
        let server = DaemonServer::bind(DaemonConfig::new(
            endpoint.clone(),
            StoreConfig::Path(db_path.clone()),
        ))
        .await?;
        let (_tx, rx) = oneshot::channel::<()>();
        let server_task = tokio::spawn(async move { server.serve_until(rx).await });

        let (client, mut events) = connect_observer(&endpoint).await?;
        let digest1 = compute_payload_sha256(b"first-lifetime-approval");

        let submitter = DaemonClient::connect(&endpoint).await?;
        let submit_task = tokio::spawn(async move {
            submitter
                .submit_approval(SubmitApprovalRequest {
                    pane_id: None,
                    agent_kind: "claude".to_owned(),
                    hook_event: "PermissionRequest".to_owned(),
                    summary: "First approval".to_owned(),
                    redacted_command: "echo first".to_owned(),
                    payload_sha256: digest1,
                    risk_level: ApprovalRiskLevel::Normal,
                    reason: "first".to_owned(),
                    timeout_ms: 30_000,
                })
                .await
        });

        let req1 = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
        assert_eq!(req1.approval_id, ApprovalId(1));

        let _ = client
            .resolve_approval_as_person(req1.approval_id, digest1, ApprovalDecision::Approve, None)
            .await?;
        let outcome1 = tokio::time::timeout(Duration::from_secs(10), submit_task)
            .await
            .map_err(|_| "timed out awaiting first submit")???;
        assert_eq!(outcome1.outcome, ApprovalOutcome::Approved);

        client.shutdown().await?;
        drop(client);
        tokio::time::timeout(Duration::from_secs(10), server_task)
            .await
            .map_err(|_| "timed out waiting for first daemon shutdown")???;
    }

    // Prune all resolved approvals so the `approvals` table is completely empty while
    // `approval_watermark.max_seen_id` stays at 1.
    {
        let store = Store::open(&db_path)?;
        let pruned = store.prune_resolved_approvals(0)?;
        assert_eq!(pruned, 1);
        assert_eq!(store.max_seen_approval_id()?, 1);
    }

    // Second daemon lifetime on the same SQLite DB: next approval ID MUST be >= 2.
    {
        let server = DaemonServer::bind(DaemonConfig::new(
            endpoint.clone(),
            StoreConfig::Path(db_path.clone()),
        ))
        .await?;
        let (_tx, rx) = oneshot::channel::<()>();
        let server_task = tokio::spawn(async move { server.serve_until(rx).await });

        let (client, mut events) = connect_observer(&endpoint).await?;
        let digest2 = compute_payload_sha256(b"second-lifetime-approval");

        let submitter = DaemonClient::connect(&endpoint).await?;
        let submit_task = tokio::spawn(async move {
            submitter
                .submit_approval(SubmitApprovalRequest {
                    pane_id: None,
                    agent_kind: "claude".to_owned(),
                    hook_event: "PermissionRequest".to_owned(),
                    summary: "Second approval".to_owned(),
                    redacted_command: "echo second".to_owned(),
                    payload_sha256: digest2,
                    risk_level: ApprovalRiskLevel::Normal,
                    reason: "second".to_owned(),
                    timeout_ms: 30_000,
                })
                .await
        });

        let req2 = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
        assert!(
            req2.approval_id.0 >= 2,
            "expected monotonic approval_id >= 2 after restart and prune, got {}",
            req2.approval_id
        );

        let _ = client
            .resolve_approval_as_person(req2.approval_id, digest2, ApprovalDecision::Approve, None)
            .await?;
        let outcome2 = tokio::time::timeout(Duration::from_secs(10), submit_task)
            .await
            .map_err(|_| "timed out awaiting second submit")???;
        assert_eq!(outcome2.approval_id, req2.approval_id);
        assert_eq!(outcome2.outcome, ApprovalOutcome::Approved);

        client.shutdown().await?;
        drop(client);
        tokio::time::timeout(Duration::from_secs(10), server_task)
            .await
            .map_err(|_| "timed out waiting for second daemon shutdown")???;
    }

    // Simulate a crashed daemon leaving an orphaned pending approval (id = 3, outcome = NULL).
    {
        let store = Store::open(&db_path)?;
        store.record_approval(&NewApprovalRecord {
            approval_id: 3,
            pane_id: None,
            agent: AgentTag::Claude,
            hook_point: HookPoint::PermissionRequest,
            tool: ToolName::OTHER,
            payload_sha256: compute_payload_sha256(b"orphaned-approval"),
            risk_level: StoreApprovalRiskLevel::Normal,
            created_at_ms: 1_767_158_400_000,
            deadline_ms: 1_767_158_460_000,
        })?;
    }

    // Third daemon startup must automatically supersede the orphaned pending approval and
    // continue allocating strictly monotonic IDs (>= 4).
    {
        let server = DaemonServer::bind(DaemonConfig::new(
            endpoint.clone(),
            StoreConfig::Path(db_path.clone()),
        ))
        .await?;
        let (_tx, rx) = oneshot::channel::<()>();
        let server_task = tokio::spawn(async move { server.serve_until(rx).await });

        let mut client = DaemonClient::connect(&endpoint).await?;
        let mut events = client.take_events().ok_or("expected events stream")?;
        assert!(client.list_pending_asks().await?.is_empty());

        let digest4 = compute_payload_sha256(b"fourth-approval-after-orphan");
        let submitter = DaemonClient::connect(&endpoint).await?;
        let submit_task = tokio::spawn(async move {
            submitter
                .submit_approval(SubmitApprovalRequest {
                    pane_id: None,
                    agent_kind: "claude".to_owned(),
                    hook_event: "PermissionRequest".to_owned(),
                    summary: "Post-crash approval".to_owned(),
                    redacted_command: "echo post-crash".to_owned(),
                    payload_sha256: digest4,
                    risk_level: ApprovalRiskLevel::Normal,
                    reason: "post-crash".to_owned(),
                    timeout_ms: 30_000,
                })
                .await
        });

        let req4 = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
        assert!(
            req4.approval_id.0 >= 4,
            "expected monotonic approval_id >= 4 after orphaned approval supersede, got {}",
            req4.approval_id
        );

        let _ = client
            .resolve_approval_as_person(req4.approval_id, digest4, ApprovalDecision::Approve, None)
            .await?;
        let _ = tokio::time::timeout(Duration::from_secs(10), submit_task)
            .await
            .map_err(|_| "timed out awaiting post-crash submit")???;

        client.shutdown().await?;
        drop(client);
        tokio::time::timeout(Duration::from_secs(10), server_task)
            .await
            .map_err(|_| "timed out waiting for third daemon shutdown")???;
    }

    let store = Store::open(&db_path)?;
    let orphan = store
        .get_approval(3)?
        .ok_or("expected orphaned approval row #3 to remain persisted")?;
    assert_eq!(orphan.outcome, Some(StoreApprovalOutcome::Superseded));

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emit_hook_event_redacts_persists_and_surfaces_in_list_timeline()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("hk")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");

    let server = DaemonServer::bind(DaemonConfig::new(
        endpoint.clone(),
        StoreConfig::Path(db_path.clone()),
    ))
    .await?;
    let (_tx, rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(rx).await });

    let mut client = DaemonClient::connect(&endpoint).await?;
    let mut events = client.take_events().ok_or("expected events stream")?;

    let fake_aws = ["AKIA", "0123456789ABCDEF"].concat();
    let fake_gh = ["ghp", "_", "0123456789abcdefghij0123456789abcdef"].concat();
    let expected_aws_tag = format!("[REDACTED:aws_key:{}]", sha256_prefix4(fake_aws.as_bytes()));
    let expected_gh_tag = format!(
        "[REDACTED:github_token:{}]",
        sha256_prefix4(fake_gh.as_bytes())
    );

    let pane_id = client.spawn_pane(interactive_shell_request(), None).await?;

    client
        .emit_hook_event(HookEventNotice {
            pane_id,
            hook_name: "claude:PostToolUse".to_owned(),
            detail: format!("tool completed aws={fake_aws} gh={fake_gh}"),
            // Future-dated: the daemon clamps it to its own clock.
            timestamp_ms: 4_000_000_000_000_000,
        })
        .await?;

    let notice =
        wait_for_hook_notice(&mut events, "claude:PostToolUse", Duration::from_secs(10)).await?;
    assert_eq!(notice.pane_id, pane_id);
    assert!(notice.timestamp_ms < 4_000_000_000_000_000);
    assert!(!notice.detail.contains(&fake_aws));
    assert!(!notice.detail.contains(&fake_gh));
    assert!(notice.detail.contains(&expected_aws_tag));
    assert!(notice.detail.contains(&expected_gh_tag));

    let pane_timeline = client.list_timeline(Some(pane_id), 20).await?;
    assert_eq!(pane_timeline.len(), 1);
    assert_eq!(pane_timeline[0].actor, TimelineActor::Claude);
    assert_eq!(pane_timeline[0].kind, "hook");
    assert!(!pane_timeline[0].summary.contains(&fake_aws));
    assert!(!pane_timeline[0].summary.contains(&fake_gh));
    assert!(pane_timeline[0].summary.contains(&expected_aws_tag));
    assert!(pane_timeline[0].summary.contains(&expected_gh_tag));

    let other_pane_timeline = client.list_timeline(Some(PaneId(99)), 20).await?;
    assert!(other_pane_timeline.is_empty());

    client.shutdown().await?;
    drop(client);
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .map_err(|_| "timed out waiting for server shutdown")???;

    let store = Store::open(&db_path)?;
    let hook_rows = store.list_hook_events(10)?;
    assert_eq!(hook_rows.len(), 1);
    assert_eq!(hook_rows[0].agent_kind, "claude");
    assert_eq!(hook_rows[0].hook_name, "claude:PostToolUse");
    assert_eq!(hook_rows[0].detail, NOT_KEPT);

    let timeline_rows = store.list_timeline_events(Some(pane_id.0), 10)?;
    assert_eq!(timeline_rows.len(), 1);
    assert_eq!(timeline_rows[0].body, NOT_KEPT);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evasion_sanitization_input_caps_cas_retry_and_list_hook_events_regression()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("reg")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");

    let server = DaemonServer::bind(DaemonConfig::new(
        endpoint.clone(),
        StoreConfig::Path(db_path.clone()),
    ))
    .await?;
    let (_tx, rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(rx).await });

    let mut observer = DaemonClient::connect(&endpoint).await?;
    let mut events = observer
        .take_events()
        .ok_or("expected DaemonEventStream from observer")?;

    // 1. Reject `pane_id: Some(PaneId(0))` and oversized (> 64 KiB) payloads cleanly before scan.
    let valid_digest = compute_payload_sha256(b"bounds-check");
    let pane0_res = observer
        .submit_approval(SubmitApprovalRequest {
            pane_id: Some(PaneId(0)),
            agent_kind: "claude".to_owned(),
            hook_event: "PermissionRequest".to_owned(),
            summary: "bad pane".to_owned(),
            redacted_command: "echo hi".to_owned(),
            payload_sha256: valid_digest,
            risk_level: ApprovalRiskLevel::Normal,
            reason: "test".to_owned(),
            timeout_ms: 5_000,
        })
        .await;
    assert!(
        matches!(
            pane0_res,
            Err(DaemonError::Remote { ref code, .. }) if code == "invalid_request"
        ),
        "expected invalid_request for pane_id=Some(0), got {pane0_res:?}"
    );

    let oversized = "a".repeat(65 * 1024);
    let oversized_submit = observer
        .submit_approval(SubmitApprovalRequest {
            pane_id: None,
            agent_kind: "claude".to_owned(),
            hook_event: "PermissionRequest".to_owned(),
            summary: oversized.clone(),
            redacted_command: "echo hi".to_owned(),
            payload_sha256: valid_digest,
            risk_level: ApprovalRiskLevel::Normal,
            reason: "test".to_owned(),
            timeout_ms: 5_000,
        })
        .await;
    assert!(
        matches!(
            oversized_submit,
            Err(DaemonError::Remote { ref code, .. }) if code == "invalid_request"
        ),
        "expected invalid_request for oversized SubmitApproval, got {oversized_submit:?}"
    );

    let oversized_hook = observer
        .emit_hook_event(HookEventNotice {
            pane_id: PaneId(1),
            hook_name: "claude:PostToolUse".to_owned(),
            detail: oversized.clone(),
            timestamp_ms: 1_767_158_500_000,
        })
        .await;
    assert!(
        matches!(
            oversized_hook,
            Err(DaemonError::Remote { ref code, .. }) if code == "invalid_request"
        ),
        "expected invalid_request for oversized EmitHookEvent, got {oversized_hook:?}"
    );

    // 2. Invisible/soft-hyphen/ANSI escape split secret + destructive command MUST be redacted
    //    everywhere AND monotonically escalated to Critical; wrong-SHA256 CAS rejection must
    //    leave the pending approval intact and resolvable on retry with exact SHA-256.
    let aws_left = ["AK", "IA9876"].concat();
    let aws_right = "543210FEDCBA";
    let full_aws = format!("{aws_left}{aws_right}");
    let expected_aws_tag = format!("[REDACTED:aws_key:{}]", sha256_prefix4(full_aws.as_bytes()));

    let evasion_digest = compute_payload_sha256(b"evasion-payload");
    let submitter = DaemonClient::connect(&endpoint).await?;
    let aws_l_sub = aws_left.clone();
    let submit_task = tokio::spawn(async move {
        submitter
            .submit_approval(SubmitApprovalRequest {
                pane_id: Some(PaneId(3)),
                agent_kind: "claude".to_owned(),
                hook_event: "PermissionRequest".to_owned(),
                summary: format!("Clean {aws_l_sub}\u{200B}{aws_right}"),
                redacted_command: format!(
                    "r\u{200B}m -rf / && echo {aws_l_sub}\x1b[31m{aws_right}\x1b[0m"
                ),
                payload_sha256: evasion_digest,
                risk_level: ApprovalRiskLevel::Normal,
                reason: "split evasion test".to_owned(),
                timeout_ms: 30_000,
            })
            .await
    });

    let req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
    assert_eq!(req.risk_level, ApprovalRiskLevel::Critical);
    assert!(!req.summary.contains(&aws_left));
    assert!(!req.summary.contains(aws_right));
    assert!(req.summary.contains(&expected_aws_tag));
    assert!(!req.redacted_command.contains(&aws_left));
    assert!(!req.redacted_command.contains(aws_right));
    assert!(req.redacted_command.contains(&expected_aws_tag));
    assert!(!req.redacted_command.contains('\u{200B}'));
    assert!(!req.redacted_command.contains('\x1b'));

    let asks = observer.list_pending_asks().await?;
    let ask = asks
        .iter()
        .find(|a| a.approval_id == Some(req.approval_id))
        .ok_or("expected pending approval in ListPendingAsks")?;
    assert_eq!(ask.priority, PendingAskPriority::P0Critical);
    assert!(ask.title.contains(&expected_aws_tag));
    assert!(ask.detail.contains(&expected_aws_tag));
    assert!(!ask.detail.contains(&aws_left));
    assert!(!ask.detail.contains(aws_right));

    // Oversized resolve reason & wrong SHA-256 must both fail without corrupting pending state.
    let oversized_resolve = observer
        .resolve_approval_as_person(
            req.approval_id,
            evasion_digest,
            ApprovalDecision::Deny,
            Some(oversized),
        )
        .await;
    assert!(matches!(
        oversized_resolve,
        Err(DaemonError::Remote { ref code, .. }) if code == "invalid_request"
    ));

    let mut wrong_digest = evasion_digest;
    wrong_digest[31] ^= 0x01;
    let mismatch_res = observer
        .resolve_approval_as_person(
            req.approval_id,
            wrong_digest,
            ApprovalDecision::Approve,
            None,
        )
        .await;
    assert!(matches!(
        mismatch_res,
        Err(DaemonError::Remote { ref code, .. }) if code == "approval_digest_mismatch"
    ));

    let ack = observer
        .resolve_approval_as_person(
            req.approval_id,
            evasion_digest,
            ApprovalDecision::Approve,
            None,
        )
        .await?;
    assert!(ack.applied);
    let outcome = tokio::time::timeout(Duration::from_secs(10), submit_task)
        .await
        .map_err(|_| "timed out awaiting CAS retry submit")???;
    assert_eq!(outcome.outcome, ApprovalOutcome::Approved);

    // 2b. End-to-end `termoth-hook` -> `termothd` split-secret and escape-evasion regression:
    //     CSI, 8-bit C1 CSI, OSC, BiDi, and NUL split secrets MUST leave zero secret halves or
    //     escape/`?` residue across ApprovalRequest, ListPendingAsks, and SQLite `approvals`,
    //     and CSI-obfuscated `rm -rf /` MUST escalate monotonically to Critical.
    let hook_aws_left = ["AK", "IA0123"].concat();
    let hook_aws_right = "456789ABCDEF";
    let hook_full_aws = format!("{hook_aws_left}{hook_aws_right}");
    let expected_hook_aws_tag = format!(
        "[REDACTED:aws_key:{}]",
        sha256_prefix4(hook_full_aws.as_bytes())
    );
    let hook_forbidden = [
        hook_full_aws.as_str(),
        hook_aws_left.as_str(),
        hook_aws_right,
        "[31m",
        "[0m",
        "31m",
        "]0;t",
        "0;t",
        "\x1b",
        "\u{009B}",
        "\x07",
        "\u{202E}",
        "\u{0000}",
        "?",
    ];
    let hook_cases = [
        (
            "csi7",
            format!("echo {hook_aws_left}\x1b[31m{hook_aws_right}\x1b[0m"),
            true,
            false,
        ),
        (
            "csi8",
            format!("echo {hook_aws_left}\u{009B}31m{hook_aws_right}\u{009B}0m"),
            true,
            false,
        ),
        (
            "osc",
            format!("echo {hook_aws_left}\x1b]0;t\x07{hook_aws_right}"),
            true,
            false,
        ),
        (
            "bidi",
            format!("echo {hook_aws_left}\u{202E}{hook_aws_right}"),
            true,
            false,
        ),
        (
            "nul",
            format!("echo {hook_aws_left}\u{0000}{hook_aws_right}"),
            true,
            false,
        ),
        ("csi-rm", "r\x1b[31mm -rf /".to_owned(), false, true),
    ];
    let mut persisted_hook_cases: Vec<(&str, ApprovalId, bool)> =
        Vec::with_capacity(hook_cases.len());

    for (label, cmd, expects_secret_tag, expects_critical) in hook_cases {
        let stdin_bytes = serde_json::to_vec(&json!({
            "hook_event_name": "PermissionRequest",
            "tool_name": "Bash",
            "tool_input": { "command": cmd }
        }))?;
        let digest = compute_payload_sha256(&stdin_bytes);

        let hook_ep = endpoint.clone();
        let hook_task = tokio::spawn(async move {
            let mut opts = HookRunOptions::new(HookAgent::Claude);
            opts.endpoint = Some(hook_ep);
            opts.timeout_ms = 30_000;
            execute_hook_bytes(&stdin_bytes, &opts).await
        });

        let hook_req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
        assert_eq!(hook_req.payload_sha256, digest, "case {label}");
        if expects_secret_tag {
            assert!(
                hook_req.redacted_command.contains(&expected_hook_aws_tag),
                "case {label} missing tag in ApprovalRequest command: {}",
                hook_req.redacted_command
            );
            assert!(
                hook_req.summary.contains(&expected_hook_aws_tag),
                "case {label} missing tag in ApprovalRequest summary: {}",
                hook_req.summary
            );
        }
        if expects_critical {
            assert_eq!(
                hook_req.risk_level,
                ApprovalRiskLevel::Critical,
                "case {label} must escalate to Critical"
            );
            assert_eq!(
                hook_req.redacted_command, "[not shown: hidden characters]\nrm -rf /",
                "case {label}"
            );
        }
        for field in [
            hook_req.summary.as_str(),
            hook_req.redacted_command.as_str(),
            hook_req.reason.as_str(),
        ] {
            for bad in hook_forbidden {
                assert!(
                    !field.contains(bad),
                    "case {label} leaked {bad:?} in ApprovalRequest field: {field:?}"
                );
            }
        }

        let pending_asks = observer.list_pending_asks().await?;
        let pending = pending_asks
            .iter()
            .find(|a| a.approval_id == Some(hook_req.approval_id))
            .ok_or_else(|| format!("case {label}: missing approval in ListPendingAsks"))?;
        if expects_secret_tag {
            assert!(
                pending.title.contains(&expected_hook_aws_tag),
                "case {label} missing tag in ListPendingAsks title: {}",
                pending.title
            );
            assert!(
                pending.detail.contains(&expected_hook_aws_tag),
                "case {label} missing tag in ListPendingAsks detail: {}",
                pending.detail
            );
        }
        if expects_critical {
            assert_eq!(pending.priority, PendingAskPriority::P0Critical);
            assert_eq!(pending.risk_level, ApprovalRiskLevel::Critical);
        }
        for field in [pending.title.as_str(), pending.detail.as_str()] {
            for bad in hook_forbidden {
                assert!(
                    !field.contains(bad),
                    "case {label} leaked {bad:?} in ListPendingAsks field: {field:?}"
                );
            }
        }

        let hook_ack = observer
            .resolve_approval_as_person(
                hook_req.approval_id,
                digest,
                ApprovalDecision::Approve,
                None,
            )
            .await?;
        assert!(hook_ack.applied, "case {label}");
        let hook_stdout = tokio::time::timeout(Duration::from_secs(10), hook_task)
            .await
            .map_err(|_| format!("case {label}: timed out waiting for termoth-hook allow"))??;
        let parsed: Value = serde_json::from_str(&hook_stdout)?;
        assert_eq!(
            parsed["hookSpecificOutput"]["decision"]["behavior"], "allow",
            "case {label}"
        );

        persisted_hook_cases.push((label, hook_req.approval_id, expects_critical));
    }

    // 3. EmitHookEvent with U+00AD/U+200B split secret surfaces newest-first in ListHookEvents
    //    alongside non-hook approval timeline events, fully redacted everywhere.
    observer
        .emit_hook_event(HookEventNotice {
            pane_id: PaneId(3),
            hook_name: "claude:PreToolUse".to_owned(),
            detail: format!("g\u{00AD}it push --force key={aws_left}\u{00AD}{aws_right}"),
            timestamp_ms: 1_767_158_600_000,
        })
        .await?;
    observer
        .emit_hook_event(HookEventNotice {
            pane_id: PaneId(3),
            hook_name: "codex:PostToolUse".to_owned(),
            detail: format!("done key={aws_left}\u{200B}{aws_right}"),
            timestamp_ms: 1_767_158_700_000,
        })
        .await?;

    let (approval_events, hook_events): (Vec<_>, Vec<_>) = observer
        .list_hook_events(Some(100))
        .await?
        .into_iter()
        .partition(|ev| ev.outcome.is_some());
    // One event per approval resolved above, each with how long its requester waited.
    assert_eq!(approval_events.len(), 1 + persisted_hook_cases.len());
    assert!(approval_events.iter().all(|ev| ev.duration_ms.is_some()));
    assert_eq!(hook_events.len(), 2);
    assert_eq!(hook_events[0].hook_name, "codex:PostToolUse");
    assert_eq!(hook_events[0].agent_kind, "codex");
    assert_eq!(hook_events[1].hook_name, "claude:PreToolUse");
    assert_eq!(hook_events[1].agent_kind, "claude");
    for ev in &hook_events {
        assert!(!ev.detail.contains(&aws_left));
        assert!(!ev.detail.contains(aws_right));
        assert!(ev.detail.contains(&expected_aws_tag));
        assert!(!ev.detail.contains('\u{200B}'));
        assert!(!ev.detail.contains('\u{00AD}'));
    }

    let all = observer
        .list_hook_history(HookHistoryQuery::default())
        .await?
        .ok_or("expected hook history")?;
    assert!(!all.truncated && !all.reset);
    let total = all.events.len();
    let last_id = all
        .events
        .iter()
        .map(|entry| entry.event.hook_event_id)
        .max()
        .ok_or("expected events")?;
    let cursor = |instance_id, hook_event_id| {
        Some(HookEventCursor {
            instance_id,
            hook_event_id,
        })
    };
    let here = all.instance_id;
    // (case, query, events, truncated, reset)
    let cases = [
        ("row limit", Some(1), false, None, 1, true, false),
        ("approvals only", None, true, None, total - 2, false, false),
        (
            "after an id",
            None,
            false,
            cursor(here, last_id - 1),
            1,
            false,
            false,
        ),
        (
            "after an id that is gone",
            None,
            false,
            cursor(here, last_id + 100),
            total,
            false,
            true,
        ),
        (
            "after an id of another daemon",
            None,
            false,
            cursor(here ^ 1, last_id),
            total,
            false,
            true,
        ),
    ];
    for (case, limit, approvals_only, after, events, truncated, reset) in cases {
        let query = HookHistoryQuery {
            limit,
            approvals_only,
            after,
        };
        let history = observer
            .list_hook_history(query)
            .await?
            .ok_or("expected hook history")?;
        assert_eq!(
            (history.events.len(), history.truncated, history.reset),
            (events, truncated, reset),
            "case {case}"
        );
    }

    let timeline = observer.list_timeline(None, 50).await?;
    assert!(timeline.len() >= 4);
    for ev in &timeline {
        assert!(!ev.summary.contains(&aws_left));
        assert!(!ev.summary.contains(aws_right));
        assert!(!ev.summary.contains('\u{200B}'));
        assert!(!ev.summary.contains('\u{00AD}'));
        assert!(!ev.summary.contains('\x1b'));
    }

    observer.shutdown().await?;
    drop(observer);
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .map_err(|_| "timed out waiting for server shutdown")???;

    let store = Store::open(&db_path)?;
    for (label, approval_id, expects_critical) in persisted_hook_cases {
        let row = store
            .get_approval(approval_id.0)?
            .ok_or_else(|| format!("case {label}: missing persisted approval row"))?;
        if expects_critical {
            assert_eq!(row.risk_level, StoreApprovalRiskLevel::Critical);
        }
        assert_eq!(row.summary, format!("Bash: {NOT_KEPT}"), "case {label}");
        assert_eq!(row.redacted_command, NOT_KEPT, "case {label}");
        assert_eq!(row.reason, NOT_KEPT, "case {label}");
    }

    Ok(())
}

async fn read_reply_for_req(
    stream: &mut IpcStream,
    expected_req_id: u64,
    timeout: Duration,
) -> Result<DaemonMessage, Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!("timed out waiting for IPC reply req_id={expected_req_id}").into());
        }
        let frame = tokio::time::timeout(remaining, read_framed::<_, DaemonMessage>(stream))
            .await
            .map_err(|_| format!("timed out waiting for IPC reply req_id={expected_req_id}"))??;
        let Some((_lane, env)) = frame else {
            return Err(
                format!("IPC stream closed before reply req_id={expected_req_id} arrived").into(),
            );
        };
        if env.req_id == expected_req_id {
            return Ok(env.payload);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multiplexed_submit_approval_and_split_frame_cancel_safety() -> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("mux")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));

    let server =
        DaemonServer::bind(DaemonConfig::new(endpoint.clone(), StoreConfig::InMemory)).await?;
    let (_tx, rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(rx).await });

    // 1. Multiplex SubmitApproval + Ping + ListPendingAsks + ResolveApproval on ONE connection.
    let mut mux_client = DaemonClient::connect(&endpoint).await?;
    let mut mux_events = mux_client
        .take_events()
        .ok_or("expected DaemonEventStream from mux client")?;
    let mux = Arc::new(mux_client);

    let digest_1 = compute_payload_sha256(b"multiplexed-same-conn-approval");
    let mux_for_submit = Arc::clone(&mux);
    let submit_task = tokio::spawn(async move {
        mux_for_submit
            .submit_approval(SubmitApprovalRequest {
                pane_id: None,
                agent_kind: "claude".to_owned(),
                hook_event: "PermissionRequest".to_owned(),
                summary: "Same-connection multiplexed approval".to_owned(),
                redacted_command: "git status".to_owned(),
                payload_sha256: digest_1,
                risk_level: ApprovalRiskLevel::Normal,
                reason: "mux test".to_owned(),
                timeout_ms: 30_000,
            })
            .await
    });

    let req1 = wait_for_approval_request(&mut mux_events, Duration::from_secs(10)).await?;
    let _ = mux.ping().await?;
    let asks = mux.list_pending_asks().await?;
    assert!(
        asks.iter()
            .any(|ask| ask.approval_id == Some(req1.approval_id)),
        "expected in-flight SubmitApproval to be visible over the same connection"
    );
    let ack1 = mux
        .resolve_approval_as_person(req1.approval_id, digest_1, ApprovalDecision::Approve, None)
        .await?;
    assert!(ack1.applied);

    let outcome1 = tokio::time::timeout(Duration::from_secs(10), submit_task)
        .await
        .map_err(|_| "timed out awaiting same-connection SubmitApproval")???;
    assert_eq!(outcome1.approval_id, req1.approval_id);
    assert_eq!(outcome1.outcome, ApprovalOutcome::Approved);
    let _ = mux.ping().await?;

    // 2. Deterministic cancel-safety proof: write a partial 2-byte frame header on a connection
    //    that has an active `SubmitApproval`, resolve that `SubmitApproval` so
    //    `pending_submits.join_next()` wakes while `read_framed` is mid-frame, then send the
    //    remaining frame bytes and assert the server decodes `Ping -> Pong` intact.
    let mut raw = connect_endpoint(&endpoint).await?;
    let digest_2 = compute_payload_sha256(b"split-frame-cancel-safety");
    let submit_msg = ClientMessage::SubmitApproval(SubmitApprovalRequest {
        pane_id: None,
        agent_kind: "claude".to_owned(),
        hook_event: "PermissionRequest".to_owned(),
        summary: "Cancel-safety approval".to_owned(),
        redacted_command: "echo split-frame".to_owned(),
        payload_sha256: digest_2,
        risk_level: ApprovalRiskLevel::Normal,
        reason: "split frame test".to_owned(),
        timeout_ms: 30_000,
    });
    write_framed(
        &mut raw,
        submit_msg.default_lane(),
        &Envelope::new(10, submit_msg),
    )
    .await?;

    let req2 = wait_for_approval_request(&mut mux_events, Duration::from_secs(10)).await?;

    let ping_frame = encode_frame(
        ClientMessage::Ping.default_lane(),
        &Envelope::new(11, ClientMessage::Ping),
    )?;
    let (head, tail) = ping_frame
        .split_at_checked(2)
        .ok_or("encoded Ping frame unexpectedly shorter than 2 bytes")?;
    raw.write_all(head).await?;
    raw.flush().await?;

    let ack2 = mux
        .resolve_approval_as_person(req2.approval_id, digest_2, ApprovalDecision::Approve, None)
        .await?;
    assert!(ack2.applied);

    let submit_reply = read_reply_for_req(&mut raw, 10, Duration::from_secs(10)).await?;
    assert!(
        matches!(
            submit_reply,
            DaemonMessage::ApprovalSubmissionOutcome {
                approval_id,
                outcome: ApprovalOutcome::Approved,
                ..
            } if approval_id == req2.approval_id
        ),
        "expected Approved outcome for req_id=10, got {submit_reply:?}"
    );

    raw.write_all(tail).await?;
    raw.flush().await?;

    let ping_reply = read_reply_for_req(&mut raw, 11, Duration::from_secs(10)).await?;
    assert!(
        matches!(ping_reply, DaemonMessage::Pong { .. }),
        "expected Pong after split frame across pending_submits.join_next(), got {ping_reply:?}"
    );

    drop(raw);
    mux.shutdown().await?;
    drop(mux);
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .map_err(|_| "timed out waiting for server shutdown")???;

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_endpoint_owner_touches_the_store() -> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("own")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");
    let config = DaemonConfig::new(endpoint.clone(), StoreConfig::Path(db_path.clone()));

    // A store that fails to open (the path is a directory) must release the endpoint. The
    // directory is nested because the store hardens the parent of its database path.
    let not_a_file = tmp.path().join("broken").join("state.db");
    fs::create_dir_all(&not_a_file)?;
    let broken_store = StoreConfig::Path(not_a_file);
    let failed = DaemonServer::bind(DaemonConfig::new(endpoint.clone(), broken_store)).await;
    assert!(
        matches!(failed, Err(DaemonError::Store(_))),
        "expected a store error, got {failed:?}"
    );
    #[cfg(unix)]
    if let Some(sock_path) = endpoint.unix_path() {
        assert!(!sock_path.exists(), "failed start left a stale socket");
    }

    let server = DaemonServer::bind(config.clone()).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });

    let (client, mut events) = connect_observer(&endpoint).await?;
    let digest = compute_payload_sha256(b"pending-across-duplicate-start");
    let submitter = DaemonClient::connect(&endpoint).await?;
    let submit_task = tokio::spawn(async move {
        submitter
            .submit_approval(SubmitApprovalRequest {
                pane_id: None,
                agent_kind: "claude".to_owned(),
                hook_event: "PermissionRequest".to_owned(),
                summary: "Pending approval".to_owned(),
                redacted_command: "echo pending".to_owned(),
                payload_sha256: digest,
                risk_level: ApprovalRiskLevel::Normal,
                reason: "pending".to_owned(),
                timeout_ms: 30_000,
            })
            .await
    });
    let request = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;

    let duplicate = DaemonServer::bind(config.clone()).await;
    assert!(
        matches!(duplicate, Err(DaemonError::AlreadyRunning(_))),
        "expected AlreadyRunning, got {duplicate:?}"
    );
    let other_endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("o.sock"));
    let same_db = DaemonServer::bind(DaemonConfig::new(
        other_endpoint,
        StoreConfig::Path(db_path),
    ))
    .await;
    assert!(
        matches!(same_db, Err(DaemonError::DatabaseInUse(_))),
        "expected DatabaseInUse, got {same_db:?}"
    );
    // Ownership must not depend on the socket file: a racing starter can see it missing or stale.
    #[cfg(unix)]
    if let Some(sock_path) = endpoint.unix_path() {
        fs::remove_file(sock_path)?;
        let racing = DaemonServer::bind(config).await;
        assert!(
            matches!(racing, Err(DaemonError::AlreadyRunning(_))),
            "expected AlreadyRunning without a socket file, got {racing:?}"
        );
    }

    let ack = client
        .resolve_approval_as_person(request.approval_id, digest, ApprovalDecision::Approve, None)
        .await?;
    assert!(
        ack.applied,
        "duplicate start superseded the pending approval"
    );
    let outcome = tokio::time::timeout(Duration::from_secs(10), submit_task)
        .await
        .map_err(|_| "timed out awaiting submit")???;
    assert_eq!(outcome.outcome, ApprovalOutcome::Approved);

    client.shutdown().await?;
    drop(client);
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .map_err(|_| "timed out waiting for daemon shutdown")???;
    Ok(())
}

async fn poll_asks(
    client: &DaemonClient,
    done: impl Fn(&[PendingAskSummary]) -> bool,
) -> Result<Vec<PendingAskSummary>, Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let asks = client.list_pending_asks().await?;
        if done(&asks) {
            return Ok(asks);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("pending asks never settled: {asks:?}").into());
        }
        tokio::task::yield_now().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pack_watch_file_raises_an_ask_and_a_broken_pack_stays_isolated()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("pck")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let packs_dir = tmp.path().join("packs");
    let ws_dir = tmp.path().join("ws");
    fs::create_dir_all(&packs_dir)?;
    fs::create_dir_all(ws_dir.join("notes"))?;
    fs::write(packs_dir.join("broken.toml"), "[pack")?;
    fs::write(
        packs_dir.join("good.toml"),
        "[pack]\nid = \"good\"\nname = \"Good\"\nversion = \"1\"\n\
         [[watch_files]]\nkind = \"decisions\"\npath = \"notes/open.md\"\n\
         [agent_caps]\nday_limit = 3\n",
    )?;
    let decisions = ws_dir.join("notes").join("open.md");
    fs::write(&decisions, "- Ship it? | yes / no | yes\n")?;

    let mut config = DaemonConfig::new(endpoint.clone(), StoreConfig::InMemory);
    config.workspace_roots = vec![ws_dir];
    config.packs_dir = Some(packs_dir);
    config.pack_scan_interval = Duration::ZERO;

    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });
    let client = DaemonClient::connect(&endpoint).await?;

    // Packs are scanned in the background, so a change shows up a poll or so later.
    let raised =
        |asks: &[PendingAskSummary]| asks.iter().any(|ask| ask.title.starts_with("[pack "));
    let cleared = |asks: &[PendingAskSummary]| !raised(asks);
    let mut asks = poll_asks(&client, raised).await?;
    // The broken pack file is said in the list too.
    assert_eq!(asks.len(), 2, "expected one notice and one ask: {asks:?}");
    asks.retain(|ask| ask.title.starts_with("[pack "));
    assert_eq!(asks[0].source, PendingAskSource::DecisionFile);
    assert_eq!(asks[0].priority, PendingAskPriority::P3Decision);
    assert_eq!(asks[0].approval_id, None);
    assert_eq!(asks[0].title, "[pack good] Ship it?");

    let packs = client.list_packs().await?;
    let statuses: Vec<_> = packs
        .iter()
        .map(|pack| (pack.file_name.as_str(), pack.status, pack.day_limit))
        .collect();
    assert_eq!(
        statuses,
        [
            ("broken.toml", PackStatus::Invalid, None),
            ("good.toml", PackStatus::Loaded, Some(3)),
        ]
    );

    fs::write(&decisions, "- [x] Ship it? | yes / no | yes\n")?;
    poll_asks(&client, cleared).await?;
    fs::write(&decisions, "- Ship it? | yes / no | yes\n")?;
    poll_asks(&client, raised).await?;
    fs::remove_file(&decisions)?;
    poll_asks(&client, cleared).await?;

    client.shutdown().await?;
    drop(client);
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .map_err(|_| "timed out waiting for server shutdown")???;
    Ok(())
}

/// Real processes: the OS lineage must lead from a session nested in a pane to that pane.
#[cfg(unix)]
#[tokio::test]
async fn mthop_sessions_are_placed_in_their_pane() -> Result<(), Box<dyn Error>> {
    use termoth_protocol::MthopPeerLocation;

    let tmp = TempDirGuard::new("peer-pane")?;
    let mthop_db_path = tmp.path().join("bus.db");
    let pid_file = tmp.path().join("nested.pid");
    let endpoint = IpcEndpoint::from_path(tmp.path().join("d.sock"));
    let mut config = DaemonConfig::new(
        endpoint.clone(),
        StoreConfig::Path(tmp.path().join("state.db")),
    );
    config.mthop_db_path = Some(mthop_db_path.clone());

    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });
    let client = DaemonClient::connect(&endpoint).await?;

    let mut request = interactive_shell_request();
    request.args = vec![
        "-c".to_owned(),
        // A shell between the pane's shell and the process; renamed so the pid reads whole.
        "sh -c 'sleep 60 & echo $! > \"$0.tmp\"; mv \"$0.tmp\" \"$0\"; wait' \"$0\"; :".to_owned(),
        pid_file.to_string_lossy().into_owned(),
    ];
    let pane_id = client.spawn_pane(request, None).await?;
    let nested_pid = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(pid) = fs::read_to_string(&pid_file) {
                return pid.trim().parse::<i64>();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;

    // Both long names are cut to the same displayed text.
    let long = "n".repeat(2_000);
    let used_at = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
    {
        let conn = Connection::open(&mthop_db_path)?;
        conn.execute_batch(MTHOP_V5_DDL)?;
        for (name, pid) in [
            (format!("{long}-inside"), nested_pid),
            (format!("{long}-outside"), i64::from(std::process::id())),
            ("z-closed".to_owned(), 0),
        ] {
            conn.execute(
                "INSERT INTO sessions (name, account, cwd, pid, used_at) VALUES (?1, 'a', '/w', ?2, ?3)",
                rusqlite::params![name, pid, used_at],
            )?;
        }
    }

    let located = client
        .list_mthop_peer_locations()
        .await?
        .ok_or("expected a daemon that answers")?;
    let locations: Vec<MthopPeerLocation> = located.iter().map(|p| p.location).collect();
    assert_eq!(
        locations,
        vec![
            MthopPeerLocation::InPane(pane_id),
            MthopPeerLocation::Outside,
            MthopPeerLocation::Closed,
        ]
    );
    assert_eq!(located[0].peer.name, located[1].peer.name);
    assert_ne!(located[0].key, located[1].key);

    client.shutdown().await?;
    drop(client);
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .map_err(|_| "timed out waiting for server shutdown")???;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_with_a_locked_database_is_bounded_and_refuses_every_ask()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("lock")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");
    let exit_file = tmp.path().join("exit");
    let config = DaemonConfig::new(endpoint.clone(), StoreConfig::Path(db_path.clone()));

    let server = DaemonServer::bind(config.clone()).await?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });
    let (observer, mut events) = connect_observer(&endpoint).await?;

    // Some asks belong to a pane that exits just before the shutdown, which must not wait for
    // it. The pane's script needs a Unix shell.
    let pane_id = if cfg!(unix) {
        let mut shell = interactive_shell_request();
        shell.args = vec![
            "-c".to_owned(),
            "while [ ! -e \"$0\" ]; do sleep 0.02; done".to_owned(),
            exit_file.to_string_lossy().into_owned(),
        ];
        Some(observer.spawn_pane(shell, None).await?)
    } else {
        None
    };
    let panes = match pane_id {
        Some(_) => vec![pane_id, pane_id, pane_id, pane_id, None, None],
        None => vec![None; 4],
    };

    let mut submits = Vec::new();
    let mut approval_ids = Vec::new();
    for (pane_id, n) in panes.into_iter().zip(1_u8..) {
        let submitter = DaemonClient::connect(&endpoint).await?;
        submits.push(tokio::spawn(async move {
            submitter
                .submit_approval(SubmitApprovalRequest {
                    pane_id,
                    agent_kind: "claude".to_owned(),
                    hook_event: "PermissionRequest".to_owned(),
                    summary: "Locked shutdown".to_owned(),
                    redacted_command: "echo locked".to_owned(),
                    payload_sha256: [n; 32],
                    risk_level: ApprovalRiskLevel::Normal,
                    reason: "locked".to_owned(),
                    timeout_ms: 120_000,
                })
                .await
        }));
        let request = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
        approval_ids.push(request.approval_id);
    }

    let lock = Connection::open(&db_path)?;
    lock.execute_batch("BEGIN IMMEDIATE")?;
    if pane_id.is_some() {
        fs::write(&exit_file, "")?;
        // Claimed asks are no longer listed: the daemon is now saving those of the exited pane.
        tokio::time::timeout(Duration::from_secs(10), async {
            while observer
                .list_pending_asks()
                .await?
                .iter()
                .any(|ask| ask.approval_id.is_some() && ask.pane_id.is_some())
            {
                tokio::task::yield_now().await;
            }
            Ok::<_, Box<dyn Error>>(())
        })
        .await??;
    }
    shutdown_tx.send(()).map_err(|()| "daemon already gone")?;

    // One busy wait per ask would take over 20 s.
    tokio::time::timeout(Duration::from_secs(15), server_task).await???;
    for submit in submits {
        let reply = tokio::time::timeout(Duration::from_secs(1), submit).await???;
        assert_eq!(reply.outcome, ApprovalOutcome::Superseded);
    }
    lock.execute_batch("ROLLBACK")?;

    // The next start leaves none of them to decide. The old store may still be finishing a write
    // it had queued, and it owns the database until then.
    let server = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match DaemonServer::bind(config.clone()).await {
                Err(DaemonError::DatabaseInUse(_)) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                bound => break bound,
            }
        }
    })
    .await??;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });
    let (client, _events) = connect_observer(&endpoint).await?;
    let asks = client.list_pending_asks().await?;
    assert!(asks.iter().all(|ask| ask.approval_id.is_none()), "{asks:?}");
    shutdown_tx.send(()).map_err(|()| "daemon already gone")?;
    tokio::time::timeout(Duration::from_secs(15), server_task).await???;

    let store = Store::open(&db_path)?;
    for approval_id in approval_ids {
        let record = store.get_approval(approval_id.0)?.ok_or("ask not stored")?;
        assert_eq!(record.outcome, Some(StoreApprovalOutcome::Superseded));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_outliving_its_requester_is_recorded_once_as_not_delivered()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDirGuard::new("late")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let db_path = tmp.path().join("db").join("state.db");
    let config = DaemonConfig::new(endpoint.clone(), StoreConfig::Path(db_path.clone()));

    let server = DaemonServer::bind(config).await?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });
    let (observer, mut events) = connect_observer(&endpoint).await?;

    let mut requester = connect_endpoint(&endpoint).await?;
    let submit = ClientMessage::SubmitApproval(SubmitApprovalRequest {
        pane_id: None,
        agent_kind: "claude".to_owned(),
        hook_event: "PermissionRequest".to_owned(),
        summary: "Late approval".to_owned(),
        redacted_command: "echo late".to_owned(),
        payload_sha256: [1; 32],
        risk_level: ApprovalRiskLevel::Normal,
        reason: "late".to_owned(),
        timeout_ms: 120_000,
    });
    write_framed(
        &mut requester,
        submit.default_lane(),
        &Envelope::new(10, submit),
    )
    .await?;
    let request = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;

    // The approval's write waits on the lock, and its requester leaves meanwhile.
    let lock = Connection::open(&db_path)?;
    lock.execute_batch("BEGIN IMMEDIATE")?;
    // The approving connection waits for the write, so another one watches.
    let watcher = DaemonClient::connect(&endpoint).await?;
    let approve = tokio::spawn(async move {
        observer
            .resolve_approval_as_person(
                request.approval_id,
                request.payload_sha256,
                ApprovalDecision::Approve,
                None,
            )
            .await
    });
    // A claimed ask is no longer listed: the decision is now being saved.
    tokio::time::timeout(Duration::from_secs(10), async {
        while watcher
            .list_pending_asks()
            .await?
            .iter()
            .any(|ask| ask.approval_id == Some(request.approval_id))
        {
            tokio::task::yield_now().await;
        }
        Ok::<_, Box<dyn Error>>(())
    })
    .await??;
    // A frame the daemon cannot read makes it give the connection up, which can still be read.
    requester.write_all(&[0; FRAME_HEADER_LEN]).await?;
    requester.flush().await?;
    let reply = read_reply_for_req(&mut requester, 10, Duration::from_secs(10)).await?;
    assert!(
        matches!(
            reply,
            DaemonMessage::ApprovalSubmissionOutcome {
                outcome: ApprovalOutcome::TimedOut,
                ..
            }
        ),
        "{reply:?}"
    );
    lock.execute_batch("ROLLBACK")?;
    let approved = tokio::time::timeout(Duration::from_secs(10), approve).await??;
    assert!(
        matches!(&approved, Err(DaemonError::Remote { code, .. }) if code == "approval_not_applied"),
        "{approved:?}"
    );

    drop((requester, watcher));
    shutdown_tx.send(()).map_err(|()| "daemon already gone")?;
    tokio::time::timeout(Duration::from_secs(15), server_task).await???;
    let not_delivered = TimelineBody::NotDelivered.to_string();
    let recorded = Store::open(&db_path)?
        .list_timeline_events(None, 100)?
        .into_iter()
        .filter(|event| event.body == not_delivered)
        .count();
    assert_eq!(recorded, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_approval_level_decides_who_may_approve_and_keeps_who_did() -> Result<(), Box<dyn Error>>
{
    let tmp = TempDirGuard::new("lvl")?;
    let endpoint = IpcEndpoint::from_path(tmp.path().join("r").join("d.sock"));
    let config = DaemonConfig::new(endpoint.clone(), StoreConfig::InMemory);
    let server = DaemonServer::bind(config).await?;
    let (_shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let _server_task = tokio::spawn(async move { server.serve_until(shutdown_rx).await });
    let (client, mut events) = connect_observer(&endpoint).await?;

    // A folder of its own: only the Unix daemon creates the one of the socket.
    let project = tmp.path().join("work");
    fs::create_dir_all(&project)?;
    let project = project.to_string_lossy().into_owned();
    let run = |agent: HookAgent, payload: serde_json::Value| {
        let stdin = payload.to_string().into_bytes();
        let mut opts = HookRunOptions::new(agent);
        opts.endpoint = Some(endpoint.clone());
        opts.timeout_ms = 30_000;
        tokio::spawn(async move { execute_hook_bytes(&stdin, &opts).await })
    };
    let ask = |command: &str| {
        run(
            HookAgent::Claude,
            json!({
                "cwd": project,
                "hook_event_name": "PermissionRequest",
                "tool_name": "Bash",
                "tool_input": { "command": command }
            }),
        )
    };

    // Before the app has said a level, even a harmless command waits for it.
    let first = ask("ls");
    let req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
    let refused = client
        .resolve_approval(
            req.approval_id,
            req.payload_sha256,
            ApprovalDecision::Approve,
            None,
        )
        .await;
    assert!(
        matches!(refused, Err(DaemonError::Remote { ref code, .. }) if code == "approval_refused"),
        "{refused:?}"
    );
    client
        .resolve_approval_as_person(
            req.approval_id,
            req.payload_sha256,
            ApprovalDecision::Approve,
            None,
        )
        .await?;
    assert!(first.await?.contains("allow"));

    assert!(client.set_approval_level(ApprovalLevel::RiskyOnly).await?);
    let harmless = tokio::time::timeout(Duration::from_secs(10), ask("ls")).await??;
    assert!(harmless.contains("allow"), "{harmless}");

    let second = ask("rm notes.txt");
    let req = loop {
        let req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
        if req.redacted_command.contains("rm") {
            break req;
        }
    };
    // From this very process, outside every terminal: no proof it is another agent.
    let own = client
        .resolve_approval(
            req.approval_id,
            req.payload_sha256,
            ApprovalDecision::Approve,
            None,
        )
        .await;
    assert!(
        matches!(own, Err(DaemonError::Remote { ref code, .. }) if code == "approval_refused"),
        "{own:?}"
    );
    client
        .resolve_approval_as_person(
            req.approval_id,
            req.payload_sha256,
            ApprovalDecision::Approve,
            None,
        )
        .await?;
    assert!(second.await?.contains("allow"));

    let decided: Vec<ApprovalDecider> = client
        .approval_decisions(10)
        .await?
        .iter()
        .map(|record| record.decider)
        .collect();
    assert_eq!(
        decided,
        [
            ApprovalDecider::Person,
            ApprovalDecider::ReadOnlyCommand,
            ApprovalDecider::Person
        ]
    );

    // The agent is told that a command line refused it, not that the person did.
    let third = ask("rm other.txt");
    let req = loop {
        let req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
        if req.redacted_command.contains("other") {
            break req;
        }
    };
    client
        .resolve_approval(
            req.approval_id,
            req.payload_sha256,
            ApprovalDecision::Deny,
            None,
        )
        .await?;
    let refusal = third.await?;
    assert!(refusal.contains("Denied in Termoth by:"), "{refusal}");

    // An app of before the levels answers the same way, and is not called a command line.
    let fourth = ask("rm old.txt");
    let req = loop {
        let req = wait_for_approval_request(&mut events, Duration::from_secs(10)).await?;
        if req.redacted_command.contains("old.txt") {
            break req;
        }
    };
    let mut old = connect_endpoint(&endpoint).await?;
    let message = ClientMessage::ResolveApproval {
        approval_id: req.approval_id,
        expected_payload_sha256: req.payload_sha256,
        decision: ApprovalDecision::Deny,
    };
    let lane = message.default_lane();
    let mut envelope = Envelope::new(1, message);
    envelope.proto_minor = APPROVAL_POLICY_MIN_MINOR - 1;
    write_framed(&mut old, lane, &envelope).await?;
    read_reply_for_req(&mut old, 1, Duration::from_secs(10)).await?;
    let refusal = fourth.await?;
    assert!(refusal.contains("could not identify"), "{refusal}");

    // Antigravity names its tool inside `toolCall`.
    assert!(client.set_approval_level(ApprovalLevel::Full).await?);
    let agy = run(
        HookAgent::Agy,
        json!({
            "conversationId": "c", "stepIdx": 1, "modelName": "m",
            "workspacePaths": [project], "transcriptPath": "/t",
            "artifactDirectoryPath": "/a",
            "toolCall": { "id": "1", "name": "run_command", "args": {
                "CommandLine": "rm notes.txt", "Cwd": project,
                "WaitMsBeforeAsync": 500, "toolAction": "Removing", "toolSummary": "rm"
            } }
        }),
    );
    let agy = tokio::time::timeout(Duration::from_secs(10), agy).await??;
    assert!(agy.contains("allow"), "{agy}");

    // Every client is told the level, also one that never sets it.
    let (late, mut late_events) = connect_observer(&endpoint).await?;
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), late_events.recv()).await?;
        if let Some(DaemonEvent::ApprovalLevelChanged(level)) = event {
            assert_eq!(level, ApprovalLevel::Full);
            break;
        }
    }
    assert_eq!(
        late.approval_level_in_force().get(),
        Some(ApprovalLevel::Full)
    );
    assert!(client.set_approval_level(ApprovalLevel::AskMe).await?);
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), late_events.recv()).await?;
        if let Some(DaemonEvent::ApprovalLevelChanged(ApprovalLevel::AskMe)) = event {
            break;
        }
    }
    assert_eq!(
        late.approval_level_in_force().get(),
        Some(ApprovalLevel::AskMe)
    );
    Ok(())
}
