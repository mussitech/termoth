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
