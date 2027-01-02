//! The page: the sections beside (or above) the chosen one, and the search.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, div, ease_out_quint,
    px,
};
use termoth_ui::TermothTheme;

use super::registry::{SettingId, SettingsSection};
use super::row::{caption, card, setting_row, settings_row};
use super::{SettingsActions, SettingsScreenModel, about, agents, keyboard};
use crate::chrome::scroll_hint::{FADE_DEPTH_PX, scroll_fade, scroll_fade_x};
use crate::chrome::tab_row::tab_close_button;
use crate::chrome::{
    chrome_hairline, format_primary_shortcut, keycap_badge, ui_body_font, ui_label_font,
    ui_semibold_font,
};

const NAV_WIDTH: f32 = 196.0;
const PAGE_MAX_WIDTH: f32 = 720.0;

/// One thing the search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsHit {
    pub title: SharedString,
    pub section: SettingsSection,
    /// The row to go to; `None` for a shortcut.
    pub setting: Option<SettingId>,
    pub shortcut: Option<SharedString>,
}

fn search_field(
    theme: &TermothTheme,
    model: &SettingsScreenModel,
    actions: &SettingsActions,
) -> Stateful<Div> {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let on_search = Rc::clone(&actions.on_search);
    let empty = model.query.is_empty();
    // The caret shows where typing goes: to the search, unless a row holds the keys.
    let caret = model.focus.is_none().then(|| {
        div()
            .w(px(1.0))
            .h(px(14.0))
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
    div()
        .id("settings-search")
        .w_full()
        .h(px(28.0))
        .flex_shrink_0()
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(6.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(chrome_hairline(theme))
        .font(body_font)
        .text_size(body_size)
        .line_height(body_lh)
        .cursor_text()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_search(window, cx);
        })
        .child(field)
        .child(keycap_badge(theme, format_primary_shortcut("F")))
}

fn section_button(
    theme: &TermothTheme,
    section: SettingsSection,
    chosen: bool,
    actions: &SettingsActions,
) -> Stateful<Div> {
    let (label_font, _, _) = ui_label_font(theme);
    let on_select = Rc::clone(&actions.on_select_section);
    let hover_bg = theme.colors.papel.alpha(0.06);
    let button = div()
        .id(section.title())
        .h(px(28.0))
        .flex_shrink_0()
        .px(px(10.0))
        .flex()
        .items_center()
        .rounded(px(6.0))
        .font(label_font)
        .text_size(px(12.5))
        .line_height(px(16.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_select(section, window, cx);
        })
        .child(section.title());
    if chosen {
        button
            .bg(theme.colors.dobra.alpha(0.55))
            .text_color(theme.colors.papel)
    } else {
        button
            .text_color(theme.colors.texto)
            .hover(move |s| s.bg(hover_bg))
    }
}

/// The title, the search and the sections: a column beside the page, or two lines above it where
/// the window is narrow.
fn nav(theme: &TermothTheme, model: &SettingsScreenModel, actions: &SettingsActions) -> Div {
    let (title_font, _, _) = ui_semibold_font(theme);
    let chosen = model.query.is_empty().then_some(model.section);
    let compact = model.compact;
    let last = SettingsSection::listed().count().saturating_sub(1);
    let sections = SettingsSection::listed()
        .enumerate()
        .map(|(index, section)| {
            let button = section_button(theme, section, chosen == Some(section), actions);
            // In a row, the chosen one is brought into view clear of the fades.
            if compact && chosen == Some(section) {
                let mut room = div().flex_shrink_0();
                // Only towards a neighbour: past an end it would be blank space to scroll into.
                if index > 0 {
                    room = room.pl(px(FADE_DEPTH_PX)).ml(px(-FADE_DEPTH_PX));
                }
                if index < last {
                    room = room.pr(px(FADE_DEPTH_PX)).mr(px(-FADE_DEPTH_PX));
                }
                room.child(button).into_any_element()
            } else {
                button.into_any_element()
            }
        });
    let on_close = Rc::clone(&actions.on_close);
    // Reachable with the sidebar hidden, where the tab is not on screen.
    let close = tab_close_button(theme, "settings-close")
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_close(window, cx);
        });
    let title = div()
        .flex_shrink_0()
        .px(px(2.0))
        .font(title_font)
        .text_size(px(15.0))
        .line_height(px(20.0))
        .text_color(theme.colors.papel)
        .child("Settings");
    let search = search_field(theme, model, actions);
    let nav = div()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(theme.geometry.spacing_sm)
        .bg(theme.colors.carvao)
        .border_color(chrome_hairline(theme));
    if model.compact {
        nav.w_full()
            .border_b_1()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(theme.geometry.spacing_sm)
                    .child(title)
                    .child(div().flex_1().min_w(px(0.0)).child(search))
                    .child(close),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .child(
                        div()
                            .id("settings-sections")
                            .track_scroll(&model.sections_scroll)
                            .w_full()
                            .flex()
                            .flex_row()
                            .gap(px(2.0))
                            .overflow_x_scroll()
                            .children(sections),
                    )
                    .child(scroll_fade_x(&model.sections_scroll, theme.colors.carvao)),
            )
    } else {
        nav.w(px(NAV_WIDTH))
            .h_full()
            .border_r_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(title)
                    .child(close),
            )
            .child(search)
            .child(div().flex().flex_col().gap(px(2.0)).children(sections))
    }
}

fn hit_row(
    theme: &TermothTheme,
    index: usize,
    hit: &SettingsHit,
    chosen: bool,
    actions: &SettingsActions,
) -> Stateful<Div> {
    let on_jump = Rc::clone(&actions.on_jump);
    let target = hit.clone();
    let hover_bg = theme.colors.papel.alpha(0.06);
    let mut row = settings_row(
        theme,
        hit.title.clone(),
        Some((hit.section.title().into(), theme.colors.apagado)),
    );
    if let Some(shortcut) = hit.shortcut.clone() {
        row = row.child(keycap_badge(theme, shortcut));
    }
    let card = card(theme).child(row);
    let card = if chosen {
        card.border_color(theme.colors.asa)
    } else {
        card.hover(move |s| s.bg(hover_bg))
    };
    card.id(("settings-hit", index))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_jump(target.clone(), window, cx);
        })
}

/// What is on the right, one direct child per row so that a row can be brought into view: the
/// title first, then the rows in order.
fn page(
    theme: &TermothTheme,
    model: &SettingsScreenModel,
    actions: &SettingsActions,
) -> Vec<AnyElement> {
    if !model.query.is_empty() {
        let found = match model.hits.len() {
            0 => "Nothing found".into(),
            1 => "1 RESULT".into(),
            count => SharedString::from(format!("{count} RESULTS")),
        };
        let mut children = vec![caption(theme, found).into_any_element()];
        children.extend(model.hits.iter().enumerate().map(|(index, hit)| {
            hit_row(theme, index, hit, index == model.cursor, actions).into_any_element()
        }));
        return children;
    }
    let mut children =
        vec![caption(theme, model.section.title().to_uppercase()).into_any_element()];
    children.extend(model.rows.iter().map(|(setting, state)| {
        setting_row(
            theme,
            setting,
            state,
            model.focus == Some(setting.id),
            &actions.on_command,
        )
        .into_any_element()
    }));
    match model.section {
        SettingsSection::Keyboard => children.extend(keyboard::blocks(theme)),
        SettingsSection::Agents => children.extend(agents::blocks(theme, model, actions)),
        SettingsSection::About => children.extend(about::blocks(theme, &model.about, actions)),
        _ => {}
    }
    children
}

/// Fills the content area. Terminals keep running behind it.
#[must_use]
pub fn render_settings_screen(
    theme: &TermothTheme,
    model: &SettingsScreenModel,
    actions: &SettingsActions,
) -> AnyElement {
    // The child the keyboard brings into view; the page starts with its title.
    let target = if model.query.is_empty() {
        model
            .focus
            .and_then(|id| model.rows.iter().position(|(setting, _)| setting.id == id))
    } else {
        Some(model.cursor)
    }
    .map(|at| at + 1);
    let children = page(theme, model, actions)
        .into_iter()
        .enumerate()
        .map(|(index, child)| {
            let item = div()
                .w_full()
                .max_w(px(PAGE_MAX_WIDTH))
                .flex_shrink_0()
                .child(child);
            if Some(index) == target {
                // Scrolled into view with room to spare, so that neither fade covers it.
                item.py(px(FADE_DEPTH_PX)).my(px(-FADE_DEPTH_PX))
            } else {
                item
            }
        });
    let body = div()
        .id("settings-page")
        .track_scroll(&model.scroll)
        .size_full()
        .overflow_y_scroll()
        .p(theme.geometry.spacing_md)
        .flex()
        .flex_col()
        .gap(theme.geometry.spacing_sm)
        .children(children);
    let main = div()
        .relative()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .child(body)
        .child(scroll_fade(&model.scroll, theme.colors.noite, px(0.0)));

    let screen = div()
        .id("settings-screen")
        .size_full()
        .flex()
        .bg(theme.colors.noite);
    let screen = if model.compact {
        screen.flex_col()
    } else {
        screen.flex_row()
    };
    let screen = screen.child(nav(theme, model, actions)).child(main);

    if theme.source.reduced_motion || !model.animate_enter {
        screen.into_any_element()
    } else {
        screen
            .with_animation(
                SharedString::from(format!("settings-enter-{}", model.open_generation)),
                Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                |screen, t| screen.opacity(t.clamp(0.0, 1.0)),
            )
            .into_any_element()
    }
}
