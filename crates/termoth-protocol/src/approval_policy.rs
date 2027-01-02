//! Who may answer an approval without a person, and who did answer it.

use core::fmt;

use serde::{Deserialize, Serialize};

use crate::PaneId;

/// The first minor whose daemon knows the approval levels. Same rule as
/// [`crate::DAEMON_INFO_MIN_MINOR`].
pub const APPROVAL_POLICY_MIN_MINOR: u16 = 23;

/// How much Termoth approves on its own. Ordered from the strictest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub enum ApprovalLevel {
    /// Only the person approves, in the app.
    AskMe,
    /// What the daemon knows to be harmless is approved at once. The rest waits for the person,
    /// or for an agent in another terminal.
    #[default]
    RiskyOnly,
    /// Termoth approves everything at once.
    Full,
}

impl ApprovalLevel {
    /// Every level, in the order a settings screen lists them.
    pub const ALL: [Self; 3] = [Self::AskMe, Self::RiskyOnly, Self::Full];

    /// One sentence on what the level does, to show under its label.
    #[must_use]
    pub fn summary(self) -> &'static str {
        match self {
            Self::AskMe => "Every request waits for you, in the app.",
            Self::RiskyOnly => {
                "Reading goes through, another agent may approve other normal requests, and anything risky or unclear waits for you."
            }
            Self::Full => {
                "Every request is approved at once, except a question an agent asks you and a request that does not say which tool it is for."
            }
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::AskMe => "Ask me",
            Self::RiskyOnly => "Ask me only when risky",
            Self::Full => "Full automation",
        }
    }
}

/// Who decided an approval, and by which rule. Holds no text an agent sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalDecider {
    Person,
    /// Termoth, at [`ApprovalLevel::RiskyOnly`].
    ReadOnlyCommand,
    /// Termoth, at [`ApprovalLevel::Full`].
    FullAutomation,
    AgentInPane(PaneId),
    CommandLine,
    UnknownCaller,
}

impl ApprovalDecider {
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Person => "you, in the app".to_owned(),
            Self::ReadOnlyCommand => "Termoth: only reads".to_owned(),
            Self::FullAutomation => "Termoth: full automation".to_owned(),
            Self::AgentInPane(pane) => format!("agent in {pane}"),
            Self::CommandLine => "command line outside the terminals".to_owned(),
            Self::UnknownCaller => "a caller Termoth could not identify".to_owned(),
        }
    }
}

/// Who decided the approval behind one hook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalDecisionRecord {
    pub hook_event_id: u64,
    pub decider: ApprovalDecider,
}

/// What [`crate::ClientMessage::ApprovalPolicy`] asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalPolicyRequest {
    /// Taken only from the app: refused from a process inside a terminal, or one the daemon
    /// cannot identify. Answered with [`crate::DaemonMessage::ApprovalLevelSet`].
    SetLevel(ApprovalLevel),
    /// The newest decisions, answered with [`crate::DaemonMessage::ApprovalDecisions`].
    ListDecisions { limit: u32 },
    /// The pane id in the environment of this connection's process, said before it answers an
    /// approval. It only narrows what the connection may do: an ask of that pane is its own.
    /// Answered with [`crate::DaemonMessage::Ack`].
    FromPane(PaneId),
}

/// What a hook client says about where an ask would act, beside its
/// [`crate::ClientMessage::SubmitApproval`]. Held in memory only, like the exact command.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskContext {
    /// The folders whose projects the ask may work in: the folder it runs in, or each workspace
    /// of an agent that has several.
    pub folders: Vec<String>,
    /// Every other folder the call says it runs in.
    pub run_in: Vec<String>,
    /// For a call that only writes one file with a file tool.
    pub edit: Option<FileEdit>,
}

/// The one file an edit writes, and how much. Its content is not sent.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEdit {
    pub path: String,
    pub bytes: u64,
}

/// The path stays out of logs.
impl fmt::Debug for FileEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileEdit")
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for AskContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AskContext")
            .field("folders", &self.folders.len())
            .field("run_in", &self.run_in.len())
            .field("edit_bytes", &self.edit.as_ref().map(|edit| edit.bytes))
            .finish()
    }
}

/// Why "Ask me" refuses an approval that is not the app's own. An app older than the levels sends
/// the same message a command line does, so the daemon tells both to restart the app.
pub const ASK_ME_REFUSAL: &str = "the approval level is \"Ask me\": approve it in the Termoth app (denying is allowed). If you are in the app, restart it: it is older than the Termoth service";

/// [`ASK_ME_REFUSAL`] as `termoth` shows it.
pub const ASK_ME_REFUSAL_FOR_COMMAND_LINE: &str =
    "the approval level is \"Ask me\": approve it in the Termoth app (denying is allowed)";

/// Tools that ask the person something, which no level answers for them.
pub const QUESTION_TOOLS: [&str; 4] = [
    "AskUserQuestion",
    "ExitPlanMode",
    "ask_question",
    "request_user_input",
];
