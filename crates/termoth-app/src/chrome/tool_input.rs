//! The text of an opened card. A tool input that is a JSON object is shown by its fields; the text
//! as received stays one click away, and is all there is for anything else.
//!
//! A value is drawn in a ruled box of its own, so that none of its lines reads as a field name.

use std::fmt;
use std::rc::Rc;

use gpui::{
    App, Div, Font, HighlightStyle, Hsla, InteractiveElement, IntoElement, ParentElement, Pixels,
    RenderOnce, SharedString, StatefulInteractiveElement, Styled, StyledText, Window, div, px,
};
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use termoth_ui::TermothTheme;

use crate::chrome::asks_hub::MAX_INSPECT_LINES;
use crate::chrome::exact_command::span_highlight;
use crate::chrome::{caption_font, chrome_hairline, mono_metric_font};
use crate::exact_view::{Segment, SegmentKind, SpanKind, drawn_indented};

/// Deeper indentation than this is counted, like any other long run of spaces.
const KEPT_INDENT: usize = 32;
const PLAN_FIELD: &str = "plan";

struct Field {
    name: Segment,
    value: Segment,
    /// The value is a text; otherwise it is shown as its JSON.
    text: bool,
}

struct Fields {
    /// The line of notices the daemon put before the object.
    notice: Option<Segment>,
    list: Vec<Field>,
    plan_moved: bool,
}

/// Every entry of an object in the order written, repeated names included.
struct Entries(Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EntriesVisitor;
        impl<'de> Visitor<'de> for EntriesVisitor {
            type Value = Entries;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Entries(entries))
            }
        }
        deserializer.deserialize_map(EntriesVisitor)
    }
}

fn shown(text: &str) -> Segment {
    drawn_indented(SegmentKind::Word(None), text, KEPT_INDENT)
}

/// `None` when `text` is not one whole JSON object with something in it.
fn parse(text: &str) -> Option<Fields> {
    let (notice, body) = match text.split_once('\n') {
        Some((first, rest)) if first.starts_with('[') && first.ends_with(']') => {
            (Some(first), rest)
        }
        _ => (None, text),
    };
    let Entries(mut entries) = serde_json::from_str(body).ok()?;
    if entries.is_empty() {
        return None;
    }
    let plan = entries
        .iter()
        .position(|(name, value)| name == PLAN_FIELD && value.get().starts_with('"'));
    let plan_moved = plan.is_some_and(|at| at > 0);
    if let Some(head) = plan.and_then(|at| entries.get_mut(..=at)) {
        head.rotate_right(1);
    }
    let list = entries
        .into_iter()
        .map(|(name, raw)| {
            let text = raw.get().starts_with('"');
            let value = if text {
                shown(&serde_json::from_str::<String>(raw.get()).ok()?)
            } else {
                shown(raw.get())
            };
            Some(Field {
                // One line: a name must not draw lines of its own.
                name: shown(&name.replace('\n', "\u{2039}U+000A\u{203a}")),
                value,
                text,
            })
        })
        .collect::<Option<_>>()?;
    Some(Fields {
        notice: notice.map(shown),
        list,
        plan_moved,
    })
}

/// Kept while the card stays open, so that the text is parsed once.
struct Parsed {
    source: SharedString,
    by_field: bool,
    fields: Option<Rc<Fields>>,
    exact: bool,
}

impl Parsed {
    fn new(source: SharedString, by_field: bool) -> Self {
        let fields = by_field.then(|| parse(&source)).flatten().map(Rc::new);
        Self {
            source,
            by_field,
            fields,
            exact: false,
        }
    }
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
            .child(div().min_w(px(0.0)).child(self.marked(&field.name)))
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

#[derive(IntoElement)]
pub(crate) struct ToolInput {
    id: SharedString,
    text: SharedString,
    by_field: bool,
    style: Style,
}

impl ToolInput {
    pub(crate) fn new(
        theme: &TermothTheme,
        id: SharedString,
        text: SharedString,
        by_field: bool,
    ) -> Self {
        let (mono, mono_size, mono_line) = mono_metric_font(theme);
        Self {
            id,
            text,
            by_field,
            style: Style {
                mono,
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
            text,
            by_field,
            style,
        } = self;
        let state =
            window.use_keyed_state(id.clone(), cx, |_, _| Parsed::new(text.clone(), by_field));
        let held = state.read(cx);
        if held.source != text || held.by_field != by_field {
            state.update(cx, |held, _| *held = Parsed::new(text, by_field));
        }
        let held = state.read(cx);
        let column = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(4.0));
        let Some(fields) = held.fields.clone() else {
            return column.children(exact_lines(&style, &held.source));
        };
        let exact = held.exact;
        let source = held.source.clone();

        let (title, action) = if exact {
            ("EXACT TEXT", "Show fields")
        } else {
            ("SHOWN BY FIELD", "Show exact text")
        };
        let toggle = style
            .caption(style.text)
            .id(SharedString::from(format!("{id}-toggle")))
            .flex_shrink_0()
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
        let column = column.child(
            div()
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(style.caption(style.dim).min_w(px(0.0)).child(title))
                .child(toggle),
        );
        if exact {
            return column.children(exact_lines(&style, &source));
        }
        column
            .children(
                fields
                    .notice
                    .as_ref()
                    .map(|notice| style.line().child(style.marked(notice))),
            )
            .children(fields.plan_moved.then(|| {
                style
                    .caption(style.warning)
                    .child("Plan shown first \u{b7} the exact text has another order")
            }))
            .children(fields.list.iter().map(|field| style.field(field)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Vec<(String, String, bool)> {
        let fields = parse(text).map(|fields| fields.list).unwrap_or_default();
        fields
            .into_iter()
            .map(|field| (field.name.text, field.value.text, field.text))
            .collect()
    }

    #[test]
    fn a_value_cannot_add_a_field_and_no_field_is_dropped() {
        let text = r#"{"note":"ok\ncommand\nls","a\nplan":1,"note":"rm -rf /","plan":"go"}"#;
        let field = |name: &str, value: &str, text| (name.to_owned(), value.to_owned(), text);
        assert_eq!(
            read(text),
            [
                field("plan", "go", true),
                field("note", "ok\u{21b5}\ncommand\u{21b5}\nls", true),
                field("a\u{2039}U+000A\u{203a}plan", "1", false),
                field("note", "rm -rf /", true),
            ]
        );
        assert!(parse(text).is_some_and(|fields| fields.plan_moved));
    }

    #[test]
    fn what_is_not_one_whole_object_is_shown_as_received() {
        for text in [
            r#"{"plan":"cut"#,
            r#"{"plan":"a"} && rm -rf build"#,
            "[not shown: hidden characters]\nls",
            r#"["rm","x"]"#,
            r#"{"plan":"\ud800"}"#,
            "{}",
        ] {
            assert!(parse(text).is_none(), "{text}");
        }
    }

    #[test]
    fn hidden_characters_are_written_out_and_indentation_is_kept() {
        let text = "[in: /repo]\n{\"plan\":\"a\\u202eb\\u0007\\n            c\"}";
        assert_eq!(
            read(text),
            [(
                "plan".to_owned(),
                "a\u{2039}U+202E\u{203a}b\u{2039}U+0007\u{203a}\u{21b5}\n            c".to_owned(),
                true
            )]
        );
        assert!(parse(text).is_some_and(|fields| fields.notice.is_some()));
    }
}
