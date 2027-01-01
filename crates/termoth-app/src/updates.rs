//! Says when there is a newer Termoth: one installed over the running app, or one released on
//! GitHub. Nothing here downloads or installs anything.
//!
//! The release check is one anonymous `GET` of a fixed address. It runs the operating system's
//! `curl`, so that the app carries no HTTP or TLS stack of its own.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::Deserialize;

/// Wait after launch before the first scheduled check.
pub const FIRST_CHECK: Duration = Duration::from_secs(15);
/// Time between scheduled checks, whatever the last one found: a failure is not retried sooner.
pub const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// Time between looks at the installed bundle; the window getting focus looks too.
pub const BUNDLE_EVERY: Duration = Duration::from_secs(5 * 60);

const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/mussitech/termoth/releases/latest";
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;
/// A tag is `v` and three numbers; anything longer is not one.
const MAX_TAG_BYTES: usize = 32;
const MAX_PLIST_BYTES: u64 = 64 * 1024;
/// Written into the bundle's `Info.plist` by `cargo xtask bundle-macos`.
const BUILD_TIME_KEY: &str = "TermothBuildTime";

/// A released version, read strictly from a tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Release {
    number: (u32, u32, u32),
    /// The tag starts with `v`, which the page address repeats.
    v_prefix: bool,
}

impl Release {
    #[must_use]
    pub fn version(&self) -> String {
        let (major, minor, patch) = self.number;
        format!("{major}.{minor}.{patch}")
    }

    /// Built from the parsed numbers only, never taken from a response.
    #[must_use]
    pub fn page_url(&self) -> String {
        let prefix = if self.v_prefix { "v" } else { "" };
        format!(
            "{}/releases/tag/{prefix}{}",
            env!("CARGO_PKG_REPOSITORY"),
            self.version()
        )
    }

    /// SemVer precedence against the running version: a release is also above its own
    /// pre-releases.
    #[must_use]
    pub fn is_newer_than(&self, running: &str) -> bool {
        let running = running.split('+').next().unwrap_or_default();
        let (core, pre) = match running.split_once('-') {
            Some((core, _)) => (core, true),
            None => (running, false),
        };
        parse_core(core).is_some_and(|core| self.number > core || (pre && self.number == core))
    }
}

/// `MAJOR.MINOR.PATCH` in plain digits without leading zeros.
fn parse_core(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split('.').map(|part| {
        let plain = !part.is_empty()
            && part.len() <= 6
            && part.bytes().all(|b| b.is_ascii_digit())
            && (part.len() == 1 || !part.starts_with('0'));
        if plain {
            part.parse::<u32>().ok()
        } else {
            None
        }
    });
    let core = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(core)
}

/// What a tag names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    Release(Release),
    Prerelease,
    /// Not a version this app can read.
    Unreadable,
}

/// The tag is untrusted text: nothing of it is kept but three numbers and the `v`.
#[must_use]
pub fn parse_tag(tag: &str) -> Tag {
    if tag.len() > MAX_TAG_BYTES {
        return Tag::Unreadable;
    }
    let (rest, v_prefix) = match tag.strip_prefix('v') {
        Some(rest) => (rest, true),
        None => (tag, false),
    };
    if let Some((core, pre)) = rest.split_once('-') {
        let plain = !pre.is_empty()
            && pre
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
        return if plain && parse_core(core).is_some() {
            Tag::Prerelease
        } else {
            Tag::Unreadable
        };
    }
    match parse_core(rest) {
        Some(number) => Tag::Release(Release { number, v_prefix }),
        None => Tag::Unreadable,
    }
}

/// The check could not say what the latest release is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckFailed;

/// Reads the answer of the latest-release address. `None` is no release to offer.
///
/// # Errors
///
/// [`CheckFailed`] for any other status, and for a body or tag that cannot be read.
pub fn read_latest(status: u16, body: &[u8]) -> Result<Option<Release>, CheckFailed> {
    #[derive(Deserialize)]
    struct Latest {
        tag_name: String,
        #[serde(default)]
        draft: bool,
        #[serde(default)]
        prerelease: bool,
    }
    match status {
        200 => {}
        404 => return Ok(None),
        _ => return Err(CheckFailed),
    }
    let latest: Latest = serde_json::from_slice(body).map_err(|_| CheckFailed)?;
    if latest.draft || latest.prerelease {
        return Ok(None);
    }
    match parse_tag(&latest.tag_name) {
        Tag::Release(release) => Ok(Some(release)),
        Tag::Prerelease => Ok(None),
        Tag::Unreadable => Err(CheckFailed),
    }
}

/// `shortcut: the curl the system ships at its usual place, a setting when a system without it
/// asks for the check.`
fn curl_command() -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let mut command = Command::new(Path::new(&root).join("System32").join("curl.exe"));
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    {
        Command::new("/usr/bin/curl")
    }
}

/// Asks GitHub for the latest release. Blocks for up to ten seconds: not for the UI thread.
///
/// No token, cookie or identifier is sent, and no redirect is followed.
///
/// # Errors
///
/// [`CheckFailed`] when there is no usable answer.
pub fn fetch_latest() -> Result<Option<Release>, CheckFailed> {
    let mut child = curl_command()
        // First, so that no configuration file of the person adds to the request.
        .arg("-q")
        .args(["--silent", "--proto", "=https"])
        .args(["--connect-timeout", "5", "--max-time", "10"])
        .args(["--max-filesize", &MAX_RESPONSE_BYTES.to_string()])
        .args(["--user-agent", "Termoth"])
        .args(["--header", "Accept: application/vnd.github+json"])
        .args(["--write-out", "\n%{http_code}"])
        .arg(LATEST_RELEASE_URL)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| CheckFailed)?;
    // The status line follows the body.
    let limit = MAX_RESPONSE_BYTES + 8;
    let mut answer = Vec::new();
    let read = child.stdout.take().ok_or(CheckFailed).and_then(|stdout| {
        stdout
            .take(limit + 1)
            .read_to_end(&mut answer)
            .map_err(|_| CheckFailed)
    });
    let too_long = u64::try_from(answer.len()).map_or(true, |len| len > limit);
    if read.is_err() || too_long {
        // Best effort: it ends by its own timeout anyway.
        let _ = child.kill();
        let _ = child.wait();
        return Err(CheckFailed);
    }
    if !child.wait().map_err(|_| CheckFailed)?.success() {
        return Err(CheckFailed);
    }
    let split = answer
        .iter()
        .rposition(|&b| b == b'\n')
        .ok_or(CheckFailed)?;
    let (body, status) = answer.split_at(split);
    let status = std::str::from_utf8(status)
        .ok()
        .and_then(|status| status.trim().parse().ok())
        .ok_or(CheckFailed)?;
    read_latest(status, body)
}

/// What the top bar says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// A newer build is installed where this app was started from.
    Restart,
    /// GitHub has a newer release.
    Update(Release),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    NotChecked,
    Checking {
        /// The person asked, so the answer counts with the switch off.
        asked: bool,
    },
    Done,
    Failed,
}

/// What one window knows about newer versions.
#[derive(Debug, Default)]
pub struct Updates {
    phase: Phase,
    /// The newest release above this app's version that a check saw.
    found: Option<Release>,
    /// A newer build is installed over the running one.
    pub installed_newer: bool,
}

impl Updates {
    /// Whether to send a request now. With the switch off only the person can start one, and one
    /// runs at a time.
    pub fn begin(&mut self, enabled: bool, asked: bool) -> bool {
        if matches!(self.phase, Phase::Checking { .. }) || !(enabled || asked) {
            return false;
        }
        self.phase = Phase::Checking { asked };
        true
    }

    /// A failure keeps what an earlier check found.
    pub fn finish(
        &mut self,
        result: Result<Option<Release>, CheckFailed>,
        running: &str,
        enabled: bool,
    ) {
        let Phase::Checking { asked } = self.phase else {
            return;
        };
        if !(enabled || asked) {
            self.phase = Phase::NotChecked;
            return;
        }
        match result {
            Ok(latest) => {
                self.found = latest.filter(|release| release.is_newer_than(running));
                self.phase = Phase::Done;
            }
            Err(CheckFailed) => self.phase = Phase::Failed,
        }
    }

    pub fn switched_off(&mut self) {
        self.phase = Phase::NotChecked;
        self.found = None;
    }

    #[must_use]
    pub fn is_checking(&self) -> bool {
        matches!(self.phase, Phase::Checking { .. })
    }

    /// An installed build wins: restarting is all it takes.
    #[must_use]
    pub fn notice(&self) -> Option<Notice> {
        if self.installed_newer {
            Some(Notice::Restart)
        } else {
            self.found.map(Notice::Update)
        }
    }

    /// The line About shows beside the version.
    #[must_use]
    pub fn status_line(&self, enabled: bool) -> String {
        match (self.phase, self.found) {
            (Phase::Checking { .. }, _) => "Checking".to_owned(),
            (Phase::Failed, _) => "Could not check".to_owned(),
            (_, Some(release)) => format!("Update {}", release.version()),
            (Phase::Done, None) => "Up to date".to_owned(),
            (Phase::NotChecked, None) if enabled => "Not checked yet".to_owned(),
            (Phase::NotChecked, None) => "Off".to_owned(),
        }
    }
}

/// Which build a bundle's `Info.plist` describes; a greater one is newer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BundleBuild {
    version: (u32, u32, u32),
    /// Seconds since 1970 at bundling; zero for a bundle without the stamp.
    built: u64,
}

fn plist_string<'a>(plist: &'a str, key: &str) -> Option<&'a str> {
    let (_, rest) = plist.split_once(&format!("<key>{key}</key>"))?;
    let rest = rest.trim_start().strip_prefix("<string>")?;
    let (value, _) = rest.split_once("</string>")?;
    Some(value.trim())
}

#[must_use]
pub fn parse_bundle_build(plist: &str) -> Option<BundleBuild> {
    let version = plist_string(plist, "CFBundleShortVersionString")?;
    let version = version.split(['-', '+']).next()?;
    Some(BundleBuild {
        version: parse_core(version)?,
        built: plist_string(plist, BUILD_TIME_KEY)
            .and_then(|built| built.parse().ok())
            .unwrap_or(0),
    })
}

/// The `.app` this process was started from, by path: what is there now may be another build.
/// `None` outside a macOS bundle.
#[must_use]
pub fn running_bundle() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let macos = exe.parent().filter(|dir| dir.ends_with("Contents/MacOS"))?;
    let bundle = macos.parent()?.parent()?;
    (bundle.extension()? == "app").then(|| bundle.to_path_buf())
}

/// Reads what is installed at `bundle` without running any of it. `None` while it is missing,
/// half copied or unreadable.
#[must_use]
pub fn installed_build(bundle: &Path) -> Option<BundleBuild> {
    let contents = bundle.join("Contents");
    if !contents.join("MacOS").join("Termoth").is_file() {
        return None;
    }
    let plist = contents.join("Info.plist");
    // A pipe or device in its place would block the read.
    if !fs::metadata(&plist).ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    fs::File::open(plist)
        .ok()?
        .take(MAX_PLIST_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    parse_bundle_build(&text)
}
