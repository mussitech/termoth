//! How a window stays in step with the model's choices.

use gpui::{App, Context};

use super::{AppLink, Choices};
use crate::ask_before_closing::AskBeforeClosing;
use crate::chrome::panel_resize::PanelResize;
use crate::chrome::peer_actions::ForgetAge;
use crate::new_terminals::NewTerminalChoice;
use crate::reduced_motion::MotionChoice;
use crate::terminal_font::TerminalFontChoice;

/// Where a window holds each of [`Choices`].
pub(crate) struct ChoiceFields<'a> {
    pub panels: &'a mut PanelResize,
    pub forget_age: &'a mut ForgetAge,
    pub reduced_motion: &'a mut Option<MotionChoice>,
    pub system_motion: &'a mut Option<bool>,
    pub ask_before_closing: &'a mut Option<AskBeforeClosing>,
    pub terminal_font: &'a mut TerminalFontChoice,
    pub new_terminals: &'a mut NewTerminalChoice,
    pub paste_warning: &'a mut Option<bool>,
    pub copy_on_select: &'a mut Option<bool>,
    pub clipboard_write: &'a mut Option<bool>,
    /// Read from its own file by [`ShowsChoices::apply_choices`], never assigned from here.
    pub notify: bool,
}

pub(crate) trait ShowsChoices: Sized + 'static {
    fn link(&mut self) -> &mut AppLink;

    fn choice_fields(&mut self, cx: &App) -> ChoiceFields<'_>;

    /// Puts into effect what was just taken; `before` is what the window showed until now.
    fn apply_choices(&mut self, before: &Choices, taken: &Choices, cx: &mut Context<Self>);

    /// What this window shows now.
    fn shown_choices(&mut self, cx: &App) -> Choices {
        let fields = self.choice_fields(cx);
        Choices {
            panels: fields.panels.widths,
            forget_age: *fields.forget_age,
            reduced_motion: *fields.reduced_motion,
            system_motion: *fields.system_motion,
            ask_before_closing: *fields.ask_before_closing,
            terminal_font: fields.terminal_font.clone(),
            new_terminals: fields.new_terminals.clone(),
            paste_warning: *fields.paste_warning,
            copy_on_select: *fields.copy_on_select,
            clipboard_write: *fields.clipboard_write,
            notify: fields.notify,
        }
    }

    /// Puts a new window in step with the ones already open.
    fn join_model(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown_choices(cx);
        let model = self.link().model.clone();
        let shared = model.update(cx, |model, _| model.join(&shown));
        self.link().took(shown);
        self.take_choices(shared, cx);
    }

    /// Runs after every change of the window, so that no way of choosing is forgotten. A width
    /// being dragged is told when the drag ends.
    fn publish_choices(&mut self, cx: &mut Context<Self>) {
        let mut mine = self.shown_choices(cx);
        if self.choice_fields(cx).panels.dragged().is_some() {
            mine.panels = self.link().synced.panels;
        }
        self.link().publish(mine, cx);
    }

    fn take_choices(&mut self, choices: Choices, cx: &mut Context<Self>) {
        let mine = self.shown_choices(cx);
        if mine == choices {
            self.link().took(mine);
            return;
        }
        let fields = self.choice_fields(cx);
        // A border being dragged here is published when it is let go.
        let dragging = fields.panels.dragged().is_some();
        if !dragging {
            fields.panels.widths = choices.panels;
        }
        *fields.forget_age = choices.forget_age;
        *fields.reduced_motion = choices.reduced_motion;
        *fields.system_motion = choices.system_motion;
        *fields.ask_before_closing = choices.ask_before_closing;
        fields.terminal_font.clone_from(&choices.terminal_font);
        fields.new_terminals.clone_from(&choices.new_terminals);
        *fields.paste_warning = choices.paste_warning;
        *fields.copy_on_select = choices.copy_on_select;
        *fields.clipboard_write = choices.clipboard_write;
        self.apply_choices(&mine, &choices, cx);
        let mut now = self.shown_choices(cx);
        // The dragged width is not told yet.
        if dragging {
            now.panels = choices.panels;
        }
        self.link().took(now);
        cx.notify();
    }
}
