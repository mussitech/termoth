use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use termoth_protocol::{
    ApprovalDecision, ApprovalId, ApprovalOutcome, ApprovalRiskLevel, MAX_APPROVAL_TIMEOUT_MS,
    MAX_TIMELINE_EVENTS, PaneId, PendingAskPriority, SubmitApprovalRequest, TimelineActor,
    TimelineDiffOrigin,
};
use termoth_redact::{Redactor, RiskClassifier};
use termoth_timeline::{
    ApprovalBrokerState, ApprovalState, CasRejectReason, JsonlTailer, RawTimelineDiff,
    RawTimelineEvent, TailDiagnostic, TailLine, TailerConfig, TimelineError, TimelineEvent,
    TimelineEventKind, TimelineRing, compute_payload_sha256, decode_payload_sha256_hex,
    encode_payload_sha256_hex, redact_event_text,
};

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let seq = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("termoth-timeline-{label}-{pid}-{seq}"));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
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

fn sample_submit_request(
    pane_id: Option<PaneId>,
    command: &str,
    payload: &[u8],
    risk_level: ApprovalRiskLevel,
    timeout_ms: u64,
) -> SubmitApprovalRequest {
    SubmitApprovalRequest {
        pane_id,
        agent_kind: "claude".to_owned(),
        hook_event: "PreToolUse".to_owned(),
        summary: "Run shell command".to_owned(),
        redacted_command: command.to_owned(),
        payload_sha256: compute_payload_sha256(payload),
        risk_level,
        reason: "requested by agent".to_owned(),
        timeout_ms,
    }
}

#[test]
fn cas_approval_fsm_race_matrix_and_risk_escalation() -> Result<(), Box<dyn std::error::Error>> {
    let mut broker = ApprovalBrokerState::new()?;

    // 1. Submit benign approval and verify wrong digest is rejected without resolving.
    let payload_1 = br#"{"tool":"bash","cmd":"cargo check"}"#;
    let digest_1 = compute_payload_sha256(payload_1);
    let req_1 = sample_submit_request(
        Some(PaneId(1)),
        "cargo check",
        payload_1,
        ApprovalRiskLevel::Normal,
        10_000,
    );
    let (id_1, wire_1) = broker.submit(&req_1, 1_000)?;
    assert_eq!(id_1, ApprovalId(1));
    assert_eq!(wire_1.risk_level, ApprovalRiskLevel::Normal);
    assert_eq!(broker.pending_count(), 1);

    let mut wrong_digest = digest_1;
    wrong_digest[0] ^= 0x01;
    assert_eq!(
        broker.resolve(id_1, wrong_digest, ApprovalDecision::Approve, None, 1_500),
        Err(CasRejectReason::DigestMismatch)
    );
    assert_eq!(broker.pending_count(), 1);
    assert_eq!(
        broker.get(id_1).map(|entry| &entry.state),
        Some(&ApprovalState::Pending)
    );

    // 2. Valid CAS approve succeeds and clears pending asks.
    let res_1 = broker
        .resolve(
            id_1,
            digest_1,
            ApprovalDecision::Approve,
            Some("user approved".to_owned()),
            1_600,
        )
        .map_err(|err| format!("expected approve to succeed: {err}"))?;
    assert_eq!(res_1.outcome, ApprovalOutcome::Approved);
    assert_eq!(broker.pending_count(), 0);
    assert!(broker.pending_asks().is_empty());

    // 3. Double-click race: subsequent resolve NEVER overwrites or re-applies.
    assert_eq!(
        broker.resolve(id_1, digest_1, ApprovalDecision::Deny, None, 1_601),
        Err(CasRejectReason::AlreadyResolved(ApprovalOutcome::Approved))
    );
    assert_eq!(
        broker.resolve(id_1, wrong_digest, ApprovalDecision::Approve, None, 1_602),
        Err(CasRejectReason::AlreadyResolved(ApprovalOutcome::Approved))
    );

    // 4. Valid CAS deny and subsequent race rejection.
    let payload_2 = br#"{"tool":"bash","cmd":"git clean -fd"}"#;
    let digest_2 = compute_payload_sha256(payload_2);
    let (id_2, _) = broker.submit(
        &sample_submit_request(
            Some(PaneId(2)),
            "git clean -fd",
            payload_2,
            ApprovalRiskLevel::Elevated,
            10_000,
        ),
        2_000,
    )?;
    let res_2 = broker
        .resolve(id_2, digest_2, ApprovalDecision::Deny, None, 2_100)
        .map_err(|err| format!("expected deny to succeed: {err}"))?;
    assert_eq!(res_2.outcome, ApprovalOutcome::Denied);
    assert_eq!(
        broker.resolve(id_2, digest_2, ApprovalDecision::Approve, None, 2_101),
        Err(CasRejectReason::AlreadyResolved(ApprovalOutcome::Denied))
    );

    // 5. Manual PTY response -> Superseded; late UI click gets AlreadyResolved(Superseded).
    let payload_3 = br#"{"tool":"bash","cmd":"npm test"}"#;
    let digest_3 = compute_payload_sha256(payload_3);
    let (id_3, _) = broker.submit(
        &sample_submit_request(
            Some(PaneId(7)),
            "npm test",
            payload_3,
            ApprovalRiskLevel::Normal,
            10_000,
        ),
        3_000,
    )?;
    let payload_4 = br#"{"tool":"bash","cmd":"cargo fmt"}"#;
    let (id_4, _) = broker.submit(
        &sample_submit_request(
            Some(PaneId(8)),
            "cargo fmt",
            payload_4,
            ApprovalRiskLevel::Normal,
            10_000,
        ),
        3_050,
    )?;

    let superseded = broker.supersede_for_pane(PaneId(7), 3_100);
    assert_eq!(superseded, vec![(id_3, ApprovalOutcome::Superseded)]);
    assert_eq!(broker.pending_count(), 1);
    assert_eq!(
        broker.resolve(id_3, digest_3, ApprovalDecision::Approve, None, 3_150),
        Err(CasRejectReason::AlreadyResolved(
            ApprovalOutcome::Superseded
        ))
    );
    let direct_superseded = broker
        .supersede(id_4, Some("answered in terminal".to_owned()), 3_200)
        .ok_or("expected id_4 supersede to transition")?;
    assert_eq!(direct_superseded.outcome, ApprovalOutcome::Superseded);
    assert_eq!(broker.pending_count(), 0);

    // 6. Deadline expiry -> TimedOut; late approve is rejected with Expired (never approved).
    let payload_5 = br#"{"tool":"bash","cmd":"ls -la"}"#;
    let digest_5 = compute_payload_sha256(payload_5);
    let (id_5, _) = broker.submit(
        &sample_submit_request(
            Some(PaneId(9)),
            "ls -la",
            payload_5,
            ApprovalRiskLevel::Normal,
            1_000,
        ),
        5_000,
    )?;
    assert_eq!(
        broker.resolve(id_5, digest_5, ApprovalDecision::Approve, None, 6_000),
        Err(CasRejectReason::Expired)
    );
    assert_eq!(broker.pending_count(), 0);
    assert_eq!(
        broker.resolve(id_5, digest_5, ApprovalDecision::Approve, None, 6_001),
        Err(CasRejectReason::AlreadyResolved(ApprovalOutcome::TimedOut))
    );

    // Sweep expired transitions only elapsed deadlines and leaves future approvals pending.
    let payload_6 = br#"{"tool":"bash","cmd":"echo short"}"#;
    let (id_6, _) = broker.submit(
        &sample_submit_request(
            Some(PaneId(10)),
            "echo short",
            payload_6,
            ApprovalRiskLevel::Normal,
            500,
        ),
        6_000,
    )?;
    let payload_7 = br#"{"tool":"bash","cmd":"echo long"}"#;
    let (id_7, _) = broker.submit(
        &sample_submit_request(
            Some(PaneId(10)),
            "echo long",
            payload_7,
            ApprovalRiskLevel::Normal,
            5_000,
        ),
        6_000,
    )?;
    let expired = broker.sweep_expired(6_500);
    assert_eq!(expired, vec![(id_6, ApprovalOutcome::TimedOut)]);
    assert_eq!(broker.pending_count(), 1);
    assert_eq!(
        broker.resolve(
            id_6,
            compute_payload_sha256(payload_6),
            ApprovalDecision::Approve,
            None,
            6_501
        ),
        Err(CasRejectReason::AlreadyResolved(ApprovalOutcome::TimedOut))
    );

    // 7. Risk escalation: caller passing Normal for `rm -rf /` is escalated to Critical + P0Critical.
    let payload_critical = br#"{"tool":"bash","cmd":"rm -rf /"}"#;
    let (id_critical, wire_critical) = broker.submit(
        &sample_submit_request(
            Some(PaneId(11)),
            "rm -rf /",
            payload_critical,
            ApprovalRiskLevel::Normal,
            10_000,
        ),
        7_000,
    )?;
    assert_eq!(wire_critical.risk_level, ApprovalRiskLevel::Critical);
    assert!(!wire_critical.reason.is_empty());

    let asks = broker.pending_asks();
    assert_eq!(asks.len(), 2);
    // P0Critical must sort ahead of older P1Approval ask.
    assert_eq!(asks[0].approval_id, Some(id_critical));
    assert_eq!(asks[0].priority, PendingAskPriority::P0Critical);
    assert_eq!(asks[0].risk_level, ApprovalRiskLevel::Critical);
    assert_eq!(asks[1].approval_id, Some(id_7));
    assert_eq!(asks[1].priority, PendingAskPriority::P1Approval);

    // 8. Timeout clamping and pending capacity limit.
    let mut bounded =
        ApprovalBrokerState::with_limits(Redactor::new()?, RiskClassifier::new()?, 1, 4);
    let (zero_timeout_id, _) = bounded.submit(
        &sample_submit_request(None, "git status", b"0", ApprovalRiskLevel::Normal, 0),
        10_000,
    )?;
    let zero_entry = bounded
        .get(zero_timeout_id)
        .ok_or("missing bounded approval")?;
    assert_eq!(zero_entry.deadline_ms, 10_001);

    assert!(matches!(
        bounded.submit(
            &sample_submit_request(
                None,
                "git status",
                b"1",
                ApprovalRiskLevel::Normal,
                u64::MAX
            ),
            10_000,
        ),
        Err(TimelineError::PendingApprovalsFull { max: 1 })
    ));
    let _ = bounded.sweep_expired(10_001);
    let (max_timeout_id, _) = bounded.submit(
        &sample_submit_request(
            None,
            "git status",
            b"2",
            ApprovalRiskLevel::Normal,
            u64::MAX,
        ),
        20_000,
    )?;
    let max_entry = bounded
        .get(max_timeout_id)
        .ok_or("missing max timeout approval")?;
    assert_eq!(max_entry.deadline_ms, 20_000 + MAX_APPROVAL_TIMEOUT_MS);

    Ok(())
}

#[test]
fn jsonl_tailer_handles_appends_partials_rotation_oversized_and_symlinks()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDirGuard::new("tailer")?;
    let log_path = temp.path().join("events.jsonl");

    // 1. Missing file returns empty batch without error.
    let mut tailer = JsonlTailer::new(&log_path);
    let empty_batch = tailer.poll()?;
    assert!(empty_batch.lines.is_empty());
    assert!(!empty_batch.rotated);
    assert!(!empty_batch.has_more);
    assert_eq!(empty_batch.byte_offset, 0);

    // 2. Incremental append reads only bytes past committed byte_offset.
    fs::write(&log_path, "{\"seq\":1}\n{\"seq\":2}\r\n")?;
    let batch_1 = tailer.poll()?;
    assert!(!batch_1.rotated);
    assert_eq!(batch_1.lines.len(), 2);
    assert_eq!(batch_1.lines[0].raw, "{\"seq\":1}");
    assert_eq!(batch_1.lines[1].raw, "{\"seq\":2}");
    assert_eq!(batch_1.lines[0].parse_value()?["seq"], 1);
    assert_eq!(batch_1.lines[1].parse_value()?["seq"], 2);
    let offset_after_2 = tailer.byte_offset();
    assert_eq!(offset_after_2, 21);

    {
        let mut f = OpenOptions::new().append(true).open(&log_path)?;
        f.write_all(b"{\"seq\":3}\n")?;
    }
    let batch_2 = tailer.poll()?;
    assert!(!batch_2.rotated);
    assert_eq!(batch_2.lines.len(), 1);
    assert_eq!(batch_2.lines[0].offset, offset_after_2);
    assert_eq!(batch_2.lines[0].raw, "{\"seq\":3}");
    let offset_after_3 = tailer.byte_offset();

    // 3. Incomplete trailing line does NOT advance byte_offset until `\n` arrives.
    {
        let mut f = OpenOptions::new().append(true).open(&log_path)?;
        f.write_all(b"{\"seq\":4,\"msg\":\"hel")?;
    }
    let batch_partial = tailer.poll()?;
    assert!(batch_partial.lines.is_empty());
    assert!(!batch_partial.rotated);
    assert_eq!(tailer.byte_offset(), offset_after_3);

    {
        let mut f = OpenOptions::new().append(true).open(&log_path)?;
        f.write_all(b"lo\"}\n")?;
    }
    let batch_completed = tailer.poll()?;
    assert_eq!(batch_completed.lines.len(), 1);
    assert_eq!(batch_completed.lines[0].offset, offset_after_3);
    assert_eq!(
        batch_completed.lines[0].raw,
        "{\"seq\":4,\"msg\":\"hello\"}"
    );
    assert!(tailer.byte_offset() > offset_after_3);

    // 4. Truncation resets byte_offset to 0 and flags rotated = true.
    fs::write(&log_path, "{\"seq\":10}\n")?;
    let batch_truncated = tailer.poll()?;
    assert!(batch_truncated.rotated);
    assert_eq!(batch_truncated.lines.len(), 1);
    assert_eq!(batch_truncated.lines[0].offset, 0);
    assert_eq!(batch_truncated.lines[0].raw, "{\"seq\":10}");
    assert_eq!(tailer.byte_offset(), 11);

    // 5. Unix inode rotation detects replacement even when new file is larger than old byte_offset.
    #[cfg(unix)]
    {
        let rotated_tmp = temp.path().join("events.jsonl.new");
        fs::write(&rotated_tmp, "{\"seq\":11,\"rotated\":true}\n")?;
        fs::rename(&rotated_tmp, &log_path)?;

        let batch_rotated = tailer.poll()?;
        assert!(batch_rotated.rotated);
        assert_eq!(batch_rotated.lines.len(), 1);
        assert_eq!(batch_rotated.lines[0].offset, 0);
        assert_eq!(batch_rotated.lines[0].raw, "{\"seq\":11,\"rotated\":true}");
    }

    // 6. Oversized hostile line spanning multiple read budgets is skipped cleanly without stalling.
    let oversized_path = temp.path().join("oversized.jsonl");
    let huge_line = "x".repeat(400);
    let oversized_content = format!("{{\"ok\":1}}\n{huge_line}\n{{\"ok\":2}}\n");
    fs::write(&oversized_path, oversized_content)?;

    let mut small_tailer = JsonlTailer::with_config(
        &oversized_path,
        TailerConfig {
            max_line_bytes: 64,
            max_batch_lines: 16,
            max_read_bytes_per_poll: 96,
        },
    );
    let mut collected_lines = Vec::new();
    let mut collected_diags = Vec::new();
    for _ in 0..16 {
        let batch = small_tailer.poll()?;
        collected_lines.extend(batch.lines.into_iter().map(|line| line.raw));
        collected_diags.extend(batch.diagnostics);
        if !batch.has_more {
            break;
        }
    }
    assert_eq!(collected_lines, vec!["{\"ok\":1}", "{\"ok\":2}"]);
    assert_eq!(
        collected_diags,
        vec![TailDiagnostic::SkippedOversizedLine {
            offset: 9,
            skipped_bytes: 400,
        }]
    );

    // 7. Non-regular files (directories) and Unix symlinks are refused.
    let mut dir_tailer = JsonlTailer::new(temp.path());
    assert!(matches!(
        dir_tailer.poll(),
        Err(TimelineError::UnsafeFile { .. }) | Err(TimelineError::Io(_))
    ));

    #[cfg(unix)]
    {
        let symlink_path = temp.path().join("events-link.jsonl");
        std::os::unix::fs::symlink(&log_path, &symlink_path)?;
        let mut symlink_tailer = JsonlTailer::new(&symlink_path);
        assert!(matches!(
            symlink_tailer.poll(),
            Err(TimelineError::UnsafeFile { .. })
        ));
    }

    Ok(())
}

#[test]
fn redaction_first_ring_dedup_and_debug_safety() -> Result<(), Box<dyn std::error::Error>> {
    let redactor = Redactor::new()?;

    // Construct synthetic secrets dynamically so OSS hygiene scanners never mistake test fixtures.
    let aws_key = ["AKIA", "0123456789ABCDEF"].concat();
    let github_token = ["ghp", "_", "0123456789abcdefghij0123456789abcdef"].concat();
    let anthropic_key = ["sk-", "ant-", "api03-abcdefghijklmnopqrstuvwx"].concat();
    let bearer_secret = "opaqueBearerSecretValue777";
    let db_secret = "s3cr3tDbPass99!";

    // 1. Redaction runs BEFORE UTF-8 boundary truncation so a secret spanning the cut cannot leak,
    //    and truncation always lands on a valid UTF-8 character boundary.
    let (utf8_only, utf8_only_redactions) = redact_event_text(&redactor, "éé ok", 3);
    assert_eq!(utf8_only, "é");
    assert_eq!(utf8_only_redactions, 0);

    let utf8_secret_input = format!("éé {aws_key} trailing");
    let (truncated_text, truncated_count) = redact_event_text(&redactor, &utf8_secret_input, 14);
    assert_eq!(truncated_count, 1);
    assert!(truncated_text.len() <= 14);
    assert!(!truncated_text.contains(&aws_key));
    assert!(!truncated_text.contains("AKIA0123"));

    // 2. TimelineEvent redacts title, body, diff path, and diff hunk preview and hides text in Debug.
    let event = TimelineEvent::new_redacted(
        &redactor,
        RawTimelineEvent {
            event_id: "evt-secret-1",
            pane_id: Some(PaneId(4)),
            actor: TimelineActor::Claude,
            kind: TimelineEventKind::Diff,
            title: &format!("sentinel_title {aws_key}"),
            body: &format!("sentinel_body Authorization: Bearer {bearer_secret}"),
            diff: Some(RawTimelineDiff {
                origin: TimelineDiffOrigin::ToolExact,
                path: &format!("src/sentinel-path/{github_token}.rs"),
                additions: 3,
                deletions: 1,
                hunk_preview: &format!(
                    "+sentinel_hunk postgres://admin:{db_secret}@db.local:5432/app\n+key={anthropic_key}"
                ),
            }),
            timestamp_ms: 1_767_158_400_000,
        },
    );

    assert!(event.redacted_count >= 5);
    let summary = event.to_summary();
    let diff = event.diff.as_ref().ok_or("missing redacted diff")?;
    for secret in [
        aws_key.as_str(),
        github_token.as_str(),
        anthropic_key.as_str(),
        bearer_secret,
        db_secret,
    ] {
        assert!(!event.title.contains(secret));
        assert!(!event.body.contains(secret));
        assert!(!diff.path.contains(secret));
        assert!(!diff.hunk_preview.contains(secret));
        assert!(!summary.summary.contains(secret));
    }

    let event_debug = format!("{event:?}");
    let diff_debug = format!("{diff:?}");
    for sentinel in [
        "evt-secret-1",
        "sentinel_title",
        "sentinel_body",
        "sentinel-path",
        "sentinel_hunk",
        aws_key.as_str(),
        github_token.as_str(),
        anthropic_key.as_str(),
        bearer_secret,
        db_secret,
    ] {
        assert!(
            !event_debug.contains(sentinel),
            "leaked `{sentinel}` in TimelineEvent Debug: {event_debug}"
        );
        assert!(
            !diff_debug.contains(sentinel),
            "leaked `{sentinel}` in TimelineDiff Debug: {diff_debug}"
        );
    }

    // 3. ApprovalBrokerState redacts all prompt fields and hides text + digest bytes in Debug.
    let mut broker = ApprovalBrokerState::new()?;
    let digest = compute_payload_sha256(b"canonical-payload");
    let digest_hex = encode_payload_sha256_hex(&digest);
    assert_eq!(decode_payload_sha256_hex(&digest_hex)?, digest);
    assert!(matches!(
        decode_payload_sha256_hex("not-a-valid-sha256"),
        Err(TimelineError::InvalidSha256Hex)
    ));

    let submit_req = SubmitApprovalRequest {
        pane_id: Some(PaneId(5)),
        agent_kind: "sentinel_agent".to_owned(),
        hook_event: "sentinel_hook".to_owned(),
        summary: format!("sentinel_approval_summary {aws_key}"),
        redacted_command: format!("sentinel_approval_cmd export TOKEN={github_token}"),
        payload_sha256: digest,
        risk_level: ApprovalRiskLevel::Normal,
        reason: format!("sentinel_approval_reason Authorization: Bearer {bearer_secret}"),
        timeout_ms: 5_000,
    };
    let (approval_id, wire_req) = broker.submit(&submit_req, 1_000)?;
    for secret in [aws_key.as_str(), github_token.as_str(), bearer_secret] {
        assert!(!wire_req.summary.contains(secret));
        assert!(!wire_req.redacted_command.contains(secret));
        assert!(!wire_req.reason.contains(secret));
    }

    let pending_approval = broker
        .get(approval_id)
        .ok_or("missing pending approval entry")?;
    let approval_debug = format!("{pending_approval:?}");
    let broker_debug = format!("{broker:?}");
    let asks = broker.pending_asks();
    assert_eq!(asks.len(), 1);
    assert!(!asks[0].title.contains(&aws_key));
    assert!(!asks[0].detail.contains(&github_token));
    assert!(!asks[0].detail.contains(bearer_secret));

    let digest_byte_snippet = format!("{}, {}", digest[0], digest[1]);
    for sentinel in [
        "sentinel_agent",
        "sentinel_hook",
        "sentinel_approval_summary",
        "sentinel_approval_cmd",
        "sentinel_approval_reason",
        aws_key.as_str(),
        github_token.as_str(),
        bearer_secret,
        digest_byte_snippet.as_str(),
    ] {
        assert!(
            !approval_debug.contains(sentinel),
            "leaked `{sentinel}` in PendingApproval Debug: {approval_debug}"
        );
        assert!(
            !broker_debug.contains(sentinel),
            "leaked `{sentinel}` in ApprovalBrokerState Debug: {broker_debug}"
        );
    }

    let resolution = broker
        .resolve(
            approval_id,
            digest,
            ApprovalDecision::Approve,
            Some(format!("sentinel_res_reason {anthropic_key}")),
            1_500,
        )
        .map_err(|err| format!("expected resolve to succeed: {err}"))?;
    let res_reason = resolution.reason.as_deref().unwrap_or_default();
    assert!(!res_reason.contains(&anthropic_key));
    let res_debug = format!("{resolution:?}");
    assert!(!res_debug.contains("sentinel_res_reason"));
    assert!(!res_debug.contains(&anthropic_key));

    // TailLine and JsonlTailer Debug must never emit raw line content or raw paths.
    let tail_line = TailLine {
        offset: 0,
        raw: format!("sentinel_raw_line {aws_key}"),
    };
    let tail_line_debug = format!("{tail_line:?}");
    assert!(!tail_line_debug.contains("sentinel_raw_line"));
    assert!(!tail_line_debug.contains(&aws_key));

    let tailer = JsonlTailer::new("sentinel_secret_log_path.jsonl");
    let tailer_debug = format!("{tailer:?}");
    assert!(!tailer_debug.contains("sentinel_secret_log_path"));

    // 4. TimelineRing deduplication, eviction, pane filtering, and MAX_TIMELINE_EVENTS clamping.
    let mut ring = TimelineRing::with_capacity(3);
    assert!(ring.push(event.clone()));
    assert!(!ring.push(event));
    assert_eq!(ring.len(), 1);

    for idx in 2..=4u64 {
        let pane = if idx % 2 == 0 { PaneId(1) } else { PaneId(4) };
        assert!(ring.push_redacted(
            &redactor,
            RawTimelineEvent {
                event_id: &format!("evt-{idx}"),
                pane_id: Some(pane),
                actor: TimelineActor::System,
                kind: TimelineEventKind::StatusChange,
                title: &format!("event {idx}"),
                body: "",
                diff: None,
                timestamp_ms: idx * 1_000,
            },
        ));
    }
    assert_eq!(ring.len(), 3);
    assert!(!ring.contains_event_id("evt-secret-1"));
    let pane1_events = ring.list(Some(PaneId(1)), 10);
    assert_eq!(pane1_events.len(), 2);
    assert_eq!(pane1_events[0].event_id, "evt-2");
    assert_eq!(pane1_events[1].event_id, "evt-4");

    let ring_debug = format!("{ring:?}");
    assert!(!ring_debug.contains("evt-2"));

    let mut large_ring = TimelineRing::with_capacity(MAX_TIMELINE_EVENTS + 50);
    for idx in 0..(MAX_TIMELINE_EVENTS + 50) {
        assert!(large_ring.push_redacted(
            &redactor,
            RawTimelineEvent {
                event_id: &format!("bulk-{idx}"),
                pane_id: Some(PaneId(1)),
                actor: TimelineActor::System,
                kind: TimelineEventKind::Hook,
                title: "tick",
                body: "",
                diff: None,
                timestamp_ms: idx as u64,
            },
        ));
    }
    let clamped = large_ring.summaries(None, MAX_TIMELINE_EVENTS + 500);
    assert_eq!(clamped.len(), MAX_TIMELINE_EVENTS);
    assert_eq!(clamped[0].event_id, "bulk-50");
    assert_eq!(
        clamped.last().map(|item| item.event_id.as_str()),
        Some("bulk-1049")
    );

    Ok(())
}
