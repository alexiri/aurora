//! (P6-MIX-4, C-1214, SEC-182 (5)) Translation in the router: each (harness, endpoint) pair of the
//! three formats against the stand-in for the session proxy. The goldens are in
//! `tests/fixtures/translation/`; `UPDATE_TRANSLATION_GOLDENS=1` writes them again, to be read
//! before they are committed.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;

const MESSAGES: &str = "anthropic_messages";
const CHAT: &str = "openai_chat";
const RESPONSES: &str = "openai_responses";
const FORMATS: [&str; 3] = [MESSAGES, CHAT, RESPONSES];

fn pairs() -> impl Iterator<Item = (&'static str, &'static str)> {
    FORMATS
        .into_iter()
        .flat_map(|a| FORMATS.into_iter().map(move |b| (a, b)))
        .filter(|(a, b)| a != b)
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/translation")
}

fn input(name: &str) -> String {
    std::fs::read_to_string(fixtures().join("inputs").join(name)).unwrap()
}

/// The endpoint address and the placeholders the API sends for a key on a `format` endpoint.
fn endpoint(format: &str) -> (&'static str, Vec<(String, String)>) {
    let env = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    match format {
        // With a `/v1` of its own, which the Anthropic form does without.
        MESSAGES => (
            "http://up.invalid/v1",
            env(&[("ANTHROPIC_BASE_URL", "http://up.invalid/v1")]),
        ),
        _ => (
            "http://up.invalid",
            env(&[
                ("OPENAI_BASE_URL", "http://up.invalid/v1"),
                ("OPENAI_API_KEY", "aurora-placeholder"),
            ]),
        ),
    }
}

/// A turn whose default key's endpoint speaks `upstream` to a harness that speaks `harness`.
fn translated(harness: &str, upstream: &str) -> ModelChoice {
    let mut m = choice(harness, vec![]);
    let (base, env) = endpoint(upstream);
    m.base_url = base.into();
    m.client_env = env;
    m.model = "the-model".into();
    m.upstream_dialect = Some(upstream.into());
    m
}

fn upstream_url(upstream: &str) -> &'static str {
    match upstream {
        MESSAGES => "http://up.invalid/v1/messages",
        CHAT => "http://up.invalid/v1/chat/completions",
        _ => "http://up.invalid/v1/responses",
    }
}

/// The path the harness of `format` asks for.
fn harness_path(format: &str) -> &'static str {
    match format {
        MESSAGES => "/v1/messages?beta=true",
        CHAT => "/v1/chat/completions",
        // Codex is given the whole API root, so it asks without `/v1`.
        _ => "/responses",
    }
}

/// `(event name, data)` of each event of a stream.
fn events(stream: &str) -> Vec<(Option<String>, String)> {
    stream
        .split("\n\n")
        .filter_map(|block| {
            let mut name = None;
            let mut data = Vec::new();
            for line in block.lines() {
                if let Some(v) = line.strip_prefix("event:") {
                    name = Some(v.trim().to_owned());
                } else if let Some(v) = line.strip_prefix("data:") {
                    data.push(v.trim_start().to_owned());
                }
            }
            (!data.is_empty()).then(|| (name, data.join("\n")))
        })
        .collect()
}

fn datas(stream: &str) -> Vec<Value> {
    events(stream)
        .iter()
        .filter(|(_, d)| d != "[DONE]")
        .map(|(_, d)| serde_json::from_str(d).unwrap())
        .collect()
}

fn golden(pair: &str, name: &str, got: &str) {
    let path = fixtures().join(pair).join(name);
    if std::env::var_os("UPDATE_TRANSLATION_GOLDENS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, got).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("no golden {path:?}"));
    if name.ends_with(".json") {
        let parse = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        assert_eq!(parse(got), parse(&want), "{pair}/{name}");
    } else {
        let parse = |s: &str| {
            events(s)
                .into_iter()
                .map(|(n, d)| {
                    (
                        n,
                        serde_json::from_str::<Value>(&d).unwrap_or(Value::String(d)),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(parse(got), parse(&want), "{pair}/{name}");
    }
}

fn pretty(v: &Value) -> String {
    format!("{}\n", serde_json::to_string_pretty(v).unwrap())
}

fn reply(status: u16, content_type: &'static str, body: &str) -> Reply {
    Reply {
        status,
        headers: vec![("content-type", content_type)],
        chunks: vec![body.as_bytes().to_vec()],
        stall: false,
    }
}

/// A stream cut into small chunks: lines and events arrive in pieces.
fn streamed_reply(body: &str) -> Reply {
    Reply {
        status: 200,
        headers: vec![("content-type", "text/event-stream; charset=utf-8")],
        chunks: body.as_bytes().chunks(37).map(<[u8]>::to_vec).collect(),
        stall: false,
    }
}

/// What the endpoint is asked: the request in its own format, to its own path.
fn assert_upstream_request(upstream: &str, body: &Value) {
    let text = body.to_string();
    assert_eq!(body["model"], "the-model", "{text}");
    assert_eq!(body["stream"], true, "{text}");
    assert!(text.contains("You are a helpful agent."), "{text}");
    assert!(text.contains("README.md"), "the tool's result: {text}");
    match upstream {
        CHAT => {
            assert_eq!(body["tools"][0]["function"]["name"], "Bash", "{text}");
            assert_eq!(body["stream_options"]["include_usage"], true, "{text}");
            let calls = body["messages"].as_array().unwrap();
            assert!(
                calls
                    .iter()
                    .any(|m| m["tool_calls"][0]["function"]["name"] == "Bash"),
                "{text}"
            );
            assert!(calls.iter().any(|m| m["role"] == "tool"), "{text}");
        }
        RESPONSES => {
            assert_eq!(body["tools"][0]["name"], "Bash", "{text}");
            assert_eq!(
                body["store"], false,
                "nothing is kept by the service: {text}"
            );
            let input = body["input"].as_array().unwrap();
            for kind in ["function_call", "function_call_output"] {
                assert!(input.iter().any(|i| i["type"] == kind), "{kind}: {text}");
            }
            // The Responses API's own members only: a tool's output names no tool.
            let output = input
                .iter()
                .find(|i| i["type"] == "function_call_output")
                .unwrap();
            assert_eq!(output.get("name"), None, "{text}");
        }
        _ => {
            assert_eq!(body["tools"][0]["name"], "Bash", "{text}");
            assert!(body["max_tokens"].as_u64().is_some_and(|n| n > 0), "{text}");
            for kind in ["\"tool_use\"", "\"tool_result\""] {
                assert!(text.contains(kind), "{kind}: {text}");
            }
        }
    }
}

/// A whole answer in the harness's format: the text, the tool call and the usage.
fn assert_harness_answer(harness: &str, body: &Value) {
    let text = body.to_string();
    assert!(text.contains("Reading it."), "{text}");
    assert!(text.contains("cat README.md"), "{text}");
    let usage = &body["usage"];
    match harness {
        MESSAGES => {
            assert_eq!(body["type"], "message", "{text}");
            assert_eq!(body["stop_reason"], "tool_use", "{text}");
            assert_eq!(usage["output_tokens"], 30, "{text}");
            assert_eq!(
                usage["input_tokens"].as_u64().unwrap()
                    + usage["cache_read_input_tokens"].as_u64().unwrap_or(0),
                160,
                "{text}"
            );
        }
        CHAT => {
            assert_eq!(body["choices"][0]["finish_reason"], "tool_calls", "{text}");
            assert_eq!(
                body["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "Bash",
                "{text}"
            );
            assert_eq!(usage["completion_tokens"], 30, "{text}");
            assert_eq!(usage["prompt_tokens"], 160, "{text}");
        }
        _ => {
            assert_eq!(body["status"], "completed", "{text}");
            let output = body["output"].as_array().unwrap();
            assert!(
                output
                    .iter()
                    .any(|i| i["type"] == "function_call" && i["name"] == "Bash"),
                "{text}"
            );
            assert_eq!(usage["output_tokens"], 30, "{text}");
            assert_eq!(usage["input_tokens"], 160, "{text}");
        }
    }
}

/// The streamed answer in the harness's framing: text, tool call, its end and the usage.
fn assert_harness_stream(harness: &str, stream: &str) {
    let all = events(stream);
    let data = datas(stream);
    let string = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let (said, called): (String, String) = data
        .iter()
        .map(|d| match harness {
            MESSAGES => (
                string(&d["delta"]["text"]),
                string(&d["delta"]["partial_json"]),
            ),
            CHAT => (
                string(&d["choices"][0]["delta"]["content"]),
                string(&d["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"]),
            ),
            _ => match d["type"].as_str() {
                Some("response.output_text.delta") => (string(&d["delta"]), String::new()),
                Some("response.function_call_arguments.delta") => {
                    (String::new(), string(&d["delta"]))
                }
                _ => (String::new(), String::new()),
            },
        })
        .fold((String::new(), String::new()), |mut a, (s, c)| {
            a.0.push_str(&s);
            a.1.push_str(&c);
            a
        });
    assert_eq!(said, "Reading it.", "{stream}");
    assert_eq!(called, r#"{"command":"cat README.md"}"#, "{stream}");
    match harness {
        MESSAGES => {
            // Every event is named after its type.
            for (name, d) in &all {
                let d: Value = serde_json::from_str(d).unwrap();
                assert_eq!(name.as_deref(), d["type"].as_str(), "{stream}");
            }
            assert_eq!(data.first().unwrap()["type"], "message_start", "{stream}");
            assert_eq!(data.last().unwrap()["type"], "message_stop", "{stream}");
            let delta = data.iter().find(|d| d["type"] == "message_delta").unwrap();
            assert_eq!(delta["delta"]["stop_reason"], "tool_use", "{stream}");
            assert_eq!(delta["usage"]["output_tokens"], 30, "{stream}");
        }
        CHAT => {
            assert!(all.iter().all(|(n, _)| n.is_none()), "{stream}");
            assert_eq!(all.last().unwrap().1, "[DONE]", "{stream}");
            assert!(
                data.iter()
                    .any(|d| d["choices"][0]["finish_reason"] == "tool_calls"),
                "{stream}"
            );
            assert!(
                data.iter().any(|d| d["usage"]["completion_tokens"] == 30),
                "{stream}"
            );
        }
        _ => {
            for (name, d) in &all {
                let d: Value = serde_json::from_str(d).unwrap();
                assert_eq!(name.as_deref(), d["type"].as_str(), "{stream}");
            }
            let last = data.last().unwrap();
            assert_eq!(last["type"], "response.completed", "{stream}");
            assert_eq!(last["response"]["usage"]["output_tokens"], 30, "{stream}");
        }
    }
}

async fn ask(r: &ModelRouter, harness: &str, body: &str) -> reqwest::Response {
    post(r, harness_path(harness), body).await
}

/// Request, buffered answer and stream of each of the six pairs.
#[tokio::test]
async fn each_pair_translates_the_request_the_answer_and_the_stream() {
    for (harness, upstream) in pairs() {
        let pair = format!("{harness}_to_{upstream}");
        let (r, p) = start(&translated(harness, upstream)).await;
        let request = input(&format!("{harness}.request.json"));

        p.set(streamed_reply(&input(&format!("{upstream}.stream.sse"))));
        let got = ask(&r, harness, &request).await;
        assert_eq!(got.status(), 200, "{pair}");
        assert!(
            got.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/event-stream"),
            "{pair}"
        );
        let stream = got.text().await.unwrap();
        let seen = p.requests();
        assert_eq!(seen.len(), 1, "{pair}");
        assert_eq!(seen[0].method, "POST", "{pair}");
        assert_eq!(seen[0].url, upstream_url(upstream), "{pair}");
        assert_eq!(
            seen[0].all("content-length"),
            [seen[0].body.len().to_string()],
            "{pair}"
        );
        let sent: Value = serde_json::from_slice(&seen[0].body).unwrap();
        assert_upstream_request(upstream, &sent);
        golden(&pair, "upstream_request.json", &pretty(&sent));
        assert_harness_stream(harness, &stream);
        golden(&pair, "stream.sse", &stream);

        let mut buffered: Value = serde_json::from_str(&request).unwrap();
        buffered["stream"] = json!(false);
        p.set(reply(
            200,
            "application/json",
            &input(&format!("{upstream}.response.json")),
        ));
        let got = ask(&r, harness, &buffered.to_string()).await;
        assert_eq!(got.status(), 200, "{pair}");
        let answer: Value = got.json().await.unwrap();
        assert_harness_answer(harness, &answer);
        golden(&pair, "response.json", &pretty(&answer));
    }
}

/// (D-530) Models fill a tool's arguments in the order of its schema: a translated tool keeps the
/// order the harness wrote its properties in, a translated call the order of its arguments, in the
/// request and in the answer. (Sorted maps would put `alpha` first.)
#[tokio::test]
async fn a_translated_tool_keeps_the_order_of_its_properties_and_arguments() {
    let schema = r#"{"type":"object","properties":{"zeta":{"type":"string"},"alpha":{"type":"string"}},"required":["zeta","alpha"]}"#;
    let arguments = r#"{"zeta":"1","alpha":"2"}"#;
    let (r, p) = start(&translated(MESSAGES, CHAT)).await;
    let answered = json!({"id": "c", "object": "chat.completion", "model": "the-model",
        "choices": [{"index": 0, "finish_reason": "tool_calls", "message": {"role": "assistant",
            "content": null, "tool_calls": [{"id": "call_2", "type": "function",
                "function": {"name": "T", "arguments": arguments}}]}}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}});
    p.set(reply(200, "application/json", &answered.to_string()));
    let request = format!(
        r#"{{"model":"the-model","max_tokens":5,"messages":[{{"role":"user","content":"go"}},{{"role":"assistant","content":[{{"type":"tool_use","id":"toolu_1","name":"T","input":{arguments}}}]}},{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}}]}}],"tools":[{{"name":"T","input_schema":{schema}}}]}}"#
    );
    let got = ask(&r, MESSAGES, &request).await;
    assert_eq!(got.status(), 200);
    let answer = got.text().await.unwrap();
    let sent = String::from_utf8(p.requests()[0].body.clone()).unwrap();
    assert!(
        sent.contains(&format!(r#""parameters":{schema}"#)),
        "{sent}"
    );
    let escaped = Value::from(arguments).to_string();
    assert!(
        sent.contains(&format!(r#""arguments":{escaped}"#)),
        "{sent}"
    );
    assert!(
        answer.contains(&format!(r#""input":{arguments}"#)),
        "{answer}"
    );
}

// ---------------------------------------------------------------- SEC-182 (5)

/// What the translated request may carry: nothing of the harness's own format or account.
#[tokio::test]
async fn a_translated_request_carries_none_of_the_harness_formats_own_headers() {
    for (harness, upstream) in pairs() {
        let (r, p) = start(&translated(harness, upstream)).await;
        p.set(reply(
            200,
            "application/json",
            &input(&format!("{upstream}.response.json")),
        ));
        let mut request = client()
            .post(format!("{}{}", r.url(), harness_path(harness)))
            .header("content-type", "application/json")
            .header("user-agent", "a-harness/1")
            .header("x-aurora-connection-id", TEAM_KEY.to_string());
        for name in [
            "authorization",
            "x-api-key",
            "api-key",
            "anthropic-version",
            "anthropic-beta",
            "openai-organization",
            "openai-project",
            "openai-beta",
            "x-claude-code-session-id",
            "x-stainless-os",
            "x-app",
            "session_id",
            "chatgpt-account-id",
            "cookie",
        ] {
            request = request.header(name, "CANARY-header");
        }
        let mut body: Value =
            serde_json::from_str(&input(&format!("{harness}.request.json"))).unwrap();
        body["stream"] = json!(false);
        let got = request.body(body.to_string()).send().await.unwrap();
        assert_eq!(got.status(), 200, "{harness} {upstream}");
        let seen = &p.requests()[0];
        let mut names: Vec<&str> = seen.headers.iter().map(|(k, _)| k.as_str()).collect();
        names.sort_unstable();
        let (credential, version): (&str, &[&str]) = if upstream == MESSAGES {
            ("x-api-key", &["anthropic-version"])
        } else {
            ("authorization", &[])
        };
        let mut want = vec![
            "accept",
            "content-length",
            "content-type",
            "host",
            "user-agent",
            "x-aurora-connection-id",
            credential,
        ];
        want.extend(version);
        want.sort_unstable();
        assert_eq!(names, want, "{harness} {upstream}: {seen:?}");
        if upstream == MESSAGES {
            assert_eq!(seen.all("x-api-key"), ["aurora-placeholder"]);
            assert_eq!(seen.all("anthropic-version"), ["2023-06-01"]);
        } else {
            assert_eq!(seen.all("authorization"), ["Bearer aurora-placeholder"]);
        }
        assert_eq!(
            seen.all("x-aurora-connection-id"),
            [DEFAULT_KEY.to_string()]
        );
        assert!(!format!("{seen:?}").contains("CANARY"), "{seen:?}");
    }
}

/// Anthropic's own parts and the account, device and session ids stay here, whether or not the
/// harness was told it talks to Anthropic's API.
#[tokio::test]
async fn a_translated_request_carries_none_of_anthropics_parts_or_ids() {
    for upstream in [CHAT, RESPONSES] {
        for first_party in [false, true] {
            let m = translated(MESSAGES, upstream);
            let proxy = Proxy::start().await;
            let t = Table::build(&m, &as_sent, first_party).unwrap();
            let r = ModelRouter::start(&settings(), &proxy.url, t)
                .await
                .unwrap();
            proxy.set(streamed_reply(&input(&format!("{upstream}.stream.sse"))));
            let got = ask(&r, MESSAGES, &input("anthropic_messages.request.json")).await;
            assert_eq!(got.status(), 200);
            got.bytes().await.unwrap();
            let sent = String::from_utf8(proxy.requests()[0].body.clone()).unwrap();
            for part in [
                "CANARY",
                "cache_control",
                "metadata",
                "user_id",
                "diagnostics",
                "billing",
                "context_management",
                "service_tier",
                "anthropic",
                "account_uuid",
            ] {
                assert!(
                    !sent.contains(part),
                    "{upstream} {first_party}: {part}: {sent}"
                );
            }
            assert!(sent.contains("You are a helpful agent."), "{sent}");
        }
    }
}

/// A member the clean-up reads, written twice, is refused for a translated key too.
#[tokio::test]
async fn a_translated_request_with_a_member_written_twice_is_refused() {
    let (r, p) = start(&translated(MESSAGES, CHAT)).await;
    for body in [
        r#"{"model":"m","model":"m","messages":[]}"#,
        r#"{"model":"m","metadata":{},"metadata":{"user_id":"x"},"messages":[]}"#,
        r#"{"model":"m","system":[],"system":[],"messages":[]}"#,
    ] {
        assert_eq!(ask(&r, MESSAGES, body).await.status(), 400, "{body}");
    }
    assert!(p.requests().is_empty());
}

// ---------------------------------------------------------------- routes

/// A size on a key in another format: translated, with the harness id back in the answer, beside a
/// default key that is not.
#[tokio::test]
async fn a_routed_size_is_translated_and_answers_by_the_harness_id() {
    let (base, env) = endpoint(CHAT);
    let mut other = route("team", TEAM_KEY, base, CHAT, &[]);
    other.client_env = env;
    let m = choice(MESSAGES, vec![other]);
    // The session's adapter does not speak the other format: its address form is not used for it.
    let render = |_: &str, dialect: &str, base: &str, _: &[(String, String)]| {
        assert_eq!(dialect, MESSAGES, "the harness's own format only");
        base.to_owned()
    };
    let proxy = Proxy::start().await;
    let t = Table::build(&m, &render, false).unwrap();
    let r = ModelRouter::start(&settings(), &proxy.url, t)
        .await
        .unwrap();

    let mut body: Value = serde_json::from_str(&input("anthropic_messages.request.json")).unwrap();
    body["model"] = json!("team:the-model");
    proxy.set(streamed_reply(&input("openai_chat.stream.sse")));
    let stream = ask(&r, MESSAGES, &body.to_string())
        .await
        .text()
        .await
        .unwrap();
    assert_harness_stream(MESSAGES, &stream);
    assert_eq!(
        datas(&stream)[0]["message"]["model"],
        "team:the-model",
        "{stream}"
    );
    let seen = proxy.requests();
    assert_eq!(seen[0].url, upstream_url(CHAT));
    assert_eq!(
        seen[0].all("x-aurora-connection-id"),
        [TEAM_KEY.to_string()]
    );
    let sent: Value = serde_json::from_slice(&seen[0].body).unwrap();
    assert_eq!(sent["model"], "the-model", "the real id");

    body["stream"] = json!(false);
    proxy.set(reply(
        200,
        "application/json",
        &input("openai_chat.response.json"),
    ));
    let answer: Value = ask(&r, MESSAGES, &body.to_string())
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(answer["model"], "team:the-model", "{answer}");

    // The default key speaks the harness's format: its request passes as it came.
    proxy.set(Reply::default());
    let plain = r#"{"model":"claude-x","metadata":{"user_id":"u"}}"#;
    assert_eq!(ask(&r, MESSAGES, plain).await.status(), 200);
    let last = proxy.requests().pop().unwrap();
    assert_eq!(last.url, "http://default.invalid/api/v1/messages?beta=true");
    assert_eq!(last.body, plain.as_bytes());
}

#[test]
fn a_format_that_cannot_be_translated_is_no_table() {
    for (harness, upstream) in [
        (MESSAGES, "anthropic_bedrock"),
        (MESSAGES, "anthropic_vertex"),
        ("anthropic_bedrock", CHAT),
        (MESSAGES, "something_else"),
    ] {
        assert!(
            Table::build(&translated(harness, upstream), &as_sent, false).is_err(),
            "{harness} {upstream}"
        );
    }
    // The same format named twice is no translation.
    let t = table(&translated(MESSAGES, MESSAGES));
    assert!(t.select(None).target.translation.is_none());
}

// ---------------------------------------------------------------- other paths

#[tokio::test]
async fn counting_tokens_for_an_openai_key_is_not_found_and_asks_nobody() {
    let mut m = translated(MESSAGES, CHAT);
    m.routes = Some(vec![route(
        "team",
        TEAM_KEY,
        "http://team.invalid",
        MESSAGES,
        &[],
    )]);
    let (r, p) = start(&m).await;
    let got = post(
        &r,
        "/v1/messages/count_tokens?beta=true",
        r#"{"model":"the-model","messages":[]}"#,
    )
    .await;
    assert_eq!(got.status(), 404);
    let body: Value = got.json().await.unwrap();
    assert_eq!(body["type"], "error", "{body}");
    assert_eq!(body["error"]["type"], "not_found_error", "{body}");
    assert!(p.requests().is_empty(), "nobody was asked");
    // A key that speaks the harness's format counts as before.
    let got = post(
        &r,
        "/v1/messages/count_tokens",
        r#"{"model":"team:m","messages":[]}"#,
    )
    .await;
    assert_eq!(got.status(), 200);
    assert_eq!(
        p.requests()[0].url,
        "http://team.invalid/v1/messages/count_tokens"
    );
}

#[tokio::test]
async fn the_model_list_is_the_endpoints_in_the_harness_formats_shape() {
    for (harness, upstream, path, answer) in [
        (
            MESSAGES,
            CHAT,
            "/v1/models?limit=5",
            json!({"object": "list", "data": [{"id": "gpt-a", "object": "model", "created": 1, "owned_by": "x"}]}),
        ),
        (
            RESPONSES,
            MESSAGES,
            "/models",
            json!({"data": [{"type": "model", "id": "gpt-a", "display_name": "A", "created_at": "2026-01-01T00:00:00Z"}], "has_more": false}),
        ),
    ] {
        let (r, p) = start(&translated(harness, upstream)).await;
        p.set(reply(200, "application/json", &answer.to_string()));
        let got = client()
            .get(format!("{}{path}", r.url()))
            .header("x-api-key", "CANARY")
            .send()
            .await
            .unwrap();
        assert_eq!(got.status(), 200);
        let list: Value = got.json().await.unwrap();
        assert_eq!(list["data"][0]["id"], "gpt-a", "{list}");
        if harness == MESSAGES {
            assert_eq!(list["data"][0]["type"], "model", "{list}");
            assert_eq!(list["has_more"], false, "{list}");
            assert_eq!(list["first_id"], "gpt-a", "{list}");
        } else {
            assert_eq!(list["object"], "list", "{list}");
            assert_eq!(list["data"][0]["object"], "model", "{list}");
        }
        let seen = &p.requests()[0];
        assert_eq!(seen.method, "GET");
        assert_eq!(seen.url, "http://up.invalid/v1/models");
        assert!(!format!("{seen:?}").contains("CANARY"), "{seen:?}");
    }
}

#[tokio::test]
async fn every_other_path_of_a_translated_key_is_not_found() {
    for (harness, upstream) in pairs() {
        let (r, p) = start(&translated(harness, upstream)).await;
        let other = FORMATS
            .into_iter()
            .filter(|f| *f != harness)
            .map(harness_path);
        for path in other.chain([
            "/v1/complete",
            "/v1/embeddings",
            "/v1/files",
            "/v1/messages/batches",
            "/v1/responses/compact",
            "/v1/v1/messages",
            "/model/info",
            "/",
        ]) {
            let got = post(&r, path, r#"{"model":"the-model"}"#).await;
            assert_eq!(got.status(), 404, "{harness} {upstream} {path}");
        }
        // The inference paths take a POST only.
        let got = client()
            .get(format!("{}{}", r.url(), harness_path(harness)))
            .send()
            .await
            .unwrap();
        assert_eq!(got.status(), 404, "{harness} {upstream}");
        assert!(p.requests().is_empty(), "{harness} {upstream}");
    }
}

// ---------------------------------------------------------------- errors

async fn error_of(
    harness: &str,
    upstream: &str,
    status: u16,
    kind: &'static str,
    body: &str,
) -> (u16, Option<String>, String) {
    let (r, p) = start(&translated(harness, upstream)).await;
    let mut answer = reply(status, kind, body);
    answer.headers.push(("retry-after", "7"));
    p.set(answer);
    let request = input(&format!("{harness}.request.json"));
    let got = ask(&r, harness, &request).await;
    let status = got.status().as_u16();
    let retry = got
        .headers()
        .get("retry-after")
        .map(|v| v.to_str().unwrap().to_owned());
    assert_eq!(p.requests().len(), 1, "nothing is retried");
    (status, retry, got.text().await.unwrap())
}

#[tokio::test]
async fn an_error_keeps_its_status_type_code_and_message_in_the_harness_shape() {
    let quota = r#"{"error":{"message":"You exceeded your current quota.","type":"insufficient_quota","param":null,"code":"insufficient_quota"}}"#;
    let (status, retry, body) = error_of(MESSAGES, CHAT, 429, "application/json", quota).await;
    assert_eq!((status, retry.as_deref()), (429, Some("7")));
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        v,
        json!({"type": "error", "error": {"type": "insufficient_quota", "code": "insufficient_quota", "message": "You exceeded your current quota."}})
    );
    // Claude Code reads it as the quota it is, not as a rate limit.
    let (code, _) = crate::adapters::claude_code::stream::classify_failure(
        Some(429),
        &format!("API Error: 429 {body}"),
        "error_during_execution",
    );
    assert_eq!(code, "provider_quota");

    let overloaded =
        r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;
    for harness in [CHAT, RESPONSES] {
        let (status, _, body) =
            error_of(harness, MESSAGES, 529, "application/json", overloaded).await;
        assert_eq!(status, 529);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            v,
            json!({"error": {"type": "overloaded_error", "message": "Overloaded"}}),
            "{harness}"
        );
    }
}

/// An error with no type of its own gets the one of its status; other shapes keep their words.
#[tokio::test]
async fn errors_of_other_shapes_keep_their_words() {
    for (status, body, want_type, want_code, want_message) in [
        (
            429,
            r#"{"error":{"code":"429","message":"Requests have exceeded the limit."}}"#,
            "rate_limit_error",
            Some("429"),
            "Requests have exceeded the limit.",
        ),
        (
            404,
            r#"{"error":{"code":"DeploymentNotFound","message":"No deployment."}}"#,
            "not_found_error",
            Some("DeploymentNotFound"),
            "No deployment.",
        ),
        (
            400,
            r#"{"object":"error","message":"Too long.","type":"BadRequestError","code":400}"#,
            "BadRequestError",
            Some("400"),
            "Too long.",
        ),
        (
            401,
            r#"{"error":"bad key"}"#,
            "authentication_error",
            None,
            "bad key",
        ),
        (
            422,
            r#"{"detail":"wrong"}"#,
            "invalid_request_error",
            None,
            "wrong",
        ),
        (
            503,
            "upstream is down",
            "api_error",
            None,
            "upstream is down",
        ),
    ] {
        let (got, _, text) = error_of(MESSAGES, CHAT, status, "application/json", body).await;
        assert_eq!(got, status, "{body}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["type"], "error", "{text}");
        assert_eq!(v["error"]["type"], want_type, "{body}: {text}");
        assert_eq!(v["error"]["code"].as_str(), want_code, "{body}: {text}");
        assert_eq!(v["error"]["message"], want_message, "{body}: {text}");
    }
}

#[tokio::test]
async fn an_error_answer_is_bounded() {
    let long = "é".repeat(5_000);
    for body in [
        long.clone(),
        json!({"error": {"message": long, "type": long, "code": long}}).to_string(),
        format!("{{\"error\":{{\"message\":\"{}\"}}}}", "x".repeat(3 << 20)),
    ] {
        let (status, _, text) = error_of(MESSAGES, CHAT, 500, "text/html", &body).await;
        assert_eq!(status, 500);
        assert!(text.len() < 2_000, "{} bytes", text.len());
        let v: Value = serde_json::from_str(&text).unwrap();
        assert!(
            v["error"]["message"].as_str().unwrap().len() <= 1024,
            "{text}"
        );
    }
}

/// The gateway's own refusal is not the AI service's: the adapters know it by its shape.
#[tokio::test]
async fn the_gateways_refusal_passes_as_it_is() {
    let envelope = r#"{"error":{"code":"credential_unavailable","message":"No credential.","details":{"kind":"llm_mint","reason":"mint_rejected"}}}"#;
    for (harness, upstream) in pairs() {
        let (status, _, body) =
            error_of(harness, upstream, 502, "application/json", envelope).await;
        assert_eq!(
            (status, body.as_str()),
            (502, envelope),
            "{harness} {upstream}"
        );
    }
}

/// An error inside a running stream reaches the harness in its own format, with the AI service's
/// type, code and message, and the stream does not end as if it had finished.
#[tokio::test]
async fn an_error_inside_a_stream_stays_the_error_it_is() {
    let chat = "data: {\"id\":\"c\",\"model\":\"the-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Rea\"}}]}\n\n\
                data: {\"error\":{\"message\":\"Quota spent.\",\"type\":\"insufficient_quota\",\"code\":\"insufficient_quota\"}}\n\n\
                data: [DONE]\n\n";
    let messages = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    let responses = "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"id\":\"r\",\"status\":\"failed\",\"error\":{\"code\":\"insufficient_quota\",\"message\":\"Quota spent.\"}}}\n\n";
    for (harness, upstream) in pairs() {
        let (sse, kind, message) = match upstream {
            CHAT => (chat, "insufficient_quota", "Quota spent."),
            MESSAGES => (messages, "overloaded_error", "Overloaded"),
            _ => (responses, "insufficient_quota", "Quota spent."),
        };
        let (r, p) = start(&translated(harness, upstream)).await;
        p.set(streamed_reply(sse));
        let text = ask(&r, harness, &input(&format!("{harness}.request.json")))
            .await
            .text()
            .await
            .unwrap();
        let last = datas(&text).pop().unwrap_or_default();
        let error = match harness {
            MESSAGES => {
                assert_eq!(last["type"], "error", "{upstream}: {text}");
                assert_eq!(events(&text).last().unwrap().0.as_deref(), Some("error"));
                &last["error"]
            }
            CHAT => &last["error"],
            _ => {
                assert_eq!(last["type"], "response.failed", "{upstream}: {text}");
                &last["response"]["error"]
            }
        };
        let named = [&error["type"], &error["code"]];
        assert!(
            named.iter().any(|n| *n == kind),
            "{harness} {upstream}: {text}"
        );
        assert_eq!(error["message"], message, "{harness} {upstream}: {text}");
        for ending in ["message_stop", "response.completed", "[DONE]"] {
            assert!(!text.contains(ending), "{harness} {upstream}: {text}");
        }
    }
}

/// A stream that stops short is not made to look finished.
#[tokio::test]
async fn a_stream_cut_short_does_not_end_as_if_finished() {
    for (harness, upstream) in pairs() {
        let whole = input(&format!("{upstream}.stream.sse"));
        let cut = &whole[..whole.find("Reading ").unwrap() + 200];
        let cut = &cut[..cut.rfind("\n\n").unwrap() + 2];
        let (r, p) = start(&translated(harness, upstream)).await;
        p.set(streamed_reply(cut));
        let got = ask(&r, harness, &input(&format!("{harness}.request.json"))).await;
        let mut body = got.bytes_stream();
        let (mut text, mut broke) = (Vec::new(), false);
        while let Some(chunk) = futures::StreamExt::next(&mut body).await {
            match chunk {
                Ok(c) => text.extend_from_slice(&c),
                Err(_) => broke = true,
            }
        }
        let text = String::from_utf8_lossy(&text);
        assert!(broke, "{harness} {upstream}: {text}");
        for ending in ["message_stop", "response.completed", "[DONE]"] {
            assert!(!text.contains(ending), "{harness} {upstream}: {text}");
        }
    }
}

// ---------------------------------------------------------------- how many answers at once

/// A translated answer is held and parsed here, so only so many are at once, whole or streamed:
/// the 17th waits until one is done. An answer that only passes through is not held back.
#[tokio::test]
async fn only_so_many_translated_answers_are_read_at_once_and_the_next_one_waits() {
    const AT_ONCE: usize = 16;
    let whole = input("openai_chat.response.json");
    let streamed = input("openai_chat.stream.sse");
    // An answer that has begun and does not end: half of a whole one, the first event of a stream.
    for (kind, begun) in [
        ("application/json", &whole[..whole.len() / 2]),
        (
            "text/event-stream",
            &streamed[..=streamed.find("\n\n").unwrap() + 1],
        ),
    ] {
        // The default key is translated; a second one speaks the harness's format.
        let mut m = translated(MESSAGES, CHAT);
        m.routes = Some(vec![route(
            "team",
            TEAM_KEY,
            "http://team.invalid",
            MESSAGES,
            &[],
        )]);
        let (r, p) = start(&m).await;
        let mut unfinished = reply(200, kind, begun);
        unfinished.stall = true;
        p.set(unfinished);
        let body = input("anthropic_messages.request.json");
        let request = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: l\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut held = Vec::new();
        for _ in 0..AT_ONCE {
            let mut s = TcpStream::connect(r.addr).await.unwrap();
            s.write_all(request.as_bytes()).await.unwrap();
            held.push(s);
        }
        for _ in 0..500 {
            if p.requests().len() >= AT_ONCE {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(p.requests().len(), AT_ONCE, "{kind}");
        tokio::time::sleep(Duration::from_millis(300)).await;

        // From here the endpoint answers whole and at once.
        p.set(reply(200, "application/json", &whole));
        let url = format!("{}/v1/messages", r.url());
        let seventeenth = tokio::spawn({
            let (url, body) = (url.clone(), body.clone());
            async move {
                let got = client().post(url).body(body).send().await.unwrap();
                (got.status().as_u16(), got.text().await.unwrap())
            }
        });
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(!seventeenth.is_finished(), "{kind}: it waits");

        // A key in the harness's own format is not held back by them.
        let native = tokio::time::timeout(
            Duration::from_secs(5),
            post(&r, "/v1/messages", r#"{"model":"team:m","messages":[]}"#),
        )
        .await
        .unwrap_or_else(|_| panic!("{kind}: the native request waited"));
        assert_eq!(native.status(), 200, "{kind}");

        // One of the held ones goes away: the 17th is answered.
        drop(held.pop());
        let (status, text) = tokio::time::timeout(Duration::from_secs(10), seventeenth)
            .await
            .unwrap_or_else(|_| panic!("{kind}: still waiting"))
            .unwrap();
        assert_eq!(status, 200, "{kind}: {text}");
        assert!(text.contains("Reading it."), "{kind}: {text}");
        drop(held);
    }
}

// ---------------------------------------------------------------- crafted input

#[tokio::test]
async fn a_crafted_request_or_answer_is_refused_and_the_next_one_works() {
    let deep = format!(
        "{{\"model\":\"m\",\"messages\":{}{}}}",
        "[".repeat(100_000),
        "]".repeat(100_000)
    );
    for (harness, upstream) in pairs() {
        let (r, p) = start(&translated(harness, upstream)).await;
        for body in [
            "",
            "not json",
            "null",
            "[]",
            "5",
            deep.as_str(),
            r#"{"model":"m","messages":5,"input":5}"#,
            r#"{"model":"m","messages":[{"role":"alien","content":1}],"input":[{"type":"message","role":"alien"}]}"#,
        ] {
            let status = ask(&r, harness, body).await.status().as_u16();
            // Refused, or sent on as a request the AI service can refuse itself.
            assert!(
                status == 400 || status == 200,
                "{harness} {upstream} {status}: {body:.80}"
            );
        }
        for (kind, answer) in [
            ("application/json", "not json".to_owned()),
            ("application/json", "[1,2]".to_owned()),
            ("text/plain", "hello".to_owned()),
            ("application/json", deep.clone()),
        ] {
            p.set(reply(200, kind, &answer));
            let got = ask(&r, harness, &input(&format!("{harness}.request.json"))).await;
            let status = got.status().as_u16();
            assert!(
                status == 502 || status == 200,
                "{harness} {upstream} {status}: {answer:.80}"
            );
            let _ = got.bytes().await;
        }
        for stream in [
            "data: not json\n\n",
            "data: [1]\n\ndata: null\n\ndata: {\"type\":5}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":18446744073709551615}]}}]}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":999999999,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"é\"}}\n\n",
        ] {
            p.set(streamed_reply(stream));
            // One that is unreadable from its first byte may break before its head is written:
            // the harness sees a dropped connection.
            let sent = client()
                .post(format!("{}{}", r.url(), harness_path(harness)))
                .body(input(&format!("{harness}.request.json")))
                .send()
                .await;
            if let Ok(got) = sent {
                let _ = got.bytes().await;
            }
        }
        p.set(streamed_reply(&input(&format!("{upstream}.stream.sse"))));
        let stream = ask(&r, harness, &input(&format!("{harness}.request.json")))
            .await
            .text()
            .await
            .unwrap();
        assert_harness_stream(harness, &stream);
    }
}

// ---------------------------------------------------------------- what is counted and logged

/// A lossy conversion is counted, and logged with the formats only.
#[tokio::test]
async fn a_lossy_conversion_is_counted_and_logged_without_content() {
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    let _recording = metrics::set_default_local_recorder(&recorder);
    let log = Captured::default();
    let writer = log.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .try_init()
        .expect("this test installs the process's logger");
    let (r, p) = start(&translated(MESSAGES, CHAT)).await;
    p.set(reply(
        200,
        "application/json",
        &input("openai_chat.response.json"),
    ));
    // A message that is no object cannot be carried over.
    let body = r#"{"model":"the-model","max_tokens":5,"messages":["CANARY-lossy",{"role":"user","content":"hi"}]}"#;
    assert_eq!(ask(&r, MESSAGES, body).await.status(), 200);
    let counted = handle.render();
    let line = counted
        .lines()
        .find(|l| l.starts_with("aurora_supervisor_model_translation_lossy_total{"))
        .unwrap_or_else(|| panic!("not counted: {counted}"));
    assert!(
        line.contains(r#"from="anthropic_messages""#) && line.contains(r#"to="openai_chat""#),
        "{line}"
    );
    let text = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    let ours = text
        .lines()
        .find(|l| l.contains("aurora_supervisor::router::translate"))
        .unwrap_or_else(|| panic!("not logged: {text}"));
    assert!(ours.contains("openai_chat"), "{ours}");
    for line in text.lines() {
        assert!(
            !(line.contains("CANARY") && line.contains("aurora_supervisor")),
            "{line}"
        );
        assert!(!line.contains("switchyard"), "{line}");
    }
}

/// (SEC-182 (5)) Every level of every crate, the translation crate's own lines included: no
/// request or answer content.
#[tokio::test]
async fn a_trace_log_of_translated_turns_holds_no_content() {
    let log = Captured::default();
    let writer = log.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .try_init()
        .expect("this test installs the process's logger");
    for (harness, upstream) in pairs() {
        let (r, p) = start(&translated(harness, upstream)).await;
        let request =
            input(&format!("{harness}.request.json")).replace("List the files.", "CANARY-asked");
        let stream = input(&format!("{upstream}.stream.sse"))
            .replace("Reading ", "CANARY-answered")
            .replace("cat README.md", "CANARY-called");
        p.set(streamed_reply(&stream));
        ask(&r, harness, &request).await.bytes().await.unwrap();
        let mut buffered: Value = serde_json::from_str(&request).unwrap();
        buffered["stream"] = json!(false);
        let answer =
            input(&format!("{upstream}.response.json")).replace("Reading it.", "CANARY-whole");
        p.set(reply(200, "application/json", &answer));
        ask(&r, harness, &buffered.to_string())
            .await
            .bytes()
            .await
            .unwrap();
        p.set(reply(
            400,
            "application/json",
            r#"{"error":{"message":"CANARY-error"}}"#,
        ));
        ask(&r, harness, &request).await.bytes().await.unwrap();
    }
    tracing::info!("capture-is-live");
    let text = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    assert!(text.contains("capture-is-live"), "the capture works");
    for line in text.lines() {
        // The test's own client and the stand-in upstream log what they are told to send.
        assert!(
            !(line.contains("CANARY")
                && (line.contains("aurora_supervisor") || line.contains("switchyard"))),
            "{line}"
        );
    }
}
