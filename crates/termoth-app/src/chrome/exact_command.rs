//! The exact-command block of an expanded approval card, shared by Pending Asks and Agent View.
//!
//! It grows with the command up to a limit, then scrolls. The lines above the command stay in place
//! and say how much of it is out of view; a command longer than the block repeats that status under
//! its rows. No tooltip, menu or copy reaches the text.

use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Div, Element, ElementId, Font, GlobalElementId,
    HighlightStyle, Hsla, InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels,
    ScrollHandle, SharedString, Style, Styled, StyledText, Window, div, point, px, relative, size,
    uniform_list,
};
use termoth_ui::TermothTheme;

use crate::chrome::{caption_font, chrome_hairline, mono_metric_font, without_ligatures};
use crate::exact_view::{
    DisplayRow, ExactContent, ExactLines, ExactSurface, OutOfView, Paging, SegmentKind, SpanKind,
    rows_on_screen,
};

const MIN_HEIGHT_PX: f32 = 132.0;
const MAX_HEIGHT_PX: f32 = 280.0;
/// Window height left to the rest of the card and the modal around it.
const HEIGHT_KEPT_FOR_CARD_PX: f32 = 300.0;
/// Below this the open card takes the room of what only repeats or explains.
const SHORT_WINDOW_PX: f32 = 560.0;
const STATUS_LINE_PX: f32 = 14.0;
const BORDER_PX: f32 = 1.0;
const PADDING_PX: f32 = 8.0;
/// Under the status lines.
const GAP_PX: f32 = 4.0;
/// Padding and border on both sides.
const SIDES_PX: f32 = 18.0;
const NUMBER_GUTTER_PX: f32 = 34.0;
const GUTTER_GAP_PX: f32 = 6.0;

/// Whether the command needs the room more than the rest of the card does.
#[must_use]
pub(crate) fn short_window(height: f32) -> bool {
    height < SHORT_WINDOW_PX
}

/// Draws `content` for the card open on `surface`, inside the scrolling `list`.
pub(crate) fn render_exact_command_block(
    theme: &TermothTheme,
    content: &ExactContent,
    surface: ExactSurface,
    id: SharedString,
    list: &ScrollHandle,
) -> AnyElement {
    let (font, font_size, line_height) = mono_metric_font(theme);
    // A ligature would draw `!=` and its like as signs that are not in the command.
    let font = without_ligatures(font);
    let style = BlockStyle {
        font,
        font_size,
        row_height: line_height,
        caption: caption_font(theme).0,
        text: theme.colors.texto,
        dim: theme.colors.apagado,
        warning: theme.colors.cursor,
        error: theme.colors.erro,
        tint: theme.colors.papel,
        ground: theme.colors.noite,
        hairline: chrome_hairline(theme),
    };
    ExactBlock {
        content: content.clone(),
        surface,
        id,
        list: list.clone(),
        style,
    }
    .into_any_element()
}

/// The block while there is no command to show.
fn placeholder(style: &BlockStyle, content: &ExactContent, height: f32) -> AnyElement {
    let (status, color, accent) = match content {
        ExactContent::Failed => (
            "Exact command request failed \u{b7} secrets are hidden in the text below",
            style.error,
            style.error.alpha(0.42),
        ),
        ExactContent::Unavailable => (
            "Exact command not available \u{b7} only the redacted text below is shown",
            style.warning,
            style.warning.alpha(0.42),
        ),
        ExactContent::Loading | ExactContent::Ready(_) => {
            ("Loading exact command…", style.dim, style.hairline)
        }
    };
    style
        .block(height, accent)
        .child(style.status(status.into(), color).truncate())
        .into_any_element()
}

#[derive(Clone)]
struct BlockStyle {
    font: Font,
    font_size: Pixels,
    row_height: Pixels,
    caption: Font,
    text: Hsla,
    dim: Hsla,
    warning: Hsla,
    error: Hsla,
    tint: Hsla,
    ground: Hsla,
    hairline: Hsla,
}

impl BlockStyle {
    fn block(&self, height: f32, border: Hsla) -> Div {
        div()
            .w_full()
            .h(px(height))
            .flex_shrink_0()
            .overflow_hidden()
            .p(px(PADDING_PX))
            .rounded(px(6.0))
            .bg(self.ground)
            .border_1()
            .border_color(border)
            .flex()
            .flex_col()
    }

    fn status(&self, text: SharedString, color: Hsla) -> Div {
        div()
            .w_full()
            .flex_shrink_0()
            .font(self.caption.clone())
            .text_size(px(CAPTION_PX))
            .line_height(px(STATUS_LINE_PX))
            .text_color(color)
            .child(text)
    }
}

/// The block of the open card. Its height and its rows depend on the width it is given and on the
/// list around it, so it is measured and built during layout.
struct ExactBlock {
    content: ExactContent,
    surface: ExactSurface,
    id: SharedString,
    list: ScrollHandle,
    style: BlockStyle,
}

/// Where a block was in its list the last time the list was adjusted to it.
#[derive(Clone, Copy)]
struct Seat {
    /// From the top of the list's content, which scrolling does not change.
    top: f32,
    height: f32,
    list_height: f32,
    /// As much of the block as fits was on screen in the last frame.
    seated: bool,
}

/// Scrolls the list to show the block whole when the card opens, and again when the block moves or
/// grows while it was shown. A person who scrolled away from it is left alone.
pub(crate) fn keep_in_view(
    id: &GlobalElementId,
    list: &ScrollHandle,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let view = list.bounds();
    let list_height = f32::from(view.size.height);
    if list_height <= 0.0 {
        return;
    }
    window.with_element_state(id, |last: Option<Seat>, window| {
        let offset = list.offset();
        let top = f32::from(bounds.origin.y - view.origin.y - offset.y);
        let height = f32::from(bounds.size.height);
        let moved = last.is_none_or(|last| {
            last.seated
                && ((last.top - top).abs() > 1.0
                    || (last.height - height).abs() > 1.0
                    || (last.list_height - list_height).abs() > 1.0)
        });
        let mut y = f32::from(offset.y);
        if moved {
            let shown_top = top + y;
            // A block taller than the list is shown from its top.
            let delta = if shown_top < 0.0 || height > list_height {
                -shown_top
            } else {
                (list_height - shown_top - height).min(0.0)
            };
            y = (y + delta).max(-f32::from(list.max_offset().y)).min(0.0);
            if (y - f32::from(offset.y)).abs() > 0.5 {
                list.set_offset(point(offset.x, px(y)));
                window.request_animation_frame();
            }
        }
        let on_screen = (top + y + height).min(list_height) - (top + y).max(0.0);
        let seated = on_screen >= height.min(list_height) - 1.0;
        let seat = match last {
            // Small changes add up against the same geometry until they are worth an adjustment.
            Some(last) if !moved && seated => Seat { seated, ..last },
            _ => Seat {
                top,
                height,
                list_height,
                seated,
            },
        };
        ((), seat)
    });
}

/// A length as layout draws it, on whole device pixels. Everything counted below is measured with
/// this, at the scale of the display the window is on now.
fn snapped(window: &Window, length: f32) -> f32 {
    f32::from(window.pixel_snap(px(length)))
}

/// The frame under the rows.
fn frame_bottom(window: &Window) -> f32 {
    snapped(window, BORDER_PX) + snapped(window, PADDING_PX)
}

/// The frame on both sides and the gap under the status lines.
fn frame_height(window: &Window) -> f32 {
    2.0 * frame_bottom(window) + snapped(window, GAP_PX)
}

/// The status repeated under the rows of a command longer than its block, with the gap over it.
fn footer_height(window: &Window) -> f32 {
    snapped(window, GAP_PX) + snapped(window, STATUS_LINE_PX)
}

const CAPTION_PX: f32 = 10.5;
const SECRETS_WARNING: &str = "NOT REDACTED, MAY SHOW SECRETS";

/// The header over the command: one line, or two where one would cut the warning.
fn header(lines: &ExactLines, style: &BlockStyle, width: Pixels, window: &Window) -> Vec<String> {
    let command = format!("EXACT COMMAND · {}", lines.lines_label());
    let one = format!("{SECRETS_WARNING} · {command}");
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(&style.font);
    let wide: f32 = one
        .chars()
        .map(|ch| f32::from(text_system.layout_width(font_id, px(CAPTION_PX), ch)))
        .sum();
    if wide <= f32::from(width) - SIDES_PX {
        vec![one]
    } else {
        vec![SECRETS_WARNING.to_owned(), command]
    }
}

/// The frame and the lines above the command.
fn chrome_height(lines: &ExactLines, style: &BlockStyle, width: Pixels, window: &Window) -> f32 {
    let notice = if lines.missing_notice().is_some() {
        snapped(window, 2.0 * STATUS_LINE_PX)
    } else {
        0.0
    };
    // A short window says what is out of view once, under the rows.
    let short = short_window(f32::from(window.viewport_size().height));
    let scroll_status = if short { 0.0 } else { 1.0 };
    let status_lines = header(lines, style, width, window).len() as f32 + scroll_status;
    frame_height(window) + notice + status_lines * snapped(window, STATUS_LINE_PX)
}

fn wrapped_rows(
    lines: &ExactLines,
    surface: ExactSurface,
    style: &BlockStyle,
    width: Pixels,
    window: &Window,
) -> Rc<Vec<DisplayRow>> {
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(&style.font);
    lines.rows(
        surface,
        f32::from(width) - SIDES_PX,
        NUMBER_GUTTER_PX + GUTTER_GAP_PX,
        |ch| f32::from(text_system.layout_width(font_id, style.font_size, ch)),
    )
}

fn block_height(
    content: &ExactContent,
    surface: ExactSurface,
    style: &BlockStyle,
    list: &ScrollHandle,
    width: Pixels,
    window: &Window,
) -> f32 {
    let row_height = f32::from(window.pixel_snap(style.row_height));
    let (wanted, least) = match content {
        ExactContent::Ready(lines) => {
            let rows = wrapped_rows(lines, surface, style, width, window);
            let chrome = chrome_height(lines, style, width, window);
            let footer = if rows.len() > 1 {
                footer_height(window)
            } else {
                0.0
            };
            (
                chrome + rows.len() as f32 * row_height,
                chrome + row_height + footer,
            )
        }
        // One line: a tall empty block would hide the redacted text, which is all there is.
        ExactContent::Unavailable | ExactContent::Failed => {
            return 2.0 * frame_bottom(window) + snapped(window, STATUS_LINE_PX);
        }
        ExactContent::Loading => {
            let status = snapped(window, STATUS_LINE_PX);
            (MIN_HEIGHT_PX, frame_height(window) + 2.0 * status)
        }
    };
    let most = (f32::from(window.viewport_size().height) - HEIGHT_KEPT_FOR_CARD_PX)
        .clamp(MIN_HEIGHT_PX, MAX_HEIGHT_PX);
    let height = wanted.clamp(MIN_HEIGHT_PX, most);
    // Zero until the list was drawn once.
    let list_height = f32::from(list.bounds().size.height);
    let short = short_window(f32::from(window.viewport_size().height));
    if short && list_height > 0.0 && matches!(content, ExactContent::Ready(_)) {
        // All of the list.
        return wanted.min(list_height).max(least);
    }
    if list_height > 0.0 && list_height < MIN_HEIGHT_PX {
        height.min(list_height.max(least))
    } else {
        height
    }
}

impl Element for ExactBlock {
    type RequestLayoutState = ();
    type PrepaintState = AnyElement;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone().into())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut layout = Style::default();
        layout.size.width = relative(1.0).into();
        layout.flex_shrink = 0.0;
        let (content, surface) = (self.content.clone(), self.surface);
        let (list, style) = (self.list.clone(), self.style.clone());
        let layout_id =
            window.request_measured_layout(layout, move |known, available, window, _| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    AvailableSpace::MinContent | AvailableSpace::MaxContent => None,
                });
                let Some(width) = width else {
                    return size(px(0.0), px(MIN_HEIGHT_PX));
                };
                let height = block_height(&content, surface, &style, &list, width, window);
                size(width, px(height))
            });
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let mut style = self.style.clone();
        // The list snaps the row it measures, so rows are drawn and counted at that height.
        style.row_height = window.pixel_snap(style.row_height);
        if let Some(id) = id {
            keep_in_view(id, &self.list, bounds, window);
        }
        // The list's height is this frame's only now: measure again if the layout used another.
        let height = block_height(
            &self.content,
            self.surface,
            &style,
            &self.list,
            bounds.size.width,
            window,
        );
        if (height - f32::from(bounds.size.height)).abs() > 1.0 {
            window.request_animation_frame();
        }
        let ExactContent::Ready(lines) = &self.content else {
            let mut block = placeholder(&style, &self.content, f32::from(bounds.size.height));
            block.layout_as_root(bounds.size.map(AvailableSpace::Definite), window, cx);
            block.prepaint_at(bounds.origin, window, cx);
            return block;
        };
        let rows = wrapped_rows(lines, self.surface, &style, bounds.size.width, window);
        let row_height = f32::from(style.row_height);
        let chrome = chrome_height(lines, &style, bounds.size.width, window);
        let body = f32::from(bounds.size.height) - chrome;
        // `body` is whole device pixels but for float error, which half of one absorbs.
        let slack = 0.5 / window.scale_factor();
        let longer = rows.len() as f32 * row_height > body + slack;
        let room = if longer {
            body - footer_height(window)
        } else {
            body
        };
        let fits = ((room + slack) / row_height).floor().max(1.0);
        let shown = (fits as usize).min(rows.len());
        let viewport = shown as f32 * row_height;

        let handle = lines.scroll_handle(self.surface);
        let scrolled = f32::from(handle.0.borrow().base_handle.offset().y);
        // The list clamps it later, when the block or the width changed.
        let offset = scrolled
            .max(viewport - rows.len() as f32 * row_height)
            .min(0.0);
        let rows_top = f32::from(bounds.origin.y) + chrome - frame_bottom(window);
        let clip = window.content_mask().bounds;
        let mask = clip.intersect(&bounds);
        let band_top = (f32::from(mask.top()) - rows_top).clamp(0.0, viewport);
        let band_bottom = (f32::from(mask.bottom()) - rows_top).clamp(band_top, viewport);
        let on_screen = rows_on_screen(
            rows.len(),
            row_height,
            viewport,
            offset,
            band_top..band_bottom,
        );
        // The first frame of the command may be taller or shorter than the loading block was,
        // which moves what is under it.
        let loading = block_height(
            &ExactContent::Loading,
            self.surface,
            &style,
            &self.list,
            bounds.size.width,
            window,
        );
        let resized = (f32::from(bounds.size.height) - loading).abs() > 1.0;
        lines.note_drawn(self.surface, resized.then(Instant::now));
        lines.set_paging(
            self.surface,
            Paging {
                list: self.list.clone(),
                row_height,
                visible: band_bottom - band_top,
                // From the top of the block, so that paging up also brings back its first lines.
                hidden_above: f32::from(clip.top() - bounds.top()).max(0.0),
                hidden_below: viewport - band_bottom,
                used: false,
            },
        );

        let none_on_screen = band_bottom - band_top < 0.5;
        lines.set_out_of_view(
            self.surface,
            if none_on_screen {
                Some(OutOfView::ScrolledAway)
            } else if rows.len() > shown {
                Some(OutOfView::Longer)
            } else {
                (on_screen.clipped > 0).then_some(OutOfView::ScrolledAway)
            },
        );

        let hidden = on_screen.below + on_screen.clipped;
        let unit = |count: usize| if count == 1 { "row" } else { "rows" };
        // A row scrolled half out counts as above.
        let above = ((-offset - slack) / row_height).ceil().max(0.0) as usize;
        let past = if above > 0 {
            format!("▲ {above} above · ")
        } else {
            String::new()
        };
        let (scroll_line, scroll_color) = if on_screen.clipped > 0 {
            let key = if on_screen.page_down { "PgDn" } else { "PgUp" };
            let unit = unit(hidden);
            (
                format!("{past}{hidden} {unit} outside the visible area · {key}"),
                style.warning,
            )
        } else if hidden > 0 {
            let unit = unit(hidden);
            let line = if above > 0 {
                format!("{past}▼ {hidden} more {unit} below · PgUp PgDn")
            } else {
                format!("▼ {hidden} more {unit} below, scroll to read · PgDn")
            };
            (line, style.warning)
        } else if above > 0 {
            let unit = unit(above);
            (
                format!("▲ {above} {unit} above · end of command · PgUp"),
                style.dim,
            )
        } else {
            ("All lines shown".to_owned(), style.dim)
        };

        let notice = lines.missing_notice();
        let border = if notice.is_some() || hidden > 0 {
            style.warning.alpha(0.42)
        } else {
            style.hairline
        };
        let mut block = style.block(f32::from(bounds.size.height), border);
        if let Some(notice) = notice {
            block = block.child(
                style
                    .status(notice.to_owned().into(), style.warning)
                    .h(px(snapped(window, 2.0 * STATUS_LINE_PX)))
                    .overflow_hidden(),
            );
        }
        let count = rows.len();
        // Set, not measured: text measured by layout is rounded up.
        let status_height = px(snapped(window, STATUS_LINE_PX));
        let scroll_line = SharedString::from(scroll_line);
        // One value for the top and the bottom edge, so that they never disagree.
        let scroll_status = || {
            let status = style
                .status(scroll_line.clone(), scroll_color)
                .h(status_height)
                .truncate();
            if hidden > 0 {
                status.bg(style.warning.alpha(0.16))
            } else {
                status
            }
        };

        let header = header(lines, &style, bounds.size.width, window)
            .into_iter()
            .map(|line| {
                style
                    .status(line.into(), style.warning)
                    .font(style.font.clone())
                    .h(status_height)
                    .truncate()
            });
        let lines = Rc::clone(lines);
        let row_style = style.clone();
        let list = uniform_list(self.id.clone(), count, move |range, _, _| {
            range
                .filter_map(|index| {
                    let row = rows.get(index)?;
                    Some(render_row(&row_style, &lines, row))
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&handle)
        .w_full()
        .h(px(viewport))
        .flex_shrink_0();

        let short = short_window(f32::from(window.viewport_size().height));
        let mut block = block
            .children(header)
            .children((!short).then(scroll_status))
            .child(div().h(px(GAP_PX)).flex_shrink_0())
            .child(list);
        if longer {
            // What is left over from whole rows goes above, so the status sits on the bottom edge.
            block = block
                .child(div().flex_1())
                .child(div().h(px(GAP_PX)).flex_shrink_0())
                .child(scroll_status());
        }
        let mut block = block.into_any_element();
        block.layout_as_root(bounds.size.map(AvailableSpace::Definite), window, cx);
        block.prepaint_at(bounds.origin, window, cx);
        block
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        block: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        block.paint(window, cx);
    }
}

/// How a mark or an added sign differs from the text around it.
pub(crate) fn span_highlight(kind: SpanKind, error: Hsla, dim: Hsla) -> HighlightStyle {
    match kind {
        SpanKind::Text => HighlightStyle::default(),
        SpanKind::Mark => HighlightStyle {
            color: Some(error),
            background_color: Some(error.alpha(0.18)),
            ..HighlightStyle::default()
        },
        SpanKind::Sign => HighlightStyle {
            color: Some(dim),
            ..HighlightStyle::default()
        },
    }
}

fn render_row(style: &BlockStyle, lines: &ExactLines, row: &DisplayRow) -> Div {
    let row_box = div()
        .w_full()
        .h(style.row_height)
        .overflow_hidden()
        .whitespace_nowrap()
        .flex()
        .flex_row()
        .font(style.font.clone())
        .text_size(style.font_size)
        .line_height(style.row_height)
        .text_color(style.text);
    let Some(segment) = lines.segments.get(row.segment) else {
        return row_box;
    };
    let Range { start, end } = row.range;
    let text = segment.text.get(start..end).unwrap_or("");
    let text = text.strip_suffix('\n').unwrap_or(text);
    let end = start + text.len();
    let first = segment.spans.partition_point(|(span, _)| span.end <= start);
    let highlights: Vec<_> = segment
        .spans
        .iter()
        .skip(first)
        .take_while(|(span, _)| span.start < end)
        .map(|(span, kind)| {
            let range = span.start.max(start) - start..span.end.min(end) - start;
            let highlight = match kind {
                // The tint shows where a string starts and ends, spaces included.
                SpanKind::Text => HighlightStyle {
                    background_color: Some(style.tint.alpha(0.08)),
                    ..HighlightStyle::default()
                },
                SpanKind::Mark | SpanKind::Sign => span_highlight(*kind, style.error, style.dim),
            };
            (range, highlight)
        })
        .collect();
    let text = StyledText::new(SharedString::from(text.to_owned()));
    match segment.kind {
        // A field name starts at the edge, over a rule: command text only starts past the gutter.
        SegmentKind::Field => row_box
            .border_t_1()
            .border_color(style.hairline)
            .text_color(style.dim)
            .child(text),
        SegmentKind::Word(number) => {
            let number = number
                .filter(|_| start == 0)
                .map(|number| number.to_string());
            row_box
                .child(
                    div()
                        .w(px(NUMBER_GUTTER_PX))
                        .h_full()
                        .flex_shrink_0()
                        .border_r_1()
                        .border_color(style.dim.alpha(0.5))
                        .text_color(style.dim)
                        .children(number.map(SharedString::from)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .pl(px(GUTTER_GAP_PX))
                        .child(text.with_highlights(highlights)),
                )
        }
    }
}
