//! What a resume or a forget of the peer list answered, said in the footer while the list is not
//! on screen.

use gpui::{App, SharedString};
use termoth_protocol::{MthopPeerLocation, PaneId};

use super::{RECONNECTED_RESUMING, STILL_RESUMING, WorkspaceView};
use crate::chrome::agents::AgentsPage;
use crate::chrome::footer::{Notice, NoticeKind, NoticeSlot};
use crate::chrome::peer_actions::ForgetReport;
use crate::control_plane_state::SurfaceMode;

/// Adds what the peer list would show to `list`, errors first as the rest of it.
fn with_peer_results(
    mut list: Vec<Notice>,
    notice: Option<&str>,
    report: Option<&ForgetReport>,
) -> Vec<Notice> {
    let resume = notice.map(|text| Notice {
        slot: NoticeSlot::PeerResume,
        kind: if text == STILL_RESUMING || text == RECONNECTED_RESUMING {
            NoticeKind::Information
        } else {
            NoticeKind::Error
        },
        text: text.to_owned().into(),
    });
    let forget = report.map(|report| Notice {
        slot: NoticeSlot::PeerForget,
        kind: if report.leaves_by_itself() {
            NoticeKind::Information
        } else {
            NoticeKind::Error
        },
        text: report.summary().line.into(),
    });
    list.splice(0..0, resume.into_iter().chain(forget));
    list.sort_by_key(|notice| notice.kind);
    list
}

impl WorkspaceView {
    /// Whether the person can read the peer list.
    pub(super) fn peers_on_screen(&self) -> bool {
        matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
            && !self.win.control_plane.settings_shown
            && self.win.agents_page == AgentsPage::Peers
    }

    /// The notice of the peer list, as the footer would say it.
    pub(super) fn peer_list_notice(&self) -> Option<Notice> {
        let notice = self.win.peer_notice.as_ref();
        let text = notice.map(|notice| notice.text.as_ref());
        with_peer_results(Vec::new(), text, None).pop()
    }

    /// What the footer of this window says.
    pub(super) fn footer_notices(&self) -> Vec<Notice> {
        let list = self.win.notices.list();
        if self.peers_on_screen() {
            return list;
        }
        let notice = self.win.peer_notice.as_ref();
        with_peer_results(
            list,
            notice.map(|notice| notice.text.as_ref()),
            self.win.peer_forget.report.as_ref(),
        )
    }

    /// The `×` of the peer list's notice: one that has changed since stays.
    pub(super) fn dismiss_peer_notice(&mut self, shown: Option<&Notice>) {
        if self.peer_list_notice().as_ref() == shown {
            self.win.peer_notice = None;
        }
    }

    /// The name of the session a resume was asked for.
    pub(super) fn session_name(&self, key: u64, cx: &App) -> Option<SharedString> {
        let mut peers = self.agent_peer_items(cx).into_iter();
        peers.find(|peer| peer.key == key).map(|peer| peer.name)
    }

    /// The name of the session `mthop` places in `pane`.
    pub(super) fn session_name_in(&self, pane: PaneId, cx: &App) -> Option<SharedString> {
        let shared = self.shared.read(cx);
        let plane = &shared.control_plane;
        let mut placed = plane.mthop_peers.iter().zip(&plane.mthop_places);
        let (peer, _) =
            placed.find(|(_, place)| place.location == MthopPeerLocation::InPane(pane))?;
        Some(shared.sanitize(&peer.name).into())
    }

    /// The `×` of a footer notice.
    pub(super) fn dismiss_footer_notice(&mut self, shown: &Notice) {
        // One that has changed since stays.
        if !self.footer_notices().contains(shown) {
            return;
        }
        match shown.slot {
            NoticeSlot::PeerResume => self.win.peer_notice = None,
            NoticeSlot::PeerForget => {
                self.win.peer_forget.report = None;
                self.win.peer_forget.leaving = None;
            }
            _ => self.win.notices.dismiss(shown),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{NoticeKind, NoticeSlot, with_peer_results};
    use crate::chrome::peer_actions::ForgetReport;

    #[test]
    fn what_a_resume_and_a_forget_answered_is_said_off_the_peer_list() {
        let report = ForgetReport::nothing_forgotten("Nothing was forgotten.");
        let list = with_peer_results(Vec::new(), Some("The folder is gone"), Some(&report));
        let said: Vec<_> = list
            .iter()
            .map(|notice| (notice.slot, notice.kind, notice.text.as_ref()))
            .collect();
        assert_eq!(
            said,
            [
                (
                    NoticeSlot::PeerResume,
                    NoticeKind::Error,
                    "The folder is gone"
                ),
                (
                    NoticeSlot::PeerForget,
                    NoticeKind::Error,
                    "Nothing was forgotten."
                ),
            ]
        );
    }
}
