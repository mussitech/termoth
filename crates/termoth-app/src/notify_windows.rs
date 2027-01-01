//! What the windows of Termoth share to notify as one: each is a process of its own.
//!
//! All of it lives in a folder beside the saved layout. Where a file or a lock fails, a window
//! decides alone: a notice may then be sent twice, and is never lost.
//!
//! The files that are locked hold nothing and who may only read cannot open them (Unix) or keeps
//! them from being locked at all (Windows). A program that may change modes but not write can
//! still lock one on Unix, so a busy lock alone silences nothing. Every lock is exclusive, as a
//! network disk takes no other on a file that is only written, and none is waited for without a
//! limit.
//!
//! - `turn` is locked while a window decides what to send.
//! - `front` holds when the window in front last said so, and which process that is.
//! - a file per notification is locked by the window that sent it or saw its wait, while it goes
//!   on, and `by.` with its name holds the process of that window.
//! - `sent` is the [`Ledger`].
//! - `choice` is the setting and when it was made. Only the person's change writes it, so that no
//!   window puts back what another turned off.

use std::collections::HashMap;
use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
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

/// Longest a decision waits for `turn`, and then for all its other locks together. A window holds
/// one for an instant.
const LOCK_LIMIT: Duration = Duration::from_millis(50);

/// Longest, in seconds, the word of the window in front is believed.
const FRONT_KEPT_S: u64 = 5;

fn unix_now_s() -> u64 {
    unix_now_ms() / 1000
}

/// Locks `file`, trying a busy one again until `deadline`. `Some(false)` while someone holds it, and
/// `None` when the lock cannot work here, so that this window decides alone.
fn take(file: &File, deadline: Instant) -> Option<bool> {
    loop {
        match file.try_lock() {
            Ok(()) => return Some(true),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(TryLockError::WouldBlock) => return Some(false),
            Err(TryLockError::Error(err)) => {
                cannot_lock(err.kind());
                return None;
            }
        }
    }
}

/// Said once, as it would repeat at every decision.
fn cannot_lock(kind: impl std::fmt::Debug) {
    static SAID: Once = Once::new();
    SAID.call_once(|| tracing::warn!(?kind, "could not lock a file of the notifications"));
}

fn holder_path(dir: &Path, tag: &str) -> PathBuf {
    dir.join(format!("by.{tag}"))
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
    /// This window is in front.
    active: bool,
    claims: HashMap<String, File>,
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
        let mut windows = Self {
            dir,
            ..Self::default()
        };
        windows.remove_left_claims();
        windows
    }

    /// The files of windows that ended without removing them: nobody holds them.
    fn remove_left_claims(&mut self) {
        let mut turn = self.turn();
        turn.enter();
        // Only alone, as another window may be about to lock one.
        let (Some(_), Some(dir)) = (&turn.lock, &turn.windows.dir) else {
            return;
        };
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("termoth.")
                && open_lock_file(&entry.path()).is_ok_and(|file| file.try_lock().is_ok())
            {
                // One left behind holds nothing.
                let _ = fs::remove_file(entry.path());
                let _ = fs::remove_file(holder_path(dir, &entry.file_name().to_string_lossy()));
            }
        }
    }

    /// Only through a folder that is the person's alone.
    fn open(&self, name: &str) -> Option<File> {
        let dir = self.dir.as_ref()?;
        ensure_private_dir(dir)
            .and_then(|()| open_lock_file(&dir.join(name)))
            .map_err(|err| cannot_lock(err.kind()))
            .ok()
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
    /// person chose. A change that could not be saved is tried again here, unless another window
    /// saved a newer one.
    pub fn on(&mut self) -> bool {
        let saved = self.saved();
        self.unreadable = saved.is_none();
        match self.unsaved {
            Some(mine) if !matches!(saved, Some(Some((_, at))) if at > mine.1) => {
                if self.save(mine).is_ok() {
                    self.unsaved = None;
                    self.unreadable = false;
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
        let turn = self
            .open("turn")
            .filter(|file| take(file, Instant::now() + LOCK_LIMIT) == Some(true));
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
            let word = format!("{now} {}\n", std::process::id());
            // One that is not written grows old, and the others then send.
            if let Err(err) = write_private_cache_file(&dir.join("front"), word.as_bytes()) {
                tracing::debug!(kind = err.kind(), "could not say this window is in front");
            }
        }
    }

    /// Takes back what this process said, and not what another window has said since.
    fn clear_front(&self) {
        if let Some(dir) = &self.dir
            && self
                .front_word()
                .is_some_and(|(_, pid)| pid == std::process::id())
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
    /// sent.
    fn any_in_front(&self, now: u64) -> bool {
        self.active
            || self
                .front_word()
                .is_some_and(|(at, _)| now.checked_sub(at).is_some_and(|age| age <= FRONT_KEPT_S))
    }

    /// Whether the process that noted its claim of `tag` still runs.
    fn holder_runs(&self, tag: &str) -> bool {
        self.dir
            .as_ref()
            .and_then(|dir| read_state_file_if_present(&holder_path(dir, tag)).ok()?)
            .and_then(|text| str::from_utf8(&text).ok()?.parse().ok())
            .is_some_and(process_exists)
    }

    /// One decision, alone among the windows from its first question until it is dropped.
    pub fn turn(&mut self) -> Turn<'_> {
        Turn {
            windows: self,
            read: None,
            lock: None,
            deadline: Instant::now(),
        }
    }
}

#[derive(Debug)]
pub struct Turn<'a> {
    windows: &'a mut SharedWindows,
    /// The ledger as this turn found it, once it has entered.
    read: Option<Ledger>,
    lock: Option<File>,
    /// Until when the locks other than `turn` are tried again.
    deadline: Instant,
}

impl Turn<'_> {
    /// Nothing is read or locked for a decision that asks nothing, as most do. Without the lock
    /// this window decides alone.
    fn enter(&mut self) {
        if self.read.is_some() {
            return;
        }
        self.lock = self
            .windows
            .open("turn")
            .filter(|file| take(file, Instant::now() + LOCK_LIMIT) == Some(true));
        // Set after `turn`, so that one that could not be had does not use up the time.
        self.deadline = Instant::now() + LOCK_LIMIT;
        if !self.windows.unwritten
            && let Some(dir) = &self.windows.dir
            && let Ok(Some(text)) = read_state_file_if_present(&dir.join("sent"))
        {
            self.windows.ledger = serde_json::from_slice(&text).unwrap_or_default();
        }
        self.read = Some(self.windows.ledger.clone());
    }
}

impl Judge for Turn<'_> {
    fn may_send(&mut self) -> bool {
        self.enter();
        self.windows.on() && !self.windows.any_in_front(unix_now_s())
    }

    fn claim(&mut self, tag: &str) -> bool {
        self.enter();
        if self.windows.claims.contains_key(tag) {
            return true;
        }
        let Some(mut file) = self.windows.open(tag) else {
            return true;
        };
        let mut taken = take(&file, self.deadline);
        if taken == Some(false)
            && !self.windows.holder_runs(tag)
            && let Some(dir) = &self.windows.dir
        {
            // No window has it: a program that only reads can lock the file one left behind.
            let _ = fs::remove_file(dir.join(tag));
            let Some(new) = self.windows.open(tag) else {
                return true;
            };
            file = new;
            taken = take(&file, self.deadline);
        }
        if taken == Some(true) {
            if let Some(dir) = &self.windows.dir {
                let pid = std::process::id().to_string();
                // Without it another window may take the claim, and tell the wait again.
                if let Err(err) = write_private_cache_file(&holder_path(dir, tag), pid.as_bytes()) {
                    tracing::debug!(kind = err.kind(), "could not note who holds a claim");
                }
            }
            self.windows.claims.insert(tag.to_owned(), file);
        }
        taken != Some(false)
    }

    fn release(&mut self, tag: &str) {
        if !self.windows.claims.contains_key(tag) {
            return;
        }
        self.enter();
        if self.windows.claims.remove(tag).is_some()
            && let Some(dir) = &self.windows.dir
        {
            // A file left behind holds nothing.
            let _ = fs::remove_file(dir.join(tag));
            let _ = fs::remove_file(holder_path(dir, tag));
        }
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

    #[test]
    fn only_a_fresh_word_and_a_claim_of_a_running_window_silence()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("termoth-notify-{}", std::process::id()));
        let mut first = SharedWindows::new(Some(dir.clone()));
        let mut second = SharedWindows::new(Some(dir.clone()));
        first.choose(true);
        let turn_held = open_lock_file(&dir.join("turn"))?;
        turn_held.lock()?;

        first.set_front(true);
        first.mark_front(1_000);
        assert!(second.any_in_front(1_000 + FRONT_KEPT_S));
        // Old, and from the future.
        assert!(!second.any_in_front(1_001 + FRONT_KEPT_S));
        assert!(!second.any_in_front(999));
        write_private_file(&dir.join("front"), b"?\n")?;
        assert!(!second.any_in_front(1_000));
        first.mark_front(1_000);
        first.set_front(false);
        assert!(!second.any_in_front(1_000));

        let mut turn = first.turn();
        assert!(turn.may_send());
        assert!(turn.claim("termoth.wait.1.1"));
        drop(turn);
        assert!(!second.turn().claim("termoth.wait.1.1"));
        // Locked with no window noted, as by a program that only reads.
        #[cfg(unix)]
        {
            let held = open_lock_file(&dir.join("termoth.wait.1.2"))?;
            held.lock()?;
            assert!(second.turn().claim("termoth.wait.1.2"));
        }

        // A value that is not understood: the last one known, and On with none.
        first.choose(false);
        write_private_file(&dir.join("choice"), b"?\n")?;
        assert!(!first.on());
        assert!(SharedWindows::new(Some(dir.clone())).on());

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
