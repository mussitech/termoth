use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use gpui::{App, Font, FontFeatures, FontWeight, font};
use harfrust::{Buffer, Font as HarfFont, ShapeOptions, ShaperFont};
use thiserror::Error;

pub use termoth_theme::{MONO_FONT_FAMILY, UI_FONT_FAMILY};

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

/// All 8 bundled static TrueType font faces (`Figtree` v2.0.3 + `JetBrains Mono` v2.304, SIL OFL 1.1).
pub const BUNDLED_FONT_FACES: [(&str, &[u8]); 8] = [
    ("Figtree-Regular.ttf", FIGTREE_REGULAR),
    ("Figtree-Medium.ttf", FIGTREE_MEDIUM),
    ("Figtree-SemiBold.ttf", FIGTREE_SEMIBOLD),
    ("Figtree-Bold.ttf", FIGTREE_BOLD),
    ("JetBrainsMono-Regular.ttf", JETBRAINS_MONO_REGULAR),
    ("JetBrainsMono-Medium.ttf", JETBRAINS_MONO_MEDIUM),
    ("JetBrainsMono-SemiBold.ttf", JETBRAINS_MONO_SEMIBOLD),
    ("JetBrainsMono-Bold.ttf", JETBRAINS_MONO_BOLD),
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

/// Returns all 8 embedded static TTF byte slices as zero-copy `Cow::Borrowed` blobs
/// ready for [`gpui::TextSystem::add_fonts`].
#[must_use]
pub fn bundled_font_blobs() -> Vec<Cow<'static, [u8]>> {
    BUNDLED_FONT_FACES
        .iter()
        .map(|(_, bytes)| Cow::Borrowed(*bytes))
        .collect()
}

/// Registers all 8 bundled static TTF faces (`Figtree` + `JetBrains Mono`) into
/// GPUI's platform text system.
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

/// Constructs a GPUI [`Font`] configured for Termoth's monospace family (`JetBrains Mono`).
#[must_use]
pub fn mono_font(weight: FontWeight) -> Font {
    let mut resolved = font(MONO_FONT_FAMILY);
    resolved.weight = weight;
    resolved.features = tabular_nums_features();
    resolved
}

/// Shapes a UTF-8 terminal text run against the bundled `JetBrains Mono` static TTF
/// using `harfrust` (pure-Rust OpenType shaping, zero platform shaper drift).
pub fn shape_mono_run(text: &str, bold: bool) -> Result<Vec<ShapedGlyph>, FontLoadError> {
    if text.is_empty() {
        return Ok(Vec::new());
    }

    static REGULAR_FONT: LazyLock<Option<HarfFont>> =
        LazyLock::new(|| HarfFont::new(JETBRAINS_MONO_REGULAR.to_vec(), 0));
    static BOLD_FONT: LazyLock<Option<HarfFont>> =
        LazyLock::new(|| HarfFont::new(JETBRAINS_MONO_BOLD.to_vec(), 0));

    let (face_name, font_opt) = if bold {
        ("JetBrainsMono-Bold.ttf", &*BOLD_FONT)
    } else {
        ("JetBrainsMono-Regular.ttf", &*REGULAR_FONT)
    };
    let harf_font = font_opt.as_ref().ok_or_else(|| {
        FontLoadError::ShapingFailed(format!("failed to parse bundled face {face_name}"))
    })?;

    let shaper = ShaperFont::new(harf_font);
    let mut buffer = Buffer::new();
    buffer.push_str(text);
    buffer.guess_segment_properties();
    harfrust::shape(&shaper, &mut buffer, ShapeOptions::new())
        .map_err(|err| FontLoadError::ShapingFailed(err.to_string()))?;

    let infos = buffer.glyph_infos();
    let positions = buffer.glyph_positions();
    let mut out = Vec::with_capacity(infos.len());
    for (info, pos) in infos.iter().zip(positions.iter()) {
        out.push(ShapedGlyph {
            glyph_id: info.glyph_id,
            cluster: info.cluster,
            x_advance: pos.x_advance,
            y_advance: pos.y_advance,
            x_offset: pos.x_offset,
            y_offset: pos.y_offset,
        });
    }
    Ok(out)
}
