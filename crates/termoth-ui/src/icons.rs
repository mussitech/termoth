//! The outline icons of `assets/ui-icons`, compiled in and served to [`gpui::svg`].

use std::borrow::Cow;

use gpui::{AssetSource, Hsla, SharedString, Styled, Svg, px, svg};

macro_rules! icons {
    ($($name:ident => $file:literal,)*) => {
        /// The asset paths of the icons.
        pub mod icon {
            $(pub const $name: &str = concat!("ui-icons/", $file, ".svg");)*
        }

        const FILES: &[(&str, &[u8])] = &[
            $((icon::$name, include_bytes!(concat!("../../../assets/ui-icons/", $file, ".svg"))),)*
        ];
    };
}

icons! {
    GENERAL => "sliders",
    APPEARANCE => "appearance",
    WINDOWS => "windows",
    TERMINAL => "terminal",
    KEYBOARD => "keyboard",
    AGENTS => "agents",
    NOTIFICATIONS => "notifications",
    PRIVACY => "privacy",
    ABOUT => "about",
    SEARCH => "search",
    CHEVRON_DOWN => "chevron-down",
    CHECK => "check",
    CHECK_BOLD => "check-bold",
    MINUS => "minus",
    PLUS => "plus",
    OVERVIEW => "overview",
    ACTIVITY => "activity",
    PEERS => "peers",
    REFRESH => "refresh",
    GAUGE => "gauge",
    INBOX => "inbox",
}

/// An icon of [`icon`], `size` pixels square, drawn in `color`.
#[must_use]
pub fn icon_svg(path: &'static str, size: f32, color: Hsla) -> Svg {
    svg()
        .path(path)
        .w(px(size))
        .h(px(size))
        .flex_shrink_0()
        .text_color(color)
}

/// Serves the icons to GPUI.
#[derive(Debug)]
pub(crate) struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(FILES
            .iter()
            .find(|(name, _)| *name == path)
            .map(|&(_, bytes)| Cow::Borrowed(bytes)))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(FILES
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|&(name, _)| SharedString::from(name))
            .collect())
    }
}
