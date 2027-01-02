//! Applies the terminal's font and text size to every open terminal.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, Context, Entity, Global, ScrollHandle, SharedString, Subscription, Task, WeakEntity,
};
use termoth_ui::TerminalCanvas;

use super::WorkspaceView;
use crate::state_persist::Choice;
use crate::terminal_font::{
    DEFAULT_TERMINAL_TEXT_SIZE, FontCommand, MAX_TERMINAL_TEXT_SIZE, MIN_TERMINAL_TEXT_SIZE,
    SavedTerminalFont, TerminalFontChoice, is_font_installed, monospaced_families,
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

pub(super) fn found_fonts(cx: &App) -> Option<Rc<[SharedString]>> {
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
    pub(super) family: SharedString,
    pub(super) missing: Option<SharedString>,
    /// The family the arrows are on, not applied yet.
    pub(super) highlight: Option<SharedString>,
    _apply: Option<Task<()>>,
    _found: Option<Subscription>,
    pub(super) scroll: ScrollHandle,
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
            scroll: ScrollHandle::new(),
        }
    }

    pub(super) fn apply_to(&self, canvas: &mut TerminalCanvas, cx: &mut Context<TerminalCanvas>) {
        canvas.set_font_size(f32::from(self.saved.choice.size()), cx);
        canvas.set_font_family(self.family.clone(), cx);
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
    /// Settings shows the font: looks for those installed.
    pub(super) fn open_terminal_font_rows(&mut self, rewind: bool, cx: &mut Context<Self>) {
        if rewind {
            self.win.terminal_font.scroll = ScrollHandle::new();
        }
        if self.win.terminal_font._found.is_none() {
            self.win.terminal_font._found = Some(cx.observe_global::<FontSearch>(|view, cx| {
                view.win.terminal_font.reveal_selected(cx);
                cx.notify();
            }));
        }
        start_font_search(cx);
        if rewind {
            self.win.terminal_font.reveal_selected(cx);
        }
    }

    pub(super) fn apply_highlighted_font(&mut self, cx: &mut Context<Self>) {
        if let Some(family) = self.win.terminal_font.highlight.take() {
            self.run_font_command(FontCommand::Pick(family), cx);
            cx.notify();
        }
    }

    /// Moves the highlight at once; the font is loaded and saved when the keys rest.
    pub(super) fn highlight_font(&mut self, family: SharedString, cx: &mut Context<Self>) {
        self.win.terminal_font.highlight = Some(family);
        self.win.terminal_font._apply = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor().timer(APPLY_AFTER).await;
            let _ = this.update(cx, Self::apply_highlighted_font);
        }));
    }

    /// Records the font the arrows are on before the keys have rested, for a window about to go:
    /// nothing is drawn with it.
    pub(super) fn record_highlighted_font(&mut self) {
        let Some(family) = self.win.terminal_font.highlight.take() else {
            return;
        };
        if family == self.win.terminal_font.family && self.win.terminal_font.missing.is_none() {
            return;
        }
        let family = String::from(family);
        let unsaved = self.save_choice(Choice::FontFamily, &family);
        self.win
            .terminal_font
            .saved
            .choose(|choice| choice.font_family = Some(family), unsaved);
    }

    /// Resolves the saved choice again and hands it to every terminal. The runtime debounces the
    /// resizes that follow.
    pub(super) fn apply_terminal_font(&mut self, cx: &mut Context<Self>) {
        let (family, missing) = self
            .win
            .terminal_font
            .saved
            .choice
            .resolve_family(|name| is_font_installed(cx.text_system(), name));
        self.win.terminal_font.family = family;
        self.win.terminal_font.missing = missing;
        let canvases: Vec<Entity<TerminalCanvas>> = self
            .shared
            .read(cx)
            .panes
            .values()
            .map(|entry| entry.canvas.clone())
            .collect();
        for canvas in canvases {
            canvas.update(cx, |canvas, cx| self.win.terminal_font.apply_to(canvas, cx));
        }
    }

    pub(super) fn run_font_command(&mut self, command: FontCommand, cx: &mut Context<Self>) {
        let size = self.win.terminal_font.saved.choice.size();
        let next_size = match command {
            FontCommand::Bigger => size.saturating_add(1),
            FontCommand::Smaller => size.saturating_sub(1),
            FontCommand::DefaultSize => DEFAULT_TERMINAL_TEXT_SIZE,
            FontCommand::Pick(family) => {
                self.win.terminal_font.highlight = None;
                if family == self.win.terminal_font.family
                    && self.win.terminal_font.missing.is_none()
                {
                    return;
                }
                let family = String::from(family);
                let unsaved = self.save_choice(Choice::FontFamily, &family);
                self.win
                    .terminal_font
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
        self.win
            .terminal_font
            .saved
            .choose(|choice| choice.font_size = Some(next_size), unsaved);
        self.apply_terminal_font(cx);
    }
}
