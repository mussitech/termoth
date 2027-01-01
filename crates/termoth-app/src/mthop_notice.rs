//! Which questions between agents raise a notice, and which of them it still shows.

use std::collections::HashMap;

use termoth_protocol::{ApprovalRiskLevel, PendingAskSource, PendingAskSummary};

/// A question by ask id and send time.
type Key = (String, u64);

fn key(ask: &PendingAskSummary) -> Key {
    (ask.ask_id.clone(), ask.created_at_ms)
}

/// The notices of one window, fed by each pending list.
#[derive(Debug, Default)]
pub struct QuestionNotices {
    /// Every question listed while the window runs; `true` once it can raise nothing more, else
    /// it was there already and raises one if its reply deadline passes.
    // shortcut: never pruned, prune when one window sees many thousands of questions.
    seen: HashMap<Key, bool>,
    /// When the first list of this connection arrived; `None` before it.
    since_ms: Option<u64>,
    shown: Vec<Key>,
}

impl QuestionNotices {
    /// What the next list holds was there already.
    pub fn reconnected(&mut self) {
        self.since_ms = None;
        self.shown.clear();
    }

    /// Takes in a pending list. `true` when a question joined the notice.
    pub fn observe(&mut self, asks: &[PendingAskSummary], now_ms: u64) -> bool {
        let since = self.since_ms;
        self.since_ms.get_or_insert(now_ms);
        self.shown
            .retain(|shown| asks.iter().any(|ask| key(ask) == *shown));
        let mut joined = false;
        for ask in asks {
            if ask.source != PendingAskSource::MthopMessage {
                continue;
            }
            let key = key(ask);
            let overdue = ask.risk_level != ApprovalRiskLevel::Normal;
            let done = self.seen.get(&key).copied();
            let (done, raise) = match (since, done) {
                (None, done) => (overdue || done == Some(true), false),
                // Sent before the first list and not in it: old, only now within the list.
                (Some(since), None) => {
                    let new = ask.created_at_ms >= since;
                    (new || overdue, new)
                }
                (Some(_), Some(false)) => (overdue, overdue),
                (Some(_), Some(true)) => (true, false),
            };
            if raise {
                self.shown.push(key.clone());
                joined = true;
            }
            self.seen.insert(key, done);
        }
        joined
    }

    /// Takes the notice down; its questions raise nothing again.
    pub fn dismiss(&mut self) {
        self.shown.clear();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    /// The questions of the notice that `asks` still lists, in its order.
    #[must_use]
    pub fn shown<'a>(&self, asks: &'a [PendingAskSummary]) -> Vec<&'a PendingAskSummary> {
        asks.iter()
            .filter(|ask| self.shown.contains(&key(ask)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use termoth_protocol::PendingAskPriority;

    use super::*;

    fn question(id: &str, sent_at_ms: u64, overdue: bool) -> PendingAskSummary {
        PendingAskSummary {
            ask_id: id.to_owned(),
            priority: PendingAskPriority::P2Reply,
            source: PendingAskSource::MthopMessage,
            pane_id: None,
            approval_id: None,
            payload_sha256: None,
            title: "a -> b".to_owned(),
            detail: String::new(),
            risk_level: if overdue {
                ApprovalRiskLevel::Elevated
            } else {
                ApprovalRiskLevel::Normal
            },
            created_at_ms: sent_at_ms,
        }
    }

    #[test]
    fn only_a_new_or_newly_overdue_question_raises_a_notice_and_only_once() {
        let mut notices = QuestionNotices::default();
        let mut asks = vec![question("old", 10, false), question("late", 11, true)];
        assert!(!notices.observe(&asks, 100));
        asks.push(question("new", 200, false));
        assert!(notices.observe(&asks, 210));
        assert_eq!(notices.shown(&asks).len(), 1);
        notices.dismiss();
        // Overdue afterwards: the one already noticed stays quiet, the one from before does not.
        asks = vec![question("new", 200, true), question("old", 10, true)];
        assert!(notices.observe(&asks, 300));
        assert_eq!(
            notices.shown(&asks).first().map(|ask| ask.ask_id.as_str()),
            Some("old")
        );
        notices.reconnected();
        assert!(!notices.observe(&asks, 400));
        assert!(!notices.observe(&asks, 410));
    }
}
