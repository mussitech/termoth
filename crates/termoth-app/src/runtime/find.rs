//! The searches of a pane's history. One task per connection sends them in the order they were
//! asked and waits for the newest only: the daemon answers a replaced one as stopped.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use termoth_daemon::DaemonClient;
use termoth_protocol::{FindOutcome, FindStep, PaneId};
use tokio::sync::mpsc;

use super::{DaemonBridge, DaemonUiEvent, run_rpc};

/// Holds what is searched, which is private: `Debug` does not show it.
pub struct FindRequest {
    pub pane_id: PaneId,
    pub query: String,
    pub case_sensitive: bool,
    pub step: FindStep,
    /// Comes back with the answer, to tell which request it is for.
    pub ticket: u64,
}

impl fmt::Debug for FindRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FindRequest")
            .field("pane_id", &self.pane_id)
            .field("query_len", &self.query.len())
            .field("step", &self.step)
            .field("ticket", &self.ticket)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindReply {
    Answered(FindOutcome),
    /// The daemon is too old to search the history.
    Unsupported,
    Failed,
}

impl DaemonBridge {
    /// Whether the connected daemon searches the whole history.
    #[must_use]
    pub fn takes_find(&self) -> bool {
        self.pane_connection()
            .and_then(|guard| guard.client.clone())
            .is_some_and(|client| client.takes_find())
    }

    /// Asks for `request` without waiting; [`DaemonUiEvent::Find`] brings the answer. `false`
    /// when no daemon is connected.
    pub fn find_in_pane(&self, request: FindRequest) -> bool {
        let Some(mut guard) = self.pane_connection() else {
            return false;
        };
        let Some(client) = guard.client.clone() else {
            return false;
        };
        let generation = guard.generation;
        let requests = guard.find_tx.get_or_insert_with(|| {
            let (tx, rx) = mpsc::unbounded_channel();
            self.rt
                .spawn(run_finds(client, rx, self.event_tx.clone(), generation));
            tx
        });
        requests.send(request).is_ok()
    }
}

/// Ends with the connection, which drops the sender.
async fn run_finds(
    client: Arc<DaemonClient>,
    mut requests: mpsc::UnboundedReceiver<FindRequest>,
    events: async_channel::Sender<DaemonUiEvent>,
    connection_generation: u64,
) {
    let mut running = None;
    loop {
        tokio::select! {
            // In this order, so that a request is sent before the next one can take its place.
            biased;
            (ticket, reply) = answer_of(&mut running) => {
                running = None;
                let event = DaemonUiEvent::Find {
                    ticket,
                    reply,
                    connection_generation,
                };
                if events.send(event).await.is_err() {
                    break;
                }
            }
            request = requests.recv() => {
                let Some(request) = request else {
                    break;
                };
                running = Some(Box::pin(ask(Arc::clone(&client), request)));
            }
        }
    }
}

async fn answer_of<F: Future + Unpin>(running: &mut Option<F>) -> F::Output {
    match running {
        Some(running) => running.await,
        None => std::future::pending().await,
    }
}

async fn ask(client: Arc<DaemonClient>, request: FindRequest) -> (u64, FindReply) {
    let FindRequest {
        pane_id,
        query,
        case_sensitive,
        step,
        ticket,
    } = request;
    let reply = match run_rpc(client.find_in_pane(pane_id, query, case_sensitive, step)).await {
        Ok(Some(outcome)) => FindReply::Answered(outcome),
        Ok(None) => FindReply::Unsupported,
        Err(err) => {
            tracing::debug!(%pane_id, error = %err, "find_in_pane failed");
            FindReply::Failed
        }
    };
    (ticket, reply)
}
