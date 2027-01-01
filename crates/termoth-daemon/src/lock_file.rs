//! Exclusive ownership of an endpoint or database through an advisory lock on a dedicated file.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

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
    /// it. `lock` names what the file protects in errors. The caller must have checked the parent
    /// directory.
    pub(crate) fn try_acquire(
        lock: &'static str,
        path: &Path,
    ) -> Result<Option<Self>, DaemonError> {
        Self::open_and_lock(path).map_err(|failure| match failure {
            Failure::Unsafe(reason) => DaemonError::UnsafeLockFile {
                lock,
                path: path.to_path_buf(),
                reason,
            },
            Failure::Io(source) => DaemonError::LockFailed {
                lock,
                path: path.to_path_buf(),
                source,
            },
        })
    }

    fn open_and_lock(path: &Path) -> Result<Option<Self>, Failure> {
        match fs::symlink_metadata(path) {
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(Failure::Unsafe("lock path is not a regular file"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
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
        verify_opened(&file)?;

        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }
        let lock = Self(file);
        verify_still_named(path, &lock.0)?;
        Ok(Some(lock))
    }
}

/// Why a lock file could not be used, before the caller's context is attached.
enum Failure {
    Unsafe(&'static str),
    Io(io::Error),
}

impl From<io::Error> for Failure {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

#[cfg(unix)]
fn verify_opened(file: &File) -> Result<(), Failure> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Failure::Unsafe("lock path is not a regular file"));
    }
    if meta.uid() != crate::sys::effective_uid() {
        return Err(Failure::Unsafe("lock file is owned by another user"));
    }
    if meta.nlink() != 1 {
        return Err(Failure::Unsafe("lock file has unexpected hard-link count"));
    }
    if meta.mode() & 0o077 != 0 {
        // Through the descriptor, so the change cannot be redirected to another file.
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        if file.metadata()?.mode() & 0o077 != 0 {
            return Err(Failure::Unsafe("lock file grants group or other access"));
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_opened(file: &File) -> Result<(), Failure> {
    let meta = file.metadata()?;
    // A reparse point opened as itself reports neither a file nor a directory.
    if !meta.is_file() {
        return Err(Failure::Unsafe("lock path is not a regular file"));
    }
    Ok(())
}

#[cfg(unix)]
fn verify_still_named(path: &Path, file: &File) -> Result<(), Failure> {
    use std::os::unix::fs::MetadataExt as _;

    let locked = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if (named.dev(), named.ino()) != (locked.dev(), locked.ino()) {
        return Err(Failure::Unsafe("lock path changed while it was locked"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_still_named(_path: &Path, _file: &File) -> Result<(), Failure> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::error::Error;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn loose_lock_file_is_tightened_but_never_through_a_hard_link() -> Result<(), Box<dyn Error>> {
        let dir = std::env::temp_dir().join(format!("termoth-lock-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let loose = dir.join("loose.lock");
        let target = dir.join("target");
        let linked = dir.join("linked.lock");
        for file in [&loose, &target] {
            fs::write(file, b"")?;
            fs::set_permissions(file, fs::Permissions::from_mode(0o644))?;
        }
        fs::hard_link(&target, &linked)?;
        let mode = |file: &Path| fs::metadata(file).map(|meta| meta.permissions().mode() & 0o777);

        let held = LockFile::try_acquire("database", &loose)?;
        let refused = LockFile::try_acquire("database", &linked);

        assert!(held.is_some());
        assert_eq!(mode(&loose)?, 0o600);
        assert!(matches!(refused, Err(DaemonError::UnsafeLockFile { .. })));
        assert_eq!(mode(&target)?, 0o644);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
