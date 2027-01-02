//! Hook history messages, and what a hook client says about the event it sends.

use core::fmt;

use serde::de::{Deserialize, Deserializer, Error as _, SeqAccess, Visitor};
use serde::ser::{Serialize, SerializeTuple, Serializer};

use crate::{ApprovalRiskLevel, AskContext, ClientMessage, ExactCommand, HookEventSummary};

/// First `Pong` `proto_minor` of a daemon that answers [`ClientMessage::ListHookHistory`]. Same
/// rule as [`crate::DAEMON_INFO_MIN_MINOR`].
pub const HOOK_HISTORY_MIN_MINOR: u16 = 6;

/// What the detail text of a hook event is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HookDetailKind {
    /// Not said by the sender, a path, or no longer known.
    #[default]
    Unknown,
    /// The command the agent asked to run.
    Command,
    /// Text the agent wrote about the action. It does not say what runs.
    Description,
}

/// What a hook client knows about the event in its [`ClientMessage::SubmitApproval`] or
/// [`ClientMessage::EmitHookEvent`].
#[derive(Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HookDetail {
    pub kind: HookDetailKind,
    pub tool: Option<String>,
}

impl fmt::Debug for HookDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookDetail")
            .field("kind", &self.kind)
            .field("tool_len", &self.tool.as_ref().map(String::len))
            .finish()
    }
}

/// A [`ClientMessage`] as it travels, with the optional [`HookDetail`] and [`ExactCommand`] after
/// it.
///
/// Without a detail the bytes are those of the message alone, which is what an older client
/// sends. An older daemon ignores what it does not know as trailing bytes of a newer minor
/// version. An `exact` command without a detail is sent after a default one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientRequest {
    pub message: ClientMessage,
    pub hook_detail: Option<HookDetail>,
    /// Only with [`ClientMessage::SubmitApproval`].
    pub exact: Option<ExactCommand>,
    /// Only with [`ClientMessage::SubmitApproval`]. Sent after an empty command when there is
    /// none.
    pub context: Option<AskContext>,
}

impl Serialize for ClientRequest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let has_exact = self.exact.is_some() || self.context.is_some();
        let has_detail = self.hook_detail.is_some() || has_exact;
        let len = 1
            + usize::from(has_detail)
            + usize::from(has_exact)
            + usize::from(self.context.is_some());
        let mut tuple = serializer.serialize_tuple(len)?;
        tuple.serialize_element(&self.message)?;
        if has_detail {
            tuple.serialize_element(&self.hook_detail.clone().unwrap_or_default())?;
        }
        if has_exact {
            let none = ExactCommand {
                parts: Vec::new(),
                missing_bytes: 0,
                missing_words: 0,
            };
            tuple.serialize_element(self.exact.as_ref().unwrap_or(&none))?;
        }
        if let Some(context) = &self.context {
            tuple.serialize_element(context)?;
        }
        tuple.end()
    }
}

impl<'de> Deserialize<'de> for ClientRequest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RequestVisitor;

        impl<'de> Visitor<'de> for RequestVisitor {
            type Value = ClientRequest;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a client message")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let message: ClientMessage = seq
                    .next_element()?
                    .ok_or_else(|| A::Error::invalid_length(0, &self))?;
                let takes_detail = matches!(
                    message,
                    ClientMessage::SubmitApproval(_) | ClientMessage::EmitHookEvent(_)
                );
                // A read error here is the end of an older client's message.
                let hook_detail: Option<HookDetail> = if takes_detail {
                    seq.next_element().ok().flatten()
                } else {
                    None
                };
                let exact: Option<ExactCommand> = if hook_detail.is_some()
                    && matches!(message, ClientMessage::SubmitApproval(_))
                {
                    seq.next_element().ok().flatten()
                } else {
                    None
                };
                let context = if exact.is_some() {
                    seq.next_element().ok().flatten()
                } else {
                    None
                };
                Ok(ClientRequest {
                    message,
                    hook_detail,
                    exact,
                    context,
                })
            }
        }

        deserializer.deserialize_tuple(4, RequestVisitor)
    }
}

/// A hook event a client already has, and the daemon instance it got it from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HookEventCursor {
    /// [`HookHistory::instance_id`] of the reply that carried the event.
    pub instance_id: u64,
    pub hook_event_id: u64,
}

/// Which hook events to list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HookHistoryQuery {
    /// At most [`crate::MAX_HOOK_EVENTS`], which is also what `None` asks for.
    pub limit: Option<u32>,
    pub approvals_only: bool,
    /// Only events recorded after this one.
    pub after: Option<HookEventCursor>,
}

/// One hook event with what the daemon still knows about it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HookHistoryEntry {
    pub event: HookEventSummary,
    /// Daemon instance that recorded the event; `None` when this one does not know.
    pub instance_id: Option<u64>,
    /// Redacted tool name as the hook client sent it.
    pub tool: Option<ToolLabel>,
    /// `None` for an event that was not an approval, or when no longer known.
    pub risk_level: Option<ApprovalRiskLevel>,
    pub detail_kind: HookDetailKind,
}

/// A redacted tool name, left out of [`fmt::Debug`].
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolLabel(pub String);

impl fmt::Debug for ToolLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ToolLabel({} bytes)", self.0.len())
    }
}

/// Reply to [`ClientMessage::ListHookHistory`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HookHistory {
    /// The daemon that answered, for the next [`HookEventCursor`].
    pub instance_id: u64,
    /// Newest first: by time, or by recording order when [`HookHistoryQuery::after`] was
    /// honoured.
    pub events: Vec<HookHistoryEntry>,
    /// Matching events were left out, by the row limit or the reply size. With a cursor this
    /// means there is a gap after it, so reload without one.
    pub truncated: bool,
    /// The cursor is from another daemon instance or its event is no longer kept. `events` is
    /// then a full listing that replaces what the client has.
    pub reset: bool,
}
