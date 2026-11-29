//! (P6-MIX-2, C-1213, SEC-182 (4), (6)) What each adapter renders for a turn that asks for the model
//! router: the router's address wherever its own endpoint went, harness ids as they are, and no
//! way to render an endpoint's URL. Each adapter's own goldens cover a turn without
//! `default_secret_id`, which renders as before.

use std::path::Path;

use aurora_protocol::runner::{ModelChoice, ModelRoleIds, ModelRoute};
use uuid::Uuid;

use crate::harness::{HarnessAdapter, McpBridgeSpec, SessionOptions};

const ROUTER: &str = "http://127.0.0.1:40111";
/// In every endpoint URL a choice carries, and so in nothing a routed adapter renders.
const ENDPOINT: &str = "endpoint.example";

/// One adapter's whole rendering for a session: its environment, arguments and files as one text.
type Rendering = fn(&SessionOptions) -> Result<String, crate::harness::HarnessError>;

fn claude(o: &SessionOptions) -> Result<String, crate::harness::HarnessError> {
    let s = super::claude_code::config::launch_spec(o, None)?;
    Ok(format!("{:?} {:?}", s.env, s.args))
}

fn codex(o: &SessionOptions) -> Result<String, crate::harness::HarnessError> {
    use super::codex::config::{launch_spec, render_config};
    let s = launch_spec(o, Path::new("/c"), None, "p");
    Ok(format!("{:?} {:?} {}", s.env, s.args, render_config(o)?))
}

fn pi(o: &SessionOptions) -> Result<String, crate::harness::HarnessError> {
    use super::pi::config::{launch_spec, render_files};
    let s = launch_spec(o, Path::new("/c"), Path::new("/s"), "ref");
    Ok(format!("{:?} {:?} {:?}", s.env, s.args, render_files(o)?))
}

fn goose(o: &SessionOptions) -> Result<String, crate::harness::HarnessError> {
    use super::goose::config::{launch_spec, render_files};
    let s = launch_spec(o, Path::new("/r"), "ref", false, "p")?;
    Ok(format!("{:?} {:?} {:?}", s.env, s.args, render_files(o)?))
}

fn opencode(o: &SessionOptions) -> Result<String, crate::harness::HarnessError> {
    use super::opencode::config::{launch_spec, render_files};
    let s = launch_spec(o, Path::new("/r"), None, "p");
    Ok(format!("{:?} {:?} {:?}", s.env, s.args, render_files(o)?))
}

/// `(adapter, rendering, the dialects it speaks that a router can send)`.
fn adapters() -> Vec<(&'static str, Rendering, &'static [&'static str])> {
    vec![
        ("claude-code", claude, &["anthropic_messages"]),
        ("codex", codex, &["openai_responses"]),
        (
            "pi",
            pi,
            &["anthropic_messages", "openai_responses", "openai_chat"],
        ),
        ("goose", goose, &["anthropic_messages", "openai_chat"]),
        (
            "opencode",
            opencode,
            &["anthropic_messages", "openai_responses", "openai_chat"],
        ),
    ]
}

/// A choice as the API sends one, with the endpoint's URL everywhere it can be: `base_url` and the
/// placeholder environment, as each provider builds it.
fn choice(provider: &str, dialect: &str) -> ModelChoice {
    let url = format!("https://{provider}.{ENDPOINT}");
    let client_env = if dialect.starts_with("anthropic") {
        vec![("ANTHROPIC_BASE_URL".into(), url.clone())]
    } else {
        vec![("OPENAI_BASE_URL".into(), format!("{url}/v1"))]
    };
    ModelChoice {
        provider: provider.into(),
        endpoint_id: "main".into(),
        base_url: url,
        dialect: dialect.into(),
        model: "claude-sonnet-4-5".into(),
        effort: "medium".into(),
        client_env,
        roles: None,
        subagent_role: None,
        model_meta: None,
        routes: None,
        default_secret_id: Some(Uuid::from_u128(1)),
        upstream_dialect: None,
    }
}

/// The supervisor's session environment: the choice's `client_env` among it.
fn options(model: ModelChoice, router: Option<&str>) -> SessionOptions {
    SessionOptions {
        conversation_id: Uuid::nil(),
        working_dir: "/workspace".into(),
        resume_ref: None,
        env: model.client_env.clone(),
        model,
        proxy_url: "http://127.0.0.1:40222".into(),
        router_url: router.map(str::to_owned),
        mcp_bridge: McpBridgeSpec {
            command: vec!["/bridge".into()],
        },
    }
}

fn providers(dialect: &str) -> &'static [&'static str] {
    if dialect.starts_with("anthropic") {
        &["anthropic", "litellm", "openai_compatible"]
    } else {
        &["openai", "litellm", "openai_compatible", "azure_openai"]
    }
}

#[test]
fn every_adapter_renders_the_router_in_its_endpoints_place() {
    for (name, render, dialects) in adapters() {
        for dialect in dialects {
            for provider in providers(dialect) {
                let who = format!("{name} {provider} {dialect}");
                let out = render(&options(choice(provider, dialect), Some(ROUTER)))
                    .unwrap_or_else(|e| panic!("{who}: {e:?}"));
                assert!(out.contains(ROUTER), "{who}: {out}");
                assert!(!out.contains(ENDPOINT), "{who}: {out}");
                // The address alone: the path convention is the harness client's, and each
                // route's URL carries the endpoint's own `/v1`.
                for (at, _) in out.match_indices(ROUTER) {
                    assert!(
                        !out[at + ROUTER.len()..].starts_with('/'),
                        "{who}: a path after the router's address: {out}"
                    );
                }
            }
        }
    }
}

#[test]
fn no_adapter_can_render_an_endpoint_for_a_turn_that_asks_for_the_router() {
    for (name, render, dialects) in adapters() {
        for dialect in dialects {
            for provider in providers(dialect) {
                // A default key and no router: nothing at all is rendered.
                let e = render(&options(choice(provider, dialect), None))
                    .expect_err(&format!("{name} {provider} {dialect}"));
                assert_eq!(e.code, crate::harness::MODEL_CONNECTION_UNAVAILABLE);
                // And the other way: a router no choice asked for is refused too.
                let mut direct = choice(provider, dialect);
                direct.default_secret_id = None;
                assert!(render(&options(direct, Some(ROUTER))).is_err(), "{name}");
            }
        }
    }
    // The path-model dialects have no router.
    for dialect in ["anthropic_bedrock", "anthropic_vertex"] {
        for router in [None, Some(ROUTER)] {
            assert!(claude(&options(choice("bedrock", dialect), router)).is_err());
        }
    }
}

#[test]
fn claude_code_is_given_the_router_on_every_provider_with_the_providers_own_placeholders() {
    use super::claude_code::config::model_env;
    let get = |env: &[(String, String)], k: &str| {
        env.iter()
            .filter(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .collect::<Vec<_>>()
    };
    let mut m = choice("anthropic", "anthropic_messages");
    m.roles = Some(ModelRoleIds {
        large: Some("claude-opus-4-5".into()),
        medium: Some("personal:claude-sonnet-4-5".into()),
        small: Some("personal:llama3:8b".into()),
    });
    m.subagent_role = Some("small".into());
    let env = model_env(&m, Some(ROUTER)).unwrap();
    assert_eq!(get(&env, "ANTHROPIC_BASE_URL"), [ROUTER]);
    assert_eq!(get(&env, "ANTHROPIC_API_KEY"), ["aurora-placeholder"]);
    assert!(get(&env, "ANTHROPIC_AUTH_TOKEN").is_empty());
    assert_eq!(get(&env, "ANTHROPIC_MODEL"), ["claude-sonnet-4-5"]);
    assert_eq!(
        get(&env, "ANTHROPIC_DEFAULT_SONNET_MODEL"),
        ["personal:claude-sonnet-4-5"]
    );
    assert_eq!(
        get(&env, "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
        ["personal:llama3:8b"]
    );
    // (D-528(c)) Still the alias of the size.
    assert_eq!(get(&env, "CLAUDE_CODE_SUBAGENT_MODEL"), ["haiku"]);
    m.provider = "litellm".into();
    let env = model_env(&m, Some(ROUTER)).unwrap();
    assert_eq!(get(&env, "ANTHROPIC_BASE_URL"), [ROUTER]);
    assert_eq!(get(&env, "ANTHROPIC_AUTH_TOKEN"), ["aurora-placeholder"]);
    assert!(get(&env, "ANTHROPIC_API_KEY").is_empty());
}

/// (D-528(r)) Behind a base URL, Claude Code takes the endpoint for a third party and drops
/// Anthropic-only request features. Where any key behind the router is Anthropic's, it is told
/// otherwise (the router takes those features out of what goes to the other keys); with none, and
/// on every turn without a router, it is left alone.
#[test]
fn claude_code_keeps_treating_anthropic_keys_as_anthropics_api() {
    use super::claude_code::config::{build_env, model_env};
    const VAR: &str = "_CLAUDE_CODE_ASSUME_FIRST_PARTY_BASE_URL";
    let set = |env: &[(String, String)]| {
        env.iter()
            .filter(|(k, _)| k == VAR)
            .map(|(_, v)| v.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    let route = |provider: &str| ModelRoute {
        prefix: "other".into(),
        secret_id: Uuid::from_u128(2),
        endpoint_id: "o".into(),
        provider: provider.into(),
        base_url: "https://o.example".into(),
        dialect: "anthropic_messages".into(),
        client_env: vec![],
        models: vec![],
    };
    let mut m = choice("anthropic", "anthropic_messages");
    assert_eq!(set(&model_env(&m, Some(ROUTER)).unwrap()), ["1"]);
    m.routes = Some(vec![route("anthropic")]);
    assert_eq!(set(&model_env(&m, Some(ROUTER)).unwrap()), ["1"]);
    m.routes = Some(vec![route("anthropic"), route("litellm")]);
    assert_eq!(set(&model_env(&m, Some(ROUTER)).unwrap()), ["1"]);
    let claude = super::claude_code::ClaudeCodeAdapter::default();
    for provider in ["litellm", "openai_compatible"] {
        let mut m = choice(provider, "anthropic_messages");
        assert!(set(&model_env(&m, Some(ROUTER)).unwrap()).is_empty());
        assert!(!claude.sends_first_party(&m));
        m.routes = Some(vec![route("litellm")]);
        assert!(set(&model_env(&m, Some(ROUTER)).unwrap()).is_empty());
        // An Anthropic key among the extra ones is enough.
        m.routes = Some(vec![route("litellm"), route("anthropic")]);
        assert_eq!(set(&model_env(&m, Some(ROUTER)).unwrap()), ["1"]);
        assert!(claude.sends_first_party(&m));
    }
    // The router takes the Anthropic-only parts out exactly when the CLI was told to send them:
    // no other harness is told, so its requests pass as they come.
    assert!(claude.sends_first_party(&choice("anthropic", "anthropic_messages")));
    let anthropic = choice("anthropic", "anthropic_messages");
    assert!(!super::goose::GooseAdapter::default().sends_first_party(&anthropic));
    assert!(!super::opencode::OpenCodeAdapter::default().sends_first_party(&anthropic));
    assert!(!super::pi::PiAdapter::default().sends_first_party(&anthropic));
    let mut direct = choice("anthropic", "anthropic_messages");
    direct.default_secret_id = None;
    assert!(set(&model_env(&direct, None).unwrap()).is_empty());
    // Nothing but the adapter says so.
    for default_key in [None, Some(Uuid::from_u128(1))] {
        let mut m = choice("litellm", "anthropic_messages");
        m.default_secret_id = default_key;
        m.client_env.push((VAR.into(), "1".into()));
        let router = default_key.map(|_| ROUTER);
        assert!(set(&build_env(&options(m, router)).unwrap()).is_empty());
    }
}

#[test]
fn goose_and_opencode_use_harness_ids() {
    let mut m = choice("litellm", "openai_chat");
    m.roles = Some(ModelRoleIds {
        large: None,
        medium: None,
        small: Some("personal:llama3:8b".into()),
    });
    m.subagent_role = Some("small".into());
    let o = options(m, Some(ROUTER));
    let out = goose(&o).unwrap();
    assert!(
        out.contains(r#"("GOOSE_SUBAGENT_MODEL", "personal:llama3:8b")"#),
        "{out}"
    );
    assert!(
        out.contains(&format!(r#"("LITELLM_HOST", "{ROUTER}")"#)),
        "{out}"
    );
    let config = super::opencode::config::render_config(&o).unwrap();
    let v: serde_json::Value = serde_json::from_str(&config).unwrap();
    assert_eq!(v["provider"]["aurora"]["options"]["baseURL"], ROUTER);
    assert_eq!(v["small_model"], "aurora/personal:llama3:8b");
    assert_eq!(v["agent"]["general"]["model"], "aurora/personal:llama3:8b");
    assert!(v["provider"]["aurora"]["models"]["personal:llama3:8b"].is_object());
}

#[test]
fn each_adapter_renders_a_routes_url_as_it_renders_its_own() {
    let env = vec![(
        "OPENAI_BASE_URL".to_owned(),
        "https://llm.example/openai/v1/".to_owned(),
    )];
    let at = |a: &dyn HarnessAdapter, dialect: &str, base: &str| {
        a.rendered_base("litellm", dialect, base, &env)
    };
    let claude = super::claude_code::ClaudeCodeAdapter::default();
    let codex = super::codex::CodexAdapter::default();
    let pi = super::pi::PiAdapter::default();
    let goose = super::goose::GooseAdapter::default();
    let opencode = super::opencode::OpenCodeAdapter::default();
    let base = "https://llm.example/v1/";
    assert_eq!(
        at(&claude, "anthropic_messages", "https://a.example"),
        "https://a.example"
    );
    assert_eq!(
        at(&codex, "openai_responses", base),
        "https://llm.example/openai/v1"
    );
    assert_eq!(at(&pi, "anthropic_messages", base), "https://llm.example");
    assert_eq!(
        at(&pi, "openai_chat", base),
        "https://llm.example/openai/v1"
    );
    assert_eq!(
        at(&goose, "anthropic_messages", base),
        "https://llm.example"
    );
    assert_eq!(
        at(&goose, "openai_chat", base),
        "https://llm.example/openai"
    );
    assert_eq!(
        at(&opencode, "anthropic_messages", base),
        "https://llm.example/v1"
    );
    assert_eq!(
        at(&opencode, "openai_responses", base),
        "https://llm.example/openai/v1"
    );
}

/// (D-528(i)) `harness.env`, which a turn rewrites for the terminal: no router there, so the
/// endpoint itself and the default key's sizes only.
#[test]
fn the_terminals_file_is_written_for_the_direct_path() {
    let dir = std::env::temp_dir().join(format!("p6-mix-2-harness-env-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let env = crate::harness_env::HarnessEnv::new(crate::harness_env::HarnessEnvConfig {
        path: dir.join("harness.env"),
        enabled: vec!["claude-code".into()],
        proxy_url: "http://127.0.0.1:3128".into(),
        ca_path: "/run/aurora/ca.pem".into(),
    });
    for (harness, dialect) in [
        ("claude-code", "anthropic_messages"),
        ("codex", "openai_responses"),
        ("pi", "openai_chat"),
        ("goose", "openai_chat"),
        ("opencode", "openai_chat"),
    ] {
        let mut m = choice("litellm", dialect);
        m.roles = Some(ModelRoleIds {
            large: Some("opus-direct".into()),
            medium: Some("personal:sonnet-routed".into()),
            small: None,
        });
        m.subagent_role = Some("medium".into());
        m.routes = Some(vec![ModelRoute {
            prefix: "personal".into(),
            secret_id: Uuid::from_u128(2),
            endpoint_id: "p".into(),
            provider: "litellm".into(),
            base_url: "https://personal.example".into(),
            dialect: dialect.into(),
            client_env: vec![],
            models: vec!["sonnet-routed".into()],
        }]);
        env.apply_turn(harness, &m).unwrap();
        let file = std::fs::read_to_string(dir.join("harness.env")).unwrap();
        assert!(file.contains(ENDPOINT), "{harness}: {file}");
        assert!(!file.contains("sonnet-routed"), "{harness}: {file}");
        assert!(!file.contains("UNAVAILABLE"), "{harness}: {file}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
