//! The view's side of [`crate::mthop_notice`] and of its card.

use std::rc::Rc;
use std::time::Duration;

use gpui::{AnyElement, Context, SharedString, Task, WeakEntity, Window};
use termoth_protocol::{MthopPeerLocation, MthopPeerStatus, PaneId, PendingAskSummary};
use termoth_ui::TermothTheme;

use super::{JumpTrigger, WorkspaceView, unix_now_ms};
use crate::chrome::UiAction;
use crate::chrome::mthop_notice::{
    MTHOP_NOTICE_GAP_PX, MTHOP_NOTICE_HEIGHT_PX, MTHOP_NOTICE_WIDTH_PX, MthopNoticeModel,
    render_mthop_notice,
};
use crate::chrome::titlebar::COMMAND_HEADER_HEIGHT_PX;
use crate::control_plane_state::{SurfaceMode, agent_question_parties};
use crate::mthop_notice::{Asked, QuestionNotices, Why};

/// How long the card stays where it can be seen.
const LINGER: Duration = Duration::from_secs(10);
/// Keeps the card under the Agent View's own header buttons.
const AGENT_VIEW_HEADER_PX: f32 = 48.0;

#[derive(Debug, Default)]
pub(super) struct MthopNotice {
    pub(super) questions: QuestionNotices,
    serial: u64,
    /// Takes the card down; dropping it cancels.
    expiry: Option<Task<()>>,
}

impl WorkspaceView {
    /// Takes in the pending list just applied.
    pub(super) fn observe_mthop_questions(&mut self, window: &Window, cx: &mut Context<Self>) {
        let appears = self.mthop_notice.questions.is_empty();
        let mut questions = std::mem::take(&mut self.mthop_notice.questions);
        let joined = questions.observe(&self.control_plane.pending_asks, unix_now_ms(), |ask| {
            self.asked_state(ask)
        });
        self.mthop_notice.questions = questions;
        if self.control_plane.asks_hub.open {
            // The list shows it.
            self.mthop_notice.questions.dismiss();
        } else if joined {
            // Says where the asked session runs, for the card's action.
            self.daemon.list_mthop_peers();
            if appears {
                self.mthop_notice.serial = self.mthop_notice.serial.wrapping_add(1);
            }
            // A question that joins starts the card's time over.
            self.mthop_notice.expiry = None;
            self.time_mthop_notice(window, cx);
        }
        cx.notify();
    }

    /// Runs the card's time only while it can be seen, from the start each time: not while the
    /// window is behind, nor while an overlay covers the card.
    pub(super) fn time_mthop_notice(&mut self, window: &Window, cx: &mut Context<Self>) {
        let seen = window.is_window_active()
            && !self.has_overlay()
            && !self.mthop_notice.questions.is_empty();
        if !seen {
            self.mthop_notice.expiry = None;
        } else if self.mthop_notice.expiry.is_none() {
            self.mthop_notice.expiry = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
                cx.background_executor().timer(LINGER).await;
                let _ = this.update(cx, |view, cx| {
                    view.mthop_notice.questions.dismiss();
                    cx.notify();
                });
            }));
        }
    }

    /// Where the session asked is in the peer list.
    fn asked_peer(&self, ask: &PendingAskSummary) -> Option<usize> {
        let peers = &self.control_plane.mthop_peers;
        let (_, asked) = agent_question_parties(ask, peers)?;
        let mut named = peers
            .iter()
            .enumerate()
            .filter(|(_, peer)| peer.name == asked);
        let (index, _) = named.next()?;
        // Two names that read the same could be either.
        named.next().is_none().then_some(index)
    }

    /// The pane of this window that the session asked runs in.
    fn asked_pane(&self, ask: &PendingAskSummary) -> Option<PaneId> {
        let index = self.asked_peer(ask)?;
        match self.control_plane.mthop_places.get(index)?.location {
            MthopPeerLocation::InPane(pane_id) if self.workspace.contains_pane(pane_id) => {
                Some(pane_id)
            }
            _ => None,
        }
    }

    /// Whether the session asked can answer, as far as this window knows.
    fn asked_state(&self, ask: &PendingAskSummary) -> Asked {
        let Some(peer) = self
            .asked_peer(ask)
            .and_then(|index| self.control_plane.mthop_peers.get(index))
        else {
            return Asked::Unknown;
        };
        match peer.status {
            MthopPeerStatus::Offline => Asked::Cannot(Why::Closed),
            MthopPeerStatus::Limited => Asked::Cannot(Why::LimitReached),
            MthopPeerStatus::Online | MthopPeerStatus::Listening => {
                // A terminal with two sessions does not say which of them waits.
                let waits = self.asked_pane(ask).is_some_and(|pane_id| {
                    let here = MthopPeerLocation::InPane(pane_id);
                    let places = &self.control_plane.mthop_places;
                    places.iter().filter(|place| place.location == here).count() == 1
                        && self.pane_waiting(pane_id).is_some()
                });
                if waits {
                    Asked::Cannot(Why::WaitingForYou)
                } else {
                    Asked::CanAnswer
                }
            }
        }
    }

    /// Goes to the pane of the one question, else to its row in Pending Asks.
    fn open_mthop_notice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self
            .mthop_notice
            .questions
            .shown(&self.control_plane.pending_asks);
        let Some(&(first, _)) = shown.first() else {
            return;
        };
        let ask_id = first.ask_id.clone();
        let pane = (shown.len() == 1).then(|| self.asked_pane(first)).flatten();
        self.mthop_notice.questions.dismiss();
        self.dismiss_inline_rename_if_active(window, cx);
        self.blur_agent_composer();
        if let Some(pane_id) = pane {
            self.jump_to_waiting(pane_id, JumpTrigger::Pointer, window, cx);
        } else {
            self.open_asks_hub(window, cx);
            self.control_plane.select_ask(&ask_id);
            self.scroll_asks_hub_to_selected();
        }
        cx.notify();
    }

    /// The card, at the top right, or at the bottom right when the top would cover the line the
    /// cursor is on or the find bar.
    pub(super) fn render_mthop_notice(
        &self,
        theme: &TermothTheme,
        window: &Window,
        view: WeakEntity<Self>,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let shown = self
            .mthop_notice
            .questions
            .shown(&self.control_plane.pending_asks);
        let &(first, why) = shown.first()?;
        let (asker, _) = agent_question_parties(first, &self.control_plane.mthop_peers)?;
        let text = self.question_texts.get(&first.ask_id)?;
        let who = format!("{} asks {}", self.sanitize(asker), text.asked);
        let (heading, words) = if shown.len() == 1 {
            (who, text.first_line.clone())
        } else {
            (
                format!("{} questions between agents", shown.len()),
                SharedString::from(format!("{who}, and {} more", shown.len() - 1)),
            )
        };

        let viewport = window.viewport_size();
        let width = MTHOP_NOTICE_WIDTH_PX
            .min(f32::from(viewport.width) - 2.0 * MTHOP_NOTICE_GAP_PX)
            .max(0.0);
        let terminal = matches!(self.control_plane.surface_mode, SurfaceMode::Terminal);
        let under_header = COMMAND_HEADER_HEIGHT_PX + MTHOP_NOTICE_GAP_PX;
        let top = if terminal {
            under_header
        } else {
            under_header + AGENT_VIEW_HEADER_PX
        };
        let left = f32::from(viewport.width) - MTHOP_NOTICE_GAP_PX - width;
        let covers_typing = terminal
            && self
                .workspace
                .active_pane()
                .and_then(|pane_id| self.panes.get(&pane_id))
                .and_then(|pane| pane.canvas.read(cx).cursor_line())
                .is_some_and(|line| {
                    f32::from(line.top()) < top + MTHOP_NOTICE_HEIGHT_PX
                        && f32::from(line.bottom()) > top
                        && f32::from(line.right()) > left
                });
        let top = if covers_typing || (terminal && self.find_bar.open) {
            f32::from(viewport.height)
                - f32::from(theme.geometry.footer_height)
                - MTHOP_NOTICE_GAP_PX
                - MTHOP_NOTICE_HEIGHT_PX
        } else {
            top
        };

        let open: UiAction = {
            let view = view.clone();
            Rc::new(move |window, cx| {
                let _ = view.update(cx, |this, cx| this.open_mthop_notice(window, cx));
            })
        };
        let close: UiAction = Rc::new(move |_, cx| {
            let _ = view.update(cx, |this, cx| {
                this.mthop_notice.questions.dismiss();
                cx.notify();
            });
        });
        Some(render_mthop_notice(
            theme,
            MthopNoticeModel {
                heading: heading.into(),
                words,
                why: why.words(unix_now_ms(), first.created_at_ms).into(),
                top,
                width,
                serial: self.mthop_notice.serial,
            },
            &open,
            &close,
        ))
    }
}
