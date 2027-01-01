//! What the windows of Termoth share to notify as one: each is a process of its own.
//!
//! All of it lives in a folder beside the saved layout and rests on file locks, which the system
//! drops when a process ends, however it ends. Where a file fails, a window decides alone.
//!
//! - `turn` is locked while a window decides what to send, and holds the [`Ledger`].
//! - `front` is held, shared, by every window that is in front.
//! - a file per notification is held by the window that sent it, while its wait goes on.
//! - `choice` is the setting. Only the person's change writes it, so that no window puts back
//!   what another turned off.

use std::collections::HashMap;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::PathBuf;

use crate::notify::{Judge, Ledger};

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
}

impl SharedWindows {
    #[must_use]
    pub fn new(dir: Option<PathBuf>) -> Self {
        let dir = dir.filter(|dir| {
            let mut builder = DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(dir).is_ok()
        });
        Self {
            dir,
            ..Self::default()
        }
    }

    fn open(&self, name: &str) -> Option<File> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(self.dir.as_ref()?.join(name)).ok()
    }

    /// The setting, as the latest window to change it left it. Off until then.
    pub fn on(&mut self) -> bool {
        let read = self
            .dir
            .as_ref()
            .map(|dir| fs::read_to_string(dir.join("choice")));
        match read {
            Some(Ok(choice)) => self.on = choice == "on",
            Some(Err(err)) if err.kind() == io::ErrorKind::NotFound => self.on = false,
            Some(Err(_)) | None => {}
        }
        self.on
    }

    pub fn choose(&mut self, on: bool) {
        self.on = on;
        // Not while another window decides what to send.
        let turn = self.open("turn").filter(|file| file.lock().is_ok());
        if let Some(dir) = &self.dir {
            let value = if on { "on" } else { "off" };
            // Renamed into place, as other windows read it at any time.
            let next = dir.join("choice.new");
            let saved =
                fs::write(&next, value).and_then(|()| fs::rename(&next, dir.join("choice")));
            if let Err(err) = saved {
                tracing::warn!(kind = ?err.kind(), "could not save the notification setting");
            }
        }
        drop(turn);
    }

    /// Says whether this window is in front, for the others to see.
    pub fn set_front(&mut self, active: bool) {
        self.active = active;
        if !active {
            self.front = None;
        } else if self.front.is_none() {
            // Another window holds it alone only for the instant it takes to look.
            self.front = self.open("front").filter(|file| file.lock_shared().is_ok());
        }
    }

    fn any_in_front(&self) -> bool {
        self.active
            || self
                .open("front")
                .is_some_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
    }

    /// One decision, alone among the windows from its first question until it is dropped.
    pub fn turn(&mut self) -> Turn<'_> {
        Turn {
            windows: self,
            file: None,
        }
    }
}

#[derive(Debug)]
pub struct Turn<'a> {
    windows: &'a mut SharedWindows,
    file: Option<File>,
}

impl Turn<'_> {
    /// Nothing is read or locked for a decision that asks nothing, as most do.
    fn enter(&mut self) {
        if self.file.is_some() {
            return;
        }
        let Some(mut file) = self.windows.open("turn").filter(|file| file.lock().is_ok()) else {
            return;
        };
        let mut text = String::new();
        if file.read_to_string(&mut text).is_ok() {
            self.windows.ledger = serde_json::from_str(&text).unwrap_or_default();
        }
        self.file = Some(file);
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
        let Some(file) = &mut self.file else {
            return;
        };
        let written = serde_json::to_vec(&self.windows.ledger)
            .map_err(io::Error::other)
            .and_then(|text| {
                file.set_len(0)?;
                file.rewind()?;
                file.write_all(&text)
            });
        if let Err(err) = written {
            tracing::warn!(kind = ?err.kind(), "could not note what was notified");
        }
    }
}
