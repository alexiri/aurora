//! (D-528(r), SEC-182) What only Anthropic's own API takes, taken out of a request that goes to
//! another provider's key. A harness told that its base URL is the Anthropic API (`claude-code`,
//! when any key of the turn is Anthropic's) sends these to every key, so an Anthropic key's
//! requests pass whole and the others lose exactly this.
//!
//! The lists are what claude-code 2.1.319 sends with that switch and not without it, found by
//! comparing every request both ways. `tests/model_router_cases` holds them to the pinned CLI: a
//! version bump that sends something new there fails it.
//!
//! One thing more is taken out whatever the switch makes of it: an account id. The CLI puts the id
//! of the account it is signed in to into `metadata.user_id`; no other provider is told it.
//!
//! A member this reads or edits must be written once. With two, one could pass unedited, or the
//! edits would cross: the request is refused, as one with two `model` members is.

use std::ops::Range;

use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use super::body::{Edit, Members, apply, span_in, string_at};

/// The betas the CLI sends any endpoint. **Only these** go to another provider's key, so a beta
/// this list does not know goes to Anthropic's alone. Without the switch the CLI leaves out
/// `prompt-caching-scope-2026-01-05`, `thinking-binding-controls-2026-08-01`,
/// `cache-diagnosis-2026-04-07`, with a bearer token `tool-provenance-2026-10-26`, and, on newer
/// models, `mid-conversation-system-clear-at-2026-08-21`.
const SHARED_BETAS: [&str; 10] = [
    "advanced-tool-use-2025-11-20",
    "claude-code-20250219",
    "context-1m-2025-08-07",
    "context-management-2025-06-27",
    "effort-2025-11-24",
    "interleaved-thinking-2025-05-14",
    "mid-conversation-tool-changes-2026-07-01",
    "per-turn-control-2026-07-01",
    "thinking-display-updates-2026-08-18",
    "thinking-token-count-2026-05-13",
];

/// The headers the CLI sends only to Anthropic's API.
const ONLY_HEADERS: [&str; 6] = [
    "x-client-request-id",
    "x-claude-code-prompt-id",
    "x-claude-code-request-class",
    "x-claude-code-sandy-plover",
    "x-claude-code-agent-type",
    "x-claude-code-prev-tool-durations",
];

/// The body member the CLI sends only to Anthropic's API (its prompt-cache diagnostics).
const ONLY_MEMBER: &str = "diagnostics";
/// The top-level members whose content or presence the clean-up changes.
const EDITED: [&str; 6] = [
    ONLY_MEMBER,
    "cache_control",
    "system",
    "tools",
    "messages",
    "metadata",
];

/// The first system block of the CLI is a line about itself. To Anthropic's API it also carries
/// values that change with every request, which another provider's prompt cache would pay for.
const BILLING: &str = "x-anthropic-billing-header: ";
/// What that line holds for any endpoint.
const SHARED_BILLING: [&str; 3] = ["cc_version", "cc_entrypoint", "cc_is_subagent"];

/// A member the clean-up reads or edits is written twice.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Twice;

/// Drops the headers, and the betas, that are Anthropic's alone.
pub(super) fn headers(headers: &mut HeaderMap) {
    for name in ONLY_HEADERS {
        headers.remove(name);
    }
    let beta = HeaderName::from_static("anthropic-beta");
    if !headers.contains_key(&beta) {
        return;
    }
    let kept: Vec<&str> = headers
        .get_all(&beta)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|b| SHARED_BETAS.contains(b))
        .collect();
    let kept = HeaderValue::from_str(&kept.join(","))
        .ok()
        .filter(|v| !v.is_empty());
    headers.remove(&beta);
    if let Some(kept) = kept {
        headers.insert(beta, kept);
    }
}

type List<'a> = [(std::borrow::Cow<'a, str>, &'a RawValue)];

/// The one member `name`, if there is one.
fn one<'a>(members: &List<'a>, name: &str) -> Result<Option<&'a RawValue>, Twice> {
    let mut found = members.iter().filter(|(k, _)| k == name).map(|(_, v)| *v);
    let first = found.next();
    match found.next() {
        None => Ok(first),
        Some(_) => Err(Twice),
    }
}

/// The one member `name` of `value`, if it is an object that has it.
fn member<'a>(value: &'a RawValue, name: &str) -> Result<Option<&'a RawValue>, Twice> {
    match serde_json::from_str::<Members<'a>>(value.get()) {
        Ok(Members(members)) => one(&members, name),
        Err(_) => Ok(None),
    }
}

fn items(value: Option<&RawValue>) -> Vec<&RawValue> {
    value
        .and_then(|v| serde_json::from_str(v.get()).ok())
        .unwrap_or_default()
}

/// The edits of a request body: the diagnostics member gone, every cache marker in its standard
/// form (no `scope`), the billing line as any endpoint gets it, no account id. Only the places the
/// Messages API defines are looked at: what a model or a tool wrote is data, whatever it looks
/// like. A body that is no JSON object needs none.
pub(super) fn body_edits(body: &[u8]) -> Result<Vec<Edit>, Twice> {
    let mut edits = Vec::new();
    let Ok(Members(members)) = serde_json::from_slice::<Members<'_>>(body) else {
        return Ok(edits);
    };
    for name in EDITED {
        one(&members, name)?;
    }
    for (i, (name, value)) in members.iter().enumerate() {
        match name.as_ref() {
            ONLY_MEMBER => edits.push((member_span(body, &members, i, value), Vec::new())),
            "cache_control" => standard_cache_marker(body, value, &mut edits)?,
            "system" => {
                for (n, block) in items(Some(value)).into_iter().enumerate() {
                    content_block(body, block, &mut edits)?;
                    if n == 0 {
                        billing_line(body, block, &mut edits)?;
                    }
                }
            }
            "tools" => {
                for tool in items(Some(value)) {
                    if let Some(marker) = member(tool, "cache_control")? {
                        standard_cache_marker(body, marker, &mut edits)?;
                    }
                }
            }
            "messages" => {
                for message in items(Some(value)) {
                    for block in items(member(message, "content")?) {
                        content_block(body, block, &mut edits)?;
                    }
                }
            }
            "metadata" => {
                if let Some(user_id) = member(value, "user_id")? {
                    no_account_id(body, user_id, &mut edits)?;
                }
            }
            _ => {}
        }
    }
    Ok(edits)
}

/// A content block's own marker and, for a tool's result, those of the blocks it holds.
fn content_block(body: &[u8], block: &RawValue, edits: &mut Vec<Edit>) -> Result<(), Twice> {
    if let Some(marker) = member(block, "cache_control")? {
        standard_cache_marker(body, marker, edits)?;
    }
    if member(block, "type")?.is_some_and(|t| t.get() == "\"tool_result\"") {
        for inner in items(member(block, "content")?) {
            if let Some(marker) = member(inner, "cache_control")? {
                standard_cache_marker(body, marker, edits)?;
            }
        }
    }
    Ok(())
}

/// A marker with a `scope` is written again without it (two `scope`s go as one does).
fn standard_cache_marker(
    body: &[u8],
    marker: &RawValue,
    edits: &mut Vec<Edit>,
) -> Result<(), Twice> {
    if let Ok(mut fields) = serde_json::from_str::<Map<String, Value>>(marker.get())
        && fields.remove("scope").is_some()
    {
        edits.push((
            span_in(body, marker.get()),
            Value::Object(fields).to_string().into_bytes(),
        ));
    }
    Ok(())
}

fn billing_line(body: &[u8], block: &RawValue, edits: &mut Vec<Edit>) -> Result<(), Twice> {
    let Some(raw) = member(block, "text")? else {
        return Ok(());
    };
    let Ok(text) = serde_json::from_str::<String>(raw.get()) else {
        return Ok(());
    };
    let Some(attributes) = text.strip_prefix(BILLING) else {
        return Ok(());
    };
    let kept: String = attributes
        .split(';')
        .map(str::trim)
        .filter(|a| {
            a.split_once('=')
                .is_some_and(|(k, _)| SHARED_BILLING.contains(&k))
        })
        .map(|a| format!("{a};"))
        .collect::<Vec<_>>()
        .join(" ");
    let line = format!("{BILLING}{kept}");
    if line != text {
        edits.push(string_at(span_in(body, raw.get()), &line));
    }
    Ok(())
}

/// `metadata.user_id` is a string that holds JSON. Its `account_uuid` is left empty, which is what
/// the CLI writes when it is signed in to no account; every other byte of it stays.
fn no_account_id(body: &[u8], user_id: &RawValue, edits: &mut Vec<Edit>) -> Result<(), Twice> {
    let Ok(inner) = serde_json::from_str::<String>(user_id.get()) else {
        return Ok(());
    };
    let Ok(Members(members)) = serde_json::from_str::<Members<'_>>(&inner) else {
        return Ok(());
    };
    let Some(account) = one(&members, "account_uuid")? else {
        return Ok(());
    };
    if account.get() == "\"\"" {
        return Ok(());
    }
    let blank = vec![(span_in(inner.as_bytes(), account.get()), b"\"\"".to_vec())];
    // One edit within the string it was found in: it cannot cross another.
    let blanked = apply(inner.as_bytes(), blank).and_then(|b| String::from_utf8(b).ok());
    if let Some(blanked) = blanked {
        edits.push(string_at(span_in(body, user_id.get()), &blanked));
    }
    Ok(())
}

/// The bytes that take member `i` of the top-level object out: from the end of the one before it,
/// or, for the first, up to and with the comma after it.
fn member_span(body: &[u8], members: &List<'_>, i: usize, value: &RawValue) -> Range<usize> {
    let end = span_in(body, value.get()).end;
    if let Some((_, before)) = i.checked_sub(1).and_then(|b| members.get(b)) {
        return span_in(body, before.get()).end..end;
    }
    let start = body.iter().position(|b| *b == b'{').map_or(0, |at| at + 1);
    let comma = (members.len() > 1)
        .then(|| body[end..].iter().position(|b| *b == b','))
        .flatten();
    start..comma.map_or(end, |at| end + at + 1)
}
