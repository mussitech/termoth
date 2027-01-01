//! The shell and start folder rows of Settings' `TERMINAL`.

use std::rc::Rc;

use gpui::{
    Div, InteractiveElement, IntoElement, MouseButton, ParentElement, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, px,
};
use termoth_ui::TermothTheme;

use crate::chrome::segmented::{segment, segmented_track};
use crate::chrome::settings_sheet::settings_row;
use crate::chrome::terminal_font_rows::{LIST_CHROME, TerminalControl, focus_ring};
use crate::chrome::{UiCallback, caption_font, overlay_hairline, text_tooltip, ui_body_font};
use crate::new_terminals::{NewTerminalCommand, ShellChoice, ShellOption, StartFolder};

const SHELL_ROW_HEIGHT: f32 = 28.0;
const SHELL_ROWS_SHOWN: usize = 5;

#[derive(Debug, Clone)]
pub struct NewTerminalsModel {
    pub shells: Rc<[ShellOption]>,
    /// What `System default` runs, where it is known.
    pub system_shell: Option<SharedString>,
    /// The chosen shell's path, `None` for the system's.
    pub shell: Option<String>,
    /// The chosen shell, when it is not installed.
    pub missing: Option<SharedString>,
    pub folder: StartFolder,
    pub focus: Option<TerminalControl>,
    pub scroll: ScrollHandle,
    /// Measures where the whole `Shell` row is, to bring it into view.
    pub row: ScrollHandle,
}

fn shell_row(
    theme: &TermothTheme,
    index: usize,
    name: SharedString,
    path: Option<SharedString>,
    selected: bool,
    choice: ShellChoice,
    on_command: &UiCallback<NewTerminalCommand>,
) -> Stateful<Div> {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let hover_bg = theme.colors.papel.alpha(0.06);
    let on_command = Rc::clone(on_command);
    let mut row = div()
        .id(("settings-shell", index))
        .w_full()
        .h(px(SHELL_ROW_HEIGHT))
        .flex_shrink_0()
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_command(NewTerminalCommand::Shell(choice.clone()), window, cx);
        })
        .child(
            div()
                .flex_shrink_0()
                .max_w_full()
                .truncate()
                .font(body_font)
                .text_size(body_size)
                .line_height(body_lh)
                .text_color(theme.colors.papel)
                .child(name),
        );
    if let Some(path) = path {
        row = row.tooltip(text_tooltip(theme, vec![path.clone()])).child(
            div()
                .min_w(px(0.0))
                .truncate()
                .font(cap_font)
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.apagado)
                .child(path),
        );
    }
    if selected {
        row.bg(theme.colors.dobra.alpha(0.55))
    } else {
        row.hover(move |s| s.bg(hover_bg))
    }
}

fn shell_list(
    theme: &TermothTheme,
    model: &NewTerminalsModel,
    on_command: &UiCallback<NewTerminalCommand>,
) -> Div {
    let system: SharedString = match &model.system_shell {
        Some(name) => format!("System default ({name})").into(),
        None => "System default".into(),
    };
    let first = shell_row(
        theme,
        0,
        system,
        None,
        model.shell.is_none(),
        ShellChoice::System,
        on_command,
    );
    let listed = model.shells.iter().enumerate().map(|(index, shell)| {
        shell_row(
            theme,
            index + 1,
            shell.name.clone(),
            Some(shell.path.clone().into()),
            model.shell.as_ref() == Some(&shell.path),
            ShellChoice::Path(shell.path.clone()),
            on_command,
        )
    });
    let list = div()
        .id("settings-shells")
        .track_scroll(&model.scroll)
        .size_full()
        .overflow_y_scroll()
        .p(px(2.0))
        .flex()
        .flex_col()
        .child(first)
        .children(listed);
    let shown = (model.shells.len() + 1).min(SHELL_ROWS_SHOWN);

    // Keeps a wheel over a list that can scroll from also scrolling the sheet behind it.
    let scroll = model.scroll.clone();
    focus_ring(theme, model.focus == Some(TerminalControl::Shell))
        .w_full()
        .h(px(SHELL_ROW_HEIGHT * shown as f32 + LIST_CHROME))
        .bg(theme.colors.noite)
        .on_scroll(move |_, _, cx| {
            if scroll.max_offset().y > px(0.0) {
                cx.stop_propagation();
            }
        })
        .child(
            div()
                .size_full()
                .rounded(px(7.0))
                .border_1()
                .border_color(overlay_hairline(theme))
                .child(list.into_any_element()),
        )
}

pub(crate) fn new_terminal_rows(
    theme: &TermothTheme,
    model: &NewTerminalsModel,
    on_command: &UiCallback<NewTerminalCommand>,
) -> [Div; 2] {
    let (note, color): (SharedString, _) = match &model.missing {
        Some(missing) => (
            format!("{missing} is not installed. Using System default.").into(),
            theme.colors.cursor,
        ),
        None => (
            "For terminals opened from now on.".into(),
            theme.colors.apagado,
        ),
    };
    let shell = div()
        .id("settings-shell-row")
        .track_scroll(&model.row)
        .w_full()
        .flex()
        .flex_col()
        .child(settings_row(theme, "Shell", Some((note, color))))
        .child(
            div()
                .w_full()
                .px(px(10.0))
                .pb(px(10.0))
                .child(shell_list(theme, model, on_command)),
        );

    let track = StartFolder::ALL.into_iter().enumerate().fold(
        segmented_track(theme, model.focus == Some(TerminalControl::Folder)),
        |track, (index, folder)| {
            let on_command = Rc::clone(on_command);
            let id = SharedString::from(format!("settings-start-folder-{index}"));
            track.child(
                segment(theme, id, folder.label(), folder == model.folder)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_command(NewTerminalCommand::Folder(folder), window, cx);
                    }),
            )
        },
    );
    let folder = settings_row(
        theme,
        "New terminals start in",
        Some((
            "For new tabs and workspaces. A split keeps its folder.".into(),
            theme.colors.apagado,
        )),
    )
    .child(track);

    [div().w_full().child(shell), folder]
}
