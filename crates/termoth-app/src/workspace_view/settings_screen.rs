//! The view's side of the Settings screen: opening it, its model and what its rows ask for.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{AnyElement, App, Context, ScrollHandle, SharedString, WeakEntity, Window};
use termoth_protocol::HookDetailKind;
use termoth_ui::TermothTheme;

use super::WorkspaceView;
use crate::chrome::is_disallowed_ui_char;
use crate::chrome::palette::PaletteCommand;
use crate::chrome::panel_resize::{Panel, PanelActions, PanelBorder, SETTINGS_NAV_WIDTH_PX};
use crate::chrome::settings::entry::SettingsTab;
use crate::chrome::settings::keyboard::shortcut_groups;
use crate::chrome::settings::nav;
use crate::chrome::settings::preview::TerminalSample;
use crate::chrome::settings::registry::{SETTINGS, Setting, matches_query};
use crate::chrome::settings::{
    AboutModel, AttentionCommand, SettingId, SettingKind, SettingsActions, SettingsCommand,
    SettingsHit, SettingsHookEventItem, SettingsScreenModel, SettingsSection,
    TERMOTH_HOOK_SETUP_COMMAND, about, render_settings_screen,
};
use crate::control_plane_state::DEFAULT_HOOK_EVENTS_LIMIT;

const MAX_QUERY_CHARS: usize = 60;
/// Under this width the menu shows icons only.
const COMPACT_BELOW: f32 = 760.0;
/// Below this, the menu and the page's padding leave no room for three approval cards.
const STACK_LEVELS_BELOW: f32 = 860.0;
/// Below this, the longest segmented control does not fit on one line.
const WRAP_SEGMENTS_BELOW: f32 = 560.0;

/// What the screen holds while its tab is open; the section is kept in the control plane.
#[derive(Default)]
pub(super) struct SettingsScreen {
    /// The row the keyboard is on; `None` while it is on the sections and the search.
    pub(super) focus: Option<SettingId>,
    /// The choice the arrows are on in the focused row of choices or list.
    pub(super) option_cursor: Option<usize>,
    /// The setting whose list is open.
    pub(super) open_list: Option<SettingId>,
    /// The control that last changed, and how many changes there were.
    moved: Option<(SettingId, u32)>,
    pub(super) query: String,
    /// The search result the keyboard is on.
    pub(super) cursor: usize,
    pub(super) scroll: ScrollHandle,
    /// The menu, in a window too short for all of it.
    nav_scroll: ScrollHandle,
    /// The section the menu's highlight slides from.
    slid_from: Option<SettingsSection>,
    /// The section the menu was last brought to, so that the wheel is not undone.
    sections_shown: Cell<Option<(SettingsSection, bool)>>,
    generation: u64,
    pub(super) animate: bool,
    /// The sidebar has yet to bring its Settings row into view.
    row_reveal: Rc<Cell<bool>>,
}

impl SettingsScreen {
    /// Readies the screen to be shown: a new tab starts clean, an open one is as it was left.
    fn reveal(&mut self, fresh: bool, animate: bool) {
        if fresh {
            *self = Self {
                generation: self.generation,
                ..Self::default()
            };
        }
        self.generation = self.generation.wrapping_add(1);
        self.animate = animate;
        // Nothing is still moving or open in a screen that was away.
        self.open_list = None;
        self.moved = None;
        self.slid_from = None;
    }

    pub(super) fn clear_search(&mut self) {
        self.query.clear();
        self.cursor = 0;
    }

    pub(super) fn type_text(&mut self, text: &str) {
        let room = MAX_QUERY_CHARS.saturating_sub(self.query.chars().count());
        let added: String = text
            .chars()
            .filter(|&ch| !ch.is_control() && !is_disallowed_ui_char(ch))
            .take(room)
            .collect();
        // A space alone starts no search: it belongs to the control the keyboard is on.
        if added.is_empty() || (self.query.is_empty() && added.trim().is_empty()) {
            return;
        }
        self.query.push_str(&added);
        self.focus = None;
        self.open_list = None;
        self.slid_from = None;
        self.cursor = 0;
        self.scroll = ScrollHandle::new();
    }
}

pub(super) fn rows_of(section: SettingsSection) -> impl Iterator<Item = &'static Setting> {
    SETTINGS
        .iter()
        .filter(move |setting| setting.section == section)
}

/// Settings first, then shortcuts.
pub(super) fn search(query: &str) -> Vec<SettingsHit> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    let settings = SETTINGS
        .iter()
        .filter(|setting| setting.matches(query))
        .map(|setting| SettingsHit {
            title: setting.name.into(),
            section: setting.section,
            setting: Some(setting.id),
            shortcut: None,
        });
    let shortcuts = shortcut_groups()
        .into_iter()
        .flat_map(|(_, entries)| entries)
        .filter(|(label, _)| matches_query(query, &[label, "keyboard shortcut"]))
        .map(|(label, shortcut)| SettingsHit {
            title: label.into(),
            section: SettingsSection::Keyboard,
            setting: None,
            shortcut: Some(shortcut),
        });
    settings.chain(shortcuts).collect()
}

impl WorkspaceView {
    /// Shows Settings as its tab was left, opening the tab if there is none.
    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_inline_rename_if_active(window, cx);
        self.close_transient_overlays(cx);
        let animate = !cx.global::<TermothTheme>().source.reduced_motion;
        // An open tab comes back as it was left, its lists too.
        let fresh = !self.win.control_plane.settings_open;
        if !self.win.control_plane.settings_shown {
            self.win.settings.reveal(fresh, animate);
        }
        // A hidden sidebar would keep it armed and jump when shown.
        self.win.settings.row_reveal.set(self.win.sidebar_open);
        let active_before = self.win.control_plane.is_control_plane_active();
        self.win
            .control_plane
            .open_settings(self.win.control_plane.settings_section);
        self.enter_settings_section(active_before, fresh, cx);
        self.sync_focus(window, cx);
    }

    /// Opens Settings on the approval level, for the level named elsewhere.
    pub(super) fn show_approval_level(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(window, cx);
        if let Some(hit) = search("approval level")
            .into_iter()
            .find(|hit| hit.setting == Some(SettingId::ApprovalLevel))
        {
            self.jump_to_setting(&hit, cx);
        }
        cx.notify();
    }

    /// Opens Settings on About, for the application menu.
    pub fn show_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(window, cx);
        self.select_settings_section(SettingsSection::About, cx);
        cx.notify();
    }

    /// Goes back from Settings to what is under it and gives that the keyboard; the tab stays
    /// open. Only what the person does calls it, never a background event; what opens over
    /// Settings leaves it on screen.
    pub(super) fn leave_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.win.control_plane.settings_shown {
            return;
        }
        self.win.control_plane.hide_settings();
        self.after_settings_left(window, cx);
    }

    /// Closes the Settings tab. Nothing runs in it, so nothing is asked.
    pub(super) fn close_settings_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.win.control_plane.settings_open {
            return;
        }
        self.win.control_plane.close_settings();
        self.after_settings_left(window, cx);
    }

    fn after_settings_left(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.win.settings.animate = false;
        self.win.copied_command = None;
        self.win._copy_reset_task = None;
        self.sync_control_plane_active(cx);
        self.sync_focus(window, cx);
    }

    /// The palette commands that act on a terminal Settings covers.
    pub(super) fn leave_settings_for(
        &mut self,
        command: &PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            command,
            PaletteCommand::TogglePaneZoom
                | PaletteCommand::FocusLeft
                | PaletteCommand::FocusRight
                | PaletteCommand::FocusUp
                | PaletteCommand::FocusDown
                | PaletteCommand::RestartShell
                | PaletteCommand::ResumeHere
                | PaletteCommand::ResumeAll
                | PaletteCommand::SelectAll
                | PaletteCommand::ClearTerminal
        ) {
            self.leave_settings(window, cx);
        }
    }

    pub(super) fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.win.control_plane.settings_shown {
            self.leave_settings(window, cx);
        } else {
            self.open_settings(window, cx);
        }
    }

    pub(super) fn select_settings_section(
        &mut self,
        section: SettingsSection,
        cx: &mut Context<Self>,
    ) {
        self.win.settings.clear_search();
        self.win.settings.focus = None;
        self.win.settings.option_cursor = None;
        self.win.settings.open_list = None;
        self.win.settings.moved = None;
        self.win.settings.scroll = ScrollHandle::new();
        let shown = self.win.control_plane.settings_section;
        self.win.settings.slid_from = (shown != section).then_some(shown);
        let active_before = self.win.control_plane.is_control_plane_active();
        self.win.control_plane.settings_section = section;
        self.enter_settings_section(active_before, true, cx);
    }

    /// Reads what the rows of the section shown need. `rewind` brings its lists back to the
    /// chosen line.
    fn enter_settings_section(
        &mut self,
        active_before: bool,
        rewind: bool,
        cx: &mut Context<Self>,
    ) {
        let section = self.win.control_plane.settings_section;
        match section {
            SettingsSection::General => self.open_new_terminal_rows(rewind, cx),
            SettingsSection::Appearance => {
                self.open_terminal_font_rows(rewind, cx);
                self.refresh_system_motion(cx);
            }
            SettingsSection::Notifications => self.open_notification_row(cx),
            _ => {}
        }
        self.read_daemon_settings(cx);
        self.sync_control_plane_active(cx);
        if active_before && section == SettingsSection::Agents {
            self.shared
                .read(cx)
                .daemon
                .list_hook_events(Some(DEFAULT_HOOK_EVENTS_LIMIT));
        }
    }

    /// Goes to what the search found.
    pub(super) fn jump_to_setting(&mut self, hit: &SettingsHit, cx: &mut Context<Self>) {
        self.select_settings_section(hit.section, cx);
        let Some(id) = hit.setting else {
            return;
        };
        if let Some(index) = rows_of(hit.section).position(|setting| setting.id == id) {
            let focusable = rows_of(hit.section)
                .nth(index)
                .is_some_and(|setting| setting.kind != SettingKind::ReadOnly);
            self.win.settings.focus = focusable.then_some(id);
            // The page starts with its title.
            self.win.settings.scroll.scroll_to_item(index + 1);
        }
    }

    /// Opens the list of `open`, at its chosen line, or closes the open one.
    pub(super) fn show_list(&mut self, open: Option<SettingId>, cx: &Context<Self>) {
        self.win.settings.open_list = open;
        self.win.settings.option_cursor = None;
        let Some(setting) = open.and_then(|id| SETTINGS.iter().find(|s| s.id == id)) else {
            return;
        };
        self.win.settings.focus = open;
        let state = self.setting_state(setting, cx);
        if let (Some(list), Some(at)) = (&state.list_scroll, state.selected) {
            list.scroll_to_item(at);
        }
    }

    /// A click on a switch or a radio gives its row the keyboard.
    fn focus_clicked_row(&mut self, command: &SettingsCommand, cx: &Context<Self>) {
        let clicked = rows_of(self.win.control_plane.settings_section)
            .filter(|setting| matches!(setting.kind, SettingKind::Switch | SettingKind::Choices))
            .find(|setting| {
                let state = self.setting_state(setting, cx);
                state
                    .options
                    .iter()
                    .any(|option| option.command.as_ref() == Some(command))
            })
            .map(|setting| setting.id);
        self.win.settings.focus = clicked.or(self.win.settings.focus);
    }

    pub(super) fn run_settings_command(
        &mut self,
        command: SettingsCommand,
        cx: &mut Context<Self>,
    ) {
        self.note_flip(&command, cx);
        match command {
            SettingsCommand::Font(command) => self.run_font_command(command, cx),
            SettingsCommand::NewTerminal(command) => self.run_new_terminal_command(command, cx),
            SettingsCommand::Attention(AttentionCommand::Notify(on)) => {
                self.set_notifications(on, cx);
            }
            SettingsCommand::Attention(AttentionCommand::Motion(choice)) => {
                self.choose_motion(choice, cx);
            }
            SettingsCommand::Daemon(command) => self.run_daemon_settings_command(command, cx),
            SettingsCommand::ForgetAge(age) => self.choose_forget_age(age),
            SettingsCommand::ApprovalLevel(level) => self.choose_level(level, cx),
            SettingsCommand::AskBeforeClosing(choice) => {
                self.choose_ask_before_closing(choice, cx);
            }
            SettingsCommand::PasteWarning(on) => self.set_paste_warning(on, cx),
            SettingsCommand::CopyOnSelect(on) => self.set_copy_on_select(on, cx),
            SettingsCommand::ClipboardWrite(on) => self.set_clipboard_write(on, cx),
            SettingsCommand::Updates(on) => {
                if on != self.update_checks_enabled(cx) {
                    self.toggle_update_checks(cx);
                }
            }
        }
        cx.notify();
    }

    /// A switch about to change moves its thumb; one that was only drawn does not.
    fn note_flip(&mut self, command: &SettingsCommand, cx: &Context<Self>) {
        let flipped = rows_of(self.win.control_plane.settings_section)
            .filter(|setting| setting.kind == SettingKind::Switch)
            .find(|setting| {
                let state = self.setting_state(setting, cx);
                state.options.iter().enumerate().any(|(at, option)| {
                    state.selected != Some(at) && option.command.as_ref() == Some(command)
                })
            });
        if let Some(setting) = flipped {
            let times = self.win.settings.moved.map_or(0, |(_, times)| times);
            self.win.settings.moved = Some((setting.id, times.wrapping_add(1)));
        }
    }

    /// Tries again what could not be saved.
    pub(super) fn retry_unsaved_settings(&mut self, cx: &mut Context<Self>) {
        let mut changed = self
            .ui_state_saver
            .as_deref()
            .is_some_and(|saver| saver.retry_choices());
        let held = self
            .ui_state_saver
            .as_deref()
            .and_then(|saver| saver.hold_notice());
        changed |= self.win.notices.layout_held(held);
        if let Some(kept) = self
            .ui_state_saver
            .as_deref()
            .and_then(|saver| saver.take_kept_notice())
        {
            self.win.notices.kept = Some(kept);
            changed = true;
        }
        // Reads files, so only while something waits.
        let waiting = |view: &Self, cx: &Context<Self>| {
            let unsaved = view.app.model.read(cx).daemon_unsaved();
            (
                unsaved.history(),
                unsaved.approval_wait(),
                unsaved.approval_level(),
            )
        };
        let before = waiting(self, cx);
        if before != (None, None, None) {
            let (commands, level) = self
                .app
                .model
                .update(cx, |model, _| model.due_daemon_settings());
            for command in commands {
                self.run_daemon_settings_command(command, cx);
            }
            if let Some(level) = level {
                self.choose_level(level, cx);
            }
            if before != waiting(self, cx) {
                self.read_daemon_settings(cx);
                changed = true;
            }
        }
        changed |= self
            .app
            .model
            .update(cx, |model, cx| model.retry_update_choice(cx));
        if changed {
            cx.notify();
        }
    }

    fn settings_hook_events(&self, cx: &App) -> Vec<SettingsHookEventItem> {
        let shared = self.shared.read(cx);
        shared
            .control_plane
            .hook_events
            .iter()
            .take(usize::try_from(DEFAULT_HOOK_EVENTS_LIMIT).unwrap_or(usize::MAX))
            .map(|entry| {
                let ev = &entry.event;
                let or = |raw: &str, otherwise: &'static str| {
                    let shown = shared.sanitize(raw);
                    if shown.trim().is_empty() {
                        SharedString::from(otherwise)
                    } else {
                        SharedString::from(shown)
                    }
                };
                let mut detail = shared.sanitize(&ev.detail);
                if entry.detail_kind == HookDetailKind::Description && !detail.is_empty() {
                    detail.insert_str(0, "Agent's description: ");
                }
                SettingsHookEventItem {
                    hook_event_id: ev.hook_event_id,
                    agent_kind: or(&ev.agent_kind, "agent"),
                    hook_name: or(&ev.hook_name, "hook"),
                    detail: detail.into(),
                    outcome: ev
                        .outcome
                        .as_deref()
                        .map(|raw| shared.sanitize(raw))
                        .filter(|s| !s.trim().is_empty())
                        .map(SharedString::from),
                    exit_code: ev.exit_code,
                    duration_ms: ev.duration_ms,
                    created_at_ms: ev.created_at_ms,
                }
            })
            .collect()
    }

    fn settings_model(
        &self,
        content_width: f32,
        nav_width: f32,
        cx: &Context<Self>,
    ) -> SettingsScreenModel {
        let compact = content_width < COMPACT_BELOW;
        // What a widened menu takes from the page, whose limits assume the default one.
        let page_width = if compact {
            content_width
        } else {
            content_width - (nav_width - SETTINGS_NAV_WIDTH_PX)
        };
        let section = self.win.control_plane.settings_section;
        let enabled = self.update_checks_enabled(cx);
        let updates = self.app.model.read(cx).updates();
        SettingsScreenModel {
            open_generation: self.win.settings.generation,
            animate_enter: self.win.settings.animate,
            compact,
            stack_levels: page_width < STACK_LEVELS_BELOW,
            wrap_segments: page_width < WRAP_SEGMENTS_BELOW,
            preview: TerminalSample {
                family: self.win.terminal_font.family.clone(),
                size: f32::from(self.win.terminal_font.saved.choice.size()),
            },
            section,
            query: self.win.settings.query.clone().into(),
            hits: search(&self.win.settings.query),
            cursor: self.win.settings.cursor,
            focus: self.win.settings.focus,
            rows: rows_of(section)
                .map(|setting| {
                    let mut state = self.setting_state(setting, cx);
                    state.open = self.win.settings.open_list == Some(setting.id);
                    state.moved = self
                        .win
                        .settings
                        .moved
                        .filter(|&(id, _)| id == setting.id)
                        .map(|(_, times)| times);
                    (setting, state)
                })
                .collect(),
            hook_events: if section == SettingsSection::Agents {
                self.settings_hook_events(cx)
            } else {
                Vec::new()
            },
            hook_cmd_copied: self.win.copied_command == Some(TERMOTH_HOOK_SETUP_COMMAND),
            about: AboutModel {
                daemon_state: self.shared.read(cx).daemon_state.clone(),
                daemon_embedded: self.shared.read(cx).daemon_embedded,
                daemon_build: self.shared.read(cx).daemon_build.clone(),
                details_copied: self.win.copied_command == Some(about::DETAILS_COPIED),
                update_line: updates.status_line(enabled).into(),
                update_found: updates.notice().is_some(),
                update_checking: updates.is_checking(),
            },
            scroll: self.win.settings.scroll.clone(),
            slid_from: self.win.settings.slid_from,
            nav_scroll: self.win.settings.nav_scroll.clone(),
        }
    }

    /// The Settings row of the sidebar.
    pub(super) fn settings_tab(&self, cx: &Context<Self>) -> SettingsTab {
        let view = cx.weak_entity();
        SettingsTab {
            open: self.win.control_plane.settings_open,
            shown: self.win.control_plane.settings_shown,
            section: self.win.control_plane.settings_section,
            reveal: Rc::clone(&self.win.settings.row_reveal),
            on_show: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.open_settings(window, cx);
                        cx.notify();
                    });
                })
            },
            on_close: Rc::new(move |window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.close_settings_tab(window, cx);
                    cx.notify();
                });
            }),
        }
    }

    pub(super) fn settings_element(
        &self,
        theme: &TermothTheme,
        content_width: f32,
        panel_actions: &PanelActions,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let view: WeakEntity<Self> = cx.weak_entity();
        let actions = SettingsActions {
            on_select_section: {
                let view = view.clone();
                Rc::new(move |section, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.select_settings_section(section, cx);
                        cx.notify();
                    });
                })
            },
            on_jump: {
                let view = view.clone();
                Rc::new(move |hit: SettingsHit, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.jump_to_setting(&hit, cx);
                        cx.notify();
                    });
                })
            },
            on_list: {
                let view = view.clone();
                Rc::new(move |open, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.show_list(open, cx);
                        cx.notify();
                    });
                })
            },
            on_command: {
                let view = view.clone();
                Rc::new(move |command, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.win.settings.option_cursor = None;
                        this.win.settings.open_list = None;
                        this.focus_clicked_row(&command, cx);
                        this.run_settings_command(command, cx);
                    });
                })
            },
            on_search: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.win.settings.focus = None;
                        cx.notify();
                    });
                })
            },
            on_copy_hook_command: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.copy_command(TERMOTH_HOOK_SETUP_COMMAND, cx);
                        cx.notify();
                    });
                })
            },
            on_refresh_hooks: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.shared
                            .read(cx)
                            .daemon
                            .list_hook_events(Some(DEFAULT_HOOK_EVENTS_LIMIT));
                        cx.notify();
                    });
                })
            },
            on_open_inspector: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.open_hook_inspector(window, cx);
                        cx.notify();
                    });
                })
            },
            on_copy_details: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let daemon = about::daemon_report(
                            &this.shared.read(cx).daemon_state,
                            this.shared.read(cx).daemon_embedded,
                            &this.shared.read(cx).daemon_build,
                        );
                        this.copy_text(about::copy_details(&daemon), about::DETAILS_COPIED, cx);
                        cx.notify();
                    });
                })
            },
            on_open_link: Rc::new(|url, _, cx| cx.open_url(url)),
            on_check_updates: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.check_for_updates(true, cx);
                        cx.notify();
                    });
                })
            },
        };
        self.show_chosen_section(content_width, window);
        let nav_border = PanelBorder {
            panel: Panel::SettingsNav,
            width: self.win.panels.widths.shown(
                Panel::SettingsNav,
                SETTINGS_NAV_WIDTH_PX,
                content_width,
            ),
            dragged: self.win.panels.dragged() == Some(Panel::SettingsNav),
            actions: panel_actions.clone(),
        };
        let model = self.settings_model(content_width, nav_border.width, cx);
        render_settings_screen(theme, &model, &actions, &nav_border)
    }

    /// Keeps the chosen section in view in a menu too short for all of them.
    fn show_chosen_section(&self, content_width: f32, window: &Window) {
        let section = self.win.control_plane.settings_section;
        let compact = content_width < COMPACT_BELOW;
        let shown = &self.win.settings.sections_shown;
        if shown.get() == Some((section, compact)) {
            return;
        }
        if nav::bring_into_view(&self.win.settings.nav_scroll, section, compact) {
            shown.set(Some((section, compact)));
        } else {
            // The menu is measured by this frame; the next one can scroll it.
            window.request_animation_frame();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SettingsScreen;

    #[test]
    fn an_open_tab_comes_back_as_left_and_a_new_one_starts_clean() {
        let mut screen = SettingsScreen::default();
        screen.type_text("font");

        screen.reveal(false, false);
        assert_eq!(screen.query, "font");

        screen.reveal(true, false);
        assert!(screen.query.is_empty());
    }
}
