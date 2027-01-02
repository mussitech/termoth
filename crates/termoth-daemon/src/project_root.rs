//! Which folder counts as the project an ask works in, looked up on disk. One rule for every
//! check of a path, so no call can pick a folder that makes settings or hooks ordinary files.

use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::worktrees::sisters;

/// Folders of the home folder where the system looks for things to run.
const SYSTEM: [&str; 2] = ["Library", "AppData/Roaming"];

/// The projects of a call that runs in `folders`: that of each, and the other checkouts of the
/// same repository, each held to the same rules.
pub(crate) fn project_roots<'a>(folders: impl IntoIterator<Item = &'a Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = folders.into_iter().filter_map(project_root).collect();
    let others: Vec<PathBuf> = roots
        .iter()
        .flat_map(|root| sisters(root))
        .filter_map(|checkout| project_root(&checkout).filter(|root| *root == checkout))
        .collect();
    roots.extend(others);
    roots
}

/// The project of a call that runs in `folder`: the repository holding it, else the folder
/// itself. Canonical, so that `/tmp` and what it links to are one place.
///
/// `None` for the home folder and those above it, for one of [`SYSTEM`], and for a folder with a
/// hidden part other than that of a git worktree. A repository at home or above does not count.
fn project_root(folder: &Path) -> Option<PathBuf> {
    if !folder.is_absolute() {
        return None;
    }
    let real = fs::canonicalize(folder).ok()?;
    let home = fs::canonicalize(env::home_dir()?).ok()?;
    let above_home = |dir: &Path| home.ancestors().any(|above| same_folder(above, dir));
    let root = real
        .ancestors()
        .take_while(|dir| !above_home(dir))
        .find(|dir| dir.join(".git").symlink_metadata().is_ok())
        .unwrap_or(&real);
    let system = SYSTEM.iter().any(|name| {
        let system = home.join(name);
        root.ancestors().any(|dir| same_folder(dir, &system))
    });
    (!above_home(root) && !system && !has_hidden_part(root)).then(|| root.to_path_buf())
}

/// Where `path`, which exists, leads from the project holding it.
pub(crate) fn inside(roots: &[PathBuf], path: &Path) -> Option<String> {
    relative(roots, &fs::canonicalize(path).ok()?)
}

/// `real`, canonical, from the project holding it: the innermost, as a worktree under the
/// `.worktrees` of another checkout.
pub(crate) fn relative(roots: &[PathBuf], real: &Path) -> Option<String> {
    let rest = roots
        .iter()
        .filter_map(|root| real.strip_prefix(root).ok())
        .min_by_key(|rest| rest.components().count())?;
    rest.to_str().map(str::to_owned)
}

/// Whether two paths are one folder, however each is spelled.
#[cfg(unix)]
fn same_folder(one: &Path, other: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(one), fs::metadata(other)) {
        (Ok(one), Ok(other)) => one.dev() == other.dev() && one.ino() == other.ino(),
        _ => one == other,
    }
}

/// Both paths are canonical, which on Windows spells each folder one way.
#[cfg(not(unix))]
fn same_folder(one: &Path, other: &Path) -> bool {
    one == other
}

fn has_hidden_part(root: &Path) -> bool {
    let names: Vec<&str> = root
        .components()
        .filter_map(|part| match part {
            // A name that is no text cannot be judged.
            Component::Normal(name) => Some(name.to_str().unwrap_or(".")),
            _ => None,
        })
        .collect();
    let mut rest = names.as_slice();
    loop {
        rest = match rest {
            [] => return false,
            [".worktrees", name, after @ ..] | [".claude", "worktrees", name, after @ ..]
                if !name.starts_with('.') =>
            {
                after
            }
            [name, ..] if name.starts_with('.') => return true,
            [_, after @ ..] => after,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_is_the_repository_and_never_home_or_a_hidden_folder()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = env::temp_dir().join(format!("termoth-root-{}", std::process::id()));
        for folder in [
            "repo/.git",
            "repo/.claude/worktrees/w/src",
            "repo/.worktrees/w",
            "repo/sub/deep",
            "plain/.config",
        ] {
            fs::create_dir_all(dir.join(folder))?;
        }
        for file in ["repo/.claude/worktrees/w/.git", "repo/.worktrees/w/.git"] {
            fs::write(dir.join(file), "gitdir: x")?;
        }
        let real = fs::canonicalize(&dir)?;
        let root = |folder: &str| project_root(&dir.join(folder));
        for (folder, project) in [
            ("repo", "repo"),
            ("repo/sub/deep", "repo"),
            ("repo/.git", "repo"),
            ("repo/.claude", "repo"),
            ("repo/.claude/worktrees/w/src", "repo/.claude/worktrees/w"),
            ("repo/.worktrees/w", "repo/.worktrees/w"),
            ("plain", "plain"),
        ] {
            assert_eq!(root(folder), Some(real.join(project)), "{folder}");
        }
        assert_eq!(root("plain/.config"), None);
        let home = env::home_dir().ok_or("no home folder")?;
        assert_eq!(project_root(&home), None);
        assert_eq!(home.parent().and_then(project_root), None);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
