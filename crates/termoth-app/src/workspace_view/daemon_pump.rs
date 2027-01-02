//! Takes what the daemon says, one event after the other: into [`SharedState`] once, then what it
//! asks of the windows, in order, before the next event is looked at.
//!
//! It runs for the process, outside every window, model and view, so each of them is free to be
//! read and updated in turn.

use gpui::{AnyWindowHandle, App, Entity, Task, WeakEntity, Window};

use super::notifications::{in_clicked_window, sync_notifications};
use super::shared_state::SharedState;
use super::window_effects::WindowEffect;
use super::{Context, DaemonConnectionState, PID_POLL_INTERVAL, WorkspaceView};
use crate::app_model::{AppModel, WindowKey};
use crate::runtime::DaemonUiEvent;

const MAX_DAEMON_EVENT_BATCH: usize = 32;

/// Where the effects for a window are delivered.
#[derive(Debug, Clone)]
pub(crate) struct WindowAddress {
    pub(super) handle: AnyWindowHandle,
    pub(super) view: WeakEntity<WorkspaceView>,
}

/// A window that is open during a batch.
struct OpenWindow {
    key: WindowKey,
    handle: AnyWindowHandle,
    view: Entity<WorkspaceView>,
    /// A dialog in it awaited an answer before the event.
    awaited: bool,
}

impl OpenWindow {
    /// `false` when the window has closed.
    fn update(
        &self,
        cx: &mut App,
        change: impl FnOnce(&mut WorkspaceView, &mut Window, &mut Context<WorkspaceView>),
    ) -> bool {
        let updated = self.handle.update(cx, |_, window, cx| {
            self.view.update(cx, |view, cx| change(view, window, cx));
        });
        if let Err(err) = &updated {
            tracing::debug!(error = %err, "a window closed before it heard of a daemon event");
        }
        updated.is_ok()
    }
}

/// Runs until the daemon's channel, the model or the state is gone.
pub(crate) fn pump_daemon_events(
    shared: WeakEntity<SharedState>,
    model: WeakEntity<AppModel>,
    events: async_channel::Receiver<DaemonUiEvent>,
    cx: &App,
) -> Task<()> {
    cx.spawn(async move |cx| {
        // Kept from batch to batch, so that a frame of output allocates nothing for them.
        let mut batch = Vec::with_capacity(MAX_DAEMON_EVENT_BATCH);
        let mut windows = Vec::new();
        let mut effects = Vec::new();
        while let Ok(first) = events.recv().await {
            batch.push(first);
            while batch.len() < MAX_DAEMON_EVENT_BATCH {
                match events.try_recv() {
                    Ok(event) => batch.push(event),
                    Err(_) => break,
                }
            }
            // One update for the batch, so that it draws each window once.
            let alive = cx.update(|cx| {
                let (Some(shared), Some(model)) = (shared.upgrade(), model.upgrade()) else {
                    return false;
                };
                // No window opens or closes inside the update.
                windows.extend(
                    model
                        .read(cx)
                        .windows()
                        .iter()
                        .filter_map(|(key, address)| {
                            Some(OpenWindow {
                                key,
                                handle: address.handle,
                                view: address.view.upgrade()?,
                                awaited: false,
                            })
                        }),
                );
                for event in batch.drain(..) {
                    take_event(event, &shared, &model, &mut windows, &mut effects, cx);
                }
                // Not held past the update, or a closed window's view would never be released.
                windows.clear();
                true
            });
            if !alive {
                break;
            }
        }
    })
}

/// Asks, once for the process, which processes run in the terminals and what the agents among
/// them report. Runs until the state is gone.
pub(crate) fn poll_pane_processes(shared: WeakEntity<SharedState>, cx: &App) -> Task<()> {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(PID_POLL_INTERVAL).await;
            let asked = shared.read_with(cx, |shared, _| {
                if matches!(shared.daemon_state, DaemonConnectionState::Connected) {
                    shared.daemon.list_pane_pids();
                    if shared.agent_bar.panes.any() {
                        shared.daemon.read_agent_reports();
                    }
                }
            });
            if asked.is_err() {
                break;
            }
        }
    })
}

/// One event, whole: the next one is judged against what this one did to the windows.
fn take_event(
    event: DaemonUiEvent,
    shared: &Entity<SharedState>,
    model: &Entity<AppModel>,
    windows: &mut [OpenWindow],
    effects: &mut Vec<WindowEffect>,
    cx: &mut App,
) {
    // Terminal output is drawn by its own canvas. What else shows it asks for the window:
    // [`WindowEffect::ShowOutput`], and a `RedrawPane` when the grid changes size.
    let output = matches!(
        event,
        DaemonUiEvent::RenderDelta { .. } | DaemonUiEvent::KeyModeChanged { .. }
    );
    for window in &mut *windows {
        window.awaited = window.view.read(cx).awaits_answer();
    }
    shared.update(cx, |shared, cx| {
        shared.handle_daemon_event(event, effects, cx)
    });
    if !output {
        effects.push(WindowEffect::Redraw);
    }
    for effect in effects.drain(..) {
        let abandoned = effect.abandoned();
        if !deliver(effect, model, windows, cx)
            && let Some(abandoned) = abandoned
            && {
                let ends = abandoned.ends(model.read(cx).windows());
                shared.update(cx, |shared, _| shared.abandon_spawn(abandoned, ends))
            }
        {
            deliver(WindowEffect::SpawnNextRecall, model, windows, cx);
        }
    }
    // A window is entered only for a reason: most events are output, and ask nothing of it.
    if shared.read(cx).notifications.awaits_click() {
        in_clicked_window(shared, model, cx, WorkspaceView::open_clicked_notification);
    }
    for open in &*windows {
        open.view
            .update(cx, |view, _| view.note_dialog_gone(open.awaited));
    }
    sync_notifications(shared, model, cx);
}

/// Hands `effect` to the windows it is for. `false` when no window took it.
fn deliver(
    effect: WindowEffect,
    model: &Entity<AppModel>,
    windows: &[OpenWindow],
    cx: &mut App,
) -> bool {
    let mut left = Some(effect);
    let mut taken_by_one = false;
    for (index, open) in windows.iter().enumerate() {
        // Asked for each effect: an earlier one may have moved the pane.
        let taken = left.take_if(|effect| {
            open.view.read(cx).wants(effect, cx)
                && model
                    .read(cx)
                    .windows()
                    .receives(open.key, effect.audience())
        });
        let Some(effect) = taken else {
            if left.is_none() {
                break;
            }
            continue;
        };
        if index + 1 < windows.len() {
            left = effect.for_another_window();
        }
        taken_by_one |= open.update(cx, |view, window, cx| {
            view.apply_window_effect(effect, window, cx);
        });
    }
    taken_by_one
}
