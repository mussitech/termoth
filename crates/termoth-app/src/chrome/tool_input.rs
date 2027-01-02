//! The text of an opened card. A tool input that is a JSON object is shown by its fields; the text
//! as received stays one click away, and is all there is for anything else. What the input holds is
//! said above the scrolling area, so that nothing under a long value goes unnoticed.
//!
//! A value is drawn in a ruled box of its own, so that none of its lines reads as a field name.

mod parse;

use std::rc::Rc;

use gpui::{
    App, Div, Font, HighlightStyle, Hsla, InteractiveElement, IntoElement, ParentElement, Pixels,
    RenderOnce, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledText, Window,
    div, px,
};
use termoth_ui::TermothTheme;

use self::parse::{Field, Fields, looks_like_json, parse};
use crate::chrome::asks_hub::MAX_INSPECT_LINES;
use crate::chrome::exact_command::span_highlight;
use crate::chrome::{caption_font, chrome_hairline, mono_metric_font, without_ligatures};
use crate::exact_view::{Segment, SpanKind};

/// Kept while the card stays open, so that the text is parsed once.
struct Parsed {
    opened: Opened,
    fields: Option<Rc<Fields>>,
    /// Reads as JSON, and is not shown by field.
    unreadable: bool,
    exact: bool,
}

impl Parsed {
    fn new(opened: Opened) -> Self {
        let Opened {
            text,
            structured,
            whole,
            plan_tool,
        } = &opened;
        let fields = (*structured && *whole)
            .then(|| parse(text, *plan_tool))
            .flatten()
            .map(Rc::new);
        let unreadable = *structured && fields.is_none() && looks_like_json(text);
        Self {
            opened,
            fields,
            unreadable,
            exact: false,
        }
    }
}

/// The text of the card and what is known about it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Opened {
    pub(crate) text: SharedString,
    /// A tool input may be in it: a hook approval without an exact command.
    pub(crate) structured: bool,
    /// None of it was cut.
    pub(crate) whole: bool,
    /// The tool is the one that asks for a plan to be approved.
    pub(crate) plan_tool: bool,
}

#[derive(Clone)]
struct Style {
    mono: Font,
    mono_size: Pixels,
    mono_line: Pixels,
    caption: Font,
    text: Hsla,
    dim: Hsla,
    warning: Hsla,
    error: Hsla,
    hover: Hsla,
    hairline: Hsla,
}

impl Style {
    fn line(&self) -> Div {
        div()
            .w_full()
            .min_w(px(0.0))
            .flex_shrink_0()
            .font(self.mono.clone())
            .text_size(self.mono_size)
            .line_height(self.mono_line)
            .text_color(self.text)
    }

    fn caption(&self, color: Hsla) -> Div {
        div()
            .font(self.caption.clone())
            .text_size(px(10.5))
            .line_height(px(14.0))
            .text_color(color)
    }

    fn marked(&self, segment: &Segment) -> StyledText {
        let highlights: Vec<(_, HighlightStyle)> = segment
            .spans
            .iter()
            .filter(|(_, kind)| *kind != SpanKind::Text)
            .map(|(range, kind)| (range.clone(), span_highlight(*kind, self.error, self.dim)))
            .collect();
        StyledText::new(SharedString::from(segment.text.clone())).with_highlights(highlights)
    }

    fn field(&self, field: &Field) -> Div {
        let name = self
            .caption(self.dim)
            .w_full()
            .flex()
            .flex_row()
            .justify_between()
            .gap(px(8.0))
            .border_t_1()
            .border_color(self.hairline)
            .pt(px(2.0))
            .child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .child(self.marked(&field.name)),
            )
            .children((!field.text).then(|| div().flex_shrink_0().child("JSON")));
        div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(name)
            .child(
                self.line()
                    .pl(px(6.0))
                    .border_l_1()
                    .border_color(self.dim.alpha(0.5))
                    .child(self.marked(&field.value)),
            )
    }
}

/// The lines of the text as received.
fn exact_lines(style: &Style, source: &str) -> Vec<Div> {
    source
        .split('\n')
        .take(MAX_INSPECT_LINES)
        .map(|line| {
            let line = if line.is_empty() { " " } else { line };
            style.line().child(SharedString::from(line.to_owned()))
        })
        .collect()
}

/// The count and names of the fields. Each name is an element of its own, so that none reads as two.
fn field_names(style: &Style, fields: &Fields) -> Div {
    let (names, more) = fields.names();
    let last = fields.list.len().saturating_sub(more + 1);
    style
        .caption(style.text)
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap_x(px(4.0))
        .child(div().flex_shrink_0().child(fields.count()))
        .children(names.enumerate().map(|(at, name)| {
            div()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .child(div().min_w(px(0.0)).child(style.marked(name)))
                .children((at < last).then_some(","))
        }))
        .children((more > 0).then(|| {
            div()
                .text_color(style.warning)
                .child(format!("+{more} more not listed here"))
        }))
}

#[derive(IntoElement)]
pub(crate) struct ToolInput {
    id: SharedString,
    opened: Opened,
    /// The scrolling area, holding what comes before the text.
    frame: Stateful<Div>,
    /// What comes after the text.
    foot: Option<Div>,
    /// The height of the area when the text can be shown two ways, so that switching moves nothing.
    height: f32,
    style: Style,
}

impl ToolInput {
    pub(crate) fn new(
        theme: &TermothTheme,
        id: SharedString,
        opened: Opened,
        frame: Stateful<Div>,
        foot: Option<Div>,
        height: f32,
    ) -> Self {
        let (mono, mono_size, mono_line) = mono_metric_font(theme);
        Self {
            id,
            opened,
            frame,
            foot,
            height,
            style: Style {
                // A ligature would draw `->` and its like as signs that are not in the text.
                mono: without_ligatures(mono),
                mono_size,
                mono_line,
                caption: caption_font(theme).0,
                text: theme.colors.texto,
                dim: theme.colors.apagado,
                warning: theme.colors.cursor,
                error: theme.colors.erro,
                hover: theme.colors.grafite,
                hairline: chrome_hairline(theme),
            },
        }
    }
}

impl RenderOnce for ToolInput {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            opened,
            frame,
            foot,
            height,
            style,
        } = self;
        let state = window.use_keyed_state(id.clone(), cx, |_, _| Parsed::new(opened.clone()));
        if state.read(cx).opened != opened {
            state.update(cx, |held, _| *held = Parsed::new(opened));
        }
        let held = state.read(cx);
        let (fields, exact, unreadable) = (held.fields.clone(), held.exact, held.unreadable);
        let source = held.opened.text.clone();
        let column = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(4.0));
        let Some(fields) = fields else {
            let note = unreadable.then(|| {
                style
                    .caption(style.warning)
                    .child("Not readable by field: text as received below")
            });
            return column
                .children(note)
                .child(frame.children(exact_lines(&style, &source)).children(foot));
        };

        let (title, action) = if exact {
            ("TEXT AS RECEIVED", "Show fields")
        } else {
            ("SHOWN BY FIELD", "Show text as received")
        };
        let toggle = style
            .caption(style.text)
            .id(SharedString::from(format!("{id}-toggle")))
            .flex_shrink_0()
            .whitespace_nowrap()
            .px(px(6.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(style.hairline)
            .cursor_pointer()
            .hover(|this| this.bg(style.hover))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                state.update(cx, |held, cx| {
                    held.exact = !held.exact;
                    cx.notify();
                });
            })
            .child(action);
        let title_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                style
                    .caption(style.dim)
                    .min_w(px(0.0))
                    .truncate()
                    .child(title),
            )
            .child(toggle);
        // The same in both views but for its title, so that the area below it stays in place.
        let header = column
            .child(title_row)
            .child(field_names(&style, &fields))
            .children(fields.plan_moved.then(|| {
                style
                    .caption(style.warning)
                    .child("Plan shown first \u{b7} the text as received has another order")
            }));
        let frame = frame.h(px(height));
        let frame = if exact {
            frame.children(exact_lines(&style, &source))
        } else {
            frame
                .children(
                    fields
                        .notice
                        .as_ref()
                        .map(|notice| style.line().child(style.marked(notice))),
                )
                .children(fields.list.iter().map(|field| style.field(field)))
        };
        header.child(frame.children(foot))
    }
}
