//! Who may answer an approval without a person, and who did answer it.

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
    /// or for a caller outside the terminal that asked.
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
                "Every request is approved at once; a question an agent asks you still waits."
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
}
