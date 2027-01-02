//! Drag-resizable widths of the fixed vertical borders between two panels: the workspace
//! sidebar, the Agent View roster column and the Settings menu. Every side column is a [`Panel`]
//! here. Split dividers resize by ratio in `split_view`.

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use gpui::{
    AnyElement, AppContext as _, InteractiveElement, IntoElement, MouseButton, Pixels,
    SharedString, StatefulInteractiveElement, Styled, px,
};
use serde::{Deserialize, Deserializer, Serialize};
use termoth_ui::TermothTheme;
use termoth_ui::layout::SplitAxis;

use crate::chrome::split_view::{EmptyDragGhost, divider_handle};
use crate::chrome::{UiCallback, UiCallback2};

/// Width of the Agent View roster column until it is resized.
pub const AGENT_ROSTER_WIDTH_PX: f32 = 236.0;

/// Width of the Settings menu until it is resized.
pub const SETTINGS_NAV_WIDTH_PX: f32 = 236.0;

/// Width of the border line each resizable panel draws on its right edge.
const BORDER_WIDTH: f32 = 1.0;

/// A panel whose right border can be dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Sidebar,
    AgentRoster,
    SettingsNav,
}

impl Panel {
    const fn min_width(self) -> u16 {
        match self {
            Self::Sidebar => 200,
            Self::AgentRoster => 220,
            // Holds `Agents & approvals` whole.
            Self::SettingsNav => 216,
        }
    }

    const fn max_width(self) -> u16 {
        match self {
            Self::Sidebar => 480,
            Self::AgentRoster => 560,
            Self::SettingsNav => 360,
        }
    }

    /// Room the panel leaves to the terminal, timeline or page on its right.
    const fn main_min_width(self) -> u16 {
        match self {
            // The default sidebar still fits the minimum `640px` window.
            Self::Sidebar => 390,
            Self::AgentRoster => 480,
            // The page beside the default menu where the menu turns into icons.
            Self::SettingsNav => 524,
        }
    }

    /// Widest the panel may be shown in `container` logical pixels.
    fn widest(self, container: f32) -> f32 {
        let max = f32::from(self.max_width());
        if !container.is_finite() {
            return max;
        }
        (container - f32::from(self.main_min_width())).clamp(f32::from(self.min_width()), max)
    }

    fn accepts(self, width: u16) -> bool {
        (self.min_width()..=self.max_width()).contains(&width)
    }
}

/// Widths chosen by dragging. `None` is the default width.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelWidths {
    #[serde(
        default,
        deserialize_with = "stored_sidebar_width",
        skip_serializing_if = "Option::is_none"
    )]
    pub sidebar_width: Option<u16>,
    #[serde(
        default,
        deserialize_with = "stored_roster_width",
        skip_serializing_if = "Option::is_none"
    )]
    pub agent_roster_width: Option<u16>,
    #[serde(
        default,
        deserialize_with = "stored_settings_nav_width",
        skip_serializing_if = "Option::is_none"
    )]
    pub settings_nav_width: Option<u16>,
}

impl PanelWidths {
    /// Width to lay the panel out with in `container` logical pixels. A narrow window limits
    /// what is shown and leaves the chosen width as it is.
    #[must_use]
    pub fn shown(self, panel: Panel, default: f32, container: f32) -> f32 {
        self.get(panel)
            .map_or(default, f32::from)
            .min(panel.widest(container))
    }

    fn get(self, panel: Panel) -> Option<u16> {
        match panel {
            Panel::Sidebar => self.sidebar_width,
            Panel::AgentRoster => self.agent_roster_width,
            Panel::SettingsNav => self.settings_nav_width,
        }
    }

    fn set(&mut self, panel: Panel, width: Option<u16>) {
        match panel {
            Panel::Sidebar => self.sidebar_width = width,
            Panel::AgentRoster => self.agent_roster_width = width,
            Panel::SettingsNav => self.settings_nav_width = width,
        }
    }
}

/// A value that is not a width in range falls back to the default instead of failing the file.
fn stored_width<'de, D: Deserializer<'de>>(
    deserializer: D,
    panel: Panel,
) -> Result<Option<u16>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_u64()
        .and_then(|width| u16::try_from(width).ok())
        .filter(|&width| panel.accepts(width)))
}

fn stored_sidebar_width<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u16>, D::Error> {
    stored_width(d, Panel::Sidebar)
}

fn stored_roster_width<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u16>, D::Error> {
    stored_width(d, Panel::AgentRoster)
}

fn stored_settings_nav_width<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u16>, D::Error> {
    stored_width(d, Panel::SettingsNav)
}

/// Chosen widths and the border being dragged.
#[derive(Debug, Default)]
pub struct PanelResize {
    pub widths: PanelWidths,
    dragged: Option<Panel>,
    widths_before_drag: PanelWidths,
    /// Whether the drag has changed a width, even if it has since come back.
    moved: bool,
    keep_over_load: bool,
    /// Window position of the dragged panel's left edge, shifted by where the border was
    /// pressed. It outlives the frame of the press.
    pub grab: Rc<Cell<Pixels>>,
}

impl PanelResize {
    #[must_use]
    pub fn new(widths: PanelWidths) -> Self {
        Self {
            widths,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn dragged(&self) -> Option<Panel> {
        self.dragged
    }

    /// Follows the pointer. Returns whether the layout or the drag state changed.
    pub fn drag_to(&mut self, panel: Panel, pointer: f32, default: f32, container: f32) -> bool {
        if !pointer.is_finite() {
            return false;
        }
        let started = self.dragged.is_none();
        if started {
            self.dragged = Some(panel);
            self.widths_before_drag = self.widths;
            self.moved = false;
        }
        let width = pointer
            .clamp(f32::from(panel.min_width()), panel.widest(container))
            .round();
        // Where the drag began keeps a width the window is limiting.
        let before = self.widths_before_drag;
        let chosen = if (width - before.shown(panel, default, container)).abs() < 0.5 {
            before.get(panel)
        } else {
            // Within `min_width..=max_width`, so the conversion is exact.
            Some(width as u16)
        };
        let changed = chosen != self.widths.get(panel);
        self.widths.set(panel, chosen);
        self.moved |= changed;
        started || changed
    }

    /// Back to the default width. Returns whether a chosen width was dropped.
    pub fn reset(&mut self, panel: Panel) -> bool {
        let before = self.widths;
        self.widths.set(panel, None);
        before != self.widths
    }

    /// Ends a drag. Returns whether it changed a width, which then needs saving: a save made
    /// during the drag may have written another one.
    pub fn finish(&mut self) -> bool {
        self.dragged.take().is_some() && self.moved
    }

    /// Takes the widths another window chose. One being moved here stays.
    pub fn take(&mut self, mut widths: PanelWidths) {
        if let Some(panel) = self.dragged.filter(|_| self.moved) {
            widths.set(panel, self.widths.get(panel));
        }
        self.widths = widths;
    }

    /// Makes the next [`Self::load`] keep the widths, for a choice that could not be saved yet.
    pub fn keep_over_load(&mut self) {
        self.keep_over_load = true;
    }

    /// Takes the widths of a loaded layout, unless a newer choice is waiting or being made.
    pub fn load(&mut self, stored: PanelWidths) -> PanelWidths {
        if !std::mem::take(&mut self.keep_over_load) && self.dragged.is_none() {
            self.widths = stored;
        }
        self.widths
    }
}

/// Callbacks of the border handles.
#[derive(Clone)]
pub struct PanelActions {
    /// Receives the width the pointer asks for, before any limit.
    pub on_drag: UiCallback2<Panel, f32>,
    pub on_reset: UiCallback<Panel>,
    /// [`PanelResize::grab`].
    pub grab: Rc<Cell<Pixels>>,
}

impl fmt::Debug for PanelActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PanelActions").finish_non_exhaustive()
    }
}

/// Drag payload of a border.
struct PanelDrag {
    panel: Panel,
}

/// The draggable right border of one panel, as laid out in this frame.
#[derive(Debug)]
pub struct PanelBorder {
    pub panel: Panel,
    pub width: f32,
    pub dragged: bool,
    pub actions: PanelActions,
}

impl PanelBorder {
    /// The hit area over the border, to be placed in the element passed to [`Self::track`].
    #[must_use]
    pub fn handle(&self, theme: &TermothTheme) -> AnyElement {
        let panel = self.panel;
        let id = SharedString::from(match panel {
            Panel::Sidebar => "panel-border-sidebar",
            Panel::AgentRoster => "panel-border-agent-roster",
            Panel::SettingsNav => "panel-border-settings-nav",
        });
        let on_reset = Rc::clone(&self.actions.on_reset);
        let width = px(self.width);
        let grab = Rc::clone(&self.actions.grab);

        divider_handle(theme, id, SplitAxis::Horizontal, self.dragged)
            .top(px(0.0))
            .bottom(px(0.0))
            .left(px(self.width - BORDER_WIDTH * 0.5))
            // Nothing behind the border may select text, start a drag or take focus.
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                grab.set(event.position.x - width);
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                if event.click_count() >= 2 {
                    on_reset(panel, window, cx);
                }
            })
            .on_drag(PanelDrag { panel }, |_, _, _, cx| {
                cx.new(|_| EmptyDragGhost)
            })
            .into_any_element()
    }

    /// Follows the drag from an element that is rendered for as long as the panel is.
    #[must_use]
    pub fn track<E: InteractiveElement>(&self, element: E) -> E {
        let panel = self.panel;
        let on_drag = Rc::clone(&self.actions.on_drag);
        let grab = Rc::clone(&self.actions.grab);
        element.on_drag_move::<PanelDrag>(move |event, window, cx| {
            let dragged = event.drag(cx).panel;
            // The button-up can be lost, for one by switching windows mid-drag.
            if event.event.pressed_button != Some(MouseButton::Left) {
                cx.stop_active_drag(window);
            } else if dragged == panel {
                let width = event.event.position.x - grab.get();
                on_drag(panel, f32::from(width), window, cx);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_persist::PersistedUiState;

    #[test]
    fn narrow_window_limits_the_shown_width_and_keeps_the_chosen_one() {
        let mut resize = PanelResize::default();
        assert!(resize.drag_to(Panel::Sidebar, 9000.0, 244.0, 1600.0));
        assert!(resize.finish());
        assert_eq!(resize.widths.sidebar_width, Some(480));
        assert_eq!(resize.widths.shown(Panel::Sidebar, 244.0, 640.0), 250.0);
        assert_eq!(resize.widths.shown(Panel::Sidebar, 244.0, 300.0), 200.0);
        assert_eq!(resize.widths.shown(Panel::Sidebar, 244.0, 1600.0), 480.0);

        // Grabbing a limited border without moving it changes nothing to save.
        resize.drag_to(Panel::Sidebar, 250.0, 244.0, 640.0);
        assert!(!resize.finish());
        assert_eq!(resize.widths.sidebar_width, Some(480));
    }

    #[test]
    fn a_saved_settings_menu_width_comes_back() -> Result<(), serde_json::Error> {
        let mut resize = PanelResize::default();
        resize.drag_to(Panel::SettingsNav, 300.0, SETTINGS_NAV_WIDTH_PX, 1036.0);
        let saved = serde_json::to_string(&resize.widths)?;
        assert_eq!(serde_json::from_str::<PanelWidths>(&saved)?, resize.widths);
        assert_eq!(resize.widths.settings_nav_width, Some(300));
        Ok(())
    }

    #[test]
    fn a_width_chosen_before_the_layout_loads_survives_it_once() {
        let mut resize = PanelResize::default();
        resize.drag_to(Panel::Sidebar, 320.0, 244.0, 1600.0);
        assert!(resize.finish());
        resize.keep_over_load();
        let stored = PanelWidths::default();
        assert_eq!(resize.load(stored).sidebar_width, Some(320));
        assert_eq!(resize.load(stored), stored);
    }

    #[test]
    fn missing_or_bad_saved_widths_fall_back_to_the_default() -> Result<(), serde_json::Error> {
        let old: PersistedUiState = serde_json::from_str("{}")?;
        assert_eq!(old.panels, PanelWidths::default());

        for bad in ["-300", "70000", "1e30", "300.5", "\"NaN\"", "null", "[]"] {
            let raw = format!(
                "{{\"sidebar_width\":{bad},\"agent_roster_width\":{bad},\"settings_nav_width\":{bad},\
                 \"forget_age\":{bad},\
                 \"reduced_motion\":{bad},\"workspaces\":[{{\"name\":\"kept\",\"root_path\":\"/kept\"}}]}}"
            );
            let state: PersistedUiState = serde_json::from_str(&raw)?;
            assert_eq!(state.panels, PanelWidths::default(), "{bad}");
            assert_eq!(state.forget_age, Default::default(), "{bad}");
            assert_eq!(state.reduced_motion, None, "{bad}");
            assert_eq!(state.workspaces.len(), 1, "{bad}");
        }
        Ok(())
    }

    #[test]
    fn a_drag_keeps_only_its_own_width_over_another_windows_choice() {
        let mut resize = PanelResize::default();
        assert!(resize.drag_to(Panel::Sidebar, 300.0, 240.0, 1200.0));
        let theirs = PanelWidths {
            sidebar_width: Some(420),
            agent_roster_width: Some(260),
            settings_nav_width: None,
        };
        resize.take(theirs);
        assert_eq!(resize.widths.sidebar_width, Some(300));
        assert_eq!(resize.widths.agent_roster_width, Some(260));
    }
}
