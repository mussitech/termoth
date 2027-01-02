//! Settings a client gives the daemon. The daemon keeps them in memory only.

use serde::{Deserialize, Serialize};

/// First `Pong` `proto_minor` of a daemon that takes [`crate::ClientMessage::SetDaemonSettings`]
/// and [`crate::ClientMessage::GetDaemonSettings`].
/// Same rule as [`crate::DAEMON_INFO_MIN_MINOR`].
pub const DAEMON_SETTINGS_MIN_MINOR: u16 = 20;

/// The settings of the daemon. `None` is one nobody set: the daemon's own default, and in
/// [`crate::ClientMessage::SetDaemonSettings`] one to leave as it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonSettings {
    /// History of each terminal opened from then on. The daemon clamps it.
    pub history_bytes: Option<u64>,
    /// How long an approval of a hook that names no time of its own waits for an answer. The
    /// daemon clamps it.
    pub approval_wait_ms: Option<u64>,
}
