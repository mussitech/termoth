//! What is left of each account's plan, from `mthop usage --json`.
//!
//! `mthop` is run only when a client asks, one run at a time, and its answer is kept a few
//! minutes. Account names and what is left of them go to clients only, never to logs or disk.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use termoth_protocol::{MthopQuota, MthopQuotaEntry, MthopQuotaWindow};
use termoth_redact::Redactor;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::mthop_command::{MthopRunner, Output, RunError};

/// `mthop` asks every account's tool at once and gives each 30 seconds.
const USAGE_LIMIT: Duration = Duration::from_secs(45);
/// `--version` asks no tool, and comes after a `usage` that may have taken long.
const VERSION_LIMIT: Duration = Duration::from_secs(5);
const KEPT_FOR: Duration = Duration::from_secs(5 * 60);
/// The least time between two runs, also when a refresh is asked for or a run failed.
const REFRESH_GAP: Duration = Duration::from_secs(30);
/// The first `mthop` with `usage --json`.
const USAGE_SINCE: (u32, u32) = (0, 2);
const MAX_ENTRIES: usize = 256;
const MAX_ACCOUNT_BYTES: usize = 64;
const MAX_TEXT_BYTES: usize = 200;

#[derive(Default)]
struct State {
    last: Option<Kept>,
    /// The run going on, which gives its answer to all who wait.
    running: Option<watch::Receiver<Option<MthopQuota>>>,
    /// The accounts of the last answer that listed any.
    accounts: Vec<String>,
}

/// An answer and when it came.
struct Kept {
    at: Instant,
    /// Unlike `at`, also counts the time the machine was asleep.
    wall: SystemTime,
    quota: MthopQuota,
}

impl Kept {
    /// A wall clock set back to before the answer tells nothing, so the answer counts as old.
    fn age(&self) -> Duration {
        self.wall
            .elapsed()
            .map_or(Duration::MAX, |wall| wall.max(self.at.elapsed()))
    }
}

struct Inner {
    db_path: Option<PathBuf>,
    redactor: Arc<Redactor>,
    runner: MthopRunner,
    state: Mutex<State>,
}

pub(crate) struct MthopQuotaReader {
    inner: Arc<Inner>,
    gap: Duration,
}

impl std::fmt::Debug for MthopQuotaReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MthopQuotaReader").finish_non_exhaustive()
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn ask(&self) -> MthopQuota {
        // The same bus folder as `resume`, so the same accounts.
        let Some(home) = self
            .db_path
            .as_ref()
            .filter(|path| path.file_name().is_some_and(|name| name == "bus.db"))
            .and_then(|path| path.parent())
        else {
            return failed("no mthop bus is configured");
        };
        let program = match self.runner.find().await {
            Ok(program) => program,
            Err(RunError::NotInstalled) => return MthopQuota::NotInstalled,
            Err(err) => return failed(&err.to_string()),
        };
        let usage = self
            .runner
            .read_only(&program, &["usage", "--json"], home)
            .await;
        let output = match usage {
            Ok(output) => output,
            Err(err) => return failed(&err.to_string()),
        };
        if let Some(read) = self.parse(&output) {
            return read;
        }
        let args = ["--version"];
        let version = self.runner.read_only(&program, &args, home);
        let version = tokio::time::timeout(VERSION_LIMIT, version)
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|output| output.status.success())
            .and_then(|output| major_minor(&output.stdout));
        match version {
            Some(version) if version < USAGE_SINCE => MthopQuota::TooOld,
            _ => failed("mthop did not report the usage"),
        }
    }

    /// `None` when `mthop` printed no list.
    fn parse(&self, output: &Output) -> Option<MthopQuota> {
        // 1 is `mthop` saying no account could be read; it prints the list all the same.
        let code = output.status.code();
        if !matches!(code, Some(0 | 1)) {
            return None;
        }
        if output.stdout_cut() {
            return Some(failed("mthop's usage reply is too large"));
        }
        let listed = serde_json::from_slice::<Vec<Value>>(&output.stdout).ok()?;
        let entries: Vec<_> = listed
            .iter()
            .filter_map(|raw| self.entry(raw))
            .take(MAX_ENTRIES)
            .collect();
        // With nothing listed, 1 is the accounts themselves not being read.
        if entries.is_empty() && code == Some(1) {
            return Some(failed("mthop could not read the accounts"));
        }
        let read_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|now| u64::try_from(now.as_millis()).ok())
            .unwrap_or_default();
        Some(MthopQuota::Read {
            read_at_ms,
            entries,
        })
    }

    /// Read field by field: one that is missing, of another type or out of range is unknown, and
    /// what `mthop` may add is ignored. `None` without an account name, which says nothing.
    fn entry(&self, raw: &Value) -> Option<MthopQuotaEntry> {
        let clean = |text: &str| {
            self.redactor
                .redact_and_sanitize(text, true, MAX_TEXT_BYTES)
        };
        let text = |key: &str| raw.get(key).and_then(Value::as_str);
        let name = text("account")?;
        let account = clean(name);
        if account.is_empty() {
            return None;
        }
        let window =
            raw.get("window")
                .filter(|window| !window.is_null())
                .map(|window| match window.as_str() {
                    Some("5h") => MthopQuotaWindow::FiveHours,
                    Some("week") => MthopQuotaWindow::Week,
                    _ => MthopQuotaWindow::Other,
                });
        Some(MthopQuotaEntry {
            selectable: account == name && is_account_name(&account),
            account,
            tool: clean(text("tool").unwrap_or_default()),
            group: clean(text("group").unwrap_or_default()),
            window,
            percent_left: raw
                .get("percent_left")
                .and_then(Value::as_f64)
                // A percent of no limit would say nothing.
                .filter(|left| window.is_some() && (0.0..=100.0).contains(left))
                // In range, so the cast only drops the fraction.
                .map(|left| left.round() as u8),
            resets_at_ms: raw.get("resets_at").and_then(Value::as_u64),
            resets: clean(text("resets").unwrap_or_default()),
            error: text("error").map(clean),
        })
    }

    fn keep(&self, quota: &MthopQuota) {
        let mut state = self.state();
        match quota {
            MthopQuota::Read { entries, .. } => {
                state.accounts = entries
                    .iter()
                    .filter(|entry| entry.selectable)
                    .map(|entry| entry.account.clone())
                    .collect();
            }
            MthopQuota::NotInstalled | MthopQuota::TooOld => state.accounts.clear(),
            // Says nothing about which accounts there are.
            MthopQuota::Failed(_) => {}
        }
        state.last = Some(Kept {
            at: Instant::now(),
            wall: SystemTime::now(),
            quota: quota.clone(),
        });
        state.running = None;
    }
}

impl MthopQuotaReader {
    pub(crate) fn new(db_path: Option<PathBuf>, redactor: Arc<Redactor>) -> Self {
        Self::with_runner(
            db_path,
            redactor,
            MthopRunner::new().with_command_limit(USAGE_LIMIT),
        )
    }

    fn with_runner(db_path: Option<PathBuf>, redactor: Arc<Redactor>, runner: MthopRunner) -> Self {
        Self {
            inner: Arc::new(Inner {
                db_path,
                redactor,
                runner,
                state: Mutex::default(),
            }),
            gap: REFRESH_GAP,
        }
    }

    /// Whether `mthop` reported `account` and it can be given back to it.
    pub(crate) fn accepts(&self, account: &str) -> bool {
        is_account_name(account) && self.inner.state().accounts.iter().any(|a| a == account)
    }

    /// The kept answer, or that of the run going on, or of a new one.
    pub(crate) async fn read(&self, refresh: bool) -> MthopQuota {
        let mut answer = {
            let mut state = self.inner.state();
            // A closed channel is a run that ended without an answer.
            let running = state
                .running
                .clone()
                .filter(|run| run.has_changed().is_ok());
            if let Some(running) = running {
                running
            } else {
                if let Some(last) = &state.last {
                    let kept = match last.quota {
                        MthopQuota::Read { .. } if !refresh => KEPT_FOR,
                        _ => self.gap,
                    };
                    if last.age() < kept {
                        return last.quota.clone();
                    }
                }
                let (send, receive) = watch::channel(None);
                state.running = Some(receive.clone());
                let inner = Arc::clone(&self.inner);
                // A task of its own: a client that leaves does not stop what others wait for.
                tokio::spawn(async move {
                    let quota = inner.ask().await;
                    inner.keep(&quota);
                    let _ = send.send(Some(quota));
                });
                receive
            }
        };
        match answer.wait_for(Option::is_some).await {
            Ok(quota) => quota.clone(),
            Err(_) => None,
        }
        .unwrap_or_else(|| failed("reading the usage stopped"))
    }
}

/// Of `mthop --version`, a plain semver.
fn major_minor(stdout: &[u8]) -> Option<(u32, u32)> {
    let mut parts = std::str::from_utf8(stdout).ok()?.trim().split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// A name that cannot be read as an option or as anything but itself.
fn is_account_name(name: &str) -> bool {
    name.len() <= MAX_ACCOUNT_BYTES
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn failed(reason: &str) -> MthopQuota {
    MthopQuota::Failed(reason.to_owned())
}

/// The fake shell and `mthop` are scripts in a temporary folder, so the real ones are out of reach.
#[cfg(all(test, unix))]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::io::Write as _;
    use std::path::Path;
    use std::process::{Command, Stdio};

    use super::*;
    use crate::mthop_command::Limit;

    struct Sandbox(PathBuf);

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Written by a child, so no thread of this process ever holds it open for writing while
    /// another forks.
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
    async fn one_run_answers_all_and_unknowns_stay_unknown() -> Result<(), Box<dyn Error>> {
        let root = fs::canonicalize(std::env::temp_dir())?
            .join(format!("termoth-quota-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let sandbox = Sandbox(root);
        let root = &sandbox.0;
        let shell = root.join("shell");
        script(
            &shell,
            &format!(
                "printf '__TERMOTH_PATH__%s__TERMOTH_PATH__' '{}'",
                root.display()
            ),
        )?;
        let runs = root.join("runs");
        script(
            &root.join("mthop"),
            &format!(
                r#"echo "$*" >> '{}'
echo '[{{"account":"one","tool":"claude","group":"","window":"5h","percent_left":40,"resets":"4pm","resets_at":9,"read_at":1,"error":null,"new":true}},
{{"account":"--two","tool":"claude","group":"","window":null,"percent_left":null,"resets":"","resets_at":null,"read_at":1,"error":"no usage"}},
{{"account":"odd","tool":"claude","group":null,"window":"month","percent_left":5,"resets":null,"resets_at":-62135596800000,"error":null}},
{{"account":"part","tool":"claude","group":"","window":"week","percent_left":"5","resets":"","resets_at":1.5,"error":null}},
{{"account":null,"tool":"claude","window":"5h","percent_left":5}}]'
exit 1"#,
                runs.display()
            ),
        )?;
        let mut reader = MthopQuotaReader::with_runner(
            Some(root.join("bus.db")),
            Arc::new(Redactor::new()?),
            MthopRunner::with_shell(shell, Vec::new(), Limit::After(Duration::from_secs(30))),
        );

        assert!(!reader.accepts("one"));
        let (first, second) = tokio::join!(reader.read(false), reader.read(false));
        assert_eq!(first, second);
        assert_eq!(reader.read(false).await, first);
        assert_eq!(reader.read(true).await, first);
        assert_eq!(fs::read_to_string(&runs)?, "usage --json\n");
        let MthopQuota::Read { entries, .. } = first else {
            return Err("not read".into());
        };
        let seen: Vec<_> = entries
            .iter()
            .map(|e| {
                (
                    e.selectable,
                    e.window,
                    e.percent_left,
                    e.resets_at_ms,
                    e.error.is_some(),
                )
            })
            .collect();
        let (five, week, other) = (
            Some(MthopQuotaWindow::FiveHours),
            Some(MthopQuotaWindow::Week),
            Some(MthopQuotaWindow::Other),
        );
        assert_eq!(
            seen,
            [
                (true, five, Some(40), Some(9), false),
                (false, None, None, None, true),
                (true, other, Some(5), None, false),
                (true, week, None, None, false),
            ]
        );
        assert!(reader.accepts("one"));
        assert!(!reader.accepts("--two"));
        assert!(!reader.accepts("three"));

        reader.gap = Duration::ZERO;
        reader.read(true).await;
        assert_eq!(fs::read_to_string(&runs)?, "usage --json\nusage --json\n");

        script(&root.join("mthop"), "echo '[]'; exit 1")?;
        assert_eq!(
            reader.read(true).await,
            failed("mthop could not read the accounts")
        );
        assert!(reader.accepts("one"));

        script(
            &root.join("mthop"),
            r#"[ "$1" = --version ] && echo 0.1.7 && exit 0; exit 1"#,
        )?;
        assert_eq!(reader.read(true).await, MthopQuota::TooOld);
        assert!(!reader.accepts("one"));
        Ok(())
    }
}
