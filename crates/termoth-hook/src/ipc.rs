use std::fmt;
use std::io::ErrorKind;
use std::time::{Duration, Instant};

use termoth_daemon::{
    DaemonError, IpcEndpoint, IpcStream, connect_endpoint, read_framed, write_framed,
};
use termoth_protocol::{
    ApprovalId, ApprovalOutcome, AskContext, ClientMessage, ClientRequest,
    DAEMON_SETTINGS_MIN_MINOR, DaemonMessage, Envelope, ExactCommand, HookDetail, HookEventNotice,
    MAX_APPROVAL_TIMEOUT_MS, SubmitApprovalRequest,
};

/// Upper bound on unsolicited broadcast frames (`req_id == 0`) skipped while awaiting a correlated
/// reply over the local IPC connection.
pub const MAX_UNSOLICITED_FRAMES: usize = 1024;

/// Maximum time spent sending a non-blocking informational hook event (`PostToolUse`, `Stop`,
/// `Notification`) so informational hooks never stall an external agent CLI.
pub(crate) const MAX_INFO_HOOK_TIMEOUT: Duration = Duration::from_millis(500);

/// An ask sent with less than this left of its wait was not given to a person to answer.
const MIN_ANSWER_TIME: Duration = Duration::from_secs(2);

/// A wait up to this is a short one that was chosen, and what is left of it is not judged.
const MAX_SHORT_WAIT: Duration = Duration::from_secs(4);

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
/// For an ask, [`HookIpcError::NoDaemon`] decides nothing, [`HookIpcError::Unanswered`] is the
/// ordinary timeout and every other variant is a failure, never answered with `{}` where the agent
/// can be told otherwise: see [`crate::answer_for`].
#[derive(Debug, thiserror::Error)]
pub enum HookIpcError {
    #[error("local IPC transport error: {0}")]
    Daemon(#[from] DaemonError),
    #[error("daemon disconnected before returning a reply")]
    Disconnected,
    #[error("approval exchange timed out")]
    TimedOut,
    /// The daemon showed the ask and the time to answer it ran out.
    #[error("the submitted approval got no answer")]
    Unanswered,
    /// Nothing listens at the endpoint: the daemon is not running, or Termoth is not installed.
    #[error("no daemon is running")]
    NoDaemon,
    #[error("daemon returned error code `{code}`")]
    Remote { code: String },
    #[error("daemon replied with mismatched request id (expected {expected}, got {actual})")]
    MismatchedRequestId { expected: u64, actual: u64 },
    #[error("daemon returned an unexpected reply variant")]
    UnexpectedReply,
    #[error("exceeded unsolicited broadcast frame limit while waiting for approval outcome")]
    TooManyUnsolicitedFrames,
}

/// Whether a connection failed for want of a daemon, and not for anything wrong with one.
fn is_no_daemon(err: &DaemonError) -> bool {
    matches!(err, DaemonError::Io(io) if matches!(
        io.kind(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused
    ))
}

/// Whether nothing listens at `endpoint`. A daemon that is slow or refused for safety is not that.
pub(crate) async fn daemon_absent(endpoint: &IpcEndpoint) -> bool {
    matches!(
        tokio::time::timeout(MAX_INFO_HOOK_TIMEOUT, connect_endpoint(endpoint)).await,
        Ok(Err(err)) if is_no_daemon(&err)
    )
}

/// One owner-only connection and the requests made on it, one at a time.
pub(crate) struct Exchange {
    stream: IpcStream,
    last_request_id: u64,
    unsolicited_seen: usize,
    /// The digest of the approval asked on this connection.
    awaited: Option<[u8; 32]>,
    /// Whether the daemon broadcast that approval, the proof that it took it and showed it.
    shown: bool,
}

impl Exchange {
    async fn connect(endpoint: &IpcEndpoint) -> Result<Self, HookIpcError> {
        Ok(Self {
            stream: connect_endpoint(endpoint).await.map_err(|err| {
                if is_no_daemon(&err) {
                    HookIpcError::NoDaemon
                } else {
                    err.into()
                }
            })?,
            last_request_id: 0,
            unsolicited_seen: 0,
            awaited: None,
            shown: false,
        })
    }

    /// Sends `request` and returns its reply. A caller that gives up part way must drop the
    /// connection: a frame may be half read.
    async fn ask(&mut self, request: ClientRequest) -> Result<DaemonMessage, HookIpcError> {
        self.last_request_id += 1;
        let request_id = self.last_request_id;
        let lane = request.message.default_lane();
        if let ClientMessage::SubmitApproval(approval) = &request.message {
            self.awaited = Some(approval.payload_sha256);
        }
        let envelope = Envelope::new(request_id, request);
        write_framed(&mut self.stream, lane, &envelope).await?;

        loop {
            let Some((_lane, env)) = read_framed::<_, DaemonMessage>(&mut self.stream).await?
            else {
                return Err(HookIpcError::Disconnected);
            };

            if env.req_id == 0 {
                // shortcut: another connection's ask with the very same payload bytes counts
                // too; carry the approval id in the protocol if agents come to repeat them.
                if let DaemonMessage::ApprovalRequest(approval) = &env.payload {
                    self.shown |= self.awaited == Some(approval.payload_sha256);
                }
                self.unsolicited_seen += 1;
                if self.unsolicited_seen > MAX_UNSOLICITED_FRAMES {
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

            return Ok(env.payload);
        }
    }

    async fn settings_wait(&mut self) -> Result<Option<u64>, HookIpcError> {
        let DaemonMessage::Pong { proto_minor, .. } = self.ask(bare(ClientMessage::Ping)).await?
        else {
            return Err(HookIpcError::UnexpectedReply);
        };
        if proto_minor < DAEMON_SETTINGS_MIN_MINOR {
            return Ok(None);
        }
        match self.ask(bare(ClientMessage::GetDaemonSettings)).await? {
            DaemonMessage::DaemonSettings(settings) => Ok(settings.approval_wait_ms),
            _ => Err(HookIpcError::UnexpectedReply),
        }
    }
}

fn bare(message: ClientMessage) -> ClientRequest {
    ClientRequest {
        message,
        hook_detail: None,
        exact: None,
        context: None,
    }
}

/// Asks the daemon, within `limit`, how long it was set to wait for an approval. The connection
/// comes back for the approval, so that it takes no second place at the daemon. `None` when the
/// daemon did not answer, and the connection is then dropped.
pub(crate) async fn ask_approval_wait(
    endpoint: &IpcEndpoint,
    limit: Duration,
) -> Option<(Exchange, Option<u64>)> {
    tokio::time::timeout(limit, async {
        let mut exchange = Exchange::connect(endpoint).await.ok()?;
        let wait = exchange.settings_wait().await.ok()?;
        Some((exchange, wait))
    })
    .await
    .ok()?
}

/// Submits a redacted [`SubmitApprovalRequest`] to `termothd` over the owner-only local IPC
/// endpoint (Unix domain socket `0600` in `0700` dir or Windows owner-only DACL named pipe) and
/// waits strictly up to `request.timeout_ms` for the correlated [`ApprovalSubmissionResult`].
///
/// A time that runs out is [`HookIpcError::Unanswered`] only after the daemon broadcast the ask to
/// this connection too, else [`HookIpcError::TimedOut`]: a daemon that hangs, or a broadcast it
/// dropped, is a failure and never taken for a person who did not answer. So is a wait over
/// `MAX_SHORT_WAIT` with less than `MIN_ANSWER_TIME` left when the request is sent.
pub async fn submit_approval(
    endpoint: &IpcEndpoint,
    request: SubmitApprovalRequest,
    hook_detail: Option<HookDetail>,
    exact: Option<ExactCommand>,
) -> Result<ApprovalSubmissionResult, HookIpcError> {
    let wait = Duration::from_millis(request.timeout_ms.clamp(1, MAX_APPROVAL_TIMEOUT_MS));
    let deadline = Instant::now() + wait;
    submit_approval_on(
        None,
        endpoint,
        request,
        hook_detail,
        (exact, None),
        deadline,
    )
    .await
}

/// [`submit_approval`], on `open` when there is a connection already, until `deadline`. The daemon
/// is given what is left of it when the request is sent.
pub(crate) async fn submit_approval_on(
    open: Option<Exchange>,
    endpoint: &IpcEndpoint,
    mut request: SubmitApprovalRequest,
    hook_detail: Option<HookDetail>,
    (exact, context): (Option<ExactCommand>, Option<AskContext>),
    deadline: Instant,
) -> Result<ApprovalSubmissionResult, HookIpcError> {
    let deadline = tokio::time::Instant::now() + deadline.saturating_duration_since(Instant::now());

    let mut exchange = match open {
        Some(exchange) => exchange,
        None => tokio::time::timeout_at(deadline, Exchange::connect(endpoint))
            .await
            .map_err(|_| HookIpcError::TimedOut)??,
    };
    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
    // The time went before the ask was sent, so its running out says nothing of the person.
    let used_up =
        Duration::from_millis(request.timeout_ms) > MAX_SHORT_WAIT && left < MIN_ANSWER_TIME;
    request.timeout_ms = u64::try_from(left.as_millis())
        .unwrap_or(u64::MAX)
        .clamp(1, MAX_APPROVAL_TIMEOUT_MS);
    let ask = exchange.ask(ClientRequest {
        message: ClientMessage::SubmitApproval(request),
        hook_detail,
        exact,
        context,
    });
    let reply = match tokio::time::timeout_at(deadline, ask).await {
        Ok(reply) => reply?,
        Err(_) if exchange.shown && !used_up => return Err(HookIpcError::Unanswered),
        Err(_) => return Err(HookIpcError::TimedOut),
    };

    match reply {
        DaemonMessage::ApprovalSubmissionOutcome {
            outcome: ApprovalOutcome::TimedOut,
            ..
        } if used_up => Err(HookIpcError::TimedOut),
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
            context: None,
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

#[cfg(test)]
mod tests {
    use std::error::Error;

    use termoth_daemon::IpcListener;
    use termoth_protocol::ApprovalRiskLevel;

    use super::*;

    /// A long wait with less than `MIN_ANSWER_TIME` left was never a person's to answer.
    #[tokio::test(flavor = "current_thread")]
    async fn a_long_wait_sent_with_its_time_used_up_is_not_unanswered() -> Result<(), Box<dyn Error>>
    {
        let dir = std::env::temp_dir().join(format!("tmh-used-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let endpoint = IpcEndpoint::from_path(dir.join("s").join("h.sock"));
        let listener = IpcListener::bind(endpoint.clone()).await?;
        let daemon = tokio::spawn(async move {
            let mut stream = listener.accept().await?;
            let Some((_lane, env)) = read_framed::<_, ClientRequest>(&mut stream).await? else {
                return Err("expected SubmitApproval frame".into());
            };
            let reply = DaemonMessage::ApprovalSubmissionOutcome {
                approval_id: ApprovalId(1),
                outcome: ApprovalOutcome::TimedOut,
                reason: None,
            };
            write_framed(
                &mut stream,
                reply.default_lane(),
                &Envelope::new(env.req_id, reply),
            )
            .await?;
            let _ = read_framed::<_, ClientRequest>(&mut stream).await;
            Ok::<(), Box<dyn Error + Send + Sync>>(())
        });
        let request = SubmitApprovalRequest {
            pane_id: None,
            agent_kind: "agy".to_owned(),
            hook_event: "PreToolUse".to_owned(),
            summary: "Bash".to_owned(),
            redacted_command: "true".to_owned(),
            payload_sha256: [0; 32],
            risk_level: ApprovalRiskLevel::Normal,
            reason: String::new(),
            timeout_ms: 25_000,
        };
        let deadline = Instant::now() + Duration::from_millis(1_900);

        let result =
            submit_approval_on(None, &endpoint, request, None, (None, None), deadline).await;

        daemon.abort();
        std::fs::remove_dir_all(&dir)?;
        assert!(matches!(result, Err(HookIpcError::TimedOut)), "{result:?}");
        Ok(())
    }
}
