#![forbid(unsafe_code)]

//! Versioned binary IPC framing and message schemas for Termoth.
//!
//! Wire layout:
//! `[payload_len: u32 LE][lane: u8][magic: 4B][proto_major: u16 LE][proto_minor: u16 LE][req_id: u64 LE][postcard T]`,
//! bounded strictly by [`MAX_FRAME_BYTES`] (16 MiB) and validated against
//! [`MAGIC`] (`TMTH`) and [`PROTOCOL_MAJOR`] before deserializing `T`.

mod frame;
mod messages;

pub use frame::{
    ENVELOPE_HEADER_LEN, Envelope, EnvelopeHeader, FRAME_HEADER_LEN, FrameHeader, Lane, MAGIC,
    MAX_FRAME_BYTES, PROTOCOL_MAJOR, PROTOCOL_MINOR, decode_frame, decode_payload, encode_frame,
};
pub use messages::{
    ApprovalDecision, ApprovalId, ApprovalRequest, ApprovalRiskLevel, ClientMessage, CtlRequest,
    CtlResponse, DaemonMessage, HookEventNotice, KeyEvent, KeyModifiers, PaneId, PanePidInfo,
    PaneStatus, PaneStatusUpdate, PaneSummary, RenderDeltaPayload, SpawnPaneRequest, TerminalSize,
};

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
}
