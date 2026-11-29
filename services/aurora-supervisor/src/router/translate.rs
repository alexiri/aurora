//! (P6-MIX-4, `docs/12 §Model router`, C-1214, SEC-182 (5)) A key whose endpoint speaks another
//! format than the harness: the request goes out in the endpoint's format, to its inference path,
//! and the answer, whole or streamed, comes back in the harness's. The gateway sees an ordinary
//! request of that format.
//!
//! **The only module that calls `switchyard-translation`** (from crates.io, pinned exactly; it
//! needs `serde_json`'s `preserve_order`, D-530). Every call goes through [`call`]: the crate logs
//! raw stream events, so its calls run with no logger at all; a panic in it ends that request, not
//! the router, and its message is printed nowhere. An error or a panic of the crate can quote the
//! request or the answer, so none is ever logged or sent on.
//!
//! What the crate does not do is here: the paths and headers, the error bodies, the model list,
//! the framing of a stream, and refusing to make a stream that stopped short look finished.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Once;

use aurora_core::llm_classify::{LlmErrorClass, classify};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, StatusCode};
use serde_json::{Map, Value, json};
use switchyard_translation::{
    PreservationPolicy, StreamTranslationState, TranslationDiagnostic, TranslationEngine,
    TranslationError, TranslationPolicy, WireFormat,
};

use super::sse::Events;

const LOSSY_METRIC: &str = "aurora_supervisor_model_translation_lossy_total";
/// What stands where a key goes; the gateway puts the key there.
const PLACEHOLDER: &str = "aurora-placeholder";
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// How much of an error body is read, and how much of its words are passed on.
pub(super) const ERROR_BODY_MAX: usize = 64 * 1024;
const ERROR_MESSAGE_MAX: usize = 1024;
const ERROR_NAME_MAX: usize = 128;
/// Members of a Messages request that only Anthropic's API takes, or that say whose it is
/// (`metadata` holds the harness's account, device and session ids).
const ANTHROPIC_ONLY: [&str; 10] = [
    "metadata",
    "diagnostics",
    "context_management",
    "cache_control",
    "service_tier",
    "container",
    "inference_geo",
    "speed",
    "fallback_credit_token",
    "mcp_servers",
];
/// The first system block of Claude Code: a line about itself, meant for Anthropic.
const BILLING: &str = "x-anthropic-billing-header: ";

/// The three formats that can be translated: those that name the model in the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Messages,
    Chat,
    Responses,
}

impl Format {
    pub fn of(dialect: &str) -> Option<Self> {
        match dialect {
            "anthropic_messages" => Some(Self::Messages),
            "openai_chat" => Some(Self::Chat),
            "openai_responses" => Some(Self::Responses),
            _ => None,
        }
    }

    pub fn dialect(self) -> &'static str {
        match self {
            Self::Messages => "anthropic_messages",
            Self::Chat => "openai_chat",
            Self::Responses => "openai_responses",
        }
    }

    fn wire(self) -> WireFormat {
        match self {
            Self::Messages => WireFormat::AnthropicMessages,
            Self::Chat => WireFormat::OpenAiChat,
            Self::Responses => WireFormat::OpenAiResponses,
        }
    }

    /// Below the API root (`…/v1`).
    fn inference_path(self) -> &'static str {
        match self {
            Self::Messages => "/messages",
            Self::Chat => "/chat/completions",
            Self::Responses => "/responses",
        }
    }
}

/// The API root of an endpoint in `format` (`…/v1`), by the same rules the adapters that speak
/// that format give their own client: Anthropic's from the endpoint address (whose own `/v1`, if
/// it has one, is not written twice), OpenAI's from the placeholders (`OPENAI_BASE_URL`).
pub fn api_root(
    provider: &str,
    format: Format,
    base_url: &str,
    client_env: &[(String, String)],
) -> String {
    use crate::adapters::{codex, pi};
    match format {
        Format::Messages => {
            let base = pi::config::rendered_base(provider, format.dialect(), base_url, client_env);
            format!("{}/v1", base.trim_end_matches('/'))
        }
        Format::Chat | Format::Responses => {
            codex::config::rendered_base(provider, format.dialect(), base_url, client_env)
        }
    }
}

/// What a harness asked of a translated key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    Answer,
    Models,
}

/// A request or an answer that cannot be carried over. It holds no words: the crate's can quote
/// what it was given.
#[derive(Debug)]
pub enum Untranslatable {
    Invalid,
    /// The answer says the generation failed, and why: an error body in the harness's format.
    Failed(Vec<u8>),
}

thread_local! {
    /// Set while this thread is inside [`call`].
    static IN_A_CALL: Cell<bool> = const { Cell::new(false) };
}

/// Puts a panic hook in front of the process's own, once: it says nothing for a panic inside a
/// [`call`], and hands every other one on. (The hook runs on the panicking thread, before the
/// panic is caught.)
fn quiet_panics_in_calls() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let others = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !IN_A_CALL.get() {
                others(info);
            }
        }));
    });
}

/// One call into the crate: no logger, a panic caught and its message printed nowhere. `None` for
/// a panic, of which only the fact is logged.
fn call<T>(f: impl FnOnce() -> T) -> Option<T> {
    quiet_panics_in_calls();
    let before = IN_A_CALL.replace(true);
    let out = tracing::dispatcher::with_default(&tracing::Dispatch::none(), || {
        catch_unwind(AssertUnwindSafe(f)).ok()
    });
    IN_A_CALL.set(before);
    if out.is_none() {
        tracing::warn!("a translation stopped unexpectedly");
    }
    out
}

fn policy() -> TranslationPolicy {
    TranslationPolicy {
        // No copy of the source is kept: nothing here translates back to it.
        preservation: PreservationPolicy::Disabled,
        // The rest as the crate has it: lossy conversions allowed, and reported.
        ..TranslationPolicy::default()
    }
}

/// Counts what a conversion left out. Only how many: a diagnostic's words can quote content.
fn count_lossy(from: Format, to: Format, diagnostics: &[TranslationDiagnostic]) {
    let n = diagnostics.len() as u64;
    if n == 0 {
        return;
    }
    let (from, to) = (from.dialect(), to.dialect());
    metrics::counter!(LOSSY_METRIC, "from" => from, "to" => to).increment(n);
    tracing::debug!(from, to, count = n, "a translation left something out");
}

/// The two formats of one route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Translation {
    pub harness: Format,
    pub upstream: Format,
}

impl Translation {
    /// What this harness request is, or `None`: nothing else is sent to a translated key. The
    /// harness's paths are those below the address it was given, with or without `/v1`.
    pub fn ask(&self, method: &Method, path_and_query: &str) -> Option<Ask> {
        let path = path_and_query
            .split_once('?')
            .map_or(path_and_query, |(p, _)| p);
        let path = path.strip_prefix("/v1").unwrap_or(path);
        if method == Method::POST && path == self.harness.inference_path() {
            Some(Ask::Answer)
        } else if method == Method::GET && path == "/models" {
            Some(Ask::Models)
        } else {
            None
        }
    }

    /// The path below the endpoint's API root. Never taken from the harness's request.
    pub fn path(&self, ask: Ask) -> &'static str {
        match ask {
            Ask::Answer => self.upstream.inference_path(),
            Ask::Models => "/models",
        }
    }

    /// The headers of a request in the endpoint's format. None of the harness's own is passed on
    /// but its name: what is here is written here, and the gateway puts the key where the
    /// placeholder is.
    pub fn headers(&self, from: &HeaderMap, streamed: bool) -> HeaderMap {
        let mut out = HeaderMap::new();
        if let Some(agent) = from.get(header::USER_AGENT) {
            out.insert(header::USER_AGENT, agent.clone());
        }
        let accept = if streamed {
            "text/event-stream"
        } else {
            "application/json"
        };
        out.insert(header::ACCEPT, HeaderValue::from_static(accept));
        out.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        if self.upstream == Format::Messages {
            out.insert(
                "anthropic-version",
                HeaderValue::from_static(ANTHROPIC_VERSION),
            );
            out.insert("x-api-key", HeaderValue::from_static(PLACEHOLDER));
        } else {
            out.insert(
                header::AUTHORIZATION,
                HeaderValue::from_static("Bearer aurora-placeholder"),
            );
        }
        out
    }

    /// The request in the endpoint's format, and whether it asks for a stream.
    pub fn request(&self, body: &[u8]) -> Result<(Vec<u8>, bool), Untranslatable> {
        let mut body: Value = serde_json::from_slice(body).map_err(|_| Untranslatable::Invalid)?;
        let object = body.as_object_mut().ok_or(Untranslatable::Invalid)?;
        if self.harness == Format::Messages {
            without_anthropics_own(object);
        }
        let streamed = object.get("stream").and_then(Value::as_bool) == Some(true);
        let (from, to) = (self.harness, self.upstream);
        let out = call(|| {
            TranslationEngine::default().translate_request(from.wire(), to.wire(), &body, &policy())
        })
        .and_then(Result::ok)
        .ok_or(Untranslatable::Invalid)?;
        count_lossy(from, to, &out.diagnostics);
        let mut out = out.body;
        if let Some(object) = out.as_object_mut() {
            match to {
                // Without it a Chat stream reports no usage.
                Format::Chat if streamed => {
                    let options = object.entry("stream_options").or_insert_with(|| json!({}));
                    if let Some(options) = options.as_object_mut() {
                        options.insert("include_usage".into(), Value::Bool(true));
                    }
                }
                // The Responses API keeps what it is sent unless told not to.
                Format::Responses => {
                    object.insert("store".into(), Value::Bool(false));
                    // The crate names the tool on its output, which the API does not define.
                    let input = object.get_mut("input").and_then(Value::as_array_mut);
                    for item in input.into_iter().flatten() {
                        if item["type"] == "function_call_output"
                            && let Some(item) = item.as_object_mut()
                        {
                            item.remove("name");
                        }
                    }
                }
                _ => {}
            }
        }
        let out = serde_json::to_vec(&out).map_err(|_| Untranslatable::Invalid)?;
        Ok((out, streamed))
    }

    /// A whole answer, back in the harness's format.
    pub fn answer(&self, body: &[u8]) -> Result<Vec<u8>, Untranslatable> {
        let body: Value = serde_json::from_slice(body).map_err(|_| Untranslatable::Invalid)?;
        if !body.is_object() {
            return Err(Untranslatable::Invalid);
        }
        let (from, to) = (self.upstream, self.harness);
        let out = call(|| {
            TranslationEngine::default().translate_response(
                from.wire(),
                to.wire(),
                &body,
                &policy(),
            )
        })
        .ok_or(Untranslatable::Invalid)?;
        let out = out.map_err(|e| match e {
            TranslationError::UpstreamFailure { error } => Untranslatable::Failed(
                self.error_body(502, &Provider::of(&json!({ "error": error }))),
            ),
            _ => Untranslatable::Invalid,
        })?;
        count_lossy(from, to, &out.diagnostics);
        serde_json::to_vec(&out.body).map_err(|_| Untranslatable::Invalid)
    }

    /// The endpoint's model list in the shape the harness's format lists them.
    pub fn models(&self, body: &[u8]) -> Result<Vec<u8>, Untranslatable> {
        let body: Value = serde_json::from_slice(body).map_err(|_| Untranslatable::Invalid)?;
        let listed = body
            .get("data")
            .and_then(Value::as_array)
            .ok_or(Untranslatable::Invalid)?;
        let ids = listed.iter().filter_map(|m| {
            let id = m.get("id")?.as_str()?;
            let name = m.get("display_name").and_then(Value::as_str);
            Some((id, name.unwrap_or(id)))
        });
        let out = if self.harness == Format::Messages {
            let data: Vec<Value> = ids
                .map(|(id, name)| {
                    json!({"type": "model", "id": id, "display_name": name,
                           "created_at": "1970-01-01T00:00:00Z"})
                })
                .collect();
            let id_of = |m: Option<&Value>| m.map_or(Value::Null, |m| m["id"].clone());
            let (first, last) = (id_of(data.first()), id_of(data.last()));
            json!({"data": data, "has_more": false, "first_id": first, "last_id": last})
        } else {
            let data: Vec<Value> = ids
                .map(|(id, _)| json!({"id": id, "object": "model", "created": 0, "owned_by": ""}))
                .collect();
            json!({"object": "list", "data": data})
        };
        Ok(out.to_string().into_bytes())
    }

    /// An error answer in the harness's format, with the AI service's type, code and message.
    /// `None`: the gateway's own refusal, which passes as it is.
    pub fn error(&self, status: StatusCode, body: &[u8]) -> Option<Vec<u8>> {
        let status = status.as_u16();
        let said = match serde_json::from_slice::<Value>(body) {
            Ok(v) if is_gateway_refusal(&v) => return None,
            Ok(v) => Provider::of(&v),
            Err(_) => Provider::default(),
        };
        let said = if said.message.is_none() {
            let text = String::from_utf8_lossy(body);
            Provider {
                message: Some(text.trim().to_owned()).filter(|t| !t.is_empty()),
                ..said
            }
        } else {
            said
        };
        Some(self.error_body(status, &said))
    }

    fn error_body(&self, status: u16, said: &Provider) -> Vec<u8> {
        let kind = said
            .kind
            .clone()
            .unwrap_or_else(|| kind_of_status(status).to_owned());
        let mut error = Map::new();
        error.insert("type".into(), cut(&kind, ERROR_NAME_MAX).into());
        let message = said.message.as_deref().map_or_else(
            || "The AI service answered with an error.".to_owned(),
            |m| cut(m, ERROR_MESSAGE_MAX).to_owned(),
        );
        error.insert("message".into(), message.into());
        if let Some(code) = &said.code {
            error.insert("code".into(), cut(code, ERROR_NAME_MAX).into());
        }
        let body = if self.harness == Format::Messages {
            json!({"type": "error", "error": error})
        } else {
            json!({"error": error})
        };
        body.to_string().into_bytes()
    }

    pub fn stream(&self) -> Stream {
        Stream {
            translation: *self,
            engine: TranslationEngine::default(),
            state: StreamTranslationState::new(self.upstream.wire(), self.harness.wire()),
            events: Events::default(),
            complete: false,
            over: false,
        }
    }
}

/// What an AI service said went wrong, in whichever of the shapes it said it.
#[derive(Default)]
struct Provider {
    kind: Option<String>,
    code: Option<String>,
    message: Option<String>,
}

impl Provider {
    fn of(body: &Value) -> Self {
        let text = |v: Option<&Value>| match v {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Number(n)) => Some(n.to_string()),
            _ => None,
        };
        let error = body
            .get("error")
            .filter(|e| !e.is_null())
            .or_else(|| body.pointer("/response/error"))
            .filter(|e| !e.is_null());
        match error {
            Some(Value::String(message)) => Self {
                message: Some(message.clone()),
                ..Self::default()
            },
            Some(e) => Self {
                kind: text(e.get("type")),
                code: text(e.get("code")),
                message: text(e.get("message")),
            },
            // The error's members at the top (vLLM, a Responses `error` event), or a `detail`.
            None => Self {
                kind: text(body.get("type")).filter(|t| t != "error"),
                code: text(body.get("code")),
                message: text(body.get("message")).or_else(|| text(body.get("detail"))),
            },
        }
    }
}

/// The gateway's own refusal (`{"error":{"code","message","details"?}}`, with a code of its own
/// and no type): the adapters tell it by this shape, and it is not the AI service's to re-word.
fn is_gateway_refusal(body: &Value) -> bool {
    let Some(error) = body
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get("error"))
        .and_then(Value::as_object)
    else {
        return false;
    };
    let ours = |code: &str| {
        code.starts_with(|c: char| c.is_ascii_lowercase())
            && code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            // A provider's own error name is not one of the gateway's codes.
            && classify("", 0, Some(code)) == LlmErrorClass::Other
    };
    error.get("code").and_then(Value::as_str).is_some_and(ours)
        && error.get("message").is_some_and(Value::is_string)
        && error
            .keys()
            .all(|k| matches!(k.as_str(), "code" | "message" | "details"))
}

fn kind_of_status(status: u16) -> &'static str {
    match status {
        400 | 422 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        529 => "overloaded_error",
        _ => "api_error",
    }
}

/// `text` up to `max` bytes, cut between characters.
fn cut(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Takes out of a Messages request what only Anthropic's API takes. (Cache markers inside the
/// content have no place in the other formats and are not carried over.)
fn without_anthropics_own(request: &mut Map<String, Value>) {
    for member in ANTHROPIC_ONLY {
        request.remove(member);
    }
    if let Some(system) = request.get_mut("system").and_then(Value::as_array_mut) {
        system.retain(|block| {
            !block
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.starts_with(BILLING))
        });
    }
}

/// The stream broke: what the harness has is not the whole answer, and it is told so by the
/// stream breaking too.
#[derive(Debug, PartialEq, Eq)]
pub struct Broken;

/// A streamed answer, event by event, into the harness's format.
pub struct Stream {
    translation: Translation,
    engine: TranslationEngine,
    state: StreamTranslationState,
    events: Events,
    /// The endpoint's stream said how it ended.
    complete: bool,
    /// Nothing more is written: the harness has its end, or its error.
    over: bool,
}

impl Stream {
    /// Nothing more will be written.
    pub fn is_over(&self) -> bool {
        self.over
    }

    /// What the harness gets for the next bytes of the endpoint's stream.
    pub fn push(&mut self, chunk: &[u8]) -> (Vec<u8>, Option<Broken>) {
        let mut out = Vec::new();
        if self.over {
            return (out, None);
        }
        let Some(events) = self.events.push(chunk) else {
            self.over = true;
            return (out, Some(Broken));
        };
        for data in events {
            if let Err(broken) = self.event(&data, &mut out) {
                self.over = true;
                return (out, Some(broken));
            }
            if self.over {
                break;
            }
        }
        (out, None)
    }

    /// What is left once the endpoint's stream has closed. A stream that never said how it ended
    /// is broken: it is not closed as a finished answer.
    pub fn finish(&mut self) -> (Vec<u8>, Option<Broken>) {
        let mut out = Vec::new();
        if self.over {
            return (out, None);
        }
        if let Some(data) = self.events.finish()
            && let Err(broken) = self.event(&data, &mut out)
        {
            self.over = true;
            return (out, Some(broken));
        }
        if self.over {
            return (out, None);
        }
        if !self.complete {
            self.over = true;
            return (out, Some(Broken));
        }
        let ended = self.close(&mut out);
        (out, ended.err())
    }

    fn event(&mut self, data: &str, out: &mut Vec<u8>) -> Result<(), Broken> {
        if data == "[DONE]" {
            // A Chat stream's own end; the other formats do not send it.
            return if self.complete {
                self.close(out)
            } else {
                Err(Broken)
            };
        }
        let event: Value = serde_json::from_str(data).map_err(|_| Broken)?;
        if !event.is_object() {
            return Err(Broken);
        }
        let upstream = self.translation.upstream;
        let kind = event.get("type").and_then(Value::as_str);
        let failed = match upstream {
            Format::Messages => kind == Some("error"),
            Format::Chat => event.get("error").is_some_and(|e| !e.is_null()),
            Format::Responses => matches!(kind, Some("error" | "response.failed")),
        };
        if failed {
            self.error_event(&Provider::of(&event), out);
            self.over = true;
            return Ok(());
        }
        self.complete |= match upstream {
            Format::Messages => kind == Some("message_stop"),
            Format::Chat => event
                .get("choices")
                .and_then(Value::as_array)
                .is_some_and(|c| c.iter().any(|c| c["finish_reason"].is_string())),
            Format::Responses => {
                matches!(kind, Some("response.completed" | "response.incomplete"))
            }
        };
        let (from, to) = (upstream.wire(), self.translation.harness.wire());
        let (engine, state) = (&self.engine, &mut self.state);
        let events = call(|| engine.translate_event(state, from, to, &event))
            .and_then(Result::ok)
            .ok_or(Broken)?;
        for event in events {
            self.frame(&event, out);
        }
        // The crate made an error of it and writes nothing more.
        self.over |= self.state.errored;
        Ok(())
    }

    /// The end of a complete stream, as the harness's format ends one.
    fn close(&mut self, out: &mut Vec<u8>) -> Result<(), Broken> {
        self.over = true;
        let to = self.translation.harness.wire();
        let (engine, state) = (&self.engine, &mut self.state);
        let events = call(|| engine.finish_stream(state, to))
            .and_then(Result::ok)
            .ok_or(Broken)?;
        for event in events {
            self.frame(&event, out);
        }
        if self.translation.harness == Format::Chat && !self.state.errored {
            out.extend_from_slice(b"data: [DONE]\n\n");
        }
        Ok(())
    }

    /// An error inside the stream, in the harness's format. (The crate keeps only its message.)
    fn error_event(&self, said: &Provider, out: &mut Vec<u8>) {
        let known = |name: &&String| classify("", 0, Some(name)) != LlmErrorClass::Other;
        let kind = said
            .kind
            .as_ref()
            .or_else(|| said.code.as_ref().filter(known))
            .map_or("api_error", String::as_str);
        let kind = cut(kind, ERROR_NAME_MAX);
        let code = said.code.as_deref().map(|c| cut(c, ERROR_NAME_MAX));
        let message = cut(
            said.message
                .as_deref()
                .unwrap_or("The AI service answered with an error."),
            ERROR_MESSAGE_MAX,
        );
        let mut error = json!({"type": kind, "message": message});
        if let Some(code) = code {
            error["code"] = code.into();
        }
        let event = match self.translation.harness {
            Format::Messages => json!({"type": "error", "error": error}),
            Format::Chat => json!({"error": error}),
            Format::Responses => {
                // Codex reads the code.
                error["code"] = code.unwrap_or(kind).into();
                let id = self.state.message_id.as_deref().unwrap_or("resp_error");
                json!({"type": "response.failed",
                       "response": {"id": id, "object": "response", "status": "failed",
                                    "error": error}})
            }
        };
        self.frame(&event, out);
    }

    /// One event as the harness's format writes it: Messages and Responses name each, Chat sends
    /// `data:` lines only.
    fn frame(&self, event: &Value, out: &mut Vec<u8>) {
        if self.translation.harness != Format::Chat
            && let Some(kind) = event.get("type").and_then(Value::as_str)
            && !kind.contains(['\r', '\n'])
        {
            out.extend_from_slice(b"event: ");
            out.extend_from_slice(kind.as_bytes());
            out.push(b'\n');
        }
        out.extend_from_slice(b"data: ");
        out.extend_from_slice(event.to_string().as_bytes());
        out.extend_from_slice(b"\n\n");
    }
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// A panic's message can quote what was being translated, and Rust prints it before the panic
    /// is caught: inside a call nothing is told it. Every other panic is reported as before. (The
    /// test runner gives each test its own process, so the process's panic hook is this one's.)
    #[test]
    fn a_panic_inside_a_call_is_told_to_nobody_and_any_other_still_is() {
        let said: Arc<Mutex<Vec<String>>> = Arc::default();
        let heard = said.clone();
        std::panic::set_hook(Box::new(move |info| {
            heard.lock().unwrap().push(info.to_string());
        }));
        let inside = call(|| -> u8 { panic!("CANARY-content") });
        let after = catch_unwind(|| panic!("another-panic"));
        let fine = call(|| 7);
        let still = catch_unwind(|| panic!("a-third-panic"));
        drop(std::panic::take_hook());
        assert!(inside.is_none() && after.is_err() && still.is_err());
        assert_eq!(fine, Some(7));
        let said = said.lock().unwrap().join("\n");
        assert!(!said.contains("CANARY"), "{said}");
        for other in ["another-panic", "a-third-panic"] {
            assert!(said.contains(other), "{said}");
        }
    }
}
