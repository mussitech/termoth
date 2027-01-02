//! The first page: what waits for the person, the terminals of this window and the questions the
//! agents ask each other.

use std::rc::Rc;

use gpui::{
    AnyElement, Div, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    ScrollHandle, SharedString, Stateful, Styled, div, px,
};
use termoth_theme::CursorState;
use termoth_ui::{TermothTheme, icon, icon_svg, ui_font};

use super::approvals::{gold_dot, waiting};
use super::widgets::{action_button, button, caption, caption_text, head, page_acts, pressed};
use super::{AgentSessionItem, AgentViewActions, AgentViewModel, NARROW_PX, TINY_PX, plural_noun};
use crate::attention::{WaitReason, Waiting};
use crate::chrome::settings::row::card;
use crate::chrome::steady_press::steady_press;
use crate::chrome::{chrome_hairline, format_primary_shortcut, session_badge_with_status, srgb};

const ATTENTION: Waiting = Waiting {
    reason: WaitReason::Attention,
    since_ms: None,
};

/// The word a terminal's row and page say of it, and its colour. A wait for the person wins and
/// reads as in the sidebar, so that `Stuck` is left for a failure with nothing waiting.
pub(super) fn status(theme: &TermothTheme, session: &AgentSessionItem) -> (&'static str, Hsla) {
    if let Some(word) = session.waiting {
        return (word, theme.colors.cursor);
    }
    match session.cursor_state {
        CursorState::Working => ("Working", theme.colors.luz),
        CursorState::NeedsYou => (ATTENTION.label(), theme.colors.cursor),
        CursorState::Stuck => ("Stuck", theme.colors.erro),
        CursorState::Idle => ("Idle", theme.colors.apagado),
    }
}

fn lead(model: &AgentViewModel) -> String {
    let asks = model.waits_for_you();
    let waiting = if asks == 0 {
        "nothing waiting".to_owned()
    } else {
        format!("{asks} {} for you", plural_noun(asks, "ask", "asks"))
    };
    format!(
        "{} {} · {} mthop {} · {waiting}",
        model.total_panes,
        plural_noun(model.total_panes, "terminal", "terminals"),
        model.total_peers,
        plural_noun(model.total_peers, "session", "sessions"),
    )
}

/// A card of one line: an icon, what it says and the way into Pending Asks.
pub(super) fn hub_card(
    theme: &TermothTheme,
    mark: AnyElement,
    (title, title_color): (String, Hsla),
    text: &'static str,
    id: &'static str,
    narrow: bool,
    actions: &AgentViewActions,
) -> Div {
    let label = if narrow {
        SharedString::from("Asks")
    } else {
        SharedString::from(format!("Pending Asks {}", format_primary_shortcut("J")))
    };
    card(theme)
        .min_h(px(62.0))
        .px(px(if narrow { 10.0 } else { 16.0 }))
        .py(px(10.0))
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .child(
            div()
                .w(px(26.0))
                .h(px(26.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme.geometry.radius_pill)
                .bg(theme.colors.papel.alpha(0.04))
                .child(mark),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .font(ui_font(FontWeight::MEDIUM, false))
                        .text_size(px(13.5))
                        .line_height(px(18.0))
                        .text_color(title_color)
                        .child(title),
                )
                .child(
                    div()
                        .font(ui_font(FontWeight::NORMAL, false))
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(theme.colors.apagado)
                        .child(text),
                ),
        )
        .child(action_button(
            theme,
            id,
            label,
            &actions.on_open_asks_hub,
            actions,
        ))
}

fn terminal_row(
    theme: &TermothTheme,
    session: &AgentSessionItem,
    (first, last): (bool, bool),
    tiny: bool,
    cursor: Option<AnyElement>,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let pane_id = session.pane_id;
    let selected = session.is_timeline_filtered || cursor.is_some();
    let bg = if selected {
        theme.colors.grafite
    } else {
        theme.colors.carvao
    };
    let mut meta = String::from(if session.has_hook_capability {
        "hook"
    } else {
        "terminal"
    });
    if !session.cwd_basename.is_empty() {
        meta.push_str(" · ");
        meta.push_str(&session.cwd_basename);
    }
    let (word, word_color) = status(theme, session);
    let on_show = Rc::clone(&actions.on_show_terminal);
    let on_jump = Rc::clone(&actions.on_jump_to_pane);
    let hover_bg = srgb(0x23, 0x25, 0x28);
    let mut row = pressed(
        div().id(SharedString::from(format!(
            "agent-view-session-{}",
            pane_id.0
        ))),
        actions,
        move |window, cx| on_show(pane_id, window, cx),
    )
    .relative()
    .w_full()
    .min_h(px(48.0))
    .pl(px(if tiny { 10.0 } else { 16.0 }))
    .pr(px(if tiny { 8.0 } else { 14.0 }))
    .py(px(6.0))
    .flex()
    .flex_row()
    .items_center()
    .gap(px(12.0))
    .bg(bg)
    // Notes where the row lands, to bring the one the arrows are on into view.
    .children(cursor)
    .child(session_badge_with_status(
        theme,
        session.badge,
        session.cursor_state,
        bg,
        26.0,
    ))
    .child(
        div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .truncate()
                    .font(ui_font(FontWeight::MEDIUM, false))
                    .text_size(px(13.5))
                    .line_height(px(18.0))
                    .text_color(theme.colors.papel)
                    .child(session.title.clone()),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .font(ui_font(FontWeight::NORMAL, false))
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(theme.colors.apagado)
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .child(SharedString::from(meta)),
                    )
                    // Its own element, so that a folder's name cannot pass for it.
                    .children(
                        session
                            .is_active_pane
                            .then(|| div().flex_shrink_0().pl(px(8.0)).child("focused")),
                    ),
            ),
    )
    .children((!tiny).then(|| {
        // A fixed width: a new word moves nothing.
        div()
            .w(px(96.0))
            .flex_shrink_0()
            .font(ui_font(FontWeight::NORMAL, false))
            .text_size(px(12.0))
            .line_height(px(17.0))
            .text_color(word_color)
            .child(word)
    }))
    .child(
        pressed(
            button(theme, format!("agent-view-session-open-{}", pane_id.0)),
            actions,
            move |window, cx| on_jump(pane_id, window, cx),
        )
        // A row pushed down by an arriving ask takes no click meant for another.
        .child(steady_press())
        .child("Open"),
    );
    if !first {
        row = row.border_t_1().border_color(chrome_hairline(theme));
    } else {
        row = row.rounded_t(px(13.0));
    }
    if last {
        // The card does not clip to its corners.
        row = row.rounded_b(px(13.0));
    }
    if !selected {
        row = row.hover(move |s| s.bg(hover_bg));
    }
    row
}

/// The page, `width` wide, and the buttons of an opened card, which stay under it.
pub(super) fn overview(
    theme: &TermothTheme,
    model: &AgentViewModel,
    (width, compact): (f32, bool),
    scroll: &ScrollHandle,
    actions: &AgentViewActions,
) -> (Vec<AnyElement>, Option<Div>) {
    let narrow = width < NARROW_PX;
    let tiny = width < TINY_PX;
    let mut parts = vec![
        head(
            theme,
            "Agents",
            SharedString::from(lead(model)),
            page_acts(theme, model.quota_low, model.dialog_open, narrow, actions),
            compact,
        )
        .into_any_element(),
    ];
    let (cards, decision_bar) = waiting(theme, model, None, (narrow, compact), scroll, actions);
    let answerable = model
        .inline_approvals
        .iter()
        .filter(|item| item.resolvable)
        .count();
    parts.extend(cards);

    // What waits for the person but is answered in the hub.
    let elsewhere = model.asks_for_you().saturating_sub(answerable);
    if elsewhere > 0 {
        let more = if answerable > 0 { " more" } else { "" };
        let asks = plural_noun(elsewhere, "ask", "asks");
        parts.push(
            hub_card(
                theme,
                gold_dot(theme).into_any_element(),
                (
                    format!("{elsewhere}{more} {asks} for you"),
                    theme.colors.papel,
                ),
                "Answered in Pending Asks.",
                "agent-view-open-asks",
                narrow,
                actions,
            )
            .into_any_element(),
        );
    } else if answerable == 0 && model.questions_need_you == 0 {
        parts.push(
            hub_card(
                theme,
                icon_svg(icon::CHECK, 15.0, theme.colors.luz).into_any_element(),
                ("Nothing is waiting for you".to_owned(), theme.colors.papel),
                "Requests that need a person show here first.",
                "agent-view-open-asks",
                narrow,
                actions,
            )
            .into_any_element(),
        );
    }

    let need = model.questions_need_you;
    if need > 0 {
        let questions = plural_noun(need, "question", "questions");
        let verb = plural_noun(need, "needs", "need");
        parts.push(
            hub_card(
                theme,
                gold_dot(theme).into_any_element(),
                (
                    format!("{need} {questions} between agents {verb} you"),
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

    parts.push(
        caption(theme)
            .child(caption_text("Terminals"))
            .child(SharedString::from(model.sessions.len().to_string()))
            .into_any_element(),
    );
    let mut terminals = card(theme).overflow_hidden();
    if model.sessions.is_empty() {
        terminals = terminals.child(
            div()
                .px(px(16.0))
                .py(px(14.0))
                .font(ui_font(FontWeight::NORMAL, false))
                .text_size(px(12.0))
                .line_height(px(17.0))
                .text_color(theme.colors.apagado)
                .child("No active terminal sessions"),
        );
    }
    terminals = terminals.children(model.sessions.iter().enumerate().map(|(index, session)| {
        let ends = (index == 0, index + 1 == model.sessions.len());
        let cursor =
            (model.row_cursor == Some(session.pane_id)).then(|| model.row_view.probe(scroll));
        terminal_row(theme, session, ends, tiny, cursor, actions)
    }));
    parts.push(terminals.into_any_element());

    let between = model.agent_questions_count;
    if need == 0 && between > 0 {
        let questions = plural_noun(between, "question", "questions");
        parts.push(
            hub_card(
                theme,
                icon_svg(icon::INBOX, 15.0, theme.colors.apagado).into_any_element(),
                (
                    format!("{between} {questions} between agents"),
                    theme.colors.papel,
                ),
                "They usually answer each other. Nothing here needs you yet.",
                "agent-view-open-questions",
                narrow,
                actions,
            )
            .into_any_element(),
        );
    }
    (parts, decision_bar)
}
