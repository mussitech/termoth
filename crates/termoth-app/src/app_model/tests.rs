use gpui::{Context, Empty, IntoElement, Render, Subscription, TestAppContext, Window};

use super::*;
use crate::state_persist::Choice;

/// Stands for a window: it shows the choices and hears of them as the workspace view does.
struct Probe {
    link: AppLink,
    shown: Choices,
    _events: Subscription,
}

impl Probe {
    fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let shown = model.read(cx).choices().clone();
        let events = cx.subscribe(&model, |this, model, _: &ModelEvent, cx| {
            this.shown = model.read(cx).choices().clone();
            this.link.took(this.shown.clone());
        });
        cx.observe_self(|this, cx| this.link.publish(this.shown.clone(), cx))
            .detach();
        Self {
            link: AppLink::new(model, shown.clone()),
            shown,
            _events: events,
        }
    }
}

impl Render for Probe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[gpui::test]
fn two_windows_share_one_choice_and_never_an_id(cx: &mut TestAppContext) {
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

    first.update(cx, |probe, _, cx| {
        let saver = probe.link.model.read(cx).saver();
        assert!(saver.is_some_and(|saver| saver.save_choice(Choice::PasteWarning, &false)));
        probe.shown.paste_warning = Some(false);
        cx.notify();
    })?;
    cx.run_until_parked();
    assert!(file.exists());
    // Saved by the window that chose; the other one only follows.
    std::fs::remove_file(&file)?;
    second.update(cx, |probe, _, cx| {
        assert_eq!(probe.shown.paste_warning, Some(false));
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
