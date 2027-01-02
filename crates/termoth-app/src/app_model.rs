//! What is the same for every window of the process: one [`AppModel`] entity, whatever the number
//! of windows. What the daemon says lives in an entity of its own, [`SharedState`].
//!
//! A window updates the model. An update of the model never updates a window: it emits
//! [`ModelEvent`] and the windows that subscribe follow in the same turn, so no model or window is
//! updated while it already is. Daemon events reach the windows through a task that the model
//! holds, which runs outside every update of it.

use std::cell::Cell;
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, Task};
use termoth_protocol::PaneId;
use termoth_redact::Redactor;
use termoth_ui::layout::{ProjectId, TabId, WorkspaceTree};

use self::daemon_settings::DaemonSettingsState;
use crate::ask_before_closing::AskBeforeClosing;
use crate::chrome::panel_resize::PanelWidths;
use crate::chrome::peer_actions::ForgetAge;
use crate::new_terminals::NewTerminalChoice;
use crate::reduced_motion::MotionChoice;
use crate::state_persist::{
    PersistedUiState, PersistedWindow, UiStateSaver, default_ui_state_path,
};
use crate::terminal_font::TerminalFontChoice;
use crate::workspace_view::{SharedState, WindowAddress, poll_pane_processes, pump_daemon_events};

mod daemon_settings;
mod live;
mod shows;
mod update;
mod windows;
pub(crate) use shows::{ChoiceFields, ShowsChoices};
pub use windows::WindowKey;
pub(crate) use windows::{Audience, Windows};
#[cfg(test)]
mod tests;

/// The ids of workspaces and tabs, from one counter for the app, so that no two windows give out
/// the same one.
#[derive(Debug, Default)]
pub struct Ids {
    project: Cell<u64>,
    tab: Cell<u64>,
}

impl Ids {
    fn next(counter: &Cell<u64>) -> u64 {
        let next = counter.get().saturating_add(1);
        counter.set(next);
        next
    }

    pub fn project(&self) -> ProjectId {
        ProjectId(Self::next(&self.project))
    }

    pub fn tab(&self) -> TabId {
        TabId(Self::next(&self.tab))
    }
}

macro_rules! choices {
    ($($field:ident: $kind:ty,)*) => {
        /// The choices every window shows.
        #[derive(Debug, Clone, Default, PartialEq)]
        pub struct Choices {
            $(pub $field: $kind,)*
        }

        impl Choices {
            /// Takes from `mine` what a window changed since it was `synced`, and no more: what
            /// it merely has not heard of yet never replaces a later choice.
            fn take_changes(&mut self, mine: &Self, synced: &Self) -> bool {
                let mut changed = false;
                $(
                    if mine.$field != synced.$field && self.$field != mine.$field {
                        self.$field.clone_from(&mine.$field);
                        changed = true;
                    }
                )*
                changed
            }
        }
    };
}

choices! {
    panels: PanelWidths,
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
}

impl From<&PersistedUiState> for Choices {
    fn from(saved: &PersistedUiState) -> Self {
        Self {
            panels: saved.panels,
            forget_age: saved.forget_age,
            reduced_motion: saved.reduced_motion,
            system_motion: None,
            ask_before_closing: saved.ask_before_closing,
            terminal_font: saved.terminal_font.clone(),
            new_terminals: saved.new_terminals.clone(),
            paste_warning: saved.paste_warning,
            copy_on_select: saved.copy_on_select,
            clipboard_write: saved.clipboard_write,
            notify: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelEvent {
    /// [`AppModel::choices`] changed.
    Choices,
    /// New git information is in.
    Git,
    /// A new resource sample is in.
    Monitor,
    /// An action in the window `from` changed the shared asks; `before` is the order of the
    /// blocking ones until then.
    Asks {
        from: WindowKey,
        before: Vec<String>,
    },
    /// The window `from` restarted the daemon: the connection the others show is over.
    ConnectionReset { from: WindowKey },
    /// The window `window` was given terminals it did not ask for.
    Placed {
        window: WindowKey,
        /// One shown where there was no terminal, which is not given the keyboard.
        keyless: Option<PaneId>,
    },
    /// The person asked for a terminal another window holds: that window shows it.
    Show { window: WindowKey, pane: PaneId },
    /// A terminal went from one window to another.
    PaneMoved,
    /// Saved tabs of the window `window` are ready to be shown; `listed` once a list of
    /// terminals has shown them all alive.
    Recalls { window: WindowKey, listed: bool },
}

pub struct AppModel {
    saver: Option<Rc<UiStateSaver>>,
    /// The layout as read when the app started.
    opened: PersistedUiState,
    /// The saved windows no window has taken yet, the front one last.
    unclaimed: Vec<PersistedWindow>,
    choices: Choices,
    /// Whether a window has told what it shows.
    joined: bool,
    redactor: Option<Rc<Redactor>>,
    ids: Rc<Ids>,
    daemon: DaemonSettingsState,
    live: live::Live,
    update: update::UpdateState,
    windows: windows::Windows<WindowAddress>,
    /// From the first window to the last one.
    connected: Option<Connected>,
}

struct Connected {
    shared: Entity<SharedState>,
    _pump: Task<()>,
    _process_poll: Task<()>,
}

impl EventEmitter<ModelEvent> for AppModel {}

impl fmt::Debug for AppModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppModel").finish_non_exhaustive()
    }
}

struct AppModelGlobal(Entity<AppModel>);

impl Global for AppModelGlobal {}

impl AppModel {
    /// The one model of the process, made for its first window.
    pub fn shared(cx: &mut App) -> Entity<Self> {
        if let Some(global) = cx.try_global::<AppModelGlobal>() {
            return global.0.clone();
        }
        let path = match default_ui_state_path() {
            Ok(path) => Some(path),
            Err(err) => {
                tracing::debug!(error = %err, "UI state directory unavailable; running ephemeral");
                None
            }
        };
        let model = cx.new(|cx| {
            let mut model = Self::new(path);
            model.start_live(cx);
            model.start_update_checks(cx);
            model
        });
        cx.set_global(AppModelGlobal(model.clone()));
        model
    }

    /// `path` is the layout file; `None` keeps nothing.
    fn new(path: Option<PathBuf>) -> Self {
        let daemon = DaemonSettingsState::new(path.as_deref());
        let update = update::UpdateState::new(path.as_deref());
        let (opened, saver) =
            path.map_or_else(|| (PersistedUiState::default(), None), UiStateSaver::open);
        let choices = saver.as_ref().map_or_else(
            || Choices::from(&opened),
            |saver| Choices::from(&saver.with_choices(&opened)),
        );
        let redactor = match Redactor::new() {
            Ok(redactor) => Some(Rc::new(redactor)),
            Err(err) => {
                tracing::error!(
                    error = %err,
                    "failed to initialize UI secret redactor; chrome display text will fail closed"
                );
                None
            }
        };
        let mut windows = windows::Windows::default();
        let mut unclaimed = opened.windows.clone();
        unclaimed.sort_by_key(|window| std::cmp::Reverse(window.order));
        for window in &unclaimed {
            windows.reserve(window.id);
        }
        Self {
            saver: saver.map(Rc::new),
            opened,
            unclaimed,
            choices,
            joined: false,
            redactor,
            ids: Rc::default(),
            daemon,
            live: live::Live::default(),
            update,
            windows,
            connected: None,
        }
    }

    #[must_use]
    pub fn saver(&self) -> Option<Rc<UiStateSaver>> {
        self.saver.clone()
    }

    #[must_use]
    pub fn opened(&self) -> &PersistedUiState {
        &self.opened
    }

    #[must_use]
    pub fn choices(&self) -> &Choices {
        &self.choices
    }

    #[must_use]
    pub fn redactor(&self) -> Option<Rc<Redactor>> {
        self.redactor.clone()
    }

    #[must_use]
    pub fn ids(&self) -> Rc<Ids> {
        Rc::clone(&self.ids)
    }

    /// The state the windows share, and with it the daemon connection, made for the first one.
    pub(crate) fn shared_state(&mut self, cx: &mut Context<Self>) -> Entity<SharedState> {
        if let Some(connected) = &self.connected {
            return connected.shared.clone();
        }
        let (state, events) = SharedState::start(self, cx);
        let shared = cx.new(|_| state);
        let pump = pump_daemon_events(shared.downgrade(), cx.weak_entity(), events, cx);
        self.connected = Some(Connected {
            shared: shared.clone(),
            _pump: pump,
            _process_poll: poll_pane_processes(shared.downgrade(), cx),
        });
        shared
    }

    /// A new window, with the saved one it brings back: the front one of those left.
    pub(crate) fn open_window(
        &mut self,
        address: WindowAddress,
    ) -> (WindowKey, Option<PersistedWindow>) {
        let Some(saved) = self.unclaimed.pop() else {
            return (self.windows.open(address), None);
        };
        (self.windows.restore(address, &saved), Some(saved))
    }

    /// The saved window the next window to open brings back.
    pub(crate) fn next_restored(&self) -> Option<&PersistedWindow> {
        self.unclaimed.last()
    }

    /// The saved workspaces are in windows now: a later window brings nothing back.
    pub(crate) fn forget_unclaimed(&mut self) {
        self.unclaimed.clear();
    }

    pub(crate) fn close_window(&mut self, key: WindowKey) {
        self.windows.close(key);
        if self.windows.is_empty() {
            // The connection ends with the last view's handle. Quitting does not always drop the
            // model, and a daemon that runs in this process must be ended.
            self.connected = None;
        }
    }

    pub(crate) fn forget_left_windows(&mut self) {
        self.windows.forget_left();
    }

    /// Takes where the window `key` is. `true` when it moved; the window then saves.
    pub(crate) fn set_place(&mut self, key: WindowKey, place: PersistedWindow) -> bool {
        self.windows.set_place(key, place)
    }

    pub(crate) fn window_activated(&mut self, key: WindowKey) {
        self.windows.activated(key);
    }

    pub(crate) fn windows(&self) -> &windows::Windows<WindowAddress> {
        &self.windows
    }

    /// Changes the tree of the window `key`. Windows hear of it from whoever changes it, so the
    /// model is not notified.
    pub(crate) fn edit_tree<R>(
        &mut self,
        key: WindowKey,
        change: impl FnOnce(&mut WorkspaceTree) -> R,
    ) -> R {
        self.windows.edit_tree(key, change)
    }

    /// For a new window: what it must show. The first one is taken as it is, as only a window
    /// knows what the system and its own files say.
    pub fn join(&mut self, shown: &Choices) -> Choices {
        if !self.joined {
            self.joined = true;
            self.choices.clone_from(shown);
        }
        self.choices.clone()
    }

    /// Takes what a window changed and tells every window. The window has saved it already, so
    /// nothing is written here.
    pub fn publish(&mut self, mine: &Choices, synced: &Choices, cx: &mut Context<Self>) {
        if self.choices.take_changes(mine, synced) {
            cx.emit(ModelEvent::Choices);
        }
    }
}

/// A window's hold on the model.
#[derive(Debug)]
pub struct AppLink {
    pub model: Entity<AppModel>,
    /// The choices the window last showed or told.
    synced: Choices,
}

impl AppLink {
    #[must_use]
    pub fn new(model: Entity<AppModel>, shown: Choices) -> Self {
        Self {
            model,
            synced: shown,
        }
    }

    /// Tells the other windows what this one changed; `mine` is what it shows now.
    pub fn publish(&mut self, mine: Choices, cx: &mut App) {
        if mine == self.synced {
            return;
        }
        self.model
            .update(cx, |model, cx| model.publish(&mine, &self.synced, cx));
        self.synced = mine;
    }

    /// The window now shows `mine`, taken from the model.
    pub fn took(&mut self, mine: Choices) {
        self.synced = mine;
    }
}
