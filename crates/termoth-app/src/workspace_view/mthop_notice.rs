//! The view's side of [`crate::mthop_notice`] and of its card.

use std::rc::Rc;
use std::time::Duration;

use gpui::{AnyElement, Context, Task, WeakEntity, Window};
use termoth_protocol::{MthopPeerLocation, MthopPeerStatus, PaneId, PendingAskSummary};
use termoth_ui::TermothTheme;

use super::{JumpTrigger, WorkspaceView, unix_now_ms};
use crate::chrome::UiAction;
use crate::chrome::mthop_notice::{
    MTHOP_NOTICE_GAP_PX, MTHOP_NOTICE_HEIGHT_PX, MTHOP_NOTICE_WIDTH_PX, MthopNoticeModel,
    MthopNoticeWords, render_mthop_notice,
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
    /// `None` until the card is first drawn.
    corner: Option<Corner>,
    /// Takes the card down; dropping it cancels.
    expiry: Option<Task<()>>,
}

/// Which corner the card is in. It moves at most once, whatever the program does with the
/// cursor.
#[derive(Debug, Clone, Copy)]
struct Corner {
    bottom: bool,
    moved: bool,
}

impl WorkspaceView {
    /// Takes in the latest pending and peer lists.
    pub(super) fn observe_mthop_questions(&mut self, window: &Window, cx: &mut Context<Self>) {
        // Before the first pending list, an empty one would make all that it holds look new.
        if !self.control_plane.has_snapshot() {
            return;
        }
        let appears = self.mthop_notice.questions.is_empty();
        let in_list = self.control_plane.asks_hub.open && window.is_window_active();
        let mut questions = std::mem::take(&mut self.mthop_notice.questions);
        let joined = questions.observe(
            &self.control_plane.pending_asks,
            unix_now_ms(),
            in_list,
            |ask| self.asked_state(ask),
        );
        self.mthop_notice.questions = questions;
        if joined {
            // Says where the asked session runs, for the card's action.
            self.daemon.list_mthop_peers();
            if appears {
                self.mthop_notice.serial = self.mthop_notice.serial.wrapping_add(1);
                self.mthop_notice.corner = None;
            }
        }
        self.time_mthop_notice(window, cx);
        cx.notify();
    }

    /// Runs the card's time only while it can be seen, from the start each time: not while the
    /// window is behind, nor while an overlay covers the card. A question that joins does not
    /// start it over.
    pub(super) fn time_mthop_notice(&mut self, window: &Window, cx: &mut Context<Self>) {
        let active = window.is_window_active();
        if active && self.control_plane.asks_hub.open {
            // The list shows what the card held.
            self.mthop_notice.questions.dismiss();
        }
        let drawn = self
            .mthop_notice
            .questions
            .shown(&self.control_plane.pending_asks)
            .first()
            .is_some_and(|(ask, _)| self.question_texts.contains_key(&ask.ask_id));
        if !(active && drawn && !self.has_overlay()) {
            self.mthop_notice.expiry = None;
        } else if self.mthop_notice.expiry.is_none() {
            self.mthop_notice.expiry = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
                cx.background_executor().timer(LINGER).await;
                let _ = this.update(cx, |view, cx| {
                    view.mthop_notice.questions.put_away(unix_now_ms());
                    cx.notify();
                });
            }));
        }
    }

    /// For each frame: notes that the card is in view, and keeps its corner off the line the
    /// cursor is on and off the find bar.
    pub(super) fn place_mthop_notice(
        &mut self,
        theme: &TermothTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.time_mthop_notice(window, cx);
        if self.mthop_notice.expiry.is_some() {
            self.mthop_notice.questions.saw();
        }
        if self.mthop_notice.questions.is_empty() {
            self.mthop_notice.corner = None;
            return;
        }
        let corner = self.mthop_notice.corner;
        let bottom = corner.is_some_and(|corner| corner.bottom);
        if corner.is_some_and(|corner| corner.moved)
            || !self.mthop_notice_covers(bottom, theme, window, cx)
        {
            self.mthop_notice.corner.get_or_insert(Corner {
                bottom,
                moved: false,
            });
            return;
        }
        self.mthop_notice.corner = Some(Corner {
            bottom: !bottom,
            moved: corner.is_some(),
        });
    }

    /// Whether the card in that corner would cover what is being typed or searched. Only the
    /// terminal has either.
    fn mthop_notice_covers(
        &self,
        bottom: bool,
        theme: &TermothTheme,
        window: &Window,
        cx: &Context<Self>,
    ) -> bool {
        if !matches!(self.control_plane.surface_mode, SurfaceMode::Terminal) {
            return false;
        }
        if !bottom && self.find_bar.open {
            return true;
        }
        let (left, width) = mthop_notice_span(window);
        let top = mthop_notice_top(bottom, true, theme, window);
        self.workspace
            .active_pane()
            .and_then(|pane_id| self.panes.get(&pane_id))
            .and_then(|pane| pane.canvas.read(cx).cursor_line())
            .is_some_and(|line| {
                f32::from(line.top()) < top + MTHOP_NOTICE_HEIGHT_PX
                    && f32::from(line.bottom()) > top
                    && f32::from(line.left()) < left + width
                    && f32::from(line.right()) > left
            })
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
        // The second click of a double click is not for what comes next.
        self.swallow_repeat_clicks = true;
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

    /// The card, in the corner chosen by [`Self::place_mthop_notice`].
    pub(super) fn render_mthop_notice(
        &self,
        theme: &TermothTheme,
        window: &Window,
        view: WeakEntity<Self>,
    ) -> Option<AnyElement> {
        let shown = self
            .mthop_notice
            .questions
            .shown(&self.control_plane.pending_asks);
        let &(first, why) = shown.first()?;
        let text = self.question_texts.get(&first.ask_id)?;
        let more = shown.len() - 1;

        let terminal = matches!(self.control_plane.surface_mode, SurfaceMode::Terminal);
        let bottom = self.mthop_notice.corner.is_some_and(|corner| corner.bottom);
        let (_, width) = mthop_notice_span(window);
        // What "Go and see" does now: a button that comes to do something else starts over.
        let pane = (more == 0).then(|| self.asked_pane(first)).flatten();
        let card = format!("{}-{}", self.mthop_notice.serial, first.ask_id);
        let target = format!("{card}-{}-{pane:?}", more > 0);

        let open: UiAction = {
            let view = view.clone();
            Rc::new(move |window, cx| {
                let _ = view.update(cx, |this, cx| this.open_mthop_notice(window, cx));
            })
        };
        let close: UiAction = Rc::new(move |_, cx| {
            let _ = view.update(cx, |this, cx| {
                this.mthop_notice.questions.put_away(unix_now_ms());
                this.swallow_repeat_clicks = true;
                cx.notify();
            });
        });
        Some(render_mthop_notice(
            theme,
            MthopNoticeModel {
                count: (more > 0).then(|| format!("{} questions", shown.len()).into()),
                asker: text.asker.clone(),
                asked: text.asked.clone(),
                words: if more > 0 {
                    MthopNoticeWords::More(format!("and {more} more").into())
                } else {
                    MthopNoticeWords::Quoted(text.first_line.clone())
                },
                why: why.words(unix_now_ms(), first.created_at_ms).into(),
                top: mthop_notice_top(bottom && terminal, terminal, theme, window),
                width,
                open_id: format!("mthop-notice-open-{target}").into(),
                close_id: format!("mthop-notice-close-{card}").into(),
                serial: self.mthop_notice.serial,
            },
            &open,
            &close,
        ))
    }
}

/// The card's left edge and width.
fn mthop_notice_span(window: &Window) -> (f32, f32) {
    let viewport = f32::from(window.viewport_size().width);
    let width = MTHOP_NOTICE_WIDTH_PX
        .min(viewport - 2.0 * MTHOP_NOTICE_GAP_PX)
        .max(0.0);
    (viewport - MTHOP_NOTICE_GAP_PX - width, width)
}

/// The card's top edge: under the header, or above the footer.
fn mthop_notice_top(bottom: bool, terminal: bool, theme: &TermothTheme, window: &Window) -> f32 {
    if bottom {
        f32::from(window.viewport_size().height)
            - f32::from(theme.geometry.footer_height)
            - MTHOP_NOTICE_GAP_PX
            - MTHOP_NOTICE_HEIGHT_PX
    } else if terminal {
        COMMAND_HEADER_HEIGHT_PX + MTHOP_NOTICE_GAP_PX
    } else {
        COMMAND_HEADER_HEIGHT_PX + MTHOP_NOTICE_GAP_PX + AGENT_VIEW_HEADER_PX
    }
}
