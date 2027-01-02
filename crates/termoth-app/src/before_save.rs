//! What a preference's file was when saving it failed, so a retry never writes over a choice
//! another window saved since.

use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

use crate::state_persist::read_state_file_if_present;

#[derive(Debug, Clone)]
pub struct Before {
    path: PathBuf,
    /// `None` when it could not be read, `Some(None)` when there was no file.
    held: Option<Option<Vec<u8>>>,
    /// Tells a later write apart when what it held is unknown.
    stamp: Option<Stamp>,
}

type Stamp = (bool, u64, Option<SystemTime>);

impl Before {
    pub(crate) fn of(path: PathBuf) -> Self {
        Self {
            held: read_state_file_if_present(&path).ok(),
            stamp: stamp(&path),
            path,
        }
    }

    /// Whether another save landed since. `None` while the file cannot be read: nothing may be
    /// written over it.
    pub(crate) fn replaced(&self) -> Option<bool> {
        let now = read_state_file_if_present(&self.path).ok()?;
        Some(match &self.held {
            Some(held) => now != *held,
            None => now.is_some() && stamp(&self.path) != self.stamp,
        })
    }
}

fn stamp(path: &PathBuf) -> Option<Stamp> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.is_file(), meta.len(), meta.modified().ok()))
}
