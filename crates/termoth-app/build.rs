//! Embeds the Termoth icon and version resource into Windows builds of `termoth-app`.

#![forbid(unsafe_code)]

use std::error::Error;
use std::path::PathBuf;
use std::{env, fs};

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=build.rs");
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
