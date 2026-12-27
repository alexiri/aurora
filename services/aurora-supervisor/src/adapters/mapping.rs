//! The small helpers the harness stream mappers share.

use std::fmt::Display;

use aurora_core::sanitize;
use serde_json::{Value, json};

use crate::harness::HarnessEvent;

/// The longest text of a tool call's or result's summary, in characters.
pub(crate) const SUMMARY_MAX: usize = 120;
/// The longest text of a failed turn's message, in characters.
pub(crate) const MESSAGE_MAX: usize = 500;

/// The first `max` characters of `s`, with `…` when something was cut.
pub(crate) fn trunc(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

/// The failure of a turn whose output had a line over the size limit.
pub(crate) fn overlong(program: &str) -> HarnessEvent {
    HarnessEvent::Error {
        code: "harness_failed".into(),
        message: format!("{program} produced an output line over the size limit"),
    }
}

/// What a person sees for a tool call: `<name>: <first line of the first of `keys` present>`, or
/// `<name> (<n> args)`.
pub(crate) fn first_arg_summary(name: &str, args: Option<&Value>, keys: &[&str]) -> String {
    let obj = args.and_then(Value::as_object);
    let first = keys
        .iter()
        .find_map(|k| obj.and_then(|o| o.get(*k)).and_then(Value::as_str));
    if let Some(c) = first {
        return format!(
            "{name}: {}",
            trunc(
                sanitize::body_head(c).lines().next().unwrap_or(""),
                SUMMARY_MAX
            )
        );
    }
    format!("{name} ({} args)", obj.map_or(0, serde_json::Map::len))
}

/// The text of a message content: a string, or the text blocks of a list joined by newlines.
pub(crate) fn text_blocks(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The shared classification (the codex adapter's table), naming `program` in its generic message.
pub(crate) fn classify_as(text: &str, program: &str) -> (String, String) {
    let (code, mut message) = crate::adapters::codex::stream::classify_failure(text);
    if message == "codex failed" {
        message = format!("{program} failed");
    }
    (code, message)
}

/// `message` without the `status <status> ` that was put before the text to classify it.
pub(crate) fn strip_status(message: String, status: Option<impl Display>) -> String {
    if let Some(s) = status
        && let Some(rest) = message.strip_prefix(&format!("status {s} "))
    {
        return rest.to_owned();
    }
    message
}

/// The usage of a turn: the totals, then one `by_model` entry per row (input, output, cache read,
/// cache write).
pub(crate) fn usage_report(rows: &[(String, [i64; 4])]) -> Value {
    let mut total = [0_i64; 4];
    let by_model: Vec<Value> = rows
        .iter()
        .map(|(model, u)| {
            for (t, d) in total.iter_mut().zip(u) {
                *t = t.saturating_add(*d);
            }
            json!({
                "model": model,
                "input_tokens": u[0],
                "output_tokens": u[1],
                "cache_read_tokens": u[2],
                "cache_write_tokens": u[3],
            })
        })
        .collect();
    json!({
        "input_tokens": total[0],
        "output_tokens": total[1],
        "cache_read_tokens": total[2],
        "cache_write_tokens": total[3],
        "by_model": by_model,
    })
}
