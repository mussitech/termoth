use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::reduced_motion::{MotionChoice, saved_motion};
use serde::{Deserialize, Serialize};
use termoth_redact::Redactor;
use termoth_theme::WorkspaceColor;
use termoth_ui::layout::{MAX_WORKSPACE_NAME_CHARS, WorkspaceTree};
use thiserror::Error;

use crate::ask_before_closing::AskBeforeClosing;
use crate::before_save::Before;
use crate::chrome::panel_resize::PanelWidths;
use crate::chrome::peer_actions::ForgetAge;
use crate::chrome::{sanitize_display_text, sanitize_display_text_opt};
use crate::new_terminals::NewTerminalChoice;
use crate::runtime::{DaemonStamp, same_daemon};
use crate::session_memory::{RememberedSession, lenient_sessions};
use crate::tab_recall::{SplitStep, encode_split, lenient, tabs_to_recall};
use crate::terminal_font::TerminalFontChoice;

mod set_aside;
mod window_layout;
pub use window_layout::{MAX_PERSISTED_WINDOWS, PersistedWindow};

/// Maximum persisted `workspace-ui.json` payload size in bytes (`256 KiB`).
pub const MAX_UI_STATE_BYTES: usize = 256 * 1024;

/// Current JSON schema version for persisted workspace UI state.
pub const UI_STATE_SCHEMA_VERSION: u32 = 1;

/// Maximum number of workspaces retained in persisted UI state.
pub const MAX_PERSISTED_WORKSPACES: usize = 128;

/// Maximum number of tabs retained per persisted workspace.
pub const MAX_PERSISTED_TABS_PER_WORKSPACE: usize = 256;

/// Maximum number of pane IDs/titles retained per persisted tab.
pub const MAX_PERSISTED_PANES_PER_TAB: usize = 64;

/// Maximum Unicode scalar count for persisted workspace root paths.
const MAX_PERSISTED_PATH_CHARS: usize = 1024;

/// Reads tried while other windows keep replacing the file.
const CHANGED_READ_ATTEMPTS: usize = 3;

/// Default debounce duration coalescing rapid workspace UI mutations off the UI thread.
const DEFAULT_SAVE_DEBOUNCE: Duration = Duration::from_millis(250);

/// Longest a quit waits for the last write.
const QUIT_WRITE_TIMEOUT: Duration = Duration::from_millis(500);

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);
static UI_STATE_REDACTOR: OnceLock<Option<Redactor>> = OnceLock::new();

fn shared_redactor() -> Result<&'static Redactor, StatePersistError> {
    UI_STATE_REDACTOR
        .get_or_init(|| match Redactor::new() {
            Ok(redactor) => Some(redactor),
            Err(err) => {
                tracing::error!(
                    error = %err,
                    "failed to initialize UI state persistence secret redactor"
                );
                None
            }
        })
        .as_ref()
        .ok_or(StatePersistError::RedactorUnavailable)
}

/// Errors returned while validating, reading, or atomically writing `workspace-ui.json`.
#[derive(Debug, Error)]
pub enum StatePersistError {
    #[error("could not resolve Termoth user state directory")]
    MissingStateDir,
    #[error("secret redactor is unavailable; refusing unredacted UI state persistence")]
    RedactorUnavailable,
    #[error("unsafe UI state path `{}`: {reason}", .path.display())]
    UnsafePath { path: PathBuf, reason: &'static str },
    #[error(
        "insecure permissions {mode:#05o} on `{}` (expected owner-only {expected:#05o})",
        .path.display()
    )]
    InsecurePermissions {
        path: PathBuf,
        mode: u32,
        expected: u32,
    },
    #[error("UI state file exceeds maximum allowed size of {max} bytes")]
    FileTooLarge { max: usize },
    #[error("UI state file `{}` changed while it was read", .path.display())]
    ChangedDuringRead { path: PathBuf },
    #[error("unsupported UI state schema version {found} (supported {supported})")]
    UnsupportedVersion { found: u32, supported: u32 },
    #[error("filesystem I/O error at `{}`: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to parse or serialize UI state JSON: {0}")]
    Json(#[from] serde_json::Error),
}

impl StatePersistError {
    /// A fixed name for logs, which must not carry the local path.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::MissingStateDir => "missing state directory",
            Self::RedactorUnavailable => "redactor unavailable",
            Self::UnsafePath { .. } => "unsafe path",
            Self::InsecurePermissions { .. } => "insecure permissions",
            Self::FileTooLarge { .. } => "file too large",
            Self::ChangedDuringRead { .. } => "changed while read",
            Self::UnsupportedVersion { .. } => "unsupported version",
            Self::Io { .. } => "io",
            Self::Json(_) => "json",
        }
    }
}

/// Persisted customization for a single tab inside a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PersistedTab {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_title: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub pane_ids: Vec<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pane_titles: BTreeMap<u64, String>,
    /// Agent session of each terminal, to offer it again once that terminal is gone.
    #[serde(
        default,
        deserialize_with = "lenient_sessions",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub sessions: BTreeMap<u64, RememberedSession>,
    /// The tab its workspace was showing.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "is_false"
    )]
    pub selected: bool,
    /// Place among its workspace's tabs, while it waits in `recall`.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub position: Option<usize>,
    /// Split tree; empty for a single terminal.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub layout: Vec<SplitStep>,
    /// Local folder each terminal was in.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub pane_dirs: BTreeMap<u64, String>,
    /// Terminals already opened again while the tab waits in `recall`, by the one they stand for.
    /// Ids of the daemon the file names.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub opened: BTreeMap<u64, u64>,
    /// Tag each terminal still to be opened is asked for with. Written before the request, so
    /// that the terminal is known even if the answer never came.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub asked: BTreeMap<u64, u64>,
}

impl PersistedTab {
    /// Bounds the terminals and drops what was saved about any other.
    fn keep_listed_panes(&mut self) {
        self.pane_ids.truncate(MAX_PERSISTED_PANES_PER_TAB);
        let listed: BTreeSet<u64> = self.pane_ids.iter().copied().collect();
        self.sessions.retain(|pane, _| listed.contains(pane));
        self.opened.retain(|pane, _| listed.contains(pane));
        self.asked.retain(|pane, _| listed.contains(pane));
    }
}

fn is_false(value: &bool) -> bool {
    !value
}

/// Most nodes a tab's split tree can have.
const MAX_SPLIT_STEPS: usize = MAX_PERSISTED_PANES_PER_TAB * 2;

/// Persisted customization for a single sidebar workspace section.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PersistedWorkspace {
    pub name: String,
    pub root_path: String,
    #[serde(default = "default_color_key")]
    pub color: String,
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub tabs: Vec<PersistedTab>,
    /// Tabs of a daemon that is gone, until their terminals are opened again. Their pane ids
    /// only tie a terminal to what was saved about it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recall: Vec<PersistedTab>,
    /// Id of its window among [`PersistedUiState::windows`]; none while there is one window.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub window: Option<u32>,
}

impl PersistedWorkspace {
    /// Resolves the persisted color key into a valid [`WorkspaceColor`], defaulting safely on
    /// unknown values.
    #[must_use]
    pub fn resolved_color(&self) -> WorkspaceColor {
        WorkspaceColor::from_key(&self.color).unwrap_or_default()
    }
}

fn default_color_key() -> String {
    WorkspaceColor::Default.as_str().to_owned()
}

/// Root document serialized atomically to `workspace-ui.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedUiState {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default)]
    pub workspaces: Vec<PersistedWorkspace>,
    /// The windows; none means one window holding every workspace.
    #[serde(
        default,
        deserialize_with = "window_layout::lenient_windows",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub windows: Vec<PersistedWindow>,
    /// Daemon instance the saved pane ids belong to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_instance: Option<u64>,
    /// Process id of that daemon, only when it reports no instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_pid: Option<u32>,
    /// `false` only for a file written before the daemon was recorded, even as unknown.
    #[serde(default)]
    pub daemon_stamped: bool,
    /// Panel widths chosen by dragging their borders.
    #[serde(flatten)]
    pub panels: PanelWidths,
    /// Age "Forget N closed" starts at.
    #[serde(default)]
    pub forget_age: ForgetAge,
    /// Reduced Motion as the person chose it; absent until they do.
    #[serde(
        default,
        deserialize_with = "saved_motion",
        skip_serializing_if = "Option::is_none"
    )]
    pub reduced_motion: Option<MotionChoice>,
    /// When closing and quitting ask, as the person chose it; absent until they do.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub ask_before_closing: Option<AskBeforeClosing>,
    /// The terminal's font and text size, as the person chose them.
    #[serde(flatten)]
    pub terminal_font: TerminalFontChoice,
    /// The shell and folder of new terminals, as the person chose them.
    #[serde(flatten)]
    pub new_terminals: NewTerminalChoice,
    /// "Warn before pasting several lines", absent until the person chooses.
    #[serde(
        default,
        deserialize_with = "switch_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub paste_warning: Option<bool>,
    /// "Copy on select", absent until the person chooses.
    #[serde(
        default,
        deserialize_with = "switch_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub copy_on_select: Option<bool>,
    /// "Programs may write the clipboard".
    #[serde(
        default,
        deserialize_with = "switch_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub clipboard_write: Option<bool>,
}

/// A value that is not on or off leaves the choice unmade, and the layout readable.
fn switch_or_none<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    Ok(serde_json::Value::deserialize(deserializer)?.as_bool())
}

/// A saved choice of one window, on or off unless said otherwise. While `None` the default stands.
#[derive(Debug, Default)]
pub struct SavedSwitch<T = bool> {
    pub choice: Option<T>,
    keep_over_load: bool,
}

impl<T: Copy> SavedSwitch<T> {
    #[must_use]
    pub fn new(choice: Option<T>) -> Self {
        Self {
            choice,
            keep_over_load: false,
        }
    }

    /// `unsaved` makes the next [`Self::load`] keep this choice.
    pub fn choose(&mut self, value: T, unsaved: bool) {
        self.choice = Some(value);
        self.keep_over_load |= unsaved;
    }

    /// Takes the choice of a loaded layout. A layout without one never clears a choice.
    pub fn load(&mut self, stored: Option<T>) -> Option<T> {
        if !std::mem::take(&mut self.keep_over_load) {
            self.choice = stored.or(self.choice);
        }
        self.choice
    }
}

fn default_schema_version() -> u32 {
    UI_STATE_SCHEMA_VERSION
}

impl Default for PersistedUiState {
    fn default() -> Self {
        Self {
            version: UI_STATE_SCHEMA_VERSION,
            workspaces: Vec::new(),
            windows: Vec::new(),
            daemon_instance: None,
            daemon_pid: None,
            daemon_stamped: true,
            panels: PanelWidths::default(),
            forget_age: ForgetAge::default(),
            reduced_motion: None,
            ask_before_closing: None,
            terminal_font: TerminalFontChoice::default(),
            new_terminals: NewTerminalChoice::default(),
            paste_warning: None,
            copy_on_select: None,
            clipboard_write: None,
        }
    }
}

impl PersistedUiState {
    /// Captures a bounded, redacted snapshot of the live [`WorkspaceTree`] ready for background
    /// serialization (never performs disk I/O).
    #[must_use]
    pub fn capture(workspace: &WorkspaceTree, redactor: Option<&Redactor>) -> Self {
        let workspaces = workspace
            .projects()
            .iter()
            .map(|project| {
                let name = sanitize_persisted_label(redactor, &project.name);
                let root_path = sanitize_display_text_opt(
                    redactor,
                    &project.root_path.to_string_lossy(),
                    MAX_PERSISTED_PATH_CHARS,
                );
                let tabs = project
                    .tabs
                    .iter()
                    .take(MAX_PERSISTED_TABS_PER_WORKSPACE)
                    .map(|tab| {
                        let custom_title = tab
                            .custom_title
                            .as_deref()
                            .map(|raw| sanitize_persisted_label(redactor, raw))
                            .filter(|s| !s.is_empty());
                        let pane_ids: Vec<u64> = tab
                            .root
                            .pane_ids()
                            .into_iter()
                            .take(MAX_PERSISTED_PANES_PER_TAB)
                            .map(|id| id.0)
                            .collect();
                        let mut pane_titles = BTreeMap::new();
                        for (&pane_id, title) in
                            tab.pane_titles.iter().take(MAX_PERSISTED_PANES_PER_TAB)
                        {
                            let clean = sanitize_persisted_label(redactor, title);
                            if !clean.is_empty() {
                                pane_titles.insert(pane_id.0, clean);
                            }
                        }
                        PersistedTab {
                            custom_title,
                            pinned: tab.pinned,
                            pane_ids,
                            pane_titles,
                            sessions: BTreeMap::new(),
                            selected: project.active_tab == tab.id,
                            position: None,
                            layout: encode_split(&tab.root),
                            pane_dirs: BTreeMap::new(),
                            opened: BTreeMap::new(),
                            asked: BTreeMap::new(),
                        }
                    })
                    .collect();

                PersistedWorkspace {
                    name,
                    root_path,
                    color: project.color.as_str().to_owned(),
                    collapsed: project.collapsed,
                    active: workspace.active_project_id() == Some(project.id),
                    tabs,
                    recall: Vec::new(),
                    window: None,
                }
            })
            .collect();

        Self {
            version: UI_STATE_SCHEMA_VERSION,
            workspaces,
            windows: Vec::new(),
            daemon_instance: None,
            daemon_pid: None,
            daemon_stamped: true,
            panels: PanelWidths::default(),
            forget_age: ForgetAge::default(),
            reduced_motion: None,
            ask_before_closing: None,
            terminal_font: TerminalFontChoice::default(),
            new_terminals: NewTerminalChoice::default(),
            paste_warning: None,
            copy_on_select: None,
            clipboard_write: None,
        }
    }

    /// Takes the preferences `other` holds, leaving the layout.
    pub fn keep_choices_of(&mut self, other: &Self) {
        self.panels = other.panels;
        self.forget_age = other.forget_age;
        self.reduced_motion = other.reduced_motion;
        self.ask_before_closing = other.ask_before_closing;
        self.terminal_font.clone_from(&other.terminal_font);
        self.new_terminals.clone_from(&other.new_terminals);
        self.paste_warning = other.paste_warning;
        self.copy_on_select = other.copy_on_select;
        self.clipboard_write = other.clipboard_write;
    }

    /// The daemon the saved pane ids belong to.
    #[must_use]
    pub fn daemon_stamp(&self) -> DaemonStamp {
        DaemonStamp {
            instance_id: self.daemon_instance,
            pid: self.daemon_pid,
            old_format: !self.daemon_stamped
                && self.daemon_instance.is_none()
                && self.daemon_pid.is_none(),
        }
    }

    /// Records the daemon the pane ids belong to.
    pub fn set_daemon_stamp(&mut self, stamp: DaemonStamp) {
        self.daemon_instance = stamp.instance_id;
        self.daemon_pid = stamp.pid;
        self.daemon_stamped = true;
    }

    /// Drops every saved tab, and with it every pane id. Workspaces stay, and their tabs are
    /// set aside in `recall` to be opened again.
    pub fn forget_tabs(&mut self) {
        for workspace in &mut self.workspaces {
            workspace.recall = tabs_to_recall(
                std::mem::take(&mut workspace.tabs),
                std::mem::take(&mut workspace.recall),
            );
        }
    }

    /// Redacts, sanitizes, and enforces collection bounds on a [`PersistedUiState`] using an
    /// explicit [`Redactor`].
    #[must_use]
    pub fn normalized_with_redactor(mut self, redactor: &Redactor) -> Self {
        self.version = UI_STATE_SCHEMA_VERSION;
        self.workspaces.truncate(MAX_PERSISTED_WORKSPACES);
        for ws in &mut self.workspaces {
            ws.name = redact_and_cap(redactor, &ws.name, MAX_WORKSPACE_NAME_CHARS);
            ws.root_path = redact_and_cap(redactor, &ws.root_path, MAX_PERSISTED_PATH_CHARS);
            ws.color = ws.resolved_color().as_str().to_owned();
            ws.tabs.truncate(MAX_PERSISTED_TABS_PER_WORKSPACE);
            ws.recall.truncate(MAX_PERSISTED_TABS_PER_WORKSPACE);
            for tab in ws.tabs.iter_mut().chain(&mut ws.recall) {
                tab.custom_title = tab
                    .custom_title
                    .as_deref()
                    .map(|s| redact_and_cap(redactor, s, MAX_WORKSPACE_NAME_CHARS))
                    .filter(|s| !s.is_empty());
                tab.keep_listed_panes();
                let mut clean_titles = BTreeMap::new();
                for (&pane_id, title) in tab.pane_titles.iter().take(MAX_PERSISTED_PANES_PER_TAB) {
                    let clean = redact_and_cap(redactor, title, MAX_WORKSPACE_NAME_CHARS);
                    if !clean.is_empty() {
                        clean_titles.insert(pane_id, clean);
                    }
                }
                tab.pane_titles = clean_titles;
                tab.sessions.retain(|_, session| {
                    redact_and_cap(redactor, &session.name, MAX_WORKSPACE_NAME_CHARS)
                        == session.name
                });
                tab.layout.truncate(MAX_SPLIT_STEPS);
                // A folder the redactor would change no longer names anything: it is left out.
                tab.pane_dirs.retain(|_, dir| {
                    redact_and_cap(redactor, dir, MAX_PERSISTED_PATH_CHARS) == *dir
                });
                while tab.pane_dirs.len() > MAX_PERSISTED_PANES_PER_TAB {
                    tab.pane_dirs.pop_last();
                }
            }
        }
        self.settle_windows();
        self
    }

    /// Sanitizes and enforces collection bounds on a [`PersistedUiState`], failing closed through
    /// the shared [`Redactor`].
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if let Ok(redactor) = shared_redactor() {
            return self.normalized_with_redactor(redactor);
        }
        self.version = UI_STATE_SCHEMA_VERSION;
        self.workspaces.truncate(MAX_PERSISTED_WORKSPACES);
        for ws in &mut self.workspaces {
            ws.name = sanitize_persisted_label(None, &ws.name);
            ws.root_path = sanitize_display_text_opt(None, &ws.root_path, MAX_PERSISTED_PATH_CHARS);
            ws.color = ws.resolved_color().as_str().to_owned();
            ws.tabs.truncate(MAX_PERSISTED_TABS_PER_WORKSPACE);
            ws.recall.truncate(MAX_PERSISTED_TABS_PER_WORKSPACE);
            for tab in ws.tabs.iter_mut().chain(&mut ws.recall) {
                tab.custom_title = tab
                    .custom_title
                    .as_deref()
                    .map(|s| sanitize_persisted_label(None, s))
                    .filter(|s| !s.is_empty());
                tab.keep_listed_panes();
                let mut clean_titles = BTreeMap::new();
                for (&pane_id, title) in tab.pane_titles.iter().take(MAX_PERSISTED_PANES_PER_TAB) {
                    let clean = sanitize_persisted_label(None, title);
                    if !clean.is_empty() {
                        clean_titles.insert(pane_id, clean);
                    }
                }
                tab.pane_titles = clean_titles;
                tab.pane_dirs.clear();
                tab.layout.truncate(MAX_SPLIT_STEPS);
            }
        }
        self.settle_windows();
        self
    }

    /// Looks up the first persisted workspace entry matching `root_path`.
    #[must_use]
    pub fn find_workspace_by_root(&self, root_path: &Path) -> Option<&PersistedWorkspace> {
        let key = root_path.to_string_lossy();
        self.workspaces.iter().find(|ws| ws.root_path == key)
    }
}

/// A preference saved in a file of its own, so that a window writes only what was changed in it.
/// The layout file only carries on what it held before, for those never changed since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    SidebarWidth,
    AgentRosterWidth,
    SettingsNavWidth,
    ForgetAge,
    ReducedMotion,
    FontSize,
    FontFamily,
    TerminalShell,
    StartFolder,
    AskBeforeClosing,
    PasteWarning,
    CopyOnSelect,
    ClipboardWrite,
}

impl Choice {
    const ALL: [Self; 13] = [
        Self::SidebarWidth,
        Self::AgentRosterWidth,
        Self::SettingsNavWidth,
        Self::ForgetAge,
        Self::ReducedMotion,
        Self::FontSize,
        Self::FontFamily,
        Self::TerminalShell,
        Self::StartFolder,
        Self::AskBeforeClosing,
        Self::PasteWarning,
        Self::CopyOnSelect,
        Self::ClipboardWrite,
    ];

    /// Its field in the layout file.
    fn key(self) -> &'static str {
        match self {
            Self::SidebarWidth => "sidebar_width",
            Self::AgentRosterWidth => "agent_roster_width",
            Self::SettingsNavWidth => "settings_nav_width",
            Self::ForgetAge => "forget_age",
            Self::ReducedMotion => "reduced_motion",
            Self::FontSize => "font_size",
            Self::FontFamily => "font_family",
            Self::TerminalShell => "terminal_shell",
            Self::StartFolder => "start_folder",
            Self::AskBeforeClosing => "ask_before_closing",
            Self::PasteWarning => "paste_warning",
            Self::CopyOnSelect => "copy_on_select",
            Self::ClipboardWrite => "clipboard_write",
        }
    }

    fn path(self, ui_state_path: &Path) -> PathBuf {
        ui_state_path.with_file_name(format!("choice-{}", self.key()))
    }
}

/// The layout a new connection is restored from.
///
/// `saved` is the newest written one and wins over `mine`: every window writes the same file, so
/// what a window holds may be older. Tabs holding another daemon's pane ids are dropped.
#[must_use]
pub fn layout_for_connection(
    mine: PersistedUiState,
    saved: Option<&PersistedUiState>,
    connected: DaemonStamp,
    restarted: bool,
) -> PersistedUiState {
    let mut layout = saved.cloned().unwrap_or(mine);
    // With an instance id, a file already written for the new daemon is recognized.
    let restarted_blind = restarted && connected.instance_id.is_none();
    if !same_daemon(layout.daemon_stamp(), connected, restarted_blind) {
        layout.forget_tabs();
    }
    layout.set_daemon_stamp(connected);
    layout
}

fn sanitize_persisted_label(redactor: Option<&Redactor>, raw: &str) -> String {
    sanitize_display_text_opt(redactor, raw, MAX_WORKSPACE_NAME_CHARS)
        .trim()
        .to_owned()
}

fn redact_and_cap(redactor: &Redactor, raw: &str, max_chars: usize) -> String {
    sanitize_display_text(redactor, raw, max_chars)
        .trim()
        .to_owned()
}

/// Resolves Termoth's owner-only `workspace-ui.json` path inside the platform state directory.
///
/// - On Unix: `$XDG_STATE_HOME/termoth/workspace-ui.json` when `XDG_STATE_HOME` is absolute,
///   otherwise `$HOME/.termoth/workspace-ui.json` when `HOME` is absolute.
/// - On Windows: `%LOCALAPPDATA%\termoth\workspace-ui.json` (fallback
///   `%USERPROFILE%\AppData\Local\termoth\workspace-ui.json`) on a local non-UNC disk.
pub fn default_ui_state_path() -> Result<PathBuf, StatePersistError> {
    #[cfg(windows)]
    {
        if let Some(local_app_data) = non_empty_env_os("LOCALAPPDATA") {
            let base = PathBuf::from(local_app_data);
            if is_local_non_unc_absolute(&base) {
                return Ok(base.join("termoth").join("workspace-ui.json"));
            }
        }
        if let Some(user_profile) = non_empty_env_os("USERPROFILE") {
            let base = PathBuf::from(user_profile);
            if is_local_non_unc_absolute(&base) {
                return Ok(base
                    .join("AppData")
                    .join("Local")
                    .join("termoth")
                    .join("workspace-ui.json"));
            }
        }
        Err(StatePersistError::MissingStateDir)
    }

    #[cfg(not(windows))]
    {
        if let Some(xdg_state) = non_empty_env_os("XDG_STATE_HOME") {
            let xdg_path = PathBuf::from(xdg_state);
            if xdg_path.is_absolute() {
                return Ok(xdg_path.join("termoth").join("workspace-ui.json"));
            }
        }
        if let Some(home) = non_empty_env_os("HOME") {
            let home_path = PathBuf::from(home);
            if home_path.is_absolute() {
                return Ok(home_path.join(".termoth").join("workspace-ui.json"));
            }
        }
        Err(StatePersistError::MissingStateDir)
    }
}

fn non_empty_env_os(name: &str) -> Option<std::ffi::OsString> {
    env::var_os(name).filter(|value| !value.is_empty())
}

#[cfg(windows)]
fn is_local_non_unc_absolute(path: &Path) -> bool {
    use std::path::{Component, Prefix};

    if !path.is_absolute() {
        return false;
    }
    if let Some(raw) = path.to_str()
        && (raw.starts_with(r"\\") || raw.starts_with("//"))
    {
        return false;
    }
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    )
}

fn validate_state_path(path: &Path) -> Result<&Path, StatePersistError> {
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        return Err(StatePersistError::UnsafePath {
            path: path.to_path_buf(),
            reason: "state path must include a non-empty file name",
        });
    }
    if !path.is_absolute() {
        return Err(StatePersistError::UnsafePath {
            path: path.to_path_buf(),
            reason: "state path must be absolute",
        });
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};

        let is_local_disk = matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        );
        if !is_local_disk {
            return Err(StatePersistError::UnsafePath {
                path: path.to_path_buf(),
                reason: "state path must reside on a local disk",
            });
        }
    }
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(StatePersistError::UnsafePath {
            path: path.to_path_buf(),
            reason: "state path must have a parent directory",
        });
    };
    Ok(parent)
}

/// Strictly loads, validates, and redacts `workspace-ui.json` from `path`.
///
/// Rejects symlinks, non-regular files, FIFOs/devices, hardlinks/wrong-owner/loose-mode files
/// (Unix), reparse points (Windows), files larger than [`MAX_UI_STATE_BYTES`], and unsupported
/// schema versions (`version != 1`).
pub fn load_ui_state(path: &Path) -> Result<PersistedUiState, StatePersistError> {
    parse_ui_state(&read_state_file(path)?)
}

/// The verified, size-bounded bytes of the state file.
fn read_state_file(path: &Path) -> Result<Vec<u8>, StatePersistError> {
    let parent = validate_state_path(path)?;
    platform_fs::validate_existing_parent_dir(parent)?;
    let file = platform_fs::open_verified_file_for_read(path)?;

    let mut raw = Vec::new();
    let max_plus_one = (MAX_UI_STATE_BYTES as u64).saturating_add(1);
    file.take(max_plus_one)
        .read_to_end(&mut raw)
        .map_err(|source| StatePersistError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if raw.len() > MAX_UI_STATE_BYTES {
        return Err(StatePersistError::FileTooLarge {
            max: MAX_UI_STATE_BYTES,
        });
    }
    Ok(raw)
}

fn parse_ui_state(raw: &[u8]) -> Result<PersistedUiState, StatePersistError> {
    let redactor = shared_redactor()?;
    let parsed: PersistedUiState = serde_json::from_slice(raw)?;
    if parsed.version == 0 || parsed.version > UI_STATE_SCHEMA_VERSION {
        return Err(StatePersistError::UnsupportedVersion {
            found: parsed.version,
            supported: UI_STATE_SCHEMA_VERSION,
        });
    }
    Ok(parsed.normalized_with_redactor(redactor))
}

/// [`read_state_file`], tried again a few times when another window replaced the file mid-read.
/// `None` means there is no file.
pub(crate) fn read_state_file_if_present(
    path: &Path,
) -> Result<Option<Vec<u8>>, StatePersistError> {
    let mut result = read_state_file(path);
    for _ in 1..CHANGED_READ_ATTEMPTS {
        if !matches!(result, Err(StatePersistError::ChangedDuringRead { .. })) {
            break;
        }
        result = read_state_file(path);
    }
    match result {
        Ok(raw) => Ok(Some(raw)),
        Err(StatePersistError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// Fail-open loader used at app startup: returns an empty [`PersistedUiState`] when the file is
/// missing, corrupt, oversized, or rejected for safety.
#[must_use]
pub fn load_ui_state_or_default(path: &Path) -> PersistedUiState {
    let loaded = read_state_file_if_present(path)
        .and_then(|raw| raw.as_deref().map(parse_ui_state).transpose());
    match loaded {
        Ok(state) => state.unwrap_or_default(),
        Err(err) => {
            tracing::warn!(
                kind = err.kind(),
                "could not use workspace-ui.json; starting with defaults"
            );
            PersistedUiState::default()
        }
    }
}

/// Atomically redacts and writes `state` to `path` with owner-only `0o700` directory and `0o600`
/// file permissions (on Unix), rejecting symlink, hardlink, or foreign-owned targets.
pub fn save_ui_state(path: &Path, state: &PersistedUiState) -> Result<(), StatePersistError> {
    write_state_file(path, state).map(drop)
}

/// [`save_ui_state`], returning the bytes now in the file.
fn write_state_file(path: &Path, state: &PersistedUiState) -> Result<Vec<u8>, StatePersistError> {
    let redactor = shared_redactor()?;
    let (payload, _) = encode_ui_state(state.clone().normalized_with_redactor(redactor))?;

    write_private_file(path, &payload)?;
    Ok(payload)
}

/// What the person is told of the limits of the file, which hold for all windows together.
fn over_limit(state: &PersistedUiState) -> Option<&'static str> {
    if state.workspaces.len() > MAX_PERSISTED_WORKSPACES {
        return Some("Not all workspaces are saved: the limit is 128");
    }
    match encode_ui_state(state.clone().normalized()) {
        Ok((_, false)) => None,
        Ok((_, true)) => Some("Window places are not saved: layout too large"),
        Err(StatePersistError::FileTooLarge { .. }) => {
            Some("Tabs are not being saved: layout too large")
        }
        Err(_) => None,
    }
}

/// The bytes of the file, and whether the window layout was given up, which is done before a
/// save is refused.
fn encode_ui_state(mut state: PersistedUiState) -> Result<(Vec<u8>, bool), StatePersistError> {
    let mut payload = serde_json::to_vec_pretty(&state)?;
    let gives_up = payload.len() > MAX_UI_STATE_BYTES && !state.windows.is_empty();
    if gives_up {
        state.drop_windows();
        payload = serde_json::to_vec_pretty(&state)?;
    }
    if payload.len() > MAX_UI_STATE_BYTES {
        return Err(StatePersistError::FileTooLarge {
            max: MAX_UI_STATE_BYTES,
        });
    }
    Ok((payload, gives_up))
}

/// Atomically replaces `path` with `payload`, owner-only, rejecting unsafe targets.
pub(crate) fn write_private_file(path: &Path, payload: &[u8]) -> Result<(), StatePersistError> {
    replace_private_file(path, payload, fs::File::sync_all)
}

/// [`write_private_file`] without waiting for the disk, for what may be lost in a power cut.
pub(crate) fn write_private_cache_file(
    path: &Path,
    payload: &[u8],
) -> Result<(), StatePersistError> {
    replace_private_file(path, payload, |_| Ok(()))
}

fn replace_private_file(
    path: &Path,
    payload: &[u8],
    sync: fn(&fs::File) -> std::io::Result<()>,
) -> Result<(), StatePersistError> {
    let parent = validate_state_path(path)?;
    platform_fs::ensure_owner_only_dir(parent)?;
    platform_fs::reject_unsafe_target_before_write(path)?;

    let (tmp_path, mut tmp_file) = create_unique_temp_file(path, parent)?;
    let write_res = (|| -> Result<(), StatePersistError> {
        platform_fs::harden_open_temp_file(&tmp_path, &tmp_file)?;
        tmp_file
            .write_all(payload)
            .map_err(|source| StatePersistError::Io {
                path: tmp_path.clone(),
                source,
            })?;
        sync(&tmp_file).map_err(|source| StatePersistError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        Ok(())
    })();

    drop(tmp_file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = platform_fs::reject_unsafe_target_before_write(path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(source) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(StatePersistError::Io {
            path: path.to_path_buf(),
            source,
        });
    }

    Ok(())
}

/// Makes `dir` the owner's only, as the folder of the layout file.
pub(crate) fn ensure_private_dir(dir: &Path) -> Result<(), StatePersistError> {
    platform_fs::ensure_owner_only_dir(dir)
}

/// Opens, creating it, a file that is only ever locked, so that a program that may only read the
/// disk cannot lock it unseen: on Unix it cannot open it, and on Windows the open here fails while
/// someone has it open to read.
pub(crate) fn open_lock_file(path: &Path) -> Result<fs::File, StatePersistError> {
    platform_fs::reject_unsafe_target_before_write(path)?;
    platform_fs::open_write_only(path)
}

/// The saved "Check for updates" switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateChoice {
    On,
    Off,
    /// There is a file and what it says is unknown.
    Unreadable,
}

/// The file of the "Check for updates" switch, apart from the layout: every window writes that
/// one whole, and one it cannot use is set aside or stops being saved.
#[must_use]
pub fn update_choice_path(ui_state_path: &Path) -> PathBuf {
    ui_state_path.with_file_name("update-checks")
}

/// No file means on, the default.
#[must_use]
pub fn read_update_choice(path: &Path) -> UpdateChoice {
    match read_state_file_if_present(path) {
        Ok(None) => UpdateChoice::On,
        Ok(Some(raw)) => match raw.trim_ascii() {
            b"on" => UpdateChoice::On,
            b"off" => UpdateChoice::Off,
            _ => UpdateChoice::Unreadable,
        },
        Err(err) => {
            tracing::warn!(kind = err.kind(), "could not read the update check choice");
            UpdateChoice::Unreadable
        }
    }
}

/// Writes the choice at once.
///
/// # Errors
///
/// The file could not be replaced safely.
pub fn write_update_choice(path: &Path, on: bool) -> Result<(), StatePersistError> {
    write_private_file(path, if on { b"on\n" } else { b"off\n" })
}

fn random_temp_nonce(pid: u32, seq: u64) -> (u64, u64) {
    let now_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| dur.as_nanos());
    let mut hi_hasher = RandomState::new().build_hasher();
    hi_hasher.write_u32(pid);
    hi_hasher.write_u64(seq);
    hi_hasher.write_u128(now_nanos);

    let mut lo_hasher = RandomState::new().build_hasher();
    lo_hasher.write_u128(now_nanos);
    lo_hasher.write_u64(seq.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    lo_hasher.write_u32(pid);

    (hi_hasher.finish(), lo_hasher.finish())
}

/// A number no other terminal has been asked for with.
#[must_use]
pub fn random_tag() -> u64 {
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    random_temp_nonce(std::process::id(), seq).0
}

fn create_unique_temp_file(
    target: &Path,
    parent: &Path,
) -> Result<(PathBuf, fs::File), StatePersistError> {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let (nonce_hi, nonce_lo) = random_temp_nonce(pid, seq);
        let tmp_path = parent.join(format!(
            ".{name}.tmp.{pid}.{seq}.{nonce_hi:016x}{nonce_lo:016x}"
        ));
        match platform_fs::open_new_owner_only_file(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(StatePersistError::Io {
                    path: tmp_path,
                    source,
                });
            }
        }
    }
    Err(StatePersistError::UnsafePath {
        path: parent.to_path_buf(),
        reason: "exhausted attempts creating unique temporary state file",
    })
}

#[derive(Default)]
struct SaverState {
    /// Newest scheduled layout, kept until it is on disk or another window replaces the file.
    unsaved: Option<PersistedUiState>,
    /// The worker has not tried to write `unsaved` yet.
    queued: bool,
    /// Write `unsaved` without waiting for more changes.
    urgent: bool,
    /// Counts schedules, so a finished write drops only the layout it wrote.
    revision: u64,
    /// Newest revision the worker wrote or failed to write.
    tried: u64,
    stopped: bool,
    /// Why the file is being left alone instead of saved over.
    hold: Option<set_aside::Hold>,
    /// What the last write left out, or why it wrote nothing.
    over_limit: Option<&'static str>,
    /// An earlier layout kept under this name when a hold ended, until the person is told.
    kept: Option<PathBuf>,
    /// The worker thread has not finished yet.
    running: bool,
}

#[derive(Default)]
struct SaverShared {
    state: Mutex<SaverState>,
    wake: Condvar,
    /// The file as this window last read or wrote it, `None` for no file. Locked across each
    /// read and write, so this window's own write never looks like another window's.
    file: Mutex<Option<Vec<u8>>>,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether another window wrote the file since this one last read or wrote it. Every write
/// replaces the whole file, so its bytes tell; a missing file holds nothing to protect.
fn is_replaced(current: Option<&[u8]>, known: Option<&[u8]>) -> bool {
    current.is_some() && current != known
}

fn drop_superseded(state: &mut SaverState) {
    state.unsaved = None;
    state.queued = false;
    tracing::warn!("workspace-ui.json was replaced by another window; dropped an unsaved layout");
}

/// What [`UiStateSaver::latest`] found.
#[derive(Debug)]
pub struct LatestLayout {
    /// `None` means there is no layout.
    pub state: Option<PersistedUiState>,
    /// An unsaved layout was just dropped because another window replaced the file.
    pub superseded: bool,
}

/// Held by the one window opening the recalled tabs.
#[derive(Debug, Default)]
pub struct RecallClaim {
    /// Never read: dropping it releases the lock.
    _lock: Option<fs::File>,
}

/// The write of one scheduled layout.
#[derive(Clone)]
pub struct LayoutWrite {
    shared: Arc<SaverShared>,
    revision: u64,
}

impl fmt::Debug for LayoutWrite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LayoutWrite")
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl LayoutWrite {
    /// Blocks until the layout is on disk or could not be written, at most
    /// [`QUIT_WRITE_TIMEOUT`]. Never for the UI thread.
    pub fn wait(&self) {
        let guard = lock(&self.shared.state);
        drop(
            self.shared
                .wake
                .wait_timeout_while(guard, QUIT_WRITE_TIMEOUT, |state| {
                    state.running && state.unsaved.is_some() && state.tried < self.revision
                }),
        );
    }
}

/// Non-blocking, debounced background writer for `workspace-ui.json`.
///
/// UI callbacks call [`Self::schedule`] in O(1) without touching the filesystem; a dedicated
/// background thread coalesces rapid updates and atomically writes the latest state to disk.
pub struct UiStateSaver {
    shared: Arc<SaverShared>,
    path: PathBuf,
    /// The preferences still to be saved.
    failed: Mutex<Vec<FailedChoice>>,
    /// The layout found at startup, until [`Self::open`] takes it.
    loaded: PersistedUiState,
}

/// A preference that could not be saved.
struct FailedChoice {
    choice: Choice,
    payload: Vec<u8>,
    before: Before,
}

impl fmt::Debug for UiStateSaver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UiStateSaver")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl UiStateSaver {
    /// Spawns a background debounced persistence thread writing atomically to `path`.
    pub fn spawn(path: PathBuf) -> io::Result<Self> {
        Self::spawn_with_debounce(path, DEFAULT_SAVE_DEBOUNCE)
    }

    /// Spawns a background persistence thread with a custom coalescing debounce interval.
    pub fn spawn_with_debounce(path: PathBuf, debounce: Duration) -> io::Result<Self> {
        let saver = Self::without_worker(path);
        lock(&saver.shared.state).running = true;
        let worker_shared = Arc::clone(&saver.shared);
        let worker_path = saver.path.clone();

        thread::Builder::new()
            .name("termoth-ui-state-saver".to_owned())
            .spawn(move || {
                run_saver_loop(&worker_path, debounce, &worker_shared);
            })?;

        Ok(saver)
    }

    /// [`Self::spawn`] with the layout to start from, read once. Without a saver nothing is
    /// written, and the layout is still shown.
    #[must_use]
    pub fn open(path: PathBuf) -> (PersistedUiState, Option<Self>) {
        match Self::spawn(path.clone()) {
            Ok(mut saver) => (std::mem::take(&mut saver.loaded), Some(saver)),
            Err(err) => {
                tracing::warn!(error = %err, "failed to spawn background UI state saver");
                (load_ui_state_or_default(&path), None)
            }
        }
    }

    fn without_worker(path: PathBuf) -> Self {
        let found = set_aside::open(&path);
        let shared = SaverShared {
            state: Mutex::new(SaverState {
                hold: found.hold,
                ..SaverState::default()
            }),
            file: Mutex::new(found.known),
            ..SaverShared::default()
        };
        Self {
            shared: Arc::new(shared),
            path,
            failed: Mutex::default(),
            loaded: found.state,
        }
    }

    /// What to tell the person while the layout is not being saved.
    #[must_use]
    pub fn hold_notice(&self) -> Option<&'static str> {
        let state = lock(&self.shared.state);
        state.hold.map(set_aside::Hold::notice).or(state.over_limit)
    }

    /// What to tell the person, once, when saving went on after an earlier layout was kept.
    #[must_use]
    pub fn take_kept_notice(&self) -> Option<String> {
        let kept = lock(&self.shared.state).kept.take()?;
        let name = kept.file_name()?.to_string_lossy();
        Some(format!("The earlier layout was kept as {name}"))
    }

    /// The newest layout: one not yet written (waiting or failed), unless another window has
    /// replaced the file since, which drops it; otherwise the file.
    ///
    /// # Errors
    ///
    /// The file exists but could not be read, so what it holds is unknown.
    pub fn latest(&self) -> Result<LatestLayout, StatePersistError> {
        let mut file = lock(&self.shared.file);
        let current = set_aside::read(&self.path)?;
        let mut superseded = false;
        {
            let mut state = lock(&self.shared.state);
            if let Some(unsaved) = state.unsaved.clone() {
                if !is_replaced(current.as_deref(), file.as_deref()) {
                    return Ok(LatestLayout {
                        state: Some(unsaved),
                        superseded,
                    });
                }
                drop_superseded(&mut state);
                superseded = true;
            }
        }
        let state = current.as_deref().map(parse_ui_state).transpose()?;
        *file = current;
        // The file is taken in, so nothing unread is left to hold for.
        lock(&self.shared.state).hold = None;
        Ok(LatestLayout { state, superseded })
    }

    /// Takes the right to open the recalled tabs of this layout file, held until the returned
    /// value is dropped, so two windows never open them twice. `None` while another holds it.
    #[must_use]
    pub fn claim_recall(&self) -> Option<RecallClaim> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(termoth_daemon::UNIX_OPEN_NOFOLLOW_NONBLOCK);
        }
        // A lock that cannot be taken at all must not cost the tabs.
        let Ok(file) = options.open(self.path.with_file_name("recall.lock")) else {
            return Some(RecallClaim::default());
        };
        match file.try_lock() {
            Err(fs::TryLockError::WouldBlock) => None,
            Ok(()) | Err(fs::TryLockError::Error(_)) => Some(RecallClaim { _lock: Some(file) }),
        }
    }

    /// The preferences of `layout`, each taken from its own file when it has one, unless the
    /// save of a later value is still waiting: that one holds. A file that cannot be read leaves
    /// that one preference as `layout` has it. The result holds no workspaces.
    #[must_use]
    pub fn with_choices(&self, layout: &PersistedUiState) -> PersistedUiState {
        let mut only = PersistedUiState::default();
        only.keep_choices_of(layout);
        let merged = serde_json::to_value(&only).and_then(|mut merged| {
            for choice in Choice::ALL {
                if let Some(value) = self.waiting_value(choice) {
                    merged[choice.key()] = value;
                    continue;
                }
                match read_state_file_if_present(&choice.path(&self.path)) {
                    Ok(Some(raw)) => match serde_json::from_slice(&raw) {
                        Ok(value) => merged[choice.key()] = value,
                        Err(_) => tracing::warn!(name = choice.key(), "ignoring a saved choice"),
                    },
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(kind = err.kind(), "could not read a saved choice")
                    }
                }
            }
            serde_json::from_value(merged)
        });
        merged.unwrap_or(only)
    }

    /// The value still to be saved, unless another process has saved one since.
    fn waiting_value(&self, choice: Choice) -> Option<serde_json::Value> {
        lock(&self.failed)
            .iter()
            .find(|waiting| waiting.choice == choice && waiting.before.replaced() != Some(true))
            .and_then(|waiting| serde_json::from_slice(&waiting.payload).ok())
    }

    /// Writes the one preference that changed, at once. `false` when it could not be saved; it is
    /// then kept for [`Self::retry_choices`].
    pub fn save_choice(&self, choice: Choice, value: &impl Serialize) -> bool {
        let payload = match serde_json::to_vec(value) {
            Ok(payload) => payload,
            Err(err) => {
                tracing::warn!(line = err.line(), "could not encode a choice");
                return false;
            }
        };
        let path = choice.path(&self.path);
        let mut failed = lock(&self.failed);
        failed.retain(|other| other.choice != choice);
        // shortcut: a few bytes written on the UI thread, move off it if a slow disk shows.
        match write_private_file(&path, &payload) {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(kind = err.kind(), "failed to save a choice");
                failed.push(FailedChoice {
                    choice,
                    payload,
                    before: Before::of(path),
                });
                false
            }
        }
    }

    /// Whether the last value of `choice` is still to be saved.
    #[must_use]
    pub fn choice_unsaved(&self, choice: Choice) -> bool {
        lock(&self.failed)
            .iter()
            .any(|failed| failed.choice == choice)
    }

    /// Tries the failed saves again. A file written since, by another window, holds a later choice
    /// and is left alone. `true` when one is no longer waiting.
    pub fn retry_choices(&self) -> bool {
        let mut failed = lock(&self.failed);
        let before = failed.len();
        failed.retain(|waiting| {
            let path = waiting.choice.path(&self.path);
            match waiting.before.replaced() {
                Some(true) => false,
                Some(false) => write_private_file(&path, &waiting.payload).is_err(),
                None => true,
            }
        });
        failed.len() != before
    }

    /// Whether a scheduled layout is not on disk yet.
    #[must_use]
    pub fn has_unsaved(&self) -> bool {
        lock(&self.shared.state).unsaved.is_some()
    }

    /// Whether a scheduled layout is still on its way to the disk. A held one is, until it has been
    /// tried; after that it may never get there.
    #[must_use]
    pub fn awaits_write(&self) -> bool {
        let state = lock(&self.shared.state);
        state.unsaved.is_some() && (state.hold.is_none() || state.tried < state.revision)
    }

    /// Schedules an atomic background write of `state` without blocking the UI thread.
    pub fn schedule(&self, state: PersistedUiState) {
        let mut guard = lock(&self.shared.state);
        guard.unsaved = Some(state);
        guard.queued = true;
        guard.revision = guard.revision.wrapping_add(1);
        self.shared.wake.notify_all();
    }

    /// Writes the scheduled layout now: it says what is being opened, which a crash must not lose.
    pub fn hurry(&self) -> LayoutWrite {
        let mut guard = lock(&self.shared.state);
        guard.urgent = guard.queued;
        self.shared.wake.notify_all();
        LayoutWrite {
            shared: Arc::clone(&self.shared),
            revision: guard.revision,
        }
    }

    /// Stops the worker after its last write, waiting at most [`QUIT_WRITE_TIMEOUT`].
    pub fn finish(&self) {
        self.retry_choices();
        let mut guard = lock(&self.shared.state);
        guard.stopped = true;
        self.shared.wake.notify_all();
        drop(
            self.shared
                .wake
                .wait_timeout_while(guard, QUIT_WRITE_TIMEOUT, |state| state.running),
        );
    }
}

impl Drop for UiStateSaver {
    fn drop(&mut self) {
        self.finish();
    }
}

fn run_saver_loop(path: &Path, debounce: Duration, shared: &SaverShared) {
    loop {
        let (queued, stopped) = {
            let mut guard = lock(&shared.state);
            while !guard.queued && !guard.stopped {
                guard = shared
                    .wake
                    .wait(guard)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if guard.queued && !guard.stopped && !guard.urgent && !debounce.is_zero() {
                let (next_guard, _) = shared
                    .wake
                    .wait_timeout(guard, debounce)
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next_guard;
            }
            (guard.queued, guard.stopped)
        };

        if queued {
            write_unsaved(path, shared, false);
        } else if stopped {
            // A failed write gets one more try, unless another window has written since.
            write_unsaved(path, shared, true);
        }
        if stopped {
            break;
        }
    }
    lock(&shared.state).running = false;
    shared.wake.notify_all();
}

/// Writes the newest scheduled layout. A failed write leaves it in place for
/// [`UiStateSaver::latest`]. With `keep_newer_file`, a replaced file is left as it is.
fn write_unsaved(path: &Path, shared: &SaverShared, keep_newer_file: bool) {
    let mut file = lock(&shared.file);
    let (state, revision, hold) = {
        let mut guard = lock(&shared.state);
        guard.queued = false;
        guard.urgent = false;
        let Some(state) = guard.unsaved.clone() else {
            return;
        };
        (state, guard.revision, guard.hold)
    };
    // A held file is not a later write: `make_way` keeps it.
    if keep_newer_file && hold.is_none() {
        match set_aside::read(path) {
            Ok(current) if !is_replaced(current.as_deref(), file.as_deref()) => {}
            Ok(_) => {
                drop_superseded(&mut lock(&shared.state));
                return;
            }
            Err(err) => {
                tracing::warn!(kind = err.kind(), "failed to persist workspace-ui.json");
                return;
            }
        }
    }
    match set_aside::make_way(path, file.as_deref(), hold) {
        Ok(kept) => {
            let mut guard = lock(&shared.state);
            guard.hold = None;
            guard.kept = kept.or(guard.kept.take());
        }
        Err(hold) => {
            let mut guard = lock(&shared.state);
            guard.hold = Some(hold);
            guard.tried = revision;
            shared.wake.notify_all();
            return;
        }
    }
    let left_out = over_limit(&state);
    lock(&shared.state).over_limit = left_out;
    match write_state_file(path, &state) {
        Ok(written) => {
            *file = Some(written);
            let mut guard = lock(&shared.state);
            if guard.revision == revision {
                guard.unsaved = None;
            }
        }
        Err(err) => tracing::warn!(kind = err.kind(), "failed to persist workspace-ui.json"),
    }
    lock(&shared.state).tried = revision;
    shared.wake.notify_all();
}

#[cfg(unix)]
mod platform_fs {
    use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions};
    use std::io::{self, ErrorKind};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    use crate::state_persist::{MAX_UI_STATE_BYTES, StatePersistError};

    const DIR_MODE_OWNER_ONLY: u32 = 0o700;
    const FILE_MODE_OWNER_ONLY: u32 = 0o600;
    const LOCK_FILE_MODE: u32 = 0o200;
    const MODE_BITS_MASK: u32 = 0o7777;
    const DIR_DISALLOWED_BITS: u32 = 0o7077;
    const FILE_DISALLOWED_BITS: u32 = 0o7177;

    fn is_secure_dir_mode(mode: u32) -> bool {
        let masked = mode & MODE_BITS_MASK;
        (masked & DIR_DISALLOWED_BITS) == 0 && (masked & 0o777) == DIR_MODE_OWNER_ONLY
    }

    fn is_secure_file_mode(mode: u32) -> bool {
        let masked = mode & MODE_BITS_MASK;
        (masked & FILE_DISALLOWED_BITS) == 0 && (masked & 0o777) == FILE_MODE_OWNER_ONLY
    }

    pub(super) fn validate_existing_parent_dir(dir: &Path) -> Result<(), StatePersistError> {
        let euid = termoth_daemon::current_effective_uid();
        let meta = fs::symlink_metadata(dir).map_err(|source| StatePersistError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        if meta.file_type().is_symlink() {
            return Err(StatePersistError::UnsafePath {
                path: dir.to_path_buf(),
                reason: "symlinks are not permitted for state directories",
            });
        }
        if !meta.file_type().is_dir() {
            return Err(StatePersistError::UnsafePath {
                path: dir.to_path_buf(),
                reason: "state parent path is not a directory",
            });
        }
        if meta.uid() != euid {
            return Err(StatePersistError::UnsafePath {
                path: dir.to_path_buf(),
                reason: "state directory is not owned by the current effective UID",
            });
        }
        let mode = meta.permissions().mode() & MODE_BITS_MASK;
        if !is_secure_dir_mode(mode) {
            return Err(StatePersistError::InsecurePermissions {
                path: dir.to_path_buf(),
                mode,
                expected: DIR_MODE_OWNER_ONLY,
            });
        }
        Ok(())
    }

    pub(super) fn ensure_owner_only_dir(dir: &Path) -> Result<(), StatePersistError> {
        let euid = termoth_daemon::current_effective_uid();
        match fs::symlink_metadata(dir) {
            Ok(meta) => verify_or_harden_dir(dir, &meta, euid),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                match DirBuilder::new()
                    .recursive(true)
                    .mode(DIR_MODE_OWNER_ONLY)
                    .create(dir)
                {
                    Ok(()) => {}
                    Err(create_err) if create_err.kind() == ErrorKind::AlreadyExists => {}
                    Err(source) => {
                        return Err(StatePersistError::Io {
                            path: dir.to_path_buf(),
                            source,
                        });
                    }
                }
                let meta = fs::symlink_metadata(dir).map_err(|source| StatePersistError::Io {
                    path: dir.to_path_buf(),
                    source,
                })?;
                verify_or_harden_dir(dir, &meta, euid)
            }
            Err(source) => Err(StatePersistError::Io {
                path: dir.to_path_buf(),
                source,
            }),
        }
    }

    fn verify_or_harden_dir(
        dir: &Path,
        meta: &Metadata,
        euid: u32,
    ) -> Result<(), StatePersistError> {
        if meta.file_type().is_symlink() {
            return Err(StatePersistError::UnsafePath {
                path: dir.to_path_buf(),
                reason: "symlinks are not permitted for state directories",
            });
        }
        if !meta.file_type().is_dir() {
            return Err(StatePersistError::UnsafePath {
                path: dir.to_path_buf(),
                reason: "state parent path is not a directory",
            });
        }
        if meta.uid() != euid {
            return Err(StatePersistError::UnsafePath {
                path: dir.to_path_buf(),
                reason: "state directory is not owned by the current effective UID",
            });
        }
        let mode = meta.permissions().mode() & MODE_BITS_MASK;
        if !is_secure_dir_mode(mode) {
            fs::set_permissions(dir, Permissions::from_mode(DIR_MODE_OWNER_ONLY)).map_err(
                |_| StatePersistError::InsecurePermissions {
                    path: dir.to_path_buf(),
                    mode,
                    expected: DIR_MODE_OWNER_ONLY,
                },
            )?;
            let recheck = fs::symlink_metadata(dir).map_err(|source| StatePersistError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
            if recheck.file_type().is_symlink()
                || !recheck.file_type().is_dir()
                || recheck.uid() != euid
            {
                return Err(StatePersistError::UnsafePath {
                    path: dir.to_path_buf(),
                    reason: "state directory changed unexpectedly",
                });
            }
            let verified_mode = recheck.permissions().mode() & MODE_BITS_MASK;
            if !is_secure_dir_mode(verified_mode) {
                return Err(StatePersistError::InsecurePermissions {
                    path: dir.to_path_buf(),
                    mode: verified_mode,
                    expected: DIR_MODE_OWNER_ONLY,
                });
            }
        }
        Ok(())
    }

    pub(super) fn open_verified_file_for_read(path: &Path) -> Result<File, StatePersistError> {
        let euid = termoth_daemon::current_effective_uid();
        let path_meta = fs::symlink_metadata(path).map_err(|source| StatePersistError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        reject_unsafe_file_meta(path, &path_meta, euid, true)?;

        let file = OpenOptions::new()
            .read(true)
            .custom_flags(termoth_daemon::UNIX_OPEN_NOFOLLOW_NONBLOCK)
            .open(path)
            .map_err(|source| {
                if source.raw_os_error() == Some(termoth_daemon::UNIX_ELOOP) {
                    StatePersistError::UnsafePath {
                        path: path.to_path_buf(),
                        reason: "symlinks are not permitted for UI state files",
                    }
                } else {
                    StatePersistError::Io {
                        path: path.to_path_buf(),
                        source,
                    }
                }
            })?;

        let fd_meta = file.metadata().map_err(|source| StatePersistError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        reject_unsafe_file_meta(path, &fd_meta, euid, true)?;

        if (fd_meta.dev(), fd_meta.ino()) != (path_meta.dev(), path_meta.ino()) {
            return Err(StatePersistError::ChangedDuringRead {
                path: path.to_path_buf(),
            });
        }
        if fd_meta.len() > MAX_UI_STATE_BYTES as u64 {
            return Err(StatePersistError::FileTooLarge {
                max: MAX_UI_STATE_BYTES,
            });
        }
        Ok(file)
    }

    pub(super) fn reject_unsafe_target_before_write(path: &Path) -> Result<(), StatePersistError> {
        let euid = termoth_daemon::current_effective_uid();
        match fs::symlink_metadata(path) {
            Ok(meta) => reject_unsafe_file_meta(path, &meta, euid, false),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(StatePersistError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    fn reject_unsafe_file_meta(
        path: &Path,
        meta: &Metadata,
        euid: u32,
        require_owner_only_mode: bool,
    ) -> Result<(), StatePersistError> {
        if meta.file_type().is_symlink() {
            return Err(StatePersistError::UnsafePath {
                path: path.to_path_buf(),
                reason: "symlinks are not permitted for UI state files",
            });
        }
        if !meta.file_type().is_file() {
            return Err(StatePersistError::UnsafePath {
                path: path.to_path_buf(),
                reason: "UI state target is not a regular file",
            });
        }
        // No link left: the file was renamed over after it was opened.
        if meta.nlink() == 0 {
            return Err(StatePersistError::ChangedDuringRead {
                path: path.to_path_buf(),
            });
        }
        if meta.nlink() != 1 {
            return Err(StatePersistError::UnsafePath {
                path: path.to_path_buf(),
                reason: "hardlinked files are not permitted for UI state files",
            });
        }
        if meta.uid() != euid {
            return Err(StatePersistError::UnsafePath {
                path: path.to_path_buf(),
                reason: "UI state file is not owned by the current effective UID",
            });
        }
        if require_owner_only_mode {
            let mode = meta.permissions().mode() & MODE_BITS_MASK;
            if !is_secure_file_mode(mode) {
                return Err(StatePersistError::InsecurePermissions {
                    path: path.to_path_buf(),
                    mode,
                    expected: FILE_MODE_OWNER_ONLY,
                });
            }
        }
        Ok(())
    }

    pub(super) fn open_write_only(path: &Path) -> Result<File, StatePersistError> {
        let failed = |source| StatePersistError::Io {
            path: path.to_path_buf(),
            source,
        };
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(LOCK_FILE_MODE)
            .custom_flags(termoth_daemon::UNIX_OPEN_NOFOLLOW_NONBLOCK)
            .open(path)
            .map_err(failed)?;
        let meta = file.metadata().map_err(failed)?;
        reject_unsafe_file_meta(path, &meta, termoth_daemon::current_effective_uid(), false)?;
        // One that was there before may be readable.
        if meta.permissions().mode() & MODE_BITS_MASK != LOCK_FILE_MODE {
            file.set_permissions(Permissions::from_mode(LOCK_FILE_MODE))
                .map_err(failed)?;
        }
        Ok(file)
    }

    pub(super) fn open_new_owner_only_file(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE_OWNER_ONLY)
            .custom_flags(termoth_daemon::UNIX_OPEN_NOFOLLOW_NONBLOCK)
            .open(path)
    }

    pub(super) fn harden_open_temp_file(path: &Path, file: &File) -> Result<(), StatePersistError> {
        let euid = termoth_daemon::current_effective_uid();
        let meta = file.metadata().map_err(|source| StatePersistError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        reject_unsafe_file_meta(path, &meta, euid, false)?;
        let mode = meta.permissions().mode() & MODE_BITS_MASK;
        if !is_secure_file_mode(mode) {
            file.set_permissions(Permissions::from_mode(FILE_MODE_OWNER_ONLY))
                .map_err(|_| StatePersistError::InsecurePermissions {
                    path: path.to_path_buf(),
                    mode,
                    expected: FILE_MODE_OWNER_ONLY,
                })?;
            let verified = file.metadata().map_err(|source| StatePersistError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            reject_unsafe_file_meta(path, &verified, euid, true)?;
        }
        Ok(())
    }
}

#[cfg(not(unix))]
mod platform_fs {
    use std::fs::{self, File, Metadata, OpenOptions};
    use std::io::{self, ErrorKind};
    use std::path::Path;

    use crate::state_persist::{MAX_UI_STATE_BYTES, StatePersistError};

    #[cfg(windows)]
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    #[cfg(windows)]
    fn is_reparse_point(meta: &Metadata) -> bool {
        use std::os::windows::fs::MetadataExt;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }

    #[cfg(not(windows))]
    fn is_reparse_point(_meta: &Metadata) -> bool {
        false
    }

    fn validate_dir_meta(dir: &Path, meta: &Metadata) -> Result<(), StatePersistError> {
        if meta.file_type().is_symlink() || is_reparse_point(meta) {
            return Err(StatePersistError::UnsafePath {
                path: dir.to_path_buf(),
                reason: "symlinks and reparse points are not permitted for state directories",
            });
        }
        if !meta.file_type().is_dir() {
            return Err(StatePersistError::UnsafePath {
                path: dir.to_path_buf(),
                reason: "state parent path is not a directory",
            });
        }
        Ok(())
    }

    pub(super) fn validate_existing_parent_dir(dir: &Path) -> Result<(), StatePersistError> {
        let meta = fs::symlink_metadata(dir).map_err(|source| StatePersistError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        validate_dir_meta(dir, &meta)
    }

    pub(super) fn ensure_owner_only_dir(dir: &Path) -> Result<(), StatePersistError> {
        match fs::symlink_metadata(dir) {
            Ok(meta) => validate_dir_meta(dir, &meta),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                fs::create_dir_all(dir).map_err(|source| StatePersistError::Io {
                    path: dir.to_path_buf(),
                    source,
                })?;
                let meta = fs::symlink_metadata(dir).map_err(|source| StatePersistError::Io {
                    path: dir.to_path_buf(),
                    source,
                })?;
                validate_dir_meta(dir, &meta)
            }
            Err(source) => Err(StatePersistError::Io {
                path: dir.to_path_buf(),
                source,
            }),
        }
    }

    pub(super) fn open_verified_file_for_read(path: &Path) -> Result<File, StatePersistError> {
        let path_meta = fs::symlink_metadata(path).map_err(|source| StatePersistError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        reject_unsafe_file_meta(path, &path_meta)?;

        let file =
            OpenOptions::new()
                .read(true)
                .open(path)
                .map_err(|source| StatePersistError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
        let fd_meta = file.metadata().map_err(|source| StatePersistError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        reject_unsafe_file_meta(path, &fd_meta)?;
        if fd_meta.len() > MAX_UI_STATE_BYTES as u64 {
            return Err(StatePersistError::FileTooLarge {
                max: MAX_UI_STATE_BYTES,
            });
        }
        Ok(file)
    }

    pub(super) fn reject_unsafe_target_before_write(path: &Path) -> Result<(), StatePersistError> {
        match fs::symlink_metadata(path) {
            Ok(meta) => reject_unsafe_file_meta(path, &meta),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(StatePersistError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    fn reject_unsafe_file_meta(path: &Path, meta: &Metadata) -> Result<(), StatePersistError> {
        if meta.file_type().is_symlink() || is_reparse_point(meta) {
            return Err(StatePersistError::UnsafePath {
                path: path.to_path_buf(),
                reason: "symlinks and reparse points are not permitted for UI state files",
            });
        }
        if !meta.file_type().is_file() {
            return Err(StatePersistError::UnsafePath {
                path: path.to_path_buf(),
                reason: "UI state target is not a regular file",
            });
        }
        Ok(())
    }

    pub(super) fn open_write_only(path: &Path) -> Result<File, StatePersistError> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // `FILE_SHARE_WRITE | FILE_SHARE_DELETE`: reading is not shared.
            options.share_mode(0x2 | 0x4);
        }
        options.open(path).map_err(|source| StatePersistError::Io {
            path: path.to_path_buf(),
            source,
        })
    }

    pub(super) fn open_new_owner_only_file(path: &Path) -> io::Result<File> {
        OpenOptions::new().write(true).create_new(true).open(path)
    }

    pub(super) fn harden_open_temp_file(
        _path: &Path,
        _file: &File,
    ) -> Result<(), StatePersistError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_in_memory_layout_does_not_replace_a_newer_file() {
        let layout = |name: &str, instance| PersistedUiState {
            workspaces: vec![PersistedWorkspace {
                name: name.to_owned(),
                tabs: vec![PersistedTab::default()],
                ..PersistedWorkspace::default()
            }],
            daemon_instance: Some(instance),
            ..PersistedUiState::default()
        };
        let connected = DaemonStamp {
            instance_id: Some(2),
            ..DaemonStamp::default()
        };
        // Another window renamed the workspace and restarted the daemon.
        let newer = layout("renamed", 2);
        let restored = layout_for_connection(layout("old", 1), Some(&newer), connected, false);
        assert_eq!(restored, newer);
        // Its file still names the dead daemon: the name stays, the dead tabs go.
        let dead = layout("renamed", 1);
        let restored = layout_for_connection(layout("old", 1), Some(&dead), connected, true);
        assert_eq!(
            restored.workspaces.first().map(|ws| ws.name.as_str()),
            Some("renamed")
        );
        assert!(restored.workspaces.iter().all(|ws| ws.tabs.is_empty()));
    }

    /// The process that reopens saved tabs holds the lock while it saves.
    #[test]
    fn a_layout_change_reaches_the_file_while_the_recall_lock_is_held()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = env::temp_dir().join(format!("termoth-ui-claim-{}", std::process::id()));
        let path = dir.join("workspace-ui.json");
        let saver = UiStateSaver::open(path.clone()).1.ok_or("no saver")?;
        saver.schedule(PersistedUiState::default());
        saver.hurry().wait();
        let claim = saver.claim_recall().ok_or("no claim")?;
        let changed = PersistedUiState {
            workspaces: vec![PersistedWorkspace {
                name: "api".to_owned(),
                ..PersistedWorkspace::default()
            }],
            ..PersistedUiState::default()
        };
        saver.schedule(changed);
        saver.hurry().wait();
        let read = load_ui_state(&path)?;
        let names: Vec<_> = read.workspaces.iter().map(|ws| ws.name.as_str()).collect();
        assert_eq!(names, ["api"]);
        drop(claim);
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_retried_choice_never_replaces_a_later_one() -> std::io::Result<()> {
        let dir = env::temp_dir().join(format!("termoth-ui-retry-{}", std::process::id()));
        let saver = UiStateSaver::without_worker(dir.join("workspace-ui.json"));
        let file = Choice::FontSize.path(&saver.path);
        // A folder in the file's place makes the save fail on every platform.
        fs::create_dir_all(&file)?;
        assert!(!saver.save_choice(Choice::FontSize, &18_u8));
        assert!(!saver.retry_choices());
        assert!(saver.choice_unsaved(Choice::FontSize));
        fs::remove_dir(&file)?;
        assert!(saver.retry_choices());
        assert_eq!(fs::read(&file)?, b"18");

        fs::remove_file(&file)?;
        fs::create_dir_all(&file)?;
        assert!(!saver.save_choice(Choice::FontSize, &20_u8));
        fs::remove_dir(&file)?;
        // Another window saves before the next try.
        write_private_file(&file, b"24").map_err(std::io::Error::other)?;
        assert!(saver.retry_choices());
        assert_eq!(fs::read(&file)?, b"24");
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_reload_keeps_the_choice_still_waiting_to_be_saved() -> Result<(), StatePersistError> {
        let dir = env::temp_dir().join(format!("termoth-ui-waiting-{}", std::process::id()));
        let saver = UiStateSaver::without_worker(dir.join("workspace-ui.json"));
        let file = Choice::PasteWarning.path(&saver.path);
        write_private_file(&file, b"false")?;
        // As after a save of `true` that failed and left the older file.
        lock(&saver.failed).push(FailedChoice {
            choice: Choice::PasteWarning,
            payload: b"true".to_vec(),
            before: Before::of(file.clone()),
        });
        let layout = PersistedUiState::default();
        assert_eq!(saver.with_choices(&layout).paste_warning, Some(true));
        // Another process saved since: the later choice is its own.
        write_private_file(&file, b"null")?;
        assert_eq!(saver.with_choices(&layout).paste_warning, None);
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn unsaved_changes_survive_a_failed_write_and_win_the_rebuild() -> Result<(), StatePersistError>
    {
        let dir = env::temp_dir().join(format!("termoth-ui-unsaved-{}", std::process::id()));
        let path = dir.join("workspace-ui.json");
        let older = PersistedUiState {
            daemon_instance: Some(2),
            ..PersistedUiState::default()
        };
        save_ui_state(&path, &older)?;

        // Over the size limit, so the write fails on every platform.
        let workspace = PersistedWorkspace {
            name: "renamed".to_owned(),
            color: default_color_key(),
            tabs: vec![PersistedTab::default(); MAX_PERSISTED_TABS_PER_WORKSPACE],
            ..PersistedWorkspace::default()
        };
        let newer = PersistedUiState {
            workspaces: vec![workspace; 16],
            ..older.clone()
        };
        // No worker thread: the write runs here, before the rebuild reads.
        let saver = UiStateSaver::without_worker(path.clone());
        saver.schedule(newer.clone());
        write_unsaved(&path, &saver.shared, false);
        assert_eq!(load_ui_state(&path)?, older);

        let latest = saver.latest()?.state;
        let connected = older.daemon_stamp();
        let restored = layout_for_connection(older, latest.as_ref(), connected, false);
        assert_eq!(restored, newer);

        // Another window saves: its file wins, and the old unsaved layout is gone.
        let other = PersistedUiState {
            daemon_instance: Some(3),
            ..PersistedUiState::default()
        };
        save_ui_state(&path, &other)?;
        let latest = saver.latest()?;
        assert!(latest.superseded);
        assert_eq!(latest.state, Some(other));
        assert!(!saver.has_unsaved());
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn window_data_never_costs_the_save_of_the_workspaces() -> Result<(), StatePersistError> {
        let tab = PersistedTab {
            custom_title: Some("t".repeat(MAX_WORKSPACE_NAME_CHARS)),
            ..PersistedTab::default()
        };
        let mut state = PersistedUiState {
            workspaces: vec![PersistedWorkspace::default(); 8],
            ..PersistedUiState::default()
        };
        let size = |state: &PersistedUiState| serde_json::to_vec_pretty(state).map(|raw| raw.len());
        // Sixteen tabs are less than what the windows below add.
        let mut next = state.clone();
        for at in 0.. {
            if let Some(workspace) = next.workspaces.get_mut(at % 8) {
                workspace.tabs.extend(vec![tab.clone(); 16]);
            }
            if size(&next)? > MAX_UI_STATE_BYTES {
                break;
            }
            state = next.clone();
        }
        let mut windowed = state.clone();
        for (id, workspace) in (0..).zip(&mut windowed.workspaces) {
            workspace.window = Some(id);
            windowed.windows.push(PersistedWindow {
                id,
                display: Some("0".repeat(64)),
                frame: Some([i32::MAX; 4].into()),
                ..PersistedWindow::default()
            });
        }
        for id in 8..32 {
            windowed.windows.push(PersistedWindow {
                id,
                display: Some("0".repeat(64)),
                frame: Some([i32::MAX; 4].into()),
                ..PersistedWindow::default()
            });
        }
        assert!(size(&windowed)? > MAX_UI_STATE_BYTES);
        let written: PersistedUiState = serde_json::from_slice(&encode_ui_state(windowed)?.0)?;
        assert_eq!(written, state);
        Ok(())
    }

    #[test]
    fn the_limit_on_workspaces_counts_every_window_and_is_said() {
        let window = |count| PersistedUiState {
            workspaces: vec![PersistedWorkspace::default(); count],
            ..PersistedUiState::default()
        };
        let of = |first, second| {
            let slots = [
                (Some((1, 0)), window(first)),
                (Some((2, 1)), window(second)),
            ];
            PersistedUiState::of_windows(slots.into())
        };
        assert_eq!(over_limit(&of(64, 64)), None);
        assert!(over_limit(&of(64, 65)).is_some());
    }
}
