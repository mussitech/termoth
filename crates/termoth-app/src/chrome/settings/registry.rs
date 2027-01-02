//! Every setting, once. A new one takes a line here, and in the view its state and its command.

use gpui::SharedString;
use termoth_protocol::ApprovalLevel;
use termoth_ui::MONO_FONT_FAMILY;

use super::{AttentionCommand, SettingsCommand};
use crate::ask_before_closing::AskBeforeClosing;
use crate::chrome::peer_actions::ForgetAge;
use crate::daemon_settings::{DEFAULT_APPROVAL_WAIT, DEFAULT_HISTORY, DaemonSettingsCommand};
use crate::new_terminals::{NewTerminalCommand, ShellChoice, StartFolder};
use crate::reduced_motion::MotionChoice;
use crate::terminal_font::FontCommand;
use crate::workspace_view::{
    CLIPBOARD_WRITE_DEFAULT, COPY_ON_SELECT_DEFAULT, PASTE_WARNING_DEFAULT,
};

/// A page of Settings, in the order listed. One with nothing in it is not listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    #[default]
    General,
    Appearance,
    WindowsTabs,
    Terminal,
    Keyboard,
    Agents,
    Notifications,
    Privacy,
    About,
}

impl SettingsSection {
    const ALL: [Self; 9] = [
        Self::General,
        Self::Appearance,
        Self::WindowsTabs,
        Self::Terminal,
        Self::Keyboard,
        Self::Agents,
        Self::Notifications,
        Self::Privacy,
        Self::About,
    ];

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::WindowsTabs => "Windows & tabs",
            Self::Terminal => "Terminal",
            Self::Keyboard => "Keyboard",
            Self::Agents => "Agents & approvals",
            Self::Notifications => "Notifications",
            Self::Privacy => "Privacy & data",
            Self::About => "About",
        }
    }

    /// The sentence under the title of the page.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::General => "How new terminals open, and how Termoth stays up to date.",
            Self::Appearance => "How terminal text looks, and how much the app moves.",
            Self::WindowsTabs => "What happens when you close them.",
            Self::Terminal => "What each terminal keeps, copies and pastes.",
            Self::Keyboard => "Every shortcut Termoth answers to.",
            Self::Agents => "Choose what your agents do alone, and what waits for you.",
            Self::Notifications => "When Termoth tells you that an agent is waiting.",
            Self::Privacy => "What is kept on this computer, and what leaves it.",
            Self::About => "Which version runs here, and what it is built upon.",
        }
    }

    /// The symbol of its line in the menu, from the bundled Nerd Font.
    #[must_use]
    pub const fn icon(self) -> &'static str {
        match self {
            Self::General => "\u{f1de}",
            Self::Appearance => "\u{f1fc}",
            Self::WindowsTabs => "\u{f2d2}",
            Self::Terminal => "\u{f120}",
            Self::Keyboard => "\u{f11c}",
            Self::Agents => "\u{f132}",
            Self::Notifications => "\u{f0f3}",
            Self::Privacy => "\u{f023}",
            Self::About => "\u{f05a}",
        }
    }

    /// The part of the menu it is listed in.
    #[must_use]
    pub const fn group(self) -> &'static str {
        match self {
            Self::General
            | Self::Appearance
            | Self::WindowsTabs
            | Self::Terminal
            | Self::Keyboard => "Terminal",
            Self::Agents | Self::Notifications => "Agents",
            Self::Privacy | Self::About => "Termoth",
        }
    }

    /// The sections with something to show.
    pub fn listed() -> impl Iterator<Item = Self> {
        Self::ALL.into_iter().filter(|&section| {
            matches!(section, Self::Keyboard | Self::About)
                || SETTINGS.iter().any(|setting| setting.section == section)
        })
    }

    /// The section `by` places away, stopping at the ends.
    #[must_use]
    pub fn step(self, by: isize) -> Self {
        let listed: Vec<Self> = Self::listed().collect();
        let at = listed.iter().position(|&other| other == self).unwrap_or(0);
        let next = at
            .saturating_add_signed(by)
            .min(listed.len().saturating_sub(1));
        listed.get(next).copied().unwrap_or(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingId {
    StartFolder,
    Shell,
    UpdateChecks,
    DaemonConnection,
    ShellIntegration,
    AgentEnv,
    Font,
    TextSize,
    ReducedMotion,
    History,
    AskBeforeClosing,
    ApprovalLevel,
    PasteWarning,
    CopyOnSelect,
    ClipboardWrite,
    ApprovalWait,
    ForgetAge,
    Notify,
    DataLayout,
    DataHistory,
    DataCommands,
    DataNetwork,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    Switch,
    Segmented,
    Stepper,
    Select,
    /// One of a few, each with what it does.
    Choices,
    ReadOnly,
}

/// Where a row sits among the cards of its page. The first row of a page always starts one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Card {
    /// With the row above it.
    Joined,
    New,
    /// A new card with a title over it.
    Titled(&'static str),
}

#[derive(Debug)]
pub struct Setting {
    pub id: SettingId,
    /// Names its elements.
    pub key: &'static str,
    pub section: SettingsSection,
    pub name: &'static str,
    pub sentence: &'static str,
    /// Other words the search finds it by.
    pub words: &'static str,
    pub kind: SettingKind,
    pub card: Card,
    /// What `Reset` asks for; `None` for what cannot be changed.
    pub default: Option<SettingsCommand>,
}

impl Setting {
    /// Whether every word of `query` is somewhere in what is said about it.
    #[must_use]
    pub fn matches(&self, query: &str) -> bool {
        matches_query(
            query,
            &[self.name, self.sentence, self.words, self.section.title()],
        )
    }
}

/// Whether every word of `query` is in one of `texts`, whatever the case.
#[must_use]
pub fn matches_query(query: &str, texts: &[&str]) -> bool {
    let texts: Vec<String> = texts.iter().map(|text| text.to_lowercase()).collect();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| texts.iter().any(|text| text.contains(word)))
}

pub const SETTINGS: &[Setting] = &[
    Setting {
        id: SettingId::StartFolder,
        key: "settings-start-folder",
        section: SettingsSection::General,
        name: "New terminals start in",
        sentence: "The folder a new tab or workspace opens in; a split keeps its folder.",
        words: "start directory cwd home workspace focused",
        kind: SettingKind::Segmented,
        card: Card::Joined,
        default: Some(SettingsCommand::NewTerminal(NewTerminalCommand::Folder(
            StartFolder::Focused,
        ))),
    },
    Setting {
        id: SettingId::Shell,
        key: "settings-shell",
        section: SettingsSection::General,
        name: "Default shell",
        sentence: "The program that terminals opened from now on run.",
        words: "bash zsh fish powershell cmd login program",
        kind: SettingKind::Select,
        card: Card::Joined,
        default: Some(SettingsCommand::NewTerminal(NewTerminalCommand::Shell(
            ShellChoice::System,
        ))),
    },
    Setting {
        id: SettingId::UpdateChecks,
        key: "settings-updates",
        section: SettingsSection::General,
        name: "Check for updates",
        sentence: "Asks GitHub for the latest release after launch and every 6 hours, and \
                   downloads nothing.",
        words: "version upgrade network release",
        kind: SettingKind::Switch,
        card: Card::Joined,
        default: Some(SettingsCommand::Updates(true)),
    },
    Setting {
        id: SettingId::DaemonConnection,
        key: "settings-daemon",
        section: SettingsSection::General,
        name: "Daemon connection",
        sentence: "The background process that runs the terminals.",
        words: "status termothd connected",
        kind: SettingKind::ReadOnly,
        card: Card::Titled("Status"),
        default: None,
    },
    Setting {
        id: SettingId::ShellIntegration,
        key: "settings-shell-integration",
        section: SettingsSection::General,
        name: "Shell integration",
        sentence: "Follows prompts, commands and the current folder (OSC\u{a0}133 and OSC\u{a0}7).",
        words: "status osc prompt folder",
        kind: SettingKind::ReadOnly,
        card: Card::Joined,
        default: None,
    },
    Setting {
        id: SettingId::AgentEnv,
        key: "settings-agent-env",
        section: SettingsSection::General,
        name: "Clean agent environment",
        sentence: "New shells do not inherit another agent session's variables.",
        words: "status env variables",
        kind: SettingKind::ReadOnly,
        card: Card::Joined,
        default: None,
    },
    Setting {
        id: SettingId::AskBeforeClosing,
        key: "settings-ask-before-closing",
        section: SettingsSection::WindowsTabs,
        name: "Ask before closing",
        sentence: "Whether closing and quitting ask first. With Never, everything that runs ends \
                   without a question.",
        words: "close quit exit confirm warn running",
        kind: SettingKind::Segmented,
        card: Card::Joined,
        default: Some(SettingsCommand::AskBeforeClosing(
            AskBeforeClosing::WhenRunning,
        )),
    },
    Setting {
        id: SettingId::Font,
        key: "settings-font",
        section: SettingsSection::Appearance,
        name: "Font",
        sentence: "The monospaced font the terminals draw with, from those installed here.",
        words: "typeface family typography monospace",
        kind: SettingKind::Select,
        card: Card::Joined,
        default: Some(SettingsCommand::Font(FontCommand::Pick(
            SharedString::new_static(MONO_FONT_FAMILY),
        ))),
    },
    Setting {
        id: SettingId::TextSize,
        key: "settings-text-size",
        section: SettingsSection::Appearance,
        name: "Text size",
        sentence: "The size of terminal text, in pixels.",
        words: "font zoom bigger smaller",
        kind: SettingKind::Stepper,
        card: Card::Joined,
        default: Some(SettingsCommand::Font(FontCommand::DefaultSize)),
    },
    Setting {
        id: SettingId::ReducedMotion,
        key: "settings-motion",
        section: SettingsSection::Appearance,
        name: "Reduced motion",
        sentence: "Turns off transitions and the sidebar's glide.",
        words: "animation accessibility effects",
        kind: SettingKind::Segmented,
        card: Card::New,
        default: Some(SettingsCommand::Attention(AttentionCommand::Motion(
            MotionChoice::System,
        ))),
    },
    Setting {
        id: SettingId::History,
        key: "settings-history",
        section: SettingsSection::Terminal,
        name: "History of each terminal",
        sentence: "How much output each new terminal keeps in memory.",
        words: "scrollback lines buffer size memory",
        kind: SettingKind::Segmented,
        card: Card::Joined,
        default: Some(SettingsCommand::Daemon(DaemonSettingsCommand::History(
            DEFAULT_HISTORY,
        ))),
    },
    Setting {
        id: SettingId::PasteWarning,
        key: "settings-paste-warning",
        section: SettingsSection::Terminal,
        name: "Warn before pasting several lines",
        sentence: "Asks before a paste with control characters, or with lines the program would \
                   run.",
        words: "multiline confirm ask enter safety",
        kind: SettingKind::Switch,
        card: Card::New,
        default: Some(SettingsCommand::PasteWarning(PASTE_WARNING_DEFAULT)),
    },
    Setting {
        id: SettingId::CopyOnSelect,
        key: "settings-copy-on-select",
        section: SettingsSection::Terminal,
        name: "Copy on select",
        sentence: "Copies text as soon as you let go of a selection.",
        words: "clipboard mouse highlight automatic",
        kind: SettingKind::Switch,
        card: Card::Joined,
        default: Some(SettingsCommand::CopyOnSelect(COPY_ON_SELECT_DEFAULT)),
    },
    Setting {
        id: SettingId::ClipboardWrite,
        key: "settings-clipboard-write",
        section: SettingsSection::Terminal,
        name: "Programs may write the clipboard",
        sentence: "The program in the focused pane can put text on your clipboard. It can never \
                   read it.",
        words: "osc 52 copy paste permission allow security",
        kind: SettingKind::Switch,
        card: Card::Joined,
        default: Some(SettingsCommand::ClipboardWrite(CLIPBOARD_WRITE_DEFAULT)),
    },
    Setting {
        id: SettingId::ApprovalLevel,
        key: "settings-approval-level",
        section: SettingsSection::Agents,
        name: "Approval level",
        sentence: "What runs alone and what waits for you.",
        words: "approve permission automation auto allow risky",
        kind: SettingKind::Choices,
        card: Card::Joined,
        default: Some(SettingsCommand::ApprovalLevel(ApprovalLevel::RiskyOnly)),
    },
    Setting {
        id: SettingId::ApprovalWait,
        key: "settings-approval-wait",
        section: SettingsSection::Agents,
        name: "Approvals wait for an answer",
        sentence: "How long a hook's request waits for you; when the time ends nothing is \
                   approved.",
        words: "timeout permission ask hook",
        kind: SettingKind::Segmented,
        card: Card::New,
        default: Some(SettingsCommand::Daemon(
            DaemonSettingsCommand::ApprovalWait(DEFAULT_APPROVAL_WAIT),
        )),
    },
    Setting {
        id: SettingId::ForgetAge,
        key: "settings-forget-age",
        section: SettingsSection::Agents,
        name: "Forget closed sessions",
        sentence: "The age the Forget confirmation starts at; nothing is forgotten by itself.",
        words: "history delete old peers mthop",
        kind: SettingKind::Segmented,
        card: Card::Joined,
        default: Some(SettingsCommand::ForgetAge(ForgetAge::Week)),
    },
    Setting {
        id: SettingId::Notify,
        key: "settings-notify",
        section: SettingsSection::Notifications,
        name: "Notify when an agent needs you",
        sentence: "While Termoth is not in front, naming only the agent and the workspace.",
        words: "alerts system notification waiting approval",
        kind: SettingKind::Switch,
        card: Card::Joined,
        default: Some(SettingsCommand::Attention(AttentionCommand::Notify(false))),
    },
    Setting {
        id: SettingId::DataLayout,
        key: "settings-data-layout",
        section: SettingsSection::Privacy,
        name: "Window layout and preferences",
        sentence: "Tab titles, layout, folders, agent session names and your settings, with no \
                   commands or screen text.",
        words: "stored files where workspace-ui.json",
        kind: SettingKind::ReadOnly,
        card: Card::Joined,
        default: None,
    },
    Setting {
        id: SettingId::DataHistory,
        key: "settings-data-history",
        section: SettingsSection::Privacy,
        name: "Activity history",
        sentence: "Approval decisions, hook events and terminal activity, in state.db.",
        words: "stored database where log",
        kind: SettingKind::ReadOnly,
        card: Card::Joined,
        default: None,
    },
    Setting {
        id: SettingId::DataCommands,
        key: "settings-data-commands",
        section: SettingsSection::Privacy,
        name: "Command text",
        sentence: "Commands, arguments and paths that agents send are never written to disk.",
        words: "privacy secrets stored",
        kind: SettingKind::ReadOnly,
        card: Card::Joined,
        default: None,
    },
    Setting {
        id: SettingId::DataNetwork,
        key: "settings-data-network",
        section: SettingsSection::Privacy,
        name: "Network",
        sentence: "No telemetry: the update check is the only request Termoth makes.",
        words: "privacy internet tracking",
        kind: SettingKind::ReadOnly,
        card: Card::New,
        default: None,
    },
];
