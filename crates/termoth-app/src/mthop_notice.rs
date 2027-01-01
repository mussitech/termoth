//! Which questions between agents need the person, and which of them the notice still shows.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use termoth_protocol::{ApprovalRiskLevel, PendingAskSource, PendingAskSummary};

/// How long a card stays where it can be seen.
const LINGER: Duration = Duration::from_secs(10);
/// How long a question must have been in view to count as seen.
const MIN_VIEW: Duration = Duration::from_secs(2);
/// A frame asked for that comes this late says that none were being drawn.
const LATE: Duration = Duration::from_secs(1);
/// How long no new card is raised after one leaves.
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

/// What a frame drawn with the window in front and on screen has before the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sight {
    /// Neither, or no such frame.
    Nothing,
    /// The card, with nothing over it.
    Card,
    /// The list of pending asks.
    List,
}

/// What is kept of a question listed before.
#[derive(Debug, Clone, Copy)]
struct Seen {
    watch: Watch,
    /// When the latest list that had it was taken in.
    listed_ms: u64,
    /// The latest list found that it needs the person, and it was not seen.
    needs: bool,
    /// The first of the unbroken run of frames that had it in view.
    viewed_since: Option<Instant>,
}

/// The notices of one window, fed by each pending list and each peer list.
#[derive(Debug, Default)]
pub struct QuestionNotices {
    /// The questions listed in the last hour.
    seen: HashMap<Key, Seen>,
    /// When the first list of this connection arrived; `None` before it. Taken back with the
    /// clock, so that a question sent after it was set back does not look older, and on past
    /// each question forgotten, so that one that returns does not look new.
    since_ms: Option<u64>,
    /// When the latest peer list of this connection was read.
    peers_read_ms: Option<u64>,
    /// When a card last left.
    left_ms: Option<u64>,
    /// The card. Its questions are spent only by [`Self::drawn`], so one that is taken off it
    /// before that can raise it again.
    shown: Vec<(Key, Why)>,
    /// Counts the cards.
    card: u64,
    /// The first of the unbroken run of frames that had this card in view.
    card_since: Option<Instant>,
    /// This card has been in view for the least a question needs.
    card_viewed: bool,
    /// When the next frame is needed to count the time in view.
    due: Option<Instant>,
}

impl QuestionNotices {
    /// What the next list holds was there already.
    pub fn reconnected(&mut self) {
        self.since_ms = None;
        self.peers_read_ms = None;
        self.shown.clear();
        self.card_viewed = false;
        self.looked_away();
        for seen in self.seen.values_mut() {
            seen.needs = false;
        }
    }

    /// A peer list arrived, read from `read_ms`. It says nothing about the sessions of
    /// questions sent after that.
    pub fn peers_read(&mut self, read_ms: u64) {
        self.peers_read_ms = Some(read_ms);
    }

    /// Takes back what a clock set back has left in the future.
    fn clock(&mut self, now_ms: u64) {
        self.since_ms = self.since_ms.map(|since| since.min(now_ms));
        self.peers_read_ms = self.peers_read_ms.filter(|read| *read <= now_ms);
    }

    /// Takes in the latest pending list, with `asked` reading the latest peer list; `None`
    /// from it for a question that cannot be put on a card. `true` when a question joined
    /// the card.
    pub fn observe(
        &mut self,
        asks: &[PendingAskSummary],
        now_ms: u64,
        asked: impl Fn(&PendingAskSummary) -> Option<Asked>,
    ) -> bool {
        self.clock(now_ms);
        let first = self.since_ms.is_none();
        let since = *self.since_ms.get_or_insert(now_ms);
        let quiet = self
            .left_ms
            .and_then(|left| now_ms.checked_sub(left))
            .is_some_and(|ago| ago < QUIET_MS);
        let before: Vec<Key> = self.shown.iter().map(|(shown, _)| shown.clone()).collect();
        self.shown
            .retain(|(shown, _)| asks.iter().any(|ask| key(ask) == *shown));
        for seen in self.seen.values_mut() {
            seen.needs = false;
        }
        let mut joined = false;
        for ask in asks {
            if ask.source != PendingAskSource::MthopMessage {
                continue;
            }
            let key = key(ask);
            let Some(state) = asked(ask) else {
                self.shown.retain(|(shown, _)| *shown != key);
                if let Some(seen) = self.seen.get_mut(&key) {
                    seen.listed_ms = now_ms;
                }
                continue;
            };
            let asked = match self.peers_read_ms {
                Some(read_ms) if ask.created_at_ms < read_ms => state,
                _ => Asked::Unknown,
            };
            let overdue = ask.risk_level != ApprovalRiskLevel::Normal;
            let why = match asked {
                Asked::Cannot(why) => Some(why),
                Asked::Unknown | Asked::CanAnswer => overdue.then_some(Why::NoAnswer),
            };
            let known = self.seen.get(&key).copied();
            let mut watch = match known {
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
                && !quiet
                && let Some(why) = why
            {
                self.shown.push((key.clone(), why));
                joined = true;
            }
            let seen = Seen {
                watch,
                listed_ms: now_ms,
                needs: watch != Watch::Done && why.is_some(),
                viewed_since: known.and_then(|seen| seen.viewed_since),
            };
            self.seen.insert(key, seen);
        }
        let since_ms = &mut self.since_ms;
        self.seen.retain(|(_, sent_at_ms), seen| {
            let keep = now_ms.saturating_sub(seen.listed_ms) < REMEMBER_MS;
            if !keep {
                *since_ms = (*since_ms).max(Some(sent_at_ms.saturating_add(1)));
            }
            keep
        });
        // What is neither on the card nor owed one starts over when it comes back.
        for (key, seen) in &mut self.seen {
            if !seen.needs && !self.shown.iter().any(|(shown, _)| shown == key) {
                seen.viewed_since = None;
            }
        }
        if self.shown.is_empty() {
            // It was in view and what it held is gone: the next one waits as after any card.
            if self.card_viewed {
                self.put_away(now_ms);
            }
        } else if !self.shown.iter().any(|(shown, _)| before.contains(shown)) {
            self.card = self.card.wrapping_add(1);
            self.card_since = None;
            self.card_viewed = false;
        }
        joined
    }

    /// A frame was drawn. The only thing that counts time in view, spends a question and takes
    /// a card down by time.
    pub fn drawn(&mut self, sight: Sight, now: Instant, now_ms: u64) {
        self.clock(now_ms);
        let late = self
            .due
            .is_some_and(|due| now.saturating_duration_since(due) > LATE);
        if late || sight == Sight::Nothing {
            self.looked_away();
        }
        if sight == Sight::Nothing {
            return;
        }
        let shown = &self.shown;
        let mut due: Option<Instant> = None;
        let mut need = |at: Instant| due = Some(due.map_or(at, |due| due.min(at)));
        for (key, seen) in &mut self.seen {
            let on_card = shown.iter().any(|(shown, _)| shown == key);
            let in_sight = on_card || (sight == Sight::List && seen.needs);
            if !in_sight || seen.watch == Watch::Done {
                seen.viewed_since = None;
                continue;
            }
            let from = *seen.viewed_since.get_or_insert(now);
            if now.saturating_duration_since(from) >= MIN_VIEW {
                seen.watch = Watch::Done;
                seen.needs = false;
            } else {
                need(from + MIN_VIEW);
            }
        }
        if sight == Sight::List {
            // The list shows what the card held.
            let seen = &self.seen;
            self.shown.retain(|(shown, _)| {
                seen.get(shown)
                    .is_some_and(|seen| seen.watch != Watch::Done)
            });
            self.card_since = None;
            if self.shown.is_empty() {
                self.card_viewed = false;
            }
        } else if !self.shown.is_empty() {
            let since = *self.card_since.get_or_insert(now);
            let viewed = now.saturating_duration_since(since);
            self.card_viewed |= viewed >= MIN_VIEW;
            if viewed >= LINGER {
                self.put_away(now_ms);
                return;
            }
            need(since + LINGER);
        }
        self.due = due;
    }

    /// The window is behind or off screen, or something covers it all: the time in view
    /// starts over.
    pub fn looked_away(&mut self) {
        self.card_since = None;
        self.due = None;
        for seen in self.seen.values_mut() {
            seen.viewed_since = None;
        }
    }

    /// Takes the card down. Until a while has passed, what needs the person is gathered for
    /// the next card; what was not in view long enough is still owed one.
    pub fn put_away(&mut self, now_ms: u64) {
        self.shown.clear();
        self.card_viewed = false;
        self.looked_away();
        self.left_ms = Some(now_ms);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    /// Changes each time a card appears: when none of the questions on it was on the one
    /// before.
    #[must_use]
    pub fn card(&self) -> u64 {
        self.card
    }

    /// When a frame must be drawn for the time in view to be counted.
    #[must_use]
    pub fn due(&self) -> Option<Instant> {
        self.due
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
        let closed = |ask: &PendingAskSummary| {
            Some(match ask.ask_id.as_str() {
                "gone" | "new" => Asked::Cannot(Why::Closed),
                _ => Asked::CanAnswer,
            })
        };
        let working = |_: &PendingAskSummary| Some(Asked::CanAnswer);
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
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

        // Taken off before it was in view, by the receiver being back, by a list without it
        // or by a reconnect: it is not spent.
        assert!(!notices.observe(&asks, 241, working));
        assert!(notices.is_empty());
        assert!(notices.observe(&asks, 242, closed));
        assert!(!notices.observe(&[], 243, closed));
        assert!(notices.observe(&asks, 244, closed));
        notices.reconnected();
        assert!(!notices.observe(&asks, 245, closed));
        notices.peers_read(246);
        assert!(notices.observe(&asks, 247, closed));

        // Nor by a time with no frames, or with the window away between two of them.
        notices.drawn(Sight::Card, at(0), 248);
        notices.drawn(Sight::Card, at(60_000), 249);
        notices.looked_away();
        notices.drawn(Sight::Card, at(62_000), 250);
        assert!(!notices.observe(&asks, 251, working));
        assert!(notices.observe(&asks, 252, closed));
        // Once in view long enough it is, and then the card that loses it starts the quiet.
        notices.drawn(Sight::Card, at(70_000), 253);
        notices.drawn(Sight::Card, at(72_000), 254);
        assert!(!notices.observe(&asks, 255, working));
        assert!(!notices.observe(&asks, 256, closed));
        asks = vec![question("new", 200, true), question("old", 12, true)];
        assert!(!notices.observe(&asks, 257, working));

        // The deadline needs no peer list, and a question from before raises on it too.
        let next = 255 + QUIET_MS;
        assert!(notices.observe(&asks, next, working));
        let shown: Vec<_> = notices
            .shown(&asks)
            .iter()
            .map(|(ask, why)| (ask.ask_id.clone(), *why))
            .collect();
        assert_eq!(shown, [("old".to_owned(), Why::NoAnswer)]);

        // A card whose questions are all replaced in one list is another card.
        let card = notices.card();
        asks = vec![question("other", next, true)];
        assert!(notices.observe(&asks, next + 1, working));
        assert_ne!(notices.card(), card);

        // One that joins just before the card leaves is owed the next one.
        notices.drawn(Sight::Card, at(100_000), next + 2);
        notices.drawn(Sight::Card, at(102_000), next + 3);
        asks.push(question("joins", next + 3, true));
        assert!(notices.observe(&asks, next + 4, working));
        notices.drawn(Sight::Card, at(109_900), next + 5);
        notices.drawn(Sight::Card, at(110_000), next + 6);
        assert!(notices.is_empty());
        assert!(!notices.observe(&asks, next + 6 + QUIET_MS - 1, working));
        assert!(notices.observe(&asks, next + 6 + QUIET_MS, working));
        assert_eq!(notices.shown(&asks).len(), 1);
        // The list of pending asks takes as long to spend it.
        notices.drawn(Sight::List, at(200_000), next + 7 + QUIET_MS);
        assert!(!notices.is_empty());
        notices.drawn(Sight::List, at(202_000), next + 8 + QUIET_MS);
        assert!(notices.is_empty());
    }
}
