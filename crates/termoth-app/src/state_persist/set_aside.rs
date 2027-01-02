//! A layout file this app cannot use is never lost to a later save: it is renamed to a name of
//! its own, or the layout is not saved while it stays.
//!
//! Renaming reads no bytes and keeps the permissions, and it replaces nothing of an earlier time.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;

use super::{
    PersistedUiState, StatePersistError, UI_STATE_SCHEMA_VERSION, parse_ui_state, platform_fs,
    read_state_file_if_present,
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

/// Renames `path` to the first free `workspace-ui.<why>-<n>.json` beside it.
fn set_aside(path: &Path, why: &str) -> bool {
    for n in 1..=MAX_SET_ASIDE {
        let aside = path.with_extension(format!("{why}-{n}.json"));
        // Creating it takes the name, so no other window renames over the same one.
        match platform_fs::open_new_owner_only_file(&aside) {
            Ok(file) => drop(file),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        }
        let moved = fs::rename(path, &aside).is_ok();
        if !moved {
            let _ = fs::remove_file(&aside);
        }
        return moved;
    }
    false
}

fn clear(path: &Path, why: &str, err: &StatePersistError) -> Result<(), Hold> {
    if set_aside(path, why) {
        tracing::warn!(
            kind = err.kind(),
            why,
            "set the unusable workspace-ui.json aside"
        );
        return Ok(());
    }
    tracing::warn!(
        kind = err.kind(),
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
    match find(path, read_state_file_if_present(path)) {
        Found::Absent => {}
        Found::Healthy(raw, state) => {
            opened.known = Some(raw);
            opened.state = state;
        }
        Found::Aside(why, err) => opened.hold = clear(path, why, &err).err(),
        Found::Keep(hold, err) => opened.hold = Some(held(hold, &err)),
    }
    opened
}

/// Asked right before a save replaces the file; `known` is what this window last read or wrote,
/// `hold` why the last save was not made.
pub(super) fn make_way(path: &Path, known: Option<&[u8]>, hold: Option<Hold>) -> Result<(), Hold> {
    let read = read_state_file_if_present(path);
    if matches!(&read, Ok(current) if current.as_deref() == known) {
        return Ok(());
    }
    match find(path, read) {
        // A good file this window was kept from reading is not its to replace: only a reread
        // that takes the file in, `UiStateSaver::latest`, ends that.
        Found::Healthy(..) if known.is_none() => hold.map_or(Ok(()), Err),
        Found::Absent | Found::Healthy(..) => Ok(()),
        Found::Aside(why, err) => clear(path, why, &err),
        Found::Keep(hold, err) => Err(held(hold, &err)),
    }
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

    #[test]
    fn a_layout_this_app_cannot_use_survives_every_save() -> Result<(), StatePersistError> {
        // One number out of range makes the whole file unreadable.
        let damaged = br#"{"version":1,"sidebar_width":1e999}"#.to_vec();
        let newer = br#"{"version":2,"workspaces":{}}"#.to_vec();
        let large = vec![b' '; MAX_UI_STATE_BYTES + 1];
        let loose = br#"{"version":1,"forget_age":"never seen"}"#.to_vec();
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
            cases.push(("loose folder", &loose, 0, true));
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
                {
                    use std::os::unix::fs::PermissionsExt;
                    let loosened = match name {
                        "permissions" => Some((&path, 0o644)),
                        "loose folder" => Some((&dir, 0o755)),
                        _ => None,
                    };
                    if let Some((target, mode)) = loosened {
                        let permissions = fs::Permissions::from_mode(mode);
                        fs::set_permissions(target, permissions).map_err(|source| {
                            StatePersistError::Io {
                                path: target.clone(),
                                source,
                            }
                        })?;
                    }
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
                let _ = fs::remove_dir_all(dir);
            }
        }
        Ok(())
    }
}
