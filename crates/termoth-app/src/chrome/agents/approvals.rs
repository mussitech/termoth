//! What waits for the person, first on Overview: the approvals that can be answered here, in the
//! same parts as the Pending Asks Hub.

use std::rc::Rc;

use gpui::{
    Div, FontWeight, InteractiveElement, IntoElement, ParentElement, ScrollHandle, SharedString,
    Styled, div, px,
};
use termoth_protocol::PaneId;
use termoth_ui::{TermothTheme, ui_font};

use super::widgets::{action_button, button, caption, caption_text, pressed};
use super::{AgentViewActions, AgentViewModel};
use crate::chrome::ask_decision::{
    OPEN_REASON_LINES, render_decision_bar, render_preview_with_notice, render_reason,
};
use crate::chrome::asks_hub::{
    AsksHubAskItem, ask_item_key, is_ask_escalated, render_ask_expanded, render_ask_meta_badges,
    render_ask_summary_preview, render_cas_action_buttons,
};
use crate::chrome::format_primary_shortcut;
use crate::exact_view::ExactSurface;

/// A gold dot, before what only the person can answer.
pub(super) fn gold_dot(theme: &TermothTheme) -> Div {
    div()
        .w(px(6.0))
        .h(px(6.0))
        .flex_shrink_0()
        .rounded(theme.geometry.radius_pill)
        .bg(theme.colors.cursor)
}

fn card(
    theme: &TermothTheme,
    item: &AsksHubAskItem,
    (narrow, compact): (bool, bool),
    scroll: &ScrollHandle,
    actions: &AgentViewActions,
) -> (gpui::Stateful<Div>, Option<Div>) {
    // Stable unique element identity keyed strictly on source + ask_id (never list index).
    let item_key = ask_item_key(item);
    let accent = if is_ask_escalated(item.priority, item.risk_level) {
        theme.colors.erro
    } else {
        theme.colors.cursor
    };

    let mut content = div()
        .w_full()
        .min_w(px(0.0))
        .pl(px(if narrow { 8.0 } else { 14.0 }))
        .pr(px(if narrow { 8.0 } else { 14.0 }))
        .py(px(if compact { 8.0 } else { 10.0 }))
        .flex()
        .flex_col()
        .gap(px(if compact { 4.0 } else { 6.0 }))
        .child(render_ask_meta_badges(
            theme,
            item,
            narrow && !item.expanded,
        ))
        .child(
            div().w_full().child(
                div()
                    .w_full()
                    .font(ui_font(FontWeight::MEDIUM, false))
                    .text_size(px(13.5))
                    .line_height(px(18.0))
                    .text_color(theme.colors.papel)
                    .text_ellipsis()
                    .line_clamp(2)
                    .child(item.title.clone()),
            ),
        );

    if !item.reason.is_empty() {
        // One line on a compact card, whole in Inspect.
        let lines = match (item.expanded, compact) {
            (true, _) => OPEN_REASON_LINES,
            (false, true) => 1,
            (false, false) => 3,
        };
        content = content.child(render_reason(theme, item, lines));
    }

    if item.expanded {
        content = content.child(render_ask_expanded(
            theme,
            item,
            "agent-view",
            156.0,
            scroll,
        ));
    } else if !item.summary_detail.is_empty() {
        content = content.child(render_preview_with_notice(
            theme,
            render_ask_summary_preview(theme, &item.summary_detail, 1),
            item.summary_detail.clone(),
            item.payload_may_be_truncated,
        ));
    }

    let primary = render_cas_action_buttons(
        theme,
        item,
        "agent-view",
        true,
        Rc::clone(&actions.on_approve_ask),
        Rc::clone(&actions.on_toggle_inspect_ask),
        Rc::clone(&actions.on_deny_ask),
    );
    let jump = item.pane_id.map(|pane_id| {
        let on_jump = Rc::clone(&actions.on_jump_to_pane);
        let label = if narrow { "Pane ↵" } else { "Open pane ↵" };
        let jump = pressed(
            button(theme, format!("agent-view-approval-jump-{item_key}")),
            actions,
            move |window, cx| on_jump(pane_id, window, cx),
        );
        jump.h(px(24.0)).when_narrow(narrow).child(label)
    });
    let action_row = div()
        .w_full()
        .pt(px(2.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(primary)
        .children(jump);
    // An expanded card can outgrow the page, so its buttons stay under it.
    let bar = if item.expanded {
        Some(render_decision_bar(
            theme,
            item,
            ExactSurface::AgentView,
            action_row,
            None,
            false,
        ))
    } else {
        content = content.child(action_row);
        None
    };

    let card = div()
        .id(SharedString::from(format!(
            "agent-view-approval-card-{item_key}"
        )))
        .w_full()
        .flex_shrink_0()
        .overflow_hidden()
        .rounded(px(14.0))
        .bg(theme.colors.carvao)
        .border_1()
        .border_l(px(3.0))
        .border_color(accent.alpha(0.6))
        .child(content);
    (card, bar)
}

/// Less padding where the buttons have to share a narrow card.
trait NarrowPadding: Styled + Sized {
    fn when_narrow(self, narrow: bool) -> Self {
        if narrow { self.px(px(6.0)) } else { self }
    }
}

impl<T: Styled> NarrowPadding for T {}

/// Whether a request of `pane` shows on the page of `only`; Overview, with none, shows all.
pub(super) fn of_page(only: Option<PaneId>, pane: Option<PaneId>) -> bool {
    only.is_none_or(|only| pane == Some(only))
}

/// The caption and the cards, and the buttons of the opened card, which the caller keeps under
/// the page. Nothing when no approval can be answered here.
pub(super) fn waiting(
    theme: &TermothTheme,
    model: &AgentViewModel,
    only: Option<PaneId>,
    (narrow, compact): (bool, bool),
    scroll: &ScrollHandle,
    actions: &AgentViewActions,
) -> (Vec<gpui::AnyElement>, Option<Div>) {
    let items: Vec<&AsksHubAskItem> = model
        .inline_approvals
        .iter()
        .filter(|item| item.resolvable && of_page(only, item.pane_id))
        .collect();
    if items.is_empty() {
        return (Vec::new(), None);
    }
    let hub = if narrow {
        SharedString::from("Hub")
    } else {
        SharedString::from(format!("Open in Hub {}", format_primary_shortcut("J")))
    };
    let mut parts = vec![
        caption(theme)
            .text_color(theme.colors.cursor)
            .font(ui_font(FontWeight::SEMIBOLD, false))
            .child(
                div()
                    .min_w(px(0.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(gold_dot(theme))
                    .child(caption_text(format!("Waiting for you · {}", items.len()))),
            )
            .child(action_button(
                theme,
                "agent-view-inline-open-hub",
                hub,
                &actions.on_open_asks_hub,
                actions,
            ))
            .into_any_element(),
    ];
    let mut decision_bar = None;
    for item in items {
        let (card, bar) = card(theme, item, (narrow, compact), scroll, actions);
        parts.push(card.into_any_element());
        decision_bar = bar.or(decision_bar);
    }
    (parts, decision_bar)
}
