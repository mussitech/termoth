//! What the windows of Termoth share to notify as one: each is a process of its own.
//!
//! All of it lives in a folder beside the saved layout and rests on file locks, which the system
//! drops when a process ends, however it ends. Where a file or a lock fails, a window decides
//! alone: a notice may then be sent twice, and is never lost.
//!
//! The files that are locked hold nothing and who may only read cannot open them (Unix) or keeps
//! them from being locked at all (Windows). Every lock is exclusive, as a network disk takes no
//! other on a file that is only written, and none is waited for without a limit.
//!
//! - `turn` is locked while a window decides what to send.
//! - `front` is held by the window in front.
//! - a file per notification is held by the window that sent it or saw its wait, while it goes on.
//! - `sent` is the [`Ledger`].
//! - `choice` is the setting. Only the person's change writes it, so that no window puts back
//!   what another turned off.

use std::collections::HashMap;
use std::fs::{self, File, TryLockError};
use std::path::PathBuf;
use std::sync::Once;
use std::thread;
use std::time::{Duration, Instant};

use crate::notify::{Judge, Ledger};
use crate::state_persist::{
    StatePersistError, ensure_private_dir, open_lock_file, read_state_file_if_present,
    write_private_cache_file, write_private_file,
};

/// Longest a decision waits for `turn`, and then for all its other locks together. A window holds
/// one for an instant.
const LOCK_LIMIT: Duration = Duration::from_millis(50);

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

#[derive(Debug, Default)]
pub struct SharedWindows {
    dir: Option<PathBuf>,
    /// This window is in front.
    active: bool,
    front: Option<File>,
    claims: HashMap<String, File>,
    ledger: Ledger,
    /// `sent` could not be replaced, so the ledger here is newer than the file.
    unwritten: bool,
    /// The setting as this window last knew it, for when the file cannot say.
    on: Option<bool>,
    /// The file is there and could not say, when last read.
    unreadable: bool,
    /// What the file said when a change could not be saved: the change holds here until the file
    /// says something else.
    unsaved: Option<Option<bool>>,
}

impl SharedWindows {
    #[must_use]
    pub fn new(dir: Option<PathBuf>) -> Self {
        let dir = dir.filter(|dir| ensure_private_dir(dir).is_ok());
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
            }
        }
    }

    fn open(&self, name: &str) -> Option<File> {
        open_lock_file(&self.dir.as_ref()?.join(name))
            .map_err(|err| cannot_lock(err.kind()))
            .ok()
    }

    /// Off with no file, as nothing was chosen. `None` when the file is there and cannot say.
    fn saved(&self) -> Option<bool> {
        static SAID: Once = Once::new();
        let Some(dir) = &self.dir else {
            return Some(false);
        };
        let kind = match read_state_file_if_present(&dir.join("choice")) {
            Ok(None) => return Some(false),
            Ok(Some(choice)) => match choice.trim_ascii() {
                b"on" => return Some(true),
                b"off" => return Some(false),
                _ => "unknown value",
            },
            Err(err) => err.kind(),
        };
        SAID.call_once(|| tracing::warn!(kind, "could not read the notification setting"));
        None
    }

    /// The setting, as the latest window to change it left it. Off until then. While the file
    /// cannot say, the last one known here, and On with none: the file is there only once the
    /// person chose.
    pub fn on(&mut self) -> bool {
        let saved = self.saved();
        self.unreadable = saved.is_none();
        if self.unsaved != Some(saved) {
            self.unsaved = None;
            self.on = saved.or(self.on);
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
        let value: &[u8] = if on { b"on\n" } else { b"off\n" };
        let saved = self
            .dir
            .as_ref()
            .ok_or(StatePersistError::MissingStateDir)
            .and_then(|dir| write_private_file(&dir.join("choice"), value));
        self.unsaved = match saved {
            Ok(()) => None,
            Err(err) => {
                tracing::warn!(kind = err.kind(), "could not save the notification setting");
                Some(self.saved())
            }
        };
        drop(turn);
    }

    /// Says whether this window is in front, for the others to see.
    pub fn set_front(&mut self, active: bool) {
        self.active = active;
        self.take_front(Instant::now() + LOCK_LIMIT);
    }

    /// Holds `front` while this window is in front. When the last one has not let go yet, a later
    /// call takes it, so this one does not wait.
    pub fn hold_front(&mut self) {
        self.take_front(Instant::now());
    }

    fn take_front(&mut self, deadline: Instant) {
        if !self.active {
            self.front = None;
        } else if self.front.is_none() {
            self.front = self
                .open("front")
                .filter(|file| take(file, deadline) == Some(true));
        }
    }

    fn any_in_front(&self, deadline: Instant) -> bool {
        self.active
            || self
                .open("front")
                .is_some_and(|file| take(&file, deadline) == Some(false))
    }

    /// One decision, alone among the windows from its first question until it is dropped.
    pub fn turn(&mut self) -> Turn<'_> {
        Turn {
            windows: self,
            read: None,
            lock: None,
            deadline: Instant::now(),
            front: None,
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
    /// Whether a window is in front, looked at once.
    front: Option<bool>,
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

    /// A busy lock is tried again even with `turn`, as a window that could not have it may be
    /// looking.
    fn someone_in_front(&mut self) -> bool {
        *self
            .front
            .get_or_insert_with(|| self.windows.any_in_front(self.deadline))
    }
}

impl Judge for Turn<'_> {
    fn may_send(&mut self) -> bool {
        self.enter();
        self.windows.on() && !self.someone_in_front()
    }

    fn claim(&mut self, tag: &str) -> bool {
        self.enter();
        // Looked at first, so that a claim another window holds does not use up the time for it.
        self.someone_in_front();
        if self.windows.claims.contains_key(tag) {
            return true;
        }
        let Some(file) = self.windows.open(tag) else {
            return true;
        };
        let taken = take(&file, self.deadline);
        if taken == Some(true) {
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
    fn the_window_in_front_is_seen_and_a_stuck_turn_silences_nobody()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("termoth-notify-{}", std::process::id()));
        let mut first = SharedWindows::new(Some(dir.clone()));
        let mut second = SharedWindows::new(Some(dir.clone()));
        first.choose(true);
        let turn_held = open_lock_file(&dir.join("turn"))?;
        turn_held.lock()?;

        first.set_front(true);
        assert!(!second.turn().may_send());
        // The second comes to the front before the first has let go, and takes over later.
        second.set_front(true);
        first.set_front(false);
        second.hold_front();
        assert!(!first.turn().may_send());
        second.set_front(false);
        let mut turn = first.turn();
        assert!(turn.may_send());
        assert!(turn.claim("termoth.wait.1.1"));
        drop(turn);

        // A value that is not understood: the last one known, and On with none.
        first.choose(false);
        write_private_file(&dir.join("choice"), b"?\n")?;
        assert!(!first.on());
        assert!(SharedWindows::new(Some(dir.clone())).on());

        // Who may only read cannot open them. Seen in the mode, as root opens anything.
        #[cfg(unix)]
        for name in ["turn", "front"] {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join(name))?.permissions().mode();
            assert_eq!(mode & 0o777, 0o200, "{name}");
        }
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }
}
