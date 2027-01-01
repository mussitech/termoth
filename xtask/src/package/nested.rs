//! The nested release build, isolated from the caller's environment and cargo configuration.

use super::scan::is_bare_root;
use super::*;

// The nested build inherits only the variables below. Compiler, wrapper, linker, profile and
// native-library overrides are dropped with everything else.

/// Finding cargo, rustup and the tools they start.
const ENV_ALL: &[&str] = &["PATH", "CARGO_HOME", "RUSTUP_HOME"];
/// Home for rustup and cargo, and the temporary directory for `rustc` and `cc`.
const ENV_UNIX: &[&str] = &["HOME", "TMPDIR"];
/// Which Xcode `xcrun` hands to `cc` and the linker.
const ENV_MACOS: &[&str] = &["DEVELOPER_DIR"];
/// What Windows processes need to start, plus MSVC discovery and developer-prompt settings.
const ENV_WINDOWS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "PATHEXT",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "VisualStudioVersion",
    "VSINSTALLDIR",
    "VCINSTALLDIR",
    "VCToolsInstallDir",
    "VCToolsVersion",
    "VSCMD_ARG_TGT_ARCH",
    "WindowsSdkDir",
    "WindowsSDKVersion",
    "UniversalCRTSdkDir",
    "UCRTVersion",
    "INCLUDE",
    "LIB",
    "LIBPATH",
];
/// Only where no `libghostty-vt` archive is pinned (Linux): how `termoth-vt-sys` is told where to
/// get the library.
const ENV_UNPINNED_VT: &[&str] = &[
    "TERMOTH_VT_PREBUILT_DIR",
    "TERMOTH_VT_FROM_SOURCE",
    "TERMOTH_VT_ARTIFACT_URL",
    "TERMOTH_VT_ARTIFACT_SHA256",
    "TERMOTH_VT_CACHE_DIR",
    "TERMOTH_VT_ZIG",
    "ZIG",
    "XDG_CACHE_HOME",
];

/// Config tables that cannot change what gets built or where it goes.
const HARMLESS_TABLES: &[&str] = &[
    "alias",
    "cache",
    "cargo-new",
    "credential-alias",
    "doc",
    "future-incompat-report",
    "http",
    "install",
    "net",
    "registries",
    "registry",
    "term",
];
/// `[build]` keys that are harmless or overridden by the command line or environment below.
const OVERRIDDEN_BUILD_KEYS: &[&str] = &[
    "build-dir",
    "dep-info-basedir",
    "incremental",
    "jobs",
    "rustc",
    "rustc-wrapper",
    "rustc-workspace-wrapper",
    "rustdoc",
    "rustdocflags",
    "rustflags",
    "target",
    "target-dir",
    "warnings",
];
const OVERRIDDEN_TARGET_KEYS: &[&str] = &["rustdocflags", "runner", "rustflags"];
const HARMLESS_RESOLVER_KEYS: &[&str] = &["incompatible-publish-age", "incompatible-rust-versions"];

/// The cargo home the nested build uses: `CARGO_HOME`, else the one under the home cargo reads.
pub(super) fn cargo_home(root: &Path) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(custom) = non_empty_env("CARGO_HOME") {
        return Ok(root.join(custom));
    }
    let (first, second) = match cfg!(windows) {
        true => ("USERPROFILE", "HOME"),
        false => ("HOME", "USERPROFILE"),
    };
    non_empty_env(first)
        .or_else(|| non_empty_env(second))
        .map(|home| PathBuf::from(home).join(".cargo"))
        .ok_or_else(|| "HOME/USERPROFILE is unset; cannot find the cargo home".into())
}

/// The first setting in a cargo config file that neither the command line nor the environment can
/// override. `[env]` and `[target]` entries reach build scripts and the linker even after
/// `env_clear`, so they are refused rather than guessed about.
fn unforceable_key(config: &toml::Table, triple: &str) -> Option<String> {
    let table = |value: &toml::Value| value.as_table().cloned().unwrap_or_default();
    let unknown = |value: &toml::Value, allowed: &[&str]| {
        table(value)
            .keys()
            .find(|key| !allowed.contains(&key.as_str()))
            .cloned()
    };
    config.iter().find_map(|(key, value)| match key.as_str() {
        "build" => unknown(value, OVERRIDDEN_BUILD_KEYS).map(|k| format!("build.{k}")),
        "resolver" => unknown(value, HARMLESS_RESOLVER_KEYS).map(|k| format!("resolver.{k}")),
        "env" => table(value).keys().next().map(|k| format!("env.{k}")),
        "profile" => value.get("release").map(|_| "profile.release".to_owned()),
        "target" => table(value)
            .iter()
            .filter(|(name, _)| *name == triple || name.starts_with("cfg("))
            .find_map(|(name, settings)| {
                unknown(settings, OVERRIDDEN_TARGET_KEYS).map(|k| format!("target.{name}.{k}"))
            }),
        other => (!HARMLESS_TABLES.contains(&other)).then(|| other.to_owned()),
    })
}

/// Reads every config file cargo would merge for a build run in `root`.
pub(super) fn check_cargo_config(
    root: &Path,
    cargo_home: &Path,
    triple: &str,
) -> Result<(), Box<dyn Error>> {
    let dirs = root
        .ancestors()
        .map(|dir| dir.join(".cargo"))
        .chain([cargo_home.to_path_buf()]);
    for dir in dirs {
        for file in ["config", "config.toml"] {
            let path = dir.join(file);
            let text = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    continue;
                }
                Err(err) => return Err(format!("cannot read {}: {err}", path.display()).into()),
            };
            // The parser's message quotes the file, which may hold registry credentials.
            let config: toml::Table = text
                .parse()
                .map_err(|_| format!("cannot parse cargo config {}", path.display()))?;
            if let Some(key) = unforceable_key(&config, triple) {
                return Err(format!(
                    "cargo config {} sets `{key}`, which package cannot override; \
                     remove it for this run",
                    path.display()
                )
                .into());
            }
        }
    }
    Ok(())
}

/// Local directories that must not appear in shipped files, paired with their replacement.
/// Sorted shortest first because `rustc` applies the last matching remap.
pub(super) fn path_remaps(
    package: &Package,
) -> Result<Vec<(String, &'static str)>, Box<dyn Error>> {
    // Windows tools disagree on which of the two is home, so both count.
    let homes: Vec<PathBuf> = ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(non_empty_env)
        .map(PathBuf::from)
        .collect();
    if homes.is_empty() {
        return Err("HOME/USERPROFILE is unset; cannot check binaries for local paths".into());
    }
    let mut dirs = vec![
        (cargo_home(&package.root)?, "/cargo"),
        (package.root.clone(), "/termoth"),
        (package.build_dir.clone(), "/build"),
    ];
    if let Some(rustup) = non_empty_env("RUSTUP_HOME") {
        dirs.push((PathBuf::from(rustup), "/rustup"));
    }
    for home in homes {
        dirs.push((home.join(".cargo"), "/cargo"));
        dirs.push((home, "/user-home"));
    }

    let mut remaps = Vec::new();
    for (dir, replacement) in dirs {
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
            if !is_bare_root(text) {
                remaps.push((text.trim_end_matches(['/', '\\']).to_owned(), replacement));
            }
        }
    }
    remaps.sort_by(|a, b| (a.0.len(), &a.0).cmp(&(b.0.len(), &b.0)));
    remaps.dedup_by(|a, b| a.0 == b.0);
    Ok(remaps)
}

pub(super) fn build_binaries(package: &Package) -> Result<(), Box<dyn Error>> {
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
        .arg(&package.build_dir);
    for name in CRATES {
        cargo.args(["-p", name]);
    }

    let system = match env::consts::OS {
        "windows" => ENV_WINDOWS,
        "macos" => ENV_MACOS,
        _ => &[],
    };
    let unix: &[&str] = if cfg!(unix) { ENV_UNIX } else { &[] };
    let vt: &[&str] = match package.vt {
        Some(_) => &[],
        None => ENV_UNPINNED_VT,
    };
    cargo.env_clear();
    for name in [ENV_ALL, unix, system, vt].concat() {
        if let Some(value) = env::var_os(name) {
            cargo.env(name, value);
        }
    }

    // Environment variables outrank config files. Empty wrappers disable a configured one.
    cargo
        .env("RUSTC", "rustc")
        .env("RUSTC_WRAPPER", "")
        .env("RUSTC_WORKSPACE_WRAPPER", "")
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_BUILD_BUILD_DIR", &package.build_dir)
        .env("CARGO_ENCODED_RUSTFLAGS", rustflags.join("\x1f"));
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
