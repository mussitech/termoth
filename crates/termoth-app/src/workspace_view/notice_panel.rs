//! The view's side of [`crate::chrome::notice_panel`]. The panel is one of the context menu's
//! popovers, so `Escape`, a press outside and what closes overlays close it.

use std::rc::Rc;
use std::time::Instant;

use gpui::{AnyElement, Context, Pixels, Point, ScrollHandle, Size, WeakEntity, Window};
use termoth_ui::TermothTheme;

use super::WorkspaceView;
use crate::chrome::UiAction;
use crate::chrome::context_menu::ContextMenuKind;
use crate::chrome::footer::{DismissAction, Notice};
use crate::chrome::notice_panel::{NoticePanelModel, render_notice_panel};

impl WorkspaceView {
    pub(super) fn notices_open(&self) -> bool {
        self.win
            .context_menu
            .is_some_and(|menu| menu.kind == ContextMenuKind::Notices)
    }

    pub(super) fn open_notices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(first) = self.win.notices.list().into_iter().next() else {
            return;
        };
        // The `Enter` that opened it from the palette must not dismiss as it repeats.
        self.win.enter_repeat_guard.arm(Instant::now());
        self.win.confirmation_scroll = ScrollHandle::new();
        self.open_context_menu(ContextMenuKind::Notices, Point::default(), window, cx);
        self.win.notices.focused = Some(first);
    }

    pub(super) fn dismiss_notice(
        &mut self,
        notice: &Notice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.win.notices.dismiss(notice);
        self.close_empty_notices(window, cx);
        cx.notify();
    }

    /// The last one can also leave by itself, as once connected.
    pub(super) fn close_empty_notices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.notices_open() && self.win.notices.list().is_empty() {
            self.dismiss_context_menu(window, cx);
        }
    }

    /// The panel's own keys. `false` leaves the key to the context menu, which has `Escape`.
    pub(super) fn handle_notice_key(
        &mut self,
        key: &str,
        shift: bool,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.notices_open() {
            return false;
        }
        let list = self.win.notices.list();
        let at = self
            .win
            .notices
            .focused
            .as_ref()
            .and_then(|focused| list.iter().position(|notice| notice == focused));
        let last = list.len().saturating_sub(1);
        match key {
            "up" | "down" | "tab" => {
                let back = key == "up" || (key == "tab" && shift);
                let next = at.map_or(0, |at| {
                    if back {
                        at.saturating_sub(1)
                    } else {
                        (at + 1).min(last)
                    }
                });
                self.win.notices.focused = list.get(next).cloned();
                self.win.confirmation_scroll.scroll_to_item(next);
            }
            "enter" | "space" if !held => {
                let Some(at) = at else {
                    return true;
                };
                self.win.notices.dismiss(&list[at]);
                let left = self.win.notices.list();
                self.win.notices.focused = left.get(at.min(left.len().saturating_sub(1))).cloned();
                // X11 does not say that a key is held, and the repeat of the press that closed
                // the panel must not reach the terminal.
                if left.is_empty() || cx.compositor_name() == "X11" {
                    if key == "enter" {
                        self.win.enter_repeat_guard.arm(Instant::now());
                    } else {
                        self.win.enter_repeat_guard.arm_space(Instant::now());
                    }
                }
                self.close_empty_notices(window, cx);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn render_notices(
        &self,
        theme: &TermothTheme,
        viewport: Size<Pixels>,
        view: WeakEntity<Self>,
    ) -> Option<AnyElement> {
        if !self.notices_open() {
            return None;
        }
        let on_dismiss: DismissAction = {
            let view = view.clone();
            Rc::new(move |notice, window, cx| {
                let _ = view.update(cx, |this, cx| this.dismiss_notice(notice, window, cx));
            })
        };
        let on_close: UiAction = Rc::new(move |window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.dismiss_context_menu(window, cx);
                cx.notify();
            });
        });
        let notices = self.win.notices.list();
        let model = NoticePanelModel {
            notices: &notices,
            focused: self.win.notices.focused.as_ref(),
            viewport,
        };
        Some(render_notice_panel(
            theme,
            &model,
            &self.win.confirmation_scroll,
            &on_dismiss,
            &on_close,
        ))
    }
}
