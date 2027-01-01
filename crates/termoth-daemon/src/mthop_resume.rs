//! Resumes a closed `mthop` session by opening a pane that runs `mthop resume`.
//!
//! A client names a session by the key it was shown and by when it was last used. The name and the
//! folder come from a read of the bus made right before, never from the client. They reach the
//! shells only as arguments of their own: the scripts are constant. One use of a session gets at
//! most one pane.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex as StdMutex, MutexGuard};

use termoth_adapters::MthopResumeRow;
use termoth_protocol::{
    MthopResumable, MthopResumeOutcome, MthopResumeRefusal, MthopResumeRequest,
    MthopSessionAccount, PaneId, SpawnPaneRequest, TerminalSize,
};
use termoth_pty::{ShellInfo, ShellKind, default_shell};

use crate::DaemonError;
use crate::cwd_probe::{CwdProbes, Unused};
use crate::mthop_command::{LOOKUP_LIMIT, MthopRunner};
use crate::mthop_forget::{is_forgettable_name, read_bus};
use crate::pane_actor::normalize_local_cwd;

/// The values move to positional parameters, which no child inherits, and the variables that
/// brought them are unset: neither `mthop`, the agent nor the shell left after it sees them.
macro_rules! posix_script {
    ($what:expr) => {
        concat!(
            r#"set -- "$TERMOTH_RESUME_MTHOP" "$TERMOTH_RESUME_HOME" "$TERMOTH_RESUME_PATH" "$TERMOTH_RESUME_SESSION" "${TERMOTH_RESUME_ACCOUNT-}"; "#,
            r#"unset TERMOTH_RESUME_MTHOP TERMOTH_RESUME_HOME TERMOTH_RESUME_PATH TERMOTH_RESUME_SESSION TERMOTH_RESUME_ACCOUNT; "#,
            r#"set +m; trap : INT; MTHOP_HOME="$2" PATH="$3" "$1" resume "#,
            $what,
            r#"; exec "$0" -i -l"#
        )
    };
}
/// As `posix_script`, with local variables, which `fish` does not export.
macro_rules! fish_script {
    ($what:expr) => {
        concat!(
            r#"set -l mthop "$TERMOTH_RESUME_MTHOP"; set -l home "$TERMOTH_RESUME_HOME"; set -l search "$TERMOTH_RESUME_PATH"; "#,
            r#"set -l session "$TERMOTH_RESUME_SESSION"; set -l account "$TERMOTH_RESUME_ACCOUNT"; "#,
            r#"set -e TERMOTH_RESUME_MTHOP; set -e TERMOTH_RESUME_HOME; set -e TERMOTH_RESUME_PATH; "#,
            r#"set -e TERMOTH_RESUME_SESSION; set -e TERMOTH_RESUME_ACCOUNT; "#,
            r#"MTHOP_HOME="$home" PATH="$search" $mthop resume "#,
            $what,
            r#"; exec $argv[1] -i -l"#
        )
    };
}
/// Run by `/bin/sh`, which reads no profile: `$0` is the script for the user's shell, `$1` that
/// shell, then the session, `mthop`, the bus folder and the `PATH` for `mthop`. The values go on
/// as variables of our own, because `set --` in a `zsh` profile replaces the shell's arguments.
const HAND_OVER: &str = r#"TERMOTH_RESUME_SESSION=$2 TERMOTH_RESUME_MTHOP=$3 TERMOTH_RESUME_HOME=$4 TERMOTH_RESUME_PATH=$5; export TERMOTH_RESUME_SESSION TERMOTH_RESUME_MTHOP TERMOTH_RESUME_HOME TERMOTH_RESUME_PATH; exec "$1" -i -l -c "$0" "$1""#;
/// `$0` is the shell itself, which no profile can replace. Runs after the profile, so `mthop`,
/// its bus and its `PATH` are the ones given here. `set +m` keeps `mthop` in the shell's process
/// group, where Ctrl+Z is discarded: with job control the script would go on and leave the agent
/// suspended, out of reach. The trap keeps an interrupt that ends `mthop` from ending the shell
/// too; `mthop` does not inherit it.
///
/// The name is given as a word rather than as `--session=<name>`: `mthop` 0.1.7 has no such
/// option, and a name that passed [`is_forgettable_name`] cannot be read as an option.
// shortcut: the shell left after the agent has no shell integration (no OSC 7/133), as staging it
// needs arguments and variables set right before this `exec`; expose that from `termoth-pty` once
// command blocks or the folder are wanted in a resumed pane.
const POSIX_SCRIPT: &str = posix_script!(r#""$4""#);
/// `fish` gives what follows the script as `$argv`: the shell itself.
const FISH_SCRIPT: &str = fish_script!("$session");
/// On a chosen account, which only an `mthop` with `usage --json` has reported, so one that has
/// the `--session=` form. Each quoted, so one argument whatever the value, in `fish` too.
const POSIX_SCRIPT_ON: &str = posix_script!(r#""--session=$4" "--on=$5""#);
const FISH_SCRIPT_ON: &str = fish_script!(r#""--session=$session" "--on=$account""#);
/// Carries the account to the script, apart from the arguments, which are printed in `Debug`.
const ACCOUNT_VAR: &str = "TERMOTH_RESUME_ACCOUNT";

#[derive(Debug, Clone, Copy, Default)]
struct Claim {
    /// The last use that got a pane, and that pane, while it lives.
    opened: Option<(u64, PaneId)>,
    /// A request is working on the session.
    busy: bool,
}

#[derive(Debug)]
pub(crate) struct MthopResumer {
    db_path: Option<PathBuf>,
    runner: MthopRunner,
    /// `None` for the user's own shell.
    shell: Option<ShellInfo>,
    /// By session key: what keeps a second request from opening a second pane.
    claims: StdMutex<HashMap<u64, Claim>>,
}

/// The right to work on one session, given up on drop. What was opened before stays claimed.
struct Claimed<'a> {
    resumer: &'a MthopResumer,
    key: u64,
}

impl Drop for Claimed<'_> {
    fn drop(&mut self) {
        let mut claims = self.resumer.claims();
        if let Some(claim) = claims.get_mut(&self.key) {
            claim.busy = false;
            if claim.opened.is_none() {
                claims.remove(&self.key);
            }
        }
    }
}

impl MthopResumer {
    pub(crate) fn new(db_path: Option<PathBuf>) -> Self {
        Self {
            db_path,
            runner: MthopRunner::new(),
            shell: None,
            claims: StdMutex::new(HashMap::new()),
        }
    }

    fn claims(&self) -> MutexGuard<'_, HashMap<u64, Claim>> {
        self.claims
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn rows(&self) -> Option<Vec<MthopResumeRow>> {
        let db_path = self
            .db_path
            .as_ref()
            .filter(|path| path.file_name().is_some_and(|name| name == "bus.db"))?;
        // shortcut: a hung read keeps its blocking thread, see `LOOKUP_LIMIT`.
        tokio::time::timeout(LOOKUP_LIMIT, read_bus(db_path, |bus| bus.resume_rows()))
            .await
            .ok()
            .flatten()
    }

    /// One entry per closed session; none where a session cannot be resumed at all.
    pub(crate) async fn resumable(&self) -> Vec<MthopResumable> {
        if cfg!(windows) {
            return Vec::new();
        }
        self.rows()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|row| !row.session.open)
            .map(|row| MthopResumable {
                key: row.session.key,
                blocked: blocked(row),
            })
            .collect()
    }

    /// The account of each closed session, as the bus has it: the caller decides which names
    /// may be told.
    pub(crate) async fn accounts(&self) -> Vec<MthopSessionAccount> {
        if cfg!(windows) {
            return Vec::new();
        }
        self.rows()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|row| !row.session.open)
            .map(|row| MthopSessionAccount {
                key: row.session.key,
                account: row.account,
            })
            .collect()
    }

    /// The row the person saw, if it may still be resumed.
    async fn judge(
        &self,
        wanted: MthopResumeRequest,
    ) -> Result<MthopResumeRow, MthopResumeOutcome> {
        let Some(rows) = self.rows().await else {
            return Err(failed("could not read the mthop bus"));
        };
        let refused = |why| Err(MthopResumeOutcome::Refused(why));
        let Some(row) = rows.into_iter().find(|row| row.session.key == wanted.key) else {
            return refused(MthopResumeRefusal::Gone);
        };
        if row.session.open {
            refused(MthopResumeRefusal::StillOpen)
        } else if row.session.used_at_ms != wanted.last_used_at_ms {
            refused(MthopResumeRefusal::Changed)
        } else if let Some(why) = blocked(&row) {
            refused(why)
        } else {
            Ok(row)
        }
    }

    /// When this use of the session has a pane, or a request is working on the session: the
    /// pane, if there is one already.
    fn claim(
        &self,
        wanted: MthopResumeRequest,
        pane_lives: impl Fn(PaneId) -> bool,
    ) -> Result<Claimed<'_>, Option<PaneId>> {
        let mut claims = self.claims();
        claims.retain(|_, claim| {
            claim.opened = claim.opened.filter(|(_, pane)| pane_lives(*pane));
            claim.busy || claim.opened.is_some()
        });
        let claim = claims.entry(wanted.key).or_default();
        match claim.opened {
            Some((used_at_ms, pane)) if used_at_ms == wanted.last_used_at_ms => {
                return Err(Some(pane));
            }
            _ if claim.busy => return Err(None),
            _ => claim.busy = true,
        }
        Ok(Claimed {
            resumer: self,
            key: wanted.key,
        })
    }

    async fn shell(&self) -> Option<ShellInfo> {
        if self.shell.is_some() {
            return self.shell.clone();
        }
        tokio::time::timeout(LOOKUP_LIMIT, tokio::task::spawn_blocking(default_shell))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    }

    /// Opens a pane for `wanted` with `spawn`, unless something is not as the person saw it.
    pub(crate) async fn resume(
        &self,
        wanted: MthopResumeRequest,
        // One the caller has checked, see `MthopQuotaReader::accepts`.
        account: Option<String>,
        size: TerminalSize,
        folders: &CwdProbes,
        pane_lives: impl Fn(PaneId) -> bool,
        spawn: impl AsyncFnOnce(SpawnPaneRequest) -> Result<PaneId, DaemonError>,
    ) -> MthopResumeOutcome {
        let claimed = match self.claim(wanted, pane_lives) {
            Ok(claimed) => claimed,
            Err(pane) => {
                return MthopResumeOutcome::Refused(MthopResumeRefusal::AlreadyResuming(pane));
            }
        };
        if let Err(outcome) = self.judge(wanted).await {
            return outcome;
        }
        // The pane's `mthop` reads the same bus as this daemon.
        let Some(home) = self
            .db_path
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::to_str)
        else {
            return failed("the mthop bus folder cannot be passed to mthop");
        };
        // Says why before a pane is opened that could only print "command not found". Looked up
        // each time, so a `mthop` or `node` that has since moved is not used.
        let program = match self.runner.find().await {
            Ok(program) => program,
            Err(err) => return failed(&err.to_string()),
        };
        let (Some(mthop), Some(search_path)) =
            (program.path.to_str(), program.search_path.to_str())
        else {
            return failed("mthop's path or your PATH cannot be passed to a terminal");
        };
        let Some(shell) = self.shell().await else {
            return failed("no shell was found");
        };
        // Finding those can take a while, so look again right before opening the pane.
        // shortcut: the conversation, folder and account are not pinned between this read and
        // `mthop`'s own; pin them when `mthop resume` takes what is expected of the row.
        let row = match self.judge(wanted).await {
            Ok(row) => row,
            Err(outcome) => return outcome,
        };
        // Normalizing trims and decodes `file://`, so only a folder it leaves alone is the row's.
        let Some(folder) = normalize_local_cwd(&row.folder).filter(|folder| *folder == row.folder)
        else {
            return MthopResumeOutcome::Refused(MthopResumeRefusal::FolderMissing);
        };
        match folders.find_dir(PathBuf::from(&folder)).await {
            Ok(_) => {}
            Err(Unused::Invalid | Unused::Missing) => {
                return MthopResumeOutcome::Refused(MthopResumeRefusal::FolderMissing);
            }
            Err(_) => return failed("the session's folder did not answer"),
        }
        let Some(args) = launch_args(
            shell.kind,
            &shell.path.to_string_lossy(),
            &row.session.name,
            mthop,
            home,
            search_path,
            account.is_some(),
        ) else {
            return failed("resume needs zsh, bash, fish or sh as your shell");
        };
        // The agent session variables are taken out of every pane, see `PtyConfig`.
        let request = SpawnPaneRequest {
            cwd: Some(folder),
            shell: Some("/bin/sh".to_owned()),
            args,
            env: account
                .into_iter()
                .map(|account| (ACCOUNT_VAR.to_owned(), account))
                .collect(),
            size,
        };
        let pane_id = match spawn(request).await {
            Ok(pane_id) => pane_id,
            // Fixed texts of the daemon's own.
            Err(DaemonError::LimitExceeded(why) | DaemonError::InvalidRequest(why)) => {
                return failed(why);
            }
            Err(_) => return failed("could not open a terminal"),
        };
        if let Some(claim) = self.claims().get_mut(&claimed.key) {
            claim.opened = Some((wanted.last_used_at_ms, pane_id));
        }
        MthopResumeOutcome::Started(pane_id)
    }
}

/// What the row itself says against resuming it.
fn blocked(row: &MthopResumeRow) -> Option<MthopResumeRefusal> {
    if !is_forgettable_name(&row.session.name) {
        Some(MthopResumeRefusal::InvalidName)
    } else if !row.has_conversation {
        Some(MthopResumeRefusal::NoConversation)
    } else {
        None
    }
}

/// The arguments that make `/bin/sh` start `shell` to run `mthop resume` and then stay as a
/// login shell. `None` for a shell whose syntax is not known.
fn launch_args(
    kind: ShellKind,
    shell: &str,
    name: &str,
    mthop: &str,
    home: &str,
    search_path: &str,
    on_account: bool,
) -> Option<Vec<String>> {
    let script = match kind {
        ShellKind::Zsh | ShellKind::Bash | ShellKind::Sh if on_account => POSIX_SCRIPT_ON,
        ShellKind::Zsh | ShellKind::Bash | ShellKind::Sh => POSIX_SCRIPT,
        ShellKind::Fish if on_account => FISH_SCRIPT_ON,
        ShellKind::Fish => FISH_SCRIPT,
        _ => return None,
    };
    let args = [
        "-c",
        HAND_OVER,
        script,
        shell,
        name,
        mthop,
        home,
        search_path,
    ];
    Some(args.into_iter().map(str::to_owned).collect())
}

fn failed(reason: &str) -> MthopResumeOutcome {
    MthopResumeOutcome::Failed(reason.to_owned())
}

/// The fake shell and `mthop` are scripts in a temporary folder and no pane is opened, so the real
/// ones are out of reach.
#[cfg(all(test, unix))]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::io::Write as _;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use rusqlite::Connection;

    use super::*;
    use crate::mthop_command::Limit;

    const HOSTILE: &str = "a\"; touch pwned; \"";
    const SIZE: TerminalSize = TerminalSize {
        cols: 80,
        rows: 24,
        pixel_width: 0,
        pixel_height: 0,
    };

    struct Sandbox(PathBuf);

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Written by a child, so no thread of this process ever holds it open for writing while
    /// another forks, which would make running it fail.
    fn script(path: &Path, body: &str) -> Result<(), Box<dyn Error>> {
        let mut writer = Command::new("/bin/sh")
            .args(["-c", "cat > \"$0\" && chmod +x \"$0\""])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()?;
        let mut input = writer.stdin.take().ok_or("no stdin")?;
        writeln!(input, "#!/bin/sh\n{body}")?;
        drop(input);
        if !writer.wait()?.success() {
            return Err("could not write a script".into());
        }
        Ok(())
    }

    #[tokio::test]
    async fn only_the_session_as_seen_gets_one_pane_with_its_name_as_an_argument()
    -> Result<(), Box<dyn Error>> {
        let root = fs::canonicalize(std::env::temp_dir())?
            .join(format!("termoth-resume-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let sandbox = Sandbox(root);
        let root = &sandbox.0;
        let db = Connection::open(root.join("bus.db"))?;
        db.execute_batch(
            "CREATE TABLE sessions (name TEXT PRIMARY KEY, pid INTEGER NOT NULL, \
             listener_pid INTEGER, agent TEXT, used_at INTEGER NOT NULL, limit_text TEXT, \
             cwd TEXT, conversation TEXT, account TEXT NOT NULL); \
             CREATE TABLE messages (recipient TEXT NOT NULL, delivered_at INTEGER); \
             PRAGMA user_version = 5;",
        )?;
        for name in ["ok", HOSTILE] {
            db.execute(
                "INSERT INTO sessions (name, pid, used_at, cwd, conversation, account) \
                 VALUES (?1, 0, 7, ?2, 'c', 'claude-a')",
                (name, root.to_str()),
            )?;
        }
        let shell = root.join("shell");
        script(&root.join("mthop"), "exit 1")?;
        script(
            &shell,
            &format!(
                "printf '__TERMOTH_PATH__%s__TERMOTH_PATH__' '{}'",
                root.display()
            ),
        )?;
        let mut resumer = MthopResumer::new(Some(root.join("bus.db")));
        resumer.runner =
            MthopRunner::with_shell(shell, Vec::new(), Limit::After(Duration::from_secs(30)));
        resumer.shell = Some(ShellInfo {
            name: "Zsh".to_owned(),
            path: PathBuf::from("/bin/zsh"),
            kind: ShellKind::Zsh,
            is_default: true,
        });

        let rows = resumer.rows().await.ok_or("unreadable bus")?;
        let request = |name: &str, last_used_at_ms| {
            rows.iter()
                .find(|row| row.session.name == name)
                .map(|row| MthopResumeRequest {
                    key: row.session.key,
                    last_used_at_ms,
                })
                .ok_or("no such row")
        };
        let accounts = resumer.accounts().await;
        assert_eq!(accounts.len(), 2);
        assert!(accounts.iter().all(|session| session.account == "claude-a"));
        let folders = CwdProbes::default();
        let opened = StdMutex::new(Vec::new());
        let resume = async |wanted| {
            resumer
                .resume(
                    wanted,
                    None,
                    SIZE,
                    &folders,
                    |_| true,
                    async |spawn| {
                        // Lets a second request arrive while the pane is being opened.
                        tokio::task::yield_now().await;
                        opened
                            .lock()
                            .map_err(|_| DaemonError::Disconnected)?
                            .push(spawn);
                        Ok(PaneId(1))
                    },
                )
                .await
        };
        let refused = MthopResumeOutcome::Refused;

        assert_eq!(
            resume(request("ok", 6)?).await,
            refused(MthopResumeRefusal::Changed)
        );
        assert_eq!(
            resume(request(HOSTILE, 7)?).await,
            refused(MthopResumeRefusal::InvalidName)
        );
        let wanted = request("ok", 7)?;
        let (first, second) = tokio::join!(resume(wanted), resume(wanted));
        assert_eq!(first, MthopResumeOutcome::Started(PaneId(1)));
        assert_eq!(second, refused(MthopResumeRefusal::AlreadyResuming(None)));
        let open = refused(MthopResumeRefusal::AlreadyResuming(Some(PaneId(1))));
        assert_eq!(resume(wanted).await, open);
        // A stale request is refused, and leaves the claim of the open pane alone.
        assert_eq!(
            resume(request("ok", 6)?).await,
            refused(MthopResumeRefusal::Changed)
        );
        assert_eq!(resume(wanted).await, open);
        // Opened again since, under the same name.
        let now = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
        db.execute(
            "UPDATE sessions SET used_at = ?1, pid = ?2",
            (i64::try_from(now)?, std::process::id()),
        )?;
        assert_eq!(
            resume(request("ok", now)?).await,
            refused(MthopResumeRefusal::StillOpen)
        );

        let opened = opened.lock().map_err(|_| "poisoned")?;
        assert_eq!(opened.len(), 1);
        for kind in [ShellKind::Zsh, ShellKind::Fish] {
            let args = launch_args(kind, "/bin/x", HOSTILE, "/m", "/h", "/p", true)
                .ok_or("no arguments")?;
            assert_eq!(args.iter().filter(|arg| *arg == HOSTILE).count(), 1);
            assert!(
                args.iter()
                    .all(|arg| arg == HOSTILE || !arg.contains("pwned"))
            );
        }
        let (home, mthop) = (root.to_str(), root.join("mthop"));
        let (home, mthop) = home.zip(mthop.to_str()).ok_or("unreadable folder")?;
        assert_eq!(
            opened.first().map(|request| request.args.as_slice()),
            launch_args(ShellKind::Zsh, "/bin/zsh", "ok", mthop, home, home, false).as_deref()
        );
        // The scripts, run for real, give `mthop` each value as one argument, and leave none of
        // the variables that carried them to it or to the shell after it.
        let (pane_shell, echo) = (root.join("pane-shell"), root.join("echo-mthop"));
        let left = r#"printf '{%s}' "$TERMOTH_RESUME_SESSION$TERMOTH_RESUME_ACCOUNT$TERMOTH_RESUME_MTHOP$TERMOTH_RESUME_HOME$TERMOTH_RESUME_PATH""#;
        script(
            &pane_shell,
            &format!("[ \"$3\" = -c ] && exec /bin/sh -c \"$4\" \"$0\"\n{left}"),
        )?;
        script(&echo, &format!("printf '<%s>' \"$@\"\n{left}"))?;
        let (pane_shell, echo) = pane_shell
            .to_str()
            .zip(echo.to_str())
            .ok_or("unreadable folder")?;
        for (account, given) in [
            (
                Some(HOSTILE),
                format!("<resume><--session=ok><--on={HOSTILE}>"),
            ),
            (None, "<resume><ok>".to_owned()),
        ] {
            let on = account.is_some();
            let args = launch_args(ShellKind::Sh, pane_shell, "ok", echo, home, home, on)
                .ok_or("no arguments")?;
            let ran = Command::new("/bin/sh")
                .args(args)
                .env_clear()
                .envs(account.map(|account| (ACCOUNT_VAR, account)))
                .output()?;
            assert_eq!(String::from_utf8(ran.stdout)?, format!("{given}{{}}{{}}"));
        }
        Ok(())
    }
}
