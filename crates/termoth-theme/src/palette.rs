use core::fmt;
use core::str::FromStr;

use crate::color::Color;

/// The 12 official dark palette tokens for Termoth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Palette {
    /// Deepest terminal canvas and root backdrop (`#121315`).
    pub noite: Color,
    /// Primary window chrome: titlebar, sidebar, status footer (`#1c1d1f`).
    pub carvao: Color,
    /// Elevated opaque surfaces: menus, popovers, active pills (`#26282a`).
    pub grafite: Color,
    /// 1px structural hairlines, split dividers, idle cursor (`#3a3d3e`).
    pub linha: Color,
    /// Muted secondary labels, timestamps, inactive metadata (`#8b918a`).
    pub apagado: Color,
    /// Primary UI copy and default terminal foreground (`#c9cec5`).
    pub texto: Color,
    /// High-emphasis headings, active tab labels, focused foreground (`#f2f5ef`).
    pub papel: Color,
    /// Deep organic green: subtle active fill tint and pressed accent base (`#4a7a40`).
    pub dobra: Color,
    /// Mid green: primary brand accent and interactive focus highlight (`#73af62`).
    pub asa: Color,
    /// Bright green: `Working` state, active execution, and success (`#8fcf7d`).
    pub luz: Color,
    /// Warm gold: `NeedsYou` attention state and prompt cursor emphasis (`#d9b36a`).
    pub cursor: Color,
    /// Muted coral red: `Stuck` state, errors, and destructive warnings (`#e0736b`).
    pub erro: Color,
}

impl Palette {
    /// The canonical Termoth dark palette.
    pub const DARK: Self = Self {
        noite: Color::from_hex(0x121315),
        carvao: Color::from_hex(0x1c1d1f),
        grafite: Color::from_hex(0x26282a),
        linha: Color::from_hex(0x3a3d3e),
        apagado: Color::from_hex(0x8b918a),
        texto: Color::from_hex(0xc9cec5),
        papel: Color::from_hex(0xf2f5ef),
        dobra: Color::from_hex(0x4a7a40),
        asa: Color::from_hex(0x73af62),
        luz: Color::from_hex(0x8fcf7d),
        cursor: Color::from_hex(0xd9b36a),
        erro: Color::from_hex(0xe0736b),
    };

    /// Subtle `inset 0 1px 0` top-rim specular tint for elevated chrome and overlays.
    pub const fn top_rim_specular(&self) -> Color {
        self.papel.with_alpha(15)
    }

    /// Resolves the semantic color for a cursor/pane attention state.
    pub const fn cursor_color(&self, state: CursorState) -> Color {
        state.color(self)
    }

    /// Resolves the complete cursor presentation including reduced-motion blink handling.
    pub const fn cursor_style(&self, state: CursorState, reduced_motion: bool) -> CursorStyle {
        state.style(self, reduced_motion)
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::DARK
    }
}

/// Semantic cursor and pane attention states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CursorState {
    /// Active command or agent execution (`#8fcf7d`, steady).
    Working,
    /// Interactive input or approval required (`#d9b36a`, blinking unless reduced motion).
    NeedsYou,
    /// Resting shell at prompt with no pending action (`#3a3d3e`, steady).
    Idle,
    /// Failed command, blocked process, or error needing recovery (`#e0736b`, steady).
    Stuck,
}

/// Resolved visual properties for rendering a cursor or pane attention indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CursorStyle {
    pub color: Color,
    pub blinks: bool,
    pub blink_period_ms: Option<u16>,
}

impl CursorState {
    /// Default full blink period in milliseconds for `NeedsYou`.
    pub const DEFAULT_BLINK_PERIOD_MS: u16 = 1060;

    /// Returns the semantic color token for this state.
    pub const fn color(self, palette: &Palette) -> Color {
        match self {
            Self::Working => palette.luz,
            Self::NeedsYou => palette.cursor,
            Self::Idle => palette.linha,
            Self::Stuck => palette.erro,
        }
    }

    /// Returns whether this state blinks under standard motion settings.
    pub const fn blinks(self) -> bool {
        matches!(self, Self::NeedsYou)
    }

    /// Resolves color and blink behavior while honoring OS reduced-motion preferences.
    pub const fn style(self, palette: &Palette, reduced_motion: bool) -> CursorStyle {
        let blinks = !reduced_motion && self.blinks();
        CursorStyle {
            color: self.color(palette),
            blinks,
            blink_period_ms: if blinks {
                Some(Self::DEFAULT_BLINK_PERIOD_MS)
            } else {
                None
            },
        }
    }
}

/// Curated muted dark-mode workspace card tints harmonized with Termoth's
/// `#121315` (`noite`) and `#1c1d1f` (`carvao`) tonal planes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WorkspaceColor {
    /// Neutral charcoal card (`#1c1d1f`, border `#2b2e30`, swatch `#8b918a`).
    #[default]
    Default,
    /// Subtle olive/moss dark tint (`#232920`, border `#384733`, swatch `#73af62`).
    Moss,
    /// Subtle warm burgundy tint (`#2d1d1e`, border `#4d2e30`, swatch `#c96b64`).
    Burgundy,
    /// Subtle muted slate-blue tint (`#1d232e`, border `#303d52`, swatch `#6c93c9`).
    Cobalt,
    /// Subtle warm ochre/olive-gold tint (`#2a261c`, border `#473f2c`, swatch `#d9b36a`).
    Ochre,
    /// Subtle deep pine-teal tint (`#1a2726`, border `#2c4543`, swatch `#5ba8a0`).
    Teal,
    /// Subtle muted plum tint (`#261f2c`, border `#41334d`, swatch `#a67ec9`).
    Plum,
    /// Elevated neutral graphite (`#222426`, border `#373a3d`, swatch `#c9cec5`).
    Graphite,
}

/// Error returned when parsing a [`WorkspaceColor`] from an unknown key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ParseWorkspaceColorError;

impl fmt::Display for ParseWorkspaceColorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown workspace color")
    }
}

impl core::error::Error for ParseWorkspaceColorError {}

impl WorkspaceColor {
    /// All 8 curated workspace color variants in canonical picker order.
    pub const ALL: [Self; 8] = [
        Self::Default,
        Self::Moss,
        Self::Burgundy,
        Self::Cobalt,
        Self::Ochre,
        Self::Teal,
        Self::Plum,
        Self::Graphite,
    ];

    /// Human-readable display label for menus and color pickers.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Moss => "Moss",
            Self::Burgundy => "Burgundy",
            Self::Cobalt => "Cobalt",
            Self::Ochre => "Ochre",
            Self::Teal => "Teal",
            Self::Plum => "Plum",
            Self::Graphite => "Graphite",
        }
    }

    /// Stable `snake_case` serialization key.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Moss => "moss",
            Self::Burgundy => "burgundy",
            Self::Cobalt => "cobalt",
            Self::Ochre => "ochre",
            Self::Teal => "teal",
            Self::Plum => "plum",
            Self::Graphite => "graphite",
        }
    }

    /// Parses a `snake_case` key (case-insensitive, trimmed) into a [`WorkspaceColor`].
    pub fn from_key(key: &str) -> Option<Self> {
        let trimmed = key.trim();
        if trimmed.eq_ignore_ascii_case("default") {
            Some(Self::Default)
        } else if trimmed.eq_ignore_ascii_case("moss") {
            Some(Self::Moss)
        } else if trimmed.eq_ignore_ascii_case("burgundy") {
            Some(Self::Burgundy)
        } else if trimmed.eq_ignore_ascii_case("cobalt") {
            Some(Self::Cobalt)
        } else if trimmed.eq_ignore_ascii_case("ochre") {
            Some(Self::Ochre)
        } else if trimmed.eq_ignore_ascii_case("teal") {
            Some(Self::Teal)
        } else if trimmed.eq_ignore_ascii_case("plum") {
            Some(Self::Plum)
        } else if trimmed.eq_ignore_ascii_case("graphite") {
            Some(Self::Graphite)
        } else {
            None
        }
    }

    /// Card container background color.
    pub const fn card_bg(self) -> Color {
        match self {
            Self::Default => Color::from_hex(0x1c1d1f),
            Self::Moss => Color::from_hex(0x232920),
            Self::Burgundy => Color::from_hex(0x2d1d1e),
            Self::Cobalt => Color::from_hex(0x1d232e),
            Self::Ochre => Color::from_hex(0x2a261c),
            Self::Teal => Color::from_hex(0x1a2726),
            Self::Plum => Color::from_hex(0x261f2c),
            Self::Graphite => Color::from_hex(0x222426),
        }
    }

    /// `1px` card border hairline color.
    pub const fn card_border(self) -> Color {
        match self {
            Self::Default => Color::from_hex(0x2b2e30),
            Self::Moss => Color::from_hex(0x384733),
            Self::Burgundy => Color::from_hex(0x4d2e30),
            Self::Cobalt => Color::from_hex(0x303d52),
            Self::Ochre => Color::from_hex(0x473f2c),
            Self::Teal => Color::from_hex(0x2c4543),
            Self::Plum => Color::from_hex(0x41334d),
            Self::Graphite => Color::from_hex(0x373a3d),
        }
    }

    /// Slightly lifted surface fill for the active tab row inside this workspace card.
    pub const fn tab_active_bg(self) -> Color {
        match self {
            Self::Default => Color::from_hex(0x26282a),
            Self::Moss => Color::from_hex(0x2d3629),
            Self::Burgundy => Color::from_hex(0x3b2527),
            Self::Cobalt => Color::from_hex(0x262f3e),
            Self::Ochre => Color::from_hex(0x383224),
            Self::Teal => Color::from_hex(0x233433),
            Self::Plum => Color::from_hex(0x32293b),
            Self::Graphite => Color::from_hex(0x2d3033),
        }
    }

    /// High-clarity circular swatch color used in color pickers and accents.
    pub const fn swatch(self) -> Color {
        match self {
            Self::Default => Color::from_hex(0x8b918a),
            Self::Moss => Color::from_hex(0x73af62),
            Self::Burgundy => Color::from_hex(0xc96b64),
            Self::Cobalt => Color::from_hex(0x6c93c9),
            Self::Ochre => Color::from_hex(0xd9b36a),
            Self::Teal => Color::from_hex(0x5ba8a0),
            Self::Plum => Color::from_hex(0xa67ec9),
            Self::Graphite => Color::from_hex(0xc9cec5),
        }
    }
}

impl fmt::Display for WorkspaceColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WorkspaceColor {
    type Err = ParseWorkspaceColorError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_key(s).ok_or(ParseWorkspaceColorError)
    }
}
