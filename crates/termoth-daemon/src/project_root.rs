//! Which folder counts as the project an ask works in, looked up on disk. One rule for every
//! check of a path, so no call can pick a folder that makes settings or hooks ordinary files.

use std::cell::OnceCell;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::worktrees::common_dir;

/// Folders of the home folder where the system looks for things to run.
const SYSTEM: [&str; 2] = ["Library", "AppData/Roaming"];

/// Where agents keep worktrees under a hidden folder: the only such places a repository counts.
const WORKTREE_PLACES: [&[&str]; 7] = [
    &[".worktrees"],
    &[".claude", "worktrees"],
    &[".codex", "worktrees"],
    &[".cursor", "worktrees"],
    &[".gemini", "worktrees"],
    &[".gemini", "antigravity", "worktrees"],
    &[".gemini", "antigravity-cli", "worktrees"],
];

/// The projects of a call: that of each folder it runs in and, for a path inside another
/// checkout of one of their repositories, that checkout. No other checkout is looked at, so one
/// on a mount that hangs delays only what is inside it.
pub(crate) struct Projects {
    own: Vec<PathBuf>,
    /// The `.git` folders of `own`, read once and only for a path that may be in another checkout.
    commons: OnceCell<Vec<PathBuf>>,
}

impl Projects {
    pub(crate) fn of<'a>(folders: impl IntoIterator<Item = &'a Path>) -> Self {
        Self {
            own: folders.into_iter().filter_map(project_root).collect(),
            commons: OnceCell::new(),
        }
    }

    /// Where `path`, which exists, leads from the project holding it.
    pub(crate) fn inside(&self, path: &Path) -> Option<String> {
        self.relative(&fs::canonicalize(path).ok()?)
    }

    /// `real`, canonical, from the project holding it: the innermost, as a worktree under the
    /// `.worktrees` of another checkout.
    pub(crate) fn relative(&self, real: &Path) -> Option<String> {
        let sister = self.sister_holding(real);
        let rest = self
            .own
            .iter()
            .map(PathBuf::as_path)
            .chain(sister)
            .filter_map(|root| real.strip_prefix(root).ok())
            .min_by_key(|rest| rest.components().count())?;
        rest.to_str().map(str::to_owned)
    }

    /// The other checkout of an own repository that holds the canonical `real`, when it is
    /// closer to it than any folder the call works in.
    pub(crate) fn sister_holding<'a>(&self, real: &'a Path) -> Option<&'a Path> {
        real.ancestors()
            .take_while(|dir| !self.is_own(dir))
            .find(|dir| self.is_sister(dir))
    }

    /// Whether the canonical `dir` is the folder of a project.
    pub(crate) fn is_root(&self, dir: &Path) -> bool {
        self.is_own(dir) || self.is_sister(dir)
    }

    fn is_own(&self, dir: &Path) -> bool {
        self.own.iter().any(|root| root == dir)
    }

    /// Whether `dir` is a checkout of the repository of an own project, as git records it.
    fn is_sister(&self, dir: &Path) -> bool {
        if dir.join(".git").symlink_metadata().is_err() {
            return false;
        }
        let commons = self.commons.get_or_init(|| {
            self.own
                .iter()
                .filter_map(|root| common_dir(root))
                .collect()
        });
        common_dir(dir).is_some_and(|common| commons.contains(&common))
            && project_root(dir).as_deref() == Some(dir)
    }
}

/// The project of a call that runs in `folder`: the repository holding it, else the folder
/// itself. Canonical, so that `/tmp` and what it links to are one place.
///
/// `None` for the home folder and those above it, for the root of a disk or drive, for one of
/// [`SYSTEM`], for a hidden folder and what is in it that is no repository, for a repository
/// under a hidden folder outside [`WORKTREE_PLACES`], and for the root of a mounted volume that is
/// no repository. A repository at home or above does not count.
fn project_root(folder: &Path) -> Option<PathBuf> {
    if !folder.is_absolute() {
        return None;
    }
    let real = fs::canonicalize(folder).ok()?;
    let home = fs::canonicalize(env::home_dir()?).ok()?;
    let above_home = |dir: &Path| home.ancestors().any(|above| same_folder(above, dir));
    let repository = real
        .ancestors()
        .take_while(|dir| !above_home(dir))
        .find(|dir| dir.join(".git").symlink_metadata().is_ok());
    let root = repository.unwrap_or(&real);
    let system = SYSTEM.iter().any(|name| {
        let system = home.join(name);
        root.ancestors().any(|dir| same_folder(dir, &system))
    });
    let hidden = match repository {
        Some(root) => is_guarded(root),
        None => names_of(root).iter().any(|name| name.starts_with('.')),
    };
    let volume = repository.is_none() && is_mount_root(root);
    (root.parent().is_some() && !above_home(root) && !system && !hidden && !volume)
        .then(|| root.to_path_buf())
}

fn names_of(path: &Path) -> Vec<&str> {
    path.components()
        .filter_map(|part| match part {
            // A name that is no text cannot be judged.
            Component::Normal(name) => Some(name.to_str().unwrap_or(".")),
            _ => None,
        })
        .collect()
}

/// Whether a repository is itself a hidden folder, or under one that is not one of
/// [`WORKTREE_PLACES`].
fn is_guarded(repository: &Path) -> bool {
    let names = names_of(repository);
    let Some(own) = names.last() else {
        return true;
    };
    let worktrees = |at: usize| {
        WORKTREE_PLACES.iter().any(|place| {
            names.get(at..at + place.len()).is_some_and(|found| {
                found
                    .iter()
                    .zip(*place)
                    .all(|(name, part)| name.eq_ignore_ascii_case(part))
            })
        })
    };
    own.starts_with('.')
        || names
            .iter()
            .enumerate()
            .any(|(at, name)| name.starts_with('.') && !worktrees(at))
}

/// Whether the canonical `dir` is on another device than the folder holding it.
#[cfg(unix)]
fn is_mount_root(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let device = |dir: &Path| fs::metadata(dir).ok().map(|found| found.dev());
    dir.parent()
        .is_some_and(|parent| device(dir) != device(parent))
}

// shortcut: on Windows only a drive's root is refused, not a volume mounted on a folder.
#[cfg(not(unix))]
fn is_mount_root(_dir: &Path) -> bool {
    false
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
            "plain/.codex/worktrees/1/repo/.git",
            "plain/.cursor/worktrees/r/w/.git",
            "plain/.oh-my-zsh/custom/plugins/x/.git",
            "plain/.gemini/extensions/x/.git",
            "plain/.config/x/.worktrees/w/.git",
            "plain/.ssh/repo/.git",
            "plain/.claude/plugins/repo/.git",
            "plain/.dots/.git",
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
            (
                "plain/.codex/worktrees/1/repo",
                "plain/.codex/worktrees/1/repo",
            ),
            ("plain/.cursor/worktrees/r/w", "plain/.cursor/worktrees/r/w"),
        ] {
            assert_eq!(root(folder), Some(real.join(project)), "{folder}");
        }
        for folder in [
            "plain/.config",
            "plain/.ssh/repo",
            "plain/.claude/plugins/repo",
            "plain/.dots",
            "plain/.oh-my-zsh/custom/plugins/x",
            "plain/.gemini/extensions/x",
            "plain/.config/x/.worktrees/w",
        ] {
            assert_eq!(root(folder), None, "{folder}");
        }
        // `/dev` is a file system of its own.
        #[cfg(unix)]
        assert_eq!(project_root(Path::new("/dev")), None);
        let disk = real.ancestors().last().ok_or("no root")?;
        assert_eq!(project_root(disk), None);
        let home = env::home_dir().ok_or("no home folder")?;
        assert_eq!(project_root(&home), None);
        assert_eq!(home.parent().and_then(project_root), None);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
