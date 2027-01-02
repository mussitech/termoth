//! The windows of the layout file. The workspaces stay in one list and name their window, so
//! that an app that knows nothing of windows still opens all of them.
//!
//! Whatever is wrong here costs only the window layout, never a workspace.

use std::collections::{BTreeMap, BTreeSet};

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
            !uuid.is_empty()
                && uuid.len() <= MAX_DISPLAY_CHARS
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
    pub(crate) fn front_window(&self) -> Option<&PersistedWindow> {
        self.windows.iter().min_by_key(|window| window.order)
    }

    /// Gives every workspace a window that is there, and leaves out the windows with none.
    /// A layout without windows is one window holding everything.
    pub(super) fn settle_windows(&mut self) {
        let mut seen = BTreeSet::new();
        self.windows.retain(|window| seen.insert(window.id));
        // The front ones stay; the sort is stable, as the choice of the front one is.
        let mut ranked: Vec<(u32, u32)> = self.windows.iter().map(|w| (w.order, w.id)).collect();
        ranked.sort_by_key(|&(order, _)| order);
        let over = ranked.split_off(ranked.len().min(MAX_PERSISTED_WINDOWS));
        let beyond: BTreeSet<u32> = over.into_iter().map(|(_, id)| id).collect();
        self.windows.retain(|window| !beyond.contains(&window.id));
        self.windows
            .iter_mut()
            .for_each(PersistedWindow::keep_usable);

        // `active_workspace` counts the window's own workspaces, so it is read before others
        // join them.
        let shown: BTreeMap<u32, usize> = self
            .windows
            .iter()
            .filter_map(|window| {
                let own = self.workspaces.iter().enumerate();
                let mut own = own.filter(|(_, ws)| ws.window == Some(window.id));
                let (at, _) = own.nth(window.active_workspace?)?;
                Some((window.id, at))
            })
            .collect();

        let kept: BTreeSet<u32> = self.windows.iter().map(|window| window.id).collect();
        let front = self.front_window().map(|window| window.id);
        let last = ranked.last().map(|&(_, id)| id);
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
        // The positions, now that every workspace is where it stays.
        for window in &mut self.windows {
            window.active_workspace = shown.get(&window.id).map(|&shown| {
                let before = self.workspaces.iter().take(shown);
                before.filter(|ws| ws.window == Some(window.id)).count()
            });
        }
        self.keep_one_active();
    }

    /// An app that knows nothing of windows expects one active workspace: the front window's.
    /// It is the one the window says, else one already active, else its first.
    fn keep_one_active(&mut self) {
        let Some(front) = self.front_window().map(|window| window.id) else {
            return;
        };
        let own: Vec<bool> = self
            .workspaces
            .iter()
            .filter(|ws| ws.window == Some(front))
            .map(|ws| ws.active)
            .collect();
        let said = self.front_window().and_then(|w| w.active_workspace);
        let shown = said.or_else(|| own.iter().position(|&active| active));
        let shown = shown.or_else(|| (!own.is_empty()).then_some(0));
        let mut at = 0;
        for workspace in &mut self.workspaces {
            let in_front = workspace.window == Some(front);
            workspace.active = in_front && shown == Some(at);
            at += usize::from(in_front);
        }
        for window in &mut self.windows {
            if window.id == front {
                window.active_workspace = shown;
            }
        }
    }

    /// One layout of the captures of several windows, each with its id and place from the
    /// front; `None` for what a closed window left. With one window it is that capture as it is.
    #[must_use]
    pub fn of_windows(parts: Vec<(Option<(u32, u32)>, Self)>) -> Self {
        let several = parts.iter().filter(|(slot, _)| slot.is_some()).count() > 1;
        let mut all = Self::default();
        for (slot, mut part) in parts {
            match slot {
                Some((id, order)) if several => {
                    all.windows.push(PersistedWindow {
                        id,
                        order,
                        active_workspace: part.workspaces.iter().position(|ws| ws.active),
                        ..PersistedWindow::default()
                    });
                    for workspace in &mut part.workspaces {
                        workspace.window = Some(id);
                    }
                }
                Some(_) => {}
                None => part.workspaces.iter_mut().for_each(|ws| ws.active = false),
            }
            all.workspaces.append(&mut part.workspaces);
        }
        if several {
            all.settle_windows();
        }
        all
    }

    /// Writes where each window is. A window alone has no entry until it has a place.
    pub fn place_windows<'a>(&mut self, places: impl IntoIterator<Item = &'a PersistedWindow>) {
        for place in places {
            if self.windows.is_empty() {
                for workspace in &mut self.workspaces {
                    workspace.window = Some(place.id);
                }
                self.windows.push(PersistedWindow {
                    active_workspace: self.workspaces.iter().position(|ws| ws.active),
                    ..place.clone()
                });
            } else if let Some(window) = self.windows.iter_mut().find(|w| w.id == place.id) {
                window.frame = place.frame;
                window.state = place.state;
                window.display.clone_from(&place.display);
                window.sidebar_open = place.sidebar_open;
            }
        }
    }

    /// Forgets the window layout, leaving every workspace.
    pub(super) fn drop_windows(&mut self) {
        self.windows.clear();
        for workspace in &mut self.workspaces {
            workspace.window = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use termoth_ui::layout::{ProjectId, WorkspaceTree};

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

    /// What one window holds: a workspace for each name, the first selected.
    fn captured(
        names: &[&str],
    ) -> Result<PersistedUiState, crate::state_persist::StatePersistError> {
        let mut tree = WorkspaceTree::new();
        for (id, name) in (1..).zip(names) {
            let added =
                tree.add_empty_project(ProjectId(id), *name, std::path::PathBuf::from(name));
            assert!(added.is_ok(), "{added:?}");
        }
        assert!(tree.select_project(ProjectId(1)).is_ok());
        let redactor = crate::state_persist::shared_redactor()?;
        Ok(PersistedUiState::capture(&tree, Some(redactor)))
    }

    #[test]
    fn one_window_is_written_as_before_and_two_are_read_back()
    -> Result<(), crate::state_persist::StatePersistError> {
        let alone = captured(&["a", "b"])?;
        let one = PersistedUiState::of_windows(vec![(Some((1, 0)), alone.clone())]);
        assert_eq!(serde_json::to_vec(&one)?, serde_json::to_vec(&alone)?);

        // The second window is in front.
        let two = PersistedUiState::of_windows(vec![
            (Some((1, 1)), captured(&["a", "b"])?),
            (Some((2, 0)), captured(&["c"])?),
        ]);
        let read = parse_ui_state(&serde_json::to_vec(&two)?)?;
        assert_eq!(read, two);
        let expected = [("a", Some(1)), ("b", Some(1)), ("c", Some(2))];
        assert_eq!(held(&read), expected);
        let shown: Vec<_> = read.windows.iter().map(|w| w.active_workspace).collect();
        assert_eq!(shown, [Some(0), Some(0)]);
        let flat = [("a", false), ("b", false), ("c", true)];
        let flat = flat.map(|(name, active)| (name.to_owned(), active));
        assert_eq!(older(&read), (UI_STATE_SCHEMA_VERSION, flat.to_vec()));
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
        let mut front_last = crowded.clone();
        for (at, window) in front_last.windows.iter_mut().enumerate() {
            window.order = u32::try_from(40 - at).unwrap_or_default();
        }
        let front_last = front_last.normalized();
        assert_eq!(front_last.windows.len(), MAX_PERSISTED_WINDOWS);
        let front = front_last.front_window().map(|window| window.id);
        assert_eq!(front, Some(39));
        let crowded = crowded.normalized();
        assert_eq!(crowded.windows.len(), MAX_PERSISTED_WINDOWS);
        let in_last = crowded.workspaces.iter().filter(|ws| ws.window == Some(31));
        assert_eq!((crowded.workspaces.len(), in_last.count()), (40, 9));
        Ok(())
    }

    #[test]
    fn the_front_window_shows_its_own_choice_and_always_has_one()
    -> Result<(), crate::state_persist::StatePersistError> {
        let shown = |said: &str| -> Result<Vec<String>, crate::state_persist::StatePersistError> {
            // "a" names a window that is not there, and joins the front one ahead of its own.
            let raw = format!(
                r#"{{"version":1,"windows":[{{"id":1{said}}}],"workspaces":[
                    {{"name":"a","root_path":"/a","window":9}},
                    {{"name":"b","root_path":"/b","window":1}},
                    {{"name":"c","root_path":"/c","window":1}}]}}"#
            );
            let state = parse_ui_state(raw.as_bytes())?;
            assert_eq!(parse_ui_state(&serde_json::to_vec(&state)?)?, state);
            let active = state.workspaces.into_iter().filter(|ws| ws.active);
            Ok(active.map(|ws| ws.name).collect())
        };
        assert_eq!(shown(r#","active_workspace":1"#)?, ["c"]);
        assert_eq!(shown("")?, ["a"]);
        assert_eq!(shown(r#","active_workspace":7"#)?, ["a"]);
        Ok(())
    }
}
