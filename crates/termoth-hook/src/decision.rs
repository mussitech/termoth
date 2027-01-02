//! What each agent reads back from a hook, and nothing more than it reads.
//!
//! The formats differ, and an answer an agent cannot parse does not block the tool:
//! - Claude Code (2.1.358): `hookSpecificOutput`; exit 2 blocks a `PreToolUse` call.
//! - Codex (0.169.0): `hookSpecificOutput`, unknown fields rejected, no `allow` or `ask` on
//!   `PreToolUse`; exit 2 with a reason on stderr blocks both events.
//! - Antigravity `agy` (1.6.7): a top-level `decision`; any non-zero exit is ignored, so a
//!   denial must exit 0.
//!
//! [`answer_for`] is the one table of what each agent is told, by event and [`Cause`].

use serde::Serialize;
use termoth_protocol::ApprovalOutcome;
use termoth_redact::Redactor;

use crate::payload::{HookAgent, HookEventKind, redact_sanitize_and_bound_line};

/// "No decision": the invoking agent applies its own permission rules, which may let the tool run.
/// It is not a denial, and never an approval.
pub const FAIL_CLOSED_PASSTHROUGH_JSON: &str = "{}";

/// Maximum byte length of a single-line redacted denial reason emitted by the hook.
pub const MAX_DECISION_REASON_BYTES: usize = 1024;

const DEFAULT_DENY_REASON: &str = "Denied by user in Termoth";
const UNANSWERED_REASON: &str = "No answer in Termoth";

/// Why the person did not get to answer in Termoth: as asked of them, and as a block.
const UNREADABLE: [&str; 2] = [
    "Termoth could not read this request, so it was not shown there",
    "Blocked: Termoth could not read this request (broken or too deeply nested JSON), so nobody \
     saw it. Send it again as plain, valid text, in smaller steps",
];
const TOO_LARGE: [&str; 2] = [
    "This request is over Termoth's 1 MiB limit, so it was not shown there",
    "Blocked: this request is over Termoth's 1 MiB limit, so nobody saw it. Split it into \
     smaller steps",
];
const FAILED: [&str; 2] = [
    "Termoth failed before this request could be answered there",
    "Blocked: Termoth failed before anyone could answer this request. Ask the person to check \
     the Termoth app, then try again",
];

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

/// What happened to one ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause<'a> {
    Approved,
    /// With the reason, ready to show.
    Denied(&'a str),
    /// Termoth held the ask and the time to answer it ran out.
    Unanswered,
    /// The payload is not JSON that can be read.
    Unreadable,
    /// The payload is over [`crate::MAX_HOOK_STDIN_BYTES`].
    TooLarge,
    /// Anything that failed on Termoth's side while a daemon may be running.
    Failed,
    /// Nothing to say: no daemon, or the ask was answered in the agent's own question.
    Nothing,
}

/// What `agent` reads for `cause` of an ask raised by `event`. Events that are not asks get `{}`.
///
/// An ask that was not answered, whatever the cause, goes back to the person where the agent has
/// an answer for that. Where it has none, what the content or a failure of Termoth hid from them
/// is blocked.
#[must_use]
pub fn answer_for(agent: HookAgent, event: &HookEventKind, cause: Cause<'_>) -> HookAnswer {
    if !event.requires_approval() || cause == Cause::Nothing {
        return HookAnswer::passthrough();
    }
    // As a question to the person, and as the reason of a block where there is no question.
    let (question, block) = match cause {
        Cause::Approved | Cause::Nothing => ("", None),
        Cause::Denied(reason) => (reason, Some(reason)),
        Cause::Unanswered => (UNANSWERED_REASON, None),
        Cause::Unreadable => (UNREADABLE[0], Some(UNREADABLE[1])),
        Cause::TooLarge => (TOO_LARGE[0], Some(TOO_LARGE[1])),
        Cause::Failed => (FAILED[0], Some(FAILED[1])),
    };
    let approved = cause == Cause::Approved;
    let denied = matches!(cause, Cause::Denied(_));
    let pre_tool_use = *event == HookEventKind::PreToolUse;

    match agent {
        HookAgent::Claude if pre_tool_use => match block {
            _ if approved => pre_tool_use_output("allow", None),
            Some(reason) if denied => blocking(pre_tool_use_output("deny", Some(reason)), reason),
            _ => pre_tool_use_output("ask", Some(question)),
        },
        // Claude's permission dialog, which asks the person, is already on screen. It does not
        // read exit 2 as a decision here.
        HookAgent::Claude => match block {
            _ if approved => permission_request("allow", None),
            Some(reason) if denied => permission_request("deny", Some(reason)),
            _ => HookAnswer::passthrough(),
        },
        // Codex rejects `allow` and `ask` before a tool: saying nothing is the only other answer.
        HookAgent::Codex if pre_tool_use => match block {
            Some(reason) => blocking(pre_tool_use_output("deny", Some(reason)), reason),
            None => HookAnswer::passthrough(),
        },
        HookAgent::Codex => match block {
            _ if approved => permission_request("allow", None),
            Some(reason) => blocking(permission_request("deny", Some(reason)), reason),
            None => HookAnswer::passthrough(),
        },
        // Never `auto_approve`, which outlives this call. `force_ask` asks even where "Always
        // Allow" was chosen before. `PreToolUse` is the only event `agy` can be asked on.
        HookAgent::Agy => match block {
            _ if approved => decision("allow", None),
            Some(reason) if denied => decision("deny", Some(reason)),
            _ => decision("force_ask", Some(question)),
        },
        HookAgent::Generic => match block {
            _ if approved => decision("allow", None),
            Some(reason) => blocking(decision("deny", Some(reason)), reason),
            None => HookAnswer::passthrough(),
        },
    }
}

/// The answer `agent` reads for `outcome` of an ask raised by `event`.
#[must_use]
pub fn hook_answer(
    agent: HookAgent,
    event: &HookEventKind,
    outcome: ApprovalOutcome,
    reason: Option<&str>,
) -> HookAnswer {
    match Redactor::new() {
        Ok(redactor) => hook_answer_with_redactor(agent, event, outcome, reason, &redactor),
        Err(_) => answer_for(agent, event, Cause::Failed),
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
    let denial;
    let cause = match outcome {
        ApprovalOutcome::Approved => Cause::Approved,
        ApprovalOutcome::Denied => {
            denial = sanitize_denial_reason(reason, redactor);
            Cause::Denied(&denial)
        }
        ApprovalOutcome::TimedOut => Cause::Unanswered,
        ApprovalOutcome::Superseded => Cause::Nothing,
    };
    answer_for(agent, event, cause)
}

fn permission_request(behavior: &'static str, message: Option<&str>) -> HookAnswer {
    serialized(&HookSpecificOutput {
        hook_specific_output: PermissionRequestSpecific {
            hook_event_name: "PermissionRequest",
            decision: PermissionDecision { behavior, message },
        },
    })
}

fn decision(decision: &'static str, reason: Option<&str>) -> HookAnswer {
    serialized(&SimpleDecisionOutput { decision, reason })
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
fn blocking(mut answer: HookAnswer, reason: &str) -> HookAnswer {
    answer.block_reason = Some(reason.to_owned());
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
