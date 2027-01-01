//! Settings -> About: which build runs, who made it and what it builds upon.

use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use gpui::{
    AnyElement, Image, ImageFormat, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, img, px,
};
use termoth_ui::TermothTheme;

use crate::chrome::footer::DaemonConnectionState;
use crate::chrome::settings_sheet::{
    SettingsSheetActions, SettingsSheetModel, row_button, settings_row, settings_section,
    settings_value,
};
use crate::chrome::{caption_font, copy_button, ui_body_font, ui_semibold_font};
use crate::runtime::{DAEMON_VERSION_UNKNOWN, DaemonBuild};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Set by the build script; unset for a build outside a git checkout.
const BUILD_COMMIT: Option<&str> = option_env!("TERMOTH_BUILD_COMMIT");
const TAGLINE: &str = "A terminal app written in Rust, whose shells can outlive the window.";
/// The one list of what Termoth builds upon; the credits are read from it.
const THIRD_PARTY_NOTICES: &str = include_str!("../../../../THIRD_PARTY_NOTICES.md");

/// Marks the `Copy details` button as just used.
pub const DETAILS_COPIED: &str = "about-details";

const LINKS: [(&str, &str, &str); 4] = [
    (
        "settings-about-source",
        "Source code",
        env!("CARGO_PKG_REPOSITORY"),
    ),
    (
        "settings-about-license",
        "License",
        concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/main/LICENSE"),
    ),
    (
        "settings-about-notices",
        "Third-party notices",
        concat!(
            env!("CARGO_PKG_REPOSITORY"),
            "/blob/main/THIRD_PARTY_NOTICES.md"
        ),
    ),
    (
        "settings-about-report",
        "Report a problem",
        concat!(env!("CARGO_PKG_REPOSITORY"), "/issues/new"),
    ),
];

static APP_ICON: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../../../../assets/icons/termoth-128.png").to_vec(),
    ))
});

/// What About says about the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonReport {
    pub version: String,
    pub note: &'static str,
    /// The daemon is not known to be the app's version.
    pub differs: bool,
}

/// Reads the daemon's version from what the connection already told the app.
#[must_use]
pub fn daemon_report(
    state: &DaemonConnectionState,
    embedded: bool,
    build: &DaemonBuild,
) -> DaemonReport {
    let report = |version: &str, note, differs| DaemonReport {
        version: version.to_owned(),
        note,
        differs,
    };
    if !matches!(state, DaemonConnectionState::Connected) {
        return report(
            "not connected",
            "Shown once the daemon is connected.",
            false,
        );
    }
    match build {
        DaemonBuild::Current if embedded => report(APP_VERSION, "Runs inside the app.", false),
        DaemonBuild::Current => report(APP_VERSION, "Same version number as the app.", false),
        DaemonBuild::Unknown => report("unknown", DAEMON_VERSION_UNKNOWN, true),
        DaemonBuild::Older(version) => report(
            plain_version(version),
            "Different versions: the daemon is older than the app.",
            true,
        ),
        DaemonBuild::Newer(version) => report(
            plain_version(version),
            "Different versions: the daemon is newer than the app.",
            true,
        ),
    }
}

/// The daemon's own text, kept only when it cannot carry a path or a name with separators.
fn plain_version(version: &str) -> &str {
    let plain = version.len() <= 32
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'));
    if plain { version } else { "unknown" }
}

fn build_label() -> String {
    match BUILD_COMMIT {
        Some(commit) => format!("{APP_VERSION} ({commit})"),
        None => APP_VERSION.to_owned(),
    }
}

/// The text of `Copy details`, safe to paste into a public report.
#[must_use]
pub fn copy_details(daemon: &DaemonReport) -> String {
    format!(
        "Termoth {}\nDaemon: {}\nOS: {}\nArchitecture: {}",
        build_label(),
        daemon.version,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

/// One entry of the notices file.
struct Credit<'a> {
    name: String,
    /// Without the notes after it.
    license: &'a str,
    /// What the project carries under other licenses.
    also: Option<&'a str>,
}

fn third_party(notices: &str) -> Vec<Credit<'_>> {
    let mut name = None;
    let mut entries: Vec<Credit<'_>> = Vec::new();
    for line in notices.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            name = Some(heading.replace('`', ""));
        } else if let Some(license) = line.strip_prefix("- **License:** ")
            && let Some(name) = name.take()
        {
            let license = license.split(" — ").next().unwrap_or(license);
            entries.push(Credit {
                name,
                license,
                also: None,
            });
        } else if let Some(also) = line.strip_prefix("- **Also includes:** ")
            && let Some(entry) = entries.last_mut()
        {
            entry.also = Some(also);
        }
    }
    entries
}

pub(crate) fn render_about_tab(
    theme: &TermothTheme,
    model: &SettingsSheetModel,
    actions: &SettingsSheetActions,
) -> AnyElement {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let daemon = daemon_report(
        &model.daemon_state,
        model.daemon_embedded,
        &model.daemon_build,
    );

    let identity = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .child(img(Arc::clone(&APP_ICON)).size(px(48.0)).flex_shrink_0())
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .font(ui_semibold_font(theme).0)
                        .text_size(px(16.0))
                        .line_height(px(22.0))
                        .text_color(theme.colors.papel)
                        .child("Termoth"),
                )
                .child(
                    div()
                        .font(body_font)
                        .text_size(body_size)
                        .line_height(body_lh)
                        .text_color(theme.colors.apagado)
                        .child(TAGLINE),
                ),
        );

    let on_copy = Rc::clone(&actions.on_copy_details);
    let copy = copy_button(
        theme,
        "settings-about-copy",
        model.details_copied,
        "Copy details",
    )
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        on_copy(window, cx);
    });
    let note_color = if daemon.differs {
        theme.colors.cursor
    } else {
        theme.colors.apagado
    };
    let update_color = if model.update_found {
        theme.colors.luz
    } else {
        theme.colors.apagado
    };
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let on_check = Rc::clone(&actions.on_check_updates);
    let link_hover = theme.colors.luz;
    let mut check_now = div()
        .id("settings-about-check-updates")
        .font(cap_font)
        .text_size(cap_size)
        .line_height(cap_lh)
        .child("Check now");
    check_now = if model.update_checking {
        check_now.text_color(theme.colors.apagado)
    } else {
        check_now
            .text_color(theme.colors.asa)
            .cursor_pointer()
            .hover(move |s| s.text_color(link_hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_check(window, cx);
            })
    };
    let build = settings_section(
        theme,
        "THIS BUILD",
        vec![
            settings_row(
                theme,
                "Version",
                Some((model.update_line.clone(), update_color)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(2.0))
                    .child(settings_value(theme, None, build_label().into()))
                    .child(check_now),
            ),
            settings_row(theme, "Daemon", Some((daemon.note.into(), note_color)))
                .child(settings_value(theme, None, daemon.version.into())),
            settings_row(
                theme,
                "Details for a report",
                Some((
                    "Versions, operating system and architecture only.".into(),
                    theme.colors.apagado,
                )),
            )
            .child(copy),
        ],
    );

    let mut credits = vec![
        settings_row(theme, "Made by", None).child(settings_value(theme, None, "MussiTech".into())),
        settings_row(theme, "License", None).child(settings_value(
            theme,
            None,
            env!("CARGO_PKG_LICENSE").into(),
        )),
    ];
    credits.extend(third_party(THIRD_PARTY_NOTICES).into_iter().map(|credit| {
        let also = credit.also.map(|also| {
            (
                SharedString::from(format!("Also includes {also}")),
                theme.colors.apagado,
            )
        });
        settings_row(theme, credit.name, also).child(settings_value(
            theme,
            None,
            SharedString::from(credit.license.to_owned()),
        ))
    }));

    let links = LINKS
        .into_iter()
        .map(|(id, title, url)| {
            let on_open = Rc::clone(&actions.on_open_link);
            let shown = url.trim_start_matches("https://");
            settings_row(theme, title, Some((shown.into(), theme.colors.apagado))).child(
                row_button(theme, id, "Open", false)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_open(url, window, cx);
                    }),
            )
        })
        .collect();

    div()
        .id("settings-about-body")
        .track_scroll(&model.scroll)
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .p(theme.geometry.spacing_md)
        .flex()
        .flex_col()
        .gap(theme.geometry.spacing_md)
        .child(identity)
        .child(build)
        .child(settings_section(theme, "CREDITS", credits))
        .child(settings_section(theme, "LINKS", links))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn about_drops_no_credit_and_copies_no_path() {
        let headings = THIRD_PARTY_NOTICES
            .lines()
            .filter(|line| line.starts_with("## "))
            .count();
        assert_eq!(third_party(THIRD_PARTY_NOTICES).len(), headings);

        let build = DaemonBuild::Older("0.0.1-/srv/builder".to_owned());
        let details = copy_details(&daemon_report(
            &DaemonConnectionState::Connected,
            false,
            &build,
        ));
        assert!(details.contains("Daemon: unknown\n"));
        assert!(!details.contains("builder"));
    }
}
