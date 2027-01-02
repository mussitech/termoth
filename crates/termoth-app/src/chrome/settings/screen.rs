//! The page: the menu beside a centred column with the chosen section, or what the search found.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, div, ease_out_quint,
    px,
};
use termoth_ui::TermothTheme;

use super::levels::levels;
use super::nav::{nav, search_field};
use super::preview::preview;
use super::registry::{Card, SettingId, SettingKind, SettingsSection};
use super::row::{card, card_part, card_title, setting_row, settings_row};
use super::{SettingsActions, SettingsScreenModel, about, agents, keyboard};
use crate::chrome::panel_resize::PanelBorder;
use crate::chrome::scroll_hint::{FADE_DEPTH_PX, scroll_fade};
use crate::chrome::{keycap_badge, ui_body_font, ui_semibold_font};

const PAGE_MAX_WIDTH: f32 = 720.0;
const CARD_GAP: f32 = 16.0;
const PAGE_RISE: f32 = 6.0;

/// One thing the search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsHit {
    pub title: SharedString,
    pub section: SettingsSection,
    /// The row to go to; `None` for a shortcut.
    pub setting: Option<SettingId>,
    pub shortcut: Option<SharedString>,
}

fn header(
    theme: &TermothTheme,
    model: &SettingsScreenModel,
    actions: &SettingsActions,
    title: impl Into<SharedString>,
    sentence: impl Into<SharedString>,
) -> Div {
    let (title_font, _, _) = ui_semibold_font(theme);
    let (body_font, _, _) = ui_body_font(theme);
    let mut header = div().w_full().flex().flex_col().gap(px(CARD_GAP));
    // The narrow menu has no room for the search.
    if model.compact {
        header = header.child(search_field(theme, model, actions));
    }
    header.child(
        div()
            .w_full()
            .pb(px(10.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .font(title_font)
                    .text_size(px(26.0))
                    .line_height(px(32.0))
                    .text_color(theme.colors.papel)
                    .child(title.into()),
            )
            .child(
                div()
                    .font(body_font)
                    .text_size(px(14.0))
                    .line_height(px(20.0))
                    .text_color(theme.colors.apagado)
                    .child(sentence.into()),
            ),
    )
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
    let hover_bg = theme.colors.grafite;
    let mut row = settings_row(
        theme,
        hit.title.clone(),
        Some((hit.section.title().into(), theme.colors.apagado)),
    );
    if let Some(shortcut) = hit.shortcut.clone() {
        row = row.child(keycap_badge(theme, shortcut));
    }
    let card = card(theme).overflow_hidden().child(row);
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

/// The column, one direct child per row so that a row can be brought into view: the header first,
/// then the rows in order. Each comes with the room above it.
fn page(
    theme: &TermothTheme,
    model: &SettingsScreenModel,
    actions: &SettingsActions,
) -> Vec<(f32, AnyElement)> {
    if !model.query.is_empty() {
        let found = match model.hits.len() {
            0 => "Nothing found".to_owned(),
            1 => "1 result".to_owned(),
            count => format!("{count} results"),
        };
        let sentence = format!("{found} for \u{201c}{}\u{201d}.", model.query);
        let mut children = vec![(
            0.0,
            header(theme, model, actions, "Search", sentence).into_any_element(),
        )];
        children.extend(model.hits.iter().enumerate().map(|(index, hit)| {
            let row = hit_row(theme, index, hit, index == model.cursor, actions);
            (CARD_GAP, row.into_any_element())
        }));
        return children;
    }
    let mut head = header(
        theme,
        model,
        actions,
        model.section.title(),
        model.section.sentence(),
    );
    // Part of the header's child, so that the rows keep their places for `scroll_to_item`.
    if model.section == SettingsSection::Appearance {
        head = head.child(preview(theme, &model.preview));
    }
    let mut children = vec![(0.0, head.into_any_element())];
    let starts = |at: usize| {
        at == 0
            || model
                .rows
                .get(at)
                .is_none_or(|(setting, _)| setting.card != Card::Joined)
    };
    children.extend(model.rows.iter().enumerate().map(|(at, (setting, state))| {
        if setting.kind == SettingKind::Choices {
            let cards = levels(
                theme,
                setting,
                state,
                model.focus == Some(setting.id),
                model.stack_levels,
                actions,
            );
            return (CARD_GAP, cards.into_any_element());
        }
        let (first, last) = (starts(at), starts(at + 1));
        let row = setting_row(
            theme,
            setting,
            state,
            model.focus == Some(setting.id),
            model.wrap_segments,
            actions,
        );
        let mut part = div().w_full().flex().flex_col().gap(px(10.0));
        if let Card::Titled(title) = setting.card {
            part = part.pt(px(8.0)).child(card_title(theme, title));
        }
        let gap = if first { CARD_GAP } else { 0.0 };
        (
            gap,
            part.child(card_part(theme, row, first, last))
                .into_any_element(),
        )
    }));
    let blocks = match model.section {
        SettingsSection::Keyboard => keyboard::blocks(theme),
        SettingsSection::Agents => agents::blocks(theme, model, actions),
        SettingsSection::About => about::blocks(theme, &model.about, actions),
        _ => Vec::new(),
    };
    children.extend(blocks.into_iter().map(|block| (CARD_GAP, block)));
    children
}

/// A section just chosen rises into place as it fades in; the highlight in the menu slides along.
fn arriving(theme: &TermothTheme, model: &SettingsScreenModel, page: Stateful<Div>) -> AnyElement {
    let Some(from) = model.slid_from.filter(|_| !theme.source.reduced_motion) else {
        return page.into_any_element();
    };
    page.relative()
        .with_animation(
            SharedString::from(format!(
                "settings-page-{}-{}",
                from.title(),
                model.section.title()
            )),
            Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint()),
            |page, t| {
                page.opacity(t.clamp(0.0, 1.0))
                    .top(px(PAGE_RISE * (1.0 - t)))
            },
        )
        .into_any_element()
}

/// Fills the content area. Terminals keep running behind it.
#[must_use]
pub fn render_settings_screen(
    theme: &TermothTheme,
    model: &SettingsScreenModel,
    actions: &SettingsActions,
    nav_border: &PanelBorder,
) -> AnyElement {
    // The child the keyboard brings into view; the page starts with its header.
    let target = if model.query.is_empty() {
        model
            .focus
            .and_then(|id| model.rows.iter().position(|(setting, _)| setting.id == id))
    } else {
        Some(model.cursor)
    }
    .map(|at| at + 1);
    let children =
        page(theme, model, actions)
            .into_iter()
            .enumerate()
            .map(|(index, (gap, child))| {
                let item = div().w_full().max_w(px(PAGE_MAX_WIDTH)).flex_shrink_0();
                let child = div().w_full().pt(px(gap)).child(child);
                if Some(index) == target {
                    // Scrolled into view with room to spare, so that neither fade covers it.
                    item.py(px(FADE_DEPTH_PX))
                        .my(px(-FADE_DEPTH_PX))
                        .child(child)
                } else {
                    item.child(child)
                }
            });
    let pad = px(if model.compact { 20.0 } else { 32.0 });
    let body = div()
        .id("settings-page")
        .track_scroll(&model.scroll)
        .size_full()
        .overflow_y_scroll()
        .px(pad)
        .pt(px(40.0))
        .pb(px(80.0))
        .flex()
        .flex_col()
        .items_center()
        .children(children);
    let main = div()
        .relative()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .child(arriving(theme, model, body))
        .child(scroll_fade(&model.scroll, theme.colors.noite, px(0.0)));

    let mut screen = div()
        .id("settings-screen")
        .relative()
        .size_full()
        .flex()
        .flex_row()
        .bg(theme.colors.noite)
        .child(nav(theme, model, actions, nav_border.width))
        .child(main);
    // The icon menu has one width, so its border does not drag.
    if !model.compact {
        screen = screen.child(nav_border.handle(theme));
    }
    let screen = nav_border.track(screen);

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
