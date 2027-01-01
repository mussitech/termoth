#![forbid(unsafe_code)]

mod bench;
mod package;

use sha2::{Digest, Sha256};
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const VERIFIED_STAMP_FILE: &str = ".verified-sha256";
const CONPTY_VERSION: &str = "1.25.261218001";
const CONPTY_NUPKG_URL: &str = "https://api.nuget.org/v3-flatcontainer/microsoft.windows.console.conpty/1.25.261218001/microsoft.windows.console.conpty.1.25.261218001.nupkg";
const CONPTY_NUPKG_SHA256: &str =
    "86e2d70f26646b6d717471d31d3c66651de9c2d96fd3e893a798e1682c9054ed";

const POWERSHELL_SAFE_UNZIP_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$src = $env:TERMOTH_ARCHIVE_SRC
$dst = $env:TERMOTH_ARCHIVE_DST
$forbidSymlinks = $env:TERMOTH_FORBID_SYMLINKS -eq '1'
if ([string]::IsNullOrEmpty($src) -or [string]::IsNullOrEmpty($dst)) {
    throw 'TERMOTH_ARCHIVE_SRC and TERMOTH_ARCHIVE_DST must be set'
}
$dstFull = [System.IO.Path]::GetFullPath($dst)
if (-not $dstFull.EndsWith([System.IO.Path]::DirectorySeparatorChar)) {
    $dstFull = $dstFull + [System.IO.Path]::DirectorySeparatorChar
}
$zip = [System.IO.Compression.ZipFile]::OpenRead($src)
try {
    foreach ($entry in $zip.Entries) {
        $name = $entry.FullName
        if ([string]::IsNullOrEmpty($name) -or $name.StartsWith('/') -or $name.StartsWith('\') -or ($name.Length -ge 2 -and $name[1] -eq ':')) {
            throw "Unsafe zip entry path: $name"
        }
        foreach ($part in ($name -split '[/\\]')) {
            if ($part -eq '..') {
                throw "Zip path traversal entry rejected: $name"
            }
        }
        if ($forbidSymlinks) {
            $unixMode = ($entry.ExternalAttributes -shr 16) -band 0xF000
            if ($unixMode -eq 0xA000) {
                throw "Zip symlink entry rejected: $name"
            }
        }
        $targetPath = [System.IO.Path]::GetFullPath((Join-Path $dstFull $name))
        if (-not $targetPath.StartsWith($dstFull, [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Zip entry escapes destination: $name"
        }
    }
} finally {
    $zip.Dispose()
}
Expand-Archive -LiteralPath $src -DestinationPath $dst -Force
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SymlinkPolicy {
    AllowWithinDestination,
    ForbidAll,
}

struct VerifiedArchiveRequest<'a> {
    label: &'a str,
    url: &'a str,
    expected_sha256: &'a str,
    archive_kind: &'a str,
    version_dir: &'a Path,
    archive_filename: &'a str,
    extract_key: &'a str,
    force: bool,
    symlink_policy: SymlinkPolicy,
}

#[derive(Debug, Clone)]
struct TargetSpec {
    cache_dir: String,
    filename: String,
    url: String,
    sha256: String,
    archive_kind: String,
}

#[derive(Debug, Clone)]
struct Manifest {
    version: String,
    targets: BTreeMap<String, TargetSpec>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("xtask error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let Some(cmd) = args.next() else {
        print_usage();
        return Err("missing subcommand".into());
    };

    let rest: Vec<String> = args.collect();
    match cmd.as_str() {
        "fetch-vt" => cmd_fetch_vt(&rest),
        "check-oss-hygiene" => cmd_check_oss_hygiene(&rest),
        "verify-icons" => cmd_verify_icons(&rest),
        "bundle-macos" => cmd_bundle_macos(&rest),
        "stage-dlls" => cmd_stage_dlls(&rest),
        "stage-conpty" => cmd_stage_conpty(&rest),
        "package" => package::cmd_package(&rest),
        "bench" => bench::cmd_bench(&rest),
        "-h" | "--help" | "help" => {
            print_usage();
            Ok(())
        }
        other => {
            print_usage();
            Err(format!("unknown xtask subcommand '{other}'").into())
        }
    }
}

fn print_usage() {
    println!(
        "Termoth workspace tasks:\n\
         \n\
         USAGE:\n\
           cargo xtask fetch-vt [--target <triple>] [--force]\n\
           cargo xtask check-oss-hygiene\n\
           cargo xtask verify-icons\n\
           cargo xtask bundle-macos [--release|--debug|--profile <name>] [--target-dir <dir>] [--out <dir>] [--install]\n\
           cargo xtask stage-dlls [--profile <debug|release>] [--target-dir <dir>] [--prebuilt-dir <dir>]\n\
           cargo xtask stage-conpty [--profile <debug|release>] [--target-dir <dir>] [--arch <x64|arm64|x86>] [--out-dir <dir>] [--force]\n\
           cargo xtask package [--out <dir>]\n\
           cargo xtask bench [--target-dir <dir>] [--json]\n\
         \n\
         package: --out itself must not be a symlink. Symlinked parent directories are followed,\n\
         and the resolved location must be outside the package build directory. The build is\n\
         offline: run `cargo fetch --locked` first. On Linux, set TERMOTH_VT_FROM_SOURCE=1 until\n\
         a libghostty-vt archive is pinned.\n"
    );
}

fn workspace_root() -> Result<PathBuf, Box<dyn Error>> {
    // `cargo run`/`cargo test` set this at run time. Prefer it: a binary reused from a shared target
    // directory may have been compiled in a checkout that no longer exists.
    let candidates = [
        env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from),
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR"))),
    ];
    candidates
        .into_iter()
        .flatten()
        .filter_map(|dir| dir.parent().map(Path::to_path_buf))
        .find(|root| is_termoth_workspace(root))
        .ok_or_else(|| "could not resolve the Termoth workspace root".into())
}

fn is_termoth_workspace(root: &Path) -> bool {
    let Ok(Ok(manifest)) =
        fs::read_to_string(root.join("Cargo.toml")).map(|raw| raw.parse::<toml::Table>())
    else {
        return false;
    };
    let members = manifest
        .get("workspace")
        .and_then(|v| v.get("members"))
        .and_then(|v| v.as_array());
    let has = |name: &str| members.is_some_and(|m| m.iter().any(|v| v.as_str() == Some(name)));
    has("xtask") && has("crates/termoth-app") && root.join("xtask/Cargo.toml").is_file()
}

fn load_vt_manifest(root: &Path) -> Result<Manifest, Box<dyn Error>> {
    let path = root.join("crates/termoth-vt-sys/artifacts.toml");
    let raw = fs::read_to_string(&path)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    let doc: toml::Table = raw
        .parse()
        .map_err(|err| format!("failed to parse {}: {err}", path.display()))?;

    let meta = doc
        .get("meta")
        .ok_or("artifacts.toml missing [meta] section")?
        .as_table()
        .ok_or("invalid [meta] section in artifacts.toml: expected table")?;
    let version = meta
        .get("version")
        .ok_or("artifacts.toml missing [meta].version")?
        .as_str()
        .ok_or("invalid [meta].version in artifacts.toml: expected string")?
        .to_owned();

    let mut targets = BTreeMap::new();
    if let Some(val) = doc.get("target") {
        let Some(target_map) = val.as_table() else {
            return Err("invalid [target] section in artifacts.toml: expected table".into());
        };
        for (triple, val) in target_map {
            let table = val
                .as_table()
                .ok_or_else(|| format!("artifacts.toml [target.{triple}] must be a table"))?;
            let get = |key: &str| -> Result<String, Box<dyn Error>> {
                let entry = table
                    .get(key)
                    .ok_or_else(|| format!("artifacts.toml missing [target.{triple}].{key}"))?;
                entry.as_str().map(str::to_owned).ok_or_else(|| {
                    format!("invalid [target.{triple}].{key} in artifacts.toml: expected string")
                        .into()
                })
            };
            targets.insert(
                triple.clone(),
                TargetSpec {
                    cache_dir: get("cache_dir")?,
                    filename: get("filename")?,
                    url: get("url")?,
                    sha256: get("sha256")?.trim().to_ascii_lowercase(),
                    archive_kind: get("archive_kind")?,
                },
            );
        }
    }

    Ok(Manifest { version, targets })
}

fn default_host_target() -> Result<&'static str, Box<dyn Error>> {
    match (env::consts::ARCH, env::consts::OS) {
        ("aarch64", "macos") => Ok("aarch64-apple-darwin"),
        ("x86_64", "macos") => Ok("x86_64-apple-darwin"),
        ("x86_64", "windows") => Ok("x86_64-pc-windows-msvc"),
        ("aarch64", "windows") => Ok("aarch64-pc-windows-msvc"),
        ("x86_64", "linux") => Ok("x86_64-unknown-linux-gnu"),
        ("aarch64", "linux") => Ok("aarch64-unknown-linux-gnu"),
        (arch, os) => Err(format!("unsupported host platform {arch}-{os}").into()),
    }
}

fn resolve_cache_root(env_var: &str, subdir: &str) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(custom) = non_empty_env(env_var) {
        return Ok(PathBuf::from(custom));
    }
    if cfg!(windows) {
        if let Some(local) = non_empty_env("LOCALAPPDATA") {
            return Ok(PathBuf::from(local)
                .join("termoth")
                .join("cache")
                .join(subdir));
        }
        if let Some(profile) = non_empty_env("USERPROFILE") {
            return Ok(PathBuf::from(profile)
                .join(".cache")
                .join("termoth")
                .join(subdir));
        }
    } else {
        if let Some(xdg) = non_empty_env("XDG_CACHE_HOME") {
            return Ok(PathBuf::from(xdg).join("termoth").join(subdir));
        }
        if let Some(home) = non_empty_env("HOME") {
            return Ok(PathBuf::from(home)
                .join(".cache")
                .join("termoth")
                .join(subdir));
        }
    }
    Err(
        format!("could not determine {subdir} cache directory; set {env_var} or HOME/LOCALAPPDATA")
            .into(),
    )
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn validate_sha256_lowercase(digest: &str) -> Result<(), Box<dyn Error>> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(format!(
            "invalid SHA-256 digest '{digest}' (expected 64 lowercase hex characters)"
        )
        .into());
    }
    Ok(())
}

fn validate_https_url(url: &str) -> Result<(), Box<dyn Error>> {
    if url.is_empty() || url.starts_with('-') {
        return Err(format!("rejected invalid download URL '{url}'").into());
    }
    if url
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("rejected download URL containing control or whitespace characters".into());
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(format!("only https:// download URLs are permitted (got '{url}')").into());
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() {
        return Err(format!("download URL missing host: '{url}'").into());
    }
    Ok(())
}

fn infer_archive_kind_from_url(url: &str, fallback: &str) -> String {
    let path_part = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    if path_part.ends_with(".zip") {
        "zip".to_owned()
    } else if path_part.ends_with(".tar.gz") || path_part.ends_with(".tgz") {
        "tar.gz".to_owned()
    } else {
        fallback.to_owned()
    }
}

fn keyed_extract_dir(version_dir: &Path, cache_dir: &str, expected_sha: &str) -> PathBuf {
    let prefix = &expected_sha[..16.min(expected_sha.len())];
    version_dir.join(format!("{cache_dir}-{prefix}"))
}

fn is_regular_file_not_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
}

fn is_real_dir_not_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir())
}

fn is_verified_stamp(dir: &Path, expected_sha: &str) -> bool {
    if !is_real_dir_not_symlink(dir) {
        return false;
    }
    let stamp = dir.join(VERIFIED_STAMP_FILE);
    if !is_regular_file_not_symlink(&stamp) {
        return false;
    }
    match fs::read_to_string(stamp) {
        Ok(contents) => contents.trim().eq_ignore_ascii_case(expected_sha),
        Err(_) => false,
    }
}

fn remove_path_cleanly(path: &Path) -> Result<(), Box<dyn Error>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_dir() {
                fs::remove_dir_all(path)?;
            } else {
                fs::remove_file(path)?;
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn replace_file_atomically(tmp_src: &Path, dst: &Path) -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    {
        if fs::rename(tmp_src, dst).is_err() {
            if let Err(err) = remove_path_cleanly(dst) {
                let _ = remove_path_cleanly(tmp_src);
                return Err(err);
            }
            if let Err(err) = fs::rename(tmp_src, dst) {
                let _ = remove_path_cleanly(tmp_src);
                return Err(err.into());
            }
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        if let Err(err) = fs::rename(tmp_src, dst) {
            let _ = remove_path_cleanly(tmp_src);
            return Err(err.into());
        }
        Ok(())
    }
}

/// Verifies `src` is a regular non-symlink file, compares SHA-256 against `dst`, and replaces
/// `dst` via a same-directory temp file + rename only when missing, symlinked, or changed.
fn copy_if_changed(src: &Path, dst: &Path) -> Result<bool, Box<dyn Error>> {
    if !is_regular_file_not_symlink(src) {
        return Err(format!(
            "refusing to stage non-regular or symlinked source file: {}",
            src.display()
        )
        .into());
    }
    let src_sha = sha256_file(src)?;
    if is_regular_file_not_symlink(dst) && sha256_file(dst)? == src_sha {
        return Ok(false);
    }

    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("destination path missing file name: {}", dst.display()))?;
    let tmp_dst = dst.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
    remove_path_cleanly(&tmp_dst)?;

    if let Err(err) = fs::copy(src, &tmp_dst) {
        let _ = remove_path_cleanly(&tmp_dst);
        return Err(err.into());
    }

    let copied_sha = sha256_file(&tmp_dst)?;
    if copied_sha != src_sha {
        let _ = remove_path_cleanly(&tmp_dst);
        return Err(format!(
            "integrity mismatch while staging {} -> {} (expected {src_sha}, got {copied_sha})",
            src.display(),
            dst.display()
        )
        .into());
    }

    replace_file_atomically(&tmp_dst, dst)?;
    Ok(true)
}

/// Walks `relative_parts` beneath `root`, verifying via `symlink_metadata` that `root` and every
/// intermediate component are real directories (never symlinks) and the leaf is a real regular file.
fn verify_regular_file_under(
    root: &Path,
    relative_parts: &[&str],
) -> Result<PathBuf, Box<dyn Error>> {
    if !is_real_dir_not_symlink(root) {
        return Err(format!(
            "cache directory is missing or is a symlink: {}",
            root.display()
        )
        .into());
    }
    let Some((leaf, parents)) = relative_parts.split_last() else {
        return Err("empty relative path for cache file verification".into());
    };
    let mut current = root.to_path_buf();
    for dir in parents {
        current.push(dir);
        let meta = fs::symlink_metadata(&current).map_err(|err| {
            format!(
                "verified package directory component missing at {}: {err}",
                current.display()
            )
        })?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(format!(
                "rejected non-directory or symlinked package component at {}",
                current.display()
            )
            .into());
        }
    }
    current.push(leaf);
    let meta = fs::symlink_metadata(&current).map_err(|err| {
        format!(
            "verified package file missing at {}: {err}",
            current.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "rejected non-regular or symlinked package file at {}",
            current.display()
        )
        .into());
    }
    Ok(current)
}

fn fetch_and_extract_verified_archive(
    req: &VerifiedArchiveRequest<'_>,
) -> Result<PathBuf, Box<dyn Error>> {
    validate_https_url(req.url)?;
    validate_sha256_lowercase(req.expected_sha256)?;
    fs::create_dir_all(req.version_dir)?;

    let archive_path = req.version_dir.join(req.archive_filename);
    let extract_dir = keyed_extract_dir(req.version_dir, req.extract_key, req.expected_sha256);

    if req.force {
        remove_path_cleanly(&archive_path)?;
        remove_path_cleanly(&extract_dir)?;
    }

    let need_download = if is_regular_file_not_symlink(&archive_path) {
        sha256_file(&archive_path)? != req.expected_sha256
    } else {
        true
    };

    if need_download {
        println!("Downloading {}...", req.label);
        let tmp_path = archive_path.with_extension(format!("part.{}", std::process::id()));
        remove_path_cleanly(&tmp_path)?;
        download_file(req.url, &tmp_path)?;
        let actual = sha256_file(&tmp_path)?;
        if actual != req.expected_sha256 {
            let _ = remove_path_cleanly(&tmp_path);
            return Err(format!(
                "SHA-256 verification failed for {}\n  expected: {}\n  actual:   {actual}",
                req.url, req.expected_sha256
            )
            .into());
        }
        replace_file_atomically(&tmp_path, &archive_path)?;
    }

    let cache_valid = is_verified_stamp(&extract_dir, req.expected_sha256);
    if !cache_valid {
        remove_path_cleanly(&extract_dir)?;
        let tmp_dir = req.version_dir.join(format!(
            "{}-{}.tmp.{}",
            req.extract_key,
            &req.expected_sha256[..16],
            std::process::id()
        ));
        remove_path_cleanly(&tmp_dir)?;
        fs::create_dir_all(&tmp_dir)?;
        if let Err(err) = extract_and_verify_archive(
            &archive_path,
            req.archive_kind,
            &tmp_dir,
            req.symlink_policy,
        ) {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(err);
        }
        fs::write(
            tmp_dir.join(VERIFIED_STAMP_FILE),
            format!("{}\n", req.expected_sha256),
        )?;
        if let Err(err) = fs::rename(&tmp_dir, &extract_dir) {
            if is_verified_stamp(&extract_dir, req.expected_sha256) {
                let _ = fs::remove_dir_all(&tmp_dir);
            } else {
                let _ = fs::remove_dir_all(&tmp_dir);
                return Err(err.into());
            }
        }
    }

    Ok(extract_dir)
}

fn cmd_fetch_vt(args: &[String]) -> Result<(), Box<dyn Error>> {
    let mut target_arg: Option<String> = None;
    let mut force = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--target" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--target requires a value".into());
                };
                target_arg = Some(val.clone());
            }
            "--force" => force = true,
            other => return Err(format!("unknown flag '{other}' for fetch-vt").into()),
        }
        i += 1;
    }

    let root = workspace_root()?;
    let manifest = load_vt_manifest(&root)?;
    let target = match target_arg {
        Some(t) => t,
        None => default_host_target()?.to_owned(),
    };
    let spec = manifest
        .targets
        .get(&target)
        .ok_or_else(|| format!("target '{target}' is not defined in artifacts.toml"))?;

    let override_url = non_empty_env("TERMOTH_VT_ARTIFACT_URL");
    let (url, expected_sha, archive_kind, is_override) = if let Some(override_url) = override_url {
        let override_sha = non_empty_env("TERMOTH_VT_ARTIFACT_SHA256").ok_or(
            "TERMOTH_VT_ARTIFACT_URL requires TERMOTH_VT_ARTIFACT_SHA256 for SHA-256 verification",
        )?;
        let normalized_sha = override_sha.trim().to_ascii_lowercase();
        let kind = infer_archive_kind_from_url(&override_url, &spec.archive_kind);
        (override_url, normalized_sha, kind, true)
    } else {
        if spec.sha256.is_empty() {
            return Err(format!(
                "target '{target}' has no pinned SHA-256 yet in artifacts.toml; \
                     set TERMOTH_VT_ARTIFACT_URL + TERMOTH_VT_ARTIFACT_SHA256, \
                     set TERMOTH_VT_PREBUILT_DIR, or build with TERMOTH_VT_FROM_SOURCE=1"
            )
            .into());
        }
        (
            spec.url.clone(),
            spec.sha256.trim().to_ascii_lowercase(),
            spec.archive_kind.clone(),
            false,
        )
    };

    validate_https_url(&url)?;
    validate_sha256_lowercase(&expected_sha)?;

    let cache_root = resolve_cache_root("TERMOTH_VT_CACHE_DIR", "vt")?;
    let version_dir = cache_root.join(&manifest.version);
    let archive_name = if is_override {
        let ext = if archive_kind == "zip" {
            "zip"
        } else {
            "tar.gz"
        };
        format!("override-{}-{}.{ext}", spec.cache_dir, &expected_sha[..16])
    } else {
        spec.filename.clone()
    };

    let label = format!("libghostty-vt {} for {target}", manifest.version);
    let extract_dir = fetch_and_extract_verified_archive(&VerifiedArchiveRequest {
        label: &label,
        url: &url,
        expected_sha256: &expected_sha,
        archive_kind: &archive_kind,
        version_dir: &version_dir,
        archive_filename: &archive_name,
        extract_key: &spec.cache_dir,
        force,
        symlink_policy: SymlinkPolicy::AllowWithinDestination,
    })?;

    println!(
        "Verified libghostty-vt {} ({}) -> {}",
        manifest.version,
        &expected_sha[..12],
        extract_dir.display()
    );
    Ok(())
}

fn cmd_check_oss_hygiene(args: &[String]) -> Result<(), Box<dyn Error>> {
    if !args.is_empty() {
        return Err("check-oss-hygiene does not accept extra arguments".into());
    }
    let root = workspace_root()?;
    let files = collect_repo_files(&root)?;
    let extra_patterns = load_extra_hygiene_patterns()?;

    let excluded_exact = ["THIRD_PARTY_NOTICES.md", "LICENSE"];

    let mut violations: Vec<String> = Vec::new();
    let mut scanned_count: usize = 0;

    for rel in files {
        let rel_norm = rel.to_string_lossy().replace('\\', "/");
        if excluded_exact.iter().any(|ex| rel_norm == *ex) {
            continue;
        }
        if is_forbidden_dotenv_path(&rel) {
            violations.push(format!("{rel_norm}:0: forbidden dotenv_file"));
            continue;
        }
        let full = root.join(&rel);
        if !full.is_file() {
            continue;
        }
        let bytes =
            fs::read(&full).map_err(|err| format!("failed to read {}: {err}", full.display()))?;
        let probe_len = bytes.len().min(8192);
        if bytes[..probe_len].contains(&0) {
            continue;
        }

        scanned_count += 1;
        let text = String::from_utf8_lossy(&bytes);
        for (line_idx, line) in text.lines().enumerate() {
            let line_no = line_idx + 1;
            if let Some(rule) = detect_local_home_path(line) {
                violations.push(format!("{rel_norm}:{line_no}: forbidden {rule}"));
            }
            if has_pem_private_key_header(line) {
                violations.push(format!("{rel_norm}:{line_no}: forbidden private_key_block"));
            }
            if let Some(rule) = detect_secret_token(line) {
                violations.push(format!("{rel_norm}:{line_no}: forbidden {rule}"));
            }
            if !extra_patterns.is_empty() {
                let lower = line.to_ascii_lowercase();
                for (pat_idx, pat) in extra_patterns.iter().enumerate() {
                    if lower.contains(pat.as_str()) {
                        violations.push(format!(
                            "{rel_norm}:{line_no}: forbidden extra_denylist_rule[{pat_idx}]"
                        ));
                    }
                }
            }
        }
    }

    if !violations.is_empty() {
        for hit in &violations {
            eprintln!("oss-hygiene: {hit}");
        }
        return Err(format!(
            "OSS hygiene check failed with {} violation(s) across {scanned_count} file(s)",
            violations.len()
        )
        .into());
    }

    println!("OSS hygiene check passed ({scanned_count} files scanned).");
    Ok(())
}

fn load_extra_hygiene_patterns() -> Result<Vec<String>, Box<dyn Error>> {
    let Some(path_str) = non_empty_env("TERMOTH_HYGIENE_EXTRA_FILE") else {
        return Ok(Vec::new());
    };
    let raw = fs::read_to_string(&path_str)
        .map_err(|err| format!("failed to read TERMOTH_HYGIENE_EXTRA_FILE '{path_str}': {err}"))?;
    let mut patterns = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        patterns.push(trimmed.to_ascii_lowercase());
    }
    Ok(patterns)
}

fn is_forbidden_dotenv_path(rel: &Path) -> bool {
    let Some(name) = rel.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if lower == ".env" {
        return true;
    }
    if lower.starts_with(".env.") {
        return !matches!(
            lower.as_str(),
            ".env.example" | ".env.sample" | ".env.template"
        );
    }
    false
}

fn is_placeholder_home_user(segment: &str) -> bool {
    matches!(
        segment.to_ascii_lowercase().as_str(),
        "dev" | "user" | "username" | "example" | "<user>" | "<username>"
    )
}

fn extract_path_segment(rest: &str) -> &str {
    let end = rest
        .find(|c: char| {
            c == '/'
                || c == '\\'
                || c.is_ascii_whitespace()
                || matches!(c, '"' | '\'' | '`' | ')' | ']' | '}' | ',' | ';' | ':')
        })
        .unwrap_or(rest.len());
    &rest[..end]
}

fn detect_local_home_path(line: &str) -> Option<&'static str> {
    let mac_prefix = concat!("/", "Users", "/");
    if has_non_placeholder_home_segment(line, mac_prefix) {
        return Some("macos_home_path");
    }

    let linux_prefix = concat!("/", "home", "/");
    if has_non_placeholder_home_segment(line, linux_prefix) {
        return Some("linux_home_path");
    }

    let lower = line.to_ascii_lowercase();
    let win_backslash = concat!("c:", "\\", "users", "\\");
    let win_slash = concat!("c:", "/", "users", "/");
    if has_non_placeholder_home_segment(&lower, win_backslash)
        || has_non_placeholder_home_segment(&lower, win_slash)
    {
        return Some("windows_home_path");
    }

    None
}

fn has_non_placeholder_home_segment(haystack: &str, prefix: &str) -> bool {
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(prefix) {
        let abs = offset + pos;
        let after = &haystack[abs + prefix.len()..];
        let seg = extract_path_segment(after);
        if !seg.is_empty() && !is_placeholder_home_user(seg) {
            return true;
        }
        offset = abs + prefix.len();
    }
    false
}

fn has_pem_private_key_header(line: &str) -> bool {
    let begin = concat!("-----", "BEGIN ");
    let end = concat!("PRIVATE ", "KEY-----");
    let mut offset = 0;
    while let Some(pos) = line[offset..].find(begin) {
        let start = offset + pos + begin.len();
        if let Some(rel_end) = line[start..].find(end) {
            let middle = &line[start..start + rel_end];
            if middle
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ' || b == b'-')
            {
                return true;
            }
        }
        offset = start;
    }
    false
}

struct SecretTokenRule {
    name: &'static str,
    prefix: &'static str,
    min_tail: usize,
    is_body: fn(u8) -> bool,
}

fn detect_secret_token(line: &str) -> Option<&'static str> {
    let rules = [
        SecretTokenRule {
            name: "aws_access_key_token",
            prefix: concat!("AK", "IA"),
            min_tail: 16,
            is_body: |b| b.is_ascii_uppercase() || b.is_ascii_digit(),
        },
        SecretTokenRule {
            name: "github_classic_token",
            prefix: concat!("gh", "p_"),
            min_tail: 16,
            is_body: |b| b.is_ascii_alphanumeric(),
        },
        SecretTokenRule {
            name: "github_pat_token",
            prefix: concat!("github_", "pat_"),
            min_tail: 16,
            is_body: |b| b.is_ascii_alphanumeric() || b == b'_',
        },
        SecretTokenRule {
            name: "anthropic_api_key",
            prefix: concat!("sk-", "ant-"),
            min_tail: 16,
            is_body: |b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-',
        },
        SecretTokenRule {
            name: "openai_project_key",
            prefix: concat!("sk-", "proj-"),
            min_tail: 16,
            is_body: |b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-',
        },
        SecretTokenRule {
            name: "slack_bot_token",
            prefix: concat!("xo", "xb-"),
            min_tail: 10,
            is_body: |b| b.is_ascii_alphanumeric() || b == b'-',
        },
        SecretTokenRule {
            name: "slack_user_token",
            prefix: concat!("xo", "xp-"),
            min_tail: 10,
            is_body: |b| b.is_ascii_alphanumeric() || b == b'-',
        },
        SecretTokenRule {
            name: "stripe_live_key",
            prefix: concat!("sk_", "live_"),
            min_tail: 16,
            is_body: |b| b.is_ascii_alphanumeric(),
        },
    ];

    for rule in rules {
        let mut offset = 0;
        while let Some(pos) = line[offset..].find(rule.prefix) {
            let abs = offset + pos;
            let boundary_ok = abs == 0
                || !line.as_bytes()[abs - 1].is_ascii_alphanumeric()
                    && line.as_bytes()[abs - 1] != b'_';
            if boundary_ok {
                let tail = &line.as_bytes()[abs + rule.prefix.len()..];
                let run_len = tail.iter().take_while(|&&b| (rule.is_body)(b)).count();
                if run_len >= rule.min_tail {
                    return Some(rule.name);
                }
            }
            offset = abs + rule.prefix.len();
        }
    }
    None
}

fn collect_repo_files(root: &Path) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let git_out = Command::new("git")
        .current_dir(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output();

    if let Ok(out) = git_out
        && out.status.success()
        && !out.stdout.is_empty()
    {
        let mut files = Vec::new();
        for entry in out.stdout.split(|&b| b == 0) {
            if entry.is_empty() {
                continue;
            }
            let rel = String::from_utf8_lossy(entry).into_owned();
            files.push(PathBuf::from(rel));
        }
        return Ok(files);
    }

    let mut files = Vec::new();
    walk_repo_fallback(root, root, &mut files)?;
    Ok(files)
}

fn walk_repo_fallback(
    root: &Path,
    dir: &Path,
    out: &mut Vec<PathBuf>,
) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            ".git" | "target" | ".worktrees" | ".claude"
        ) {
            continue;
        }
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            walk_repo_fallback(root, &path, out)?;
        } else if file_type.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

fn validate_profile_name(profile: &str) -> Result<(), Box<dyn Error>> {
    if profile.is_empty()
        || !profile
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!(
            "invalid --profile value '{profile}' (allowed characters: [A-Za-z0-9_-]+)"
        )
        .into());
    }
    Ok(())
}

fn cmd_stage_dlls(args: &[String]) -> Result<(), Box<dyn Error>> {
    let mut profile = "debug".to_owned();
    let mut target_dir: Option<PathBuf> = None;
    let mut prebuilt_dir: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--profile requires a value".into());
                };
                profile = val.clone();
            }
            "--target-dir" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--target-dir requires a value".into());
                };
                target_dir = Some(PathBuf::from(val));
            }
            "--prebuilt-dir" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--prebuilt-dir requires a value".into());
                };
                prebuilt_dir = Some(PathBuf::from(val));
            }
            other => return Err(format!("unknown flag '{other}' for stage-dlls").into()),
        }
        i += 1;
    }

    validate_profile_name(&profile)?;

    if !cfg!(windows) && prebuilt_dir.is_none() {
        println!(
            "stage-dlls: no Windows DLL staging required on {}.",
            env::consts::OS
        );
        return Ok(());
    }

    let root = workspace_root()?;
    let manifest = load_vt_manifest(&root)?;
    let bin_dir = resolve_windows_bin_dir(&manifest, prebuilt_dir.as_deref())?;

    let cargo_target_dir = target_dir
        .or_else(|| non_empty_env("CARGO_TARGET_DIR").map(PathBuf::from))
        .unwrap_or_else(|| root.join("target"));
    let profile_dir = cargo_target_dir.join(&profile);
    let deps_dir = profile_dir.join("deps");
    fs::create_dir_all(&profile_dir)?;
    fs::create_dir_all(&deps_dir)?;

    let required_files = ["ghostty-vt.dll"];
    let optional_files = ["ghostty-vt.pdb", "conpty.dll", "OpenConsole.exe"];

    for name in required_files {
        let src = bin_dir.join(name);
        if !src.is_file() {
            return Err(format!("required runtime file missing: {}", src.display()).into());
        }
        for dst_dir in [&profile_dir, &deps_dir] {
            fs::copy(&src, dst_dir.join(name))?;
        }
        println!(
            "Staged {} -> {} and {}",
            name,
            profile_dir.display(),
            deps_dir.display()
        );
    }

    for name in optional_files {
        let src = bin_dir.join(name);
        if src.is_file() {
            for dst_dir in [&profile_dir, &deps_dir] {
                fs::copy(&src, dst_dir.join(name))?;
            }
            println!("Staged optional {name}");
        }
    }

    Ok(())
}

fn default_conpty_arch() -> &'static str {
    match env::consts::ARCH {
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => "x64",
    }
}

fn normalize_conpty_arch(raw: &str) -> Result<&'static str, Box<dyn Error>> {
    match raw.to_ascii_lowercase().as_str() {
        "x64" | "x86_64" => Ok("x64"),
        "arm64" | "aarch64" => Ok("arm64"),
        "x86" | "i686" => Ok("x86"),
        other => Err(format!("unsupported --arch '{other}' (expected x64, arm64, or x86)").into()),
    }
}

/// Pinned ConPTY package URL and digest, or the explicit environment override.
fn conpty_source() -> Result<(String, String), Box<dyn Error>> {
    let Some(override_url) = non_empty_env("TERMOTH_CONPTY_NUPKG_URL") else {
        return Ok((CONPTY_NUPKG_URL.to_owned(), CONPTY_NUPKG_SHA256.to_owned()));
    };
    let override_sha = non_empty_env("TERMOTH_CONPTY_NUPKG_SHA256").ok_or(
        "TERMOTH_CONPTY_NUPKG_URL requires TERMOTH_CONPTY_NUPKG_SHA256 for SHA-256 verification",
    )?;
    let override_sha = override_sha.trim().to_ascii_lowercase();
    validate_sha256_lowercase(&override_sha)?;
    Ok((override_url, override_sha))
}

fn conpty_archive_name(expected_sha: &str) -> String {
    format!(
        "microsoft.windows.console.conpty-{CONPTY_VERSION}-{}.zip",
        &expected_sha[..16.min(expected_sha.len())]
    )
}

fn cmd_stage_conpty(args: &[String]) -> Result<(), Box<dyn Error>> {
    let mut profile = "debug".to_owned();
    let mut target_dir: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut arch_arg: Option<String> = None;
    let mut force = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--profile requires a value".into());
                };
                profile = val.clone();
            }
            "--target-dir" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--target-dir requires a value".into());
                };
                target_dir = Some(PathBuf::from(val));
            }
            "--out-dir" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--out-dir requires a value".into());
                };
                out_dir = Some(PathBuf::from(val));
            }
            "--arch" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--arch requires a value".into());
                };
                arch_arg = Some(val.clone());
            }
            "--force" => force = true,
            other => return Err(format!("unknown flag '{other}' for stage-conpty").into()),
        }
        i += 1;
    }

    validate_profile_name(&profile)?;
    let arch = match arch_arg {
        Some(raw) => normalize_conpty_arch(&raw)?,
        None => default_conpty_arch(),
    };

    if !cfg!(windows) && out_dir.is_none() {
        println!(
            "stage-conpty: no Windows ConPTY staging required on {} (pass --out-dir <dir> to stage anyway).",
            env::consts::OS
        );
        return Ok(());
    }

    let (url, expected_sha) = conpty_source()?;

    validate_https_url(&url)?;
    validate_sha256_lowercase(&expected_sha)?;

    let cache_root = resolve_cache_root("TERMOTH_CONPTY_CACHE_DIR", "conpty")?;
    let version_dir = cache_root.join(CONPTY_VERSION);
    // Store the verified NuGet package with a `.zip` suffix so Windows `Expand-Archive`
    // fallback works identically to `tar.exe` and Unix `unzip`.
    let archive_name = conpty_archive_name(&expected_sha);
    let label = format!("Microsoft.Windows.Console.ConPTY {CONPTY_VERSION}");
    let extract_dir = fetch_and_extract_verified_archive(&VerifiedArchiveRequest {
        label: &label,
        url: &url,
        expected_sha256: &expected_sha,
        archive_kind: "zip",
        version_dir: &version_dir,
        archive_filename: &archive_name,
        extract_key: "nupkg",
        force,
        symlink_policy: SymlinkPolicy::ForbidAll,
    })?;

    // Re-verify both cached binaries and every intermediate directory component via
    // `symlink_metadata` on every run (including cache hits), rejecting any symlink.
    let win_arch = format!("win-{arch}");
    let conpty_dll = verify_regular_file_under(
        &extract_dir,
        &["runtimes", &win_arch, "native", "conpty.dll"],
    )?;
    let openconsole_exe = verify_regular_file_under(
        &extract_dir,
        &["build", "native", "runtimes", arch, "OpenConsole.exe"],
    )?;

    let destinations: Vec<PathBuf> = if let Some(dir) = out_dir {
        vec![dir]
    } else {
        let root = workspace_root()?;
        let cargo_target_dir = target_dir
            .or_else(|| non_empty_env("CARGO_TARGET_DIR").map(PathBuf::from))
            .unwrap_or_else(|| root.join("target"));
        let profile_dir = cargo_target_dir.join(&profile);
        let deps_dir = profile_dir.join("deps");
        vec![profile_dir, deps_dir]
    };

    for dst_dir in &destinations {
        fs::create_dir_all(dst_dir)?;
        // Copy unmodified package binaries verbatim via SHA-256 atomic temp+rename so
        // Microsoft Authenticode signatures and same-build pairing are preserved.
        let _ = copy_if_changed(&conpty_dll, &dst_dir.join("conpty.dll"))?;
        let _ = copy_if_changed(&openconsole_exe, &dst_dir.join("OpenConsole.exe"))?;
    }

    println!(
        "Staged Microsoft.Windows.Console.ConPTY {CONPTY_VERSION} ({arch}, {}) -> {}",
        &expected_sha[..12],
        destinations
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

fn resolve_windows_bin_dir(
    manifest: &Manifest,
    explicit: Option<&Path>,
) -> Result<PathBuf, Box<dyn Error>> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(dir) = explicit {
        roots.push(dir.to_path_buf());
    }
    if let Some(env_dir) = non_empty_env("TERMOTH_VT_PREBUILT_DIR") {
        roots.push(PathBuf::from(env_dir));
    }
    if let Ok(cache_root) = resolve_cache_root("TERMOTH_VT_CACHE_DIR", "vt") {
        let triple = if env::consts::ARCH == "aarch64" {
            "aarch64-pc-windows-msvc"
        } else {
            "x86_64-pc-windows-msvc"
        };
        if let Some(spec) = manifest.targets.get(triple) {
            let expected_sha = non_empty_env("TERMOTH_VT_ARTIFACT_SHA256")
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_else(|| spec.sha256.clone());
            if validate_sha256_lowercase(&expected_sha).is_ok() {
                let keyed = keyed_extract_dir(
                    &cache_root.join(&manifest.version),
                    &spec.cache_dir,
                    &expected_sha,
                );
                if is_verified_stamp(&keyed, &expected_sha) {
                    roots.push(keyed);
                }
            }
        }
    }

    for base in roots {
        let candidates = [
            base.join("bin"),
            base.join(format!(
                "ghostty-vt-{}-x86_64-windows-gnu/bin",
                manifest.version
            )),
            base.join(format!(
                "ghostty-vt-{}-aarch64-windows-gnu/bin",
                manifest.version
            )),
            base,
        ];
        for cand in candidates {
            if cand.join("ghostty-vt.dll").is_file() {
                return Ok(cand);
            }
        }
    }

    Err(
        "could not locate ghostty-vt.dll; run `cargo xtask fetch-vt` or pass `--prebuilt-dir <dir>`"
            .into(),
    )
}

fn download_file(url: &str, dst: &Path) -> Result<(), Box<dyn Error>> {
    validate_https_url(url)?;
    let curl = if cfg!(windows) { "curl.exe" } else { "curl" };
    let status = Command::new(curl)
        .args([
            "--proto",
            "=https",
            "--tlsv1.2",
            "-fsSL",
            "--retry",
            "3",
            "--retry-delay",
            "2",
            "-o",
        ])
        .arg(dst)
        .arg("--")
        .arg(url)
        .status()?;
    if !status.success() {
        return Err(format!("'{curl}' failed with {status} downloading {url}").into());
    }
    Ok(())
}

fn validate_archive_entry_path(entry: &str) -> Result<(), Box<dyn Error>> {
    if entry.is_empty() || entry.bytes().any(|b| b == 0) {
        return Err("archive contains empty or NUL-bearing entry path".into());
    }
    if entry.starts_with('/') || entry.starts_with('\\') {
        return Err(format!("archive contains absolute entry path '{entry}'").into());
    }
    let bytes = entry.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(format!("archive contains drive-qualified entry path '{entry}'").into());
    }
    for component in entry.split(['/', '\\']) {
        if component == ".." {
            return Err(format!("archive contains path-traversal entry '{entry}'").into());
        }
    }
    Ok(())
}

fn validate_relative_link_target(entry_path: &str, target: &str) -> Result<(), Box<dyn Error>> {
    if target.is_empty()
        || target.bytes().any(|b| b == 0)
        || target.starts_with('/')
        || target.starts_with('\\')
    {
        return Err(format!("archive link '{entry_path}' has unsafe target '{target}'").into());
    }
    let bytes = target.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(
            format!("archive link '{entry_path}' has drive-qualified target '{target}'").into(),
        );
    }

    let mut depth: isize = 0;
    let mut parts: Vec<&str> = entry_path
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    // Resolve relative to the parent directory of `entry_path`.
    let _ = parts.pop();
    depth += isize::try_from(parts.len()).unwrap_or(0);

    for comp in target.split(['/', '\\']) {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." {
            depth -= 1;
            if depth < 0 {
                return Err(format!(
                    "archive link '{entry_path}' escapes destination via '{target}'"
                )
                .into());
            }
        } else {
            depth += 1;
        }
    }
    Ok(())
}

fn validate_tar_listing(
    tar: &Path,
    list_flag: &str,
    verbose_flag: &str,
    archive_path: &Path,
    symlink_policy: SymlinkPolicy,
) -> Result<(), Box<dyn Error>> {
    let list_out = tar_command(tar)
        .arg(list_flag)
        .arg(archive_path)
        .output()
        .map_err(|err| format!("failed to inspect archive with '{}': {err}", tar.display()))?;
    if !list_out.status.success() {
        return Err(format!(
            "'{} {list_flag}' failed with {} for {}",
            tar.display(),
            list_out.status,
            archive_path.display()
        )
        .into());
    }
    let listing = String::from_utf8_lossy(&list_out.stdout);
    for raw_line in listing.lines() {
        let entry = raw_line.trim_end_matches('\r');
        if entry.is_empty() {
            continue;
        }
        validate_archive_entry_path(entry)?;
    }

    let verbose_out = tar_command(tar)
        .arg(verbose_flag)
        .arg(archive_path)
        .output()
        .map_err(|err| {
            format!(
                "failed to inspect archive metadata with '{}': {err}",
                tar.display()
            )
        })?;
    if !verbose_out.status.success() {
        return Err(format!(
            "'{} {verbose_flag}' failed with {} for {}",
            tar.display(),
            verbose_out.status,
            archive_path.display()
        )
        .into());
    }
    let verbose = String::from_utf8_lossy(&verbose_out.stdout);
    for raw_line in verbose.lines() {
        let line = raw_line.trim_end_matches('\r');
        let Some(first) = line.bytes().next() else {
            continue;
        };
        match first {
            b'b' | b'c' | b'p' => {
                return Err(
                    format!("archive contains disallowed special file entry: {line}").into(),
                );
            }
            b'l' | b'h' => {
                if symlink_policy == SymlinkPolicy::ForbidAll {
                    return Err(
                        format!("archive contains disallowed symlink/link entry: {line}").into(),
                    );
                }
                let (entry_spec, target) = if let Some((lhs, rhs)) = line.rsplit_once(" -> ") {
                    (lhs, rhs)
                } else if let Some((lhs, rhs)) = line.rsplit_once(" link to ") {
                    (lhs, rhs)
                } else {
                    return Err(format!("archive contains unparseable link entry: {line}").into());
                };
                let entry_path = entry_spec.split_whitespace().last().unwrap_or("");
                validate_archive_entry_path(entry_path)?;
                validate_relative_link_target(entry_path, target)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_zip_unix(archive_path: &Path) -> Result<(), Box<dyn Error>> {
    let list_out = Command::new("unzip")
        .arg("-Z1")
        .arg(archive_path)
        .output()
        .map_err(|err| format!("failed to inspect zip archive with 'unzip': {err}"))?;
    if !list_out.status.success() {
        return Err(format!(
            "'unzip -Z1' failed with {} for {}",
            list_out.status,
            archive_path.display()
        )
        .into());
    }
    let listing = String::from_utf8_lossy(&list_out.stdout);
    for raw_line in listing.lines() {
        let entry = raw_line.trim_end_matches('\r');
        if entry.is_empty() {
            continue;
        }
        validate_archive_entry_path(entry)?;
    }

    let meta_out = Command::new("unzip")
        .arg("-Z")
        .arg(archive_path)
        .output()
        .map_err(|err| format!("failed to inspect zip metadata with 'unzip': {err}"))?;
    if !meta_out.status.success() {
        return Err(format!(
            "'unzip -Z' failed with {} for {}",
            meta_out.status,
            archive_path.display()
        )
        .into());
    }
    let meta = String::from_utf8_lossy(&meta_out.stdout);
    for raw_line in meta.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with('l') {
            return Err(format!("zip archive contains disallowed symlink entry: {line}").into());
        }
    }
    Ok(())
}

fn verify_extracted_tree(
    dst_dir: &Path,
    symlink_policy: SymlinkPolicy,
) -> Result<(), Box<dyn Error>> {
    let canonical_root = fs::canonicalize(dst_dir)?;
    verify_tree_recursive(&canonical_root, &canonical_root, symlink_policy)
}

fn verify_tree_recursive(
    canonical_root: &Path,
    dir: &Path,
    symlink_policy: SymlinkPolicy,
) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            if symlink_policy == SymlinkPolicy::ForbidAll {
                return Err(format!(
                    "extracted archive contains disallowed symlink {}",
                    path.display()
                )
                .into());
            }
            let resolved = fs::canonicalize(&path).map_err(|err| {
                format!(
                    "extracted symlink {} could not be resolved safely: {err}",
                    path.display()
                )
            })?;
            if !resolved.starts_with(canonical_root) {
                return Err(format!(
                    "extracted symlink {} escapes destination {}",
                    path.display(),
                    canonical_root.display()
                )
                .into());
            }
        } else if meta.file_type().is_dir() {
            verify_tree_recursive(canonical_root, &path, symlink_policy)?;
        }
    }
    Ok(())
}

fn system_tar_exe() -> PathBuf {
    if cfg!(windows) {
        windows_system_tar_exe()
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/usr/bin/tar")
    } else {
        PathBuf::from("tar")
    }
}

fn tar_command(tar: &Path) -> Command {
    let mut command = Command::new(tar);
    for name in ["TAR_OPTIONS", "TAR_READER_OPTIONS", "TAR_WRITER_OPTIONS"] {
        command.env_remove(name);
    }
    command
}

/// Absolute, so that nothing found on `PATH` can stand in for a system tool.
fn windows_system32() -> PathBuf {
    non_empty_env("SystemRoot")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
}

fn windows_system_tar_exe() -> PathBuf {
    windows_system32().join("tar.exe")
}

fn extract_and_verify_archive(
    archive_path: &Path,
    archive_kind: &str,
    dst_dir: &Path,
    symlink_policy: SymlinkPolicy,
) -> Result<(), Box<dyn Error>> {
    extract_archive(archive_path, archive_kind, dst_dir, symlink_policy)?;
    verify_extracted_tree(dst_dir, symlink_policy)?;
    Ok(())
}

fn extract_archive(
    archive_path: &Path,
    archive_kind: &str,
    dst_dir: &Path,
    symlink_policy: SymlinkPolicy,
) -> Result<(), Box<dyn Error>> {
    match archive_kind {
        "zip" => {
            if cfg!(windows) {
                let tar_exe = windows_system_tar_exe();
                let has_tar_exe = tar_command(&tar_exe)
                    .arg("--version")
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if has_tar_exe {
                    validate_tar_listing(&tar_exe, "-tf", "-tvf", archive_path, symlink_policy)?;
                    let tar_status = tar_command(&tar_exe)
                        .arg("-xf")
                        .arg(archive_path)
                        .arg("-C")
                        .arg(dst_dir)
                        .status()?;
                    if tar_status.success() {
                        return Ok(());
                    }
                }
                let forbid_symlinks = if symlink_policy == SymlinkPolicy::ForbidAll {
                    "1"
                } else {
                    "0"
                };
                let powershell = windows_system32()
                    .join("WindowsPowerShell")
                    .join("v1.0")
                    .join("powershell.exe");
                let ps_status = Command::new(powershell)
                    .env("TERMOTH_ARCHIVE_SRC", archive_path)
                    .env("TERMOTH_ARCHIVE_DST", dst_dir)
                    .env("TERMOTH_FORBID_SYMLINKS", forbid_symlinks)
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        POWERSHELL_SAFE_UNZIP_SCRIPT,
                    ])
                    .status()?;
                if !ps_status.success() {
                    return Err(format!(
                        "failed to extract {} via tar.exe and PowerShell",
                        archive_path.display()
                    )
                    .into());
                }
            } else {
                validate_zip_unix(archive_path)?;
                let status = Command::new("unzip")
                    .args(["-qo"])
                    .arg(archive_path)
                    .arg("-d")
                    .arg(dst_dir)
                    .status()?;
                if !status.success() {
                    return Err(format!(
                        "'unzip' exited with {status} for {}",
                        archive_path.display()
                    )
                    .into());
                }
            }
            Ok(())
        }
        "tar.gz" => {
            let tar = system_tar_exe();
            validate_tar_listing(&tar, "-tzf", "-tvzf", archive_path, symlink_policy)?;
            let status = tar_command(&tar)
                .arg("-xzf")
                .arg(archive_path)
                .arg("-C")
                .arg(dst_dir)
                .status()?;
            if !status.success() {
                return Err(format!(
                    "'{}' exited with {status} for {}",
                    tar.display(),
                    archive_path.display()
                )
                .into());
            }
            Ok(())
        }
        other => Err(format!("unsupported archive_kind '{other}'").into()),
    }
}

fn sha256_file(path: &Path) -> Result<String, Box<dyn Error>> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn sha256_lf_normalized(path: &Path) -> Result<String, Box<dyn Error>> {
    let bytes = fs::read(path)?;
    let mut hasher = Sha256::new();
    let mut start = 0;
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'\r' && bytes[i + 1] == b'\n' {
            hasher.update(&bytes[start..i]);
            start = i + 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    hasher.update(&bytes[start..]);
    Ok(hex::encode(hasher.finalize()))
}

const ICON_MASTER_SVG: &str = "termoth-icon.svg";

const REQUIRED_ICON_FILES: &[&str] = &[
    ICON_MASTER_SVG,
    "termoth-1024.png",
    "termoth-512.png",
    "termoth-256.png",
    "termoth-128.png",
    "termoth-64.png",
    "termoth-32.png",
    "termoth-16.png",
    "Termoth.icns",
    "termoth.ico",
];

#[cfg(target_os = "macos")]
const MACOS_CODESIGN_BIN: &str = "/usr/bin/codesign";

const MAX_TEMP_DIR_ATTEMPTS: usize = 32;

static TEMP_NAME_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
struct MacosBundleInputs {
    app_bin: PathBuf,
    daemon_bin: PathBuf,
    cli_bin: PathBuf,
    hook_bin: PathBuf,
    info_plist: PathBuf,
    icns_icon: PathBuf,
}

fn cmd_verify_icons(args: &[String]) -> Result<(), Box<dyn Error>> {
    if !args.is_empty() {
        return Err("verify-icons does not accept extra arguments".into());
    }
    let root = workspace_root()?;
    let icons_dir = root.join("assets").join("icons");
    let count = verify_icons_dir(&icons_dir)?;
    println!(
        "Icon SHA-256 verification passed ({count} files in {}).",
        icons_dir.display()
    );
    Ok(())
}

fn verify_icons_dir(icons_dir: &Path) -> Result<usize, Box<dyn Error>> {
    let sums_path = verify_regular_file_under(icons_dir, &["SHA256SUMS"])?;
    let raw = fs::read_to_string(&sums_path)
        .map_err(|err| format!("failed to read {}: {err}", sums_path.display()))?;

    let mut verified: BTreeSet<String> = BTreeSet::new();
    for (idx, line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((expected_sha, raw_name)) = trimmed.split_once("  ") else {
            return Err(format!(
                "{}:{line_no}: expected '<sha256>  <filename>' format",
                sums_path.display()
            )
            .into());
        };
        validate_sha256_lowercase(expected_sha)?;
        let file_name = raw_name.trim();
        validate_archive_entry_path(file_name)?;
        if file_name.contains('/') || file_name.contains('\\') || file_name == "SHA256SUMS" {
            return Err(format!(
                "{}:{line_no}: invalid icon manifest entry '{file_name}'",
                sums_path.display()
            )
            .into());
        }
        if !verified.insert(file_name.to_owned()) {
            return Err(format!(
                "{}:{line_no}: duplicate icon manifest entry '{file_name}'",
                sums_path.display()
            )
            .into());
        }

        let target = verify_regular_file_under(icons_dir, &[file_name])?;
        let actual_sha = if file_name == ICON_MASTER_SVG {
            // Normalize CRLF -> LF for the XML text master so Windows `core.autocrlf=true`
            // checkouts verify against the canonical LF SHA-256 digest in `SHA256SUMS`.
            sha256_lf_normalized(&target)?
        } else {
            sha256_file(&target)?
        };
        if actual_sha != expected_sha {
            return Err(format!(
                "SHA-256 mismatch for {}\n  expected: {expected_sha}\n  actual:   {actual_sha}",
                target.display()
            )
            .into());
        }
    }

    for required in REQUIRED_ICON_FILES {
        if !verified.contains(*required) {
            return Err(format!(
                "assets/icons/SHA256SUMS missing required icon asset '{required}'"
            )
            .into());
        }
    }

    let svg_path = verify_regular_file_under(icons_dir, &[ICON_MASTER_SVG])?;
    let svg_text = fs::read_to_string(&svg_path)
        .map_err(|err| format!("failed to read {}: {err}", svg_path.display()))?;
    if !svg_text.contains("<svg") {
        return Err(format!(
            "canonical master icon {} is missing <svg> root element",
            svg_path.display()
        )
        .into());
    }

    for entry in fs::read_dir(icons_dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Err(
                format!("rejected symlink inside icon directory: {}", path.display()).into(),
            );
        }
        if !meta.file_type().is_file() {
            return Err(format!(
                "rejected unexpected non-file entry inside icon directory: {}",
                path.display()
            )
            .into());
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err(format!("non-UTF-8 filename in icon directory: {}", path.display()).into());
        };
        if name_str != "SHA256SUMS" && !verified.contains(name_str) {
            return Err(format!(
                "untracked icon file missing from SHA256SUMS: {}",
                path.display()
            )
            .into());
        }
    }

    Ok(verified.len())
}

fn cmd_bundle_macos(args: &[String]) -> Result<(), Box<dyn Error>> {
    let mut profile = "release".to_owned();
    let mut target_dir: Option<PathBuf> = None;
    let mut out_arg: Option<PathBuf> = None;
    let mut install = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--release" => profile = "release".to_owned(),
            "--debug" => profile = "debug".to_owned(),
            "--profile" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--profile requires a value".into());
                };
                profile = val.clone();
            }
            "--target-dir" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--target-dir requires a value".into());
                };
                target_dir = Some(PathBuf::from(val));
            }
            "--out" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--out requires a value".into());
                };
                if val.trim().is_empty() {
                    return Err("--out requires a non-empty path".into());
                }
                out_arg = Some(PathBuf::from(val));
            }
            "--install" => install = true,
            other => return Err(format!("unknown flag '{other}' for bundle-macos").into()),
        }
        i += 1;
    }

    validate_profile_name(&profile)?;
    if install && !cfg!(target_os = "macos") {
        return Err("--install is only supported on macOS".into());
    }

    let root = workspace_root()?;
    let cargo_target_dir = target_dir
        .or_else(|| non_empty_env("CARGO_TARGET_DIR").map(PathBuf::from))
        .unwrap_or_else(|| root.join("target"));
    let profile_dir = cargo_target_dir.join(&profile);

    let inputs = resolve_macos_bundle_inputs(&root, &profile_dir, &profile)?;
    let bundle_path = resolve_macos_bundle_out(out_arg, &profile_dir);

    stage_and_swap_macos_bundle(&inputs, &bundle_path, cfg!(target_os = "macos"))?;
    println!("Bundled macOS app -> {}", bundle_path.display());

    if install {
        let apps_dir = resolve_user_applications_dir()?;
        let install_dst = apps_dir.join("Termoth.app");
        refuse_symlink_path(&install_dst, "installed macOS bundle destination")?;
        let same_destination = match (
            fs::canonicalize(&bundle_path),
            fs::canonicalize(&install_dst),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => bundle_path == install_dst,
        };
        if !same_destination {
            stage_and_swap_macos_bundle(&inputs, &install_dst, cfg!(target_os = "macos"))?;
        }
        println!("Installed macOS app -> {}", install_dst.display());
    }

    Ok(())
}

fn resolve_macos_bundle_inputs(
    root: &Path,
    profile_dir: &Path,
    profile: &str,
) -> Result<MacosBundleInputs, Box<dyn Error>> {
    let build_hint = if profile == "release" {
        "cargo build --release -p termoth-app -p termoth-daemon -p termoth-cli -p termoth-hook"
    } else if profile == "debug" {
        "cargo build -p termoth-app -p termoth-daemon -p termoth-cli -p termoth-hook"
    } else {
        "cargo build --profile <name> -p termoth-app -p termoth-daemon -p termoth-cli -p termoth-hook"
    };

    let require_bin = |name: &str| -> Result<PathBuf, Box<dyn Error>> {
        let path = profile_dir.join(name);
        if !is_regular_file_not_symlink(&path) {
            return Err(format!(
                "missing compiled binary '{name}' (expected regular file at {}); build first with `{build_hint}`",
                path.display()
            )
            .into());
        }
        Ok(path)
    };

    let app_bin = require_bin("termoth-app")?;
    let daemon_bin = require_bin("termothd")?;
    let cli_bin = require_bin("termoth")?;
    let hook_bin = require_bin("termoth-hook")?;

    let info_plist = verify_regular_file_under(root, &["assets", "macos", "Info.plist"])?;
    let icns_icon = verify_regular_file_under(root, &["assets", "icons", "Termoth.icns"])?;
    let _ = verify_icons_dir(&root.join("assets").join("icons"))?;

    Ok(MacosBundleInputs {
        app_bin,
        daemon_bin,
        cli_bin,
        hook_bin,
        info_plist,
        icns_icon,
    })
}

fn has_app_bundle_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
}

fn resolve_macos_bundle_out(out_arg: Option<PathBuf>, profile_dir: &Path) -> PathBuf {
    match out_arg {
        None => profile_dir.join("Termoth.app"),
        Some(path) => {
            if has_app_bundle_extension(&path) {
                path
            } else {
                path.join("Termoth.app")
            }
        }
    }
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;

        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

fn resolve_user_applications_dir() -> Result<PathBuf, Box<dyn Error>> {
    let home = non_empty_env("HOME")
        .ok_or("HOME environment variable is unset; cannot install into ~/Applications")?;
    ensure_user_applications_dir(Path::new(&home))
}

fn ensure_user_applications_dir(home_dir: &Path) -> Result<PathBuf, Box<dyn Error>> {
    if !is_real_dir_not_symlink(home_dir) {
        return Err(format!(
            "refusing non-directory or symlinked HOME path: {}",
            home_dir.display()
        )
        .into());
    }
    let apps_dir = home_dir.join("Applications");
    match fs::symlink_metadata(&apps_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!(
                    "refusing symlinked or non-directory install root: {}",
                    apps_dir.display()
                )
                .into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;

                let mode = meta.permissions().mode();
                if mode & 0o022 != 0 {
                    let perm_bits = mode & 0o7777;
                    return Err(format!(
                        "refusing group- or world-writable install root {} (mode {perm_bits:04o}; expected no group/other write bits)",
                        apps_dir.display()
                    )
                    .into());
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            create_private_dir(&apps_dir)?;
        }
        Err(err) => return Err(err.into()),
    }
    Ok(apps_dir)
}

fn refuse_symlink_path(path: &Path, label: &str) -> Result<(), Box<dyn Error>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(format!("refusing symlinked {label}: {}", path.display()).into())
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

#[cfg(unix)]
fn set_unix_mode(path: &Path, mode: u32) -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_unix_mode(_path: &Path, _mode: u32) -> Result<(), Box<dyn Error>> {
    Ok(())
}

fn copy_regular_verified(src: &Path, dst: &Path, mode: u32) -> Result<(), Box<dyn Error>> {
    if !is_regular_file_not_symlink(src) {
        return Err(format!(
            "refusing to bundle non-regular or symlinked source file: {}",
            src.display()
        )
        .into());
    }
    let src_sha = sha256_file(src)?;
    fs::copy(src, dst)?;
    let dst_sha = sha256_file(dst)?;
    if dst_sha != src_sha {
        return Err(format!(
            "integrity mismatch while bundling {} -> {} (expected {src_sha}, got {dst_sha})",
            src.display(),
            dst.display()
        )
        .into());
    }
    set_unix_mode(dst, mode)?;
    Ok(())
}

fn unpredictable_suffix() -> String {
    let seq = TEMP_NAME_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher_a = RandomState::new().build_hasher();
    hasher_a.write_u32(pid);
    hasher_a.write_u128(nanos);
    hasher_a.write_u64(seq);
    let rand_a = hasher_a.finish();
    let mut hasher_b = RandomState::new().build_hasher();
    hasher_b.write_u64(rand_a);
    hasher_b.write_u64(seq.wrapping_add(1));
    let rand_b = hasher_b.finish();
    format!("{pid}-{seq}-{rand_a:016x}{rand_b:016x}")
}

fn create_unique_sibling_dir(
    parent: &Path,
    bundle_name: &str,
    kind: &str,
) -> Result<PathBuf, Box<dyn Error>> {
    for _ in 0..MAX_TEMP_DIR_ATTEMPTS {
        let candidate = parent.join(format!(".{bundle_name}.{kind}.{}", unpredictable_suffix()));
        match create_private_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!(
                    "failed to create temporary {kind} directory {}: {err}",
                    candidate.display()
                )
                .into());
            }
        }
    }
    Err(format!(
        "exhausted {MAX_TEMP_DIR_ATTEMPTS} attempts to create unique {kind} directory in {}",
        parent.display()
    )
    .into())
}

/// Records when the bundle was made, so that a running app can tell that a newer build was
/// installed over it. A file without a closing `</dict>` is left as it is.
fn stamp_build_time(plist: &Path) -> Result<(), Box<dyn Error>> {
    let mut text = fs::read_to_string(plist)?;
    if let Some(end) = text.rfind("</dict>") {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        text.insert_str(
            end,
            &format!("\t<key>TermothBuildTime</key>\n\t<string>{now}</string>\n"),
        );
        fs::write(plist, text)?;
    }
    Ok(())
}

fn populate_macos_bundle_dir(
    stage_dir: &Path,
    inputs: &MacosBundleInputs,
) -> Result<(), Box<dyn Error>> {
    set_unix_mode(stage_dir, 0o755)?;

    let contents = stage_dir.join("Contents");
    let macos_dir = contents.join("MacOS");
    let resources_dir = contents.join("Resources");
    let resources_bin_dir = resources_dir.join("bin");

    fs::create_dir(&contents)?;
    set_unix_mode(&contents, 0o755)?;
    fs::create_dir(&macos_dir)?;
    set_unix_mode(&macos_dir, 0o755)?;
    fs::create_dir(&resources_dir)?;
    set_unix_mode(&resources_dir, 0o755)?;
    fs::create_dir(&resources_bin_dir)?;
    set_unix_mode(&resources_bin_dir, 0o755)?;

    let pkg_info = contents.join("PkgInfo");
    fs::write(&pkg_info, b"APPL????")?;
    set_unix_mode(&pkg_info, 0o644)?;

    let plist = contents.join("Info.plist");
    copy_regular_verified(&inputs.info_plist, &plist, 0o644)?;
    stamp_build_time(&plist)?;
    copy_regular_verified(
        &inputs.icns_icon,
        &resources_dir.join("Termoth.icns"),
        0o644,
    )?;
    copy_regular_verified(&inputs.app_bin, &macos_dir.join("Termoth"), 0o755)?;
    copy_regular_verified(&inputs.daemon_bin, &macos_dir.join("termothd"), 0o755)?;
    copy_regular_verified(&inputs.cli_bin, &resources_bin_dir.join("termoth"), 0o755)?;
    copy_regular_verified(
        &inputs.hook_bin,
        &resources_bin_dir.join("termoth-hook"),
        0o755,
    )?;

    Ok(())
}

#[cfg(target_os = "macos")]
fn adhoc_codesign_target(target: &Path) -> Result<(), Box<dyn Error>> {
    let out = Command::new(MACOS_CODESIGN_BIN)
        .args(["--force", "--sign", "-", "--"])
        .arg(target)
        .output()
        .map_err(|err| {
            format!(
                "failed to execute '{MACOS_CODESIGN_BIN}' for {}: {err}",
                target.display()
            )
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "'{MACOS_CODESIGN_BIN}' failed with {} for {}: {}",
            out.status,
            target.display(),
            stderr.trim()
        )
        .into());
    }
    Ok(())
}

fn adhoc_codesign_macos_bundle(bundle_dir: &Path) -> Result<(), Box<dyn Error>> {
    #[cfg(target_os = "macos")]
    {
        // Sign nested helper executables inside-out before signing the app bundle itself,
        // avoiding Apple's deprecated `--deep` option and failing closed if codesign is absent.
        adhoc_codesign_target(&bundle_dir.join("Contents").join("MacOS").join("termothd"))?;
        adhoc_codesign_target(
            &bundle_dir
                .join("Contents")
                .join("Resources")
                .join("bin")
                .join("termoth"),
        )?;
        adhoc_codesign_target(
            &bundle_dir
                .join("Contents")
                .join("Resources")
                .join("bin")
                .join("termoth-hook"),
        )?;
        adhoc_codesign_target(bundle_dir)?;
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = bundle_dir;
        Ok(())
    }
}

fn stage_and_swap_macos_bundle(
    inputs: &MacosBundleInputs,
    dst_bundle: &Path,
    sign_bundle: bool,
) -> Result<(), Box<dyn Error>> {
    refuse_symlink_path(dst_bundle, "macOS bundle destination")?;
    if let Ok(meta) = fs::symlink_metadata(dst_bundle)
        && !meta.file_type().is_dir()
    {
        return Err(format!(
            "refusing to overwrite non-directory bundle path: {}",
            dst_bundle.display()
        )
        .into());
    }

    let bundle_name = dst_bundle
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .ok_or_else(|| format!("invalid bundle output path: {}", dst_bundle.display()))?;
    let parent = match dst_bundle.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    refuse_symlink_path(parent, "macOS bundle output directory")?;
    fs::create_dir_all(parent)?;
    if !is_real_dir_not_symlink(parent) {
        return Err(format!(
            "macOS bundle parent is not a real directory: {}",
            parent.display()
        )
        .into());
    }

    let stage_holder = create_unique_sibling_dir(parent, bundle_name, "stage")?;
    let stage_bundle_name = if has_app_bundle_extension(Path::new(bundle_name)) {
        bundle_name
    } else {
        "Termoth.app"
    };
    let stage_bundle = stage_holder.join(stage_bundle_name);

    if let Err(err) = fs::create_dir(&stage_bundle) {
        let _ = remove_path_cleanly(&stage_holder);
        return Err(err.into());
    }

    if let Err(err) = populate_macos_bundle_dir(&stage_bundle, inputs) {
        let _ = remove_path_cleanly(&stage_holder);
        return Err(err);
    }

    if sign_bundle && let Err(err) = adhoc_codesign_macos_bundle(&stage_bundle) {
        let _ = remove_path_cleanly(&stage_holder);
        return Err(err);
    }

    if let Err(err) = refuse_symlink_path(dst_bundle, "macOS bundle destination") {
        let _ = remove_path_cleanly(&stage_holder);
        return Err(err);
    }
    match fs::symlink_metadata(dst_bundle) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if let Err(rename_err) = fs::rename(&stage_bundle, dst_bundle) {
                let _ = remove_path_cleanly(&stage_holder);
                return Err(rename_err.into());
            }
            let _ = remove_path_cleanly(&stage_holder);
            Ok(())
        }
        Ok(meta) if meta.file_type().is_dir() => {
            let backup_holder = match create_unique_sibling_dir(parent, bundle_name, "old") {
                Ok(dir) => dir,
                Err(err) => {
                    let _ = remove_path_cleanly(&stage_holder);
                    return Err(err);
                }
            };
            let backup_dir = backup_holder.join(bundle_name);
            if let Err(err) = fs::rename(dst_bundle, &backup_dir) {
                let _ = remove_path_cleanly(&backup_holder);
                let _ = remove_path_cleanly(&stage_holder);
                return Err(err.into());
            }
            if let Err(swap_err) = fs::rename(&stage_bundle, dst_bundle) {
                let _ = remove_path_cleanly(&stage_holder);
                if let Err(rollback_err) = fs::rename(&backup_dir, dst_bundle) {
                    return Err(format!(
                        "failed to swap new bundle into {}: {swap_err}; rollback from {} also failed: {rollback_err}",
                        dst_bundle.display(),
                        backup_dir.display()
                    )
                    .into());
                }
                let _ = remove_path_cleanly(&backup_holder);
                return Err(format!(
                    "failed to swap new bundle into {} (rolled back previous bundle): {swap_err}",
                    dst_bundle.display()
                )
                .into());
            }
            let _ = remove_path_cleanly(&stage_holder);
            let _ = remove_path_cleanly(&backup_holder);
            Ok(())
        }
        Ok(_) => {
            let _ = remove_path_cleanly(&stage_holder);
            Err(format!(
                "refusing to overwrite non-directory bundle path: {}",
                dst_bundle.display()
            )
            .into())
        }
        Err(err) => {
            let _ = remove_path_cleanly(&stage_holder);
            Err(err.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn make_temp_dir(prefix: &str) -> Result<PathBuf, Box<dyn Error>> {
        let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "termoth-xtask-{prefix}-{}-{seq}",
            std::process::id()
        ));
        remove_path_cleanly(&dir)?;
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn verify_icons_manifest_checks_repo_assets_and_rejects_tampering() -> Result<(), Box<dyn Error>>
    {
        let root = workspace_root()?;
        let repo_icons = root.join("assets").join("icons");
        let verified = verify_icons_dir(&repo_icons)?;
        assert!(verified >= REQUIRED_ICON_FILES.len());

        let tmp = make_temp_dir("verify-icons")?;
        for entry in fs::read_dir(&repo_icons)? {
            let entry = entry?;
            fs::copy(entry.path(), tmp.join(entry.file_name()))?;
        }
        assert_eq!(verify_icons_dir(&tmp)?, verified);

        // Tamper with a tracked PNG and verify SHA-256 mismatch is rejected.
        fs::write(tmp.join("termoth-16.png"), b"corrupted-icon-bytes")?;
        assert!(verify_icons_dir(&tmp).is_err());

        // Restore PNG, then tamper with the SVG master and verify SHA-256 catches it.
        fs::copy(
            repo_icons.join("termoth-16.png"),
            tmp.join("termoth-16.png"),
        )?;
        fs::write(
            tmp.join(ICON_MASTER_SVG),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"><!-- tampered --></svg>\n",
        )?;
        assert!(verify_icons_dir(&tmp).is_err());

        remove_path_cleanly(&tmp)?;
        Ok(())
    }

    #[test]
    fn bundle_macos_stages_atomically_and_rejects_symlink_target() -> Result<(), Box<dyn Error>> {
        let tmp = make_temp_dir("bundle-macos")?;
        let src_dir = tmp.join("src");
        fs::create_dir_all(&src_dir)?;

        let app_bin = src_dir.join("termoth-app");
        let daemon_bin = src_dir.join("termothd");
        let cli_bin = src_dir.join("termoth");
        let hook_bin = src_dir.join("termoth-hook");
        let info_plist = src_dir.join("Info.plist");
        let icns_icon = src_dir.join("Termoth.icns");

        fs::write(&app_bin, b"app-binary-v1")?;
        fs::write(&daemon_bin, b"daemon-binary-v1")?;
        fs::write(&cli_bin, b"cli-binary-v1")?;
        fs::write(&hook_bin, b"hook-binary-v1")?;
        fs::write(&info_plist, b"<plist/>")?;
        fs::write(&icns_icon, b"icns-payload")?;

        // Verify resolve_macos_bundle_inputs validates real repo icons and rejects tampering.
        let repo_root = workspace_root()?;
        let resolved = resolve_macos_bundle_inputs(&repo_root, &src_dir, "release")?;
        assert_eq!(resolved.app_bin, app_bin);
        assert_eq!(resolved.hook_bin, hook_bin);

        let bad_root = tmp.join("bad-root");
        fs::create_dir_all(bad_root.join("assets").join("macos"))?;
        fs::create_dir_all(bad_root.join("assets").join("icons"))?;
        fs::copy(
            repo_root.join("assets").join("macos").join("Info.plist"),
            bad_root.join("assets").join("macos").join("Info.plist"),
        )?;
        for entry in fs::read_dir(repo_root.join("assets").join("icons"))? {
            let entry = entry?;
            fs::copy(
                entry.path(),
                bad_root
                    .join("assets")
                    .join("icons")
                    .join(entry.file_name()),
            )?;
        }
        fs::write(
            bad_root.join("assets").join("icons").join("Termoth.icns"),
            b"tampered-icns",
        )?;
        assert!(resolve_macos_bundle_inputs(&bad_root, &src_dir, "release").is_err());

        let inputs = MacosBundleInputs {
            app_bin: app_bin.clone(),
            daemon_bin,
            cli_bin,
            hook_bin,
            info_plist,
            icns_icon,
        };

        let out_dir = tmp.join("dist");
        let bundle = resolve_macos_bundle_out(Some(out_dir.clone()), &src_dir);
        assert_eq!(bundle, out_dir.join("Termoth.app"));

        // Stage without codesign since fixture binaries are synthetic byte payloads.
        stage_and_swap_macos_bundle(&inputs, &bundle, false)?;

        let mut fresh_entries: Vec<String> = fs::read_dir(&out_dir)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, std::io::Error>>()?;
        fresh_entries.sort();
        assert_eq!(fresh_entries, vec!["Termoth.app"]);

        assert_eq!(
            fs::read(bundle.join("Contents/MacOS/Termoth"))?,
            b"app-binary-v1"
        );
        assert_eq!(
            fs::read(bundle.join("Contents/MacOS/termothd"))?,
            b"daemon-binary-v1"
        );
        assert_eq!(
            fs::read(bundle.join("Contents/Resources/bin/termoth"))?,
            b"cli-binary-v1"
        );
        assert_eq!(
            fs::read(bundle.join("Contents/Resources/bin/termoth-hook"))?,
            b"hook-binary-v1"
        );
        assert_eq!(fs::read(bundle.join("Contents/Info.plist"))?, b"<plist/>");
        assert_eq!(
            fs::read(bundle.join("Contents/Resources/Termoth.icns"))?,
            b"icns-payload"
        );
        assert_eq!(fs::read(bundle.join("Contents/PkgInfo"))?, b"APPL????");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            for dir_rel in ["Contents/MacOS", "Contents/Resources/bin"] {
                let dir_mode = fs::symlink_metadata(bundle.join(dir_rel))?
                    .permissions()
                    .mode();
                assert_eq!(dir_mode & 0o022, 0);
            }
            for bin_rel in [
                "Contents/MacOS/Termoth",
                "Contents/MacOS/termothd",
                "Contents/Resources/bin/termoth",
                "Contents/Resources/bin/termoth-hook",
            ] {
                let bin_mode = fs::symlink_metadata(bundle.join(bin_rel))?
                    .permissions()
                    .mode();
                assert_ne!(bin_mode & 0o111, 0);
                assert_eq!(bin_mode & 0o022, 0);
            }
        }

        // Atomic replacement of an existing bundle swaps cleanly with no leftover temp dirs.
        fs::write(&app_bin, b"app-binary-v2")?;
        stage_and_swap_macos_bundle(&inputs, &bundle, false)?;
        assert_eq!(
            fs::read(bundle.join("Contents/MacOS/Termoth"))?,
            b"app-binary-v2"
        );
        assert_eq!(
            fs::read(bundle.join("Contents/Resources/bin/termoth"))?,
            b"cli-binary-v1"
        );
        assert_eq!(
            fs::read(bundle.join("Contents/Resources/bin/termoth-hook"))?,
            b"hook-binary-v1"
        );

        let mut out_entries: Vec<String> = fs::read_dir(&out_dir)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, std::io::Error>>()?;
        out_entries.sort();
        assert_eq!(out_entries, vec!["Termoth.app"]);

        // Symlinked destination and group/world-writable ~/Applications must be rejected.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            let real_dir = tmp.join("real-target");
            fs::create_dir_all(&real_dir)?;
            let symlink_bundle = tmp.join("Symlinked.app");
            std::os::unix::fs::symlink(&real_dir, &symlink_bundle)?;
            assert!(stage_and_swap_macos_bundle(&inputs, &symlink_bundle, false).is_err());

            let fake_home = tmp.join("fake-home");
            fs::create_dir_all(&fake_home)?;
            let apps_dir = ensure_user_applications_dir(&fake_home)?;
            assert_eq!(
                fs::symlink_metadata(&apps_dir)?.permissions().mode() & 0o777,
                0o700
            );
            set_unix_mode(&apps_dir, 0o775)?;
            assert!(ensure_user_applications_dir(&fake_home).is_err());
            set_unix_mode(&apps_dir, 0o755)?;
            assert_eq!(ensure_user_applications_dir(&fake_home)?, apps_dir);
        }

        remove_path_cleanly(&tmp)?;
        Ok(())
    }
}
