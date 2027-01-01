use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use gpui::{App, Font, FontFallbacks, FontFeatures, FontWeight, SharedString, font};
use harfrust::{Buffer, Direction, Font as HarfFont, ShapeOptions, ShapePlan, ShaperFont};
use thiserror::Error;

pub use termoth_theme::{MONO_FONT_FAMILY, UI_FONT_FAMILY};

/// Family name of the bundled `NerdFontsSymbolsOnly` monospace symbol fallback face.
pub const NERD_SYMBOLS_FONT_FAMILY: &str = "Symbols Nerd Font Mono";

/// Maximum UTF-8 byte length accepted per monospace shaping call (`4 KiB`).
pub const MAX_SHAPED_RUN_BYTES: usize = 4096;

const FIGTREE_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/figtree/Figtree-Regular.ttf");
const FIGTREE_MEDIUM: &[u8] = include_bytes!("../../../assets/fonts/figtree/Figtree-Medium.ttf");
const FIGTREE_SEMIBOLD: &[u8] =
    include_bytes!("../../../assets/fonts/figtree/Figtree-SemiBold.ttf");
const FIGTREE_BOLD: &[u8] = include_bytes!("../../../assets/fonts/figtree/Figtree-Bold.ttf");

const JETBRAINS_MONO_REGULAR: &[u8] =
    include_bytes!("../../../assets/fonts/jetbrains-mono/JetBrainsMono-Regular.ttf");
const JETBRAINS_MONO_MEDIUM: &[u8] =
    include_bytes!("../../../assets/fonts/jetbrains-mono/JetBrainsMono-Medium.ttf");
const JETBRAINS_MONO_SEMIBOLD: &[u8] =
    include_bytes!("../../../assets/fonts/jetbrains-mono/JetBrainsMono-SemiBold.ttf");
const JETBRAINS_MONO_BOLD: &[u8] =
    include_bytes!("../../../assets/fonts/jetbrains-mono/JetBrainsMono-Bold.ttf");
const SYMBOLS_NERD_FONT_MONO_REGULAR: &[u8] =
    include_bytes!("../../../assets/fonts/nerd-symbols/SymbolsNerdFontMono-Regular.ttf");

#[cfg(target_os = "macos")]
const OS_MONO_FALLBACKS: &[&str] = &["Apple Symbols", "Apple Color Emoji"];
#[cfg(target_os = "windows")]
const OS_MONO_FALLBACKS: &[&str] = &["Segoe UI Symbol", "Segoe UI Emoji"];
#[cfg(all(unix, not(target_os = "macos")))]
const OS_MONO_FALLBACKS: &[&str] = &[
    "Noto Sans Symbols 2",
    "Noto Color Emoji",
    "DejaVu Sans Mono",
];
#[cfg(not(any(target_os = "macos", target_os = "windows", unix)))]
const OS_MONO_FALLBACKS: &[&str] = &[];

static REGULAR_FONT: LazyLock<Option<HarfFont>> =
    LazyLock::new(|| HarfFont::new(JETBRAINS_MONO_REGULAR, 0));
static BOLD_FONT: LazyLock<Option<HarfFont>> =
    LazyLock::new(|| HarfFont::new(JETBRAINS_MONO_BOLD, 0));

static REGULAR_PLAN: LazyLock<Option<ShapePlan>> = LazyLock::new(|| {
    REGULAR_FONT
        .as_ref()
        .map(|font| ShapePlan::new(font, Direction::LeftToRight, None, None, &[]))
});
static BOLD_PLAN: LazyLock<Option<ShapePlan>> = LazyLock::new(|| {
    BOLD_FONT
        .as_ref()
        .map(|font| ShapePlan::new(font, Direction::LeftToRight, None, None, &[]))
});

thread_local! {
    static REGULAR_SHAPER: Option<ShaperFont<'static, 'static>> =
        REGULAR_FONT.as_ref().map(ShaperFont::new);
    static BOLD_SHAPER: Option<ShaperFont<'static, 'static>> =
        BOLD_FONT.as_ref().map(ShaperFont::new);
}

/// All 9 bundled static TrueType font faces (`Figtree` v2.0.3 + `JetBrains Mono` v2.304,
/// SIL OFL 1.1; `Symbols Nerd Font Mono` v3.5.1, MIT).
pub const BUNDLED_FONT_FACES: [(&str, &[u8]); 9] = [
    ("Figtree-Regular.ttf", FIGTREE_REGULAR),
    ("Figtree-Medium.ttf", FIGTREE_MEDIUM),
    ("Figtree-SemiBold.ttf", FIGTREE_SEMIBOLD),
    ("Figtree-Bold.ttf", FIGTREE_BOLD),
    ("JetBrainsMono-Regular.ttf", JETBRAINS_MONO_REGULAR),
    ("JetBrainsMono-Medium.ttf", JETBRAINS_MONO_MEDIUM),
    ("JetBrainsMono-SemiBold.ttf", JETBRAINS_MONO_SEMIBOLD),
    ("JetBrainsMono-Bold.ttf", JETBRAINS_MONO_BOLD),
    (
        "SymbolsNerdFontMono-Regular.ttf",
        SYMBOLS_NERD_FONT_MONO_REGULAR,
    ),
];

/// Errors returned while registering or shaping bundled fonts.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FontLoadError {
    /// Platform text system rejected one or more embedded font faces.
    #[error("failed to register bundled fonts with GPUI text system: {0}")]
    RegistrationFailed(String),
    /// Embedded TTF bytes failed OpenType parsing or shaping.
    #[error("failed to shape bundled font face: {0}")]
    ShapingFailed(String),
    /// Input text run exceeded [`MAX_SHAPED_RUN_BYTES`].
    #[error("text run length {len} bytes exceeds maximum {MAX_SHAPED_RUN_BYTES} bytes")]
    RunTooLong { len: usize },
}

/// Positioned glyph output produced by pure-Rust OpenType shaping via `harfrust`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapedGlyph {
    pub glyph_id: u32,
    pub cluster: u32,
    pub x_advance: i32,
    pub y_advance: i32,
    pub x_offset: i32,
    pub y_offset: i32,
}

/// Shaped monospace text run carrying positioned glyphs and the face's `units_per_em`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapedRun {
    /// Font design units per em used to scale glyph advances and offsets into pixels.
    pub units_per_em: u16,
    /// Positioned glyphs produced in explicit left-to-right terminal order.
    pub glyphs: Vec<ShapedGlyph>,
}

/// Returns all 9 embedded static TTF byte slices as zero-copy `Cow::Borrowed` blobs
/// ready for [`gpui::TextSystem::add_fonts`].
#[must_use]
pub fn bundled_font_blobs() -> Vec<Cow<'static, [u8]>> {
    BUNDLED_FONT_FACES
        .iter()
        .map(|(_, bytes)| Cow::Borrowed(*bytes))
        .collect()
}

/// Registers all 9 bundled static TTF faces (`Figtree` + `JetBrains Mono` +
/// `Symbols Nerd Font Mono`) into GPUI's platform text system.
pub fn load_bundled_fonts(cx: &App) -> Result<(), FontLoadError> {
    let blobs = bundled_font_blobs();
    let count = blobs.len();
    cx.text_system()
        .add_fonts(blobs)
        .map_err(|err| FontLoadError::RegistrationFailed(err.to_string()))?;
    tracing::debug!(
        font_count = count,
        ui_family = UI_FONT_FAMILY,
        mono_family = MONO_FONT_FAMILY,
        symbols_family = NERD_SYMBOLS_FONT_FAMILY,
        "registered bundled desktop fonts"
    );
    Ok(())
}

/// Shared OpenType `tnum` (tabular numerals) feature set for zero-CLS metrics and terminal grids.
#[must_use]
pub fn tabular_nums_features() -> FontFeatures {
    static TABULAR_NUMS: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".to_owned(), 1)]));
    FontFeatures(Arc::clone(&TABULAR_NUMS))
}

/// Shared ordered Nerd Font, symbol, and emoji fallback list for Termoth's monospace family.
#[must_use]
pub fn mono_font_fallbacks() -> FontFallbacks {
    static MONO_FALLBACKS: LazyLock<FontFallbacks> = LazyLock::new(|| {
        let families = [
            NERD_SYMBOLS_FONT_FAMILY,
            "JetBrainsMono Nerd Font Mono",
            "MesloLGS NF",
            "Hack Nerd Font Mono",
        ]
        .into_iter()
        .chain(OS_MONO_FALLBACKS.iter().copied())
        .map(str::to_owned)
        .collect();
        FontFallbacks::from_fonts(families)
    });
    MONO_FALLBACKS.clone()
}

/// Constructs a GPUI [`Font`] configured for Termoth's UI sans family (`Figtree`).
#[must_use]
pub fn ui_font(weight: FontWeight, tabular_nums: bool) -> Font {
    let mut resolved = font(UI_FONT_FAMILY);
    resolved.weight = weight;
    if tabular_nums {
        resolved.features = tabular_nums_features();
    }
    resolved
}

/// Constructs a GPUI [`Font`] configured for Termoth's monospace family (`JetBrains Mono`)
/// with Nerd Font, symbol, and emoji fallbacks attached.
#[must_use]
pub fn mono_font(weight: FontWeight) -> Font {
    let mut resolved = font(MONO_FONT_FAMILY);
    resolved.weight = weight;
    resolved.features = tabular_nums_features();
    resolved.fallbacks = Some(mono_font_fallbacks());
    resolved
}

/// The font of the terminal grid: [`mono_font`] in the family the person picked, with the same
/// features and fallbacks.
#[must_use]
pub fn terminal_font(family: SharedString, weight: FontWeight) -> Font {
    let mut resolved = mono_font(weight);
    resolved.family = family;
    resolved
}

/// Shapes a UTF-8 terminal text run against the bundled `JetBrains Mono` static TTF
/// using `harfrust` (pure-Rust OpenType shaping, zero platform shaper drift).
///
/// Enforces [`MAX_SHAPED_RUN_BYTES`], sets explicit [`Direction::LeftToRight`] so untrusted
/// terminal output cannot trigger unexpected RTL reordering, and reuses cached face/shaper data.
pub fn shape_mono_run(text: &str, bold: bool) -> Result<ShapedRun, FontLoadError> {
    if text.len() > MAX_SHAPED_RUN_BYTES {
        return Err(FontLoadError::RunTooLong { len: text.len() });
    }

    let (face_name, shaper_key, plan) = if bold {
        ("JetBrainsMono-Bold.ttf", &BOLD_SHAPER, BOLD_PLAN.as_ref())
    } else {
        (
            "JetBrainsMono-Regular.ttf",
            &REGULAR_SHAPER,
            REGULAR_PLAN.as_ref(),
        )
    };

    shaper_key.with(|shaper_opt| {
        let shaper = shaper_opt.as_ref().ok_or_else(|| {
            FontLoadError::ShapingFailed(format!("failed to parse bundled face {face_name}"))
        })?;
        let units_per_em = shaper.units_per_em();

        if text.is_empty() {
            return Ok(ShapedRun {
                units_per_em,
                glyphs: Vec::new(),
            });
        }

        let mut buffer = Buffer::new();
        buffer.push_str(text);
        buffer.set_direction(Direction::LeftToRight);
        harfrust::shape(shaper, &mut buffer, ShapeOptions::new().plan(plan))
            .map_err(|err| FontLoadError::ShapingFailed(err.to_string()))?;

        let infos = buffer.glyph_infos();
        let positions = buffer.glyph_positions();
        let mut glyphs = Vec::with_capacity(infos.len());
        for (info, pos) in infos.iter().zip(positions.iter()) {
            glyphs.push(ShapedGlyph {
                glyph_id: info.glyph_id,
                cluster: info.cluster,
                x_advance: pos.x_advance,
                y_advance: pos.y_advance,
                x_offset: pos.x_offset,
                y_offset: pos.y_offset,
            });
        }
        Ok(ShapedRun {
            units_per_em,
            glyphs,
        })
    })
}
