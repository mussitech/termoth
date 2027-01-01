//! Drag-resizable widths of the fixed vertical borders between two panels: the workspace
//! sidebar and the Agent View roster column. Split dividers resize by ratio in `split_view`.

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use gpui::{
    AnyElement, AppContext as _, Context, Empty, InteractiveElement, IntoElement, MouseButton,
    Pixels, Render, SharedString, StatefulInteractiveElement, Styled, Window, px,
};
use serde::{Deserialize, Deserializer, Serialize};
use termoth_ui::TermothTheme;
use termoth_ui::layout::SplitAxis;

use crate::chrome::split_view::divider_handle;
use crate::chrome::{UiCallback, UiCallback2};

/// Width of the Agent View roster column until it is resized.
pub const AGENT_ROSTER_WIDTH_PX: f32 = 268.0;

/// Width of the border line each resizable panel draws on its right edge.
const BORDER_WIDTH: f32 = 1.0;

/// A panel whose right border can be dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Sidebar,
    AgentRoster,
}

impl Panel {
    const fn min_width(self) -> u16 {
        match self {
            Self::Sidebar => 200,
            Self::AgentRoster => 220,
        }
    }

    const fn max_width(self) -> u16 {
        match self {
            Self::Sidebar => 480,
            Self::AgentRoster => 560,
        }
    }

    /// Room the panel leaves to the terminal or timeline on its right.
    const fn main_min_width(self) -> u16 {
        match self {
            // The default sidebar still fits the minimum `640px` window.
            Self::Sidebar => 390,
            Self::AgentRoster => 480,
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

/// Widths chosen by dragging, as saved in `workspace-ui.json`. `None` is the default width.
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
}

impl PanelWidths {
    /// Width to lay the panel out with in `container` logical pixels. A narrow window limits
    /// what is shown and leaves the chosen width as it is.
    #[must_use]
    pub fn shown(self, panel: Panel, default: f32, container: f32) -> f32 {
        let chosen = match panel {
            Panel::Sidebar => self.sidebar_width,
            Panel::AgentRoster => self.agent_roster_width,
        };
        chosen
            .map_or(default, f32::from)
            .min(panel.widest(container))
    }

    fn set(&mut self, panel: Panel, width: Option<u16>) {
        match panel {
            Panel::Sidebar => self.sidebar_width = width,
            Panel::AgentRoster => self.agent_roster_width = width,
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

/// Chosen widths and the border being dragged.
#[derive(Debug, Default)]
pub struct PanelResize {
    pub widths: PanelWidths,
    dragged: Option<Panel>,
    widths_before_drag: PanelWidths,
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
        }
        let width = pointer
            .clamp(f32::from(panel.min_width()), panel.widest(container))
            .round();
        // A grab that does not move the border keeps a width the window is limiting.
        if (width - self.widths.shown(panel, default, container)).abs() < 0.5 {
            return started;
        }
        // Within `min_width..=max_width`, so the conversion is exact.
        self.widths.set(panel, Some(width as u16));
        true
    }

    /// Back to the default width. Returns whether a chosen width was dropped.
    pub fn reset(&mut self, panel: Panel) -> bool {
        let before = self.widths;
        self.widths.set(panel, None);
        before != self.widths
    }

    /// Ends a drag. Returns whether it changed a width that now needs saving.
    pub fn finish(&mut self) -> bool {
        self.dragged.take().is_some() && self.widths != self.widths_before_drag
    }
}

/// Callbacks of the border handles.
#[derive(Clone)]
pub struct PanelActions {
    /// Receives the width the pointer asks for, before any limit.
    pub on_drag: UiCallback2<Panel, f32>,
    pub on_reset: UiCallback<Panel>,
}

impl fmt::Debug for PanelActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PanelActions").finish_non_exhaustive()
    }
}

/// Drag payload of a border. `grab` is where inside the hit area the pointer took it.
struct PanelDrag {
    panel: Panel,
    grab: Cell<Pixels>,
}

struct EmptyDragGhost;

impl Render for EmptyDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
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
        });
        let on_reset = Rc::clone(&self.actions.on_reset);
        let drag = PanelDrag {
            panel,
            grab: Cell::new(px(0.0)),
        };

        divider_handle(theme, id, SplitAxis::Horizontal, self.dragged)
            .top(px(0.0))
            .bottom(px(0.0))
            .left(px(self.width - BORDER_WIDTH * 0.5))
            // Nothing behind the border may select text, start a drag or take focus.
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                if event.click_count() >= 2 {
                    on_reset(panel, window, cx);
                }
            })
            .on_drag(drag, |drag, grab, _, cx| {
                drag.grab.set(grab.x);
                cx.new(|_| EmptyDragGhost)
            })
            .into_any_element()
    }

    /// Follows the drag from the element whose left edge is the panel's left edge.
    #[must_use]
    pub fn track<E: InteractiveElement>(&self, element: E, theme: &TermothTheme) -> E {
        let panel = self.panel;
        let on_drag = Rc::clone(&self.actions.on_drag);
        // Puts the border line back under the point of the hit area that was grabbed.
        let line_offset = f32::from(theme.geometry.split_divider_hitbox) * 0.5 + BORDER_WIDTH * 0.5;
        element.on_drag_move::<PanelDrag>(move |event, window, cx| {
            let drag = event.drag(cx);
            if drag.panel != panel {
                return;
            }
            let pointer = event.event.position.x - event.bounds.origin.x - drag.grab.get();
            on_drag(panel, f32::from(pointer) + line_offset, window, cx);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn missing_or_bad_saved_widths_fall_back_to_the_default() -> Result<(), serde_json::Error> {
        let old: PanelWidths = serde_json::from_str("{}")?;
        assert_eq!(old, PanelWidths::default());

        for bad in ["-300", "70000", "1e30", "300.5", "\"NaN\"", "null", "[]"] {
            let raw = format!("{{\"sidebar_width\":{bad},\"agent_roster_width\":{bad}}}");
            let widths: PanelWidths = serde_json::from_str(&raw)?;
            assert_eq!(widths, PanelWidths::default(), "{bad}");
        }
        Ok(())
    }
}
