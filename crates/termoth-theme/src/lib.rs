#![forbid(unsafe_code)]

//! Pure-Rust visual tokens for Termoth.
//!
//! Exports the 12 official dark palette tokens, 4 cursor attention states,
//! surface elevation tiers, spacing, radii, motion curves, chrome geometry,
//! and typography scale (`Figtree` + `JetBrains Mono`).

mod color;
mod palette;
mod tokens;
mod typography;

pub use color::{Color, Rgb, Rgba};
pub use palette::{CursorState, CursorStyle, Palette, ParseWorkspaceColorError, WorkspaceColor};
pub use tokens::{ChromeGeometry, CubicBezier, Elevation, Motion, Radii, Spacing};
pub use typography::{
    FontRole, FontWeight, MONO_FONT_FAMILY, TypeStyle, Typography, UI_FONT_FAMILY,
};

/// Complete resolved theme bundle for Termoth UI surfaces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub palette: Palette,
    pub spacing: Spacing,
    pub radii: Radii,
    pub motion: Motion,
    pub chrome: ChromeGeometry,
    pub typography: Typography,
    pub reduced_motion: bool,
}

impl Theme {
    /// Canonical dark theme with standard motion enabled.
    pub const DARK: Self = Self {
        palette: Palette::DARK,
        spacing: Spacing::DEFAULT,
        radii: Radii::DEFAULT,
        motion: Motion::DEFAULT,
        chrome: ChromeGeometry::DEFAULT,
        typography: Typography::DEFAULT,
        reduced_motion: false,
    };

    /// Returns a copy of this theme configured for OS reduced-motion preference.
    pub const fn with_reduced_motion(self, reduced_motion: bool) -> Self {
        Self {
            motion: Motion::resolve(reduced_motion),
            reduced_motion,
            ..self
        }
    }

    /// Resolves cursor presentation for the active theme and motion preference.
    pub const fn cursor_style(&self, state: CursorState) -> CursorStyle {
        self.palette.cursor_style(state, self.reduced_motion)
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::DARK
    }
}
