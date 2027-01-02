//! The menu beside the pages: the session filter, the pages of this window and of mthop, and the
//! approval level in force.

use std::rc::Rc;

use gpui::{
    Div, FontWeight, InteractiveElement, MouseButton, ParentElement, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, px,
};
use termoth_protocol::{MthopBusState, PendingAskPriority};
use termoth_ui::{TermothTheme, icon, ui_font};

use super::widgets::pressed;
use super::{AgentViewActions, AgentViewModel, AgentsPage};
use crate::chrome::chrome_hairline;
use crate::chrome::scroll_hint::scroll_fade;
use crate::chrome::side_menu::{
    COMPACT_GROUP_GAP, COMPACT_PAD_TOP, COMPACT_WIDTH_PX, GROUP_GAP, ITEM_GAP, ITEM_HEIGHT,
    LABEL_HEIGHT, PAD_TOP, group_label, highlight, item, search_box,
};

/// Where the line of `page` starts, from the top of the first group.
fn page_top(page: AgentsPage, compact: bool) -> f32 {
    let step = ITEM_HEIGHT + ITEM_GAP;
    let first = if compact {
        0.0
    } else {
        LABEL_HEIGHT + ITEM_GAP
    };
    // A narrow menu draws a hairline, with room on both sides, where the label was.
    let between = if compact {
        COMPACT_GROUP_GAP * 2.0 + 1.0
    } else {
        GROUP_GAP + LABEL_HEIGHT + ITEM_GAP
    };
    match page {
        AgentsPage::Overview | AgentsPage::Agent(_) => first,
        AgentsPage::Activity => first + step,
        AgentsPage::Peers => first + step + ITEM_HEIGHT + between,
    }
}

/// How many sessions the bus holds, or nothing when it cannot be read.
fn peer_count(model: &AgentViewModel) -> Option<usize> {
    match model.mthop_bus {
        Some(
            MthopBusState::NotFound
            | MthopBusState::UnsupportedVersion { .. }
            | MthopBusState::Unreadable,
        ) => None,
        Some(MthopBusState::Ready) | None => Some(model.total_peers),
    }
}

fn line(
    theme: &TermothTheme,
    model: &AgentViewModel,
    page: AgentsPage,
    compact: bool,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let waiting = model.waits_for_you();
    let (path, count, gold) = match page {
        // What waits for the person, else the questions the agents ask each other, quietly.
        AgentsPage::Overview if waiting > 0 => (icon::OVERVIEW, Some(waiting), true),
        AgentsPage::Overview | AgentsPage::Agent(_) => {
            let between = model.agent_questions_count;
            (icon::OVERVIEW, (between > 0).then_some(between), false)
        }
        AgentsPage::Activity => (icon::ACTIVITY, None, false),
        AgentsPage::Peers => (icon::PEERS, peer_count(model), false),
    };
    let on_show = Rc::clone(&actions.on_show_page);
    let line = pressed(
        item(
            theme,
            page.title(),
            path,
            model.page.entry() == page,
            compact,
        ),
        actions,
        move |window, cx| on_show(page, window, cx),
    );
    // A narrow menu only has room for what waits for the person.
    let count = count.filter(|_| page == AgentsPage::Overview || !compact);
    let critical = model.highest_ask_priority == Some(PendingAskPriority::P0Critical);
    line.children(count.map(|count| {
        let badge = div()
            .flex_shrink_0()
            .min_w(px(20.0))
            .h(px(18.0))
            .px(px(5.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(9.0))
            .font(crate::chrome::mono_metric_font(theme).0)
            .text_size(px(11.0))
            .line_height(px(14.0))
            .text_color(if gold {
                theme.colors.noite
            } else {
                theme.colors.apagado
            })
            .child(SharedString::from(count.to_string()));
        let badge = if gold {
            badge.bg(if critical {
                theme.colors.erro
            } else {
                theme.colors.cursor
            })
        } else {
            badge
        };
        if compact {
            badge.absolute().top(px(-3.0)).right(px(-4.0))
        } else {
            badge
        }
    }))
}

fn approval_card(
    theme: &TermothTheme,
    model: &AgentViewModel,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let hover_border = theme.colors.papel.alpha(0.12);
    let on_show = Rc::clone(&actions.on_show_approval_level);
    let level = model
        .approval_level
        .map_or("Not in force yet", |level| level.label());
    pressed(
        div().id("agent-view-approval-level"),
        actions,
        move |window, cx| on_show(window, cx),
    )
    .mx(px(14.0))
    .mb(px(14.0))
    .flex_shrink_0()
    .px(px(12.0))
    .py(px(10.0))
    .rounded(px(10.0))
    .border_1()
    .border_color(chrome_hairline(theme))
    .hover(move |s| s.border_color(hover_border))
    .flex()
    .flex_col()
    .font(ui_font(FontWeight::NORMAL, false))
    .child(
        div()
            .text_size(px(11.0))
            .line_height(px(15.0))
            .text_color(theme.colors.apagado)
            .child("Approval level"),
    )
    .child(
        div()
            .truncate()
            .font(ui_font(FontWeight::MEDIUM, false))
            .text_size(px(12.0))
            .line_height(px(17.0))
            .text_color(theme.colors.papel)
            .child(level),
    )
}

fn filter_box(
    theme: &TermothTheme,
    model: &AgentViewModel,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let on_focus = Rc::clone(&actions.on_focus_peer_filter);
    let empty = model.peer_filter.is_empty();
    let text = if empty {
        SharedString::from("Filter sessions")
    } else {
        model.peer_filter.clone()
    };
    search_box(
        theme,
        "agent-view-filter",
        text,
        empty,
        model.peer_filter_focused,
        model.peer_filter_focused,
        None,
    )
    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
        cx.stop_propagation();
        on_focus(window, cx);
    })
}

/// The menu, `width` wide, or a rail of icons when `compact`.
pub(super) fn nav(
    theme: &TermothTheme,
    model: &AgentViewModel,
    width: f32,
    compact: bool,
    scroll: &ScrollHandle,
    actions: &AgentViewActions,
) -> Div {
    let group = |label: &'static str, pages: &[AgentsPage], divided: bool| {
        let mut group = div().w_full().flex().flex_col().gap(px(ITEM_GAP));
        if !compact {
            group = group.child(group_label(theme, label));
        } else if divided {
            group = group
                .pt(px(COMPACT_GROUP_GAP))
                .border_t_1()
                .border_color(chrome_hairline(theme));
        }
        group.children(
            pages
                .iter()
                .map(|&page| line(theme, model, page, compact, actions)),
        )
    };
    let slide = SharedString::from(format!(
        "agents-slide-{}-{}",
        model.page_from.map_or("", AgentsPage::title),
        model.page.title()
    ));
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
        .child(highlight(
            theme,
            page_top(model.page, compact),
            model.page_from.map(|from| page_top(from, compact)),
            slide,
        ))
        .child(group(
            "This window",
            &[AgentsPage::Overview, AgentsPage::Activity],
            false,
        ))
        .child(group("mthop", &[AgentsPage::Peers], true));
    let pad = if compact { COMPACT_PAD_TOP } else { PAD_TOP };
    let mut menu = div()
        .id("agent-view-nav")
        .track_scroll(scroll)
        .size_full()
        .overflow_y_scroll()
        .py(px(pad))
        .px(px(if compact { 10.0 } else { 14.0 }))
        .flex()
        .flex_col()
        .gap(px(GROUP_GAP));
    if !compact {
        menu = menu.child(filter_box(theme, model, actions));
    }
    div()
        .w(px(if compact { COMPACT_WIDTH_PX } else { width }))
        .h_full()
        .min_h(px(0.0))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .border_r_1()
        .border_color(chrome_hairline(theme))
        .child(
            div()
                .relative()
                .flex_1()
                .min_h(px(0.0))
                .child(menu.child(list))
                .child(scroll_fade(scroll, theme.colors.noite, px(0.0))),
        )
        .children((!compact).then(|| approval_card(theme, model, actions)))
}
