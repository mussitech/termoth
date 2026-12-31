use crate::error::{VtError, check_result};
use crate::types::{OptimizeMode, VtCapabilities};
use core::ffi::{CStr, c_void};
use termoth_vt_sys::{
    GHOSTTY_BUILD_INFO_FEATURE_COLOR, GHOSTTY_BUILD_INFO_FEATURE_FORMATTER,
    GHOSTTY_BUILD_INFO_FEATURE_GLYPH_PROTOCOL, GHOSTTY_BUILD_INFO_FEATURE_GRID_INTROSPECTION,
    GHOSTTY_BUILD_INFO_FEATURE_INPUT_ENCODE, GHOSTTY_BUILD_INFO_FEATURE_RENDER_STATE,
    GHOSTTY_BUILD_INFO_FEATURE_SEARCH, GHOSTTY_BUILD_INFO_FEATURE_SELECTION,
    GHOSTTY_BUILD_INFO_FEATURE_SNAPSHOT, GHOSTTY_BUILD_INFO_KITTY_GRAPHICS,
    GHOSTTY_BUILD_INFO_OPTIMIZE, GHOSTTY_BUILD_INFO_SIMD, GHOSTTY_BUILD_INFO_TMUX_CONTROL_MODE,
    GHOSTTY_BUILD_INFO_VERSION_MAJOR, GHOSTTY_BUILD_INFO_VERSION_MINOR,
    GHOSTTY_BUILD_INFO_VERSION_PATCH, GHOSTTY_OPTIMIZE_DEBUG, GHOSTTY_OPTIMIZE_RELEASE_FAST,
    GHOSTTY_OPTIMIZE_RELEASE_SAFE, GHOSTTY_OPTIMIZE_RELEASE_SMALL, GHOSTTY_VT_VERSION_MAJOR,
    GHOSTTY_VT_VERSION_MINOR, GhosttyBuildInfo, GhosttyOptimizeMode, ghostty_build_info,
    ghostty_version,
};

fn query_bool(key: GhosttyBuildInfo, context: &'static str) -> Result<bool, VtError> {
    let mut val = false;
    // SAFETY: `val` is a valid `bool` output matching the `GhosttyBuildInfo` contract.
    let res = unsafe { ghostty_build_info(key, (&raw mut val).cast::<c_void>()) };
    check_result(res, context)?;
    Ok(val)
}

fn query_usize(key: GhosttyBuildInfo, context: &'static str) -> Result<usize, VtError> {
    let mut val: usize = 0;
    // SAFETY: `val` is a valid `size_t` output matching the `GhosttyBuildInfo` contract.
    let res = unsafe { ghostty_build_info(key, (&raw mut val).cast::<c_void>()) };
    check_result(res, context)?;
    Ok(val)
}

/// Queries runtime build metadata and enabled features from `libghostty-vt`.
pub fn query_capabilities() -> Result<VtCapabilities, VtError> {
    // SAFETY: `ghostty_version()` returns a non-null process-lifetime NUL-terminated string.
    let version = unsafe {
        let ptr = ghostty_version();
        if ptr.is_null() {
            return Err(VtError::CapabilityMissing {
                reason: "ghostty_version() returned null".to_owned(),
            });
        }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    };

    let major = query_usize(GHOSTTY_BUILD_INFO_VERSION_MAJOR, "build_info.version_major")?;
    let minor = query_usize(GHOSTTY_BUILD_INFO_VERSION_MINOR, "build_info.version_minor")?;
    let patch = query_usize(GHOSTTY_BUILD_INFO_VERSION_PATCH, "build_info.version_patch")?;

    let mut opt_raw: GhosttyOptimizeMode = 0;
    // SAFETY: `opt_raw` matches `GhosttyOptimizeMode` for `GHOSTTY_BUILD_INFO_OPTIMIZE`.
    let opt_res = unsafe {
        ghostty_build_info(
            GHOSTTY_BUILD_INFO_OPTIMIZE,
            (&raw mut opt_raw).cast::<c_void>(),
        )
    };
    check_result(opt_res, "build_info.optimize")?;
    let optimize = match opt_raw {
        GHOSTTY_OPTIMIZE_DEBUG => OptimizeMode::Debug,
        GHOSTTY_OPTIMIZE_RELEASE_SAFE => OptimizeMode::ReleaseSafe,
        GHOSTTY_OPTIMIZE_RELEASE_SMALL => OptimizeMode::ReleaseSmall,
        GHOSTTY_OPTIMIZE_RELEASE_FAST => OptimizeMode::ReleaseFast,
        other => OptimizeMode::Unknown(other),
    };

    Ok(VtCapabilities {
        version,
        major,
        minor,
        patch,
        optimize,
        simd: query_bool(GHOSTTY_BUILD_INFO_SIMD, "build_info.simd")?,
        kitty_graphics: query_bool(
            GHOSTTY_BUILD_INFO_KITTY_GRAPHICS,
            "build_info.kitty_graphics",
        )?,
        tmux_control_mode: query_bool(
            GHOSTTY_BUILD_INFO_TMUX_CONTROL_MODE,
            "build_info.tmux_control_mode",
        )?,
        snapshot: query_bool(
            GHOSTTY_BUILD_INFO_FEATURE_SNAPSHOT,
            "build_info.feature_snapshot",
        )?,
        formatter: query_bool(
            GHOSTTY_BUILD_INFO_FEATURE_FORMATTER,
            "build_info.feature_formatter",
        )?,
        selection: query_bool(
            GHOSTTY_BUILD_INFO_FEATURE_SELECTION,
            "build_info.feature_selection",
        )?,
        search: query_bool(
            GHOSTTY_BUILD_INFO_FEATURE_SEARCH,
            "build_info.feature_search",
        )?,
        render_state: query_bool(
            GHOSTTY_BUILD_INFO_FEATURE_RENDER_STATE,
            "build_info.feature_render_state",
        )?,
        input_encode: query_bool(
            GHOSTTY_BUILD_INFO_FEATURE_INPUT_ENCODE,
            "build_info.feature_input_encode",
        )?,
        color: query_bool(GHOSTTY_BUILD_INFO_FEATURE_COLOR, "build_info.feature_color")?,
        grid_introspection: query_bool(
            GHOSTTY_BUILD_INFO_FEATURE_GRID_INTROSPECTION,
            "build_info.feature_grid_introspection",
        )?,
        glyph_protocol: query_bool(
            GHOSTTY_BUILD_INFO_FEATURE_GLYPH_PROTOCOL,
            "build_info.feature_glyph_protocol",
        )?,
    })
}

/// Asserts that the linked `libghostty-vt` library meets Termoth's minimum ABI and feature requirements.
pub(crate) fn assert_required_capabilities() -> Result<VtCapabilities, VtError> {
    let caps = query_capabilities()?;
    if caps.major != GHOSTTY_VT_VERSION_MAJOR || caps.minor < GHOSTTY_VT_VERSION_MINOR {
        return Err(VtError::CapabilityMissing {
            reason: format!(
                "linked libghostty-vt {} does not satisfy required >= {}.{}.0 (same major)",
                caps.version, GHOSTTY_VT_VERSION_MAJOR, GHOSTTY_VT_VERSION_MINOR
            ),
        });
    }
    let required = [
        ("render_state", caps.render_state),
        ("formatter", caps.formatter),
        ("grid_introspection", caps.grid_introspection),
        ("input_encode", caps.input_encode),
        ("kitty_graphics", caps.kitty_graphics),
    ];
    for (feature, enabled) in required {
        if !enabled {
            return Err(VtError::CapabilityMissing {
                reason: format!(
                    "linked libghostty-vt {} was compiled without required feature '{feature}'",
                    caps.version
                ),
            });
        }
    }
    Ok(caps)
}
