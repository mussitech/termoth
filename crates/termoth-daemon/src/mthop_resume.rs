//! Resumes a closed `mthop` session by opening a pane that runs `mthop resume`.
//!
//! A client names a session by the key it was shown and by when it was last used. The name and the
//! folder come from a read of the bus made right before, never from the client. The name reaches
//! the shell only as an argument of its own: the script is constant. One session gets at most one
//! pane.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex as StdMutex, MutexGuard};

use termoth_adapters::MthopResumeRow;
use termoth_protocol::{
    MthopResumable, MthopResumeOutcome, MthopResumeRefusal, MthopResumeRequest, PaneId,
    SpawnPaneRequest, TerminalSize,
};
use termoth_pty::{ShellInfo, ShellKind, default_shell};

use crate::cwd_probe::{CwdProbes, Unused};
use crate::mthop_command::MthopRunner;
use crate::mthop_forget::{is_forgettable_name, read_bus};
use crate::pane_actor::normalize_local_cwd;

/// `$0` is the shell itself and `$1` the session. The trap keeps an interrupt that ends `mthop`
/// from ending the shell too; `mthop` does not inherit it.
///
/// The name is given as a word rather than as `--session=<name>`: `mthop` 0.1.7 has no such
/// option, and a name that passed [`is_forgettable_name`] cannot be read as an option.
const POSIX_SCRIPT: &str = r#"trap : INT; mthop resume "$1"; exec "$0" -i -l"#;
/// `fish` gives what follows the script as `$argv`: the session, then the shell itself.
const FISH_SCRIPT: &str = "mthop resume $argv[1]; exec $argv[2] -i -l";

#[derive(Debug, Clone, Copy)]
struct Claim {
    used_at_ms: u64,
    /// `None` while the pane is being opened.
    pane: Option<PaneId>,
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

/// A claim being worked on, given up on drop unless a pane was opened for it.
struct Claimed<'a> {
    resumer: &'a MthopResumer,
    key: u64,
}

impl Drop for Claimed<'_> {
    fn drop(&mut self) {
        let mut claims = self.resumer.claims();
        if claims
            .get(&self.key)
            .is_some_and(|claim| claim.pane.is_none())
        {
            claims.remove(&self.key);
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
        read_bus(db_path, |bus| bus.resume_rows()).await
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

    /// `None` when the session has a pane already, or is getting one.
    fn claim(
        &self,
        wanted: MthopResumeRequest,
        pane_lives: impl Fn(PaneId) -> bool,
    ) -> Option<Claimed<'_>> {
        let mut claims = self.claims();
        claims.retain(|_, claim| claim.pane.is_none_or(&pane_lives));
        if claims
            .get(&wanted.key)
            .is_some_and(|claim| claim.pane.is_none() || claim.used_at_ms == wanted.last_used_at_ms)
        {
            return None;
        }
        claims.insert(
            wanted.key,
            Claim {
                used_at_ms: wanted.last_used_at_ms,
                pane: None,
            },
        );
        Some(Claimed {
            resumer: self,
            key: wanted.key,
        })
    }

    /// Opens a pane for `wanted` with `spawn`, unless something is not as the person saw it.
    pub(crate) async fn resume(
        &self,
        wanted: MthopResumeRequest,
        size: TerminalSize,
        folders: &CwdProbes,
        pane_lives: impl Fn(PaneId) -> bool,
        spawn: impl AsyncFnOnce(SpawnPaneRequest) -> Option<PaneId>,
    ) -> MthopResumeOutcome {
        let Some(claimed) = self.claim(wanted, pane_lives) else {
            return MthopResumeOutcome::Refused(MthopResumeRefusal::AlreadyResuming);
        };
        if let Err(outcome) = self.judge(wanted).await {
            return outcome;
        }
        // Says why before a pane is opened that could only print "command not found".
        let Some(mut turn) = self.runner.begin().await else {
            return failed("another mthop command is running");
        };
        if let Err(err) = turn.locate().await {
            return failed(&err.to_string());
        }
        drop(turn);
        let shell = match self.shell.clone() {
            Some(shell) => Some(shell),
            None => tokio::task::spawn_blocking(default_shell)
                .await
                .ok()
                .flatten(),
        };
        let Some(shell) = shell else {
            return failed("no shell was found");
        };
        // Finding those can take a while, so look again right before opening the pane.
        let row = match self.judge(wanted).await {
            Ok(row) => row,
            Err(outcome) => return outcome,
        };
        let Some(folder) = normalize_local_cwd(&row.folder) else {
            return MthopResumeOutcome::Refused(MthopResumeRefusal::FolderMissing);
        };
        match folders.find_dir(PathBuf::from(&folder)).await {
            Ok(_) => {}
            Err(Unused::Invalid | Unused::Missing) => {
                return MthopResumeOutcome::Refused(MthopResumeRefusal::FolderMissing);
            }
            Err(_) => return failed("the session's folder did not answer"),
        }
        let Some(args) = launch_args(shell.kind, &shell.path.to_string_lossy(), &row.session.name)
        else {
            return failed("resume needs zsh, bash, fish or sh as your shell");
        };
        // The pane's `mthop` reads the same bus as this daemon.
        let env = self
            .db_path
            .as_ref()
            .and_then(|path| path.parent())
            .and_then(|home| home.to_str())
            .map(|home| ("MTHOP_HOME".to_owned(), home.to_owned()))
            .into_iter()
            .collect();
        // The agent session variables are taken out of every pane, see `PtyConfig`.
        let request = SpawnPaneRequest {
            cwd: Some(folder),
            shell: Some(shell.path.to_string_lossy().into_owned()),
            args,
            env,
            size,
        };
        let Some(pane_id) = spawn(request).await else {
            return failed("could not open a terminal");
        };
        if let Some(claim) = self.claims().get_mut(&claimed.key) {
            claim.pane = Some(pane_id);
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

/// The arguments that make `shell` run `mthop resume` and then stay as a login shell. `None` for a
/// shell whose syntax is not known.
fn launch_args(kind: ShellKind, shell: &str, name: &str) -> Option<Vec<String>> {
    let script = match kind {
        ShellKind::Zsh | ShellKind::Bash | ShellKind::Sh => POSIX_SCRIPT,
        ShellKind::Fish => FISH_SCRIPT,
        _ => return None,
    };
    let mut args = vec!["-i", "-l", "-c", script];
    if kind == ShellKind::Fish {
        args.extend([name, shell]);
    } else {
        args.extend([shell, name]);
    }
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
             cwd TEXT, conversation TEXT); \
             CREATE TABLE messages (recipient TEXT NOT NULL, delivered_at INTEGER); \
             PRAGMA user_version = 5;",
        )?;
        for name in ["ok", HOSTILE] {
            db.execute(
                "INSERT INTO sessions (name, pid, used_at, cwd, conversation) \
                 VALUES (?1, 0, 7, ?2, 'c')",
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
        let folders = CwdProbes::default();
        let opened = StdMutex::new(Vec::new());
        let resume = async |wanted| {
            resumer
                .resume(
                    wanted,
                    SIZE,
                    &folders,
                    |_| true,
                    async |spawn| {
                        // Lets a second request arrive while the pane is being opened.
                        tokio::task::yield_now().await;
                        opened.lock().ok()?.push(spawn);
                        Some(PaneId(1))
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
        assert_eq!(second, refused(MthopResumeRefusal::AlreadyResuming));
        assert_eq!(
            resume(wanted).await,
            refused(MthopResumeRefusal::AlreadyResuming)
        );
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
            let args = launch_args(kind, "/bin/x", HOSTILE).ok_or("no arguments")?;
            assert_eq!(args.iter().filter(|arg| *arg == HOSTILE).count(), 1);
            assert!(
                args.iter()
                    .all(|arg| arg == HOSTILE || !arg.contains("pwned"))
            );
        }
        assert_eq!(
            opened.first().map(|request| request.args.as_slice()),
            launch_args(ShellKind::Zsh, "/bin/zsh", "ok").as_deref()
        );
        Ok(())
    }
}
