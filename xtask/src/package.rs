//! `cargo xtask package`: builds the release binaries for the host and archives them.
//!
//! Nothing is installed or published. The command ships only what its own clean build produced,
//! refuses binaries that still carry local build paths, and swaps a complete
//! `<out>/termoth-<version>-<os>-<arch>/` folder (archive plus `SHA256SUMS`) into place. It
//! downloads nothing itself; on Linux, until a library digest is pinned, `termoth-vt-sys` fetches
//! the digest-pinned `libghostty-vt` sources and builds them.

mod nested;
mod scan;

use super::*;
use nested::{
    Toolchain, build_binaries, cargo_home, check_cargo_config, check_dependencies, path_remaps,
};
use scan::scan_for_prefixes;

const SUMS_FILE: &str = "SHA256SUMS";
const APP_ID: &str = "tech.mussi.termoth";
/// Held while an output directory is being written.
const LOCK_FILE: &str = ".termoth-package.lock";
/// Held while building; also proves the build directory belongs to this tool, so its compiled
/// output may be deleted. An output directory's lock must not count as that proof.
const BUILD_LOCK_FILE: &str = ".termoth-package-build";
const MARKER_FILE: &str = ".termoth-package";
const MARKER_TEXT: &str = "created by cargo xtask package\n";
const STAGE_PREFIX: &str = ".termoth-package.stage.";
const OLD_PREFIX: &str = ".termoth-package.old.";
const RUNTIME_LIBRARIES_FILE: &str = "RUNTIME_LIBRARIES.txt";
const SOURCE_FILE: &str = "SOURCE.txt";
const VT_OVERRIDES: &[&str] = &[
    "TERMOTH_VT_PREBUILT_DIR",
    "TERMOTH_VT_FROM_SOURCE",
    "TERMOTH_VT_ARTIFACT_URL",
    "TERMOTH_VT_ARTIFACT_SHA256",
];
const CONPTY_OVERRIDES: &[&str] = &["TERMOTH_CONPTY_NUPKG_URL", "TERMOTH_CONPTY_NUPKG_SHA256"];
const LICENSE_FILES: &[&[&str]] = &[
    &["LICENSE"],
    &["THIRD_PARTY_NOTICES.md"],
    &["assets", "fonts", "figtree", "OFL.txt"],
    &["assets", "fonts", "jetbrains-mono", "OFL.txt"],
    &["assets", "fonts", "nerd-symbols", "LICENSE"],
];
const CRATES: &[&str] = &[
    "termoth-app",
    "termoth-daemon",
    "termoth-cli",
    "termoth-hook",
];
const BINARIES: &[&str] = &["termoth-app", "termothd", "termoth", "termoth-hook"];
/// Only these binaries answer `--version`; `termothd` and `termoth-app` have no such flag.
const VERSIONED_BINARIES: &[&str] = &["termoth", "termoth-hook"];

/// A pinned archive that is already in the local cache and matched its checksum.
#[derive(Debug)]
struct CachedArchive {
    path: PathBuf,
    sha256: String,
}

/// The pinned `libghostty-vt` archive for the host target.
#[derive(Debug)]
struct CachedVt {
    archive: CachedArchive,
    spec: TargetSpec,
    version: String,
}

#[derive(Debug)]
struct Package {
    root: PathBuf,
    version: String,
    triple: &'static str,
    build_dir: PathBuf,
    toolchain: Toolchain,
    out_dir: PathBuf,
    /// Commit and tree state, read before anything was resolved from the checkout.
    source: String,
    /// `None` while no `libghostty-vt` archive is pinned (Linux): it is built from source.
    vt: Option<CachedVt>,
    conpty: Option<CachedArchive>,
}

impl Package {
    fn profile_dir(&self) -> PathBuf {
        self.build_dir.join(self.triple).join("release")
    }
}

pub(super) fn cmd_package(args: &[String]) -> Result<(), Box<dyn Error>> {
    let out_arg = match args {
        [] => None,
        [flag, value] if flag == "--out" && !value.trim().is_empty() => Some(PathBuf::from(value)),
        _ => return Err("usage: cargo xtask package [--out <dir>]".into()),
    };

    let root = workspace_root()?;
    let target_dir = std::path::absolute(
        non_empty_env("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from),
    )?;
    let out_dir = normalize_out_dir(&out_arg.unwrap_or_else(|| target_dir.join("package")))?;
    // Read first: a checkout that moves at any later point is refused after staging.
    let source = source_state(&root, &out_dir);
    print!("Source:\n{source}");

    let version = workspace_version(&root)?;
    check_metadata_versions(&root, &version)?;

    let toolchain = Toolchain::resolve(&root)?;

    let triple = default_host_target()?;
    let build_dir = target_dir.join("package-build");
    let vt = cached_vt(&root, triple)?;
    let conpty = if cfg!(windows) {
        Some(cached_conpty()?)
    } else {
        None
    };
    check_cargo_config(&root, &cargo_home(&root)?, triple)?;
    let package = Package {
        root,
        version,
        triple,
        build_dir,
        toolchain,
        out_dir,
        source,
        vt,
        conpty,
    };
    check_dependencies(&package)?;

    let name = format!(
        "termoth-{}-{}-{}",
        package.version,
        env::consts::OS,
        triple.split('-').next().unwrap_or(env::consts::ARCH)
    );
    let archive_name = archive_file_name(&name);

    // Both locks are held until the package is published, so a second run cannot rebuild under
    // our feet. The output is checked before anything in the build directory is deleted.
    let _build_lock = lock_build_dir(&package.build_dir)?;
    let output = Output::open(&package.out_dir, &package.build_dir, &name, &archive_name)?;
    clean_build_dir(&package)?;
    build_binaries(&package)?;

    let archive =
        output.publish(|work, archive| stage_and_archive(&package, &name, work, archive))?;
    println!("Packaged -> {}", archive.display());
    println!(
        "Checksums -> {}",
        archive.with_file_name(SUMS_FILE).display()
    );
    Ok(())
}

/// Which source is being packaged. Informational: a dirty tree is not refused. What this command
/// itself wrote into `out_dir` does not count.
pub(super) fn source_state(root: &Path, out_dir: &Path) -> String {
    // Missing before the first run, when there is nothing of ours to skip.
    let out = fs::canonicalize(out_dir).ok();
    source_state_skipping(root, |path| {
        let Some(out) = &out else {
            return false;
        };
        let first = path
            .strip_prefix(out)
            .ok()
            .and_then(|p| p.components().next());
        first.is_some_and(|first| first.as_os_str() == LOCK_FILE || has_marker(&out.join(first)))
    })
}

/// [`source_state`], where `own` tells which untracked files the caller wrote itself.
pub(super) fn source_state_skipping(root: &Path, own: impl Fn(&Path) -> bool) -> String {
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        // A global ignore file must not hide an untracked source file.
        command
            .args(["--no-optional-locks", "-c", "core.excludesFile=", "-C"])
            .arg(root)
            .args(args);
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
        ] {
            command.env_remove(name);
        }
        command
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    // A copy without its own repository would otherwise report the one around it.
    let own_repository = git(&["rev-parse", "--show-toplevel"]).is_some_and(
        |top| matches!((fs::canonicalize(top), fs::canonicalize(root)), (Ok(a), Ok(b)) if a == b),
    );
    let git = |args: &[&str]| own_repository.then(|| git(args)).flatten();
    let commit = git(&["rev-parse", "HEAD"]);
    let top = fs::canonicalize(root).ok();
    let skipped = |entry: &str| {
        let (Some(path), Some(top)) = (entry.strip_prefix("?? "), &top) else {
            return false;
        };
        own(&top.join(path))
    };
    // `all` lists files one by one, and also overrides a configuration that hides them.
    let status = git(&["status", "--porcelain", "-z", "--untracked-files=all"]);
    let state = status.map(
        |changes| match changes.split_terminator('\0').all(skipped) {
            true => "clean",
            false => "dirty",
        },
    );
    format!(
        "commit {}\ntree {}\n",
        commit.as_deref().unwrap_or("unknown"),
        state.unwrap_or("unknown")
    )
}

fn archive_file_name(name: &str) -> String {
    let extension = if cfg!(windows) { "zip" } else { "tar.gz" };
    format!("{name}.{extension}")
}

/// Strips trailing separators first: `symlink_metadata("link/")` would follow the link.
fn normalize_out_dir(raw: &Path) -> Result<PathBuf, Box<dyn Error>> {
    if raw
        .components()
        .any(|part| part == std::path::Component::ParentDir)
    {
        return Err("--out must not contain '..'".into());
    }
    let out: PathBuf = std::path::absolute(raw)?.components().collect();
    refuse_symlink_path(&out, "package output directory")?;
    Ok(out)
}

fn refuse_overrides(names: &[&str]) -> Result<(), Box<dyn Error>> {
    match names.iter().find(|name| env::var_os(name).is_some()) {
        Some(name) => Err(format!("unset {name}: package only ships pinned artifacts").into()),
        None => Ok(()),
    }
}

fn require_cached(
    path: PathBuf,
    sha256: &str,
    hint: &str,
) -> Result<CachedArchive, Box<dyn Error>> {
    if !is_regular_file_not_symlink(&path) || sha256_file(&path)? != sha256 {
        return Err(format!(
            "missing or corrupt cached artifact {}; {hint}",
            path.display()
        )
        .into());
    }
    Ok(CachedArchive {
        path,
        sha256: sha256.to_owned(),
    })
}

fn cached_vt(root: &Path, triple: &str) -> Result<Option<CachedVt>, Box<dyn Error>> {
    let manifest = load_vt_manifest(root)?;
    let spec = manifest
        .targets
        .get(triple)
        .ok_or_else(|| format!("target '{triple}' is not defined in artifacts.toml"))?;
    if spec.sha256.is_empty() {
        if !triple.contains("-linux-") {
            return Err(format!(
                "artifacts.toml pins no digest for '{triple}'; only Linux may build without one"
            )
            .into());
        }
        // Without a pinned archive, only the from-source route checks what gets linked.
        let mut unchecked = VT_OVERRIDES.to_vec();
        unchecked.retain(|name| *name != "TERMOTH_VT_FROM_SOURCE");
        refuse_overrides(&unchecked)?;
        if env::var_os("TERMOTH_VT_FROM_SOURCE").is_none_or(|value| value != "1") {
            return Err(format!(
                "no libghostty-vt archive is pinned for '{triple}': set TERMOTH_VT_FROM_SOURCE=1 \
                 to build it from the pinned sources (needs Zig and curl)"
            )
            .into());
        }
        return Ok(None);
    }
    refuse_overrides(VT_OVERRIDES)?;
    validate_sha256_lowercase(&spec.sha256)?;
    let path = resolve_cache_root("TERMOTH_VT_CACHE_DIR", "vt")?
        .join(&manifest.version)
        .join(&spec.filename);
    let archive = require_cached(path, &spec.sha256, "run `cargo xtask fetch-vt` first")?;
    Ok(Some(CachedVt {
        archive,
        spec: spec.clone(),
        version: manifest.version,
    }))
}

fn cached_conpty() -> Result<CachedArchive, Box<dyn Error>> {
    refuse_overrides(CONPTY_OVERRIDES)?;
    let path = resolve_cache_root("TERMOTH_CONPTY_CACHE_DIR", "conpty")?
        .join(CONPTY_VERSION)
        .join(conpty_archive_name(CONPTY_NUPKG_SHA256));
    require_cached(
        path,
        CONPTY_NUPKG_SHA256,
        "run `cargo xtask stage-conpty` once to cache ConPTY",
    )
}

/// Copies the cached archive, re-checks the copy and extracts it into a new directory.
fn extract_cached(
    archive: &CachedArchive,
    kind: &str,
    policy: SymlinkPolicy,
    dst: &Path,
) -> Result<(), Box<dyn Error>> {
    fs::create_dir(dst)?;
    let copy = dst.with_extension("archive.zip");
    fs::copy(&archive.path, &copy)?;
    if sha256_file(&copy)? != archive.sha256 {
        return Err(format!("checksum changed while copying {}", archive.path.display()).into());
    }
    extract_and_verify_archive(&copy, kind, dst, policy)
}

fn lock_dir(dir: &Path, name: &str) -> Result<File, Box<dyn Error>> {
    let path = dir.join(name);
    refuse_symlink_path(&path, "package lock file")?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            println!(
                "Waiting for another package run to release {}",
                path.display()
            );
            file.lock()?;
        }
        Err(fs::TryLockError::Error(err)) => return Err(err.into()),
    }
    Ok(file)
}

/// Creates or reuses the dedicated build directory and locks it.
fn lock_build_dir(dir: &Path) -> Result<File, Box<dyn Error>> {
    refuse_symlink_path(dir, "package build directory")?;
    if dir.exists()
        && !is_regular_file_not_symlink(&dir.join(BUILD_LOCK_FILE))
        && fs::read_dir(dir)?.next().is_some()
    {
        return Err(format!(
            "refusing to reuse {}: it was not created by package",
            dir.display()
        )
        .into());
    }
    fs::create_dir_all(dir)?;
    lock_dir(dir, BUILD_LOCK_FILE)
}

/// Empties the compiled output, so that nothing built earlier (or by another checkout sharing the
/// target directory) can be shipped.
fn clean_build_dir(package: &Package) -> Result<(), Box<dyn Error>> {
    let dir = &package.build_dir;
    for stale in [package.triple, "release", "vt-cache"] {
        remove_path_cleanly(&dir.join(stale))?;
    }
    if let Some(CachedVt {
        archive,
        spec,
        version,
    }) = &package.vt
    {
        // A private cache makes `termoth-vt-sys` extract afresh from the verified archive.
        let cache = dir.join("vt-cache").join(version);
        fs::create_dir_all(&cache)?;
        fs::copy(&archive.path, cache.join(&spec.filename))?;
    }
    Ok(())
}

fn stage_and_archive(
    package: &Package,
    name: &str,
    work: &Path,
    archive: &Path,
) -> Result<(), Box<dyn Error>> {
    let profile_dir = package.profile_dir();

    // The verified DLL must be in place before any built binary is executed.
    let dll = match &package.vt {
        Some(CachedVt {
            archive,
            spec,
            version,
        }) if cfg!(windows) => {
            let extracted = work.join("vt");
            extract_cached(
                archive,
                &spec.archive_kind,
                SymlinkPolicy::AllowWithinDestination,
                &extracted,
            )?;
            let arch = package.triple.split('-').next().unwrap_or_default();
            let dll = verify_regular_file_under(
                &extracted,
                &[
                    &format!("ghostty-vt-{version}-{arch}-windows-gnu"),
                    "bin",
                    "ghostty-vt.dll",
                ],
            )?;
            copy_regular_verified(&dll, &profile_dir.join("ghostty-vt.dll"), 0o755)?;
            Some(dll)
        }
        _ => None,
    };
    for name in VERSIONED_BINARIES {
        check_binary_version(&profile_dir, name, &package.version)?;
    }

    let tree = work.join("tree");
    let top = tree.join(name);
    make_dir(&tree)?;
    make_dir(&top)?;
    match env::consts::OS {
        "macos" => stage_macos(package, &top)?,
        "windows" => stage_windows(package, dll.as_deref(), work, &top)?,
        "linux" => stage_linux(package, &top)?,
        other => return Err(format!("unsupported packaging host '{other}'").into()),
    }
    for parts in LICENSE_FILES {
        stage_repo_file(&package.root, parts, &top, parts, 0o644)?;
    }
    let source_file = top.join(SOURCE_FILE);
    fs::write(&source_file, &package.source)?;
    set_unix_mode(&source_file, 0o644)?;

    let prefixes: Vec<String> = path_remaps(package)?
        .into_iter()
        .map(|(from, _)| from)
        .collect();
    scan_for_prefixes(&tree, &prefixes)?;
    let now = source_state(&package.root, &package.out_dir);
    if now != package.source {
        // Neither a commit nor a clean or dirty state is spelled this way.
        return Err(match now.contains("unknown") {
            true => "git failed while re-reading the source state; nothing was packaged",
            false => "the checkout changed while it was being packaged; run package again",
        }
        .into());
    }
    write_archive(work, &tree, archive)
}

fn stage_macos(package: &Package, top: &Path) -> Result<(), Box<dyn Error>> {
    let inputs = resolve_macos_bundle_inputs(&package.root, &package.profile_dir(), "release")?;
    stage_and_swap_macos_bundle(&inputs, &top.join("Termoth.app"), true)
}

/// Flat folder: Windows resolves DLLs, ConPTY and the sibling daemon next to the executable.
fn stage_windows(
    package: &Package,
    dll: Option<&Path>,
    work: &Path,
    top: &Path,
) -> Result<(), Box<dyn Error>> {
    for name in BINARIES {
        let file = format!("{name}.exe");
        copy_regular_verified(&package.profile_dir().join(&file), &top.join(&file), 0o755)?;
    }
    let dll = dll.ok_or("no verified ghostty-vt.dll for this target")?;
    copy_regular_verified(dll, &top.join("ghostty-vt.dll"), 0o755)?;

    let cached = package
        .conpty
        .as_ref()
        .ok_or("no verified ConPTY package for this target")?;
    copy_conpty(cached, package.triple, work, top)?;

    stage_repo_file(
        &package.root,
        &["assets", "icons", "termoth.ico"],
        top,
        &["termoth.ico"],
        0o644,
    )
}

/// Puts the ConPTY files a package ships into `dst`, from the verified cache. `work` is an empty
/// scratch directory.
pub(super) fn stage_cached_conpty(
    triple: &str,
    work: &Path,
    dst: &Path,
) -> Result<(), Box<dyn Error>> {
    copy_conpty(&cached_conpty()?, triple, work, dst)
}

fn copy_conpty(
    cached: &CachedArchive,
    triple: &str,
    work: &Path,
    dst: &Path,
) -> Result<(), Box<dyn Error>> {
    let extracted = work.join("conpty");
    extract_cached(cached, "zip", SymlinkPolicy::ForbidAll, &extracted)?;
    let arch = match triple.starts_with("aarch64") {
        true => "arm64",
        false => "x64",
    };
    let win_arch = format!("win-{arch}");
    for parts in [
        ["runtimes", &win_arch, "native", "conpty.dll"].as_slice(),
        ["build", "native", "runtimes", arch, "OpenConsole.exe"].as_slice(),
    ] {
        let src = verify_regular_file_under(&extracted, parts)?;
        let file = parts.last().copied().unwrap_or_default();
        copy_regular_verified(&src, &dst.join(file), 0o755)?;
    }
    Ok(())
}

/// `libghostty-vt` is linked statically on Linux, so no private shared library is shipped.
fn stage_linux(package: &Package, top: &Path) -> Result<(), Box<dyn Error>> {
    let root = &package.root;
    let _ = verify_icons_dir(&root.join("assets").join("icons"))?;

    let bin = top.join("bin");
    make_dir(&bin)?;
    for name in BINARIES {
        copy_regular_verified(&package.profile_dir().join(name), &bin.join(name), 0o755)?;
    }
    let libraries = top.join(RUNTIME_LIBRARIES_FILE);
    fs::write(&libraries, runtime_libraries(&bin)?)?;
    set_unix_mode(&libraries, 0o644)?;

    let desktop = format!("{APP_ID}.desktop");
    stage_repo_file(
        root,
        &["assets", "linux", &desktop],
        top,
        &["share", "applications", &desktop],
        0o644,
    )?;

    let png = format!("{APP_ID}.png");
    for size in ["16", "32", "64", "128", "256", "512"] {
        let source = format!("termoth-{size}.png");
        let dimensions = format!("{size}x{size}");
        stage_repo_file(
            root,
            &["assets", "icons", &source],
            top,
            &["share", "icons", "hicolor", &dimensions, "apps", &png],
            0o644,
        )?;
    }
    let svg = format!("{APP_ID}.svg");
    stage_repo_file(
        root,
        &["assets", "icons", ICON_MASTER_SVG],
        top,
        &["share", "icons", "hicolor", "scalable", "apps", &svg],
        0o644,
    )
}

/// Lists the `NEEDED` entries of the shipped ELF binaries.
fn runtime_libraries(bin: &Path) -> Result<String, Box<dyn Error>> {
    let mut needed = BTreeSet::new();
    for name in BINARIES {
        let out = Command::new("readelf")
            .env("LC_ALL", "C")
            .arg("-d")
            .arg(bin.join(name))
            .output()
            .map_err(|err| format!("failed to run readelf (install binutils): {err}"))?;
        if !out.status.success() {
            return Err(format!("readelf failed with {} for {name}", out.status).into());
        }
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if line.contains("(NEEDED)")
                && let Some((_, rest)) = line.split_once('[')
                && let Some((library, _)) = rest.split_once(']')
            {
                needed.insert(library.to_owned());
            }
        }
    }
    if needed.is_empty() {
        return Err("readelf reported no needed libraries".into());
    }
    let list: String = needed.iter().map(|lib| format!("  {lib}\n")).collect();
    Ok(format!(
        "Shared libraries the Termoth binaries link against:\n{list}\n\
         The UI stack may also load these at run time:\n  \
         libvulkan.so.1 (with a Vulkan driver)\n  libwayland-client.so.0\n  libEGL.so.1\n"
    ))
}

fn make_dir(path: &Path) -> Result<(), Box<dyn Error>> {
    fs::create_dir(path)?;
    set_unix_mode(path, 0o755)
}

/// Copies a tracked repository file to `dst_parts` under `top`, creating parent directories.
fn stage_repo_file(
    root: &Path,
    src_parts: &[&str],
    top: &Path,
    dst_parts: &[&str],
    mode: u32,
) -> Result<(), Box<dyn Error>> {
    let src = verify_regular_file_under(root, src_parts)?;
    let Some((file, dirs)) = dst_parts.split_last() else {
        return Err("empty package destination path".into());
    };
    let mut dst = top.to_path_buf();
    for dir in dirs {
        dst.push(dir);
        if !is_real_dir_not_symlink(&dst) {
            make_dir(&dst)?;
        }
    }
    dst.push(file);
    copy_regular_verified(&src, &dst, mode)
}

fn workspace_version(root: &Path) -> Result<String, Box<dyn Error>> {
    let manifest: toml::Table = fs::read_to_string(root.join("Cargo.toml"))?.parse()?;
    let version = manifest
        .get("workspace")
        .and_then(|v| v.get("package"))
        .and_then(|v| v.get("version"))
        .and_then(|v| v.as_str())
        .ok_or("Cargo.toml is missing [workspace.package].version")?;
    // The version becomes part of a file name.
    if version.is_empty()
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
    {
        return Err(format!("invalid workspace version '{version}'").into());
    }
    Ok(version.to_owned())
}

/// The macOS plist repeats the version by hand and `bundle-macos` copies it verbatim. The Windows
/// resource is checked by the `termoth-app` build script.
fn check_metadata_versions(root: &Path, version: &str) -> Result<(), Box<dyn Error>> {
    let plist = fs::read_to_string(root.join("assets/macos/Info.plist"))?;
    let pre_release = version.contains('-');

    for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
        let found = plist
            .split_once(&format!("<key>{key}</key>"))
            .and_then(|(_, rest)| rest.split_once("<string>"))
            .and_then(|(_, rest)| rest.split_once("</string>"))
            .map(|(value, _)| value.trim());
        // A build number has to be numeric, so a pre-release cannot repeat its version there.
        let numeric_build = pre_release
            && key == "CFBundleVersion"
            && found.is_some_and(|value| {
                value
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            });
        if found != Some(version) && !numeric_build {
            return Err(format!(
                "version mismatch: Info.plist {key} is '{}' but the workspace version is {version}",
                found.unwrap_or("<missing>")
            )
            .into());
        }
    }
    Ok(())
}

fn check_binary_version(
    profile_dir: &Path,
    name: &str,
    version: &str,
) -> Result<(), Box<dyn Error>> {
    let path = profile_dir.join(format!("{name}{}", env::consts::EXE_SUFFIX));
    let out = Command::new(&path)
        .arg("--version")
        .output()
        .map_err(|err| format!("failed to run {} --version: {err}", path.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let found = stdout.split_whitespace().last();
    if !out.status.success() || found != Some(version) {
        return Err(format!(
            "version mismatch: {} reports '{}' ({}) but the workspace version is {version}",
            path.display(),
            found.unwrap_or("<nothing>"),
            out.status
        )
        .into());
    }
    Ok(())
}

/// Relative `/`-separated paths below `dir`, without following symlinks.
fn collect_entries(
    dir: &Path,
    prefix: &str,
    entries: &mut Vec<String>,
) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|name| format!("non-UTF-8 file name in package: {name:?}"))?;
        let relative = format!("{prefix}{name}");
        if entry.file_type()?.is_dir() {
            collect_entries(&entry.path(), &format!("{relative}/"), entries)?;
        }
        entries.push(relative);
    }
    Ok(())
}

/// Archives `tree` with an explicit sorted entry list and neutral ownership, so the order is
/// stable and the builder's account name is not recorded.
fn write_archive(work: &Path, tree: &Path, archive: &Path) -> Result<(), Box<dyn Error>> {
    let mut entries = Vec::new();
    collect_entries(tree, "", &mut entries)?;
    entries.sort();
    let list = work.join("entries.txt");
    fs::write(&list, format!("{}\n", entries.join("\n")))?;

    let tar = system_tar_exe();
    let mut command = tar_command(&tar);
    // Keeps macOS `tar` from adding `._*` AppleDouble entries.
    command.env("COPYFILE_DISABLE", "1").env_remove("GZIP");
    if cfg!(target_os = "linux") {
        command.args([
            "--owner=0",
            "--group=0",
            "--numeric-owner",
            "--no-recursion",
        ]);
        command.arg("-czf");
    } else {
        command.args([
            "--uid", "0", "--gid", "0", "--uname", "", "--gname", "", "-n",
        ]);
        if cfg!(target_os = "macos") {
            command.args(["--no-xattrs", "--no-mac-metadata"]);
        }
        // `-a` picks the format (zip on Windows) from the archive suffix.
        command.arg("-acf");
    }
    let status = command
        .arg(archive)
        .arg("-C")
        .arg(tree)
        .arg("-T")
        .arg(&list)
        .status()
        .map_err(|err| format!("failed to run '{}': {err}", tar.display()))?;
    if !status.success() {
        return Err(format!("'{}' failed with {status}", tar.display()).into());
    }
    Ok(())
}

fn write_marker(dir: &Path) -> Result<(), Box<dyn Error>> {
    let path = dir.join(MARKER_FILE);
    fs::write(&path, MARKER_TEXT)?;
    set_unix_mode(&path, 0o644)
}

fn has_marker(dir: &Path) -> bool {
    let marker = dir.join(MARKER_FILE);
    is_real_dir_not_symlink(dir)
        && is_regular_file_not_symlink(&marker)
        && fs::read_to_string(marker).is_ok_and(|text| text == MARKER_TEXT)
}

/// A package folder may be replaced only if it holds exactly what this tool writes.
fn ensure_replaceable(dir: &Path, archive_name: &str) -> Result<(), Box<dyn Error>> {
    let refusal = |reason: String| format!("refusing to replace {}: {reason}", dir.display());
    if !has_marker(dir) {
        return Err(refusal("package did not create it".to_owned()).into());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let expected = [MARKER_FILE, SUMS_FILE, archive_name]
            .iter()
            .any(|file| name == *file);
        if !expected || !entry.file_type()?.is_file() {
            return Err(refusal(format!("package did not create {name:?} in it")).into());
        }
    }
    Ok(())
}

fn sums_line(sha256: &str, archive_name: &str) -> String {
    format!("{sha256}  {archive_name}\n")
}

/// Whether the archive in `dir` is the one its `SHA256SUMS` describes.
fn is_intact(dir: &Path, archive_name: &str) -> bool {
    let archive = dir.join(archive_name);
    let sums = dir.join(SUMS_FILE);
    is_regular_file_not_symlink(&archive)
        && is_regular_file_not_symlink(&sums)
        && sha256_file(&archive).is_ok_and(|sha| {
            fs::read_to_string(&sums).is_ok_and(|text| text == sums_line(&sha, archive_name))
        })
}

/// Deletes the files this tool wrote; the directory survives if anything else is in it.
fn remove_package_dir(dir: &Path, archive_name: &str) {
    for file in [archive_name, SUMS_FILE, MARKER_FILE] {
        let _ = fs::remove_file(dir.join(file));
    }
    let _ = fs::remove_dir(dir);
}

#[cfg(unix)]
fn same_dir(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    // Identity, not spelling: macOS file systems usually ignore case.
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Windows canonical paths carry the on-disk case.
#[cfg(not(unix))]
fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
}

/// Whether `path`, which need not exist yet, resolves to `dir` or to somewhere inside it.
fn is_within(path: &Path, dir: &Path) -> Result<bool, Box<dyn Error>> {
    if !dir.exists() {
        return Ok(false);
    }
    let dir = fs::canonicalize(dir)?;
    let Some(existing) = path.ancestors().find(|ancestor| ancestor.exists()) else {
        return Ok(false);
    };
    let existing = fs::canonicalize(existing)?;
    Ok(existing
        .ancestors()
        .any(|ancestor| same_dir(ancestor, &dir)))
}

/// A locked output directory and the package folder that will be swapped into it.
#[derive(Debug)]
struct Output {
    dir: PathBuf,
    build_dir: PathBuf,
    name: String,
    archive_name: String,
    _lock: File,
}

impl Output {
    /// Locks `dir`, restores what an interrupted run left aside and refuses, before any build, an
    /// output that could not be published.
    fn open(
        dir: &Path,
        build_dir: &Path,
        name: &str,
        archive_name: &str,
    ) -> Result<Self, Box<dyn Error>> {
        check_output_dir(dir, build_dir)?;
        fs::create_dir_all(dir)?;
        let output = Self {
            dir: dir.to_path_buf(),
            build_dir: build_dir.to_path_buf(),
            name: name.to_owned(),
            archive_name: archive_name.to_owned(),
            _lock: lock_dir(dir, LOCK_FILE)?,
        };
        output.remove_stale_stages()?;
        output.check()?;
        Ok(output)
    }

    fn target(&self) -> PathBuf {
        self.dir.join(&self.name)
    }

    fn check(&self) -> Result<(), Box<dyn Error>> {
        check_output_dir(&self.dir, &self.build_dir)?;
        let target = self.target();
        match fs::symlink_metadata(&target) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
            Ok(_) => ensure_replaceable(&target, &self.archive_name),
        }
    }

    /// The output lock is held, so every stage folder belongs to a run that has ended.
    fn remove_stale_stages(&self) -> Result<(), Box<dyn Error>> {
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !has_marker(&path) {
                continue;
            }
            if file_name.starts_with(STAGE_PREFIX) {
                remove_path_cleanly(&path)?;
            } else if let Some((name, _)) = file_name
                .strip_prefix(OLD_PREFIX)
                .and_then(|rest| rest.rsplit_once('.'))
            {
                // A run that stopped between the two renames left the only good copy here.
                let target = self.dir.join(name);
                let archive_name = archive_file_name(name);
                if fs::symlink_metadata(&target).is_ok() {
                    if ensure_replaceable(&target, &archive_name).is_ok()
                        && is_intact(&target, &archive_name)
                    {
                        remove_package_dir(&path, &archive_name);
                    } else {
                        println!(
                            "Keeping {}: {} is not an intact package",
                            path.display(),
                            target.display()
                        );
                    }
                } else if is_intact(&path, &archive_name) {
                    fs::rename(&path, &target)?;
                } else {
                    println!(
                        "Not restoring {}: its archive does not match {SUMS_FILE}",
                        path.display()
                    );
                }
            }
        }
        Ok(())
    }

    /// Lets `fill` write the archive inside a private stage folder, then swaps
    /// `<dir>/<name>/` (archive, `SHA256SUMS`, marker) into place as one unit.
    fn publish(
        &self,
        fill: impl FnOnce(&Path, &Path) -> Result<(), Box<dyn Error>>,
    ) -> Result<PathBuf, Box<dyn Error>> {
        let archive_name = &self.archive_name;
        let stage = create_unique_sibling_dir(&self.dir, "termoth-package", "stage")?;
        let result = write_marker(&stage).and_then(|()| {
            let archive = stage.join(archive_name);
            fill(&stage, &archive)?;

            let payload = stage.join("payload");
            make_dir(&payload)?;
            write_marker(&payload)?;
            let packaged = payload.join(archive_name);
            fs::rename(&archive, &packaged)?;
            set_unix_mode(&packaged, 0o644)?;
            let sums = payload.join(SUMS_FILE);
            fs::write(&sums, sums_line(&sha256_file(&packaged)?, archive_name))?;
            set_unix_mode(&sums, 0o644)?;
            self.swap_into_place(&payload)
        });
        let _ = remove_path_cleanly(&stage);
        result.map(|()| self.target().join(archive_name))
    }

    fn swap_into_place(&self, payload: &Path) -> Result<(), Box<dyn Error>> {
        // Checked again: the build took long enough for the output to have changed.
        self.check()?;
        let target = self.target();
        if fs::symlink_metadata(&target).is_err() {
            fs::rename(payload, &target)?;
            return Ok(());
        }
        let old = self.dir.join(format!(
            "{OLD_PREFIX}{}.{}",
            self.name,
            unpredictable_suffix()
        ));
        fs::rename(&target, &old)?;
        if let Err(err) = fs::rename(payload, &target) {
            fs::rename(&old, &target).map_err(|rollback| {
                format!(
                    "publish failed ({err}) and restoring failed ({rollback}); previous package is in {}",
                    old.display()
                )
            })?;
            return Err(err.into());
        }
        remove_package_dir(&old, &self.archive_name);
        Ok(())
    }
}

fn check_output_dir(dir: &Path, build_dir: &Path) -> Result<(), Box<dyn Error>> {
    refuse_symlink_path(dir, "package output directory")?;
    if is_within(dir, build_dir)? {
        return Err("--out must be outside the package build directory".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> Result<PathBuf, Box<dyn Error>> {
        let dir = env::temp_dir().join(format!(
            "termoth-xtask-package-{label}-{}",
            unpredictable_suffix()
        ));
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn open(out: &Path) -> Result<Output, Box<dyn Error>> {
        let archive_name = archive_file_name("pkg");
        Output::open(out, &out.join("no-build-dir"), "pkg", &archive_name)
    }

    #[test]
    fn package_refuses_version_mismatch() -> Result<(), Box<dyn Error>> {
        let Err(err) = check_metadata_versions(&workspace_root()?, "999.0.0") else {
            return Err("mismatched version was accepted".into());
        };
        assert!(err.to_string().starts_with("version mismatch"));
        Ok(())
    }

    #[test]
    fn path_scan_refuses_planted_prefix_without_echoing_it() -> Result<(), Box<dyn Error>> {
        let tree = temp_dir("scan")?;
        let prefixes = ["/planted-prefix/secret".to_owned(), "/root".to_owned()];
        fs::write(
            tree.join("clean"),
            b"/planted-prefix/other /org/a11y/atspi/accessible/root /rootfs",
        )?;
        scan_for_prefixes(&tree, &prefixes)?;

        fs::write(
            tree.join("dirty"),
            b"\0at /planted-prefix/secret/src/main.rs\0",
        )?;
        let Err(err) = scan_for_prefixes(&tree, &prefixes) else {
            return Err("planted prefix was accepted".into());
        };
        let message = err.to_string();
        assert!(message.ends_with("found in dirty"));
        assert!(!message.contains("planted-prefix"));
        remove_path_cleanly(&tree)
    }

    #[test]
    fn failed_publish_keeps_previous_package_and_leaves_nothing() -> Result<(), Box<dyn Error>> {
        let out = temp_dir("publish")?;
        let archive = open(&out)?.publish(|_, archive| Ok(fs::write(archive, b"good")?))?;
        let sums = fs::read(archive.with_file_name(SUMS_FILE))?;

        let failed = open(&out)?.publish(|work, archive| {
            fs::create_dir(work.join("tree"))?;
            fs::write(archive, b"half-written")?;
            Err("failure after staging".into())
        });
        assert!(failed.is_err());
        assert_eq!(fs::read(&archive)?, b"good");
        assert_eq!(fs::read(archive.with_file_name(SUMS_FILE))?, sums);

        let mut left: Vec<_> = fs::read_dir(&out)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<Result<_, _>>()?;
        left.sort();
        assert_eq!(left, [LOCK_FILE, "pkg"]);
        remove_path_cleanly(&out)
    }

    #[test]
    fn interrupted_swap_is_recovered_when_the_output_is_opened() -> Result<(), Box<dyn Error>> {
        let out = temp_dir("recover")?;
        let aside = out.join(format!("{OLD_PREFIX}pkg.1"));
        fs::create_dir(&aside)?;
        write_marker(&aside)?;
        let name = archive_file_name("pkg");
        fs::write(aside.join(&name), b"good")?;
        let sums = sums_line(&sha256_file(&aside.join(&name))?, &name);

        // Without matching checksums it stays aside.
        fs::write(aside.join(SUMS_FILE), "stale")?;
        drop(open(&out)?);
        assert!(!out.join("pkg").exists());

        fs::write(aside.join(SUMS_FILE), sums)?;
        let _output = open(&out)?;
        assert_eq!(fs::read(out.join("pkg").join(&name))?, b"good");
        assert!(!aside.exists());
        remove_path_cleanly(&out)
    }

    #[test]
    fn foreign_content_is_never_overwritten() -> Result<(), Box<dyn Error>> {
        let out = temp_dir("foreign")?;
        let output = open(&out)?;
        let foreign = out.join("pkg").join("notes.txt");
        fs::create_dir(out.join("pkg"))?;
        fs::write(&foreign, b"mine")?;

        // Appearing during the build: refused at the swap.
        let swapped = output.publish(|_, archive| Ok(fs::write(archive, b"new")?));
        assert!(swapped.is_err());
        drop(output);
        // Already there: refused before any build.
        assert!(open(&out).is_err());
        assert_eq!(fs::read(&foreign)?, b"mine");
        remove_path_cleanly(&out)
    }
}
