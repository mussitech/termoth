//! Applies the terminal's font and text size to every open terminal.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, Context, Entity, Global, Modifiers, ScrollHandle, SharedString, Subscription, Task,
    WeakEntity, point, px,
};
use termoth_ui::TerminalCanvas;

use super::WorkspaceView;
use crate::chrome::terminal_font_rows::{FontCommand, FontControl, TerminalFontModel};
use crate::control_plane_state::SettingsSection;
use crate::terminal_font::{
    DEFAULT_TERMINAL_TEXT_SIZE, MAX_TERMINAL_TEXT_SIZE, MIN_TERMINAL_TEXT_SIZE, SavedTerminalFont,
    TerminalFontChoice, is_font_installed, monospaced_families,
};

/// How long the search rests between two families, for drawing to go on.
const SEARCH_PAUSE: Duration = Duration::from_millis(8);
/// How long the arrows have to rest before the highlighted font is applied.
const APPLY_AFTER: Duration = Duration::from_millis(500);

/// The search for monospaced fonts: one for the app, whatever the window.
struct FontSearch {
    found: Option<Rc<[SharedString]>>,
    _task: Task<()>,
}

impl Global for FontSearch {}

fn found_fonts(cx: &App) -> Option<Rc<[SharedString]>> {
    cx.try_global::<FontSearch>()?.found.clone()
}

fn start_font_search(cx: &mut App) {
    if cx.has_global::<FontSearch>() {
        return;
    }
    let text_system = cx.text_system().clone();
    let timer = cx.background_executor().clone();
    let found = cx.background_executor().spawn(async move {
        monospaced_families(&text_system, || timer.timer(SEARCH_PAUSE)).await
    });
    let task = cx.spawn(async move |cx| {
        let found = found.await;
        cx.update(|cx| cx.global_mut::<FontSearch>().found = Some(found.into()));
    });
    cx.set_global(FontSearch {
        found: None,
        _task: task,
    });
}

pub(super) struct TerminalFont {
    pub(super) saved: SavedTerminalFont,
    /// The family the terminals draw with.
    family: SharedString,
    missing: Option<SharedString>,
    /// The family the arrows are on, not applied yet.
    highlight: Option<SharedString>,
    _apply: Option<Task<()>>,
    _found: Option<Subscription>,
    focus: Option<FontControl>,
    scroll: ScrollHandle,
}

impl TerminalFont {
    pub(super) fn new(choice: TerminalFontChoice, cx: &App) -> Self {
        let (family, missing) =
            choice.resolve_family(|name| is_font_installed(cx.text_system(), name));
        Self {
            saved: SavedTerminalFont::new(choice),
            family,
            missing,
            highlight: None,
            _apply: None,
            _found: None,
            focus: None,
            scroll: ScrollHandle::new(),
        }
    }

    pub(super) fn apply_to(&self, canvas: &mut TerminalCanvas, cx: &mut Context<TerminalCanvas>) {
        canvas.set_font_size(f32::from(self.saved.choice.size()), cx);
        canvas.set_font_family(self.family.clone(), cx);
    }

    pub(super) fn model(&self, cx: &App) -> TerminalFontModel {
        TerminalFontModel {
            size: self.saved.choice.size(),
            family: self.family.clone(),
            missing: self.missing.clone(),
            highlight: self.highlight.clone(),
            installed: found_fonts(cx),
            focus: self.focus,
            scroll: self.scroll.clone(),
        }
    }

    fn selected_index(&self, families: &[SharedString]) -> Option<usize> {
        let selected = self.highlight.as_ref().unwrap_or(&self.family);
        families.iter().position(|family| family == selected)
    }

    fn reveal_selected(&self, cx: &App) {
        if let Some(index) = found_fonts(cx).and_then(|found| self.selected_index(&found)) {
            self.scroll.scroll_to_item(index);
        }
    }
}

impl WorkspaceView {
    /// Settings was opened or changed tab: nothing is focused, and `General` looks for the fonts.
    pub(super) fn open_terminal_font_rows(&mut self, cx: &mut Context<Self>) {
        self.terminal_font.focus = None;
        self.terminal_font.scroll = ScrollHandle::new();
        if self.control_plane.settings_section != SettingsSection::General {
            return;
        }
        if self.terminal_font._found.is_none() {
            self.terminal_font._found = Some(cx.observe_global::<FontSearch>(|view, cx| {
                view.terminal_font.reveal_selected(cx);
                cx.notify();
            }));
        }
        start_font_search(cx);
        self.terminal_font.reveal_selected(cx);
    }

    fn apply_highlighted_font(&mut self, cx: &mut Context<Self>) {
        if let Some(family) = self.terminal_font.highlight.take() {
            self.run_font_command(FontCommand::Pick(family), cx);
            cx.notify();
        }
    }

    /// Moves the highlight at once; the font is loaded and saved when the keys rest.
    fn highlight_font(&mut self, family: SharedString, cx: &mut Context<Self>) {
        self.terminal_font.highlight = Some(family);
        self.terminal_font._apply = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor().timer(APPLY_AFTER).await;
            let _ = this.update(cx, Self::apply_highlighted_font);
        }));
    }

    /// Resolves the saved choice again and hands it to every terminal. The runtime debounces the
    /// resizes that follow.
    pub(super) fn apply_terminal_font(&mut self, cx: &mut Context<Self>) {
        let (family, missing) = self
            .terminal_font
            .saved
            .choice
            .resolve_family(|name| is_font_installed(cx.text_system(), name));
        self.terminal_font.family = family;
        self.terminal_font.missing = missing;
        let canvases: Vec<Entity<TerminalCanvas>> = self
            .panes
            .values()
            .map(|entry| entry.canvas.clone())
            .collect();
        for canvas in canvases {
            canvas.update(cx, |canvas, cx| self.terminal_font.apply_to(canvas, cx));
        }
    }

    pub(super) fn run_font_command(&mut self, command: FontCommand, cx: &mut Context<Self>) {
        let size = self.terminal_font.saved.choice.size();
        let unsaved = self.layout_pending();
        let next_size = match command {
            FontCommand::Bigger => size.saturating_add(1),
            FontCommand::Smaller => size.saturating_sub(1),
            FontCommand::DefaultSize => DEFAULT_TERMINAL_TEXT_SIZE,
            FontCommand::Pick(family) => {
                self.terminal_font.highlight = None;
                if family == self.terminal_font.family && self.terminal_font.missing.is_none() {
                    return;
                }
                self.terminal_font
                    .saved
                    .choose(|choice| choice.font_family = Some(family.into()), unsaved);
                self.apply_terminal_font(cx);
                self.schedule_ui_state_save();
                return;
            }
        }
        .clamp(MIN_TERMINAL_TEXT_SIZE, MAX_TERMINAL_TEXT_SIZE);
        if next_size == size {
            return;
        }
        self.terminal_font
            .saved
            .choose(|choice| choice.font_size = Some(next_size), unsaved);
        self.apply_terminal_font(cx);
        self.schedule_ui_state_save();
    }

    /// `Tab`, arrows, `Home` and `End` on the `TERMINAL` rows of Settings. `false` leaves the key
    /// to the sheet.
    pub(super) fn handle_terminal_font_key(
        &mut self,
        key: &str,
        mods: &Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.control_plane.settings_section != SettingsSection::General
            || mods.platform
            || mods.control
            || mods.alt
        {
            return false;
        }
        if key == "tab" {
            let next = match (self.terminal_font.focus, mods.shift) {
                (None, false) | (Some(FontControl::Family), _) => FontControl::Size,
                (None, true) | (Some(FontControl::Size), _) => FontControl::Family,
            };
            self.terminal_font.focus = Some(next);
            // The rows are the first of the tab.
            self.settings_scroll.set_offset(point(px(0.0), px(0.0)));
            return true;
        }
        match (self.terminal_font.focus, key) {
            (Some(FontControl::Size), "left" | "down" | "-") => {
                self.run_font_command(FontCommand::Smaller, cx);
            }
            (Some(FontControl::Size), "right" | "up" | "+" | "=") => {
                self.run_font_command(FontCommand::Bigger, cx);
            }
            (Some(FontControl::Size), "0") => {
                self.run_font_command(FontCommand::DefaultSize, cx);
            }
            (Some(FontControl::Family), "up" | "down" | "home" | "end") => {
                let Some(families) = found_fonts(cx) else {
                    return true;
                };
                let last = families.len().saturating_sub(1);
                let at = self.terminal_font.selected_index(&families).unwrap_or(0);
                let next = match key {
                    "up" => at.saturating_sub(1),
                    "down" => at.saturating_add(1).min(last),
                    "home" => 0,
                    _ => last,
                };
                if let Some(family) = families.get(next) {
                    self.highlight_font(family.clone(), cx);
                    self.terminal_font.scroll.scroll_to_item(next);
                }
            }
            (Some(FontControl::Family), "enter") if self.terminal_font.highlight.is_some() => {
                self.apply_highlighted_font(cx);
            }
            _ => return false,
        }
        true
    }
}
