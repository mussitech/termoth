//! Scrolling through a pane's history: what is asked of the daemon, and where the bar sits.
//!
//! The daemon owns the history and the position; frames report it as [`ScrollPosition`].

use gpui::Modifiers;
use termoth_protocol::ScrollTo;
use termoth_vt::ScrollPosition;

/// Most rows one wheel or trackpad event moves.
const MAX_WHEEL_ROWS: f32 = 256.0;
const MIN_THUMB_HEIGHT: f32 = 24.0;

/// First visible row, counted from the oldest retained one.
pub(crate) fn first_row(position: ScrollPosition, rows: u16) -> u32 {
    last_first_row(position, rows).saturating_sub(position.offset_from_bottom)
}

/// [`first_row`] of a viewport that follows the output.
pub(crate) fn last_first_row(position: ScrollPosition, rows: u16) -> u32 {
    position.total_rows.saturating_sub(u32::from(rows))
}

/// Wheel and trackpad movement, kept until it adds up to whole rows.
#[derive(Debug, Default)]
pub(crate) struct WheelRows {
    remainder: f32,
}

impl WheelRows {
    /// Takes a movement in rows and returns the whole rows reached, with its sign.
    pub(crate) fn add(&mut self, rows: f32) -> i32 {
        // Turning back starts from nothing, not from what was left of the other direction.
        if self.remainder * rows < 0.0 {
            self.remainder = 0.0;
        }
        let next = self.remainder + rows;
        if !next.is_finite() {
            self.remainder = 0.0;
            return 0;
        }
        self.remainder = next.fract();
        next.trunc().clamp(-MAX_WHEEL_ROWS, MAX_WHEEL_ROWS) as i32
    }
}

/// Scroll requests on their way: one is out at a time and what comes meanwhile is summed, so a
/// fast flick never queues.
#[derive(Debug, Default)]
pub(crate) struct ScrollRequests {
    in_flight: bool,
    pending: Option<ScrollTo>,
}

impl ScrollRequests {
    pub(crate) const fn in_flight(&self) -> bool {
        self.in_flight
    }

    /// Returns what to send now, if anything.
    pub(crate) fn push(
        &mut self,
        to: ScrollTo,
        position: ScrollPosition,
        rows: u16,
    ) -> Option<ScrollTo> {
        if self.in_flight {
            self.pending = Some(merge(self.pending, to, last_first_row(position, rows)));
            return None;
        }
        self.send(to, position, rows)
    }

    /// The request that was out is answered: returns the next one.
    pub(crate) fn answered(&mut self, position: ScrollPosition, rows: u16) -> Option<ScrollTo> {
        self.in_flight = false;
        let next = self.pending.take()?;
        self.send(next, position, rows)
    }

    /// Input returns the pane to the bottom, so nothing asked before it may follow it.
    pub(crate) fn forget_pending(&mut self) {
        self.pending = None;
    }

    fn send(&mut self, to: ScrollTo, position: ScrollPosition, rows: u16) -> Option<ScrollTo> {
        let first = first_row(position, rows);
        let moves = match to {
            ScrollTo::Rows(delta) if delta < 0 => first > 0,
            ScrollTo::Rows(delta) => delta > 0 && position.offset_from_bottom > 0,
            ScrollTo::Top => first > 0,
            ScrollTo::Bottom => position.offset_from_bottom > 0,
            ScrollTo::Row(row) => row.min(last_first_row(position, rows)) != first,
        };
        if !moves {
            return None;
        }
        self.in_flight = true;
        Some(to)
    }
}

fn merge(pending: Option<ScrollTo>, to: ScrollTo, last: u32) -> ScrollTo {
    let ScrollTo::Rows(delta) = to else {
        return to;
    };
    let from = |row: u32| ScrollTo::Row(row.saturating_add_signed(delta).min(last));
    match pending {
        None => to,
        Some(ScrollTo::Rows(before)) => ScrollTo::Rows(before.saturating_add(delta)),
        Some(ScrollTo::Top) => from(0),
        Some(ScrollTo::Bottom) => from(last),
        Some(ScrollTo::Row(row)) => from(row),
    }
}

/// A keyboard scroll through the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollCommand {
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// `Shift` with `PageUp`, `PageDown`, `Home` or `End`; on macOS also `Cmd` with `Home`, `End`,
/// `Up` or `Down`. Every other key reaches the program.
#[must_use]
pub fn scroll_shortcut(mods: &Modifiers, key: &str) -> Option<ScrollCommand> {
    if mods.control || mods.alt || mods.function {
        return None;
    }
    let command = cfg!(target_os = "macos") && mods.platform && !mods.shift;
    let shift = mods.shift && !mods.platform;
    match key {
        "pageup" if shift => Some(ScrollCommand::PageUp),
        "pagedown" if shift => Some(ScrollCommand::PageDown),
        "home" if shift || command => Some(ScrollCommand::Top),
        "end" if shift || command => Some(ScrollCommand::Bottom),
        "up" if command => Some(ScrollCommand::Top),
        "down" if command => Some(ScrollCommand::Bottom),
        _ => None,
    }
}

impl ScrollCommand {
    pub(crate) fn request(self, rows: u16) -> ScrollTo {
        // A page keeps one row of the previous one in view.
        let page = i32::from(rows.saturating_sub(1).max(1));
        match self {
            Self::PageUp => ScrollTo::Rows(-page),
            Self::PageDown => ScrollTo::Rows(page),
            Self::Top => ScrollTo::Top,
            Self::Bottom => ScrollTo::Bottom,
        }
    }
}

/// The scroll bar's thumb, measured from the top of its track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Thumb {
    pub(crate) top: f32,
    pub(crate) height: f32,
}

/// `None` when there is nothing to scroll.
pub(crate) fn thumb(track: f32, position: ScrollPosition, rows: u16) -> Option<Thumb> {
    let last = last_first_row(position, rows);
    if last == 0 || !track.is_finite() || track <= 0.0 {
        return None;
    }
    let height = (track * f32::from(rows) / position.total_rows as f32)
        .max(MIN_THUMB_HEIGHT)
        .min(track);
    let top = (track - height) * first_row(position, rows) as f32 / last as f32;
    Some(Thumb { top, height })
}

/// Where a thumb dragged to `top` puts the viewport.
pub(crate) fn thumb_request(
    top: f32,
    track: f32,
    height: f32,
    position: ScrollPosition,
    rows: u16,
) -> ScrollTo {
    let last = last_first_row(position, rows);
    let travel = (track - height).max(1.0);
    let row = ((top / travel).clamp(0.0, 1.0) * last as f32).round() as u32;
    if row >= last {
        ScrollTo::Bottom
    } else {
        ScrollTo::Row(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flick_sends_one_request_at_a_time_and_loses_no_row() {
        let mut wheel = WheelRows::default();
        let mut requests = ScrollRequests::default();
        let position = ScrollPosition {
            offset_from_bottom: 0,
            total_rows: 1_000,
        };
        let mut sent = Vec::new();
        // 40 events of a quarter row, up into the history.
        for _ in 0..40 {
            let rows = wheel.add(0.25);
            if rows != 0 {
                sent.extend(requests.push(ScrollTo::Rows(-rows), position, 24));
            }
        }
        assert_eq!(sent, [ScrollTo::Rows(-1)]);
        let moved = ScrollPosition {
            offset_from_bottom: 1,
            ..position
        };
        assert_eq!(requests.answered(moved, 24), Some(ScrollTo::Rows(-9)));
    }
}
