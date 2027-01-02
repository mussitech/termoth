//! Under the rows of `Agents & approvals`: how to set up a hook, and what the hooks sent.

use std::fmt;
use std::rc::Rc;

use gpui::{
    AnyElement, Div, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, div, px,
};
use termoth_ui::{TermothTheme, mono_font, ui_font};

use super::row::card;
use super::{SettingsActions, SettingsScreenModel};
use crate::chrome::hook_inspector::HOOK_INSPECTOR_KEY;
use crate::chrome::{
    caption_font, chrome_hairline, copy_command_button, format_secondary_shift_shortcut,
    keycap_badge, mono_metric_font, overlay_hairline, ui_body_font, ui_label_font,
};

/// The command shown and copied to set a hook up.
pub const TERMOTH_HOOK_SETUP_COMMAND: &str =
    "termoth-hook --agent claude --event PermissionRequest";

/// Pre-sanitized persisted hook event row.
///
/// Free-text fields are omitted from [`fmt::Debug`] (printing byte lengths only) so structured
/// logs never leak hook payloads or agent tags.
#[derive(Clone, PartialEq, Eq)]
pub struct SettingsHookEventItem {
    pub hook_event_id: u64,
    pub agent_kind: SharedString,
    pub hook_name: SharedString,
    pub detail: SharedString,
    pub outcome: Option<SharedString>,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub created_at_ms: u64,
}

impl fmt::Debug for SettingsHookEventItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsHookEventItem")
            .field("hook_event_id", &self.hook_event_id)
            .field("agent_kind_len", &self.agent_kind.len())
            .field("hook_name_len", &self.hook_name.len())
            .field("detail_len", &self.detail.len())
            .field("outcome_len", &self.outcome.as_deref().map(str::len))
            .field("exit_code", &self.exit_code)
            .field("duration_ms", &self.duration_ms)
            .field("created_at_ms", &self.created_at_ms)
            .finish()
    }
}

/// Formats a Unix millisecond timestamp as `HH:MM:SS UTC` paired with an optional compact duration
/// readout (`tabular-nums`) without panicking on any `u64` value.
#[must_use]
pub fn format_hook_timing(created_at_ms: u64, duration_ms: Option<u64>) -> SharedString {
    let total_secs = created_at_ms / 1_000;
    let secs_in_day = total_secs % 86_400;
    let hours = secs_in_day / 3_600;
    let mins = (secs_in_day % 3_600) / 60;
    let secs = secs_in_day % 60;
    let clock = format!("{hours:02}:{mins:02}:{secs:02} UTC");
    match duration_ms {
        Some(ms) if ms >= 1_000 => {
            let whole = ms / 1_000;
            let tenths = (ms % 1_000) / 100;
            SharedString::from(format!("{clock} · {whole}.{tenths}s"))
        }
        Some(ms) => SharedString::from(format!("{clock} · {ms}ms")),
        None => SharedString::from(clock),
    }
}

fn hook_outcome_chip(
    theme: &TermothTheme,
    outcome: Option<&SharedString>,
    exit_code: Option<i32>,
) -> Option<(SharedString, Hsla, Hsla)> {
    if let Some(out) = outcome.filter(|s| !s.trim().is_empty()) {
        let lower = out.to_ascii_lowercase();
        let accent = if lower.contains("approv") || lower.contains("allow") || lower == "ok" {
            theme.colors.luz
        } else if lower.contains("den") || lower.contains("err") || lower.contains("fail") {
            theme.colors.erro
        } else if lower.contains("timed_out") || lower.contains("supersed") {
            theme.colors.cursor
        } else {
            theme.colors.apagado
        };
        return Some((out.clone(), accent.alpha(0.14), accent));
    }
    if let Some(code) = exit_code {
        let accent = if code == 0 {
            theme.colors.luz
        } else {
            theme.colors.erro
        };
        return Some((
            SharedString::from(format!("exit {code}")),
            accent.alpha(0.14),
            accent,
        ));
    }
    None
}

fn setup_card(theme: &TermothTheme, model: &SettingsScreenModel, actions: &SettingsActions) -> Div {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (body_font, _, _) = ui_body_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let on_copy = Rc::clone(&actions.on_copy_hook_command);
    card(theme)
        .p(px(12.0))
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .font(label_font)
                        .text_size(label_size)
                        .line_height(label_lh)
                        .text_color(theme.colors.papel)
                        .child("Agent hooks"),
                )
                .child(
                    div()
                        .font(body_font)
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme.colors.apagado)
                        .child(
                            "Send your agent's permission requests and notices to Termoth, \
                             on this computer only.",
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .h(px(28.0))
                        .px(px(8.0))
                        .flex()
                        .items_center()
                        .rounded(px(6.0))
                        .bg(theme.colors.noite)
                        .border_1()
                        .border_color(chrome_hairline(theme))
                        .font(metric_font)
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .text_color(theme.colors.texto)
                        // The ellipsis needs a box of the text's own inside the flex one.
                        .child(div().w_full().truncate().child(TERMOTH_HOOK_SETUP_COMMAND)),
                )
                .child(
                    copy_command_button(theme, "settings-copy-hook-cmd", model.hook_cmd_copied)
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_copy(window, cx);
                        }),
                ),
        )
}

fn stream_button(theme: &TermothTheme, id: &'static str) -> Stateful<Div> {
    let (cap_font, cap_size, _) = caption_font(theme);
    let hover_bg = theme.colors.papel.alpha(0.10);
    let hover_fg = theme.colors.papel;
    div()
        .id(id)
        .h(px(22.0))
        .px(px(8.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(5.0))
        .bg(theme.colors.carvao)
        .border_1()
        .border_color(overlay_hairline(theme))
        .font(cap_font)
        .text_size(cap_size)
        .text_color(theme.colors.texto)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
}

fn stream_header(
    theme: &TermothTheme,
    model: &SettingsScreenModel,
    actions: &SettingsActions,
) -> Div {
    let (_, cap_size, cap_lh) = caption_font(theme);
    let cap_tabular_font = ui_font(
        TermothTheme::resolve_font_weight(theme.source.typography.caption.weight),
        true,
    );
    let on_refresh = Rc::clone(&actions.on_refresh_hooks);
    let on_open_inspector = Rc::clone(&actions.on_open_inspector);
    div()
        .w_full()
        .flex_shrink_0()
        .px(px(2.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(
            div()
                .font(cap_tabular_font)
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.apagado)
                .child(SharedString::from(format!(
                    "RECENT HOOK EVENTS ({})",
                    model.hook_events.len()
                ))),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    stream_button(theme, "settings-open-hook-inspector")
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_open_inspector(window, cx);
                        })
                        .child("Open hook inspector")
                        .child(keycap_badge(
                            theme,
                            format_secondary_shift_shortcut(HOOK_INSPECTOR_KEY),
                        )),
                )
                .child(
                    stream_button(theme, "settings-refresh-hooks")
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_refresh(window, cx);
                        })
                        .child(
                            div()
                                .font(mono_font(FontWeight::NORMAL))
                                .text_size(px(10.0))
                                .child("\u{f021}"),
                        )
                        .child("Refresh"),
                ),
        )
}

fn no_events(theme: &TermothTheme) -> Div {
    let (label_font, _, _) = ui_label_font(theme);
    let (body_font, _, _) = ui_body_font(theme);
    card(theme)
        .py(px(28.0))
        .px(theme.geometry.spacing_md)
        .items_center()
        .gap(px(4.0))
        .child(
            div()
                .font(label_font)
                .text_size(px(12.5))
                .line_height(px(18.0))
                .text_color(theme.colors.texto)
                .child("No hook events recorded yet"),
        )
        .child(
            div()
                .font(body_font)
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(theme.colors.apagado)
                .text_center()
                .child(
                    "Events from agent hooks that run termoth-hook show up here, with secrets \
                     hidden.",
                ),
        )
}

fn event_row(theme: &TermothTheme, ev: &SettingsHookEventItem) -> Stateful<Div> {
    let (label_font, _, _) = ui_label_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let chip = || {
        div()
            .flex_shrink_0()
            .px(px(5.0))
            .py(px(1.0))
            .rounded(theme.geometry.radius_compact)
            .font(metric_font.clone())
            .text_size(px(10.5))
            .line_height(px(14.0))
    };
    let mut top_left = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .overflow_hidden()
        .child(
            chip()
                .bg(theme.colors.noite)
                .border_1()
                .border_color(chrome_hairline(theme))
                .text_color(theme.colors.texto)
                .child(ev.agent_kind.clone()),
        )
        .child(
            div()
                .truncate()
                .font(label_font)
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(theme.colors.papel)
                .child(ev.hook_name.clone()),
        );
    if let Some((text, bg, fg)) = hook_outcome_chip(theme, ev.outcome.as_ref(), ev.exit_code) {
        top_left = top_left.child(chip().bg(bg).text_color(fg).child(text));
    }

    let mut row = div()
        .id(SharedString::from(format!(
            "settings-hook-ev-{}",
            ev.hook_event_id
        )))
        .w_full()
        .px(px(10.0))
        .py(px(7.0))
        .flex_shrink_0()
        .rounded(px(7.0))
        .bg(theme.colors.carvao)
        .border_1()
        .border_color(chrome_hairline(theme))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(top_left)
                .child(
                    div()
                        .flex_shrink_0()
                        .font(metric_font.clone())
                        .text_size(px(11.0))
                        .line_height(px(14.0))
                        .text_color(theme.colors.apagado)
                        .child(format_hook_timing(ev.created_at_ms, ev.duration_ms)),
                ),
        );
    if !ev.detail.is_empty() {
        row = row.child(
            div()
                .w_full()
                .truncate()
                .font(metric_font)
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(theme.colors.apagado)
                .child(ev.detail.clone()),
        );
    }
    row
}

pub(super) fn blocks(
    theme: &TermothTheme,
    model: &SettingsScreenModel,
    actions: &SettingsActions,
) -> Vec<AnyElement> {
    let mut blocks = vec![
        setup_card(theme, model, actions).into_any_element(),
        stream_header(theme, model, actions).into_any_element(),
    ];
    if model.hook_events.is_empty() {
        blocks.push(no_events(theme).into_any_element());
    }
    blocks.extend(
        model
            .hook_events
            .iter()
            .map(|event| event_row(theme, event).into_any_element()),
    );
    blocks
}
