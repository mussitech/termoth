#![forbid(unsafe_code)]

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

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
        "stage-dlls" => cmd_stage_dlls(&rest),
        "stage-conpty" => cmd_stage_conpty(&rest),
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
           cargo xtask stage-dlls [--profile <debug|release>] [--target-dir <dir>] [--prebuilt-dir <dir>]\n\
           cargo xtask stage-conpty [--profile <debug|release>] [--target-dir <dir>] [--arch <x64|arm64|x86>] [--out-dir <dir>] [--force]\n"
    );
}

fn workspace_root() -> Result<PathBuf, Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "could not resolve workspace root from CARGO_MANIFEST_DIR".into())
}

fn load_vt_manifest(root: &Path) -> Result<Manifest, Box<dyn Error>> {
    let path = root.join("crates/termoth-vt-sys/artifacts.toml");
    let raw = fs::read_to_string(&path)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;

    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current = String::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            current = trimmed[1..trimmed.len() - 1].trim().to_owned();
            sections.entry(current.clone()).or_default();
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            return Err(format!("artifacts.toml line {}: invalid syntax", idx + 1).into());
        };
        sections
            .entry(current.clone())
            .or_default()
            .insert(k.trim().to_owned(), v.trim().trim_matches('"').to_owned());
    }

    let version = sections
        .get("meta")
        .and_then(|s| s.get("version"))
        .cloned()
        .ok_or("artifacts.toml missing [meta].version")?;

    let mut targets = BTreeMap::new();
    for (sec, map) in &sections {
        if let Some(triple) = sec.strip_prefix("target.") {
            let get = |key: &str| -> Result<String, Box<dyn Error>> {
                map.get(key)
                    .cloned()
                    .ok_or_else(|| format!("artifacts.toml missing [{sec}].{key}").into())
            };
            targets.insert(
                triple.to_owned(),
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

fn resolve_cache_root() -> Result<PathBuf, Box<dyn Error>> {
    if let Some(custom) = non_empty_env("TERMOTH_VT_CACHE_DIR") {
        return Ok(PathBuf::from(custom));
    }
    if cfg!(windows) {
        if let Some(local) = non_empty_env("LOCALAPPDATA") {
            return Ok(PathBuf::from(local)
                .join("termoth")
                .join("cache")
                .join("vt"));
        }
        if let Some(profile) = non_empty_env("USERPROFILE") {
            return Ok(PathBuf::from(profile)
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

fn is_verified_stamp(dir: &Path, expected_sha: &str) -> bool {
    let stamp = dir.join(VERIFIED_STAMP_FILE);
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

    let cache_root = resolve_cache_root()?;
    let version_dir = cache_root.join(&manifest.version);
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
    let extract_dir = keyed_extract_dir(&version_dir, &spec.cache_dir, &expected_sha);

    if force {
        remove_path_cleanly(&archive_path)?;
        remove_path_cleanly(&extract_dir)?;
    }

    let need_download = if archive_path.is_file() {
        sha256_file(&archive_path)? != expected_sha
    } else {
        true
    };

    if need_download {
        println!(
            "Downloading libghostty-vt {} for {target}...",
            manifest.version
        );
        let tmp_path = archive_path.with_extension(format!("part.{}", std::process::id()));
        remove_path_cleanly(&tmp_path)?;
        download_file(&url, &tmp_path)?;
        let actual = sha256_file(&tmp_path)?;
        if actual != expected_sha {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "SHA-256 verification failed for {url}\n  expected: {expected_sha}\n  actual:   {actual}"
            )
            .into());
        }
        fs::rename(&tmp_path, &archive_path)?;
    }

    let cache_valid = extract_dir.is_dir() && is_verified_stamp(&extract_dir, &expected_sha);
    if !cache_valid {
        remove_path_cleanly(&extract_dir)?;
        let tmp_dir = version_dir.join(format!(
            "{}-{}.tmp.{}",
            spec.cache_dir,
            &expected_sha[..16],
            std::process::id()
        ));
        remove_path_cleanly(&tmp_dir)?;
        fs::create_dir_all(&tmp_dir)?;
        if let Err(err) = extract_and_verify_archive(&archive_path, &archive_kind, &tmp_dir) {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(err);
        }
        fs::write(
            tmp_dir.join(VERIFIED_STAMP_FILE),
            format!("{expected_sha}\n"),
        )?;
        if let Err(err) = fs::rename(&tmp_dir, &extract_dir) {
            if extract_dir.is_dir() && is_verified_stamp(&extract_dir, &expected_sha) {
                let _ = fs::remove_dir_all(&tmp_dir);
            } else {
                let _ = fs::remove_dir_all(&tmp_dir);
                return Err(err.into());
            }
        }
    }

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

fn resolve_conpty_cache_root() -> Result<PathBuf, Box<dyn Error>> {
    if let Some(custom) = non_empty_env("TERMOTH_CONPTY_CACHE_DIR") {
        return Ok(PathBuf::from(custom));
    }
    if cfg!(windows) {
        if let Some(local) = non_empty_env("LOCALAPPDATA") {
            return Ok(PathBuf::from(local)
                .join("termoth")
                .join("cache")
                .join("conpty"));
        }
        if let Some(profile) = non_empty_env("USERPROFILE") {
            return Ok(PathBuf::from(profile)
                .join(".cache")
                .join("termoth")
                .join("conpty"));
        }
    } else {
        if let Some(xdg) = non_empty_env("XDG_CACHE_HOME") {
            return Ok(PathBuf::from(xdg).join("termoth").join("conpty"));
        }
        if let Some(home) = non_empty_env("HOME") {
            return Ok(PathBuf::from(home)
                .join(".cache")
                .join("termoth")
                .join("conpty"));
        }
    }
    Err("could not determine ConPTY cache directory; set TERMOTH_CONPTY_CACHE_DIR or HOME/LOCALAPPDATA".into())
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

    let (url, expected_sha) = if let Some(override_url) = non_empty_env("TERMOTH_CONPTY_NUPKG_URL")
    {
        let override_sha = non_empty_env("TERMOTH_CONPTY_NUPKG_SHA256").ok_or(
            "TERMOTH_CONPTY_NUPKG_URL requires TERMOTH_CONPTY_NUPKG_SHA256 for SHA-256 verification",
        )?;
        (override_url, override_sha.trim().to_ascii_lowercase())
    } else {
        (CONPTY_NUPKG_URL.to_owned(), CONPTY_NUPKG_SHA256.to_owned())
    };

    validate_https_url(&url)?;
    validate_sha256_lowercase(&expected_sha)?;

    let cache_root = resolve_conpty_cache_root()?;
    let version_dir = cache_root.join(CONPTY_VERSION);
    fs::create_dir_all(&version_dir)?;

    // Store the verified NuGet package with a `.zip` suffix so Windows `Expand-Archive`
    // fallback works identically to `tar.exe` and Unix `unzip`.
    let archive_path = version_dir.join(format!(
        "microsoft.windows.console.conpty-{CONPTY_VERSION}-{}.zip",
        &expected_sha[..16]
    ));
    let extract_dir = keyed_extract_dir(&version_dir, "nupkg", &expected_sha);

    if force {
        remove_path_cleanly(&archive_path)?;
        remove_path_cleanly(&extract_dir)?;
    }

    let need_download = if archive_path.is_file() {
        sha256_file(&archive_path)? != expected_sha
    } else {
        true
    };

    if need_download {
        println!("Downloading Microsoft.Windows.Console.ConPTY {CONPTY_VERSION}...");
        let tmp_path = archive_path.with_extension(format!("part.{}", std::process::id()));
        remove_path_cleanly(&tmp_path)?;
        download_file(&url, &tmp_path)?;
        let actual = sha256_file(&tmp_path)?;
        if actual != expected_sha {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "SHA-256 verification failed for {url}\n  expected: {expected_sha}\n  actual:   {actual}"
            )
            .into());
        }
        fs::rename(&tmp_path, &archive_path)?;
    }

    let cache_valid = extract_dir.is_dir() && is_verified_stamp(&extract_dir, &expected_sha);
    if !cache_valid {
        remove_path_cleanly(&extract_dir)?;
        let tmp_dir = version_dir.join(format!(
            "nupkg-{}.tmp.{}",
            &expected_sha[..16],
            std::process::id()
        ));
        remove_path_cleanly(&tmp_dir)?;
        fs::create_dir_all(&tmp_dir)?;
        if let Err(err) = extract_and_verify_archive(&archive_path, "zip", &tmp_dir) {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(err);
        }
        fs::write(
            tmp_dir.join(VERIFIED_STAMP_FILE),
            format!("{expected_sha}\n"),
        )?;
        if let Err(err) = fs::rename(&tmp_dir, &extract_dir) {
            if extract_dir.is_dir() && is_verified_stamp(&extract_dir, &expected_sha) {
                let _ = fs::remove_dir_all(&tmp_dir);
            } else {
                let _ = fs::remove_dir_all(&tmp_dir);
                return Err(err.into());
            }
        }
    }

    let conpty_dll = extract_dir
        .join("runtimes")
        .join(format!("win-{arch}"))
        .join("native")
        .join("conpty.dll");
    let openconsole_exe = extract_dir
        .join("build")
        .join("native")
        .join("runtimes")
        .join(arch)
        .join("OpenConsole.exe");

    for (label, src) in [
        ("conpty.dll", &conpty_dll),
        ("OpenConsole.exe", &openconsole_exe),
    ] {
        if !src.is_file() {
            return Err(format!(
                "verified ConPTY package {CONPTY_VERSION} is missing {label} for '{arch}' at {}",
                src.display()
            )
            .into());
        }
    }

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
        // Copy unmodified package binaries verbatim so Microsoft Authenticode signatures
        // and same-build pairing between conpty.dll and OpenConsole.exe are preserved.
        fs::copy(&conpty_dll, dst_dir.join("conpty.dll"))?;
        fs::copy(&openconsole_exe, dst_dir.join("OpenConsole.exe"))?;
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
    if let Ok(cache_root) = resolve_cache_root() {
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
            let tar = if cfg!(windows) { "tar.exe" } else { "tar" };
            validate_tar_listing(tar, "-tzf", "-tvzf", archive_path)?;
            let status = Command::new(tar)
                .arg("-xzf")
                .arg(archive_path)
                .arg("-C")
                .arg(dst_dir)
                .status()?;
            if !status.success() {
                return Err(format!(
                    "'{tar}' exited with {status} for {}",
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
