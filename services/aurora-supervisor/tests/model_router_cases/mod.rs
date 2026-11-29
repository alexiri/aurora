//! (P6-MIX-2, C-1212, C-1213, D-528(d)) The model router's own conformance cases, with the real
//! pinned binaries: a single key behaves through it exactly as straight to the endpoint (the same
//! end, usage, text and requests, a refusal and its retries included), and each harness that maps
//! sizes reaches two keys' upstreams.

use std::sync::Arc;

use aurora_protocol::runner::{ModelRoleIds, ModelRoute};
use aurora_supervisor::harness::{HarnessAdapter, HarnessEvent, SessionOptions};
use aurora_testkit::harness_upstream::HarnessUpstream;
use serde_json::Value;
use uuid::Uuid;

use super::sandbox_path::{DEFAULT_KEY, Keys, OTHER_KEY, SandboxPath};
use super::{
    RefusingProxy, claude_adapter, claude_opts, drain, goose_adapter, goose_opts, opencode_adapter,
    opencode_opts, pi_adapter, pi_base, pi_opts, turn,
};

/// What one scripted turn came to.
#[derive(Debug, PartialEq)]
struct Came {
    /// `done`, or `error:<code>`.
    end: String,
    usage: Option<Value>,
    text: String,
    /// `(path, model, credential)` of every request the upstream saw.
    requests: Vec<(String, String, String)>,
}

async fn came(a: &dyn HarnessAdapter, o: SessionOptions, up: &HarnessUpstream, ask: &str) -> Came {
    let before = up.requests().len();
    let mut s = a.start_session(o).await.unwrap();
    let events = drain(s.run_turn(turn(ask)).await.unwrap()).await;
    s.release().await.unwrap();
    let (end, usage) = match events.last() {
        Some(HarnessEvent::Done { usage }) => ("done".to_owned(), usage.clone()),
        Some(HarnessEvent::Error { code, .. }) => (format!("error:{code}"), None),
        other => panic!("no terminal event: {other:?}"),
    };
    let text = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::TextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect::<String>();
    // (D-528(p)) A harness may name the address it was given in its own error text; the
    // supervisor puts the endpoint's back (`router::Shown`). Both addresses are loopback here.
    let text = run_to_run_masked(&text);
    let requests = up.requests()[before..]
        .iter()
        .map(|r| {
            (
                r.path.clone(),
                r.body["model"].as_str().unwrap_or_default().to_owned(),
                r.credential().unwrap_or_default(),
            )
        })
        .collect();
    Came {
        end,
        usage,
        text,
        requests,
    }
}

/// The text without what differs between any two runs: loopback ports and the CLI's timings.
fn run_to_run_masked(text: &str) -> String {
    let mut parts = text.split("127.0.0.1:");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out.push_str("127.0.0.1:_");
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_digit()));
    }
    let mut words: Vec<&str> = out.split(' ').collect();
    for i in 1..words.len() {
        if words[i].trim_end_matches([',', '.', ';']) == "ms" {
            words[i - 1] = "_";
        }
    }
    words.join(" ")
}

/// Each scenario straight to the endpoint, then through the router with a table holding only the
/// default: nothing may differ, the number of requests (the harness's retries, and nothing of the
/// router's) included.
async fn the_same_through_the_router(
    a: &dyn HarnessAdapter,
    up: &HarnessUpstream,
    mk: &dyn Fn(&str) -> SessionOptions,
    scenarios: &[&str],
) {
    for scenario in scenarios {
        eprintln!("-- {} {scenario}", a.id());
        let direct = came(a, mk(scenario), up, "say pong").await;
        let path = SandboxPath::start(a, &mk(scenario)).await;
        let routed = came(a, path.apply(mk(scenario)), up, "say pong").await;
        eprintln!("   {} in {} request(s)", routed.end, routed.requests.len());
        assert_eq!(routed, direct, "{scenario}");
        assert!(!routed.requests.is_empty(), "{scenario}");
        assert_eq!(
            path.requests().len(),
            routed.requests.len(),
            "{scenario}: every request went through the router, once"
        );
        path.assert_default_only();
        let failed = scenario.starts_with("fail-");
        assert_eq!(
            routed.end.starts_with("error:"),
            failed,
            "{scenario}: {routed:?}"
        );
    }
}

const FAILURES: [&str; 5] = [
    "fail-401",
    "fail-429",
    "fail-529",
    "fail-500",
    "fail-midstream",
];

#[tokio::test]
async fn claude_code_behaves_the_same_through_the_router() {
    let Some(adapter) = claude_adapter() else {
        return;
    };
    let up = HarnessUpstream::start_with_tools("mcp__aurora__ping", "Bash").await;
    let home = std::env::temp_dir().join(format!("p6-mix-2-claude-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&home).unwrap();
    let mk = |scenario: &str| {
        let mut o = claude_opts(up.base(), &home, "say", None);
        o.model.model = scenario.into();
        // Bounded, so a refusal ends the turn after the CLI's own two retries.
        o.env.push(("CLAUDE_CODE_MAX_RETRIES".into(), "2".into()));
        o
    };
    let mut scenarios = vec!["say", "tool"];
    scenarios.extend(FAILURES);
    the_same_through_the_router(&adapter, &up, &mk, &scenarios).await;
}

#[tokio::test]
async fn codex_behaves_the_same_through_the_router() {
    let Some(adapter) = super::codex_adapter() else {
        return;
    };
    let up = HarnessUpstream::start().await;
    let mk = |scenario: &str| {
        let mut o = super::codex_opts(up.base(), "say", None);
        o.model.model = scenario.into();
        o
    };
    let mut scenarios = vec!["say"];
    scenarios.extend(FAILURES);
    the_same_through_the_router(&adapter, &up, &mk, &scenarios).await;
}

#[tokio::test]
async fn pi_behaves_the_same_through_the_router_on_every_dialect() {
    let Some(adapter) = pi_adapter() else { return };
    for dialect in ["anthropic_messages", "openai_responses", "openai_chat"] {
        eprintln!("== {dialect}");
        let up = HarnessUpstream::start().await;
        let proxy = RefusingProxy::start().await;
        let mk = |scenario: &str| {
            let mut o = pi_opts(up.base(), &proxy.url, dialect, "say", None);
            o.model.model = scenario.into();
            o
        };
        let mut scenarios = vec!["say", "tool", "fail-quota"];
        scenarios.extend(FAILURES);
        the_same_through_the_router(&adapter, &up, &mk, &scenarios).await;
    }
}

#[tokio::test]
async fn goose_behaves_the_same_through_the_router_on_every_dialect() {
    let Some(adapter) = goose_adapter() else {
        return;
    };
    for dialect in ["anthropic_messages", "openai_chat"] {
        eprintln!("== {dialect}");
        let up = HarnessUpstream::start_with_tools("aurora__ping", "shell").await;
        let proxy = RefusingProxy::start().await;
        let mk = |scenario: &str| {
            goose_opts(
                up.base(),
                &proxy.url,
                dialect,
                scenario,
                None,
                Uuid::now_v7(),
                None,
            )
        };
        the_same_through_the_router(&adapter, &up, &mk, &["say", "tool", "fail-401"]).await;
    }
}

#[tokio::test]
async fn opencode_behaves_the_same_through_the_router_on_every_dialect() {
    let Some(adapter) = opencode_adapter() else {
        return;
    };
    for dialect in ["anthropic_messages", "openai_responses", "openai_chat"] {
        eprintln!("== {dialect}");
        let up = HarnessUpstream::start_with_all_tools("aurora_ping", "bash", "task").await;
        let proxy = RefusingProxy::start().await;
        let mk = |scenario: &str| {
            opencode_opts(
                up.base(),
                &proxy.url,
                dialect,
                scenario,
                None,
                Uuid::now_v7(),
                None,
            )
        };
        // OpenCode retries a 429 and a 5xx for as long as it runs: only the final refusals.
        the_same_through_the_router(&adapter, &up, &mk, &["say", "tool", "fail-401", "fail-402"])
            .await;
    }
}

// ---------------------------------------------------------------- two keys

/// The choice with `small` on a second key whose endpoint is `other`, subagents using it.
fn with_a_second_key(mut o: SessionOptions, other_base: &str) -> SessionOptions {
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
        provider: o.model.provider.clone(),
        base_url: other_base.into(),
        dialect: o.model.dialect.clone(),
        client_env: vec![],
        models: vec!["sub-model".into()],
    }]);
    o
}

fn models(up: &HarnessUpstream) -> Vec<String> {
    up.requests()
        .iter()
        .filter_map(|r| r.body["model"].as_str().map(str::to_owned))
        .collect()
}

/// Each upstream saw only its own key's models, as real ids, and the router named that key.
fn assert_each_key_got_its_own(
    path: &SandboxPath,
    first: &HarnessUpstream,
    other: &HarnessUpstream,
    other_base: &str,
) {
    assert!(
        !models(other).is_empty() && models(other).iter().all(|m| m == "sub-model"),
        "the second key's upstream: {:?}",
        models(other)
    );
    assert!(
        !models(first)
            .iter()
            .any(|m| m == "sub-model" || m.contains("other:")),
        "the default's upstream: {:?}",
        models(first)
    );
    let seen = path.requests();
    for r in &seen {
        let want = if r.url.starts_with(other_base) {
            OTHER_KEY
        } else {
            DEFAULT_KEY
        };
        assert_eq!(r.key, want.to_string(), "{r:?}");
    }
    assert!(seen.iter().any(|r| r.key == OTHER_KEY.to_string()));
    assert!(seen.iter().any(|r| r.key == DEFAULT_KEY.to_string()));
}

fn reported_models(events: &[HarnessEvent]) -> Vec<String> {
    let Some(HarnessEvent::Done { usage: Some(u) }) = events.last() else {
        panic!("no usage: {events:?}");
    };
    u["by_model"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["model"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn claude_code_reaches_two_keys_upstreams_and_reports_the_ids_it_asked_for() {
    let Some(adapter) = claude_adapter() else {
        return;
    };
    let first = HarnessUpstream::start_with_all_tools("mcp__aurora__ping", "Bash", "Agent").await;
    let other = HarnessUpstream::start().await;
    let home = std::env::temp_dir().join(format!("p6-mix-2-claude-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&home).unwrap();
    let mut o = claude_opts(first.base(), &home, "say", None);
    o.model.model = "delegate".into();
    let o = with_a_second_key(o, other.base());
    let path = SandboxPath::start(&adapter, &o).await;
    let mut s = adapter.start_session(path.apply(o)).await.unwrap();
    let events = drain(s.run_turn(turn("use a subagent")).await.unwrap()).await;
    s.release().await.unwrap();
    assert_each_key_got_its_own(&path, &first, &other, other.base());
    let by = reported_models(&events);
    assert!(by.contains(&"other:sub-model".to_owned()), "{by:?}");
}

#[tokio::test]
async fn goose_reaches_two_keys_upstreams() {
    let Some(adapter) = goose_adapter() else {
        return;
    };
    for dialect in ["anthropic_messages", "openai_chat"] {
        let first = HarnessUpstream::start_with_tools("aurora__ping", "shell").await;
        let other = HarnessUpstream::start().await;
        let proxy = RefusingProxy::start().await;
        let o = goose_opts(
            first.base(),
            &proxy.url,
            dialect,
            "delegate",
            None,
            Uuid::now_v7(),
            None,
        );
        let o = with_a_second_key(o, &pi_base(other.base(), dialect));
        let path = SandboxPath::start(&adapter, &o).await;
        let mut s = adapter.start_session(path.apply(o)).await.unwrap();
        let rx = s.run_turn(turn("use a subagent")).await.unwrap();
        // goose's subagent must end with its own `final_output` tool, which the mock does not
        // model: the proof is its first request, then the turn is ended.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while models(&other).is_empty() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        s.abort().await.unwrap();
        drain(rx).await;
        s.release().await.unwrap();
        assert_each_key_got_its_own(&path, &first, &other, other.base());
        assert_eq!(proxy.requests(), Vec::<String>::new(), "vendor network");
    }
}

#[tokio::test]
async fn opencode_reaches_two_keys_upstreams_and_reports_the_ids_it_asked_for() {
    let Some(adapter) = opencode_adapter() else {
        return;
    };
    for dialect in ["anthropic_messages", "openai_responses", "openai_chat"] {
        eprintln!("== {dialect}");
        let first = HarnessUpstream::start_with_all_tools("aurora_ping", "bash", "task").await;
        let other = HarnessUpstream::start().await;
        let proxy = RefusingProxy::start().await;
        let o = opencode_opts(
            first.base(),
            &proxy.url,
            dialect,
            "delegate",
            None,
            Uuid::now_v7(),
            None,
        );
        let o = with_a_second_key(o, &pi_base(other.base(), dialect));
        let path = SandboxPath::start(&adapter, &o).await;
        let mut s = adapter.start_session(path.apply(o)).await.unwrap();
        let events = drain(s.run_turn(turn("use a subagent")).await.unwrap()).await;
        s.release().await.unwrap();
        assert_each_key_got_its_own(&path, &first, &other, other.base());
        // (D-528(g)) The usage entry's model is the one the answer named: the harness id again.
        assert_eq!(
            reported_models(&events),
            ["delegate", "other:sub-model"],
            "{dialect}"
        );
        assert_eq!(proxy.requests(), Vec::<String>::new(), "vendor network");
    }
}

// ---------------------------------------------------------------- live

/// `AURORA_LIVE_MODELMIX=1`: a single-key agent and a mixed one with the real Claude Code against
/// real services, through the router and a gateway stand-in that injects each key. Needs
/// `AURORA_LIVE_MODELMIX_{URL,KEY,MODEL,PROVIDER}` (the default key's) and
/// `AURORA_LIVE_MODELMIX_OTHER_{URL,KEY,MODEL,PROVIDER}`, each URL serving the Messages API.
#[tokio::test]
async fn model_mix_live_when_enabled() {
    if std::env::var("AURORA_LIVE_MODELMIX").as_deref() != Ok("1") {
        eprintln!("skipped: set AURORA_LIVE_MODELMIX=1 (and its two keys) for the live run");
        return;
    }
    let var = |n: &str| {
        std::env::var(format!("AURORA_LIVE_MODELMIX_{n}"))
            .unwrap_or_else(|_| panic!("AURORA_LIVE_MODELMIX needs AURORA_LIVE_MODELMIX_{n}"))
    };
    let adapter = claude_adapter().expect("the live run needs the pinned Claude Code");
    let keys: Keys = Arc::new(vec![
        (DEFAULT_KEY, var("KEY")),
        (OTHER_KEY, var("OTHER_KEY")),
    ]);
    let home = std::env::temp_dir().join(format!("p6-mix-2-live-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&home).unwrap();
    for mixed in [false, true] {
        let mut o = claude_opts(&var("URL"), &home, "say", None);
        o.model.provider = var("PROVIDER");
        o.model.model = var("MODEL");
        if mixed {
            o = with_a_second_key(o, &var("OTHER_URL"));
            let small = format!("other:{}", var("OTHER_MODEL"));
            o.model.roles.as_mut().unwrap().small = Some(small);
            let route = &mut o.model.routes.as_mut().unwrap()[0];
            route.provider = var("OTHER_PROVIDER");
            route.models = vec![var("OTHER_MODEL")];
        }
        let path = SandboxPath::start_with_keys(&adapter, &o, keys.clone()).await;
        let mut s = adapter.start_session(path.apply(o)).await.unwrap();
        let ask =
            "Use the Agent tool to have a subagent reply with the word pong, then reply pong.";
        let events = drain(s.run_turn(turn(ask)).await.unwrap()).await;
        s.release().await.unwrap();
        let by = reported_models(&events);
        eprintln!("mixed={mixed}: {by:?} {:?}", path.requests());
        if mixed {
            assert!(by.iter().any(|m| m.starts_with("other:")), "{by:?}");
            assert!(
                path.requests()
                    .iter()
                    .any(|r| r.key == OTHER_KEY.to_string())
            );
        } else {
            path.assert_default_only();
        }
    }
}
