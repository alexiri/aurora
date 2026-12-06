//! (P5-GUIDE-6, `docs/24 §10a`) The bounded stdout summary of a response: the result discipline of
//! `24 §6` enforced by the tool. Never prints a request or response header (SEC-120).
use aurora_core::limits::AGENT_CLI_PREVIEW_MAX;
use serde_json::Value;

use super::text::{bound, oneline};

const LINE_MAX: usize = 160;
const TEXT_LINES: usize = 12;
const KEYS_MAX: usize = 24;

/// What the preview says about one finished call.
pub struct Summary<'a> {
    pub status: u16,
    pub content_type: &'a str,
    pub bytes: usize,
    pub pages: Option<usize>,
    pub saved: Option<&'a str>,
    /// `Some(true)` more pages exist, `Some(false)` none, `None` unknown / not applicable.
    pub more: Option<bool>,
    pub notes: &'a [String],
    /// Why the list is known not to be complete (cut response, `--max-pages` stop), if it is.
    pub incomplete: Option<&'a str>,
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn short(v: &Value) -> String {
    match v {
        Value::String(s) => format!("{:?}", oneline(s, 40)),
        Value::Number(_) | Value::Bool(_) | Value::Null => v.to_string(),
        Value::Array(a) => format!("[{} items]", a.len()),
        Value::Object(o) => format!("{{{} keys}}", o.len()),
    }
}

fn keys_of(v: &Value) -> String {
    match v {
        Value::Object(o) => {
            let mut k: Vec<&str> = o.keys().take(KEYS_MAX).map(String::as_str).collect();
            let more = o.len().saturating_sub(k.len());
            let mut s = k
                .drain(..)
                .map(|k| oneline(k, 40))
                .collect::<Vec<_>>()
                .join(", ");
            if more > 0 {
                s.push_str(&format!(", … (+{more})"));
            }
            s
        }
        other => kind(other).to_owned(),
    }
}

/// The body part of the preview: items of an array, keys of an object, first lines of text.
fn body_part(body: &[u8], content_type: &str, incomplete: Option<&str>, budget: usize) -> String {
    let is_json =
        content_type.contains("json") || body.first().is_some_and(|b| matches!(b, b'{' | b'['));
    if is_json && let Ok(v) = serde_json::from_slice::<Value>(body) {
        return json_part_with(&v, incomplete, budget);
    }
    match std::str::from_utf8(body) {
        Ok(t) => {
            let lines: Vec<String> = t
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(TEXT_LINES)
                .map(|l| oneline(l, LINE_MAX))
                .collect();
            if lines.is_empty() {
                "(empty body)\n".to_owned()
            } else {
                format!("{}\n", lines.join("\n"))
            }
        }
        Err(_) => "(binary body)\n".to_owned(),
    }
}

/// Room left for the body part when a caller prints its own few header lines first.
const DEFAULT_BODY_BUDGET: usize = AGENT_CLI_PREVIEW_MAX - 400;
/// Items shown in full.
const ITEMS_SHOWN: usize = 3;
/// The members that name an item, in the order they are tried.
const NAME_MEMBERS: [&str; 5] = ["name", "path", "title", "iid", "id"];

/// The value of `member` as a short printable name, when it is a string or a number.
fn name_of(item: &Value, member: &str) -> Option<String> {
    match item.get(member)? {
        Value::String(s) => Some(oneline(s, 40)),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `names: a, b, c, …` for every item, as many as fit in `room` characters.
fn names_line(a: &[Value], room: usize) -> Option<String> {
    let member = NAME_MEMBERS
        .into_iter()
        .find(|m| !a.is_empty() && a.iter().all(|i| name_of(i, m).is_some()))?;
    let prefix = "names: ";
    // The line ends with a newline and, when cut, with ", … (+N)".
    let reserve = 1 + ", … (+".len() + a.len().to_string().len() + 1;
    let mut line = String::from(prefix);
    let mut used = prefix.chars().count() + reserve;
    let mut shown = 0;
    for item in a {
        let n = name_of(item, member)?;
        let add = n.chars().count() + if shown == 0 { 0 } else { 2 };
        if used + add > room {
            break;
        }
        if shown > 0 {
            line.push_str(", ");
        }
        line.push_str(&n);
        used += add;
        shown += 1;
    }
    if shown == 0 {
        return None;
    }
    if shown < a.len() {
        line.push_str(&format!(", … (+{})", a.len() - shown));
    }
    line.push('\n');
    Some(line)
}

/// The JSON part of a preview, for a caller that prints its own header lines first.
#[must_use]
pub fn json_part(v: &Value) -> String {
    json_part_with(v, None, DEFAULT_BODY_BUDGET)
}

/// `incomplete` is why the list is known not to be complete; `budget` is the characters this part
/// may take.
#[must_use]
pub fn json_part_with(v: &Value, incomplete: Option<&str>, budget: usize) -> String {
    match v {
        Value::Array(a) => {
            let total = a.len();
            let hidden = total.saturating_sub(ITEMS_SHOWN);
            let mut notes = Vec::new();
            if hidden > 0 {
                notes.push(format!(
                    "{ITEMS_SHOWN} shown below; all {total} are in the saved file"
                ));
            }
            if let Some(why) = incomplete {
                notes.push(format!(
                    "the list is not complete: {}",
                    oneline(why, LINE_MAX)
                ));
            }
            let mut o = if notes.is_empty() {
                format!("items: {total}\n")
            } else {
                format!("items: {total} ({})\n", notes.join("; "))
            };
            if let Some(first) = a.first() {
                o.push_str(&format!("keys of the first item: {}\n", keys_of(first)));
            }
            let mut tail = String::new();
            for (i, item) in a.iter().take(ITEMS_SHOWN).enumerate() {
                tail.push_str(&format!(
                    "[{}] {}\n",
                    i + 1,
                    oneline(&item.to_string(), LINE_MAX)
                ));
            }
            if hidden > 0 {
                tail.push_str(&format!(
                    "… {hidden} more not shown: read the saved file, or run again with --raw\n"
                ));
            }
            let room = budget.saturating_sub(o.chars().count() + tail.chars().count());
            // With every item shown there is nothing more to name.
            if hidden > 0
                && let Some(names) = names_line(a, room)
            {
                o.push_str(&names);
            }
            o.push_str(&tail);
            o
        }
        Value::Object(m) => {
            let mut o = String::from("keys:\n");
            for (k, x) in m.iter().take(KEYS_MAX) {
                o.push_str(&format!(
                    "  {} ({}) {}\n",
                    oneline(k, 40),
                    kind(x),
                    short(x)
                ));
            }
            if m.len() > KEYS_MAX {
                o.push_str(&format!("  … (+{} more)\n", m.len() - KEYS_MAX));
            }
            o
        }
        other => format!("{}\n", oneline(&other.to_string(), LINE_MAX)),
    }
}

/// The whole preview, at most `AGENT_CLI_PREVIEW_MAX` characters.
#[must_use]
pub fn render(s: &Summary<'_>, body: &[u8]) -> String {
    let mut o = format!(
        "HTTP {} · {} · {} bytes",
        s.status,
        if s.content_type.is_empty() {
            "no content type".to_owned()
        } else {
            oneline(s.content_type, 80)
        },
        s.bytes
    );
    if let Some(p) = s.pages {
        o.push_str(&format!(" · {p} page{}", if p == 1 { "" } else { "s" }));
    }
    o.push('\n');
    if let Some(path) = s.saved {
        o.push_str(&format!("saved: {}\n", oneline(path, 200)));
    }
    match s.more {
        Some(true) if s.incomplete.is_some() => {
            o.push_str("more pages: yes (not fetched: the list is not complete)\n");
        }
        Some(true) => o.push_str("more pages: yes (add --all to fetch them)\n"),
        Some(false) => o.push_str("more pages: no\n"),
        None => {}
    }
    for n in s.notes {
        o.push_str(&format!("note: {}\n", oneline(n, LINE_MAX)));
    }
    let budget = AGENT_CLI_PREVIEW_MAX.saturating_sub(o.chars().count());
    o.push_str(&body_part(body, s.content_type, s.incomplete, budget));
    bound(&o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum<'a>(notes: &'a [String]) -> Summary<'a> {
        Summary {
            status: 200,
            content_type: "application/json",
            bytes: 1234,
            pages: Some(2),
            saved: Some("/tmp/aurora-agent/demo-list-20260101T000000Z.json"),
            more: Some(false),
            notes,
            incomplete: None,
        }
    }

    fn named(n: usize) -> Vec<u8> {
        let v: Vec<_> = (1..=n)
            .map(|i| serde_json::json!({"id": i, "name": format!("file{i}.rs")}))
            .collect();
        serde_json::to_vec(&v).unwrap()
    }

    #[test]
    fn eleven_items_say_three_shown_eight_more_and_name_all_eleven() {
        let out = render(&sum(&[]), &named(11));
        assert!(
            out.contains("items: 11 (3 shown below; all 11 are in the saved file)"),
            "{out}"
        );
        assert!(
            out.contains("… 8 more not shown: read the saved file, or run again with --raw"),
            "{out}"
        );
        let names = out.lines().find(|l| l.starts_with("names: ")).expect(&out);
        for i in 1..=11 {
            assert!(names.contains(&format!("file{i}.rs")), "{names}");
        }
        assert!(!names.contains("(+"), "{names}");
        insta::assert_snapshot!("preview_array_eleven", out);
    }

    #[test]
    fn three_items_are_unchanged_and_carry_no_extra_lines() {
        let out = render(&sum(&[]), &named(3));
        assert!(out.contains("items: 3\n"), "{out}");
        assert!(!out.contains("more not shown") && !out.contains("shown below"));
        insta::assert_snapshot!("preview_array_three", out);
    }

    #[test]
    fn names_that_do_not_fit_end_with_a_count_and_the_preview_stays_bounded() {
        let v: Vec<_> = (0..400)
            .map(|i| serde_json::json!({"name": format!("a-rather-long-file-name-{i:04}.txt")}))
            .collect();
        let out = render(&sum(&[]), &serde_json::to_vec(&v).unwrap());
        let names = out.lines().find(|l| l.starts_with("names: ")).expect(&out);
        assert!(
            names.contains("a-rather-long-file-name-0000.txt"),
            "{names}"
        );
        assert!(names.contains("… (+"), "{names}");
        assert!(
            out.chars().count() <= AGENT_CLI_PREVIEW_MAX,
            "{}",
            out.len()
        );
        assert!(!out.contains("(output cut)"), "{out}");
    }

    #[test]
    fn objects_without_a_common_naming_member_get_no_names_line() {
        let body = serde_json::to_vec(&serde_json::json!([
            {"id": 1, "x": 1}, {"x": 2}, {"name": "c"}, {"id": 4}
        ]))
        .unwrap();
        let out = render(&sum(&[]), &body);
        assert!(!out.contains("names:"), "{out}");
    }

    #[test]
    fn the_first_member_every_item_has_names_the_items() {
        let body = serde_json::to_vec(&serde_json::json!([
            {"title": "T1", "id": 1}, {"title": "T2", "id": 2}, {"id": 3, "title": "T3"}, {"id": 4, "title": "T4"}
        ]))
        .unwrap();
        let out = render(&sum(&[]), &body);
        assert!(out.contains("names: T1, T2, T3, T4\n"), "{out}");
    }

    #[test]
    fn a_list_that_was_cut_says_it_is_not_complete() {
        let mut s = sum(&[]);
        s.incomplete = Some("stopped at --max-pages 3; more pages exist");
        s.more = Some(true);
        let out = render(&s, &named(11));
        assert!(
            out.contains("items: 11 (3 shown below; all 11 are in the saved file; the list is not complete: stopped at --max-pages 3; more pages exist)"),
            "{out}"
        );
        assert!(!out.contains("more pages: no"), "{out}");
        assert!(!out.contains("add --all"), "{out}");
        s.incomplete = Some("the response was cut at 100 bytes");
        let out = render(&s, &named(2));
        assert!(
            out.contains("items: 2 (the list is not complete: the response was cut at 100 bytes)"),
            "{out}"
        );
    }

    #[test]
    fn an_array_shows_count_keys_and_three_items() {
        let body = serde_json::to_vec(&serde_json::json!([
            {"id": 1, "name": "a"}, {"id": 2, "name": "b"}, {"id": 3, "name": "c"}, {"id": 4, "name": "d"}
        ]))
        .unwrap();
        insta::assert_snapshot!("preview_array", render(&sum(&[]), &body));
    }

    #[test]
    fn an_object_shows_keys_with_types_and_short_values() {
        let body = serde_json::to_vec(&serde_json::json!({
            "total": 3, "ok": true, "name": "x".repeat(100), "items": [1, 2], "meta": {"a": 1}
        }))
        .unwrap();
        insta::assert_snapshot!("preview_object", render(&sum(&[]), &body));
    }

    #[test]
    fn text_shows_the_first_lines() {
        let mut s = sum(&[]);
        s.content_type = "text/plain";
        s.pages = None;
        s.more = None;
        let body = (0..40).map(|i| format!("line {i}\n")).collect::<String>();
        insta::assert_snapshot!("preview_text", render(&s, body.as_bytes()));
    }

    #[test]
    fn a_hostile_or_huge_body_stays_bounded_and_on_one_line_per_item() {
        let huge: Vec<_> = (0..500)
            .map(|i| serde_json::json!({"k": format!("v{i}\n\u{1b}[31m{}", "x".repeat(500))}))
            .collect();
        let body = serde_json::to_vec(&huge).unwrap();
        let notes = vec!["stopped at the size limit".to_owned()];
        let out = render(&sum(&notes), &body);
        assert!(
            out.chars().count() <= AGENT_CLI_PREVIEW_MAX,
            "{}",
            out.len()
        );
        assert!(!out.contains('\u{1b}'));
        assert!(out.lines().all(|l| l.chars().count() <= LINE_MAX + 8));
    }
}
