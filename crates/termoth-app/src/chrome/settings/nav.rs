//! The menu beside the page: the search and the sections in labelled groups, with one highlight
//! that slides to the open one.

use std::rc::Rc;

use gpui::{
    Div, InteractiveElement, MouseButton, ParentElement, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, point, px,
};
use termoth_ui::TermothTheme;

use super::registry::SettingsSection;
use super::{SettingsActions, SettingsScreenModel};
use crate::chrome::scroll_hint::{FADE_DEPTH_PX, scroll_fade};
use crate::chrome::side_menu::{
    COMPACT_GROUP_GAP, COMPACT_PAD_TOP, COMPACT_WIDTH_PX, GROUP_GAP, ITEM_GAP, ITEM_HEIGHT,
    LABEL_HEIGHT, PAD_TOP, SEARCH_HEIGHT, group_label, highlight, item, search_box,
};
use crate::chrome::{chrome_hairline, format_primary_shortcut};

/// Where the line of `section` starts, from the top of the first group.
fn item_top(section: SettingsSection, compact: bool) -> f32 {
    let mut top = 0.0;
    let mut group = None;
    for other in SettingsSection::listed() {
        if group != Some(other.group()) {
            if group.is_some() {
                // A narrow menu draws a hairline where the label was.
                top += if compact {
                    COMPACT_GROUP_GAP * 2.0 + 1.0
                } else {
                    GROUP_GAP
                } - ITEM_GAP;
            }
            if !compact {
                top += LABEL_HEIGHT + ITEM_GAP;
            }
            group = Some(other.group());
        }
        if other == section {
            break;
        }
        top += ITEM_HEIGHT + ITEM_GAP;
    }
    top
}

/// Scrolls the menu just enough to show the line of `section` clear of the fades. `false` while
/// the menu has not been measured.
#[must_use]
pub fn bring_into_view(scroll: &ScrollHandle, section: SettingsSection, compact: bool) -> bool {
    let height = scroll.bounds().size.height;
    if height <= px(0.0) {
        return false;
    }
    let above = if compact {
        COMPACT_PAD_TOP
    } else {
        PAD_TOP + SEARCH_HEIGHT + GROUP_GAP
    };
    let top = px(above + item_top(section, compact));
    let bottom = top + px(ITEM_HEIGHT);
    let room = px(FADE_DEPTH_PX);
    let mut offset = scroll.offset();
    if top + offset.y < room {
        offset.y = (room - top).min(px(0.0));
    } else if bottom + offset.y > height - room {
        offset.y = height - room - bottom;
    } else {
        return true;
    }
    scroll.set_offset(point(offset.x, offset.y));
    true
}

/// The search box; typing anywhere on the screen goes to it unless a row holds the keys.
pub(super) fn search_field(
    theme: &TermothTheme,
    model: &SettingsScreenModel,
    actions: &SettingsActions,
) -> Stateful<Div> {
    let on_search = Rc::clone(&actions.on_search);
    let empty = model.query.is_empty();
    let text = if empty {
        SharedString::from("Search settings")
    } else {
        model.query.clone()
    };
    search_box(
        theme,
        "settings-search",
        text,
        empty,
        model.focus.is_none(),
        !empty,
        Some(format_primary_shortcut("F").to_string()),
    )
    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
        cx.stop_propagation();
        on_search(window, cx);
    })
}

fn line(
    theme: &TermothTheme,
    section: SettingsSection,
    chosen: bool,
    compact: bool,
    actions: &SettingsActions,
) -> Stateful<Div> {
    let on_select = Rc::clone(&actions.on_select_section);
    item(theme, section.title(), section.icon(), chosen, compact)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_select(section, window, cx);
        })
}

pub(super) fn nav(
    theme: &TermothTheme,
    model: &SettingsScreenModel,
    actions: &SettingsActions,
    width: f32,
) -> Div {
    let compact = model.compact;
    let chosen = model.query.is_empty().then_some(model.section);
    let mut groups: Vec<(&'static str, Vec<SettingsSection>)> = Vec::new();
    for section in SettingsSection::listed() {
        match groups.last_mut() {
            Some((group, sections)) if *group == section.group() => sections.push(section),
            _ => groups.push((section.group(), vec![section])),
        }
    }
    let lines = groups
        .into_iter()
        .enumerate()
        .map(|(index, (label, sections))| {
            let mut group = div().w_full().flex().flex_col().gap(px(ITEM_GAP));
            if !compact {
                group = group.child(group_label(theme, label));
            } else if index > 0 {
                group = group
                    .pt(px(COMPACT_GROUP_GAP))
                    .border_t_1()
                    .border_color(chrome_hairline(theme));
            }
            group.children(
                sections
                    .into_iter()
                    .map(|section| line(theme, section, chosen == Some(section), compact, actions)),
            )
        });
    let list = div()
        .relative()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(if compact {
            COMPACT_GROUP_GAP
        } else {
            GROUP_GAP
        }))
        .children(chosen.map(|section| {
            highlight(
                theme,
                item_top(section, compact),
                model.slid_from.map(|from| item_top(from, compact)),
                SharedString::from(format!(
                    "settings-slide-{}-{}",
                    model.slid_from.map_or("", SettingsSection::title),
                    section.title()
                )),
            )
        }))
        .children(lines);
    let mut menu = div()
        .id("settings-nav")
        .track_scroll(&model.nav_scroll)
        .size_full()
        .overflow_y_scroll()
        .pt(px(if compact { COMPACT_PAD_TOP } else { PAD_TOP }))
        .pb(px(if compact { COMPACT_PAD_TOP } else { PAD_TOP }))
        .px(px(if compact { 10.0 } else { 14.0 }))
        .flex()
        .flex_col()
        .gap(px(GROUP_GAP));
    if !compact {
        menu = menu.child(search_field(theme, model, actions));
    }
    div()
        .relative()
        .w(px(if compact { COMPACT_WIDTH_PX } else { width }))
        .h_full()
        .flex_shrink_0()
        .border_r_1()
        .border_color(chrome_hairline(theme))
        .child(menu.child(list))
        .child(scroll_fade(&model.nav_scroll, theme.colors.noite, px(0.0)))
}
