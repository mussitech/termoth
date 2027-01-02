//! Which folder counts as the project an ask works in, looked up on disk. One rule for every
//! check of a path, so no call can pick a folder that makes settings or hooks ordinary files.

use std::cell::OnceCell;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::worktrees::common_dir;

/// Folders of the home folder where the system looks for things to run.
const SYSTEM: [&str; 2] = ["Library", "AppData/Roaming"];

/// Hidden folders whose content runs or holds secrets: a repository inside one is no project.
const GUARDED: [&str; 9] = [
    ".git", ".claude", ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".config",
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
        let sister = real
            .ancestors()
            .take_while(|dir| !self.is_own(dir))
            .find(|dir| self.is_sister(dir));
        let rest = self
            .own
            .iter()
            .map(PathBuf::as_path)
            .chain(sister)
            .filter_map(|root| real.strip_prefix(root).ok())
            .min_by_key(|rest| rest.components().count())?;
        rest.to_str().map(str::to_owned)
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
/// [`SYSTEM`], for a hidden folder and what is in it that is no repository, and for a repository
/// that is itself hidden or lies in a [`GUARDED`] folder. A repository at home or above does not
/// count.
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
    (root.parent().is_some() && !above_home(root) && !system && !hidden).then(|| root.to_path_buf())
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

/// Whether a repository is itself a hidden folder, or inside a [`GUARDED`] one other than as a
/// worktree under `.claude/worktrees/`. Other hidden folders above it, where tools keep their
/// worktrees, do not matter.
fn is_guarded(repository: &Path) -> bool {
    let names = names_of(repository);
    let Some((own, above)) = names.split_last() else {
        return true;
    };
    own.starts_with('.')
        || above.iter().enumerate().any(|(at, name)| {
            let name = name.to_ascii_lowercase();
            let worktrees = name == ".claude" && names.get(at + 1) == Some(&"worktrees");
            !worktrees && GUARDED.contains(&name.as_str())
        })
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
        ] {
            assert_eq!(root(folder), Some(real.join(project)), "{folder}");
        }
        for folder in [
            "plain/.config",
            "plain/.ssh/repo",
            "plain/.claude/plugins/repo",
            "plain/.dots",
        ] {
            assert_eq!(root(folder), None, "{folder}");
        }
        let disk = real.ancestors().last().ok_or("no root")?;
        assert_eq!(project_root(disk), None);
        let home = env::home_dir().ok_or("no home folder")?;
        assert_eq!(project_root(&home), None);
        assert_eq!(home.parent().and_then(project_root), None);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
