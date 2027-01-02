//! The shortcut list: the `Keyboard` section, and what the search finds of it.

use gpui::{AnyElement, IntoElement, ParentElement, SharedString};
use termoth_ui::TermothTheme;

use super::row::{settings_row, settings_section};
use crate::chrome::hook_inspector::HOOK_INSPECTOR_KEY;
use crate::chrome::{
    format_primary_alt_shortcut, format_primary_shortcut, format_secondary_shift_shortcut,
    format_split_down_shortcut, format_text_size_shortcut, keycap_badge,
};

/// A title and what is pressed.
type Shortcut = (&'static str, SharedString);

#[must_use]
pub fn shortcut_groups() -> [(&'static str, Vec<Shortcut>); 4] {
    let workspace = vec![
        ("Quick Terminal", format_primary_shortcut("N")),
        ("New Tab", format_primary_shortcut("T")),
        ("New Workspace", format_secondary_shift_shortcut("N")),
        ("Split Right", format_primary_shortcut("D")),
        ("Split Down", format_split_down_shortcut()),
        ("Toggle Pane Zoom", format_secondary_shift_shortcut("Z")),
        ("Close Active Pane", format_primary_shortcut("W")),
        ("Command Palette", format_primary_shortcut("K")),
        ("Pending Asks Hub", format_primary_shortcut("J")),
        (
            "Go to Next Waiting Tab",
            format_secondary_shift_shortcut("U"),
        ),
        (
            "Hook Inspector",
            format_secondary_shift_shortcut(HOOK_INSPECTOR_KEY),
        ),
        ("Toggle Agent View", format_secondary_shift_shortcut("V")),
        ("Settings", format_primary_shortcut(",")),
        ("Toggle Sidebar", format_primary_shortcut("B")),
        (
            "System Telemetry Monitor",
            format_secondary_shift_shortcut("M"),
        ),
        ("Find in Terminal", format_primary_shortcut("F")),
        ("Restart Shell", format_secondary_shift_shortcut("R")),
        ("Switch Tab 1..9", format_primary_shortcut("1..9")),
        ("Bigger Terminal Text", format_text_size_shortcut("+")),
        ("Smaller Terminal Text", format_text_size_shortcut("-")),
        ("Default Terminal Text Size", format_text_size_shortcut("0")),
    ];
    let focus = vec![
        ("Focus Pane Left", format_primary_alt_shortcut("←")),
        ("Focus Pane Right", format_primary_alt_shortcut("→")),
        ("Focus Pane Up", format_primary_alt_shortcut("↑")),
        ("Focus Pane Down", format_primary_alt_shortcut("↓")),
    ];
    let history = vec![
        ("Scroll One Page", "⇧PgUp  ⇧PgDn".into()),
        (
            "Scroll to Top or Bottom",
            if cfg!(target_os = "macos") {
                "⇧Home  ⇧End  ⌘↑  ⌘↓".into()
            } else {
                "⇧Home  ⇧End".into()
            },
        ),
    ];
    let settings = vec![
        ("Search Settings", format_primary_shortcut("F")),
        ("Move Between Settings", "Tab  ⇧Tab".into()),
        ("Reset the Chosen Setting", "⌫".into()),
        ("Leave Settings", "Esc".into()),
    ];
    [
        ("WORKSPACE", workspace),
        ("PANE FOCUS", focus),
        ("HISTORY", history),
        ("IN SETTINGS", settings),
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
