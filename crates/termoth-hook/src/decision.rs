//! What each agent reads back from a hook, and nothing more than it reads.
//!
//! The formats differ, and an answer an agent cannot parse does not block the tool:
//! - Claude Code (2.1.358): `hookSpecificOutput`; exit 2 blocks a `PreToolUse` call.
//! - Codex (0.169.0): `hookSpecificOutput`, unknown fields rejected, no `allow` or `ask` on
//!   `PreToolUse`; exit 2 with a reason on stderr blocks both events.
//! - Antigravity `agy` (1.6.7): a top-level `decision`; any non-zero exit is ignored, so a
//!   denial must exit 0.

use serde::Serialize;
use termoth_protocol::ApprovalOutcome;
use termoth_redact::Redactor;

use crate::payload::{HookAgent, HookEventKind, redact_sanitize_and_bound_line};

/// "No decision": what is printed on any error, supersession or daemon outage, so the invoking
/// agent applies its own permission rules. It is not a denial, and never an approval.
pub const FAIL_CLOSED_PASSTHROUGH_JSON: &str = "{}";

/// Maximum byte length of a single-line redacted denial reason emitted by the hook.
pub const MAX_DECISION_REASON_BYTES: usize = 1024;

const DEFAULT_DENY_REASON: &str = "Denied by user in Termoth";
const UNANSWERED_REASON: &str = "No answer in Termoth";

/// What one hook invocation tells its agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookAnswer {
    /// The JSON line for stdout.
    pub stdout: String,
    /// Set when the hook must also block by exit code: this goes to stderr and it exits 2.
    pub block_reason: Option<String>,
}

impl HookAnswer {
    /// The answer that decides nothing.
    #[must_use]
    pub fn passthrough() -> Self {
        Self::print(FAIL_CLOSED_PASSTHROUGH_JSON.to_owned())
    }

    const fn print(stdout: String) -> Self {
        Self {
            stdout,
            block_reason: None,
        }
    }
}

#[derive(Serialize)]
struct HookSpecificOutput<T> {
    #[serde(rename = "hookSpecificOutput")]
    hook_specific_output: T,
}

#[derive(Serialize)]
struct PermissionRequestSpecific<'a> {
    #[serde(rename = "hookEventName")]
    hook_event_name: &'static str,
    decision: PermissionDecision<'a>,
}

#[derive(Serialize)]
struct PermissionDecision<'a> {
    behavior: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'a str>,
}

#[derive(Serialize)]
struct PreToolUseSpecific<'a> {
    #[serde(rename = "hookEventName")]
    hook_event_name: &'static str,
    #[serde(rename = "permissionDecision")]
    permission_decision: &'static str,
    #[serde(
        rename = "permissionDecisionReason",
        skip_serializing_if = "Option::is_none"
    )]
    permission_decision_reason: Option<&'a str>,
}

#[derive(Serialize)]
struct SimpleDecisionOutput<'a> {
    decision: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

#[derive(Clone, Copy)]
enum Verdict<'a> {
    Allow,
    Deny(&'a str),
    /// Termoth held the ask and nobody answered in time.
    Unanswered,
}

/// The answer `agent` reads for `outcome` of an ask raised by `event`.
///
/// [`ApprovalOutcome::TimedOut`] means Termoth held the ask and nobody answered: agents that can
/// be told to ask the person themselves are told so. `Superseded`, events that are not asks and a
/// redactor that cannot start all decide nothing.
#[must_use]
pub fn hook_answer(
    agent: HookAgent,
    event: &HookEventKind,
    outcome: ApprovalOutcome,
    reason: Option<&str>,
) -> HookAnswer {
    match Redactor::new() {
        Ok(redactor) => hook_answer_with_redactor(agent, event, outcome, reason, &redactor),
        Err(_) => HookAnswer::passthrough(),
    }
}

/// [`hook_answer`] with a pre-constructed [`Redactor`].
///
/// A denial reason is redacted through `redactor`, sanitized to single-line text free of control
/// characters, and truncated at a UTF-8 boundary to [`MAX_DECISION_REASON_BYTES`].
#[must_use]
pub fn hook_answer_with_redactor(
    agent: HookAgent,
    event: &HookEventKind,
    outcome: ApprovalOutcome,
    reason: Option<&str>,
    redactor: &Redactor,
) -> HookAnswer {
    if !event.requires_approval() {
        return HookAnswer::passthrough();
    }

    let denial;
    let verdict = match outcome {
        ApprovalOutcome::Approved => Verdict::Allow,
        ApprovalOutcome::Denied => {
            denial = sanitize_denial_reason(reason, redactor);
            Verdict::Deny(&denial)
        }
        ApprovalOutcome::TimedOut => Verdict::Unanswered,
        ApprovalOutcome::Superseded => return HookAnswer::passthrough(),
    };

    let pre_tool_use = *event == HookEventKind::PreToolUse;
    match agent {
        HookAgent::Claude if pre_tool_use => claude_pre_tool_use(verdict),
        // Claude's permission dialog is already on screen when nobody answers, and it does not
        // read exit 2 as a decision here.
        HookAgent::Claude => permission_request(verdict),
        HookAgent::Codex if pre_tool_use => codex_pre_tool_use(verdict),
        HookAgent::Codex => blocking(permission_request(verdict), verdict),
        // `PreToolUse` is the only event `agy` can be asked on, whatever the ask was labelled.
        HookAgent::Agy => agy(verdict),
        HookAgent::Generic => generic(verdict),
    }
}

fn claude_pre_tool_use(verdict: Verdict<'_>) -> HookAnswer {
    let (decision, reason) = match verdict {
        Verdict::Allow => ("allow", None),
        Verdict::Deny(reason) => ("deny", Some(reason)),
        Verdict::Unanswered => ("ask", Some(UNANSWERED_REASON)),
    };
    blocking(pre_tool_use_output(decision, reason), verdict)
}

fn codex_pre_tool_use(verdict: Verdict<'_>) -> HookAnswer {
    match verdict {
        Verdict::Deny(reason) => blocking(pre_tool_use_output("deny", Some(reason)), verdict),
        // Codex rejects `allow` and `ask` here: saying nothing is the only valid answer.
        Verdict::Allow | Verdict::Unanswered => HookAnswer::passthrough(),
    }
}

fn permission_request(verdict: Verdict<'_>) -> HookAnswer {
    let (behavior, message) = match verdict {
        Verdict::Allow => ("allow", None),
        Verdict::Deny(reason) => ("deny", Some(reason)),
        Verdict::Unanswered => return HookAnswer::passthrough(),
    };
    serialized(&HookSpecificOutput {
        hook_specific_output: PermissionRequestSpecific {
            hook_event_name: "PermissionRequest",
            decision: PermissionDecision { behavior, message },
        },
    })
}

fn agy(verdict: Verdict<'_>) -> HookAnswer {
    // Never `auto_approve`, which outlives this call. `force_ask` asks even where "Always Allow"
    // was chosen before.
    let (decision, reason) = match verdict {
        Verdict::Allow => ("allow", None),
        Verdict::Deny(reason) => ("deny", Some(reason)),
        Verdict::Unanswered => ("force_ask", Some(UNANSWERED_REASON)),
    };
    serialized(&SimpleDecisionOutput { decision, reason })
}

fn generic(verdict: Verdict<'_>) -> HookAnswer {
    let (decision, reason) = match verdict {
        Verdict::Allow => ("allow", None),
        Verdict::Deny(reason) => ("deny", Some(reason)),
        Verdict::Unanswered => return HookAnswer::passthrough(),
    };
    blocking(
        serialized(&SimpleDecisionOutput { decision, reason }),
        verdict,
    )
}

fn pre_tool_use_output(decision: &'static str, reason: Option<&str>) -> HookAnswer {
    serialized(&HookSpecificOutput {
        hook_specific_output: PreToolUseSpecific {
            hook_event_name: "PreToolUse",
            permission_decision: decision,
            permission_decision_reason: reason,
        },
    })
}

/// Adds the blocking exit code to a denial.
fn blocking(mut answer: HookAnswer, verdict: Verdict<'_>) -> HookAnswer {
    if let Verdict::Deny(reason) = verdict {
        answer.block_reason = Some(reason.to_owned());
    }
    answer
}

fn sanitize_denial_reason(raw: Option<&str>, redactor: &Redactor) -> String {
    match raw {
        Some(text) => {
            let cleaned = redact_sanitize_and_bound_line(text, redactor, MAX_DECISION_REASON_BYTES);
            if cleaned.is_empty() {
                DEFAULT_DENY_REASON.to_owned()
            } else {
                cleaned
            }
        }
        None => DEFAULT_DENY_REASON.to_owned(),
    }
}

fn serialized<T: Serialize>(value: &T) -> HookAnswer {
    serde_json::to_string(value).map_or_else(|_| HookAnswer::passthrough(), HookAnswer::print)
}
