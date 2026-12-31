/// Canonical UI sans-serif typeface name.
pub const UI_FONT_FAMILY: &str = "Figtree";

/// Canonical monospace typeface name for terminal grid and technical labels.
pub const MONO_FONT_FAMILY: &str = "JetBrains Mono";

/// Semantic font role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontRole {
    /// UI prose, labels, sidebar items, menus, dialogs (`Figtree`).
    UiSans,
    /// Terminal grid, shortcuts, hashes, paths, numeric counters (`JetBrains Mono`).
    Mono,
}

impl FontRole {
    /// Returns the canonical font family name for this role.
    pub const fn family(self) -> &'static str {
        match self {
            Self::UiSans => UI_FONT_FAMILY,
            Self::Mono => MONO_FONT_FAMILY,
        }
    }
}

/// Numeric CSS-compatible font weight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum FontWeight {
    Regular = 400,
    Medium = 500,
    SemiBold = 600,
}

impl FontWeight {
    pub const fn as_u16(self) -> u16 {
        self as u16
    }
}

/// A single typographic style entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TypeStyle {
    pub role: FontRole,
    pub family: &'static str,
    pub size_px: f32,
    pub line_height_px: f32,
    pub weight: FontWeight,
    pub tabular_nums: bool,
}

/// Canonical Termoth typography scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Typography {
    pub ui_family: &'static str,
    pub mono_family: &'static str,
    pub caption: TypeStyle,
    pub footer: TypeStyle,
    pub ui_body: TypeStyle,
    pub ui_label: TypeStyle,
    pub dialog_title: TypeStyle,
    pub terminal_default: TypeStyle,
    pub mono_shortcut: TypeStyle,
    pub mono_metric: TypeStyle,
}

impl Typography {
    pub const DEFAULT: Self = Self {
        ui_family: UI_FONT_FAMILY,
        mono_family: MONO_FONT_FAMILY,
        caption: TypeStyle {
            role: FontRole::UiSans,
            family: UI_FONT_FAMILY,
            size_px: 11.0,
            line_height_px: 15.0,
            weight: FontWeight::Medium,
            tabular_nums: false,
        },
        footer: TypeStyle {
            role: FontRole::UiSans,
            family: UI_FONT_FAMILY,
            size_px: 12.0,
            line_height_px: 16.0,
            weight: FontWeight::Regular,
            tabular_nums: true,
        },
        ui_body: TypeStyle {
            role: FontRole::UiSans,
            family: UI_FONT_FAMILY,
            size_px: 13.0,
            line_height_px: 18.0,
            weight: FontWeight::Regular,
            tabular_nums: false,
        },
        ui_label: TypeStyle {
            role: FontRole::UiSans,
            family: UI_FONT_FAMILY,
            size_px: 13.0,
            line_height_px: 18.0,
            weight: FontWeight::Medium,
            tabular_nums: false,
        },
        dialog_title: TypeStyle {
            role: FontRole::UiSans,
            family: UI_FONT_FAMILY,
            size_px: 16.0,
            line_height_px: 22.0,
            weight: FontWeight::SemiBold,
            tabular_nums: false,
        },
        terminal_default: TypeStyle {
            role: FontRole::Mono,
            family: MONO_FONT_FAMILY,
            size_px: 14.0,
            line_height_px: 20.0,
            weight: FontWeight::Regular,
            tabular_nums: true,
        },
        mono_shortcut: TypeStyle {
            role: FontRole::Mono,
            family: MONO_FONT_FAMILY,
            size_px: 11.0,
            line_height_px: 14.0,
            weight: FontWeight::Medium,
            tabular_nums: true,
        },
        mono_metric: TypeStyle {
            role: FontRole::Mono,
            family: MONO_FONT_FAMILY,
            size_px: 12.0,
            line_height_px: 16.0,
            weight: FontWeight::Medium,
            tabular_nums: true,
        },
    };
}

impl Default for Typography {
    fn default() -> Self {
        Self::DEFAULT
    }
}
