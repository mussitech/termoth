//! A layout file this app cannot use is never lost to a later save: it is renamed to a name of
//! its own, or the layout is not saved while it stays. Each save looks at the cause again.
//!
//! Renaming reads no bytes and keeps the permissions, and it replaces nothing of an earlier time.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{
    PersistedUiState, StatePersistError, UI_STATE_SCHEMA_VERSION, ensure_private_dir,
    parse_ui_state, platform_fs, read_state_file_if_present, validate_state_path,
};

/// Most files set aside for one reason. With all taken, the layout is not saved.
const MAX_SET_ASIDE: u32 = 4;

/// Why the layout is not being saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hold {
    /// A newer app wrote the file, and has to find it where it left it.
    Newer,
    /// The file cannot be used and could not be moved out of the way.
    Stuck,
    /// Its folder is not trusted; nothing is known to be wrong with the file.
    Folder,
}

impl Hold {
    /// What the person is told.
    pub(super) fn notice(self) -> &'static str {
        match self {
            Self::Newer => "Tabs are not being saved: the saved layout is from a newer Termoth",
            Self::Stuck => "Tabs are not being saved: the saved layout cannot be used or set aside",
            Self::Folder => {
                "Tabs are not being saved: the saved layout's folder has unsafe permissions"
            }
        }
    }
}

/// What opening the file found.
#[derive(Debug, Default)]
pub(super) struct Opened {
    /// The layout to start with.
    pub(super) state: PersistedUiState,
    /// The bytes of the file, only when they were understood.
    pub(super) known: Option<Vec<u8>>,
    pub(super) hold: Option<Hold>,
}

enum Found {
    Absent,
    Healthy(Vec<u8>, PersistedUiState),
    /// Not a layout: set aside under this word.
    Aside(&'static str, StatePersistError),
    /// Left where it is.
    Keep(Hold, StatePersistError),
}

#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

/// [`read_state_file_if_present`], after making a loose folder of ours the owner's only again,
/// as every save does.
pub(super) fn read(path: &Path) -> Result<Option<Vec<u8>>, StatePersistError> {
    if let Ok(dir) = validate_state_path(path)
        && fs::symlink_metadata(dir).is_ok()
        && let Err(err) = ensure_private_dir(dir)
    {
        tracing::warn!(kind = err.kind(), "could not harden the layout's folder");
    }
    read_state_file_if_present(path)
}

fn find(path: &Path, read: Result<Option<Vec<u8>>, StatePersistError>) -> Found {
    match read {
        Ok(None) => Found::Absent,
        Ok(Some(raw)) => match parse_ui_state(&raw) {
            Ok(state) => Found::Healthy(raw, state),
            // Nothing is wrong with the file.
            Err(err @ StatePersistError::RedactorUnavailable) => Found::Keep(Hold::Stuck, err),
            // A newer shape may not even parse, so its version is looked at alone.
            Err(err)
                if serde_json::from_slice::<Versioned>(&raw)
                    .is_ok_and(|file| file.version > UI_STATE_SCHEMA_VERSION) =>
            {
                Found::Keep(Hold::Newer, err)
            }
            Err(err) => Found::Aside("damaged", err),
        },
        // The folder can be what is refused, with no file in it.
        Err(_)
            if fs::symlink_metadata(path).is_err_and(|err| err.kind() == ErrorKind::NotFound) =>
        {
            Found::Absent
        }
        Err(err) if matches!(&err, StatePersistError::InsecurePermissions { path: refused, .. } if refused != path) => {
            Found::Keep(Hold::Folder, err)
        }
        Err(
            err @ (StatePersistError::InsecurePermissions { .. }
            | StatePersistError::FileTooLarge { .. }),
        ) => Found::Aside("refused", err),
        Err(err) => Found::Keep(Hold::Stuck, err),
    }
}

/// Renames `path` to the first free `workspace-ui.<why>-<n>.json` beside it, and returns that name.
fn set_aside(path: &Path, why: &str) -> Option<PathBuf> {
    for n in 1..=MAX_SET_ASIDE {
        let aside = path.with_extension(format!("{why}-{n}.json"));
        // Creating it takes the name, so no other window renames over the same one.
        match platform_fs::open_new_owner_only_file(&aside) {
            Ok(file) => drop(file),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
        if fs::rename(path, &aside).is_err() {
            let _ = fs::remove_file(&aside);
            return None;
        }
        return Some(aside);
    }
    None
}

fn clear(path: &Path, why: &str, kind: &str) -> Result<PathBuf, Hold> {
    if let Some(aside) = set_aside(path, why) {
        tracing::warn!(kind, why, "set workspace-ui.json aside");
        return Ok(aside);
    }
    tracing::warn!(
        kind,
        "could not set workspace-ui.json aside; not saving the layout"
    );
    Err(Hold::Stuck)
}

fn held(hold: Hold, err: &StatePersistError) -> Hold {
    tracing::warn!(
        kind = err.kind(),
        newer = hold == Hold::Newer,
        "leaving workspace-ui.json as it is; not saving the layout"
    );
    hold
}

/// Reads the file once at startup, setting it aside if it is not a layout.
pub(super) fn open(path: &Path) -> Opened {
    let mut opened = Opened::default();
    match find(path, read(path)) {
        Found::Absent => {}
        Found::Healthy(raw, state) => {
            opened.known = Some(raw);
            opened.state = state;
        }
        Found::Aside(why, err) => opened.hold = clear(path, why, err.kind()).err(),
        Found::Keep(hold, err) => opened.hold = Some(held(hold, &err)),
    }
    opened
}

/// Asked right before a save replaces the file; `known` is what this window last read or wrote,
/// `hold` why the last save was not made. Returns the name an earlier layout was kept under, when
/// that is what ends the hold.
pub(super) fn make_way(
    path: &Path,
    known: Option<&[u8]>,
    hold: Option<Hold>,
) -> Result<Option<PathBuf>, Hold> {
    let current = read(path);
    if matches!(&current, Ok(raw) if raw.as_deref() == known) {
        return Ok(None);
    }
    let aside = match find(path, current) {
        // Readable again and never read here: it is not this window's to replace.
        Found::Healthy(..) if hold.is_some() => clear(path, "kept", "unread")?,
        Found::Absent | Found::Healthy(..) => return Ok(None),
        Found::Aside(why, err) => clear(path, why, err.kind())?,
        Found::Keep(hold, err) => return Err(held(hold, &err)),
    };
    Ok(hold.map(|_| aside))
}

#[cfg(test)]
mod tests {
    use super::super::{MAX_UI_STATE_BYTES, UiStateSaver, write_private_file, write_unsaved};
    use super::*;

    fn holds(dir: &Path, wanted: &[u8]) -> bool {
        fs::read_dir(dir).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| fs::read(entry.path()).is_ok_and(|raw| raw == wanted))
        })
    }

    #[cfg(unix)]
    fn loosen(target: &Path, mode: u32) -> Result<(), StatePersistError> {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(target, fs::Permissions::from_mode(mode)).map_err(|source| {
            StatePersistError::Io {
                path: target.to_path_buf(),
                source,
            }
        })
    }

    #[cfg(unix)]
    #[test]
    fn a_loose_folder_is_hardened_before_the_file_is_read() -> Result<(), StatePersistError> {
        let dir = std::env::temp_dir().join(format!("termoth-ui-loose-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("workspace-ui.json");
        let raw = br#"{"version":1}"#;
        write_private_file(&path, raw)?;
        loosen(&dir, 0o755)?;
        let opened = open(&path);
        assert_eq!(opened.known.as_deref(), Some(raw.as_slice()));
        assert_eq!(opened.hold, None);
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_layout_this_app_cannot_use_survives_every_save() -> Result<(), StatePersistError> {
        // One number out of range makes the whole file unreadable.
        let damaged = br#"{"version":1,"sidebar_width":1e999}"#.to_vec();
        let newer = br#"{"version":2,"workspaces":{}}"#.to_vec();
        let large = vec![b' '; MAX_UI_STATE_BYTES + 1];
        let loose = br#"{"version":1,"forget_age":"never seen"}"#.to_vec();
        let good = br#"{"version":1}"#.to_vec();
        // What the file holds, the slots already taken, whether it stays in place.
        let mut cases = vec![
            ("damaged", &damaged, 0, false),
            ("third damaged", &damaged, 2, false),
            ("no name left", &damaged, MAX_SET_ASIDE, true),
            ("newer", &newer, 0, true),
            ("too large", &large, 0, false),
        ];
        if cfg!(unix) {
            cases.push(("permissions", &loose, 0, false));
        }
        // Found at startup, and appearing under a running window.
        for appears_later in [false, true] {
            for &(name, raw, taken, stays) in &cases {
                let dir = std::env::temp_dir().join(format!(
                    "termoth-ui-aside-{}-{appears_later}-{name}",
                    std::process::id()
                ));
                let _ = fs::remove_dir_all(&dir);
                let path = dir.join("workspace-ui.json");
                let earlier: Vec<Vec<u8>> = (1..=taken)
                    .map(|n| format!("earlier {n}").into_bytes())
                    .collect();
                for (n, copy) in (1..).zip(&earlier) {
                    write_private_file(&path.with_extension(format!("damaged-{n}.json")), copy)?;
                }
                let started = appears_later.then(|| UiStateSaver::without_worker(path.clone()));
                write_private_file(&path, raw)?;
                #[cfg(unix)]
                if name == "permissions" {
                    loosen(&path, 0o644)?;
                }
                let saver = started.unwrap_or_else(|| UiStateSaver::without_worker(path.clone()));
                saver.schedule(PersistedUiState::default());
                write_unsaved(&path, &saver.shared, false);

                assert!(holds(&dir, raw), "{name}: lost");
                for copy in &earlier {
                    assert!(holds(&dir, copy), "{name}: an earlier copy was replaced");
                }
                assert_eq!(saver.has_unsaved(), stays, "{name}");
                assert!(!saver.awaits_write(), "{name}: would keep the recall lock");
                assert_eq!(saver.hold_notice().is_some(), stays, "{name}");
                if stays {
                    // The cause goes, leaving a file never read here; quitting saves over none.
                    write_private_file(&path, &good)?;
                    write_unsaved(&path, &saver.shared, true);
                    assert!(!saver.has_unsaved(), "{name}: dropped at quit");
                    assert!(holds(&dir, &good), "{name}: the unread file was lost");
                    assert_eq!(saver.hold_notice(), None, "{name}");
                    assert!(saver.take_kept_notice().is_some(), "{name}");
                    assert_eq!(saver.take_kept_notice(), None, "{name}: said twice");
                }
                let _ = fs::remove_dir_all(dir);
            }
        }
        Ok(())
    }
}
