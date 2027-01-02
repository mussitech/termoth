//! Applies the terminal's font and text size to every open terminal.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, Context, Entity, Global, Modifiers, ScrollHandle, SharedString, Subscription, Task,
    WeakEntity, point, px,
};
use termoth_ui::{TerminalCanvas, TermothTheme};

use super::WorkspaceView;
use crate::chrome::scroll_hint::FADE_DEPTH_PX;
use crate::chrome::terminal_font_rows::{FontCommand, TerminalControl, TerminalFontModel};
use crate::control_plane_state::SettingsSection;
use crate::state_persist::Choice;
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
    pub(super) focus: Option<TerminalControl>,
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
        self.open_attention_rows(cx);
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
        self.open_new_terminal_rows(cx);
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

    /// Records the font the arrows are on before the keys have rested, for a window about to go:
    /// nothing is drawn with it.
    pub(super) fn record_highlighted_font(&mut self) {
        let Some(family) = self.terminal_font.highlight.take() else {
            return;
        };
        if family == self.terminal_font.family && self.terminal_font.missing.is_none() {
            return;
        }
        let family = String::from(family);
        let unsaved = self.save_choice(Choice::FontFamily, &family);
        self.terminal_font
            .saved
            .choose(|choice| choice.font_family = Some(family), unsaved);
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
        let next_size = match command {
            FontCommand::Bigger => size.saturating_add(1),
            FontCommand::Smaller => size.saturating_sub(1),
            FontCommand::DefaultSize => DEFAULT_TERMINAL_TEXT_SIZE,
            FontCommand::Pick(family) => {
                self.terminal_font.highlight = None;
                if family == self.terminal_font.family && self.terminal_font.missing.is_none() {
                    return;
                }
                let family = String::from(family);
                let unsaved = self.save_choice(Choice::FontFamily, &family);
                self.terminal_font
                    .saved
                    .choose(|choice| choice.font_family = Some(family), unsaved);
                self.apply_terminal_font(cx);
                return;
            }
        }
        .clamp(MIN_TERMINAL_TEXT_SIZE, MAX_TERMINAL_TEXT_SIZE);
        if next_size == size {
            return;
        }
        let unsaved = self.save_choice(Choice::FontSize, &next_size);
        self.terminal_font
            .saved
            .choose(|choice| choice.font_size = Some(next_size), unsaved);
        self.apply_terminal_font(cx);
    }

    /// Brings the rows of `control` into view: the font ones are the first of the tab, the shell
    /// and folder ones end the same section, and the history is in the next. The `Shell` row may
    /// be taller than what is left, so its
    /// title stays clear of the top fade.
    fn reveal_terminal_control(&self, control: TerminalControl, cx: &App) {
        let hidden = match control {
            TerminalControl::Size | TerminalControl::Family => px(0.0),
            // The second section: enough to show all of it.
            TerminalControl::History | TerminalControl::ApprovalWait => {
                let padding = cx.global::<TermothTheme>().geometry.spacing_md;
                let heights = [0, 1]
                    .map(|index| self.settings_scroll.bounds_for_item(index))
                    .into_iter()
                    .flatten()
                    .fold(padding * 3.0, |sum, section| sum + section.size.height);
                (heights - self.settings_scroll.bounds().size.height).max(px(0.0))
            }
            TerminalControl::Shell | TerminalControl::Folder => {
                let padding = cx.global::<TermothTheme>().geometry.spacing_md;
                self.settings_scroll
                    .bounds_for_item(0)
                    .map_or(px(0.0), |section| {
                        let below = section.size.height + padding * 2.0
                            - self.settings_scroll.bounds().size.height;
                        let mut hidden = below.max(px(0.0));
                        let row = self.new_terminals.row.bounds();
                        if control == TerminalControl::Shell && row.size.height > px(0.0) {
                            let top = row.top()
                                - self.settings_scroll.bounds().top()
                                - self.settings_scroll.offset().y;
                            hidden = hidden.min((top - px(FADE_DEPTH_PX)).max(px(0.0)));
                        }
                        hidden
                    })
            }
        };
        self.settings_scroll.set_offset(point(px(0.0), -hidden));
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
            use TerminalControl::{ApprovalWait, Family, Folder, History, Shell, Size};
            let next = match (self.terminal_font.focus, mods.shift) {
                (None | Some(ApprovalWait), false) | (Some(Family), true) => Size,
                (Some(Size), false) | (Some(Shell), true) => Family,
                (Some(Family), false) | (Some(Folder), true) => Shell,
                (Some(Shell), false) | (Some(History), true) => Folder,
                (Some(Folder), false) | (Some(ApprovalWait), true) => History,
                (Some(History), false) | (None | Some(Size), true) => ApprovalWait,
            };
            self.terminal_font.focus = Some(next);
            self.reveal_terminal_control(next, cx);
            return true;
        }
        match (self.terminal_font.focus, key) {
            (Some(TerminalControl::Size), "left" | "down" | "-") => {
                self.run_font_command(FontCommand::Smaller, cx);
            }
            (Some(TerminalControl::Size), "right" | "up" | "+" | "=") => {
                self.run_font_command(FontCommand::Bigger, cx);
            }
            (Some(TerminalControl::Size), "0") => {
                self.run_font_command(FontCommand::DefaultSize, cx);
            }
            (Some(TerminalControl::Family), "up" | "down" | "home" | "end") => {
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
            (Some(TerminalControl::Shell), "up" | "down" | "home" | "end") => {
                self.step_shell(key, cx);
            }
            (Some(TerminalControl::Folder), "left" | "right" | "up" | "down" | "home" | "end") => {
                self.step_start_folder(key, cx);
            }
            (Some(TerminalControl::History), "left" | "right" | "up" | "down" | "home" | "end") => {
                self.step_history(key, cx);
            }
            (
                Some(TerminalControl::ApprovalWait),
                "left" | "right" | "up" | "down" | "home" | "end",
            ) => {
                self.step_approval_wait(key, cx);
            }
            (Some(TerminalControl::Family), "enter") if self.terminal_font.highlight.is_some() => {
                self.apply_highlighted_font(cx);
            }
            _ => return false,
        }
        true
    }
}
