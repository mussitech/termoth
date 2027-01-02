//! The page of the mthop bus: who waits for an answer, who runs and who is closed.

use std::rc::Rc;

use gpui::{
    AnyElement, Div, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    ScrollHandle, SharedString, Stateful, StatefulInteractiveElement, Styled, WindowTextSystem,
    div, px,
};
use termoth_protocol::MthopBusState;
use termoth_ui::{TermothTheme, ui_font};

use super::forget::{forget_button, render_peer_confirmation, render_peer_report};
use super::peer_row::{probed, render_peer_row};
use super::widgets::{caption, caption_text, head, note, note_text, page_acts, pressed};
use super::{
    AgentPeerItem, AgentViewActions, AgentViewModel, MTHOP_INSTALL_COMMAND, NARROW_PX,
    effective_peer_filter, forgettable_shown_keys, group_peers, offline_group_shown,
};
use crate::chrome::find_bar::render_query_box;
use crate::chrome::footer::NoticeKind;
use crate::chrome::settings::row::card;
use crate::chrome::{chrome_hairline, copy_command_button, mono_metric_font, text_tooltip};

/// Where the rows are drawn: their width, the window's fonts to measure them and the page's
/// scroll, which keeps the selected one in view.
pub(super) struct PeerListFrame<'a> {
    pub width: f32,
    pub compact: bool,
    pub text_system: &'a WindowTextSystem,
    pub scroll: &'a ScrollHandle,
}

/// The line under the title. A notice or a forget in progress takes its place, so that no row
/// moves.
fn lead(theme: &TermothTheme, model: &AgentViewModel, actions: &AgentViewActions) -> AnyElement {
    let line = |el: Stateful<Div>| el.w_full().h_full().flex().flex_row().items_center();
    if let Some(notice) = model.peer_notice.clone() {
        let color = match notice.kind {
            NoticeKind::Error => theme.colors.erro,
            NoticeKind::Information => theme.colors.texto,
        };
        let on_dismiss = Rc::clone(&actions.on_dismiss_peer_notice);
        let hover_fg = theme.colors.papel;
        let dismiss = pressed(
            div().id("agent-view-peer-notice-dismiss"),
            actions,
            move |window, cx| on_dismiss(window, cx),
        )
        .w(px(20.0))
        .h_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.colors.apagado)
        .hover(move |s| s.text_color(hover_fg))
        .child("\u{d7}");
        let mut said = line(div().id("agent-view-peer-notice"))
            .gap(px(6.0))
            .child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(color)
                    .child(notice.text.clone()),
            )
            .child(dismiss);
        // The line keeps its height: a cut notice is read whole here.
        if !model.dialog_open {
            said = said.tooltip(text_tooltip(theme, vec![notice.text]));
        }
        return said.into_any_element();
    }
    if let Some(confirmation) = render_peer_confirmation(theme, model) {
        return div()
            .w_full()
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .child(confirmation)
            .into_any_element();
    }
    line(div().id("agent-view-peers-lead"))
        .child(
            div()
                .min_w(px(0.0))
                .truncate()
                .child("Agent sessions on the mthop bus of this computer."),
        )
        .into_any_element()
}

/// Why there is no session to list.
fn empty(theme: &TermothTheme, model: &AgentViewModel, actions: &AgentViewActions) -> Div {
    match model.mthop_bus {
        Some(MthopBusState::NotFound) => {
            let on_copy = Rc::clone(&actions.on_copy_mthop_command);
            note(theme, "No mthop bus found")
                .child(note_text(
                    theme,
                    "mthop is the local message bus between coding agents, installed separately.",
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(chrome_hairline(theme))
                                .bg(theme.colors.noite)
                                .font(mono_metric_font(theme).0)
                                .text_size(px(12.0))
                                .text_color(theme.colors.texto)
                                .child(MTHOP_INSTALL_COMMAND),
                        )
                        .child(
                            copy_command_button(
                                theme,
                                "agent-view-copy-mthop-cmd",
                                model.mthop_cmd_copied,
                            )
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                on_copy(window, cx);
                            }),
                        ),
                )
        }
        Some(MthopBusState::UnsupportedVersion { found, expected }) => {
            note(theme, "This mthop cannot be read").child(note_text(
                theme,
                format!(
                    "The installed mthop uses bus version {found}; this Termoth reads version \
                     {expected}. Update whichever is older."
                ),
            ))
        }
        Some(MthopBusState::Unreadable) => note(theme, "The mthop bus can't be read right now."),
        Some(MthopBusState::Ready) => note(theme, "No peers yet")
            .child(note_text(theme, "Agents appear here when they join mthop.")),
        None => note(theme, "No active mthop peers"),
    }
}

/// One group's card.
fn group_card(
    theme: &TermothTheme,
    label: &'static str,
    peers: &[&AgentPeerItem],
    model: &AgentViewModel,
    frame: &PeerListFrame<'_>,
    actions: &AgentViewActions,
) -> Div {
    let count = peers.len();
    card(theme)
        .overflow_hidden()
        .children(peers.iter().enumerate().map(|(index, peer)| {
            let mut row = render_peer_row(
                theme,
                (label, index, index + 1 == count),
                peer,
                model,
                frame.width,
                frame.text_system,
                actions,
            );
            if index > 0 {
                row = row.border_t_1().border_color(chrome_hairline(theme));
            }
            probed(row, peer, model, frame.scroll)
        }))
}

/// The captions and cards of the sessions the filter lets through.
fn groups(
    theme: &TermothTheme,
    model: &AgentViewModel,
    frame: &PeerListFrame<'_>,
    actions: &AgentViewActions,
) -> Vec<AnyElement> {
    let filter = effective_peer_filter(&model.peer_filter);
    let groups = group_peers(&model.peers, filter);
    let mut parts = Vec::new();
    for (key, title, peers) in [
        ("NEEDS ATTENTION", "Needs attention", &groups.attention),
        ("RUNNING", "Running", &groups.running),
    ] {
        if peers.is_empty() {
            continue;
        }
        let mut heading = caption(theme).child(caption_text(format!("{title} · {}", peers.len())));
        if key == "NEEDS ATTENTION" {
            heading = heading
                .text_color(theme.colors.cursor)
                .font(ui_font(FontWeight::SEMIBOLD, false));
        }
        parts.push(heading.into_any_element());
        parts.push(group_card(theme, key, peers, model, frame, actions).into_any_element());
    }

    if !groups.offline.is_empty() {
        let searching = !filter.trim().is_empty();
        let expanded = offline_group_shown(model.offline_expanded, filter);
        let chevron = if expanded { "▾" } else { "▸" };
        let mut label = format!("{chevron} Offline · {}", groups.offline.len());
        let pending = groups
            .offline
            .iter()
            .filter(|peer| peer.has_pending())
            .count();
        if !expanded && pending > 0 {
            label.push_str(&format!(" · {pending} pending"));
        }
        let mut toggle = caption_text(label).id("agent-view-offline-peers");
        if !searching {
            let on_toggle = Rc::clone(&actions.on_toggle_offline_peers);
            let hover_fg = theme.colors.papel;
            toggle = pressed(toggle, actions, move |window, cx| on_toggle(window, cx))
                .hover(move |s| s.text_color(hover_fg));
        }
        let mut heading = caption(theme).child(toggle);
        let closed = forgettable_shown_keys(&groups, expanded);
        if expanded && model.can_forget && !closed.is_empty() {
            // Not the session being opened.
            let opening = model.resuming;
            let matching = groups
                .offline
                .iter()
                .filter(|peer| {
                    peer.forgettable
                        && opening != Some(peer.key)
                        && model.forget_age.takes(peer.last_used_at_ms, model.now_ms)
                })
                .count();
            let label = model.forget_age.button_label(matching);
            let closed: Vec<u64> = closed
                .into_iter()
                .filter(|key| opening != Some(*key))
                .collect();
            let enabled = model.forgetting.is_none() && !closed.is_empty();
            heading = heading.child(forget_button(
                theme,
                "agent-view-forget-all".into(),
                label.into(),
                enabled.then_some(closed),
                &actions.on_ask_forget_closed,
                actions,
            ));
        }
        parts.push(heading.into_any_element());
        if expanded {
            parts.push(
                group_card(theme, "OFFLINE", &groups.offline, model, frame, actions)
                    .into_any_element(),
            );
        }
    }

    if groups.attention.is_empty() && groups.running.is_empty() && groups.offline.is_empty() {
        parts.push(note(theme, "No session matches").into_any_element());
    }
    parts
}

/// The page. Its filter is in the menu, or here when the menu is a rail of icons.
pub(super) fn peers(
    theme: &TermothTheme,
    model: &AgentViewModel,
    frame: &PeerListFrame<'_>,
    rail: bool,
    actions: &AgentViewActions,
) -> Vec<AnyElement> {
    let narrow = frame.width < NARROW_PX;
    let mut parts = vec![
        head(
            theme,
            "Peers",
            lead(theme, model, actions),
            page_acts(theme, model.quota_low, model.dialog_open, narrow, actions),
            frame.compact,
        )
        .into_any_element(),
    ];
    if let Some(report) = model
        .peer_report
        .as_ref()
        .filter(|report| !report.leaves_by_itself())
    {
        parts.push(render_peer_report(theme, model, report, actions).into_any_element());
    }

    let mut list = div()
        .relative()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(11.0))
        .child(model.peer_list_area.probe());
    if rail && !model.peers.is_empty() {
        let on_focus = Rc::clone(&actions.on_focus_peer_filter);
        let query: SharedString = model.peer_filter.clone();
        list = list.child(
            render_query_box(theme, &query, "Filter sessions…", model.peer_filter_focused)
                .w_full()
                .flex_shrink_0()
                .cursor_text()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_focus(window, cx);
                }),
        );
    }
    list = if model.peers.is_empty() {
        list.child(empty(theme, model, actions))
    } else {
        list.children(groups(theme, model, frame, actions))
    };
    parts.push(list.into_any_element());
    parts
}
