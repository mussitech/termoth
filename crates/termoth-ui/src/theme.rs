use core::time::Duration;
use gpui::{BoxShadow, FontWeight, Global, Hsla, Pixels, Rgba, px};
use termoth_theme::{
    ChromeGeometry, Color, CubicBezier, CursorState, Elevation, FontWeight as ThemeFontWeight,
    Motion, Palette, Radii, Spacing, Theme, TypeStyle, WorkspaceColor,
};
use termoth_vt::RgbColor;

/// Top-rim specular alpha for primary chrome surfaces derived from [`Palette::top_rim_specular`].
pub const TOP_RIM_CHROME_ALPHA: f32 = Palette::DARK.top_rim_specular().to_f32_rgba()[3];

/// Top-rim specular alpha for elevated opaque overlays (`#f2f5ef` @ 9%).
pub const TOP_RIM_OVERLAY_ALPHA: f32 = 0.09;

/// Converts a pure-Rust [`termoth_theme::Color`] into a GPUI [`Hsla`] value.
#[must_use]
pub fn color_to_hsla(color: Color) -> Hsla {
    let [r, g, b, a] = color.to_f32_rgba();
    Hsla::from(Rgba { r, g, b, a })
}

/// Converts a 24-bit VT [`RgbColor`] into an opaque GPUI [`Hsla`] value.
#[must_use]
pub fn rgb_to_hsla(rgb: RgbColor) -> Hsla {
    Hsla::from(Rgba {
        r: f32::from(rgb.r) / 255.0,
        g: f32::from(rgb.g) / 255.0,
        b: f32::from(rgb.b) / 255.0,
        a: 1.0,
    })
}

/// Native GPUI [`Hsla`] representation of all 12 official Termoth dark palette tokens
/// plus tonal elevation top-rim specular and opaque overlay shadow colors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemePalette {
    /// Deepest terminal canvas and root backdrop (`#121315`).
    pub noite: Hsla,
    /// Primary window chrome: titlebar, sidebar, status footer (`#1c1d1f`).
    pub carvao: Hsla,
    /// Elevated opaque surfaces: menus, popovers, active pills (`#26282a`).
    pub grafite: Hsla,
    /// 1px structural hairlines, split dividers, idle cursor (`#3a3d3e`).
    pub linha: Hsla,
    /// Muted secondary metadata, timestamps, inactive icons (`#8b918a`).
    pub apagado: Hsla,
    /// Primary UI copy and default terminal foreground (`#c9cec5`).
    pub texto: Hsla,
    /// High-emphasis headings, active tab labels, focused foreground (`#f2f5ef`).
    pub papel: Hsla,
    /// Deep organic green for subtle active fills and pressed bases (`#4a7a40`).
    pub dobra: Hsla,
    /// Primary brand accent, focus highlights, active rail indicators (`#73af62`).
    pub asa: Hsla,
    /// Bright green for `Working` state, active execution, and success (`#8fcf7d`).
    pub luz: Hsla,
    /// Warm gold for `NeedsYou` state, input attention, and prompt emphasis (`#d9b36a`).
    pub cursor: Hsla,
    /// Muted coral red for `Stuck` state, errors, and destructive warnings (`#e0736b`).
    pub erro: Hsla,
    /// Top-rim specular highlight for chrome surfaces derived from [`Palette::top_rim_specular`].
    pub top_rim_chrome: Hsla,
    /// Top-rim specular highlight for elevated opaque overlays (`#f2f5ef` @ 9%).
    pub top_rim_overlay: Hsla,
    /// Crisp contact shadow framing opaque overlays.
    pub overlay_shadow_contact: Hsla,
    /// Ambient shadow gutter separating opaque overlays from terminal output.
    pub overlay_shadow_ambient: Hsla,
}

impl ThemePalette {
    /// Converts a canonical [`Palette`] into native GPUI [`Hsla`] colors.
    #[must_use]
    pub fn from_palette(palette: &Palette) -> Self {
        let papel = color_to_hsla(palette.papel);
        Self {
            noite: color_to_hsla(palette.noite),
            carvao: color_to_hsla(palette.carvao),
            grafite: color_to_hsla(palette.grafite),
            linha: color_to_hsla(palette.linha),
            apagado: color_to_hsla(palette.apagado),
            texto: color_to_hsla(palette.texto),
            papel,
            dobra: color_to_hsla(palette.dobra),
            asa: color_to_hsla(palette.asa),
            luz: color_to_hsla(palette.luz),
            cursor: color_to_hsla(palette.cursor),
            erro: color_to_hsla(palette.erro),
            top_rim_chrome: color_to_hsla(palette.top_rim_specular()),
            top_rim_overlay: papel.alpha(TOP_RIM_OVERLAY_ALPHA),
            overlay_shadow_contact: Hsla::from(Rgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.32,
            }),
            overlay_shadow_ambient: Hsla::from(Rgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.52,
            }),
        }
    }

    /// Resolves the GPUI [`Hsla`] color for a pane/cursor attention state.
    #[must_use]
    pub const fn cursor_color(&self, state: CursorState) -> Hsla {
        match state {
            CursorState::Working => self.luz,
            CursorState::NeedsYou => self.cursor,
            CursorState::Idle => self.linha,
            CursorState::Stuck => self.erro,
        }
    }
}

/// Resolved GPUI presentation for a cursor or sidebar attention indicator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeCursorPresentation {
    pub color: Hsla,
    pub blinks: bool,
    pub blink_period: Option<Duration>,
}

/// Resolved GPUI [`Hsla`] surface colors for a tinted sidebar workspace card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkspaceCardColors {
    pub card_bg: Hsla,
    pub card_border: Hsla,
    pub tab_active_bg: Hsla,
    pub swatch: Hsla,
}

impl WorkspaceCardColors {
    /// Converts a canonical [`WorkspaceColor`] into native GPUI [`Hsla`] values.
    #[must_use]
    pub fn from_color(color: WorkspaceColor) -> Self {
        Self {
            card_bg: color_to_hsla(color.card_bg()),
            card_border: color_to_hsla(color.card_border()),
            tab_active_bg: color_to_hsla(color.tab_active_bg()),
            swatch: color_to_hsla(color.swatch()),
        }
    }
}

/// Native GPUI [`Pixels`] geometry, spacing, and corner radii tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeGeometry {
    /// Single-row integrated titlebar height (`42px`).
    pub titlebar_height: Pixels,
    /// Right pill dock height inside the titlebar (`32px`).
    pub titlebar_pill_dock_height: Pixels,
    /// Collapsible sidebar width (`244px`).
    pub sidebar_width: Pixels,
    /// Status footer height (`26px`).
    pub footer_height: Pixels,
    /// Minimum status footer height (`24px`).
    pub footer_min_height: Pixels,
    /// Split pane header bar height shown when multiple panes or zoom are active (`26px`).
    pub pane_header_height: Pixels,
    /// Visual split divider thickness (`1px`).
    pub split_divider_visual: Pixels,
    /// Centered drag hitbox for split dividers (`8px`).
    pub split_divider_hitbox: Pixels,
    /// Flat left-rail width for OSC 133 command blocks (`2px`).
    pub command_block_rail: Pixels,
    /// Structural hairline border width (`1px`).
    pub hairline_border: Pixels,
    /// Compact corner radius (`4px`).
    pub radius_compact: Pixels,
    /// Control corner radius (`8px`).
    pub radius_control: Pixels,
    /// Opaque overlay corner radius (`14px`).
    pub radius_overlay: Pixels,
    /// Full pill cap radius (`9999px`).
    pub radius_pill: Pixels,
    /// Ambient shadow gutter around elevated overlays (`16px`).
    pub overlay_shadow_gutter: Pixels,
    /// Extra-small spacing (`4px`).
    pub spacing_xs: Pixels,
    /// Small spacing (`8px`).
    pub spacing_sm: Pixels,
    /// Medium spacing (`12px`).
    pub spacing_md: Pixels,
    /// Large spacing (`16px`).
    pub spacing_lg: Pixels,
    /// Extra-large spacing (`24px`).
    pub spacing_xl: Pixels,
    /// Double-extra-large spacing (`32px`).
    pub spacing_xxl: Pixels,
}

impl ThemeGeometry {
    /// Builds GPUI pixel geometry tokens from canonical `termoth-theme` tokens.
    #[must_use]
    pub fn from_tokens(chrome: &ChromeGeometry, radii: &Radii, spacing: &Spacing) -> Self {
        Self {
            titlebar_height: px(f32::from(chrome.titlebar_height_px)),
            titlebar_pill_dock_height: px(f32::from(chrome.titlebar_pill_dock_height_px)),
            sidebar_width: px(f32::from(chrome.sidebar_width_px)),
            footer_height: px(f32::from(chrome.footer_height_px)),
            footer_min_height: px(f32::from(chrome.footer_min_height_px)),
            pane_header_height: px(f32::from(chrome.pane_header_height_px)),
            split_divider_visual: px(f32::from(chrome.split_divider_visual_px)),
            split_divider_hitbox: px(f32::from(chrome.split_divider_hitbox_px)),
            command_block_rail: px(f32::from(chrome.command_block_rail_px)),
            hairline_border: px(f32::from(chrome.split_divider_visual_px)),
            radius_compact: px(f32::from(radii.compact)),
            radius_control: px(f32::from(radii.control)),
            radius_overlay: px(f32::from(radii.overlay)),
            radius_pill: px(f32::from(radii.pill)),
            overlay_shadow_gutter: px(f32::from(Elevation::Overlay.shadow_gutter_px())),
            spacing_xs: px(f32::from(spacing.xs)),
            spacing_sm: px(f32::from(spacing.sm)),
            spacing_md: px(f32::from(spacing.md)),
            spacing_lg: px(f32::from(spacing.lg)),
            spacing_xl: px(f32::from(spacing.xl)),
            spacing_xxl: px(f32::from(spacing.xxl)),
        }
    }
}

/// Resolved transition durations and easing curve honoring reduced motion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeMotion {
    /// Micro-interactions: hover, action reveal, active pill (`140ms`, or `0ms` reduced).
    pub micro: Duration,
    /// Surface transitions: menus, popovers, focus rings (`180ms`, or `0ms` reduced).
    pub surface: Duration,
    /// Structural layout transitions: sidebar collapse, drawers (`220ms`, or `0ms` reduced).
    pub structural: Duration,
    /// Canonical easing curve (`cubic-bezier(0.2, 0.8, 0.2, 1)`).
    pub easing: CubicBezier,
    /// Whether OS reduced-motion preference is active.
    pub reduced_motion: bool,
}

impl ThemeMotion {
    /// Converts canonical [`Motion`] tokens into `Duration` values.
    #[must_use]
    pub const fn from_motion(motion: &Motion, reduced_motion: bool) -> Self {
        Self {
            micro: Duration::from_millis(motion.micro_ms as u64),
            surface: Duration::from_millis(motion.surface_ms as u64),
            structural: Duration::from_millis(motion.structural_ms as u64),
            easing: motion.easing,
            reduced_motion,
        }
    }
}

/// Complete GPUI-ready Termoth theme global derived from [`termoth_theme::Theme`].
#[derive(Debug, Clone, PartialEq)]
pub struct TermothTheme {
    pub source: Theme,
    pub colors: ThemePalette,
    pub geometry: ThemeGeometry,
    pub motion: ThemeMotion,
}

impl Global for TermothTheme {}

impl TermothTheme {
    /// Builds the canonical Termoth dark theme with standard motion enabled.
    #[must_use]
    pub fn dark() -> Self {
        Self::from_theme(Theme::DARK)
    }

    /// Converts a pure-Rust [`termoth_theme::Theme`] into native GPUI types.
    #[must_use]
    pub fn from_theme(theme: Theme) -> Self {
        Self {
            colors: ThemePalette::from_palette(&theme.palette),
            geometry: ThemeGeometry::from_tokens(&theme.chrome, &theme.radii, &theme.spacing),
            motion: ThemeMotion::from_motion(&theme.motion, theme.reduced_motion),
            source: theme,
        }
    }

    /// Returns a copy of this theme with updated OS reduced-motion handling.
    #[must_use]
    pub fn with_reduced_motion(self, reduced_motion: bool) -> Self {
        Self::from_theme(self.source.with_reduced_motion(reduced_motion))
    }

    /// Resolves the strictly opaque surface background for an [`Elevation`] tier.
    #[must_use]
    pub const fn surface_color(&self, elevation: Elevation) -> Hsla {
        match elevation {
            Elevation::Canvas => self.colors.noite,
            Elevation::Chrome => self.colors.carvao,
            Elevation::Overlay => self.colors.grafite,
        }
    }

    /// Resolves the GPUI [`Hsla`] color for a [`CursorState`].
    #[must_use]
    pub const fn cursor_color(&self, state: CursorState) -> Hsla {
        self.colors.cursor_color(state)
    }

    /// Resolves color and blink timing for a [`CursorState`] honoring reduced motion.
    #[must_use]
    pub fn cursor_presentation(&self, state: CursorState) -> ThemeCursorPresentation {
        let style = self.source.cursor_style(state);
        ThemeCursorPresentation {
            color: color_to_hsla(style.color),
            blinks: style.blinks,
            blink_period: style
                .blink_period_ms
                .map(|ms| Duration::from_millis(u64::from(ms))),
        }
    }

    /// Returns the `inset 0 1px 0` top-rim specular shadow for elevated tonal planes.
    ///
    /// - `Elevation::Canvas`: `None`
    /// - `Elevation::Chrome`: derived from [`Palette::top_rim_specular`]
    /// - `Elevation::Overlay`: `#f2f5ef` @ 9%
    #[must_use]
    pub fn top_rim_shadow(&self, elevation: Elevation) -> Option<BoxShadow> {
        let tint = match elevation {
            Elevation::Canvas => return None,
            Elevation::Chrome => self.colors.top_rim_chrome,
            Elevation::Overlay => self.colors.top_rim_overlay,
        };
        Some(BoxShadow::new(px(0.0), px(1.0), tint).inset())
    }

    /// Returns the tonal elevation shadow stack for chrome surfaces (top-rim specular only).
    #[must_use]
    pub fn chrome_shadows(&self) -> Vec<BoxShadow> {
        self.top_rim_shadow(Elevation::Chrome).into_iter().collect()
    }

    /// Returns the opaque overlay shadow stack:
    /// 1. `inset 0 1px 0` top-rim specular (`#f2f5ef` @ 9%)
    /// 2. Crisp contact drop shadow separating overlay edges from terminal cells
    /// 3. Ambient `16px` shadow gutter (strictly opaque surface framing, zero backdrop blur)
    #[must_use]
    pub fn overlay_shadows(&self) -> Vec<BoxShadow> {
        let mut shadows = Vec::with_capacity(3);
        if let Some(rim) = self.top_rim_shadow(Elevation::Overlay) {
            shadows.push(rim);
        }
        shadows.push(
            BoxShadow::new(px(0.0), px(4.0), self.colors.overlay_shadow_contact)
                .blur_radius(px(12.0)),
        );
        shadows.push(
            BoxShadow::new(px(0.0), px(12.0), self.colors.overlay_shadow_ambient)
                .blur_radius(self.geometry.overlay_shadow_gutter * 2.0)
                .spread_radius(px(-2.0)),
        );
        shadows
    }

    /// Resolves GPUI [`Hsla`] card colors for a [`WorkspaceColor`] tint.
    #[must_use]
    pub fn workspace_card_colors(&self, color: WorkspaceColor) -> WorkspaceCardColors {
        WorkspaceCardColors::from_color(color)
    }

    /// Converts a canonical [`termoth_theme::FontWeight`] into a GPUI [`FontWeight`].
    #[must_use]
    pub const fn resolve_font_weight(weight: ThemeFontWeight) -> FontWeight {
        match weight {
            ThemeFontWeight::Regular => FontWeight::NORMAL,
            ThemeFontWeight::Medium => FontWeight::MEDIUM,
            ThemeFontWeight::SemiBold => FontWeight::SEMIBOLD,
        }
    }

    /// Converts a [`TypeStyle`] into `(font_size, line_height)` in GPUI [`Pixels`].
    #[must_use]
    pub fn type_style_metrics(style: TypeStyle) -> (Pixels, Pixels) {
        (px(style.size_px), px(style.line_height_px))
    }
}

impl Default for TermothTheme {
    fn default() -> Self {
        Self::dark()
    }
}
