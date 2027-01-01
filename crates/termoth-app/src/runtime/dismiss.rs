//! The daemon requests that close open `mthop` questions. Each answer comes back on its own
//! channel, which the window waits on whether or not the asks list is still open.

use std::time::Duration;

use termoth_protocol::{
    MAX_MTHOP_DISMISS, MAX_PENDING_ASKS, MthopDismissReply, MthopDismissRequest,
    MthopDismissResult, MthopDismissSupport,
};
use tokio::sync::oneshot;

use super::{DaemonBridge, sanitize_ipc_error_message};

const _: () = assert!(MAX_PENDING_ASKS <= MAX_MTHOP_DISMISS);

/// The daemon runs `mthop --version` after looking it up through the login shell.
const SUPPORT_TIMEOUT: Duration = Duration::from_secs(60);
/// A request can take the daemon a little over two minutes.
const DISMISS_TIMEOUT: Duration = Duration::from_secs(180);

/// `Ok(None)` from a daemon too old to say; the error is safe to show.
pub type DismissSupportAnswer = Result<Option<MthopDismissSupport>, String>;

/// Why the questions without a result of their own were left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DismissStop {
    NotConnected,
    OldDaemon,
    NotInstalled,
    TooOld,
    Busy,
    /// Nothing was sent to `mthop`. The daemon's short reason.
    Failed(String),
    /// The request may have run.
    Unknown,
}

/// How a dismissal ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DismissRun {
    pub results: Vec<MthopDismissResult>,
    /// Set when the request gave no result per question.
    pub stopped: Option<DismissStop>,
}

impl DaemonBridge {
    /// `None` when no daemon is connected.
    #[must_use]
    pub fn read_mthop_dismiss_support(&self) -> Option<oneshot::Receiver<DismissSupportAnswer>> {
        let (client, _) = self.unaddressed_client()?;
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let request = client.mthop_dismiss_support();
            let answer = match tokio::time::timeout(SUPPORT_TIMEOUT, request).await {
                Ok(answer) => answer.map_err(|err| sanitize_ipc_error_message(&err)),
                Err(_) => Err("no answer in time".to_owned()),
            };
            let _ = tx.send(answer);
        });
        Some(rx)
    }

    /// Sends `questions` in one request, which takes [`MAX_MTHOP_DISMISS`] of them: as many as
    /// the asks list holds. `None` when no daemon is connected.
    #[must_use]
    pub fn dismiss_mthop_questions(
        &self,
        questions: Vec<MthopDismissRequest>,
    ) -> Option<oneshot::Receiver<DismissRun>> {
        let (client, _) = self.unaddressed_client()?;
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let mut run = DismissRun::default();
            let request = client.dismiss_mthop_questions(questions);
            let stop = match tokio::time::timeout(DISMISS_TIMEOUT, request).await {
                Ok(Ok(Some(MthopDismissReply::Done(results)))) => {
                    run.results = results;
                    None
                }
                Ok(Ok(Some(MthopDismissReply::NotInstalled))) => Some(DismissStop::NotInstalled),
                Ok(Ok(Some(MthopDismissReply::TooOld))) => Some(DismissStop::TooOld),
                Ok(Ok(Some(MthopDismissReply::Busy))) => Some(DismissStop::Busy),
                Ok(Ok(Some(MthopDismissReply::Failed(why)))) => Some(DismissStop::Failed(why)),
                Ok(Ok(None)) => Some(DismissStop::OldDaemon),
                Ok(Err(_)) | Err(_) => Some(DismissStop::Unknown),
            };
            run.stopped = stop;
            let _ = tx.send(run);
        });
        Some(rx)
    }
}
