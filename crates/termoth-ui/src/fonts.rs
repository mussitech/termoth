use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use gpui::{App, Font, FontFeatures, FontWeight, font};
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

/// Errors returned while registering bundled fonts with GPUI's text system.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FontLoadError {
    /// Platform text system rejected one or more embedded font faces.
    #[error("failed to register bundled fonts with GPUI text system: {0}")]
    RegistrationFailed(String),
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
