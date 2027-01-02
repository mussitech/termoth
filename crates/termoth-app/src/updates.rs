//! Says when there is a newer Termoth: one installed over the running app, or one released on
//! GitHub. Nothing here downloads or installs anything.
//!
//! The release check is one anonymous `GET` of a fixed address. It runs the operating system's
//! `curl`, so that the app carries no HTTP or TLS stack of its own.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use serde::Deserialize;

use crate::before_save::Before;
use crate::state_persist::{UpdateChoice, read_update_choice, write_update_choice};

/// Wait after launch before the first scheduled check.
pub const FIRST_CHECK: Duration = Duration::from_secs(15);
/// Time between scheduled checks, whatever the last one found: a failure is not retried sooner.
pub const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// Time between looks at the installed bundle; the window getting focus looks too.
pub const BUNDLE_EVERY: Duration = Duration::from_secs(5 * 60);
/// Time between the two reads that must agree before a bundle counts: one being copied changes.
pub const BUNDLE_SETTLE: Duration = Duration::from_secs(3);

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

/// The variables `curl` gets back; nothing else of the app's environment reaches it.
const CURL_ENV: &[&str] = &[
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    #[cfg(windows)]
    "SystemRoot",
];

/// `shortcut: the curl the system ships at its usual place, a setting when a system without it
/// asks for the check.`
fn curl_command() -> Command {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let mut command = Command::new(Path::new(&root).join("System32").join("curl.exe"));
        command.creation_flags(CREATE_NO_WINDOW);
        command
    };
    #[cfg(not(windows))]
    let mut command = Command::new("/usr/bin/curl");
    command.env_clear();
    for name in CURL_ENV {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

#[derive(Debug, Default)]
struct InFlight {
    cancelled: bool,
    child: Option<Child>,
}

/// Stops one request from another thread.
#[derive(Debug, Clone, Default)]
pub struct CancelHandle(Arc<Mutex<InFlight>>);

impl CancelHandle {
    fn lock(&self) -> MutexGuard<'_, InFlight> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Kills the process, which ends the read of its answer.
    pub fn cancel(&self) {
        let mut flight = self.lock();
        flight.cancelled = true;
        if let Some(child) = flight.child.as_mut() {
            // It may have ended on its own.
            let _ = child.kill();
        }
    }

    fn hold(&self, mut child: Child) {
        let mut flight = self.lock();
        if flight.cancelled {
            let _ = child.kill();
        }
        flight.child = Some(child);
    }

    fn wait(&self) -> Result<ExitStatus, CheckFailed> {
        let child = self.lock().child.take();
        child.ok_or(CheckFailed)?.wait().map_err(|_| CheckFailed)
    }
}

/// Asks GitHub for the latest release. Blocks for up to ten seconds: not for the UI thread.
///
/// No token, cookie or identifier is sent, and no redirect is followed.
///
/// # Errors
///
/// [`CheckFailed`] when there is no usable answer, or `cancel` stopped it.
pub fn fetch_latest(cancel: &CancelHandle) -> Result<Option<Release>, CheckFailed> {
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
    let stdout = child.stdout.take();
    cancel.hold(child);
    // The status line follows the body.
    let limit = MAX_RESPONSE_BYTES + 8;
    let mut answer = Vec::new();
    let read = stdout.ok_or(CheckFailed).and_then(|stdout| {
        stdout
            .take(limit + 1)
            .read_to_end(&mut answer)
            .map_err(|_| CheckFailed)
    });
    let too_long = u64::try_from(answer.len()).map_or(true, |len| len > limit);
    if read.is_err() || too_long {
        cancel.cancel();
        // Reaps it; the answer is refused whatever it says.
        let _ = cancel.wait();
        return Err(CheckFailed);
    }
    if !cancel.wait()?.success() {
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

/// The "Check for updates" switch of one window. The file is the choice; `refresh` reads it.
#[derive(Debug)]
pub struct CheckSwitch {
    path: Option<PathBuf>,
    choice: UpdateChoice,
    /// The person's last choice when it could not be saved: it holds in this window. With it,
    /// what was saved then, `None` with nowhere to save.
    failed: Option<(bool, Option<Before>)>,
}

impl CheckSwitch {
    /// `None` is a system with no place to save the choice.
    #[must_use]
    pub fn new(path: Option<PathBuf>) -> Self {
        let mut switch = Self {
            path,
            choice: UpdateChoice::On,
            failed: None,
        };
        switch.refresh();
        switch
    }

    /// Takes what another window or process saved: saved since a failed save, it is the later
    /// choice.
    pub fn refresh(&mut self) {
        self.failed
            .take_if(|(_, before)| before.as_ref().and_then(Before::replaced) == Some(true));
        self.choice = self
            .path
            .as_deref()
            .map_or(UpdateChoice::On, read_update_choice);
    }

    #[must_use]
    pub fn enabled(&self) -> bool {
        match &self.failed {
            Some((on, _)) => *on,
            None => self.choice == UpdateChoice::On,
        }
    }

    /// Saves at once, unless the file already says so.
    pub fn set(&mut self, on: bool) {
        let wanted = if on {
            UpdateChoice::On
        } else {
            UpdateChoice::Off
        };
        let saved = self.path.as_deref().is_some_and(|path| {
            read_update_choice(path) == wanted
                || match write_update_choice(path, on) {
                    Ok(()) => true,
                    Err(err) => {
                        tracing::warn!(kind = err.kind(), "could not save the update check choice");
                        false
                    }
                }
        });
        self.failed = (!saved).then(|| (on, self.path.clone().map(Before::of)));
        self.refresh();
    }

    /// Tries a failed save again. `true` when nothing waits any more.
    pub fn retry(&mut self) -> bool {
        if self.failed.is_none() {
            return false;
        }
        self.refresh();
        if let Some((on, Some(before))) = &self.failed
            && before.replaced() == Some(false)
        {
            self.set(*on);
        }
        self.failed.is_none()
    }

    /// What to say beside the switch when it is not the saved choice.
    #[must_use]
    pub fn problem(&self) -> Option<&'static str> {
        match &self.failed {
            Some((true, Some(_))) => Some("Could not save. On until you quit; trying again."),
            Some((false, Some(_))) => Some("Could not save. Off until you quit; trying again."),
            Some((true, None)) => Some("No folder to save to. On until you quit."),
            Some((false, None)) => {
                Some("No folder to save to. Off until you quit; the next launch may check again.")
            }
            None if self.choice == UpdateChoice::Unreadable => {
                Some("The saved choice cannot be read, so nothing is sent on its own.")
            }
            None => None,
        }
    }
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

/// A check to send, and the number its answer comes back with.
#[derive(Debug, Clone)]
pub struct Request {
    pub ticket: u64,
    pub cancel: CancelHandle,
}

/// What one window knows about newer versions.
#[derive(Debug, Default)]
pub struct Updates {
    phase: Phase,
    /// The newest release above this app's version that a check saw.
    found: Option<Release>,
    /// A newer build is installed over the running one.
    pub installed_newer: bool,
    /// The number of the latest request.
    ticket: u64,
    in_flight: Option<CancelHandle>,
}

impl Updates {
    /// Whether to send a request now. With the switch off only the person can start one, and one
    /// runs at a time.
    pub fn begin(&mut self, enabled: bool, asked: bool) -> Option<Request> {
        if matches!(self.phase, Phase::Checking { .. }) || !(enabled || asked) {
            return None;
        }
        self.phase = Phase::Checking { asked };
        self.ticket = self.ticket.wrapping_add(1);
        let cancel = CancelHandle::default();
        self.in_flight = Some(cancel.clone());
        Some(Request {
            ticket: self.ticket,
            cancel,
        })
    }

    /// A failure keeps what an earlier check found. The answer to a stopped request is dropped.
    pub fn finish(
        &mut self,
        ticket: u64,
        result: Result<Option<Release>, CheckFailed>,
        running: &str,
        enabled: bool,
    ) {
        let Phase::Checking { asked } = self.phase else {
            return;
        };
        if ticket != self.ticket {
            return;
        }
        self.in_flight = None;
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

    /// Stops the request in flight and forgets what checks found.
    pub fn switched_off(&mut self) {
        if let Some(request) = self.in_flight.take() {
            request.cancel();
        }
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
        if self.installed_newer {
            return "Restart to update".to_owned();
        }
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

/// One read of an installed bundle. Two that are equal, some seconds apart, are a bundle at
/// rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleLook {
    pub build: BundleBuild,
    executable_len: u64,
    executable_modified: SystemTime,
}

/// What both reads saw, if they saw the same.
#[must_use]
pub fn settled(first: Option<BundleLook>, second: Option<BundleLook>) -> Option<BundleLook> {
    first.filter(|look| second == Some(*look))
}

/// Another user's files are not something to start.
fn trusted_owner(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        meta.uid() == 0 || meta.uid() == termoth_daemon::current_effective_uid()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        true
    }
}

/// Reads what is installed at `bundle` without running any of it. `None` while it is missing,
/// incomplete, unreadable or owned by another user.
#[must_use]
pub fn look_at_bundle(bundle: &Path) -> Option<BundleLook> {
    let contents = bundle.join("Contents");
    let executable = fs::metadata(contents.join("MacOS").join("Termoth")).ok()?;
    let plist = contents.join("Info.plist");
    let plist_meta = fs::metadata(&plist).ok()?;
    // A pipe or device in its place would block the read.
    if !executable.is_file() || !plist_meta.is_file() {
        return None;
    }
    let directory = fs::metadata(bundle).ok()?;
    if ![&directory, &executable, &plist_meta]
        .into_iter()
        .all(trusted_owner)
    {
        return None;
    }
    let mut text = String::new();
    fs::File::open(plist)
        .ok()?
        .take(MAX_PLIST_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(BundleLook {
        build: parse_bundle_build(&text)?,
        executable_len: executable.len(),
        executable_modified: executable.modified().ok()?,
    })
}

/// How long the helper waits for this process to end before it gives up, as its script counts.
pub const RELAUNCHER_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Opens `bundle` again once this process has ended, giving up if it has not after about 30 s. The
/// paths are arguments, never part of the script, and of the app's environment only where the home,
/// state and runtime folders are reaches it.
///
/// # Errors
///
/// The helper could not be started.
pub fn start_relauncher(bundle: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        const SCRIPT: &str = "n=0\n\
                              while /bin/kill -0 \"$1\" 2>/dev/null; do\n\
                              [ \"$n\" -lt 300 ] || exit 1\n\
                              n=$((n + 1))\n\
                              /bin/sleep 0.1\n\
                              done\n\
                              exec /usr/bin/open -n \"$2\"";
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", SCRIPT, "termoth-relaunch"])
            .arg(std::process::id().to_string())
            .arg(bundle)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Signals to the app's group must not end it.
            .process_group(0);
        for name in ["HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        // It outlives the app, so nothing waits for it.
        command.spawn().map(drop)
    }
    #[cfg(not(unix))]
    {
        let _ = bundle;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}
