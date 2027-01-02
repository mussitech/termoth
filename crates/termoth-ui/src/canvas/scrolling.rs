//! The canvas side of scrolling: requests to the daemon, the scroll bar, dragging past an edge
//! and the way back to the bottom.

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, DispatchPhase, Entity, Hitbox, HitboxBehavior,
    InteractiveElement, IntoElement, MouseButton, MouseMoveEvent, ParentElement, Pixels, Point,
    StatefulInteractiveElement, Styled, Task, Window, div, fill, point, px, size,
};
use termoth_protocol::ScrollTo;
use termoth_vt::ScrollPosition;

use super::{TerminalCanvas, TerminalCanvasEvent, TerminalGridPrepaintState, grid_origin};
use crate::fonts::ui_font;
use crate::scroll::{ScrollCommand, ScrollRequests, Thumb, WheelRows, thumb, thumb_request};
use crate::theme::TermothTheme;

/// A request with no frame after it, as one that moved nothing, stops holding the next.
const ANSWER_TIMEOUT: Duration = Duration::from_millis(100);
const AUTOSCROLL_STEP: Duration = Duration::from_millis(50);
const MAX_AUTOSCROLL_ROWS: i32 = 3;
const BAR_HOLD: Duration = Duration::from_millis(900);
const BAR_FADE: Duration = Duration::from_millis(180);
/// Width of the strip that takes the pointer. It stays inside the right padding, off the text.
const BAR_STRIP: f32 = 14.0;
const BAR_INSET: f32 = 4.0;

#[derive(Default)]
pub(super) struct Scrolling {
    pub(super) wheel: WheelRows,
    requests: ScrollRequests,
    answer_timeout: Option<Task<()>>,
    /// When the bar was last called for.
    shown_at: Option<Instant>,
    bar_hovered: bool,
    /// Where in the thumb it is held.
    bar_grip: Option<f32>,
    /// Where the pointer of a drag was last seen.
    pub(super) pointer: Point<Pixels>,
    /// Rows per step while a selection is dragged past an edge.
    edge: i32,
    autoscroll: Option<Task<()>>,
    new_output: bool,
}

impl TerminalCanvas {
    /// Moves the view by `rows`, negative up into the history.
    pub fn scroll_by(&mut self, rows: i32, cx: &mut Context<Self>) {
        self.request_scroll(ScrollTo::Rows(rows), cx);
    }

    /// Runs a keyboard scroll. `false` when this screen has no history to scroll, and the key is
    /// the program's.
    pub fn scroll_command(&mut self, command: ScrollCommand, cx: &mut Context<Self>) -> bool {
        if self.viewport.alt_screen() || self.viewport.scroll().is_none() {
            return false;
        }
        let rows = self.viewport.rows();
        self.request_scroll(command.request(rows), cx);
        true
    }

    pub(super) fn request_scroll(&mut self, to: ScrollTo, cx: &mut Context<Self>) {
        let Some(position) = self.history() else {
            return;
        };
        self.scrolling.shown_at = Some(Instant::now());
        if let Some(send) = self
            .scrolling
            .requests
            .push(to, position, self.viewport.rows())
        {
            self.send_scroll(send, cx);
        }
        cx.notify();
    }

    fn send_scroll(&mut self, to: ScrollTo, cx: &mut Context<Self>) {
        cx.emit(TerminalCanvasEvent::Scroll(to));
        self.scrolling.answer_timeout = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ANSWER_TIMEOUT).await;
            // A dropped canvas has nothing left to ask.
            let _ = this.update(cx, Self::scroll_answered);
        }));
    }

    fn scroll_answered(&mut self, cx: &mut Context<Self>) {
        let Some(position) = self.history() else {
            // No frame of this screen answers, and what was pending was for the other one.
            self.scrolling.requests = ScrollRequests::default();
            return;
        };
        if let Some(next) = self
            .scrolling
            .requests
            .answered(position, self.viewport.rows())
        {
            self.send_scroll(next, cx);
        }
    }

    /// The position, when there is a history to move over.
    fn history(&self) -> Option<ScrollPosition> {
        self.viewport
            .scroll()
            .filter(|_| !self.viewport.alt_screen())
    }

    /// For input sent to this pane from elsewhere, which returns it to the bottom too.
    pub fn forget_pending_scrolls(&mut self) {
        self.scrolling.requests.forget_pending();
    }

    pub(super) fn emit_input(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        self.forget_pending_scrolls();
        cx.emit(TerminalCanvasEvent::Input(bytes));
    }

    pub(super) fn after_scroll_update(
        &mut self,
        before: Option<ScrollPosition>,
        cols: u16,
        rows: u16,
        cx: &mut Context<Self>,
    ) {
        let now = self.viewport.scroll();
        let resized = self.viewport.cols() != cols || self.viewport.rows() != rows;
        if !self.viewport.scrolled_back() {
            self.scrolling.new_output = false;
        } else if !resized
            && let Some((before, now)) = before.zip(now)
            && before.offset_from_bottom > 0
            && now.total_rows > before.total_rows
        {
            self.scrolling.new_output = true;
        }

        let moved = before.map(|scroll| crate::scroll::first_row(scroll, rows))
            != now.map(|scroll| crate::scroll::first_row(scroll, self.viewport.rows()));
        if let Some(mut held) = self.selection.take() {
            if held.follow(self.screen(), moved) {
                self.selection = Some(held);
            } else {
                self.selection_dragging = false;
            }
        }

        if now != before && self.selection_dragging {
            self.drag_selection(self.scrolling.pointer);
        }
        // A scroll changes the offset and the first row. Output alone changes only one of them,
        // and must not release a request computed from a position that has not moved yet.
        let offset =
            |scroll: Option<ScrollPosition>| scroll.map(|scroll| scroll.offset_from_bottom);
        if self.history().is_none() || (moved && offset(before) != offset(now)) {
            self.scroll_answered(cx);
        }
    }

    /// Carries on a drag of the selection or of the scroll bar.
    pub(super) fn drag_to(
        &mut self,
        position: Point<Pixels>,
        pressed: Option<MouseButton>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.selection_dragging && self.scrolling.bar_grip.is_none() {
            return false;
        }
        if pressed != Some(MouseButton::Left) {
            self.end_drag(cx);
            return true;
        }
        self.scrolling.pointer = position;
        if self.scrolling.bar_grip.is_some() {
            self.drag_scroll_bar(position, cx);
            return true;
        }
        self.autoscroll_from(position, cx);
        self.drag_selection(position)
    }

    pub(super) fn end_drag(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.selection_dragging) && self.copy_on_select {
            self.copy_selection(cx);
        }
        if self.scrolling.bar_grip.take().is_some() {
            self.scrolling.shown_at = Some(Instant::now());
        }
        self.scrolling.edge = 0;
        self.scrolling.autoscroll = None;
    }

    fn autoscroll_from(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(bounds) = self.last_bounds else {
            return;
        };
        let line = self.last_cell_size.height.as_f32().max(1.0);
        let top = grid_origin(bounds).y.as_f32();
        let bottom = top + f32::from(self.viewport.rows()) * line;
        let y = position.y.as_f32();
        let rows_past = |past: f32| 1 + ((past / (line * 2.0)) as i32).min(MAX_AUTOSCROLL_ROWS - 1);
        self.scrolling.edge = if y < top {
            -rows_past(top - y)
        } else if y > bottom {
            rows_past(y - bottom)
        } else {
            0
        };
        if self.scrolling.edge == 0 {
            self.scrolling.autoscroll = None;
        } else if self.scrolling.autoscroll.is_none() && self.history().is_some() {
            self.scrolling.autoscroll = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(AUTOSCROLL_STEP).await;
                    let dragging = this.update(cx, |canvas, cx| {
                        // Steps are never summed: one longer than the screen would skip rows.
                        if !canvas.scrolling.requests.in_flight() {
                            canvas.scroll_by(canvas.scrolling.edge, cx);
                        }
                        canvas.selection_dragging
                    });
                    if !dragging.unwrap_or(false) {
                        break;
                    }
                }
            }));
        }
    }

    fn in_bar_strip(&self, position: Point<Pixels>) -> bool {
        self.last_bounds.is_some_and(|bounds| {
            bounds.contains(&position) && position.x >= bounds.right() - px(BAR_STRIP)
        })
    }

    fn bar(&self) -> Option<(Bounds<Pixels>, Thumb, ScrollPosition)> {
        let bounds = self.last_bounds?;
        let position = self.history()?;
        let track = Bounds::new(
            point(
                bounds.right() - px(BAR_STRIP),
                bounds.origin.y + px(BAR_INSET),
            ),
            size(
                px(BAR_STRIP),
                (bounds.size.height - px(BAR_INSET * 2.0)).max(px(0.0)),
            ),
        );
        let thumb = thumb(track.size.height.as_f32(), position, self.viewport.rows())?;
        Some((track, thumb, position))
    }

    pub(super) fn on_scroll_bar(&self, position: Point<Pixels>) -> bool {
        self.in_bar_strip(position) && self.bar().is_some()
    }

    /// Takes a press on the scroll bar: on the thumb to drag it, on the track to go there.
    pub(super) fn press_scroll_bar(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.in_bar_strip(position) {
            return false;
        }
        let Some((track, thumb, _)) = self.bar() else {
            return false;
        };
        let y = (position.y - track.origin.y).as_f32();
        let on_thumb = y >= thumb.top && y <= thumb.top + thumb.height;
        self.scrolling.bar_grip = Some(if on_thumb {
            y - thumb.top
        } else {
            thumb.height / 2.0
        });
        if !on_thumb {
            self.drag_scroll_bar(position, cx);
        }
        cx.notify();
        true
    }

    fn drag_scroll_bar(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let (Some(grip), Some((track, thumb, scroll))) = (self.scrolling.bar_grip, self.bar())
        else {
            return;
        };
        let top = (position.y - track.origin.y).as_f32() - grip;
        let to = thumb_request(
            top,
            track.size.height.as_f32(),
            thumb.height,
            scroll,
            self.viewport.rows(),
        );
        self.request_scroll(to, cx);
    }

    /// Returns `true` when the pointer came onto the bar or left it.
    pub(super) fn hover_scroll_bar(&mut self, position: Point<Pixels>) -> bool {
        let hovered = self.in_bar_strip(position);
        if hovered == self.scrolling.bar_hovered {
            return false;
        }
        self.scrolling.bar_hovered = hovered;
        if !hovered {
            self.scrolling.shown_at = Some(Instant::now());
        }
        true
    }

    /// The control shown while scrolled back.
    pub(super) fn jump_to_bottom(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.viewport.scrolled_back() || self.viewport.alt_screen() {
            return None;
        }
        let theme = cx
            .try_global::<TermothTheme>()
            .cloned()
            .unwrap_or_else(TermothTheme::dark);
        let caption = theme.source.typography.caption;
        let (text_size, line_height) = TermothTheme::type_style_metrics(caption);
        let label = if self.scrolling.new_output {
            "New output · Jump to bottom ↓"
        } else {
            "Jump to bottom ↓"
        };
        let hover = theme.colors.linha;
        Some(
            div()
                .id("terminal-jump-to-bottom")
                .absolute()
                .right(px(BAR_STRIP + 4.0))
                .bottom(px(10.0))
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(theme.colors.grafite)
                .border_1()
                .border_color(theme.colors.papel.alpha(0.10))
                .shadow(theme.overlay_shadows())
                .font(ui_font(
                    TermothTheme::resolve_font_weight(caption.weight),
                    caption.tabular_nums,
                ))
                .text_size(text_size)
                .line_height(line_height)
                .text_color(theme.colors.texto)
                .cursor_pointer()
                .block_mouse_except_scroll()
                .hover(move |style| style.bg(hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|canvas, _, _, cx| {
                    cx.stop_propagation();
                    canvas.request_scroll(ScrollTo::Bottom, cx);
                }))
                .child(label)
                .into_any_element(),
        )
    }
}

/// The strip over the scroll bar, which has its own pointer.
pub(super) fn bar_hitbox(
    canvas: &Entity<TerminalCanvas>,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &App,
) -> Option<Hitbox> {
    canvas
        .read(cx)
        .history()
        .filter(|scroll| scroll.total_rows > u32::from(canvas.read(cx).viewport.rows()))?;
    let strip = Bounds::new(
        point(bounds.right() - px(BAR_STRIP), bounds.origin.y),
        size(px(BAR_STRIP), bounds.size.height),
    );
    Some(window.insert_hitbox(strip, HitboxBehavior::Normal))
}

/// Paints the scroll bar, and follows a drag or a hover past the edges of the terminal.
pub(super) fn paint_scroll_bar(
    canvas: &Entity<TerminalCanvas>,
    bounds: Bounds<Pixels>,
    prepaint: &TerminalGridPrepaintState,
    over_canvas: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let state = canvas.read(cx);
    let dragging = state.selection_dragging || state.scrolling.bar_grip.is_some();
    let hovered = state.scrolling.bar_hovered;
    if dragging || hovered {
        let canvas = canvas.clone();
        let hitbox = prepaint.hitbox.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && !hitbox.is_hovered(window) {
                canvas.update(cx, |canvas, cx| {
                    let left = canvas.hover_scroll_bar(event.position);
                    if canvas.drag_to(event.position, event.pressed_button, cx) || left {
                        cx.notify();
                    }
                });
            }
        });
    }

    let state = canvas.read(cx);
    let Some((track, thumb, _)) = state.bar() else {
        return;
    };
    let theme = cx
        .try_global::<TermothTheme>()
        .cloned()
        .unwrap_or_else(TermothTheme::dark);
    let held = state.scrolling.bar_grip.is_some()
        || (over_canvas && state.in_bar_strip(window.mouse_position()));
    let age = state.scrolling.shown_at.map(|at| at.elapsed());
    let opacity = match age {
        _ if held => 1.0,
        Some(age) if age < BAR_HOLD => 1.0,
        Some(age) if age < BAR_HOLD + BAR_FADE && !theme.source.reduced_motion => {
            1.0 - (age - BAR_HOLD).as_secs_f32() / BAR_FADE.as_secs_f32()
        }
        _ => 0.0,
    };
    // Over the strip the pointer is an arrow, also before the bar has been drawn.
    if let Some(strip) = &prepaint.bar_hitbox {
        window.set_cursor_style(CursorStyle::Arrow, strip);
    }
    if opacity <= 0.0 {
        return;
    }
    let width = if held { 6.0 } else { 4.0 };
    let color = theme.colors.papel.alpha(if held { 0.5 } else { 0.28 });
    let rect = Bounds::new(
        point(
            bounds.right() - px(BAR_INSET + width),
            track.origin.y + px(thumb.top),
        ),
        size(px(width), px(thumb.height)),
    );
    window.paint_quad(fill(rect, color.opacity(opacity)).corner_radii(px(width / 2.0)));
    if !held {
        window.request_animation_frame();
    }
}
