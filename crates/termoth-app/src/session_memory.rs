//! Which agent session each terminal was running, so it can be offered again after a restart.
//!
//! Only a session name mthop can take, its tool and whether it waits to be offered are stored.
//! A record is forgotten only when a connected daemon keeps saying, for [`CONFIRM_ENDED`], that
//! its terminal is alive and the session is not in it. A daemon that shuts down closes its
//! connections before its terminals, and one that crashes says nothing, so neither forgets.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer, Serialize};
use termoth_protocol::{
    CodingAgent, MthopPeerLocation, MthopPeerStatus, MthopPeerSummary, MthopResumeRefusal,
    MthopResumeRequest, PaneId,
};

use crate::chrome::peer_actions::is_forgettable_name;
use crate::control_plane_state::PeerPlace;

/// How long a live terminal must be seen without its session before it counts as ended.
const CONFIRM_ENDED: Duration = Duration::from_secs(15);

/// One terminal's session as written to the layout file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RememberedSession {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Its terminal is gone: offer it until it is resumed or dismissed.
    #[serde(default)]
    pub offered: bool,
}

impl RememberedSession {
    fn cleaned(mut self) -> Option<Self> {
        self.tool = self
            .tool
            .filter(|tool| matches!(tool.as_str(), "claude" | "agy" | "codex"));
        is_forgettable_name(&self.name).then_some(self)
    }
}

fn tool_of(agent: Option<&str>) -> Option<String> {
    let tool = match CodingAgent::from_process_name(agent?)? {
        CodingAgent::Claude => "claude",
        CodingAgent::Antigravity => "agy",
        CodingAgent::Codex => "codex",
    };
    Some(tool.to_owned())
}

/// Reads the per-terminal records, dropping any entry that is not valid instead of failing.
pub fn lenient_sessions<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<u64, RememberedSession>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    let serde_json::Value::Object(entries) = value else {
        return Ok(BTreeMap::new());
    };
    Ok(entries
        .into_iter()
        .filter_map(|(pane, entry)| {
            let session: RememberedSession = serde_json::from_value(entry).ok()?;
            Some((pane.parse().ok()?, session.cleaned()?))
        })
        .collect())
}

/// What the strip of a terminal offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    Resume(MthopResumeRequest),
    Blocked(MthopResumeRefusal),
    Forgotten,
    /// Open in that terminal of Termoth.
    Elsewhere(PaneId),
}

/// What the latest peer list says about `name`. `None` shows no strip.
#[must_use]
pub fn offer(name: &str, peers: &[MthopPeerSummary], places: &[PeerPlace]) -> Option<Offer> {
    // Without one place per peer the daemon is too old, and without peers mthop is missing.
    if peers.is_empty() || places.len() != peers.len() {
        return None;
    }
    let Some((peer, place)) = peers.iter().zip(places).find(|(peer, _)| peer.name == name) else {
        return Some(Offer::Forgotten);
    };
    match place.location {
        MthopPeerLocation::Closed => {}
        MthopPeerLocation::InPane(pane) => return Some(Offer::Elsewhere(pane)),
        _ => return None,
    }
    let resumable = place.resume?;
    Some(match resumable.blocked {
        Some(why) => Offer::Blocked(why),
        None => Offer::Resume(MthopResumeRequest {
            key: resumable.key,
            last_used_at_ms: peer.last_used_at_ms,
        }),
    })
}

/// The records of one window, by live terminal.
#[derive(Debug, Default)]
pub struct SessionMemory {
    panes: HashMap<PaneId, RememberedSession>,
    missing_since: HashMap<PaneId, Instant>,
    /// Terminals whose strip has appeared, which keep it whatever is typed afterwards.
    shown: HashSet<PaneId>,
    /// Terminals that were sent input by this window.
    typed: HashSet<PaneId>,
    /// Refusal of the last resume asked from a terminal's strip.
    errors: HashMap<PaneId, String>,
}

impl SessionMemory {
    /// Drops everything tied to live terminal ids, which the layout file now holds.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn adopt(&mut self, pane: PaneId, session: RememberedSession) {
        self.panes.insert(pane, session);
    }

    pub fn forget(&mut self, pane: PaneId) {
        self.panes.remove(&pane);
        self.missing_since.remove(&pane);
        self.shown.remove(&pane);
        self.errors.remove(&pane);
    }

    #[must_use]
    pub fn record(&self, pane: PaneId) -> Option<&RememberedSession> {
        self.panes.get(&pane)
    }

    pub fn note_input(&mut self, pane: PaneId) {
        self.typed.insert(pane);
    }

    #[must_use]
    pub fn was_typed_in(&self, pane: PaneId) -> bool {
        self.typed.contains(&pane)
    }

    pub fn set_error(&mut self, pane: PaneId, text: String) {
        self.errors.insert(pane, text);
    }

    pub fn clear_error(&mut self, pane: PaneId) {
        self.errors.remove(&pane);
    }

    #[must_use]
    pub fn error(&self, pane: PaneId) -> Option<&str> {
        self.errors.get(&pane).map(String::as_str)
    }

    /// The record a strip should be drawn for.
    #[must_use]
    pub fn strip(&self, pane: PaneId) -> Option<&RememberedSession> {
        self.record(pane)
            .filter(|session| session.offered && self.shown.contains(&pane))
    }

    /// The connection is gone: what was missing has to be seen missing again.
    pub fn connection_lost(&mut self) {
        self.missing_since.clear();
    }

    /// Learns from one peer list. `live` are the terminals running now. `true` when a record
    /// changed and the layout has to be saved.
    pub fn observe(
        &mut self,
        peers: &[MthopPeerSummary],
        places: &[PeerPlace],
        live: &HashSet<PaneId>,
        now: Instant,
    ) -> bool {
        if peers.is_empty() || places.len() != peers.len() {
            return false;
        }
        let mut changed = false;
        let mut present: HashSet<PaneId> = HashSet::new();
        for (peer, place) in peers.iter().zip(places) {
            if peer.status == MthopPeerStatus::Offline
                || place.location == MthopPeerLocation::Closed
                || !is_forgettable_name(&peer.name)
            {
                continue;
            }
            let here = match place.location {
                MthopPeerLocation::InPane(pane) if live.contains(&pane) => Some(pane),
                _ => None,
            };
            // Open outside Termoth: nothing here offers it. Open in a terminal: the offers stay
            // to point there, and other terminals drop what they last saw of it.
            let elsewhere: Vec<PaneId> = self
                .panes
                .iter()
                .filter(|(pane, session)| {
                    Some(**pane) != here
                        && session.name == peer.name
                        && session.offered != here.is_some()
                })
                .map(|(pane, _)| *pane)
                .collect();
            for pane in elsewhere {
                self.forget(pane);
                changed = true;
            }
            if let Some(pane) = here {
                present.insert(pane);
                let session = RememberedSession {
                    name: peer.name.clone(),
                    tool: tool_of(peer.agent.as_deref()),
                    offered: false,
                };
                if self.panes.get(&pane) != Some(&session) {
                    self.forget(pane);
                    self.panes.insert(pane, session);
                    changed = true;
                }
            }
        }

        let mut ended = Vec::new();
        for (&pane, session) in &self.panes {
            if session.offered {
                if !self.typed.contains(&pane) && offer(&session.name, peers, places).is_some() {
                    self.shown.insert(pane);
                }
            } else if present.contains(&pane) || !live.contains(&pane) {
                self.missing_since.remove(&pane);
            } else if now.duration_since(*self.missing_since.entry(pane).or_insert(now))
                >= CONFIRM_ENDED
            {
                ended.push(pane);
            }
        }
        for pane in ended {
            self.forget(pane);
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(location: MthopPeerLocation) -> (Vec<MthopPeerSummary>, Vec<PeerPlace>) {
        let status = if location == MthopPeerLocation::Closed {
            MthopPeerStatus::Offline
        } else {
            MthopPeerStatus::Online
        };
        let peer = MthopPeerSummary {
            name: "worker".into(),
            agent: Some("claude".into()),
            status,
            pending_messages: 0,
            needs_reply_count: 0,
            last_used_at_ms: 1,
        };
        let place = PeerPlace {
            key: 7,
            location,
            resume: None,
        };
        (vec![peer], vec![place])
    }

    /// A shutdown that ends the agent before Termoth must not look like closing it on purpose.
    #[test]
    fn a_session_is_forgotten_only_after_staying_gone_on_a_live_connection() {
        let pane = PaneId(1);
        let live = HashSet::from([pane]);
        let mut memory = SessionMemory::default();
        let (peers, places) = snapshot(MthopPeerLocation::InPane(pane));
        let start = Instant::now();
        memory.observe(&peers, &places, &live, start);

        let (peers, places) = snapshot(MthopPeerLocation::Closed);
        memory.observe(&peers, &places, &live, start);
        memory.connection_lost();
        memory.observe(&peers, &places, &live, start + CONFIRM_ENDED);
        assert!(memory.record(pane).is_some());

        memory.observe(&peers, &places, &live, start + CONFIRM_ENDED * 2);
        assert!(memory.record(pane).is_none());
    }

    #[test]
    fn a_bad_record_in_the_layout_file_is_ignored() {
        let long = "a".repeat(200);
        let json = format!(
            r#"{{"1":{{"name":"ok","tool":"rm -rf"}},"2":{{"name":"{long}"}},"3":5,"x":{{"name":"ok"}}}}"#
        );
        let mut deserializer = serde_json::Deserializer::from_str(&json);
        let sessions = lenient_sessions(&mut deserializer).unwrap_or_default();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions.get(&1).and_then(|s| s.tool.as_deref()), None);
    }
}
