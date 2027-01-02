//! Which questions between agents need the person, and which of them the notice still shows.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use termoth_protocol::{ApprovalRiskLevel, PendingAskSource, PendingAskSummary};

/// How long cards are in view, all added up, before one leaves and a quiet time starts.
const LINGER: Duration = Duration::from_secs(10);
/// How long a question must have been in view, all added up, to count as seen.
const MIN_VIEW: Duration = Duration::from_secs(2);
/// A frame asked for that comes this late says that none were being drawn.
const LATE: Duration = Duration::from_secs(1);
/// How long no new card is raised after one leaves, and how long with no card in view starts
/// their time over.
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
                    0 => "under 1 min".to_owned(),
                    1..60 => format!("{minutes} min"),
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

/// Why a question needs the person, if it does.
fn why(asked: Asked, overdue: bool) -> Option<Why> {
    match asked {
        Asked::Cannot(why) => Some(why),
        Asked::Unknown | Asked::CanAnswer => overdue.then_some(Why::NoAnswer),
    }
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

/// Where a frame puts questions before the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The card.
    Card,
    /// The list of pending asks.
    List,
}

/// What the last frame drawn has in view.
#[derive(Debug)]
struct Frame {
    drawn: Instant,
    place: Place,
    /// Its questions that are not seen yet.
    unseen: Vec<Key>,
    /// When a time is up, so that another frame is needed.
    due: Instant,
}

/// What is kept of a question listed before.
#[derive(Debug, Clone, Copy)]
struct Seen {
    watch: Watch,
    /// When the latest list that had it was taken in.
    listed_ms: u64,
    /// The latest list found that it needs the person, and it was not seen.
    needs: bool,
    /// How long it has been in view.
    viewed: Duration,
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
    /// When a card last left by time or by the person.
    left_ms: Option<u64>,
    /// The card. A question on it is spent only by being in view or by [`Self::put_away`].
    shown: Vec<(Key, Why)>,
    /// Counts the cards.
    card: u64,
    /// How long cards have been in view since the last quiet time or pause as long.
    card_time: Duration,
    /// When a card was last in view.
    card_seen: Option<Instant>,
    /// Set only by [`Self::built`], and counted once.
    on_screen: Option<Frame>,
}

impl QuestionNotices {
    /// What the next list holds was there already.
    pub fn reconnected(&mut self) {
        self.since_ms = None;
        self.peers_read_ms = None;
        self.shown.clear();
        for seen in self.seen.values_mut() {
            seen.needs = false;
        }
    }

    /// A peer list arrived, read from `read_ms`. It says nothing about the sessions of
    /// questions sent after that.
    pub fn peers_read(&mut self, read_ms: u64) {
        self.peers_read_ms = Some(read_ms);
    }

    /// What `state`, read from the latest peer list, says of `ask`: nothing when the list is
    /// older than the question.
    fn asked_by(&self, ask: &PendingAskSummary, state: Asked) -> Asked {
        match self.peers_read_ms {
            Some(read_ms) if ask.created_at_ms < read_ms => state,
            _ => Asked::Unknown,
        }
    }

    /// How many questions of `asks` need the person now. The condition of the card, whether or
    /// not a card still shows them: a question seen is no less stuck.
    pub fn needing(
        &self,
        asks: &[PendingAskSummary],
        asked: impl Fn(&PendingAskSummary) -> Asked,
    ) -> usize {
        asks.iter()
            .filter(|ask| ask.source == PendingAskSource::MthopMessage)
            .filter(|ask| {
                let overdue = ask.risk_level != ApprovalRiskLevel::Normal;
                why(self.asked_by(ask, asked(ask)), overdue).is_some()
            })
            .count()
    }

    /// Takes back what a clock set back has left in the future.
    fn clock(&mut self, now_ms: u64) {
        self.since_ms = self.since_ms.map(|since| since.min(now_ms));
        self.peers_read_ms = self.peers_read_ms.filter(|read| *read <= now_ms);
        self.left_ms = self.left_ms.map(|left| left.min(now_ms));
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
            .is_some_and(|left| now_ms.saturating_sub(left) < QUIET_MS);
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
            let asked = self.asked_by(ask, state);
            let overdue = ask.risk_level != ApprovalRiskLevel::Normal;
            let why = why(asked, overdue);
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
                viewed: known.map_or(Duration::ZERO, |seen| seen.viewed),
            };
            self.seen.insert(key, seen);
        }
        let since_ms = &mut self.since_ms;
        self.seen.retain(|(_, sent_at_ms), seen| {
            let keep = now_ms.saturating_sub(seen.listed_ms) < REMEMBER_MS;
            if !keep {
                // A date in the future counts only up to the list that had it.
                let sent_ms = (*sent_at_ms).min(seen.listed_ms);
                *since_ms = (*since_ms).max(Some(sent_ms.saturating_add(1)));
            }
            keep
        });
        if !self.shown.is_empty() && !self.shown.iter().any(|(shown, _)| before.contains(shown)) {
            self.card = self.card.wrapping_add(1);
        }
        joined
    }

    /// Counts the time what the last frame built was on screen, which is up to now. The only
    /// thing that adds time in view.
    pub fn count(&mut self, now: Instant, now_ms: u64) {
        self.clock(now_ms);
        let Some(frame) = self.on_screen.take() else {
            return;
        };
        if now.saturating_duration_since(frame.due) > LATE {
            return;
        }
        let time = now.saturating_duration_since(frame.drawn);
        for key in &frame.unseen {
            let Some(seen) = self.seen.get_mut(key) else {
                continue;
            };
            seen.viewed = seen.viewed.saturating_add(time);
            if seen.viewed >= MIN_VIEW {
                seen.watch = Watch::Done;
                seen.needs = false;
                // Seen in the list, it has no use for the card.
                if frame.place == Place::List {
                    self.shown.retain(|(shown, _)| shown != key);
                }
            }
        }
        if frame.place == Place::Card {
            self.card_seen = Some(now);
            self.card_time = self.card_time.saturating_add(time);
            if self.card_time >= LINGER {
                self.leave(now_ms);
            }
        }
    }

    /// A frame built `asks` into `place`, with the window in front and on screen and nothing
    /// over them.
    pub fn built<'a>(
        &mut self,
        place: Place,
        asks: impl IntoIterator<Item = &'a PendingAskSummary>,
        now: Instant,
    ) {
        let pause = Duration::from_millis(QUIET_MS);
        if place == Place::Card
            && self
                .card_seen
                .is_some_and(|seen| now.saturating_duration_since(seen) >= pause)
        {
            self.card_time = Duration::ZERO;
        }
        let card_left = (place == Place::Card).then(|| LINGER.saturating_sub(self.card_time));
        let mut unseen = Vec::new();
        let mut wait: Option<Duration> = None;
        for ask in asks {
            let key = key(ask);
            let left = self.seen.get(&key).and_then(|seen| {
                let counts = seen.watch != Watch::Done && (place == Place::Card || seen.needs);
                counts.then(|| MIN_VIEW.saturating_sub(seen.viewed))
            });
            if left.is_some() {
                unseen.push(key);
            }
            wait = [wait, left, card_left].into_iter().flatten().min();
        }
        if place == Place::Card && wait.is_some() {
            self.card_seen = Some(now);
        }
        self.on_screen = wait.map(|wait| Frame {
            drawn: now,
            place,
            unseen,
            due: now + wait,
        });
    }

    /// The window is off screen, which may draw nothing to say so: what the last frame built
    /// counts for nothing.
    pub fn looked_away(&mut self) {
        self.on_screen = None;
    }

    /// The person acted on the card: what it holds is spent.
    pub fn put_away(&mut self, now_ms: u64) {
        for (key, _) in &self.shown {
            if let Some(seen) = self.seen.get_mut(key) {
                seen.watch = Watch::Done;
                seen.needs = false;
            }
        }
        self.leave(now_ms);
    }

    /// Takes the card down. Until a while has passed, what needs the person is gathered for
    /// the next card.
    fn leave(&mut self, now_ms: u64) {
        self.shown.clear();
        self.card_time = Duration::ZERO;
        self.on_screen = None;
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
        self.on_screen.as_ref().map(|frame| frame.due)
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

    /// One frame: counts the one before, then builds the card or the list.
    fn frame(
        notices: &mut QuestionNotices,
        place: Place,
        asks: &[PendingAskSummary],
        now: Instant,
        now_ms: u64,
    ) {
        notices.count(now, now_ms);
        let built: Vec<_> = match place {
            Place::Card => notices
                .shown(asks)
                .into_iter()
                .map(|(ask, _)| ask)
                .collect(),
            Place::List => asks.iter().collect(),
        };
        notices.built(place, built, now);
    }

    #[test]
    fn a_stuck_question_needs_the_person_with_or_without_a_card() {
        let asked = |ask: &PendingAskSummary| match ask.ask_id.as_str() {
            "gone" => Asked::Cannot(Why::Closed),
            _ => Asked::CanAnswer,
        };
        let asks = [
            question("gone", 10, false),
            question("late", 11, true),
            question("fine", 12, false),
        ];
        let mut notices = QuestionNotices::default();
        notices.observe(&asks, 100, |ask| Some(asked(ask)));
        // Before a peer list says who is closed, only the deadline tells.
        assert_eq!(notices.needing(&asks, asked), 1);
        notices.peers_read(110);
        assert_eq!(notices.needing(&asks, asked), 2);
        notices.put_away(120);
        assert_eq!(notices.needing(&asks, asked), 2);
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

        // Nor by a time with no frames, or with the window off screen between two of them.
        frame(&mut notices, Place::Card, &asks, at(0), 250);
        frame(&mut notices, Place::Card, &asks, at(60_000), 250);
        notices.looked_away();
        frame(&mut notices, Place::Card, &asks, at(62_000), 250);
        assert!(!notices.observe(&asks, 251, working));
        assert!(notices.observe(&asks, 252, closed));

        // A disconnect empties the lists: nothing is built, so nothing is spent.
        notices.looked_away();
        frame(&mut notices, Place::Card, &asks, at(70_000), 252);
        frame(&mut notices, Place::Card, &[], at(71_000), 252);
        frame(&mut notices, Place::List, &[], at(90_000), 252);
        notices.reconnected();
        assert!(!notices.observe(&asks, 253, closed));
        notices.peers_read(254);
        assert!(notices.observe(&asks, 255, closed));

        // The time in view adds up, and then the question is spent.
        frame(&mut notices, Place::Card, &asks, at(100_000), 255);
        frame(&mut notices, Place::Card, &asks, at(101_000), 255);
        assert!(!notices.observe(&asks, 256, working));
        assert!(!notices.observe(&asks, 257, closed));

        // The deadline needs no peer list, and a question from before raises on it too.
        asks = vec![question("new", 200, true), question("old", 12, true)];
        assert!(notices.observe(&asks, 258, working));
        let shown: Vec<_> = notices
            .shown(&asks)
            .iter()
            .map(|(ask, why)| (ask.ask_id.clone(), *why))
            .collect();
        assert_eq!(shown, [("old".to_owned(), Why::NoAnswer)]);

        // Acting on the card spends what it holds, however short it was in view.
        notices.put_away(300);
        let next = 300 + QUIET_MS;
        asks.push(question("first", next, true));
        assert!(!notices.observe(&asks, next - 1, working));
        assert!(notices.observe(&asks, next, working));
        assert_eq!(notices.shown(&asks).len(), 1);

        // Questions replaced one after another share one time, and one that joins just
        // before it is up is owed the next card.
        frame(&mut notices, Place::Card, &asks, at(200_000), next + 3);
        frame(&mut notices, Place::Card, &asks, at(202_000), next + 3);
        let card = notices.card();
        asks = vec![question("second", next, true)];
        assert!(notices.observe(&asks, next + 1, working));
        assert_ne!(notices.card(), card);
        frame(&mut notices, Place::Card, &asks, at(205_000), next + 3);
        frame(&mut notices, Place::Card, &asks, at(207_000), next + 3);
        asks.push(question("joins", next + 2, true));
        assert!(notices.observe(&asks, next + 2, working));
        frame(&mut notices, Place::Card, &asks, at(209_900), next + 3);
        frame(&mut notices, Place::Card, &asks, at(210_000), next + 3);
        assert!(notices.is_empty());
        assert!(!notices.observe(&asks, next + 3 + QUIET_MS - 1, working));
        assert!(notices.observe(&asks, next + 3 + QUIET_MS, working));
        assert_eq!(notices.shown(&asks).len(), 1);

        // The list of pending asks spends it too, and takes it off the card.
        frame(
            &mut notices,
            Place::List,
            &asks,
            at(300_000),
            next + 3 + QUIET_MS,
        );
        assert!(!notices.is_empty());
        frame(
            &mut notices,
            Place::List,
            &asks,
            at(302_000),
            next + 3 + QUIET_MS,
        );
        assert!(notices.is_empty());

        // After a pause as long as the quiet time, with no card in view, the time starts over.
        let later = next + 4 + QUIET_MS;
        asks.push(question("after", later, true));
        assert!(notices.observe(&asks, later, working));
        for ms in [400_000, 402_000, 409_000, 709_000, 710_000] {
            frame(&mut notices, Place::Card, &asks, at(ms), later);
        }
        assert!(!notices.is_empty());
    }
}
