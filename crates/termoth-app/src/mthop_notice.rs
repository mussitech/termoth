//! Which questions between agents need the person, and which of them the notice still shows.

use std::collections::HashMap;

use termoth_protocol::{ApprovalRiskLevel, PendingAskSource, PendingAskSummary};

/// How long no new card is raised after one left by its close button or by time.
const QUIET_MS: u64 = 5 * 60_000;
/// How long a question stays remembered after the last list that had it.
const REMEMBER_MS: u64 = 60 * 60_000;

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

/// What is kept of a question listed before.
#[derive(Debug, Clone, Copy)]
struct Seen {
    watch: Watch,
    /// When the latest list that had it was taken in.
    listed_ms: u64,
}

/// The notices of one window, fed by each pending list and each peer list.
#[derive(Debug, Default)]
pub struct QuestionNotices {
    /// The questions listed in the last hour.
    seen: HashMap<Key, Seen>,
    /// When the first list of this connection arrived; `None` before it. Taken back with the
    /// clock, so that a question sent after it was set back does not look older.
    since_ms: Option<u64>,
    /// When the latest peer list of this connection arrived.
    peers_read_ms: Option<u64>,
    /// When a card last left by its close button or by time.
    left_ms: Option<u64>,
    /// The card. Its questions are spent only by [`Self::saw`], so one that is taken off it
    /// unseen can raise it again.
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

    /// Takes in the latest pending list, with `asked` reading the latest peer list; `in_list`
    /// while the person has the list of pending asks in front of them. `true` when a question
    /// joined the card.
    pub fn observe(
        &mut self,
        asks: &[PendingAskSummary],
        now_ms: u64,
        in_list: bool,
        asked: impl Fn(&PendingAskSummary) -> Asked,
    ) -> bool {
        if in_list {
            self.dismiss();
        }
        let first = self.since_ms.is_none();
        let since = self.since_ms.map_or(now_ms, |since| since.min(now_ms));
        self.since_ms = Some(since);
        let quiet = self
            .left_ms
            .and_then(|left| now_ms.checked_sub(left))
            .is_some_and(|ago| ago < QUIET_MS);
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
            let mut watch = match self.seen.get(&key) {
                Some(seen) => seen.watch,
                // In the first list, or sent before it and only now within a list: old.
                None if first || ask.created_at_ms < since => {
                    if overdue {
                        Watch::Done
                    } else {
                        Watch::Unchecked
                    }
                }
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
                if in_list {
                    watch = Watch::Done;
                } else if !quiet {
                    self.shown.push((key.clone(), why));
                    joined = true;
                }
            }
            let listed_ms = now_ms;
            self.seen.insert(key, Seen { watch, listed_ms });
        }
        self.seen
            .retain(|_, seen| now_ms.saturating_sub(seen.listed_ms) < REMEMBER_MS);
        joined
    }

    /// The card is in view: its questions raise nothing again.
    pub fn saw(&mut self) {
        for (shown, _) in &self.shown {
            if let Some(seen) = self.seen.get_mut(shown) {
                seen.watch = Watch::Done;
            }
        }
    }

    /// Takes the card down, for a person who has its questions in front of them.
    pub fn dismiss(&mut self) {
        self.saw();
        self.shown.clear();
    }

    /// Takes the card down by its close button or by time. Until a while has passed, what
    /// needs the person is gathered for the next card.
    pub fn put_away(&mut self, now_ms: u64) {
        self.dismiss();
        self.left_ms = Some(now_ms);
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
        assert!(!notices.observe(&asks, 100, false, closed));
        // What was closed or overdue at connect stays quiet.
        notices.peers_read(110);
        assert!(!notices.observe(&asks, 120, false, closed));

        // A peer list older than the question says nothing about who it was put to.
        asks.push(question("new", 200, false));
        assert!(!notices.observe(&asks, 210, false, closed));
        notices.peers_read(220);
        assert!(!notices.observe(&asks, 230, false, working));
        assert!(notices.observe(&asks, 240, false, closed));
        assert_eq!(notices.shown(&asks).len(), 1);

        // Taken off before it was in view, by the receiver being back, by a list without it
        // or by a reconnect: it is not spent.
        assert!(!notices.observe(&asks, 241, false, working));
        assert!(notices.is_empty());
        assert!(notices.observe(&asks, 242, false, closed));
        assert!(!notices.observe(&[], 243, false, closed));
        assert!(notices.observe(&asks, 244, false, closed));
        notices.reconnected();
        assert!(!notices.observe(&asks, 245, false, closed));
        notices.peers_read(246);
        assert!(notices.observe(&asks, 247, false, closed));
        // Once in view it is.
        notices.saw();
        assert!(!notices.observe(&asks, 248, false, working));
        assert!(!notices.observe(&asks, 249, false, closed));

        // The deadline needs no peer list, and a question from before raises on it too.
        asks = vec![question("new", 200, true), question("old", 12, true)];
        assert!(notices.observe(&asks, 300, false, working));
        let shown: Vec<_> = notices
            .shown(&asks)
            .iter()
            .map(|(ask, why)| (ask.ask_id.clone(), *why))
            .collect();
        assert_eq!(shown, [("old".to_owned(), Why::NoAnswer)]);

        // After a card is put away, what comes waits and then shares one card.
        notices.put_away(1_000);
        asks.push(question("first", 1_100, true));
        assert!(!notices.observe(&asks, 1_200, false, working));
        asks.push(question("second", 1_300, true));
        assert!(!notices.observe(&asks, 1_000 + QUIET_MS - 1, false, working));
        assert!(notices.observe(&asks, 1_000 + QUIET_MS, false, working));
        assert_eq!(notices.shown(&asks).len(), 2);
    }
}
