//! (P6-MIX-4, C-1214) Conformance of translation, with the real pinned binaries: each harness
//! against a mock endpoint that speaks another format, the default key translated and a size on a
//! translated second key. A streamed answer, a tool round trip, the same end for each refusal as
//! the same harness gets from an endpoint of its own format, and the usage counted.

use aurora_protocol::runner::{ModelRoleIds, ModelRoute};
use aurora_supervisor::harness::{HarnessAdapter, HarnessEvent, SessionOptions};
use aurora_testkit::harness_upstream::{HarnessUpstream, READ_FILE, Seen};
use serde_json::Value;
use uuid::Uuid;

use super::sandbox_path::{DEFAULT_KEY, Keys, OTHER_KEY, SandboxPath};
use super::{
    RefusingProxy, claude_adapter, claude_opts, codex_adapter, codex_opts, drain, goose_adapter,
    goose_opts, opencode_adapter, opencode_opts, turn,
};

const MESSAGES: &str = "anthropic_messages";
const CHAT: &str = "openai_chat";
const RESPONSES: &str = "openai_responses";

/// The address and placeholders the API sends for a mock endpoint of `format`.
fn endpoint(base: &str, format: &str) -> (&'static str, String, Vec<(String, String)>) {
    let env = |k: &str, v: String| vec![(k.to_owned(), v)];
    match format {
        MESSAGES => (
            "anthropic",
            base.to_owned(),
            env("ANTHROPIC_BASE_URL", base.to_owned()),
        ),
        _ => (
            "openai_compatible",
            base.to_owned(),
            env("OPENAI_BASE_URL", format!("{base}/v1")),
        ),
    }
}

/// `o` with its default key on an endpoint of `format`.
fn translated(mut o: SessionOptions, base: &str, format: &str) -> SessionOptions {
    let (provider, base_url, client_env) = endpoint(base, format);
    o.model.provider = provider.into();
    o.model.base_url = base_url;
    o.model.client_env = client_env;
    o.model.upstream_dialect = Some(format.into());
    o
}

fn path_of(format: &str) -> &'static str {
    match format {
        MESSAGES => "/v1/messages",
        CHAT => "/v1/chat/completions",
        _ => "/v1/responses",
    }
}

/// What the endpoint saw is a request of its own format: its path, the placeholder where its
/// format puts a key, and nothing of the harness's own.
fn assert_ordinary(seen: &[Seen], harness: &str, format: &str) {
    let inference: Vec<&Seen> = seen.iter().filter(|r| r.method == "POST").collect();
    assert!(!inference.is_empty(), "{harness} {format}: {seen:?}");
    for r in inference {
        assert_eq!(r.path, path_of(format), "{harness}");
        assert_eq!(
            r.credential().as_deref(),
            Some("aurora-placeholder"),
            "{r:?}"
        );
        if format == MESSAGES {
            assert_eq!(r.header("anthropic-version"), Some("2023-06-01"), "{r:?}");
            assert_eq!(r.header("authorization"), None, "{r:?}");
        } else {
            for (name, _) in &r.headers {
                assert!(
                    !name.starts_with("anthropic") && !name.starts_with("x-claude"),
                    "{harness} {format}: {name}"
                );
            }
            let body = r.body.to_string();
            for part in [
                "cache_control",
                "x-anthropic-billing-header",
                "account_uuid",
            ] {
                assert!(!body.contains(part), "{harness} {format}: {part}: {body}");
            }
        }
    }
}

struct Came {
    /// `done`, or `error:<code>`.
    end: String,
    usage: Option<Value>,
    text: String,
}

async fn ask(a: &dyn HarnessAdapter, o: SessionOptions, prompt: &str) -> Came {
    let mut s = a.start_session(o).await.unwrap();
    let events = drain(s.run_turn(turn(prompt)).await.unwrap()).await;
    s.release().await.unwrap();
    let (end, usage) = match events.last() {
        Some(HarnessEvent::Done { usage }) => ("done".to_owned(), usage.clone()),
        Some(HarnessEvent::Error { code, .. }) => (format!("error:{code}"), None),
        other => panic!("no terminal event: {other:?}"),
    };
    if let Some(HarnessEvent::Error { message, .. }) = events.last() {
        eprintln!("   said: {message}");
    }
    let text = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::TextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    Came { end, usage, text }
}

/// The turn's usage counts what the mock reported: 4 tokens out for each answer, and the tokens in.
fn assert_usage_counted(came: &Came, answers: u64, what: &str) {
    let usage = came
        .usage
        .as_ref()
        .unwrap_or_else(|| panic!("{what}: no usage"));
    // Some adapters report one entry per model, others one flat count.
    let sum = |k: &str| -> u64 {
        match usage["by_model"].as_array() {
            Some(entries) => entries.iter().filter_map(|e| e[k].as_u64()).sum(),
            None => usage[k].as_u64().unwrap_or(0),
        }
    };
    assert!(sum("output_tokens") >= 4 * answers, "{what}: {usage}");
    assert!(sum("input_tokens") > 0, "{what}: {usage}");
}

/// One harness on one translated default: its answers, and for each refusal the end the same
/// harness comes to against an endpoint of its own format (`native`).
async fn conforms(
    a: &dyn HarnessAdapter,
    format: &str,
    tools: [&str; 3],
    mk: &dyn Fn(&str, &str) -> SessionOptions,
    scenarios: &[&str],
) {
    let [mcp, shell, delegate] = tools;
    for scenario in scenarios {
        eprintln!("-- {} -> {format} {scenario}", a.id());
        let own = HarnessUpstream::start_with_all_tools(mcp, shell, delegate).await;
        let o = mk(own.base(), scenario);
        let harness_format = o.model.dialect.clone();
        let path = SandboxPath::start(a, &o).await;
        let native = ask(a, path.apply(o), "say pong").await;

        let up = HarnessUpstream::start_with_all_tools(mcp, shell, delegate).await;
        let o = translated(mk(up.base(), scenario), up.base(), format);
        let path = SandboxPath::start(a, &o).await;
        let came = ask(a, path.apply(o), "say pong").await;
        eprintln!("   {} (native {})", came.end, native.end);
        assert_eq!(
            came.end, native.end,
            "{harness_format} -> {format} {scenario}"
        );
        path.assert_default_only();
        assert_ordinary(&up.requests(), &harness_format, format);
        match *scenario {
            "say" => {
                assert_eq!(came.text, "pong", "{format}");
                assert_usage_counted(&came, 1, format);
            }
            "tool" => {
                assert_eq!(came.text, "done", "{format}");
                assert_usage_counted(&came, 2, format);
                // The tool ran and its result went back to the model.
                let sent: Vec<String> = up.requests().iter().map(|r| r.body.to_string()).collect();
                assert!(sent.len() >= 2, "{format}: {sent:?}");
                assert!(
                    sent.iter().any(|b| b.contains("hi")),
                    "{format}: no tool result: {sent:?}"
                );
            }
            _ => assert!(came.end.starts_with("error:"), "{format} {scenario}"),
        }
    }
}

const REFUSALS: [&str; 6] = [
    "fail-401",
    "fail-quota",
    "fail-429",
    "fail-500",
    "fail-529",
    "fail-midstream",
];

fn all_with(first: &[&'static str], rest: &[&'static str]) -> Vec<&'static str> {
    first.iter().chain(rest).copied().collect()
}

#[tokio::test]
async fn claude_code_conforms_through_translation_to_both_openai_formats() {
    let Some(adapter) = claude_adapter() else {
        return;
    };
    let home = std::env::temp_dir().join(format!("p6-mix-4-claude-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&home).unwrap();
    let mk = |base: &str, scenario: &str| {
        let mut o = claude_opts(base, &home, "say", None);
        o.model.model = scenario.into();
        // Bounded, so a refusal ends the turn after the CLI's own two retries.
        o.env.push(("CLAUDE_CODE_MAX_RETRIES".into(), "2".into()));
        o
    };
    for format in [CHAT, RESPONSES] {
        let tools = ["mcp__aurora__ping", "Bash", "Agent"];
        conforms(
            &adapter,
            format,
            tools,
            &mk,
            &all_with(&["say", "tool"], &REFUSALS),
        )
        .await;
    }
}

#[tokio::test]
async fn codex_conforms_through_translation_to_messages_and_chat() {
    let Some(adapter) = codex_adapter() else {
        return;
    };
    let mk = |base: &str, scenario: &str| {
        let mut o = codex_opts(base, "say", None);
        o.model.model = scenario.into();
        o
    };
    for format in [MESSAGES, CHAT] {
        let tools = ["aurora_ping", "exec_command", "delegate"];
        conforms(
            &adapter,
            format,
            tools,
            &mk,
            &all_with(&["say", "tool"], &REFUSALS),
        )
        .await;
    }
}

#[tokio::test]
async fn goose_conforms_through_translation_to_responses() {
    let Some(adapter) = goose_adapter() else {
        return;
    };
    let proxy = RefusingProxy::start().await;
    let mk = |base: &str, scenario: &str| {
        goose_opts(
            base,
            &proxy.url,
            MESSAGES,
            scenario,
            None,
            Uuid::now_v7(),
            None,
        )
    };
    // goose backs off a 429 and a 5xx on its own for longer than a test.
    conforms(
        &adapter,
        RESPONSES,
        ["aurora__ping", "shell", "delegate"],
        &mk,
        &["say", "tool", "fail-401"],
    )
    .await;
    assert_eq!(proxy.requests(), Vec::<String>::new(), "vendor network");
}

/// The CLI keeps only the message of an error, so what it makes of a spent quota is what it makes
/// of the service's words: OpenAI's own, carried over, are a quota and not a rate limit.
#[tokio::test]
async fn claude_code_reads_openais_spent_quota_as_a_quota() {
    let Some(adapter) = claude_adapter() else {
        return;
    };
    let home = std::env::temp_dir().join(format!("p6-mix-4-claude-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&home).unwrap();
    for format in [CHAT, RESPONSES] {
        let up = HarnessUpstream::start().await;
        let mut o = claude_opts(up.base(), &home, "say", None);
        o.model.model = "fail-openai-quota".into();
        o.env.push(("CLAUDE_CODE_MAX_RETRIES".into(), "0".into()));
        let o = translated(o, up.base(), format);
        let path = SandboxPath::start(&adapter, &o).await;
        let came = ask(&adapter, path.apply(o), "say pong").await;
        assert_eq!(came.end, "error:provider_quota", "{format}");
    }
}

// ---------------------------------------------------------------- a size on a translated key

/// `o` with `small`, and so the subagent, on a second key whose endpoint speaks `format`.
fn with_a_translated_size(mut o: SessionOptions, base: &str, format: &str) -> SessionOptions {
    let (provider, base_url, client_env) = endpoint(base, format);
    o.model.roles = Some(ModelRoleIds {
        large: None,
        medium: None,
        small: Some("other:sub-model".into()),
    });
    o.model.subagent_role = Some("small".into());
    o.model.routes = Some(vec![ModelRoute {
        prefix: "other".into(),
        secret_id: OTHER_KEY,
        endpoint_id: "other".into(),
        provider: provider.into(),
        base_url,
        dialect: format.into(),
        client_env,
        models: vec!["sub-model".into()],
    }]);
    o
}

fn assert_the_subagent_went_translated(
    path: &SandboxPath,
    first: &HarnessUpstream,
    other: &HarnessUpstream,
    harness_format: &str,
    format: &str,
) {
    let models = |up: &HarnessUpstream| -> Vec<String> {
        up.requests()
            .iter()
            .filter_map(|r| r.body["model"].as_str().map(str::to_owned))
            .collect()
    };
    let (own, theirs) = (models(first), models(other));
    assert!(
        !theirs.is_empty() && theirs.iter().all(|m| m == "sub-model"),
        "{theirs:?}"
    );
    assert!(!own.iter().any(|m| m.contains("sub-model")), "{own:?}");
    assert_ordinary(&other.requests(), harness_format, format);
    let keys: std::collections::BTreeSet<String> =
        path.requests().into_iter().map(|r| r.key).collect();
    assert_eq!(
        keys,
        [DEFAULT_KEY.to_string(), OTHER_KEY.to_string()].into(),
    );
}

#[tokio::test]
async fn claude_code_uses_a_size_on_a_translated_key_and_reports_the_id_it_asked_for() {
    let Some(adapter) = claude_adapter() else {
        return;
    };
    let first = HarnessUpstream::start_with_all_tools("mcp__aurora__ping", "Bash", "Agent").await;
    let other = HarnessUpstream::start().await;
    let home = std::env::temp_dir().join(format!("p6-mix-4-claude-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&home).unwrap();
    let mut o = claude_opts(first.base(), &home, "say", None);
    o.model.model = "delegate".into();
    let o = with_a_translated_size(o, other.base(), CHAT);
    let path = SandboxPath::start(&adapter, &o).await;
    let came = ask(&adapter, path.apply(o), "use a subagent").await;
    assert_eq!(came.end, "done");
    assert_the_subagent_went_translated(&path, &first, &other, MESSAGES, CHAT);
    let usage = came.usage.unwrap();
    assert!(
        usage["by_model"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["model"] == "other:sub-model" && e["output_tokens"].as_u64() > Some(0)),
        "{usage}"
    );
}

#[tokio::test]
async fn opencode_uses_a_size_on_a_translated_key() {
    let Some(adapter) = opencode_adapter() else {
        return;
    };
    let first = HarnessUpstream::start_with_all_tools("aurora_ping", "bash", "task").await;
    let other = HarnessUpstream::start().await;
    let proxy = RefusingProxy::start().await;
    let o = opencode_opts(
        first.base(),
        &proxy.url,
        MESSAGES,
        "delegate",
        None,
        Uuid::now_v7(),
        None,
    );
    let o = with_a_translated_size(o, other.base(), CHAT);
    let path = SandboxPath::start(&adapter, &o).await;
    let came = ask(&adapter, path.apply(o), "use a subagent").await;
    assert_eq!(came.end, "done");
    assert_the_subagent_went_translated(&path, &first, &other, MESSAGES, CHAT);
    assert_eq!(proxy.requests(), Vec::<String>::new(), "vendor network");
}

#[tokio::test]
async fn goose_uses_a_size_on_a_translated_key_in_a_chat_turn() {
    let Some(adapter) = goose_adapter() else {
        return;
    };
    let first = HarnessUpstream::start_with_tools("aurora__ping", "shell").await;
    let other = HarnessUpstream::start().await;
    let proxy = RefusingProxy::start().await;
    let o = goose_opts(
        first.base(),
        &proxy.url,
        CHAT,
        "delegate",
        None,
        Uuid::now_v7(),
        None,
    );
    let o = with_a_translated_size(o, other.base(), MESSAGES);
    let path = SandboxPath::start(&adapter, &o).await;
    let mut s = adapter.start_session(path.apply(o)).await.unwrap();
    let rx = s.run_turn(turn("use a subagent")).await.unwrap();
    // goose's subagent must end with its own `final_output` tool, which the mock does not model:
    // the proof is its first request, then the turn is ended.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while other.requests().is_empty() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    s.abort().await.unwrap();
    drain(rx).await;
    s.release().await.unwrap();
    assert_the_subagent_went_translated(&path, &first, &other, CHAT, MESSAGES);
}

// ---------------------------------------------------------------- live

/// `AURORA_LIVE_TRANSLATE=1`: the real pinned harness against a real service of another format,
/// through the router and a gateway stand-in that injects the key. Needs
/// `AURORA_LIVE_TRANSLATE_{HARNESS,URL,KEY,MODEL,FORMAT}`: `claude-code` or `codex`; the
/// endpoint's address without `/v1`; and its format (`openai_chat`, `openai_responses` or
/// `anthropic_messages`).
#[tokio::test]
async fn translation_live_when_enabled() {
    if std::env::var("AURORA_LIVE_TRANSLATE").as_deref() != Ok("1") {
        eprintln!("skipped: set AURORA_LIVE_TRANSLATE=1 (and a key) for the live run");
        return;
    }
    let var = |n: &str| {
        std::env::var(format!("AURORA_LIVE_TRANSLATE_{n}"))
            .unwrap_or_else(|_| panic!("AURORA_LIVE_TRANSLATE needs AURORA_LIVE_TRANSLATE_{n}"))
    };
    let (url, format) = (var("URL"), var("FORMAT"));
    let home = std::env::temp_dir().join(format!("p6-mix-4-live-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&home).unwrap();
    let codex;
    let claude;
    let (adapter, mut o): (&dyn HarnessAdapter, SessionOptions) = if var("HARNESS") == "codex" {
        codex = codex_adapter().expect("the live run needs the pinned Codex");
        (&codex, codex_opts(&url, "say", None))
    } else {
        claude = claude_adapter().expect("the live run needs the pinned Claude Code");
        (&claude, claude_opts(&url, &home, "say", None))
    };
    o.model.model = var("MODEL");
    let o = translated(o, &url, &format);
    let keys: Keys = std::sync::Arc::new(vec![(DEFAULT_KEY, var("KEY"))]);
    let path = SandboxPath::start_with_keys(adapter, &o, keys).await;
    let came = ask(
        adapter,
        path.apply(o),
        "Run `echo hi` with your shell tool, then reply with the word pong.",
    )
    .await;
    eprintln!(
        "{} -> {format}: {} {:?} {:?}",
        adapter.id(),
        came.end,
        came.text,
        came.usage
    );
    assert_eq!(came.end, "done");
    assert!(came.text.to_lowercase().contains("pong"), "{}", came.text);
    assert_usage_counted(&came, 1, &format);
}

// ---------------------------------------------------------------- count_tokens

/// Claude Code counts a large file's tokens through the API before it hands it to the model. An
/// OpenAI endpoint has no such function: the router answers 404 and the CLI goes on.
#[tokio::test]
async fn claude_code_goes_on_when_counting_tokens_is_refused() {
    let Some(adapter) = claude_adapter() else {
        return;
    };
    let home = std::env::temp_dir().join(format!("p6-mix-4-claude-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&home).unwrap();
    // Large enough that the CLI does not trust its own estimate of it.
    let file = home.join("large.txt");
    std::fs::write(
        &file,
        "a line of a large file, counted before it is read\n".repeat(1_500),
    )
    .unwrap();
    let prompt = format!("{READ_FILE}{} then say done.", file.display());
    let mk = |base: &str| {
        let mut o = claude_opts(base, &home, "say", None);
        o.model.model = "read".into();
        o
    };
    // Against an endpoint of its own format the CLI does ask (the mock answers 404 there too).
    let own = HarnessUpstream::start_with_all_tools("mcp__aurora__ping", "Bash", "Agent").await;
    let o = mk(own.base());
    let path = SandboxPath::start(&adapter, &o).await;
    let native = ask(&adapter, path.apply(o), &prompt).await;
    let counted = |up: &HarnessUpstream| {
        up.requests()
            .iter()
            .filter(|r| r.path.ends_with("/count_tokens"))
            .count()
    };
    eprintln!("native: {} count_tokens request(s)", counted(&own));

    let up = HarnessUpstream::start_with_all_tools("mcp__aurora__ping", "Bash", "Agent").await;
    let o = translated(mk(up.base()), up.base(), CHAT);
    let path = SandboxPath::start(&adapter, &o).await;
    let came = ask(&adapter, path.apply(o), &prompt).await;
    assert_eq!(came.end, native.end);
    assert_eq!(came.end, "done");
    assert_eq!(came.text, "done");
    assert_eq!(counted(&up), 0, "nobody was asked to count");
    assert!(
        counted(&own) > 0,
        "the CLI did not count: the case proves nothing"
    );
    assert!(
        up.requests()
            .iter()
            .any(|r| r.body.to_string().contains("a line of a large file")),
        "the file reached the model"
    );
}
