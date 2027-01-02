//! What closing a set of terminals would end.

use std::collections::{BTreeMap, BTreeSet};

use termoth_protocol::{ApprovalId, CodingAgent, PaneId, PaneStatus, is_shell_or_wrapper};

/// What the app knows of one terminal that would close.
#[derive(Debug, Clone, Copy)]
pub(super) struct PaneFacts<'a> {
    pub(super) pane: PaneId,
    /// `None` for a terminal of a tab that has not appeared.
    pub(super) status: Option<PaneStatus>,
    /// Opened by this window and never shown, so nothing ran in it.
    pub(super) untouched: bool,
    /// The foreground process and the size of the process tree, read for this decision; `None`
    /// when they could not be read.
    pub(super) sample: Option<(Option<&'a str>, usize)>,
    /// The name of a job that runs behind the shell's prompt, where the OS tells.
    pub(super) job: Option<&'a str>,
    /// The shell has marked the end of a command before.
    pub(super) marks_commands: bool,
    /// The terminal takes bracketed paste: a line editor waits for input.
    pub(super) line_editor: bool,
    /// An `mthop` session is placed in it.
    pub(super) session: bool,
}

/// Ordered by how much is known to be lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Running {
    Unknown,
    Program,
    Agent,
}

/// What runs in a terminal, and the name of its process when that says something.
fn running(facts: &PaneFacts<'_>) -> Option<(Running, Option<String>)> {
    if matches!(facts.status, Some(PaneStatus::Exited { .. })) {
        return None;
    }
    let name = facts.sample.and_then(|(name, _)| name);
    let agent = name.filter(|name| CodingAgent::from_process_name(name).is_some());
    if facts.session || agent.is_some() {
        return Some((Running::Agent, agent.map(str::to_owned)));
    }
    if facts.untouched {
        return None;
    }
    if let Some(job) = facts.job {
        let name = name
            .filter(|name| !is_shell_or_wrapper(name))
            .unwrap_or(job);
        return Some((Running::Program, Some(name.to_owned())));
    }
    let (Some(name), Some((_, processes @ 1..))) = (name, facts.sample) else {
        return Some((Running::Unknown, None));
    };
    // A command of the shell itself. After `exec` the end mark never comes, but the new shell's
    // line editor shows that it waits.
    let own_command =
        facts.status == Some(PaneStatus::Working) && facts.marks_commands && !facts.line_editor;
    // A shell script looks like a shell. Only the shell's own mark says that the children of one
    // at its prompt are its helpers.
    let child = processes > 1 && facts.status != Some(PaneStatus::Idle);
    let shell = is_shell_or_wrapper(name);
    (!shell || own_command || child).then(|| (Running::Program, (!shell).then(|| name.to_owned())))
}

/// A held approval, and the terminal it came from if any.
pub(super) type Held = (Option<PaneId>, Option<ApprovalId>);

/// What closing would end.
#[derive(Debug, Default)]
pub(super) struct AtStake {
    pub(super) running: BTreeMap<PaneId, (Running, Option<String>)>,
    pub(super) approvals: BTreeSet<Held>,
}

impl AtStake {
    /// Approvals from terminals outside `panes` are left out; those from no terminal are not.
    pub(super) fn of<'a>(
        panes: impl IntoIterator<Item = PaneFacts<'a>>,
        approvals: impl IntoIterator<Item = Held>,
    ) -> Self {
        let mut all = BTreeSet::new();
        let mut at_stake = Self::default();
        for facts in panes {
            all.insert(facts.pane);
            if let Some(what) = running(&facts) {
                at_stake.running.insert(facts.pane, what);
            }
        }
        at_stake.approvals = approvals
            .into_iter()
            .filter(|(pane, _)| pane.is_none_or(|pane| all.contains(&pane)))
            .collect();
        at_stake
    }

    pub(super) fn is_empty(&self) -> bool {
        self.running.is_empty() && self.approvals.is_empty()
    }

    /// Whether something is at stake that was not when the person was shown `seen`. Programs are
    /// not told apart by name, which changes all through a build. A terminal that could not be
    /// read this time is nothing new: nobody is asked twice for the same thing.
    pub(super) fn has_more_than(&self, seen: &Self) -> bool {
        !self.approvals.is_subset(&seen.approvals)
            || self.running.iter().any(|(pane, &(what, _))| {
                what > seen
                    .running
                    .get(pane)
                    .map_or(Running::Unknown, |&(before, _)| before)
            })
    }

    /// How much there is, in words; empty when there is nothing.
    pub(super) fn summary(&self, tabs: usize) -> String {
        let count = |what| {
            self.running
                .values()
                .filter(|&&(running, _)| running == what)
                .count()
        };
        [
            (tabs, "tab", "tabs"),
            (count(Running::Agent), "agent running", "agents running"),
            (
                count(Running::Program),
                "program running",
                "programs running",
            ),
            (
                count(Running::Unknown),
                "terminal that may be running something",
                "terminals that may be running something",
            ),
            (
                self.approvals.len(),
                "approval waiting",
                "approvals waiting",
            ),
        ]
        .into_iter()
        .filter(|&(n, _, _)| n > 0)
        .map(|(n, one, many)| format!("{n} {}", if n == 1 { one } else { many }))
        .collect::<Vec<_>>()
        .join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_asks_only_when_it_would_end_something() {
        let pane = |id, status, sample| PaneFacts {
            pane: PaneId(id),
            status: Some(status),
            untouched: false,
            sample,
            job: None,
            marks_commands: false,
            line_editor: false,
            session: false,
        };
        let shell = Some((Some("zsh"), 1));
        let with_child = Some((Some("bash"), 2));
        let idle = pane(1, PaneStatus::Idle, Some((Some("zsh"), 2)));
        assert!(AtStake::of([idle], []).is_empty());
        // A job behind the prompt is not a helper of the idle shell.
        let job = PaneFacts {
            job: Some("bash"),
            ..idle
        };
        assert!(!AtStake::of([job], []).is_empty());
        // After `exec zsh` the end mark never comes: the new shell waits in its line editor.
        let replaced = PaneFacts {
            marks_commands: true,
            line_editor: true,
            ..pane(1, PaneStatus::Working, shell)
        };
        assert!(AtStake::of([replaced], []).is_empty());
        // Nor is a shell without marks, which stays `Working`.
        assert!(AtStake::of([pane(1, PaneStatus::Working, shell)], []).is_empty());

        for busy in [
            pane(1, PaneStatus::Idle, Some((Some("vim"), 2))),
            // A command just typed in a new tab or a shell without marks.
            pane(1, PaneStatus::Working, with_child),
            pane(1, PaneStatus::Idle, Some((None, 0))),
            pane(1, PaneStatus::Idle, None),
            PaneFacts {
                line_editor: false,
                ..replaced
            },
        ] {
            assert!(!AtStake::of([busy], []).is_empty(), "{busy:?}");
        }

        let approval = (Some(PaneId(1)), None);
        let seen = AtStake::of([idle], [approval, (Some(PaneId(9)), None)]);
        assert_eq!(seen.approvals, BTreeSet::from([approval]));

        let agent = pane(2, PaneStatus::Working, Some((Some("claude"), 3)));
        let now = AtStake::of([idle, agent], [approval]);
        assert!(now.has_more_than(&seen));
        assert!(!seen.has_more_than(&now));

        // What was not known and is now asks again.
        let unread = AtStake::of([pane(2, PaneStatus::Working, None)], []);
        let program = AtStake::of([pane(2, PaneStatus::Working, with_child)], []);
        let agent = AtStake::of([agent], []);
        assert!(program.has_more_than(&unread));
        assert!(agent.has_more_than(&unread));
        assert!(agent.has_more_than(&program));
        assert!(!unread.has_more_than(&program));
        // A second read that fails does not ask about the idle shells again.
        assert!(!unread.has_more_than(&AtStake::of([idle], [])));
    }
}
