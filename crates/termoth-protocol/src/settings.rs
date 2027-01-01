//! Settings a client gives the daemon. The daemon keeps them in memory only.

use serde::{Deserialize, Serialize};

/// First `Pong` `proto_minor` of a daemon that takes [`crate::ClientMessage::SetDaemonSettings`].
/// Same rule as [`crate::DAEMON_INFO_MIN_MINOR`].
pub const DAEMON_SETTINGS_MIN_MINOR: u16 = 20;

/// Every setting at once; `None` is the daemon's own default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonSettings {
    /// History of each terminal opened from then on. The daemon clamps it.
    pub history_bytes: Option<u64>,
}
