use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Bounds, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, SharedString, StatefulInteractiveElement, Styled, deferred, div,
    ease_out_quint, point, px, size,
};
use termoth_ui::{MAX_PASTE_BYTES, TermothTheme};

use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, UiAction, bounded_utf8_prefix, chrome_hairline,
    is_disallowed_ui_char, mono_metric_font, overlay_hairline, ui_body_font,
};

/// Wide enough for `10,000 of 10,000+`.
const COUNTER_WIDTH: f32 = 124.0;
/// Wide enough for `9.9k/10k+`.
const SHORT_COUNTER_WIDTH: f32 = 72.0;
const FIELD_MIN_WIDTH: f32 = 80.0;
const FIELD_MAX_WIDTH: f32 = 184.0;
const CASE_WIDTH: f32 = 26.0;
const BUTTON_WIDTH: f32 = 24.0;
const GAP: f32 = 4.0;
const PADDING: f32 = 5.0;
const BORDER: f32 = 1.0;
const FIELD_HEIGHT: f32 = 26.0;
/// Gap between the bar and the top or bottom of its pane.
const EDGE: f32 = 10.0;
/// The height of the pane's `Jump to bottom`, which sits `EDGE` above the bottom, and a gap. The
/// bar leaves it free in a pane that can show it, scrolled back or not, so that it does not
/// move when it does.
const JUMP_ROOM: f32 = 25.0 + GAP;
/// The least field the long placeholders fit in.
const LONG_PLACEHOLDER_WIDTH: f32 = 130.0;

/// One line: the field, the counter, `Aa`, two arrows and close, with five gaps.
const fn line_width(field: f32, counter: f32) -> f32 {
    field + counter + CASE_WIDTH + 3.0 * BUTTON_WIDTH + 5.0 * GAP + 2.0 * (PADDING + BORDER)
}
/// The second of two lines: the counter, `Aa` and the arrows, with three gaps.
const STACKED_MIN_WIDTH: f32 =
    SHORT_COUNTER_WIDTH + CASE_WIDTH + 2.0 * BUTTON_WIDTH + 3.0 * GAP + 2.0 * (PADDING + BORDER);

/// Maximum number of characters allowed in the terminal find query input.
pub const MAX_QUERY_CHARS: usize = DEFAULT_MAX_DISPLAY_CHARS;

/// What the find bar knows about the current query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FindStatus {
    /// Nothing to search for, or nothing known about it.
    #[default]
    Idle,
    /// No answer yet; `slow` once it is worth saying so.
    Searching {
        slow: bool,
    },
    /// In the whole history. `index` counts from 1, the oldest; 0 when there is no match.
    History {
        index: u32,
        total: u32,
        more: bool,
    },
    /// In the visible rows only, for a daemon too old to search the history.
    Screen {
        index: usize,
        total: usize,
    },
    Disconnected,
    Failed,
    /// Not answered: another window searches the pane now, or the daemon let go of the search.
    Stopped,
}

/// Interactive state for the floating terminal find bar.
///
/// The highlights are owned by each pane's `termoth_ui::TerminalCanvas` (`ViewportSearch`). The
/// query is private: `Debug` does not show it.
#[derive(Clone, Default)]
pub struct FindState {
    pub open: bool,
    pub open_generation: u64,
    pub query: String,
    pub case_sensitive: bool,
    pub status: FindStatus,
    /// The daemon searches the visible rows only.
    pub screen_only: bool,
    /// Where the bar was last drawn.
    pub position: FindPosition,
}

/// Which end of its pane the bar is at. It changes as the bar is drawn, so it is held in cells.
#[derive(Debug, Clone, Default)]
pub struct FindPosition {
    spot: Cell<Spot>,
    drawn: Cell<Option<FindPlace>>,
    area: Cell<Option<Bounds<Pixels>>>,
    pointer_over: Rc<Cell<bool>>,
}

impl FindPosition {
    /// Back to the top of a pane, with no pointer over the bar: one that goes away under the
    /// pointer does not say that it left.
    pub fn reset(&self) {
        self.spot.set(Spot::Top);
        self.drawn.set(None);
        self.area.set(None);
        self.pointer_over.set(false);
    }

    /// The rectangle the bar was last drawn in, from its pane's corner.
    #[must_use]
    pub fn drawn_area(&self) -> Option<Bounds<Pixels>> {
        self.area.get()
    }

    /// Whether a selected match now at `chosen`, in a pane `height` high, moves the bar from
    /// where it was drawn.
    #[must_use]
    pub fn moves_for(&self, chosen: Option<Bounds<Pixels>>, height: f32) -> bool {
        self.drawn.get().is_some_and(|drawn| {
            let place = FindPlace {
                chosen,
                height,
                ..drawn
            };
            self.spot_for(&place) != self.spot.get()
        })
    }

    fn spot_for(&self, place: &FindPlace) -> Spot {
        let hold = place.hold || (self.pointer_over.get() && !self.pane_changed(place));
        let spot = match self.spot.get() {
            // It was measured from a match in the pane as it was then.
            Spot::Outside(_) if self.pane_changed(place) => Spot::Top,
            spot => spot,
        };
        next_spot(spot, hold, place, &Fit::new(place))
    }

    /// Whether the pane has another size or place than where the bar was last drawn.
    fn pane_changed(&self, place: &FindPlace) -> bool {
        self.drawn
            .get()
            .is_some_and(|drawn| drawn.pane() != place.pane())
    }

    /// The bar's rectangle in `place`, which is remembered.
    fn draw(&self, place: &FindPlace) -> Fit {
        let spot = self.spot_for(place);
        // The bar may have left the pointer, or become another element that is never told so.
        if self.pane_changed(place) {
            self.pointer_over.set(false);
        }
        self.spot.set(spot);
        self.drawn.set(Some(*place));
        let mut at = Fit::new(place);
        at.y = spot.top(place, at.height);
        self.area.set(Some(Bounds::new(
            point(px(at.x), px(at.y)),
            size(px(at.width), px(at.height)),
        )));
        at
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Spot {
    #[default]
    Top,
    Bottom,
    /// Just past the match, outside a pane too short for both.
    Outside(f32),
}

impl Spot {
    /// The bar's top, from the pane's.
    fn top(self, place: &FindPlace, height: f32) -> f32 {
        let jump = if place.can_jump { JUMP_ROOM } else { 0.0 };
        match self {
            Self::Top => EDGE,
            Self::Bottom => place.height - EDGE - jump - height,
            Self::Outside(y) => y,
        }
    }
}

/// The bar stays where it is unless it hides the selected match there, or `hold` keeps it still:
/// what is typed is not answered yet, or the pointer is on it and the next click must land on it.
fn next_spot(spot: Spot, hold: bool, place: &FindPlace, at: &Fit) -> Spot {
    let Some(hit) = place.chosen.filter(|_| !hold) else {
        return spot;
    };
    let (hit_left, hit_top) = (hit.origin.x.as_f32(), hit.origin.y.as_f32());
    let hit_right = hit_left + hit.size.width.as_f32();
    let hit_bottom = hit_top + hit.size.height.as_f32();
    let hides = |y: f32| {
        hit_left < at.x + at.width && hit_right > at.x && hit_top < y + at.height && hit_bottom > y
    };
    let stays = !matches!(spot, Spot::Outside(_)) && !hides(spot.top(place, at.height));
    let low = Spot::Bottom.top(place, at.height);
    if stays {
        spot
    } else if !hides(EDGE) {
        Spot::Top
    } else if low >= hit_bottom {
        Spot::Bottom
    } else if place.at_bottom {
        // On the side that is in the window.
        Spot::Outside(hit_top - at.height - GAP)
    } else {
        Spot::Outside(hit_bottom + GAP)
    }
}

impl std::fmt::Debug for FindState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FindState")
            .field("open", &self.open)
            .field("query_len", &self.query.len())
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl FindState {
    /// Opens the find bar while preserving the last query for fast re-open.
    pub fn open(&mut self) {
        if !self.open {
            self.open_generation = self.open_generation.wrapping_add(1);
            self.position.reset();
        }
        self.open = true;
    }

    /// Closes the find bar and forgets the counts while preserving the query.
    pub fn close(&mut self) {
        self.open = false;
        self.status = FindStatus::Idle;
    }

    /// Appends filtered text (capped at [`MAX_QUERY_CHARS`]) to the query.
    ///
    /// Returns `true` when at least one character was appended.
    pub fn push_str(&mut self, text: &str) -> bool {
        let bounded = bounded_utf8_prefix(text, MAX_PASTE_BYTES);
        let mut current_chars = self.query.chars().count();
        let mut appended = false;
        for ch in bounded.chars() {
            if current_chars >= MAX_QUERY_CHARS {
                break;
            }
            if is_disallowed_ui_char(ch) {
                continue;
            }
            self.query.push(ch);
            current_chars += 1;
            appended = true;
        }
        appended
    }

    /// Deletes the trailing character from the query.
    ///
    /// Returns `true` when a character was removed.
    pub fn pop_char(&mut self) -> bool {
        self.query.pop().is_some()
    }

    /// Toggles case sensitivity.
    pub fn toggle_case_sensitive(&mut self) {
        self.case_sensitive = !self.case_sensitive;
    }

    /// Takes `(active_1_based, total_matches)` of the visible rows from
    /// `TerminalCanvas::search_match_summary`.
    pub fn show_screen_summary(&mut self, (index, total): (usize, usize)) {
        self.status = if self.query.is_empty() {
            FindStatus::Idle
        } else {
            FindStatus::Screen { index, total }
        };
    }

    /// The text of the counter, `short` in a narrow pane.
    #[must_use]
    pub fn counter_label(&self, short: bool) -> SharedString {
        let pick = |long: &'static str, brief: &'static str| {
            SharedString::from(if short { brief } else { long })
        };
        match self.status {
            FindStatus::Idle | FindStatus::Searching { slow: false } => SharedString::default(),
            FindStatus::Searching { slow: true } => "…".into(),
            // Output kept part of the history from being read: the next step reads on.
            FindStatus::History {
                total: 0,
                more: true,
                ..
            } => "None yet".into(),
            FindStatus::History { total: 0, .. } => pick("No results", "None"),
            // Counted, and none selected yet: the next step reads on.
            FindStatus::History {
                index: 0, total, ..
            } => {
                if short {
                    format!("{}+", compact(total)).into()
                } else {
                    format!("{}+ found", grouped(total)).into()
                }
            }
            FindStatus::History { index, total, more } => {
                let more = if more { "+" } else { "" };
                if short {
                    format!("{}/{}{more}", compact(index), compact(total)).into()
                } else {
                    format!("{} of {}{more}", grouped(index), grouped(total)).into()
                }
            }
            FindStatus::Screen { total: 0, .. } => pick("None on screen", "None"),
            FindStatus::Screen { index, total } => {
                let count = |n| compact(u32::try_from(n).unwrap_or(u32::MAX));
                let place = if short { "" } else { " on screen" };
                format!("{}/{}{place}", count(index), count(total)).into()
            }
            FindStatus::Disconnected => pick("Disconnected", "Offline"),
            FindStatus::Failed => pick("Search failed", "Failed"),
            FindStatus::Stopped => pick("Search stopped", "Stopped"),
        }
    }

    fn found_nothing(&self) -> bool {
        matches!(
            self.status,
            FindStatus::History {
                total: 0,
                more: false,
                ..
            } | FindStatus::Screen { total: 0, .. }
                | FindStatus::Failed
        )
    }
}

/// `12345` as `12,345`.
fn grouped(count: u32) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `1234` as `1.2k` and `12345` as `12k`.
fn compact(count: u32) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..10_000 => format!("{}.{}k", count / 1_000, count % 1_000 / 100),
        _ => format!("{}k", count / 1_000),
    }
}

/// Where the bar's pane is, and what the bar must leave in sight.
#[derive(Debug, Clone, Copy)]
pub struct FindPlace {
    /// From the left of the workspace.
    pub left: f32,
    pub width: f32,
    pub height: f32,
    /// The pane reaches the bottom of the workspace.
    pub at_bottom: bool,
    /// The pane can show `Jump to bottom`: it has one, not on the alternate screen.
    pub can_jump: bool,
    /// The selected match, from the pane's corner.
    pub chosen: Option<Bounds<Pixels>>,
    /// Draw over the neighbouring panes; not while a menu or modal is open, which stays on top.
    pub over_neighbours: bool,
    /// What is typed is not answered yet, so the bar stays where it is.
    pub hold: bool,
}

impl FindPlace {
    /// The pane's size and place.
    fn pane(&self) -> (f32, f32, f32, bool) {
        (self.left, self.width, self.height, self.at_bottom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Shape {
    /// One line.
    Full,
    /// One line, with the short counter.
    Short,
    /// The field and close over the rest.
    Stacked,
}

/// The bar's rectangle, from the pane's corner.
#[derive(Debug, Clone, Copy)]
struct Fit {
    shape: Shape,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Fit {
    /// The width the query field gets.
    fn field_width(&self) -> f32 {
        match self.shape {
            Shape::Full => self.width - line_width(0.0, COUNTER_WIDTH),
            Shape::Short => self.width - line_width(0.0, SHORT_COUNTER_WIDTH),
            Shape::Stacked => self.width - BUTTON_WIDTH - GAP - 2.0 * (PADDING + BORDER),
        }
    }

    /// The shape and the place across the pane, at its top.
    fn new(place: &FindPlace) -> Self {
        let pane = place.width;
        let (shape, right, width) = if pane >= line_width(FIELD_MIN_WIDTH, COUNTER_WIDTH) + 26.0 {
            let max = line_width(FIELD_MAX_WIDTH, COUNTER_WIDTH);
            (Shape::Full, 18.0, (pane - 26.0).min(max))
        } else if pane >= line_width(FIELD_MIN_WIDTH, SHORT_COUNTER_WIDTH) + 8.0 {
            let max = line_width(FIELD_MAX_WIDTH, SHORT_COUNTER_WIDTH);
            (Shape::Short, 4.0, (pane - 8.0).min(max))
        } else {
            (Shape::Stacked, 4.0, (pane - 8.0).max(STACKED_MIN_WIDTH))
        };
        let mut height = FIELD_HEIGHT + 2.0 * (PADDING + BORDER);
        if shape == Shape::Stacked {
            height += GAP + BUTTON_WIDTH;
        }
        // A pane narrower than the bar: it goes over the neighbour, never out of the workspace.
        let x = (pane - right - width).max(-place.left);
        Self {
            shape,
            x,
            y: EDGE,
            width,
            height,
        }
    }
}

/// Callbacks wired from the floating find bar into `WorkspaceView`.
pub struct FindBarActions {
    pub on_focus: UiAction,
    pub on_toggle_case: UiAction,
    pub on_prev: UiAction,
    pub on_next: UiAction,
    pub on_close: UiAction,
}

impl std::fmt::Debug for FindBarActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FindBarActions").finish_non_exhaustive()
    }
}

/// The app's single-line filter field; the caller sets its width.
pub(crate) fn render_query_box(
    theme: &TermothTheme,
    query: &str,
    placeholder: &'static str,
    focused: bool,
) -> Div {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let field = div()
        .h(px(FIELD_HEIGHT))
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .rounded(px(5.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(if focused {
            theme.colors.asa
        } else {
            chrome_hairline(theme)
        })
        .font(body_font)
        .text_size(body_size)
        .line_height(body_lh);
    if query.is_empty() {
        return field.text_color(theme.colors.apagado).child(placeholder);
    }
    let mut text = div().flex_1().min_w(px(0.0)).truncate();
    // While typing, a long text keeps its end in sight.
    if focused {
        text = text.text_ellipsis_start();
    }
    let field = field
        .text_color(theme.colors.papel)
        .child(text.child(SharedString::from(query.to_owned())));
    if !focused {
        return field;
    }
    field.child(
        div()
            .w(px(1.5))
            .h(px(14.0))
            .flex_shrink_0()
            .bg(theme.colors.cursor),
    )
}

/// Renders the strictly **100% opaque** (`#26282a` + top-rim specular + `chrome_shadows()`,
/// ZERO backdrop blur) floating terminal search bar, at the top right of its pane.
#[must_use]
pub fn render_find_bar(
    theme: &TermothTheme,
    state: &FindState,
    actions: &FindBarActions,
    place: &FindPlace,
) -> AnyElement {
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);
    let at = state.position.draw(place);
    let pointer_over = Rc::clone(&state.position.pointer_over);

    let on_focus = Rc::clone(&actions.on_focus);
    let on_case = Rc::clone(&actions.on_toggle_case);
    let on_prev = Rc::clone(&actions.on_prev);
    let on_next = Rc::clone(&actions.on_next);
    let on_close = Rc::clone(&actions.on_close);

    let hover_bg = theme.colors.papel.alpha(0.10);
    let hover_fg = theme.colors.papel;

    // A narrow field gets words that are not cut.
    let long = at.field_width() >= LONG_PLACEHOLDER_WIDTH;
    let placeholder = match (state.screen_only, long) {
        (true, true) => "Find on screen…",
        (true, false) => "On screen",
        (false, true) => "Find in terminal…",
        (false, false) => "Find…",
    };
    let query_box = render_query_box(theme, &state.query, placeholder, true)
        .flex_1()
        .min_w(px(0.0));

    let mut case_btn = div()
        .id("find-bar-toggle-case")
        .w(px(CASE_WIDTH))
        .h(px(BUTTON_WIDTH))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .font(metric_font.clone())
        .text_size(px(11.0))
        .cursor_pointer()
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_case(window, cx);
        })
        .child("Aa");

    if state.case_sensitive {
        case_btn = case_btn
            .bg(theme.colors.dobra)
            .text_color(theme.colors.papel);
    } else {
        case_btn = case_btn
            .text_color(theme.colors.apagado)
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg));
    }

    let icon_btn = |id: &'static str, symbol: &'static str, handler: UiAction| {
        div()
            .id(id)
            .w(px(BUTTON_WIDTH))
            .h(px(BUTTON_WIDTH))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.0))
            .text_size(px(12.0))
            .text_color(theme.colors.apagado)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                handler(window, cx);
            })
            .child(symbol)
    };

    // One width for every text of the counter, so that nothing moves as it changes.
    let counter = div()
        .flex_shrink_0()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .font(metric_font)
        .text_size(metric_size)
        .line_height(metric_lh)
        .text_color(if state.found_nothing() {
            theme.colors.erro
        } else {
            theme.colors.apagado
        })
        .child(state.counter_label(at.shape != Shape::Full));
    let counter = match at.shape {
        Shape::Full => counter.w(px(COUNTER_WIDTH)),
        Shape::Short => counter.w(px(SHORT_COUNTER_WIDTH)),
        Shape::Stacked => counter.flex_1(),
    };

    let line = || div().flex().flex_row().items_center().gap(px(GAP));
    let prev = icon_btn("find-bar-prev", "↑", on_prev);
    let next = icon_btn("find-bar-next", "↓", on_next);
    let close = icon_btn("find-bar-close", "×", on_close);
    let lines = if at.shape == Shape::Stacked {
        div()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .child(line().child(query_box).child(close))
            .child(
                line()
                    .child(counter)
                    .child(case_btn)
                    .child(prev)
                    .child(next),
            )
    } else {
        line()
            .child(query_box)
            .child(counter)
            .child(case_btn)
            .child(prev)
            .child(next)
            .child(close)
    };

    let bar = div()
        .id("termoth-find-bar")
        .w_full()
        .h(px(at.height))
        .p(px(PADDING))
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .rounded(px(10.0))
        .shadow(theme.overlay_shadows())
        // The pane under it, or a neighbour, takes no pointer through the bar.
        .occlude()
        // Drawn again once the pointer leaves, to move if it was kept from moving.
        .on_hover(move |over, window, _| {
            pointer_over.set(*over);
            window.refresh();
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_focus(window, cx);
        })
        .child(lines);

    let bar = if theme.source.reduced_motion {
        bar.into_any_element()
    } else {
        bar.with_animation(
            SharedString::from(format!("find-bar-enter-{}", state.open_generation)),
            Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
            |el, raw_t| {
                let t = if raw_t.is_finite() {
                    raw_t.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                el.mt(px(4.0 * (1.0 - t))).opacity(t)
            },
        )
        .into_any_element()
    };
    let placed = div()
        .absolute()
        .top(px(at.y))
        .left(px(at.x))
        .w(px(at.width))
        .child(bar);
    if place.over_neighbours {
        deferred(placed).into_any_element()
    } else {
        placed.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_state_caps_and_strips_disallowed_query_chars_and_keeps_them_out_of_debug() {
        let mut state = FindState::default();
        let hostile_query = format!("\u{202E}\u{200B}\x07{}", "x".repeat(MAX_QUERY_CHARS + 50));
        assert!(state.push_str(&hostile_query));
        assert_eq!(state.query.chars().count(), MAX_QUERY_CHARS);
        assert!(!state.query.chars().any(is_disallowed_ui_char));
        assert!(!format!("{state:?}").contains("xx"));
    }
}
