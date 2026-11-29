//! (P6-MIX-2, C-1212, C-1213, D-528(d)) The model router's own conformance cases, with the real
//! pinned binaries: a single key behaves through it exactly as straight to the endpoint (the same
//! end, usage, text and requests, a refusal and its retries included), and each harness that maps
//! sizes reaches two keys' upstreams.

use std::sync::Arc;

use aurora_protocol::runner::{ModelRoleIds, ModelRoute};
use aurora_supervisor::harness::{HarnessAdapter, HarnessEvent, SessionOptions};
use aurora_testkit::harness_upstream::{DELEGATE_NOW, HarnessUpstream, Seen};
use serde_json::Value;
use uuid::Uuid;

use super::sandbox_path::{DEFAULT_KEY, Keys, OTHER_KEY, SandboxPath, anthropic_stand_in};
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

// ---------------------------------------------------------------- Anthropic's own parts (D-528(r))
//
// The pin on claude-code's private switch. A version bump that stops honouring it fails
// `claude_code_still_honours_the_first_party_switch`; one that sends something new only Anthropic's
// API takes fails the two-key cases, which hold another key's requests to what the CLI sends such a
// provider without the switch.

/// One run of the real CLI whose prompt makes it use a subagent, in the same folders each time, so
/// two runs differ only in how their requests travel.
struct Pin {
    adapter: aurora_supervisor::adapters::claude_code::ClaudeCodeAdapter,
    root: std::path::PathBuf,
    /// The home is signed in to an account, and an OAuth token placeholder is in the environment.
    signed_in: bool,
}

/// The account a signed-in home names: what must reach no other provider.
const ACCOUNT: &str = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
const ORGANIZATION: &str = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";

fn sign_in(home: &std::path::Path) {
    let account = serde_json::json!({"hasCompletedOnboarding": true, "oauthAccount": {
        "accountUuid": ACCOUNT, "organizationUuid": ORGANIZATION,
        "emailAddress": "canary@example.invalid", "organizationName": "Canary"}});
    let credentials = serde_json::json!({"claudeAiOauth": {
        "accessToken": "aurora-placeholder", "refreshToken": "aurora-placeholder",
        "expiresAt": 4_102_444_800_000_u64, "scopes": ["user:inference", "user:profile"],
        "subscriptionType": "max"}});
    std::fs::write(home.join(".claude.json"), account.to_string()).unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(
        home.join(".claude/.credentials.json"),
        credentials.to_string(),
    )
    .unwrap();
}

const MAIN: &str = "claude-sonnet-4-5";
const SMALL: &str = "claude-haiku-4-5";

impl Pin {
    fn options(&self, base: &str, provider: &str, small: &str) -> SessionOptions {
        let (home, work) = (self.root.join("home"), self.root.join("work"));
        for dir in [&home, &work] {
            let _ = std::fs::remove_dir_all(dir);
            std::fs::create_dir_all(dir).unwrap();
        }
        let mut o = claude_opts(base, &home, "say", None);
        o.working_dir = work;
        if self.signed_in {
            sign_in(&home);
            o.env.push((
                "CLAUDE_CODE_OAUTH_TOKEN".into(),
                "aurora-placeholder".into(),
            ));
        }
        o.model.provider = provider.into();
        o.model.model = MAIN.into();
        o.model.effort = "medium".into();
        o.model.roles = Some(ModelRoleIds {
            large: None,
            medium: None,
            small: Some(small.into()),
        });
        o.model.subagent_role = Some("small".into());
        o
    }

    async fn run(&self, o: SessionOptions) {
        let mut s = self.adapter.start_session(o).await.unwrap();
        let ask = format!("{DELEGATE_NOW}: use a subagent, then say pong.");
        let events = drain(s.run_turn(turn(&ask)).await.unwrap()).await;
        s.release().await.unwrap();
        assert!(
            matches!(events.last(), Some(HarnessEvent::Done { .. })),
            "{events:?}"
        );
    }

    /// Every request `up` saw, having seen at least one for each of `asked`.
    fn all(up: &HarnessUpstream, asked: &[&str]) -> Vec<Seen> {
        for model in asked {
            assert!(
                models(up).iter().any(|m| m == model),
                "no request for {model}: {:?}",
                models(up)
            );
        }
        up.requests()
    }

    /// How the CLI talks to an Anthropic key today: no base URL, so to `api.anthropic.com`.
    async fn today(&self) -> Vec<Seen> {
        let up = HarnessUpstream::start_with_all_tools("mcp__aurora__ping", "Bash", "Agent").await;
        let (proxy, ca) = anthropic_stand_in(up.base()).await;
        let mut o = self.options("https://api.anthropic.com", "anthropic", SMALL);
        let ca_file = self.root.join("anthropic-ca.pem");
        std::fs::write(&ca_file, ca).unwrap();
        o.proxy_url = proxy;
        for var in ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE"] {
            o.env.push((var.into(), ca_file.display().to_string()));
        }
        self.run(o).await;
        Self::all(&up, &[MAIN, SMALL])
    }

    /// How it talks to another provider's key today: its base URL, one key, no switch.
    async fn without_the_switch(&self, provider: &str) -> Vec<Seen> {
        let up = HarnessUpstream::start_with_all_tools("mcp__aurora__ping", "Bash", "Agent").await;
        let o = self.options(up.base(), provider, SMALL);
        self.run(o).await;
        Self::all(&up, &[MAIN, SMALL])
    }

    /// Through the router: the default on `provider`, and, with `other`, the small size (and so the
    /// subagent) on a second key of that provider. Returns every request of the default's upstream
    /// and of the second key's (empty without one).
    async fn routed(&self, provider: &str, other: Option<&str>) -> (Vec<Seen>, Vec<Seen>) {
        let first =
            HarnessUpstream::start_with_all_tools("mcp__aurora__ping", "Bash", "Agent").await;
        let second = HarnessUpstream::start().await;
        let small = match other {
            Some(_) => format!("other:{SMALL}"),
            None => SMALL.to_owned(),
        };
        let mut o = self.options(first.base(), provider, &small);
        if let Some(other) = other {
            o.model.routes = Some(vec![ModelRoute {
                prefix: "other".into(),
                secret_id: OTHER_KEY,
                endpoint_id: "other".into(),
                provider: other.into(),
                base_url: second.base().into(),
                dialect: "anthropic_messages".into(),
                client_env: vec![],
                models: vec![SMALL.into()],
            }]);
        }
        let path = SandboxPath::start(&self.adapter, &o).await;
        self.run(path.apply(o)).await;
        match other {
            Some(_) => (Self::all(&first, &[MAIN]), Self::all(&second, &[SMALL])),
            None => (Self::all(&first, &[MAIN, SMALL]), second.requests()),
        }
    }
}

fn pin() -> Option<Pin> {
    let adapter = claude_adapter()?;
    let root = std::env::temp_dir().join(format!("p6-mix-2-pin-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&root).unwrap();
    Some(Pin {
        adapter,
        root,
        signed_in: false,
    })
}

/// What kind of value an id is: never the value.
fn kind_of(value: &str) -> &'static str {
    let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit());
    match value {
        "" => "empty",
        ACCOUNT => "the signed-in account",
        ORGANIZATION => "the signed-in organization",
        v if v.len() == 36 && v.split('-').all(hex) => "uuid",
        v if hex(v) => "hex",
        _ => "text",
    }
}

/// The structure of `metadata.user_id`, a string that holds JSON: each of its keys with the kind of
/// its value.
fn user_id_structure(user_id: &str) -> Vec<String> {
    match serde_json::from_str::<serde_json::Map<String, Value>>(user_id) {
        Ok(fields) => fields
            .iter()
            .map(|(k, v)| format!("{k}: {}", v.as_str().map_or("not a string", kind_of)))
            .collect(),
        Err(_) => vec![format!("not JSON: {}", kind_of(user_id))],
    }
}

/// `text` with every UUID, and every value of `key=` for the billing line's per-request keys,
/// replaced.
fn without_ids(text: &str) -> String {
    let uuid_at = |s: &[u8]| {
        s.len() >= 36
            && s[..36].iter().enumerate().all(|(i, c)| match i {
                8 | 13 | 18 | 23 => *c == b'-',
                _ => c.is_ascii_hexdigit(),
            })
    };
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if uuid_at(&bytes[i..]) {
            out.extend_from_slice(b"UUID");
            i += 36;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let mut out = String::from_utf8(out).unwrap();
    if let Some(at) = out.find("cch=") {
        let end = at + out[at..].find(';').unwrap_or(0);
        out.replace_range(at..end, "cch=_");
    }
    // A subagent's own id, and how long it ran, in what its end tells the main agent.
    let mut masked = String::with_capacity(out.len());
    let mut run = String::new();
    for c in out.chars().chain([' ']) {
        if c.is_ascii_hexdigit() {
            run.push(c);
            continue;
        }
        let id = run.len() >= 12 && run.bytes().any(|b| b.is_ascii_digit());
        masked.push_str(if id { "HEX" } else { &run });
        run.clear();
        masked.push(c);
    }
    masked.pop();
    let mut parts = masked.split("<duration_ms>");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out.push_str("<duration_ms>_");
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_digit()));
    }
    out
}

fn scrub(v: &mut Value) {
    match v {
        Value::String(s) => *s = without_ids(s).replace("other:", ""),
        Value::Array(a) => a.iter_mut().for_each(scrub),
        Value::Object(o) => o.iter_mut().for_each(|(k, v)| match k.as_str() {
            // Ids random per home and per session: their structure is what is compared.
            "user_id" => {
                *v = Value::String(user_id_structure(v.as_str().unwrap_or_default()).join(", "));
            }
            "previous_message_id" => {
                *v = Value::String(if v.is_null() { "none" } else { "an id" }.into());
            }
            _ => scrub(v),
        }),
        _ => {}
    }
}

/// A request with what differs between any two runs masked: every header that travels end to end
/// and the whole body.
fn whole(r: &Seen) -> (std::collections::BTreeMap<String, String>, Value) {
    let headers = r
        .headers
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "host" | "content-length" | "connection"))
        .map(|(k, v)| {
            let random = matches!(
                k.as_str(),
                "x-client-request-id"
                    | "x-claude-code-session-id"
                    | "x-claude-code-prompt-id"
                    | "x-claude-code-agent-id"
            );
            let value = match k.as_str() {
                _ if random => "_".to_owned(),
                // `<tool>=<milliseconds>`: which tools ran is compared, not for how long.
                "x-claude-code-prev-tool-durations" => v
                    .chars()
                    .filter(|c| !c.is_ascii_digit())
                    .collect::<String>(),
                _ => v.clone(),
            };
            (k.clone(), value)
        })
        .collect();
    let mut body = r.body.clone();
    scrub(&mut body);
    (headers, body)
}

/// What a provider could object to: header names, betas, the body's members, whether any cache
/// marker has a scope, and the billing line's attributes.
fn shape(r: &Seen) -> Vec<String> {
    let mut out: Vec<String> = r
        .headers
        .iter()
        .map(|(k, _)| k.clone())
        .filter(|k| {
            !matches!(
                k.as_str(),
                // The hop's own, and the one a routed request is sent without so that its answer
                // can be edited.
                "host" | "content-length" | "connection" | "accept-encoding"
                // The credential's placeholder follows the default's provider (C-1213); the
                // gateway replaces either with the named key's own.
                    | "authorization"
                    | "x-api-key"
            )
        })
        .map(|k| format!("header {k}"))
        .collect();
    out.extend(
        r.header("anthropic-beta")
            .unwrap_or_default()
            .split(',')
            .map(|b| format!("beta {b}")),
    );
    out.extend(
        r.body
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, _)| format!("member {k}")),
    );
    if r.body.to_string().contains(r#""scope":"global""#) {
        out.push("a global cache scope".into());
    }
    for (name, value) in r.body["metadata"].as_object().into_iter().flatten() {
        out.push(format!("metadata {name}"));
        if name == "user_id" {
            let structure = user_id_structure(value.as_str().unwrap_or_default());
            out.extend(structure.into_iter().map(|f| format!("user_id {f}")));
        }
    }
    let line = r.body["system"][0]["text"].as_str().unwrap_or_default();
    out.extend(
        line.strip_prefix("x-anthropic-billing-header: ")
            .unwrap_or_default()
            .split(';')
            .filter_map(|a| a.trim().split_once('='))
            .map(|(k, _)| format!("billing {k}")),
    );
    out.sort();
    out
}

/// What the CLI sends only to Anthropic's API, as observed; each must be in a request to Anthropic
/// (so that no comparison below passes by both sides lacking it).
const ANTHROPICS_OWN: [&str; 11] = [
    "beta prompt-caching-scope-2026-01-05",
    "beta thinking-binding-controls-2026-08-01",
    "beta cache-diagnosis-2026-04-07",
    "header x-client-request-id",
    "header x-claude-code-prompt-id",
    "header x-claude-code-request-class",
    "header x-claude-code-sandy-plover",
    "member diagnostics",
    "a global cache scope",
    "billing cch",
    "billing cc_prompt_id",
];

fn assert_has_anthropics_own(r: &Seen, who: &str) {
    let shape = shape(r);
    for own in ANTHROPICS_OWN {
        assert!(
            shape.iter().any(|s| s == own),
            "{who} lacks {own}: {shape:?}"
        );
    }
}

/// The model requests of `seen` (`/v1/…`): the others of a run go to `api.anthropic.com` itself,
/// not to the base URL.
fn model_api(seen: &[Seen]) -> Vec<&Seen> {
    seen.iter().filter(|r| r.path.starts_with("/v1/")).collect()
}

fn model_of(r: &Seen) -> &str {
    r.body["model"].as_str().unwrap_or_default()
}

/// Every request, whole and masked, in an order that does not depend on how two streams raced.
fn wholes<'a>(seen: impl IntoIterator<Item = &'a Seen>) -> Vec<String> {
    let mut out: Vec<String> = seen
        .into_iter()
        .map(|r| format!("{} {} {:?}", r.method, r.path, whole(r)))
        .collect();
    out.sort();
    out
}

/// The `(method, path)` pairs of every request.
fn targets(seen: &[Seen]) -> std::collections::BTreeSet<(String, String)> {
    seen.iter()
        .map(|r| (r.method.clone(), r.path.clone()))
        .collect()
}

/// The distinct shapes of the requests for `model`.
fn shapes_for(seen: &[Seen], model: &str) -> std::collections::BTreeSet<Vec<String>> {
    seen.iter()
        .filter(|r| model_of(r) == model)
        .map(shape)
        .collect()
}

/// **Every** request another provider's key got: to the same places as the CLI's own to such a
/// provider without the switch, none with anything of Anthropic's or of a signed-in account, and for
/// each model the same shapes.
fn assert_all_like_without_the_switch(got: &[Seen], plain: &[Seen], who: &str) {
    assert_eq!(targets(got), targets(plain), "{who}: where requests went");
    for r in got {
        let shape = shape(r);
        for own in ANTHROPICS_OWN {
            assert!(!shape.iter().any(|s| s == own), "{who} was sent {own}");
        }
        let sent = format!("{:?}{}", r.headers, r.body);
        for id in [ACCOUNT, ORGANIZATION] {
            assert!(!sent.contains(id), "{who} was told an account's id: {sent}");
        }
        if r.body["metadata"]["user_id"].is_string() {
            assert!(
                shape.iter().any(|s| s == "user_id account_uuid: empty"),
                "{who}: {shape:?}"
            );
        }
    }
    let asked: std::collections::BTreeSet<&str> = got.iter().map(model_of).collect();
    for model in asked {
        assert_eq!(
            shapes_for(got, model),
            shapes_for(plain, model),
            "{who}: {model}"
        );
    }
}

/// **Every** request an Anthropic key got in a mixed turn has all that today's have for that model.
/// The one beta more is the CLI's, sent where the default's placeholder is a bearer token.
fn assert_all_like_today(got: &[Seen], today: &[Seen], who: &str) {
    let today = shapes_for(today, SMALL);
    assert!(!got.is_empty(), "{who}");
    for r in got {
        let mut shape = shape(r);
        if !today.contains(&shape) {
            shape.retain(|s| s != "beta tool-provenance-2026-10-26");
        }
        assert!(
            today.contains(&shape),
            "{who}: {shape:#?}\ntoday: {today:#?}"
        );
    }
}

#[tokio::test]
async fn claude_code_still_honours_the_first_party_switch() {
    let Some(pin) = pin() else { return };
    let today = pin.today().await;
    let main = today.iter().find(|r| model_of(r) == MAIN).unwrap();
    assert_has_anthropics_own(main, "today's request");
    let (routed, _) = pin.routed("anthropic", None).await;
    assert_eq!(
        wholes(model_api(&routed)),
        wholes(model_api(&today)),
        "every model request, the subagent's included"
    );
}

#[tokio::test]
async fn an_anthropic_default_stays_as_today_and_another_key_gets_nothing_of_anthropics() {
    let Some(pin) = pin() else { return };
    let today = pin.today().await;
    let plain = pin.without_the_switch("litellm").await;
    let (anthropic, other) = pin.routed("anthropic", Some("litellm")).await;
    // The same requests as today's: the second key's prefix is all that is new to them, in the text
    // that lists the sizes.
    let todays_main = model_api(&today)
        .into_iter()
        .filter(|r| model_of(r) == MAIN);
    assert_eq!(wholes(model_api(&anthropic)), wholes(todays_main));
    assert_all_like_without_the_switch(&other, &plain, "the second key");
}

#[tokio::test]
async fn another_default_gets_nothing_of_anthropics_and_a_second_anthropic_key_gets_all() {
    let Some(pin) = pin() else { return };
    let plain = pin.without_the_switch("litellm").await;
    let today = pin.today().await;
    let (default, anthropic) = pin.routed("litellm", Some("anthropic")).await;
    assert_all_like_without_the_switch(&default, &plain, "the default on another provider");
    assert_all_like_today(&anthropic, &today, "the second key, Anthropic's");
}

/// (SEC-182) The same two turns with the home signed in to an account and an OAuth token
/// placeholder beside the router's own, which is how the CLI would come by an account id: no other
/// provider is told one, and `metadata.user_id` is built as it is without the switch.
#[tokio::test]
async fn signed_in_to_an_account_no_other_provider_is_told_whose() {
    let Some(mut pin) = pin() else { return };
    pin.signed_in = true;
    let plain = pin.without_the_switch("litellm").await;
    for r in plain.iter().filter(|r| r.body["metadata"].is_object()) {
        eprintln!(
            "without the switch: {:?}",
            user_id_structure(r.body["metadata"]["user_id"].as_str().unwrap())
        );
    }
    let (_, other) = pin.routed("anthropic", Some("litellm")).await;
    assert_all_like_without_the_switch(&other, &plain, "the second key, signed in");
    let (default, _) = pin.routed("litellm", Some("anthropic")).await;
    assert_all_like_without_the_switch(&default, &plain, "the other default, signed in");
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
