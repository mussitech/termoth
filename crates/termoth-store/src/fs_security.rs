use std::env;
use std::path::{Path, PathBuf};

use crate::StoreError;

const SQLITE_SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Resolves the default owner-only path for Termoth's SQLite state database.
///
/// - On Unix: `$XDG_STATE_HOME/termoth/state.db` when `XDG_STATE_HOME` is an
///   absolute path, otherwise `$HOME/.termoth/state.db`.
/// - On Windows: `%LOCALAPPDATA%\termoth\state.db` (falling back to
///   `%USERPROFILE%\AppData\Local\termoth\state.db`), keeping state strictly
///   inside the current user's local profile directory whose default NTFS ACL
///   grants access only to the owner and system administrators.
pub fn default_db_path() -> Result<PathBuf, StoreError> {
    #[cfg(windows)]
    {
        if let Some(local_app_data) = non_empty_env_os("LOCALAPPDATA") {
            return Ok(PathBuf::from(local_app_data)
                .join("termoth")
                .join("state.db"));
        }
        if let Some(user_profile) = non_empty_env_os("USERPROFILE") {
            return Ok(PathBuf::from(user_profile)
                .join("AppData")
                .join("Local")
                .join("termoth")
                .join("state.db"));
        }
        Err(StoreError::MissingHomeDirectory)
    }

    #[cfg(not(windows))]
    {
        if let Some(xdg_state) = non_empty_env_os("XDG_STATE_HOME") {
            let xdg_path = PathBuf::from(xdg_state);
            if xdg_path.is_absolute() {
                return Ok(xdg_path.join("termoth").join("state.db"));
            }
        }
        if let Some(home) = non_empty_env_os("HOME") {
            return Ok(PathBuf::from(home).join(".termoth").join("state.db"));
        }
        Err(StoreError::MissingHomeDirectory)
    }
}

fn non_empty_env_os(name: &str) -> Option<std::ffi::OsString> {
    env::var_os(name).filter(|value| !value.is_empty())
}

fn validate_db_path(path: &Path) -> Result<(), StoreError> {
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        return Err(StoreError::InvalidArgument(
            "database path must include a non-empty file name",
        ));
    }
    Ok(())
}

fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Validates and prepares the parent directory, database file, and any existing
/// SQLite sidecars before opening SQLite.
///
/// - On Unix, creates missing parent directories with `0o700`, hardens or refuses
///   overly permissive parent/database/sidecar modes, rejects symlinks, and
///   pre-creates a new database file atomically with mode `0o600`.
/// - On Windows, rejects symlinks and ensures the parent directory exists inside
///   the user-local storage tree (`%LOCALAPPDATA%\termoth` by default) in pure
///   safe Rust (`#![forbid(unsafe_code)]`).
pub(crate) fn prepare_storage_path(path: &Path) -> Result<(), StoreError> {
    validate_db_path(path)?;

    #[cfg(unix)]
    {
        unix::prepare_storage_path(path)
    }

    #[cfg(not(unix))]
    {
        non_unix::prepare_storage_path(path)
    }
}

/// Verifies and hardens the database file and any SQLite sidecar files
/// (`-wal`, `-shm`, `-journal`) created after opening or migrating.
pub(crate) fn harden_database_files(path: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        unix::harden_database_files(path)
    }

    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(unix)]
mod unix {
    use std::fs::{self, DirBuilder, Metadata, OpenOptions, Permissions};
    use std::io::ErrorKind;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    use crate::StoreError;
    use crate::fs_security::{SQLITE_SIDECAR_SUFFIXES, sidecar_path};

    const DIR_MODE_OWNER_ONLY: u32 = 0o700;
    const FILE_MODE_OWNER_ONLY: u32 = 0o600;
    const GROUP_OR_OTHER_BITS: u32 = 0o077;
    const FILE_DISALLOWED_BITS: u32 = 0o177;

    pub(super) fn prepare_storage_path(path: &Path) -> Result<(), StoreError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            ensure_owner_only_dir(parent)?;
        }
        ensure_owner_only_db_file(path)?;
        harden_existing_sidecars(path)?;
        Ok(())
    }

    pub(super) fn harden_database_files(path: &Path) -> Result<(), StoreError> {
        let meta = fs::symlink_metadata(path).map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        harden_existing_regular_file(path, &meta)?;
        harden_existing_sidecars(path)?;
        Ok(())
    }

    fn ensure_owner_only_dir(dir: &Path) -> Result<(), StoreError> {
        match fs::symlink_metadata(dir) {
            Ok(meta) => verify_or_harden_dir(dir, &meta),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                match DirBuilder::new()
                    .recursive(true)
                    .mode(DIR_MODE_OWNER_ONLY)
                    .create(dir)
                {
                    Ok(()) => {}
                    Err(create_err) if create_err.kind() == ErrorKind::AlreadyExists => {}
                    Err(source) => {
                        return Err(StoreError::Io {
                            path: dir.to_path_buf(),
                            source,
                        });
                    }
                }
                let meta = fs::symlink_metadata(dir).map_err(|source| StoreError::Io {
                    path: dir.to_path_buf(),
                    source,
                })?;
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(StoreError::UnsafePath {
                        path: dir.to_path_buf(),
                        reason: "store parent path is not a regular directory",
                    });
                }
                // Explicitly apply exact 0o700 on freshly created directory regardless of umask.
                if (meta.permissions().mode() & 0o777) != DIR_MODE_OWNER_ONLY {
                    fs::set_permissions(dir, Permissions::from_mode(DIR_MODE_OWNER_ONLY)).map_err(
                        |_| StoreError::InsecurePermissions {
                            path: dir.to_path_buf(),
                            mode: meta.permissions().mode() & 0o7777,
                            expected: DIR_MODE_OWNER_ONLY,
                        },
                    )?;
                }
                let verified = fs::symlink_metadata(dir).map_err(|source| StoreError::Io {
                    path: dir.to_path_buf(),
                    source,
                })?;
                verify_or_harden_dir(dir, &verified)
            }
            Err(source) => Err(StoreError::Io {
                path: dir.to_path_buf(),
                source,
            }),
        }
    }

    fn verify_or_harden_dir(dir: &Path, meta: &Metadata) -> Result<(), StoreError> {
        if meta.file_type().is_symlink() {
            return Err(StoreError::UnsafePath {
                path: dir.to_path_buf(),
                reason: "symlinks are not permitted for store directories",
            });
        }
        if !meta.file_type().is_dir() {
            return Err(StoreError::UnsafePath {
                path: dir.to_path_buf(),
                reason: "store parent path is not a directory",
            });
        }

        let mode = meta.permissions().mode() & 0o7777;
        if (mode & GROUP_OR_OTHER_BITS) != 0 {
            fs::set_permissions(dir, Permissions::from_mode(DIR_MODE_OWNER_ONLY)).map_err(
                |_| StoreError::InsecurePermissions {
                    path: dir.to_path_buf(),
                    mode,
                    expected: DIR_MODE_OWNER_ONLY,
                },
            )?;

            let recheck = fs::symlink_metadata(dir).map_err(|source| StoreError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
            if recheck.file_type().is_symlink() || !recheck.file_type().is_dir() {
                return Err(StoreError::UnsafePath {
                    path: dir.to_path_buf(),
                    reason: "store parent directory changed unexpectedly",
                });
            }
            let verified_mode = recheck.permissions().mode() & 0o7777;
            if (verified_mode & GROUP_OR_OTHER_BITS) != 0 {
                return Err(StoreError::InsecurePermissions {
                    path: dir.to_path_buf(),
                    mode: verified_mode,
                    expected: DIR_MODE_OWNER_ONLY,
                });
            }
        }
        Ok(())
    }

    fn ensure_owner_only_db_file(path: &Path) -> Result<(), StoreError> {
        match fs::symlink_metadata(path) {
            Ok(meta) => harden_existing_regular_file(path, &meta),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(FILE_MODE_OWNER_ONLY)
                    .open(path)
                {
                    Ok(_file) => {
                        let meta = fs::symlink_metadata(path).map_err(|source| StoreError::Io {
                            path: path.to_path_buf(),
                            source,
                        })?;
                        if !meta.file_type().is_symlink()
                            && meta.file_type().is_file()
                            && (meta.permissions().mode() & 0o777) != FILE_MODE_OWNER_ONLY
                        {
                            fs::set_permissions(path, Permissions::from_mode(FILE_MODE_OWNER_ONLY))
                                .map_err(|_| StoreError::InsecurePermissions {
                                    path: path.to_path_buf(),
                                    mode: meta.permissions().mode() & 0o7777,
                                    expected: FILE_MODE_OWNER_ONLY,
                                })?;
                        }
                        let verified =
                            fs::symlink_metadata(path).map_err(|source| StoreError::Io {
                                path: path.to_path_buf(),
                                source,
                            })?;
                        harden_existing_regular_file(path, &verified)
                    }
                    Err(create_err) if create_err.kind() == ErrorKind::AlreadyExists => {
                        let meta = fs::symlink_metadata(path).map_err(|source| StoreError::Io {
                            path: path.to_path_buf(),
                            source,
                        })?;
                        harden_existing_regular_file(path, &meta)
                    }
                    Err(source) => Err(StoreError::Io {
                        path: path.to_path_buf(),
                        source,
                    }),
                }
            }
            Err(source) => Err(StoreError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    fn harden_existing_sidecars(path: &Path) -> Result<(), StoreError> {
        for suffix in SQLITE_SIDECAR_SUFFIXES {
            let sidecar = sidecar_path(path, suffix);
            match fs::symlink_metadata(&sidecar) {
                Ok(meta) => harden_existing_regular_file(&sidecar, &meta)?,
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(StoreError::Io {
                        path: sidecar,
                        source,
                    });
                }
            }
        }
        Ok(())
    }

    fn harden_existing_regular_file(path: &Path, meta: &Metadata) -> Result<(), StoreError> {
        if meta.file_type().is_symlink() {
            return Err(StoreError::UnsafePath {
                path: path.to_path_buf(),
                reason: "symlinks are not permitted for store files",
            });
        }
        if !meta.file_type().is_file() {
            return Err(StoreError::UnsafePath {
                path: path.to_path_buf(),
                reason: "store path is not a regular file",
            });
        }

        let mode = meta.permissions().mode() & 0o7777;
        if (mode & FILE_DISALLOWED_BITS) != 0 {
            fs::set_permissions(path, Permissions::from_mode(FILE_MODE_OWNER_ONLY)).map_err(
                |_| StoreError::InsecurePermissions {
                    path: path.to_path_buf(),
                    mode,
                    expected: FILE_MODE_OWNER_ONLY,
                },
            )?;

            let recheck = fs::symlink_metadata(path).map_err(|source| StoreError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            if recheck.file_type().is_symlink() || !recheck.file_type().is_file() {
                return Err(StoreError::UnsafePath {
                    path: path.to_path_buf(),
                    reason: "store file changed unexpectedly",
                });
            }
            let verified_mode = recheck.permissions().mode() & 0o7777;
            if (verified_mode & FILE_DISALLOWED_BITS) != 0 {
                return Err(StoreError::InsecurePermissions {
                    path: path.to_path_buf(),
                    mode: verified_mode,
                    expected: FILE_MODE_OWNER_ONLY,
                });
            }
        }
        Ok(())
    }
}

#[cfg(not(unix))]
mod non_unix {
    use std::fs;
    use std::io::ErrorKind;
    use std::path::Path;

    use crate::StoreError;
    use crate::fs_security::{SQLITE_SIDECAR_SUFFIXES, sidecar_path};

    pub(super) fn prepare_storage_path(path: &Path) -> Result<(), StoreError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            match fs::symlink_metadata(parent) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(StoreError::UnsafePath {
                            path: parent.to_path_buf(),
                            reason: "symlinks are not permitted for store directories",
                        });
                    }
                    if !meta.file_type().is_dir() {
                        return Err(StoreError::UnsafePath {
                            path: parent.to_path_buf(),
                            reason: "store parent path is not a directory",
                        });
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    fs::create_dir_all(parent).map_err(|source| StoreError::Io {
                        path: parent.to_path_buf(),
                        source,
                    })?;
                }
                Err(source) => {
                    return Err(StoreError::Io {
                        path: parent.to_path_buf(),
                        source,
                    });
                }
            }
        }

        reject_symlink_or_non_file(path)?;
        for suffix in SQLITE_SIDECAR_SUFFIXES {
            reject_symlink_or_non_file(&sidecar_path(path, suffix))?;
        }
        Ok(())
    }

    fn reject_symlink_or_non_file(path: &Path) -> Result<(), StoreError> {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(StoreError::UnsafePath {
                        path: path.to_path_buf(),
                        reason: "symlinks are not permitted for store files",
                    });
                }
                if !meta.file_type().is_file() {
                    return Err(StoreError::UnsafePath {
                        path: path.to_path_buf(),
                        reason: "store path is not a regular file",
                    });
                }
                Ok(())
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(StoreError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }
}
