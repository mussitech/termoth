//! Files and folders named in terminal output: which are links, and what a click does.
//!
//! Terminal output is hostile input. A path becomes a link only when it leads to something on a
//! local disk, and what a click does is decided on the real path, once for the card and once more
//! for the click. Only what an app merely shows is opened; the rest is selected in the file manager.

use std::ffi::OsString;
use std::fs::{self, File, Metadata};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gpui::Context;
use termoth_daemon::Volume;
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
/// A list of processes older than this is asked for again.
const PROCESSES_AGE: Duration = Duration::from_secs(1);
/// Bytes read to tell a text from a program.
const HEAD_BYTES: u64 = 4096;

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
        let Some(entry) = self.shared.read(cx).panes.get(&pane_id) else {
            return;
        };
        let canvas = entry.canvas.downgrade();
        let asked_at = Instant::now();
        let answer = if self.prints_local_paths(pane_id) == Some(true) {
            let (text, cwd) = (path.text.clone(), entry.cwd.clone());
            let home = self.shared.read(cx).home_dir.clone();
            off_thread(move || {
                find(
                    &text,
                    cwd.as_deref(),
                    home.as_deref(),
                    termoth_daemon::volumes(),
                )
            })
        } else {
            None
        };
        // The click that may follow is decided on a newer list of processes.
        if let Some(monitor) = self.monitor.as_ref()
            && self.processes_are_old()
        {
            monitor.refresh_now();
        }
        let path = path.clone();
        cx.spawn(async move |this, cx| {
            // `None` while it cannot be told.
            let found = match answer {
                Some(answer) => answer.recv().await.ok(),
                None => None,
            };
            // A closed window or pane needs no answer.
            let _ = this.update(cx, |view, cx| {
                let found = match view.prints_local_paths(pane_id) {
                    Some(true) => found,
                    // A "no" from an old list is not kept: what ran there may have ended.
                    Some(false) => (!view.processes_are_old()).then_some(None),
                    None => None,
                };
                if let Some(Some(file)) = found.as_ref()
                    && shown.as_ref() == Some(file)
                    && asked_at.elapsed() < CLICK_LIMIT
                {
                    match file.action {
                        FileAction::Open => cx.open_with_system(&file.path),
                        FileAction::OpenFolder => cx.open_with_system(&as_folder(&file.path)),
                        FileAction::Reveal => cx.reveal_path(&file.path),
                    }
                }
                let _ = canvas.update(cx, |canvas, cx| match found {
                    Some(file) => canvas.path_answered(&path, file, cx),
                    None => canvas.path_unanswered(&path, cx),
                });
            });
        })
        .detach();
    }

    fn processes_are_old(&self) -> bool {
        self.monitor_state
            .sample_age()
            .is_none_or(|age| age >= PROCESSES_AGE)
    }

    /// Whether a path printed in the pane is one of this machine. `None` while its processes are
    /// unknown.
    fn prints_local_paths(&self, pane_id: PaneId) -> Option<bool> {
        let usage = self.monitor_state.pane_usage(pane_id)?;
        (usage.process_count > 0).then_some(!usage.shows_another_place)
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

/// What `text` leads to, read in `cwd`. `volumes` is what the system says is mounted. Without it,
/// `home` says which volume may be used.
fn find(
    text: &str,
    cwd: Option<&str>,
    home: Option<&str>,
    volumes: Option<Vec<Volume>>,
) -> Option<FileLink> {
    // Linux mounts a network folder anywhere, so there nothing is safe without the table.
    if cfg!(target_os = "linux") && volumes.is_none() {
        return None;
    }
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
        volumes,
        only: None,
    };
    if limits.volumes.is_none() {
        // A volume may be a network share. Only the home folder's is looked at.
        let only = home
            .and_then(|home| volume(&limits.real_path(&home)?))
            .into_iter()
            .collect();
        limits.only = Some(only);
    }

    let path = limits.real_path(&printed)?;
    path.to_str()?;
    let action = action_for(&path, &fs::symlink_metadata(&path).ok()?)?;
    Some(FileLink { path, action })
}

/// A part of a path, as it was first read. Windows would read a name such as `Z:a.txt` as a drive
/// if it were parsed again on its own.
enum Step {
    Up,
    /// A drive or the root.
    Root(OsString),
    Name(OsString),
}

/// Where a path may not lead. Every step is checked before the disk is asked about it.
struct Limits {
    volumes: Option<Vec<Volume>>,
    /// Without a table, the volumes that may be used, or `None` for any.
    only: Option<Vec<String>>,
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
            match step {
                Step::Up => {
                    real.pop();
                    continue;
                }
                Step::Root(root) => {
                    real.push(root);
                    if self.refuse(&real) {
                        return None;
                    }
                    continue;
                }
                Step::Name(name) => {
                    // `C:name` starts from a folder that only Windows knows.
                    if !real.has_root() || (cfg!(windows) && reads_otherwise(&name)) {
                        return None;
                    }
                    real.push(name);
                }
            }
            if self.refuse(&real) {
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
        let folders = folders(path);
        let first = folders.first().map_or("", String::as_str);
        // The last three of the first list are other ways into any folder on macOS.
        let automounted = ["net", "network", "afs", ".vol", ".nofollow", ".resolve"]
            .contains(&first)
            || (cfg!(target_os = "macos") && first == "home");
        // The disk may fold such a letter into an ASCII one, as `\u{17f}` into `s`.
        let unsure = if first == "system" { 3 } else { 1 };
        let may_read_otherwise =
            cfg!(target_os = "macos") && folders.iter().take(unsure).any(|name| !name.is_ascii());
        let other_volume = self
            .only
            .as_ref()
            .is_some_and(|allowed| volume(path).is_some_and(|volume| !allowed.contains(&volume)));
        automounted
            || may_read_otherwise
            || other_volume
            || (cfg!(windows) && volume(path).is_none())
            || self
                .volumes
                .as_ref()
                .is_some_and(|volumes| !on_local_volume(path, volumes))
    }
}

/// The parts of `path`, last first.
fn steps(path: &Path) -> Vec<Step> {
    // Windows gives the target of a link as `\\?\C:\...`.
    let plain = path
        .to_str()
        .filter(|_| cfg!(windows))
        .and_then(|text| text.strip_prefix(r"\\?\"))
        .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
        .map_or(path, Path::new);
    let mut steps: Vec<Step> = plain
        .components()
        .filter_map(|part| match part {
            Component::CurDir => None,
            Component::ParentDir => Some(Step::Up),
            Component::Prefix(_) | Component::RootDir => {
                Some(Step::Root(part.as_os_str().to_owned()))
            }
            Component::Normal(name) => Some(Step::Name(name.to_owned())),
        })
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

/// The names of `path` in lower case.
fn folders(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    // The same folders under another name on macOS.
    while names.iter().take(3).eq(["system", "volumes", "data"]) {
        names.drain(..3);
    }
    names
}

/// The drive on Windows, the folder in `/Volumes` on macOS.
fn volume(path: &Path) -> Option<String> {
    if cfg!(windows) {
        return match path.components().next()? {
            Component::Prefix(prefix) if matches!(prefix.kind(), std::path::Prefix::Disk(_)) => {
                Some(prefix.as_os_str().to_string_lossy().to_lowercase())
            }
            _ => None,
        };
    }
    let mut folders = folders(path).into_iter();
    (cfg!(target_os = "macos") && folders.next()? == "volumes")
        .then(|| folders.next())
        .flatten()
}

/// Whether `path` is on a disk of this machine, by the table alone. On Windows its drive has to be
/// one of the local ones. Elsewhere it may not be at or below any volume that is not local.
fn on_local_volume(path: &Path, volumes: &[Volume]) -> bool {
    if cfg!(windows) {
        let drive = volume(path);
        return drive.is_some()
            && volumes
                .iter()
                .any(|mounted| mounted.local && volume(&mounted.point) == drive);
    }
    let names = folders(path);
    // macOS folds some letters outside ASCII into others and into ASCII ones, so such a name may
    // be any name.
    let may_be = |mounted: &String, name: &String| {
        mounted == name || (cfg!(target_os = "macos") && !(mounted.is_ascii() && name.is_ascii()))
    };
    !volumes
        .iter()
        .filter(|mounted| !mounted.local)
        .any(|mounted| {
            let point = folders(&mounted.point);
            point.len() <= names.len() && point.iter().zip(&names).all(|(a, b)| may_be(a, b))
        })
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
            || (cfg!(target_os = "macos") && fs::symlink_metadata(path.join("Contents")).is_ok())
            || opens_by_attribute(path);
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
    Some(
        if shown
            && !may_run(meta)
            && !opens_by_attribute(path)
            && !opens_by_content(path, extension.as_deref().unwrap_or_default())
        {
            FileAction::Open
        } else {
            FileAction::Reveal
        },
    )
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

/// Linux may pick the app by the first bytes, whatever the name says. Elsewhere the name decides,
/// and reading could fetch a file that is only in the cloud.
fn opens_by_content(path: &Path, extension: &str) -> bool {
    cfg!(target_os = "linux") && head(path).is_none_or(|head| !reads_as(&head, extension))
}

/// Whether the first bytes are those of the type the name says: its signature for an image or a
/// PDF, and plain text for the rest.
fn reads_as(head: &[u8], extension: &str) -> bool {
    let starts = |signatures: &[&[u8]]| signatures.iter().any(|magic| head.starts_with(magic));
    let holds = |at: usize, names: &[&[u8]]| {
        head.get(at..)
            .is_some_and(|rest| names.iter().any(|name| rest.starts_with(name)))
    };
    match extension {
        "png" => starts(&[b"\x89PNG\r\n\x1a\n"]),
        "jpg" | "jpeg" => starts(&[b"\xff\xd8\xff"]),
        "gif" => starts(&[b"GIF87a", b"GIF89a"]),
        "webp" => starts(&[b"RIFF"]) && holds(8, &[b"WEBP"]),
        "bmp" => starts(&[b"BM"]),
        "tif" | "tiff" => starts(&[b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"]),
        "heic" => {
            holds(4, &[b"ftyp"])
                && holds(
                    8,
                    &[
                        b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1",
                    ],
                )
        }
        "avif" => holds(4, &[b"ftyp"]) && holds(8, &[b"avif", b"avis", b"mif1"]),
        "ico" => starts(&[b"\0\0\x01\0"]),
        "pdf" => starts(&[b"%PDF-"]),
        _ => reads_as_text(head, extension),
    }
}

/// Whether the first bytes are UTF-8 with no control character that a text has no use for, and
/// do not start like something a handler runs. A program or an archive may hold no NUL there.
fn reads_as_text(head: &[u8], extension: &str) -> bool {
    let valid = match std::str::from_utf8(head) {
        Ok(_) => head.len(),
        // The end of the read may cut a character.
        Err(error)
            if error.error_len().is_none() && u64::try_from(head.len()) == Ok(HEAD_BYTES) =>
        {
            error.valid_up_to()
        }
        Err(_) => return false,
    };
    let Some(Ok(text)) = head.get(..valid).map(std::str::from_utf8) else {
        return false;
    };
    let plain = text.chars().all(|character| {
        !character.is_control() || matches!(character, '\t' | '\n' | '\r' | '\x0c' | '\x1b')
    });
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // A Windows program, an archive such as a JAR, and a script under another name. `#![` opens a
    // Rust attribute and names no interpreter.
    let other = text.starts_with("MZ")
        || text.starts_with("PK")
        || (text.starts_with("#!")
            && !text.starts_with("#![")
            && !SHOWN_OFF_WINDOWS.contains(&extension));
    // Blank lines and comments may come before the first group of a desktop entry.
    let desktop_entry = text
        .lines()
        .map(str::trim_start)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .is_some_and(|line| {
            line.starts_with("[Desktop Entry]") || line.starts_with("[KDE Desktop Entry]")
        });
    // Java Web Start runs what such a document names.
    plain && !other && !desktop_entry && !text.contains("<jnlp")
}

/// The first [`HEAD_BYTES`] of a file. `None` when what is there now is not a file to read.
fn head(path: &Path) -> Option<Vec<u8>> {
    let file = open_to_read(path)?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut head = Vec::new();
    file.take(HEAD_BYTES).read_to_end(&mut head).ok()?;
    Some(head)
}

/// A FIFO or a link put in the file's place since it was looked at neither blocks nor leads away.
#[cfg(unix)]
fn open_to_read(path: &Path) -> Option<File> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    open(path, flags, Mode::empty()).ok().map(File::from)
}

#[cfg(not(unix))]
fn open_to_read(path: &Path) -> Option<File> {
    File::open(path).ok()
}

/// Whether something attached to the file or folder may choose what opens: an app by name, or the
/// mark of an alias. Also when it cannot be read.
#[cfg(target_os = "macos")]
fn opens_by_attribute(path: &Path) -> bool {
    let mut names = [0; 4096];
    let Ok(len) = rustix::fs::listxattr(path, &mut names) else {
        return true;
    };
    names
        .get(..len)
        .unwrap_or_default()
        .split(|byte| *byte == 0)
        .any(|name| match name {
            b"com.apple.LaunchServices.OpenWith" | b"com.apple.ResourceFork" => true,
            b"com.apple.FinderInfo" => !holds_only_a_colour(path),
            _ => false,
        })
}

#[cfg(not(target_os = "macos"))]
fn opens_by_attribute(_: &Path) -> bool {
    false
}

/// A Finder tag also sets the three colour bits here. Any other bit may mark an alias or a package.
#[cfg(target_os = "macos")]
fn holds_only_a_colour(path: &Path) -> bool {
    const COLOUR: u8 = 0x0e;
    let mut info = [0; 32];
    rustix::fs::getxattr(path, "com.apple.FinderInfo", &mut info) == Ok(info.len())
        && info
            .iter()
            .enumerate()
            .all(|(at, byte)| *byte == 0 || (at == 9 && byte & !COLOUR == 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_what_an_app_shows_is_opened_and_no_network_folder_is_reached()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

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
        fs::write(at("LICENSE"), "\x7fELF")?;
        fs::set_permissions(at("tool.txt"), fs::Permissions::from_mode(0o755))?;
        symlink(at("run.command"), at("notes.txt"))?;
        symlink("src/a.rs", at("linked.command"))?;
        symlink("/net/host/a.txt", at("far.txt"))?;
        symlink("share", at("near"))?;
        symlink("loop.txt", at("loop.txt"))?;

        let cwd = root.0.to_str();
        let volume = |point, local| Volume { point, local };
        let volumes = [volume(PathBuf::from("/"), true), volume(at("share"), false)];
        let find = |text: &str| {
            find(text, cwd, cwd, Some(volumes.to_vec())).map(|file| (file.path, file.action))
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
            (
                "LICENSE",
                "LICENSE",
                if cfg!(target_os = "linux") {
                    FileAction::Reveal
                } else {
                    FileAction::Open
                },
            ),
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
            volumes: None,
            only: Some(Vec::new()),
        };
        for path in ["/net", "/Network/x", "/system/volumes/DATA/net/x"] {
            assert!(limits.refuse(Path::new(path)), "{path}");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_volume_that_is_not_local_is_refused_also_inside_a_local_one() {
        let volume = |point: &str, local| Volume {
            point: PathBuf::from(point),
            local,
        };
        let volumes = [
            volume("/", true),
            volume("/mnt/disk", true),
            volume("/mnt/disk/share", false),
        ];
        for (path, local) in [
            ("/srv/a.txt", true),
            ("/mnt/disk/a.txt", true),
            ("/mnt/disk/share", false),
            ("/mnt/disk/share/a.txt", false),
        ] {
            assert_eq!(on_local_volume(Path::new(path), &volumes), local, "{path}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn content_that_is_something_else_is_only_revealed() -> Result<(), Box<dyn std::error::Error>> {
        let root = fs::canonicalize(std::env::temp_dir())?
            .join(format!("termoth-path-content-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let root = Folder(root);
        let file = root.0.join("logo.png");
        let action = || action_for(&file, &fs::symlink_metadata(&file).ok()?);

        fs::write(&file, b"\x89PNG\r\n\x1a\n")?;
        assert_eq!(action(), Some(FileAction::Open));
        fs::write(&file, b"PK\x03\x04")?;
        assert_eq!(action(), Some(FileAction::Reveal));

        // The read ends in the middle of a character.
        let mut cut = b"a".repeat(4095);
        cut.push(0xc3);
        for (head, extension, text) in [
            ("plain\ttext \u{e9}\r\n\x1b[0m\x0c".as_bytes(), "txt", true),
            (cut.as_slice(), "txt", true),
            (b"a\xc3", "txt", false),
            (b"caf\xe9", "txt", false),
            (b"a\x01", "txt", false),
            (b"PK is text with no NUL", "txt", false),
            (b"#!/bin/sh\n", "txt", false),
            (b"#![no_std]\n", "rs", true),
            (b"#!/usr/bin/env node\n", "js", true),
            (b"\xef\xbb\xbf\n# a\n\n[Desktop Entry]\n", "txt", false),
            (b"[KDE Desktop Entry]\n", "txt", false),
            (b"<?xml version=\"1.0\"?>\n<jnlp>", "xml", false),
        ] {
            assert_eq!(reads_as(head, extension), text, "{head:?}");
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_that_names_its_own_app_is_only_revealed() -> Result<(), Box<dyn std::error::Error>> {
        use rustix::fs::{XattrFlags, setxattr};

        let root = fs::canonicalize(std::env::temp_dir())?
            .join(format!("termoth-path-attributes-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let root = Folder(root);
        let file = root.0.join("a.txt");
        fs::write(&file, "")?;
        let action = || action_for(&file, &fs::symlink_metadata(&file).ok()?);

        let mut info = [0; 32];
        info[9] = 0x0e;
        setxattr(&file, "com.apple.FinderInfo", &info, XattrFlags::empty())?;
        assert_eq!(action(), Some(FileAction::Open));
        info[8] = 0x80;
        setxattr(&file, "com.apple.FinderInfo", &info, XattrFlags::empty())?;
        assert_eq!(action(), Some(FileAction::Reveal));

        fs::remove_file(&file)?;
        fs::write(&file, "")?;
        let open_with = "com.apple.LaunchServices.OpenWith";
        setxattr(&file, open_with, b"x", XattrFlags::empty())?;
        assert_eq!(action(), Some(FileAction::Reveal));
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn names_that_windows_reads_otherwise_are_refused() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("termoth-path-links-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let root = Folder(root);
        for name in ["a.txt", "a.txt:b", "run.js"] {
            fs::write(root.0.join(name), "")?;
        }
        let cwd = root.0.to_str().ok_or("not text")?;
        let find = |text: &str| {
            find(text, Some(cwd), Some(cwd), termoth_daemon::volumes()).map(|file| file.action)
        };
        assert_eq!(find("a.txt"), Some(FileAction::Open));
        assert_eq!(find("run.js"), Some(FileAction::Reveal));

        // Read as a drive, this name leads to a file that exists: tests run in the crate's folder.
        let here = std::env::current_dir()?;
        let drive = here
            .to_str()
            .and_then(|here| here.get(..1))
            .ok_or("no drive")?;
        assert!(Path::new(&format!("{drive}:Cargo.toml")).exists());
        for text in [
            format!("file:///{cwd}/{drive}%3ACargo.toml"),
            "a.txt:b".to_owned(),
            "a.txt.".to_owned(),
            format!(r"\\?\{cwd}\a.txt"),
        ] {
            assert_eq!(find(&text), None, "{text}");
        }
        Ok(())
    }
}
