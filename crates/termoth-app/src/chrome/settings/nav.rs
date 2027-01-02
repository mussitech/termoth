//! The menu beside the page: the search and the sections in labelled groups, with one highlight
//! that slides to the open one.

use std::rc::Rc;
use std::time::Duration;

use gpui::svg;
use gpui::{
    Animation, AnimationExt, AnyElement, BoxShadow, Div, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, ease_out_quint, point, px,
};
use termoth_ui::{TermothTheme, icon, icon_svg, mono_font, ui_font};

use super::registry::SettingsSection;
use super::{SettingsActions, SettingsScreenModel};
use crate::chrome::scroll_hint::{FADE_DEPTH_PX, scroll_fade};
use crate::chrome::{chrome_hairline, format_primary_shortcut, text_tooltip};

const WIDTH: f32 = 236.0;
const COMPACT_WIDTH: f32 = 64.0;
const PAD_TOP: f32 = 24.0;
/// Less, so that the next icon of a short window shows under the fade.
const COMPACT_PAD_TOP: f32 = 10.0;
const SEARCH_HEIGHT: f32 = 34.0;
const GROUP_GAP: f32 = 20.0;
const COMPACT_GROUP_GAP: f32 = 12.0;
/// The 15 px line of a group's name and the room under it.
const LABEL_HEIGHT: f32 = 21.0;
const ITEM_HEIGHT: f32 = 38.0;
const ITEM_GAP: f32 = 2.0;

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
    let caret = model.focus.is_none().then(|| {
        div()
            .w(px(1.0))
            .h(px(16.0))
            .flex_shrink_0()
            .bg(theme.colors.asa)
    });
    let text = div()
        .min_w(px(0.0))
        .truncate()
        .text_color(if empty {
            theme.colors.apagado
        } else {
            theme.colors.papel
        })
        .child(if empty {
            SharedString::from("Search settings")
        } else {
            model.query.clone()
        });
    let field = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(1.0));
    let field = if empty {
        field.children(caret).child(text)
    } else {
        field.child(text).children(caret)
    };
    let hover_border = theme.colors.papel.alpha(0.12);
    let search = div()
        .id("settings-search")
        .w_full()
        .h(px(SEARCH_HEIGHT))
        .flex_shrink_0()
        .pl(px(12.0))
        .pr(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .rounded(px(8.0))
        .bg(theme.colors.carvao)
        .border_1()
        .font(ui_font(FontWeight::NORMAL, false))
        .text_size(px(13.0))
        .line_height(px(18.0))
        .cursor_text()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_search(window, cx);
        })
        .child(icon_svg(icon::SEARCH, 15.0, theme.colors.apagado))
        .child(field)
        .child(
            div()
                .flex_shrink_0()
                .font(mono_font(FontWeight::NORMAL))
                .text_size(px(11.0))
                .text_color(theme.colors.apagado)
                .child(format_primary_shortcut("F")),
        );
    if empty {
        search
            .border_color(chrome_hairline(theme))
            .hover(move |s| s.border_color(hover_border))
    } else {
        search.border_color(theme.colors.asa)
    }
}

fn item(
    theme: &TermothTheme,
    section: SettingsSection,
    chosen: bool,
    compact: bool,
    actions: &SettingsActions,
) -> Stateful<Div> {
    let on_select = Rc::clone(&actions.on_select_section);
    let hover_bg = theme.colors.papel.alpha(0.03);
    let hover_tile = theme.colors.papel.alpha(0.08);
    let papel = theme.colors.papel;
    let mut tile = div()
        .w(px(26.0))
        .h(px(26.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.0));
    // An svg takes no colour from its parent: it is told its own, and the group's hover.
    let glyph = svg()
        .path(section.icon())
        .w(px(15.0))
        .h(px(15.0))
        .text_color(if chosen {
            theme.colors.luz
        } else {
            theme.colors.apagado
        });
    tile = if chosen {
        tile.bg(theme.colors.asa.alpha(0.15)).child(glyph)
    } else {
        tile.bg(theme.colors.papel.alpha(0.04))
            .group_hover(section.title(), move |s| s.bg(hover_tile))
            .child(glyph.group_hover(section.title(), move |s| s.text_color(papel)))
    };
    let mut line = div()
        .id(section.title())
        .group(section.title())
        .w_full()
        .h(px(ITEM_HEIGHT))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .rounded(px(10.0))
        .font(ui_font(FontWeight::MEDIUM, false))
        .text_size(px(13.5))
        .line_height(px(18.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_select(section, window, cx);
        })
        .child(tile);
    if compact {
        line = line.justify_center().tooltip(text_tooltip(
            theme,
            vec![SharedString::from(section.title())],
        ));
    } else {
        line = line.pl(px(6.0)).pr(px(10.0)).child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .child(section.title()),
        );
    }
    // The chosen item keeps a hover style too: gpui only forgets that the pointer left
    // while one is registered, and a stale one would leave the title bright later.
    let (ink, wash) = if chosen {
        (papel, hover_bg.alpha(0.0))
    } else {
        (theme.colors.apagado, hover_bg)
    };
    line.text_color(ink)
        .hover(move |s| s.bg(wash).text_color(papel))
}

/// The raised surface behind the open section.
fn highlight(theme: &TermothTheme, model: &SettingsScreenModel) -> AnyElement {
    let top = item_top(model.section, model.compact);
    let surface = div()
        .absolute()
        .left_0()
        .right_0()
        .h(px(ITEM_HEIGHT))
        .rounded(px(10.0))
        .bg(theme.colors.carvao)
        .border_1()
        .border_color(chrome_hairline(theme))
        .shadow(vec![BoxShadow {
            color: theme.colors.papel.alpha(0.05),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(0.0),
            spread_radius: px(0.0),
            inset: true,
        }]);
    match model.slid_from {
        Some(from) if !theme.source.reduced_motion => {
            let start = item_top(from, model.compact);
            surface
                .with_animation(
                    SharedString::from(format!(
                        "settings-slide-{}-{}",
                        from.title(),
                        model.section.title()
                    )),
                    Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint()),
                    move |surface, t| surface.top(px(start + (top - start) * t)),
                )
                .into_any_element()
        }
        _ => surface.top(px(top)).into_any_element(),
    }
}

pub(super) fn nav(
    theme: &TermothTheme,
    model: &SettingsScreenModel,
    actions: &SettingsActions,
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
                group = group.child(
                    div()
                        .h(px(LABEL_HEIGHT))
                        .flex_shrink_0()
                        .px(px(10.0))
                        .font(ui_font(FontWeight::SEMIBOLD, false))
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .text_color(theme.colors.apagado.alpha(0.8))
                        .child(label),
                );
            } else if index > 0 {
                group = group
                    .pt(px(COMPACT_GROUP_GAP))
                    .border_t_1()
                    .border_color(chrome_hairline(theme));
            }
            group.children(
                sections
                    .into_iter()
                    .map(|section| item(theme, section, chosen == Some(section), compact, actions)),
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
        .children(chosen.map(|_| highlight(theme, model)))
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
        .w(px(if compact { COMPACT_WIDTH } else { WIDTH }))
        .h_full()
        .flex_shrink_0()
        .border_r_1()
        .border_color(chrome_hairline(theme))
        .child(menu.child(list))
        .child(scroll_fade(&model.nav_scroll, theme.colors.noite, px(0.0)))
}
