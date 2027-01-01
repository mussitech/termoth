//! Closes open `mthop` questions through `mthop close`.
//!
//! A client names a question by what it was shown of it. Right before running `mthop`, each is
//! read from the bus and refused if it is no longer that, or no longer open; whether it worked is
//! read from the bus again. What `mthop` prints is not used beyond its version.
//!
//! `mthop close` refuses every id when one is unknown, so what is still open then is sent once
//! more.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use termoth_adapters::mthop_question_id;
use termoth_protocol::{
    MAX_MTHOP_DISMISS, MthopDismissOutcome, MthopDismissRefusal, MthopDismissReply,
    MthopDismissRequest, MthopDismissResult, MthopDismissSupport,
};
use termoth_redact::Redactor;

use crate::mthop_command::{
    LOOKUP_LIMIT, MthopCommand, MthopRunner, Output, RunError, SharedRun, Turn, Version, answer_of,
    version,
};
use crate::mthop_forget::read_bus;

/// The one failure after which nobody knows whether the question was closed.
pub const MTHOP_DISMISS_UNCONFIRMED: &str = "could not read the mthop bus to confirm";

/// The first `mthop` with `close`.
const CLOSE_SINCE: Version = (0, 2, 1, true);
const NO_BUS: &str = "no mthop bus is configured";
const UNREADABLE: &str = "could not read the mthop bus";

/// The id to hand to `mthop`, or why that question is left alone.
type Verdict = Result<i64, MthopDismissRefusal>;

#[derive(Debug)]
pub(crate) struct MthopDismisser {
    db_path: Option<PathBuf>,
    redactor: Arc<Redactor>,
    runner: MthopRunner,
    asking: StdMutex<SharedRun<MthopDismissSupport>>,
}

impl MthopDismisser {
    pub(crate) fn new(db_path: Option<PathBuf>, redactor: Arc<Redactor>) -> Self {
        Self {
            db_path,
            redactor,
            runner: MthopRunner::new(),
            asking: StdMutex::default(),
        }
    }

    /// The bus and its folder: `mthop` is pointed at the folder, and writes the `bus.db` in it.
    fn bus(&self) -> Option<(&Path, &Path)> {
        let path = self
            .db_path
            .as_deref()
            .filter(|path| path.file_name().is_some_and(|name| name == "bus.db"))?;
        Some((path, path.parent()?))
    }

    /// The answer of the run going on, or of a new one. None is kept, so an `mthop` installed
    /// since is seen.
    pub(crate) async fn support(self: &Arc<Self>) -> MthopDismissSupport {
        let answer = {
            let mut asking = self.asking.lock().unwrap_or_else(PoisonError::into_inner);
            asking.join().unwrap_or_else(|| {
                let dismisser = Arc::clone(self);
                asking.start(async move { dismisser.ask_support().await })
            })
        };
        answer_of(answer).await.unwrap_or_else(|| {
            MthopDismissSupport::Failed("asking mthop for its version stopped".to_owned())
        })
    }

    async fn ask_support(&self) -> MthopDismissSupport {
        let Some((_, home)) = self.bus() else {
            return MthopDismissSupport::Failed(NO_BUS.to_owned());
        };
        let program = match self.runner.find().await {
            Ok(program) => program,
            Err(err) => return unavailable(err),
        };
        match self.runner.read_only(&program, &["--version"], home).await {
            Ok(output) => support_of(&output),
            Err(err) => unavailable(err),
        }
    }

    pub(crate) async fn dismiss(&self, wanted: Vec<MthopDismissRequest>) -> MthopDismissReply {
        let failed = |reason: &str| MthopDismissReply::Failed(reason.to_owned());
        if wanted.len() > MAX_MTHOP_DISMISS {
            return failed("too many questions in one request");
        }
        let Some((db_path, home)) = self.bus() else {
            return failed(NO_BUS);
        };
        let Some(mut turn) = self.runner.begin().await else {
            return MthopDismissReply::Busy;
        };
        let wanted: Arc<[MthopDismissRequest]> = wanted.into();
        let Some(verdicts) = self.judge(db_path, &wanted, false).await else {
            return failed(UNREADABLE);
        };
        if verdicts.iter().all(Result::is_err) {
            return done(&wanted, verdicts, None, "");
        }
        if let Err(reply) = close_ready(&mut turn, home).await {
            return reply;
        }
        // Finding the program can take a while, so look again right before running it. `mthop`
        // itself leaves alone what was answered or closed after this read.
        let Some(verdicts) = self.judge(db_path, &wanted, false).await else {
            return failed(UNREADABLE);
        };
        let sent = sendable(&verdicts);
        if sent.is_empty() {
            return done(&wanted, verdicts, None, "");
        }
        let mut reason = close(&mut turn, &sent, home).await;
        let mut after = self.judge(db_path, &wanted, true).await;
        // Fewer open than sent, yet some: one that left may have had `mthop` refuse them all. A
        // run that failed is looked up again, so its version is checked again.
        let left = still_open(after.as_deref(), &sent);
        if !left.is_empty() && left.len() < sent.len() && close_ready(&mut turn, home).await.is_ok()
        {
            after = self.judge(db_path, &wanted, true).await;
            let left = still_open(after.as_deref(), &sent);
            if !left.is_empty() {
                reason = close(&mut turn, &left, home).await;
                after = self.judge(db_path, &wanted, true).await;
            }
        }
        done(&wanted, verdicts, Some(after), &reason)
    }

    /// `None` when the bus cannot be read in time. When `confirming` what `mthop` did, a closed
    /// question is that before anything else: answered late or renamed, it is closed.
    async fn judge(
        &self,
        db_path: &Path,
        wanted: &Arc<[MthopDismissRequest]>,
        confirming: bool,
    ) -> Option<Vec<Verdict>> {
        let wanted = Arc::clone(wanted);
        let redactor = Arc::clone(&self.redactor);
        let read = read_bus(db_path, move |bus| {
            wanted
                .iter()
                .map(|wanted| {
                    let Some(id) = mthop_question_id(&wanted.ask_id) else {
                        return Ok(Err(MthopDismissRefusal::Gone));
                    };
                    Ok(match bus.question(id, &redactor)? {
                        Some(now) if confirming && now.closed => {
                            Err(MthopDismissRefusal::AlreadyClosed)
                        }
                        None => Err(MthopDismissRefusal::Gone),
                        Some(now) if !now.listed => Err(MthopDismissRefusal::Gone),
                        Some(now)
                            if now.title != wanted.title
                                || now.sent_at_ms != wanted.created_at_ms =>
                        {
                            Err(MthopDismissRefusal::Changed)
                        }
                        Some(now) if now.answered => Err(MthopDismissRefusal::Answered),
                        Some(now) if now.closed => Err(MthopDismissRefusal::AlreadyClosed),
                        Some(_) => Ok(id),
                    })
                })
                .collect()
        });
        // shortcut: a hung read keeps its blocking thread, see `LOOKUP_LIMIT`.
        tokio::time::timeout(LOOKUP_LIMIT, read)
            .await
            .ok()
            .flatten()
    }
}

/// Whether the `mthop` this turn runs has `close`; if not, the reply that says why.
async fn close_ready(turn: &mut Turn<'_>, home: &Path) -> Result<(), MthopDismissReply> {
    let support = match turn.run(MthopCommand::Version, home).await {
        Ok(output) => support_of(&output),
        Err(err) => unavailable(err),
    };
    if support != MthopDismissSupport::Available {
        // A newer one may get installed elsewhere in the `PATH`.
        turn.look_again();
    }
    match support {
        MthopDismissSupport::Available => Ok(()),
        MthopDismissSupport::NotInstalled => Err(MthopDismissReply::NotInstalled),
        MthopDismissSupport::TooOld => Err(MthopDismissReply::TooOld),
        MthopDismissSupport::Failed(reason) => Err(MthopDismissReply::Failed(reason)),
    }
}

/// Runs `mthop close`, and says why anything it leaves open was not closed.
async fn close(turn: &mut Turn<'_>, ids: &[i64], home: &Path) -> String {
    let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
    let run = turn.run(MthopCommand::Close(&ids), home).await;
    tracing::info!(
        sent = ids.len(),
        exit = ?run.as_ref().ok().and_then(|output| output.status.code()),
        "ran mthop close"
    );
    match run {
        Ok(_) => "mthop did not close it".to_owned(),
        Err(err) => err.to_string(),
    }
}

/// The ids to hand to `mthop`, each once.
fn sendable(verdicts: &[Verdict]) -> Vec<i64> {
    let mut ids: Vec<i64> = verdicts.iter().filter_map(|verdict| verdict.ok()).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Of what was `sent`, what `after` still has open; nothing when the bus was not read.
fn still_open(after: Option<&[Verdict]>, sent: &[i64]) -> Vec<i64> {
    let mut ids = sendable(after.unwrap_or_default());
    ids.retain(|id| sent.binary_search(id).is_ok());
    ids
}

/// One result per question. `after` is the bus read again, once `mthop` ran: what was sent and is
/// closed there counts as closed whatever the exit, as `mthop` rings the askers after it commits.
fn done(
    wanted: &[MthopDismissRequest],
    before: Vec<Verdict>,
    after: Option<Option<Vec<Verdict>>>,
    reason: &str,
) -> MthopDismissReply {
    let after = after.flatten();
    let results = wanted
        .iter()
        .zip(before)
        .enumerate()
        .map(|(index, (wanted, before))| {
            let outcome = match before {
                Err(why) => MthopDismissOutcome::Refused(why),
                Ok(_) => match after.as_ref().and_then(|after| after.get(index)) {
                    None => MthopDismissOutcome::Failed(MTHOP_DISMISS_UNCONFIRMED.to_owned()),
                    Some(Err(MthopDismissRefusal::AlreadyClosed)) => MthopDismissOutcome::Closed,
                    Some(&Err(why)) => MthopDismissOutcome::Refused(why),
                    Some(Ok(_)) => MthopDismissOutcome::Failed(reason.to_owned()),
                },
            };
            MthopDismissResult {
                ask_id: wanted.ask_id.clone(),
                outcome,
            }
        })
        .collect();
    MthopDismissReply::Done(results)
}

fn unavailable(err: RunError) -> MthopDismissSupport {
    match err {
        RunError::NotInstalled => MthopDismissSupport::NotInstalled,
        err => MthopDismissSupport::Failed(err.to_string()),
    }
}

fn support_of(output: &Output) -> MthopDismissSupport {
    match version(output) {
        Some(found) if found < CLOSE_SINCE => MthopDismissSupport::TooOld,
        Some(_) => MthopDismissSupport::Available,
        None => MthopDismissSupport::Failed("mthop did not report its version".to_owned()),
    }
}

/// The fake shell and `mthop` are scripts in a temporary folder, so the real ones are out of reach.
#[cfg(all(test, unix))]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::time::Duration;

    use rusqlite::Connection;

    use super::*;
    use crate::mthop_command::Limit;
    use crate::mthop_command::testing::script;

    struct Sandbox(PathBuf);

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn shown(id: i64) -> MthopDismissRequest {
        MthopDismissRequest {
            ask_id: format!("mthop-msg-{id}"),
            title: "web -> api".to_owned(),
            created_at_ms: 10,
        }
    }

    #[tokio::test]
    async fn only_an_open_unchanged_question_reaches_a_new_enough_mthop()
    -> Result<(), Box<dyn Error>> {
        let root = fs::canonicalize(std::env::temp_dir())?
            .join(format!("termoth-dismiss-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let sandbox = Sandbox(root);
        let root = &sandbox.0;
        // 1, 5 and 7 are open, 2 was answered, 3 closed, 4 was sent at another time.
        Connection::open(root.join("bus.db"))?.execute_batch(
            "CREATE TABLE sessions (name TEXT PRIMARY KEY); \
             CREATE TABLE messages (id INTEGER PRIMARY KEY, sender TEXT, recipient TEXT, \
             sent_at INTEGER, needs_reply INTEGER, reply_by INTEGER, reply_to INTEGER); \
             INSERT INTO messages VALUES (1, 'web', 'api', 10, 1, 99, NULL), \
             (2, 'web', 'api', 10, 1, 99, NULL), (3, 'web', 'api', 10, 1, NULL, NULL), \
             (4, 'web', 'api', 11, 1, 99, NULL), (5, 'web', 'api', 10, 1, 99, NULL), \
             (6, 'api', 'web', 12, 0, NULL, 2), (7, 'web', 'api', 10, 1, 99, NULL); \
             INSERT INTO sessions VALUES ('api'), ('web'); \
             PRAGMA user_version = 5;",
        )?;
        // 7 leaves the bus as the first `close` runs; then 1 closes, is answered late and its
        // asker renamed.
        fs::copy(root.join("bus.db"), root.join("gone.db"))?;
        Connection::open(root.join("gone.db"))?.execute("DELETE FROM messages WHERE id = 7", [])?;
        fs::copy(root.join("gone.db"), root.join("after.db"))?;
        Connection::open(root.join("after.db"))?.execute_batch(
            "UPDATE messages SET reply_by = NULL, sender = 'renamed' WHERE id = 1; \
             INSERT INTO messages VALUES (8, 'api', 'renamed', 13, 0, NULL, 1);",
        )?;
        let shell = root.join("shell");
        script(
            &shell,
            &format!(
                "printf '__TERMOTH_PATH__%s__TERMOTH_PATH__' '{}'",
                root.display()
            ),
        )?;
        let mthop = |version: &str| {
            script(
                &root.join("mthop"),
                &format!(
                    "echo \"$*\" >> \"$MTHOP_HOME/runs\"\n\
                     [ \"$1\" = --version ] && echo {version} && exit 0\n\
                     case \"$*\" in *' 7') next=gone.db ;; *) next=after.db ;; esac\n\
                     /bin/cp \"$MTHOP_HOME/$next\" \"$MTHOP_HOME/bus.db\"\n\
                     echo 'mthop: secret stderr' >&2\nexit 1"
                ),
            )
        };
        let dismisser = MthopDismisser {
            asking: StdMutex::default(),
            db_path: Some(root.join("bus.db")),
            redactor: Arc::new(Redactor::new()?),
            runner: MthopRunner::with_shell(
                shell,
                Vec::new(),
                Limit::After(Duration::from_secs(30)),
            ),
        };

        mthop("0.2.0")?;
        assert_eq!(
            dismisser.dismiss(vec![shown(1)]).await,
            MthopDismissReply::TooOld
        );
        assert_eq!(fs::read_to_string(root.join("runs"))?, "--version\n");
        fs::remove_file(root.join("runs"))?;

        mthop("0.2.1")?;
        let wanted = [1, 2, 3, 4, 9, 5, 7].map(shown).to_vec();
        let MthopDismissReply::Done(results) = dismisser.dismiss(wanted).await else {
            return Err("not done".into());
        };
        let outcomes: Vec<_> = results.into_iter().map(|result| result.outcome).collect();
        let refused = MthopDismissOutcome::Refused;
        assert_eq!(
            outcomes,
            [
                MthopDismissOutcome::Closed,
                refused(MthopDismissRefusal::Answered),
                refused(MthopDismissRefusal::AlreadyClosed),
                refused(MthopDismissRefusal::Changed),
                refused(MthopDismissRefusal::Gone),
                MthopDismissOutcome::Failed("mthop did not close it".to_owned()),
                refused(MthopDismissRefusal::Gone),
            ]
        );
        assert_eq!(
            fs::read_to_string(root.join("runs"))?,
            "--version\nclose -- 1 5 7\n--version\nclose -- 1 5\n"
        );
        Ok(())
    }
}
