//! (P6-MIX-2, C-1212, SEC-182 (2), (4), (6)) The model router: its table, the one body edit, the
//! response edit and the listener, against a stand-in for the session proxy that records every
//! request it is handed.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use aurora_protocol::runner::{ModelChoice, ModelMeta, ModelRoleIds, ModelRoute};
use http_body_util::{BodyExt, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

use super::body::{Found, find_model, replace};
use super::sse::{Lines, Restore, json_body};
use super::*;

mod translate_tests;

const DEFAULT_KEY: Uuid = Uuid::from_u128(0xd);
const TEAM_KEY: Uuid = Uuid::from_u128(0x7);
const OWN_KEY: Uuid = Uuid::from_u128(0x9);

/// Some boot CA (it signs nothing the plain-HTTP tests meet).
fn some_ca() -> String {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    let key = KeyPair::generate().unwrap();
    let mut p = CertificateParams::default();
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.self_signed(&key).unwrap().pem()
}

fn route(prefix: &str, key: Uuid, base: &str, dialect: &str, models: &[&str]) -> ModelRoute {
    ModelRoute {
        prefix: prefix.into(),
        secret_id: key,
        endpoint_id: format!("{prefix}-endpoint"),
        provider: "litellm".into(),
        base_url: base.into(),
        dialect: dialect.into(),
        client_env: vec![],
        models: models.iter().map(|m| (*m).to_owned()).collect(),
    }
}

fn choice(dialect: &str, routes: Vec<ModelRoute>) -> ModelChoice {
    ModelChoice {
        provider: "litellm".into(),
        endpoint_id: "main".into(),
        base_url: "http://default.invalid/api".into(),
        dialect: dialect.into(),
        model: "claude-sonnet-4-5".into(),
        effort: "low".into(),
        client_env: vec![],
        roles: None,
        subagent_role: None,
        model_meta: None,
        routes: (!routes.is_empty()).then_some(routes),
        default_secret_id: Some(DEFAULT_KEY),
        upstream_dialect: None,
    }
}

fn two_keys(dialect: &str) -> ModelChoice {
    choice(
        dialect,
        vec![
            route("team", TEAM_KEY, "http://team.invalid/t", dialect, &["m-1"]),
            route("own", OWN_KEY, "http://own.invalid", dialect, &[]),
        ],
    )
}

fn as_sent(_: &str, _: &str, base: &str, _: &[(String, String)]) -> String {
    base.to_owned()
}

fn table(m: &ModelChoice) -> Table {
    Table::build(m, &as_sent, false).unwrap()
}

// ---------------------------------------------------------------- what anyone may read

/// The string literals of a source file outside its tests, with the line each starts on.
fn literals(source: &str) -> Vec<(usize, String)> {
    let source = source
        .split("\n#[cfg(test)]\nmod ")
        .next()
        .unwrap_or_default();
    let mut out = Vec::new();
    let mut open: Option<(usize, String)> = None;
    for (number, line) in source.lines().enumerate() {
        if open.is_none() && line.trim_start().starts_with("//") {
            continue;
        }
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            match (&mut open, c) {
                (Some((_, text)), '\\') => text.extend(chars.next()),
                (Some(_), '"') => out.extend(open.take()),
                (Some((_, text)), c) => text.push(c),
                (None, '"') => open = Some((number + 1, String::new())),
                // A character literal of a quote, and a trailing comment.
                (None, '\'') if chars.as_str().starts_with("\"'") => {
                    chars.nth(1);
                }
                (None, '/') if chars.as_str().starts_with('/') => break,
                (None, _) => {}
            }
        }
        if let Some((_, text)) = &mut open {
            text.push('\n');
        }
    }
    out
}

/// (D-528(p)) No string the supervisor could send to a person or an agent (a turn's error, a
/// refusal's body, the agent's instructions, a tool's output) names the router. What is left are
/// the metric's name and the fields of the operator's log lines.
#[test]
fn nothing_the_supervisor_could_send_names_the_router() {
    fn walk(dir: &std::path::Path, found: &mut Vec<String>, read: &mut usize) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, found, read);
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".rs") || name.ends_with("tests.rs") {
                continue;
            }
            *read += 1;
            for (line, text) in literals(&std::fs::read_to_string(&path).unwrap()) {
                if text.to_lowercase().contains("router")
                    && text != "aurora_supervisor_model_router_requests_total"
                {
                    found.push(format!("{}:{line}: {text}", path.display()));
                }
            }
        }
    }
    let (mut found, mut read) = (Vec::new(), 0);
    walk(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
        &mut read,
    );
    assert!(read > 40, "{read} files read");
    assert_eq!(found, Vec::<String>::new());
    // The scan sees what it must.
    assert_eq!(
        literals("let a = f(\"the router\"); // \"not this\"\nlet q = '\"';"),
        [(1, "the router".to_owned())]
    );
}

// ---------------------------------------------------------------- the table

#[test]
fn a_routes_prefix_is_a_reserved_namespace_listed_or_not() {
    let t = table(&two_keys("anthropic_messages"));
    for (asked, key, real) in [
        // listed, unlisted, empty and with further colons: all the route's.
        ("team:m-1", TEAM_KEY, Some("m-1")),
        ("team:never-listed", TEAM_KEY, Some("never-listed")),
        ("team:llama3:8b", TEAM_KEY, Some("llama3:8b")),
        ("team:", TEAM_KEY, Some("")),
        ("own:m-1", OWN_KEY, Some("m-1")),
        // not a route's `<prefix>:`: the default's, unchanged.
        ("llama3:8b", DEFAULT_KEY, None),
        ("teams:m-1", DEFAULT_KEY, None),
        ("team", DEFAULT_KEY, None),
        ("TEAM:m-1", DEFAULT_KEY, None),
        ("x:team:m-1", DEFAULT_KEY, None),
        ("claude-sonnet-4-5", DEFAULT_KEY, None),
    ] {
        let s = t.select(Some(asked));
        assert_eq!(s.target.secret_id, key, "{asked}");
        assert_eq!(
            s.rewrite,
            real.map(|r| (r, asked)),
            "{asked}: the rewrite is the real id for the harness id"
        );
    }
    assert_eq!(t.select(None).target.secret_id, DEFAULT_KEY);
}

#[test]
fn the_table_builds_each_route_url_with_the_adapters_function() {
    let render =
        |_: &str, dialect: &str, base: &str, _: &[(String, String)]| format!("{base}/{dialect}/");
    let t = Table::build(&two_keys("openai_chat"), &render, false).unwrap();
    assert_eq!(
        t.select(None).target.base,
        "http://default.invalid/api/openai_chat",
        "trailing slash trimmed"
    );
    assert_eq!(
        t.select(Some("team:m")).target.base,
        "http://team.invalid/t/openai_chat"
    );
}

#[test]
fn a_table_that_cannot_be_built_is_an_error() {
    let mut no_default = two_keys("openai_chat");
    no_default.default_secret_id = None;
    assert!(Table::build(&no_default, &as_sent, false).is_err());
    let render = |_: &str, _: &str, _: &str, _: &[(String, String)]| "not a url".to_owned();
    assert!(Table::build(&two_keys("openai_chat"), &render, false).is_err());
}

#[test]
fn the_direct_choice_keeps_the_default_keys_levels_only() {
    let mut m = two_keys("anthropic_messages");
    m.roles = Some(ModelRoleIds {
        large: Some("claude-opus-4-5".into()),
        medium: Some("team:m-1".into()),
        small: Some("llama3:8b".into()),
    });
    m.subagent_role = Some("medium".into());
    m.model_meta = Some(
        ["team:m-1", "llama3:8b"]
            .iter()
            .map(|id| ModelMeta {
                model: (*id).into(),
                context_window: Some(8_000),
                capabilities: vec![],
            })
            .collect(),
    );
    let d = direct_choice(&m);
    assert_eq!((d.default_secret_id, d.routes), (None, None));
    let roles = d.roles.unwrap();
    assert_eq!(roles.large.as_deref(), Some("claude-opus-4-5"));
    assert_eq!(roles.medium, None, "another key's level is left out");
    assert_eq!(roles.small.as_deref(), Some("llama3:8b"));
    assert_eq!(d.subagent_role, None, "it pointed at the level left out");
    let meta: Vec<_> = d.model_meta.unwrap().into_iter().map(|x| x.model).collect();
    assert_eq!(meta, ["llama3:8b"]);
    // A choice without a router is not touched.
    let mut plain = choice("anthropic_messages", vec![]);
    plain.default_secret_id = None;
    plain.subagent_role = Some("small".into());
    assert_eq!(direct_choice(&plain), plain);
}

// ---------------------------------------------------------------- the body

#[test]
fn only_the_model_changes_and_every_other_byte_stays() {
    let body = concat!(
        "{ \"messages\":[{\"model\":\"team:inner\",\"content\":\"é \\u00e9 \\\"model\\\"\"}] ,\n",
        "\t\"model\" : \"team:m-1\", \"n\": 1.50e1, \"max_tokens\":9007199254740993 }"
    );
    let Found::Model { value, span } = find_model(body.as_bytes()) else {
        panic!("a model was expected");
    };
    assert_eq!(value, "team:m-1");
    let out = replace(body.as_bytes(), span, "m-1");
    assert_eq!(
        String::from_utf8(out).unwrap(),
        body.replace("\"team:m-1\"", "\"m-1\"")
    );
}

#[test]
fn an_escaped_model_id_is_read_as_what_it_says() {
    let body = br#"{"model":"team:m-1"}"#;
    assert!(matches!(find_model(body), Found::Model { value, .. } if value == "team:m-1"));
}

#[test]
fn two_model_members_are_found_out_however_they_are_written() {
    for body in [
        &br#"{"model":"a","model":"b"}"#[..],
        br#"{"model":"team:a","x":1,"model":"b"}"#,
        br#"{"model":1,"model":"b"}"#,
    ] {
        assert_eq!(find_model(body), Found::Duplicate);
    }
}

#[test]
fn a_body_without_a_string_model_says_nothing() {
    for body in [
        &b""[..],
        b"not json",
        b"[{\"model\":\"team:a\"}]",
        b"{\"model\":5}",
        b"{\"model\":null}",
        b"{\"other\":\"team:a\"}",
        b"{\"model\":\"team:a\"} trailing",
        b"{\"model\":\"team:a\"",
    ] {
        assert_eq!(find_model(body), Found::Nothing, "{body:?}");
    }
}

// ---------------------------------------------------------------- the response edit

fn restore(dialect: &str) -> Restore {
    Restore {
        dialect: dialect.into(),
        real: "m-1".into(),
        harness: "team:m-1".into(),
    }
}

#[test]
fn a_json_answer_names_the_harness_id_again() {
    let body = br#"{"id":"x", "model" : "m-1","content":[{"model":"m-1"}]}"#;
    assert_eq!(
        json_body(&restore("anthropic_messages"), body).unwrap(),
        br#"{"id":"x", "model" : "team:m-1","content":[{"model":"m-1"}]}"#
    );
    // Another id (an alias the service resolved) is left as it came.
    assert_eq!(
        json_body(&restore("openai_chat"), br#"{"model":"m-1-20260101"}"#),
        None
    );
}

fn lines(dialect: &str, chunks: &[&str]) -> String {
    let mut l = Lines::new(restore(dialect));
    let mut out = Vec::new();
    for c in chunks {
        out.extend(l.push(c.as_bytes()));
    }
    out.extend(l.finish());
    String::from_utf8(out).unwrap()
}

#[test]
fn each_dialects_stream_field_is_restored_and_nothing_else() {
    for (dialect, line) in [
        (
            "anthropic_messages",
            r#"data: {"type":"message_start","message":{"id":"i","model":"m-1","content":[]}}"#,
        ),
        (
            "openai_chat",
            r#"data: {"id":"c","model":"m-1","choices":[{"delta":{"content":"\"model\":\"m-1\""}}]}"#,
        ),
        (
            "openai_responses",
            r#"data: {"type":"response.created","response":{"id":"r","model":"m-1"}}"#,
        ),
        (
            "openai_responses",
            r#"data:{"type":"response.completed","response":{"model":"m-1"}}"#,
        ),
    ] {
        let stream = format!("event: x\r\n{line}\r\n\r\ndata: [DONE]\n\n");
        let want = stream.replacen(r#""model":"m-1""#, r#""model":"team:m-1""#, 1);
        assert_eq!(lines(dialect, &[&stream]), want, "{dialect}");
        // Cut anywhere, the output is the same.
        for at in 0..stream.len() {
            let (a, b) = stream.split_at(at);
            assert_eq!(lines(dialect, &[a, b]), want, "{dialect} cut at {at}");
        }
    }
}

#[test]
fn another_dialects_field_is_not_restored() {
    let stream = "data: {\"type\":\"content_block_delta\",\"model\":\"m-1\"}\n\n";
    assert_eq!(lines("anthropic_messages", &[stream]), stream);
    let stream = "data: {\"type\":\"error\",\"response\":{\"model\":\"m-1\"}}\n\n";
    assert_eq!(lines("openai_responses", &[stream]), stream);
}

#[test]
fn complete_lines_are_not_held_back_and_a_long_line_passes_untouched() {
    let mut l = Lines::new(restore("openai_chat"));
    assert_eq!(
        l.push(b"data: {\"model\":\"m-1\"}\n\n"),
        b"data: {\"model\":\"team:m-1\"}\n\n"
    );
    let long = format!(
        "data: {{\"model\":\"m-1\",\"x\":\"{}\"}}\n",
        "a".repeat(aurora_core::limits::MODEL_ROUTER_SSE_LINE_MAX)
    );
    let mut out = Vec::new();
    for c in long.as_bytes().chunks(65_536) {
        out.extend(l.push(c));
    }
    assert!(out == long.as_bytes(), "passed as it is");
    // The next line is edited again.
    assert_eq!(
        l.push(b"data: {\"model\":\"m-1\"}\n"),
        b"data: {\"model\":\"team:m-1\"}\n"
    );
}

// ---------------------------------------------------------------- what only Anthropic's API takes

/// A default key on `anthropic` and a second one (`other:`) on LiteLLM, for a harness that sends
/// Anthropic's own parts to every key.
fn anthropic_and_another() -> ModelChoice {
    let mut m = choice(
        "anthropic_messages",
        vec![route(
            "other",
            TEAM_KEY,
            "http://other.invalid",
            "anthropic_messages",
            &[],
        )],
    );
    m.provider = "anthropic".into();
    m
}

async fn start_first_party(m: &ModelChoice) -> (ModelRouter, Proxy) {
    let proxy = Proxy::start().await;
    let t = Table::build(m, &as_sent, true).unwrap();
    let r = ModelRouter::start(&settings(), &proxy.url, t)
        .await
        .unwrap();
    (r, proxy)
}

/// Sends the same request to each key; returns what reached `(anthropic, the other)`.
async fn to_both(headers: &[(&str, &str)], body: &str) -> (Seen, Seen) {
    let (r, p) = start_first_party(&anthropic_and_another()).await;
    for model in ["claude-x", "other:claude-x"] {
        let mut req = client()
            .post(format!("{}/v1/messages", r.url()))
            .body(body.replace("MODEL", model));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        assert_eq!(req.send().await.unwrap().status(), 200);
    }
    let mut seen = p.requests();
    assert!(seen[0].url.starts_with("http://default.invalid/"));
    assert!(seen[1].url.starts_with("http://other.invalid/"));
    let other = seen.remove(1);
    (seen.remove(0), other)
}

const SHARED_BETAS: [&str; 10] = [
    "claude-code-20250219",
    "interleaved-thinking-2025-05-14",
    "context-management-2025-06-27",
    "context-1m-2025-08-07",
    "effort-2025-11-24",
    "advanced-tool-use-2025-11-20",
    "thinking-token-count-2026-05-13",
    "thinking-display-updates-2026-08-18",
    "mid-conversation-tool-changes-2026-07-01",
    "per-turn-control-2026-07-01",
];

#[tokio::test]
async fn only_an_anthropic_key_gets_anthropics_own_betas_and_unknown_ones() {
    for only in [
        "prompt-caching-scope-2026-01-05",
        "thinking-binding-controls-2026-08-01",
        "cache-diagnosis-2026-04-07",
        "tool-provenance-2026-10-26",
        "mid-conversation-system-clear-at-2026-08-21",
        "something-new-2027-01-01",
    ] {
        let sent = format!("{},{only},{}", SHARED_BETAS[0], SHARED_BETAS[1]);
        let (a, o) = to_both(&[("anthropic-beta", &sent)], r#"{"model":"MODEL"}"#).await;
        assert_eq!(a.all("anthropic-beta"), [sent.as_str()], "{only}");
        let kept = format!("{},{}", SHARED_BETAS[0], SHARED_BETAS[1]);
        assert_eq!(o.all("anthropic-beta"), [kept.as_str()], "{only}");
    }
    let all = SHARED_BETAS.join(",");
    let (_, o) = to_both(&[("anthropic-beta", &all)], r#"{"model":"MODEL"}"#).await;
    assert_eq!(o.all("anthropic-beta"), [all.as_str()], "the shared ones");
    // Nothing left: no empty header.
    let (_, o) = to_both(
        &[("anthropic-beta", "cache-diagnosis-2026-04-07")],
        r#"{"model":"MODEL"}"#,
    )
    .await;
    assert!(o.all("anthropic-beta").is_empty(), "{o:?}");
}

#[tokio::test]
async fn only_an_anthropic_key_gets_anthropics_own_headers() {
    for only in [
        "x-client-request-id",
        "x-claude-code-prompt-id",
        "x-claude-code-request-class",
        "x-claude-code-sandy-plover",
        "x-claude-code-agent-type",
        "x-claude-code-prev-tool-durations",
    ] {
        let sent = [
            (only, "v1"),
            ("x-claude-code-session-id", "s"),
            ("x-app", "cli"),
        ];
        let (a, o) = to_both(&sent, r#"{"model":"MODEL"}"#).await;
        assert_eq!(a.all(only), ["v1"], "{only}");
        assert!(o.all(only).is_empty(), "{only}: {o:?}");
        // What the CLI sends every endpoint stays.
        assert_eq!(o.all("x-claude-code-session-id"), ["s"]);
        assert_eq!(o.all("x-app"), ["cli"]);
    }
}

/// The other key's body for `body` (whose `MODEL` is the asked model); the Anthropic key's must be
/// the body as sent.
async fn other_body(body: &str) -> String {
    let (a, o) = to_both(&[], body).await;
    assert_eq!(
        String::from_utf8(a.body).unwrap(),
        body.replace("MODEL", "claude-x"),
        "Anthropic's key gets every byte"
    );
    assert_eq!(o.all("content-length"), [o.body.len().to_string()]);
    String::from_utf8(o.body).unwrap()
}

#[tokio::test]
async fn the_cache_diagnostics_member_stays_with_anthropic() {
    for (sent, other) in [
        (
            r#"{"model":"MODEL", "diagnostics":{"previous_message_id":null} ,"stream":true}"#,
            r#"{"model":"claude-x" ,"stream":true}"#,
        ),
        (
            r#"{ "diagnostics":{"previous_message_id":"m"}, "model":"MODEL","n":1.50e1}"#,
            r#"{ "model":"claude-x","n":1.50e1}"#,
        ),
        (
            r#"{"model":"MODEL","metadata":{"diagnostics":1},"diagnostics":{}}"#,
            r#"{"model":"claude-x","metadata":{"diagnostics":1}}"#,
        ),
    ] {
        assert_eq!(other_body(sent).await, other, "{sent}");
    }
}

#[tokio::test]
async fn the_cache_scope_becomes_the_standard_cache_marker_for_another_key() {
    let global = r#"{"type":"ephemeral","scope":"global"}"#;
    let plain = r#"{"type":"ephemeral"}"#;
    for place in [
        r#"{"model":"MODEL","system":[{"type":"text","text":"a"},{"type":"text","text":"b","cache_control":CC}]}"#,
        r#"{"model":"MODEL","tools":[{"name":"t","input_schema":{},"cache_control":CC}]}"#,
        r#"{"model":"MODEL","messages":[{"role":"user","content":[{"type":"text","text":"q","cache_control":CC}]}]}"#,
        r#"{"model":"MODEL","messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"i","content":[{"type":"text","text":"r","cache_control":CC}]}]}]}"#,
        r#"{"model":"MODEL","cache_control":CC,"messages":[{"role":"user","content":"plain text"}]}"#,
    ] {
        let sent = place.replace("CC", global);
        assert_eq!(
            other_body(&sent).await,
            place.replace("CC", plain).replace("MODEL", "claude-x")
        );
    }
    // A lifetime is the standard form's own.
    let out = other_body(
        r#"{"model":"MODEL","system":[{"type":"text","text":"a","cache_control":{"type":"ephemeral","ttl":"1h","scope":"global"}}]}"#,
    )
    .await;
    assert!(
        !out.contains("scope") && out.contains(r#""ttl":"1h""#),
        "{out}"
    );
    // What only looks like a marker, in what the model or a tool wrote, is data and stays.
    let data = r#"{"model":"MODEL","messages":[{"role":"assistant","content":[{"type":"tool_use","id":"i","name":"t","input":{"cache_control":{"type":"ephemeral","scope":"global"}}}]}],"tools":[{"name":"t","input_schema":{"properties":{"cache_control":{"scope":"global"}}}}]}"#;
    assert_eq!(other_body(data).await, data.replace("MODEL", "claude-x"));
}

#[tokio::test]
async fn the_billing_blocks_own_attributes_stay_with_anthropic() {
    let body = |block: &str| {
        format!(
            r#"{{"model":"MODEL","system":[{{"type":"text","text":"{block}"}},{{"type":"text","text":"x-anthropic-billing-header: cch=kept;"}}],"messages":[{{"role":"user","content":"x-anthropic-billing-header: cch=kept;"}}]}}"#
        )
    };
    let shared = "x-anthropic-billing-header: cc_version=2.1.319.340; cc_entrypoint=sdk-cli; cc_is_subagent=true;";
    for only in [
        "cch=57571",
        "cc_prompt_id=db0c50a8-c120-4aae-833a-74837ba6e5bb",
        "cc_turn_origin=sdk",
        "cc_prompt_index=0",
        "cc_turn_index=1",
        "cc_something_new=1",
    ] {
        let sent = body(&format!(
            "x-anthropic-billing-header: cc_version=2.1.319.340; cc_entrypoint=sdk-cli; {only}; cc_is_subagent=true;"
        ));
        assert_eq!(
            other_body(&sent).await,
            body(shared).replace("MODEL", "claude-x"),
            "{only}"
        );
    }
}

/// No account id reaches another provider, whatever the CLI put in `metadata.user_id` (a string
/// that holds JSON): claude-code fills `account_uuid` when it is signed in to an account.
#[tokio::test]
async fn another_provider_is_told_no_account_id() {
    let sent = r#"{"model":"MODEL","metadata":{"user_id":"{\"device_id\":\"d\",\"account_uuid\":\"aaaaaaaa-1111\",\"session_id\":\"s\"}"},"n":1}"#;
    let blank = r#"{"model":"claude-x","metadata":{"user_id":"{\"device_id\":\"d\",\"account_uuid\":\"\",\"session_id\":\"s\"}"},"n":1}"#;
    assert_eq!(other_body(sent).await, blank);
    // As the CLI sends it with no account, and ids that are not its JSON: untouched.
    for as_is in [
        r#"{"model":"MODEL","metadata":{"user_id":"{\"device_id\":\"d\",\"account_uuid\":\"\",\"session_id\":\"s\"}"}}"#,
        r#"{"model":"MODEL","metadata":{"user_id":"someone"}}"#,
        r#"{"model":"MODEL","metadata":{}}"#,
    ] {
        assert_eq!(other_body(as_is).await, as_is.replace("MODEL", "claude-x"));
    }
}

/// A member the clean-up edits, written twice, is not the router's to read either way: one copy
/// could pass unedited. Refused as two `model` members are, on a key that needs the clean-up.
#[tokio::test]
async fn a_member_the_clean_up_edits_written_twice_is_refused_for_another_provider() {
    let twice = [
        r#"{"diagnostics":1,"diagnostics":2,"model":"MODEL"}"#,
        r#"{"model":"MODEL","diagnostics":1,"diagnostics":2}"#,
        r#"{"model":"MODEL","cache_control":{},"cache_control":{"scope":"global"}}"#,
        r#"{"model":"MODEL","system":[],"system":[]}"#,
        r#"{"model":"MODEL","tools":[],"tools":[]}"#,
        r#"{"model":"MODEL","messages":[],"messages":[]}"#,
        r#"{"model":"MODEL","metadata":{},"metadata":{}}"#,
        r#"{"model":"MODEL","metadata":{"user_id":"a","user_id":"b"}}"#,
        r#"{"model":"MODEL","metadata":{"user_id":"{\"account_uuid\":\"\",\"account_uuid\":\"x\"}"}}"#,
        r#"{"model":"MODEL","system":[{"type":"text","text":"a","cache_control":{},"cache_control":{"scope":"global"}}]}"#,
        r#"{"model":"MODEL","system":[{"type":"text","text":"a","text":"b"}]}"#,
        r#"{"model":"MODEL","tools":[{"name":"t","cache_control":{},"cache_control":{}}]}"#,
        r#"{"model":"MODEL","messages":[{"role":"user","content":[],"content":[]}]}"#,
        r#"{"model":"MODEL","messages":[{"content":[{"type":"tool_result","type":"text"}]}]}"#,
        r#"{"model":"MODEL","messages":[{"content":[{"type":"tool_result","content":[],"content":[]}]}]}"#,
        r#"{"model":"MODEL","messages":[{"content":[{"type":"tool_result","content":[{"cache_control":{},"cache_control":{}}]}]}]}"#,
    ];
    let (r, p) = start_first_party(&anthropic_and_another()).await;
    for body in twice {
        let got = client()
            .post(format!("{}/v1/messages", r.url()))
            .body(body.replace("MODEL", "other:claude-x"))
            .send()
            .await
            .expect("an answer, not a dropped connection");
        assert_eq!(got.status(), 400, "{body}");
        assert!(got.text().await.unwrap().contains("invalid_request"));
    }
    assert!(p.requests().is_empty(), "{:?}", p.requests());
    // Anthropic's key gets the body as it came: nothing of it is edited.
    post(&r, "/v1/messages", &twice[0].replace("MODEL", "claude-x")).await;
    assert_eq!(p.requests().len(), 1);
}

#[test]
fn overlapping_edits_are_refused_and_never_made() {
    use super::body::apply;
    assert_eq!(
        apply(
            b"abcdef",
            vec![(3..4, b"D".to_vec()), (0..1, b"A".to_vec())]
        ),
        Some(b"AbcDef".to_vec())
    );
    // Touching is not overlapping.
    assert_eq!(
        apply(b"abcdef", vec![(0..2, vec![]), (2..4, vec![])]),
        Some(b"ef".to_vec())
    );
    for edits in [
        vec![(1..4, vec![]), (2..6, vec![])],
        vec![(1..4, vec![]), (1..4, vec![])],
        vec![(0..6, vec![]), (2..3, vec![])],
        vec![(4..9, vec![])],
    ] {
        assert_eq!(apply(b"abcdef", edits.clone()), None, "{edits:?}");
    }
}

/// With no Anthropic key behind it, or a harness that was not told it talks to Anthropic, nothing
/// is taken out: a request passes as it came.
#[tokio::test]
async fn without_the_switch_every_key_gets_the_request_as_it_came() {
    let (r, p) = start(&anthropic_and_another()).await;
    let body = r#"{"model":"other:claude-x","diagnostics":{},"system":[{"type":"text","text":"x-anthropic-billing-header: cch=1;","cache_control":{"type":"ephemeral","scope":"global"}}]}"#;
    client()
        .post(format!("{}/v1/messages", r.url()))
        .header("anthropic-beta", "something-new-2027-01-01")
        .header("x-client-request-id", "c")
        .body(body)
        .send()
        .await
        .unwrap();
    let s = &p.requests()[0];
    assert_eq!(s.body, body.replace("other:", "").as_bytes());
    assert_eq!(s.all("anthropic-beta"), ["something-new-2027-01-01"]);
    assert_eq!(s.all("x-client-request-id"), ["c"]);
}

/// A default key that is not Anthropic's is treated as any other such key.
#[tokio::test]
async fn a_default_on_another_provider_is_cleaned_too() {
    let mut m = anthropic_and_another();
    m.provider = "litellm".into();
    m.routes.as_mut().unwrap()[0].provider = "anthropic".into();
    let (r, p) = start_first_party(&m).await;
    for model in ["claude-x", "other:claude-x"] {
        client()
            .post(format!("{}/v1/messages", r.url()))
            .header("x-client-request-id", "c")
            .body(format!(r#"{{"model":"{model}","diagnostics":{{}}}}"#))
            .send()
            .await
            .unwrap();
    }
    let seen = p.requests();
    assert!(seen[0].all("x-client-request-id").is_empty());
    assert_eq!(seen[0].body, br#"{"model":"claude-x"}"#);
    assert_eq!(seen[1].all("x-client-request-id"), ["c"]);
    assert_eq!(seen[1].body, br#"{"model":"claude-x","diagnostics":{}}"#);
}

// ---------------------------------------------------------------- the listener

/// One request the stand-in for the session proxy was handed (absolute form).
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Seen {
    fn all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<(&'static str, &'static str)>,
    chunks: Vec<Vec<u8>>,
    /// Never ends the body; with no chunks, never answers at all.
    stall: bool,
}

impl Default for Reply {
    fn default() -> Self {
        Self {
            status: 200,
            headers: vec![("content-type", "application/json")],
            chunks: vec![b"{\"ok\":true}".to_vec()],
            stall: false,
        }
    }
}

#[derive(Clone)]
struct Proxy {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    reply: Arc<Mutex<Reply>>,
    /// Requests the stand-in saw go away before it finished answering.
    dropped: Arc<std::sync::atomic::AtomicUsize>,
}

struct OnDrop(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for OnDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Proxy {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let me = Proxy {
            url: format!("http://{}", listener.local_addr().unwrap()),
            seen: Arc::default(),
            reply: Arc::default(),
            dropped: Arc::default(),
        };
        let p = me.clone();
        tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let p = p.clone();
                tokio::spawn(async move {
                    let svc = hyper::service::service_fn(move |r| p.clone().answer(r));
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(tcp), svc)
                        .await;
                });
            }
        });
        me
    }

    async fn answer(
        self,
        req: Request<Incoming>,
    ) -> Result<Response<UnsyncBoxBody<Bytes, std::io::Error>>, std::convert::Infallible> {
        let (parts, body) = req.into_parts();
        let body = body.collect().await.unwrap().to_bytes().to_vec();
        self.seen.lock().unwrap().push(Seen {
            method: parts.method.to_string(),
            url: parts.uri.to_string(),
            headers: parts
                .headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("?").to_owned()))
                .collect(),
            body,
        });
        let reply = self.reply.lock().unwrap().clone();
        let guard = reply.stall.then(|| OnDrop(self.dropped.clone()));
        if reply.stall && reply.chunks.is_empty() {
            std::future::pending::<()>().await;
        }
        let chunks = futures::stream::iter(reply.chunks)
            .map(|c| Ok::<_, std::io::Error>(Frame::data(Bytes::from(c))));
        let tail = futures::stream::unfold(guard, |guard| async move {
            if guard.is_some() {
                std::future::pending::<()>().await;
            }
            None::<(Result<Frame<Bytes>, std::io::Error>, Option<OnDrop>)>
        });
        let mut r = Response::builder().status(reply.status);
        for (k, v) in reply.headers {
            r = r.header(k, v);
        }
        Ok(r.body(BodyExt::boxed_unsync(StreamBody::new(
            chunks.chain(tail).boxed(),
        )))
        .unwrap())
    }

    fn requests(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn set(&self, reply: Reply) {
        *self.reply.lock().unwrap() = reply;
    }
}

fn settings() -> RouterSettings {
    RouterSettings {
        port: 0,
        ca_pem: some_ca(),
        faults: None,
    }
}

async fn start(m: &ModelChoice) -> (ModelRouter, Proxy) {
    let proxy = Proxy::start().await;
    let r = ModelRouter::start(&settings(), &proxy.url, table(m))
        .await
        .unwrap();
    (r, proxy)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn post(r: &ModelRouter, path: &str, body: &str) -> reqwest::Response {
    client()
        .post(format!("{}{path}", r.url()))
        .header("content-type", "application/json")
        .body(body.to_owned())
        .send()
        .await
        .unwrap()
}

/// A request written as bytes (what an HTTP client library would normalise away).
async fn raw(r: &ModelRouter, request: &str) -> String {
    let mut s = TcpStream::connect(r.addr).await.unwrap();
    s.write_all(request.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

#[tokio::test]
async fn it_listens_on_loopback_only() {
    let (r, _p) = start(&two_keys("anthropic_messages")).await;
    assert_eq!(r.addr.ip(), std::net::IpAddr::from([127, 0, 0, 1]));
    assert!(r.url().starts_with("http://127.0.0.1:"));
}

#[tokio::test]
async fn a_request_on_the_default_key_passes_with_its_key_named_and_client_headers_replaced() {
    let (r, p) = start(&two_keys("anthropic_messages")).await;
    let body = "{ \"model\":\"llama3:8b\", \"stream\":true }";
    let answer = client()
        .post(format!("{}/v1/messages?beta=true", r.url()))
        .header("x-aurora-connection-id", TEAM_KEY.to_string())
        .header("x-aurora-anything", "1")
        .header("proxy-authorization", "Basic Zm9yZ2Vk")
        .header("proxy-connection", "keep-alive")
        .header("connection", "x-hop")
        .header("x-hop", "1")
        .header("te", "trailers")
        .header("anthropic-beta", "a-beta")
        .header("x-api-key", "aurora-placeholder")
        .header("accept-encoding", "gzip")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 200);
    let seen = p.requests();
    assert_eq!(seen.len(), 1);
    let s = &seen[0];
    assert_eq!(s.method, "POST");
    assert_eq!(s.url, "http://default.invalid/api/v1/messages?beta=true");
    assert_eq!(s.all("x-aurora-connection-id"), [DEFAULT_KEY.to_string()]);
    for gone in [
        "x-aurora-anything",
        "proxy-authorization",
        "proxy-connection",
        "x-hop",
        "te",
    ] {
        assert!(s.all(gone).is_empty(), "{gone}: {s:?}");
    }
    assert_eq!(s.all("anthropic-beta"), ["a-beta"]);
    assert_eq!(s.all("x-api-key"), ["aurora-placeholder"]);
    assert_eq!(s.all("accept-encoding"), ["gzip"], "the default's pass");
    assert_eq!(s.all("content-length"), [body.len().to_string()]);
    assert_eq!(s.body, body.as_bytes());
}

#[tokio::test]
async fn a_prefixed_model_goes_to_that_key_as_the_real_id() {
    let (r, p) = start(&two_keys("anthropic_messages")).await;
    let answer = client()
        .post(format!("{}/v1/messages", r.url()))
        .header("accept-encoding", "gzip")
        .body("{\"max_tokens\":1,\"model\":\"team:claude-opus-4-5\"}")
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 200);
    let s = &p.requests()[0];
    assert_eq!(s.url, "http://team.invalid/t/v1/messages");
    assert_eq!(s.all("x-aurora-connection-id"), [TEAM_KEY.to_string()]);
    assert_eq!(s.body, b"{\"max_tokens\":1,\"model\":\"claude-opus-4-5\"}");
    assert_eq!(s.all("content-length"), [s.body.len().to_string()]);
    // The response is edited, so it is asked for plain.
    assert!(s.all("accept-encoding").is_empty(), "{s:?}");
}

#[tokio::test]
async fn requests_without_a_model_go_to_the_default() {
    let (r, p) = start(&two_keys("openai_chat")).await;
    let got = client()
        .get(format!("{}/v1/models?limit=1", r.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(got.status(), 200);
    post(&r, "/v1/messages/count_tokens", "not json").await;
    let seen = p.requests();
    assert_eq!(seen[0].url, "http://default.invalid/api/v1/models?limit=1");
    assert_eq!(seen[0].method, "GET");
    assert!(seen[0].body.is_empty());
    assert_eq!(seen[1].body, b"not json");
    for s in seen {
        assert_eq!(s.all("x-aurora-connection-id"), [DEFAULT_KEY.to_string()]);
    }
}

#[tokio::test]
async fn one_connection_carries_more_than_one_request() {
    let (r, p) = start(&two_keys("openai_chat")).await;
    let mut s = TcpStream::connect(r.addr).await.unwrap();
    for model in ["a", "team:b"] {
        let body = format!("{{\"model\":\"{model}\"}}");
        let req = format!(
            "POST /v1/x HTTP/1.1\r\nHost: l\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut got = Vec::new();
        let mut chunk = [0u8; 4096];
        while !String::from_utf8_lossy(&got).contains("{\"ok\":true}") {
            let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut chunk))
                .await
                .expect("an answer")
                .unwrap();
            assert!(n > 0, "the connection closed");
            got.extend_from_slice(&chunk[..n]);
        }
    }
    assert_eq!(p.requests().len(), 2);
}

#[tokio::test]
async fn an_upstream_error_reaches_the_harness_as_it_came_and_is_not_retried() {
    let (r, p) = start(&two_keys("anthropic_messages")).await;
    let body =
        br#"{"type":"error","error":{"type":"rate_limit_error","message":"m-1"},"model":"m-1"}"#;
    for status in [401u16, 429, 529] {
        p.set(Reply {
            status,
            headers: vec![("content-type", "application/json"), ("retry-after", "7")],
            chunks: vec![body.to_vec()],
            stall: false,
        });
        let got = post(&r, "/v1/messages", r#"{"model":"team:m-1"}"#).await;
        assert_eq!(got.status().as_u16(), status);
        assert_eq!(got.headers()["retry-after"], "7");
        assert_eq!(&got.bytes().await.unwrap()[..], body);
    }
    assert_eq!(
        p.requests().len(),
        3,
        "one each: the router retries nothing"
    );
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let (r, p) = start(&two_keys("openai_chat")).await;
    p.set(Reply {
        status: 307,
        headers: vec![("location", "http://elsewhere.invalid/steal")],
        chunks: vec![],
        stall: false,
    });
    let got = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .post(format!("{}/v1/x", r.url()))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(got.status(), 307);
    assert_eq!(p.requests().len(), 1);
}

#[tokio::test]
async fn only_a_routed_answer_names_the_harness_id_again() {
    let (r, p) = start(&two_keys("anthropic_messages")).await;
    let sse = b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"m-1\"}}\n\n".to_vec();
    p.set(Reply {
        status: 200,
        headers: vec![("content-type", "text/event-stream; charset=utf-8")],
        chunks: vec![sse[..20].to_vec(), sse[20..].to_vec()],
        stall: false,
    });
    let got = post(&r, "/v1/messages", r#"{"model":"team:m-1"}"#).await;
    assert_eq!(
        got.text().await.unwrap(),
        "data: {\"type\":\"message_start\",\"message\":{\"model\":\"team:m-1\"}}\n\n"
    );
    let got = post(&r, "/v1/messages", r#"{"model":"m-1"}"#).await;
    assert_eq!(&got.bytes().await.unwrap()[..], &sse[..], "the default's");
    p.set(Reply {
        chunks: vec![br#"{"model":"m-1","input_tokens":1}"#.to_vec()],
        ..Reply::default()
    });
    let got = post(&r, "/v1/messages", r#"{"model":"team:m-1"}"#).await;
    assert_eq!(got.content_length(), Some(37));
    assert_eq!(
        got.text().await.unwrap(),
        r#"{"model":"team:m-1","input_tokens":1}"#
    );
}

#[tokio::test]
async fn a_stream_is_passed_on_as_it_arrives() {
    let (r, p) = start(&two_keys("openai_chat")).await;
    p.set(Reply {
        headers: vec![("content-type", "text/event-stream")],
        chunks: vec![b"data: {\"model\":\"m-1\"}\n\n".to_vec()],
        stall: true,
        status: 200,
    });
    for model in ["team:m-1", "m-1"] {
        let mut got = post(&r, "/v1/x", &format!("{{\"model\":\"{model}\"}}")).await;
        let first = tokio::time::timeout(Duration::from_secs(5), got.chunk())
            .await
            .expect("the first event must not wait for the end of the stream")
            .unwrap()
            .unwrap();
        assert!(first.starts_with(b"data: "));
    }
}

#[tokio::test]
async fn a_client_that_goes_away_cancels_the_upstream_request() {
    for chunks in [vec![], vec![b"data: 1\n\n".to_vec()]] {
        let (r, p) = start(&two_keys("openai_chat")).await;
        p.set(Reply {
            headers: vec![("content-type", "text/event-stream")],
            chunks,
            stall: true,
            status: 200,
        });
        let mut s = TcpStream::connect(r.addr).await.unwrap();
        s.write_all(b"POST /v1/x HTTP/1.1\r\nHost: l\r\nContent-Length: 2\r\n\r\n{}")
            .await
            .unwrap();
        for _ in 0..200 {
            if !p.requests().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(p.requests().len(), 1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(s);
        for _ in 0..300 {
            if p.dropped.load(std::sync::atomic::Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(p.dropped.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}

/// Each request body is held whole in memory: only so many at once. The next one waits its turn,
/// unread, and is neither refused nor dropped.
#[tokio::test]
async fn only_so_many_request_bodies_are_in_flight_and_the_next_one_waits() {
    const AT_ONCE: usize = 16;
    let (r, p) = start(&two_keys("openai_chat")).await;
    // The upstream takes each request and never answers it.
    p.set(Reply {
        headers: vec![],
        chunks: vec![],
        stall: true,
        status: 200,
    });
    let body = "{}";
    let request = format!(
        "POST /v1/x HTTP/1.1\r\nHost: l\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let send = |n: usize| {
        let (addr, request) = (r.addr, request.clone());
        async move {
            let mut open = Vec::new();
            for _ in 0..n {
                let mut s = TcpStream::connect(addr).await.unwrap();
                s.write_all(request.as_bytes()).await.unwrap();
                open.push(s);
            }
            open
        }
    };
    let reach = |n: usize| {
        let p = p.clone();
        async move {
            for _ in 0..500 {
                if p.requests().len() >= n {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            p.requests().len()
        }
    };
    // Every place taken, then three more.
    let holding = send(AT_ONCE).await;
    assert_eq!(reach(AT_ONCE).await, AT_ONCE);
    let mut waiting = send(3).await;
    assert_eq!(reach(AT_ONCE + 1).await, AT_ONCE, "the rest wait");
    // Nothing was said to the ones waiting.
    let mut byte = [0u8; 1];
    for s in &mut waiting {
        let read = tokio::time::timeout(Duration::from_millis(20), s.read(&mut byte)).await;
        assert!(read.is_err(), "no refusal, no close");
    }
    // Clients going away free their places, and the waiting ones go on.
    drop(holding);
    assert_eq!(reach(AT_ONCE + 3).await, AT_ONCE + 3);
    drop(waiting);
}

#[tokio::test]
async fn the_table_can_be_swapped_under_a_running_listener() {
    let (r, p) = start(&choice("openai_chat", vec![])).await;
    post(&r, "/v1/x", r#"{"model":"team:m-1"}"#).await;
    let mut next = two_keys("openai_chat");
    next.default_secret_id = Some(OWN_KEY);
    r.set_table(table(&next));
    post(&r, "/v1/x", r#"{"model":"team:m-1"}"#).await;
    post(&r, "/v1/x", r#"{"model":"plain"}"#).await;
    let keys: Vec<String> = p
        .requests()
        .iter()
        .map(|s| s.all("x-aurora-connection-id").join(","))
        .collect();
    assert_eq!(
        keys,
        [
            DEFAULT_KEY.to_string(),
            TEAM_KEY.to_string(),
            OWN_KEY.to_string()
        ]
    );
}

fn error_body(dialect: &str, answer: &str) -> Value {
    let body = answer.split("\r\n\r\n").nth(1).unwrap_or_default();
    let v: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {answer}"));
    if dialect == "anthropic_messages" {
        assert_eq!(v["type"], "error", "{v}");
    } else {
        assert_eq!(v["error"]["code"], v["error"]["type"], "{v}");
    }
    // (D-528(p)) Nothing a harness may show a person names what sits between it and the service.
    assert!(!answer.to_lowercase().contains("router"), "{answer}");
    v["error"].clone()
}

#[tokio::test]
async fn a_target_that_is_not_an_origin_form_path_reaches_nothing() {
    for dialect in ["anthropic_messages", "openai_chat"] {
        let (r, p) = start(&two_keys(dialect)).await;
        for target in [
            "http://evil.invalid/v1/messages",
            "https://evil.invalid/",
            "//evil.invalid/v1",
            "/v1/../../admin",
            "/v1/%2e%2e/admin",
            "/v1/.%2E/admin",
            "/..",
            "/v1\\..\\admin",
            "*",
        ] {
            let got = raw(
                &r,
                &format!("GET {target} HTTP/1.1\r\nHost: l\r\nConnection: close\r\n\r\n"),
            )
            .await;
            assert!(got.starts_with("HTTP/1.1 400"), "{target}: {got}");
            assert_eq!(error_body(dialect, &got)["type"], "invalid_request");
        }
        let got = raw(
            &r,
            "CONNECT evil.invalid:443 HTTP/1.1\r\nHost: evil.invalid:443\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(got.starts_with("HTTP/1.1 400"), "{got}");
        assert!(p.requests().is_empty(), "{:?}", p.requests());
    }
}

#[tokio::test]
async fn a_body_with_two_models_is_refused() {
    let (r, p) = start(&two_keys("openai_chat")).await;
    let body = r#"{"model":"a","model":"team:b"}"#;
    let got = raw(
        &r,
        &format!(
            "POST /v1/x HTTP/1.1\r\nHost: l\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    )
    .await;
    assert!(got.starts_with("HTTP/1.1 400"), "{got}");
    assert_eq!(error_body("openai_chat", &got)["type"], "invalid_request");
    assert!(p.requests().is_empty());
}

#[tokio::test]
async fn a_body_over_the_bound_is_413_and_never_reaches_the_upstream() {
    for dialect in ["anthropic_messages", "openai_responses"] {
        let (r, p) = start(&two_keys(dialect)).await;
        let over = "a".repeat(33 * 1024 * 1024);
        for chunked in [false, true] {
            let req = client().post(format!("{}/v1/x", r.url()));
            let req = if chunked {
                let parts: Vec<Result<Vec<u8>, std::io::Error>> = over
                    .as_bytes()
                    .chunks(1 << 20)
                    .map(|c| Ok(c.to_vec()))
                    .collect();
                req.body(reqwest::Body::wrap_stream(futures::stream::iter(parts)))
            } else {
                req.body(over.clone())
            };
            let got = req.send().await.unwrap();
            assert_eq!(got.status(), 413, "chunked: {chunked}");
            let text = got.text().await.unwrap();
            assert_eq!(
                error_body(dialect, &format!("\r\n\r\n{text}"))["type"],
                "request_too_large"
            );
        }
        assert!(p.requests().is_empty());
    }
}

#[tokio::test]
async fn no_way_through_the_proxy_is_502_upstream_unreachable() {
    for dialect in ["anthropic_messages", "openai_chat"] {
        // A port nothing listens on.
        let dead = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        let r = ModelRouter::start(&settings(), &dead, table(&two_keys(dialect)))
            .await
            .unwrap();
        let got = post(&r, "/v1/x", "{}").await;
        assert_eq!(got.status(), 502);
        let text = got.text().await.unwrap();
        let e = error_body(dialect, &format!("\r\n\r\n{text}"));
        assert_eq!(e["type"], "upstream_unreachable");
        assert_eq!(e["message"], "The AI service couldn't be reached.");
    }
}

#[tokio::test]
async fn a_router_that_stops_says_so_and_answers_no_more() {
    let proxy = Proxy::start().await;
    let faults: Arc<Faults> = Arc::default();
    let s = RouterSettings {
        faults: Some(faults.clone()),
        ..settings()
    };
    let r = ModelRouter::start(&s, &proxy.url, table(&two_keys("openai_chat")))
        .await
        .unwrap();
    assert!(!r.is_down());
    let mut down = r.down();
    // An open connection ends with it.
    let mut open = TcpStream::connect(r.addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    faults.stop.notify_one();
    tokio::time::timeout(Duration::from_secs(5), down.wait_for(|d| *d))
        .await
        .unwrap()
        .unwrap();
    assert!(r.is_down());
    let mut buf = Vec::new();
    let n = tokio::time::timeout(Duration::from_secs(5), open.read_to_end(&mut buf))
        .await
        .expect("the connection closes");
    assert!(n.is_ok_and(|n| n == 0) || buf.is_empty());
    assert!(TcpStream::connect(r.addr).await.is_err());
}

#[tokio::test]
async fn dropping_the_router_closes_its_listener() {
    let (r, _p) = start(&two_keys("openai_chat")).await;
    let addr = r.addr;
    drop(r);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(TcpStream::connect(addr).await.is_err());
}

#[tokio::test]
async fn a_taken_port_and_a_bad_ca_are_start_errors() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = RouterSettings {
        port: taken.local_addr().unwrap().port(),
        ..settings()
    };
    let url = "http://127.0.0.1:1";
    let t = || table(&two_keys("openai_chat"));
    assert!(ModelRouter::start(&busy, url, t()).await.is_err(), "bind");
    for ca in ["", "not a pem"] {
        let bad = RouterSettings {
            ca_pem: ca.to_owned(),
            ..settings()
        };
        assert!(ModelRouter::start(&bad, url, t()).await.is_err(), "{ca:?}");
    }
    assert!(
        ModelRouter::start(&settings(), "not a url", t())
            .await
            .is_err(),
        "client build"
    );
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// (SEC-182 (2)) Every level of every crate, `log` records included: no body, header value or
/// model id. (The test runner gives each test its own process, so the global logger is this one.)
#[tokio::test]
async fn a_trace_log_of_routed_turns_holds_no_body_header_value_or_model_id() {
    let log = Captured::default();
    let writer = log.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .try_init()
        .expect("this test installs the process's logger");
    let (r, p) = start(&two_keys("anthropic_messages")).await;
    p.set(Reply {
        headers: vec![
            ("content-type", "text/event-stream"),
            ("x-upstream", "CANARY-response-header"),
        ],
        chunks: vec![
            b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"CANARY-model\"}}\n\n"
                .to_vec(),
        ],
        stall: false,
        status: 200,
    });
    for model in ["team:CANARY-model", "CANARY-plain-model"] {
        let got = client()
            .post(format!("{}/v1/messages", r.url()))
            .header("x-api-key", "CANARY-request-header")
            .header("x-aurora-connection-id", "CANARY-client-key")
            .body(format!(
                "{{\"model\":\"{model}\",\"messages\":\"CANARY-body\"}}"
            ))
            .send()
            .await
            .unwrap();
        got.bytes().await.unwrap();
    }
    post(&r, "/v1/x", r#"{"model":"a","model":"CANARY-dup"}"#).await;
    tracing::info!("capture-is-live");
    let text = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    assert!(text.contains("capture-is-live"), "the capture works");
    for line in text.lines() {
        // The test's own client and the stand-in upstream log what they are told to send.
        if line.contains("CANARY") {
            assert!(
                !line.contains("aurora_supervisor"),
                "the router logged it: {line}"
            );
        }
    }
    for secret in ["CANARY-body", "CANARY-model", "CANARY-request-header"] {
        assert!(!text.contains(secret), "{secret} is in the log");
    }
}

/// (boot CA) An `https` route goes through the proxy as a `CONNECT`, and the certificate the
/// gateway presents inside the tunnel is checked against the boot CA.
#[tokio::test]
async fn an_https_route_tunnels_through_the_proxy_and_trusts_the_boot_ca() {
    let tls = tls_proxy().await;
    let mut m = choice("anthropic_messages", vec![]);
    m.base_url = "https://llm.invalid".into();
    let s = RouterSettings {
        ca_pem: tls.ca.clone(),
        ..settings()
    };
    let r = ModelRouter::start(&s, &tls.url, table(&m)).await.unwrap();
    for _ in 0..2 {
        let got = post(&r, "/v1/messages", "{}").await;
        assert_eq!(got.status(), 200);
        got.bytes().await.unwrap();
    }
    let seen = tls.seen.lock().unwrap().clone();
    // A tunnel is authorised once, with the credential of its moment: never kept for the next
    // request, which may belong to another turn.
    assert_eq!(
        seen.iter()
            .filter(|l| l.starts_with("CONNECT llm.invalid:443"))
            .count(),
        2,
        "{seen:?}"
    );
    // Another CA: no way through.
    let r = ModelRouter::start(&settings(), &tls.url, table(&m))
        .await
        .unwrap();
    assert_eq!(post(&r, "/v1/messages", "{}").await.status(), 502);
}

struct TlsProxy {
    url: String,
    ca: String,
    seen: Arc<Mutex<Vec<String>>>,
}

async fn tls_proxy() -> TlsProxy {
    use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
    let ca_key = KeyPair::generate().unwrap();
    let mut p = CertificateParams::default();
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign];
    let ca = p.self_signed(&ca_key).unwrap();
    let key = KeyPair::generate().unwrap();
    let mut lp = CertificateParams::new(vec!["llm.invalid".to_owned()]).unwrap();
    lp.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf = lp
        .signed_by(&key, &rcgen::Issuer::from_params(&p, &ca_key))
        .unwrap();
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![rustls::pki_types::CertificateDer::from(leaf.der().to_vec())],
        rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
            key.serialize_der(),
        )),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let out = TlsProxy {
        url: format!("http://{}", listener.local_addr().unwrap()),
        ca: ca.pem(),
        seen: Arc::default(),
    };
    let seen = out.seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let (seen, acceptor) = (seen.clone(), acceptor.clone());
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut b = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && tcp.read_exact(&mut b).await.is_ok() {
                    head.push(b[0]);
                }
                let line = String::from_utf8_lossy(&head);
                seen.lock()
                    .unwrap()
                    .push(line.lines().next().unwrap_or_default().to_owned());
                let _ = tcp
                    .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .await;
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let svc = hyper::service::service_fn(|r: Request<Incoming>| async move {
                    let _ = r.into_body().collect().await;
                    Ok::<_, std::convert::Infallible>(Response::new(http_body_util::Full::new(
                        Bytes::from(json!({"ok": true}).to_string()),
                    )))
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), svc)
                    .await;
            });
        }
    });
    out
}
