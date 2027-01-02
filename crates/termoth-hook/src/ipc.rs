use std::fmt;
use std::time::Duration;

use termoth_daemon::{
    DaemonError, IpcEndpoint, SHUTDOWN_SUPERSEDE_REASON, SHUTTING_DOWN_CODE, connect_endpoint,
    read_framed, write_framed,
};
use termoth_protocol::{
    ApprovalId, ApprovalOutcome, ClientMessage, ClientRequest, DaemonMessage, Envelope,
    ExactCommand, HookDetail, HookEventNotice, MAX_APPROVAL_TIMEOUT_MS, SubmitApprovalRequest,
};

/// Upper bound on unsolicited broadcast frames (`req_id == 0`) skipped while awaiting a correlated
/// reply over the local IPC connection.
pub const MAX_UNSOLICITED_FRAMES: usize = 1024;

/// Maximum time spent sending a non-blocking informational hook event (`PostToolUse`, `Stop`,
/// `Notification`) so informational hooks never stall an external agent CLI.
const MAX_INFO_HOOK_TIMEOUT: Duration = Duration::from_millis(500);

/// Correlated approval outcome returned by `termothd` for a submitted hook request.
///
/// The optional `reason` string is redacted in [`fmt::Debug`] output so structured logs never
/// expose user or daemon reason text.
#[derive(Clone, PartialEq, Eq)]
pub struct ApprovalSubmissionResult {
    pub approval_id: ApprovalId,
    pub outcome: ApprovalOutcome,
    pub reason: Option<String>,
}

impl fmt::Debug for ApprovalSubmissionResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalSubmissionResult")
            .field("approval_id", &self.approval_id)
            .field("outcome", &self.outcome)
            .field("reason_len", &self.reason.as_ref().map(String::len))
            .finish()
    }
}

/// Errors encountered while exchanging framed messages with `termothd` over owner-only local IPC.
///
/// The hook runner converts every variant but [`HookIpcError::Unanswered`] to `{}` (fail-closed
/// passthrough).
#[derive(Debug, thiserror::Error)]
pub enum HookIpcError {
    #[error("local IPC transport error: {0}")]
    Daemon(#[from] DaemonError),
    #[error("daemon disconnected before returning a reply")]
    Disconnected,
    #[error("approval exchange timed out")]
    TimedOut,
    /// The ask was sent and nobody can answer it any more: the time ran out, or the daemon went
    /// away. A daemon that could not be reached is not this.
    #[error("the submitted approval got no answer")]
    Unanswered,
    #[error("daemon returned error code `{code}`")]
    Remote { code: String },
    #[error("daemon replied with mismatched request id (expected {expected}, got {actual})")]
    MismatchedRequestId { expected: u64, actual: u64 },
    #[error("daemon returned an unexpected reply variant")]
    UnexpectedReply,
    #[error("exceeded unsolicited broadcast frame limit while waiting for approval outcome")]
    TooManyUnsolicitedFrames,
}

/// Submits a redacted [`SubmitApprovalRequest`] to `termothd` over the owner-only local IPC
/// endpoint (Unix domain socket `0600` in `0700` dir or Windows owner-only DACL named pipe) and
/// waits strictly up to `request.timeout_ms` for the correlated [`ApprovalSubmissionResult`].
pub async fn submit_approval(
    endpoint: &IpcEndpoint,
    request: SubmitApprovalRequest,
    hook_detail: Option<HookDetail>,
    exact: Option<ExactCommand>,
) -> Result<ApprovalSubmissionResult, HookIpcError> {
    let clamped_ms = request.timeout_ms.clamp(1, MAX_APPROVAL_TIMEOUT_MS);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(clamped_ms);

    let mut stream = tokio::time::timeout_at(deadline, connect_endpoint(endpoint))
        .await
        .map_err(|_| HookIpcError::TimedOut)??;

    let request_id: u64 = 1;
    let msg = ClientMessage::SubmitApproval(request);
    let lane = msg.default_lane();
    let envelope = Envelope::new(
        request_id,
        ClientRequest {
            message: msg,
            hook_detail,
            exact,
        },
    );

    tokio::time::timeout_at(deadline, write_framed(&mut stream, lane, &envelope))
        .await
        .map_err(|_| HookIpcError::TimedOut)??;

    let mut unsolicited_seen: usize = 0;
    loop {
        // The time running out, a closed connection and a reply cut short all leave it unanswered.
        let Ok(Ok(Some((_lane, env)))) =
            tokio::time::timeout_at(deadline, read_framed::<_, DaemonMessage>(&mut stream)).await
        else {
            return Err(HookIpcError::Unanswered);
        };

        if env.req_id == 0 {
            unsolicited_seen += 1;
            if unsolicited_seen > MAX_UNSOLICITED_FRAMES {
                return Err(HookIpcError::TooManyUnsolicitedFrames);
            }
            continue;
        }

        if env.req_id != request_id {
            return Err(HookIpcError::MismatchedRequestId {
                expected: request_id,
                actual: env.req_id,
            });
        }

        return match env.payload {
            DaemonMessage::ApprovalSubmissionOutcome {
                outcome: ApprovalOutcome::Superseded,
                reason: Some(reason),
                ..
            } if reason == SHUTDOWN_SUPERSEDE_REASON => Err(HookIpcError::Unanswered),
            DaemonMessage::Error { code, .. } if code == SHUTTING_DOWN_CODE => {
                Err(HookIpcError::Unanswered)
            }
            DaemonMessage::ApprovalSubmissionOutcome {
                approval_id,
                outcome,
                reason,
            } => Ok(ApprovalSubmissionResult {
                approval_id,
                outcome,
                reason,
            }),
            DaemonMessage::Error { code, .. } => Err(HookIpcError::Remote { code }),
            _ => Err(HookIpcError::UnexpectedReply),
        };
    }
}

/// Emits a redacted informational [`HookEventNotice`] (`PostToolUse`, `Stop`, `Notification`) to
/// `termothd` over owner-only local IPC with a short non-blocking cap.
pub async fn emit_hook_event(
    endpoint: &IpcEndpoint,
    notice: HookEventNotice,
    hook_detail: Option<HookDetail>,
    timeout: Duration,
) -> Result<(), HookIpcError> {
    let capped = timeout.min(MAX_INFO_HOOK_TIMEOUT);
    let deadline = tokio::time::Instant::now() + capped;

    let mut stream = tokio::time::timeout_at(deadline, connect_endpoint(endpoint))
        .await
        .map_err(|_| HookIpcError::TimedOut)??;

    let request_id: u64 = 1;
    let msg = ClientMessage::EmitHookEvent(notice);
    let lane = msg.default_lane();
    let envelope = Envelope::new(
        request_id,
        ClientRequest {
            message: msg,
            hook_detail,
            exact: None,
        },
    );

    tokio::time::timeout_at(deadline, write_framed(&mut stream, lane, &envelope))
        .await
        .map_err(|_| HookIpcError::TimedOut)??;

    // Await a prompt Ack or error reply within the short cap so Windows named pipes and Unix
    // sockets reliably flush the frame to the daemon and delivery failures surface in debug logs.
    let mut unsolicited_seen: usize = 0;
    loop {
        let maybe_frame =
            tokio::time::timeout_at(deadline, read_framed::<_, DaemonMessage>(&mut stream))
                .await
                .map_err(|_| HookIpcError::TimedOut)??;

        let Some((_lane, env)) = maybe_frame else {
            return Err(HookIpcError::Disconnected);
        };

        if env.req_id == 0 {
            unsolicited_seen += 1;
            if unsolicited_seen > MAX_UNSOLICITED_FRAMES {
                return Err(HookIpcError::TooManyUnsolicitedFrames);
            }
            continue;
        }

        if env.req_id != request_id {
            return Err(HookIpcError::MismatchedRequestId {
                expected: request_id,
                actual: env.req_id,
            });
        }

        return match env.payload {
            DaemonMessage::Ack => Ok(()),
            DaemonMessage::Error { code, .. } => Err(HookIpcError::Remote { code }),
            _ => Err(HookIpcError::UnexpectedReply),
        };
    }
}
