//! The keyboard of the Settings screen.

use std::time::Instant;

use gpui::{Context, Keystroke, Modifiers, Window, px};

use super::settings_screen::{rows_of, search};
use super::text_keys::is_palette_shortcut;
use super::{
    WorkspaceView, font_zoom_command, is_chrome_primary_modifier,
    is_chrome_secondary_shift_modifier, is_hook_inspector_shortcut, is_settings_shortcut_key,
    is_text_paste_shortcut, parse_tab_shortcut_index,
};
use crate::chrome::settings::registry::SETTINGS;
use crate::chrome::settings::{RowState, SettingId, SettingKind, SettingsCommand};
use crate::terminal_font::FontCommand;

/// The option `key` goes to from `at`, stopping at the ends.
fn next_option(key: &str, at: Option<usize>, count: usize) -> usize {
    let last = count.saturating_sub(1);
    match (key, at) {
        ("home", _) => 0,
        ("end", _) => last,
        (_, None) => 0,
        ("left" | "up", Some(at)) => at.saturating_sub(1),
        (_, Some(at)) => at.saturating_add(1).min(last),
    }
}

impl WorkspaceView {
    /// A key while Settings is on screen. `false` leaves it to the window's shortcuts.
    pub(super) fn handle_settings_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = keystroke.key.as_str();
        let mods = keystroke.modifiers;
        let primary = is_chrome_primary_modifier(&mods);

        if primary && is_settings_shortcut_key(key) {
            self.leave_settings(window, cx);
            return true;
        }
        if primary && key.eq_ignore_ascii_case("w") {
            self.close_settings_tab(window, cx);
            return true;
        }
        if key == "escape" {
            if self.win.settings.open_list.is_some() {
                self.show_list(None, cx);
                // Held, it must not go on to leave Settings.
                self.take_press(key, cx);
            } else if self.win.settings.query.is_empty() {
                self.leave_settings(window, cx);
            } else {
                self.win.settings.clear_search();
                // Held, it must not go on to leave Settings.
                self.take_press(key, cx);
            }
            return true;
        }
        if is_hook_inspector_shortcut(&mods, key) {
            self.open_hook_inspector(window, cx);
            return true;
        }
        if let Some(command) = font_zoom_command(&mods, key) {
            self.run_font_command(command, cx);
            return true;
        }
        // The window's own shortcuts. One that opens over Settings leaves it open, and one that
        // shows a terminal closes it itself, so a tab number with no tab does nothing.
        let any = |keys: &[&str]| keys.iter().any(|other| key.eq_ignore_ascii_case(other));
        // `Cmd+K` is not here: it clears the terminal, which Settings covers.
        if (primary && (parse_tab_shortcut_index(key).is_some() || any(&["n", "t", "j", "b"])))
            || (is_chrome_secondary_shift_modifier(&mods) && any(&["n", "v", "u", "m"]))
            || is_palette_shortcut(&mods, key)
            || (key == "tab" && mods.control && !mods.platform && !mods.alt)
        {
            // A list floats above everything, so it must not stay under what opens.
            self.show_list(None, cx);
            return false;
        }
        if primary && key.eq_ignore_ascii_case("f") {
            self.win.settings.focus = None;
            return true;
        }
        if is_text_paste_shortcut(&mods, key) {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.win.settings.type_text(&text);
            }
            return true;
        }
        if mods.control || mods.platform || mods.alt {
            return true;
        }
        self.handle_plain_settings_key(keystroke, &mods, cx);
        true
    }

    fn handle_plain_settings_key(
        &mut self,
        keystroke: &Keystroke,
        mods: &Modifiers,
        cx: &mut Context<Self>,
    ) {
        let key = keystroke.key.as_str();
        if key == "tab" {
            self.tab_through_settings(mods.shift);
            return;
        }
        if let Some(id) = self.win.settings.focus {
            if self.handle_setting_row_key(id, key, cx) {
                // Held, a switch must not flip over and over.
                if matches!(key, "enter" | "space") {
                    self.take_press(key, cx);
                }
                return;
            }
        } else if !self.win.settings.query.is_empty() {
            let hits = search(&self.win.settings.query);
            match key {
                "up" => self.win.settings.cursor = self.win.settings.cursor.saturating_sub(1),
                "down" => {
                    self.win.settings.cursor =
                        (self.win.settings.cursor + 1).min(hits.len().saturating_sub(1));
                }
                "enter" => {
                    if let Some(hit) = hits.get(self.win.settings.cursor) {
                        self.jump_to_setting(hit, cx);
                        // Held, it must not go on to change the row it went to.
                        self.take_press(key, cx);
                    }
                    return;
                }
                _ => {}
            }
            if matches!(key, "up" | "down") {
                // The page starts with its title.
                self.win
                    .settings
                    .scroll
                    .scroll_to_item(self.win.settings.cursor + 1);
                return;
            }
        } else if matches!(key, "up" | "down" | "left" | "right") {
            // The sections are a column, or a row in a narrow window.
            let by = if matches!(key, "up" | "left") { -1 } else { 1 };
            let next = self.win.control_plane.settings_section.step(by);
            if next != self.win.control_plane.settings_section {
                self.select_settings_section(next, cx);
            }
            return;
        }
        match key {
            "pageup" | "pagedown" => {
                let page = self.win.settings.scroll.bounds().size.height;
                let by = if key == "pageup" { page } else { -page };
                let mut offset = self.win.settings.scroll.offset();
                offset.y = (offset.y + by)
                    .max(-self.win.settings.scroll.max_offset().y)
                    .min(px(0.0));
                self.win.settings.scroll.set_offset(offset);
            }
            "backspace" => {
                if self.win.settings.query.pop().is_some() {
                    self.win.settings.cursor = 0;
                }
                self.win.settings.focus = None;
            }
            _ => {
                let typed = keystroke.key_char.as_deref();
                if let Some(text) = typed {
                    self.win.settings.type_text(text);
                }
            }
        }
    }

    /// This press of `key` did its one thing: its repeats are dropped.
    fn take_press(&mut self, key: &str, cx: &Context<Self>) {
        self.win
            .enter_repeat_guard
            .arm_once(key, Instant::now(), cx.compositor_name());
    }

    /// From the sections through the rows that can be changed, and back.
    fn tab_through_settings(&mut self, back: bool) {
        if !self.win.settings.query.is_empty() {
            return;
        }
        let section = self.win.control_plane.settings_section;
        let stops: Vec<(usize, SettingId)> = rows_of(section)
            .enumerate()
            .filter(|(_, setting)| setting.kind != SettingKind::ReadOnly)
            .map(|(index, setting)| (index, setting.id))
            .collect();
        let at = self
            .win
            .settings
            .focus
            .and_then(|id| stops.iter().position(|&(_, stop)| stop == id));
        let next = match (at, back) {
            (None, false) => stops.first(),
            (None, true) => stops.last(),
            (Some(at), false) => stops.get(at + 1),
            (Some(at), true) => at.checked_sub(1).and_then(|at| stops.get(at)),
        };
        self.win.settings.focus = next.map(|&(_, id)| id);
        self.win.settings.option_cursor = None;
        self.win.settings.open_list = None;
        // The page starts with its title.
        let item = next.map_or(0, |&(index, _)| index + 1);
        self.win.settings.scroll.scroll_to_item(item);
    }

    /// A key on the row of `id`. `false` leaves it to the page.
    fn handle_setting_row_key(&mut self, id: SettingId, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(setting) = SETTINGS.iter().find(|setting| setting.id == id) else {
            return false;
        };
        let state = self.setting_state(setting, cx);
        let step = |at: usize| state.options.get(at).and_then(|o| o.command.clone());
        match (setting.kind, key) {
            (_, "backspace" | "delete") => self.run_optional(state.reset.clone(), cx),
            (SettingKind::Switch, "space" | "enter") => {
                self.run_optional(step(usize::from(state.selected != Some(1))), cx);
            }
            (
                SettingKind::Switch | SettingKind::Segmented,
                "left" | "right" | "up" | "down" | "home" | "end",
            ) => {
                let next = next_option(key, state.selected, state.options.len());
                if state.selected != Some(next) {
                    self.run_optional(step(next), cx);
                }
            }
            // A level is not applied on the way to another one.
            (SettingKind::Choices, "left" | "right" | "up" | "down" | "home" | "end") => {
                let at = self.win.settings.option_cursor.or(state.selected);
                self.win.settings.option_cursor = Some(next_option(key, at, state.options.len()));
            }
            (SettingKind::Choices, "space" | "enter") => {
                if let Some(at) = self.win.settings.option_cursor.or(state.selected) {
                    self.run_optional(step(at), cx);
                }
            }
            (SettingKind::Stepper, "left" | "down" | "-") => self.run_optional(step(0), cx),
            (SettingKind::Stepper, "right" | "up" | "+" | "=") => self.run_optional(step(2), cx),
            (SettingKind::Stepper, "0") => self.run_optional(state.reset.clone(), cx),
            (SettingKind::Select, "up" | "down" | "home" | "end" | "enter" | "space")
                if self.win.settings.open_list != Some(id) =>
            {
                self.show_list(Some(id), cx);
            }
            (SettingKind::Select, "up" | "down" | "home" | "end") => {
                self.step_list(id, &state, key, cx);
            }
            (SettingKind::Select, "enter" | "space") => {
                if id == SettingId::Font {
                    self.apply_highlighted_font(cx);
                } else if let Some(at) = self.win.settings.option_cursor {
                    self.run_optional(step(at), cx);
                }
                self.show_list(None, cx);
            }
            _ => return false,
        }
        true
    }

    fn run_optional(&mut self, command: Option<SettingsCommand>, cx: &mut Context<Self>) {
        if let Some(command) = command {
            self.run_settings_command(command, cx);
        }
    }

    /// Moves in an open list. A font is tried on the way; anything else waits for `Enter`.
    fn step_list(&mut self, id: SettingId, state: &RowState, key: &str, cx: &mut Context<Self>) {
        // Without the list an arrow would only drop the saved choice.
        if state.loading.is_some() || state.options.len() < 2 {
            return;
        }
        let at = match id {
            SettingId::Font => state.selected,
            _ => self.win.settings.option_cursor.or(state.selected),
        };
        let next = next_option(key, at, state.options.len());
        if let Some(list) = &state.list_scroll {
            list.scroll_to_item(next);
        }
        match state.options.get(next).and_then(|o| o.command.clone()) {
            // A font is loaded and saved once the keys rest.
            Some(SettingsCommand::Font(FontCommand::Pick(family))) => {
                if state.selected != Some(next) {
                    self.highlight_font(family, cx);
                }
            }
            _ => self.win.settings.option_cursor = Some(next),
        }
    }
}
