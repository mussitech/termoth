//! What an ask does to its project folder, looked up on disk: where the call runs, what a
//! harmless command names, and the file an edit writes. Anything that cannot be checked waits.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use termoth_protocol::{AskContext, ExactCommand};
use termoth_redact::RiskClassifier;

use crate::offload::Offload;
use crate::read_only::{ShellReads, is_open_path, read_only};
use crate::read_tools::reads_open_paths;

/// A call that names more folders than this is not looked into.
const MAX_RUN_FOLDERS: usize = 4;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Checked {
    /// Every folder the call says it runs in is inside the project folder.
    pub(crate) runs_inside: bool,
    /// The call only reads, and only open paths.
    pub(crate) reads_open: bool,
    /// The call writes one file, an open one inside the project folder.
    pub(crate) edits_inside: bool,
}

/// The paths found, each from the project folder.
#[derive(Default)]
struct Found {
    runs_inside: bool,
    shell: Option<Vec<String>>,
    edit: Option<String>,
}

pub(crate) async fn check(
    probes: &Offload,
    tool: Option<&str>,
    exact: Option<&ExactCommand>,
    context: Option<&AskContext>,
    classifier: &RiskClassifier,
) -> Checked {
    let open = |path: &String| path.is_empty() || is_open_path(path, classifier);
    let tool_reads = reads_open_paths(probes, tool, exact, classifier).await;
    let reads: Option<ShellReads> = tool
        .zip(exact)
        .and_then(|(tool, exact)| read_only(tool, exact, classifier));
    let mut checked = Checked {
        // Nothing to look up when the call names no folder of its own.
        runs_inside: context.is_none_or(|context| context.run_in.is_empty()),
        reads_open: tool_reads,
        edits_inside: false,
    };
    let Some(context) = context else {
        return checked;
    };
    let Some(folder) = context.folder.as_deref().map(PathBuf::from) else {
        return checked;
    };
    if reads.is_none() && context.edit.is_none() && context.run_in.is_empty() {
        return checked;
    }
    let context = context.clone();
    let key = (folder.clone(), "project".to_owned());
    let found = probes
        .run(key, move |_slot| look(&folder, &context, reads.as_ref()))
        .await;
    let Ok(Some(found)) = found else {
        return checked;
    };
    checked.runs_inside = found.runs_inside;
    checked.reads_open |=
        found.runs_inside && found.shell.is_some_and(|paths| paths.iter().all(open));
    checked.edits_inside = found
        .edit
        .is_some_and(|path| !path.is_empty() && is_open_path(&path, classifier));
    checked
}

fn look(folder: &Path, context: &AskContext, reads: Option<&ShellReads>) -> Option<Found> {
    if !folder.is_absolute() {
        return None;
    }
    let root = fs::canonicalize(folder).ok()?;
    // The whole disk is no project.
    root.parent()?;
    let inside = |path: &Path| {
        let real = fs::canonicalize(path).ok()?;
        Some(real.strip_prefix(&root).ok()?.to_str()?.to_owned())
    };
    let runs_inside = context.run_in.len() <= MAX_RUN_FOLDERS
        && context.run_in.iter().all(|run| {
            let run = folder.join(run);
            run.is_dir() && inside(&run).is_some()
        });
    // With several folders, which one the command runs in is not known.
    let base = match context.run_in.as_slice() {
        [] => Some(folder.to_path_buf()),
        [first, rest @ ..] if rest.iter().all(|run| run == first) => Some(folder.join(first)),
        _ => None,
    };
    let shell = reads.zip(base).and_then(|(reads, base)| {
        let mut found = Vec::new();
        for path in &reads.paths {
            let path = base.join(path);
            // A word that names nothing on disk is a revision, or reads nothing.
            if path.symlink_metadata().is_ok() {
                found.push(inside(&path)?);
            }
        }
        for file in &reads.files {
            let file = base.join(file);
            if !file.is_file() {
                return None;
            }
            found.push(inside(&file)?);
        }
        Some(found)
    });
    let edit = context
        .edit
        .as_ref()
        .and_then(|edit| edited(folder, &root, &edit.path));
    Some(Found {
        runs_inside,
        shell,
        edit,
    })
}

/// Where the edit writes, from the project folder: a file that is there, or a new one in a folder
/// that is. `None` when any part of the way is a link, or the file has another name elsewhere.
fn edited(folder: &Path, root: &Path, path: &str) -> Option<String> {
    let named = folder.join(path);
    if named.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    let written = named.strip_prefix(folder).ok()?;
    match named.symlink_metadata() {
        Ok(found) => {
            if !found.is_file() || has_other_names(&found) {
                return None;
            }
            let real = fs::canonicalize(&named).ok()?;
            (real.strip_prefix(root).ok()? == written).then_some(())?;
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let real = fs::canonicalize(named.parent()?).ok()?;
            (real.strip_prefix(root).ok()? == written.parent()?).then_some(())?;
        }
        Err(_) => return None,
    }
    written.to_str().map(str::to_owned)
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
        fs::create_dir_all(dir.join("away"))?;
        for file in ["repo/src/a.rs", "repo/.env", "away/b", "outside"] {
            fs::write(dir.join(file), "x")?;
        }
        std::os::unix::fs::symlink(dir.join("outside"), repo.join("src/link"))?;
        std::os::unix::fs::symlink(dir.join("away"), repo.join("away"))?;
        let (probes, classifier) = (probes(), RiskClassifier::new()?);
        let folder = Some(repo.to_string_lossy().into_owned());

        let edits = async |path: &str| {
            let context = AskContext {
                folder: folder.clone(),
                run_in: Vec::new(),
                edit: Some(FileEdit {
                    path: path.to_owned(),
                    bytes: 1,
                }),
            };
            check(&probes, Some("Write"), None, Some(&context), &classifier)
                .await
                .edits_inside
        };
        assert!(edits("src/a.rs").await);
        assert!(edits(&repo.join("src/new.rs").to_string_lossy()).await);
        for path in [
            ".env",
            ".github/ci.yml",
            "src/link",
            "away/b",
            "away/new",
            "../outside",
            "gone/new",
            "src/secrets.json",
            "src",
        ] {
            assert!(!edits(path).await, "{path}");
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
                folder: folder.clone(),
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
            .reads_open
        };
        assert!(reads("cat a.rs", &["src"]).await);
        assert!(reads("git diff -- src/a.rs", &[]).await);
        assert!(!reads("cat src/link", &[]).await);
        assert!(!reads("git diff -- src", &[]).await);
        let away = dir.join("away").to_string_lossy().into_owned();
        assert!(!reads("cat b", &[&away]).await);
        assert!(!reads("ls", &["away"]).await);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
