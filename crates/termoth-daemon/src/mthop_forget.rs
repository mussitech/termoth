//! Forgets closed `mthop` sessions through `mthop forget`.
//!
//! A client names a session by the key it was shown and by what was shown of it. The
//! name given to `mthop` comes from a read of the bus made right before, never from the client, and
//! whether it worked is read from the bus again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use termoth_adapters::{AdapterError, MthopBridge, MthopSessionRow};
use termoth_protocol::{
    MthopForgetOutcome, MthopForgetRefusal, MthopForgetRequest, MthopForgetResult,
};
use termoth_redact::Redactor;

use crate::mthop_command::{MthopCommand, MthopRunner, Output, RunError};

const MAX_REASON_BYTES: usize = 200;
const MAX_NAME_LEN: usize = 64;
/// Words `mthop` reads as something other than a session, and the forms of the user's mailbox.
const RESERVED_NAMES: [&str; 5] = ["cli", "mthop", "all", "user", "@user"];

/// The name to hand to `mthop`, or why that session is left alone.
type Verdict = Result<String, MthopForgetOutcome>;

#[derive(Debug)]
pub(crate) struct MthopForgetter {
    db_path: Option<PathBuf>,
    redactor: Arc<Redactor>,
    runner: MthopRunner,
}

impl MthopForgetter {
    pub(crate) fn new(db_path: Option<PathBuf>, redactor: Arc<Redactor>) -> Self {
        Self {
            db_path,
            redactor,
            runner: MthopRunner::new(),
        }
    }

    /// One result per entry of `wanted`, in its order.
    pub(crate) async fn forget(&self, wanted: Vec<MthopForgetRequest>) -> Vec<MthopForgetResult> {
        let wanted: Arc<[MthopForgetRequest]> = wanted.into();
        let outcomes = self.outcomes(&wanted).await;
        wanted
            .iter()
            .zip(outcomes)
            .map(|(wanted, outcome)| MthopForgetResult {
                key: wanted.key,
                outcome,
            })
            .collect()
    }

    async fn outcomes(&self, wanted: &Arc<[MthopForgetRequest]>) -> Vec<MthopForgetOutcome> {
        let all = |reason: &str| vec![failed(reason); wanted.len()];
        // `mthop` is pointed at the folder, and writes the `bus.db` in it.
        let bus = self
            .db_path
            .as_ref()
            .filter(|path| path.file_name().is_some_and(|name| name == "bus.db"));
        let Some((db_path, home)) = bus.and_then(|path| Some((path, path.parent()?))) else {
            return all("no mthop bus is configured");
        };
        let Some(mut turn) = self.runner.begin().await else {
            return all("another mthop command is running");
        };
        const UNREADABLE: &str = "could not read the mthop bus";
        let Some(verdicts) = judge(db_path, wanted).await else {
            return all(UNREADABLE);
        };
        if verdicts.iter().all(Result::is_err) {
            return verdicts.into_iter().filter_map(Result::err).collect();
        }
        if let Err(err) = turn.locate().await {
            return unsent(verdicts, err);
        }
        // Finding the program can take a while, so look again right before running it.
        // shortcut: a session used again, or sent a message, between this read and `mthop`'s own
        // transaction is still removed (`mthop` itself refuses one that is running). When `mthop`
        // has `forget --unused-since <epoch ms>`, pass it: it closes the first case only, not the
        // message.
        let Some(verdicts) = judge(db_path, wanted).await else {
            return all(UNREADABLE);
        };
        let mut names: Vec<String> = verdicts.iter().filter_map(|v| v.clone().ok()).collect();
        names.sort_unstable();
        names.dedup();
        if names.is_empty() {
            return verdicts.into_iter().filter_map(Result::err).collect();
        }
        let run = turn.run(MthopCommand::Forget(&names), home).await;
        let (exit_ok, reason) = match &run {
            Ok(output) => (output.status.success(), self.reason(output)),
            Err(err) => (false, err.to_string()),
        };
        tracing::info!(
            sent = names.len(),
            exit = ?run.as_ref().ok().and_then(|output| output.status.code()),
            "ran mthop forget"
        );
        let after = look_up(db_path, names).await;
        verdicts
            .into_iter()
            .zip(wanted.iter())
            .map(|(verdict, wanted)| {
                let name = match verdict {
                    Ok(name) => name,
                    Err(outcome) => return outcome,
                };
                match after.as_ref().and_then(|after| after.get(&name)) {
                    None => failed("could not read the mthop bus to confirm"),
                    Some(None) if exit_ok => MthopForgetOutcome::Forgotten,
                    // Renamed, or removed by someone else: not shown to be this command's doing.
                    Some(None) => refused(MthopForgetRefusal::Gone),
                    Some(Some(row)) => {
                        match (changed(row, wanted), row.open) {
                            // A new session has taken the name since `mthop` removed the old one.
                            (true, _) if exit_ok => MthopForgetOutcome::Forgotten,
                            (_, true) => refused(MthopForgetRefusal::StillOpen),
                            (true, false) => refused(MthopForgetRefusal::Changed),
                            (false, false) => failed(&reason),
                        }
                    }
                }
            })
            .collect()
    }

    /// `mthop`'s own line about what went wrong, redacted and short.
    fn reason(&self, output: &Output) -> String {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let clean = self
            .redactor
            .redact_and_sanitize(&stderr, false, stderr.len());
        match clean.lines().find_map(|line| line.strip_prefix("mthop: ")) {
            Some(line) => self
                .redactor
                .redact_and_sanitize(line, true, MAX_REASON_BYTES),
            None => "mthop did not remove it".to_owned(),
        }
    }
}

fn failed(reason: &str) -> MthopForgetOutcome {
    MthopForgetOutcome::Failed(reason.to_owned())
}

fn refused(why: MthopForgetRefusal) -> MthopForgetOutcome {
    MthopForgetOutcome::Refused(why)
}

/// Refusals stand; what would have been sent failed for `err`.
fn unsent(verdicts: Vec<Verdict>, err: RunError) -> Vec<MthopForgetOutcome> {
    verdicts
        .into_iter()
        .map(|verdict| verdict.err().unwrap_or_else(|| failed(&err.to_string())))
        .collect()
}

/// `mthop`'s rule for a session name, minus the reserved words. A name that passes cannot be read
/// as an option.
pub(crate) fn is_forgettable_name(name: &str) -> bool {
    name.len() <= MAX_NAME_LEN
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !RESERVED_NAMES
            .iter()
            .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

/// Whether the person confirmed something else than what is there now.
fn changed(row: &MthopSessionRow, wanted: &MthopForgetRequest) -> bool {
    row.used_at_ms != wanted.last_used_at_ms || row.pending_messages > wanted.pending_messages
}

fn verdict(listed: &[MthopSessionRow], wanted: &MthopForgetRequest) -> Verdict {
    let Some(row) = listed.iter().find(|row| row.key == wanted.key) else {
        return Err(refused(MthopForgetRefusal::Gone));
    };
    if !is_forgettable_name(&row.name) {
        Err(refused(MthopForgetRefusal::InvalidName))
    } else if row.open {
        Err(refused(MthopForgetRefusal::StillOpen))
    } else if changed(row, wanted) {
        Err(refused(MthopForgetRefusal::Changed))
    } else {
        Ok(row.name.clone())
    }
}

/// `None` when the bus cannot be read.
async fn judge(db_path: &Path, wanted: &Arc<[MthopForgetRequest]>) -> Option<Vec<Verdict>> {
    let wanted = Arc::clone(wanted);
    read_bus(db_path, move |bus| {
        let listed = bus.listed_sessions()?;
        Ok(wanted
            .iter()
            .map(|wanted| verdict(&listed, wanted))
            .collect())
    })
    .await
}

/// What the bus has under each name now.
async fn look_up(
    db_path: &Path,
    names: Vec<String>,
) -> Option<HashMap<String, Option<MthopSessionRow>>> {
    read_bus(db_path, move |bus| {
        names
            .into_iter()
            .map(|name| {
                let row = bus.session_named(&name)?;
                Ok((name, row))
            })
            .collect()
    })
    .await
}

/// A fresh read of the bus, off the async threads.
pub(crate) async fn read_bus<T: Send + 'static>(
    db_path: &Path,
    read: impl FnOnce(&MthopBridge) -> Result<T, AdapterError> + Send + 'static,
) -> Option<T> {
    let db_path = db_path.to_path_buf();
    let read = tokio::task::spawn_blocking(move || read(&MthopBridge::open(db_path)?));
    read.await.ok()?.ok()
}

/// The fake shell and `mthop` are scripts in a temporary folder, so the real ones are out of reach.
#[cfg(all(test, unix))]
mod tests {
    use std::error::Error;
    use std::ffi::OsString;
    use std::fs;
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::process::{Command, Stdio};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use rusqlite::Connection;
    use tokio::sync::{Notify, oneshot};

    use super::*;
    use crate::mthop_command::Limit;

    /// Only ends a test that would hang.
    const HANG_GUARD: Duration = Duration::from_secs(60);

    type TestResult = Result<(), Box<dyn Error>>;

    struct Sandbox {
        root: PathBuf,
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl Sandbox {
        /// `root` is the bus folder; `rows` are `(name, pid, used_at)`.
        fn new(tag: &str, mthop: &str, rows: &[(&str, u32, u64)]) -> Result<Self, Box<dyn Error>> {
            let root = fs::canonicalize(std::env::temp_dir())?
                .join(format!("termoth-forget-{tag}-{}", std::process::id()));
            fs::create_dir_all(root.join("bin"))?;
            let sandbox = Self { root };
            let db = Connection::open(sandbox.root.join("bus.db"))?;
            db.execute_batch(
                "CREATE TABLE sessions (name TEXT PRIMARY KEY, pid INTEGER NOT NULL, \
                 listener_pid INTEGER, agent TEXT, used_at INTEGER NOT NULL, limit_text TEXT); \
                 CREATE TABLE messages (recipient TEXT NOT NULL, delivered_at INTEGER); \
                 PRAGMA user_version = 5;",
            )?;
            for &(name, pid, used_at) in rows {
                db.execute(
                    "INSERT INTO sessions (name, pid, used_at) VALUES (?1, ?2, ?3)",
                    (name, pid, i64::try_from(used_at)?),
                )?;
            }
            sandbox.script("bin/mthop", mthop)?;
            let bin = sandbox.root.join("bin");
            sandbox.script(
                "shell",
                &format!(
                    "echo 'profile noise'\nprintf '{0}%s{0}\\n' '{1}'",
                    "__TERMOTH_PATH__",
                    bin.display()
                ),
            )?;
            Ok(sandbox)
        }

        /// Written by a child, so no thread of this process ever holds it open for writing while
        /// another forks, which would make running it fail.
        fn script(&self, name: &str, body: &str) -> TestResult {
            let mut writer = Command::new("/bin/sh")
                .args(["-c", "cat > \"$0\" && chmod +x \"$0\""])
                .arg(self.root.join(name))
                .stdin(Stdio::piped())
                .spawn()?;
            let mut input = writer.stdin.take().ok_or("no stdin")?;
            writeln!(input, "#!/bin/sh\n{body}")?;
            drop(input);
            assert!(writer.wait()?.success());
            Ok(())
        }

        fn forgetter(&self, limit: Limit) -> Result<MthopForgetter, Box<dyn Error>> {
            let env = [
                ("MTHOP_SESSION", "someone"),
                ("ANTIGRAVITY_CONVERSATION_ID", "some-conversation"),
                ("KEPT", "yes"),
            ]
            .map(|(key, value)| (OsString::from(key), OsString::from(value)));
            Ok(MthopForgetter {
                db_path: Some(self.root.join("bus.db")),
                redactor: Arc::new(Redactor::new()?),
                runner: MthopRunner::with_shell(self.root.join("shell"), env.to_vec(), limit),
            })
        }

        /// What a screen would send for `name`.
        fn shown(&self, name: &str) -> Result<MthopForgetRequest, Box<dyn Error>> {
            let row = MthopBridge::open(self.root.join("bus.db"))?
                .session_named(name)?
                .ok_or("no such row")?;
            Ok(MthopForgetRequest {
                key: row.key,
                last_used_at_ms: row.used_at_ms,
                pending_messages: row.pending_messages,
            })
        }
    }

    #[tokio::test]
    async fn only_a_closed_unchanged_well_named_session_reaches_mthop() -> TestResult {
        let now = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
        let rows = [
            ("done", 0, 1_000),
            ("stays", 0, 1_000),
            ("busy", std::process::id(), now),
            ("moved", 0, 2_000),
            ("-rf", 0, 1_000),
            ("a;reboot", 0, 1_000),
            ("All", 0, 1_000),
            ("mail", 0, 1_000),
        ];
        // Removes only `done`, and says so of the other.
        let mthop = "printf '%s\\n' \"$@\" > \"$MTHOP_HOME/args\"\n\
                     /usr/bin/env > \"$MTHOP_HOME/env\"\n\
                     /bin/cp \"$MTHOP_HOME/after.db\" \"$MTHOP_HOME/bus.db\"\n\
                     echo 'mthop: kept one' >&2";
        let sandbox = Sandbox::new("names", mthop, &rows)?;
        let after = sandbox.root.join("after.db");
        fs::copy(sandbox.root.join("bus.db"), &after)?;
        Connection::open(&after)?.execute("DELETE FROM sessions WHERE name = 'done'", [])?;
        Connection::open(sandbox.root.join("bus.db"))?
            .execute("INSERT INTO messages (recipient) VALUES ('mail')", [])?;

        let mut wanted = Vec::new();
        for (name, _, _) in rows {
            wanted.push(sandbox.shown(name)?);
        }
        // Shown before the row was used again.
        wanted[3].last_used_at_ms = 1_999;
        // Shown before its message arrived.
        wanted[7].pending_messages = 0;
        wanted.push(MthopForgetRequest {
            key: 1,
            last_used_at_ms: 1_000,
            pending_messages: 0,
        });
        let results = sandbox
            .forgetter(Limit::After(HANG_GUARD))?
            .forget(wanted)
            .await;

        let outcomes: Vec<_> = results.into_iter().map(|result| result.outcome).collect();
        assert_eq!(
            outcomes,
            [
                MthopForgetOutcome::Forgotten,
                failed("kept one"),
                refused(MthopForgetRefusal::StillOpen),
                refused(MthopForgetRefusal::Changed),
                refused(MthopForgetRefusal::InvalidName),
                refused(MthopForgetRefusal::InvalidName),
                refused(MthopForgetRefusal::InvalidName),
                refused(MthopForgetRefusal::Changed),
                refused(MthopForgetRefusal::Gone),
            ]
        );
        let args = fs::read_to_string(sandbox.root.join("args"))?;
        assert_eq!(args, "forget\n--\ndone\nstays\n");
        let env = fs::read_to_string(sandbox.root.join("env"))?;
        assert!(env.lines().any(|line| line == "KEPT=yes"));
        assert!(!env.contains("MTHOP_SESSION"));
        assert!(!env.contains("ANTIGRAVITY_CONVERSATION_ID"));
        Ok(())
    }

    #[tokio::test]
    async fn a_session_renamed_under_mthop_is_not_called_forgotten() -> TestResult {
        let mthop = "/bin/cp \"$MTHOP_HOME/after.db\" \"$MTHOP_HOME/bus.db\"\n\
                     echo 'mthop: no such session' >&2\nexit 1";
        let sandbox = Sandbox::new("renamed", mthop, &[("done", 0, 1_000)])?;
        let after = sandbox.root.join("after.db");
        fs::copy(sandbox.root.join("bus.db"), &after)?;
        Connection::open(&after)?.execute("UPDATE sessions SET name = 'other'", [])?;
        let wanted = vec![sandbox.shown("done")?];
        let results = sandbox
            .forgetter(Limit::After(HANG_GUARD))?
            .forget(wanted)
            .await;

        assert_eq!(results[0].outcome, refused(MthopForgetRefusal::Gone));
        Ok(())
    }

    #[tokio::test]
    async fn a_hung_mthop_is_killed_with_what_it_started() -> TestResult {
        // Both the shell and its child hold the pipe `alive`, so it ends only once both are gone.
        let mthop = "exec 3>\"$MTHOP_HOME/alive\"\n/bin/sleep 600 >&3 &\necho ready >&3\nwait";
        let sandbox = Sandbox::new("hung", mthop, &[("done", 0, 1_000)])?;
        let alive = sandbox.root.join("alive");
        assert!(Command::new("mkfifo").arg(&alive).status()?.success());
        let (ready_tx, ready) = oneshot::channel();
        let (gone_tx, gone) = oneshot::channel();
        std::thread::spawn(move || -> std::io::Result<()> {
            let mut alive = BufReader::new(fs::File::open(alive)?);
            alive.read_line(&mut String::new())?;
            let _ = ready_tx.send(());
            alive.read_to_end(&mut Vec::new())?;
            let _ = gone_tx.send(());
            Ok(())
        });
        let wanted = vec![sandbox.shown("done")?];
        let expire = Arc::new(Notify::new());
        let forgetter = sandbox.forgetter(Limit::Signal(Arc::clone(&expire)))?;
        let forgetting = tokio::spawn(async move { forgetter.forget(wanted).await });
        tokio::time::timeout(HANG_GUARD, ready).await??;
        expire.notify_one();

        let results = forgetting.await?;
        assert_eq!(results[0].outcome, failed(&RunError::TimedOut.to_string()));
        tokio::time::timeout(HANG_GUARD, gone).await??;
        Ok(())
    }
}
