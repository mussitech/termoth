//! What the footer says until its `×`. Each kind has its own slot, so that none replaces another.

use super::{NOT_CONNECTED_NOTICE, STILL_RESUMING};
use crate::chrome::footer::{Notice, NoticeKind, NoticeSlot};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DaemonNotice {
    pub(super) text: String,
    pub(super) important: bool,
}

#[derive(Default)]
pub(super) struct FooterNotices {
    /// What a resume answered.
    pub(super) resume: Option<String>,
    /// Why the layout is not being saved.
    layout: Option<&'static str>,
    /// The reason closed with the `×`, not said again while it lasts.
    layout_closed: Option<&'static str>,
    /// Where an earlier layout went when saving went on.
    pub(super) kept: Option<String>,
    /// A resume is taking long; not true once it is answered.
    pub(super) resume_slow: bool,
    /// Why a restart to update did not happen.
    pub(super) update: Option<String>,
    /// A restart that failed.
    restart: Option<DaemonNotice>,
    /// Latest other daemon error; one slot, so repeats never pile up.
    daemon: Option<DaemonNotice>,
    /// An action was refused for lack of a daemon; not true once one answers.
    pub(super) offline: bool,
    /// What happened to the clipboard.
    pub(super) clipboard: Option<(NoticeKind, String)>,
    /// The notice the keys are on in the open panel; one that has changed since matches none.
    pub(super) focused: Option<Notice>,
}

impl FooterNotices {
    /// What is said, errors first.
    pub(super) fn list(&self) -> Vec<Notice> {
        use NoticeKind::{Error, Information};
        use NoticeSlot as Slot;
        let (copy_kind, copy) = match &self.clipboard {
            Some((kind, text)) => (*kind, Some(text.as_str())),
            None => (Information, None),
        };
        let restart = self.restart.as_ref().map(|notice| notice.text.as_str());
        let daemon = self.daemon.as_ref().map(|notice| notice.text.as_str());
        let offline = self.offline.then_some(NOT_CONNECTED_NOTICE);
        let slow = self.resume_slow.then_some(STILL_RESUMING);
        let mut list: Vec<Notice> = [
            (Slot::Resume, Error, self.resume.as_deref()),
            (Slot::Update, Error, self.update.as_deref()),
            (Slot::Restart, Error, restart),
            (Slot::Daemon, Error, daemon),
            (Slot::Offline, Error, offline),
            (Slot::Layout, Error, self.layout),
            (Slot::ResumeSlow, Information, slow),
            (Slot::Kept, Information, self.kept.as_deref()),
            (Slot::Clipboard, copy_kind, copy),
        ]
        .into_iter()
        .filter_map(|(slot, kind, text)| {
            let text = text?.to_owned().into();
            Some(Notice { slot, kind, text })
        })
        .collect();
        // Stable: each kind keeps the order above.
        list.sort_by_key(|notice| notice.kind);
        list
    }

    /// The `×`, for the notice that was on screen. One that has changed since stays.
    pub(super) fn dismiss(&mut self, shown: &Notice) {
        if !self.list().contains(shown) {
            return;
        }
        match shown.slot {
            NoticeSlot::Resume => self.resume = None,
            NoticeSlot::Update => self.update = None,
            NoticeSlot::Restart => self.restart = None,
            NoticeSlot::Daemon => self.daemon = None,
            NoticeSlot::Offline => self.offline = false,
            NoticeSlot::Layout => self.layout_closed = self.layout.take(),
            NoticeSlot::ResumeSlow => self.resume_slow = false,
            NoticeSlot::Kept => self.kept = None,
            NoticeSlot::Clipboard => self.clipboard = None,
            // Not held here: `dismiss_footer_notice`.
            NoticeSlot::PeerResume | NoticeSlot::PeerForget => {}
        }
    }

    /// Takes why the layout is not being saved; `true` when what is said changed.
    pub(super) fn layout_held(&mut self, held: Option<&'static str>) -> bool {
        self.layout_closed = self.layout_closed.filter(|closed| held == Some(*closed));
        let said = held.filter(|_| self.layout_closed.is_none());
        std::mem::replace(&mut self.layout, said) != said
    }

    /// A failed restart and a later error are both said.
    pub(super) fn daemon_failed(&mut self, notice: DaemonNotice) {
        if notice.important {
            self.restart = Some(notice);
        } else {
            self.daemon = Some(notice);
        }
    }

    /// Errors stay across a lost connection.
    pub(super) fn connected(&mut self) {
        self.offline = false;
    }

    /// Only the failure of the restart being retried goes.
    pub(super) fn retry_restart(&mut self) {
        self.restart = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{DaemonNotice, FooterNotices};

    #[test]
    fn errors_come_first_and_only_what_was_shown_is_dismissed() {
        let failed = |text: &str| DaemonNotice {
            text: text.to_owned(),
            important: false,
        };
        let said = |notices: &FooterNotices| -> Vec<String> {
            let list = notices.list();
            list.iter().map(|notice| notice.text.to_string()).collect()
        };
        let mut notices = FooterNotices {
            resume: Some("refused".to_owned()),
            kept: Some("kept".to_owned()),
            offline: true,
            ..FooterNotices::default()
        };
        notices.layout_held(Some("not saved"));
        notices.daemon_failed(failed("spawn failed"));
        notices.connected();
        let drawn = notices.list();
        // A later error takes the daemon's slot, and the `×` of the earlier one leaves it.
        notices.daemon_failed(failed("split failed"));
        notices.dismiss(&drawn[1]);
        let mut left = vec!["refused", "split failed", "not saved", "kept"];
        while !left.is_empty() {
            assert_eq!(said(&notices), left);
            let first = notices.list();
            notices.dismiss(&first[0]);
            left.remove(0);
        }
        // Closed, the layout's reason is not said again while it lasts.
        assert!(!notices.layout_held(Some("not saved")));
        assert!(said(&notices).is_empty());
    }
}
