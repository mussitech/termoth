#![forbid(unsafe_code)]

//! Fail-closed external agent hook bridge (`termoth-hook`) over owner-only `termothd` local IPC.
//!
//! Architecture invariants:
//! - **Zero TCP ports**: Communicates strictly over `termoth-daemon`'s owner-only Unix domain
//!   socket (`0600` in `0700` dir) or Windows named pipe (protected current-user-SID DACL).
//! - **Never auto-approve**: only a person's approval in Termoth is told as one.
//! - **A held ask does not become "no decision"**: what the content or a failure of Termoth kept
//!   from the person goes back to them, or is blocked where the agent has no such answer. `{}` is
//!   for no daemon, events that are not asks, an ask answered in the agent's own question, and a
//!   wrong command line: see [`answer_for`].
//! - **A denial denies**: each agent gets the format it reads, see [`decision`].
//! - **Redaction-first & CAS SHA-256**: Computes `payload_sha256` on the raw stdin bytes BEFORE
//!   redaction so compare-and-swap binds the exact underlying payload, then redacts all text
//!   fields through `termoth-redact` BEFORE UTF-8 boundary truncation.

mod context;
pub mod decision;
mod exact;
pub mod ipc;
pub mod payload;
mod read_input;

use std::time::{Duration, Instant};

use termoth_daemon::{
    DaemonClient, IpcEndpoint, MAX_BROKER_APPROVAL_TIMEOUT_MS, default_ipc_endpoint,
};
use termoth_protocol::{AskContext, ExactCommand, HookDetail, MAX_APPROVAL_TIMEOUT_MS, PaneId};
use termoth_redact::{Redactor, RiskClassifier};

pub use decision::{
    Cause, FAIL_CLOSED_PASSTHROUGH_JSON, HookAnswer, MAX_DECISION_REASON_BYTES, answer_for,
    hook_answer, hook_answer_with_redactor,
};
pub use ipc::{
    ApprovalSubmissionResult, HookIpcError, MAX_UNSOLICITED_FRAMES, emit_hook_event,
    submit_approval,
};
pub use payload::{
    DEFAULT_HOOK_TIMEOUT_MS, HookAgent, HookEventKind, HookPayloadError, MAX_HOOK_STDIN_BYTES,
    PreparedHook, compute_payload_sha256, map_risk_level, prepare_hook_action, read_bounded_stdin,
    truncate_utf8_bytes,
};

/// Execution parameters for a single `termoth-hook` invocation.
#[derive(Debug, Clone)]
pub struct HookRunOptions {
    pub agent: HookAgent,
    pub event_override: Option<HookEventKind>,
    pub pane_id: Option<PaneId>,
    pub timeout_ms: u64,
    pub endpoint: Option<IpcEndpoint>,
}

impl HookRunOptions {
    /// Constructs default run options for `agent` using the platform's default owner-only IPC
    /// endpoint and [`HookAgent::default_timeout_ms`].
    #[must_use]
    pub fn new(agent: HookAgent) -> Self {
        Self {
            agent,
            event_override: None,
            pane_id: None,
            timeout_ms: agent.default_timeout_ms(),
            endpoint: None,
        }
    }
}

/// How long the daemon has to say how long an approval waits.
pub const DAEMON_WAIT_TIMEOUT: Duration = Duration::from_millis(500);

/// The pane named by a process's environment, if the daemon at `endpoint` is the one `instance`
/// names. Pane ids start over with each daemon, so without that match there is no pane.
pub async fn pane_of_daemon(
    endpoint: &IpcEndpoint,
    pane_id: PaneId,
    instance: Option<&str>,
) -> Option<PaneId> {
    let instance: u64 = instance?.parse().ok()?;
    let ask = async {
        let client = DaemonClient::connect(endpoint).await.ok()?;
        client.daemon_info().await.ok()?.instance_id
    };
    let running = tokio::time::timeout(PANE_CHECK_TIMEOUT, ask).await.ok()??;
    (running == instance).then_some(pane_id)
}

/// A daemon slower than this to say which it is gets an ask without a pane. It leaves an
/// informational event the other half of its time.
const PANE_CHECK_TIMEOUT: Duration = Duration::from_millis(250);

/// [`run_hook_bytes`] for callers that only read stdout.
pub async fn execute_hook_bytes(raw_stdin: &[u8], options: &HookRunOptions) -> String {
    run_hook_bytes(raw_stdin, options).await.stdout
}

/// Runs the full hook pipeline on raw stdin bytes and returns the agent's answer.
///
/// Never panics and never approves on an error: see [`answer_for`] for what each failure says.
pub async fn run_hook_bytes(raw_stdin: &[u8], options: &HookRunOptions) -> HookAnswer {
    run_hook_bytes_from(raw_stdin, options, Instant::now(), Duration::ZERO, None).await
}

/// [`execute_hook_bytes`], except that an approval waits as long as the daemon was set to, and
/// `options.timeout_ms` only when it was set to nothing or does not answer within `answer_limit`.
#[doc(hidden)]
pub async fn execute_hook_bytes_with_daemon_wait_within(
    raw_stdin: &[u8],
    options: &HookRunOptions,
    answer_limit: Duration,
) -> String {
    let started = Instant::now();
    let limit = Some(answer_limit);
    run_hook_bytes_from(raw_stdin, options, started, Duration::ZERO, limit)
        .await
        .stdout
}

/// [`run_hook_bytes`] for a process that `started` earlier. The time to answer an ask counts from
/// there, as the agent counts it; `pane_check`, the time already spent waiting on the daemon,
/// comes out of the time an informational event may take. With a `daemon_answer_limit`, the
/// wait for an approval is the one the daemon was set to, asked within that limit; `agy` still
/// gets no more than its default, as it stops a hook after 30 s and then runs the tool.
pub async fn run_hook_bytes_from(
    raw_stdin: &[u8],
    options: &HookRunOptions,
    started: Instant,
    pane_check: Duration,
    daemon_answer_limit: Option<Duration>,
) -> HookAnswer {
    if raw_stdin.len() > MAX_HOOK_STDIN_BYTES {
        tracing::debug!(max_bytes = MAX_HOOK_STDIN_BYTES, "oversized hook payload");
        return unsent_answer(raw_stdin, options, Cause::TooLarge).await;
    }

    let wait = Duration::from_millis(options.timeout_ms.clamp(1, MAX_APPROVAL_TIMEOUT_MS));
    let prepare = {
        let raw = raw_stdin.to_vec();
        let options = options.clone();
        move || prepare(&raw, &options)
    };
    // No work on the payload may outlast the time the agent gives the hook.
    let Some(prepared) = within(started + wait.max(MIN_PREPARE_TIME), prepare).await else {
        tracing::debug!("hook payload preparation did not end in time");
        return unsent_answer(raw_stdin, options, Cause::Failed).await;
    };
    let Prepared {
        action: (prepared, detail),
        exact,
        context,
        redactor,
    } = match prepared {
        Ok(prepared) => prepared,
        Err(err) => {
            tracing::debug!(error = %err, "hook payload preparation failed");
            let cause = match err {
                HookPayloadError::InvalidJson | HookPayloadError::NotJsonObject => {
                    Cause::Unreadable
                }
                HookPayloadError::StdinTooLarge { .. } => Cause::TooLarge,
                HookPayloadError::StdinIo(_) | HookPayloadError::Redact(_) => Cause::Failed,
            };
            return unsent_answer(raw_stdin, options, cause).await;
        }
    };

    match prepared {
        PreparedHook::Informational { notice, .. } => {
            if let (Some(notice), Some(endpoint)) = (notice, endpoint_of(options)) {
                let timeout =
                    Duration::from_millis(options.timeout_ms.clamp(1, MAX_APPROVAL_TIMEOUT_MS))
                        .min(ipc::MAX_INFO_HOOK_TIMEOUT.saturating_sub(pane_check));
                if let Err(err) = emit_hook_event(&endpoint, notice, Some(detail), timeout).await {
                    tracing::debug!(
                        error = %err,
                        "informational hook event delivery failed; returning passthrough"
                    );
                }
            }
            HookAnswer::passthrough()
        }
        PreparedHook::Approval {
            agent,
            event,
            mut request,
        } => {
            let Some(endpoint) = endpoint_of(options) else {
                return answer_for(agent, &event, Cause::Failed);
            };
            let mut open = None;
            if let Some(limit) = daemon_answer_limit {
                let cap = Duration::from_millis(match agent {
                    HookAgent::Agy => agent.default_timeout_ms(),
                    _ => MAX_BROKER_APPROVAL_TIMEOUT_MS,
                });
                let limit = limit.min(cap.saturating_sub(started.elapsed()));
                if let Some((exchange, set_ms)) = ipc::ask_approval_wait(&endpoint, limit).await {
                    if let Some(set_ms) = set_ms {
                        let set = Duration::from_millis(set_ms).min(cap);
                        request.timeout_ms = u64::try_from(set.as_millis()).unwrap_or(u64::MAX);
                    }
                    open = Some(exchange);
                }
            }
            let wait = request.timeout_ms.min(MAX_APPROVAL_TIMEOUT_MS);
            let deadline = started + Duration::from_millis(wait);
            // Nothing left to show it in: the time went before it could be sent.
            if deadline <= Instant::now() {
                return unsent_event_answer(options, &event, Cause::Failed).await;
            }
            let detail = Some(detail);
            let seen = (exact, context);
            match ipc::submit_approval_on(open, &endpoint, request, detail, seen, deadline).await {
                Ok(result) => hook_answer_with_redactor(
                    agent,
                    &event,
                    result.outcome,
                    result.reason.as_deref(),
                    &redactor,
                ),
                Err(err) => {
                    tracing::debug!(error = %err, "approval IPC exchange got no outcome");
                    let cause = match err {
                        HookIpcError::NoDaemon => Cause::Nothing,
                        HookIpcError::Unanswered => Cause::Unanswered,
                        _ => Cause::Failed,
                    };
                    answer_for(agent, &event, cause)
                }
            }
        }
    }
}

/// The preparation of a payload is given at least this, however short the chosen wait.
const MIN_PREPARE_TIME: Duration = Duration::from_secs(2);

/// What the work on a payload gives.
struct Prepared {
    action: (PreparedHook, HookDetail),
    exact: Option<ExactCommand>,
    context: Option<AskContext>,
    redactor: Redactor,
}

/// All the work on a payload whose time grows with it.
fn prepare(raw_stdin: &[u8], options: &HookRunOptions) -> Result<Prepared, HookPayloadError> {
    let redactor = Redactor::new()?;
    let classifier = RiskClassifier::new()?;
    let action = payload::prepare_with_detail(
        raw_stdin,
        options.agent,
        options.event_override.as_ref(),
        options.pane_id,
        options.timeout_ms,
        &redactor,
        &classifier,
    )?;
    let asks = matches!(action.0, PreparedHook::Approval { .. });
    let exact = asks
        .then(|| exact::exact_command(raw_stdin).or_else(|| read_input::read_input(raw_stdin)))
        .flatten();
    let context = asks.then(|| context::ask_context(raw_stdin)).flatten();
    Ok(Prepared {
        action,
        exact,
        context,
        redactor,
    })
}

/// Runs `work` on its own thread and waits for it until `deadline`. `None` when it has not ended by
/// then: the thread is left running, and ends with the process.
async fn within<T: Send + 'static>(
    deadline: Instant,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (done, result) = tokio::sync::oneshot::channel();
    // A main thread's usual size: the default for a spawned one is smaller than the work had there.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            // Nobody waits for a result that comes too late.
            let _ = done.send(work());
        })
        .ok()?;
    // The time left, not the instant: tokio's clock can differ from the one `deadline` was read on.
    let left = deadline.saturating_duration_since(Instant::now());
    tokio::time::timeout(left, result).await.ok()?.ok()
}

/// The answer for a payload that could not be sent to the daemon for `cause`. The event is the
/// override, else the one its bytes name, else taken to be a `PreToolUse`. With no daemon running
/// there is nothing Termoth holds, so nothing is decided.
pub async fn unsent_answer(
    raw_stdin: &[u8],
    options: &HookRunOptions,
    cause: Cause<'_>,
) -> HookAnswer {
    let event = options
        .event_override
        .clone()
        .or_else(|| payload::sniff_event(raw_stdin))
        .unwrap_or(HookEventKind::PreToolUse);
    unsent_event_answer(options, &event, cause).await
}

/// [`unsent_answer`] for an event that is already known.
async fn unsent_event_answer(
    options: &HookRunOptions,
    event: &HookEventKind,
    cause: Cause<'_>,
) -> HookAnswer {
    if !event.requires_approval() {
        return HookAnswer::passthrough();
    }
    if let Some(endpoint) = endpoint_of(options)
        && ipc::daemon_absent(&endpoint).await
    {
        return HookAnswer::passthrough();
    }
    answer_for(options.agent, event, cause)
}

fn endpoint_of(options: &HookRunOptions) -> Option<IpcEndpoint> {
    match &options.endpoint {
        Some(endpoint) => Some(endpoint.clone()),
        None => default_ipc_endpoint()
            .map_err(|err| tracing::debug!(error = %err, "no default IPC endpoint"))
            .ok(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn work_that_does_not_end_is_left_at_the_deadline() {
        // Held until the test ends, so the work cannot end before.
        let (release, held) = mpsc::channel::<()>();
        let stuck = within(Instant::now(), move || held.recv().is_ok()).await;
        assert_eq!(stuck, None);
        drop(release);
    }
}
