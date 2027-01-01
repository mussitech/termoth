//! Which panes wait for the person, why, and since when.
//!
//! A finished turn is not waiting: the daemon maps a program's `done` to `Idle`. `NeedsYou` comes
//! only from a program that reports itself blocked or failed (OSC 7501) and from a pending ask, so
//! nothing here reads the terminal's text.

use termoth_protocol::{
    ApprovalId, PaneId, PaneStatus, PendingAskPriority, PendingAskSource, PendingAskSummary,
};

use crate::chrome::asks_hub::format_age;

/// Why a pane waits. The order is the one shown when several reasons meet in one tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WaitReason {
    /// A hook holds the agent until the person approves or denies.
    Approval,
    /// The program says it is blocked or failed; which of the two is not carried to the app.
    Attention,
}

/// A pane, or a tab, that waits for the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waiting {
    pub reason: WaitReason,
    /// Unix milliseconds; `None` when the start was not seen and the daemon does not say.
    pub since_ms: Option<u64>,
}

impl Waiting {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self.reason {
            WaitReason::Approval => "Needs approval",
            WaitReason::Attention => "Needs you",
        }
    }

    /// How long it has waited (`now`, `2m`, `1h`), if the start is known.
    #[must_use]
    pub fn age(self, now_ms: u64) -> Option<String> {
        self.since_ms.and_then(|since| format_age(now_ms, since))
    }

    /// One state for two panes of a tab: the stronger reason and the oldest known start.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        Self {
            reason: self.reason.min(other.reason),
            since_ms: [self.since_ms, other.since_ms].into_iter().flatten().min(),
        }
    }
}

/// The waiting state of one pane. `status` is the daemon's own, without the ask override.
/// `is_optimistic` tells an approval whose `created_at_ms` the app made up until the daemon lists
/// it; `seen_ms` is when the app saw the pane start waiting.
#[must_use]
pub fn pane_waiting(
    pane_id: PaneId,
    status: PaneStatus,
    asks: &[PendingAskSummary],
    is_optimistic: impl Fn(ApprovalId) -> bool,
    seen_ms: Option<u64>,
) -> Option<Waiting> {
    if matches!(status, PaneStatus::Exited { .. }) {
        return None;
    }
    let mut waiting =
        matches!(status, PaneStatus::NeedsYou).then_some((WaitReason::Attention, None));
    for ask in asks {
        if ask.pane_id != Some(pane_id) || ask.priority == PendingAskPriority::P3Decision {
            continue;
        }
        let (reason, since) = waiting.get_or_insert((WaitReason::Attention, None));
        if ask.source == PendingAskSource::HookApproval {
            *reason = WaitReason::Approval;
            let listed = ask.approval_id.is_none_or(|id| !is_optimistic(id));
            if listed && ask.created_at_ms > 0 {
                *since = Some(since.map_or(ask.created_at_ms, |s: u64| s.min(ask.created_at_ms)));
            }
        }
    }
    waiting.map(|(reason, since)| Waiting {
        reason,
        since_ms: since.or(seen_ms),
    })
}

/// The pane to go to: the one after `current` in the queue, oldest known start first and unknown
/// ones after, in their given order. Without `current` in the queue, the first.
#[must_use]
pub fn next_waiting(mut queue: Vec<(PaneId, Waiting)>, current: Option<PaneId>) -> Option<PaneId> {
    queue.sort_by_key(|(_, waiting)| (waiting.since_ms.is_none(), waiting.since_ms));
    let after = queue
        .iter()
        .position(|(pane_id, _)| Some(*pane_id) == current)
        .map_or(0, |index| index + 1);
    queue
        .get(after)
        .or_else(|| queue.first())
        .map(|(pane_id, _)| *pane_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shortcut must reach every waiting pane, oldest first, and start over after the last.
    #[test]
    fn next_waiting_cycles_oldest_first_and_leaves_unknown_starts_last() {
        let pane = |id, since_ms| {
            (
                PaneId(id),
                Waiting {
                    reason: WaitReason::Attention,
                    since_ms,
                },
            )
        };
        let queue = vec![pane(1, None), pane(2, Some(20)), pane(3, Some(10))];
        let next = |current: Option<u64>| next_waiting(queue.clone(), current.map(PaneId));

        assert_eq!(next(None), Some(PaneId(3)));
        assert_eq!(next(Some(3)), Some(PaneId(2)));
        assert_eq!(next(Some(2)), Some(PaneId(1)));
        assert_eq!(next(Some(1)), Some(PaneId(3)));
    }
}
