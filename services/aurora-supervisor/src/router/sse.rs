//! (P6-MIX-2, C-1212, D-528(g)) The one edit the router makes to a response, and only to a request it
//! routed to another key: where the answer names the real id it was sent, the harness id is put
//! back, so the harness's own per-model report names what it asked for. Everything else passes byte
//! for byte.
//!
//! (P6-MIX-4, C-1214) A stream that is to be translated is split into its events here
//! ([`Events`]); the translated one is framed by [`super::translate`].

use std::ops::Range;

use aurora_core::limits::{MODEL_ROUTER_BODY_MAX, MODEL_ROUTER_SSE_LINE_MAX};

use super::body::{Members, replace, span_in};

/// Splits a stream into the data of its events: the `data:` lines of one, joined with a newline,
/// end at a blank line. Event names and comments are dropped (each format names its events in the
/// data too). It holds one unfinished line and one unfinished event, each up to
/// `MODEL_ROUTER_BODY_MAX` (the last event of a Responses stream holds the whole answer).
#[derive(Default)]
pub struct Events {
    line: Vec<u8>,
    data: Option<String>,
}

impl Events {
    /// The data of the events that `chunk` completes, or `None` past the bound.
    pub fn push(&mut self, chunk: &[u8]) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            self.line.extend_from_slice(part);
            if self.line.len() > MODEL_ROUTER_BODY_MAX {
                return None;
            }
            if !part.ends_with(b"\n") {
                break;
            }
            let line = std::mem::take(&mut self.line);
            out.extend(self.take(&line));
            if self
                .data
                .as_ref()
                .is_some_and(|d| d.len() > MODEL_ROUTER_BODY_MAX)
            {
                return None;
            }
        }
        Some(out)
    }

    /// The data of an event the stream's end cut off before its blank line.
    pub fn finish(&mut self) -> Option<String> {
        let line = std::mem::take(&mut self.line);
        if !line.is_empty() {
            self.take(&line);
        }
        self.data.take()
    }

    /// One whole line: the finished event, when it is the blank line that ends one.
    fn take(&mut self, line: &[u8]) -> Option<String> {
        let line = String::from_utf8_lossy(line);
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return self.data.take();
        }
        if let Some(value) = line.strip_prefix("data:") {
            let value = value.strip_prefix(' ').unwrap_or(value);
            match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_owned()),
            }
        }
        None
    }
}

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
