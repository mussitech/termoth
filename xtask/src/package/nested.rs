//! The nested release build, isolated from the caller's environment and cargo configuration.

use super::scan::is_bare_root;
use super::*;

// The nested build inherits only the variables below. Compiler, wrapper, linker, profile and
// native-library overrides are dropped with everything else.

/// Finding cargo's home and the tools the build starts.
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
/// Only while no `libghostty-vt` archive is pinned (Linux): which Zig builds it from source.
const ENV_UNPINNED_VT: &[&str] = &["TERMOTH_VT_ZIG", "ZIG"];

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
/// Restored on Unix through `CARGO_TARGET_<triple>_LINKER`. Not on Windows, where naming a linker
/// would replace the compiler's own MSVC discovery.
const UNIX_LINKER: &str = "cc";

/// The compiler and cargo of one toolchain, by absolute path. A bare `rustc` may be a rustup proxy,
/// which picks a toolchain from the folder each crate is compiled in.
#[derive(Debug)]
pub(super) struct Toolchain {
    sysroot: PathBuf,
    cargo: PathBuf,
    rustc: PathBuf,
}

impl Toolchain {
    /// The toolchain `rustc` resolves to in the workspace root, which must be the pinned one.
    pub(super) fn resolve(root: &Path) -> Result<Self, Box<dyn Error>> {
        let pin: toml::Table = fs::read_to_string(root.join("rust-toolchain.toml"))?.parse()?;
        let pinned = pin
            .get("toolchain")
            .and_then(|v| v.get("channel"))
            .and_then(|v| v.as_str())
            .ok_or("rust-toolchain.toml is missing [toolchain].channel")?;
        let output = |program: &Path, args: &[&str]| -> Result<String, Box<dyn Error>> {
            let out = Command::new(program)
                .current_dir(root)
                .args(args)
                .output()
                .map_err(|err| format!("failed to run {}: {err}", program.display()))?;
            if !out.status.success() {
                return Err(format!("{} failed with {}", program.display(), out.status).into());
            }
            Ok(String::from_utf8(out.stdout)?.trim().to_owned())
        };
        let sysroot = output(Path::new("rustc"), &["--print", "sysroot"])?;
        let bin = Path::new(&sysroot).join("bin");
        let tool = |name: &str| bin.join(format!("{name}{}", env::consts::EXE_SUFFIX));
        let toolchain = Self {
            sysroot: PathBuf::from(&sysroot),
            cargo: tool("cargo"),
            rustc: tool("rustc"),
        };
        if !toolchain.cargo.is_absolute() || !toolchain.cargo.is_file() {
            return Err(format!("no cargo next to the compiler in {}", bin.display()).into());
        }
        let version = output(&toolchain.rustc, &["-V"])?;
        if version.split_whitespace().nth(1) != Some(pinned) {
            return Err(format!(
                "package needs Rust {pinned} (rust-toolchain.toml), but {} is '{version}'",
                toolchain.rustc.display()
            )
            .into());
        }
        println!("Toolchain: {version} at {}", toolchain.rustc.display());
        Ok(toolchain)
    }
}

/// The cargo home the nested build uses: `CARGO_HOME`, else the one under the home cargo reads.
pub(super) fn cargo_home(root: &Path) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(custom) = env::var_os("CARGO_HOME").filter(|value| !value.is_empty()) {
        // Falling back would check and remap another home than the one cargo uses.
        let custom = custom.to_str().ok_or("CARGO_HOME is not valid UTF-8")?;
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

/// The first setting in a cargo config file that package does not override. `[env]` and `[target]`
/// entries reach build scripts and the linker even after `env_clear`, so they are refused rather
/// than guessed about. So is all of `[source]`: a replacement directory is only checked against its
/// own file list, which does not tie its code to `Cargo.lock`.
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
                let mut allowed = OVERRIDDEN_TARGET_KEYS.to_vec();
                if cfg!(unix) {
                    allowed.push("linker");
                }
                unknown(settings, &allowed).map(|k| format!("target.{name}.{k}"))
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
    // Cargo walks up from its resolved working directory.
    let real = fs::canonicalize(root)?;
    let dirs = root
        .ancestors()
        .chain(real.ancestors())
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
                    "cargo config {} sets `{key}`, which package does not override; \
                     remove it for this run",
                    path.display()
                )
                .into());
            }
        }
    }
    Ok(())
}

// `/dev/null` is not a directory and Windows forbids `<`, so no checkout, home or cache can be
// spelled like a replacement and make the scan refuse a clean binary.
const REMAP_CARGO: &str = "/dev/null/<cargo>";
const REMAP_ROOT: &str = "/dev/null/<termoth>";
const REMAP_BUILD: &str = "/dev/null/<build>";
const REMAP_RUSTUP: &str = "/dev/null/<rustup>";
const REMAP_HOME: &str = "/dev/null/<home>";

/// Drops the verbatim prefix `canonicalize` adds on Windows.
fn plain_spelling(path: &str) -> String {
    match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(path).to_owned(),
    }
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
        (cargo_home(&package.root)?, REMAP_CARGO),
        (package.root.clone(), REMAP_ROOT),
        (package.build_dir.clone(), REMAP_BUILD),
    ];
    if let Some(rustup) = non_empty_env("RUSTUP_HOME") {
        dirs.push((PathBuf::from(rustup), REMAP_RUSTUP));
    }
    for home in homes {
        dirs.push((home.join(".cargo"), REMAP_CARGO));
        dirs.push((home.join(".rustup"), REMAP_RUSTUP));
        dirs.push((home, REMAP_HOME));
    }

    // A system-wide toolchain is no private path, and every binary mentions these prefixes.
    let sysroot = &package.toolchain.sysroot;
    if !["/usr", "/usr/local"]
        .map(Path::new)
        .contains(&sysroot.as_path())
    {
        dirs.push((sysroot.clone(), REMAP_RUSTUP));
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
            let text = plain_spelling(text);
            if !is_bare_root(&text) {
                remaps.push((text.trim_end_matches(['/', '\\']).to_owned(), replacement));
            }
        }
    }
    remaps.sort_by(|a, b| (a.0.len(), &a.0).cmp(&(b.0.len(), &b.0)));
    remaps.dedup_by(|a, b| a.0 == b.0);
    Ok(remaps)
}

/// Cargo from the resolved toolchain, with only the allowed part of the caller's environment.
fn nested_cargo(package: &Package) -> Command {
    let mut cargo = Command::new(&package.toolchain.cargo);
    cargo.current_dir(&package.root);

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
        .env("RUSTC", &package.toolchain.rustc)
        .env("RUSTC_WRAPPER", "")
        .env("RUSTC_WORKSPACE_WRAPPER", "")
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_BUILD_BUILD_DIR", &package.build_dir)
        .env("TERMOTH_VT_CACHE_DIR", package.build_dir.join("vt-cache"));
    if package.vt.is_none() {
        cargo.env("TERMOTH_VT_FROM_SOURCE", "1");
    }
    if cfg!(unix) {
        let triple = package.triple.to_ascii_uppercase().replace('-', "_");
        cargo.env(format!("CARGO_TARGET_{triple}_LINKER"), UNIX_LINKER);
    }
    cargo
}

/// Fails before anything is locked or deleted if the offline build would miss a dependency.
pub(super) fn check_dependencies(package: &Package) -> Result<(), Box<dyn Error>> {
    let status = nested_cargo(package)
        .args(["fetch", "--locked", "--offline", "--target", package.triple])
        .status()?;
    if !status.success() {
        return Err(format!(
            "the offline dependency check failed with {status}; see cargo's error above \
             (a missing download needs `cargo fetch --locked`, a stale Cargo.lock an update)"
        )
        .into());
    }
    Ok(())
}

/// Names the Zig that `termoth-vt-sys` will run, looked up the way its build script does.
fn report_zig() {
    let name = non_empty_env("TERMOTH_VT_ZIG")
        .or_else(|| non_empty_env("ZIG"))
        .unwrap_or_else(|| "zig".to_owned());
    let path = env::var_os("PATH")
        .filter(|_| !name.contains('/'))
        .and_then(|paths| {
            env::split_paths(&paths)
                .map(|dir| dir.join(&name))
                .find(|candidate| candidate.is_file())
        })
        .unwrap_or_else(|| PathBuf::from(&name));
    let version = Command::new(&path)
        .arg("version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
    println!(
        "Zig: {} at {}",
        version.as_deref().unwrap_or("unknown version"),
        path.display()
    );
}

pub(super) fn build_binaries(package: &Package) -> Result<(), Box<dyn Error>> {
    if package.vt.is_none() {
        report_zig();
    }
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

    let mut cargo = nested_cargo(package);
    cargo
        .args(["build", "--release", "--locked", "--offline"])
        .args(["--target", package.triple, "--target-dir"])
        .arg(&package.build_dir)
        .env("CARGO_ENCODED_RUSTFLAGS", rustflags.join("\x1f"));
    for name in CRATES {
        cargo.args(["-p", name]);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_that_changes_what_is_built_is_refused() -> Result<(), Box<dyn Error>> {
        let refused = |text: &str| -> Result<bool, Box<dyn Error>> {
            Ok(unforceable_key(&text.parse()?, "t").is_some())
        };
        for text in [
            "[env]\nA = 'b'",
            "paths = ['p']",
            "[patch.crates-io]\na = { path = 'p' }",
            "[source.crates-io]\nreplace-with = 'v'",
            "[target.t.z]\nrustc-link-lib = ['z']",
        ] {
            assert!(refused(text)?, "{text}");
        }
        // Overridden through the environment on Unix only.
        assert_eq!(refused("[target.t]\nlinker = 'l'")?, !cfg!(unix));
        Ok(())
    }
}
