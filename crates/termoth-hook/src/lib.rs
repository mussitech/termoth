#![forbid(unsafe_code)]

//! Fail-closed external agent hook bridge (`termoth-hook`) over owner-only `termothd` local IPC.
//!
//! Architecture invariants:
//! - **Zero TCP ports**: Communicates strictly over `termoth-daemon`'s owner-only Unix domain
//!   socket (`0600` in `0700` dir) or Windows named pipe (protected current-user-SID DACL).
//! - **Never auto-approve**: Any transport outage, security validation failure,
//!   oversized/malformed stdin payload, daemon `Error` or `Superseded` returns `{}` so the
//!   invoking agent CLI applies its own permission rules. An ask Termoth held and nobody answered,
//!   in time or before the daemon went away, tells the agent to ask the person, where it has such
//!   an answer.
//! - **A denial denies**: each agent gets the format it reads, see [`decision`].
//! - **Redaction-first & CAS SHA-256**: Computes `payload_sha256` on the raw stdin bytes BEFORE
//!   redaction so compare-and-swap binds the exact underlying payload, then redacts all text
//!   fields through `termoth-redact` BEFORE UTF-8 boundary truncation.

pub mod decision;
mod exact;
pub mod ipc;
pub mod payload;

use std::time::Duration;

use termoth_daemon::{DaemonClient, IpcEndpoint, default_ipc_endpoint};
use termoth_protocol::{ApprovalOutcome, MAX_APPROVAL_TIMEOUT_MS, PaneId};
use termoth_redact::{Redactor, RiskClassifier};

pub use decision::{
    FAIL_CLOSED_PASSTHROUGH_JSON, HookAnswer, MAX_DECISION_REASON_BYTES, hook_answer,
    hook_answer_with_redactor,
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

/// Runs the full fail-closed hook pipeline on raw stdin bytes and returns the agent's answer.
///
/// Never panics and never returns an approval decision on error: every failure path resolves to
/// [`HookAnswer::passthrough`].
pub async fn run_hook_bytes(raw_stdin: &[u8], options: &HookRunOptions) -> HookAnswer {
    run_hook_bytes_after(raw_stdin, options, Duration::ZERO).await
}

/// [`run_hook_bytes`] for a caller that already `spent` time waiting on the daemon, which comes
/// out of the time an informational event may take.
pub async fn run_hook_bytes_after(
    raw_stdin: &[u8],
    options: &HookRunOptions,
    spent: Duration,
) -> HookAnswer {
    if raw_stdin.len() > MAX_HOOK_STDIN_BYTES {
        tracing::debug!(
            max_bytes = MAX_HOOK_STDIN_BYTES,
            "rejecting oversized hook stdin payload fail-closed"
        );
        return HookAnswer::passthrough();
    }

    let (redactor, classifier) = match (Redactor::new(), RiskClassifier::new()) {
        (Ok(r), Ok(c)) => (r, c),
        _ => {
            tracing::debug!("failed to initialize redactor/classifier; falling back fail-closed");
            return HookAnswer::passthrough();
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
            return HookAnswer::passthrough();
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
                return HookAnswer::passthrough();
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
            HookAnswer::passthrough()
        }
        PreparedHook::Approval {
            agent,
            event,
            request,
        } => match submit_approval(
            &endpoint,
            request,
            Some(detail),
            exact::exact_command(raw_stdin),
        )
        .await
        {
            Ok(result) => hook_answer_with_redactor(
                agent,
                &event,
                result.outcome,
                result.reason.as_deref(),
                &redactor,
            ),
            Err(HookIpcError::Unanswered) => {
                tracing::debug!("the held ask got no answer");
                hook_answer_with_redactor(agent, &event, ApprovalOutcome::TimedOut, None, &redactor)
            }
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "approval IPC exchange failed; falling back fail-closed"
                );
                HookAnswer::passthrough()
            }
        },
    }
}
