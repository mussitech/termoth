//! The folders git registered as worktrees of the repository a project is, read from the files
//! git keeps, with no git process. A registration counts only when both ends name each other:
//! `<.git>/worktrees/<id>/gitdir` names the worktree's `.git` file, and that file names
//! `<.git>/worktrees/<id>`. So a `.git` file written inside a project joins it to nothing:
//! the other end is inside a `.git` folder, which no other agent may approve writing to.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Each of the two files holds one path.
const MAX_LINK_BYTES: u64 = 4096;

/// The `.git` folder that `checkout` shares with the other checkouts of its repository.
pub(crate) fn common_dir(checkout: &Path) -> Option<PathBuf> {
    let marker = checkout.join(".git");
    let common = if marker.symlink_metadata().ok()?.is_dir() {
        fs::canonicalize(&marker).ok()?
    } else {
        let entry = named_by(&marker, "gitdir: ", checkout)?;
        // An entry that does not name this checkout back was not made for it.
        (worktree_of(&entry)? == checkout).then_some(())?;
        entry.parent()?.parent()?.to_path_buf()
    };
    (common.file_name()? == ".git").then_some(common)
}

/// The worktree that the entry `<.git>/worktrees/<id>` is registered for, if it names it back.
fn worktree_of(entry: &Path) -> Option<PathBuf> {
    let entry = fs::canonicalize(entry).ok()?;
    (entry.parent()?.file_name()? == "worktrees").then_some(())?;
    let marker = named_by(&entry.join("gitdir"), "", &entry)?;
    (marker.file_name()? == ".git").then_some(())?;
    let worktree = marker.parent()?;
    (named_by(&worktree.join(".git"), "gitdir: ", worktree)? == entry)
        .then(|| worktree.to_path_buf())
}

/// The path written in `file` after `prefix`, relative to `from`, canonical. Only a small
/// regular file is read.
fn named_by(file: &Path, prefix: &str, from: &Path) -> Option<PathBuf> {
    let found = file.symlink_metadata().ok()?;
    (found.is_file() && found.len() <= MAX_LINK_BYTES).then_some(())?;
    let mut text = String::new();
    fs::File::open(file)
        .ok()?
        .take(MAX_LINK_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    let path = text.strip_prefix(prefix)?.trim_end_matches(['\n', '\r']);
    fs::canonicalize(from.join(path)).ok()
}
