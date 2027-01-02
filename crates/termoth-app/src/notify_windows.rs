//! What the windows of Termoth share to notify as one: each is a process of its own.
//!
//! All of it lives in a folder beside the saved layout. Only what a file holds silences a notice:
//! where one cannot be read or written, or a lock cannot be had, a window decides alone, and a
//! notice may then be sent twice.
//!
//! - `turn` is locked so that two windows do not decide or write at the same instant. It holds
//!   nothing and decides nothing.
//! - `front` holds when the window in front last said so, and which process that is.
//! - `sent` is the [`Ledger`].
//! - `choice` is the setting and when it was made. Only the person's change writes it, so that no
//!   window puts back what another turned off.

use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Once;
use std::thread;
use std::time::{Duration, Instant};

use termoth_pty::process_exists;

use crate::notify::{Judge, Ledger};
use crate::state_persist::{
    StatePersistError, ensure_private_dir, open_lock_file, read_state_file_if_present,
    write_private_cache_file, write_private_file,
};
use crate::workspace_view::unix_now_ms;

/// Longest a window waits for `turn`. One holds it for an instant.
const LOCK_LIMIT: Duration = Duration::from_millis(50);

/// Longest, in seconds, the word of the window in front is believed.
const FRONT_KEPT_S: u64 = 5;

fn unix_now_s() -> u64 {
    unix_now_ms() / 1000
}

/// Locks `file`, trying a busy one again for [`LOCK_LIMIT`].
fn take(file: &File) -> bool {
    let deadline = Instant::now() + LOCK_LIMIT;
    loop {
        match file.try_lock() {
            Ok(()) => return true,
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(TryLockError::WouldBlock) => return false,
            Err(TryLockError::Error(err)) => {
                cannot_lock(err.kind());
                return false;
            }
        }
    }
}

/// Said once, as it would repeat at every decision.
fn cannot_lock(kind: impl std::fmt::Debug) {
    static SAID: Once = Once::new();
    SAID.call_once(|| tracing::warn!(?kind, "could not lock a file of the notifications"));
}

fn parse_choice(text: &[u8]) -> Option<Choice> {
    let mut words = str::from_utf8(text).ok()?.split_ascii_whitespace();
    let on = match words.next()? {
        "on" => true,
        "off" => false,
        _ => return None,
    };
    Some((on, words.next()?.parse().ok()?))
}

#[derive(Debug, Default)]
pub struct SharedWindows {
    dir: Option<PathBuf>,
    /// The process of this window.
    pid: u32,
    /// This window is in front.
    active: bool,
    ledger: Ledger,
    /// `sent` could not be replaced, so the ledger here is newer than the file.
    unwritten: bool,
    /// The setting as this window last knew it, for when the file cannot say.
    on: Option<bool>,
    /// The file is there and could not say, when last read.
    unreadable: bool,
    /// A change that could not be saved, and when it was made.
    unsaved: Option<(bool, u64)>,
}

/// The saved setting, and when it was chosen.
type Choice = (bool, u64);

impl SharedWindows {
    #[must_use]
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            pid: std::process::id(),
            ..Self::default()
        }
    }

    /// `turn`, locked until dropped. `None` when it cannot be had in time, and the window then
    /// goes on alone. Only through a folder that is the person's alone.
    fn lock_turn(&self) -> Option<File> {
        let dir = self.dir.as_ref()?;
        ensure_private_dir(dir)
            .and_then(|()| open_lock_file(&dir.join("turn")))
            .map_err(|err| cannot_lock(err.kind()))
            .ok()
            .filter(take)
    }

    /// `Some(None)` when nothing was chosen, and `None` when what was cannot be read.
    fn saved(&self) -> Option<Option<Choice>> {
        static SAID: Once = Once::new();
        let Some(dir) = &self.dir else {
            return Some(None);
        };
        let read = match ensure_private_dir(dir) {
            // One that could not be made holds no choice.
            Err(_) if fs::symlink_metadata(dir).is_err_and(|e| e.kind() == ErrorKind::NotFound) => {
                return Some(None);
            }
            checked => checked.and_then(|()| read_state_file_if_present(&dir.join("choice"))),
        };
        let kind = match read {
            Ok(None) => return Some(None),
            Ok(Some(text)) => match parse_choice(&text) {
                Some(choice) => return Some(Some(choice)),
                None => "unknown value",
            },
            Err(err) => err.kind(),
        };
        SAID.call_once(|| tracing::warn!(kind, "could not read the notification setting"));
        None
    }

    fn save(&self, (on, at): Choice) -> Result<(), StatePersistError> {
        let dir = self
            .dir
            .as_ref()
            .ok_or(StatePersistError::MissingStateDir)?;
        let value = if on { "on" } else { "off" };
        write_private_file(&dir.join("choice"), format!("{value} {at}\n").as_bytes())
    }

    /// The setting, as the latest window to change it left it. Off until then. While the file
    /// cannot say, the last one known here, and On with none: the file is there only once the
    /// person chose.
    pub fn on(&mut self) -> bool {
        // Only a retry of a save writes, so only it needs `turn`.
        let turn = self.unsaved.and_then(|_| self.lock_turn());
        self.take_up(turn.is_some())
    }

    /// [`Self::on`]. With `turn` held, a change that could not be saved is tried again, unless
    /// another window saved a later one or the file cannot be read.
    fn take_up(&mut self, held: bool) -> bool {
        let saved = self.saved();
        self.unreadable = saved.is_none();
        match (self.unsaved, saved) {
            // What cannot be read is written over only by the person.
            (Some(_), None) => {}
            (Some(mine), Some(theirs)) if theirs.is_none_or(|(_, at)| at < mine.1) => {
                if held && self.save(mine).is_ok() {
                    self.unsaved = None;
                }
            }
            _ => {
                self.unsaved = None;
                if let Some(saved) = saved {
                    self.on = Some(saved.is_some_and(|(on, _)| on));
                }
            }
        }
        self.on.unwrap_or(true)
    }

    /// Whether the saved setting could not be read.
    #[must_use]
    pub fn unreadable(&self) -> bool {
        self.unreadable
    }

    /// Whether the setting of this window is one that could not be saved.
    #[must_use]
    pub fn unsaved(&self) -> bool {
        self.unsaved.is_some()
    }

    pub fn choose(&mut self, on: bool) {
        self.on = Some(on);
        // Not while another window decides what to send.
        let turn = self.lock_turn();
        let choice = (on, unix_now_ms());
        self.unsaved = self.save(choice).err().map(|err| {
            tracing::warn!(kind = err.kind(), "could not save the notification setting");
            choice
        });
        drop(turn);
        self.hold_front();
    }

    /// Says whether this window is in front, for the others to see.
    pub fn set_front(&mut self, active: bool) {
        self.active = active;
        if active {
            self.hold_front();
        } else {
            self.clear_front();
        }
    }

    /// Says again that this window is in front, while it is and the setting is on.
    pub fn hold_front(&self) {
        self.mark_front(unix_now_s());
    }

    fn mark_front(&self, now: u64) {
        if self.active
            && self.on.unwrap_or(true)
            && let Some(dir) = &self.dir
        {
            let word = format!("{now} {}\n", self.pid);
            // Not while a window that leaves takes its word back.
            let _turn = self.lock_turn();
            // One that is not written grows old, and the others then send.
            if let Err(err) = write_private_cache_file(&dir.join("front"), word.as_bytes()) {
                tracing::debug!(kind = err.kind(), "could not say this window is in front");
            }
        }
    }

    /// Takes back what this process said, and not what another window has said since.
    fn clear_front(&self) {
        // So that no other word is written between the look and the removal.
        let _turn = self.lock_turn();
        if let Some(dir) = &self.dir
            && self.front_word().is_some_and(|(_, pid)| pid == self.pid)
        {
            // One left behind grows old.
            let _ = fs::remove_file(dir.join("front"));
        }
    }

    /// When the window in front last said so, and its process.
    fn front_word(&self) -> Option<(u64, u32)> {
        let path = self.dir.as_ref()?.join("front");
        let text = read_state_file_if_present(&path).ok()??;
        let (at, pid) = str::from_utf8(&text).ok()?.trim_ascii().split_once(' ')?;
        Some((at.parse().ok()?, pid.parse().ok()?))
    }

    /// Nothing locked says so: a program that only reads could then keep every notice from being
    /// sent. Nor is the word of a process that no longer runs believed.
    fn any_in_front(&self, now: u64) -> bool {
        self.active
            || self.front_word().is_some_and(|(at, pid)| {
                now.checked_sub(at).is_some_and(|age| age <= FRONT_KEPT_S) && process_exists(pid)
            })
    }

    /// One decision, alone among the windows from its first question until it is dropped.
    pub fn turn(&mut self) -> Turn<'_> {
        Turn {
            windows: self,
            read: None,
            lock: None,
        }
    }
}

#[derive(Debug)]
pub struct Turn<'a> {
    windows: &'a mut SharedWindows,
    /// The ledger as this turn found it, once it has entered.
    read: Option<Ledger>,
    lock: Option<File>,
}

impl Turn<'_> {
    /// Nothing is read or locked for a decision that asks nothing, as most do. Without the lock
    /// this window decides alone.
    fn enter(&mut self) {
        if self.read.is_some() {
            return;
        }
        self.lock = self.windows.lock_turn();
        if !self.windows.unwritten
            && let Some(dir) = &self.windows.dir
        {
            match read_state_file_if_present(&dir.join("sent")) {
                Ok(Some(text)) => {
                    self.windows.ledger = serde_json::from_slice(&text).unwrap_or_default();
                }
                // Nothing is believed to be told that the file does not say.
                Ok(None) | Err(_) => self.windows.ledger.forget_told(),
            }
        }
        self.read = Some(self.windows.ledger.clone());
    }
}

impl Judge for Turn<'_> {
    fn may_send(&mut self) -> bool {
        self.enter();
        self.windows.take_up(self.lock.is_some()) && !self.windows.any_in_front(unix_now_s())
    }

    fn window(&self) -> u32 {
        self.windows.pid
    }

    /// Read with `turn` held, so that no window noted anything later than this.
    fn unix_ms(&mut self) -> u64 {
        self.enter();
        unix_now_ms()
    }

    fn ledger(&mut self) -> &mut Ledger {
        self.enter();
        &mut self.windows.ledger
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let (Some(read), Some(dir)) = (&self.read, &self.windows.dir) else {
            return;
        };
        if *read == self.windows.ledger {
            return;
        }
        let written = serde_json::to_vec(&self.windows.ledger)
            .map_err(StatePersistError::from)
            .and_then(|text| write_private_cache_file(&dir.join("sent"), &text));
        self.windows.unwritten = written.is_err();
        if let Err(err) = written {
            tracing::warn!(kind = err.kind(), "could not note what was notified");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::{Notifier, waits};
    use termoth_protocol::PaneId;

    /// Whether `windows` takes the wait as told by another.
    fn told(windows: &mut SharedWindows, began: u64, now: u64) -> bool {
        let pid = windows.pid;
        windows
            .turn()
            .ledger()
            .told_by_other("wait", Some(began), now, pid)
    }

    /// How many notices `windows` shows for a wait that began then.
    fn tells(windows: &mut SharedWindows, began: u64) -> usize {
        let open = waits(&[], &[(PaneId(1), Some(began))], |_| (None, String::new()));
        Notifier::default()
            .update(Instant::now(), 7, 1, &open, &mut windows.turn())
            .len()
    }

    #[test]
    fn only_what_is_fresh_and_readable_silences() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("termoth-notify-{}", std::process::id()));
        let mut first = SharedWindows::new(Some(dir.clone()));
        let mut second = SharedWindows::new(Some(dir.clone()));
        second.pid = first.pid.wrapping_add(1);
        first.choose(true);

        first.set_front(true);
        first.mark_front(1_000);
        // Only the word of the window that leaves is taken back.
        second.set_front(false);
        assert!(second.any_in_front(1_000 + FRONT_KEPT_S));
        // Old, and from the future.
        assert!(!second.any_in_front(1_001 + FRONT_KEPT_S));
        assert!(!second.any_in_front(999));
        // Not understood, and of a process that does not run.
        write_private_file(&dir.join("front"), b"?\n")?;
        assert!(!second.any_in_front(1_000));
        write_private_file(
            &dir.join("front"),
            format!("1000 {}\n", u32::MAX).as_bytes(),
        )?;
        assert!(!second.any_in_front(1_000));
        first.mark_front(1_000);
        first.set_front(false);
        assert!(!second.any_in_front(1_000));

        // A busy `turn` decides nothing.
        let turn_held = open_lock_file(&dir.join("turn"))?;
        turn_held.lock()?;
        assert!(second.turn().may_send());
        assert_eq!(tells(&mut first, 1), 1);
        assert_eq!(tells(&mut second, 1), 0);
        // Another wait of the same terminal.
        assert_eq!(tells(&mut second, 2), 1);
        drop(turn_held);

        let pid = first.pid;
        first.turn().ledger().note("wait", Some(5), 20_000, pid);
        assert!(told(&mut second, 5, 30_000));
        // Its own, old, from the future and of another wait.
        assert!(!told(&mut first, 5, 20_000));
        assert!(!told(&mut second, 5, 30_001));
        assert!(!told(&mut second, 5, 19_999));
        assert!(!told(&mut second, 6, 20_000));
        write_private_file(&dir.join("sent"), b"?")?;
        assert!(!told(&mut second, 5, 20_000));

        // A value that is not understood: the last one known, and On with none. A change that
        // could not be saved does not write over it.
        first.choose(false);
        write_private_file(&dir.join("choice"), b"?\n")?;
        assert!(!first.on());
        assert!(SharedWindows::new(Some(dir.clone())).on());
        first.unsaved = Some((false, 1));
        assert!(!first.on() && first.unsaved());
        assert_eq!(fs::read(dir.join("choice"))?, b"?\n");

        // Who may only read cannot open it. Seen in the mode, as root opens anything.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join("turn"))?.permissions().mode();
            assert_eq!(mode & 0o777, 0o200);
        }
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }
}
