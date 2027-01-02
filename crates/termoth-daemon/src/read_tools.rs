//! Whether an agent's own reading tool reads only open paths of the project the ask runs in, with
//! `..` and links resolved. Anything else, and anything that cannot be checked, waits.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use termoth_protocol::{ExactCommand, ExactPart};
use termoth_redact::RiskClassifier;

use crate::offload::Offload;
use crate::project_root::{project_root, relative};
use crate::read_only::{is_open_name, is_open_path, is_rooted};

/// A lookup on a stalled network mount may never return.
pub(crate) fn probes() -> Offload {
    Offload::new("termoth-read-probe", 32, Duration::from_secs(1))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    File,
    Folder,
    /// A search: a folder when only names come back, else one file, as the lines of a folder's
    /// search could come from a hidden or secret file inside it.
    Either,
}

/// What one call reads, before the disk is looked at.
struct Plan {
    /// One, or each workspace of an agent that has several.
    folders: Vec<PathBuf>,
    /// `None` when the call names none: the folder itself.
    path: Option<String>,
    target: Target,
}

pub(crate) async fn reads_open_paths(
    probes: &Offload,
    tool: Option<&str>,
    exact: Option<&ExactCommand>,
    classifier: &RiskClassifier,
) -> bool {
    let Some(plan) = tool
        .zip(exact)
        .and_then(|(tool, exact)| plan(tool, exact, classifier))
    else {
        return false;
    };
    let first = plan.folders.first().cloned().unwrap_or_default();
    let key = (first, String::new());
    let found = probes.run(key, move |_slot| resolve(&plan)).await;
    let Ok(Some(inside)) = found else {
        return false;
    };
    inside
        .iter()
        .all(|path| path.is_empty() || is_open_path(path, classifier))
}

fn plan(tool: &str, exact: &ExactCommand, classifier: &RiskClassifier) -> Option<Plan> {
    if !exact.is_complete() {
        return None;
    }
    let (path_field, target, selector) = match tool {
        "Read" => ("file_path", Target::File, None),
        "LS" => ("path", Target::Folder, None),
        "Glob" => ("path", Target::Folder, Some("pattern")),
        "Grep" => ("path", Target::Either, Some("glob")),
        "view_file" => ("AbsolutePath", Target::File, None),
        "read_file" if exact.parts.iter().any(|part| part.field == "Path") => {
            ("Path", Target::File, None)
        }
        "read_file" => ("AbsolutePath", Target::File, None),
        "list_dir" => ("DirectoryPath", Target::Folder, None),
        "find_by_name" => ("SearchDirectory", Target::Folder, Some("Pattern")),
        // Gives the matching lines back.
        "grep_search" => ("SearchPath", Target::File, Some("Includes")),
        _ => return None,
    };
    let (mut folders, mut path, mut content) = (Vec::new(), None, false);
    for part in &exact.parts {
        let field = part.field.as_str();
        if field == "folder" {
            folders = part
                .words
                .iter()
                .map(|word| PathBuf::from(word.expose()))
                .collect();
        } else if field == path_field {
            path = Some(only(part)?.to_owned());
        } else if selector == Some(field) {
            if !part
                .words
                .iter()
                .all(|w| is_open_pattern(w.expose(), classifier))
            {
                return None;
            }
        } else if field == "output_mode" {
            content = only(part)? == "content";
        } else if !matches!(
            (tool, field),
            ("Grep", "pattern") | ("grep_search", "Query")
        ) {
            return None;
        }
    }
    if folders.is_empty() || !folders.iter().all(|folder| folder.is_absolute()) {
        return None;
    }
    let target = match target {
        Target::Either if content => Target::File,
        target => target,
    };
    Some(Plan {
        folders,
        path,
        target,
    })
}

fn only(part: &ExactPart) -> Option<&str> {
    match part.words.as_slice() {
        [word] if !part.argv => Some(word.expose()),
        _ => None,
    }
}

/// A glob that names nothing hidden or secret and cannot leave the folder.
fn is_open_pattern(pattern: &str, classifier: &RiskClassifier) -> bool {
    !is_rooted(pattern)
        && !pattern.contains(['\\', '[', '('])
        && pattern.split(['/', '{', '}', ',', ':']).all(is_open_name)
        && classifier.classify_path_write(pattern).is_safe()
}

/// Where the path leads, from its project: as the disk reads it and as a tool that removes `..`
/// from the text first would. `None` unless both stay inside and exist as what the tool takes.
fn resolve(plan: &Plan) -> Option<Vec<String>> {
    let roots: Vec<PathBuf> = plan
        .folders
        .iter()
        .filter_map(|folder| project_root(folder))
        .collect();
    // Which of several folders a relative path starts at is not known.
    let single = match plan.folders.as_slice() {
        [folder] => Some(folder),
        _ => None,
    };
    let named = match plan.path.as_deref() {
        Some(path) if path.starts_with('~') => return None,
        Some(path) if Path::new(path).is_absolute() => PathBuf::from(path),
        Some(path) => single?.join(path),
        None => single?.clone(),
    };
    let mut inside = Vec::new();
    for reading in [named.clone(), without_dots(&named)] {
        let real = fs::canonicalize(reading).ok()?;
        let is_file = real.is_file();
        let fits = match plan.target {
            Target::File => is_file,
            Target::Folder => real.is_dir(),
            Target::Either => is_file || real.is_dir(),
        };
        if !fits {
            return None;
        }
        inside.push(relative(&roots, &real)?);
    }
    Some(inside)
}

/// `path` with `.` and `..` removed from its text, links not followed.
fn without_dots(path: &Path) -> PathBuf {
    let mut kept = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                kept.pop();
            }
            other => kept.push(other),
        }
    }
    kept
}

// Unix only: the cases are built with symlinks.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use termoth_protocol::ExactText;

    fn call(folder: &Path, fields: &[(&str, &str)]) -> ExactCommand {
        let folder = folder.to_string_lossy();
        let part = |(field, word): (&str, &str)| ExactPart {
            field: field.to_owned(),
            argv: false,
            words: vec![ExactText::new(word.to_owned())],
        };
        ExactCommand {
            parts: std::iter::once(("folder", folder.as_ref()))
                .chain(fields.iter().copied())
                .map(part)
                .collect(),
            missing_bytes: 0,
            missing_words: 0,
        }
    }

    #[tokio::test]
    async fn a_reading_tool_passes_only_on_open_paths_of_its_folder()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("termoth-reads-{}", std::process::id()));
        let repo = dir.join("repo");
        fs::create_dir_all(repo.join("src"))?;
        fs::create_dir_all(repo.join(".git"))?;
        fs::write(repo.join(".git/config"), "x")?;
        for file in ["repo/src/a.rs", "repo/.env", "outside"] {
            fs::write(dir.join(file), "x")?;
        }
        std::os::unix::fs::symlink(dir.join("outside"), repo.join("src/link"))?;
        std::os::unix::fs::symlink(repo.join(".env"), repo.join("src/env"))?;
        let (probes, classifier) = (probes(), RiskClassifier::new()?);
        let passes = async |tool: &str, fields: &[(&str, &str)]| {
            let exact = call(&repo, fields);
            reads_open_paths(&probes, Some(tool), Some(&exact), &classifier).await
        };

        assert!(passes("Read", &[("file_path", "src/a.rs")]).await);
        assert!(passes("Glob", &[("pattern", "**/*.{rs,md}")]).await);
        assert!(passes("Grep", &[("pattern", "fn"), ("path", "src")]).await);
        for path in [
            ".env",
            "src/env",
            "src/link",
            "../outside",
            "src/../../outside",
            "gone",
        ] {
            assert!(!passes("Read", &[("file_path", path)]).await, "{path}");
        }
        assert!(!passes("Glob", &[("pattern", "{.env,a}")]).await);
        // The lines of a folder's search could come from `.env`.
        let content = [("pattern", "x"), ("output_mode", "content")];
        assert!(!passes("Grep", &content).await);
        assert!(!passes("Write", &[("file_path", "src/a.rs")]).await);
        assert!(passes("read_file", &[("Path", "src/a.rs")]).await);
        // A call from a settings folder reads nothing freely.
        let exact = call(&repo.join(".git"), &[("file_path", "config")]);
        assert!(!reads_open_paths(&probes, Some("Read"), Some(&exact), &classifier).await);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
