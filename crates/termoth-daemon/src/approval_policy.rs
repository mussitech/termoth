//! Who may answer an approval: the level the person chose, and who is calling.
//!
//! A guardrail against a mistaken agent, not a boundary: a hostile program of the same user can
//! leave its terminal's process tree and then looks like it is outside every terminal.

use std::sync::atomic::{AtomicU8, Ordering};

use termoth_protocol::{
    ApprovalDecider, ApprovalDecision, ApprovalLevel, ApprovalRiskLevel, ExactCommand, HookDetail,
    PaneId,
};
use termoth_redact::RiskClassifier;

use crate::read_only::is_read_only;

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
    /// Any other client.
    Other(Caller),
    /// Termoth itself, by the level.
    Rule(ApprovalDecider),
}

/// What an ask remembers of its submission.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AskOrigin {
    pub(crate) level: ApprovalLevel,
    /// The pane the ask names, and the one its hook runs in.
    pub(crate) panes: [Option<PaneId>; 2],
    /// Whether the daemon saw all of what would run: the tool, and its whole input.
    pub(crate) fully_known: bool,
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

/// The rule that approves a new ask at once, `None` when it has to wait. An ask from a hook too
/// old to say which tool it is about always waits, as does a question to the person.
pub(crate) fn rule_for(
    level: ApprovalLevel,
    risk: ApprovalRiskLevel,
    hook: Option<&HookDetail>,
    exact: Option<&ExactCommand>,
    classifier: &RiskClassifier,
    // A reading tool whose every path was found open, from [`crate::read_tools`].
    reads_open: bool,
) -> Option<ApprovalDecider> {
    let tool = hook?.tool.as_deref()?;
    if tool == "AskUserQuestion" {
        return None;
    }
    match level {
        ApprovalLevel::AskMe => None,
        ApprovalLevel::RiskyOnly => (matches!(risk, ApprovalRiskLevel::Normal)
            && (reads_open || is_read_only(tool, exact?, classifier)))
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
    let caller = match resolver {
        Resolver::Rule(decider) => return Ok(decider),
        Resolver::App(Caller::Outside) => return Ok(ApprovalDecider::Person),
        Resolver::App(_) if approving => {
            return Err(
                "only the app can answer for you, and this call comes from a terminal or an unknown process",
            );
        }
        Resolver::App(caller) | Resolver::Other(caller) => caller,
    };
    if approving {
        // The stricter of then and now: tightening the level also covers what already waits.
        let level = origin.map_or(ApprovalLevel::AskMe, |origin| origin.level.min(current));
        if level == ApprovalLevel::AskMe {
            return Err(
                "the approval level is \"Ask me\": approve it in the Termoth app (denying is allowed)",
            );
        }
        if level == ApprovalLevel::RiskyOnly
            && (risk != ApprovalRiskLevel::Normal || !origin.is_some_and(|o| o.fully_known))
        {
            return Err(
                "this request is rated risky, or Termoth could not see all of it: only you can approve it, in the Termoth app (denying is allowed)",
            );
        }
        if let Caller::InPane(pane) = caller
            && origin.is_some_and(|origin| origin.panes.contains(&Some(pane)))
        {
            return Err("an agent cannot approve a request from its own terminal");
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

    #[test]
    fn approving_is_refused_where_the_level_or_the_caller_says_so() {
        let ask = |level| {
            Some(AskOrigin {
                level,
                panes: [Some(OWN), None],
                fully_known: true,
            })
        };
        let approve = |resolver, current, origin| {
            let risk = ApprovalRiskLevel::Normal;
            authorize(resolver, ApprovalDecision::Approve, current, origin, risk).is_ok()
        };
        use ApprovalLevel::{AskMe, Full, RiskyOnly};

        // Only the app, from outside every terminal, answers for the person.
        assert!(approve(Resolver::App(Caller::Outside), AskMe, ask(AskMe)));
        assert!(!approve(
            Resolver::App(Caller::InPane(OTHER)),
            Full,
            ask(Full)
        ));
        assert!(!approve(Resolver::App(Caller::Unknown), Full, ask(Full)));

        for caller in [Caller::Outside, Caller::Unknown, Caller::InPane(OTHER)] {
            assert!(!approve(Resolver::Other(caller), AskMe, ask(AskMe)));
            assert!(!approve(Resolver::Other(caller), AskMe, ask(Full)));
            assert!(!approve(Resolver::Other(caller), Full, ask(AskMe)));
            assert!(!approve(Resolver::Other(caller), Full, None));
            assert!(approve(Resolver::Other(caller), RiskyOnly, ask(RiskyOnly)));
        }
        for level in ApprovalLevel::ALL {
            let own = Resolver::Other(Caller::InPane(OWN));
            assert!(!approve(own, level, ask(level)));
            let risk = ApprovalRiskLevel::Critical;
            assert!(authorize(own, ApprovalDecision::Deny, level, ask(level), risk).is_ok());
        }
    }

    #[test]
    fn a_risky_or_partly_seen_ask_is_the_persons_alone_at_the_middle_level() {
        use ApprovalRiskLevel::{Critical, Elevated, Normal};
        let approve = |resolver, level, fully_known, risk| {
            let origin = Some(AskOrigin {
                level,
                panes: [Some(OWN), None],
                fully_known,
            });
            authorize(resolver, ApprovalDecision::Approve, level, origin, risk).is_ok()
        };
        let middle = ApprovalLevel::RiskyOnly;
        for caller in [Caller::Outside, Caller::Unknown, Caller::InPane(OTHER)] {
            let other = Resolver::Other(caller);
            // Rated normal when it came, then rated higher: what holds now counts.
            assert!(!approve(other, middle, true, Critical));
            assert!(!approve(other, middle, true, Elevated));
            assert!(!approve(other, middle, false, Normal));
            assert!(approve(other, middle, true, Normal));
            assert!(approve(other, ApprovalLevel::Full, false, Critical));
        }
        let app = Resolver::App(Caller::Outside);
        assert!(approve(app, middle, false, Critical));
    }

    #[test]
    fn nothing_is_approved_at_once_unless_the_level_and_the_hook_allow_it()
    -> Result<(), termoth_redact::RedactError> {
        let classifier = RiskClassifier::new()?;
        let hook = HookDetail {
            kind: HookDetailKind::default(),
            tool: Some("Bash".to_owned()),
        };
        let rule = |level, hook: Option<&HookDetail>| {
            let risk = ApprovalRiskLevel::Normal;
            rule_for(level, risk, hook, None, &classifier, false)
        };
        assert_eq!(LevelCell::default().get(), ApprovalLevel::AskMe);
        assert_eq!(rule(ApprovalLevel::AskMe, Some(&hook)), None);
        // No exact command: not fully known, so not safe.
        assert_eq!(rule(ApprovalLevel::RiskyOnly, Some(&hook)), None);
        assert_eq!(rule(ApprovalLevel::Full, None), None);
        assert_eq!(
            rule(ApprovalLevel::Full, Some(&hook)),
            Some(ApprovalDecider::FullAutomation)
        );
        Ok(())
    }
}
