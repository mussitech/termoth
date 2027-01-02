use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, InteractiveElement, IntoElement, MouseButton,
    ParentElement, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, div,
    ease_out_quint, px,
};
use termoth_ui::{MAX_PASTE_BYTES, TermothTheme};

use crate::chrome::hook_inspector::HOOK_INSPECTOR_KEY;
use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, UiAction, UiCallback, bounded_utf8_prefix, chrome_hairline,
    format_primary_alt_shortcut, format_primary_shortcut, format_secondary_shift_shortcut,
    format_split_down_shortcut, format_text_size_shortcut, is_disallowed_ui_char, keycap_badge,
    overlay_hairline, ui_body_font, ui_label_font,
};

/// Maximum number of characters accepted in the command palette search query.
pub const MAX_PALETTE_QUERY_CHARS: usize = DEFAULT_MAX_DISPLAY_CHARS;

/// Executable workspace commands surfaced in the Command Palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaletteCommand {
    QuickTerminal,
    NewTab,
    NewWorkspace,
    RenameWorkspace,
    RenameTab,
    RenamePane,
    TogglePinTab,
    CycleWorkspaceColor,
    SplitRight,
    SplitDown,
    TogglePaneZoom,
    ClosePane,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    ToggleSidebar,
    ToggleSystemMonitor,
    NextWaitingTab,
    PendingAsksHub,
    HookInspector,
    ToggleAgentView,
    SettingsAndTools,
    RefreshControlPlane,
    FindInTerminal,
    RestartShell,
    RestartDaemon,
    About,
    ResumeHere,
    ResumeAll,
    DismissResume,
    BiggerText,
    SmallerText,
    DefaultTextSize,
    SelectAll,
    ClearTerminal,
    NextTab,
    PreviousTab,
    LastTab,
    ShowNotices,
}

/// Complete ordered catalog of palette commands.
pub const ALL_PALETTE_COMMANDS: [PaletteCommand; 40] = [
    PaletteCommand::QuickTerminal,
    PaletteCommand::NewTab,
    PaletteCommand::NewWorkspace,
    PaletteCommand::RenameWorkspace,
    PaletteCommand::RenameTab,
    PaletteCommand::RenamePane,
    PaletteCommand::TogglePinTab,
    PaletteCommand::CycleWorkspaceColor,
    PaletteCommand::SplitRight,
    PaletteCommand::SplitDown,
    PaletteCommand::TogglePaneZoom,
    PaletteCommand::ClosePane,
    PaletteCommand::FocusLeft,
    PaletteCommand::FocusRight,
    PaletteCommand::FocusUp,
    PaletteCommand::FocusDown,
    PaletteCommand::ToggleSidebar,
    PaletteCommand::ToggleSystemMonitor,
    PaletteCommand::NextWaitingTab,
    PaletteCommand::PendingAsksHub,
    PaletteCommand::HookInspector,
    PaletteCommand::ToggleAgentView,
    PaletteCommand::SettingsAndTools,
    PaletteCommand::RefreshControlPlane,
    PaletteCommand::FindInTerminal,
    PaletteCommand::RestartShell,
    PaletteCommand::RestartDaemon,
    PaletteCommand::About,
    PaletteCommand::ResumeHere,
    PaletteCommand::ResumeAll,
    PaletteCommand::DismissResume,
    PaletteCommand::BiggerText,
    PaletteCommand::SmallerText,
    PaletteCommand::DefaultTextSize,
    PaletteCommand::SelectAll,
    PaletteCommand::ClearTerminal,
    PaletteCommand::NextTab,
    PaletteCommand::PreviousTab,
    PaletteCommand::LastTab,
    PaletteCommand::ShowNotices,
];

impl PaletteCommand {
    /// Display title shown inside the command palette list.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::QuickTerminal => "Quick Terminal (Last Active)",
            Self::NewTab => "New Tab",
            Self::NewWorkspace => "New Workspace",
            Self::RenameWorkspace => "Rename Workspace",
            Self::RenameTab => "Rename Tab",
            Self::RenamePane => "Rename Pane",
            Self::TogglePinTab => "Pin / Unpin Tab",
            Self::CycleWorkspaceColor => "Cycle Workspace Color",
            Self::SplitRight => "Split Right",
            Self::SplitDown => "Split Down",
            Self::TogglePaneZoom => "Toggle Pane Zoom",
            Self::ClosePane => "Close Pane",
            Self::FocusLeft => "Focus Left",
            Self::FocusRight => "Focus Right",
            Self::FocusUp => "Focus Up",
            Self::FocusDown => "Focus Down",
            Self::ToggleSidebar => "Toggle Sidebar",
            Self::ToggleSystemMonitor => "Toggle System Monitor",
            Self::NextWaitingTab => "Go to Next Waiting Tab",
            Self::PendingAsksHub => "Pending Asks Hub",
            Self::HookInspector => "Hook Inspector",
            Self::ToggleAgentView => "Toggle Agent View",
            Self::SettingsAndTools => "Settings",
            Self::RefreshControlPlane => "Refresh Control Plane",
            Self::FindInTerminal => "Find in Terminal",
            Self::RestartShell => "Restart Shell",
            Self::RestartDaemon => "Restart Daemon…",
            Self::About => "About Termoth",
            Self::ResumeHere => "Resume Session Here",
            Self::ResumeAll => "Resume All Sessions",
            Self::DismissResume => "Dismiss Session Offer",
            Self::BiggerText => "Bigger Terminal Text",
            Self::SmallerText => "Smaller Terminal Text",
            Self::DefaultTextSize => "Default Terminal Text Size",
            Self::SelectAll => "Select All",
            Self::ClearTerminal => "Clear Terminal",
            Self::NextTab => "Next Tab",
            Self::PreviousTab => "Previous Tab",
            Self::LastTab => "Last Tab",
            Self::ShowNotices => "Show Notices",
        }
    }

    /// Subtle category tag for quick scanning and fuzzy filtering.
    #[must_use]
    pub const fn category(self) -> &'static str {
        match self {
            Self::QuickTerminal
            | Self::NewTab
            | Self::NewWorkspace
            | Self::RenameWorkspace
            | Self::RenameTab
            | Self::TogglePinTab
            | Self::CycleWorkspaceColor
            | Self::ClosePane
            | Self::NextTab
            | Self::PreviousTab
            | Self::LastTab => "Workspace",
            Self::RenamePane
            | Self::SplitRight
            | Self::SplitDown
            | Self::TogglePaneZoom
            | Self::FocusLeft
            | Self::FocusRight
            | Self::FocusUp
            | Self::FocusDown => "Panes",
            Self::ToggleSidebar
            | Self::ToggleSystemMonitor
            | Self::SettingsAndTools
            | Self::ShowNotices
            | Self::About
            | Self::BiggerText
            | Self::SmallerText
            | Self::DefaultTextSize => "View",
            Self::NextWaitingTab
            | Self::PendingAsksHub
            | Self::HookInspector
            | Self::ToggleAgentView
            | Self::RefreshControlPlane
            | Self::RestartDaemon => "Control Plane",
            Self::FindInTerminal
            | Self::RestartShell
            | Self::ResumeHere
            | Self::ResumeAll
            | Self::DismissResume
            | Self::SelectAll
            | Self::ClearTerminal => "Terminal",
        }
    }

    /// Optional platform-formatted keyboard shortcut badge (`tabular-nums`).
    #[must_use]
    pub fn shortcut(self) -> Option<SharedString> {
        match self {
            Self::QuickTerminal => Some(format_primary_shortcut("N")),
            Self::NewTab => Some(format_primary_shortcut("T")),
            Self::NewWorkspace => Some(format_secondary_shift_shortcut("N")),
            Self::SplitRight => Some(format_primary_shortcut("D")),
            Self::SplitDown => Some(format_split_down_shortcut()),
            Self::TogglePaneZoom => Some(format_secondary_shift_shortcut("Z")),
            Self::ClosePane => Some(format_primary_shortcut("W")),
            Self::FocusLeft => Some(format_primary_alt_shortcut("←")),
            Self::FocusRight => Some(format_primary_alt_shortcut("→")),
            Self::FocusUp => Some(format_primary_alt_shortcut("↑")),
            Self::FocusDown => Some(format_primary_alt_shortcut("↓")),
            Self::ToggleSidebar => Some(format_primary_shortcut("B")),
            Self::ToggleSystemMonitor => Some(format_secondary_shift_shortcut("M")),
            Self::NextWaitingTab => Some(format_secondary_shift_shortcut("U")),
            Self::PendingAsksHub => Some(format_primary_shortcut("J")),
            Self::HookInspector => Some(format_secondary_shift_shortcut(HOOK_INSPECTOR_KEY)),
            Self::ToggleAgentView => Some(format_secondary_shift_shortcut("V")),
            Self::SettingsAndTools => Some(format_primary_shortcut(",")),
            Self::FindInTerminal => Some(format_primary_shortcut("F")),
            Self::RestartShell => Some(format_secondary_shift_shortcut("R")),
            Self::BiggerText => Some(format_text_size_shortcut("+")),
            Self::SmallerText => Some(format_text_size_shortcut("-")),
            Self::DefaultTextSize => Some(format_text_size_shortcut("0")),
            Self::SelectAll => Some(format_primary_shortcut("A")),
            Self::ClearTerminal => Some(format_primary_shortcut("K")),
            Self::NextTab => Some("Ctrl+Tab".into()),
            Self::PreviousTab => Some("Ctrl+Shift+Tab".into()),
            Self::LastTab => Some(format_primary_shortcut("9")),
            Self::RenameWorkspace
            | Self::RenameTab
            | Self::RenamePane
            | Self::TogglePinTab
            | Self::CycleWorkspaceColor
            | Self::RefreshControlPlane
            | Self::RestartDaemon
            | Self::About
            | Self::ShowNotices
            | Self::ResumeHere
            | Self::ResumeAll
            | Self::DismissResume => None,
        }
    }
}

/// Interactive state for the Command Palette modal.
///
/// The raw search `query` text is omitted from [`std::fmt::Debug`] (printing byte length only)
/// so structured logs never leak typed commands or pasted snippets.
#[derive(Clone, Default)]
pub struct PaletteState {
    pub open: bool,
    pub open_generation: u64,
    pub query: String,
    pub selected_index: usize,
    pub scroll_handle: ScrollHandle,
    /// Lists [`PaletteCommand::RestartDaemon`], only while the daemon version notice shows.
    pub offer_daemon_restart: bool,
    /// Lists the commands of the focused terminal's session to resume, while it has one.
    pub offer_resume_here: bool,
    pub offer_dismiss_resume: bool,
    pub offer_resume_all: bool,
}

impl std::fmt::Debug for PaletteState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaletteState")
            .field("open", &self.open)
            .field("open_generation", &self.open_generation)
            .field("query_len", &self.query.len())
            .field("selected_index", &self.selected_index)
            .finish_non_exhaustive()
    }
}

impl PaletteState {
    /// Opens the palette with a cleared query and first command highlighted.
    pub fn open_fresh(&mut self) {
        self.open = true;
        self.open_generation = self.open_generation.wrapping_add(1);
        self.query.clear();
        self.selected_index = 0;
        self.scroll_handle.scroll_to_item(0);
    }

    /// Closes the palette and clears the transient search query.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected_index = 0;
    }

    /// Toggles palette open/closed state.
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open_fresh();
        }
    }

    /// Appends filtered text (capped at [`MAX_PALETTE_QUERY_CHARS`]) to the filter query and
    /// resets selection to the top match.
    pub fn push_str(&mut self, text: &str) {
        let bounded = bounded_utf8_prefix(text, MAX_PASTE_BYTES);
        let mut current_chars = self.query.chars().count();
        let mut appended = false;
        for ch in bounded.chars() {
            if current_chars >= MAX_PALETTE_QUERY_CHARS {
                break;
            }
            if is_disallowed_ui_char(ch) {
                continue;
            }
            self.query.push(ch);
            current_chars += 1;
            appended = true;
        }
        if !appended {
            return;
        }
        self.selected_index = 0;
        self.scroll_handle.scroll_to_item(0);
    }

    /// Removes the trailing character from the filter query.
    pub fn pop_char(&mut self) {
        self.query.pop();
        self.selected_index = 0;
        self.scroll_handle.scroll_to_item(0);
    }

    /// Returns commands matching the current query (case-insensitive substring or ordered words).
    #[must_use]
    pub fn filtered_commands(&self) -> Vec<PaletteCommand> {
        let mut commands = filter_commands(&self.query);
        commands.retain(|cmd| match cmd {
            PaletteCommand::RestartDaemon => self.offer_daemon_restart,
            PaletteCommand::ResumeHere => self.offer_resume_here,
            PaletteCommand::ResumeAll => self.offer_resume_all,
            PaletteCommand::DismissResume => self.offer_dismiss_resume,
            _ => true,
        });
        commands
    }

    /// Moves selection upward with wrap-around and keeps the selected item scrolled into view.
    pub fn move_up(&mut self) {
        let count = self.filtered_commands().len();
        if count == 0 {
            self.selected_index = 0;
            return;
        }
        if self.selected_index == 0 {
            self.selected_index = count - 1;
        } else {
            self.selected_index = self.selected_index.saturating_sub(1);
        }
        self.scroll_handle.scroll_to_item(self.selected_index);
    }

    /// Moves selection downward with wrap-around and keeps the selected item scrolled into view.
    pub fn move_down(&mut self) {
        let count = self.filtered_commands().len();
        if count == 0 {
            self.selected_index = 0;
            return;
        }
        self.selected_index = (self.selected_index + 1) % count;
        self.scroll_handle.scroll_to_item(self.selected_index);
    }

    /// Returns the currently highlighted command, if any matches exist.
    #[must_use]
    pub fn selected_command(&self) -> Option<PaletteCommand> {
        let matches = self.filtered_commands();
        matches.get(self.selected_index).copied()
    }
}

/// Filters [`ALL_PALETTE_COMMANDS`] by case-insensitive token matching against label and category.
#[must_use]
pub fn filter_commands(query: &str) -> Vec<PaletteCommand> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return ALL_PALETTE_COMMANDS.to_vec();
    }
    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();

    ALL_PALETTE_COMMANDS
        .iter()
        .copied()
        .filter(|cmd| {
            let haystack = format!(
                "{} {}",
                cmd.label().to_ascii_lowercase(),
                cmd.category().to_ascii_lowercase()
            );
            tokens.iter().all(|tok| haystack.contains(tok.as_str()))
        })
        .collect()
}

/// Callbacks wired from the command palette overlay into `WorkspaceView`.
pub struct PaletteActions {
    pub on_execute: UiCallback<PaletteCommand>,
    pub on_dismiss: UiAction,
}

impl std::fmt::Debug for PaletteActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaletteActions").finish_non_exhaustive()
    }
}

/// Renders the strictly **100% opaque** (`#26282a` + top-rim specular + `overlay_shadows()`,
/// ZERO backdrop blur) Command Palette modal overlay with responsive scrollable list sizing so
/// every command remains reachable via keyboard and mouse even in compact windows.
#[must_use]
pub fn render_palette(
    theme: &TermothTheme,
    state: &PaletteState,
    actions: &PaletteActions,
) -> AnyElement {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let matches = state.filtered_commands();
    let selected = state.selected_index.min(matches.len().saturating_sub(1));

    let query_display = if state.query.is_empty() {
        div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .font(body_font.clone())
            .text_size(px(14.0))
            .line_height(px(20.0))
            .text_color(theme.colors.apagado)
            .child("Type a command…")
    } else {
        div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .flex()
            .flex_row()
            .items_center()
            .font(body_font.clone())
            .text_size(px(14.0))
            .line_height(px(20.0))
            .text_color(theme.colors.papel)
            .child(
                div()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(SharedString::from(state.query.clone())),
            )
            .child(
                div()
                    .w(px(2.0))
                    .h(px(16.0))
                    .ml(px(1.0))
                    .flex_shrink_0()
                    .bg(theme.colors.cursor),
            )
    };

    let search_header = div()
        .w_full()
        .h(px(46.0))
        .flex_shrink_0()
        .px(theme.geometry.spacing_md)
        .flex()
        .flex_row()
        .items_center()
        .gap(theme.geometry.spacing_sm)
        .border_b_1()
        .border_color(chrome_hairline(theme))
        .child(
            div()
                .flex_shrink_0()
                .font(crate::chrome::mono_medium_font())
                .text_size(px(14.0))
                .text_color(theme.colors.asa)
                .child(">"),
        )
        .child(query_display)
        .child(keycap_badge(theme, "Esc"));

    let mut list = div()
        .id("palette-command-list")
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .max_h(px(340.0))
        .overflow_y_scroll()
        .track_scroll(&state.scroll_handle)
        .flex()
        .flex_col()
        .p(px(6.0))
        .gap(px(2.0));

    if matches.is_empty() {
        list = list.child(
            div()
                .w_full()
                .py(theme.geometry.spacing_lg)
                .flex()
                .items_center()
                .justify_center()
                .font(body_font)
                .text_size(body_size)
                .line_height(body_lh)
                .text_color(theme.colors.apagado)
                .child("No matching commands"),
        );
    } else {
        for (idx, cmd) in matches.iter().copied().enumerate() {
            let is_selected = idx == selected;
            let on_execute = Rc::clone(&actions.on_execute);
            let hover_bg = theme.colors.papel.alpha(0.07);

            let mut row = div()
                .id(SharedString::from(format!("palette-cmd-{idx}")))
                .w_full()
                .h(px(34.0))
                .flex_shrink_0()
                .px(px(10.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(theme.geometry.spacing_sm)
                .rounded(theme.geometry.radius_control)
                .border_l_2()
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_execute(cmd, window, cx);
                });

            if is_selected {
                row = row
                    .bg(theme.colors.noite)
                    .border_color(theme.colors.asa)
                    .text_color(theme.colors.papel);
            } else {
                row = row
                    .border_color(gpui::transparent_black())
                    .text_color(theme.colors.texto)
                    .hover(move |s| s.bg(hover_bg));
            }

            row = row.child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(theme.geometry.spacing_sm)
                    .overflow_hidden()
                    .child(
                        div()
                            .truncate()
                            .font(label_font.clone())
                            .text_size(label_size)
                            .line_height(label_lh)
                            .child(cmd.label()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font(body_font.clone())
                            .text_size(px(11.0))
                            .text_color(theme.colors.apagado)
                            .child(cmd.category()),
                    ),
            );

            if let Some(shortcut) = cmd.shortcut() {
                row = row.child(keycap_badge(theme, shortcut));
            }

            list = list.child(row);
        }
    }

    // 100% opaque `grafite` overlay card with `1px` `linha` hairline + ambient shadow gutter.
    let card = div()
        .id("termoth-command-palette-card")
        .w(px(520.0))
        .max_w_full()
        .max_h_full()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .rounded(theme.geometry.radius_overlay)
        .shadow(theme.overlay_shadows())
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(search_header)
        .child(list);

    let card: AnyElement = if theme.source.reduced_motion {
        card.into_any_element()
    } else {
        card.with_animation(
            SharedString::from(format!("palette-enter-{}", state.open_generation)),
            Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
            |el, raw_t| {
                let t = if raw_t.is_finite() {
                    raw_t.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                el.mt(px(4.0 * (1.0 - t))).opacity(t)
            },
        )
        .into_any_element()
    };

    let on_dismiss_left = Rc::clone(&actions.on_dismiss);
    let on_dismiss_right = Rc::clone(&actions.on_dismiss);
    div()
        .id("termoth-command-palette-scrim")
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .occlude()
        .pt(px(56.0))
        .pb(px(20.0))
        .px(px(20.0))
        .flex()
        .flex_col()
        .items_center()
        .bg(theme.colors.noite.alpha(0.55))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_left(window, cx);
        })
        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_right(window, cx);
        })
        .child(card)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_state_debug_redacts_query() {
        let query_canary = "canary-palette-secret-4d8a";
        let mut state = PaletteState::default();
        state.open_fresh();
        state.push_str(query_canary);

        let dbg = format!("{state:?}");
        assert!(
            !dbg.contains(query_canary),
            "PaletteState Debug leaked query: {dbg}"
        );
        assert!(dbg.contains(&format!("query_len: {}", query_canary.len())));
    }
}
