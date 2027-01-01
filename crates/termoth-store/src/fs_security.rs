use std::env;
use std::path::{Path, PathBuf};

use crate::StoreError;

const SQLITE_SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Resolves the default owner-only path for Termoth's SQLite state database.
///
/// - On Unix: `$XDG_STATE_HOME/termoth/state.db` when `XDG_STATE_HOME` is an
///   absolute path, otherwise `$HOME/.termoth/state.db` when `HOME` is absolute.
/// - On Windows: `%LOCALAPPDATA%\termoth\state.db` (falling back to
///   `%USERPROFILE%\AppData\Local\termoth\state.db`), requiring a local non-UNC
///   absolute drive path so state stays strictly inside the current user's local
///   profile directory whose default NTFS ACL grants access only to the owner
///   and system administrators.
pub fn default_db_path() -> Result<PathBuf, StoreError> {
    #[cfg(windows)]
    {
        if let Some(local_app_data) = non_empty_env_os("LOCALAPPDATA") {
            let base = PathBuf::from(local_app_data);
            if is_local_non_unc_absolute(&base) {
                return Ok(base.join("termoth").join("state.db"));
            }
        }
        if let Some(user_profile) = non_empty_env_os("USERPROFILE") {
            let base = PathBuf::from(user_profile);
            if is_local_non_unc_absolute(&base) {
                return Ok(base
                    .join("AppData")
                    .join("Local")
                    .join("termoth")
                    .join("state.db"));
            }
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
            let home_path = PathBuf::from(home);
            if home_path.is_absolute() {
                return Ok(home_path.join(".termoth").join("state.db"));
            }
        }
        Err(StoreError::MissingHomeDirectory)
    }
}

fn non_empty_env_os(name: &str) -> Option<std::ffi::OsString> {
    env::var_os(name).filter(|value| !value.is_empty())
}

#[cfg(windows)]
fn is_local_non_unc_absolute(path: &Path) -> bool {
    use std::path::{Component, Prefix};

    if !path.is_absolute() {
        return false;
    }
    if let Some(raw) = path.to_str()
        && (raw.starts_with(r"\\") || raw.starts_with("//"))
    {
        return false;
    }
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    )
}

fn validate_db_path(path: &Path) -> Result<(), StoreError> {
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        return Err(StoreError::InvalidArgument(
            "database path must include a non-empty file name",
        ));
    }
    if !path.is_absolute() {
        return Err(StoreError::UnsafePath {
            path: path.to_path_buf(),
            reason: "database path must be absolute",
        });
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};

        let is_local_disk = matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        );
        if !is_local_disk {
            return Err(StoreError::UnsafePath {
                path: path.to_path_buf(),
                reason: "database path must reside on a local disk (UNC and device paths are not permitted)",
            });
        }
    }
    Ok(())
}

fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Validates `path` and creates or checks its parent directory without touching the database, so
/// a lock file can be placed beside it before it is opened.
pub fn prepare_database_dir(path: &Path) -> Result<(), StoreError> {
    validate_db_path(path)?;

    #[cfg(unix)]
    {
        unix::prepare_parent_dir(path)
    }

    #[cfg(not(unix))]
    {
        non_unix::prepare_parent_dir(path)
    }
}

/// Validates and prepares the parent directory, database file, and any existing
/// SQLite sidecars before opening SQLite.
///
/// - Rejects relative paths (and UNC/device paths on Windows) before touching the filesystem.
/// - On Unix, creates missing parent directories with exact `0o700`, hardens or refuses
///   overly permissive or special-mode (`0o7000`) parent/database/sidecar paths, rejects
///   symlinks and hardlinks, and pre-creates a new database file atomically with mode `0o600`.
/// - On Windows, rejects symlinks and NTFS reparse points / junctions (`FILE_ATTRIBUTE_REPARSE_POINT`)
///   before and after directory creation in pure safe Rust (`#![forbid(unsafe_code)]`).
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
        non_unix::harden_database_files(path)
    }
}

#[cfg(unix)]
mod unix {
    use std::fs::{self, DirBuilder, Metadata, OpenOptions, Permissions};
    use std::io::ErrorKind;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    use crate::StoreError;
    use crate::fs_security::{SQLITE_SIDECAR_SUFFIXES, sidecar_path};

    const DIR_MODE_OWNER_ONLY: u32 = 0o700;
    const FILE_MODE_OWNER_ONLY: u32 = 0o600;
    const MODE_BITS_MASK: u32 = 0o7777;
    const DIR_DISALLOWED_BITS: u32 = 0o7077;
    const FILE_DISALLOWED_BITS: u32 = 0o7177;

    fn is_secure_dir_mode(mode: u32) -> bool {
        let masked = mode & MODE_BITS_MASK;
        (masked & DIR_DISALLOWED_BITS) == 0 && masked == DIR_MODE_OWNER_ONLY
    }

    fn is_secure_file_mode(mode: u32) -> bool {
        let masked = mode & MODE_BITS_MASK;
        (masked & FILE_DISALLOWED_BITS) == 0 && masked == FILE_MODE_OWNER_ONLY
    }

    pub(super) fn prepare_parent_dir(path: &Path) -> Result<(), StoreError> {
        let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Err(StoreError::UnsafePath {
                path: path.to_path_buf(),
                reason: "database path must have a parent directory",
            });
        };
        ensure_owner_only_dir(parent)
    }

    pub(super) fn prepare_storage_path(path: &Path) -> Result<(), StoreError> {
        prepare_parent_dir(path)?;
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
                verify_or_harden_dir(dir, &meta)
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

        let mode = meta.permissions().mode() & MODE_BITS_MASK;
        if !is_secure_dir_mode(mode) {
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
            let verified_mode = recheck.permissions().mode() & MODE_BITS_MASK;
            if !is_secure_dir_mode(verified_mode) {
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
                    Ok(file) => {
                        let meta = file.metadata().map_err(|source| StoreError::Io {
                            path: path.to_path_buf(),
                            source,
                        })?;
                        if !meta.file_type().is_file() || meta.nlink() > 1 {
                            return Err(StoreError::UnsafePath {
                                path: path.to_path_buf(),
                                reason: "created store file is not an exclusive regular file",
                            });
                        }
                        let mode = meta.permissions().mode() & MODE_BITS_MASK;
                        if !is_secure_file_mode(mode) {
                            file.set_permissions(Permissions::from_mode(FILE_MODE_OWNER_ONLY))
                                .map_err(|_| StoreError::InsecurePermissions {
                                    path: path.to_path_buf(),
                                    mode,
                                    expected: FILE_MODE_OWNER_ONLY,
                                })?;
                            let verified = file.metadata().map_err(|source| StoreError::Io {
                                path: path.to_path_buf(),
                                source,
                            })?;
                            if !verified.file_type().is_file() || verified.nlink() > 1 {
                                return Err(StoreError::UnsafePath {
                                    path: path.to_path_buf(),
                                    reason: "created store file changed unexpectedly",
                                });
                            }
                            let verified_mode = verified.permissions().mode() & MODE_BITS_MASK;
                            if !is_secure_file_mode(verified_mode) {
                                return Err(StoreError::InsecurePermissions {
                                    path: path.to_path_buf(),
                                    mode: verified_mode,
                                    expected: FILE_MODE_OWNER_ONLY,
                                });
                            }
                        }

                        let path_meta =
                            fs::symlink_metadata(path).map_err(|source| StoreError::Io {
                                path: path.to_path_buf(),
                                source,
                            })?;
                        if path_meta.file_type().is_symlink()
                            || !path_meta.file_type().is_file()
                            || path_meta.nlink() > 1
                            || path_meta.ino() != meta.ino()
                            || path_meta.dev() != meta.dev()
                        {
                            return Err(StoreError::UnsafePath {
                                path: path.to_path_buf(),
                                reason: "store file changed unexpectedly",
                            });
                        }
                        let path_mode = path_meta.permissions().mode() & MODE_BITS_MASK;
                        if !is_secure_file_mode(path_mode) {
                            return Err(StoreError::InsecurePermissions {
                                path: path.to_path_buf(),
                                mode: path_mode,
                                expected: FILE_MODE_OWNER_ONLY,
                            });
                        }
                        Ok(())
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
        if meta.nlink() > 1 {
            return Err(StoreError::UnsafePath {
                path: path.to_path_buf(),
                reason: "hardlinked files are not permitted for store files",
            });
        }

        let mode = meta.permissions().mode() & MODE_BITS_MASK;
        if !is_secure_file_mode(mode) {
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
            if recheck.file_type().is_symlink()
                || !recheck.file_type().is_file()
                || recheck.nlink() > 1
            {
                return Err(StoreError::UnsafePath {
                    path: path.to_path_buf(),
                    reason: "store file changed unexpectedly",
                });
            }
            let verified_mode = recheck.permissions().mode() & MODE_BITS_MASK;
            if !is_secure_file_mode(verified_mode) {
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
    use std::fs::{self, Metadata};
    use std::io::ErrorKind;
    use std::path::Path;

    use crate::StoreError;
    use crate::fs_security::{SQLITE_SIDECAR_SUFFIXES, sidecar_path};

    #[cfg(windows)]
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    #[cfg(windows)]
    fn is_reparse_point(meta: &Metadata) -> bool {
        use std::os::windows::fs::MetadataExt;

        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }

    #[cfg(not(windows))]
    fn is_reparse_point(_meta: &Metadata) -> bool {
        false
    }

    fn validate_parent_dir(parent: &Path, meta: &Metadata) -> Result<(), StoreError> {
        if meta.file_type().is_symlink() || is_reparse_point(meta) {
            return Err(StoreError::UnsafePath {
                path: parent.to_path_buf(),
                reason: "symlinks and reparse points are not permitted for store directories",
            });
        }
        if !meta.file_type().is_dir() {
            return Err(StoreError::UnsafePath {
                path: parent.to_path_buf(),
                reason: "store parent path is not a directory",
            });
        }
        Ok(())
    }

    pub(super) fn prepare_storage_path(path: &Path) -> Result<(), StoreError> {
        prepare_parent_dir(path)?;

        reject_unsafe_file(path)?;
        for suffix in SQLITE_SIDECAR_SUFFIXES {
            reject_unsafe_file(&sidecar_path(path, suffix))?;
        }
        Ok(())
    }

    pub(super) fn prepare_parent_dir(path: &Path) -> Result<(), StoreError> {
        let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Err(StoreError::UnsafePath {
                path: path.to_path_buf(),
                reason: "database path must have a parent directory",
            });
        };

        match fs::symlink_metadata(parent) {
            Ok(meta) => validate_parent_dir(parent, &meta)?,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                fs::create_dir_all(parent).map_err(|source| StoreError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
                let created_meta =
                    fs::symlink_metadata(parent).map_err(|source| StoreError::Io {
                        path: parent.to_path_buf(),
                        source,
                    })?;
                validate_parent_dir(parent, &created_meta)?;
            }
            Err(source) => {
                return Err(StoreError::Io {
                    path: parent.to_path_buf(),
                    source,
                });
            }
        }
        Ok(())
    }

    pub(super) fn harden_database_files(path: &Path) -> Result<(), StoreError> {
        reject_unsafe_file(path)?;
        for suffix in SQLITE_SIDECAR_SUFFIXES {
            reject_unsafe_file(&sidecar_path(path, suffix))?;
        }
        Ok(())
    }

    fn reject_unsafe_file(path: &Path) -> Result<(), StoreError> {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                    return Err(StoreError::UnsafePath {
                        path: path.to_path_buf(),
                        reason: "symlinks and reparse points are not permitted for store files",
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
