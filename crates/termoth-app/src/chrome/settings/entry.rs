//! The Settings tab: a row of the sidebar's list, under the last workspace, while it is open.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    InteractiveElement, IntoElement, ParentElement, Pixels, ScrollHandle, Styled, canvas, div,
    point, px,
};
use termoth_theme::WorkspaceColor;
use termoth_ui::{TermothTheme, icon};

use super::SettingsSection;
use crate::chrome::accordion::Accordion;
use crate::chrome::click_sequence::ClickTarget;
use crate::chrome::sidebar::{
    SidebarActions, TAB_ROW_PAD_LEFT, TAB_ROW_PAD_RIGHT, outside_card_insets, sequenced_click,
};
use crate::chrome::tab_row::{
    TAB_ROW_HEIGHT, tab_action_pill, tab_close_button, tab_content, tab_detail, tab_hint,
    tab_middle_column, tab_right_slot, tab_row_frame, tab_row_surface, tab_title,
};
use crate::chrome::{
    UiAction, format_primary_shortcut, quiet_icon_badge, workspace_active_muted,
    workspace_active_surface, workspace_hover_surface, workspace_muted,
};

const HOVER_GROUP: &str = "sidebar-settings-tab";

/// What the sidebar needs to draw the Settings tab.
pub struct SettingsTab {
    /// It has a tab.
    pub open: bool,
    /// Its screen is the one on screen.
    pub shown: bool,
    pub section: SettingsSection,
    /// Set when Settings is opened or brought forward, until the list shows the row.
    pub reveal: Rc<Cell<bool>>,
    /// Brings the tab forward.
    pub on_show: UiAction,
    pub on_close: UiAction,
}

impl std::fmt::Debug for SettingsTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsTab")
            .field("open", &self.open)
            .field("shown", &self.shown)
            .finish_non_exhaustive()
    }
}

/// The row and the gap above it, which comes and goes with it. Always part of the list, so that
/// it can move both ways; closed, it takes no room.
pub(crate) fn render_settings_tab(
    theme: &TermothTheme,
    actions: &SidebarActions,
    animate: bool,
) -> impl IntoElement {
    let tab = &actions.settings_tab;
    let gap = theme.geometry.spacing_sm;
    let height = gap + px(TAB_ROW_HEIGHT);
    let (left, right) = outside_card_insets();
    let content = div()
        .w_full()
        .pt(gap)
        .pl(left)
        .pr(right)
        .child(row(theme, actions));
    if !tab.open {
        tab.reveal.set(false);
    }
    div()
        .relative()
        .w_full()
        .flex_shrink_0()
        // Takes back the list's gap before it, which is part of its own height.
        .mt(-gap)
        .child(
            Accordion::new("sidebar-settings-slot", tab.open, animate, height, content)
                .even_close(),
        )
        .child(reveal(
            actions.list_scroll.clone(),
            Rc::clone(&tab.reveal),
            height,
            theme.geometry.spacing_xs,
        ))
}

/// Scrolls the list to the row while it comes in.
fn reveal(
    scroll: ScrollHandle,
    pending: Rc<Cell<bool>>,
    full: Pixels,
    margin: Pixels,
) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            let view = scroll.bounds();
            if !pending.get() || view.size.height <= px(0.0) {
                return;
            }
            // gpui rounds the gap and the row apart, so their sum can fall short of `full`.
            let arrived = bounds.size.height >= full - px(1.0);
            let below = bounds.bottom() + margin - view.bottom();
            if below > px(0.0) {
                let offset = scroll.offset();
                scroll.set_offset(point(offset.x, offset.y - below));
            }
            if arrived {
                pending.set(false);
            }
            if !arrived || below > px(0.0) {
                window.request_animation_frame();
            }
        },
        |_, (), _, _| (),
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

fn row(theme: &TermothTheme, actions: &SidebarActions) -> impl IntoElement {
    let tab = &actions.settings_tab;
    // The colours of a terminal tab in a workspace with no colour of its own.
    let color = WorkspaceColor::Default;
    let active_surface = workspace_active_surface(theme, color);
    let hover_surface = workspace_hover_surface(theme, color);
    let (detail_ink, ring) = if tab.shown {
        (workspace_active_muted(theme), active_surface)
    } else {
        (workspace_muted(theme, color), theme.colors.carvao)
    };
    let ink = if tab.shown {
        theme.colors.papel
    } else {
        theme.colors.texto
    };

    let hint = tab_hint(theme, format_primary_shortcut(","), detail_ink)
        .absolute()
        .right_0()
        .group_hover(HOVER_GROUP, |s| s.invisible());
    let on_close = Rc::clone(&tab.on_close);
    let close = sequenced_click(
        tab_close_button(theme, "sidebar-settings-close"),
        actions,
        ClickTarget::CloseSettings,
        move |_, _, window, cx| on_close(window, cx),
    );
    let pill = div()
        .absolute()
        .right_0()
        .invisible()
        .group_hover(HOVER_GROUP, |s| s.visible())
        .child(tab_action_pill(theme).child(close));
    let right_slot = tab_right_slot(24.0).relative().child(hint).child(pill);

    let middle = tab_middle_column()
        .child(tab_title(theme, "Settings".into(), tab.shown))
        .child(tab_detail(theme, tab.section.title().into(), detail_ink));

    let row = tab_row_frame("sidebar-settings-tab", TAB_ROW_PAD_LEFT, TAB_ROW_PAD_RIGHT)
        .group(HOVER_GROUP)
        .child(tab_content(
            quiet_icon_badge(theme, icon::GENERAL, ring, 22.0, ink),
            middle,
            Some(right_slot),
        ));
    let row = tab_row_surface(theme, row, tab.shown, active_surface, hover_surface);
    let on_show = Rc::clone(&tab.on_show);
    sequenced_click(
        row,
        actions,
        ClickTarget::Settings,
        move |_, _, window, cx| on_show(window, cx),
    )
}
