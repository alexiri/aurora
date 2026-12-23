//! (P6-DETAILS, C-1286) The lines of a subagent: those whose `parent_tool_use_id` names the call
//! that started it. They become **only** `detail` events. A subagent's words must never become the
//! turn's answer, its calls are not the turn's `tool.started` steps, and nothing it prints ends
//! the turn or counts its usage (the turn's `result` already does).

use serde_json::Value;

use crate::detail;
use crate::harness::HarnessEvent;

/// The details of one line of the subagent that the call `parent` started.
pub(super) fn details(v: &Value, parent: &str) -> Vec<HarnessEvent> {
    let mut out = Vec::new();
    let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) else {
        return out;
    };
    let message_id = v
        .pointer("/message/id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let kind = v.get("type").and_then(Value::as_str);
    for b in blocks {
        match (kind, b.get("type").and_then(Value::as_str)) {
            (Some("assistant"), Some("text")) => {
                if let Some(t) = b.get("text").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    out.push(detail::text(parent, message_id, t));
                }
            }
            (Some("assistant"), Some("thinking")) => {
                if let Some(t) = b.get("thinking").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    out.push(detail::thinking(Some(parent), t));
                }
            }
            (Some("assistant"), Some("tool_use")) => {
                let call_id = b.get("id").and_then(Value::as_str).unwrap_or_default();
                let name = b.get("name").and_then(Value::as_str).unwrap_or("tool");
                let input = b.get("input").unwrap_or(&Value::Null);
                let body = detail::input_text(name, input);
                out.push(detail::under(
                    detail::tool_input(call_id, name, &body),
                    parent,
                ));
                out.extend(prompt(call_id, name, input));
            }
            (Some("user"), Some("tool_result")) => {
                let call_id = b
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let ok = !b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                let text = detail::content_text(b.get("content").unwrap_or(&Value::Null));
                out.push(detail::under(
                    detail::tool_output(call_id, ok, &text),
                    parent,
                ));
            }
            _ => {}
        }
    }
    out
}

/// The task handed to a subagent, under the call that starts it (`None` for any other call).
pub(super) fn prompt(call_id: &str, name: &str, input: &Value) -> Option<HarnessEvent> {
    if !matches!(name, "Agent" | "Task") {
        return None;
    }
    let text = input.get("prompt").and_then(Value::as_str)?;
    (!text.is_empty()).then(|| detail::prompt(call_id, text))
}
