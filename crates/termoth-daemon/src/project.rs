//! What an ask does to its project folder, looked up on disk: where the call runs, what a
//! harmless command names, and the file an edit writes. Anything that cannot be checked waits.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use termoth_protocol::{AskContext, ExactCommand};
use termoth_redact::RiskClassifier;

use crate::offload::Offload;
use crate::patch_paths::{Patch, patch_of};
use crate::project_root::Projects;
use crate::read_only::{ShellReads, is_open_path, is_writable_path, read_only};
use crate::read_tools::reads_open_paths;
use crate::worktrees::{names_branch, repository};

/// A call that names more folders than this is not looked into.
const MAX_RUN_FOLDERS: usize = 4;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Checked {
    /// Every folder the call runs in is inside a project folder. Not so when none is known.
    pub(crate) runs_inside: bool,
    /// The call only reads, and only open paths.
    pub(crate) reads_open: bool,
    /// The call writes one file, an open one inside the project folder.
    pub(crate) edits_inside: bool,
    /// For a patch: every file it writes is such a file.
    pub(crate) patch_inside: Option<bool>,
}

/// The title of a file tool's request: the action and the file, by its path from the project when
/// it is in the checkout the agent works in, then what the hook said about the rest. A title that
/// does not hold the path as given is kept.
pub(crate) fn file_title(summary: &str, tool: &str, path: &str, inside: Option<&str>) -> String {
    let split = [format!("{tool} {path}"), format!("{tool} '{path}'")]
        .iter()
        .find_map(|head| summary.split_once(head.as_str()));
    let Some((before, after)) = split else {
        return summary.to_owned();
    };
    let head = format!("{tool} {}", inside.unwrap_or(path));
    [head.as_str(), after.trim(), before.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The paths found, each from its project folder.
#[derive(Default)]
struct Found {
    /// Where each folder the call runs in leads.
    runs: Option<Vec<String>>,
    shell: Option<Vec<String>>,
    edit: Option<String>,
    /// The edited file is in the checkout the call works in, not in another of its repository.
    edit_in_own: bool,
    patch: Option<Vec<String>>,
}

pub(crate) async fn check(
    probes: &Offload,
    tool: Option<&str>,
    exact: Option<&ExactCommand>,
    context: Option<&AskContext>,
    classifier: &RiskClassifier,
) -> (Checked, Option<String>) {
    let open = |path: &String| path.is_empty() || is_open_path(path, classifier);
    let written = |path: &String| !path.is_empty() && is_writable_path(path, classifier);
    let tool_reads = reads_open_paths(probes, tool, exact, classifier).await;
    let reads: Option<ShellReads> = tool
        .zip(exact)
        .and_then(|(tool, exact)| read_only(tool, exact, classifier));
    let patch = tool
        .zip(exact)
        .and_then(|(tool, exact)| patch_of(tool, exact));
    let mut checked = Checked {
        reads_open: tool_reads,
        patch_inside: patch.as_ref().map(|_| false),
        ..Checked::default()
    };
    let Some(context) = context.cloned() else {
        return (checked, None);
    };
    let key = (
        context
            .folders
            .first()
            .map(PathBuf::from)
            .unwrap_or_default(),
        "project".to_owned(),
    );
    let found = probes
        .run(key, move |_slot| {
            look(&context, reads.as_ref(), patch.as_ref())
        })
        .await;
    let Ok(found) = found else {
        return (checked, None);
    };
    checked.runs_inside = found.runs.is_some_and(|runs| runs.iter().all(open));
    checked.reads_open |=
        checked.runs_inside && found.shell.is_some_and(|paths| paths.iter().all(open));
    checked.edits_inside = found.edit.as_ref().is_some_and(written);
    checked.patch_inside = checked
        .patch_inside
        .map(|_| found.patch.is_some_and(|paths| paths.iter().all(written)));
    // In another checkout, a path from its folder would read as the file here.
    (checked, found.edit.filter(|_| found.edit_in_own))
}

fn look(context: &AskContext, reads: Option<&ShellReads>, patch: Option<&Patch>) -> Found {
    let folders: Vec<&Path> = context.folders.iter().map(Path::new).collect();
    if folders.is_empty() || folders.len() > MAX_RUN_FOLDERS {
        return Found::default();
    }
    let projects = Projects::of(folders.iter().copied());
    // A relative path says nothing when which of several folders it starts at is not known.
    let single = match folders.as_slice() {
        [folder] => Some(*folder),
        _ => None,
    };
    let from = |path: &str| {
        let path = Path::new(path);
        if path.is_absolute() {
            Some(path.to_path_buf())
        } else {
            single.map(|folder| folder.join(path))
        }
    };
    let run_in: Option<Vec<PathBuf>> = if context.run_in.is_empty() {
        Some(folders.iter().map(|dir| dir.to_path_buf()).collect())
    } else if context.run_in.len() <= MAX_RUN_FOLDERS {
        context.run_in.iter().map(|run| from(run)).collect()
    } else {
        None
    };
    let runs = run_in.as_ref().and_then(|run_in| {
        run_in
            .iter()
            .map(|run| run.is_dir().then(|| projects.inside(run)).flatten())
            .collect()
    });
    // With several folders, which one the command runs in is not known.
    let base = run_in.as_deref().and_then(|run_in| match run_in {
        [first, rest @ ..] if rest.iter().all(|run| run == first) => Some(first),
        _ => None,
    });
    let shell = reads.zip(base).and_then(|(reads, base)| {
        if reads.git {
            projects.inside(&repository(base)?.checkout)?;
        }
        let mut found = Vec::new();
        for path in &reads.paths {
            let path = base.join(path);
            // A word that names nothing on disk is a revision, or reads nothing.
            if path.symlink_metadata().is_ok() {
                found.push(projects.inside(&path)?);
            }
        }
        if !reads.branches.iter().all(|name| names_branch(base, name)) {
            return None;
        }
        for file in &reads.files {
            let file = base.join(file);
            if !file.is_file() {
                return None;
            }
            found.push(projects.inside(&file)?);
        }
        Some(found)
    });
    let edited = context
        .edit
        .as_ref()
        .and_then(|edit| written_to(&projects, &from(&edit.path)?));
    let edit_in_own = edited
        .as_ref()
        .is_some_and(|real| projects.sister_holding(real).is_none());
    let edit = edited.and_then(|real| projects.relative(&real));
    let patch = match patch {
        Some(Patch::Writes(paths)) => base.and_then(|base| {
            paths
                .iter()
                .map(|path| projects.relative(&written_to(&projects, &base.join(path))?))
                .collect()
        }),
        _ => None,
    };
    Found {
        runs,
        shell,
        edit,
        edit_in_own,
        patch,
    }
}

/// Where a write to `named` lands, canonical, in a project: a file that is there, or one to be
/// made, with its folders, below a folder that is. `None` when the way from the project holds a
/// link, or the file has another name elsewhere.
fn written_to(projects: &Projects, named: &Path) -> Option<PathBuf> {
    if named.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    let mut existing = named;
    let found = loop {
        match existing.symlink_metadata() {
            Ok(found) => break found,
            Err(err) if err.kind() == ErrorKind::NotFound => existing = existing.parent()?,
            Err(_) => return None,
        }
    };
    if existing == named {
        if !found.is_file() || has_other_names(&found) {
            return None;
        }
    } else if !existing.is_dir() {
        return None;
    }
    // Links above the project, as `/tmp`, are the same place; one inside it may lead anywhere.
    for dir in existing.ancestors() {
        if projects.is_root(&fs::canonicalize(dir).ok()?) {
            let mut real = fs::canonicalize(existing).ok()?;
            real.extend(named.strip_prefix(existing).ok()?.components());
            return Some(real);
        }
        if dir.symlink_metadata().ok()?.file_type().is_symlink() {
            return None;
        }
    }
    None
}

#[cfg(unix)]
fn has_other_names(file: &fs::Metadata) -> bool {
    std::os::unix::fs::MetadataExt::nlink(file) > 1
}

// shortcut: a hard link is not seen here; agents make none by mistake.
#[cfg(not(unix))]
fn has_other_names(_file: &fs::Metadata) -> bool {
    false
}

// Unix only: the cases are built with symlinks.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::read_tools::probes;
    use termoth_protocol::{ExactPart, ExactText, FileEdit};

    #[tokio::test]
    async fn only_what_stays_in_the_project_and_open_passes()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("termoth-project-{}", std::process::id()));
        let repo = dir.join("repo");
        fs::create_dir_all(repo.join("src"))?;
        fs::create_dir_all(repo.join(".github"))?;
        fs::create_dir_all(repo.join(".git/hooks"))?;
        fs::create_dir_all(repo.join(".claude"))?;
        fs::create_dir_all(dir.join("away"))?;
        for file in [
            "repo/src/a.rs",
            "repo/.env",
            "repo/.gitignore",
            "repo/.git/config",
            "away/notes.txt",
            "away/b",
            "outside",
        ] {
            fs::write(dir.join(file), "x")?;
        }
        std::os::unix::fs::symlink(dir.join("outside"), repo.join("src/link"))?;
        std::os::unix::fs::symlink(dir.join("away"), repo.join("away"))?;
        std::os::unix::fs::symlink(&repo, dir.join("alias"))?;
        let (probes, classifier) = (probes(), RiskClassifier::new()?);
        let folder = repo.to_string_lossy().into_owned();

        let edits = async |cwd: &str, path: &str| {
            let context = AskContext {
                folders: vec![dir.join(cwd).to_string_lossy().into_owned()],
                run_in: Vec::new(),
                edit: Some(FileEdit {
                    path: path.to_owned(),
                    bytes: 1,
                }),
            };
            check(&probes, Some("Write"), None, Some(&context), &classifier)
                .await
                .0
                .edits_inside
        };
        for (cwd, path) in [
            ("repo", "src/a.rs"),
            ("repo", "gone/deeper/new.rs"),
            ("repo", ".gitignore"),
            ("repo/src", "a.rs"),
            ("repo/src", "new.rs"),
            ("alias", "src/new.rs"),
        ] {
            assert!(edits(cwd, path).await, "{cwd} {path}");
        }
        assert!(edits("repo", &dir.join("alias/src/a.rs").to_string_lossy()).await);
        for (cwd, path) in [
            ("repo", ".env"),
            ("repo", ".prettierrc"),
            ("repo", "src/.prettierrc.json"),
            ("repo", "src/server.key.bak"),
            ("repo", ".github/ci.yml"),
            ("repo", "src/link"),
            ("repo", "away/b"),
            ("repo", "away/new"),
            ("repo", "../outside"),
            ("repo", "src/secrets.json"),
            ("repo", "src"),
            ("repo", "src/a.rs/new"),
            ("repo/.git", "config"),
            ("repo/.git/hooks", "pre-commit"),
            ("repo/.claude", "settings.json"),
        ] {
            assert!(!edits(cwd, path).await, "{cwd} {path}");
        }

        let reads = async |line: &str, run_in: &[&str]| {
            let exact = ExactCommand {
                parts: vec![ExactPart {
                    field: "command".to_owned(),
                    argv: false,
                    words: vec![ExactText::new(line.to_owned())],
                }],
                missing_bytes: 0,
                missing_words: 0,
            };
            let context = AskContext {
                folders: vec![folder.clone()],
                run_in: run_in.iter().map(|run| (*run).to_owned()).collect(),
                edit: None,
            };
            check(
                &probes,
                Some("Bash"),
                Some(&exact),
                Some(&context),
                &classifier,
            )
            .await
            .0
            .reads_open
        };
        assert!(reads("cat a.rs", &["src"]).await);
        // A `.git` that is not whole is passed over by git.
        assert!(!reads("git status", &[]).await);
        fs::create_dir_all(repo.join(".git/objects"))?;
        fs::create_dir_all(repo.join(".git/refs"))?;
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n")?;
        assert!(reads("git status", &[]).await);
        assert!(reads("git log --oneline -5", &["src"]).await);
        assert!(reads("git diff --stat", &[]).await);
        assert!(reads("git diff -- src/a.rs", &[]).await);
        assert!(!reads("cat config", &[".git"]).await);
        assert!(!reads("cat src/link", &[]).await);
        assert!(!reads("git diff -- src", &[]).await);
        let id = "0123456789012345678901234567890123456789";
        for name in [
            "refs/heads/main",
            "refs/heads/both",
            "refs/tags/both",
            "refs/tags/v1",
        ] {
            let file = repo.join(".git").join(name);
            fs::create_dir_all(file.parent().ok_or("no parent")?)?;
            fs::write(file, format!("{id}\n"))?;
        }
        let packed = format!("{id} refs/remotes/origin/main\n{id} refs/tags/packed\n");
        fs::write(repo.join(".git/packed-refs"), packed)?;
        assert!(reads("git show main --stat", &[]).await);
        assert!(reads("git diff main -- src/a.rs", &[]).await);
        assert!(reads("git diff origin/main -- src/a.rs", &[]).await);
        for line in [
            "git diff main..HEAD -- src/a.rs",
            "git diff origin/main...HEAD~2 -- src/a.rs",
            "git diff main~1.. -- src/a.rs",
        ] {
            assert!(reads(line, &[]).await, "{line}");
        }
        for line in [
            "git diff gone..HEAD -- src/a.rs",
            "git diff HEAD..v1 -- src/a.rs",
            "git diff .. -- src/a.rs",
            "git diff ../away/b -- src/a.rs",
            "git diff src/../../away/b -- src/a.rs",
            "git diff ../away/b src/a.rs",
            "git diff --stat ../away/b src/a.rs",
        ] {
            assert!(!reads(line, &[]).await, "{line}");
        }
        // A folder with a `HEAD` is a bare repository to git, with settings of its own.
        fs::write(repo.join("src/HEAD"), "x")?;
        assert!(!reads("git status", &["src"]).await);
        for name in ["both", "v1", "packed", "gone"] {
            let line = format!("git diff {name} -- src/a.rs");
            assert!(!reads(&line, &[]).await, "{name}");
        }
        let away = dir.join("away").to_string_lossy().into_owned();
        assert!(!reads("cat b", &[&away]).await);
        // Without a repository, git compares the files it is given and prints them.
        let reads_outside_git = async |line: &str| {
            let exact = ExactCommand {
                parts: vec![ExactPart {
                    field: "command".to_owned(),
                    argv: false,
                    words: vec![ExactText::new(line.to_owned())],
                }],
                missing_bytes: 0,
                missing_words: 0,
            };
            let context = AskContext {
                folders: vec![away.clone()],
                run_in: Vec::new(),
                edit: None,
            };
            let checked = check(
                &probes,
                Some("Bash"),
                Some(&exact),
                Some(&context),
                &classifier,
            );
            checked.await.0.reads_open
        };
        assert!(reads_outside_git("cat notes.txt").await);
        for line in [
            "git diff ../outside -- notes.txt",
            "git diff a..b -- notes.txt",
            "git diff -- b notes.txt",
            "git diff --stat b notes.txt",
            "git status",
        ] {
            assert!(!reads_outside_git(line).await, "{line}");
        }
        assert!(!reads("ls", &["away"]).await);

        // No context, or no project folder, is outside.
        for folders in [None, Some(Vec::new()), Some(vec!["relative".to_owned()])] {
            let context = folders.map(|folders| AskContext {
                folders,
                run_in: Vec::new(),
                edit: None,
            });
            let checked = check(&probes, Some("Bash"), None, context.as_ref(), &classifier);
            assert!(!checked.await.0.runs_inside);
        }
        // Each workspace is a project, and a folder outside them all is not.
        for (run_in, runs_inside) in [("repo/src", true), ("away", true), ("", false)] {
            let path = |part: &str| dir.join(part).to_string_lossy().into_owned();
            let context = AskContext {
                folders: vec![path("repo"), path("away")],
                run_in: vec![if run_in.is_empty() {
                    dir.to_string_lossy().into_owned()
                } else {
                    path(run_in)
                }],
                edit: None,
            };
            let checked = check(
                &probes,
                Some("run_command"),
                None,
                Some(&context),
                &classifier,
            );
            assert_eq!(checked.await.0.runs_inside, runs_inside, "{run_in}");
        }
        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn a_worktree_registered_both_ways_is_part_of_the_project()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("termoth-worktree-{}", std::process::id()));
        let repo = dir.join("repo");
        for folder in [
            "repo/.git/worktrees",
            "repo/.claude/worktrees/b",
            "repo/src",
        ] {
            fs::create_dir_all(dir.join(folder))?;
        }
        // `.worktrees` on another volume.
        for folder in ["volume/a", "volume/lone", "volume/x", "away"] {
            fs::create_dir_all(dir.join(folder))?;
        }
        std::os::unix::fs::symlink(dir.join("volume"), repo.join(".worktrees"))?;
        let head = "ref: refs/heads/main\n";
        for folder in ["repo/.git/objects", "repo/.git/refs/heads"] {
            fs::create_dir_all(dir.join(folder))?;
        }
        fs::write(repo.join(".git/HEAD"), head)?;
        let id = "0123456789012345678901234567890123456789\n";
        fs::write(repo.join(".git/refs/heads/main"), id)?;
        let register = |id: &str, worktree: &str| -> std::io::Result<()> {
            let entry = repo.join(".git/worktrees").join(id);
            fs::create_dir_all(&entry)?;
            fs::write(entry.join("HEAD"), head)?;
            let marker = dir.join(worktree).join(".git");
            fs::write(entry.join("gitdir"), format!("{}\n", marker.display()))
        };
        let points = |worktree: &str, id: &str| {
            let entry = repo.join(".git/worktrees").join(id);
            fs::write(
                dir.join(worktree).join(".git"),
                format!("gitdir: {}\n", entry.display()),
            )
        };
        register("a", "volume/a")?;
        points("volume/a", "a")?;
        register("b", "repo/.claude/worktrees/b")?;
        points("repo/.claude/worktrees/b", "b")?;
        // Registered, but its `.git` file names another entry.
        register("lone", "volume/lone")?;
        points("volume/lone", "a")?;
        // `.worktrees/x/.git` and one outside name an entry that does not name them.
        points("volume/x", "a")?;
        points("away", "a")?;

        let (probes, classifier) = (probes(), RiskClassifier::new()?);
        let edits = async |cwd: &str, path: &str| {
            let context = AskContext {
                folders: vec![dir.join(cwd).to_string_lossy().into_owned()],
                run_in: Vec::new(),
                edit: Some(FileEdit {
                    path: dir.join(path).to_string_lossy().into_owned(),
                    bytes: 1,
                }),
            };
            check(&probes, Some("Write"), None, Some(&context), &classifier)
                .await
                .0
                .edits_inside
        };
        let exact = ExactCommand {
            parts: vec![ExactPart {
                field: "command".to_owned(),
                argv: false,
                words: vec![ExactText::new("git show main --stat".to_owned())],
            }],
            missing_bytes: 0,
            missing_words: 0,
        };
        for cwd in ["repo/.worktrees/a", "repo/.claude/worktrees/b", "repo"] {
            let context = AskContext {
                folders: vec![dir.join(cwd).to_string_lossy().into_owned()],
                run_in: Vec::new(),
                edit: None,
            };
            let checked = check(
                &probes,
                Some("Bash"),
                Some(&exact),
                Some(&context),
                &classifier,
            );
            assert!(checked.await.0.reads_open, "{cwd}");
        }
        // Only a file of the checkout the call works in is titled by its path from there.
        for (path, title) in [
            ("repo/src/new.rs", Some("src/new.rs")),
            ("repo/.claude/worktrees/b/new.rs", None),
        ] {
            let context = AskContext {
                folders: vec![dir.join("repo").to_string_lossy().into_owned()],
                run_in: Vec::new(),
                edit: Some(FileEdit {
                    path: dir.join(path).to_string_lossy().into_owned(),
                    bytes: 1,
                }),
            };
            let found = check(&probes, Some("Write"), None, Some(&context), &classifier).await;
            assert_eq!(found.1.as_deref(), title, "{path}");
        }
        for (cwd, path, inside) in [
            ("repo", "repo/.worktrees/a/new.rs", true),
            ("repo", "volume/a/new.rs", true),
            ("repo", "repo/.claude/worktrees/b/new.rs", true),
            ("repo/.worktrees/a", "repo/src/new.rs", true),
            ("repo/.worktrees/a", "repo/.claude/worktrees/b/new.rs", true),
            ("repo", "repo/.worktrees/a/.git", false),
            ("repo", "repo/.worktrees/a/.env", false),
            ("repo/.worktrees/a", "repo/.git/config", false),
            ("repo", "repo/.worktrees/lone/new.rs", false),
            ("repo", "repo/.worktrees/x/new.rs", false),
            ("repo", "repo/.worktrees/x/.git", false),
            ("away", "repo/src/new.rs", false),
            ("repo/.worktrees/lone", "repo/src/new.rs", false),
        ] {
            assert_eq!(edits(cwd, path).await, inside, "{cwd} {path}");
        }
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
