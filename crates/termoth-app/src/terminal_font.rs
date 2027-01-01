//! The terminal's font and text size: what is saved, and which installed fonts can draw a grid.

use gpui::{SharedString, TextSystem, font, px};
use serde::{Deserialize, Deserializer, Serialize};
use termoth_ui::{MONO_FONT_FAMILY, NERD_SYMBOLS_FONT_FAMILY, terminal_font};

pub const MIN_TERMINAL_TEXT_SIZE: u8 = 10;
pub const MAX_TERMINAL_TEXT_SIZE: u8 = 28;
/// The `terminal_default` size of `termoth-theme`.
pub const DEFAULT_TERMINAL_TEXT_SIZE: u8 = 14;
const MAX_FAMILY_CHARS: usize = 128;

/// The person's choice as saved with the layout; each part is absent until they make it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TerminalFontChoice {
    #[serde(
        default,
        deserialize_with = "size_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub font_size: Option<u8>,
    #[serde(
        default,
        deserialize_with = "family_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub font_family: Option<String>,
}

impl TerminalFontChoice {
    #[must_use]
    pub fn size(&self) -> u8 {
        self.font_size.unwrap_or(DEFAULT_TERMINAL_TEXT_SIZE)
    }

    /// The family to draw with, and the chosen one when it cannot be used.
    #[must_use]
    pub fn resolve_family(
        &self,
        installed: impl FnOnce(&str) -> bool,
    ) -> (SharedString, Option<SharedString>) {
        let default = SharedString::new_static(MONO_FONT_FAMILY);
        match self.font_family.as_deref() {
            None | Some(MONO_FONT_FAMILY) => (default, None),
            Some(family) if installed(family) => (family.to_owned().into(), None),
            Some(family) => (default, Some(family.to_owned().into())),
        }
    }
}

/// A size that is not a whole number within the limits counts as never chosen.
fn size_or_none<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u8>, D::Error> {
    Ok(serde_json::Value::deserialize(deserializer)?
        .as_u64()
        .and_then(|size| u8::try_from(size).ok())
        .filter(|size| (MIN_TERMINAL_TEXT_SIZE..=MAX_TERMINAL_TEXT_SIZE).contains(size)))
}

fn family_or_none<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(serde_json::Value::deserialize(deserializer)?
        .as_str()
        .filter(|name| {
            !name.trim().is_empty()
                && name.chars().count() <= MAX_FAMILY_CHARS
                && !name.chars().any(char::is_control)
        })
        .map(str::to_owned))
}

/// The choice of one window. A layout without a value never clears one.
#[derive(Debug, Default)]
pub struct SavedTerminalFont {
    pub choice: TerminalFontChoice,
    keep_over_load: bool,
}

impl SavedTerminalFont {
    #[must_use]
    pub fn new(choice: TerminalFontChoice) -> Self {
        Self {
            choice,
            keep_over_load: false,
        }
    }

    /// `unsaved` makes the next [`Self::load`] keep this window's choice.
    pub fn choose(&mut self, change: impl FnOnce(&mut TerminalFontChoice), unsaved: bool) {
        change(&mut self.choice);
        self.keep_over_load |= unsaved;
    }

    /// Takes the choice of a loaded layout.
    pub fn load(&mut self, stored: &TerminalFontChoice) -> TerminalFontChoice {
        if !std::mem::take(&mut self.keep_over_load) {
            self.choice.font_size = stored.font_size.or(self.choice.font_size);
            if stored.font_family.is_some() {
                self.choice.font_family.clone_from(&stored.font_family);
            }
        }
        self.choice.clone()
    }
}

/// Whether the text system draws with this very family and not with a stand-in for it.
#[must_use]
pub fn is_font_installed(text_system: &TextSystem, family: &str) -> bool {
    let wanted = terminal_font(family.to_owned().into(), gpui::FontWeight::NORMAL);
    let id = text_system.resolve_font(&wanted);
    text_system
        .get_font_for_id(id)
        .is_some_and(|found| found.family == wanted.family)
}

fn is_monospaced(text_system: &TextSystem, family: &SharedString) -> bool {
    let wanted = font(family.clone());
    let id = text_system.resolve_font(&wanted);
    if !text_system
        .get_font_for_id(id)
        .is_some_and(|found| found.family == wanted.family)
    {
        return false;
    }
    let advance = |ch| {
        text_system
            .advance(id, px(16.0), ch)
            .ok()
            .map(|advance| advance.width.as_f32())
    };
    let Some(first) = advance('M').filter(|width| *width > 0.0) else {
        return false;
    };
    ['i', 'W', '.', '0']
        .into_iter()
        .all(|ch| advance(ch).is_some_and(|width| (width - first).abs() < 0.01))
}

/// The monospaced families on this machine, the bundled default first. Loads every installed
/// family, so call it off the UI thread.
#[must_use]
pub fn monospaced_families(text_system: &TextSystem) -> Vec<SharedString> {
    let default = SharedString::new_static(MONO_FONT_FAMILY);
    let others = text_system
        .all_font_names()
        .into_iter()
        // A leading dot marks the system's private faces.
        .filter(|name| {
            !name.starts_with('.') && name != MONO_FONT_FAMILY && name != NERD_SYMBOLS_FONT_FAMILY
        })
        .map(SharedString::from)
        .filter(|name| is_monospaced(text_system, name));
    std::iter::once(default).chain(others).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_persist::PersistedUiState;

    #[test]
    fn saved_terminal_font_falls_back_when_missing_wrong_or_uninstalled() -> serde_json::Result<()>
    {
        let read = |json: &str| {
            serde_json::from_str::<PersistedUiState>(json).map(|state| state.terminal_font)
        };

        assert_eq!(read("{}")?, TerminalFontChoice::default());
        for wrong in [
            r#"{"font_size":9,"font_family":""}"#,
            r#"{"font_size":29,"font_family":7}"#,
            r#"{"font_size":"large","font_family":null}"#,
        ] {
            assert_eq!(read(wrong)?, TerminalFontChoice::default(), "{wrong}");
        }

        let saved = read(r#"{"font_size":18,"font_family":"Gone Mono"}"#)?;
        assert_eq!(saved.size(), 18);
        let (family, missing) = saved.resolve_family(|_| false);
        assert_eq!(family.as_ref(), MONO_FONT_FAMILY);
        assert_eq!(missing.as_deref(), Some("Gone Mono"));
        Ok(())
    }
}
