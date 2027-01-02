//! One mthop session: who it is, what it waits for, where a click goes and `Forget…`.

use std::rc::Rc;

use gpui::{
    Div, Font, FontWeight, Hsla, InteractiveElement, MouseButton, ParentElement, ScrollHandle,
    SharedString, Stateful, StatefulInteractiveElement, Styled, TextRun, WindowTextSystem, div, px,
};
use termoth_protocol::MthopPeerStatus;
use termoth_ui::{TermothTheme, ui_font};

use super::forget::{render_account_resume, render_forget};
use super::{
    AgentPeerItem, AgentViewActions, AgentViewModel, PeerLink, peer_action, resume_refusal_text,
};
use crate::chrome::asks_hub::{badge_chip, format_age};
use crate::chrome::steady_press::steady_press;
use crate::chrome::{
    TooltipLine, caption_font, chrome_hairline, mono_metric_font, srgb, text_tooltip, ui_label_font,
};

const fn peer_status_label(status: MthopPeerStatus) -> &'static str {
    match status {
        MthopPeerStatus::Online => "online",
        MthopPeerStatus::Listening => "listening",
        MthopPeerStatus::Limited => "limited",
        MthopPeerStatus::Offline => "offline",
    }
}

fn peer_status_dot_color(theme: &TermothTheme, status: MthopPeerStatus) -> Hsla {
    match status {
        MthopPeerStatus::Online | MthopPeerStatus::Listening => theme.colors.luz,
        MthopPeerStatus::Limited => theme.colors.cursor,
        MthopPeerStatus::Offline => theme.colors.apagado,
    }
}

/// The selected row also notes where it is, so that the arrow keys can keep it in view.
pub(super) fn probed(
    row: Stateful<Div>,
    peer: &AgentPeerItem,
    model: &AgentViewModel,
    scroll: &ScrollHandle,
) -> Stateful<Div> {
    let selected = model.peer_cursor == Some(peer.key) && peer.link != PeerLink::Unknown;
    row.children(selected.then(|| model.cursor_view.probe(scroll)))
}

/// What a peer row drops, in this order, so the name keeps its minimum width.
#[derive(Clone, Copy)]
struct PeerRowFit {
    age: bool,
    compact_badge: bool,
    status_word: bool,
}

/// Row items other than the name, each measured with the gap before it.
#[derive(Clone, Copy)]
struct PeerRowWidths {
    name: f32,
    word: f32,
    badge: f32,
    compact_badge: f32,
}

/// Width a peer name keeps (about 12 characters) before the items beside it give way.
const PEER_NAME_MIN_WIDTH_PX: f32 = 80.0;
/// The age column and the gap before it.
const PEER_AGE_WIDTH_PX: f32 = 42.0;
const PEER_AGE_COLUMN_PX: f32 = 30.0;
/// The status word's column; the gap before it is counted with it.
const PEER_WORD_COLUMN_PX: f32 = 58.0;
/// Room for the count badge beside the name, under which the age gives way.
const PEER_BADGE_ROOM_PX: f32 = 80.0;
/// The column that holds `Forget…`, kept on every row so that the others line up.
const PEER_END_COLUMN_PX: f32 = 80.0;
const PEER_COLUMN_GAP_PX: f32 = 12.0;

/// The age and the status word go by the width of the list alone, so that each stands at the
/// same x in every row.
fn fit_peer_row(room: f32, widths: PeerRowWidths) -> PeerRowFit {
    let columns = PEER_NAME_MIN_WIDTH_PX + widths.word;
    let age = columns + PEER_BADGE_ROOM_PX + PEER_AGE_WIDTH_PX <= room;
    let status_word = columns <= room;
    let mut left = room - widths.name.min(PEER_NAME_MIN_WIDTH_PX);
    if status_word {
        left -= widths.word;
    }
    if age {
        left -= PEER_AGE_WIDTH_PX;
    }
    PeerRowFit {
        age,
        compact_badge: widths.badge > left,
        status_word,
    }
}

/// A status dot, then the name with its role tag and badge over where a click goes, then the
/// status word, the last use and, `Forget…`. The name
/// has priority for the width: the tag and the unread count only show when they fit, and in a
/// narrow roster the age, the badge text and the status word give way. The tooltip has them all.
pub(super) fn render_peer_row(
    theme: &TermothTheme,
    // The group, the row's place in it and whether it is the last one.
    position: (&'static str, usize, bool),
    peer: &AgentPeerItem,
    model: &AgentViewModel,
    row_width: f32,
    text_system: &WindowTextSystem,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let now_ms = model.now_ms;
    let (label_font, _, _) = ui_label_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let word = peer_status_label(peer.status);
    let age = format_age(now_ms, peer.last_used_at_ms);
    // Real widths in the fonts the row draws with; GPUI caches the shaped lines.
    let text_width = |text: &SharedString, font: &Font, size: f32| {
        let run = TextRun {
            len: text.len(),
            font: font.clone(),
            color: theme.colors.texto,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = text_system.shape_line(text.clone(), px(size), &[run], None);
        f32::from(line.width).ceil()
    };
    // Chip padding, border and the gap before it.
    let chip_width =
        |text: &str| text_width(&SharedString::from(text.to_owned()), &metric_font, 10.5) + 20.0;

    let unanswerable = peer.unanswerable_label();
    // `(full, compact)` text of the pending badge.
    let pending_badge = if peer.needs_reply_count > 0 {
        let count = peer.needs_reply_count;
        Some((format!("{count} reply"), format!("↩{count}")))
    } else if peer.awaiting_reply_count > 0 && unanswerable.is_none() {
        let count = peer.awaiting_reply_count;
        Some((format!("{count} asked"), format!("?{count}")))
    } else {
        None
    };
    let widths = PeerRowWidths {
        name: text_width(&peer.name, &label_font, 13.5),
        word: PEER_WORD_COLUMN_PX + PEER_COLUMN_GAP_PX,
        badge: pending_badge
            .as_ref()
            .map_or(0.0, |(full, _)| chip_width(full)),
        compact_badge: pending_badge
            .as_ref()
            .map_or(0.0, |(_, compact)| chip_width(compact)),
    };
    // Card borders, row padding, the dot and its gap, and the column of `Forget…`.
    let end = if model.can_forget {
        PEER_END_COLUMN_PX + PEER_COLUMN_GAP_PX
    } else {
        0.0
    };
    let room = row_width - 52.0 - end;
    let fit = fit_peer_row(room, widths);

    let mut details: Vec<TooltipLine> = vec![peer.name.clone().into()];
    details.extend(peer.agent.clone().map(TooltipLine::from));
    for (count, what) in [
        (peer.needs_reply_count, "to reply"),
        (peer.pending_messages, "unread"),
    ] {
        if count > 0 {
            details.push(SharedString::from(format!("{count} {what}")).into());
        }
    }
    if let Some(label) = &unanswerable {
        details.push(SharedString::from(label.clone()).into());
    } else if peer.awaiting_reply_count > 0 {
        let count = peer.awaiting_reply_count;
        details.push(SharedString::from(format!("{count} asked, waiting")).into());
    }
    details.extend(peer.question_lines(now_ms));
    details.push(
        SharedString::from(match age.as_deref() {
            Some("now") => format!("{word} · used just now"),
            Some(age) => format!("{word} · used {age} ago"),
            None => word.to_owned(),
        })
        .into(),
    );

    // Gold only for what the person can act on.
    let badge = pending_badge.map(|(full, compact)| {
        let text = if fit.compact_badge { compact } else { full };
        (text, peer.needs_attention())
    });
    // What the full name and the items kept by `fit` leave for the tag and the unread count.
    let mut left = room - widths.name;
    left -= if fit.compact_badge {
        widths.compact_badge
    } else {
        widths.badge
    };
    if fit.status_word {
        left -= widths.word;
    }
    if fit.age {
        left -= PEER_AGE_WIDTH_PX;
    }
    // Between the name, the tag and the badge.
    left -= 16.0;
    let mut fits = |width: f32| {
        let fits = width <= left;
        if fits {
            left -= width;
        }
        fits
    };
    let tag = peer.agent.as_ref().filter(|tag| {
        let tag_lower = tag.trim().to_lowercase();
        !tag_lower.is_empty()
            && !peer.name.to_lowercase().starts_with(&tag_lower)
            && fits(chip_width(tag))
    });
    let badge = badge.or_else(|| {
        let text = format!("{} unread", peer.pending_messages);
        (peer.pending_messages > 0 && fits(chip_width(&text))).then_some((text, false))
    });

    let chip = |text: SharedString, bg: Hsla, border: Hsla, fg: Hsla| {
        badge_chip(theme, text, bg, border, fg)
    };
    let word_font = ui_font(FontWeight::NORMAL, false);
    // The age, in mono; the status word overrides the font.
    let meta = |text: SharedString, width: f32| {
        div()
            .w(px(width))
            .flex_shrink_0()
            .font(metric_font.clone())
            .text_size(px(11.0))
            .line_height(px(15.0))
            .text_color(theme.colors.apagado)
            .child(text)
    };

    let name_keep = widths.name.min(PEER_NAME_MIN_WIDTH_PX);

    let line = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .overflow_hidden()
        .child(
            div()
                .flex_shrink_1()
                .min_w(px(name_keep))
                .truncate()
                .font(label_font)
                .text_size(px(13.5))
                .line_height(px(18.0))
                .text_color(if peer.is_open() {
                    theme.colors.papel
                } else {
                    theme.colors.texto
                })
                .child(peer.name.clone()),
        )
        .children(tag.map(|tag| {
            chip(
                tag.clone(),
                theme.colors.noite,
                chrome_hairline(theme),
                theme.colors.apagado,
            )
        }))
        .children(badge.map(|(text, gold)| {
            let (bg, border, fg) = if gold {
                (
                    theme.colors.cursor.alpha(0.16),
                    theme.colors.cursor.alpha(0.42),
                    theme.colors.cursor,
                )
            } else {
                (
                    theme.colors.noite,
                    chrome_hairline(theme),
                    theme.colors.apagado,
                )
            };
            chip(SharedString::from(text), bg, border, fg)
        }));

    let word = fit.status_word.then(|| {
        meta(SharedString::from(word), PEER_WORD_COLUMN_PX)
            .font(word_font)
            .text_size(px(12.0))
    });
    // A list with no room for the age has the word beside the name, so that the lines under it
    // take the word's column too.
    let (word_beside_name, word) = if fit.age { (None, word) } else { (word, None) };
    let line = line.children(word_beside_name.map(|word| word.ml_auto()));

    let selected = model.peer_cursor == Some(peer.key) && peer.link != PeerLink::Unknown;
    let main = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .child(line)
        .children(unanswerable.map(|label| {
            let (cap_font, _, _) = caption_font(theme);
            div()
                .w_full()
                .truncate()
                .font(cap_font)
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(theme.colors.apagado)
                .child(SharedString::from(label))
        }))
        .children(render_peer_place(theme, peer, model))
        .children(render_account_resume(theme, peer, model, actions));
    let mut row = div()
        // By key, not position: a refresh that swaps rows between press and release must not
        // turn the click into another peer's.
        .id(if peer.key == 0 {
            // No key, no click: a daemon this old places no session.
            SharedString::from(format!("agent-view-peer-{}-{}", position.0, position.1))
        } else {
            SharedString::from(format!("agent-view-peer-{}", peer.key))
        })
        .relative()
        .w_full()
        .flex_shrink_0()
        .min_h(px(48.0))
        .pl(px(16.0))
        .pr(px(14.0))
        .py(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(PEER_COLUMN_GAP_PX))
        .overflow_hidden()
        .bg(if selected {
            theme.colors.grafite
        } else {
            theme.colors.carvao
        })
        .child(
            div()
                .w(px(8.0))
                .h(px(8.0))
                .flex_shrink_0()
                .rounded(theme.geometry.radius_pill)
                .bg(peer_status_dot_color(theme, peer.status)),
        )
        .child(main)
        .children(word)
        .children(fit.age.then(|| {
            meta(
                SharedString::from(age.unwrap_or_default()),
                PEER_AGE_COLUMN_PX,
            )
            .flex()
            .justify_end()
        }))
        .children(model.can_forget.then(|| {
            div()
                .w(px(PEER_END_COLUMN_PX))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .children(render_forget(theme, peer, model, actions))
        }))
        .children(selected.then(|| {
            // Drawn over the row, so that selecting moves nothing.
            rounded_ends(div(), position)
                .absolute()
                .inset_0()
                .border_1()
                .border_color(theme.colors.asa)
        }));
    row = rounded_ends(row, position);

    // Without the builder GPUI also drops a tooltip already up or about to show.
    if !model.dialog_open {
        row = row.tooltip(text_tooltip(theme, details));
    }

    if let Some(action) = peer_action(peer, model.resuming.is_some()) {
        let on_press = Rc::clone(&actions.on_press_peer);
        let on_click = Rc::clone(&actions.on_click_peer);
        let on_blur = Rc::clone(&actions.on_blur_composer);
        let hover_bg = srgb(0x23, 0x25, 0x28);
        row = row
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_blur(window, cx);
                on_press(action, window, cx);
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_click(action, window, cx);
            })
            // Also guards the row's `Forget…`, which has its own only without this one.
            .child(steady_press());
        if !selected {
            row = row.hover(move |s| s.bg(hover_bg));
        }
    }
    row
}

/// The card does not clip to its corners, so the first and last rows follow them.
fn rounded_ends<T: Styled>(mut element: T, (_, index, last): (&str, usize, bool)) -> T {
    if index == 0 {
        element = element.rounded_t(px(13.0));
    }
    if last {
        element = element.rounded_b(px(13.0));
    }
    element
}

/// The second line of a row: where a click goes, or why it goes nowhere. Every row of a daemon
/// that places peers has it. A row still grows or shrinks when a refresh adds or drops the
/// "no one online" line above this one.
fn render_peer_place(
    theme: &TermothTheme,
    peer: &AgentPeerItem,
    model: &AgentViewModel,
) -> Option<Div> {
    let (cap_font, _, _) = caption_font(theme);
    // The arrow stays when the title is cut.
    let (text, mark, color): (SharedString, Option<&str>, Hsla) = match &peer.link {
        PeerLink::Unknown => return None,
        PeerLink::InPane { title, .. } => (
            format!("Go to {title}").into(),
            Some("↵"),
            theme.colors.texto,
        ),
        PeerLink::NotHere => ("In a pane not open here".into(), None, theme.colors.apagado),
        PeerLink::Outside => ("Outside Termoth".into(), None, theme.colors.apagado),
        PeerLink::Closed => ("Closed".into(), None, theme.colors.apagado),
        PeerLink::Resumable if model.resuming == Some(peer.key) => {
            ("Opening…".into(), None, theme.colors.apagado)
        }
        // One resume at a time.
        PeerLink::Resumable if model.resuming.is_some() => {
            ("Resume in a new tab".into(), None, theme.colors.apagado)
        }
        PeerLink::Resumable => ("Resume in a new tab".into(), Some("↵"), theme.colors.texto),
        PeerLink::Unresumable(why) => (
            format!("Closed · {}", resume_refusal_text(*why)).into(),
            None,
            theme.colors.apagado,
        ),
    };
    Some(
        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .gap(px(4.0))
            .font(cap_font)
            .text_size(px(12.0))
            .line_height(px(16.0))
            .text_color(color)
            .child(div().min_w(px(0.0)).truncate().child(text))
            .children(mark.map(|mark| div().flex_shrink_0().child(mark))),
    )
}
