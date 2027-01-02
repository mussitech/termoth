#![forbid(unsafe_code)]

//! Fail-closed external agent hook bridge (`termoth-hook`) over owner-only `termothd` local IPC.
//!
//! Architecture invariants:
//! - **Zero TCP ports**: Communicates strictly over `termoth-daemon`'s owner-only Unix domain
//!   socket (`0600` in `0700` dir) or Windows named pipe (protected current-user-SID DACL).
//! - **Fail-closed / never auto-approve**: Any transport outage, security validation failure,
//!   oversized/malformed stdin payload, daemon `Error`, `Superseded`, `TimedOut`, or local
//!   timeout returns `{}` so the invoking agent CLI falls back cleanly to its terminal prompt.
//! - **Redaction-first & CAS SHA-256**: Computes `payload_sha256` on the raw stdin bytes BEFORE
//!   redaction so compare-and-swap binds the exact underlying payload, then redacts all text
//!   fields through `termoth-redact` BEFORE UTF-8 boundary truncation.

pub mod decision;
mod exact;
pub mod ipc;
pub mod payload;

use std::time::Duration;

use termoth_daemon::{
    DaemonClient, IpcEndpoint, MAX_BROKER_APPROVAL_TIMEOUT_MS, default_ipc_endpoint,
};
use termoth_protocol::{MAX_APPROVAL_TIMEOUT_MS, PaneId};
use termoth_redact::{Redactor, RiskClassifier};

pub use decision::{
    FAIL_CLOSED_PASSTHROUGH_JSON, MAX_DECISION_REASON_BYTES, format_decision_json,
    format_decision_json_with_redactor,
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
    /// endpoint and [`DEFAULT_HOOK_TIMEOUT_MS`].
    #[must_use]
    pub fn new(agent: HookAgent) -> Self {
        Self {
            agent,
            event_override: None,
            pane_id: None,
            timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
            endpoint: None,
        }
    }
}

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

/// How long the daemon has to say how long an approval waits.
const DAEMON_WAIT_TIMEOUT: Duration = Duration::from_millis(500);

/// Runs the full fail-closed hook pipeline on raw stdin bytes and returns the exact stdout JSON.
///
/// Never panics and never returns an approval decision on error: every failure path resolves to
/// [`FAIL_CLOSED_PASSTHROUGH_JSON`] (`{}`).
pub async fn execute_hook_bytes(raw_stdin: &[u8], options: &HookRunOptions) -> String {
    run_hook(raw_stdin, options, Duration::ZERO, None).await
}

/// [`execute_hook_bytes`] for a caller that already `spent` time waiting on the daemon, which comes
/// out of the time an informational event may take.
pub async fn execute_hook_bytes_after(
    raw_stdin: &[u8],
    options: &HookRunOptions,
    spent: Duration,
) -> String {
    run_hook(raw_stdin, options, spent, None).await
}

/// [`execute_hook_bytes_after`], except that an approval waits as long as the daemon was set to,
/// and `options.timeout_ms` only when it was set to nothing or does not answer.
pub async fn execute_hook_bytes_with_daemon_wait(
    raw_stdin: &[u8],
    options: &HookRunOptions,
    spent: Duration,
) -> String {
    run_hook(raw_stdin, options, spent, Some(DAEMON_WAIT_TIMEOUT)).await
}

/// [`execute_hook_bytes_with_daemon_wait`] with another limit for the daemon's answer, so that a
/// test does not depend on how fast the machine is.
#[doc(hidden)]
pub async fn execute_hook_bytes_with_daemon_wait_within(
    raw_stdin: &[u8],
    options: &HookRunOptions,
    answer_limit: Duration,
) -> String {
    run_hook(raw_stdin, options, Duration::ZERO, Some(answer_limit)).await
}

async fn run_hook(
    raw_stdin: &[u8],
    options: &HookRunOptions,
    spent: Duration,
    daemon_answer_limit: Option<Duration>,
) -> String {
    if raw_stdin.len() > MAX_HOOK_STDIN_BYTES {
        tracing::debug!(
            max_bytes = MAX_HOOK_STDIN_BYTES,
            "rejecting oversized hook stdin payload fail-closed"
        );
        return FAIL_CLOSED_PASSTHROUGH_JSON.to_owned();
    }

    let (redactor, classifier) = match (Redactor::new(), RiskClassifier::new()) {
        (Ok(r), Ok(c)) => (r, c),
        _ => {
            tracing::debug!("failed to initialize redactor/classifier; falling back fail-closed");
            return FAIL_CLOSED_PASSTHROUGH_JSON.to_owned();
        }
    };

    let (prepared, detail) = match payload::prepare_with_detail(
        raw_stdin,
        options.agent,
        options.event_override.as_ref(),
        options.pane_id,
        options.timeout_ms,
        &redactor,
        &classifier,
    ) {
        Ok(action) => action,
        Err(err) => {
            tracing::debug!(error = %err, "hook payload preparation failed; falling back fail-closed");
            return FAIL_CLOSED_PASSTHROUGH_JSON.to_owned();
        }
    };

    let endpoint = match &options.endpoint {
        Some(ep) => ep.clone(),
        None => match default_ipc_endpoint() {
            Ok(ep) => ep,
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "failed to resolve default IPC endpoint; falling back fail-closed"
                );
                return FAIL_CLOSED_PASSTHROUGH_JSON.to_owned();
            }
        },
    };

    match prepared {
        PreparedHook::Informational { notice, .. } => {
            if let Some(notice) = notice {
                let timeout =
                    Duration::from_millis(options.timeout_ms.clamp(1, MAX_APPROVAL_TIMEOUT_MS))
                        .min(ipc::MAX_INFO_HOOK_TIMEOUT.saturating_sub(spent));
                if let Err(err) = emit_hook_event(&endpoint, notice, Some(detail), timeout).await {
                    tracing::debug!(
                        error = %err,
                        "informational hook event delivery failed; returning passthrough"
                    );
                }
            }
            FAIL_CLOSED_PASSTHROUGH_JSON.to_owned()
        }
        PreparedHook::Approval {
            agent,
            event,
            mut request,
        } => {
            let asked = match daemon_answer_limit {
                Some(limit) => ipc::ask_approval_wait(&endpoint, limit).await,
                None => None,
            };
            let open = asked.map(|(open, wait_ms)| {
                if let Some(wait_ms) = wait_ms {
                    request.timeout_ms = wait_ms.min(MAX_BROKER_APPROVAL_TIMEOUT_MS);
                }
                open
            });
            match ipc::submit_approval_on(
                open,
                &endpoint,
                request,
                Some(detail),
                exact::exact_command(raw_stdin),
            )
            .await
            {
                Ok(result) => format_decision_json_with_redactor(
                    agent,
                    &event,
                    result.outcome,
                    result.reason.as_deref(),
                    &redactor,
                ),
                Err(err) => {
                    tracing::debug!(
                        error = %err,
                        "approval IPC exchange failed; falling back fail-closed"
                    );
                    FAIL_CLOSED_PASSTHROUGH_JSON.to_owned()
                }
            }
        }
    }
}
