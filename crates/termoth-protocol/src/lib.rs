#![forbid(unsafe_code)]

//! Versioned binary IPC framing and message schemas for Termoth.
//!
//! Wire layout:
//! `[payload_len: u32 LE][lane: u8][magic: 4B][proto_major: u16 LE][proto_minor: u16 LE][req_id: u64 LE][postcard T]`,
//! bounded strictly by [`MAX_FRAME_BYTES`] (16 MiB) and validated against
//! [`MAGIC`] (`TMTH`) and [`PROTOCOL_MAJOR`] before deserializing `T`.

mod approval_policy;
mod exact;
mod find;
mod frame;
mod hooks;
mod messages;
mod process_names;
mod settings;

pub use approval_policy::{
    APPROVAL_POLICY_MIN_MINOR, ASK_ME_REFUSAL, ASK_ME_REFUSAL_FOR_COMMAND_LINE, ApprovalDecider,
    ApprovalDecisionRecord, ApprovalLevel, ApprovalPolicyRequest, AskContext, FileEdit,
    QUESTION_TOOLS,
};
pub use exact::{
    EXACT_COMMAND_MIN_MINOR, ExactCommand, ExactPart, ExactText, MAX_EXACT_COMMAND_BYTES,
    MAX_EXACT_WORDS,
};
pub use find::{
    FIND_MIN_MINOR, FindMatch, FindOutcome, FindStep, MAX_FIND_MATCHES, MAX_FIND_QUERY_BYTES,
};
pub use frame::{
    ENVELOPE_HEADER_LEN, Envelope, EnvelopeHeader, FRAME_HEADER_LEN, FrameHeader, Lane, MAGIC,
    MAX_FRAME_BYTES, PROTOCOL_MAJOR, PROTOCOL_MINOR, decode_frame, decode_payload, encode_frame,
};
pub use hooks::{
    ClientRequest, HOOK_HISTORY_MIN_MINOR, HookDetail, HookDetailKind, HookEventCursor,
    HookHistory, HookHistoryEntry, HookHistoryQuery, ToolLabel,
};
pub use messages::{
    AGENT_REPORTS_MIN_MINOR, APP_PRESENCE_MIN_MINOR, AgentActivity, AgentReport, AppPresence,
    ApprovalDecision, ApprovalId, ApprovalOutcome, ApprovalRequest, ApprovalRiskLevel,
    ApprovalSource, CLEAR_PANE_MIN_MINOR, CLIPBOARD_WRITE_MIN_MINOR, ClientMessage, CtlRequest,
    CtlResponse, DAEMON_INFO_MIN_MINOR, DaemonMessage, FOREGROUND_PROGRAM_MIN_MINOR,
    HookEventNotice, HookEventSummary, KeyEvent, KeyModifiers, LIST_PACKS_MIN_MINOR,
    MAX_APPROVAL_TIMEOUT_MS, MAX_CLIPBOARD_WRITE_BYTES, MAX_HOOK_EVENTS, MAX_MTHOP_DISMISS,
    MAX_MTHOP_PEERS, MAX_PANE_TEXT_BYTES, MAX_PENDING_ASKS, MAX_PROTOCOL_TAG_BYTES,
    MAX_PROTOCOL_TEXT_BYTES, MAX_TIMELINE_EVENTS, MOUSE_MIN_MINOR, MTHOP_BUS_STATE_MIN_MINOR,
    MTHOP_DISMISS_MIN_MINOR, MTHOP_FORGET_MIN_MINOR, MTHOP_PEER_LOCATIONS_MIN_MINOR,
    MTHOP_QUOTA_MIN_MINOR, MTHOP_RESUME_MIN_MINOR, MTHOP_SESSION_ACCOUNTS_MIN_MINOR, MouseButton,
    MouseInput, MousePosition, MthopBusState, MthopDismissOutcome, MthopDismissRefusal,
    MthopDismissReply, MthopDismissRequest, MthopDismissResult, MthopDismissSupport,
    MthopForgetOutcome, MthopForgetRefusal, MthopForgetRequest, MthopForgetResult,
    MthopPeerLocated, MthopPeerLocation, MthopPeerStatus, MthopPeerSummary, MthopQuota,
    MthopQuotaEntry, MthopQuotaWindow, MthopResumable, MthopResumeOutcome, MthopResumeRefusal,
    MthopResumeRequest, MthopSessionAccount, PANE_TAGS_MIN_MINOR, PANE_TEXT_MIN_MINOR,
    PANE_WAITS_MIN_MINOR, PackStatus, PackSummary, PaneId, PanePidInfo, PaneStatus,
    PaneStatusUpdate, PaneSummary, PaneWait, PendingAskPriority, PendingAskSource,
    PendingAskSummary, RenderDeltaPayload, SCROLL_MIN_MINOR, SHA256_HEX_LEN, ScrollTo,
    SpawnPaneRequest, SubmitApprovalRequest, TerminalSize, TimelineActor, TimelineDiffOrigin,
    TimelineEventSummary, decode_sha256_hex, encode_sha256_hex,
};
pub use process_names::{
    CodingAgent, Quoting, is_shell_or_wrapper, linux_process_name, may_host_an_agent,
    reads_dropped_paths, shows_another_place,
};
pub use settings::{DAEMON_SETTINGS_MIN_MINOR, DaemonSettings};

/// Errors returned while encoding, framing, or validating IPC messages.
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("truncated frame header: expected {expected} bytes, got {actual}")]
    TruncatedHeader { expected: usize, actual: usize },
    #[error("invalid lane identifier: {0}")]
    InvalidLane(u8),
    #[error("frame payload length {len} exceeds maximum of {max} bytes")]
    FrameTooLarge { len: usize, max: usize },
    #[error("truncated frame payload: expected {expected} bytes, got {actual}")]
    TruncatedPayload { expected: usize, actual: usize },
    #[error("unexpected trailing bytes in frame: {extra} extra bytes")]
    TrailingBytes { extra: usize },
    #[error("invalid protocol magic bytes: {0:?}")]
    InvalidMagic([u8; 4]),
    #[error(
        "incompatible protocol major version: expected {expected_major}, got {actual_major}.{actual_minor}"
    )]
    IncompatibleProtocol {
        expected_major: u16,
        actual_major: u16,
        actual_minor: u16,
    },
    #[error("postcard codec error: {0}")]
    Codec(#[from] postcard::Error),
    #[error("invalid 64-character hexadecimal SHA-256 digest")]
    InvalidSha256Hex,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_frame_round_trips_across_all_lanes() -> Result<(), Box<dyn std::error::Error>> {
        let cas_digest = [0xab; 32];
        let size = TerminalSize {
            cols: 120,
            rows: 40,
            pixel_width: 1200,
            pixel_height: 800,
        };

        // ControlInput lane (ClientMessage + CtlRequest/CtlResponse).
        let spawn = Envelope::new(
            1,
            ClientMessage::SpawnPane(SpawnPaneRequest {
                cwd: Some("/workspace".to_owned()),
                shell: Some("/bin/zsh".to_owned()),
                args: vec!["-l".to_owned()],
                env: vec![
                    ("TERM".to_owned(), "xterm-256color".to_owned()),
                    ("API_SECRET".to_owned(), "topSecretEnvValue99".to_owned()),
                ],
                size,
            }),
        );
        let spawn_debug = format!("{spawn:?}");
        assert!(spawn_debug.contains("API_SECRET"));
        assert!(spawn_debug.contains("<redacted>"));
        assert!(!spawn_debug.contains("topSecretEnvValue99"));
        assert!(!spawn_debug.contains("xterm-256color"));

        let input_msg = ClientMessage::InputBytes {
            pane_id: PaneId(7),
            bytes: b"typedPassword!".to_vec(),
        };
        let input_debug = format!("{input_msg:?}");
        assert!(input_debug.contains("bytes_len: 14"));
        assert!(!input_debug.contains("typedPassword"));
        assert!(!input_debug.contains("116, 121"));

        let key_msg = ClientMessage::KeyEvent {
            pane_id: PaneId(7),
            event: KeyEvent {
                key: "SecretKey".to_owned(),
                modifiers: KeyModifiers::default(),
                repeat: false,
                pressed: true,
            },
        };
        let key_debug = format!("{key_msg:?}");
        assert!(key_debug.contains("key_len: 9"));
        assert!(!key_debug.contains("SecretKey"));

        let send_req = CtlRequest::SendInput {
            pane_id: PaneId(7),
            bytes: b"ctlSecret!".to_vec(),
        };
        let send_debug = format!("{send_req:?}");
        assert!(send_debug.contains("bytes_len: 10"));
        assert!(!send_debug.contains("ctlSecret"));
        assert!(!send_debug.contains("99, 116"));

        let encoded_spawn = encode_frame(Lane::ControlInput, &spawn)?;
        let (lane, decoded_spawn): (Lane, Envelope<ClientMessage>) = decode_frame(&encoded_spawn)?;
        assert_eq!(lane, Lane::ControlInput);
        assert_eq!(decoded_spawn, spawn);

        // RenderDelta lane (DaemonMessage::RenderDelta).
        let delta = Envelope::new(
            2,
            DaemonMessage::RenderDelta(RenderDeltaPayload {
                pane_id: PaneId(7),
                seq: 42,
                dirty_rows: vec![0, 1, 15],
                encoded_cells: vec![1, 2, 3, 4],
                cursor_col: 10,
                cursor_row: 15,
                cursor_visible: true,
            }),
        );
        let encoded_delta = encode_frame(Lane::RenderDelta, &delta)?;
        let (lane, decoded_delta): (Lane, Envelope<DaemonMessage>) = decode_frame(&encoded_delta)?;
        assert_eq!(lane, Lane::RenderDelta);
        assert_eq!(decoded_delta, delta);

        // EventsHooks lane (CAS ResolveApproval + HookEventNotice).
        let resolve = Envelope::new(
            3,
            ClientMessage::ResolveApproval {
                approval_id: ApprovalId(99),
                expected_payload_sha256: cas_digest,
                decision: ApprovalDecision::Approve,
            },
        );
        let encoded_resolve = encode_frame(Lane::EventsHooks, &resolve)?;
        let (lane, decoded_resolve): (Lane, Envelope<ClientMessage>) =
            decode_frame(&encoded_resolve)?;
        assert_eq!(lane, Lane::EventsHooks);
        assert_eq!(decoded_resolve, resolve);

        let approval_req = Envelope::new(
            30,
            DaemonMessage::ApprovalRequest(ApprovalRequest {
                approval_id: ApprovalId(99),
                pane_id: PaneId(7),
                summary: "Delete workspace".to_owned(),
                redacted_command: "rm -rf /tmp/demo".to_owned(),
                payload_sha256: cas_digest,
                risk_level: ApprovalRiskLevel::Critical,
                reason: "Recursive forced deletion".to_owned(),
            }),
        );
        let encoded_approval = encode_frame(Lane::EventsHooks, &approval_req)?;
        let (lane, decoded_approval): (Lane, Envelope<DaemonMessage>) =
            decode_frame(&encoded_approval)?;
        assert_eq!(lane, Lane::EventsHooks);
        assert_eq!(decoded_approval, approval_req);

        let ctl_req = Envelope::new(
            4,
            CtlRequest::EmitHookEvent(HookEventNotice {
                pane_id: PaneId(7),
                hook_name: "secret-hook-name".to_owned(),
                detail: "secret-hook-detail".to_owned(),
                timestamp_ms: 1_767_158_400_000,
            }),
        );
        let ctl_debug = format!("{ctl_req:?}");
        assert!(!ctl_debug.contains("secret-hook-name"));
        assert!(!ctl_debug.contains("secret-hook-detail"));
        assert!(ctl_debug.contains("hook_name_len: 16"));
        assert!(ctl_debug.contains("detail_len: 18"));
        let client_hook_debug = format!(
            "{:?}",
            ClientMessage::EmitHookEvent(HookEventNotice {
                pane_id: PaneId(7),
                hook_name: "secret-hook-name".to_owned(),
                detail: "secret-hook-detail".to_owned(),
                timestamp_ms: 1_767_158_400_000,
            })
        );
        assert!(!client_hook_debug.contains("secret-hook-name"));
        assert!(!client_hook_debug.contains("secret-hook-detail"));
        let encoded_ctl = encode_frame(Lane::EventsHooks, &ctl_req)?;
        let (lane, decoded_ctl): (Lane, Envelope<CtlRequest>) = decode_frame(&encoded_ctl)?;
        assert_eq!(lane, Lane::EventsHooks);
        assert_eq!(decoded_ctl, ctl_req);

        // Snapshot lane (DaemonMessage::PaneAttached).
        let snapshot = Envelope::new(
            5,
            DaemonMessage::PaneAttached {
                pane_id: PaneId(7),
                snapshot: vec![0xde, 0xad, 0xbe, 0xef],
                seq: 100,
            },
        );
        let encoded_snapshot = encode_frame(Lane::Snapshot, &snapshot)?;
        let (lane, decoded_snapshot): (Lane, Envelope<DaemonMessage>) =
            decode_frame(&encoded_snapshot)?;
        assert_eq!(lane, Lane::Snapshot);
        assert_eq!(decoded_snapshot, snapshot);

        let ctl_resp = Envelope::new(
            6,
            CtlResponse::Pong {
                proto_major: PROTOCOL_MAJOR,
                proto_minor: PROTOCOL_MINOR,
            },
        );
        let encoded_resp = encode_frame(Lane::ControlInput, &ctl_resp)?;
        let (lane, decoded_resp): (Lane, Envelope<CtlResponse>) = decode_frame(&encoded_resp)?;
        assert_eq!(lane, Lane::ControlInput);
        assert_eq!(decoded_resp, ctl_resp);

        let list_pids = Envelope::new(7, ClientMessage::ListPanePids);
        let encoded_list_pids = encode_frame(list_pids.payload.default_lane(), &list_pids)?;
        let (lane, decoded_list_pids): (Lane, Envelope<ClientMessage>) =
            decode_frame(&encoded_list_pids)?;
        assert_eq!(lane, Lane::ControlInput);
        assert_eq!(decoded_list_pids, list_pids);

        let pane_pids = Envelope::new(
            7,
            DaemonMessage::PanePids {
                daemon_pid: 4242,
                panes: vec![
                    PanePidInfo {
                        pane_id: PaneId(7),
                        shell_pid: Some(9001),
                    },
                    PanePidInfo {
                        pane_id: PaneId(8),
                        shell_pid: None,
                    },
                ],
            },
        );
        let encoded_pane_pids = encode_frame(pane_pids.payload.default_lane(), &pane_pids)?;
        let (lane, decoded_pane_pids): (Lane, Envelope<DaemonMessage>) =
            decode_frame(&encoded_pane_pids)?;
        assert_eq!(lane, Lane::ControlInput);
        assert_eq!(decoded_pane_pids, pane_pids);

        Ok(())
    }

    #[test]
    fn rejects_incompatible_major_version_bad_magic_and_invalid_lane()
    -> Result<(), Box<dyn std::error::Error>> {
        // Build a raw frame helper with arbitrary envelope header and arbitrary body bytes.
        let build_raw_frame = |lane: Lane,
                               env_header: EnvelopeHeader,
                               body: &[u8]|
         -> Result<Vec<u8>, ProtocolError> {
            let payload_len = ENVELOPE_HEADER_LEN + body.len();
            let frame_header = FrameHeader::new(payload_len, lane)?;
            let mut out = Vec::with_capacity(FRAME_HEADER_LEN + payload_len);
            out.extend_from_slice(&frame_header.encode());
            out.extend_from_slice(&env_header.encode());
            out.extend_from_slice(body);
            Ok(out)
        };

        // Incompatible major version with completely malformed/changed payload bytes MUST return
        // IncompatibleProtocol (never Codec) because the fixed envelope header is checked first.
        let garbage_body = [0xff, 0xff, 0xfe, 0x80, 0x01];
        let mut wrong_major_hdr = EnvelopeHeader::new(10);
        wrong_major_hdr.proto_major = PROTOCOL_MAJOR + 1;
        let encoded_major = build_raw_frame(Lane::ControlInput, wrong_major_hdr, &garbage_body)?;
        assert!(matches!(
            decode_frame::<CtlRequest>(&encoded_major),
            Err(ProtocolError::IncompatibleProtocol {
                expected_major: PROTOCOL_MAJOR,
                actual_major,
                ..
            }) if actual_major == PROTOCOL_MAJOR + 1
        ));

        // Bad magic with garbage payload bytes MUST return InvalidMagic (never Codec).
        let mut bad_magic_hdr = EnvelopeHeader::new(11);
        bad_magic_hdr.magic = *b"NOPE";
        let encoded_magic = build_raw_frame(Lane::ControlInput, bad_magic_hdr, &garbage_body)?;
        assert!(matches!(
            decode_frame::<CtlRequest>(&encoded_magic),
            Err(ProtocolError::InvalidMagic(m)) if m == *b"NOPE"
        ));

        // Same major with newer minor tolerates additive trailing payload bytes.
        let base_ping = encode_frame(Lane::ControlInput, &Envelope::new(12, CtlRequest::Ping))?;
        let ping_body = base_ping
            .get(FRAME_HEADER_LEN + ENVELOPE_HEADER_LEN..)
            .ok_or("missing ping body")?;
        let mut extended_body = ping_body.to_vec();
        extended_body.extend_from_slice(&[0xaa, 0xbb]);

        let mut newer_minor_hdr = EnvelopeHeader::new(12);
        newer_minor_hdr.proto_minor = PROTOCOL_MINOR + 3;
        let encoded_minor = build_raw_frame(Lane::ControlInput, newer_minor_hdr, &extended_body)?;
        let (_, decoded_minor) = decode_frame::<CtlRequest>(&encoded_minor)?;
        assert_eq!(decoded_minor.proto_minor, PROTOCOL_MINOR + 3);
        assert_eq!(decoded_minor.payload, CtlRequest::Ping);

        // Same minor rejects trailing garbage bytes inside the framed body.
        let same_minor_trailing =
            build_raw_frame(Lane::ControlInput, EnvelopeHeader::new(13), &extended_body)?;
        assert!(matches!(
            decode_frame::<CtlRequest>(&same_minor_trailing),
            Err(ProtocolError::TrailingBytes { extra: 2 })
        ));

        // Invalid lane byte rejected at header parse time.
        let bad_lane_header = [0x01, 0x00, 0x00, 0x00, 0xff];
        assert!(matches!(
            FrameHeader::decode(bad_lane_header),
            Err(ProtocolError::InvalidLane(0xff))
        ));

        Ok(())
    }

    #[test]
    fn rejects_oversized_frames_before_allocation_and_on_encode() {
        let oversized_len = (MAX_FRAME_BYTES + 1) as u32;
        let len_bytes = oversized_len.to_le_bytes();
        let hostile_header = [
            len_bytes[0],
            len_bytes[1],
            len_bytes[2],
            len_bytes[3],
            Lane::Snapshot.as_u8(),
        ];

        assert!(matches!(
            decode_frame::<DaemonMessage>(&hostile_header),
            Err(ProtocolError::FrameTooLarge { len, max })
                if len == MAX_FRAME_BYTES + 1 && max == MAX_FRAME_BYTES
        ));

        let oversized_msg = Envelope::new(
            99,
            DaemonMessage::PaneAttached {
                pane_id: PaneId(1),
                snapshot: vec![0u8; MAX_FRAME_BYTES + 1],
                seq: 1,
            },
        );
        assert!(matches!(
            encode_frame(Lane::Snapshot, &oversized_msg),
            Err(ProtocolError::FrameTooLarge { max, .. }) if max == MAX_FRAME_BYTES
        ));
    }

    #[test]
    fn v13_wire_compat_preserves_v12_discriminants_and_round_trips_m3_messages()
    -> Result<(), Box<dyn std::error::Error>> {
        fn assert_v12_wire<T>(
            lane: Lane,
            req_id: u64,
            msg: T,
            expected_body: &[u8],
        ) -> Result<(), Box<dyn std::error::Error>>
        where
            T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
        {
            let mut env_header = EnvelopeHeader::new(req_id);
            env_header.proto_minor = 2;
            let payload_len = ENVELOPE_HEADER_LEN + expected_body.len();
            let frame_header = FrameHeader::new(payload_len, lane)?;
            let mut wire = Vec::with_capacity(FRAME_HEADER_LEN + payload_len);
            wire.extend_from_slice(&frame_header.encode());
            wire.extend_from_slice(&env_header.encode());
            wire.extend_from_slice(expected_body);

            let (decoded_lane, decoded): (Lane, Envelope<T>) = decode_frame(&wire)?;
            assert_eq!(decoded_lane, lane);
            assert_eq!(decoded.proto_major, PROTOCOL_MAJOR);
            assert_eq!(decoded.proto_minor, 2);
            assert_eq!(decoded.payload, msg);

            let reencoded = encode_frame(lane, &Envelope::new(req_id, msg))?;
            let actual_body = reencoded
                .get(FRAME_HEADER_LEN + ENVELOPE_HEADER_LEN..)
                .ok_or("missing encoded body")?;
            assert_eq!(actual_body, expected_body);
            Ok(())
        }

        fn assert_v13_round_trip<T>(
            req_id: u64,
            expected_lane: Lane,
            actual_lane: Lane,
            payload: T,
        ) -> Result<(), Box<dyn std::error::Error>>
        where
            T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
        {
            assert_eq!(actual_lane, expected_lane);
            let env = Envelope::new(req_id, payload);
            let wire = encode_frame(actual_lane, &env)?;
            let (decoded_lane, decoded): (Lane, Envelope<T>) = decode_frame(&wire)?;
            assert_eq!(decoded_lane, expected_lane);
            assert_eq!(decoded.proto_major, PROTOCOL_MAJOR);
            assert_eq!(decoded.proto_minor, PROTOCOL_MINOR);
            assert_eq!(decoded, env);
            Ok(())
        }

        // 1. Regression guard: existing v1.2 postcard discriminants and layouts stay bit-identical.
        let v12_clients: [(ClientMessage, &[u8]); 5] = [
            (
                ClientMessage::DetachPane { pane_id: PaneId(7) },
                &[0x02, 0x07],
            ),
            (ClientMessage::Ping, &[0x09]),
            (ClientMessage::ListPanes, &[0x0a]),
            (ClientMessage::Shutdown, &[0x0b]),
            (ClientMessage::ListPanePids, &[0x0f]),
        ];
        for (idx, (msg, body)) in v12_clients.into_iter().enumerate() {
            assert_v12_wire(msg.default_lane(), (idx as u64) + 1, msg, body)?;
        }

        let v12_daemons: [(DaemonMessage, &[u8]); 7] = [
            (
                DaemonMessage::PaneSpawned { pane_id: PaneId(1) },
                &[0x00, 0x01],
            ),
            (
                DaemonMessage::PaneDetached { pane_id: PaneId(2) },
                &[0x02, 0x02],
            ),
            (
                DaemonMessage::Pong {
                    proto_major: 1,
                    proto_minor: 2,
                },
                &[0x0a, 0x01, 0x02],
            ),
            (DaemonMessage::PaneList { panes: Vec::new() }, &[0x0b, 0x00]),
            (DaemonMessage::Ack, &[0x0c]),
            (DaemonMessage::ShutdownAck, &[0x0e]),
            (
                DaemonMessage::PanePids {
                    daemon_pid: 42,
                    panes: Vec::new(),
                },
                &[0x0f, 0x2a, 0x00],
            ),
        ];
        for (idx, (msg, body)) in v12_daemons.into_iter().enumerate() {
            assert_v12_wire(msg.default_lane(), (idx as u64) + 100, msg, body)?;
        }

        // 2. New v1.3 variants round-trip across ControlInput, EventsHooks, and Snapshot lanes,
        //    and redact sensitive text/digest fields in fmt::Debug output.
        let digest = [0x5a; 32];

        let req = SubmitApprovalRequest {
            pane_id: Some(PaneId(7)),
            agent_kind: "secret_agent_kind".to_owned(),
            hook_event: "secret_hook_event".to_owned(),
            summary: "secret_summary".to_owned(),
            redacted_command: "secret_cmd".to_owned(),
            payload_sha256: digest,
            risk_level: ApprovalRiskLevel::Elevated,
            reason: "secret_reason".to_owned(),
            timeout_ms: 60_000,
        };
        let req_debug = format!("{req:?}");
        for sentinel in [
            "secret_agent_kind",
            "secret_hook_event",
            "secret_summary",
            "secret_cmd",
            "secret_reason",
            "90, 90",
        ] {
            assert!(
                !req_debug.contains(sentinel),
                "leaked {sentinel} in {req_debug}"
            );
        }
        assert!(req_debug.contains("payload_sha256_len: 32"));

        let submit = ClientMessage::SubmitApproval(req);
        let submit_debug = format!("{submit:?}");
        assert!(!submit_debug.contains("secret_summary"));
        assert!(!submit_debug.contains("secret_cmd"));
        assert!(!submit_debug.contains("secret_reason"));
        assert!(submit_debug.contains("summary_len: 14"));
        assert_v13_round_trip(201, Lane::EventsHooks, submit.default_lane(), submit)?;

        let outcome = DaemonMessage::ApprovalSubmissionOutcome {
            approval_id: ApprovalId(42),
            outcome: ApprovalOutcome::Approved,
            reason: Some("approved by user".to_owned()),
        };
        assert_v13_round_trip(201, Lane::EventsHooks, outcome.default_lane(), outcome)?;

        let list_asks = ClientMessage::ListPendingAsks;
        assert_v13_round_trip(202, Lane::ControlInput, list_asks.default_lane(), list_asks)?;

        let list_peers = ClientMessage::ListMthopPeers;
        assert_v13_round_trip(
            203,
            Lane::ControlInput,
            list_peers.default_lane(),
            list_peers,
        )?;

        let list_timeline = ClientMessage::ListTimeline {
            pane_id: Some(PaneId(7)),
            limit: 50,
        };
        assert_v13_round_trip(
            204,
            Lane::ControlInput,
            list_timeline.default_lane(),
            list_timeline,
        )?;

        let resolve_with_reason = ClientMessage::ResolveApprovalWithReason {
            approval_id: ApprovalId(42),
            expected_payload_sha256: digest,
            decision: ApprovalDecision::Deny,
            reason: Some("secret_deny_reason".to_owned()),
        };
        let resolve_reason_debug = format!("{resolve_with_reason:?}");
        assert!(!resolve_reason_debug.contains("secret_deny_reason"));
        assert!(!resolve_reason_debug.contains("90, 90"));
        assert!(resolve_reason_debug.contains("reason_len: Some(18)"));
        assert_v13_round_trip(
            205,
            Lane::EventsHooks,
            resolve_with_reason.default_lane(),
            resolve_with_reason,
        )?;

        let ask = PendingAskSummary {
            ask_id: "secret_ask_id".to_owned(),
            priority: PendingAskPriority::P1Approval,
            source: PendingAskSource::HookApproval,
            pane_id: Some(PaneId(7)),
            approval_id: Some(ApprovalId(42)),
            payload_sha256: Some(digest),
            title: "secret_ask_title".to_owned(),
            detail: "secret_ask_detail".to_owned(),
            risk_level: ApprovalRiskLevel::Elevated,
            created_at_ms: 1_767_158_400_000,
        };
        let ask_debug = format!("{ask:?}");
        for sentinel in [
            "secret_ask_id",
            "secret_ask_title",
            "secret_ask_detail",
            "90, 90",
        ] {
            assert!(
                !ask_debug.contains(sentinel),
                "leaked {sentinel} in {ask_debug}"
            );
        }
        assert!(ask_debug.contains("has_payload_sha256: true"));

        let asks_msg = DaemonMessage::PendingAsksList { asks: vec![ask] };
        let asks_msg_debug = format!("{asks_msg:?}");
        assert!(!asks_msg_debug.contains("secret_ask_id"));
        assert!(!asks_msg_debug.contains("secret_ask_title"));
        assert!(!asks_msg_debug.contains("secret_ask_detail"));
        assert!(!asks_msg_debug.contains("90, 90"));
        assert_v13_round_trip(202, Lane::ControlInput, asks_msg.default_lane(), asks_msg)?;

        let peer = MthopPeerSummary {
            name: "secret_peer_name".to_owned(),
            agent: Some("secret_peer_agent".to_owned()),
            status: MthopPeerStatus::Online,
            pending_messages: 2,
            needs_reply_count: 1,
            last_used_at_ms: 1_767_158_500_000,
        };
        let peer_debug = format!("{peer:?}");
        assert!(!peer_debug.contains("secret_peer_name"));
        assert!(!peer_debug.contains("secret_peer_agent"));
        assert!(peer_debug.contains("name_len: 16"));

        let peers_msg = DaemonMessage::MthopPeersList { peers: vec![peer] };
        let peers_msg_debug = format!("{peers_msg:?}");
        assert!(!peers_msg_debug.contains("secret_peer_name"));
        assert!(!peers_msg_debug.contains("secret_peer_agent"));
        assert_v13_round_trip(203, Lane::ControlInput, peers_msg.default_lane(), peers_msg)?;

        let event = TimelineEventSummary {
            event_id: "secret_event_id".to_owned(),
            pane_id: Some(PaneId(7)),
            actor: TimelineActor::Claude,
            kind: "secret_event_kind".to_owned(),
            summary: "secret_timeline_text".to_owned(),
            diff_origin: Some(TimelineDiffOrigin::ToolExact),
            timestamp_ms: 1_767_158_600_000,
        };
        let event_debug = format!("{event:?}");
        for sentinel in [
            "secret_event_id",
            "secret_event_kind",
            "secret_timeline_text",
        ] {
            assert!(
                !event_debug.contains(sentinel),
                "leaked {sentinel} in {event_debug}"
            );
        }

        let timeline_msg = DaemonMessage::TimelineList {
            events: vec![event],
        };
        let timeline_msg_debug = format!("{timeline_msg:?}");
        assert!(!timeline_msg_debug.contains("secret_event_id"));
        assert!(!timeline_msg_debug.contains("secret_event_kind"));
        assert!(!timeline_msg_debug.contains("secret_timeline_text"));
        assert_v13_round_trip(
            204,
            Lane::Snapshot,
            timeline_msg.default_lane(),
            timeline_msg,
        )?;

        // An older client sends the message alone; an older daemon skips the detail of a newer
        // one.
        let submit = ClientMessage::EmitHookEvent(HookEventNotice {
            pane_id: PaneId(7),
            hook_name: "claude:PostToolUse".to_owned(),
            detail: "done".to_owned(),
            timestamp_ms: 1,
        });
        let old = encode_frame(Lane::EventsHooks, &Envelope::new(1, submit.clone()))?;
        let (_, env) = decode_frame::<ClientRequest>(&old)?;
        assert_eq!(env.payload.hook_detail, None);
        let request = ClientRequest {
            exact: None,
            message: submit.clone(),
            context: None,
            hook_detail: Some(HookDetail {
                kind: HookDetailKind::Command,
                tool: Some("Bash".to_owned()),
            }),
        };
        let mut new = encode_frame(Lane::EventsHooks, &Envelope::new(1, request.clone()))?;
        assert_eq!(decode_frame::<ClientRequest>(&new)?.1.payload, request);
        let minor_at = FRAME_HEADER_LEN + MAGIC.len() + 2;
        new.get_mut(minor_at..minor_at + 2)
            .ok_or("frame too short")?
            .copy_from_slice(&(PROTOCOL_MINOR + 1).to_le_bytes());
        assert_eq!(decode_frame::<ClientMessage>(&new)?.1.payload, submit);

        let list_hooks = ClientMessage::ListHookEvents { limit: Some(25) };
        assert_v13_round_trip(
            206,
            Lane::EventsHooks,
            list_hooks.default_lane(),
            list_hooks,
        )?;

        let hook_summary = HookEventSummary {
            hook_event_id: 11,
            pane_id: Some(PaneId(7)),
            hook_name: "secret_hook_name".to_owned(),
            agent_kind: "secret_hook_agent".to_owned(),
            detail: "secret_hook_detail".to_owned(),
            outcome: Some("secret_hook_outcome".to_owned()),
            exit_code: Some(0),
            duration_ms: Some(12),
            created_at_ms: 1_767_158_700_000,
        };
        let hook_summary_debug = format!("{hook_summary:?}");
        for sentinel in [
            "secret_hook_name",
            "secret_hook_agent",
            "secret_hook_detail",
            "secret_hook_outcome",
        ] {
            assert!(!hook_summary_debug.contains(sentinel));
        }
        let hooks_list = DaemonMessage::HookEventsList {
            events: vec![hook_summary],
        };
        let hooks_list_debug = format!("{hooks_list:?}");
        assert!(!hooks_list_debug.contains("secret_hook_detail"));
        assert_v13_round_trip(
            206,
            Lane::EventsHooks,
            hooks_list.default_lane(),
            hooks_list,
        )?;

        // Verify redacted Debug on ApprovalRequest, HookEventNotice, DaemonMessage, and ResolveApproval.
        let req_notice = ApprovalRequest {
            approval_id: ApprovalId(55),
            pane_id: PaneId(7),
            summary: "secret_req_summary".to_owned(),
            redacted_command: "secret_req_cmd".to_owned(),
            payload_sha256: digest,
            risk_level: ApprovalRiskLevel::Critical,
            reason: "secret_req_reason".to_owned(),
        };
        let req_notice_debug = format!("{req_notice:?}");
        for sentinel in [
            "secret_req_summary",
            "secret_req_cmd",
            "secret_req_reason",
            "90, 90",
        ] {
            assert!(!req_notice_debug.contains(sentinel));
        }
        let hook_notice_debug = format!(
            "{:?}",
            HookEventNotice {
                pane_id: PaneId(7),
                hook_name: "secret_notice_name".to_owned(),
                detail: "secret_notice_detail".to_owned(),
                timestamp_ms: 1_767_158_800_000,
            }
        );
        assert!(!hook_notice_debug.contains("secret_notice_name"));
        assert!(!hook_notice_debug.contains("secret_notice_detail"));

        let resolve_client_debug = format!(
            "{:?}",
            ClientMessage::ResolveApproval {
                approval_id: ApprovalId(55),
                expected_payload_sha256: digest,
                decision: ApprovalDecision::Approve,
            }
        );
        assert!(!resolve_client_debug.contains("90, 90"));
        assert!(resolve_client_debug.contains("expected_payload_sha256_len: 32"));

        let resolve_ctl_debug = format!(
            "{:?}",
            CtlRequest::ResolveApproval {
                approval_id: ApprovalId(55),
                expected_payload_sha256: digest,
                decision: ApprovalDecision::Approve,
            }
        );
        assert!(!resolve_ctl_debug.contains("90, 90"));
        assert!(resolve_ctl_debug.contains("expected_payload_sha256_len: 32"));

        let resolved_daemon_debug = format!(
            "{:?}",
            DaemonMessage::ApprovalResolved {
                approval_id: ApprovalId(55),
                applied: true,
                reason: Some("secret_resolved_reason".to_owned()),
            }
        );
        assert!(!resolved_daemon_debug.contains("secret_resolved_reason"));
        assert!(resolved_daemon_debug.contains("reason_len: Some(22)"));

        // Canonical SHA-256 hex round-trip and malformed input rejection.
        let encoded_hex = encode_sha256_hex(&digest);
        assert_eq!(encoded_hex.len(), SHA256_HEX_LEN);
        assert_eq!(decode_sha256_hex(&encoded_hex)?, digest);
        assert_eq!(
            decode_sha256_hex(&encoded_hex.to_ascii_uppercase())?,
            digest
        );
        assert!(matches!(
            decode_sha256_hex("not-hex"),
            Err(ProtocolError::InvalidSha256Hex)
        ));

        // PendingAskPriority ordering: P0Critical < P1Approval < P2Reply < P3Decision.
        let mut priorities = [
            PendingAskPriority::P3Decision,
            PendingAskPriority::P1Approval,
            PendingAskPriority::P2Reply,
            PendingAskPriority::P0Critical,
        ];
        priorities.sort();
        assert_eq!(
            priorities,
            [
                PendingAskPriority::P0Critical,
                PendingAskPriority::P1Approval,
                PendingAskPriority::P2Reply,
                PendingAskPriority::P3Decision,
            ]
        );

        Ok(())
    }

    #[test]
    fn daemon_info_is_additive_and_gated_by_minor_version() -> Result<(), Box<dyn std::error::Error>>
    {
        // Appended after the last existing variant, so no older discriminant moves.
        assert_eq!(postcard::to_allocvec(&ClientMessage::DaemonInfo)?, [22]);
        let reply = DaemonMessage::DaemonInfo {
            version: "1.2.3".to_owned(),
            instance_id: 7,
        };
        assert_eq!(postcard::to_allocvec(&reply)?.first(), Some(&21));
        assert_eq!(
            postcard::from_bytes::<DaemonMessage>(&postcard::to_allocvec(&reply)?)?,
            reply
        );
        // A discriminant past the last known one fails to decode, which is what an older daemon
        // would do with `DaemonInfo`: hence the `DAEMON_INFO_MIN_MINOR` gate.
        assert_eq!(postcard::to_allocvec(&ClientMessage::ListPacks)?, [23]);
        let packs = DaemonMessage::PacksList { packs: Vec::new() };
        assert_eq!(postcard::to_allocvec(&packs)?.first(), Some(&22));
        // The next free one, with bytes enough that only the discriminant can be refused.
        assert!(postcard::from_bytes::<ClientMessage>(&[52, 0, 0, 0, 0, 0, 0, 0]).is_err());
        let join = ClientMessage::AppPresence(AppPresence::Join);
        assert_eq!(postcard::to_allocvec(&join)?, [45, 0]);
        let presence = DaemonMessage::AppPresence {
            others: 0,
            shutting_down: false,
        };
        assert_eq!(postcard::to_allocvec(&presence)?.first(), Some(&39));
        assert_eq!(APP_PRESENCE_MIN_MINOR, 22);
        let policy =
            ClientMessage::ApprovalPolicy(ApprovalPolicyRequest::SetLevel(ApprovalLevel::AskMe));
        assert_eq!(postcard::to_allocvec(&policy)?, [46, 0, 0]);
        let resolve = ClientMessage::ResolveApprovalAsPerson {
            approval_id: ApprovalId(1),
            expected_payload_sha256: [0; 32],
            decision: ApprovalDecision::Approve,
            reason: None,
        };
        assert_eq!(postcard::to_allocvec(&resolve)?.first(), Some(&47));
        let reply = DaemonMessage::ApprovalLevelSet(ApprovalLevel::AskMe);
        assert_eq!(postcard::to_allocvec(&reply)?, [40, 0]);
        let reply = DaemonMessage::ApprovalDecisions(Vec::new());
        assert_eq!(postcard::to_allocvec(&reply)?, [41, 0]);
        let told = DaemonMessage::ApprovalLevelChanged(ApprovalLevel::AskMe);
        assert_eq!(postcard::to_allocvec(&told)?, [42, 0]);
        assert_eq!(APPROVAL_POLICY_MIN_MINOR, 23);
        let front = ClientMessage::ReadForegroundProgram { pane_id: PaneId(1) };
        assert_eq!(postcard::to_allocvec(&front)?, [51, 1]);
        let named = DaemonMessage::ForegroundProgram {
            pane_id: PaneId(1),
            name: None,
        };
        assert_eq!(postcard::to_allocvec(&named)?, [45, 1, 0]);
        assert_eq!(FOREGROUND_PROGRAM_MIN_MINOR, 24);
        let read = ClientMessage::ReadPaneText { pane_id: PaneId(1) };
        assert_eq!(postcard::to_allocvec(&read)?.first(), Some(&50));
        let text = DaemonMessage::PaneText {
            pane_id: PaneId(1),
            text: String::new(),
            truncated: false,
        };
        assert_eq!(postcard::to_allocvec(&text)?.first(), Some(&44));
        let accept = ClientMessage::AcceptClipboardWrites;
        assert_eq!(postcard::to_allocvec(&accept)?, [49]);
        let written = DaemonMessage::ClipboardWrite {
            pane_id: PaneId(1),
            text: String::new(),
        };
        assert_eq!(postcard::to_allocvec(&written)?.first(), Some(&43));
        let clear = ClientMessage::ClearPane { pane_id: PaneId(1) };
        assert_eq!(postcard::to_allocvec(&clear)?.first(), Some(&48));
        assert_eq!(postcard::to_allocvec(&ClientMessage::MthopBusState)?, [25]);
        let state = MthopBusState::NotFound;
        let reply = postcard::to_allocvec(&DaemonMessage::MthopBusState { state })?;
        assert_eq!(reply.first(), Some(&24));
        let ask = ClientMessage::GetExactCommand {
            approval_id: ApprovalId(1),
            expected_payload_sha256: [0; 32],
        };
        assert_eq!(postcard::to_allocvec(&ask)?.first(), Some(&26));
        let reply = postcard::to_allocvec(&DaemonMessage::ExactCommand {
            approval_id: ApprovalId(1),
            payload_sha256: [0; 32],
            command: None,
        })?;
        assert_eq!(reply.first(), Some(&25));
        let request = ClientMessage::ListMthopPeerLocations;
        assert_eq!(postcard::to_allocvec(&request)?, [27]);
        let reply = DaemonMessage::MthopPeerLocations { peers: Vec::new() };
        assert_eq!(postcard::to_allocvec(&reply)?.first(), Some(&26));
        assert_eq!(MTHOP_PEER_LOCATIONS_MIN_MINOR, 9);
        let request = ClientMessage::ForgetMthopSessions {
            sessions: Vec::new(),
        };
        assert_eq!(postcard::to_allocvec(&request)?, [28, 0]);
        let reply = DaemonMessage::MthopSessionsForgotten {
            results: Vec::new(),
        };
        assert_eq!(postcard::to_allocvec(&reply)?.first(), Some(&27));
        assert_eq!(MTHOP_FORGET_MIN_MINOR, 10);
        assert_eq!(
            postcard::to_allocvec(&ClientMessage::ListMthopResumable)?,
            [29]
        );
        let request = ClientMessage::ResumeMthopSession {
            session: MthopResumeRequest {
                key: 1,
                last_used_at_ms: 2,
            },
            size: TerminalSize {
                cols: 80,
                rows: 24,
                pixel_width: 0,
                pixel_height: 0,
            },
        };
        assert_eq!(postcard::to_allocvec(&request)?, [30, 1, 2, 80, 24, 0, 0]);
        let reply = DaemonMessage::MthopResumableSessions {
            sessions: Vec::new(),
        };
        assert_eq!(postcard::to_allocvec(&reply)?, [28, 0]);
        let reply = DaemonMessage::MthopSessionResumed {
            outcome: MthopResumeOutcome::Refused(MthopResumeRefusal::AlreadyResuming(Some(
                PaneId(3),
            ))),
        };
        assert_eq!(postcard::to_allocvec(&reply)?, [29, 1, 6, 1, 3]);
        assert_eq!(MTHOP_RESUME_MIN_MINOR, 11);
        let request = ClientMessage::ReadMthopQuota { refresh: true };
        assert_eq!(postcard::to_allocvec(&request)?, [31, 1]);
        let request = ClientMessage::ResumeMthopSessionOn {
            session: MthopResumeRequest {
                key: 1,
                last_used_at_ms: 2,
            },
            size: TerminalSize {
                cols: 80,
                rows: 24,
                pixel_width: 0,
                pixel_height: 0,
            },
            account: "a".to_owned(),
        };
        assert_eq!(
            postcard::to_allocvec(&request)?,
            [32, 1, 2, 80, 24, 0, 0, 1, b'a']
        );
        let reply = DaemonMessage::MthopQuota {
            quota: MthopQuota::TooOld,
        };
        assert_eq!(postcard::to_allocvec(&reply)?, [30, 2]);
        assert_eq!(MTHOP_QUOTA_MIN_MINOR, 12);
        assert_eq!(
            postcard::to_allocvec(&ClientMessage::ReadMthopDismissSupport)?,
            [33]
        );
        let request = ClientMessage::DismissMthopQuestions {
            questions: vec![MthopDismissRequest {
                ask_id: "a".to_owned(),
                title: "b".to_owned(),
                created_at_ms: 2,
            }],
        };
        assert_eq!(
            postcard::to_allocvec(&request)?,
            [34, 1, 1, b'a', 1, b'b', 2]
        );
        let reply = DaemonMessage::MthopDismissSupport {
            support: MthopDismissSupport::TooOld,
        };
        assert_eq!(postcard::to_allocvec(&reply)?, [31, 2]);
        let reply = DaemonMessage::MthopQuestionsDismissed {
            reply: MthopDismissReply::Busy,
        };
        assert_eq!(postcard::to_allocvec(&reply)?, [32, 3]);
        assert_eq!(MTHOP_DISMISS_MIN_MINOR, 13);
        let request = ClientMessage::ScrollPane {
            pane_id: PaneId(1),
            to: ScrollTo::Rows(-3),
        };
        assert_eq!(postcard::to_allocvec(&request)?, [35, 1, 0, 5]);
        assert_eq!(SCROLL_MIN_MINOR, 14);
        let request = ClientMessage::MouseInput {
            pane_id: PaneId(1),
            input: MouseInput::Release {
                button: MouseButton::Right,
                at: MousePosition {
                    col: 2,
                    row: 3,
                    x: 4,
                    y: 5,
                },
                mods: KeyModifiers::default(),
            },
        };
        assert_eq!(
            postcard::to_allocvec(&request)?,
            [36, 1, 1, 2, 2, 3, 4, 5, 0, 0, 0, 0]
        );
        assert_eq!(MOUSE_MIN_MINOR, 15);
        let request = ClientMessage::SpawnPaneTagged {
            request: SpawnPaneRequest {
                cwd: None,
                shell: None,
                args: Vec::new(),
                env: Vec::new(),
                size: TerminalSize {
                    cols: 80,
                    rows: 24,
                    pixel_width: 0,
                    pixel_height: 0,
                },
            },
            tag: 7,
        };
        let bytes = postcard::to_allocvec(&request)?;
        assert_eq!((bytes.first(), bytes.last()), (Some(&37), Some(&7)));
        assert_eq!(postcard::to_allocvec(&ClientMessage::ListPaneTags)?, [38]);
        let reply = DaemonMessage::PaneTags {
            tags: vec![(PaneId(3), 7)],
        };
        assert_eq!(postcard::to_allocvec(&reply)?, [33, 1, 3, 7]);
        assert_eq!(PANE_TAGS_MIN_MINOR, 16);
        let request = ClientMessage::ListMthopSessionAccounts;
        assert_eq!(postcard::to_allocvec(&request)?, [40]);
        let reply = DaemonMessage::MthopSessionAccounts {
            sessions: vec![MthopSessionAccount {
                key: 1,
                account: "a".to_owned(),
            }],
        };
        assert_eq!(postcard::to_allocvec(&reply)?, [35, 1, 1, 1, b'a']);
        assert_eq!(MTHOP_SESSION_ACCOUNTS_MIN_MINOR, 18);
        let request = ClientMessage::FindInPane {
            pane_id: PaneId(1),
            query: "a".to_owned(),
            case_sensitive: true,
            step: FindStep::Nearest,
        };
        assert_eq!(postcard::to_allocvec(&request)?, [41, 1, 1, b'a', 1, 0]);
        let reply = DaemonMessage::FindResult {
            pane_id: PaneId(1),
            outcome: FindOutcome::Stopped,
        };
        assert_eq!(postcard::to_allocvec(&reply)?, [36, 1, 1]);
        assert_eq!(FIND_MIN_MINOR, 19);
        let settings = DaemonSettings {
            history_bytes: Some(1),
            approval_wait_ms: None,
        };
        let request = ClientMessage::SetDaemonSettings(settings);
        assert_eq!(postcard::to_allocvec(&request)?, [42, 1, 1, 0]);
        let request = ClientMessage::GetDaemonSettings;
        assert_eq!(postcard::to_allocvec(&request)?, [43]);
        let reply = DaemonMessage::DaemonSettings(settings);
        assert_eq!(postcard::to_allocvec(&reply)?, [37, 1, 1, 0]);
        assert_eq!(DAEMON_SETTINGS_MIN_MINOR, 20);
        let request = ClientMessage::ReadAgentStates;
        assert_eq!(postcard::to_allocvec(&request)?, [44]);
        let reply = DaemonMessage::AgentStates {
            reports: Vec::new(),
            waits: vec![PaneWait {
                pane_id: PaneId(3),
                since_ms: 7,
            }],
        };
        assert_eq!(postcard::to_allocvec(&reply)?, [38, 0, 1, 3, 7]);
        assert_eq!(PANE_WAITS_MIN_MINOR, 21);
        const { assert!(PROTOCOL_MINOR >= LIST_PACKS_MIN_MINOR) };
        const { assert!(PROTOCOL_MINOR >= DAEMON_INFO_MIN_MINOR) };
        const { assert!(PROTOCOL_MINOR >= EXACT_COMMAND_MIN_MINOR) };
        Ok(())
    }
}
