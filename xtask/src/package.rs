//! `cargo xtask package`: builds the release binaries for the host and archives them.
//!
//! Nothing is downloaded, installed or published. The command ships only what its own clean build
//! produced, refuses binaries that still carry local build paths, and swaps a complete
//! `<out>/termoth-<version>-<os>-<arch>/` folder (archive plus `SHA256SUMS`) into place.

use super::*;

const SUMS_FILE: &str = "SHA256SUMS";
const APP_ID: &str = "tech.mussi.termoth";
/// Held while a directory is being written; also proves the directory belongs to this tool.
const LOCK_FILE: &str = ".termoth-package.lock";
const MARKER_FILE: &str = ".termoth-package";
const MARKER_TEXT: &str = "created by cargo xtask package\n";
const STAGE_PREFIX: &str = ".termoth-package.stage.";
const OLD_PREFIX: &str = ".termoth-package.old.";
const RUNTIME_LIBRARIES_FILE: &str = "RUNTIME_LIBRARIES.txt";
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

#[derive(Debug)]
struct Package {
    root: PathBuf,
    version: String,
    triple: &'static str,
    build_dir: PathBuf,
    /// `None` on targets without a pinned `libghostty-vt` archive (Linux).
    vt: Option<(CachedArchive, TargetSpec, String)>,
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
    let version = workspace_version(&root)?;
    check_metadata_versions(&root, &version)?;

    let triple = default_host_target()?;
    let target_dir = std::path::absolute(
        non_empty_env("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from),
    )?;
    let out_dir = normalize_out_dir(&out_arg.unwrap_or_else(|| target_dir.join("package")))?;
    let build_dir = target_dir.join("package-build");
    // Both directories are locked; nesting them would make this run wait on itself.
    if out_dir.starts_with(&build_dir) {
        return Err("--out must be outside the package build directory".into());
    }
    let vt = cached_vt(&root, triple)?;
    let conpty = if cfg!(windows) {
        Some(cached_conpty()?)
    } else {
        None
    };
    let package = Package {
        root,
        version,
        triple,
        build_dir,
        vt,
        conpty,
    };

    // Held until the package is published, so a second run cannot rebuild under our feet.
    let _build_lock = prepare_build_dir(&package)?;
    build_binaries(&package)?;

    let name = format!(
        "termoth-{}-{}-{}",
        package.version,
        env::consts::OS,
        triple.split('-').next().unwrap_or(env::consts::ARCH)
    );
    let extension = if cfg!(windows) { "zip" } else { "tar.gz" };
    let archive_name = format!("{name}.{extension}");
    let archive = publish(&out_dir, &name, &archive_name, |work, archive| {
        stage_and_archive(&package, &name, work, archive)
    })?;
    println!("Packaged -> {}", archive.display());
    println!(
        "Checksums -> {}",
        archive.with_file_name(SUMS_FILE).display()
    );
    Ok(())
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

fn cached_vt(
    root: &Path,
    triple: &str,
) -> Result<Option<(CachedArchive, TargetSpec, String)>, Box<dyn Error>> {
    let manifest = load_vt_manifest(root)?;
    let spec = manifest
        .targets
        .get(triple)
        .ok_or_else(|| format!("target '{triple}' is not defined in artifacts.toml"))?;
    // Linux has no pinned archive yet, so `termoth-vt-sys` resolves the static library itself.
    if spec.sha256.is_empty() {
        return Ok(None);
    }
    refuse_overrides(VT_OVERRIDES)?;
    validate_sha256_lowercase(&spec.sha256)?;
    let path = resolve_cache_root("TERMOTH_VT_CACHE_DIR", "vt")?
        .join(&manifest.version)
        .join(&spec.filename);
    let archive = require_cached(path, &spec.sha256, "run `cargo xtask fetch-vt` first")?;
    Ok(Some((archive, spec.clone(), manifest.version)))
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

fn lock_dir(dir: &Path) -> Result<File, Box<dyn Error>> {
    let path = dir.join(LOCK_FILE);
    refuse_symlink_path(&path, "package lock file")?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)?;
    file.lock()?;
    Ok(file)
}

/// Locks the dedicated build directory and empties its compiled output, so that nothing built
/// earlier (or by another checkout sharing the target directory) can be shipped.
fn prepare_build_dir(package: &Package) -> Result<File, Box<dyn Error>> {
    let dir = &package.build_dir;
    refuse_symlink_path(dir, "package build directory")?;
    if dir.exists()
        && !is_regular_file_not_symlink(&dir.join(LOCK_FILE))
        && fs::read_dir(dir)?.next().is_some()
    {
        return Err(format!(
            "refusing to reuse {}: it was not created by package",
            dir.display()
        )
        .into());
    }
    fs::create_dir_all(dir)?;
    let lock = lock_dir(dir)?;
    for stale in [package.triple, "release", "vt-cache"] {
        remove_path_cleanly(&dir.join(stale))?;
    }
    if let Some((archive, spec, version)) = &package.vt {
        // A private cache makes `termoth-vt-sys` extract afresh from the verified archive.
        let cache = dir.join("vt-cache").join(version);
        fs::create_dir_all(&cache)?;
        fs::copy(&archive.path, cache.join(&spec.filename))?;
    }
    Ok(lock)
}

/// Local directories that must not appear in shipped files, paired with their replacement.
/// Sorted shortest first because `rustc` applies the last matching remap.
fn path_remaps(package: &Package) -> Result<Vec<(String, &'static str)>, Box<dyn Error>> {
    let home = non_empty_env("HOME")
        .or_else(|| non_empty_env("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or("HOME/USERPROFILE is unset; cannot check binaries for local paths")?;
    let cargo_home = non_empty_env("CARGO_HOME").map_or_else(|| home.join(".cargo"), PathBuf::from);
    let mut remaps = Vec::new();
    for (dir, replacement) in [
        (home, "/user-home"),
        (cargo_home, "/cargo"),
        (package.root.clone(), "/termoth"),
        (package.build_dir.clone(), "/build"),
    ] {
        // Both spellings: a symlinked checkout or target directory is seen either way.
        let mut spellings = vec![std::path::absolute(&dir)?];
        if let Ok(real) = fs::canonicalize(&dir) {
            spellings.push(real);
        }
        for spelling in spellings {
            let text = spelling
                .to_str()
                .ok_or("local build path is not valid UTF-8")?;
            let text = text.strip_prefix(r"\\?\").unwrap_or(text);
            let text = text.trim_end_matches(['/', '\\']);
            if text.len() > 1 {
                remaps.push((text.to_owned(), replacement));
            }
        }
    }
    remaps.sort_by_key(|(from, _)| from.len());
    remaps.dedup_by(|a, b| a.0 == b.0);
    Ok(remaps)
}

fn build_binaries(package: &Package) -> Result<(), Box<dyn Error>> {
    let remaps = path_remaps(package)?;
    let mut rustflags: Vec<String> = remaps
        .iter()
        .map(|(from, to)| format!("--remap-path-prefix={from}={to}"))
        .collect();
    if package.triple.ends_with("-msvc") {
        rustflags.push("-Ctarget-feature=+crt-static".to_owned());
        // Records the PDB file name only, not the build directory.
        rustflags.push("-Clink-arg=/PDBALTPATH:%_PDB%".to_owned());
    }

    let mut cargo = Command::new(non_empty_env("CARGO").unwrap_or_else(|| "cargo".to_owned()));
    cargo
        .current_dir(&package.root)
        .args(["build", "--release", "--locked", "--offline"])
        .args(["--target", package.triple, "--target-dir"])
        .arg(&package.build_dir)
        .env("CARGO_ENCODED_RUSTFLAGS", rustflags.join("\x1f"))
        .env_remove("TAR_OPTIONS");
    for name in CRATES {
        cargo.args(["-p", name]);
    }
    if package.vt.is_some() {
        cargo.env("TERMOTH_VT_CACHE_DIR", package.build_dir.join("vt-cache"));
    }
    if !package.triple.ends_with("-msvc") {
        // `__FILE__` in C code built by `cc`; the flags are shell-quoted so spaces survive.
        let cflags = remaps
            .iter()
            .map(|(from, to)| {
                let flag = format!("-ffile-prefix-map={from}={to}");
                format!("'{}'", flag.replace('\'', r"'\''"))
            })
            .collect::<Vec<_>>()
            .join(" ");
        cargo
            .env("CC_SHELL_ESCAPED_FLAGS", "1")
            .env("CFLAGS", &cflags)
            .env("CXXFLAGS", &cflags);
    }
    let status = cargo.status()?;
    if !status.success() {
        return Err(format!("release build failed with {status}").into());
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
        Some((cached, spec, version)) if cfg!(windows) => {
            let extracted = work.join("vt");
            extract_cached(
                cached,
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

    let prefixes: Vec<String> = path_remaps(package)?
        .into_iter()
        .map(|(from, _)| from)
        .collect();
    scan_for_prefixes(&tree, &prefixes)?;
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
    let extracted = work.join("conpty");
    extract_cached(cached, "zip", SymlinkPolicy::ForbidAll, &extracted)?;
    let arch = match package.triple.starts_with("aarch64") {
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
        copy_regular_verified(&src, &top.join(file), 0o755)?;
    }

    stage_repo_file(
        &package.root,
        &["assets", "icons", "termoth.ico"],
        top,
        &["termoth.ico"],
        0o644,
    )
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

/// The macOS plist and Windows resource script repeat the version by hand.
fn check_metadata_versions(root: &Path, version: &str) -> Result<(), Box<dyn Error>> {
    let plist = fs::read_to_string(root.join("assets/macos/Info.plist"))?;
    let rc = fs::read_to_string(root.join("assets/windows/termoth.rc"))?;
    let numeric = version.split(['-', '+']).next().unwrap_or(version);
    let commas = format!("{},0", numeric.replace('.', ","));

    let plist_value = |key: &str| {
        plist
            .split_once(&format!("<key>{key}</key>"))
            .and_then(|(_, rest)| rest.split_once("<string>"))
            .and_then(|(_, rest)| rest.split_once("</string>"))
            .map(|(value, _)| value.trim().to_owned())
    };
    let rc_number = |key: &str| {
        rc.lines()
            .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix(' '))
            .map(|value| value.trim().to_owned())
    };
    let rc_string = |key: &str| {
        rc.split_once(&format!("VALUE \"{key}\", \""))
            .and_then(|(_, rest)| rest.split_once('"'))
            .map(|(value, _)| value.to_owned())
    };

    let fields = [
        (
            "Info.plist CFBundleShortVersionString",
            plist_value("CFBundleShortVersionString"),
            version.to_owned(),
        ),
        (
            "Info.plist CFBundleVersion",
            plist_value("CFBundleVersion"),
            version.to_owned(),
        ),
        (
            "termoth.rc FILEVERSION",
            rc_number("FILEVERSION"),
            commas.clone(),
        ),
        (
            "termoth.rc PRODUCTVERSION",
            rc_number("PRODUCTVERSION"),
            commas,
        ),
        (
            "termoth.rc FileVersion",
            rc_string("FileVersion"),
            format!("{numeric}.0"),
        ),
        (
            "termoth.rc ProductVersion",
            rc_string("ProductVersion"),
            version.to_owned(),
        ),
    ];
    for (label, found, expected) in fields {
        if found.as_deref() != Some(expected.as_str()) {
            return Err(format!(
                "version mismatch: {label} is '{}' but the workspace version {version} requires '{expected}'",
                found.as_deref().unwrap_or("<missing>")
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

/// Fails if any file below `tree` contains one of `prefixes`. Errors name files, never values.
fn scan_for_prefixes(tree: &Path, prefixes: &[String]) -> Result<(), Box<dyn Error>> {
    // Windows paths are case-insensitive and may be spelled with either separator.
    let fold = |bytes: &mut Vec<u8>| {
        if cfg!(windows) {
            bytes.make_ascii_lowercase();
            for byte in bytes.iter_mut().filter(|byte| **byte == b'\\') {
                *byte = b'/';
            }
        }
    };
    let mut needles = Vec::new();
    let mut first_bytes = [false; 256];
    for prefix in prefixes {
        let mut needle = prefix.clone().into_bytes();
        fold(&mut needle);
        let Some(&first) = needle.first() else {
            continue;
        };
        first_bytes[usize::from(first)] = true;
        needles.push(needle);
    }

    let mut entries = Vec::new();
    collect_entries(tree, "", &mut entries)?;
    entries.sort();
    let mut dirty = Vec::new();
    for relative in entries {
        let path = tree.join(&relative);
        if is_real_dir_not_symlink(&path) {
            continue;
        }
        if !is_regular_file_not_symlink(&path) {
            return Err(format!("unexpected non-regular file in package: {relative}").into());
        }
        let mut bytes = fs::read(&path)?;
        fold(&mut bytes);
        let found = bytes.iter().enumerate().any(|(at, byte)| {
            first_bytes[usize::from(*byte)]
                && needles
                    .iter()
                    .any(|needle| bytes.get(at..).is_some_and(|rest| rest.starts_with(needle)))
        });
        if found {
            dirty.push(relative);
        }
    }
    if !dirty.is_empty() {
        return Err(format!(
            "refusing to package: local build paths found in {}",
            dirty.join(", ")
        )
        .into());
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
    command.env("COPYFILE_DISABLE", "1");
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
    let mut ours = has_marker(dir);
    if ours {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let expected = [MARKER_FILE, SUMS_FILE, archive_name]
                .iter()
                .any(|file| name == *file);
            ours &= expected && entry.file_type()?.is_file();
        }
    }
    if !ours {
        return Err(format!(
            "refusing to replace {}: it holds content that package did not create",
            dir.display()
        )
        .into());
    }
    Ok(())
}

/// Deletes the files this tool wrote; the directory survives if anything else is in it.
fn remove_package_dir(dir: &Path, archive_name: &str) {
    for file in [archive_name, SUMS_FILE, MARKER_FILE] {
        let _ = fs::remove_file(dir.join(file));
    }
    let _ = fs::remove_dir(dir);
}

/// Called with the output lock held, so every stage folder belongs to a run that has ended.
fn remove_stale_stages(out_dir: &Path) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(out_dir)? {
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
            let target = out_dir.join(name);
            if fs::symlink_metadata(&target).is_err() {
                fs::rename(&path, &target)?;
            } else {
                let extension = if cfg!(windows) { "zip" } else { "tar.gz" };
                remove_package_dir(&path, &format!("{name}.{extension}"));
            }
        }
    }
    Ok(())
}

/// Lets `fill` write the archive inside a private stage folder, then swaps
/// `<out_dir>/<name>/` (archive, `SHA256SUMS`, marker) into place as one unit.
fn publish(
    out_dir: &Path,
    name: &str,
    archive_name: &str,
    fill: impl FnOnce(&Path, &Path) -> Result<(), Box<dyn Error>>,
) -> Result<PathBuf, Box<dyn Error>> {
    refuse_symlink_path(out_dir, "package output directory")?;
    fs::create_dir_all(out_dir)?;
    let _lock = lock_dir(out_dir)?;
    remove_stale_stages(out_dir)?;

    let stage = create_unique_sibling_dir(out_dir, "termoth-package", "stage")?;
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
        fs::write(
            &sums,
            format!("{}  {archive_name}\n", sha256_file(&packaged)?),
        )?;
        set_unix_mode(&sums, 0o644)?;
        swap_into_place(out_dir, name, archive_name, &payload)
    });
    let _ = remove_path_cleanly(&stage);
    result.map(|()| out_dir.join(name).join(archive_name))
}

fn swap_into_place(
    out_dir: &Path,
    name: &str,
    archive_name: &str,
    payload: &Path,
) -> Result<(), Box<dyn Error>> {
    let target = out_dir.join(name);
    match fs::symlink_metadata(&target) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::rename(payload, &target)?;
            return Ok(());
        }
        Err(err) => return Err(err.into()),
        Ok(_) => ensure_replaceable(&target, archive_name)?,
    }
    let old = out_dir.join(format!("{OLD_PREFIX}{name}.{}", unpredictable_suffix()));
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
    remove_package_dir(&old, archive_name);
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
        let prefixes = ["/planted-prefix/secret".to_owned()];
        fs::write(tree.join("clean"), b"/planted-prefix/other")?;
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
        let archive = publish(&out, "pkg", "pkg.tar.gz", |_, archive| {
            Ok(fs::write(archive, b"good")?)
        })?;
        let sums = fs::read(archive.with_file_name(SUMS_FILE))?;

        let failed = publish(&out, "pkg", "pkg.tar.gz", |work, archive| {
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
}
