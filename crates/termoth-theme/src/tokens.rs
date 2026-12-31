use crate::color::Color;
use crate::palette::Palette;

/// Surface elevation tiers across the four tonal planes.
///
/// Overlays are strictly opaque (`grafite` + `linha` hairline + shadow gutter);
/// glassmorphism and backdrop blur are intentionally excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Elevation {
    /// Deepest terminal canvas (`noite`).
    Canvas,
    /// Primary window chrome: titlebar, sidebar, status footer (`carvao`).
    Chrome,
    /// Opaque floating overlays: menus, popovers, command palette, approval sheets (`grafite`).
    Overlay,
}

impl Elevation {
    /// Returns the solid background color for this surface tier.
    pub const fn surface_color(self, palette: &Palette) -> Color {
        match self {
            Self::Canvas => palette.noite,
            Self::Chrome => palette.carvao,
            Self::Overlay => palette.grafite,
        }
    }

    /// Returns whether this tier carries the subtle `inset 0 1px 0` top-rim specular highlight.
    pub const fn has_top_rim(self) -> bool {
        matches!(self, Self::Chrome | Self::Overlay)
    }

    /// All Termoth elevation surfaces are strictly opaque (no backdrop blur).
    pub const fn is_opaque(self) -> bool {
        true
    }

    /// Ambient shadow gutter in logical pixels separating elevated overlays from terminal text.
    pub const fn shadow_gutter_px(self) -> u16 {
        match self {
            Self::Canvas | Self::Chrome => 0,
            Self::Overlay => 16,
        }
    }
}

/// Core layout spacing scale in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Spacing {
    pub xs: u16,
    pub sm: u16,
    pub md: u16,
    pub lg: u16,
    pub xl: u16,
    pub xxl: u16,
}

impl Spacing {
    pub const DEFAULT: Self = Self {
        xs: 4,
        sm: 8,
        md: 12,
        lg: 16,
        xl: 24,
        xxl: 32,
    };
}

impl Default for Spacing {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Corner radii in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Radii {
    /// Keycaps, inline chips, compact badges (`4px`).
    pub compact: u16,
    /// Buttons, tabs, inputs, pill dock controls (`8px`).
    pub control: u16,
    /// Context menus, command palette, popovers, approval sheets (`14px`).
    pub overlay: u16,
    /// Full pill cap radius (`9999px`).
    pub pill: u16,
}

impl Radii {
    pub const DEFAULT: Self = Self {
        compact: 4,
        control: 8,
        overlay: 14,
        pill: 9999,
    };
}

impl Default for Radii {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Cubic-bezier easing control points `(x1, y1, x2, y2)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl CubicBezier {
    /// Canonical Termoth easing curve: `cubic-bezier(0.2, 0.8, 0.2, 1)`.
    pub const STANDARD: Self = Self {
        x1: 0.2,
        y1: 0.8,
        x2: 0.2,
        y2: 1.0,
    };
}

impl Default for CubicBezier {
    fn default() -> Self {
        Self::STANDARD
    }
}

/// Motion duration scale and easing curve with mandatory reduced-motion support.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    /// Hover states, opacity action reveals, active pill toggles (`140ms`).
    pub micro_ms: u16,
    /// Popovers, context menus, focus ring settles (`180ms`).
    pub surface_ms: u16,
    /// Sidebar collapse/expand and structural layout drawers (`220ms`).
    pub structural_ms: u16,
    /// Shared easing curve (`cubic-bezier(0.2, 0.8, 0.2, 1)`).
    pub easing: CubicBezier,
}

impl Motion {
    /// Standard motion timings.
    pub const DEFAULT: Self = Self {
        micro_ms: 140,
        surface_ms: 180,
        structural_ms: 220,
        easing: CubicBezier::STANDARD,
    };

    /// Reduced-motion timings where all transitions resolve immediately (`0ms`).
    pub const REDUCED: Self = Self {
        micro_ms: 0,
        surface_ms: 0,
        structural_ms: 0,
        easing: CubicBezier::STANDARD,
    };

    /// Resolves motion tokens according to OS reduced-motion preference.
    pub const fn resolve(reduced_motion: bool) -> Self {
        if reduced_motion {
            Self::REDUCED
        } else {
            Self::DEFAULT
        }
    }
}

impl Default for Motion {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Canonical chrome dimensions in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChromeGeometry {
    /// Single-row integrated titlebar height (`42px`).
    pub titlebar_height_px: u16,
    /// Right pill dock height nested inside the titlebar (`32px`).
    pub titlebar_pill_dock_height_px: u16,
    /// Collapsible sidebar width (`244px`).
    pub sidebar_width_px: u16,
    /// Canonical status footer height (`26px`, within `24–26px` band).
    pub footer_height_px: u16,
    /// Minimum status footer height (`24px`).
    pub footer_min_height_px: u16,
    /// Split pane header bar height shown when multiple panes or zoom are active (`26px`).
    pub pane_header_height_px: u16,
    /// Visual split divider thickness (`1px`).
    pub split_divider_visual_px: u16,
    /// Interactive drag hitbox centered on the 1px divider (`8px`).
    pub split_divider_hitbox_px: u16,
    /// Flat left-rail width for OSC 133 semantic command blocks (`2px`).
    pub command_block_rail_px: u16,
}

impl ChromeGeometry {
    pub const DEFAULT: Self = Self {
        titlebar_height_px: 42,
        titlebar_pill_dock_height_px: 32,
        sidebar_width_px: 244,
        footer_height_px: 26,
        footer_min_height_px: 24,
        pane_header_height_px: 26,
        split_divider_visual_px: 1,
        split_divider_hitbox_px: 8,
        command_block_rail_px: 2,
    };
}

impl Default for ChromeGeometry {
    fn default() -> Self {
        Self::DEFAULT
    }
}
