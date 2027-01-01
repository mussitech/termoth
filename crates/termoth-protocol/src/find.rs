//! Search in a pane's whole history.

use serde::{Deserialize, Serialize};

/// First [`crate::DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`crate::ClientMessage::FindInPane`].
pub const FIND_MIN_MINOR: u16 = 19;

/// Longest query, in bytes.
pub const MAX_FIND_QUERY_BYTES: usize = 4096;

/// Most matches counted. Past it the newest are kept and [`FindOutcome::Found`] sets `more`.
pub const MAX_FIND_MATCHES: u32 = 10_000;

/// Which match to select. Matches are in reading order, oldest first; both ends wrap around.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FindStep {
    /// The first one from the top of the viewport downwards, else the last one above it.
    Nearest,
    /// The one after the selected one, else as [`FindStep::Nearest`].
    Next,
    /// The one before the selected one, else as [`FindStep::Nearest`].
    Previous,
}

/// The selected match. Rows are counted from the oldest retained one when the answer was made, as
/// [`crate::ScrollTo::Row`] counts them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindMatch {
    /// From 1, the oldest counted match.
    pub index: u32,
    pub row: u32,
    pub col: u16,
    /// Later than `row` when the match goes over a soft-wrapped line.
    pub end_row: u32,
    /// Exclusive.
    pub end_col: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FindOutcome {
    Found {
        total: u32,
        /// There are more matches than `total`, or may be: output kept part of the history from
        /// being read, and the next request reads on from there.
        more: bool,
        /// `None` when `total` is 0, or with `more` set when too many matches turned out to be
        /// gone to select one yet.
        selected: Option<FindMatch>,
    },
    /// Not answered: a newer request replaced it, the search was closed, or the client detached or
    /// the pane ended.
    Stopped,
}
