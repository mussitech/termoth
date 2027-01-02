//! The folders git registered as worktrees of the repository a project is, read from the files
//! git keeps, with no git process. A registration counts only when both ends name each other:
//! `<.git>/worktrees/<id>/gitdir` names the worktree's `.git` file, and that file names
//! `<.git>/worktrees/<id>`. So a `.git` file written inside a project joins it to nothing:
//! the other end is inside a `.git` folder, which no other agent may approve writing to.

use std::fs;
use std::io::{ErrorKind, Read};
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

/// A repository with more refs in one file than this proves no name.
const MAX_PACKED_BYTES: u64 = 4 * 1024 * 1024;

/// The checkout git works in when run in a folder.
pub(crate) struct Repository {
    pub(crate) checkout: PathBuf,
    /// Shared by every checkout.
    common: PathBuf,
    /// A linked worktree has refs of its own beside the shared ones.
    own: PathBuf,
}

/// The repository git finds from `folder`, `None` on any doubt: git passes over a `.git` that is
/// not whole, and takes a folder with a `HEAD` of its own for a bare repository.
pub(crate) fn repository(folder: &Path) -> Option<Repository> {
    // Git starts where the folder leads, and worktrees are registered by their real paths.
    let folder = fs::canonicalize(folder).ok()?;
    let mut checkout = None;
    for dir in folder.ancestors() {
        if dir.join(".git").symlink_metadata().is_ok() {
            checkout = Some(dir);
            break;
        }
        if dir.join("HEAD").symlink_metadata().is_ok() {
            return None;
        }
    }
    let checkout = checkout?;
    let common = common_dir(checkout)?;
    let marker = checkout.join(".git");
    let own = if marker.is_dir() {
        common.clone()
    } else {
        named_by(&marker, "gitdir: ", checkout)?
    };
    let head = small_file(&own.join("HEAD"))?;
    let head = head.trim_end();
    let whole = (head.starts_with("ref: refs/") || is_object_id(head))
        && common.join("objects").is_dir()
        && common.join("refs").is_dir();
    whole.then(|| Repository {
        checkout: checkout.to_path_buf(),
        common,
        own,
    })
}

/// Whether git, run in `folder`, takes `name` for a branch or a remote branch, which is a commit:
/// no ref it looks at first, a tag among them, has the name. `false` on any doubt.
pub(crate) fn names_branch(folder: &Path, name: &str) -> bool {
    branch_of(folder, name).is_some()
}

fn branch_of(folder: &Path, name: &str) -> Option<()> {
    let Repository { common, own, .. } = repository(folder)?;
    let absent = |file: PathBuf| match file.symlink_metadata() {
        Ok(found) => found.is_dir(),
        Err(err) => err.kind() == ErrorKind::NotFound,
    };
    let first = [
        own.join(name),
        common.join(name),
        common.join("refs").join(name),
        common.join("refs/tags").join(name),
    ];
    first.into_iter().all(absent).then_some(())?;
    let packed = packed_refs(&common)?;
    let listed = |full: String| {
        packed
            .lines()
            .filter_map(|line| line.split_once(' '))
            .any(|(id, named)| is_object_id(id) && named == full)
    };
    let taken = listed(format!("refs/{name}")) || listed(format!("refs/tags/{name}"));
    (!taken).then_some(())?;
    ["refs/heads", "refs/remotes"]
        .iter()
        .any(|kind| {
            small_file(&common.join(kind).join(name))
                .is_some_and(|text| is_object_id(text.trim_end()))
                || listed(format!("{kind}/{name}"))
        })
        .then_some(())
}

fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The text of `packed-refs`, empty when there is none.
fn packed_refs(common: &Path) -> Option<String> {
    let file = common.join("packed-refs");
    match file.symlink_metadata() {
        Err(err) if err.kind() == ErrorKind::NotFound => Some(String::new()),
        _ => read_bounded(&file, MAX_PACKED_BYTES),
    }
}

fn small_file(file: &Path) -> Option<String> {
    read_bounded(file, MAX_LINK_BYTES)
}

/// The text of a regular file of at most `limit` bytes.
fn read_bounded(file: &Path, limit: u64) -> Option<String> {
    let found = file.symlink_metadata().ok()?;
    (found.is_file() && found.len() <= limit).then_some(())?;
    let mut text = String::new();
    fs::File::open(file)
        .ok()?
        .take(limit)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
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
    let text = small_file(file)?;
    let path = text.strip_prefix(prefix)?.trim_end_matches(['\n', '\r']);
    fs::canonicalize(from.join(path)).ok()
}
