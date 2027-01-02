//! The windows of the layout file. The workspaces stay in one list and name their window, so
//! that an app that knows nothing of windows still opens all of them.
//!
//! Whatever is wrong here costs only the window layout, never a workspace.

use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer, Serialize};

use super::PersistedUiState;
use crate::tab_recall::lenient;
use crate::window_frame::{Frame, FrameState};

/// Most windows one layout file holds.
pub const MAX_PERSISTED_WINDOWS: usize = 32;

/// Longer than any display uuid.
const MAX_DISPLAY_CHARS: usize = 64;

/// One window of the layout.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PersistedWindow {
    /// What the `window` of a workspace names.
    pub id: u32,
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub frame: Option<Frame>,
    #[serde(default, deserialize_with = "lenient")]
    pub state: FrameState,
    /// Uuid of the screen the frame is on.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub display: Option<String>,
    /// Which of the window's own workspaces it shows.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub active_workspace: Option<usize>,
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub sidebar_open: Option<bool>,
    /// Place from the front; the front window has the lowest.
    #[serde(default, deserialize_with = "lenient")]
    pub order: u32,
}

impl PersistedWindow {
    /// Drops a value that cannot name a screen or a size.
    fn keep_usable(&mut self) {
        self.frame = self
            .frame
            .filter(|frame| frame.width > 0 && frame.height > 0);
        self.display = self.display.take().filter(|uuid| {
            uuid.len() <= MAX_DISPLAY_CHARS
                && uuid
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        });
    }
}

/// Takes each entry on its own, so that a damaged one costs only itself.
pub(super) fn lenient_windows<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<PersistedWindow>, D::Error> {
    let serde_json::Value::Array(entries) = serde_json::Value::deserialize(deserializer)? else {
        return Ok(Vec::new());
    };
    Ok(entries
        .into_iter()
        .filter(serde_json::Value::is_object)
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect())
}

impl PersistedUiState {
    fn front_window(&self) -> Option<&PersistedWindow> {
        self.windows.iter().min_by_key(|window| window.order)
    }

    /// Gives every workspace a window that is there, and leaves out the windows with none.
    /// A layout without windows is one window holding everything.
    pub(super) fn settle_windows(&mut self) {
        let mut seen = BTreeSet::new();
        self.windows.retain(|window| seen.insert(window.id));
        let beyond: BTreeSet<u32> = self
            .windows
            .split_off(self.windows.len().min(MAX_PERSISTED_WINDOWS))
            .iter()
            .map(|window| window.id)
            .collect();
        self.windows
            .iter_mut()
            .for_each(PersistedWindow::keep_usable);

        let kept: BTreeSet<u32> = self.windows.iter().map(|window| window.id).collect();
        let front = self.front_window().map(|window| window.id);
        let last = self.windows.last().map(|window| window.id);
        for workspace in &mut self.workspaces {
            workspace.window = match workspace.window {
                Some(id) if kept.contains(&id) => Some(id),
                // Of a window over the limit.
                Some(id) if beyond.contains(&id) => last,
                _ => front,
            };
        }

        let used: BTreeSet<u32> = self.workspaces.iter().filter_map(|ws| ws.window).collect();
        // With nothing in any of them, the front one stays.
        self.windows.retain(|window| {
            used.contains(&window.id) || (used.is_empty() && front == Some(window.id))
        });
        self.keep_one_active();
    }

    /// An app that knows nothing of windows expects one active workspace: the front window's.
    fn keep_one_active(&mut self) {
        let Some((front, wanted)) = self
            .front_window()
            .map(|window| (window.id, window.active_workspace))
        else {
            return;
        };
        let count = self
            .workspaces
            .iter()
            .filter(|ws| ws.window == Some(front))
            .count();
        let wanted = wanted.filter(|&at| at < count);
        let mut at = 0;
        for workspace in &mut self.workspaces {
            if workspace.window != Some(front) {
                workspace.active = false;
                continue;
            }
            if let Some(wanted) = wanted {
                workspace.active = at == wanted;
            }
            at += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{UI_STATE_SCHEMA_VERSION, parse_ui_state};
    use super::*;

    /// What an app from before windows reads of the file.
    #[derive(Deserialize)]
    struct Older {
        version: u32,
        workspaces: Vec<OlderWorkspace>,
    }

    #[derive(Deserialize)]
    struct OlderWorkspace {
        name: String,
        #[serde(default)]
        active: bool,
    }

    fn older(state: &PersistedUiState) -> (u32, Vec<(String, bool)>) {
        let written = serde_json::to_vec(state).unwrap_or_default();
        let read: Option<Older> = serde_json::from_slice(&written).ok();
        read.map_or_else(Default::default, |read| {
            let workspaces = read.workspaces.into_iter();
            (
                read.version,
                workspaces.map(|ws| (ws.name, ws.active)).collect(),
            )
        })
    }

    /// Each workspace's name and window.
    fn held(state: &PersistedUiState) -> Vec<(&str, Option<u32>)> {
        let workspaces = state.workspaces.iter();
        workspaces.map(|ws| (ws.name.as_str(), ws.window)).collect()
    }

    #[test]
    fn an_older_app_reads_every_workspace_of_a_file_with_and_without_windows()
    -> Result<(), crate::state_persist::StatePersistError> {
        let old = br#"{"version":1,"workspaces":[
            {"name":"a","root_path":"/a","active":true},{"name":"b","root_path":"/b"}]}"#;
        let mut state = parse_ui_state(old)?;
        let written = serde_json::to_string(&state)?;
        assert!(!written.contains("\"window"), "{written}");

        state.windows = [1, 2]
            .map(|id| PersistedWindow {
                id,
                active_workspace: Some(0),
                // The second is in front.
                order: 2 - id,
                ..PersistedWindow::default()
            })
            .to_vec();
        for (workspace, id) in state.workspaces.iter_mut().zip([1, 2]) {
            workspace.window = Some(id);
        }
        let state = state.normalized();
        let flat = vec![("a".to_owned(), false), ("b".to_owned(), true)];
        assert_eq!(older(&state), (UI_STATE_SCHEMA_VERSION, flat));
        assert_eq!(parse_ui_state(&serde_json::to_vec(&state)?)?, state);
        Ok(())
    }

    #[test]
    fn a_damaged_window_entry_never_costs_a_workspace()
    -> Result<(), crate::state_persist::StatePersistError> {
        let damaged = br#"{"version":1,
            "windows":[7,"x",[3],{"id":"no"},{"id":4,"order":1},
                {"id":5,"frame":"wide","state":9,"display":{},"order":0},{"id":6},{"id":5}],
            "workspaces":[
                {"name":"a","root_path":"/a","window":4},
                {"name":"b","root_path":"/b","window":3},
                {"name":"c","root_path":"/c","window":"first"},
                {"name":"d","root_path":"/d"}]}"#;
        let state = parse_ui_state(damaged)?;
        // Window 5 is the front one; 6 has no workspace.
        let expected = [
            ("a", Some(4)),
            ("b", Some(5)),
            ("c", Some(5)),
            ("d", Some(5)),
        ];
        assert_eq!(held(&state), expected);
        let ids: Vec<u32> = state.windows.iter().map(|window| window.id).collect();
        assert_eq!(ids, [4, 5]);

        for windows in ["{}", "null", "3", "[]"] {
            let raw = format!(
                r#"{{"version":1,"windows":{windows},
                    "workspaces":[{{"name":"a","root_path":"/a","window":2}}]}}"#
            );
            let state = parse_ui_state(raw.as_bytes())?;
            assert_eq!(held(&state), [("a", None)], "{windows}");
        }

        let mut crowded = PersistedUiState::default();
        for id in 0..40 {
            crowded.windows.push(PersistedWindow {
                id,
                ..PersistedWindow::default()
            });
            crowded
                .workspaces
                .push(crate::state_persist::PersistedWorkspace {
                    window: Some(id),
                    ..crate::state_persist::PersistedWorkspace::default()
                });
        }
        let crowded = crowded.normalized();
        assert_eq!(crowded.windows.len(), MAX_PERSISTED_WINDOWS);
        let in_last = crowded.workspaces.iter().filter(|ws| ws.window == Some(31));
        assert_eq!((crowded.workspaces.len(), in_last.count()), (40, 9));
        Ok(())
    }
}
