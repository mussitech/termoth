//! The timeline page: what hooks, approvals and sessions did, newest first.

use std::rc::Rc;

use gpui::{
    AnyElement, Div, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, px,
};
use termoth_protocol::{TimelineActor, TimelineDiffOrigin};
use termoth_ui::TermothTheme;

use super::widgets::{button, caption, caption_text, head, note, note_text, pressed};
use super::{AgentTimelineItem, AgentViewActions, AgentViewModel, NARROW_PX, plural_noun};
use crate::chrome::asks_hub::MAX_INSPECT_LINES;
use crate::chrome::segmented::{segment, segmented_track};
use crate::chrome::settings::format_hook_timing;
use crate::chrome::settings::row::card;
use crate::chrome::{caption_font, chrome_hairline, mono_metric_font, srgb, ui_body_font};

const fn actor_label(actor: TimelineActor) -> &'static str {
    match actor {
        TimelineActor::User => "user",
        TimelineActor::Claude => "claude",
        TimelineActor::Codex => "codex",
        TimelineActor::Agy => "agy",
        TimelineActor::Subagent => "subagent",
        TimelineActor::Hook => "hook",
        TimelineActor::System => "system",
    }
}

const fn diff_origin_label(origin: TimelineDiffOrigin) -> &'static str {
    match origin {
        TimelineDiffOrigin::ToolExact => "tool diff",
        TimelineDiffOrigin::WorktreeDelta => "worktree delta",
    }
}

fn timeline_rail_color(theme: &TermothTheme, item: &AgentTimelineItem) -> Hsla {
    let lower = item.kind.to_ascii_lowercase();
    if lower.contains("err")
        || lower.contains("fail")
        || lower.contains("den")
        || lower.contains("stuck")
        || lower.contains("timeout")
    {
        return theme.colors.erro;
    }
    if lower.contains("approv") || lower.contains("ask") || lower.contains("permission") {
        return theme.colors.cursor;
    }
    if matches!(item.actor, TimelineActor::Hook) || lower.contains("hook") {
        return theme.colors.asa;
    }
    if item.diff_origin.is_some()
        || lower.contains("tool")
        || lower.contains("exec")
        || lower.contains("cmd")
        || matches!(
            item.actor,
            TimelineActor::Claude
                | TimelineActor::Codex
                | TimelineActor::Agy
                | TimelineActor::Subagent
        )
    {
        return theme.colors.luz;
    }
    theme.colors.linha
}

/// The two ways to look at the timeline: every pane, or one.
fn filter_segments(
    theme: &TermothTheme,
    model: &AgentViewModel,
    narrow: bool,
    actions: &AgentViewActions,
) -> Div {
    let filtered = model.timeline_filter_pane.is_some();
    let on_all = Rc::clone(&actions.on_set_timeline_filter);
    let all = pressed(
        segment(
            theme,
            "agent-view-filter-all",
            if narrow { "All" } else { "All panes" },
            !filtered,
        ),
        actions,
        move |window, cx| on_all(None, window, cx),
    );
    let second: SharedString = match model.timeline_filter_label.as_ref() {
        Some(label) => label.clone(),
        None if narrow => "Pane".into(),
        None => "Focused pane".into(),
    };
    let mut focused = segment(theme, "agent-view-filter-pane", "", filtered)
        .max_w(px(if narrow { 72.0 } else { 128.0 }))
        .child(div().min_w(px(0.0)).truncate().child(second));
    if !filtered {
        match model.focused_pane_id {
            Some(pane_id) => {
                let on_filter = Rc::clone(&actions.on_set_timeline_filter);
                focused = pressed(focused, actions, move |window, cx| {
                    on_filter(Some(pane_id), window, cx);
                });
            }
            None => focused = focused.text_color(theme.colors.apagado.alpha(0.45)),
        }
    }
    segmented_track(theme, false).child(all).child(focused)
}

/// The number of events, blank while their list is on its way.
pub(super) fn events_label(model: &AgentViewModel) -> SharedString {
    if !model.timeline_settled {
        return SharedString::default();
    }
    let events = model.timeline.len();
    SharedString::from(format!(
        "{events} {}",
        plural_noun(events, "event", "events")
    ))
}

/// What an empty list is called: `none` only once it is known to be so.
pub(super) fn empty_title(model: &AgentViewModel, none: &'static str) -> &'static str {
    if model.timeline_settled {
        none
    } else {
        "Loading activity"
    }
}

/// The page, `width` wide: the events of every pane or of one, newest first.
pub(super) fn activity(
    theme: &TermothTheme,
    model: &AgentViewModel,
    (width, compact): (f32, bool),
    actions: &AgentViewActions,
) -> Vec<AnyElement> {
    let narrow = width < NARROW_PX;
    let segments = filter_segments(theme, model, narrow, actions);
    let mut parts = vec![
        head(
            theme,
            "Activity",
            "Hooks, approvals and session events, newest first.",
            vec![segments.into_any_element()],
            compact,
        )
        .into_any_element(),
        caption(theme)
            .child(caption_text("Timeline"))
            .child(events_label(model))
            .into_any_element(),
    ];

    if model.timeline.is_empty() {
        let title = empty_title(model, "No agent activity recorded yet");
        let mut empty = note(theme, title).child(note_text(
            theme,
            "Hook executions, approvals, and session events stream here automatically.",
        ));
        if model.timeline_filter_pane.is_some() {
            let on_clear = Rc::clone(&actions.on_set_timeline_filter);
            empty = empty.child(
                pressed(
                    button(theme, "agent-view-clear-empty-filter"),
                    actions,
                    move |window, cx| on_clear(None, window, cx),
                )
                .mt(px(4.0))
                .child("Show all panes"),
            );
        }
        parts.push(empty.into_any_element());
        return parts;
    }

    parts.push(timeline_card(theme, model, true, actions).into_any_element());
    parts
}

/// The events held in `model`, in one card; `jumps` puts the way to each one's terminal on it.
pub(super) fn timeline_card(
    theme: &TermothTheme,
    model: &AgentViewModel,
    jumps: bool,
    actions: &AgentViewActions,
) -> Div {
    let (body_font, _, _) = ui_body_font(theme);
    let (cap_font, _, _) = caption_font(theme);
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);

    let row_hover_bg = srgb(0x23, 0x25, 0x28);
    let ghost_hover_bg = theme.colors.papel.alpha(0.10);
    let ghost_hover_fg = theme.colors.papel;

    let mut section = card(theme).overflow_hidden();
    for (idx, item) in model.timeline.iter().enumerate() {
        let rail_color = timeline_rail_color(theme, item);
        let row_key = if item.event_id.is_empty() {
            format!("anon-{}-{idx}", item.timestamp_ms)
        } else {
            format!("id-{}-{idx}", item.event_id)
        };
        let expandable = !item.event_id.is_empty() && !item.detail.trim().is_empty();

        let mut left_meta = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .overflow_hidden()
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(theme.geometry.radius_compact)
                    .bg(theme.colors.carvao)
                    .border_1()
                    .border_color(chrome_hairline(theme))
                    .font(metric_font.clone())
                    .text_size(px(10.0))
                    .line_height(px(13.0))
                    .text_color(rail_color)
                    .child(actor_label(item.actor)),
            );

        if !item.kind.trim().is_empty() {
            left_meta = left_meta.child(
                div()
                    .max_w(px(110.0))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(theme.geometry.radius_compact)
                    .bg(theme.colors.noite)
                    .border_1()
                    .border_color(chrome_hairline(theme))
                    .font(metric_font.clone())
                    .text_size(px(10.0))
                    .line_height(px(13.0))
                    .text_color(theme.colors.apagado)
                    .child(div().min_w(px(0.0)).truncate().child(item.kind.clone())),
            );
        }

        if let Some(origin) = item.diff_origin {
            left_meta = left_meta.child(
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(theme.geometry.radius_compact)
                    .bg(theme.colors.asa.alpha(0.14))
                    .border_1()
                    .border_color(theme.colors.asa.alpha(0.36))
                    .font(metric_font.clone())
                    .text_size(px(10.0))
                    .line_height(px(13.0))
                    .text_color(theme.colors.luz)
                    .child(diff_origin_label(origin)),
            );
        }

        left_meta = left_meta.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .font(body_font.clone())
                .text_size(px(12.5))
                .line_height(px(17.0))
                .text_color(theme.colors.texto)
                .child(if item.summary.is_empty() {
                    SharedString::from("(no summary)")
                } else {
                    item.summary.clone()
                }),
        );

        let mut right_meta = div()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0));

        if let Some(pane_id) = item.pane_id.filter(|_| jumps) {
            let pane_label = item
                .pane_label
                .clone()
                .unwrap_or_else(|| SharedString::from(format!("{pane_id}")));
            let on_jump = Rc::clone(&actions.on_jump_to_pane);
            let on_blur_jump = Rc::clone(&actions.on_blur_composer);
            right_meta = right_meta.child(
                div()
                    .id(SharedString::from(format!("agent-view-tl-jump-{row_key}")))
                    .max_w(px(110.0))
                    .h(px(19.0))
                    .px(px(6.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .rounded(theme.geometry.radius_compact)
                    .bg(theme.colors.carvao)
                    .border_1()
                    .border_color(chrome_hairline(theme))
                    .font(cap_font.clone())
                    .text_size(px(10.5))
                    .line_height(px(13.0))
                    .text_color(theme.colors.texto)
                    .cursor_pointer()
                    .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        on_blur_jump(window, cx);
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_jump(pane_id, window, cx);
                    })
                    .child(div().truncate().child(pane_label)),
            );
        }

        right_meta = right_meta.child(
            div()
                .flex_shrink_0()
                .font(metric_font.clone())
                .text_size(px(10.5))
                .line_height(px(14.0))
                .text_color(theme.colors.apagado)
                .child(format_hook_timing(item.timestamp_ms, None)),
        );

        let mut row_body = div()
            .flex_1()
            .min_w(px(0.0))
            .pl(px(10.0))
            .pr(px(6.0))
            .py(px(6.0))
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(left_meta)
                    .child(right_meta),
            );

        if item.expanded && !item.detail.trim().is_empty() {
            let on_blur_detail = Rc::clone(&actions.on_blur_composer);
            let mut detail_box = div()
                .id(SharedString::from(format!(
                    "agent-view-tl-detail-{row_key}"
                )))
                .w_full()
                .flex_shrink_0()
                .max_h(px(140.0))
                .overflow_y_scroll()
                .p(px(8.0))
                .rounded(px(5.0))
                .bg(theme.colors.carvao)
                .border_1()
                .border_color(chrome_hairline(theme))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_blur_detail(window, cx);
                });

            let total_lines = item.detail.split('\n').count();
            for line in item.detail.split('\n').take(MAX_INSPECT_LINES) {
                detail_box = detail_box.child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_shrink_0()
                        .font(metric_font.clone())
                        .text_size(metric_size)
                        .line_height(metric_lh)
                        .text_color(theme.colors.texto)
                        .child(SharedString::from(if line.is_empty() {
                            " ".to_owned()
                        } else {
                            line.to_owned()
                        })),
                );
            }

            if total_lines > MAX_INSPECT_LINES {
                detail_box = detail_box.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .mt(px(2.0))
                        .px(px(6.0))
                        .py(px(4.0))
                        .rounded(px(4.0))
                        .bg(theme.colors.cursor.alpha(0.10))
                        .border_1()
                        .border_color(theme.colors.cursor.alpha(0.32))
                        .font(cap_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme.colors.cursor)
                        .child(SharedString::from(format!(
                            "Showing {MAX_INSPECT_LINES} of {total_lines} lines"
                        ))),
                );
            }

            row_body = row_body.child(detail_box);
        }

        // Flat `2px` left vertical rail (editorial stream separation, zero heavy boxed cards).
        let mut row = div()
            .id(SharedString::from(format!("agent-view-tl-row-{row_key}")))
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .child(
                div()
                    .w(px(2.0))
                    .my(px(7.0))
                    .ml(px(3.0))
                    .flex_shrink_0()
                    .rounded(theme.geometry.radius_pill)
                    .bg(rail_color),
            )
            .child(row_body);
        if idx > 0 {
            row = row.border_t_1().border_color(chrome_hairline(theme));
        } else {
            row = row.rounded_t(px(13.0));
        }
        // The card does not clip to its corners.
        if idx + 1 == model.timeline.len() {
            row = row.rounded_b(px(13.0));
        }

        if expandable {
            let event_id = item.event_id.clone();
            let on_toggle = Rc::clone(&actions.on_toggle_timeline_event);
            let on_blur_row = Rc::clone(&actions.on_blur_composer);
            row = row
                .cursor_pointer()
                .hover(move |s| s.bg(row_hover_bg))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_blur_row(window, cx);
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_toggle(event_id.clone(), window, cx);
                });
        }

        section = section.child(row);
    }

    section
}
