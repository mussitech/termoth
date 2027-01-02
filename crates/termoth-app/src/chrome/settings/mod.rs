//! The Settings screen: a section list beside the chosen section, in the content area.
//!
//! Every setting is one line of [`registry::SETTINGS`]; what it shows now is a [`RowState`] built
//! by the view. The screen draws both and sends [`SettingsCommand`]s back.

pub mod about;
mod agents;
mod controls;
mod dropdown;
pub mod entry;
pub mod keyboard;
mod levels;
pub(crate) mod nav;
pub(crate) mod preview;
pub mod registry;
pub(crate) mod row;
mod screen;

use std::fmt;

use gpui::{ScrollHandle, SharedString};
use termoth_protocol::ApprovalLevel;

pub use agents::{SettingsHookEventItem, TERMOTH_HOOK_SETUP_COMMAND, format_hook_timing};
pub use registry::{SettingId, SettingKind, SettingsSection};
pub use screen::{SettingsHit, render_settings_screen};

use crate::ask_before_closing::AskBeforeClosing;
use crate::chrome::peer_actions::ForgetAge;
use crate::chrome::{UiAction, UiCallback};
use crate::daemon_settings::DaemonSettingsCommand;
use crate::new_terminals::NewTerminalCommand;
use crate::reduced_motion::MotionChoice;
use crate::terminal_font::FontCommand;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionCommand {
    Notify(bool),
    Motion(MotionChoice),
}

/// What a control asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsCommand {
    Font(FontCommand),
    NewTerminal(NewTerminalCommand),
    Attention(AttentionCommand),
    Daemon(DaemonSettingsCommand),
    ForgetAge(ForgetAge),
    Updates(bool),
    ApprovalLevel(ApprovalLevel),
    AskBeforeClosing(AskBeforeClosing),
    PasteWarning(bool),
    CopyOnSelect(bool),
    ClipboardWrite(bool),
}

/// One choice of a control: `Off` and `On` of a switch, a segment, the `−`, value and `+` of a
/// stepper, a line of a list or of the choices, or the value of a read-only row.
#[derive(Debug, Clone)]
pub struct SettingOption {
    pub label: SharedString,
    /// `None` only shows.
    pub command: Option<SettingsCommand>,
    /// A dimmer text beside the label in a list, under it in the choices.
    pub detail: Option<SharedString>,
    /// The label is drawn in the font of this name.
    pub own_font: bool,
}

impl SettingOption {
    pub fn new(label: impl Into<SharedString>, command: SettingsCommand) -> Self {
        Self {
            label: label.into(),
            command: Some(command),
            detail: None,
            own_font: false,
        }
    }

    pub fn shown(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            command: None,
            detail: None,
            own_font: false,
        }
    }
}

/// What a row shows now.
#[derive(Debug, Clone, Default)]
pub struct RowState {
    pub options: Vec<SettingOption>,
    pub selected: Option<usize>,
    /// The choice the arrows are on, where moving does not apply it.
    pub highlighted: Option<usize>,
    /// Present while the value differs from the default.
    pub reset: Option<SettingsCommand>,
    /// Said instead of the setting's sentence, where the value changes what to say.
    pub note: Option<SharedString>,
    /// A second line under the sentence.
    pub info: Option<SharedString>,
    /// A warning drawn over the sentence.
    pub warning: Option<SharedString>,
    /// A failure drawn over the sentence.
    pub problem: Option<SharedString>,
    /// A list that is still being filled.
    pub loading: Option<SharedString>,
    /// A read-only value that has a state: a dot beside it says whether it is the good one.
    pub healthy: Option<bool>,
    /// Its list is open.
    pub open: bool,
    /// Its control just changed, for the how-manyth time: it moves once.
    pub moved: Option<u32>,
    /// Scroll position of a list.
    pub list_scroll: Option<ScrollHandle>,
}

/// What `About` says about this run.
#[derive(Debug, Clone)]
pub struct AboutModel {
    pub daemon_state: crate::chrome::footer::DaemonConnectionState,
    pub daemon_embedded: bool,
    pub daemon_build: crate::runtime::DaemonBuild,
    pub details_copied: bool,
    /// What is said about newer versions.
    pub update_line: SharedString,
    pub update_found: bool,
    pub update_checking: bool,
}

/// Snapshot passed into [`render_settings_screen`].
#[derive(Debug, Clone)]
pub struct SettingsScreenModel {
    pub open_generation: u64,
    pub animate_enter: bool,
    /// The menu shows icons only, and the search sits on top of the page.
    pub compact: bool,
    pub section: SettingsSection,
    pub query: SharedString,
    /// What the search found, while there is a query.
    pub hits: Vec<SettingsHit>,
    pub cursor: usize,
    pub focus: Option<SettingId>,
    /// The rows of the section, in order.
    pub rows: Vec<(&'static registry::Setting, RowState)>,
    pub hook_events: Vec<SettingsHookEventItem>,
    pub hook_cmd_copied: bool,
    pub about: AboutModel,
    /// Scroll position of the section.
    pub scroll: ScrollHandle,
    /// The section the menu's highlight slides from.
    pub slid_from: Option<SettingsSection>,
    /// Scroll position of the menu.
    pub nav_scroll: ScrollHandle,
    /// The page is too narrow for the approval cards side by side.
    pub stack_levels: bool,
    /// A row is narrower than its widest segmented control, which then takes a second line.
    pub wrap_segments: bool,
    pub preview: preview::TerminalSample,
}

/// Callbacks from the screen into the view.
pub struct SettingsActions {
    pub on_select_section: UiCallback<SettingsSection>,
    pub on_jump: UiCallback<SettingsHit>,
    pub on_command: UiCallback<SettingsCommand>,
    /// Opens the list of a setting, or closes the open one.
    pub on_list: UiCallback<Option<SettingId>>,
    pub on_search: UiAction,
    pub on_copy_hook_command: UiAction,
    pub on_refresh_hooks: UiAction,
    pub on_open_inspector: UiAction,
    pub on_copy_details: UiAction,
    pub on_open_link: UiCallback<&'static str>,
    pub on_check_updates: UiAction,
}

impl fmt::Debug for SettingsActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsActions").finish_non_exhaustive()
    }
}
