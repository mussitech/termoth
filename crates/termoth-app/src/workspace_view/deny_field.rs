//! The deny reason field of Pending Asks, and what a key there may do. A one-letter shortcut
//! approves or denies, so text being typed must never become one: only the person ends the
//! field, and when it closes any other way the shortcuts wait for a new deliberate act.
//! Opening the list never opens the field.

/// A key of Pending Asks that acts on the selected ask, or opens something about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HubShortcut {
    Approve,
    Inspect,
    Deny,
    Dismiss,
    DismissOld,
    Jump,
}

/// The text of a field that closed without the person ending it. It is never logged.
struct KeptReason {
    ask_id: String,
    payload_sha256: Option<[u8; 32]>,
    draft: String,
}

impl std::fmt::Debug for KeptReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeptReason")
            .field("draft_len", &self.draft.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
pub(super) struct DenyField {
    /// The approval the reason is typed for; `None` with the field closed.
    ask_id: Option<String>,
    /// The command digest the field was opened for.
    payload_sha256: Option<[u8; 32]>,
    /// The field closed without the person ending it.
    keys_held: bool,
    /// One text at most, and never that of the approval in the field.
    kept: Option<KeptReason>,
}

impl DenyField {
    pub(super) fn editing(&self) -> Option<&str> {
        self.ask_id.as_deref()
    }

    pub(super) const fn payload_sha256(&self) -> Option<[u8; 32]> {
        self.payload_sha256
    }

    pub(super) const fn keys_held(&self) -> bool {
        self.keys_held
    }

    /// The person asked for the field. Returns the text kept for this approval and command.
    pub(super) fn open(
        &mut self,
        ask_id: String,
        payload_sha256: Option<[u8; 32]>,
    ) -> Option<String> {
        let kept = self.kept.take_if(|kept| kept.ask_id == ask_id);
        self.ask_id = Some(ask_id);
        self.payload_sha256 = payload_sha256;
        self.keys_held = false;
        kept.filter(|kept| kept.payload_sha256 == payload_sha256)
            .map(|kept| kept.draft)
    }

    /// The person ended it: `Escape`, its own cancel button, or sending the deny.
    pub(super) fn end(&mut self) {
        self.ask_id = None;
        self.keys_held = false;
    }

    /// It closes any other way, with `draft` typed in it.
    pub(super) fn close(&mut self, draft: &str) {
        let Some(ask_id) = self.ask_id.take() else {
            return;
        };
        self.keys_held = true;
        if !draft.trim().is_empty() {
            self.kept = Some(KeptReason {
                ask_id,
                payload_sha256: self.payload_sha256,
                draft: draft.to_owned(),
            });
        }
    }

    /// The person opened the list, which is a new act: no field is open and no key is held.
    pub(super) fn list_opened(&mut self, draft: &str) {
        self.close(draft);
        self.act();
    }

    /// Drops the kept text unless `stands` says its approval still asks for the same command.
    pub(super) fn forget_unless(&mut self, stands: impl FnOnce(&str, Option<[u8; 32]>) -> bool) {
        if let Some(kept) = &self.kept
            && !stands(&kept.ask_id, kept.payload_sha256)
        {
            self.kept = None;
        }
    }

    /// The person chose what the keys act on: an arrow, or a click on an ask.
    pub(super) fn act(&mut self) {
        self.keys_held = false;
    }

    /// The only way from a key of the list to what it does. `None` while the field takes the
    /// keys, and after it closed under the person.
    pub(super) fn shortcut(&self, key: &str) -> Option<HubShortcut> {
        if self.ask_id.is_some() || self.keys_held {
            return None;
        }
        match key {
            "enter" => Some(HubShortcut::Jump),
            "s" => Some(HubShortcut::Approve),
            "v" => Some(HubShortcut::Inspect),
            "n" => Some(HubShortcut::Deny),
            "x" => Some(HubShortcut::Dismiss),
            "o" => Some(HubShortcut::DismissOld),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_typed_for_a_deny_reason_never_reaches_a_shortcut() {
        let typed = || {
            "stop, not now: vox"
                .chars()
                .map(String::from)
                .chain(["enter".to_owned()])
        };
        let mut field = DenyField::default();
        field.open("approval-1".to_owned(), None);
        assert!(typed().all(|key| field.shortcut(&key).is_none()));

        // Closed under the person, who types on.
        field.close("stop");
        assert!(typed().all(|key| field.shortcut(&key).is_none()));
        field.close("");
        assert!(typed().all(|key| field.shortcut(&key).is_none()));

        field.act();
        assert_eq!(field.shortcut("s"), Some(HubShortcut::Approve));

        // Opening the list opens no field, over an open one either; only the person gets the
        // text back.
        field.open("approval-1".to_owned(), None);
        field.list_opened("not now");
        assert_eq!(field.editing(), None);
        assert_eq!(
            field.open("approval-1".to_owned(), None).as_deref(),
            Some("not now")
        );
    }
}
