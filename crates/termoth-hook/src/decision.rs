use serde::Serialize;
use termoth_protocol::ApprovalOutcome;
use termoth_redact::Redactor;

use crate::payload::{HookAgent, HookEventKind, redact_sanitize_and_bound_line};

/// Safe fail-closed JSON output returned on any error, timeout, supersession, or daemon outage so
/// the invoking agent CLI falls back cleanly to its interactive terminal prompt and NEVER
/// auto-approves.
pub const FAIL_CLOSED_PASSTHROUGH_JSON: &str = "{}";

/// Maximum byte length of a single-line redacted denial reason emitted in hook stdout JSON.
pub const MAX_DECISION_REASON_BYTES: usize = 1024;

const DEFAULT_DENY_REASON: &str = "Denied by user in Termoth";

#[derive(Serialize)]
struct ClaudePermissionRequestOutput<'a> {
    #[serde(rename = "hookSpecificOutput")]
    hook_specific_output: ClaudePermissionRequestSpecific<'a>,
}

#[derive(Serialize)]
struct ClaudePermissionRequestSpecific<'a> {
    #[serde(rename = "hookEventName")]
    hook_event_name: &'static str,
    decision: ClaudePermissionDecision<'a>,
}

#[derive(Serialize)]
struct ClaudePermissionDecision<'a> {
    behavior: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'a str>,
}

#[derive(Serialize)]
struct PreToolUseOutput<'a> {
    #[serde(rename = "hookSpecificOutput")]
    hook_specific_output: PreToolUseSpecific<'a>,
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

/// Formats an [`ApprovalOutcome`] into the exact stdout JSON expected by `agent` for `event`.
///
/// Always fails closed to [`FAIL_CLOSED_PASSTHROUGH_JSON`] (`{}`) on:
/// - `ApprovalOutcome::Superseded` or `ApprovalOutcome::TimedOut`
/// - Non-approval informational hook events (`PostToolUse`, `Stop`, `Notification`, `Other`)
/// - Redactor initialization failure (never emits unredacted denial reasons)
#[must_use]
pub fn format_decision_json(
    agent: HookAgent,
    event: &HookEventKind,
    outcome: ApprovalOutcome,
    reason: Option<&str>,
) -> String {
    match Redactor::new() {
        Ok(redactor) => {
            format_decision_json_with_redactor(agent, event, outcome, reason, &redactor)
        }
        Err(_) => FAIL_CLOSED_PASSTHROUGH_JSON.to_owned(),
    }
}

/// Formats an [`ApprovalOutcome`] into exact stdout JSON using a pre-constructed [`Redactor`].
///
/// Any `reason` included in stdout JSON is redacted through `redactor`, sanitized to single-line
/// text free of control characters, and truncated at a UTF-8 boundary to
/// [`MAX_DECISION_REASON_BYTES`].
#[must_use]
pub fn format_decision_json_with_redactor(
    agent: HookAgent,
    event: &HookEventKind,
    outcome: ApprovalOutcome,
    reason: Option<&str>,
    redactor: &Redactor,
) -> String {
    if !event.requires_approval() {
        return FAIL_CLOSED_PASSTHROUGH_JSON.to_owned();
    }

    let approved = match outcome {
        ApprovalOutcome::Approved => true,
        ApprovalOutcome::Denied => false,
        ApprovalOutcome::Superseded | ApprovalOutcome::TimedOut => {
            return FAIL_CLOSED_PASSTHROUGH_JSON.to_owned();
        }
    };

    let sanitized_reason = if approved {
        None
    } else {
        Some(sanitize_denial_reason(reason, redactor))
    };

    match (agent, event) {
        (HookAgent::Claude | HookAgent::Agy, HookEventKind::PermissionRequest) => {
            let payload = ClaudePermissionRequestOutput {
                hook_specific_output: ClaudePermissionRequestSpecific {
                    hook_event_name: "PermissionRequest",
                    decision: ClaudePermissionDecision {
                        behavior: if approved { "allow" } else { "deny" },
                        message: sanitized_reason.as_deref(),
                    },
                },
            };
            serialize_or_passthrough(&payload)
        }
        (HookAgent::Claude | HookAgent::Agy, HookEventKind::PreToolUse) => {
            let payload = PreToolUseOutput {
                hook_specific_output: PreToolUseSpecific {
                    hook_event_name: "PreToolUse",
                    permission_decision: if approved { "allow" } else { "deny" },
                    permission_decision_reason: sanitized_reason.as_deref(),
                },
            };
            serialize_or_passthrough(&payload)
        }
        (HookAgent::Codex, HookEventKind::PermissionRequest | HookEventKind::PreToolUse) => {
            let payload = SimpleDecisionOutput {
                decision: if approved { "approve" } else { "deny" },
                reason: sanitized_reason.as_deref(),
            };
            serialize_or_passthrough(&payload)
        }
        (HookAgent::Generic, HookEventKind::PermissionRequest | HookEventKind::PreToolUse) => {
            let payload = SimpleDecisionOutput {
                decision: if approved { "allow" } else { "deny" },
                reason: sanitized_reason.as_deref(),
            };
            serialize_or_passthrough(&payload)
        }
        _ => FAIL_CLOSED_PASSTHROUGH_JSON.to_owned(),
    }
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

fn serialize_or_passthrough<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| FAIL_CLOSED_PASSTHROUGH_JSON.to_owned())
}
