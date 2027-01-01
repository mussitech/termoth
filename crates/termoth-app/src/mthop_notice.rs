//! Which questions between agents need the person, and which of them the notice still shows.

use std::collections::HashMap;

use termoth_protocol::{ApprovalRiskLevel, PendingAskSource, PendingAskSummary};

/// A question by ask id and send time.
type Key = (String, u64);

fn key(ask: &PendingAskSummary) -> Key {
    (ask.ask_id.clone(), ask.created_at_ms)
}

/// Why a question needs the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Closed,
    LimitReached,
    WaitingForYou,
    /// Past its reply deadline.
    NoAnswer,
}

impl Why {
    /// In a few words, for a question sent at `sent_at_ms`.
    #[must_use]
    pub fn words(self, now_ms: u64, sent_at_ms: u64) -> String {
        match self {
            Self::Closed => "closed".to_owned(),
            Self::LimitReached => "limit reached".to_owned(),
            Self::WaitingForYou => "waiting for you".to_owned(),
            Self::NoAnswer => {
                let minutes = now_ms.saturating_sub(sent_at_ms) / 60_000;
                let age = match minutes {
                    0..60 => format!("{minutes} min"),
                    60..1_440 => format!("{} h", minutes / 60),
                    1_440..2_880 => "1 day".to_owned(),
                    _ => format!("{} days", minutes / 1_440),
                };
                format!("no answer for {age}")
            }
        }
    }
}

/// What is known of the session a question was put to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    Unknown,
    /// Nothing says that it cannot answer.
    CanAnswer,
    Cannot(Why),
}

/// What a question may still raise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Watch {
    /// Nothing more.
    Done,
    /// It was there at connect and the session asked has not been known since: if that one
    /// cannot answer when it first is, it could not already.
    Unchecked,
    Armed,
}

/// The notices of one window, fed by each pending list.
#[derive(Debug, Default)]
pub struct QuestionNotices {
    /// Every question listed while the window runs.
    // shortcut: never pruned, prune when one window sees many thousands of questions.
    seen: HashMap<Key, Watch>,
    /// When the first list of this connection arrived; `None` before it.
    since_ms: Option<u64>,
    /// When the latest peer list of this connection arrived.
    peers_read_ms: Option<u64>,
    shown: Vec<(Key, Why)>,
}

impl QuestionNotices {
    /// What the next list holds was there already.
    pub fn reconnected(&mut self) {
        self.since_ms = None;
        self.peers_read_ms = None;
        self.shown.clear();
    }

    /// A peer list arrived. It says nothing about the sessions of questions sent after it.
    pub fn peers_read(&mut self, now_ms: u64) {
        self.peers_read_ms = Some(now_ms);
    }

    /// Takes in a pending list, with `asked` reading the latest peer list. `true` when a
    /// question joined the notice.
    pub fn observe(
        &mut self,
        asks: &[PendingAskSummary],
        now_ms: u64,
        asked: impl Fn(&PendingAskSummary) -> Asked,
    ) -> bool {
        let since = self.since_ms;
        self.since_ms.get_or_insert(now_ms);
        self.shown
            .retain(|(shown, _)| asks.iter().any(|ask| key(ask) == *shown));
        let mut joined = false;
        for ask in asks {
            if ask.source != PendingAskSource::MthopMessage {
                continue;
            }
            let key = key(ask);
            let asked = match self.peers_read_ms {
                Some(read_ms) if ask.created_at_ms < read_ms => asked(ask),
                _ => Asked::Unknown,
            };
            let overdue = ask.risk_level != ApprovalRiskLevel::Normal;
            let why = match asked {
                Asked::Cannot(why) => Some(why),
                Asked::Unknown | Asked::CanAnswer => overdue.then_some(Why::NoAnswer),
            };
            let was = self.seen.get(&key).copied();
            // Sent before the first list and not in it: old, only now within the list.
            let old = since.is_none_or(|since| was.is_none() && ask.created_at_ms < since);
            let mut watch = match was {
                Some(Watch::Done) => Watch::Done,
                _ if old && overdue => Watch::Done,
                _ if old => Watch::Unchecked,
                Some(watch) => watch,
                None => Watch::Armed,
            };
            if watch == Watch::Unchecked {
                watch = match asked {
                    Asked::Cannot(_) if !overdue => Watch::Done,
                    Asked::CanAnswer => Watch::Armed,
                    Asked::Unknown | Asked::Cannot(_) => Watch::Unchecked,
                };
            }
            if let Some(at) = self.shown.iter().position(|(shown, _)| *shown == key) {
                // What the card says follows the session, once it is known.
                if asked != Asked::Unknown {
                    match why {
                        Some(why) => self.shown[at].1 = why,
                        None => {
                            self.shown.remove(at);
                        }
                    }
                }
            } else if watch != Watch::Done
                && let Some(why) = why
            {
                self.shown.push((key.clone(), why));
                watch = Watch::Done;
                joined = true;
            }
            self.seen.insert(key, watch);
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

    /// The questions of the notice that `asks` still lists, in its order, each with why.
    #[must_use]
    pub fn shown<'a>(&self, asks: &'a [PendingAskSummary]) -> Vec<(&'a PendingAskSummary, Why)> {
        asks.iter()
            .filter_map(|ask| {
                let key = key(ask);
                let (_, why) = self.shown.iter().find(|(shown, _)| *shown == key)?;
                Some((ask, *why))
            })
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
    fn a_question_raises_a_notice_only_when_it_needs_the_person_and_only_once() {
        let closed = |ask: &PendingAskSummary| match ask.ask_id.as_str() {
            "gone" | "new" => Asked::Cannot(Why::Closed),
            _ => Asked::CanAnswer,
        };
        let working = |_: &PendingAskSummary| Asked::CanAnswer;
        let mut notices = QuestionNotices::default();
        let mut asks = vec![
            question("gone", 10, false),
            question("late", 11, true),
            question("old", 12, false),
        ];
        assert!(!notices.observe(&asks, 100, closed));
        // What was closed or overdue at connect stays quiet.
        notices.peers_read(110);
        assert!(!notices.observe(&asks, 120, closed));

        // A peer list older than the question says nothing about who it was put to.
        asks.push(question("new", 200, false));
        assert!(!notices.observe(&asks, 210, closed));
        notices.peers_read(220);
        assert!(!notices.observe(&asks, 230, working));
        assert!(notices.observe(&asks, 240, closed));
        assert_eq!(notices.shown(&asks).len(), 1);
        notices.dismiss();
        assert!(!notices.observe(&asks, 250, closed));

        // The deadline needs no peer list, and a question from before raises on it too.
        asks = vec![question("new", 200, true), question("old", 12, true)];
        assert!(notices.observe(&asks, 300, working));
        let shown: Vec<_> = notices
            .shown(&asks)
            .iter()
            .map(|(ask, why)| (ask.ask_id.clone(), *why))
            .collect();
        assert_eq!(shown, [("old".to_owned(), Why::NoAnswer)]);
        notices.reconnected();
        assert!(!notices.observe(&asks, 400, working));
        assert!(!notices.observe(&asks, 410, working));
    }
}
