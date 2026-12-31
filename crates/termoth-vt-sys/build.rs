use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

const MANIFEST_RAW: &str = include_str!("artifacts.toml");
const VERIFIED_STAMP_FILE: &str = ".verified-sha256";

const POWERSHELL_SAFE_UNZIP_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$src = $env:TERMOTH_ARCHIVE_SRC
$dst = $env:TERMOTH_ARCHIVE_DST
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

#[derive(Debug, Clone)]
struct TargetSpec {
    cache_dir: String,
    filename: String,
    url: String,
    sha256: String,
    archive_kind: String,
    zig_target: String,
}

#[derive(Debug, Clone)]
struct ArchiveSpec {
    filename: String,
    url: String,
    sha256: String,
}

#[derive(Debug, Clone)]
struct Manifest {
    version: String,
    zig_min_version: String,
    zig_recommended_version: String,
    source: ArchiveSpec,
    deps: ArchiveSpec,
    targets: BTreeMap<String, TargetSpec>,
}

#[derive(Debug, Clone)]
struct ResolvedPrefix {
    root: PathBuf,
    lib_dir: PathBuf,
    include_dir: PathBuf,
    dll_path: Option<PathBuf>,
    pdb_path: Option<PathBuf>,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("termoth-vt-sys build error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=artifacts.toml");
    for var in [
        "TERMOTH_VT_PREBUILT_DIR",
        "TERMOTH_VT_FROM_SOURCE",
        "TERMOTH_VT_ARTIFACT_URL",
        "TERMOTH_VT_ARTIFACT_SHA256",
        "TERMOTH_VT_CACHE_DIR",
        "TERMOTH_VT_ZIG",
        "ZIG",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let manifest = parse_manifest(MANIFEST_RAW)?;
    let target = env::var("TARGET")?;
    let target_os = env::var("CARGO_CFG_TARGET_OS")?;
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH")?;
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);

    let from_source = env::var("TERMOTH_VT_FROM_SOURCE")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false);

    let resolved = if from_source {
        let cache_root = resolve_cache_root()?;
        build_from_source(&manifest, &target, &target_os, &target_arch, &cache_root)?
    } else if let Some(prebuilt_dir) = non_empty_env("TERMOTH_VT_PREBUILT_DIR") {
        let dir = PathBuf::from(&prebuilt_dir);
        locate_in_dir(&dir, &target_os, &target_arch, &manifest.version).ok_or_else(|| {
            format!(
                "TERMOTH_VT_PREBUILT_DIR={} does not contain a valid libghostty-vt {} layout for {}-{}",
                dir.display(),
                manifest.version,
                target_arch,
                target_os
            )
        })?
    } else {
        let cache_root = resolve_cache_root()?;
        resolve_prebuilt(&manifest, &target, &target_os, &target_arch, &cache_root)?
    };

    emit_link_directives(&resolved, &target_os, &out_dir, &manifest.version)?;
    Ok(())
}

fn emit_link_directives(
    resolved: &ResolvedPrefix,
    target_os: &str,
    out_dir: &Path,
    version: &str,
) -> Result<(), Box<dyn Error>> {
    println!("cargo:root={}", resolved.root.display());
    println!("cargo:lib_dir={}", resolved.lib_dir.display());
    println!("cargo:include={}", resolved.include_dir.display());
    println!("cargo:version={version}");
    println!(
        "cargo:rustc-link-search=native={}",
        resolved.lib_dir.display()
    );

    match target_os {
        "macos" | "linux" => {
            println!("cargo:rustc-link-lib=static=ghostty-vt");
        }
        "windows" => {
            println!("cargo:rustc-link-lib=dylib=ghostty-vt");
            let dll_src = resolved.dll_path.as_ref().ok_or_else(|| {
                format!(
                    "Windows build requires ghostty-vt.dll alongside ghostty-vt.lib (root: {})",
                    resolved.root.display()
                )
            })?;
            let out_dll = out_dir.join("ghostty-vt.dll");
            copy_if_changed(dll_src, &out_dll)?;
            println!("cargo:dll_path={}", out_dll.display());
            println!("cargo:dll_dir={}", out_dir.display());

            if let Some(pdb_src) = resolved.pdb_path.as_ref() {
                let out_pdb = out_dir.join("ghostty-vt.pdb");
                copy_if_changed(pdb_src, &out_pdb)?;
                println!("cargo:pdb_path={}", out_pdb.display());
            }

            stage_windows_runtime_artifacts(out_dir, dll_src, resolved.pdb_path.as_deref())?;
        }
        other => {
            return Err(format!("unsupported target_os for termoth-vt-sys: {other}").into());
        }
    }

    Ok(())
}

fn stage_windows_runtime_artifacts(
    out_dir: &Path,
    dll_src: &Path,
    pdb_src: Option<&Path>,
) -> Result<(), Box<dyn Error>> {
    // OUT_DIR is typically <target_dir>/<profile>/build/<pkg>-<hash>/out.
    let Some(profile_dir) = out_dir.ancestors().nth(3) else {
        return Ok(());
    };
    let candidate_dirs = [profile_dir.to_path_buf(), profile_dir.join("deps")];
    for dir in candidate_dirs {
        if !dir.is_dir() {
            continue;
        }
        copy_if_changed(dll_src, &dir.join("ghostty-vt.dll"))?;
        if let Some(pdb) = pdb_src {
            copy_if_changed(pdb, &dir.join("ghostty-vt.pdb"))?;
        }
    }
    Ok(())
}

fn copy_if_changed(src: &Path, dst: &Path) -> Result<(), Box<dyn Error>> {
    if let (Ok(src_meta), Ok(dst_meta)) = (fs::metadata(src), fs::metadata(dst))
        && src_meta.len() == dst_meta.len()
        && sha256_file(src)? == sha256_file(dst)?
    {
        return Ok(());
    }
    fs::copy(src, dst)?;
    Ok(())
}

fn keyed_extract_dir(version_dir: &Path, cache_dir: &str, expected_sha: &str) -> PathBuf {
    let prefix = &expected_sha[..16.min(expected_sha.len())];
    version_dir.join(format!("{cache_dir}-{prefix}"))
}

fn is_verified_stamp(dir: &Path, expected_stamp: &str) -> bool {
    let stamp = dir.join(VERIFIED_STAMP_FILE);
    match fs::read_to_string(stamp) {
        Ok(contents) => contents.trim().eq_ignore_ascii_case(expected_stamp),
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
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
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

fn resolve_prebuilt(
    manifest: &Manifest,
    target: &str,
    target_os: &str,
    target_arch: &str,
    cache_root: &Path,
) -> Result<ResolvedPrefix, Box<dyn Error>> {
    let spec = manifest.targets.get(target).ok_or_else(|| {
        format!(
            "target '{target}' is not listed in artifacts.toml; set TERMOTH_VT_PREBUILT_DIR or TERMOTH_VT_FROM_SOURCE=1"
        )
    })?;

    let (download_url, expected_sha, archive_kind, is_override) = if let Some(url_override) =
        non_empty_env("TERMOTH_VT_ARTIFACT_URL")
    {
        let sha_override = non_empty_env("TERMOTH_VT_ARTIFACT_SHA256").ok_or(
                "TERMOTH_VT_ARTIFACT_URL is set without TERMOTH_VT_ARTIFACT_SHA256; SHA-256 verification is mandatory",
            )?;
        let kind = infer_archive_kind_from_url(&url_override, &spec.archive_kind);
        (
            url_override,
            sha_override.trim().to_ascii_lowercase(),
            kind,
            true,
        )
    } else {
        if spec.sha256.is_empty() {
            return Err(format!(
                    "No pinned SHA-256 prebuilt release hash is configured yet for target '{target}' in crates/termoth-vt-sys/artifacts.toml.\n\
                     Resolve this using one of:\n\
                     1) Set TERMOTH_VT_PREBUILT_DIR=/path/to/libghostty-vt-{ver} (containing lib/libghostty-vt.a and include/ghostty/vt.h)\n\
                     2) Set TERMOTH_VT_ARTIFACT_URL and TERMOTH_VT_ARTIFACT_SHA256 to a verified vt-v{ver} archive\n\
                     3) Build offline from source with TERMOTH_VT_FROM_SOURCE=1 (requires Zig {zig_rec} / min {zig_min})",
                    ver = manifest.version,
                    zig_rec = manifest.zig_recommended_version,
                    zig_min = manifest.zig_min_version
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

    validate_https_url(&download_url)?;
    validate_sha256_format(&expected_sha)?;

    let version_dir = cache_root.join(&manifest.version);
    let extract_dir = keyed_extract_dir(&version_dir, &spec.cache_dir, &expected_sha);
    if extract_dir.is_dir()
        && is_verified_stamp(&extract_dir, &expected_sha)
        && let Some(existing) =
            locate_in_dir(&extract_dir, target_os, target_arch, &manifest.version)
    {
        return Ok(existing);
    }

    // Stale, missing-stamp, or incomplete cache dir: delete cleanly and re-extract.
    if fs::symlink_metadata(&extract_dir).is_ok() {
        remove_path_cleanly(&extract_dir)?;
    }

    fs::create_dir_all(&version_dir)?;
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
    let archive_path = version_dir.join(&archive_name);
    ensure_verified_archive(&archive_path, &download_url, &expected_sha)?;

    extract_archive_atomically(&archive_path, &archive_kind, &extract_dir, &expected_sha)?;

    locate_in_dir(&extract_dir, target_os, target_arch, &manifest.version).ok_or_else(|| {
        format!(
            "Extracted archive {} into {} but expected libghostty-vt files for {}-{} were not found",
            archive_path.display(),
            extract_dir.display(),
            target_arch,
            target_os
        )
        .into()
    })
}

fn build_from_source(
    manifest: &Manifest,
    target: &str,
    target_os: &str,
    target_arch: &str,
    cache_root: &Path,
) -> Result<ResolvedPrefix, Box<dyn Error>> {
    let zig_target = manifest
        .targets
        .get(target)
        .map(|s| s.zig_target.as_str())
        .ok_or_else(|| format!("no zig_target mapping in artifacts.toml for '{target}'"))?;

    let src_sha = manifest.source.sha256.trim().to_ascii_lowercase();
    let deps_sha = manifest.deps.sha256.trim().to_ascii_lowercase();
    validate_sha256_format(&src_sha)?;
    validate_sha256_format(&deps_sha)?;
    validate_https_url(&manifest.source.url)?;
    validate_https_url(&manifest.deps.url)?;

    let combined_stamp = format!("{src_sha}:{deps_sha}");
    let version_dir = cache_root.join(&manifest.version);
    let staged_dir = version_dir.join(format!(
        "source-{target}-{}-{}",
        &src_sha[..8],
        &deps_sha[..8]
    ));
    if staged_dir.is_dir()
        && is_verified_stamp(&staged_dir, &combined_stamp)
        && let Some(existing) =
            locate_in_dir(&staged_dir, target_os, target_arch, &manifest.version)
    {
        return Ok(existing);
    }
    if fs::symlink_metadata(&staged_dir).is_ok() {
        remove_path_cleanly(&staged_dir)?;
    }

    let zig_bin =
        locate_and_verify_zig(&manifest.zig_min_version, &manifest.zig_recommended_version)?;

    let src_cache = version_dir.join("src");
    fs::create_dir_all(&src_cache)?;

    let src_tarball = src_cache.join(&manifest.source.filename);
    let deps_tarball = src_cache.join(&manifest.deps.filename);
    ensure_verified_archive(&src_tarball, &manifest.source.url, &src_sha)?;
    ensure_verified_archive(&deps_tarball, &manifest.deps.url, &deps_sha)?;

    let work_dir = version_dir.join(format!("build-work-{target}-{}", std::process::id()));
    remove_path_cleanly(&work_dir)?;
    fs::create_dir_all(&work_dir)?;

    let build_result = (|| -> Result<(), Box<dyn Error>> {
        extract_and_verify_archive(&src_tarball, "tar.gz", &work_dir)?;
        extract_and_verify_archive(&deps_tarball, "tar.gz", &work_dir)?;

        let src_dir = work_dir.join(format!("libghostty-vt-{}", manifest.version));
        let deps_dir = work_dir.join(format!("libghostty-vt-{}-deps", manifest.version));
        let empty_zig_cache = work_dir.join("empty-zig-cache");
        let dest_dir = work_dir.join("stage");
        fs::create_dir_all(&empty_zig_cache)?;
        fs::create_dir_all(&dest_dir)?;

        let status = Command::new(&zig_bin)
            .current_dir(&src_dir)
            .env("DESTDIR", &dest_dir)
            .env("ZIG_GLOBAL_CACHE_DIR", &empty_zig_cache)
            .args(["build", "--prefix", "/usr", "--system"])
            .arg(&deps_dir)
            .arg(format!("-Dtarget={zig_target}"))
            .arg("-Doptimize=ReleaseFast")
            .arg("-Dcpu=baseline")
            .status()?;

        if !status.success() {
            return Err(format!("zig build failed with status {status}").into());
        }

        let staged_tmp = version_dir.join(format!("source-{target}.tmp.{}", std::process::id()));
        remove_path_cleanly(&staged_tmp)?;
        copy_dir_recursive(&dest_dir.join("usr"), &staged_tmp)?;
        fs::write(
            staged_tmp.join(VERIFIED_STAMP_FILE),
            format!("{combined_stamp}\n"),
        )?;
        if let Err(err) = fs::rename(&staged_tmp, &staged_dir) {
            if staged_dir.is_dir() && is_verified_stamp(&staged_dir, &combined_stamp) {
                let _ = fs::remove_dir_all(&staged_tmp);
            } else {
                let _ = fs::remove_dir_all(&staged_tmp);
                return Err(err.into());
            }
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&work_dir);
    build_result?;

    locate_in_dir(&staged_dir, target_os, target_arch, &manifest.version).ok_or_else(|| {
        format!(
            "Source build completed into {}, but expected libghostty-vt artifacts for {}-{} were missing",
            staged_dir.display(),
            target_arch,
            target_os
        )
        .into()
    })
}

fn locate_and_verify_zig(min_ver: &str, recommended_ver: &str) -> Result<PathBuf, Box<dyn Error>> {
    let zig_bin = non_empty_env("TERMOTH_VT_ZIG")
        .or_else(|| non_empty_env("ZIG"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("zig"));

    let output = Command::new(&zig_bin).arg("version").output().map_err(|err| {
        format!(
            "TERMOTH_VT_FROM_SOURCE=1 requires Zig {recommended_ver} (minimum {min_ver}), but '{}' could not be executed: {err}",
            zig_bin.display()
        )
    })?;
    if !output.status.success() {
        return Err(format!(
            "'{} version' exited with {}",
            zig_bin.display(),
            output.status
        )
        .into());
    }
    let version_str = String::from_utf8(output.stdout)?.trim().to_owned();
    let actual = parse_semver_triple(&version_str).ok_or_else(|| {
        format!("could not parse Zig version output '{version_str}' (need >= {min_ver})")
    })?;
    let required = parse_semver_triple(min_ver)
        .ok_or_else(|| format!("invalid zig_min_version '{min_ver}' in artifacts.toml"))?;
    if actual < required {
        return Err(format!(
            "Zig {version_str} is too old for libghostty-vt 1.1.0; require >= {min_ver} (recommended {recommended_ver})"
        )
        .into());
    }
    Ok(zig_bin)
}

fn parse_semver_triple(s: &str) -> Option<(u32, u32, u32)> {
    let base = s.split(['-', '+']).next()?;
    let mut parts = base.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}

fn locate_in_dir(
    base: &Path,
    target_os: &str,
    target_arch: &str,
    version: &str,
) -> Option<ResolvedPrefix> {
    if !base.is_dir() {
        return None;
    }
    match target_os {
        "macos" => {
            let candidates = [
                (base.join("lib"), base.join("include")),
                (
                    base.join("ghostty-vt.xcframework/macos-arm64_x86_64"),
                    base.join("ghostty-vt.xcframework/macos-arm64_x86_64/Headers"),
                ),
                (
                    base.join("macos-arm64_x86_64"),
                    base.join("macos-arm64_x86_64/Headers"),
                ),
                (base.to_path_buf(), base.join("Headers")),
                (base.to_path_buf(), base.join("include")),
            ];
            for (lib_dir, include_dir) in candidates {
                if lib_dir.join("libghostty-vt.a").is_file()
                    && include_dir.join("ghostty/vt.h").is_file()
                {
                    return Some(ResolvedPrefix {
                        root: base.to_path_buf(),
                        lib_dir,
                        include_dir,
                        dll_path: None,
                        pdb_path: None,
                    });
                }
            }
            None
        }
        "linux" => {
            let nested = base.join(format!(
                "libghostty-vt-{version}-{target_arch}-linux-gnu.2.28"
            ));
            let candidates = [
                (base.join("lib"), base.join("include")),
                (nested.join("lib"), nested.join("include")),
                (base.to_path_buf(), base.join("include")),
            ];
            for (lib_dir, include_dir) in candidates {
                if lib_dir.join("libghostty-vt.a").is_file()
                    && include_dir.join("ghostty/vt.h").is_file()
                {
                    return Some(ResolvedPrefix {
                        root: base.to_path_buf(),
                        lib_dir,
                        include_dir,
                        dll_path: None,
                        pdb_path: None,
                    });
                }
            }
            None
        }
        "windows" => {
            let nested = base.join(format!("ghostty-vt-{version}-{target_arch}-windows-gnu"));
            let prefixes = [base.to_path_buf(), nested];
            for prefix in prefixes {
                let lib_dir = prefix.join("lib");
                let bin_dir = prefix.join("bin");
                let include_dir = prefix.join("include");
                let import_lib = lib_dir.join("ghostty-vt.lib");
                let dll = bin_dir.join("ghostty-vt.dll");
                let header = include_dir.join("ghostty/vt.h");
                if import_lib.is_file() && dll.is_file() && header.is_file() {
                    let pdb = bin_dir.join("ghostty-vt.pdb");
                    return Some(ResolvedPrefix {
                        root: prefix,
                        lib_dir,
                        include_dir,
                        dll_path: Some(dll),
                        pdb_path: pdb.is_file().then_some(pdb),
                    });
                }
            }
            None
        }
        _ => None,
    }
}

fn ensure_verified_archive(
    archive_path: &Path,
    url: &str,
    expected_sha256: &str,
) -> Result<(), Box<dyn Error>> {
    validate_https_url(url)?;
    validate_sha256_format(expected_sha256)?;

    if archive_path.is_file() {
        let actual = sha256_file(archive_path)?;
        if actual == expected_sha256 {
            return Ok(());
        }
        let _ = fs::remove_file(archive_path);
    }

    let tmp_path = archive_path.with_extension(format!("part.{}", std::process::id()));
    remove_path_cleanly(&tmp_path)?;

    download_file(url, &tmp_path)?;
    let actual = sha256_file(&tmp_path)?;
    if actual != expected_sha256 {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "SHA-256 mismatch for {url}\n  expected: {expected_sha256}\n  actual:   {actual}"
        )
        .into());
    }

    if let Err(err) = fs::rename(&tmp_path, archive_path) {
        if archive_path.is_file() && sha256_file(archive_path)? == expected_sha256 {
            let _ = fs::remove_file(&tmp_path);
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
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
        .status()
        .map_err(|err| format!("failed to execute '{curl}' to download {url}: {err}"))?;
    if !status.success() {
        return Err(format!("'{curl}' failed with status {status} downloading {url}").into());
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

    let mut parts: Vec<&str> = entry_path
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    let _ = parts.pop();
    let mut depth: isize = isize::try_from(parts.len()).unwrap_or(0);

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
    tar: &str,
    list_flag: &str,
    verbose_flag: &str,
    archive_path: &Path,
) -> Result<(), Box<dyn Error>> {
    let list_out = Command::new(tar)
        .arg(list_flag)
        .arg(archive_path)
        .output()
        .map_err(|err| format!("failed to inspect archive with '{tar}': {err}"))?;
    if !list_out.status.success() {
        return Err(format!(
            "'{tar} {list_flag}' failed with {} for {}",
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

    let verbose_out = Command::new(tar)
        .arg(verbose_flag)
        .arg(archive_path)
        .output()
        .map_err(|err| format!("failed to inspect archive metadata with '{tar}': {err}"))?;
    if !verbose_out.status.success() {
        return Err(format!(
            "'{tar} {verbose_flag}' failed with {} for {}",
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

fn verify_extracted_tree(dst_dir: &Path) -> Result<(), Box<dyn Error>> {
    let canonical_root = fs::canonicalize(dst_dir)?;
    verify_tree_recursive(&canonical_root, &canonical_root)
}

fn verify_tree_recursive(canonical_root: &Path, dir: &Path) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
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
            verify_tree_recursive(canonical_root, &path)?;
        }
    }
    Ok(())
}

fn extract_archive_atomically(
    archive_path: &Path,
    archive_kind: &str,
    dst_dir: &Path,
    expected_sha: &str,
) -> Result<(), Box<dyn Error>> {
    let parent = dst_dir
        .parent()
        .ok_or_else(|| format!("invalid extraction directory: {}", dst_dir.display()))?;
    fs::create_dir_all(parent)?;

    let file_name = dst_dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid directory name: {}", dst_dir.display()))?;
    let tmp_dir = parent.join(format!("{file_name}.tmp.{}", std::process::id()));
    remove_path_cleanly(&tmp_dir)?;
    fs::create_dir_all(&tmp_dir)?;

    if let Err(err) = extract_and_verify_archive(archive_path, archive_kind, &tmp_dir) {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(err);
    }

    if let Err(err) = fs::write(
        tmp_dir.join(VERIFIED_STAMP_FILE),
        format!("{expected_sha}\n"),
    ) {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(err.into());
    }

    if let Err(err) = fs::rename(&tmp_dir, dst_dir) {
        if dst_dir.is_dir() && is_verified_stamp(dst_dir, expected_sha) {
            let _ = fs::remove_dir_all(&tmp_dir);
        } else {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(err.into());
        }
    }
    Ok(())
}

fn extract_and_verify_archive(
    archive_path: &Path,
    archive_kind: &str,
    dst_dir: &Path,
) -> Result<(), Box<dyn Error>> {
    extract_archive(archive_path, archive_kind, dst_dir)?;
    verify_extracted_tree(dst_dir)?;
    Ok(())
}

fn extract_archive(
    archive_path: &Path,
    archive_kind: &str,
    dst_dir: &Path,
) -> Result<(), Box<dyn Error>> {
    match archive_kind {
        "zip" => {
            if cfg!(windows) {
                let has_tar_exe = Command::new("tar.exe")
                    .arg("--version")
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if has_tar_exe {
                    validate_tar_listing("tar.exe", "-tf", "-tvf", archive_path)?;
                    let tar_status = Command::new("tar.exe")
                        .arg("-xf")
                        .arg(archive_path)
                        .arg("-C")
                        .arg(dst_dir)
                        .status()?;
                    if tar_status.success() {
                        return Ok(());
                    }
                }
                let ps_status = Command::new("powershell")
                    .env("TERMOTH_ARCHIVE_SRC", archive_path)
                    .env("TERMOTH_ARCHIVE_DST", dst_dir)
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        POWERSHELL_SAFE_UNZIP_SCRIPT,
                    ])
                    .status()?;
                if !ps_status.success() {
                    return Err(format!(
                        "failed to extract zip archive {} via tar.exe and PowerShell",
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
                    .status()
                    .map_err(|err| {
                        format!(
                            "failed to invoke 'unzip' to extract {}: {err}",
                            archive_path.display()
                        )
                    })?;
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
            let tar = if cfg!(windows) { "tar.exe" } else { "tar" };
            validate_tar_listing(tar, "-tzf", "-tvzf", archive_path)?;
            let status = Command::new(tar)
                .arg("-xzf")
                .arg(archive_path)
                .arg("-C")
                .arg(dst_dir)
                .status()
                .map_err(|err| {
                    format!(
                        "failed to invoke '{tar}' to extract {}: {err}",
                        archive_path.display()
                    )
                })?;
            if !status.success() {
                return Err(format!(
                    "'{tar}' exited with {status} for {}",
                    archive_path.display()
                )
                .into());
            }
            Ok(())
        }
        other => Err(format!("unsupported archive_kind '{other}' in artifacts.toml").into()),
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

fn validate_sha256_format(digest: &str) -> Result<(), Box<dyn Error>> {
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

fn resolve_cache_root() -> Result<PathBuf, Box<dyn Error>> {
    if let Some(custom) = non_empty_env("TERMOTH_VT_CACHE_DIR") {
        return Ok(PathBuf::from(custom));
    }
    if cfg!(windows) {
        if let Some(local_app_data) = non_empty_env("LOCALAPPDATA") {
            return Ok(PathBuf::from(local_app_data)
                .join("termoth")
                .join("cache")
                .join("vt"));
        }
        if let Some(user_profile) = non_empty_env("USERPROFILE") {
            return Ok(PathBuf::from(user_profile)
                .join(".cache")
                .join("termoth")
                .join("vt"));
        }
    } else {
        if let Some(xdg) = non_empty_env("XDG_CACHE_HOME") {
            return Ok(PathBuf::from(xdg).join("termoth").join("vt"));
        }
        if let Some(home) = non_empty_env("HOME") {
            return Ok(PathBuf::from(home)
                .join(".cache")
                .join("termoth")
                .join("vt"));
        }
    }
    Err("could not determine cache directory; set TERMOTH_VT_CACHE_DIR or HOME/LOCALAPPDATA".into())
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

fn parse_manifest(raw: &str) -> Result<Manifest, Box<dyn Error>> {
    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current_section = String::new();

    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            current_section = trimmed[1..trimmed.len() - 1].trim().to_owned();
            sections.entry(current_section.clone()).or_default();
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            return Err(format!("artifacts.toml line {}: invalid syntax", idx + 1).into());
        };
        let key = k.trim().to_owned();
        let val = v.trim().trim_matches('"').to_owned();
        sections
            .entry(current_section.clone())
            .or_default()
            .insert(key, val);
    }

    let get_req = |section: &str, key: &str| -> Result<String, Box<dyn Error>> {
        sections
            .get(section)
            .and_then(|s| s.get(key))
            .cloned()
            .ok_or_else(|| format!("artifacts.toml missing [{section}].{key}").into())
    };

    let mut targets = BTreeMap::new();
    for (sec_name, map) in &sections {
        if let Some(triple) = sec_name.strip_prefix("target.") {
            let get_t = |key: &str| -> Result<String, Box<dyn Error>> {
                map.get(key)
                    .cloned()
                    .ok_or_else(|| format!("artifacts.toml missing [{sec_name}].{key}").into())
            };
            targets.insert(
                triple.to_owned(),
                TargetSpec {
                    cache_dir: get_t("cache_dir")?,
                    filename: get_t("filename")?,
                    url: get_t("url")?,
                    sha256: get_t("sha256")?.trim().to_ascii_lowercase(),
                    archive_kind: get_t("archive_kind")?,
                    zig_target: get_t("zig_target")?,
                },
            );
        }
    }

    Ok(Manifest {
        version: get_req("meta", "version")?,
        zig_min_version: get_req("meta", "zig_min_version")?,
        zig_recommended_version: get_req("meta", "zig_recommended_version")?,
        source: ArchiveSpec {
            filename: get_req("source", "filename")?,
            url: get_req("source", "url")?,
            sha256: get_req("source", "sha256")?.trim().to_ascii_lowercase(),
        },
        deps: ArchiveSpec {
            filename: get_req("deps", "filename")?,
            url: get_req("deps", "url")?,
            sha256: get_req("deps", "sha256")?.trim().to_ascii_lowercase(),
        },
        targets,
    })
}
