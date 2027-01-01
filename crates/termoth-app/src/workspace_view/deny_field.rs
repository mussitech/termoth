//! The deny reason field of Pending Asks, and what a key there may do. A one-letter shortcut
//! approves or denies, so text being typed must never become one: only the person ends the
//! field, and when it closes any other way the shortcuts wait for a new deliberate act.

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

#[derive(Debug, Default)]
pub(super) struct DenyField {
    /// The approval the reason is typed for; `None` with the field closed.
    ask_id: Option<String>,
    /// The field closed without the person ending it.
    keys_held: bool,
}

impl DenyField {
    pub(super) fn editing(&self) -> Option<&str> {
        self.ask_id.as_deref()
    }

    pub(super) const fn keys_held(&self) -> bool {
        self.keys_held
    }

    pub(super) fn open(&mut self, ask_id: String) {
        self.ask_id = Some(ask_id);
        self.keys_held = false;
    }

    /// The person ended it: `Escape`, its own cancel button, or sending the deny.
    pub(super) fn end(&mut self) {
        self.ask_id = None;
        self.keys_held = false;
    }

    /// It closes any other way.
    pub(super) fn close(&mut self) {
        if self.ask_id.take().is_some() {
            self.keys_held = true;
        }
    }

    /// The person chose what the keys act on: an arrow, or a click on an ask.
    pub(super) fn act(&mut self) {
        self.keys_held = false;
    }

    /// The text this opening of the list was meant to show again is gone.
    pub(super) fn hold_keys(&mut self, held: bool) {
        self.keys_held = held;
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
        field.open("approval-1".to_owned());
        assert!(typed().all(|key| field.shortcut(&key).is_none()));

        // Closed under the person, who types on.
        field.close();
        assert!(typed().all(|key| field.shortcut(&key).is_none()));
        field.close();
        assert!(typed().all(|key| field.shortcut(&key).is_none()));

        field.act();
        assert_eq!(field.shortcut("s"), Some(HubShortcut::Approve));
    }
}
