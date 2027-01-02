//! The view's side of [`crate::mthop_notice`] and of its card.

use std::rc::Rc;
use std::time::Instant;

use gpui::{AnyElement, App, Bounds, Context, Pixels, Task, WeakEntity, Window, point, size};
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
use crate::mthop_notice::{Asked, Place, Why};

/// What a corner hides, from the least to the most worth keeping in sight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Hides {
    Nothing,
    TypedLine,
    PaneHeader,
    /// The find bar, or the match it has selected.
    Find,
}

/// Where one window draws the card. What waits is `QuestionNotices`, for all.
#[derive(Debug, Default)]
pub(super) struct MthopNotice {
    /// `None` until a card is first drawn.
    corner: Option<Corner>,
    /// Where the last frame with a card painted the terminal.
    painted: Option<Painted>,
    /// Draws the frame the time in view is due at; dropping it cancels.
    wake: Option<(Instant, Task<()>)>,
}

/// Which corner the card is in. Once chosen it moves at most once, whatever the program does
/// with the cursor.
#[derive(Debug, Clone, Copy)]
struct Corner {
    /// Which card it is for.
    card: u64,
    bottom: bool,
    /// Chosen on a settled layout. Until then it is only where the card is drawn meanwhile.
    chosen: bool,
    moved: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Painted {
    /// The workspace, beside the sidebar.
    area: Bounds<Pixels>,
    pane: Option<PaneId>,
    /// Every terminal on screen, as the card keeps clear of all their headers.
    panes: Vec<(PaneId, Option<Bounds<Pixels>>)>,
}

impl WorkspaceView {
    /// Takes in the latest pending and peer lists.
    pub(super) fn observe_mthop_questions(&mut self, window: &Window, cx: &mut Context<Self>) {
        // Before the first pending list, an empty one would make all that it holds look new.
        if !self.shared.read(cx).control_plane.has_snapshot() {
            return;
        }
        // Out of the shared state meanwhile, as the answer about each ask reads the rest of it.
        let mut questions = self
            .shared
            .update(cx, |shared, _| std::mem::take(&mut shared.mthop_questions));
        let shared = self.shared.read(cx);
        let joined = questions.observe(&shared.control_plane.pending_asks, unix_now_ms(), |ask| {
            shared
                .question_texts
                .contains_key(&ask.ask_id)
                .then(|| self.asked_state(ask, cx))
        });
        self.shared
            .update(cx, |shared, _| shared.mthop_questions = questions);
        if joined {
            // Says where the asked session runs, for the card's action.
            self.shared.read(cx).daemon.list_mthop_peers();
        }
        self.unsee_mthop_notice(window, cx);
        cx.notify();
    }

    /// The card is in one window: the one in front, or the last one that was.
    fn has_mthop_card(&self, cx: &App) -> bool {
        self.app.model.read(cx).windows().last_active() == Some(self.win.key)
    }

    /// Ends the time in view when the window is behind or off screen, which may draw nothing
    /// to say so.
    pub(super) fn unsee_mthop_notice(&mut self, window: &Window, cx: &mut App) {
        // Another window's frame is not this one's to end.
        if !in_front(window) && self.has_mthop_card(cx) {
            self.count_mthop_view(window, cx);
            self.win.mthop_notice.wake = None;
        }
    }

    /// Only a frame built in front is left to count: on screen, it was there until now.
    fn count_mthop_view(&mut self, window: &Window, cx: &mut App) {
        self.shared.update(cx, |shared, _| {
            if window.is_visible() {
                let questions = &mut shared.mthop_questions;
                questions.count(Instant::now(), unix_now_ms());
            } else {
                shared.mthop_questions.looked_away();
            }
        });
    }

    /// For each frame, and only there, before the card is built: counts the time in view, and
    /// gives a new card a corner to be drawn in until [`Self::settle_mthop_notice`] chooses.
    pub(super) fn place_mthop_notice(
        &mut self,
        theme: &TermothTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let here = self.has_mthop_card(cx);
        if here {
            self.count_mthop_view(window, cx);
        }
        if !here || self.shared.read(cx).mthop_questions.is_empty() {
            self.win.mthop_notice.corner = None;
            self.win.mthop_notice.painted = None;
            return;
        }
        let card = self.shared.read(cx).mthop_questions.card();
        if self
            .win
            .mthop_notice
            .corner
            .is_none_or(|corner| corner.card != card)
        {
            let hides = |bottom| self.mthop_notice_hides(bottom, theme, window, cx);
            self.win.mthop_notice.corner = Some(Corner {
                card,
                bottom: hides(true) < hides(false),
                chosen: false,
                moved: false,
            });
        }
    }

    /// After each paint of the workspace: chooses the card's corner, or moves it, only when
    /// the terminal is where it was the frame before. The find bar and the typed line are
    /// placed from the paint before, so right after a change of layout they can be where
    /// neither ever was.
    pub(super) fn settle_mthop_notice(
        &mut self,
        area: Bounds<Pixels>,
        theme: &TermothTheme,
        window: &Window,
        cx: &Context<Self>,
    ) {
        let Some(mut corner) = self.win.mthop_notice.corner else {
            return;
        };
        let painted = Painted {
            area,
            pane: self.tree(cx).active_pane(),
            panes: self.visible_pane_bounds(cx).collect(),
        };
        if self.win.mthop_notice.painted.as_ref() != Some(&painted) {
            self.win.mthop_notice.painted = Some(painted);
            // One more frame, to see whether this one stays.
            window.request_animation_frame();
            return;
        }
        // A sliding sidebar has not arrived, even where two frames agree. It draws its own.
        let sidebar = if self.win.sidebar_open {
            f32::from(theme.geometry.sidebar_width)
        } else {
            0.0
        };
        let settled_width = f32::from(window.viewport_size().width) - sidebar;
        if (f32::from(area.size.width) - settled_width).abs() >= 1.0 || corner.moved {
            return;
        }
        let hides = |bottom| self.mthop_notice_hides(bottom, theme, window, cx);
        let bottom = if !corner.chosen {
            hides(true) < hides(false)
        } else if hides(!corner.bottom) < hides(corner.bottom) {
            // A move to a corner that is no better would only use up the one move.
            !corner.bottom
        } else {
            return;
        };
        if bottom != corner.bottom {
            window.request_animation_frame();
        }
        corner.moved = corner.chosen;
        corner.chosen = true;
        corner.bottom = bottom;
        self.win.mthop_notice.corner = Some(corner);
    }

    /// For the frame that builds the rows of Pending Asks.
    pub(super) fn see_mthop_rows(&mut self, window: &Window, cx: &mut App) {
        // The confirmation over the list covers its rows.
        if in_front(window) && self.dismiss_dialog().is_none() {
            self.shared.update(cx, |shared, _| {
                let asks = &shared.control_plane.pending_asks;
                let questions = &mut shared.mthop_questions;
                questions.built(Place::List, asks, Instant::now());
            });
        }
    }

    /// After all that reports what it built: one frame at the time due, so that nothing is
    /// drawn in between.
    pub(super) fn wake_for_mthop_notice(&mut self, cx: &mut Context<Self>) {
        let due = self
            .has_mthop_card(cx)
            .then(|| self.shared.read(cx).mthop_questions.due())
            .flatten();
        if self.win.mthop_notice.wake.as_ref().map(|(at, _)| *at) == due {
            return;
        }
        self.win.mthop_notice.wake = due.map(|due| {
            let wait = due.saturating_duration_since(Instant::now());
            let task = cx.spawn(async move |this: WeakEntity<Self>, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |view, cx| {
                    view.win.mthop_notice.wake = None;
                    cx.notify();
                });
            });
            (due, task)
        });
    }

    /// What the card in that corner would cover. Only the terminal has anything to keep clear.
    fn mthop_notice_hides(
        &self,
        bottom: bool,
        theme: &TermothTheme,
        window: &Window,
        cx: &Context<Self>,
    ) -> Hides {
        if !matches!(self.win.control_plane.surface_mode, SurfaceMode::Terminal) {
            return Hides::Nothing;
        }
        let (left, width) = mthop_notice_span(window);
        let top = mthop_notice_top(bottom, true, theme, window);
        let under_card = |area: Bounds<Pixels>| {
            f32::from(area.top()) < top + MTHOP_NOTICE_HEIGHT_PX
                && f32::from(area.bottom()) > top
                && f32::from(area.left()) < left + width
                && f32::from(area.right()) > left
        };
        if self.find_bar_area(cx).is_some_and(under_card)
            || self.find_match_area(cx).is_some_and(under_card)
        {
            return Hides::Find;
        }
        if self.pane_header_areas(theme, cx).any(under_card) {
            return Hides::PaneHeader;
        }
        let line = self
            .tree(cx)
            .active_pane()
            .and_then(|pane_id| self.shared.read(cx).panes.get(&pane_id))
            .and_then(|pane| pane.canvas.read(cx).cursor_line());
        if line.is_some_and(under_card) {
            Hides::TypedLine
        } else {
            Hides::Nothing
        }
    }

    /// Where the find bar is drawn, in the window.
    fn find_bar_area(&self, cx: &Context<Self>) -> Option<Bounds<Pixels>> {
        if !self.win.find_bar.open {
            return None;
        }
        let area = self.win.find_bar.position.drawn_area()?;
        let corner = match self.tree(cx).active_pane() {
            Some(pane_id) => {
                let canvas = self.shared.read(cx).panes.get(&pane_id)?.canvas.read(cx);
                canvas.painted_bounds()?.origin
            }
            // With no terminal, the bar is at the corner of the workspace.
            None => self.win.mthop_notice.painted.as_ref()?.area.origin,
        };
        Some(Bounds::new(corner + area.origin, area.size))
    }

    /// Where the match the find bar has selected is drawn, in the window.
    fn find_match_area(&self, cx: &Context<Self>) -> Option<Bounds<Pixels>> {
        if !self.win.find_bar.open {
            return None;
        }
        let pane = self
            .shared
            .read(cx)
            .panes
            .get(&self.tree(cx).active_pane()?)?;
        let canvas = pane.canvas.read(cx);
        let area = canvas.chosen_match_area().0?;
        let origin = canvas.painted_bounds()?.origin;
        Some(Bounds::new(origin + area.origin, area.size))
    }

    /// Where each terminal on screen was last painted.
    fn visible_pane_bounds<'a>(
        &'a self,
        cx: &'a Context<Self>,
    ) -> impl Iterator<Item = (PaneId, Option<Bounds<Pixels>>)> + 'a {
        let tree = self.tree(cx);
        let tab = tree.active_tab();
        let zoomed = tab.and_then(|tab| tab.zoomed_pane);
        tab.map(|tab| tab.root.pane_ids())
            .unwrap_or_default()
            .into_iter()
            // A pane hidden by a zoomed one keeps where it was last painted.
            .filter(move |pane_id| zoomed.is_none_or(|zoomed| zoomed == *pane_id))
            .map(move |pane_id| {
                let pane = self.shared.read(cx).panes.get(&pane_id);
                let bounds = pane.and_then(|pane| pane.canvas.read(cx).painted_bounds());
                (pane_id, bounds)
            })
    }

    /// The row over each terminal on screen, where its pane header is when it has one.
    fn pane_header_areas<'a>(
        &'a self,
        theme: &TermothTheme,
        cx: &'a Context<Self>,
    ) -> impl Iterator<Item = Bounds<Pixels>> + 'a {
        let height = theme.geometry.pane_header_height;
        self.visible_pane_bounds(cx).filter_map(move |(_, canvas)| {
            let canvas = canvas?;
            let origin = point(canvas.left(), canvas.top() - height);
            Some(Bounds::new(origin, size(canvas.size.width, height)))
        })
    }

    /// Where the session asked is in the peer list.
    fn asked_peer(&self, ask: &PendingAskSummary, cx: &App) -> Option<usize> {
        let peers = &self.shared.read(cx).control_plane.mthop_peers;
        let (_, asked) = agent_question_parties(ask, peers)?;
        let mut named = peers
            .iter()
            .enumerate()
            .filter(|(_, peer)| peer.name == asked);
        let (index, _) = named.next()?;
        // Two names that read the same could be either.
        named.next().is_none().then_some(index)
    }

    /// The pane that the session asked runs in, in whichever window it is.
    pub(super) fn asked_pane(&self, ask: &PendingAskSummary, cx: &App) -> Option<PaneId> {
        let index = self.asked_peer(ask, cx)?;
        match self
            .shared
            .read(cx)
            .control_plane
            .mthop_places
            .get(index)?
            .location
        {
            MthopPeerLocation::InPane(pane_id)
                if self.app.model.read(cx).windows().holder(pane_id).is_some() =>
            {
                Some(pane_id)
            }
            _ => None,
        }
    }

    /// Whether the session asked can answer, as far as this window knows.
    pub(super) fn asked_state(&self, ask: &PendingAskSummary, cx: &App) -> Asked {
        let shared = self.shared.read(cx);
        let Some(peer) = self
            .asked_peer(ask, cx)
            .and_then(|index| shared.control_plane.mthop_peers.get(index))
        else {
            return Asked::Unknown;
        };
        match peer.status {
            MthopPeerStatus::Offline => Asked::Cannot(Why::Closed),
            MthopPeerStatus::Limited => Asked::Cannot(Why::LimitReached),
            MthopPeerStatus::Online | MthopPeerStatus::Listening => {
                // A terminal with two sessions does not say which of them waits.
                let waits = self.asked_pane(ask, cx).is_some_and(|pane_id| {
                    let here = MthopPeerLocation::InPane(pane_id);
                    let places = &shared.control_plane.mthop_places;
                    places.iter().filter(|place| place.location == here).count() == 1
                        && shared.pane_waiting(pane_id).is_some()
                });
                if waits {
                    Asked::Cannot(Why::WaitingForYou)
                } else {
                    Asked::CanAnswer
                }
            }
        }
    }

    /// How many questions between agents need the person, for the Agents screen, which has no
    /// card.
    pub(super) fn questions_needing_you(&self, cx: &App) -> usize {
        let shared = self.shared.read(cx);
        shared
            .mthop_questions
            .needing(&shared.control_plane.pending_asks, |ask| {
                self.asked_state(ask, cx)
            })
    }

    /// Goes to the pane of the one question, else to its row in Pending Asks.
    fn open_mthop_notice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shared = self.shared.read(cx);
        let shown = shared
            .mthop_questions
            .shown(&shared.control_plane.pending_asks);
        let Some(&(first, _)) = shown.first() else {
            return;
        };
        let ask_id = first.ask_id.clone();
        let pane = (shown.len() == 1)
            .then(|| self.asked_pane(first, cx))
            .flatten();
        self.shared.update(cx, |shared, _| {
            shared.mthop_questions.put_away(unix_now_ms())
        });
        // The second click of a double click is not for what comes next.
        self.win.swallow_repeat_clicks = true;
        self.dismiss_inline_rename_if_active(window, cx);
        self.blur_agent_composer();
        if let Some(pane_id) = pane {
            if !self.show_where_held(pane_id, cx) {
                self.jump_to_waiting(pane_id, JumpTrigger::Pointer, window, cx);
            }
        } else {
            self.open_asks_hub(window, cx);
            self.win
                .control_plane
                .select_ask(&self.shared.read(cx).control_plane, &ask_id);
            self.scroll_asks_hub_to_selected(cx);
        }
        cx.notify();
    }

    /// The card, in the corner chosen by [`Self::place_mthop_notice`].
    pub(super) fn render_mthop_notice(
        &mut self,
        theme: &TermothTheme,
        window: &Window,
        view: WeakEntity<Self>,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if !self.has_mthop_card(cx) {
            return None;
        }
        // Never over an approval or a page's buttons: Agents says on Overview which questions
        // need the person and counts them in its menu.
        if matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
            && !self.win.control_plane.settings_shown
        {
            return None;
        }
        let shared = self.shared.read(cx);
        let shown = shared
            .mthop_questions
            .shown(&shared.control_plane.pending_asks);
        let &(first, why) = shown.first()?;
        let text = shared.question_texts.get(&first.ask_id)?;
        let more = shown.len() - 1;

        let terminal = matches!(self.win.control_plane.surface_mode, SurfaceMode::Terminal);
        let bottom = self
            .win
            .mthop_notice
            .corner
            .is_some_and(|corner| corner.bottom);
        let (_, width) = mthop_notice_span(window);
        // What "Go and see" does now: a button that comes to do something else starts over.
        let pane = (more == 0).then(|| self.asked_pane(first, cx)).flatten();
        let serial = shared.mthop_questions.card();
        let card = format!("{serial}-{}", first.ask_id);
        let target = format!("{card}-{}-{pane:?}", more > 0);

        let open: UiAction = {
            let view = view.clone();
            Rc::new(move |window, cx| {
                let _ = view.update(cx, |this, cx| this.open_mthop_notice(window, cx));
            })
        };
        let close: UiAction = Rc::new(move |_, cx| {
            let _ = view.update(cx, |this, cx| {
                this.shared.update(cx, |shared, _| {
                    shared.mthop_questions.put_away(unix_now_ms())
                });
                this.win.swallow_repeat_clicks = true;
                cx.notify();
            });
        });
        let model = MthopNoticeModel {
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
            serial,
        };
        if in_front(window) && !self.has_overlay() {
            self.shared.update(cx, |shared, _| {
                let questions = &mut shared.mthop_questions;
                let shown = questions.shown(&shared.control_plane.pending_asks);
                let asks = shown.iter().map(|(ask, _)| *ask);
                questions.built(Place::Card, asks, Instant::now());
            });
        }
        Some(render_mthop_notice(theme, model, &open, &close))
    }
}

/// Whether the person can be looking at this window.
fn in_front(window: &Window) -> bool {
    window.is_window_active() && window.is_visible()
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
        // Under the row of a pane header, with or without one, so that it never covers one.
        COMMAND_HEADER_HEIGHT_PX
            + f32::from(theme.geometry.pane_header_height)
            + MTHOP_NOTICE_GAP_PX
    } else {
        COMMAND_HEADER_HEIGHT_PX + MTHOP_NOTICE_GAP_PX
    }
}
