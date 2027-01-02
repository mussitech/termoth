use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use termoth_protocol::{
    ApprovalDecision, ApprovalId, ApprovalOutcome, ApprovalRequest, ApprovalRiskLevel,
    MAX_APPROVAL_TIMEOUT_MS, MAX_PENDING_ASKS, MAX_PROTOCOL_TAG_BYTES, MAX_PROTOCOL_TEXT_BYTES,
    PaneId, PendingAskPriority, PendingAskSource, PendingAskSummary, SubmitApprovalRequest,
    decode_sha256_hex, encode_sha256_hex,
};
use termoth_redact::{
    Redactor, RiskAssessment, RiskClassifier, RiskLevel, strip_terminal_escapes_and_invisibles,
};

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
    encode_sha256_hex(digest)
}

/// Parses a 64-character hexadecimal SHA-256 digest string into a 32-byte array.
pub fn decode_payload_sha256_hex(hex_str: &str) -> Result<[u8; 32], TimelineError> {
    decode_sha256_hex(hex_str).map_err(|_| TimelineError::InvalidSha256Hex)
}

fn classify_command_defensive(classifier: &RiskClassifier, raw: &str) -> RiskAssessment {
    let raw_assessment = classifier.classify_command(raw);
    let stripped = strip_terminal_escapes_and_invisibles(raw, false);
    if stripped == raw {
        return raw_assessment;
    }
    let stripped_assessment = classifier.classify_command(&stripped);
    if stripped_assessment.level > raw_assessment.level {
        stripped_assessment
    } else {
        raw_assessment
    }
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

impl PendingApproval {
    /// Projects this approval entry into a wire-safe [`PendingAskSummary`] using a caller-supplied
    /// [`Redactor`], allowing callers to drop broker mutexes before running redaction/sanitization.
    #[must_use]
    pub fn to_pending_ask_summary(&self, redactor: &Redactor) -> PendingAskSummary {
        let priority = if self.risk_level == ApprovalRiskLevel::Critical {
            PendingAskPriority::P0Critical
        } else {
            PendingAskPriority::P1Approval
        };
        let title = if !self.summary.is_empty() {
            self.summary.clone()
        } else {
            let fallback = format!("{} ({})", self.agent_kind, self.hook_event);
            redactor.redact_and_sanitize(&fallback, true, MAX_PROTOCOL_TEXT_BYTES)
        };
        let detail_full = match (self.redacted_command.is_empty(), self.reason.is_empty()) {
            (false, false) => format!("{} — {}", self.redacted_command, self.reason),
            (false, true) => self.redacted_command.clone(),
            (true, false) => self.reason.clone(),
            (true, true) => String::new(),
        };
        let detail = redactor.redact_and_sanitize(&detail_full, false, MAX_PROTOCOL_TEXT_BYTES);

        PendingAskSummary {
            ask_id: format!("approval-{}", self.approval_id.0),
            priority,
            source: PendingAskSource::HookApproval,
            pane_id: self.pane_id,
            approval_id: Some(self.approval_id),
            payload_sha256: Some(self.payload_sha256),
            title,
            detail,
            risk_level: self.risk_level,
            created_at_ms: self.created_at_ms,
        }
    }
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

/// Pre-classified and pre-redacted approval payload produced outside any broker mutex lock
/// via [`ApprovalBrokerState::prepare_submission`].
///
/// Free-form text and digest bytes are redacted in [`fmt::Debug`] output.
#[derive(Clone, PartialEq, Eq)]
pub struct PreparedApproval {
    pane_id: Option<PaneId>,
    agent_kind: String,
    hook_event: String,
    summary: String,
    redacted_command: String,
    payload_sha256: [u8; 32],
    caller_risk_level: ApprovalRiskLevel,
    risk_level: ApprovalRiskLevel,
    reason: String,
    timeout_ms: u64,
}

impl PreparedApproval {
    /// The rating the ask will be listed with.
    #[must_use]
    pub fn risk_level(&self) -> ApprovalRiskLevel {
        self.risk_level
    }

    /// Returns the sanitized `agent_kind` tag.
    #[must_use]
    pub fn agent_kind(&self) -> &str {
        &self.agent_kind
    }

    /// Returns the sanitized `hook_event` tag.
    #[must_use]
    pub fn hook_event(&self) -> &str {
        &self.hook_event
    }
}

impl fmt::Debug for PreparedApproval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedApproval")
            .field("pane_id", &self.pane_id)
            .field("agent_kind_len", &self.agent_kind.len())
            .field("hook_event_len", &self.hook_event.len())
            .field("summary_len", &self.summary.len())
            .field("redacted_command_len", &self.redacted_command.len())
            .field("payload_sha256_len", &self.payload_sha256.len())
            .field("caller_risk_level", &self.caller_risk_level)
            .field("risk_level", &self.risk_level)
            .field("reason_len", &self.reason.len())
            .field("timeout_ms", &self.timeout_ms)
            .finish()
    }
}

/// Pure, deterministic compare-and-swap (CAS) approval state machine.
///
/// All timestamps are passed explicitly (`now_ms`) so timeout transitions and races
/// are deterministic without wall-clock sleeps.
pub struct ApprovalBrokerState {
    redactor: Arc<Redactor>,
    risk_classifier: Arc<RiskClassifier>,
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
        Self::with_shared_limits(
            Arc::new(redactor),
            Arc::new(risk_classifier),
            max_pending,
            max_resolved_history,
        )
    }

    /// Constructs a new broker state machine sharing caller-owned [`Arc<Redactor>`] and
    /// [`Arc<RiskClassifier>`] engines without recompiling their automata.
    #[must_use]
    pub fn with_shared_engines(
        redactor: Arc<Redactor>,
        risk_classifier: Arc<RiskClassifier>,
    ) -> Self {
        Self::with_shared_limits(
            redactor,
            risk_classifier,
            MAX_PENDING_APPROVALS,
            DEFAULT_MAX_RESOLVED_HISTORY,
        )
    }

    /// Constructs a new broker state machine with shared engines and bounded pending/history limits.
    #[must_use]
    pub fn with_shared_limits(
        redactor: Arc<Redactor>,
        risk_classifier: Arc<RiskClassifier>,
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

    /// Runs defensive command risk classification (taking `max(raw, escape/invisible-stripped)`)
    /// and unified multi-pass secret redaction/sanitization outside any broker mutex lock.
    #[must_use]
    pub fn prepare_submission(
        redactor: &Redactor,
        risk_classifier: &RiskClassifier,
        request: &SubmitApprovalRequest,
    ) -> PreparedApproval {
        // Classify risk BEFORE redaction (over both raw and escape/invisible-stripped views)
        // so neither secret placeholders nor ZWSP/soft-hyphen/ANSI splits can downgrade a
        // destructive command.
        let assessment = classify_command_defensive(risk_classifier, &request.redacted_command);
        let classifier_risk = map_risk_level(assessment.level);
        let risk_level = request.risk_level.max(classifier_risk);

        let agent_kind =
            redactor.redact_and_sanitize(&request.agent_kind, true, MAX_PROTOCOL_TAG_BYTES);
        let hook_event =
            redactor.redact_and_sanitize(&request.hook_event, true, MAX_PROTOCOL_TAG_BYTES);
        let summary =
            redactor.redact_and_sanitize(&request.summary, false, MAX_PROTOCOL_TEXT_BYTES);
        let redacted_command =
            redactor.redact_and_sanitize(&request.redacted_command, false, MAX_PROTOCOL_TEXT_BYTES);
        let caller_reason =
            redactor.redact_and_sanitize(&request.reason, false, MAX_PROTOCOL_TEXT_BYTES);

        let reason = match assessment.primary_reason() {
            Some(classifier_reason) if classifier_risk > request.risk_level => {
                if caller_reason.is_empty() {
                    truncate_utf8(classifier_reason, MAX_PROTOCOL_TEXT_BYTES).to_owned()
                } else {
                    let combined = format!("{classifier_reason} ({caller_reason})");
                    redactor.redact_and_sanitize(&combined, false, MAX_PROTOCOL_TEXT_BYTES)
                }
            }
            Some(classifier_reason) if caller_reason.is_empty() => {
                truncate_utf8(classifier_reason, MAX_PROTOCOL_TEXT_BYTES).to_owned()
            }
            _ => caller_reason,
        };

        let timeout_ms = request.timeout_ms.clamp(1, MAX_APPROVAL_TIMEOUT_MS);

        PreparedApproval {
            pane_id: request.pane_id,
            agent_kind,
            hook_event,
            summary,
            redacted_command,
            payload_sha256: request.payload_sha256,
            caller_risk_level: request.risk_level,
            risk_level,
            reason,
            timeout_ms,
        }
    }

    /// Registers a [`PreparedApproval`] without performing any regex scanning or risk
    /// classification under the caller's lock.
    pub fn submit_prepared(
        &mut self,
        prepared: PreparedApproval,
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

        let deadline_ms = now_ms.saturating_add(prepared.timeout_ms);
        let approval_id = ApprovalId(raw_id);
        self.next_approval_id = next_id;

        if prepared.risk_level > prepared.caller_risk_level {
            tracing::warn!(
                approval_id = %approval_id,
                caller_risk = ?prepared.caller_risk_level,
                escalated_risk = ?prepared.risk_level,
                "escalated approval risk level based on command classifier"
            );
        }

        let wire_request = ApprovalRequest {
            approval_id,
            pane_id: prepared.pane_id.unwrap_or(UNBOUND_PANE_ID),
            summary: prepared.summary.clone(),
            redacted_command: prepared.redacted_command.clone(),
            payload_sha256: prepared.payload_sha256,
            risk_level: prepared.risk_level,
            reason: prepared.reason.clone(),
        };

        let pending = PendingApproval {
            approval_id,
            pane_id: prepared.pane_id,
            agent_kind: prepared.agent_kind,
            hook_event: prepared.hook_event,
            summary: prepared.summary,
            redacted_command: prepared.redacted_command,
            payload_sha256: prepared.payload_sha256,
            risk_level: prepared.risk_level,
            reason: prepared.reason,
            created_at_ms: now_ms,
            deadline_ms,
            state: ApprovalState::Pending,
        };

        self.entries.insert(approval_id, pending);
        self.pending_count = self.pending_count.saturating_add(1);

        Ok((approval_id, wire_request))
    }

    /// Validates bounds, redacts all free-form text, enforces monotonic risk escalation via
    /// [`RiskClassifier::classify_command`], allocates a monotonic non-zero [`ApprovalId`],
    /// and registers a new [`PendingApproval`].
    pub fn submit(
        &mut self,
        request: &SubmitApprovalRequest,
        now_ms: u64,
    ) -> Result<(ApprovalId, ApprovalRequest), TimelineError> {
        let prepared = Self::prepare_submission(&self.redactor, &self.risk_classifier, request);
        self.submit_prepared(prepared, now_ms)
    }

    /// Verifies that `approval_id` is currently [`ApprovalState::Pending`], has not expired at
    /// `now_ms`, and matches `expected_payload_sha256` in constant time, **without** mutating state.
    ///
    /// Used by two-phase durable brokers to claim and commit SQLite CAS before transitioning
    /// in-memory state.
    pub fn check_pending_cas(
        &self,
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
        now_ms: u64,
    ) -> Result<&PendingApproval, CasRejectReason> {
        let Some(entry) = self.entries.get(&approval_id) else {
            return Err(CasRejectReason::NotFound);
        };
        if let ApprovalState::Resolved(existing) = &entry.state {
            return Err(CasRejectReason::AlreadyResolved(existing.outcome));
        }
        if now_ms >= entry.deadline_ms {
            return Err(CasRejectReason::Expired);
        }
        if !constant_time_eq_32(&expected_payload_sha256, &entry.payload_sha256) {
            tracing::warn!(
                approval_id = %approval_id,
                "CAS approval resolution rejected: payload digest mismatch"
            );
            return Err(CasRejectReason::DigestMismatch);
        }
        Ok(entry)
    }

    /// Commits a pre-verified, already-persisted [`ApprovalResolution`] onto a currently
    /// [`ApprovalState::Pending`] entry. Returns `true` if the transition occurred.
    pub fn commit_resolved(
        &mut self,
        approval_id: ApprovalId,
        resolution: ApprovalResolution,
    ) -> bool {
        let Some(entry) = self.entries.get_mut(&approval_id) else {
            return false;
        };
        if !matches!(entry.state, ApprovalState::Pending) {
            return false;
        }
        entry.state = ApprovalState::Resolved(resolution);
        self.pending_count = self.pending_count.saturating_sub(1);
        self.record_resolved(approval_id);
        true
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

    /// Snapshots [`ApprovalState::Pending`] entries matching `predicate` in priority order
    /// (`P0Critical` ahead of `P1Approval`, then oldest first) without performing regex scanning,
    /// allowing callers to drop mutex guards before calling [`PendingApproval::to_pending_ask_summary`].
    #[must_use]
    pub fn snapshot_pending_where(
        &self,
        mut predicate: impl FnMut(&PendingApproval) -> bool,
    ) -> Vec<PendingApproval> {
        if self.pending_count == 0 {
            return Vec::new();
        }
        let mut pending: Vec<PendingApproval> = self
            .entries
            .values()
            .filter(|entry| matches!(entry.state, ApprovalState::Pending) && predicate(entry))
            .cloned()
            .collect();
        pending.sort_by_key(|entry| {
            let priority = if entry.risk_level == ApprovalRiskLevel::Critical {
                PendingAskPriority::P0Critical
            } else {
                PendingAskPriority::P1Approval
            };
            (priority, entry.created_at_ms, entry.approval_id)
        });
        pending.truncate(MAX_PENDING_ASKS);
        pending
    }

    /// Projects active [`ApprovalState::Pending`] approvals into priority-ordered
    /// [`PendingAskSummary`] cards (`P0Critical` for `Critical` risk, else `P1Approval`).
    #[must_use]
    pub fn pending_asks(&self) -> Vec<PendingAskSummary> {
        let mut asks: Vec<PendingAskSummary> = self
            .entries
            .values()
            .filter(|entry| matches!(entry.state, ApprovalState::Pending))
            .map(|entry| entry.to_pending_ask_summary(&self.redactor))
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
