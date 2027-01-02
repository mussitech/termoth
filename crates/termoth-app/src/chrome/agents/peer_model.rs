//! An mthop session as the list shows it, and what the list does with it.

use std::fmt;

use gpui::SharedString;
use termoth_protocol::{
    CodingAgent, MAX_MTHOP_PEERS, MthopPeerStatus, MthopResumeRefusal, MthopResumeRequest, PaneId,
};

use crate::chrome::TooltipLine;
use crate::chrome::asks_hub::format_age;

/// Questions a row tooltip spells out; the rest are counted.
const PEER_TOOLTIP_QUESTIONS: usize = 6;

/// A question a session asked that still waits for a reply, pre-sanitized.
#[derive(Clone, PartialEq, Eq)]
pub struct AskedQuestion {
    pub asked: SharedString,
    /// `None` when the one asked is not in the peer list.
    pub asked_open: Option<bool>,
    pub sent_at_ms: u64,
    pub first_line: SharedString,
}

impl fmt::Debug for AskedQuestion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AskedQuestion")
            .field("asked_len", &self.asked.len())
            .field("asked_open", &self.asked_open)
            .field("sent_at_ms", &self.sent_at_ms)
            .field("first_line_len", &self.first_line.len())
            .finish()
    }
}

/// Pre-sanitized read-only `mthop` v5 peer row displayed in the Agent View roster.
///
/// Free-text fields (`name`, `agent`) are omitted from [`fmt::Debug`] (printing byte lengths only)
/// so structured logs never leak peer or workspace identifiers.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentPeerItem {
    pub name: SharedString,
    pub agent: Option<SharedString>,
    pub status: MthopPeerStatus,
    pub pending_messages: u32,
    pub needs_reply_count: u32,
    /// Questions this session asked that still wait for a reply.
    pub awaiting_reply_count: u32,
    /// Those questions, one each.
    pub asked: Vec<AskedQuestion>,
    pub last_used_at_ms: u64,
    /// The daemon's key; zero from a daemon too old to give one.
    pub key: u64,
    pub link: PeerLink,
    /// Closed, and shown under the very name the daemon takes.
    pub forgettable: bool,
}

/// Where a click on a peer goes.
#[derive(Clone, PartialEq, Eq)]
pub enum PeerLink {
    /// The daemon is too old to say.
    Unknown,
    /// `title` is the pane's own, never text from the peer.
    InPane {
        pane_id: PaneId,
        title: SharedString,
    },
    /// In a pane that is not in this window.
    NotHere,
    Outside,
    /// Closed, with nothing known about resuming it.
    Closed,
    /// Closed; a click resumes it in a new tab.
    Resumable,
    /// Closed, and why it cannot be resumed.
    Unresumable(MthopResumeRefusal),
}

impl fmt::Debug for PeerLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => f.write_str("Unknown"),
            Self::InPane { pane_id, .. } => f.debug_tuple("InPane").field(pane_id).finish(),
            Self::NotHere => f.write_str("NotHere"),
            Self::Outside => f.write_str("Outside"),
            Self::Closed => f.write_str("Closed"),
            Self::Resumable => f.write_str("Resumable"),
            Self::Unresumable(why) => f.debug_tuple("Unresumable").field(why).finish(),
        }
    }
}

impl AgentPeerItem {
    pub(super) fn is_open(&self) -> bool {
        self.status != MthopPeerStatus::Offline
    }

    pub(super) const fn has_pending(&self) -> bool {
        self.needs_reply_count > 0 || self.awaiting_reply_count > 0
    }

    /// Whether the person can do something about it: an open session owes an answer. Waiting
    /// for another agent's answer is not that.
    pub(super) fn needs_attention(&self) -> bool {
        self.is_open() && self.needs_reply_count > 0
    }

    /// Says that every one asked is known to be offline.
    pub(super) fn unanswerable_label(&self) -> Option<String> {
        let closed = |question: &AskedQuestion| question.asked_open == Some(false);
        (!self.asked.is_empty() && self.asked.iter().all(closed)).then(|| {
            format!(
                "{} asked, no one online to answer",
                self.awaiting_reply_count
            )
        })
    }

    /// The tooltip lines of the questions: to whom and when, then the first line.
    pub(super) fn question_lines(&self, now_ms: u64) -> Vec<TooltipLine> {
        let mut lines = Vec::new();
        for question in self.asked.iter().take(PEER_TOOLTIP_QUESTIONS) {
            // The name goes last: the header is one line, and only the name may be cut.
            let mut head = match format_age(now_ms, question.sent_at_ms).as_deref() {
                Some("now") => "just now · ".to_owned(),
                Some(age) => format!("{age} ago · "),
                None => String::new(),
            };
            if question.asked_open == Some(false) {
                head.push_str("offline · ");
            }
            head.push_str(&format!("to {}", question.asked));
            lines.push(TooltipLine::one_line(head));
            if !question.first_line.is_empty() {
                lines.push(question.first_line.clone().into());
            }
        }
        let more = self.asked.len().saturating_sub(PEER_TOOLTIP_QUESTIONS);
        if more > 0 {
            lines.push(SharedString::from(format!("{more} more asked")).into());
        }
        lines
    }
}

/// The peer list as shown: each group in display order.
#[derive(Debug, Default)]
pub struct PeerGroups<'a> {
    pub attention: Vec<&'a AgentPeerItem>,
    pub running: Vec<&'a AgentPeerItem>,
    pub offline: Vec<&'a AgentPeerItem>,
}

/// Splits the peers whose name or role contains `filter` into open sessions that owe an answer,
/// other open sessions and closed ones, each most recently used first. Closed sessions with
/// something pending lead their group.
#[must_use]
pub fn group_peers<'a>(peers: &'a [AgentPeerItem], filter: &str) -> PeerGroups<'a> {
    let needle = filter.trim().to_lowercase();
    let matches = |text: &str| text.to_lowercase().contains(&needle);
    let mut shown: Vec<&AgentPeerItem> = peers
        .iter()
        .filter(|peer| matches(&peer.name) || peer.agent.as_deref().is_some_and(matches))
        .collect();
    shown.sort_by(|a, b| {
        b.last_used_at_ms
            .cmp(&a.last_used_at_ms)
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut groups = PeerGroups::default();
    for peer in shown {
        if peer.needs_attention() {
            groups.attention.push(peer);
        } else if peer.is_open() {
            groups.running.push(peer);
        } else {
            groups.offline.push(peer);
        }
    }
    groups.offline.sort_by_key(|peer| !peer.has_pending());
    groups
}

impl fmt::Debug for AgentPeerItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentPeerItem")
            .field("name_len", &self.name.len())
            .field("agent_len", &self.agent.as_deref().map(str::len))
            .field("status", &self.status)
            .field("pending_messages", &self.pending_messages)
            .field("needs_reply_count", &self.needs_reply_count)
            .field("awaiting_reply_count", &self.awaiting_reply_count)
            .field("asked_len", &self.asked.len())
            .field("last_used_at_ms", &self.last_used_at_ms)
            .field("link", &self.link)
            .field("forgettable", &self.forgettable)
            .finish()
    }
}

/// The filter that applies: what is typed in the field, which is always at hand.
#[must_use]
pub fn effective_peer_filter(query: &str) -> &str {
    query.trim()
}

/// Whether the closed sessions are on screen. A filter searches them, so it opens the group.
#[must_use]
pub fn offline_group_shown(expanded: bool, filter: &str) -> bool {
    expanded || !filter.trim().is_empty()
}

/// Keys of the closed sessions that "Forget N closed" is about: only those on screen.
#[must_use]
pub fn forgettable_shown_keys(groups: &PeerGroups<'_>, offline_shown: bool) -> Vec<u64> {
    let offline: &[&AgentPeerItem] = if offline_shown { &groups.offline } else { &[] };
    offline
        .iter()
        .filter(|peer| peer.forgettable)
        .map(|peer| peer.key)
        .take(MAX_MTHOP_PEERS)
        .collect()
}

/// Why a session is not resumed, in the words shown on its row or in the header.
#[must_use]
pub const fn resume_refusal_text(why: MthopResumeRefusal) -> &'static str {
    match why {
        MthopResumeRefusal::StillOpen => "Already open",
        MthopResumeRefusal::InvalidName => "Name mthop cannot take",
        MthopResumeRefusal::Gone => "That session is gone",
        MthopResumeRefusal::Changed => "That session changed",
        MthopResumeRefusal::NoConversation => "No saved conversation",
        MthopResumeRefusal::FolderMissing => "Its folder is missing",
        MthopResumeRefusal::AlreadyResuming(_) => "Already opening",
        MthopResumeRefusal::UnknownAccount => "Unknown mthop account",
    }
}

/// What a click or `Enter` on a peer row does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerAction {
    Go(PaneId),
    Resume(MthopResumeRequest),
}

/// `None` for a row that goes nowhere, which a closed one is while a resume is pending.
#[must_use]
pub fn peer_action(peer: &AgentPeerItem, resume_pending: bool) -> Option<PeerAction> {
    match peer.link {
        PeerLink::InPane { pane_id, .. } => Some(PeerAction::Go(pane_id)),
        // As shown: a session used since is refused.
        PeerLink::Resumable if !resume_pending => Some(PeerAction::Resume(MthopResumeRequest {
            key: peer.key,
            last_used_at_ms: peer.last_used_at_ms,
        })),
        _ => None,
    }
}

/// Keys of the rows on screen that a click or Enter opens, in display order.
#[must_use]
pub fn clickable_peer_keys(groups: &PeerGroups<'_>, offline_shown: bool) -> Vec<u64> {
    let offline: &[&AgentPeerItem] = if offline_shown { &groups.offline } else { &[] };
    groups
        .attention
        .iter()
        .chain(&groups.running)
        .chain(offline)
        .filter(|peer| matches!(peer.link, PeerLink::InPane { .. } | PeerLink::Resumable))
        .map(|peer| peer.key)
        .collect()
}

/// The row the arrow keys move to. `None` when no row can be opened.
#[must_use]
pub fn step_peer_cursor(keys: &[u64], current: Option<u64>, down: bool) -> Option<u64> {
    let at = current.and_then(|current| keys.iter().position(|key| *key == current));
    let next = match at {
        Some(at) if down => (at + 1).min(keys.len().saturating_sub(1)),
        Some(at) => at.saturating_sub(1),
        None if down => 0,
        None => keys.len().saturating_sub(1),
    };
    keys.get(next).copied()
}

/// Whether a closed session's row offers another account: one that can be resumed, of a tool
/// `mthop` has accounts for.
#[must_use]
pub fn offers_account_resume(peer: &AgentPeerItem) -> bool {
    peer.link == PeerLink::Resumable
        && matches!(
            peer.agent
                .as_deref()
                .and_then(CodingAgent::from_process_name),
            Some(CodingAgent::Claude | CodingAgent::Antigravity)
        )
}
