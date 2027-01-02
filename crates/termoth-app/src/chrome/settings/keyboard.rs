//! The shortcut list: the `Keyboard` section, and what the search finds of it.

use gpui::{AnyElement, IntoElement, ParentElement, SharedString};
use termoth_ui::TermothTheme;

use super::row::{settings_row, settings_section};
use crate::chrome::hook_inspector::HOOK_INSPECTOR_KEY;
use crate::chrome::{
    format_palette_shortcut, format_primary_alt_shortcut, format_primary_shortcut,
    format_secondary_shift_shortcut, format_split_down_shortcut, format_text_size_shortcut,
    keycap_badge,
};

/// A title and what is pressed.
type Shortcut = (&'static str, SharedString);

#[must_use]
pub fn shortcut_groups() -> [(&'static str, Vec<Shortcut>); 4] {
    let workspace = vec![
        ("Quick terminal", format_primary_shortcut("N")),
        ("New tab", format_primary_shortcut("T")),
        ("New workspace", format_secondary_shift_shortcut("N")),
        ("Split right", format_primary_shortcut("D")),
        ("Split down", format_split_down_shortcut()),
        ("Toggle pane zoom", format_secondary_shift_shortcut("Z")),
        ("Close active pane", format_primary_shortcut("W")),
        ("Command palette", format_palette_shortcut()),
        ("Pending asks hub", format_primary_shortcut("J")),
        (
            "Go to next waiting tab",
            format_secondary_shift_shortcut("U"),
        ),
        (
            "Hook inspector",
            format_secondary_shift_shortcut(HOOK_INSPECTOR_KEY),
        ),
        ("Toggle agent view", format_secondary_shift_shortcut("V")),
        ("Settings", format_primary_shortcut(",")),
        ("Toggle sidebar", format_primary_shortcut("B")),
        ("System monitor", format_secondary_shift_shortcut("M")),
        ("Find in terminal", format_primary_shortcut("F")),
        ("Restart shell", format_secondary_shift_shortcut("R")),
        ("Switch tab 1..9", format_primary_shortcut("1..9")),
        ("Bigger terminal text", format_text_size_shortcut("+")),
        ("Smaller terminal text", format_text_size_shortcut("-")),
        ("Default terminal text size", format_text_size_shortcut("0")),
        ("Select all", format_primary_shortcut("A")),
        ("Clear terminal", format_primary_shortcut("K")),
        ("Next tab", "Ctrl+Tab".into()),
        ("Previous tab", "Ctrl+Shift+Tab".into()),
        ("Last tab", format_primary_shortcut("9")),
    ];
    let focus = vec![
        ("Focus pane left", format_primary_alt_shortcut("←")),
        ("Focus pane right", format_primary_alt_shortcut("→")),
        ("Focus pane up", format_primary_alt_shortcut("↑")),
        ("Focus pane down", format_primary_alt_shortcut("↓")),
    ];
    let history = vec![
        ("Scroll one page", "⇧PgUp  ⇧PgDn".into()),
        (
            "Scroll to top or bottom",
            if cfg!(target_os = "macos") {
                "⇧Home  ⇧End  ⌘↑  ⌘↓".into()
            } else {
                "⇧Home  ⇧End".into()
            },
        ),
    ];
    let settings = vec![
        ("Search settings", format_primary_shortcut("F")),
        ("Move between settings", "Tab  ⇧Tab".into()),
        ("Reset the chosen setting", "⌫".into()),
        ("Back to the terminal", "Esc".into()),
        ("Close Settings", format_primary_shortcut("W")),
    ];
    [
        ("Workspace", workspace),
        ("Pane focus", focus),
        ("History", history),
        ("In Settings", settings),
    ]
}

pub(super) fn blocks(theme: &TermothTheme) -> Vec<AnyElement> {
    shortcut_groups()
        .into_iter()
        .map(|(title, entries)| {
            let rows = entries
                .into_iter()
                .map(|(label, shortcut)| {
                    settings_row(theme, label, None).child(keycap_badge(theme, shortcut))
                })
                .collect();
            settings_section(theme, title, rows).into_any_element()
        })
        .collect()
}
