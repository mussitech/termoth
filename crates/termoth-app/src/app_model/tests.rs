use gpui::{App, Context, Empty, IntoElement, Render, Subscription, TestAppContext, Window};

use super::*;
use crate::chrome::panel_resize::PanelResize;
use crate::new_terminals::StartFolder;
use crate::state_persist::Choice;

/// Stands for a window: it holds the choices in fields of its own and follows the model through
/// the same [`ShowsChoices`] as the workspace view.
struct Probe {
    link: AppLink,
    panels: PanelResize,
    forget_age: ForgetAge,
    reduced_motion: Option<MotionChoice>,
    system_motion: Option<bool>,
    ask_before_closing: Option<AskBeforeClosing>,
    terminal_font: TerminalFontChoice,
    new_terminals: NewTerminalChoice,
    paste_warning: Option<bool>,
    copy_on_select: Option<bool>,
    clipboard_write: Option<bool>,
    notify: bool,
    _events: Subscription,
}

impl Probe {
    fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let events = cx.subscribe(&model, |this, model, _: &ModelEvent, cx| {
            this.take_choices(model.read(cx).choices().clone(), cx);
        });
        cx.observe_self(Self::publish_choices).detach();
        let mut probe = Self {
            link: AppLink::new(model, Choices::default()),
            panels: PanelResize::default(),
            forget_age: ForgetAge::default(),
            reduced_motion: None,
            system_motion: None,
            ask_before_closing: None,
            terminal_font: TerminalFontChoice::default(),
            new_terminals: NewTerminalChoice::default(),
            paste_warning: None,
            copy_on_select: None,
            clipboard_write: None,
            notify: false,
            _events: events,
        };
        probe.join_model(cx);
        probe
    }

    fn choose_everything(&mut self) {
        self.panels.widths.sidebar_width = Some(300);
        self.forget_age = ForgetAge::Month;
        self.reduced_motion = Some(MotionChoice::On);
        self.system_motion = Some(true);
        self.ask_before_closing = Some(AskBeforeClosing::Never);
        self.terminal_font.font_size = Some(18);
        self.new_terminals.start_folder = Some(StartFolder::Home);
        self.paste_warning = Some(false);
        self.copy_on_select = Some(true);
        self.clipboard_write = Some(false);
        self.notify = true;
    }
}

impl ShowsChoices for Probe {
    fn link(&mut self) -> &mut AppLink {
        &mut self.link
    }

    fn choice_fields(&mut self, _: &App) -> ChoiceFields<'_> {
        ChoiceFields {
            panels: &mut self.panels,
            forget_age: &mut self.forget_age,
            reduced_motion: &mut self.reduced_motion,
            system_motion: &mut self.system_motion,
            ask_before_closing: &mut self.ask_before_closing,
            terminal_font: &mut self.terminal_font,
            new_terminals: &mut self.new_terminals,
            paste_warning: &mut self.paste_warning,
            copy_on_select: &mut self.copy_on_select,
            clipboard_write: &mut self.clipboard_write,
            notify: self.notify,
        }
    }

    fn apply_choices(&mut self, _: &Choices, taken: &Choices, _: &mut Context<Self>) {
        // The view reads this one from its file.
        self.notify = taken.notify;
    }
}

impl Render for Probe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[gpui::test]
fn two_windows_share_every_choice_and_never_an_id(cx: &mut TestAppContext) {
    if let Err(err) = share_and_count(cx) {
        panic!("{err}");
    }
}

fn share_and_count(cx: &mut TestAppContext) -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("termoth-model-{}", std::process::id()));
    let file = dir.join("choice-paste_warning");
    let model = cx.new(|_| AppModel::new(Some(dir.join("ui.json"))));
    let first = cx.add_window(|_, cx| Probe::new(model.clone(), cx));
    let second = cx.add_window(|_, cx| Probe::new(model.clone(), cx));

    let chosen = first.update(cx, |probe, _, cx| {
        let saver = probe.link.model.read(cx).saver();
        assert!(saver.is_some_and(|saver| saver.save_choice(Choice::PasteWarning, &false)));
        probe.choose_everything();
        cx.notify();
        probe.shown_choices(cx)
    })?;
    cx.run_until_parked();
    assert!(file.exists());
    // Saved by the window that chose; the other one only follows.
    std::fs::remove_file(&file)?;
    second.update(cx, |probe, _, cx| {
        assert_eq!(probe.shown_choices(cx), chosen);
        cx.notify();
    })?;
    cx.run_until_parked();
    assert!(!file.exists());

    let ids = |probe: &mut Probe, _: &mut Window, cx: &mut Context<Probe>| {
        let ids = probe.link.model.read(cx).ids();
        (ids.project(), ids.tab())
    };
    let one = first.update(cx, ids)?;
    let other = second.update(cx, ids)?;
    assert_ne!(one.0, other.0);
    assert_ne!(one.1, other.1);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
