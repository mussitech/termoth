//! Another start of the app asking this one to come to the front.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{App, WindowHandle};

use super::WorkspaceView;
use super::app_quit::bring_forward;
use crate::single_instance::ActivateRequest;

/// Other starts bring the window forward at most this often.
const RAISE_INTERVAL: Duration = Duration::from_secs(1);

/// When the window was last raised for another start, and whether a raise is set.
#[derive(Debug, Default)]
struct RaiseLimit {
    last: Option<Instant>,
    pending: bool,
}

impl RaiseLimit {
    /// How long to wait before raising for a request made `now`. `None` when the raise already
    /// set serves it too.
    fn request(&mut self, now: Instant) -> Option<Duration> {
        if self.pending {
            return None;
        }
        self.pending = true;
        Some(self.last.map_or(Duration::ZERO, |last| {
            RAISE_INTERVAL.saturating_sub(now.saturating_duration_since(last))
        }))
    }

    fn raised(&mut self, now: Instant) {
        *self = Self {
            last: Some(now),
            pending: false,
        };
    }
}

/// The app's window.
#[must_use]
pub fn workspace_window(cx: &App) -> Option<WindowHandle<WorkspaceView>> {
    cx.windows()
        .into_iter()
        .find_map(|window| window.downcast::<WorkspaceView>())
}

/// Answers each other start at once and puts the window in front for them, at most once each
/// [`RAISE_INTERVAL`]: nothing waits here, or starts would give up and ask again.
pub fn activate_when_asked(requests: async_channel::Receiver<ActivateRequest>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let limit = Rc::new(RefCell::new(RaiseLimit::default()));
        while let Ok(reply) = requests.recv().await {
            let stays = cx.update(|cx| activate_app(false, cx));
            let wait = stays
                .then(|| limit.borrow_mut().request(Instant::now()))
                .flatten();
            match wait {
                Some(Duration::ZERO) => cx.update(|cx| raise(&limit, cx)),
                Some(wait) => {
                    let limit = Rc::clone(&limit);
                    cx.spawn(async move |cx| {
                        cx.background_executor().timer(wait).await;
                        cx.update(|cx| raise(&limit, cx));
                    })
                    .detach();
                }
                None => {}
            }
            // A start that gave up waiting is not there to hear it.
            let _ = reply.send(stays);
        }
    })
    .detach();
}

fn raise(limit: &RefCell<RaiseLimit>, cx: &mut App) {
    activate_app(true, cx);
    limit.borrow_mut().raised(Instant::now());
}

/// `true` when this app stays, its window put in front if `raise`. `false` when there is none to
/// show or a quit goes on, so that the other start waits for this process to end and takes its
/// place.
fn activate_app(raise: bool, cx: &mut App) -> bool {
    // A new window, when another start is to ask for one, is opened here.
    workspace_window(cx).is_some_and(|window| {
        window
            .update(cx, |view, window, cx| {
                let stays = !view.shared.read(cx).leaving && !view.is_quit_under_way();
                if stays && raise {
                    bring_forward(window, cx);
                }
                stays
            })
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_within_the_interval_share_one_raise_at_its_end() {
        let start = Instant::now();
        let after = |millis| start + Duration::from_millis(millis);
        let mut limit = RaiseLimit::default();

        assert_eq!(limit.request(start), Some(Duration::ZERO));
        limit.raised(start);
        assert_eq!(limit.request(after(300)), Some(Duration::from_millis(700)));
        assert_eq!(limit.request(after(600)), None);
        limit.raised(after(1_000));
        assert_eq!(limit.request(after(1_000)), Some(RAISE_INTERVAL));
    }
}
