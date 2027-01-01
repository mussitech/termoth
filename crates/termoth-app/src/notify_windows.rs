//! What the windows of Termoth share to notify as one: each is a process of its own.
//!
//! All of it lives in a folder beside the saved layout and rests on file locks, which the system
//! drops when a process ends, however it ends. Where a file or a lock fails, a window decides
//! alone: a notice may then be sent twice, and is never lost.
//!
//! The files that are locked hold nothing and cannot be opened to be read, and no lock is waited
//! for without a limit.
//!
//! - `turn` is locked while a window decides what to send.
//! - `front` is held, shared, by every window that is in front.
//! - a file per notification is held by the window that sent it or saw its wait, while it goes on.
//! - `sent` is the [`Ledger`].
//! - `choice` is the setting. Only the person's change writes it, so that no window puts back
//!   what another turned off.

use std::collections::HashMap;
use std::fs::{self, File, TryLockError};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use crate::notify::{Judge, Ledger};
use crate::state_persist::{
    StatePersistError, ensure_private_dir, open_lock_file, read_state_file_if_present,
    write_private_file,
};

/// Longest the screen waits for a lock, which a window holds for an instant.
const LOCK_LIMIT: Duration = Duration::from_millis(50);

/// `false` when the lock is not to be had within [`LOCK_LIMIT`].
fn lock_within(attempt: impl Fn() -> Result<(), TryLockError>) -> bool {
    let deadline = Instant::now() + LOCK_LIMIT;
    loop {
        match attempt() {
            Ok(()) => return true,
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return false,
        }
    }
}

#[derive(Debug, Default)]
pub struct SharedWindows {
    dir: Option<PathBuf>,
    /// This window is in front.
    active: bool,
    front: Option<File>,
    claims: HashMap<String, File>,
    ledger: Ledger,
    /// The setting as this window last knew it, for when the file cannot say.
    on: bool,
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
        open_lock_file(&self.dir.as_ref()?.join(name)).ok()
    }

    /// `None` when the file cannot say.
    fn saved(&self) -> Option<bool> {
        let path = self.dir.as_ref()?.join("choice");
        let read = read_state_file_if_present(&path).ok()?;
        Some(read.is_some_and(|choice| choice.trim_ascii() == b"on"))
    }

    /// The setting, as the latest window to change it left it. Off until then.
    pub fn on(&mut self) -> bool {
        let saved = self.saved();
        if self.unsaved != Some(saved) {
            self.unsaved = None;
            self.on = saved.unwrap_or(self.on);
        }
        self.on
    }

    /// Whether the setting of this window is one that could not be saved.
    #[must_use]
    pub fn unsaved(&self) -> bool {
        self.unsaved.is_some()
    }

    pub fn choose(&mut self, on: bool) {
        self.on = on;
        // Not while another window decides what to send.
        let turn = self
            .open("turn")
            .filter(|file| lock_within(|| file.try_lock()));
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
        if !active {
            self.front = None;
        } else if self.front.is_none() {
            // Another window holds it alone only for the instant it takes to look.
            self.front = self
                .open("front")
                .filter(|file| lock_within(|| file.try_lock_shared()));
        }
    }

    fn any_in_front(&self) -> bool {
        // Windows in front share it; one held by a single holder says nothing.
        self.active
            || self.open("front").is_some_and(|file| {
                matches!(file.try_lock(), Err(TryLockError::WouldBlock))
                    && file.try_lock_shared().is_ok()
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
    /// Nothing is read or locked for a decision that asks nothing, as most do. The lock is tried
    /// once: without it this window decides alone.
    fn enter(&mut self) {
        if self.read.is_some() {
            return;
        }
        self.lock = self
            .windows
            .open("turn")
            .filter(|file| lock_within(|| file.try_lock()));
        if let Some(dir) = &self.windows.dir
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
        self.windows.on() && !self.windows.any_in_front()
    }

    fn claim(&mut self, tag: &str) -> bool {
        self.enter();
        if self.windows.claims.contains_key(tag) {
            return true;
        }
        let Some(file) = self.windows.open(tag) else {
            return true;
        };
        match file.try_lock() {
            Ok(()) => {
                self.windows.claims.insert(tag.to_owned(), file);
                true
            }
            Err(TryLockError::WouldBlock) => false,
            Err(TryLockError::Error(_)) => true,
        }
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
            .and_then(|text| write_private_file(&dir.join("sent"), &text));
        if let Err(err) = written {
            tracing::warn!(kind = err.kind(), "could not note what was notified");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_held_by_someone_else_never_silences_a_notice_nor_blocks()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("termoth-notify-{}", std::process::id()));
        let mut windows = SharedWindows::new(Some(dir.clone()));
        windows.choose(true);
        let turn_held = open_lock_file(&dir.join("turn"))?;
        turn_held.lock()?;
        let front_held = open_lock_file(&dir.join("front"))?;
        front_held.lock()?;
        // Who may only read cannot open them, and so cannot lock them.
        #[cfg(unix)]
        for name in ["turn", "front"] {
            assert!(File::open(dir.join(name)).is_err(), "{name}");
        }

        windows.set_front(true);
        windows.set_front(false);
        let mut turn = windows.turn();
        assert!(turn.may_send());
        assert!(turn.claim("termoth.wait.1.1"));
        drop(turn);
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }
}
