//! The page of one terminal: its requests first, then what it did.

use std::rc::Rc;

use gpui::{
    AnyElement, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, ScrollHandle,
    SharedString, Styled, div, px,
};
use termoth_protocol::PaneId;
use termoth_ui::{TermothTheme, icon, icon_svg, ui_font};

use super::activity::timeline_card;
use super::approvals::{gold_dot, of_page, waiting};
use super::overview::{hub_card, status_color, status_word};
use super::widgets::{button, caption, caption_text, note, note_text, pressed};
use super::{
    AgentSessionItem, AgentViewActions, AgentViewModel, AgentsPage, NARROW_PX, plural_noun,
};
use crate::chrome::session_badge_with_status;

/// The way back to Overview.
fn back(theme: &TermothTheme, actions: &AgentViewActions) -> Div {
    let on_show = Rc::clone(&actions.on_show_page);
    let hover = theme.colors.papel;
    // Its row keeps the click to the words.
    div().w_full().flex().child(
        pressed(div().id("agent-view-back"), actions, move |window, cx| {
            on_show(AgentsPage::Overview, window, cx)
        })
        .font(ui_font(FontWeight::MEDIUM, false))
        .text_size(px(12.0))
        .line_height(px(17.0))
        .text_color(theme.colors.apagado)
        .hover(move |s| s.text_color(hover))
        .child("‹ Overview"),
    )
}

/// The terminal's name, the line on what it runs and the way to it.
fn identity(
    theme: &TermothTheme,
    session: &AgentSessionItem,
    compact: bool,
    actions: &AgentViewActions,
) -> Div {
    let (title_size, title_line) = if compact { (21.0, 26.0) } else { (26.0, 32.0) };
    let (lead_size, lead_line) = if compact { (12.5, 17.0) } else { (14.0, 20.0) };
    let mut lead = session.badge.label().to_ascii_lowercase();
    for part in [
        session.workspace.as_ref(),
        if session.has_hook_capability {
            "hooks connected"
        } else {
            ""
        },
    ] {
        if !part.is_empty() {
            lead.push_str(" · ");
            lead.push_str(part);
        }
    }
    lead.push_str(" ·");
    let pane_id = session.pane_id;
    let on_jump = Rc::clone(&actions.on_jump_to_pane);
    let go = pressed(
        button(theme, "agent-view-go-to-terminal"),
        actions,
        move |window, cx| on_jump(pane_id, window, cx),
    )
    .child(icon_svg(icon::TERMINAL, 14.0, theme.colors.texto))
    .child("Go to terminal");
    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .child(session_badge_with_status(
                    theme,
                    session.badge,
                    session.cursor_state,
                    theme.colors.noite,
                    34.0,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .font(ui_font(FontWeight::SEMIBOLD, false))
                        .text_size(px(title_size))
                        .line_height(px(title_line))
                        .text_color(theme.colors.papel)
                        .child(session.title.clone()),
                )
                .child(go),
        )
        .child(
            div()
                .w_full()
                .h(px(lead_line))
                .flex()
                .flex_row()
                .gap(px(4.0))
                .font(ui_font(FontWeight::NORMAL, false))
                .text_size(px(lead_size))
                .line_height(px(lead_line))
                .text_color(theme.colors.apagado)
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .child(SharedString::from(lead)),
                )
                // The status is never the part that is cut.
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(status_color(theme, session.cursor_state))
                        .child(status_word(session.cursor_state)),
                ),
        )
}

/// Says that other terminals wait, and goes to their requests.
fn strip(theme: &TermothTheme, count: usize, actions: &AgentViewActions) -> Div {
    let text = format!(
        "{count} {} waiting for you in {}",
        plural_noun(count, "request is", "requests are"),
        plural_noun(count, "another terminal", "other terminals"),
    );
    let on_show = Rc::clone(&actions.on_show_page);
    div()
        .w_full()
        .flex_shrink_0()
        .min_h(px(44.0))
        .pl(px(16.0))
        .pr(px(10.0))
        .py(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .rounded(px(12.0))
        .bg(theme.colors.cursor.alpha(0.08))
        .border_1()
        .border_color(theme.colors.cursor.alpha(0.55))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .font(ui_font(FontWeight::MEDIUM, false))
                .text_size(px(13.0))
                .line_height(px(18.0))
                .text_color(theme.colors.cursor)
                .child(SharedString::from(text)),
        )
        .child(
            pressed(
                button(theme, "agent-view-review"),
                actions,
                move |window, cx| on_show(AgentsPage::Overview, window, cx),
            )
            .child("Review"),
        )
}

/// The page of `pane`, `width` wide, and the buttons of an opened card, which stay under it.
pub(super) fn agent_page(
    theme: &TermothTheme,
    model: &AgentViewModel,
    pane: PaneId,
    (width, compact): (f32, bool),
    scroll: &ScrollHandle,
    actions: &AgentViewActions,
) -> (Vec<AnyElement>, Option<Div>) {
    let narrow = width < NARROW_PX;
    let mut parts = vec![back(theme, actions).into_any_element()];
    let Some(session) = model.sessions.iter().find(|s| s.pane_id == pane) else {
        return (parts, None);
    };
    parts.push(identity(theme, session, compact, actions).into_any_element());

    let (cards, decision_bar) =
        waiting(theme, model, Some(pane), (narrow, compact), scroll, actions);
    let shown = model
        .inline_approvals
        .iter()
        .filter(|item| item.resolvable && of_page(Some(pane), item.pane_id))
        .count();
    parts.extend(cards);

    let counts = model.page_counts;
    let hub = counts.asks_here.saturating_sub(shown);
    if hub > 0 {
        let more = if shown > 0 { " more" } else { "" };
        let asks = plural_noun(hub, "ask", "asks");
        parts.push(
            hub_card(
                theme,
                gold_dot(theme).into_any_element(),
                (format!("{hub}{more} {asks} for you"), theme.colors.papel),
                "Answered in Pending Asks.",
                "agent-view-open-asks",
                narrow,
                actions,
            )
            .into_any_element(),
        );
    }
    let stuck = counts.stuck_here;
    if stuck > 0 {
        let questions = plural_noun(stuck, "question", "questions");
        let verb = plural_noun(stuck, "needs", "need");
        parts.push(
            hub_card(
                theme,
                gold_dot(theme).into_any_element(),
                (
                    format!("{stuck} {questions} between agents {verb} you"),
                    theme.colors.cursor,
                ),
                "The agent asked cannot answer, or is late.",
                "agent-view-open-questions",
                narrow,
                actions,
            )
            .into_any_element(),
        );
    }

    let elsewhere = model
        .waits_for_you()
        .saturating_sub(counts.asks_here + counts.stuck_here);
    if elsewhere > 0 {
        parts.push(strip(theme, elsewhere, actions).into_any_element());
    }

    let events = model.timeline.len();
    parts.push(
        caption(theme)
            .child(caption_text("Activity"))
            .child(SharedString::from(format!(
                "{events} {}",
                plural_noun(events, "event", "events")
            )))
            .into_any_element(),
    );
    parts.push(if events == 0 {
        note(theme, "No activity from this terminal yet")
            .child(note_text(
                theme,
                "Its hooks, approvals and session events show here.",
            ))
            .into_any_element()
    } else {
        timeline_card(theme, model, false, actions).into_any_element()
    });
    (parts, decision_bar)
}
