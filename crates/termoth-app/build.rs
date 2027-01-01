//! Stamps the source commit into `termoth-app`, and embeds the icon and version resource into its
//! Windows builds.

#![forbid(unsafe_code)]

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    stamp_commit(&PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("../.."));
    // `cfg!(windows)` in a build script describes the host; this variable describes the target.
    if env::var("CARGO_CFG_TARGET_OS")? != "windows" {
        return Ok(());
    }

    let assets = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("../../assets");
    let resource_dir = assets.join("windows");
    let resource = resource_dir.join("termoth.rc");
    println!("cargo:rerun-if-changed={}", resource.display());
    println!(
        "cargo:rerun-if-changed={}",
        assets.join("icons/termoth.ico").display()
    );

    check_resource_version(&fs::read_to_string(&resource)?)?;

    // GPUI's own build script already links the application manifest; this adds none.
    embed_resource::compile(&resource, embed_resource::ParamsIncludeDirs([resource_dir]))
        .manifest_required()?;
    Ok(())
}

/// Sets `TERMOTH_BUILD_COMMIT` when `root` is its own git checkout. Without git, or in a copy of the
/// sources, it stays unset and the app shows the version alone.
fn stamp_commit(root: &Path) {
    // A copy without its own repository would otherwise report the one around it.
    let top =
        git(root, &["rev-parse", "--show-toplevel"]).and_then(|top| fs::canonicalize(top).ok());
    if top.is_none() || top != fs::canonicalize(root).ok() {
        return;
    }
    let Some(commit) = git(root, &["rev-parse", "--short=7", "HEAD"]) else {
        return;
    };
    println!("cargo:rustc-env=TERMOTH_BUILD_COMMIT={commit}");

    // Only files that move with HEAD, and only existing ones: watching a missing path would rerun
    // this script on every build.
    let mut watched = vec![
        "HEAD".to_owned(),
        "logs/HEAD".to_owned(),
        "packed-refs".to_owned(),
    ];
    watched.extend(git(root, &["symbolic-ref", "-q", "HEAD"]));
    for name in watched {
        if let Some(path) = git(root, &["rev-parse", "--git-path", &name]) {
            let path = root.join(path);
            if path.is_file() {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(root).args(args);
    // A hook exports these, and they would point git away from `root`.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
    ] {
        command.env_remove(name);
    }
    let output = command.output().ok().filter(|out| out.status.success())?;
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Fails the build when the version written in the resource file is not the crate version.
fn check_resource_version(resource: &str) -> Result<(), Box<dyn Error>> {
    let version = env::var("CARGO_PKG_VERSION")?;
    let major = env::var("CARGO_PKG_VERSION_MAJOR")?;
    let minor = env::var("CARGO_PKG_VERSION_MINOR")?;
    let patch = env::var("CARGO_PKG_VERSION_PATCH")?;
    let numbers = format!("{major},{minor},{patch},0");

    let expected = [
        format!("FILEVERSION {numbers}"),
        format!("PRODUCTVERSION {numbers}"),
        format!("VALUE \"FileVersion\", \"{major}.{minor}.{patch}.0\""),
        format!("VALUE \"ProductVersion\", \"{version}\""),
    ];
    for line in expected {
        if !resource.lines().any(|found| found.trim() == line) {
            return Err(format!("assets/windows/termoth.rc is stale: expected `{line}`").into());
        }
    }
    Ok(())
}
