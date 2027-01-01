//! Scrolls on their way to a pane, kept outside its command queue.
//!
//! Each client has one slot and its requests are merged there, so however fast they come they
//! take no room from a `FrameAck` and no memory.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use termoth_protocol::ScrollTo;
use tokio::sync::Notify;

use crate::pane_actor::ClientId;

/// A place to go first, if any, and the rows to move from there.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct PendingScroll {
    pub(crate) from: Option<ScrollTo>,
    rows: i64,
}

impl PendingScroll {
    fn merge(&mut self, to: ScrollTo) {
        match to {
            ScrollTo::Rows(delta) => self.rows = self.rows.saturating_add(i64::from(delta)),
            ScrollTo::Top | ScrollTo::Bottom | ScrollTo::Row(_) => {
                *self = Self {
                    from: Some(to),
                    rows: 0,
                };
            }
        }
    }

    pub(crate) fn rows(self) -> i32 {
        let limit = if self.rows < 0 { i32::MIN } else { i32::MAX };
        i32::try_from(self.rows).unwrap_or(limit)
    }
}

/// What the pane has to do, in this order.
#[derive(Debug, Default)]
pub(crate) struct ScrollWork {
    /// Input came after the scrolls before it, which are forgotten.
    pub(crate) to_bottom: bool,
    pub(crate) requests: BTreeMap<ClientId, PendingScroll>,
}

#[derive(Debug, Default)]
struct Inbox {
    work: ScrollWork,
    /// The viewport may be off the bottom, or a scroll is being applied.
    scrolled: bool,
}

/// Shared by a pane's handles and its actor.
#[derive(Debug, Default)]
pub(crate) struct PendingScrolls {
    inbox: Mutex<Inbox>,
    wake: Notify,
}

impl PendingScrolls {
    fn lock(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn push(&self, client_id: ClientId, to: ScrollTo) {
        self.lock()
            .work
            .requests
            .entry(client_id)
            .or_default()
            .merge(to);
        self.wake.notify_one();
    }

    /// Input returns the pane to the bottom, whatever was asked before it.
    pub(crate) fn return_to_bottom(&self) {
        let mut inbox = self.lock();
        if !inbox.scrolled && inbox.work.requests.is_empty() {
            return;
        }
        inbox.work.requests.clear();
        inbox.work.to_bottom = true;
        drop(inbox);
        self.wake.notify_one();
    }

    /// Resolves when there may be work.
    pub(crate) async fn changed(&self) {
        self.wake.notified().await;
    }

    /// Takes the work; [`Self::set_scrolled`] follows once it is done.
    pub(crate) fn take(&self) -> ScrollWork {
        let mut inbox = self.lock();
        inbox.scrolled = true;
        std::mem::take(&mut inbox.work)
    }

    pub(crate) fn set_scrolled(&self, scrolled: bool) {
        self.lock().scrolled = scrolled;
    }
}
