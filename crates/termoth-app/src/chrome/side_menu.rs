//! The pieces of the menu beside a page, shared by Settings and Agents: the search box, the group
//! names, the lines and the raised surface behind the open one.

use std::time::Duration;

use gpui::svg;
use gpui::{
    Animation, AnimationExt, AnyElement, BoxShadow, Div, FontWeight, InteractiveElement,
    IntoElement, ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, div,
    ease_out_quint, point, px,
};
use termoth_ui::{TermothTheme, icon, icon_svg, mono_font, ui_font};

use crate::chrome::{chrome_hairline, text_tooltip};

pub(crate) const COMPACT_WIDTH_PX: f32 = 64.0;
pub(crate) const PAD_TOP: f32 = 24.0;
/// Less, so that the next icon of a short window shows under the fade.
pub(crate) const COMPACT_PAD_TOP: f32 = 10.0;
pub(crate) const SEARCH_HEIGHT: f32 = 34.0;
pub(crate) const GROUP_GAP: f32 = 20.0;
pub(crate) const COMPACT_GROUP_GAP: f32 = 12.0;
/// The 15 px line of a group's name and the room under it.
pub(crate) const LABEL_HEIGHT: f32 = 21.0;
pub(crate) const ITEM_HEIGHT: f32 = 38.0;
pub(crate) const ITEM_GAP: f32 = 2.0;

/// A search box with the magnifier, a caret when it takes the typing, an accent border when `lit`
/// and an optional shortcut.
pub(crate) fn search_box(
    theme: &TermothTheme,
    id: &'static str,
    text: SharedString,
    empty: bool,
    caret: bool,
    lit: bool,
    keycap: Option<String>,
) -> Stateful<Div> {
    let caret = caret.then(|| {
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
        .child(text);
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
        .id(id)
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
        .child(icon_svg(icon::SEARCH, 15.0, theme.colors.apagado))
        .child(field)
        .children(keycap.map(|keycap| {
            div()
                .flex_shrink_0()
                .font(mono_font(FontWeight::NORMAL))
                .text_size(px(11.0))
                .text_color(theme.colors.apagado)
                .child(keycap)
        }));
    if lit {
        search.border_color(theme.colors.asa)
    } else {
        search
            .border_color(chrome_hairline(theme))
            .hover(move |s| s.border_color(hover_border))
    }
}

/// The name over a group of lines.
pub(crate) fn group_label(theme: &TermothTheme, label: &'static str) -> Div {
    div()
        .h(px(LABEL_HEIGHT))
        .flex_shrink_0()
        .px(px(10.0))
        .font(ui_font(FontWeight::SEMIBOLD, false))
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(theme.colors.apagado.alpha(0.8))
        .child(label)
}

/// One line of the menu: the icon in its tile and the name, or the icon alone with the name in a
/// tooltip. The caller adds what a click does. `title` also names the element.
pub(crate) fn item(
    theme: &TermothTheme,
    title: &'static str,
    icon: &'static str,
    chosen: bool,
    compact: bool,
) -> Stateful<Div> {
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
        .path(icon)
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
            .group_hover(title, move |s| s.bg(hover_tile))
            .child(glyph.group_hover(title, move |s| s.text_color(papel)))
    };
    let mut line = div()
        .id(title)
        .group(title)
        .relative()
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
        .child(tile);
    if compact {
        line = line
            .justify_center()
            .tooltip(text_tooltip(theme, vec![SharedString::from(title)]));
    } else {
        line = line
            .pl(px(6.0))
            .pr(px(10.0))
            .child(div().flex_1().min_w(px(0.0)).truncate().child(title));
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

/// The raised surface behind the open line, `top` down the list. It slides there from `from`,
/// under an animation named by `slide`.
pub(crate) fn highlight(
    theme: &TermothTheme,
    top: f32,
    from: Option<f32>,
    slide: SharedString,
) -> AnyElement {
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
    match from {
        Some(start) if !theme.source.reduced_motion => surface
            .with_animation(
                slide,
                Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint()),
                move |surface, t| surface.top(px(start + (top - start) * t)),
            )
            .into_any_element(),
        _ => surface.top(px(top)).into_any_element(),
    }
}
