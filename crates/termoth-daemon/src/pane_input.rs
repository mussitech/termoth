//! Bytes on their way to a pane's program: one first-in first-out queue, bounded in packets and in
//! bytes, so that a program that stops reading can neither fill memory nor block a client.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use crate::MAX_QUEUED_INPUT_BYTES;
use crate::pane_mouse::MouseTurn;

const INPUT_QUEUE_CAPACITY: usize = 256;

pub(crate) struct InputPacket {
    pub(crate) bytes: Vec<u8>,
    _budget: OwnedSemaphorePermit,
    _turn: Option<MouseTurn>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputRefused {
    Full,
    Closed,
}

/// The sending side of the queue.
#[derive(Debug, Clone)]
pub(crate) struct PaneInput {
    tx: mpsc::Sender<InputPacket>,
    budget: Arc<Semaphore>,
}

impl PaneInput {
    pub(crate) fn new() -> (Self, mpsc::Receiver<InputPacket>) {
        let (tx, rx) = mpsc::channel(INPUT_QUEUE_CAPACITY);
        let budget = Arc::new(Semaphore::new(MAX_QUEUED_INPUT_BYTES));
        (Self { tx, budget }, rx)
    }

    fn take_budget(&self, bytes: usize) -> Option<OwnedSemaphorePermit> {
        if bytes > MAX_QUEUED_INPUT_BYTES {
            return None;
        }
        let permits = u32::try_from(bytes).ok()?;
        Arc::clone(&self.budget)
            .try_acquire_many_owned(permits)
            .ok()
    }

    /// Queues `bytes` without waiting. `turn` ends once they are written or dropped.
    pub(crate) fn try_send(
        &self,
        bytes: Vec<u8>,
        turn: Option<MouseTurn>,
    ) -> Result<(), InputRefused> {
        let budget = self.take_budget(bytes.len()).ok_or(InputRefused::Full)?;
        self.tx
            .try_send(InputPacket {
                bytes,
                _budget: budget,
                _turn: turn,
            })
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => InputRefused::Full,
                mpsc::error::TrySendError::Closed(_) => InputRefused::Closed,
            })
    }

    /// Keeps a place for a later packet of at most `bytes`, which then cannot be refused.
    pub(crate) fn reserve(&self, bytes: usize) -> Option<ReservedInput> {
        let budget = self.take_budget(bytes)?;
        let slot = self.tx.clone().try_reserve_owned().ok()?;
        Some(ReservedInput { slot, budget })
    }
}

pub(crate) struct ReservedInput {
    slot: mpsc::OwnedPermit<InputPacket>,
    budget: OwnedSemaphorePermit,
}

impl ReservedInput {
    /// `turn` ends once the bytes are written or dropped.
    pub(crate) fn send(self, bytes: Vec<u8>, turn: Option<MouseTurn>) {
        self.slot.send(InputPacket {
            bytes,
            _budget: self.budget,
            _turn: turn,
        });
    }
}
