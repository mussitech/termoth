//! Exclusive ownership of an endpoint or database through an advisory lock on a dedicated file.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use crate::DaemonError;

/// Held lock file. The kernel also releases it when the process dies. The file is never unlinked,
/// because that would let two processes lock different files.
#[derive(Debug)]
pub(crate) struct LockFile(File);

impl Drop for LockFile {
    fn drop(&mut self) {
        // Explicit so a PTY child between `fork` and `exec` cannot keep the lock held.
        let _ = self.0.unlock();
    }
}

impl LockFile {
    /// Locks `path`, creating it owner-only if absent. Returns `None` while another holder has
    /// it. The caller must have checked the parent directory.
    pub(crate) fn try_acquire(path: &Path) -> Result<Option<Self>, DaemonError> {
        match fs::symlink_metadata(path) {
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(unsafe_lock(path, "lock path is not a regular file"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(DaemonError::Io(err)),
        }

        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options
                .mode(0o600)
                .custom_flags(crate::sys::UNIX_OPEN_NOFOLLOW_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            const FILE_SHARE_READ_WRITE: u32 = 0x0000_0003;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            // Without delete sharing the path keeps naming this file while it is open.
            options
                .share_mode(FILE_SHARE_READ_WRITE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options.open(path)?;
        verify_opened(path, &file)?;

        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(err)) => return Err(DaemonError::Io(err)),
        }
        let lock = Self(file);
        verify_still_named(path, &lock.0)?;
        Ok(Some(lock))
    }
}

fn unsafe_lock(path: &Path, reason: &'static str) -> DaemonError {
    DaemonError::UnsafeLockFile {
        path: PathBuf::from(path),
        reason,
    }
}

#[cfg(unix)]
fn verify_opened(path: &Path, file: &File) -> Result<(), DaemonError> {
    use std::os::unix::fs::MetadataExt as _;

    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(unsafe_lock(path, "lock path is not a regular file"));
    }
    if meta.uid() != crate::sys::effective_uid() {
        return Err(unsafe_lock(path, "lock file is owned by another user"));
    }
    if meta.nlink() != 1 {
        return Err(unsafe_lock(
            path,
            "lock file has unexpected hard-link count",
        ));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(unsafe_lock(path, "lock file grants group or other access"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_opened(path: &Path, file: &File) -> Result<(), DaemonError> {
    let meta = file.metadata()?;
    // A reparse point opened as itself reports neither a file nor a directory.
    if !meta.is_file() {
        return Err(unsafe_lock(path, "lock path is not a regular file"));
    }
    Ok(())
}

#[cfg(unix)]
fn verify_still_named(path: &Path, file: &File) -> Result<(), DaemonError> {
    use std::os::unix::fs::MetadataExt as _;

    let locked = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if (named.dev(), named.ino()) != (locked.dev(), locked.ino()) {
        return Err(unsafe_lock(path, "lock path changed while it was locked"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_still_named(_path: &Path, _file: &File) -> Result<(), DaemonError> {
    Ok(())
}
