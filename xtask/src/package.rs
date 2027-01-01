//! `cargo xtask package`: turns already built binaries into a release archive for the host OS.
//!
//! Nothing is downloaded, installed or published. Every input is validated before the first
//! write, all work happens in a private directory inside the output folder, and only the finished
//! archive and `SHA256SUMS` are renamed into place.

use super::*;

const SUMS_FILE: &str = "SHA256SUMS";
const APP_ID: &str = "tech.mussi.termoth";
const LICENSE_FILES: &[&[&str]] = &[
    &["LICENSE"],
    &["THIRD_PARTY_NOTICES.md"],
    &["assets", "fonts", "figtree", "OFL.txt"],
    &["assets", "fonts", "jetbrains-mono", "OFL.txt"],
    &["assets", "fonts", "nerd-symbols", "LICENSE"],
];
const BINARIES: &[&str] = &["termoth-app", "termothd", "termoth", "termoth-hook"];
/// Only these binaries answer `--version`; `termothd` and `termoth-app` have no such flag.
const VERSIONED_BINARIES: &[&str] = &["termoth", "termoth-hook"];

#[derive(Debug)]
struct PackageRequest<'a> {
    root: &'a Path,
    profile: &'a str,
    profile_dir: &'a Path,
    out_dir: &'a Path,
}

pub(super) fn cmd_package(args: &[String]) -> Result<(), Box<dyn Error>> {
    let mut profile = "release".to_owned();
    let mut target_dir: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;

    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match flag.as_str() {
            "--profile" => profile = value()?.clone(),
            "--target-dir" => target_dir = Some(PathBuf::from(value()?)),
            "--out" => out_dir = Some(PathBuf::from(value()?)),
            other => return Err(format!("unknown flag '{other}' for package").into()),
        }
    }
    validate_profile_name(&profile)?;

    let root = workspace_root()?;
    let profile_dir = target_dir
        .or_else(|| non_empty_env("CARGO_TARGET_DIR").map(PathBuf::from))
        .unwrap_or_else(|| root.join("target"))
        .join(&profile);
    let out_dir = std::path::absolute(out_dir.unwrap_or_else(|| profile_dir.join("package")))?;

    let archive = build_package(&PackageRequest {
        root: &root,
        profile: &profile,
        profile_dir: &profile_dir,
        out_dir: &out_dir,
    })?;
    println!("Packaged -> {}", archive.display());
    println!("Checksums -> {}", out_dir.join(SUMS_FILE).display());
    Ok(())
}

fn build_package(req: &PackageRequest<'_>) -> Result<PathBuf, Box<dyn Error>> {
    let version = workspace_version(req.root)?;
    check_metadata_versions(req.root, &version)?;
    for name in BINARIES {
        require_file(
            &req.profile_dir
                .join(format!("{name}{}", env::consts::EXE_SUFFIX)),
            &format!(
                "build first with `cargo build --profile {} -p termoth-app -p termoth-daemon -p termoth-cli -p termoth-hook`",
                // Cargo calls the directory of the `dev` profile `debug`.
                if req.profile == "debug" {
                    "dev"
                } else {
                    req.profile
                }
            ),
        )?;
    }
    for name in VERSIONED_BINARIES {
        check_binary_version(req.profile_dir, name, &version)?;
    }

    let name = format!(
        "termoth-{version}-{}-{}",
        env::consts::OS,
        env::consts::ARCH
    );
    let extension = if cfg!(windows) { "zip" } else { "tar.gz" };
    let archive_name = format!("{name}.{extension}");

    refuse_symlink_path(req.out_dir, "package output directory")?;
    let created_out_dir = !req.out_dir.exists();
    fs::create_dir_all(req.out_dir)?;

    let result = create_unique_sibling_dir(req.out_dir, &name, "stage").and_then(|work| {
        let published = stage_and_publish(req, &work, &name, &archive_name);
        let _ = remove_path_cleanly(&work);
        published
    });
    if result.is_err() && created_out_dir {
        // Fails harmlessly if something else wrote into the directory meanwhile.
        let _ = fs::remove_dir(req.out_dir);
    }
    result
}

fn stage_and_publish(
    req: &PackageRequest<'_>,
    work: &Path,
    name: &str,
    archive_name: &str,
) -> Result<PathBuf, Box<dyn Error>> {
    let tree = work.join("tree");
    let top = tree.join(name);
    make_dir(&tree)?;
    make_dir(&top)?;

    match env::consts::OS {
        "macos" => stage_macos(req, &top)?,
        "windows" => stage_windows(req, &top)?,
        "linux" => stage_linux(req, &top)?,
        other => return Err(format!("unsupported packaging host '{other}'").into()),
    }
    for parts in LICENSE_FILES {
        stage_repo_file(req.root, parts, &top, parts, 0o644)?;
    }

    let staged_archive = work.join(archive_name);
    write_archive(work, &tree, &staged_archive)?;

    let archive = req.out_dir.join(archive_name);
    let staged_sums = work.join(SUMS_FILE);
    fs::write(&staged_sums, checksums(req.out_dir, &staged_archive)?)?;
    set_unix_mode(&staged_sums, 0o644)?;
    set_unix_mode(&staged_archive, 0o644)?;

    refuse_symlink_path(&archive, "package archive destination")?;
    replace_file_atomically(&staged_archive, &archive)?;
    if let Err(err) = replace_file_atomically(&staged_sums, &req.out_dir.join(SUMS_FILE)) {
        let _ = remove_path_cleanly(&archive);
        return Err(err);
    }
    Ok(archive)
}

fn stage_macos(req: &PackageRequest<'_>, top: &Path) -> Result<(), Box<dyn Error>> {
    let inputs = resolve_macos_bundle_inputs(req.root, req.profile_dir, req.profile)?;
    stage_and_swap_macos_bundle(&inputs, &top.join("Termoth.app"), true)
}

/// Flat folder: Windows resolves DLLs, ConPTY and the sibling daemon next to the executable.
fn stage_windows(req: &PackageRequest<'_>, top: &Path) -> Result<(), Box<dyn Error>> {
    for name in BINARIES {
        let file = format!("{name}.exe");
        copy_regular_verified(&req.profile_dir.join(&file), &top.join(&file), 0o755)?;
    }

    // The DLL next to the binaries is the one they were built against (`build.rs`/`stage-dlls`).
    let dll = req.profile_dir.join("ghostty-vt.dll");
    require_file(&dll, "run `cargo xtask stage-dlls --profile release` first")?;
    copy_regular_verified(&dll, &top.join("ghostty-vt.dll"), 0o755)?;

    // `stage-conpty` downloads on a cache miss, so only call it once the cache is proven warm.
    let (_, expected_sha) = conpty_source()?;
    let cached = resolve_cache_root("TERMOTH_CONPTY_CACHE_DIR", "conpty")?
        .join(CONPTY_VERSION)
        .join(conpty_archive_name(&expected_sha));
    require_file(
        &cached,
        "run `cargo xtask stage-conpty` once to cache ConPTY",
    )?;
    if sha256_file(&cached)? != expected_sha {
        return Err(format!(
            "cached ConPTY package {} failed SHA-256 verification; run `cargo xtask stage-conpty --force`",
            cached.display()
        )
        .into());
    }
    let out = top.to_str().ok_or("package path is not valid UTF-8")?;
    cmd_stage_conpty(&["--out-dir".to_owned(), out.to_owned()])?;

    stage_repo_file(
        req.root,
        &["assets", "icons", "termoth.ico"],
        top,
        &["termoth.ico"],
        0o644,
    )
}

/// `libghostty-vt` is linked statically on Linux, so no private shared library is shipped.
fn stage_linux(req: &PackageRequest<'_>, top: &Path) -> Result<(), Box<dyn Error>> {
    let _ = verify_icons_dir(&req.root.join("assets").join("icons"))?;

    let bin = top.join("bin");
    make_dir(&bin)?;
    for name in BINARIES {
        copy_regular_verified(&req.profile_dir.join(name), &bin.join(name), 0o755)?;
    }

    let desktop = format!("{APP_ID}.desktop");
    stage_repo_file(
        req.root,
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
            req.root,
            &["assets", "icons", &source],
            top,
            &["share", "icons", "hicolor", &dimensions, "apps", &png],
            0o644,
        )?;
    }
    let svg = format!("{APP_ID}.svg");
    stage_repo_file(
        req.root,
        &["assets", "icons", ICON_MASTER_SVG],
        top,
        &["share", "icons", "hicolor", "scalable", "apps", &svg],
        0o644,
    )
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

fn require_file(path: &Path, hint: &str) -> Result<(), Box<dyn Error>> {
    if is_regular_file_not_symlink(path) {
        return Ok(());
    }
    Err(format!(
        "missing required file (expected a regular file at {}); {hint}",
        path.display()
    )
    .into())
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
    let path = std::path::absolute(profile_dir.join(format!("{name}{}", env::consts::EXE_SUFFIX)))?;
    let out = Command::new(&path)
        .arg("--version")
        .output()
        .map_err(|err| format!("failed to run {} --version: {err}", path.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let found = stdout.split_whitespace().last();
    if !out.status.success() || found != Some(version) {
        return Err(format!(
            "version mismatch: {} reports '{}' ({}) but the workspace version is {version}; rebuild it",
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

    let tar = if cfg!(windows) {
        windows_system_tar_exe()
    } else {
        PathBuf::from("tar")
    };
    let mut command = Command::new(&tar);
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

/// `SHA256SUMS` content for the new archive plus any other Termoth archive already in `out_dir`.
fn checksums(out_dir: &Path, new_archive: &Path) -> Result<String, Box<dyn Error>> {
    let mut sums = BTreeMap::new();
    for entry in fs::read_dir(out_dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with("termoth-")
            && (name.ends_with(".tar.gz") || name.ends_with(".zip"))
            && entry.file_type()?.is_file()
        {
            sums.insert(name, sha256_file(&entry.path())?);
        }
    }
    let new_name = new_archive
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("archive path has no file name")?;
    sums.insert(new_name.to_owned(), sha256_file(new_archive)?);
    Ok(sums
        .iter()
        .map(|(name, sha)| format!("{sha}  {name}\n"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `package` against a fixture root holding copies of the real version metadata.
    fn refusal(label: &str, version: Option<&str>) -> Result<String, Box<dyn Error>> {
        let repo = workspace_root()?;
        let tmp = env::temp_dir().join(format!(
            "termoth-xtask-package-{label}-{}",
            unpredictable_suffix()
        ));
        let root = tmp.join("root");
        fs::create_dir_all(root.join("assets/macos"))?;
        fs::create_dir_all(root.join("assets/windows"))?;
        for file in ["assets/macos/Info.plist", "assets/windows/termoth.rc"] {
            fs::copy(repo.join(file), root.join(file))?;
        }
        let version = match version {
            Some(version) => version.to_owned(),
            None => workspace_version(&repo)?,
        };
        fs::write(
            root.join("Cargo.toml"),
            format!("[workspace.package]\nversion = \"{version}\"\n"),
        )?;

        let out_dir = tmp.join("out");
        let result = build_package(&PackageRequest {
            root: &root,
            profile: "release",
            profile_dir: &tmp.join("release"),
            out_dir: &out_dir,
        });
        let wrote_output = out_dir.exists();
        remove_path_cleanly(&tmp)?;
        assert!(!wrote_output, "refused package must leave no output");
        match result {
            Ok(path) => Err(format!("packaged unexpectedly: {}", path.display()).into()),
            Err(err) => Ok(err.to_string()),
        }
    }

    #[test]
    fn package_refuses_version_mismatch() -> Result<(), Box<dyn Error>> {
        assert!(refusal("version", Some("999.0.0"))?.starts_with("version mismatch"));
        Ok(())
    }

    #[test]
    fn package_refuses_missing_binary() -> Result<(), Box<dyn Error>> {
        assert!(refusal("missing", None)?.starts_with("missing required file"));
        Ok(())
    }
}
