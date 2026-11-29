//! (P6-MIX-2, C-1212, D-528(g)) The one edit the router makes to a response, and only to a request it
//! routed to another key: where the answer names the real id it was sent, the harness id is put
//! back, so the harness's own per-model report names what it asked for. Everything else passes byte
//! for byte. P6-MIX-4 adds translation here.

use std::ops::Range;

use aurora_core::limits::MODEL_ROUTER_SSE_LINE_MAX;

use super::body::{Members, replace, span_in};

pub struct Restore {
    /// The harness's dialect: it says which field of a stream event names the model.
    pub dialect: String,
    /// The id the AI service was asked for.
    pub real: String,
    /// The id the harness asked for.
    pub harness: String,
}

/// The member `name` of the object `json` (the first, as it was borrowed from `json`).
fn member<'a>(json: &'a str, name: &str) -> Option<&'a str> {
    let Members(members) = serde_json::from_str::<Members<'a>>(json).ok()?;
    members
        .into_iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.get())
}

/// Where the string at `path` of the object `json` lies, when it is exactly `real`.
fn span_of(json: &str, path: &[&str], real: &str) -> Option<Range<usize>> {
    let mut at = json;
    for name in path {
        at = member(at, name)?;
    }
    (serde_json::from_str::<String>(at).ok()? == real).then(|| span_in(json.as_bytes(), at))
}

/// The JSON body with the harness id in its top-level `model`, or `None` when nothing changes.
pub fn json_body(restore: &Restore, body: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(body).ok()?;
    let span = span_of(text, &["model"], &restore.real)?;
    Some(replace(body, span, &restore.harness))
}

/// One stream line (with its end, if it has one), edited if it is the dialect's model field.
fn line(restore: &Restore, line: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(line).ok()?;
    let data = text.strip_prefix("data:")?.trim_start_matches(' ');
    let data = data.trim_end_matches(['\r', '\n']);
    let kind = || -> Option<String> { serde_json::from_str(member(data, "type")?).ok() };
    let path: &[&str] = match restore.dialect.as_str() {
        "anthropic_messages" if kind()? == "message_start" => &["message", "model"],
        "openai_chat" => &["model"],
        "openai_responses" if kind()?.starts_with("response.") => &["response", "model"],
        _ => return None,
    };
    let span = span_of(data, path, &restore.real)?;
    let offset = span_in(line, data).start;
    Some(replace(
        line,
        offset + span.start..offset + span.end,
        &restore.harness,
    ))
}

/// The stream editor: holds at most one unfinished line of up to `MODEL_ROUTER_SSE_LINE_MAX`; a
/// longer one passes as it arrives.
pub struct Lines {
    restore: Restore,
    held: Vec<u8>,
    /// Inside a line too long to edit.
    passing: bool,
}

impl Lines {
    pub fn new(restore: Restore) -> Self {
        Self {
            restore,
            held: Vec::new(),
            passing: false,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(chunk.len() + self.held.len());
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            let ends = part.ends_with(b"\n");
            if self.passing {
                out.extend_from_slice(part);
                self.passing = !ends;
                continue;
            }
            self.held.extend_from_slice(part);
            if self.held.len() > MODEL_ROUTER_SSE_LINE_MAX {
                out.append(&mut self.held);
                self.passing = !ends;
            } else if ends {
                match line(&self.restore, &self.held) {
                    Some(edited) => out.extend_from_slice(&edited),
                    None => out.extend_from_slice(&self.held),
                }
                self.held.clear();
            }
        }
        out
    }

    /// What is left when the stream ends in the middle of a line.
    pub fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.held)
    }
}
