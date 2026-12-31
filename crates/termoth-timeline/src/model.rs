use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use termoth_protocol::{
    MAX_PROTOCOL_TAG_BYTES, MAX_PROTOCOL_TEXT_BYTES, MAX_TIMELINE_EVENTS, PaneId, TimelineActor,
    TimelineDiffOrigin, TimelineEventSummary,
};
use termoth_redact::{Redactor, strip_terminal_escapes_and_invisibles};

fn default_summary_redactor() -> Option<&'static Redactor> {
    static REDACTOR: OnceLock<Option<Redactor>> = OnceLock::new();
    REDACTOR.get_or_init(|| Redactor::new().ok()).as_ref()
}

/// Default maximum number of events retained per [`TimelineRing`] scope.
pub const MAX_EVENTS_PER_SCOPE: usize = 2_000;

/// Hard upper bound on configurable [`TimelineRing`] capacity.
const HARD_MAX_EVENTS_PER_SCOPE: usize = 10_000;

/// Maximum byte length for a normalized timeline event identifier.
pub const MAX_EVENT_ID_BYTES: usize = MAX_PROTOCOL_TAG_BYTES;

/// Maximum byte length for a redacted timeline event title.
pub const MAX_EVENT_TITLE_BYTES: usize = 512;

/// Maximum byte length for a redacted timeline event body.
pub const MAX_EVENT_BODY_BYTES: usize = MAX_PROTOCOL_TEXT_BYTES;

/// Maximum byte length for a redacted diff file path.
pub const MAX_DIFF_PATH_BYTES: usize = 512;

/// Maximum byte length for a redacted diff hunk preview.
pub const MAX_DIFF_HUNK_PREVIEW_BYTES: usize = 4 * 1024;

/// Truncates `input` to at most `max_bytes` on a valid UTF-8 character boundary.
#[must_use]
pub fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let end = input.floor_char_boundary(max_bytes);
    input.get(..end).unwrap_or_default()
}

/// Redacts all secrets in `text` BEFORE applying UTF-8 char-boundary truncation to `max_bytes`,
/// using unified multi-pass span-union redaction and ANSI/C1/BiDi/invisible sanitization.
///
/// Running [`Redactor::redact_and_sanitize_with_count`] prior to truncation ensures neither a
/// secret spanning the truncation boundary nor invisible/escape-split secrets can evade matching.
/// Returns `(redacted_and_bounded, redacted_count)`.
#[must_use]
pub fn redact_event_text(redactor: &Redactor, text: &str, max_bytes: usize) -> (String, usize) {
    redactor.redact_and_sanitize_with_count(text, false, max_bytes)
}

/// Semantic category of an activity event recorded on a pane or workspace timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TimelineEventKind {
    Message,
    ToolCall,
    ToolResult,
    Diff,
    Approval,
    Hook,
    StatusChange,
    Error,
}

impl TimelineEventKind {
    /// Returns the canonical lowercase protocol tag string for this event kind.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::ToolCall => "tool_call",
            Self::ToolResult => "tool_result",
            Self::Diff => "diff",
            Self::Approval => "approval",
            Self::Hook => "hook",
            Self::StatusChange => "status_change",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for TimelineEventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Unredacted diff payload passed into [`TimelineEvent::new_redacted`].
///
/// Free-form path and hunk fields are redacted in [`fmt::Debug`] output.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RawTimelineDiff<'a> {
    pub origin: TimelineDiffOrigin,
    pub path: &'a str,
    pub additions: u32,
    pub deletions: u32,
    pub hunk_preview: &'a str,
}

impl fmt::Debug for RawTimelineDiff<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawTimelineDiff")
            .field("origin", &self.origin)
            .field("path_len", &self.path.len())
            .field("additions", &self.additions)
            .field("deletions", &self.deletions)
            .field("hunk_preview_len", &self.hunk_preview.len())
            .finish()
    }
}

/// Redacted, bounded code diff attributed to a timeline activity event.
///
/// Path and hunk preview text are redacted in [`fmt::Debug`] output so structured logs
/// never expose file paths or source excerpts.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineDiff {
    pub origin: TimelineDiffOrigin,
    pub path: String,
    pub additions: u32,
    pub deletions: u32,
    pub hunk_preview: String,
}

impl TimelineDiff {
    /// Constructs a redacted and byte-bounded [`TimelineDiff`], returning the diff
    /// together with the total number of redacted secrets found across `path` and `hunk_preview`.
    #[must_use]
    pub fn new_redacted(redactor: &Redactor, raw: RawTimelineDiff<'_>) -> (Self, usize) {
        let (path, path_redactions) = redact_event_text(redactor, raw.path, MAX_DIFF_PATH_BYTES);
        let (hunk_preview, hunk_redactions) =
            redact_event_text(redactor, raw.hunk_preview, MAX_DIFF_HUNK_PREVIEW_BYTES);
        (
            Self {
                origin: raw.origin,
                path,
                additions: raw.additions,
                deletions: raw.deletions,
                hunk_preview,
            },
            path_redactions.saturating_add(hunk_redactions),
        )
    }

    /// Re-applies redaction and byte bounds in place, returning the number of new redactions.
    pub fn redact_in_place(&mut self, redactor: &Redactor) -> usize {
        let (path, path_redactions) = redact_event_text(redactor, &self.path, MAX_DIFF_PATH_BYTES);
        let (hunk_preview, hunk_redactions) =
            redact_event_text(redactor, &self.hunk_preview, MAX_DIFF_HUNK_PREVIEW_BYTES);
        self.path = path;
        self.hunk_preview = hunk_preview;
        path_redactions.saturating_add(hunk_redactions)
    }
}

impl fmt::Debug for TimelineDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimelineDiff")
            .field("origin", &self.origin)
            .field("path_len", &self.path.len())
            .field("additions", &self.additions)
            .field("deletions", &self.deletions)
            .field("hunk_preview_len", &self.hunk_preview.len())
            .finish()
    }
}

/// Unredacted event input passed into [`TimelineEvent::new_redacted`].
///
/// All free-form strings are redacted in [`fmt::Debug`] output.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RawTimelineEvent<'a> {
    pub event_id: &'a str,
    pub pane_id: Option<PaneId>,
    pub actor: TimelineActor,
    pub kind: TimelineEventKind,
    pub title: &'a str,
    pub body: &'a str,
    pub diff: Option<RawTimelineDiff<'a>>,
    pub timestamp_ms: u64,
}

impl fmt::Debug for RawTimelineEvent<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawTimelineEvent")
            .field("event_id_len", &self.event_id.len())
            .field("pane_id", &self.pane_id)
            .field("actor", &self.actor)
            .field("kind", &self.kind)
            .field("title_len", &self.title.len())
            .field("body_len", &self.body.len())
            .field("diff", &self.diff)
            .field("timestamp_ms", &self.timestamp_ms)
            .finish()
    }
}

/// Normalized, redacted activity event stored in a pane or workspace timeline.
///
/// Identifier, title, body, and diff text are redacted in [`fmt::Debug`] output so structured
/// logs never leak timeline text or excerpts.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineEvent {
    pub event_id: String,
    pub pane_id: Option<PaneId>,
    pub actor: TimelineActor,
    pub kind: TimelineEventKind,
    pub title: String,
    pub body: String,
    pub diff: Option<TimelineDiff>,
    pub timestamp_ms: u64,
    pub redacted_count: usize,
}

impl TimelineEvent {
    /// Builds a normalized [`TimelineEvent`] after passing all text fields (`event_id`,
    /// `title`, `body`, and optional `diff`) through `redactor` and enforcing byte bounds.
    #[must_use]
    pub fn new_redacted(redactor: &Redactor, raw: RawTimelineEvent<'_>) -> Self {
        let (event_id, id_redactions) =
            redact_event_text(redactor, raw.event_id, MAX_EVENT_ID_BYTES);
        let (title, title_redactions) =
            redact_event_text(redactor, raw.title, MAX_EVENT_TITLE_BYTES);
        let (body, body_redactions) = redact_event_text(redactor, raw.body, MAX_EVENT_BODY_BYTES);
        let (diff, diff_redactions) = match raw.diff {
            Some(raw_diff) => {
                let (d, count) = TimelineDiff::new_redacted(redactor, raw_diff);
                (Some(d), count)
            }
            None => (None, 0),
        };

        let redacted_count = id_redactions
            .saturating_add(title_redactions)
            .saturating_add(body_redactions)
            .saturating_add(diff_redactions);

        Self {
            event_id,
            pane_id: raw.pane_id,
            actor: raw.actor,
            kind: raw.kind,
            title,
            body,
            diff,
            timestamp_ms: raw.timestamp_ms,
            redacted_count,
        }
    }

    /// Re-applies redaction and byte bounds in place, accumulating any newly redacted secrets
    /// into [`Self::redacted_count`].
    pub fn redact_in_place(&mut self, redactor: &Redactor) {
        let (event_id, id_redactions) =
            redact_event_text(redactor, &self.event_id, MAX_EVENT_ID_BYTES);
        let (title, title_redactions) =
            redact_event_text(redactor, &self.title, MAX_EVENT_TITLE_BYTES);
        let (body, body_redactions) = redact_event_text(redactor, &self.body, MAX_EVENT_BODY_BYTES);
        let diff_redactions = self
            .diff
            .as_mut()
            .map_or(0, |diff| diff.redact_in_place(redactor));

        self.event_id = event_id;
        self.title = title;
        self.body = body;
        self.redacted_count = self
            .redacted_count
            .saturating_add(id_redactions)
            .saturating_add(title_redactions)
            .saturating_add(body_redactions)
            .saturating_add(diff_redactions);
    }

    /// Projects this event into a wire-safe [`TimelineEventSummary`] bounded to protocol limits,
    /// re-running redaction and sanitization on the joined `title: body` summary so separately
    /// stored fields cannot recombine into an unredacted secret.
    #[must_use]
    pub fn to_summary(&self) -> TimelineEventSummary {
        match default_summary_redactor() {
            Some(redactor) => self.to_summary_with_redactor(redactor),
            None => self.to_summary_fallback(),
        }
    }

    /// Projects this event into a wire-safe [`TimelineEventSummary`] using a caller-supplied
    /// [`Redactor`] to re-redact and sanitize the joined `title: body` summary.
    #[must_use]
    pub fn to_summary_with_redactor(&self, redactor: &Redactor) -> TimelineEventSummary {
        let summary_full = self.joined_summary();
        let summary = redactor.redact_and_sanitize(&summary_full, false, MAX_PROTOCOL_TEXT_BYTES);
        let event_id = redactor.redact_and_sanitize(&self.event_id, true, MAX_PROTOCOL_TAG_BYTES);

        TimelineEventSummary {
            event_id,
            pane_id: self.pane_id,
            actor: self.actor,
            kind: self.kind.as_str().to_owned(),
            summary,
            diff_origin: self.diff.as_ref().map(|d| d.origin),
            timestamp_ms: self.timestamp_ms,
        }
    }

    fn joined_summary(&self) -> String {
        match (self.title.is_empty(), self.body.is_empty()) {
            (false, false) => format!("{}: {}", self.title, self.body),
            (false, true) => self.title.clone(),
            (true, false) => self.body.clone(),
            (true, true) => String::new(),
        }
    }

    fn to_summary_fallback(&self) -> TimelineEventSummary {
        let clean_summary = strip_terminal_escapes_and_invisibles(&self.joined_summary(), false);
        let clean_id = strip_terminal_escapes_and_invisibles(&self.event_id, true);
        TimelineEventSummary {
            event_id: truncate_utf8(&clean_id, MAX_PROTOCOL_TAG_BYTES).to_owned(),
            pane_id: self.pane_id,
            actor: self.actor,
            kind: self.kind.as_str().to_owned(),
            summary: truncate_utf8(&clean_summary, MAX_PROTOCOL_TEXT_BYTES).to_owned(),
            diff_origin: self.diff.as_ref().map(|d| d.origin),
            timestamp_ms: self.timestamp_ms,
        }
    }
}

impl fmt::Debug for TimelineEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimelineEvent")
            .field("event_id_len", &self.event_id.len())
            .field("pane_id", &self.pane_id)
            .field("actor", &self.actor)
            .field("kind", &self.kind)
            .field("title_len", &self.title.len())
            .field("body_len", &self.body.len())
            .field("diff", &self.diff)
            .field("timestamp_ms", &self.timestamp_ms)
            .field("redacted_count", &self.redacted_count)
            .finish()
    }
}

/// Bounded in-memory timeline ring buffer with `event_id` deduplication, pane filtering,
/// and clamped projection into protocol [`TimelineEventSummary`] lists.
pub struct TimelineRing {
    capacity: usize,
    events: VecDeque<TimelineEvent>,
    seen_ids: HashSet<String>,
}

impl Default for TimelineRing {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for TimelineRing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimelineRing")
            .field("len", &self.events.len())
            .field("capacity", &self.capacity)
            .finish()
    }
}

impl TimelineRing {
    /// Creates an empty ring buffer with the default capacity ([`MAX_EVENTS_PER_SCOPE`]).
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(MAX_EVENTS_PER_SCOPE)
    }

    /// Creates an empty ring buffer with capacity clamped to `1..=10_000`.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let bounded = capacity.clamp(1, HARD_MAX_EVENTS_PER_SCOPE);
        Self {
            capacity: bounded,
            events: VecDeque::with_capacity(bounded.min(MAX_EVENTS_PER_SCOPE)),
            seen_ids: HashSet::new(),
        }
    }

    /// Returns the number of retained events.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Returns `true` when no events are retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Returns the maximum number of events retained before evicting the oldest entry.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns `true` if a non-empty `event_id` is currently retained in the ring.
    #[must_use]
    pub fn contains_event_id(&self, event_id: &str) -> bool {
        !event_id.is_empty() && self.seen_ids.contains(event_id)
    }

    /// Clears all retained events and deduplication keys.
    pub fn clear(&mut self) {
        self.events.clear();
        self.seen_ids.clear();
    }

    /// Redacts `raw` via `redactor` and inserts the resulting [`TimelineEvent`].
    ///
    /// Returns `false` if an event with the same non-empty `event_id` is already retained.
    pub fn push_redacted(&mut self, redactor: &Redactor, raw: RawTimelineEvent<'_>) -> bool {
        let event = TimelineEvent::new_redacted(redactor, raw);
        self.push(event)
    }

    /// Sanitizes an existing [`TimelineEvent`] in place with `redactor` before inserting it.
    ///
    /// Returns `false` if an event with the same non-empty `event_id` is already retained.
    pub fn ingest(&mut self, redactor: &Redactor, mut event: TimelineEvent) -> bool {
        event.redact_in_place(redactor);
        self.push(event)
    }

    /// Inserts an already-redacted [`TimelineEvent`] into the ring, evicting the oldest entry
    /// when at capacity.
    ///
    /// Returns `false` if a non-empty `event_id` duplicates an entry currently in the ring.
    pub fn push(&mut self, event: TimelineEvent) -> bool {
        if !event.event_id.is_empty() && self.seen_ids.contains(&event.event_id) {
            return false;
        }

        if self.events.len() >= self.capacity
            && let Some(evicted) = self.events.pop_front()
            && !evicted.event_id.is_empty()
        {
            self.seen_ids.remove(&evicted.event_id);
        }

        if !event.event_id.is_empty() {
            self.seen_ids.insert(event.event_id.clone());
        }
        self.events.push_back(event);
        true
    }

    /// Returns up to `limit` most recent events matching `pane_id` (or all scopes when `None`),
    /// ordered chronologically from oldest to newest within the returned window.
    #[must_use]
    pub fn list(&self, pane_id: Option<PaneId>, limit: usize) -> Vec<&TimelineEvent> {
        if limit == 0 || self.events.is_empty() {
            return Vec::new();
        }
        let capped = limit.min(self.events.len());
        let mut out: Vec<&TimelineEvent> = self
            .events
            .iter()
            .rev()
            .filter(|event| pane_id.is_none_or(|target| event.pane_id == Some(target)))
            .take(capped)
            .collect();
        out.reverse();
        out
    }

    /// Snapshots up to `min(limit, MAX_TIMELINE_EVENTS)` most recent matching events as owned
    /// [`TimelineEvent`] clones in chronological order without running redaction, allowing callers
    /// to release mutex guards before calling [`TimelineEvent::to_summary_with_redactor`].
    #[must_use]
    pub fn snapshot_cloned(&self, pane_id: Option<PaneId>, limit: usize) -> Vec<TimelineEvent> {
        let clamped = limit.min(MAX_TIMELINE_EVENTS);
        self.list(pane_id, clamped).into_iter().cloned().collect()
    }

    /// Projects up to `min(limit, MAX_TIMELINE_EVENTS)` most recent matching events into
    /// protocol [`TimelineEventSummary`] records in chronological order.
    #[must_use]
    pub fn summaries(&self, pane_id: Option<PaneId>, limit: usize) -> Vec<TimelineEventSummary> {
        let clamped = limit.min(MAX_TIMELINE_EVENTS);
        self.list(pane_id, clamped)
            .into_iter()
            .map(TimelineEvent::to_summary)
            .collect()
    }

    /// Projects up to `min(limit, MAX_TIMELINE_EVENTS)` most recent matching events into
    /// protocol [`TimelineEventSummary`] records using a caller-supplied [`Redactor`].
    #[must_use]
    pub fn summaries_with_redactor(
        &self,
        redactor: &Redactor,
        pane_id: Option<PaneId>,
        limit: usize,
    ) -> Vec<TimelineEventSummary> {
        let clamped = limit.min(MAX_TIMELINE_EVENTS);
        self.list(pane_id, clamped)
            .into_iter()
            .map(|event| event.to_summary_with_redactor(redactor))
            .collect()
    }
}
