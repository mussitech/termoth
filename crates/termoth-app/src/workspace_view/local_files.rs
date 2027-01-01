//! Files and folders named in terminal output: which are links, and what a click does.
//!
//! Terminal output is hostile input. A path becomes a link only when it leads to something on a
//! local disk, and what a click does is decided on the real path, once for the card and once more
//! for the click. Only what an app merely shows is opened; the rest is selected in the file manager.

use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gpui::Context;
use termoth_protocol::PaneId;
use termoth_ui::{FileAction, FileLink, PathText};

use super::{WorkspaceView, sanitize_local_cwd};

/// Checks that may run at once. One on a disk that never answers keeps its place, so at worst
/// paths stop being links.
const MAX_CHECKS: usize = 4;
/// Steps along a path, its symbolic links included. Each is at most two looks at the disk.
const MAX_STEPS: usize = 64;
/// A click whose answer takes longer opens nothing: the person has moved on.
const CLICK_LIMIT: Duration = Duration::from_secs(2);

static CHECKS: AtomicUsize = AtomicUsize::new(0);

impl WorkspaceView {
    /// Looks for `path` off this thread and tells the canvas. With `shown`, a click on the card
    /// that said so, opens it if that is still what it is.
    pub(super) fn find_path(
        &self,
        pane_id: PaneId,
        path: &PathText,
        shown: Option<FileLink>,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.panes.get(&pane_id) else {
            return;
        };
        let canvas = entry.canvas.downgrade();
        let asked_at = Instant::now();
        let answer = self.prints_local_paths(pane_id).then(|| {
            let (text, cwd, home) = (path.text.clone(), entry.cwd.clone(), self.home_dir.clone());
            off_thread(move || find(&text, cwd.as_deref(), home.as_deref()))
        });
        // The click that may follow is decided on a newer list of processes.
        if let Some(monitor) = self.monitor.as_ref() {
            monitor.refresh_now();
        }
        let path = path.clone();
        cx.spawn(async move |this, cx| {
            let file = match answer.flatten() {
                Some(answer) => answer.recv().await.ok().flatten(),
                None => None,
            };
            // A closed window or pane needs no answer.
            let _ = this.update(cx, |view, cx| {
                let file = file.filter(|_| view.prints_local_paths(pane_id));
                if let Some(file) = file.as_ref()
                    && shown.as_ref() == Some(file)
                    && asked_at.elapsed() < CLICK_LIMIT
                {
                    match file.action {
                        FileAction::Open => cx.open_with_system(&file.path),
                        FileAction::OpenFolder => cx.open_with_system(&as_folder(&file.path)),
                        FileAction::Reveal => cx.reveal_path(&file.path),
                    }
                }
                let _ = canvas.update(cx, |canvas, cx| canvas.path_answered(&path, file, cx));
            });
        })
        .detach();
    }

    /// Whether a path printed in the pane is one of this machine. Not when its processes are
    /// unknown.
    fn prints_local_paths(&self, pane_id: PaneId) -> bool {
        self.monitor_state
            .pane_usage(pane_id)
            .is_some_and(|usage| usage.process_count > 0 && !usage.shows_another_place)
    }
}

/// Windows would run `name.exe` for a folder `name` beside it, but not for `name\`.
fn as_folder(path: &Path) -> PathBuf {
    if cfg!(windows) {
        path.join("")
    } else {
        path.to_path_buf()
    }
}

/// Runs `check` on a thread of its own, unless [`MAX_CHECKS`] are running.
fn off_thread<T: Send + 'static>(
    check: impl FnOnce() -> T + Send + 'static,
) -> Option<async_channel::Receiver<T>> {
    struct Place;
    impl Drop for Place {
        fn drop(&mut self) {
            CHECKS.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let running = CHECKS.fetch_add(1, Ordering::AcqRel);
    let place = Place;
    if running >= MAX_CHECKS {
        return None;
    }
    let (answer, receiver) = async_channel::bounded(1);
    thread::Builder::new()
        .name("termoth-path-check".to_owned())
        .spawn(move || {
            let _place = place;
            // Nobody waits for it once the window is closed.
            let _ = answer.try_send(check());
        })
        .ok()?;
    Some(receiver)
}

/// What `text` leads to, read in `cwd`.
fn find(text: &str, cwd: Option<&str>, home: Option<&str>) -> Option<FileLink> {
    find_past(text, cwd, home, network_mounts()?)
}

fn find_past(
    text: &str,
    cwd: Option<&str>,
    home: Option<&str>,
    network: Vec<PathBuf>,
) -> Option<FileLink> {
    let cwd = cwd.and_then(sanitize_local_cwd);
    let home = home.and_then(sanitize_local_cwd);
    let is_uri = text
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"));
    let printed = if is_uri || Path::new(text).is_absolute() {
        text.to_owned()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.as_ref()?.join(rest).to_str()?.to_owned()
    } else {
        cwd.as_ref()?.join(text).to_str()?.to_owned()
    };
    // Also refuses another host, `//host` and hidden characters.
    let printed = sanitize_local_cwd(&printed)?;

    let mut limits = Limits {
        network,
        volumes: None,
    };
    // A volume may be a network share. Only those the person already works on are looked at.
    let volumes = [cwd, home]
        .into_iter()
        .flatten()
        .filter_map(|dir| volume(&limits.real_path(&dir)?))
        .collect();
    limits.volumes = Some(volumes);

    let path = limits.real_path(&printed)?;
    path.to_str()?;
    let action = action_for(&path, &fs::symlink_metadata(&path).ok()?)?;
    Some(FileLink { path, action })
}

/// Where a path may not lead. Every step is checked before the disk is asked about it.
struct Limits {
    network: Vec<PathBuf>,
    /// The volumes that may be used, or `None` for any.
    volumes: Option<Vec<String>>,
}

impl Limits {
    /// `path` after every symbolic link. Not `canonicalize`, which would follow a link into a
    /// network folder before anyone could say no.
    fn real_path(&self, path: &Path) -> Option<PathBuf> {
        let mut real = PathBuf::new();
        let mut todo = steps(path);
        for _ in 0..MAX_STEPS {
            let Some(step) = todo.pop() else {
                return Some(real);
            };
            match Path::new(&step).components().next()? {
                Component::CurDir => continue,
                Component::ParentDir => {
                    real.pop();
                    continue;
                }
                Component::Prefix(_) | Component::RootDir => {
                    real.push(&step);
                    continue;
                }
                Component::Normal(_) => real.push(&step),
            }
            if self.refuse(&real) || (cfg!(windows) && reads_otherwise(&step)) {
                return None;
            }
            if fs::symlink_metadata(&real).ok()?.is_symlink() {
                let target = fs::read_link(&real).ok()?;
                real.pop();
                todo.extend(steps(&target));
            }
        }
        None
    }

    fn refuse(&self, path: &Path) -> bool {
        let first = first_folder(path);
        let automounted = ["net", "network", "afs", ".vol"].contains(&first.as_str())
            || (cfg!(target_os = "macos") && first == "home");
        let other_volume = self
            .volumes
            .as_ref()
            .is_some_and(|allowed| volume(path).is_some_and(|volume| !allowed.contains(&volume)));
        automounted
            || other_volume
            || (cfg!(windows) && volume(path).is_none())
            || self.network.iter().any(|mount| path.starts_with(mount))
    }
}

/// The parts of `path`, last first.
fn steps(path: &Path) -> Vec<OsString> {
    // Windows gives the target of a link as `\\?\C:\...`.
    let plain = path
        .to_str()
        .filter(|_| cfg!(windows))
        .and_then(|text| text.strip_prefix(r"\\?\"))
        .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
        .map_or(path, Path::new);
    let mut steps: Vec<OsString> = plain
        .components()
        .map(|part| part.as_os_str().to_owned())
        .collect();
    steps.reverse();
    steps
}

/// A name Windows reads as another one: it drops dots and blanks at the end, and `a.txt:b` is a
/// stream inside `a.txt`.
fn reads_otherwise(name: &OsString) -> bool {
    name.to_str()
        .is_none_or(|name| name.ends_with(['.', ' ']) || name.contains(':'))
}

fn folders(path: &Path) -> impl Iterator<Item = String> {
    // The same folders under another name on macOS.
    let path = path
        .strip_prefix("/System/Volumes/Data")
        .unwrap_or(path)
        .to_path_buf();
    path.components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .into_iter()
}

fn first_folder(path: &Path) -> String {
    folders(path).next().unwrap_or_default()
}

/// The drive on Windows, the folder in `/Volumes` on macOS. Linux lists its mounts instead.
fn volume(path: &Path) -> Option<String> {
    if cfg!(windows) {
        return match path.components().next()? {
            Component::Prefix(prefix) if matches!(prefix.kind(), std::path::Prefix::Disk(_)) => {
                Some(prefix.as_os_str().to_string_lossy().to_lowercase())
            }
            _ => None,
        };
    }
    let mut folders = folders(path);
    (cfg!(target_os = "macos") && folders.next()? == "volumes")
        .then(|| folders.next())
        .flatten()
}

/// Folders of Linux that are, or would be on a look, on a network. `None` when it cannot be known.
fn network_mounts() -> Option<Vec<PathBuf>> {
    if !cfg!(target_os = "linux") {
        return Some(Vec::new());
    }
    let table = fs::read_to_string("/proc/self/mounts").ok()?;
    Some(
        table
            .lines()
            .filter_map(|line| {
                let mut fields = line.split(' ').skip(1);
                let (folder, kind) = (fields.next()?, fields.next()?);
                let remote = ["autofs", "nfs", "cifs", "smb", "fuse.", "afs", "ceph", "9p"]
                    .iter()
                    .any(|name| kind.starts_with(name));
                // The table writes a blank as `\040`.
                let folder = folder.replace("\\040", " ").replace("\\134", "\\");
                remote.then(|| PathBuf::from(folder))
            })
            .collect(),
    )
}

/// Types whose default app only shows them, or a browser for a page. Shell and Python scripts are
/// not here: on some systems a double click runs them.
const SHOWN: &[&str] = &[
    "txt", "text", "md", "markdown", "mdx", "rst", "adoc", "log", "diff", "patch", "json", "jsonl",
    "jsonc", "json5", "yaml", "yml", "toml", "ini", "cfg", "conf", "xml", "lock", "rs", "c", "h",
    "cc", "cpp", "cxx", "hh", "hpp", "m", "mm", "swift", "go", "java", "kt", "scala", "cs", "ts",
    "tsx", "vue", "svelte", "css", "scss", "sass", "less", "sql", "graphql", "proto", "zig",
    "dart", "tex", "cmake", "nix", "tf", "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff",
    "heic", "avif", "ico", "svg", "pdf", "html", "htm",
];
/// Windows may run these with their interpreter.
const SHOWN_OFF_WINDOWS: &[&str] = &[
    "js", "mjs", "cjs", "jsx", "rb", "pl", "php", "lua", "hs", "ex", "exs", "erl",
];
/// Windows would run `readme.exe` for a `readme` beside it.
const SHOWN_NAMES_OFF_WINDOWS: &[&str] = &[
    "readme",
    "license",
    "changelog",
    "makefile",
    "dockerfile",
    "justfile",
    "gemfile",
    ".gitignore",
    ".gitattributes",
    ".editorconfig",
];

/// `path` is a real path. `None` for what is neither a file nor a folder.
fn action_for(path: &Path, meta: &Metadata) -> Option<FileAction> {
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase());
    if meta.is_dir() {
        // macOS opens a package (`.app`, `.workflow`) as a program or a document. One may lack
        // the extension, but not `Contents`.
        let package = extension.is_some()
            || (cfg!(target_os = "macos") && fs::symlink_metadata(path.join("Contents")).is_ok());
        return Some(if package {
            FileAction::Reveal
        } else {
            FileAction::OpenFolder
        });
    }
    if !meta.is_file() {
        return None;
    }
    let shown = match extension.as_deref() {
        Some(extension) => {
            SHOWN.contains(&extension)
                || (cfg!(not(windows)) && SHOWN_OFF_WINDOWS.contains(&extension))
        }
        None => path.file_name().is_some_and(|name| {
            let name = name.to_string_lossy().to_lowercase();
            cfg!(not(windows)) && SHOWN_NAMES_OFF_WINDOWS.contains(&name.as_str())
        }),
    };
    Some(if shown && !may_run(meta) {
        FileAction::Open
    } else {
        FileAction::Reveal
    })
}

#[cfg(unix)]
fn may_run(meta: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn may_run(_: &Metadata) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn only_what_an_app_shows_is_opened_and_no_network_folder_is_reached()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = fs::canonicalize(std::env::temp_dir())?
            .join(format!("termoth-path-links-{}", std::process::id()));
        fs::create_dir_all(root.join("src"))?;
        fs::create_dir_all(root.join("share"))?;
        fs::create_dir_all(root.join("Tool.app"))?;
        let root = Folder(root);
        let at = |name: &str| root.0.join(name);
        for name in [
            "src/a.rs",
            "run.command",
            "run.sh",
            "tool.txt",
            "page.html",
            "share/a.txt",
        ] {
            fs::write(at(name), "")?;
        }
        fs::set_permissions(at("tool.txt"), fs::Permissions::from_mode(0o755))?;
        symlink(at("run.command"), at("notes.txt"))?;
        symlink("src/a.rs", at("linked.command"))?;
        symlink("/net/host/a.txt", at("far.txt"))?;
        symlink("share", at("near"))?;
        symlink("loop.txt", at("loop.txt"))?;

        let cwd = root.0.to_str();
        let find = |text: &str| {
            find_past(text, cwd, cwd, vec![at("share")]).map(|file| (file.path, file.action))
        };
        let uri = format!("file://localhost{}/page.html", root.0.display());
        for (text, real, action) in [
            ("src/a.rs", "src/a.rs", FileAction::Open),
            ("~/src/../src/a.rs", "src/a.rs", FileAction::Open),
            (uri.as_str(), "page.html", FileAction::Open),
            ("./src", "src", FileAction::OpenFolder),
            ("Tool.app", "Tool.app", FileAction::Reveal),
            ("run.command", "run.command", FileAction::Reveal),
            ("run.sh", "run.sh", FileAction::Reveal),
            ("tool.txt", "tool.txt", FileAction::Reveal),
            // The real file decides, whatever the link is called.
            ("notes.txt", "run.command", FileAction::Reveal),
            ("linked.command", "src/a.rs", FileAction::Open),
        ] {
            assert_eq!(find(text), Some((at(real), action)), "{text}");
        }
        let other_host = format!("file://host{}/page.html", root.0.display());
        for text in [
            "missing.rs",
            "loop.txt",
            "far.txt",
            "share/a.txt",
            "near/a.txt",
            "//host/a.txt",
            "/net/host/a.txt",
            &other_host,
        ] {
            assert_eq!(find(text), None, "{text}");
        }
        // Refused by name, before any look at the disk.
        let limits = Limits {
            network: Vec::new(),
            volumes: Some(Vec::new()),
        };
        assert!(limits.refuse(Path::new("/net")) && limits.refuse(Path::new("/Network/x")));
        Ok(())
    }
}
