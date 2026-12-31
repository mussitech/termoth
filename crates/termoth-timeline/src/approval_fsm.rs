use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use termoth_protocol::{
    ApprovalDecision, ApprovalId, ApprovalOutcome, ApprovalRequest, ApprovalRiskLevel,
    MAX_APPROVAL_TIMEOUT_MS, MAX_PENDING_ASKS, MAX_PROTOCOL_TAG_BYTES, MAX_PROTOCOL_TEXT_BYTES,
    PaneId, PendingAskPriority, PendingAskSource, PendingAskSummary, SHA256_HEX_LEN,
    SubmitApprovalRequest,
};
use termoth_redact::{Redactor, RiskClassifier, RiskLevel};

use crate::TimelineError;
use crate::model::{redact_event_text, truncate_utf8};

/// Maximum number of concurrently pending interactive approval requests.
pub const MAX_PENDING_APPROVALS: usize = MAX_PENDING_ASKS;

/// Default number of recently resolved approvals retained for late-click race detection.
pub const DEFAULT_MAX_RESOLVED_HISTORY: usize = 512;

/// Hard upper bound on retained resolved approval history entries.
const HARD_MAX_RESOLVED_HISTORY: usize = 4_096;

/// Sentinel pane identifier placed on wire [`ApprovalRequest`] when an approval is
/// workspace-wide (`pane_id == None`). Live daemon panes allocate IDs starting at `1`.
const UNBOUND_PANE_ID: PaneId = PaneId(0);

/// Computes the canonical 32-byte SHA-256 digest of a raw approval payload.
#[must_use]
pub fn compute_payload_sha256(payload: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(payload);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Formats a 32-byte SHA-256 digest as a 64-character lowercase hexadecimal string.
#[must_use]
pub fn encode_payload_sha256_hex(digest: &[u8; 32]) -> String {
    hex::encode(digest)
}

/// Parses a 64-character hexadecimal SHA-256 digest string into a 32-byte array.
pub fn decode_payload_sha256_hex(hex_str: &str) -> Result<[u8; 32], TimelineError> {
    if hex_str.len() != SHA256_HEX_LEN {
        return Err(TimelineError::InvalidSha256Hex);
    }
    let mut out = [0u8; 32];
    hex::decode_to_slice(hex_str, &mut out).map_err(|_| TimelineError::InvalidSha256Hex)?;
    Ok(out)
}

/// Constant-time equality comparison for 32-byte SHA-256 digests.
fn constant_time_eq_32(lhs: &[u8; 32], rhs: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (a, b) in lhs.iter().zip(rhs.iter()) {
        diff |= a ^ b;
    }
    std::hint::black_box(diff) == 0
}

const fn map_risk_level(level: RiskLevel) -> ApprovalRiskLevel {
    match level {
        RiskLevel::Normal => ApprovalRiskLevel::Normal,
        RiskLevel::Elevated => ApprovalRiskLevel::Elevated,
        RiskLevel::Critical => ApprovalRiskLevel::Critical,
    }
}

/// Terminal resolution metadata recorded once an approval transitions out of [`ApprovalState::Pending`].
///
/// The free-form `reason` text is redacted in [`fmt::Debug`] output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalResolution {
    pub outcome: ApprovalOutcome,
    pub reason: Option<String>,
    pub resolved_at_ms: u64,
}

impl fmt::Debug for ApprovalResolution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalResolution")
            .field("outcome", &self.outcome)
            .field("reason_len", &self.reason.as_ref().map(String::len))
            .field("resolved_at_ms", &self.resolved_at_ms)
            .finish()
    }
}

/// Lifecycle state of an interactive approval tracked by [`ApprovalBrokerState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalState {
    Pending,
    Resolved(ApprovalResolution),
}

/// Typed reason why a compare-and-swap [`ApprovalBrokerState::resolve`] call was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CasRejectReason {
    /// No approval with the supplied [`ApprovalId`] is tracked.
    NotFound,
    /// `expected_payload_sha256` did not match the pending approval's canonical digest;
    /// the approval remains [`ApprovalState::Pending`].
    DigestMismatch,
    /// The approval was already resolved with the contained terminal [`ApprovalOutcome`].
    AlreadyResolved(ApprovalOutcome),
    /// The approval deadline elapsed (`now_ms >= deadline_ms`) and it transitioned to
    /// [`ApprovalOutcome::TimedOut`].
    Expired,
}

impl fmt::Display for CasRejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("approval not found"),
            Self::DigestMismatch => f.write_str("approval payload SHA-256 digest mismatch"),
            Self::AlreadyResolved(outcome) => {
                write!(f, "approval already resolved ({outcome:?})")
            }
            Self::Expired => f.write_str("approval request expired"),
        }
    }
}

/// Single interactive approval entry managed by [`ApprovalBrokerState`].
///
/// Free-form text (`agent_kind`, `hook_event`, `summary`, `redacted_command`, `reason`) and
/// `payload_sha256` bytes are redacted in [`fmt::Debug`] output so logs never leak prompt text
/// or digests.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApproval {
    pub approval_id: ApprovalId,
    pub pane_id: Option<PaneId>,
    pub agent_kind: String,
    pub hook_event: String,
    pub summary: String,
    pub redacted_command: String,
    pub payload_sha256: [u8; 32],
    pub risk_level: ApprovalRiskLevel,
    pub reason: String,
    pub created_at_ms: u64,
    pub deadline_ms: u64,
    pub state: ApprovalState,
}

impl fmt::Debug for PendingApproval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingApproval")
            .field("approval_id", &self.approval_id)
            .field("pane_id", &self.pane_id)
            .field("agent_kind_len", &self.agent_kind.len())
            .field("hook_event_len", &self.hook_event.len())
            .field("summary_len", &self.summary.len())
            .field("redacted_command_len", &self.redacted_command.len())
            .field("payload_sha256_len", &self.payload_sha256.len())
            .field("risk_level", &self.risk_level)
            .field("reason_len", &self.reason.len())
            .field("created_at_ms", &self.created_at_ms)
            .field("deadline_ms", &self.deadline_ms)
            .field("state", &self.state)
            .finish()
    }
}

/// Pure, deterministic compare-and-swap (CAS) approval state machine.
///
/// All timestamps are passed explicitly (`now_ms`) so timeout transitions and races
/// are deterministic without wall-clock sleeps.
pub struct ApprovalBrokerState {
    redactor: Redactor,
    risk_classifier: RiskClassifier,
    entries: BTreeMap<ApprovalId, PendingApproval>,
    resolved_order: VecDeque<ApprovalId>,
    pending_count: usize,
    max_pending: usize,
    max_resolved_history: usize,
    next_approval_id: u64,
}

impl fmt::Debug for ApprovalBrokerState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalBrokerState")
            .field("pending_count", &self.pending_count)
            .field("tracked_entries", &self.entries.len())
            .field("max_pending", &self.max_pending)
            .field("max_resolved_history", &self.max_resolved_history)
            .field("next_approval_id", &self.next_approval_id)
            .finish()
    }
}

impl ApprovalBrokerState {
    /// Constructs a new broker state machine with default [`Redactor`] and [`RiskClassifier`].
    pub fn new() -> Result<Self, TimelineError> {
        let redactor = Redactor::new()?;
        let risk_classifier = RiskClassifier::new()?;
        Ok(Self::with_engines(redactor, risk_classifier))
    }

    /// Constructs a new broker state machine using caller-supplied redaction and risk engines.
    #[must_use]
    pub fn with_engines(redactor: Redactor, risk_classifier: RiskClassifier) -> Self {
        Self::with_limits(
            redactor,
            risk_classifier,
            MAX_PENDING_APPROVALS,
            DEFAULT_MAX_RESOLVED_HISTORY,
        )
    }

    /// Constructs a new broker state machine with bounded pending and history limits.
    #[must_use]
    pub fn with_limits(
        redactor: Redactor,
        risk_classifier: RiskClassifier,
        max_pending: usize,
        max_resolved_history: usize,
    ) -> Self {
        Self {
            redactor,
            risk_classifier,
            entries: BTreeMap::new(),
            resolved_order: VecDeque::new(),
            pending_count: 0,
            max_pending: max_pending.clamp(1, MAX_PENDING_APPROVALS),
            max_resolved_history: max_resolved_history.clamp(1, HARD_MAX_RESOLVED_HISTORY),
            next_approval_id: 1,
        }
    }

    /// Returns the number of currently [`ApprovalState::Pending`] approvals.
    #[must_use]
    pub const fn pending_count(&self) -> usize {
        self.pending_count
    }

    /// Seeds the next allocated [`ApprovalId`] monotonically to at least `next_id.max(1)`.
    ///
    /// Used on daemon startup to restore persisted `approval_watermark + 1` so approval IDs
    /// never collide across restarts even after resolved rows are pruned.
    pub fn seed_next_approval_id(&mut self, next_id: u64) {
        self.next_approval_id = self.next_approval_id.max(next_id.max(1));
    }

    /// Removes a still-pending approval entry (e.g., to roll back in-memory state when durable
    /// persistence fails before broadcast). Never decrements the monotonic ID watermark.
    pub fn rollback_pending(&mut self, approval_id: ApprovalId) -> bool {
        let is_pending = self
            .entries
            .get(&approval_id)
            .is_some_and(|entry| matches!(entry.state, ApprovalState::Pending));
        if !is_pending {
            return false;
        }
        self.entries.remove(&approval_id);
        self.pending_count = self.pending_count.saturating_sub(1);
        true
    }

    /// Returns `true` when at least one [`ApprovalState::Pending`] approval is bound to `pane_id`.
    #[must_use]
    pub fn has_pending_for_pane(&self, pane_id: PaneId) -> bool {
        if self.pending_count == 0 {
            return false;
        }
        self.entries.values().any(|entry| {
            matches!(entry.state, ApprovalState::Pending) && entry.pane_id == Some(pane_id)
        })
    }

    /// Returns all currently [`ApprovalState::Pending`] approval IDs bound to `pane_id`.
    #[must_use]
    pub fn pending_ids_for_pane(&self, pane_id: PaneId) -> Vec<ApprovalId> {
        if self.pending_count == 0 {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter_map(|(&id, entry)| {
                (matches!(entry.state, ApprovalState::Pending) && entry.pane_id == Some(pane_id))
                    .then_some(id)
            })
            .collect()
    }

    /// Returns all currently [`ApprovalState::Pending`] approval IDs across all panes.
    #[must_use]
    pub fn all_pending_ids(&self) -> Vec<ApprovalId> {
        if self.pending_count == 0 {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter_map(|(&id, entry)| matches!(entry.state, ApprovalState::Pending).then_some(id))
            .collect()
    }

    /// Looks up a tracked approval (pending or recently resolved) by [`ApprovalId`].
    #[must_use]
    pub fn get(&self, approval_id: ApprovalId) -> Option<&PendingApproval> {
        self.entries.get(&approval_id)
    }

    /// Validates bounds, redacts all free-form text, enforces monotonic risk escalation via
    /// [`RiskClassifier::classify_command`], allocates a monotonic non-zero [`ApprovalId`],
    /// and registers a new [`PendingApproval`].
    pub fn submit(
        &mut self,
        request: &SubmitApprovalRequest,
        now_ms: u64,
    ) -> Result<(ApprovalId, ApprovalRequest), TimelineError> {
        if self.pending_count >= self.max_pending {
            return Err(TimelineError::PendingApprovalsFull {
                max: self.max_pending,
            });
        }

        let raw_id = self.next_approval_id;
        let next_id = raw_id
            .checked_add(1)
            .ok_or(TimelineError::ApprovalIdExhausted)?;

        // Classify risk BEFORE redaction so secret placeholders cannot obscure destructive
        // command tokens, and take max(caller_risk, classifier_risk) so callers can never
        // downgrade a Critical command to Normal.
        let assessment = self
            .risk_classifier
            .classify_command(&request.redacted_command);
        let classifier_risk = map_risk_level(assessment.level);
        let risk_level = request.risk_level.max(classifier_risk);

        let (agent_kind, _) =
            redact_event_text(&self.redactor, &request.agent_kind, MAX_PROTOCOL_TAG_BYTES);
        let (hook_event, _) =
            redact_event_text(&self.redactor, &request.hook_event, MAX_PROTOCOL_TAG_BYTES);
        let (summary, _) =
            redact_event_text(&self.redactor, &request.summary, MAX_PROTOCOL_TEXT_BYTES);
        let (redacted_command, _) = redact_event_text(
            &self.redactor,
            &request.redacted_command,
            MAX_PROTOCOL_TEXT_BYTES,
        );
        let (caller_reason, _) =
            redact_event_text(&self.redactor, &request.reason, MAX_PROTOCOL_TEXT_BYTES);

        let reason = match assessment.primary_reason() {
            Some(classifier_reason) if classifier_risk > request.risk_level => {
                if caller_reason.is_empty() {
                    truncate_utf8(classifier_reason, MAX_PROTOCOL_TEXT_BYTES).to_owned()
                } else {
                    let combined = format!("{classifier_reason} ({caller_reason})");
                    truncate_utf8(&combined, MAX_PROTOCOL_TEXT_BYTES).to_owned()
                }
            }
            Some(classifier_reason) if caller_reason.is_empty() => {
                truncate_utf8(classifier_reason, MAX_PROTOCOL_TEXT_BYTES).to_owned()
            }
            _ => caller_reason,
        };

        let timeout_ms = request.timeout_ms.clamp(1, MAX_APPROVAL_TIMEOUT_MS);
        let deadline_ms = now_ms.saturating_add(timeout_ms);
        let approval_id = ApprovalId(raw_id);
        self.next_approval_id = next_id;

        if classifier_risk > request.risk_level {
            tracing::warn!(
                approval_id = %approval_id,
                caller_risk = ?request.risk_level,
                escalated_risk = ?risk_level,
                "escalated approval risk level based on command classifier"
            );
        }

        let wire_request = ApprovalRequest {
            approval_id,
            pane_id: request.pane_id.unwrap_or(UNBOUND_PANE_ID),
            summary: summary.clone(),
            redacted_command: redacted_command.clone(),
            payload_sha256: request.payload_sha256,
            risk_level,
            reason: reason.clone(),
        };

        let pending = PendingApproval {
            approval_id,
            pane_id: request.pane_id,
            agent_kind,
            hook_event,
            summary,
            redacted_command,
            payload_sha256: request.payload_sha256,
            risk_level,
            reason,
            created_at_ms: now_ms,
            deadline_ms,
            state: ApprovalState::Pending,
        };

        self.entries.insert(approval_id, pending);
        self.pending_count = self.pending_count.saturating_add(1);

        Ok((approval_id, wire_request))
    }

    /// Resolves a pending approval using compare-and-swap verification on `expected_payload_sha256`.
    ///
    /// Guarantees:
    /// - Already-resolved entries always reject with [`CasRejectReason::AlreadyResolved`] and
    ///   never overwrite their recorded outcome.
    /// - Expired entries (`now_ms >= deadline_ms`) transition to [`ApprovalOutcome::TimedOut`]
    ///   and reject with [`CasRejectReason::Expired`].
    /// - Constant-time digest mismatch rejects with [`CasRejectReason::DigestMismatch`] while
    ///   leaving the entry [`ApprovalState::Pending`].
    pub fn resolve(
        &mut self,
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
        decision: ApprovalDecision,
        reason: Option<String>,
        now_ms: u64,
    ) -> Result<ApprovalResolution, CasRejectReason> {
        let Some(entry) = self.entries.get_mut(&approval_id) else {
            return Err(CasRejectReason::NotFound);
        };

        if let ApprovalState::Resolved(existing) = &entry.state {
            return Err(CasRejectReason::AlreadyResolved(existing.outcome));
        }

        if now_ms >= entry.deadline_ms {
            entry.state = ApprovalState::Resolved(ApprovalResolution {
                outcome: ApprovalOutcome::TimedOut,
                reason: Some("approval request timed out".to_owned()),
                resolved_at_ms: now_ms,
            });
            self.pending_count = self.pending_count.saturating_sub(1);
            self.record_resolved(approval_id);
            tracing::debug!(
                approval_id = %approval_id,
                "CAS approval resolution rejected: approval expired"
            );
            return Err(CasRejectReason::Expired);
        }

        if !constant_time_eq_32(&expected_payload_sha256, &entry.payload_sha256) {
            tracing::warn!(
                approval_id = %approval_id,
                "CAS approval resolution rejected: payload digest mismatch"
            );
            return Err(CasRejectReason::DigestMismatch);
        }

        let outcome = match decision {
            ApprovalDecision::Approve => ApprovalOutcome::Approved,
            ApprovalDecision::Deny => ApprovalOutcome::Denied,
        };
        let redacted_reason =
            reason.map(|text| redact_event_text(&self.redactor, &text, MAX_PROTOCOL_TEXT_BYTES).0);
        let resolution = ApprovalResolution {
            outcome,
            reason: redacted_reason,
            resolved_at_ms: now_ms,
        };

        entry.state = ApprovalState::Resolved(resolution.clone());
        self.pending_count = self.pending_count.saturating_sub(1);
        self.record_resolved(approval_id);
        Ok(resolution)
    }

    /// Transitions a single [`ApprovalState::Pending`] approval to [`ApprovalOutcome::Superseded`],
    /// returning its resolution if a transition occurred.
    pub fn supersede(
        &mut self,
        approval_id: ApprovalId,
        reason: Option<String>,
        now_ms: u64,
    ) -> Option<ApprovalResolution> {
        let entry = self.entries.get_mut(&approval_id)?;
        if !matches!(entry.state, ApprovalState::Pending) {
            return None;
        }

        let redacted_reason =
            reason.map(|text| redact_event_text(&self.redactor, &text, MAX_PROTOCOL_TEXT_BYTES).0);
        let resolution = ApprovalResolution {
            outcome: ApprovalOutcome::Superseded,
            reason: redacted_reason,
            resolved_at_ms: now_ms,
        };

        entry.state = ApprovalState::Resolved(resolution.clone());
        self.pending_count = self.pending_count.saturating_sub(1);
        self.record_resolved(approval_id);
        Some(resolution)
    }

    /// Transitions a single [`ApprovalState::Pending`] approval to [`ApprovalOutcome::TimedOut`],
    /// returning its resolution if a transition occurred.
    pub fn expire(
        &mut self,
        approval_id: ApprovalId,
        reason: Option<String>,
        now_ms: u64,
    ) -> Option<ApprovalResolution> {
        let entry = self.entries.get_mut(&approval_id)?;
        if !matches!(entry.state, ApprovalState::Pending) {
            return None;
        }

        let redacted_reason =
            reason.map(|text| redact_event_text(&self.redactor, &text, MAX_PROTOCOL_TEXT_BYTES).0);
        let resolution = ApprovalResolution {
            outcome: ApprovalOutcome::TimedOut,
            reason: redacted_reason,
            resolved_at_ms: now_ms,
        };

        entry.state = ApprovalState::Resolved(resolution.clone());
        self.pending_count = self.pending_count.saturating_sub(1);
        self.record_resolved(approval_id);
        Some(resolution)
    }

    /// Transitions all [`ApprovalState::Pending`] approvals bound to `pane_id` to
    /// [`ApprovalOutcome::Superseded`] (e.g., when the user answers directly inside the PTY).
    pub fn supersede_for_pane(
        &mut self,
        pane_id: PaneId,
        now_ms: u64,
    ) -> Vec<(ApprovalId, ApprovalOutcome)> {
        let mut superseded = Vec::new();
        for (&approval_id, entry) in &mut self.entries {
            if matches!(entry.state, ApprovalState::Pending) && entry.pane_id == Some(pane_id) {
                entry.state = ApprovalState::Resolved(ApprovalResolution {
                    outcome: ApprovalOutcome::Superseded,
                    reason: Some("superseded by direct terminal input".to_owned()),
                    resolved_at_ms: now_ms,
                });
                superseded.push((approval_id, ApprovalOutcome::Superseded));
            }
        }
        self.pending_count = self.pending_count.saturating_sub(superseded.len());
        for &(approval_id, _) in &superseded {
            self.record_resolved(approval_id);
        }
        superseded
    }

    /// Sweeps all [`ApprovalState::Pending`] approvals whose deadline has elapsed
    /// (`now_ms >= deadline_ms`), transitioning them to [`ApprovalOutcome::TimedOut`] and
    /// returning their `(ApprovalId, ApprovalOutcome)` notifications.
    pub fn sweep_expired(&mut self, now_ms: u64) -> Vec<(ApprovalId, ApprovalOutcome)> {
        let mut expired = Vec::new();
        for (&approval_id, entry) in &mut self.entries {
            if matches!(entry.state, ApprovalState::Pending) && now_ms >= entry.deadline_ms {
                entry.state = ApprovalState::Resolved(ApprovalResolution {
                    outcome: ApprovalOutcome::TimedOut,
                    reason: Some("approval request timed out".to_owned()),
                    resolved_at_ms: now_ms,
                });
                expired.push((approval_id, ApprovalOutcome::TimedOut));
            }
        }
        self.pending_count = self.pending_count.saturating_sub(expired.len());
        for &(approval_id, _) in &expired {
            self.record_resolved(approval_id);
        }
        expired
    }

    /// Projects active [`ApprovalState::Pending`] approvals into priority-ordered
    /// [`PendingAskSummary`] cards (`P0Critical` for `Critical` risk, else `P1Approval`).
    #[must_use]
    pub fn pending_asks(&self) -> Vec<PendingAskSummary> {
        let mut asks: Vec<PendingAskSummary> = self
            .entries
            .values()
            .filter(|entry| matches!(entry.state, ApprovalState::Pending))
            .map(|entry| {
                let priority = if entry.risk_level == ApprovalRiskLevel::Critical {
                    PendingAskPriority::P0Critical
                } else {
                    PendingAskPriority::P1Approval
                };
                let title = if !entry.summary.is_empty() {
                    entry.summary.clone()
                } else {
                    let fallback = format!("{} ({})", entry.agent_kind, entry.hook_event);
                    truncate_utf8(&fallback, MAX_PROTOCOL_TEXT_BYTES).to_owned()
                };
                let detail_full = match (entry.redacted_command.is_empty(), entry.reason.is_empty())
                {
                    (false, false) => format!("{} — {}", entry.redacted_command, entry.reason),
                    (false, true) => entry.redacted_command.clone(),
                    (true, false) => entry.reason.clone(),
                    (true, true) => String::new(),
                };
                let detail = truncate_utf8(&detail_full, MAX_PROTOCOL_TEXT_BYTES).to_owned();

                PendingAskSummary {
                    ask_id: format!("approval-{}", entry.approval_id.0),
                    priority,
                    source: PendingAskSource::HookApproval,
                    pane_id: entry.pane_id,
                    approval_id: Some(entry.approval_id),
                    payload_sha256: Some(entry.payload_sha256),
                    title,
                    detail,
                    risk_level: entry.risk_level,
                    created_at_ms: entry.created_at_ms,
                }
            })
            .collect();

        asks.sort_by_key(|ask| (ask.priority, ask.created_at_ms, ask.approval_id));
        asks.truncate(MAX_PENDING_ASKS);
        asks
    }

    fn record_resolved(&mut self, approval_id: ApprovalId) {
        self.resolved_order.push_back(approval_id);
        while self.resolved_order.len() > self.max_resolved_history {
            let Some(oldest_id) = self.resolved_order.pop_front() else {
                break;
            };
            let is_resolved = self
                .entries
                .get(&oldest_id)
                .is_some_and(|item| matches!(item.state, ApprovalState::Resolved(_)));
            if is_resolved {
                self.entries.remove(&oldest_id);
            }
        }
    }
}
