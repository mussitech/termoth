//! Text of hook events, held in memory only: the store keeps none of it, so what a running
//! daemon shows comes from here and is gone after a restart.

use std::collections::BTreeMap;

use termoth_protocol::{ApprovalRiskLevel, HookDetail};
use termoth_store::{HookEventRecord, MAX_STORED_HOOK_EVENTS};

/// Most events whose text is held per class (approval and external), as many as the store keeps.
const MAX_LIVE_HOOK_ENTRIES: usize = MAX_STORED_HOOK_EVENTS;
/// Most text bytes held per class, as much as one hook list reply may carry.
const MAX_LIVE_HOOK_BYTES: usize = 12 * 1024 * 1024;

/// Redacted text of one hook event.
#[derive(Clone)]
pub(crate) struct LiveHookText {
    pub(crate) agent_kind: String,
    pub(crate) hook_name: String,
    pub(crate) detail: String,
    pub(crate) meta: LiveHookMeta,
}

/// What is known about one hook event beside its text. Held with it, and lost with it.
#[derive(Clone, Default)]
pub(crate) struct LiveHookMeta {
    /// Tool name already redacted and bounded.
    pub(crate) hook: HookDetail,
    pub(crate) risk_level: Option<ApprovalRiskLevel>,
}

impl LiveHookText {
    fn len(&self) -> usize {
        self.agent_kind.len()
            + self.hook_name.len()
            + self.detail.len()
            + self.meta.hook.tool.as_ref().map_or(0, String::len)
    }
}

#[derive(Default)]
struct Class {
    by_seq: BTreeMap<i64, LiveHookText>,
    bytes: usize,
}

/// Hook event text by stored `seq`, bounded per class so external events never push out the text
/// of approvals.
#[derive(Default)]
pub(crate) struct LiveHookCache {
    approvals: Class,
    external: Class,
}

impl LiveHookCache {
    pub(crate) fn insert(&mut self, approval: bool, seq: i64, text: LiveHookText) {
        let class = if approval {
            &mut self.approvals
        } else {
            &mut self.external
        };
        class.bytes += text.len();
        if let Some(old) = class.by_seq.insert(seq, text) {
            class.bytes -= old.len();
        }
        while class.by_seq.len() > MAX_LIVE_HOOK_ENTRIES || class.bytes > MAX_LIVE_HOOK_BYTES {
            let Some((_, old)) = class.by_seq.pop_first() else {
                break;
            };
            class.bytes -= old.len();
        }
    }

    /// Puts the held text back into a stored row and returns what else is known about it.
    pub(crate) fn restore(&self, record: &mut HookEventRecord) -> Option<LiveHookMeta> {
        let class = if record.outcome.is_some() {
            &self.approvals
        } else {
            &self.external
        };
        let text = class.by_seq.get(&record.seq)?;
        record.agent_kind.clone_from(&text.agent_kind);
        record.hook_name.clone_from(&text.hook_name);
        record.detail.clone_from(&text.detail);
        Some(text.meta.clone())
    }
}
