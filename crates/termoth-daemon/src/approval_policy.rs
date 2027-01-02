//! Who may answer an approval: the level the person chose, and who is calling.
//!
//! A guardrail against a mistaken agent, not a boundary: a hostile program of the same user can
//! leave its terminal's process tree and then looks like it is outside every terminal.

use std::sync::atomic::{AtomicU8, Ordering};

use termoth_protocol::{
    ApprovalDecider, ApprovalDecision, ApprovalLevel, ApprovalRiskLevel, ExactCommand, HookDetail,
    PaneId,
};

/// The tools that ask the person something. No rule and no other agent answers them.
const QUESTION_TOOLS: [&str; 4] = [
    "AskUserQuestion",
    "ExitPlanMode",
    "ask_question",
    "request_user_input",
];

/// Where a connected caller stands, from the ancestry of its process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Caller {
    InPane(PaneId),
    Outside,
    Unknown,
}

/// Who asks to resolve an approval.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Resolver {
    /// The app, answering for the person.
    App(Caller),
    /// Any other client, and the pane id its environment holds.
    Other(Caller, Option<PaneId>),
    /// Termoth itself, by the level the ask was submitted under.
    Rule(ApprovalDecider),
}

/// What an ask remembers of its submission.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AskOrigin {
    pub(crate) level: ApprovalLevel,
    /// Where the hook that asked runs.
    pub(crate) asker: Caller,
    /// The pane the ask names.
    pub(crate) pane: Option<PaneId>,
    /// Whether it is a question to the person, or may be one.
    pub(crate) question: bool,
    /// Whether another agent may judge it: the daemon saw all of what would run, or it writes a
    /// file inside the project folder.
    pub(crate) judgeable: bool,
}

impl AskOrigin {
    fn is_own(&self, pane: PaneId) -> bool {
        self.pane == Some(pane) || self.asker == Caller::InPane(pane)
    }
}

/// The level in force. Starts at [`ApprovalLevel::AskMe`]: nothing is approved on the person's
/// behalf until the app has said what they chose.
#[derive(Debug, Default)]
pub(crate) struct LevelCell(AtomicU8);

impl LevelCell {
    pub(crate) fn get(&self) -> ApprovalLevel {
        let stored = self.0.load(Ordering::Acquire);
        ApprovalLevel::ALL
            .into_iter()
            .find(|level| *level as u8 == stored)
            .unwrap_or(ApprovalLevel::AskMe)
    }

    pub(crate) fn set(&self, level: ApprovalLevel) {
        self.0.store(level as u8, Ordering::Release);
    }
}

/// Whether the daemon saw all of what would run.
pub(crate) fn fully_known(hook: Option<&HookDetail>, exact: Option<&ExactCommand>) -> bool {
    hook.is_some_and(|hook| hook.tool.is_some()) && exact.is_some_and(ExactCommand::is_complete)
}

/// Whether the ask is a question to the person. One from a hook too old to name its tool may be.
pub(crate) fn is_question(hook: Option<&HookDetail>) -> bool {
    hook.and_then(|hook| hook.tool.as_deref())
        .is_none_or(|tool| QUESTION_TOOLS.contains(&tool))
}

/// The rule that approves a new ask at once, `None` when it has to wait.
pub(crate) fn rule_for(
    level: ApprovalLevel,
    risk: ApprovalRiskLevel,
    hook: Option<&HookDetail>,
    // The call only reads, and every path it names was found open, by [`crate::project`].
    reads_open: bool,
) -> Option<ApprovalDecider> {
    if is_question(hook) {
        return None;
    }
    match level {
        ApprovalLevel::AskMe => None,
        ApprovalLevel::RiskyOnly => (matches!(risk, ApprovalRiskLevel::Normal) && reads_open)
            .then_some(ApprovalDecider::ReadOnlyCommand),
        ApprovalLevel::Full => Some(ApprovalDecider::FullAutomation),
    }
}

/// Who the decision is recorded as, or why `resolver` may not take it. Refusing an action is
/// open to every caller.
pub(crate) fn authorize(
    resolver: Resolver,
    decision: ApprovalDecision,
    current: ApprovalLevel,
    origin: Option<AskOrigin>,
    // The strictest rating the daemon holds for the ask now.
    risk: ApprovalRiskLevel,
) -> Result<ApprovalDecider, &'static str> {
    let approving = matches!(decision, ApprovalDecision::Approve);
    let (caller, declared) = match resolver {
        // The level may have been tightened since the rule was chosen.
        Resolver::Rule(decider) => {
            return match origin {
                Some(origin) if current >= origin.level => Ok(decider),
                _ => Err("the approval level was tightened: it waits for you"),
            };
        }
        Resolver::App(Caller::Outside) => return Ok(ApprovalDecider::Person),
        Resolver::App(_) if approving => {
            return Err(
                "only the app can answer for you, and this call comes from a terminal or an unknown process",
            );
        }
        Resolver::App(caller) => (caller, None),
        Resolver::Other(caller, declared) => (caller, declared),
    };
    if approving {
        const ASK_ME: &str = "the approval level is \"Ask me\": approve it in the Termoth app (denying is allowed). If you are in the app, restart it: it is older than the Termoth service";
        let Some(origin) = origin else {
            return Err(ASK_ME);
        };
        // The stricter of then and now: tightening the level also covers what already waits.
        let level = origin.level.min(current);
        if level == ApprovalLevel::AskMe {
            return Err(ASK_ME);
        }
        if origin.question {
            return Err("this is a question for you: answer it in the Termoth app");
        }
        if level == ApprovalLevel::RiskyOnly
            && (risk != ApprovalRiskLevel::Normal || !origin.judgeable)
        {
            return Err(
                "this request is rated risky, or Termoth could not see all of it: only you can approve it, in the Termoth app (denying is allowed)",
            );
        }
        if declared.is_some_and(|pane| origin.is_own(pane))
            || matches!(caller, Caller::InPane(pane) if origin.is_own(pane))
        {
            return Err("an agent cannot approve a request from its own terminal");
        }
        // Outside every terminal, asker and approver cannot be told apart.
        match (origin.asker, caller) {
            (Caller::InPane(_), Caller::InPane(_) | Caller::Outside)
            | (Caller::Outside, Caller::InPane(_)) => {}
            _ => {
                return Err(
                    "Termoth cannot tell that this is not the agent that asked: approve it in the Termoth app (denying is allowed)",
                );
            }
        }
    }
    Ok(match caller {
        Caller::InPane(pane) => ApprovalDecider::AgentInPane(pane),
        Caller::Outside => ApprovalDecider::CommandLine,
        Caller::Unknown => ApprovalDecider::UnknownCaller,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use termoth_protocol::HookDetailKind;

    const OWN: PaneId = PaneId(1);
    const OTHER: PaneId = PaneId(2);

    fn ask(level: ApprovalLevel) -> AskOrigin {
        AskOrigin {
            level,
            asker: Caller::InPane(OWN),
            pane: Some(OWN),
            question: false,
            judgeable: true,
        }
    }

    fn approves(resolver: Resolver, current: ApprovalLevel, origin: AskOrigin) -> bool {
        let risk = ApprovalRiskLevel::Normal;
        let approve = ApprovalDecision::Approve;
        authorize(resolver, approve, current, Some(origin), risk).is_ok()
    }

    fn other(caller: Caller) -> Resolver {
        Resolver::Other(caller, None)
    }

    #[test]
    fn approving_is_refused_where_the_level_or_the_caller_says_so() {
        use ApprovalLevel::{AskMe, Full, RiskyOnly};

        // Only the app, from outside every terminal, answers for the person.
        assert!(approves(Resolver::App(Caller::Outside), AskMe, ask(AskMe)));
        for caller in [Caller::InPane(OTHER), Caller::Unknown] {
            assert!(!approves(Resolver::App(caller), Full, ask(Full)));
        }
        for caller in [Caller::Outside, Caller::InPane(OTHER)] {
            assert!(!approves(other(caller), AskMe, ask(AskMe)));
            assert!(!approves(other(caller), AskMe, ask(Full)));
            assert!(!approves(other(caller), Full, ask(AskMe)));
            assert!(approves(other(caller), RiskyOnly, ask(RiskyOnly)));
        }
        for level in ApprovalLevel::ALL {
            let own = other(Caller::InPane(OWN));
            assert!(!approves(own, level, ask(level)));
            let risk = ApprovalRiskLevel::Critical;
            let deny = ApprovalDecision::Deny;
            assert!(authorize(own, deny, level, Some(ask(level)), risk).is_ok());
        }
        let question = AskOrigin {
            question: true,
            ..ask(Full)
        };
        assert!(!approves(other(Caller::InPane(OTHER)), Full, question));
        assert!(approves(Resolver::App(Caller::Outside), Full, question));
    }

    #[test]
    fn an_agent_never_approves_what_may_be_its_own() {
        use ApprovalLevel::RiskyOnly;
        let asked_from = |asker, pane| AskOrigin {
            asker,
            pane,
            ..ask(RiskyOnly)
        };
        // An agent in tmux is outside every terminal, asking and approving.
        for pane in [None, Some(OWN)] {
            let tmux = asked_from(Caller::Outside, pane);
            assert!(!approves(other(Caller::Outside), RiskyOnly, tmux));
        }
        let unknown = asked_from(Caller::Unknown, None);
        assert!(!approves(other(Caller::InPane(OTHER)), RiskyOnly, unknown));
        let pane = ask(RiskyOnly);
        assert!(!approves(other(Caller::Unknown), RiskyOnly, pane));
        // A process that left its pane's tree still carries the pane in its environment.
        let detached = Resolver::Other(Caller::Outside, Some(OWN));
        assert!(!approves(detached, RiskyOnly, pane));
    }

    #[test]
    fn a_risky_or_partly_seen_ask_is_the_persons_alone_at_the_middle_level() {
        use ApprovalRiskLevel::{Critical, Elevated, Normal};
        let resolves = |level, judgeable, risk| {
            let origin = Some(AskOrigin {
                judgeable,
                ..ask(level)
            });
            let resolver = other(Caller::InPane(OTHER));
            authorize(resolver, ApprovalDecision::Approve, level, origin, risk).is_ok()
        };
        let middle = ApprovalLevel::RiskyOnly;
        // Rated normal when it came, then rated higher: what holds now counts.
        assert!(!resolves(middle, true, Critical));
        assert!(!resolves(middle, true, Elevated));
        assert!(!resolves(middle, false, Normal));
        assert!(resolves(middle, true, Normal));
        assert!(resolves(ApprovalLevel::Full, false, Critical));
    }

    #[test]
    fn a_rule_approves_nothing_once_the_level_is_stricter() {
        use ApprovalLevel::{AskMe, Full, RiskyOnly};
        let rule = Resolver::Rule(ApprovalDecider::FullAutomation);
        assert!(approves(rule, Full, ask(Full)));
        assert!(!approves(rule, RiskyOnly, ask(Full)));
        assert!(!approves(rule, AskMe, ask(Full)));
    }

    #[test]
    fn nothing_is_approved_at_once_unless_the_level_and_the_hook_allow_it() {
        let hook = |tool: &str| HookDetail {
            kind: HookDetailKind::default(),
            tool: Some(tool.to_owned()),
        };
        let rule = |level, hook: Option<&HookDetail>, reads_open| {
            rule_for(level, ApprovalRiskLevel::Normal, hook, reads_open)
        };
        let bash = hook("Bash");
        assert_eq!(LevelCell::default().get(), ApprovalLevel::AskMe);
        assert_eq!(rule(ApprovalLevel::AskMe, Some(&bash), true), None);
        assert_eq!(rule(ApprovalLevel::RiskyOnly, Some(&bash), false), None);
        assert_eq!(rule(ApprovalLevel::Full, None, true), None);
        assert_eq!(
            rule(ApprovalLevel::Full, Some(&hook("ExitPlanMode")), true),
            None
        );
        assert_eq!(
            rule(ApprovalLevel::Full, Some(&bash), false),
            Some(ApprovalDecider::FullAutomation)
        );
    }
}
