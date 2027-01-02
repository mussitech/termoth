//! What keeps a held key from reaching more than the one thing its press was for.

use std::time::{Duration, Instant};

use gpui::Modifiers;

/// Longer than the usual delay before a held key repeats (X11 defaults to 660 ms).
// shortcut: a longer custom delay gets through; read the system's setting if someone has one.
const ENTER_REPEAT_QUIET_GAP: Duration = Duration::from_millis(800);

/// Longer than what parts the release and the press of an X11 repeat, which arrive together.
const X11_REPEAT_PAIR: Duration = Duration::from_millis(20);

fn within_quiet_gap(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) < ENTER_REPEAT_QUIET_GAP
}

/// Keeps the `Enter` that made a jump, or the key that acted in a sheet, from reaching what
/// comes next while it auto-repeats. It cannot trust `is_held`: gpui on X11 never sets it, and
/// on macOS it is `false` on the repeats of keys that go through the input context, as `Escape`.
#[derive(Debug, Default)]
pub(super) struct EnterRepeatGuard {
    /// The last press it counts from; `None` when it is off.
    last_press: Option<Instant>,
    /// The key it counts.
    key: &'static str,
    /// Whether only the release of the key ends the guard.
    until_release: bool,
    /// A release of the key has come, in a guard that does not wait for one.
    let_go: bool,
    /// Whether a release followed by a pause ends the guard: see [`Self::arm_once`].
    release_counts: bool,
    released_at: Option<Instant>,
    /// When a dialog last closed on an answer that came after its press.
    answered: Option<Instant>,
}

/// The keys that close or answer.
fn answer_key(key: &str) -> Option<&'static str> {
    match key {
        "escape" => Some("escape"),
        "enter" => Some("enter"),
        "space" => Some("space"),
        _ => None,
    }
}

/// The keys that move around a dialog on the way to the one that answers it.
fn moves_in_dialog(key: &str, shift: bool) -> bool {
    match key {
        "tab" => true,
        "up" | "down" | "left" | "right" | "pageup" | "pagedown" | "home" | "end" => !shift,
        _ => false,
    }
}

impl EnterRepeatGuard {
    /// `Enter` and `Space` can be armed after their release, as when a jump ends later, so a
    /// quiet gap ends their guard.
    pub(super) fn arm(&mut self, now: Instant) {
        self.arm_key(now, "enter", false);
    }

    pub(super) fn arm_space(&mut self, now: Instant) {
        self.arm_key(now, "space", false);
    }

    /// So that a held key closes or answers only one thing. The press of `key` did it, so its
    /// release is still to come. On X11 gpui may send one between two repeats, so there the
    /// quiet gap ends the guard. Only `Escape`, `Enter` and `Space` are counted.
    pub(super) fn arm_pressed(&mut self, key: &str, now: Instant, compositor: &str) {
        if let Some(key) = answer_key(key) {
            self.arm_key(now, key, compositor != "X11");
        }
    }

    /// So that one press decides one ask: `s`, `n`, or `Enter` on a denial's reason. As
    /// [`Self::arm_once`], with a guard of its own since only these decide: on X11 a real second
    /// press acts at once, and only a repeat is dropped and starts the wait again.
    pub(super) fn arm_decision(&mut self, key: &str, now: Instant, compositor: &str) {
        let key = match key {
            "s" => "s",
            "n" => "n",
            "enter" => "enter",
            _ => return,
        };
        self.arm_key(now, key, compositor != "X11");
        self.release_counts = compositor == "X11";
    }

    /// So that one press of `key` changes one thing on the screen it stays on. As
    /// [`Self::arm_pressed`], but on X11 a release with no press right behind it is a real one,
    /// so that a new press acts at once.
    pub(super) fn arm_once(&mut self, key: &str, now: Instant, compositor: &str) {
        self.arm_pressed(key, now, compositor);
        self.release_counts = compositor == "X11";
    }

    /// For what the system opened, by a key it does not tell: `Enter` or `Space`.
    pub(super) fn arm_opening(&mut self, now: Instant) {
        self.arm_key(now, "open", false);
    }

    fn counts(&self, key: &str) -> bool {
        key.eq_ignore_ascii_case(self.key)
            || (self.key == "open" && matches!(key, "enter" | "space"))
    }

    fn arm_key(&mut self, now: Instant, key: &'static str, until_release: bool) {
        self.last_press = Some(now);
        self.key = key;
        self.until_release = until_release;
        self.let_go = false;
        self.release_counts = false;
        self.released_at = None;
    }

    pub(super) fn released(&mut self, key: &str, now: Instant) {
        if !self.counts(key) {
            return;
        }
        if self.until_release {
            self.last_press = None;
        } else {
            self.let_go = true;
            self.released_at = self.release_counts.then_some(now);
        }
    }

    /// A dialog closed by itself, so a press may still be on its way to it.
    pub(super) fn closed_on_answer(&mut self, now: Instant) {
        self.answered = Some(now);
    }

    /// Whether this press was meant for a dialog that closed on its answer a moment ago.
    /// `aimed` says that it is for something opened since. With `Ctrl`, `Alt` or `Cmd` only
    /// `Enter` is still the dialog's, as a dialog takes it with any of them. A press that was
    /// not meant for the dialog ends the wait for one.
    pub(super) fn late_for_answer(
        &mut self,
        key: &str,
        mods: Modifiers,
        aimed: bool,
        now: Instant,
    ) -> bool {
        let shortcut = mods.control || mods.alt || mods.platform;
        let meant_for_dialog = match answer_key(key) {
            Some(answer) => answer == "enter" || !shortcut,
            None => !shortcut && moves_in_dialog(key, mods.shift),
        };
        let late = !aimed
            && meant_for_dialog
            && self
                .answered
                .is_some_and(|answered| within_quiet_gap(answered, now));
        if !late {
            self.answered = None;
        }
        late
    }

    /// A release may never reach a window that lost the focus, and macOS sends none while `Cmd`
    /// is down, so from here the quiet gap ends a guard that waits for one, and that of
    /// `Escape`. The gap starts again, for a key still held. A guard already over stays over.
    pub(super) fn release_may_be_lost(&mut self, now: Instant) {
        if !self.until_release {
            self.last_press = self.last_press.filter(|&last| within_quiet_gap(last, now));
        }
        if (self.key == "escape" || self.until_release) && self.last_press.is_some() {
            self.last_press = Some(now);
            self.until_release = false;
        }
    }

    /// A mouse press does not stop a held key from repeating, so it ends only the guard of a
    /// key already let go. Not that of `Escape`: on X11 its release may be false.
    pub(super) fn clicked(&mut self) {
        if self.let_go && self.key != "escape" {
            self.last_press = None;
        }
    }

    /// Whether to drop this key press. A dropped one extends the guard; another key ends it.
    pub(super) fn drops(&mut self, key: &str, is_held: bool, now: Instant) -> bool {
        let Some(last) = self.last_press else {
            return false;
        };
        let soon = within_quiet_gap(last, now);
        // shortcut: on X11 a key whose first repeat comes after the gap gets through; ask the
        // X server for its repeat state if someone meets that.
        let pressed_anew = self
            .released_at
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) > X11_REPEAT_PAIR);
        let repeat = self.counts(key) && !pressed_anew && (is_held || self.until_release || soon);
        self.last_press = repeat.then_some(now);
        if repeat {
            self.let_go = false;
        }
        repeat
    }
}

/// The arrow that is down, to tell a repeat of one where `is_held` does not: on macOS.
#[derive(Debug, Default)]
pub(super) struct ArrowDown {
    arrow: Option<&'static str>,
    /// Set when its release may not come: the latest time it was known to be down.
    unsure_since: Option<Instant>,
}

impl ArrowDown {
    /// Whether this press of `key` is a repeat of an arrow.
    pub(super) fn repeats(&mut self, key: &str, is_held: bool, now: Instant) -> bool {
        let arrow = match key {
            "up" => "up",
            "down" => "down",
            _ => return false,
        };
        let still_down = self
            .unsure_since
            .is_none_or(|since| within_quiet_gap(since, now));
        let same = self.arrow.replace(arrow) == Some(arrow) && still_down;
        // A repeat starts the time again; a new press is sure to be down.
        self.unsure_since = self.unsure_since.filter(|_| same).map(|_| now);
        same || is_held
    }

    pub(super) fn release_may_be_lost(&mut self, now: Instant) {
        let still_down = self
            .unsure_since
            .is_none_or(|since| within_quiet_gap(since, now));
        self.arrow = self.arrow.filter(|_| still_down);
        self.unsure_since = self.arrow.map(|_| now);
    }

    pub(super) fn released(&mut self, key: &str) {
        if self.arrow == Some(key) {
            *self = Self::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_enter_that_made_a_jump_never_reaches_the_terminal_by_repeating() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut guard = EnterRepeatGuard::default();

        // X11 repeats arrive as not held: the first after 660 ms, then every 40 ms.
        guard.arm(at(0));
        for ms in [660, 700, 740, 1500] {
            assert!(guard.drops("enter", false, at(ms)), "repeat at {ms} ms");
        }
        // A press after a quiet gap is a new one, and ends the guard.
        assert!(!guard.drops("enter", false, at(2400)));
        assert!(!guard.drops("enter", false, at(2401)));

        // A repeat marked as held is dropped however late it comes.
        guard.arm(at(3000));
        assert!(guard.drops("enter", true, at(5000)));

        // Another key ends it.
        assert!(!guard.drops("a", false, at(5010)));
        assert!(!guard.drops("enter", false, at(5020)));

        // A held Escape arrives on macOS as not held: only its release ends the guard.
        guard.arm_pressed("escape", at(6000), "");
        guard.clicked();
        for ms in [6500, 8000, 12000] {
            assert!(guard.drops("escape", false, at(ms)), "repeat at {ms} ms");
        }
        guard.released("escape", at(6000));
        assert!(!guard.drops("escape", false, at(12001)));

        // On X11 a release may be false, so the quiet gap ends it.
        guard.arm_pressed("escape", at(13000), "X11");
        guard.released("escape", at(13000));
        assert!(guard.drops("escape", false, at(13660)));
        assert!(!guard.drops("escape", false, at(15000)));

        // A press that closed something is let go like `Escape`: a new one acts at once.
        guard.arm_pressed("space", at(16000), "");
        assert!(guard.drops("space", false, at(18000)));
        guard.released("space", at(18000));
        assert!(!guard.drops("space", false, at(18001)));

        // After `Cmd` or the focus, no release may come, so the quiet gap ends it.
        guard.arm_pressed("enter", at(19000), "");
        guard.release_may_be_lost(at(20000));
        assert!(guard.drops("enter", false, at(20500)));
        assert!(!guard.drops("enter", false, at(22000)));

        // One already over is not started again by a focus change long after.
        guard.arm_pressed("escape", at(23000), "X11");
        guard.release_may_be_lost(at(323_000));
        assert!(!guard.drops("escape", false, at(323_001)));

        // A press just after a dialog closed on its answer was meant for the dialog.
        let plain = Modifiers::default();
        let ctrl = Modifiers {
            control: true,
            ..plain
        };
        guard.closed_on_answer(at(400_000));
        assert!(guard.late_for_answer("enter", plain, false, at(400_500)));
        assert!(!guard.late_for_answer("enter", plain, false, at(400_800)));

        // Moving to a button, or `Ctrl` with `Enter`, is still meant for the dialog.
        for (key, mods) in [("tab", plain), ("down", plain), ("enter", ctrl)] {
            guard.closed_on_answer(at(450_000));
            assert!(guard.late_for_answer(key, mods, false, at(450_100)));
            assert!(guard.late_for_answer("enter", plain, false, at(450_200)));
        }

        // Typing, a shortcut or a key for something opened since ends that wait.
        for (key, mods, aimed) in [
            ("a", plain, false),
            ("space", ctrl, false),
            ("enter", plain, true),
        ] {
            guard.closed_on_answer(at(500_000));
            assert!(!guard.late_for_answer(key, mods, aimed, at(500_100)));
            assert!(!guard.late_for_answer("space", plain, false, at(500_200)));
        }

        // A click ends the guard of a key already let go, not of one still down.
        guard.arm(at(600_000));
        guard.clicked();
        assert!(guard.drops("enter", false, at(600_100)));
        guard.released("enter", at(600_100));
        guard.clicked();
        assert!(!guard.drops("enter", false, at(600_200)));

        // One press decides one ask, also where a held `s` or `n` arrives as not held.
        for (key, compositor) in [("s", "X11"), ("n", "X11"), ("s", "")] {
            guard.arm_decision(key, at(700_000), compositor);
            for ms in [700_660, 700_700, 700_740] {
                assert!(guard.drops(key, false, at(ms)), "{key} at {ms} ms");
            }
            guard.released(key, at(700_750));
        }
        assert!(!guard.drops("s", false, at(700_751)));

        // On X11 a release right before a press is a repeat; one well before it is a new press.
        guard.arm_decision("s", at(800_000), "X11");
        guard.released("s", at(800_660));
        assert!(guard.drops("S", false, at(800_660)));
        guard.released("s", at(800_700));
        assert!(!guard.drops("s", false, at(800_900)));

        // After `Cmd` an arrow counts as down until the quiet gap passes without it.
        let mut arrows = ArrowDown::default();
        assert!(!arrows.repeats("down", false, at(0)));
        arrows.release_may_be_lost(at(5000));
        assert!(arrows.repeats("down", false, at(5500)));
        assert!(!arrows.repeats("down", false, at(6400)));
    }
}
