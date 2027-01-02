use std::fmt;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Div, FontWeight, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Point, SharedString, Size, Stateful, StatefulInteractiveElement, Styled,
    Window, div, px,
};
use termoth_protocol::PaneId;
use termoth_theme::WorkspaceColor;
use termoth_ui::layout::{ProjectId, TabId};
use termoth_ui::{TermothTheme, mono_font};

use crate::chrome::resume_header::{ResumeActions, ResumeButton, ResumeHeader};
use crate::chrome::{
    RenameSurface, UiAction, UiCallback, UiCallback2, caption_font, chrome_hairline,
    overlay_hairline, ui_body_font, ui_label_font,
};

const MENU_WIDTH_PX: f32 = 224.0;
const MENU_EDGE_MARGIN_PX: f32 = 16.0;

/// Target entity for the floating opaque context menu popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuKind {
    Workspace {
        project_id: ProjectId,
        current_color: WorkspaceColor,
        collapsed: bool,
        active: bool,
    },
    Tab {
        project_id: ProjectId,
        tab_id: TabId,
        pinned: bool,
        surface: RenameSurface,
    },
    Pane {
        tab_id: TabId,
        pane_id: PaneId,
        zoomed: bool,
        can_zoom: bool,
        surface: RenameSurface,
    },
    /// A right click on the terminal itself.
    Terminal {
        tab_id: TabId,
        pane_id: PaneId,
        has_selection: bool,
    },
    /// The footer's notices whole, drawn by [`crate::chrome::notice_panel`].
    Notices,
}

/// Active floating context menu state anchored to window coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContextMenuState {
    pub kind: ContextMenuKind,
    pub position: Point<Pixels>,
}

/// Callbacks wired from floating context menus back into `WorkspaceView`.
pub struct ContextMenuActions {
    pub on_dismiss: UiAction,
    pub on_switch_workspace: UiCallback<ProjectId>,
    pub on_rename_workspace: UiCallback<ProjectId>,
    pub on_set_workspace_color: UiCallback2<ProjectId, WorkspaceColor>,
    pub on_new_tab_in_project: UiCallback<ProjectId>,
    pub on_toggle_collapse_workspace: UiCallback<ProjectId>,
    pub on_close_workspace: UiCallback<ProjectId>,
    pub on_rename_tab: UiCallback2<TabId, RenameSurface>,
    pub on_toggle_pin_tab: UiCallback<TabId>,
    pub on_split_tab_right: UiCallback2<ProjectId, TabId>,
    pub on_split_tab_down: UiCallback2<ProjectId, TabId>,
    pub on_close_tab: UiCallback<TabId>,
    pub on_rename_pane: UiCallback2<PaneId, RenameSurface>,
    pub on_split_pane_right: UiCallback<PaneId>,
    pub on_split_pane_down: UiCallback<PaneId>,
    pub on_toggle_zoom_pane: UiCallback2<TabId, PaneId>,
    pub on_close_pane: UiCallback<PaneId>,
    /// The buttons of the pane's session offer, which a narrow header drops.
    pub resume: ResumeActions,
    pub terminal: TerminalMenuActions,
}

/// What only the terminal's own menu does.
pub struct TerminalMenuActions {
    pub on_copy: UiAction,
    pub on_paste: UiAction,
    pub on_select_all: UiAction,
    pub on_clear: UiAction,
    pub on_search: UiAction,
}

impl fmt::Debug for TerminalMenuActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminalMenuActions")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ContextMenuActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextMenuActions").finish_non_exhaustive()
    }
}

/// Renders a strictly **100% opaque** (`grafite` `#26282a` + `linha` hairline + `overlay_shadows()`,
/// ZERO backdrop blur) floating context menu clamped within `viewport_size`.
#[must_use]
pub fn render_context_menu(
    theme: &TermothTheme,
    state: &ContextMenuState,
    viewport_size: Size<Pixels>,
    resume: Option<&ResumeHeader>,
    actions: &ContextMenuActions,
) -> AnyElement {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (label_font, _, label_lh) = ui_label_font(theme);

    let estimated_height = match state.kind {
        ContextMenuKind::Notices => 0.0,
        ContextMenuKind::Terminal { .. } => 278.0,
        ContextMenuKind::Workspace { .. } => 266.0,
        ContextMenuKind::Tab { .. } => 196.0,
        ContextMenuKind::Pane { .. } => {
            196.0
                + resume.map_or(0.0, |offer| {
                    // A divider, the dismiss row and the two others.
                    let rows = 1
                        + u8::from(offer.button != ResumeButton::None)
                        + u8::from(offer.resume_all);
                    11.0 + 30.0 * f32::from(rows)
                })
        }
    };
    let vw = f32::from(viewport_size.width);
    let vh = f32::from(viewport_size.height);
    let max_x = (vw - MENU_WIDTH_PX - MENU_EDGE_MARGIN_PX).max(MENU_EDGE_MARGIN_PX);
    let max_y = (vh - estimated_height - MENU_EDGE_MARGIN_PX).max(MENU_EDGE_MARGIN_PX);
    let left_px = f32::from(state.position.x).clamp(MENU_EDGE_MARGIN_PX, max_x);
    let top_px = f32::from(state.position.y).clamp(MENU_EDGE_MARGIN_PX, max_y);

    let hover_bg = theme.colors.papel.alpha(0.08);
    let danger_hover_bg = theme.colors.erro.alpha(0.18);

    let menu_item = |id: &'static str,
                     icon: &'static str,
                     label: &'static str,
                     danger: bool,
                     disabled: bool,
                     handler: Option<UiAction>| {
        let mut row = div()
            .id(id)
            .w_full()
            .h(px(28.0))
            .px(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .rounded(px(8.0))
            .font(body_font.clone())
            .text_size(body_size)
            .line_height(body_lh);

        if disabled {
            row = row.text_color(theme.colors.apagado.alpha(0.55));
        } else if danger {
            row = row
                .text_color(theme.colors.erro)
                .cursor_pointer()
                .hover(move |s| s.bg(danger_hover_bg));
        } else {
            let hover_fg = theme.colors.papel;
            row = row
                .text_color(theme.colors.texto)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg));
        }

        if let Some(cb) = handler
            && !disabled
        {
            row = row
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    cb(window, cx);
                });
        }

        row.child(
            div()
                .w(px(14.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .font(mono_font(FontWeight::MEDIUM))
                .text_size(px(11.0))
                .child(icon),
        )
        .child(div().flex_1().min_w(px(0.0)).truncate().child(label))
    };

    let divider = || {
        div()
            .w_full()
            .h(px(1.0))
            .my(px(4.0))
            .bg(chrome_hairline(theme))
    };

    let mut card = popover_card(theme, "termoth-context-menu-card")
        .left(px(left_px))
        .top(px(top_px))
        .w(px(MENU_WIDTH_PX));

    match state.kind {
        ContextMenuKind::Workspace {
            project_id,
            current_color,
            collapsed,
            active,
        } => {
            let on_switch = {
                let cb = Rc::clone(&actions.on_switch_workspace);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(project_id, window, cx);
                }) as UiAction
            };
            let on_rename = {
                let cb = Rc::clone(&actions.on_rename_workspace);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(project_id, window, cx);
                }) as UiAction
            };
            let on_new_tab = {
                let cb = Rc::clone(&actions.on_new_tab_in_project);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(project_id, window, cx);
                }) as UiAction
            };
            let on_toggle_collapse = {
                let cb = Rc::clone(&actions.on_toggle_collapse_workspace);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(project_id, window, cx);
                }) as UiAction
            };
            let on_close = {
                let cb = Rc::clone(&actions.on_close_workspace);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(project_id, window, cx);
                }) as UiAction
            };

            let mut swatch_row = div()
                .w_full()
                .px(px(6.0))
                .py(px(4.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(4.0));

            for color in WorkspaceColor::ALL {
                let card_colors = theme.workspace_card_colors(color);
                let is_selected = color == current_color;
                let on_color = Rc::clone(&actions.on_set_workspace_color);
                let hover_ring = theme.colors.papel;
                swatch_row = swatch_row.child(
                    div()
                        .id(SharedString::from(format!(
                            "ctx-ws-color-{}",
                            color.as_str()
                        )))
                        .w(px(20.0))
                        .h(px(20.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme.geometry.radius_pill)
                        .border_1()
                        .border_color(if is_selected {
                            theme.colors.papel
                        } else {
                            theme.colors.linha.alpha(0.6)
                        })
                        .bg(card_colors.card_bg)
                        .cursor_pointer()
                        .hover(move |s| s.border_color(hover_ring))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_color(project_id, color, window, cx);
                        })
                        .child(
                            div()
                                .w(px(12.0))
                                .h(px(12.0))
                                .rounded(theme.geometry.radius_pill)
                                .bg(card_colors.swatch),
                        ),
                );
            }

            let color_section = div()
                .w_full()
                .px(px(4.0))
                .pt(px(2.0))
                .pb(px(4.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .px(px(4.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font(cap_font)
                                .text_size(cap_size)
                                .line_height(cap_lh)
                                .text_color(theme.colors.apagado)
                                .child("WORKSPACE COLOR"),
                        )
                        .child(
                            div()
                                .font(label_font)
                                .text_size(px(11.0))
                                .line_height(label_lh)
                                .text_color(theme.colors.texto)
                                .child(current_color.label()),
                        ),
                )
                .child(swatch_row);

            card = card
                .child(menu_item(
                    "ctx-ws-switch",
                    "\u{f061}",
                    "Switch to Workspace",
                    false,
                    active,
                    Some(on_switch),
                ))
                .child(menu_item(
                    "ctx-ws-rename",
                    "\u{f040}",
                    "Rename Workspace",
                    false,
                    false,
                    Some(on_rename),
                ))
                .child(divider())
                .child(color_section)
                .child(divider())
                .child(menu_item(
                    "ctx-ws-new-tab",
                    "+",
                    "New Tab",
                    false,
                    false,
                    Some(on_new_tab),
                ))
                .child(menu_item(
                    "ctx-ws-collapse",
                    if collapsed { "\u{f054}" } else { "\u{f078}" },
                    if collapsed {
                        "Expand Workspace"
                    } else {
                        "Collapse Workspace"
                    },
                    false,
                    false,
                    Some(on_toggle_collapse),
                ))
                .child(divider())
                .child(menu_item(
                    "ctx-ws-close",
                    "×",
                    "Close Workspace",
                    true,
                    false,
                    Some(on_close),
                ));
        }
        ContextMenuKind::Tab {
            project_id,
            tab_id,
            pinned,
            surface,
        } => {
            let on_rename = {
                let cb = Rc::clone(&actions.on_rename_tab);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(tab_id, surface, window, cx);
                }) as UiAction
            };
            let on_pin = {
                let cb = Rc::clone(&actions.on_toggle_pin_tab);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(tab_id, window, cx);
                }) as UiAction
            };
            let on_split_r = {
                let cb = Rc::clone(&actions.on_split_tab_right);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(project_id, tab_id, window, cx);
                }) as UiAction
            };
            let on_split_d = {
                let cb = Rc::clone(&actions.on_split_tab_down);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(project_id, tab_id, window, cx);
                }) as UiAction
            };
            let on_close = {
                let cb = Rc::clone(&actions.on_close_tab);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(tab_id, window, cx);
                }) as UiAction
            };

            card = card
                .child(menu_item(
                    "ctx-tab-rename",
                    "\u{f040}",
                    "Rename",
                    false,
                    false,
                    Some(on_rename),
                ))
                .child(menu_item(
                    "ctx-tab-pin",
                    "\u{f435}",
                    if pinned { "Unpin Tab" } else { "Pin Tab" },
                    false,
                    false,
                    Some(on_pin),
                ))
                .child(divider())
                .child(menu_item(
                    "ctx-tab-split-right",
                    "\u{eb56}",
                    "Split Right",
                    false,
                    false,
                    Some(on_split_r),
                ))
                .child(menu_item(
                    "ctx-tab-split-down",
                    "\u{eb57}",
                    "Split Down",
                    false,
                    false,
                    Some(on_split_d),
                ))
                .child(divider())
                .child(menu_item(
                    "ctx-tab-close",
                    "×",
                    if pinned {
                        "Close (Unpin First)"
                    } else {
                        "Close"
                    },
                    true,
                    pinned,
                    if pinned { None } else { Some(on_close) },
                ));
        }
        ContextMenuKind::Pane {
            tab_id,
            pane_id,
            zoomed,
            can_zoom,
            surface,
        } => {
            let on_rename = {
                let cb = Rc::clone(&actions.on_rename_pane);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(pane_id, surface, window, cx);
                }) as UiAction
            };
            let on_split_r = {
                let cb = Rc::clone(&actions.on_split_pane_right);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(pane_id, window, cx);
                }) as UiAction
            };
            let on_split_d = {
                let cb = Rc::clone(&actions.on_split_pane_down);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(pane_id, window, cx);
                }) as UiAction
            };
            let on_zoom = {
                let cb = Rc::clone(&actions.on_toggle_zoom_pane);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(tab_id, pane_id, window, cx);
                }) as UiAction
            };
            let on_close = {
                let cb = Rc::clone(&actions.on_close_pane);
                Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    cb(pane_id, window, cx);
                }) as UiAction
            };

            card = card
                .child(menu_item(
                    "ctx-pane-rename",
                    "\u{f040}",
                    "Rename Pane",
                    false,
                    false,
                    Some(on_rename),
                ))
                .child(divider())
                .child(menu_item(
                    "ctx-pane-split-right",
                    "\u{eb56}",
                    "Split Right",
                    false,
                    false,
                    Some(on_split_r),
                ))
                .child(menu_item(
                    "ctx-pane-split-down",
                    "\u{eb57}",
                    "Split Down",
                    false,
                    false,
                    Some(on_split_d),
                ))
                .child(menu_item(
                    "ctx-pane-zoom",
                    if zoomed { "\u{f066}" } else { "\u{f065}" },
                    if zoomed { "Unzoom Pane" } else { "Zoom Pane" },
                    false,
                    !can_zoom && !zoomed,
                    Some(on_zoom),
                ))
                .child(divider());
            if let Some(offer) = resume {
                let bind = |action: &UiCallback<PaneId>| {
                    let cb = Rc::clone(action);
                    Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                        cb(pane_id, window, cx);
                    }) as UiAction
                };
                let first = match offer.button {
                    ResumeButton::None => None,
                    ResumeButton::GoThere => Some(("Go to Session", false)),
                    ResumeButton::Resume => Some(("Resume Session Here", false)),
                    ResumeButton::Resuming | ResumeButton::Offline => {
                        Some(("Resume Session Here", true))
                    }
                };
                if let Some((label, disabled)) = first {
                    card = card.child(menu_item(
                        "ctx-pane-resume",
                        "\u{f04b}",
                        label,
                        false,
                        disabled,
                        Some(bind(&actions.resume.on_resume)),
                    ));
                }
                if offer.resume_all {
                    card = card.child(menu_item(
                        "ctx-pane-resume-all",
                        "\u{f04e}",
                        "Resume All Sessions",
                        false,
                        false,
                        Some(bind(&actions.resume.on_resume_all)),
                    ));
                }
                card = card
                    .child(menu_item(
                        "ctx-pane-resume-dismiss",
                        "\u{f05e}",
                        "Dismiss Session Offer",
                        false,
                        false,
                        Some(bind(&actions.resume.on_dismiss)),
                    ))
                    .child(divider());
            }
            card = card.child(menu_item(
                "ctx-pane-close",
                "×",
                "Close Pane",
                true,
                false,
                Some(on_close),
            ));
        }
        ContextMenuKind::Terminal { .. } | ContextMenuKind::Notices => {}
    }

    if let ContextMenuKind::Terminal {
        pane_id,
        has_selection,
        ..
    } = state.kind
    {
        let on_pane = |action: &UiCallback<PaneId>| {
            let cb = Rc::clone(action);
            Rc::new(move |window: &mut gpui::Window, cx: &mut gpui::App| {
                cb(pane_id, window, cx);
            }) as UiAction
        };
        let terminal = &actions.terminal;
        let entry = |id, icon, label, action: &UiAction| {
            menu_item(id, icon, label, false, false, Some(Rc::clone(action)))
        };
        card = card
            .child(menu_item(
                "ctx-term-copy",
                "\u{f0c5}",
                "Copy",
                false,
                !has_selection,
                Some(Rc::clone(&terminal.on_copy)),
            ))
            .child(entry(
                "ctx-term-paste",
                "\u{f0ea}",
                "Paste",
                &terminal.on_paste,
            ))
            .child(entry(
                "ctx-term-select-all",
                "\u{f065}",
                "Select All",
                &terminal.on_select_all,
            ))
            .child(entry(
                "ctx-term-clear",
                "\u{f12d}",
                "Clear",
                &terminal.on_clear,
            ))
            .child(divider())
            .child(entry(
                "ctx-term-search",
                "\u{f002}",
                "Search",
                &terminal.on_search,
            ))
            .child(divider())
            .child(entry(
                "ctx-term-split-right",
                "\u{eb56}",
                "Split Right",
                &on_pane(&actions.on_split_pane_right),
            ))
            .child(entry(
                "ctx-term-split-down",
                "\u{eb57}",
                "Split Down",
                &on_pane(&actions.on_split_pane_down),
            ))
            .child(divider())
            .child(menu_item(
                "ctx-term-close",
                "×",
                "Close Pane",
                true,
                false,
                Some(on_pane(&actions.on_close_pane)),
            ));
    }

    popover_scrim(card, &actions.on_dismiss, false)
}

/// The card of a popover, to be placed in a [`popover_scrim`].
pub(crate) fn popover_card(theme: &TermothTheme, id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .p(px(6.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .rounded(theme.geometry.radius_overlay)
        .shadow(theme.overlay_shadows())
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
}

/// Covers the window under a popover, and closes it on a press outside the card. With
/// `first_press_only`, the later presses of a click sequence do not.
pub(crate) fn popover_scrim(
    card: Stateful<Div>,
    on_dismiss: &UiAction,
    first_press_only: bool,
) -> AnyElement {
    let dismiss = || {
        let on_dismiss = Rc::clone(on_dismiss);
        move |event: &MouseDownEvent, window: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            if !first_press_only || event.click_count < 2 {
                on_dismiss(window, cx);
            }
        }
    };
    div()
        .id("termoth-popover-scrim")
        .absolute()
        .occlude()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .on_mouse_down(MouseButton::Left, dismiss())
        .on_mouse_down(MouseButton::Right, dismiss())
        .child(card)
        .into_any_element()
}
