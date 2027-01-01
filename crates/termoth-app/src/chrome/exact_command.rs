//! The exact-command block of an expanded approval card, shared by Pending Asks and Agent View.
//!
//! It grows with the command up to a limit, then scrolls. The lines above the command stay in place
//! and say how much of it is out of view. No tooltip, menu or copy reaches the text.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Div, Element, ElementId, Font, FontFeatures,
    GlobalElementId, HighlightStyle, Hsla, InspectorElementId, IntoElement, LayoutId,
    ParentElement, Pixels, SharedString, Style, Styled, StyledText, Window, div, px, relative,
    size, uniform_list,
};
use termoth_ui::TermothTheme;

use crate::chrome::{caption_font, chrome_hairline, mono_metric_font};
use crate::exact_view::{
    DisplayRow, ExactContent, ExactLines, ExactSurface, SegmentKind, SpanKind, rows_below,
};

const MIN_HEIGHT_PX: f32 = 132.0;
const MAX_HEIGHT_PX: f32 = 280.0;
/// Window height left to the rest of the card and the modal around it.
const HEIGHT_KEPT_FOR_CARD_PX: f32 = 300.0;
const STATUS_LINE_PX: f32 = 14.0;
/// Padding, border and the gap under the status lines.
const FRAME_PX: f32 = 22.0;
/// Padding and border on both sides.
const SIDES_PX: f32 = 18.0;
const NUMBER_GUTTER_PX: f32 = 34.0;
const GUTTER_GAP_PX: f32 = 6.0;

/// Draws `content` for the card open on `surface`.
pub(crate) fn render_exact_command_block(
    theme: &TermothTheme,
    content: &ExactContent,
    surface: ExactSurface,
    id: SharedString,
) -> AnyElement {
    let (mut font, font_size, line_height) = mono_metric_font(theme);
    // A ligature would draw `!=` and its like as signs that are not in the command.
    font.features = FontFeatures(Arc::new(vec![
        ("calt".to_owned(), 0),
        ("liga".to_owned(), 0),
        ("tnum".to_owned(), 1),
    ]));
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
    match content {
        ExactContent::Ready(lines) => ExactBlock {
            lines: Rc::clone(lines),
            surface,
            id,
            style,
        }
        .into_any_element(),
        ExactContent::Loading => style
            .block(MIN_HEIGHT_PX, style.hairline)
            .child(style.status("Loading exact command…".into(), style.dim))
            .into_any_element(),
        ExactContent::Unavailable | ExactContent::Failed => {
            let (status, accent) = if *content == ExactContent::Failed {
                (
                    "Exact command not available: the request to the daemon failed",
                    style.error,
                )
            } else {
                ("Exact command not available", style.warning)
            };
            style
                .block(MIN_HEIGHT_PX, accent.alpha(0.42))
                .child(style.status(status.into(), accent))
                .child(
                    div()
                        .pt(px(4.0))
                        .font(style.font.clone())
                        .text_size(style.font_size)
                        .line_height(style.row_height)
                        .text_color(style.dim)
                        .child("Only the redacted text below is shown."),
                )
                .into_any_element()
        }
    }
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
            .p(px(8.0))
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
            .text_size(px(10.5))
            .line_height(px(STATUS_LINE_PX))
            .text_color(color)
            .child(text)
    }
}

/// The block of a command that has arrived. Its height and its rows depend on the width it is
/// given, so it is measured and built during layout.
struct ExactBlock {
    lines: Rc<ExactLines>,
    surface: ExactSurface,
    id: SharedString,
    style: BlockStyle,
}

/// Everything above the command: the frame and the status lines.
fn chrome_height(lines: &ExactLines) -> f32 {
    let notice = if lines.missing_notice().is_some() {
        2.0
    } else {
        0.0
    };
    FRAME_PX + (2.0 + notice) * STATUS_LINE_PX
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
    let mut widths = HashMap::new();
    let mut char_width = |ch| {
        *widths
            .entry(ch)
            .or_insert_with(|| f32::from(text_system.layout_width(font_id, style.font_size, ch)))
    };
    // One character of slack, so that rounding never pushes the end of a row out of view.
    let slack = char_width('m');
    let inner = f32::from(width) - SIDES_PX - slack;
    lines.rows(surface, inner, NUMBER_GUTTER_PX + GUTTER_GAP_PX, char_width)
}

impl Element for ExactBlock {
    type RequestLayoutState = ();
    type PrepaintState = AnyElement;

    fn id(&self) -> Option<ElementId> {
        None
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
        let (lines, surface, style) = (Rc::clone(&self.lines), self.surface, self.style.clone());
        let layout_id =
            window.request_measured_layout(layout, move |known, available, window, _| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    AvailableSpace::MinContent | AvailableSpace::MaxContent => None,
                });
                let Some(width) = width else {
                    return size(px(0.0), px(MIN_HEIGHT_PX));
                };
                let rows = wrapped_rows(&lines, surface, &style, width, window);
                let most = (f32::from(window.viewport_size().height) - HEIGHT_KEPT_FOR_CARD_PX)
                    .clamp(MIN_HEIGHT_PX, MAX_HEIGHT_PX);
                let wanted =
                    chrome_height(&lines) + rows.len() as f32 * f32::from(style.row_height);
                size(width, px(wanted.clamp(MIN_HEIGHT_PX, most)))
            });
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let style = self.style.clone();
        let rows = wrapped_rows(&self.lines, self.surface, &style, bounds.size.width, window);
        let row_height = f32::from(style.row_height);
        let room = f32::from(bounds.size.height) - chrome_height(&self.lines);
        let shown = ((room / row_height).floor().max(1.0) as usize).min(rows.len());
        let viewport = shown as f32 * row_height;

        let handle = self.lines.scroll_handle(self.surface);
        let offset = f32::from(handle.0.borrow().base_handle.offset().y);
        let below = rows_below(rows.len(), row_height, viewport, offset);
        let (scroll_line, scroll_color) = if below > 0 {
            let lines = if below == 1 { "line" } else { "lines" };
            (
                format!("{below} more {lines} below, scroll to read · PgDn"),
                style.warning,
            )
        } else if rows.len() > shown {
            ("End of command · PgUp to go back".to_owned(), style.dim)
        } else {
            ("All lines shown".to_owned(), style.dim)
        };

        let notice = self.lines.missing_notice();
        let border = if notice.is_some() || below > 0 {
            style.warning.alpha(0.42)
        } else {
            style.hairline
        };
        let mut block = style.block(f32::from(bounds.size.height), border);
        if let Some(notice) = notice {
            block = block.child(
                style
                    .status(notice.to_owned().into(), style.warning)
                    .h(px(2.0 * STATUS_LINE_PX))
                    .overflow_hidden(),
            );
        }
        let count = rows.len();
        let total = if count == 1 { "line" } else { "lines" };
        let mut scroll_status = style.status(scroll_line.into(), scroll_color).truncate();
        if below > 0 {
            scroll_status = scroll_status.bg(style.warning.alpha(0.16));
        }

        let lines = Rc::clone(&self.lines);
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

        let mut block = block
            .child(
                style
                    .status(
                        format!("EXACT COMMAND · {count} {total} · NOT REDACTED, MAY SHOW SECRETS")
                            .into(),
                        style.dim,
                    )
                    .truncate(),
            )
            .child(scroll_status)
            .child(div().h(px(4.0)).flex_shrink_0())
            .child(list)
            .into_any_element();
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
                SpanKind::Mark => HighlightStyle {
                    color: Some(style.error),
                    background_color: Some(style.error.alpha(0.18)),
                    ..HighlightStyle::default()
                },
                SpanKind::Sign => HighlightStyle {
                    color: Some(style.dim),
                    ..HighlightStyle::default()
                },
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
