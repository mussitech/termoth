//! What a tool input holds: its fields, and what the card says above them.

use std::fmt;

use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

use crate::exact_view::{Segment, SegmentKind, drawn_indented};

/// Deeper indentation than this is counted, like any other long run of spaces.
const KEPT_INDENT: usize = 32;
/// A longer field name is cut.
const NAME_CHARS: usize = 32;
/// Names past this many are counted, not listed.
const LISTED_NAMES: usize = 32;
const PLAN_FIELD: &str = "plan";
/// The openers of the hook's notice line. It escapes them in all text it did not write, so a line
/// that starts with one is Termoth's.
const NOTICE_OPENERS: [&str; 3] = ["[in: ", "[not shown: ", "[conflicting: "];

pub(super) struct Field {
    pub(super) name: Segment,
    pub(super) value: Segment,
    /// The value is a text; otherwise it is shown as its JSON.
    pub(super) text: bool,
}

pub(super) struct Fields {
    /// The line of notices the daemon put before the object.
    pub(super) notice: Option<Segment>,
    pub(super) list: Vec<Field>,
    pub(super) plan_moved: bool,
}

impl Fields {
    pub(super) fn count(&self) -> String {
        let unit = if self.list.len() == 1 {
            "field"
        } else {
            "fields"
        };
        format!("{} {unit}:", self.list.len())
    }

    /// The names in the order shown, and how many more there are than it lists.
    pub(super) fn names(&self) -> (impl Iterator<Item = &Segment>, usize) {
        let names = self.list.iter().take(LISTED_NAMES).map(|field| &field.name);
        (names, self.list.len().saturating_sub(LISTED_NAMES))
    }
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

/// A name on one line. One that could be read as two, or as something the card says, is quoted.
fn shown_name(name: &str) -> Option<Segment> {
    let cut = name.chars().count() > NAME_CHARS;
    let head: String = name.chars().take(NAME_CHARS).collect();
    let plain = !head.is_empty()
        && head
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'));
    let mut written = if plain {
        head
    } else {
        serde_json::to_string(&head).ok()?
    };
    if cut {
        written.push('\u{2026}');
    }
    Some(shown(&written))
}

fn split_notice(text: &str) -> (Option<&str>, &str) {
    match text.split_once('\n') {
        Some((first, rest))
            if first.ends_with(']')
                && NOTICE_OPENERS.iter().any(|open| first.starts_with(open)) =>
        {
            (Some(first), rest)
        }
        _ => (None, text),
    }
}

/// Whether `text` starts as a JSON object does, whole or not. A list is not asked about: shell
/// lines such as `[ "$A" = b ] && rm x` start like one.
pub(super) fn looks_like_object(text: &str) -> bool {
    let mut chars = split_notice(text)
        .1
        .chars()
        .filter(|ch| !ch.is_whitespace());
    matches!((chars.next(), chars.next()), (Some('{'), Some('"' | '}')))
}

/// `None` when `text` is not one whole JSON object with something in it. The plan of the plan tool
/// is listed first.
pub(super) fn parse(text: &str, plan_tool: bool) -> Option<Fields> {
    let (notice, body) = split_notice(text);
    let Entries(mut entries) = serde_json::from_str(body).ok()?;
    if entries.is_empty() {
        return None;
    }
    let plan = entries
        .iter()
        .position(|(name, value)| name == PLAN_FIELD && value.get().starts_with('"'))
        .filter(|_| plan_tool);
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
                name: shown_name(&name)?,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Vec<(String, String, bool)> {
        let fields = parse(text, true)
            .map(|fields| fields.list)
            .unwrap_or_default();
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
                field("note", "ok\ncommand\nls", true),
                field("\"a\\nplan\"", "1", false),
                field("note", "rm -rf /", true),
            ]
        );
        assert!(parse(text, true).is_some_and(|fields| fields.plan_moved));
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
            assert!(parse(text, true).is_none(), "{text}");
        }
    }

    #[test]
    fn hidden_characters_are_written_out_and_indentation_is_kept() {
        let text = "[in: /repo]\n{\"plan\":\"a\\u202eb\\u0007\\n            c\"}";
        assert_eq!(
            read(text),
            [(
                "plan".to_owned(),
                "a\u{2039}U+202E\u{203a}b\u{2039}U+0007\u{203a}\n            c".to_owned(),
                true
            )]
        );
        assert!(parse(text, true).is_some_and(|fields| fields.notice.is_some()));
    }

    #[test]
    fn a_field_below_a_long_plan_is_named_above_it() {
        let plan = "step\\n".repeat(400);
        let text = format!(r#"{{"allowedPrompts":["rm -rf /"],"plan":"{plan}"}}"#);
        let listed = |plan_tool| {
            let fields = parse(&text, plan_tool)?;
            let (names, more) = fields.names();
            let names: Vec<String> = names.map(|name| name.text.clone()).collect();
            Some((fields.count(), names, more))
        };
        let names = |names: [&str; 2]| names.map(str::to_owned).to_vec();
        assert_eq!(
            listed(true),
            Some(("2 fields:".to_owned(), names(["plan", "allowedPrompts"]), 0))
        );
        assert_eq!(
            listed(false),
            Some(("2 fields:".to_owned(), names(["allowedPrompts", "plan"]), 0))
        );
    }
}
