#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-MIX-1 (D-468, D-528, C-1207..C-1211, SEC-182; docs/18 §Model sizes from several keys): each
//! model size names a granted key and a model. Save, selection and routes, readiness, the grouped
//! listing and usage through the turn's stored routes.

use crate::common::*;
use crate::hosted::{Live, Rig, rig_with};
use aurora_config::{KeyOrigin, LlmEndpoint, ModelInfoEntry};
use aurora_core::token::{self, TokenPrefix};
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn lite(id: &str) -> LlmEndpoint {
    LlmEndpoint {
        id: id.into(),
        provider: "litellm".into(),
        base_url: Some("http://127.0.0.1:1".into()),
        default_model: Some("m-def".into()),
        ..Default::default()
    }
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

/// Endpoints: the rig's `anthropic`, a second anthropic one with an allow-list, and LiteLLM ones for
/// each case. `aigw` (when given) is a wiremock LiteLLM that answers key listings.
async fn rig_at(aigw: Option<String>) -> Rig {
    rig_of(aigw, true).await
}

/// (P6-MIX-4) The rig with `hosted.model_translation` off: a key in another format is of no use.
async fn rig_without_translation() -> Rig {
    rig_of(None, false).await
}

async fn rig_of(aigw: Option<String>, translation: bool) -> Rig {
    let r = rig_with(move |c| {
        c.hosted.model_translation = translation;
        c.governance.allowed_key_scopes = vec!["organization".into(), "workspace".into()];
        c.hosted.enabled_harnesses = strs(&["claude-code", "codex", "pi"]);
        c.hosted.allow_fake_harness = true;
        c.terminal.enabled = true;
        if let Some(e) = c.llm.endpoints.iter_mut().find(|e| e.id == "anthropic") {
            e.model_info.insert(
                "claude-big".into(),
                ModelInfoEntry {
                    context_window: Some(200_000),
                    capabilities: vec![],
                },
            );
        }
        c.llm.endpoints.push(LlmEndpoint {
            id: "anthropic-listed".into(),
            provider: "anthropic".into(),
            default_model: Some("claude-test".into()),
            allowed_models: strs(&["claude-test", "claude-big"]),
            ..Default::default()
        });
        c.llm.endpoints.push(lite("team"));
        c.llm.endpoints.push(LlmEndpoint {
            models: strs(&["m-def", "m-big", "m-other"]),
            allowed_models: strs(&["m-def", "m-big", "m-other"]),
            ..lite("listed")
        });
        c.llm.endpoints.push(LlmEndpoint {
            models: strs(&["m-def", "backup:m-x"]),
            ..lite("colon")
        });
        c.llm.endpoints.push(LlmEndpoint {
            dialects: strs(&["openai_chat"]),
            ..lite("oai")
        });
        c.llm.endpoints.push(LlmEndpoint {
            model_roles: [("large".to_owned(), "m-role".to_owned())].into(),
            ..lite("roled")
        });
        c.llm.endpoints.push(LlmEndpoint {
            dialects: strs(&["anthropic_bedrock"]),
            default_model: Some("m-bed".into()),
            ..lite("bed")
        });
        c.llm.endpoints.push(LlmEndpoint {
            key_origin: Some(KeyOrigin {
                method: "litellm_team".into(),
                allowed_team_ids: vec!["t1".into()],
                ..Default::default()
            }),
            ..lite("teamorigin")
        });
        if let Some(base) = aigw {
            c.llm.endpoints.push(LlmEndpoint {
                base_url: Some(base),
                default_model: None,
                ..lite("aigw")
            });
        }
    })
    .await;
    sqlx::query(
        "UPDATE runners SET capabilities = jsonb_set(capabilities, '{harnesses}',
             '[\"fake\",\"claude-code\",\"codex\",\"pi\"]')",
    )
    .execute(r.h.pool())
    .await
    .unwrap();
    r
}

async fn rig() -> Rig {
    rig_at(None).await
}

fn provider_of(endpoint: &str) -> &'static str {
    if endpoint.starts_with("anthropic") {
        "anthropic"
    } else {
        "litellm"
    }
}

/// A key named `name` on `endpoint`, not granted. Keys are created in call order, so the first
/// LiteLLM one an agent is granted is its default (`provider_preference` puts LiteLLM first).
async fn secret_in(r: &Rig, ws: Option<Uuid>, name: &str, endpoint: &str, status: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO secrets (id, org_id, workspace_id, name, kind, llm_provider, llm_auth_mode,
            llm_endpoint_id, host_pattern, injection, value_source, value_ref, status)
         VALUES ($1,$2,$3,$4,'llm',$5,'api_key',$6,'127.0.0.1','{}','managed','x',$7)",
    )
    .bind(id)
    .bind(r.org)
    .bind(ws)
    .bind(name)
    .bind(provider_of(endpoint))
    .bind(endpoint)
    .bind(status)
    .execute(r.h.pool())
    .await
    .unwrap();
    id
}

async fn grant(r: &Rig, agent: Uuid, secret: Uuid) {
    sqlx::query("INSERT INTO grants (id, workspace_id, agent_id, secret_id) VALUES ($1,$2,$3,$4)")
        .bind(Uuid::now_v7())
        .bind(r.ws)
        .bind(agent)
        .bind(secret)
        .execute(r.h.pool())
        .await
        .unwrap();
}

async fn key(r: &Rig, agent: Uuid, name: &str, endpoint: &str) -> Uuid {
    let s = secret_in(r, None, name, endpoint, "active").await;
    grant(r, agent, s).await;
    s
}

async fn agent(r: &Rig, handle: &str, harness: &str) -> Uuid {
    let a = r.agent(handle, false).await;
    sqlx::query("UPDATE agents SET harness = $2 WHERE id = $1")
        .bind(a)
        .bind(harness)
        .execute(r.h.pool())
        .await
        .unwrap();
    a
}

/// A `claude-code` agent with a team key (the default) and a personal Anthropic key.
async fn mixed(r: &Rig, handle: &str) -> (Uuid, Uuid, Uuid) {
    let a = agent(r, handle, "claude-code").await;
    let team = key(r, a, &format!("Team LiteLLM {handle}"), "team").await;
    let own = key(r, a, "Personal Claude", "anthropic").await;
    (a, team, own)
}

fn level(secret: Uuid, model: &str) -> Value {
    json!({"secret_id": secret, "model": model})
}

async fn store(r: &Rig, a: Uuid, roles: Value, subagent: &str) {
    sqlx::query("UPDATE agents SET model_roles = $2, subagent_model = $3 WHERE id = $1")
        .bind(a)
        .bind(roles)
        .bind(subagent)
        .execute(r.h.pool())
        .await
        .unwrap();
}

async fn stored(r: &Rig, a: Uuid) -> Option<Value> {
    sqlx::query_scalar("SELECT model_roles FROM agents WHERE id = $1")
        .bind(a)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

async fn owner(r: &Rig) -> String {
    let u = r.h.user("owner@x.io", false).await;
    r.h.member(r.org, u, "member", "active").await;
    r.h.bind_ws(r.ws, u, "owner").await;
    let (_, s) = r.h.good_session(u).await;
    cookie(&s)
}

async fn call(r: &Rig, ck: &str, m: Method, uri: &str, body: Option<Value>) -> (u16, Value) {
    let (s, _, v) =
        r.h.send(m, uri, &[("cookie", ck), ("origin", ORIGIN)], body)
            .await;
    (s.as_u16(), v)
}

async fn patch(r: &Rig, ck: &str, a: Uuid, body: Value) -> (u16, Value) {
    call(r, ck, Method::PATCH, &format!("/v1/agents/{a}"), Some(body)).await
}

async fn readiness(r: &Rig, ck: &str, a: Uuid) -> Value {
    let (s, v) = call(
        r,
        ck,
        Method::GET,
        &format!("/v1/agents/{a}/model-readiness"),
        None,
    )
    .await;
    assert_eq!(s, 200, "{v}");
    v
}

fn code(v: &Value) -> Option<&str> {
    v["error"]["code"].as_str()
}

/// No refusal, notice or reply names the router (D-528(p)).
fn transparent(v: &impl ToString) {
    let t = v.to_string().to_lowercase();
    assert!(!t.replace("model_router", "").contains("router"), "{t}");
}

const ROUTER: &[&str] = &["steer", "resume", "model_router"];
const OLD: &[&str] = &["steer", "resume"];

async fn basis(r: &Rig, turn: &str) -> Value {
    sqlx::query_scalar("SELECT model_basis FROM turns WHERE id = $1::uuid")
        .bind(turn)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

async fn notices(r: &Rig, lv: &Live) -> Vec<String> {
    r.events(lv.conv)
        .await
        .into_iter()
        .filter(|(t, _)| t == "notice")
        .map(|(_, p)| p["text"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// The home sync's render inputs, where the instructions' Models line comes from.
fn instructions(home: &[Value]) -> String {
    home.iter()
        .find(|p| p["part"]["kind"] == "render_inputs")
        .map(|p| p["part"]["entries"].to_string())
        .expect("a render inputs part")
}

async fn started(r: &Rig, lv: &Live, turn: &str) {
    let s = r
        .report(lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    assert_eq!(s, "applied");
}

// ---- Save (C-1207) ----

#[tokio::test]
async fn a_level_can_name_only_a_granted_usable_key() {
    // With translation off a key in another format is unusable; see the translation cases below.
    let r = rig_without_translation().await;
    let ck = owner(&r).await;
    let a = agent(&r, "grants", "claude-code").await;
    key(&r, a, "Team", "team").await;

    let ungranted = secret_in(&r, None, "Ungranted", "team", "active").await;
    let other_ws = r.h.workspace(r.org).await;
    let foreign = secret_in(&r, Some(other_ws), "Foreign", "team", "active").await;
    grant(&r, a, foreign).await;
    let revoked = key(&r, a, "Revoked", "team").await;
    sqlx::query("DELETE FROM grants WHERE secret_id = $1")
        .bind(revoked)
        .execute(r.h.pool())
        .await
        .unwrap();
    let disabled = secret_in(&r, None, "Disabled", "team", "rejected").await;
    grant(&r, a, disabled).await;
    let unverified = key(&r, a, "Unverified", "teamorigin").await;
    let chat_only = key(&r, a, "Chat only", "oai").await;

    for (secret, reason) in [
        (ungranted, "not_granted"),
        (foreign, "not_granted"),
        (revoked, "not_granted"),
        (Uuid::now_v7(), "not_granted"),
        (disabled, "not_active"),
        (unverified, "origin_unverified"),
        (chat_only, "no_shared_dialect"),
    ] {
        for size in ["large", "small"] {
            let (s, v) = patch(
                &r,
                &ck,
                a,
                json!({"model_roles": {size: level(secret, "m-x")}}),
            )
            .await;
            assert_eq!(
                (s, code(&v)),
                (422, Some("model_level_key_unusable")),
                "{reason}: {v}"
            );
            let d = &v["error"]["details"];
            assert_eq!(d["field"], format!("model_roles.{size}"), "{v}");
            assert_eq!(d["secret_id"], secret.to_string(), "{v}");
            assert_eq!(d["reason"], reason, "{v}");
            transparent(&v);
        }
    }
    assert_eq!(stored(&r, a).await, None, "nothing was stored");
}

#[tokio::test]
async fn the_dialect_the_model_and_the_id_collision_are_checked() {
    // With translation off a size needs a key in the turn's format.
    let r = rig_without_translation().await;
    let ck = owner(&r).await;
    // `pi` speaks chat too, so the chat-only key is usable; it does not serve the turn dialect.
    let a = agent(&r, "dialect", "pi").await;
    key(&r, a, "Team", "team").await;
    let chat = key(&r, a, "Chat only", "oai").await;
    let (s, v) = patch(
        &r,
        &ck,
        a,
        json!({"model_roles": {"medium": level(chat, "m-oai")}}),
    )
    .await;
    assert_eq!(
        (s, code(&v)),
        (422, Some("model_level_dialect_mismatch")),
        "{v}"
    );
    assert_eq!(v["error"]["details"]["field"], "model_roles.medium");
    assert_eq!(v["error"]["details"]["secret_id"], chat.to_string());
    assert_eq!(v["error"]["details"]["dialect"], "anthropic_messages");
    transparent(&v);

    let listed = key(&r, a, "Listed", "listed").await;
    for bad in ["a b", "$(id)", "a'b", &"a".repeat(201)] {
        let (s, v) = patch(
            &r,
            &ck,
            a,
            json!({"model_roles": {"small": level(listed, bad)}}),
        )
        .await;
        assert_eq!((s, code(&v)), (422, Some("model_id_invalid")), "{bad}: {v}");
        assert_eq!(v["error"]["details"]["field"], "model_roles.small");
    }
    let (s, v) = patch(
        &r,
        &ck,
        a,
        json!({"model_roles": {"large": level(listed, "m-nope")}}),
    )
    .await;
    assert_eq!((s, code(&v)), (422, Some("llm_model_not_allowed")), "{v}");
    assert_eq!(v["error"]["details"]["field"], "model_roles.large");
    assert_eq!(v["error"]["details"]["model"], "m-nope");
    assert_eq!(
        v["error"]["details"]["allowed_models"],
        json!(["m-def", "m-big", "m-other"])
    );
    transparent(&v);

    // The default key serves `backup:m-x`; the key named "Backup" would write its `m-x` the same way.
    let b = agent(&r, "collide", "claude-code").await;
    key(&r, b, "Main", "colon").await;
    let backup = key(&r, b, "Backup", "team").await;
    let (s, v) = patch(
        &r,
        &ck,
        b,
        json!({"model_roles": {"large": level(backup, "m-x")}}),
    )
    .await;
    assert_eq!(
        (s, code(&v)),
        (422, Some("model_level_id_collision")),
        "{v}"
    );
    assert_eq!(v["error"]["details"]["field"], "model_roles.large");
    assert_eq!(v["error"]["details"]["harness_model_id"], "backup:m-x");
    assert!(
        !v["error"]["message"].as_str().unwrap().contains("backup:"),
        "no prefixed id in a message: {v}"
    );
    transparent(&v);
}

#[tokio::test]
async fn levels_on_two_keys_are_saved_null_clears_and_a_v1_body_is_refused() {
    let r = rig().await;
    let ck = owner(&r).await;
    let (a, team, own) = mixed(&r, "save").await;
    let (s, v) = patch(
        &r,
        &ck,
        a,
        json!({"model_roles": {"large": level(own, "claude-big"), "small": level(team, "m-small")},
               "subagent_model": "large"}),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v["model_roles"],
        json!({"large": level(own, "claude-big"), "medium": null, "small": level(team, "m-small")})
    );
    assert_eq!(v["subagent_model"], "large");
    assert_eq!(
        stored(&r, a).await,
        Some(json!({"large": level(own, "claude-big"), "small": level(team, "m-small")}))
    );
    for v1 in [
        json!({"endpoint_id": "team", "large": "m-big"}),
        json!({"large": "m-big"}),
        json!({"endpoint_id": "team"}),
        json!({"subagent": level(own, "claude-big")}),
        json!({"large": level(own, "claude-big"), "subagent": level(own, "claude-big")}),
        json!({"large": {"secret_id": own, "model": "claude-big", "extra": 1}}),
        json!({"large": {"secret_id": "nope", "model": "claude-big"}}),
        json!({"large": {"model": "claude-big"}}),
        json!("large"),
    ] {
        let (s, v) = patch(&r, &ck, a, json!({"model_roles": v1.clone()})).await;
        assert_eq!(
            (s, code(&v)),
            (422, Some("model_roles_invalid")),
            "{v1}: {v}"
        );
        assert_eq!(
            v["error"]["message"],
            "Model sizes now name a key and a model."
        );
    }
    let (s, _) = patch(&r, &ck, a, json!({"subagent_model": "custom"})).await;
    assert_eq!(s, 400, "the subagent model stays a pointer to a size");
    for clear in [json!(null), json!({}), json!({"large": null})] {
        let (s, v) = patch(
            &r,
            &ck,
            a,
            json!({"model_roles": {"small": level(team, "m-small")}}),
        )
        .await;
        assert_eq!(s, 200, "{v}");
        let (s, v) = patch(&r, &ck, a, json!({"model_roles": clear})).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["model_roles"], Value::Null, "{v}");
    }

    // A harness with no sizes does not refuse a save.
    let c = agent(&r, "codex-save", "codex").await;
    let k = key(&r, c, "Codex team", "team").await;
    let (s, v) = patch(
        &r,
        &ck,
        c,
        json!({"model_roles": {"large": level(k, "m-big")}}),
    )
    .await;
    assert_eq!(s, 200, "{v}");

    // The same PATCH moves the default model to the Anthropic key: the sizes are checked against it.
    let d = agent(&r, "move", "claude-code").await;
    let t = key(&r, d, "Team move", "team").await;
    let o = key(&r, d, "Claude move", "anthropic").await;
    let (s, v) = patch(
        &r,
        &ck,
        d,
        json!({"model_endpoint_id": "anthropic", "model_id": "claude-test",
               "model_roles": {"large": level(t, "m-big"), "small": level(o, "claude-big")}}),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        readiness(&r, &ck, d).await["default"]["secret_id"],
        o.to_string()
    );
}

// ---- Selection (C-1208) and readiness (C-1209) ----

#[tokio::test]
async fn a_mixed_agent_gets_routes_and_readiness_equals_the_dispatchers_choice() {
    let r = rig().await;
    let ck = owner(&r).await;
    let (a, team, own) = mixed(&r, "route").await;
    store(
        &r,
        a,
        json!({"large": level(own, "claude-big"), "small": level(team, "m-small")}),
        "large",
    )
    .await;

    let v = readiness(&r, &ck, a).await;
    let d = &v["default"];
    assert_eq!(d["secret_id"], team.to_string(), "{v}");
    assert_eq!(d["key_name"], "Team LiteLLM route");
    assert_eq!(
        d["roles"]["large"],
        json!({"model_id": "claude-big", "source": "agent", "warning": null,
               "harness_model_id": "personal-claude:claude-big", "secret_id": own,
               "key_name": "Personal Claude", "endpoint_id": "anthropic", "provider": "anthropic",
               "default_key": false})
    );
    assert_eq!(
        d["roles"]["small"],
        json!({"model_id": "m-small", "source": "agent", "warning": null,
               "harness_model_id": "m-small", "secret_id": team, "key_name": "Team LiteLLM route",
               "endpoint_id": "team", "provider": "litellm", "default_key": true})
    );
    assert_eq!(
        d["roles"]["medium"],
        json!({"model_id": null, "source": "none", "warning": "role_unset",
               "harness_model_id": null, "secret_id": null, "key_name": null,
               "endpoint_id": null, "provider": null, "default_key": false})
    );
    assert_eq!(d["roles_dropped"], json!([]));
    assert_eq!(d["roles_dropped_reasons"], json!({}));
    assert_eq!(d["subagent_model"], "large");
    assert_eq!(d["subagent_warning"], Value::Null);

    let (lv, home) = r.boot_agent_with(a, ROUTER).await;
    let line = instructions(&home);
    assert!(line.contains("personal-claude:claude-big"), "{line}");
    assert!(
        !line.contains("Personal Claude"),
        "the Models line names ids only: {line}"
    );

    let turn = r.deliver().await;
    let m = &turn["model"];
    assert_eq!(m["default_secret_id"], team.to_string(), "{m}");
    assert_eq!(m["endpoint_id"], "team");
    assert_eq!(
        m["roles"],
        json!({"large": "personal-claude:claude-big", "small": "m-small"})
    );
    assert_eq!(m["subagent_role"], "large");
    assert_eq!(
        m["model_meta"],
        json!([{"model": "personal-claude:claude-big", "context_window": 200_000}])
    );
    let routes = m["routes"].as_array().unwrap();
    assert_eq!(routes.len(), 1, "{m}");
    let route = &routes[0];
    assert_eq!(route["prefix"], "personal-claude");
    assert_eq!(route["secret_id"], own.to_string());
    assert_eq!(route["endpoint_id"], "anthropic");
    assert_eq!(route["provider"], "anthropic");
    assert_eq!(route["base_url"], "https://api.anthropic.com");
    assert_eq!(route["dialect"], "anthropic_messages");
    assert_eq!(route["models"], json!(["claude-big"]));
    assert!(
        route["client_env"]
            .to_string()
            .contains("aurora-placeholder"),
        "{route}"
    );
    // Readiness and the dispatcher are one function.
    assert_eq!(m["default_secret_id"], d["secret_id"]);
    for size in ["large", "small"] {
        assert_eq!(m["roles"][size], d["roles"][size]["harness_model_id"]);
    }

    let b = basis(&r, turn["turn_id"].as_str().unwrap()).await;
    assert_eq!(b["routed"], true, "{b}");
    assert_eq!(
        b["routes"],
        json!([{"prefix": "personal-claude", "secret_id": own,
                "endpoint_id": "anthropic", "provider": "anthropic"}])
    );
    assert_eq!(b["roles"], json!(["personal-claude:claude-big", "m-small"]));
    assert!(notices(&r, &lv).await.is_empty());
}

#[tokio::test]
async fn an_older_computer_gets_neither_field_and_other_key_sizes_wait_for_a_restart() {
    let r = rig().await;
    let (a, team, own) = mixed(&r, "older").await;
    let roles = json!({"large": level(own, "claude-big"), "small": level(team, "m-small")});
    store(&r, a, roles.clone(), "large").await;
    let (lv, home) = r.boot_agent_with(a, OLD).await;
    assert!(
        !instructions(&home).contains("personal-claude:"),
        "the Models line follows what the turn can use"
    );
    let turn = r.deliver().await;
    let m = &turn["model"];
    assert!(m.get("default_secret_id").is_none(), "{m}");
    assert!(m.get("routes").is_none(), "{m}");
    assert_eq!(m["roles"], json!({"small": "m-small"}), "{m}");
    assert!(m.get("subagent_role").is_none(), "{m}");
    let b = basis(&r, turn["turn_id"].as_str().unwrap()).await;
    assert_eq!(b["routed"], false, "{b}");
    assert!(b.get("routes").is_none_or(|r| r == &json!([])), "{b}");
    let said = notices(&r, &lv).await;
    assert_eq!(
        said,
        vec![
            "Strongest model (claude-big from Personal Claude) is used once older's computer restarts."
                .to_owned()
        ]
    );
    transparent(&turn["input"]["notices"]);
    assert_eq!(stored(&r, a).await, Some(roles), "nothing is dropped");
}

#[tokio::test]
async fn every_turn_on_a_new_computer_names_the_default_key_whatever_the_harness() {
    for harness in ["claude-code", "codex", "pi"] {
        let r = rig().await;
        let a = agent(&r, "single", harness).await;
        let k = key(&r, a, "Only key", "team").await;
        r.boot_agent_with(a, ROUTER).await;
        let turn = r.deliver().await;
        let m = &turn["model"];
        assert_eq!(m["default_secret_id"], k.to_string(), "{harness}: {m}");
        assert!(m.get("routes").is_none(), "{harness}: {m}");
        let b = basis(&r, turn["turn_id"].as_str().unwrap()).await;
        assert_eq!(b["routed"], true, "{b}");
    }
    // A harness that maps no sizes: no routes, even with a size on another key; its older computer
    // gets nothing.
    for caps in [ROUTER, OLD] {
        let r = rig().await;
        let a = agent(&r, "codexmix", "codex").await;
        let team = key(&r, a, "Team", "team").await;
        let other = key(&r, a, "Other", "listed").await;
        store(&r, a, json!({"large": level(other, "m-big")}), "inherit").await;
        let (lv, _) = r.boot_agent_with(a, caps).await;
        let turn = r.deliver().await;
        let m = &turn["model"];
        assert!(m.get("routes").is_none(), "{m}");
        assert!(m.get("roles").is_none(), "{m}");
        if caps == ROUTER {
            assert_eq!(m["default_secret_id"], team.to_string(), "{m}");
        } else {
            assert!(m.get("default_secret_id").is_none(), "{m}");
        }
        assert!(notices(&r, &lv).await.is_empty());
    }
}

#[tokio::test]
async fn a_path_model_default_keeps_the_direct_path_and_refuses_other_keys() {
    let r = rig().await;
    let ck = owner(&r).await;
    let a = agent(&r, "bedrock", "claude-code").await;
    let bed = key(&r, a, "Bedrock gateway", "bed").await;
    let own = key(&r, a, "Personal Claude", "anthropic").await;
    // The default is the Bedrock-dialect key (LiteLLM comes first).
    assert_eq!(
        readiness(&r, &ck, a).await["default"]["secret_id"],
        bed.to_string()
    );
    let (s, v) = patch(
        &r,
        &ck,
        a,
        json!({"model_roles": {"large": level(own, "claude-big")}}),
    )
    .await;
    assert_eq!(
        (s, code(&v)),
        (422, Some("model_level_dialect_mismatch")),
        "{v}"
    );
    assert_eq!(v["error"]["details"]["dialect"], "anthropic_bedrock");
    store(&r, a, json!({"large": level(own, "claude-big")}), "inherit").await;
    let d = readiness(&r, &ck, a).await["default"].clone();
    assert_eq!(d["roles_dropped_reasons"], json!({"large": "dialect"}));
    r.boot_agent_with(a, ROUTER).await;
    let turn = r.deliver().await;
    let m = &turn["model"];
    assert!(m.get("default_secret_id").is_none(), "{m}");
    assert!(m.get("routes").is_none(), "{m}");
    assert_eq!(stored(&r, a).await, None);
}

/// SEC-182 (1): a size whose key is no longer usable is dropped with its reason, one notice each,
/// removed from the stored value and never pointed elsewhere.
#[tokio::test]
async fn unusable_sizes_are_dropped_with_their_reason_and_never_repointed() {
    let r = rig().await;
    let ck = owner(&r).await;
    for (case, reason) in [
        ("revoked", "not_granted"),
        ("disabled", "not_active"),
        ("elsewhere", "not_granted"),
        ("unverified", "origin_unverified"),
        ("disallowed", "not_allowed"),
    ] {
        let a = agent(&r, case, "claude-code").await;
        key(&r, a, &format!("Default {case}"), "roled").await;
        let name = format!("Gone {case}");
        let gone = match case {
            "revoked" => secret_in(&r, None, &name, "team", "active").await,
            "disabled" => {
                let s = secret_in(&r, None, &name, "team", "rejected").await;
                grant(&r, a, s).await;
                s
            }
            "elsewhere" => {
                let ws = r.h.workspace(r.org).await;
                let s = secret_in(&r, Some(ws), &name, "team", "active").await;
                grant(&r, a, s).await;
                s
            }
            "unverified" => key(&r, a, &name, "teamorigin").await,
            _ => key(&r, a, &name, "listed").await,
        };
        store(&r, a, json!({"large": level(gone, "m-gone")}), "inherit").await;
        let d = readiness(&r, &ck, a).await["default"].clone();
        assert_eq!(d["roles_dropped"], json!(["large"]), "{case}: {d}");
        assert_eq!(
            d["roles_dropped_reasons"],
            json!({"large": reason}),
            "{case}"
        );
        // (FIX-307) The dropped size names its key, also once the grant is gone; a key of another
        // workspace has no name here.
        let shown = (case != "elsewhere").then_some(name.as_str());
        assert_eq!(
            d["roles_dropped_keys"],
            json!({"large": {"secret_id": gone, "key_name": shown}}),
            "{case}: {d}"
        );
        // The endpoint's own size on the default key applies; the dropped one is not re-pointed.
        assert_eq!(d["roles"]["large"]["model_id"], "m-role", "{case}: {d}");
        assert_eq!(d["roles"]["large"]["source"], "endpoint");
    }
    // The dispatcher stores the drop once, with one notice naming the size, the model and the key.
    let a: Uuid = sqlx::query_scalar("SELECT id FROM agents WHERE handle = 'disabled'")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let (lv, _) = r.boot_agent_with(a, ROUTER).await;
    let turn = r.deliver().await;
    assert_eq!(stored(&r, a).await, None);
    assert_eq!(turn["model"]["roles"], json!({"large": "m-role"}));
    let said = notices(&r, &lv).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].starts_with("Strongest model (m-gone from Gone disabled) "),
        "{said:?}"
    );
    transparent(&said[0]);
}

#[tokio::test]
async fn prefixes_come_from_the_key_names_and_move_away_from_default_ids() {
    let r = rig().await;
    let a = agent(&r, "slugs", "claude-code").await;
    key(&r, a, "Main", "colon").await;
    let backup = key(&r, a, "Backup", "team").await;
    let long = key(
        &r,
        a,
        "  A very, very long key name: for the ANTHROPIC account  ",
        "anthropic",
    )
    .await;
    let odd = key(&r, a, "ключ", "anthropic-listed").await;
    store(
        &r,
        a,
        json!({"large": level(long, "claude-big"), "medium": level(odd, "claude-big"),
               "small": level(backup, "m-x")}),
        "inherit",
    )
    .await;
    r.boot_agent_with(a, ROUTER).await;
    let m = r.deliver().await["model"].clone();
    assert_eq!(
        m["roles"],
        json!({"large": "a-very-very-long-key-name-for-th:claude-big",
               "medium": "key:claude-big",
               // `backup:m-x` is a model of the default key, so this key takes the next suffix
               "small": "backup-2:m-x"}),
        "{m}"
    );
    assert_eq!(m["routes"].as_array().unwrap().len(), 3);
}

/// C-884 and C-883: the agent reads harness ids; the fingerprint, which people read, holds real
/// ids and the key's name.
#[tokio::test]
async fn the_fingerprint_names_the_real_model_and_the_key() {
    let r = rig().await;
    let ck = owner(&r).await;
    let (a, team, own) = mixed(&r, "print").await;
    store(
        &r,
        a,
        json!({"large": level(own, "claude-big"), "small": level(team, "m-small")}),
        "inherit",
    )
    .await;
    let (s, v) = call(
        &r,
        &ck,
        Method::GET,
        &format!("/v1/agents/{a}/eval-fingerprint"),
        None,
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v["fingerprint"]["model_roles"],
        json!({"large": {"model": "claude-big", "key": "Personal Claude"},
               "medium": null,
               "small": {"model": "m-small", "key": null}})
    );
    assert!(!v.to_string().contains("personal-claude:"), "{v}");
}

/// The web terminal has no router: only the default key's sizes, and neither new field.
/// A `claude-code` agent with a running computer that reports the router and translation.
async fn terminal_agent(r: &Rig, handle: &str) -> (Uuid, Uuid, Uuid) {
    let (a, sb, boot) = crate::terminal::sandbox_on(r, handle, "running").await;
    sqlx::query("UPDATE agents SET harness = 'claude-code' WHERE id = $1")
        .bind(a)
        .execute(r.h.pool())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE sandboxes SET resource_profile = '{\"harness\": {\"id\": \"claude-code\",
             \"capabilities\": [\"model_router\", \"model_translation\"]}}'
         WHERE id = $1",
    )
    .bind(sb)
    .execute(r.h.pool())
    .await
    .unwrap();
    (a, sb, boot)
}

/// Opens a terminal of the agent's computer, and returns what the runner is told.
async fn redeem_terminal(r: &Rig, a: Uuid, sb: Uuid, boot: Uuid) -> Value {
    let replica: Uuid = sqlx::query_scalar("SELECT id FROM runner_replicas LIMIT 1")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let grant = token::generate(TokenPrefix::TerminalStream);
    sqlx::query(
        "INSERT INTO terminal_stream_grants (id, agent_id, sandbox_id, boot_id, granted_by, grant_hash, expires_at) \
         VALUES ($1,$2,$3,$4,$5,$6, now() + interval '30 seconds')",
    )
    .bind(Uuid::now_v7())
    .bind(a)
    .bind(sb)
    .bind(boot)
    .bind(Uuid::now_v7())
    .bind(
        token::hash(grant.expose())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
    )
    .execute(r.h.pool())
    .await
    .unwrap();
    let (s, v) = r.redeem(grant.expose(), replica).await;
    assert_eq!(s, 200, "{v}");
    v
}

#[tokio::test]
async fn the_terminal_carries_only_default_key_sizes() {
    let r = rig().await;
    let (a, sb, boot) = terminal_agent(&r, "term").await;
    let team = key(&r, a, "Team", "team").await;
    let own = key(&r, a, "Personal Claude", "anthropic").await;
    store(
        &r,
        a,
        json!({"large": level(own, "claude-big"), "small": level(team, "m-small")}),
        "large",
    )
    .await;
    let v = redeem_terminal(&r, a, sb, boot).await;
    let choice = &v["models"]["claude_code"]["choice"];
    assert_eq!(choice["roles"], json!({"small": "m-small"}), "{v}");
    assert!(choice.get("routes").is_none(), "{v}");
    assert!(choice.get("default_secret_id").is_none(), "{v}");
    assert!(choice.get("subagent_role").is_none(), "{v}");
}

/// The Models line's prefixes depend on which keys the agent holds and which of them work, so a key
/// granted, removed or changing status renders the agent's home again.
#[tokio::test]
async fn an_llm_key_granted_removed_or_changing_status_renders_the_home_again() {
    let r = rig().await;
    let a = agent(&r, "bumps", "claude-code").await;
    let generation = || async {
        sqlx::query_scalar::<_, i64>("SELECT home_sync_generation FROM agents WHERE id = $1")
            .bind(a)
            .fetch_one(r.h.pool())
            .await
            .unwrap()
    };
    let moved = async |what: &str, from: i64| {
        let now = generation().await;
        assert!(now > from, "{what}: {from} -> {now}");
        now
    };
    let start = generation().await;
    let own = key(&r, a, "Own", "team").await;
    let at = moved("granted", start).await;
    sqlx::query("UPDATE secrets SET status = 'rejected' WHERE id = $1")
        .bind(own)
        .execute(r.h.pool())
        .await
        .unwrap();
    let at = moved("status changed", at).await;
    sqlx::query("DELETE FROM grants WHERE secret_id = $1")
        .bind(own)
        .execute(r.h.pool())
        .await
        .unwrap();
    let at = moved("grant removed", at).await;
    let gone = key(&r, a, "Gone", "team").await;
    let at = moved("granted again", at).await;
    sqlx::query("DELETE FROM secrets WHERE id = $1")
        .bind(gone)
        .execute(r.h.pool())
        .await
        .unwrap();
    let at = moved("key deleted", at).await;
    // Another kind of secret is not a model key: nothing of the model line depends on it.
    let other = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO secrets (id, org_id, name, kind, host_pattern, injection, value_source, value_ref)
         VALUES ($1,$2,'web','generic','example.org','{}','managed','x')",
    )
    .bind(other)
    .bind(r.org)
    .execute(r.h.pool())
    .await
    .unwrap();
    grant(&r, a, other).await;
    sqlx::query("DELETE FROM grants WHERE secret_id = $1")
        .bind(other)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(generation().await, at, "a website secret");
}

// ---- Translation (P6-MIX-4, C-1214) ----

/// A computer whose router also translates.
const TRANSLATES: &[&str] = &["steer", "resume", "model_router", "model_translation"];

/// A reply, notice or reason names neither the router nor what it does (D-528(p)). The field
/// names `translated` and `model_translation` are the contract's own.
fn unmentioned(v: &impl ToString) {
    transparent(v);
    let t = v.to_string().to_lowercase();
    assert!(!t.contains("translat"), "{t}");
}

/// What the next queued turn of `a` came to after one pass of the dispatcher.
async fn failed_with(r: &Rig, turn: &str) -> Option<String> {
    let items = r.work().await;
    assert!(
        items.iter().all(|i| i["kind"] != "turn.deliver"),
        "{items:?}"
    );
    let (status, error) = r.turn_status(turn).await;
    assert_eq!(status, "failed");
    error
}

fn env_names(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p[0].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn keys_in_another_format_come_after_every_key_in_the_agents_own() {
    let r = rig().await;
    let ck = owner(&r).await;
    let a = agent(&r, "order", "claude-code").await;
    // LiteLLM is preferred and this key is the older one: a native key still comes first.
    let chat = key(&r, a, "Chat only", "oai").await;
    let own = key(&r, a, "Personal Claude", "anthropic").await;

    let v = readiness(&r, &ck, a).await;
    let keys: Vec<(String, bool, bool, Value)> = v["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| {
            (
                k["secret_id"].as_str().unwrap().to_owned(),
                k["usable"].as_bool().unwrap(),
                k["translated"].as_bool().unwrap(),
                k["reason"].clone(),
            )
        })
        .collect();
    assert_eq!(
        keys,
        [
            (own.to_string(), true, false, Value::Null),
            (chat.to_string(), true, true, Value::Null),
        ],
        "{v}"
    );
    assert_eq!(v["default"]["secret_id"], own.to_string(), "{v}");
    assert_eq!(v["default"]["translated"], false, "{v}");
    assert_eq!(v["warnings"], json!([]), "{v}");

    let (s, v) = call(
        &r,
        &ck,
        Method::GET,
        &format!("/v1/agents/{a}/models/by-key"),
        None,
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let groups: Vec<(String, bool)> = v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["secret_id"].as_str().unwrap().to_owned(),
                g["translated"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        groups,
        [(own.to_string(), false), (chat.to_string(), true)],
        "{v}"
    );
    assert_eq!(v["dialect"], "anthropic_messages");
}

/// The turn dialect decides for a size: `pi` speaks chat, so a chat key can be its default as it
/// is, but beside a Messages default a size on it is translated.
#[tokio::test]
async fn a_size_on_a_key_without_the_turns_format_is_saved_and_listed_as_translated() {
    let r = rig().await;
    let ck = owner(&r).await;
    let a = agent(&r, "turnfmt", "pi").await;
    let own = key(&r, a, "Claude", "anthropic").await;
    let chat = key(&r, a, "Chat only", "oai").await;
    let (s, v) = patch(
        &r,
        &ck,
        a,
        json!({"model_endpoint_id": "anthropic", "model_id": "claude-test",
               "model_roles": {"medium": level(chat, "m-oai")}}),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let v = readiness(&r, &ck, a).await;
    assert_eq!(v["default"]["secret_id"], own.to_string(), "{v}");
    assert_eq!(
        v["default"]["roles"]["medium"]["warning"], "translated",
        "{v}"
    );
    // The key itself is one `pi` can use as it is.
    let k = v["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["secret_id"] == chat.to_string())
        .unwrap();
    assert_eq!(k["translated"], false, "{v}");
    let (s, v) = call(
        &r,
        &ck,
        Method::GET,
        &format!("/v1/agents/{a}/models/by-key"),
        None,
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["groups"][1]["secret_id"], chat.to_string(), "{v}");
    assert_eq!(v["groups"][1]["translated"], true, "{v}");
}

#[tokio::test]
async fn a_translated_default_goes_only_to_a_computer_that_translates() {
    for (harness, endpoint, own, other, env) in [
        (
            "claude-code",
            "oai",
            "anthropic_messages",
            "openai_chat",
            "OPENAI_BASE_URL",
        ),
        (
            "codex",
            "anthropic",
            "openai_responses",
            "anthropic_messages",
            "ANTHROPIC_BASE_URL",
        ),
    ] {
        let r = rig().await;
        let ck = owner(&r).await;
        let a = agent(&r, "translated", harness).await;
        let k = key(&r, a, "Other format", endpoint).await;
        let v = readiness(&r, &ck, a).await;
        assert_eq!(v["default"]["secret_id"], k.to_string(), "{v}");
        assert_eq!(v["default"]["translated"], true, "{v}");
        assert_eq!(v["warnings"], json!(["translated"]), "{v}");
        assert_eq!(v["keys"][0]["translated"], true, "{v}");

        // (The dispatcher's pass before any computer is started must not fail the turn.)
        let (_lv, _) = r.boot_agent_with(a, TRANSLATES).await;
        let turn = r.deliver().await;
        let m = &turn["model"];
        assert_eq!(m["dialect"], own, "{m}");
        assert_eq!(m["upstream_dialect"], other, "{m}");
        assert_eq!(m["default_secret_id"], k.to_string(), "{m}");
        assert!(env_names(&m["client_env"]).contains(&env.to_owned()), "{m}");
        assert!(
            m["client_env"].to_string().contains("aurora-placeholder"),
            "{m}"
        );
        let b = basis(&r, turn["turn_id"].as_str().unwrap()).await;
        assert_eq!(b["routed"], true, "{b}");

        // A router that cannot translate, and no router: as for any key in another format.
        for caps in [ROUTER, OLD] {
            let r = rig().await;
            let a = agent(&r, "cannot", harness).await;
            key(&r, a, "Other format", endpoint).await;
            let (lv, _) = r.boot_agent_with(a, caps).await;
            let turn: String = sqlx::query_scalar(
                "SELECT id::text FROM turns WHERE conversation_id = $1 AND status <> 'done'
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(lv.conv)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
            assert_eq!(
                failed_with(&r, &turn).await.as_deref(),
                Some("no_model_key"),
                "{harness} {caps:?}"
            );
            let said = format!("{:?}", r.events(lv.conv).await);
            assert!(said.contains("no_shared_dialect"), "{said}");
            unmentioned(&said.replace("no_shared_dialect", ""));
        }
    }
}

/// A computer that routes but cannot translate keeps the native default, and a size on a key in
/// another format waits for the restart.
#[tokio::test]
async fn a_translated_size_gets_a_route_only_on_a_computer_that_translates() {
    for caps in [TRANSLATES, ROUTER] {
        let r = rig().await;
        let ck = owner(&r).await;
        let a = agent(&r, "sizes", "claude-code").await;
        let team = key(&r, a, "Team", "team").await;
        let chat = key(&r, a, "Chat only", "oai").await;
        let roles = json!({"small": level(chat, "m-oai")});
        store(&r, a, roles.clone(), "small").await;
        let view = readiness(&r, &ck, a).await;
        let small = &view["default"]["roles"]["small"];
        assert_eq!(small["warning"], "translated", "{view}");
        assert_eq!(small["harness_model_id"], "chat-only:m-oai", "{view}");
        assert_eq!(view["default"]["translated"], false, "{view}");
        assert_eq!(view["warnings"], json!([]), "{view}");
        assert_eq!(view["default"]["roles_dropped"], json!([]), "{view}");

        let (lv, home) = r.boot_agent_with(a, caps).await;
        let turn = r.deliver().await;
        let m = &turn["model"];
        assert_eq!(m["default_secret_id"], team.to_string(), "{m}");
        assert!(m.get("upstream_dialect").is_none(), "{m}");
        if caps == TRANSLATES {
            assert!(instructions(&home).contains("chat-only:m-oai"));
            assert_eq!(m["roles"], json!({"small": "chat-only:m-oai"}), "{m}");
            assert_eq!(m["subagent_role"], "small", "{m}");
            let route = &m["routes"][0];
            assert_eq!(route["secret_id"], chat.to_string(), "{m}");
            assert_eq!(route["dialect"], "openai_chat", "{m}");
            assert!(
                env_names(&route["client_env"]).contains(&"OPENAI_BASE_URL".to_owned()),
                "{m}"
            );
            assert!(notices(&r, &lv).await.is_empty());
        } else {
            assert!(!instructions(&home).contains("chat-only:"));
            assert!(m.get("routes").is_none(), "{m}");
            assert!(m.get("roles").is_none(), "{m}");
            assert!(m.get("subagent_role").is_none(), "{m}");
            let said = notices(&r, &lv).await;
            assert_eq!(
                said,
                vec![
                    "Fastest model (m-oai from Chat only) is used once sizes's computer restarts."
                        .to_owned()
                ]
            );
            unmentioned(&turn["input"]["notices"]);
        }
        assert_eq!(stored(&r, a).await, Some(roles), "nothing is dropped");
    }
}

#[tokio::test]
async fn with_translation_off_such_a_key_is_unusable_again_and_its_sizes_are_dropped() {
    let r = rig_without_translation().await;
    let ck = owner(&r).await;
    let a = agent(&r, "off", "claude-code").await;
    key(&r, a, "Team", "team").await;
    let chat = key(&r, a, "Chat only", "oai").await;
    store(&r, a, json!({"small": level(chat, "m-oai")}), "inherit").await;
    let v = readiness(&r, &ck, a).await;
    let k = v["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["secret_id"] == chat.to_string())
        .unwrap();
    assert_eq!(
        (&k["usable"], &k["reason"], &k["translated"]),
        (&json!(false), &json!("no_shared_dialect"), &json!(false)),
        "{v}"
    );
    assert_eq!(
        v["default"]["roles_dropped_reasons"],
        json!({"small": "no_shared_dialect"}),
        "{v}"
    );
    let (lv, _) = r.boot_agent_with(a, TRANSLATES).await;
    let turn = r.deliver().await;
    assert!(turn["model"].get("routes").is_none(), "{turn}");
    assert_eq!(stored(&r, a).await, None);
    assert_eq!(notices(&r, &lv).await.len(), 1);

    // As a default it is no key at all, whatever the computer can do.
    let b = agent(&r, "offonly", "claude-code").await;
    key(&r, b, "Chat only default", "oai").await;
    assert_eq!(readiness(&r, &ck, b).await["default"], Value::Null);
}

#[tokio::test]
async fn an_override_on_a_translated_key_is_used_where_it_can_be_reached() {
    let r = rig().await;
    let ck = owner(&r).await;
    let a = agent(&r, "override", "claude-code").await;
    key(&r, a, "Personal Claude", "anthropic").await;
    let chat = key(&r, a, "Chat only", "oai").await;
    let (s, v) = patch(
        &r,
        &ck,
        a,
        json!({"model_endpoint_id": "oai", "model_id": "m-chosen"}),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let v = readiness(&r, &ck, a).await;
    assert_eq!(v["default"]["secret_id"], chat.to_string(), "{v}");
    assert_eq!(v["default"]["source"], "override", "{v}");
    assert_eq!(v["default"]["translated"], true, "{v}");
    r.boot_agent_with(a, TRANSLATES).await;
    let turn = r.deliver().await;
    assert_eq!(turn["model"]["model"], "m-chosen", "{turn}");
    assert_eq!(turn["model"]["upstream_dialect"], "openai_chat", "{turn}");
}

/// Bedrock and Vertex name the model in the address: neither side of a translation.
#[tokio::test]
async fn the_cloud_formats_are_never_translated() {
    let r = rig().await;
    let ck = owner(&r).await;
    let a = agent(&r, "cloudkey", "codex").await;
    key(&r, a, "Bedrock gateway", "bed").await;
    let v = readiness(&r, &ck, a).await;
    assert_eq!(v["keys"][0]["reason"], "no_shared_dialect", "{v}");
    assert_eq!(v["keys"][0]["translated"], false, "{v}");
    assert_eq!(v["default"], Value::Null, "{v}");

    let b = agent(&r, "cloudturn", "claude-code").await;
    key(&r, b, "Bedrock default", "bed").await;
    let chat = key(&r, b, "Chat only", "oai").await;
    let (s, v) = patch(
        &r,
        &ck,
        b,
        json!({"model_roles": {"small": level(chat, "m-oai")}}),
    )
    .await;
    assert_eq!(
        (s, code(&v)),
        (422, Some("model_level_dialect_mismatch")),
        "{v}"
    );
}

/// The terminal's harness talks to the gateway itself, so a key in another format is none to it.
#[tokio::test]
async fn the_terminal_is_given_no_translated_key() {
    let r = rig().await;
    let (a, sb, boot) = terminal_agent(&r, "termtr").await;
    key(&r, a, "Chat only", "oai").await;
    let v = redeem_terminal(&r, a, sb, boot).await;
    let claude = &v["models"]["claude_code"];
    assert_eq!(claude["unavailable"], "no_key", "{v}");
    assert!(claude.get("choice").is_none_or(Value::is_null), "{v}");
}

// ---- Usage (C-1211) ----

fn entry(model: &str, input: i64) -> Value {
    json!({"model": model, "input_tokens": input, "output_tokens": 1,
           "cache_read_tokens": 0, "cache_write_tokens": 0})
}

/// A routed turn: default on `listed` (allow-list), Strongest on an allow-listed Anthropic key.
async fn routed_turn(r: &Rig) -> (Uuid, Uuid, Live, String) {
    let a = agent(r, "meter", "claude-code").await;
    key(r, a, "Listed", "listed").await;
    let own = key(r, a, "Personal Claude", "anthropic-listed").await;
    store(r, a, json!({"large": level(own, "claude-big")}), "inherit").await;
    let (lv, _) = r.boot_agent_with(a, ROUTER).await;
    let turn = r.deliver().await;
    assert_eq!(
        turn["model"]["roles"]["large"],
        "personal-claude:claude-big"
    );
    let id = turn["turn_id"].as_str().unwrap().to_owned();
    started(r, &lv, &id).await;
    (a, own, lv, id)
}

async fn ledger(r: &Rig, agent: Uuid) -> Vec<(String, String, String, i64)> {
    sqlx::query_as(
        "SELECT provider, endpoint_id, model, sum(input_tokens)::bigint FROM usage_daily
         WHERE agent_id = $1 GROUP BY 1, 2, 3 ORDER BY 1, 2, 3",
    )
    .bind(agent)
    .fetch_all(r.h.pool())
    .await
    .unwrap()
}

fn row(p: &str, e: &str, m: &str, n: i64) -> (String, String, String, i64) {
    (p.into(), e.into(), m.into(), n)
}

/// SEC-182 (3): provider and endpoint come from the stored routes, never from the harness; the
/// allowed set is per key; anything else is folded with `unverified_models`. A key renamed after
/// the turn still maps by the stored prefix. People only ever see real ids.
#[tokio::test]
async fn usage_is_mapped_through_the_turns_stored_routes() {
    let r = rig().await;
    let ck = owner(&r).await;
    let (a, own, lv, turn) = routed_turn(&r).await;
    sqlx::query("UPDATE secrets SET name = 'Renamed since' WHERE id = $1")
        .bind(own)
        .execute(r.h.pool())
        .await
        .unwrap();
    let mut claimed_route = entry("personal-claude:claude-big", 200);
    claimed_route["provider"] = json!("evil");
    claimed_route["endpoint_id"] = json!("evil");
    let s = r
        .report(
            &lv,
            json!({"kind": "turn.result", "turn_id": turn, "status": "done", "usage": {"by_model": [
                entry("m-def", 100),
                claimed_route,
                // not on the route key's allow-list
                entry("personal-claude:claude-evil", 7),
                // a prefix the turn did not route
                entry("other:claude-big", 3),
                // the default key's own allow-list says nothing about the other key
                entry("claude-big", 1),
            ]}}),
        )
        .await;
    assert_eq!(s, "applied");
    let u: Value = sqlx::query_scalar("SELECT usage FROM turns WHERE id = $1::uuid")
        .bind(&turn)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(u["unverified_models"], true, "{u}");
    assert_eq!(
        (&u["provider"], &u["endpoint_id"], &u["model"]),
        (&json!("litellm"), &json!("listed"), &json!("m-def"))
    );
    assert_eq!(
        u["by_model"],
        json!([
            {"model": "m-def", "input_tokens": 111, "output_tokens": 4,
             "cache_read_tokens": 0, "cache_write_tokens": 0},
            {"model": "claude-big", "provider": "anthropic", "endpoint_id": "anthropic-listed",
             "secret_id": own, "input_tokens": 200, "output_tokens": 1,
             "cache_read_tokens": 0, "cache_write_tokens": 0},
        ]),
        "{u}"
    );
    assert_eq!(u["input_tokens"], 311);
    assert_eq!(
        ledger(&r, a).await,
        vec![
            row("anthropic", "anthropic-listed", "claude-big", 200),
            row("litellm", "listed", "m-def", 111),
        ]
    );

    // No view a person reads carries a prefixed id.
    for uri in [
        format!("/v1/conversations/{}", lv.conv),
        format!("/v1/conversations/{}/events", lv.conv),
        format!("/v1/workspaces/{}/usage", r.ws),
    ] {
        let (s, v) = call(&r, &ck, Method::GET, &uri, None).await;
        assert_ne!(s, 500, "{uri}: {v}");
        assert!(!v.to_string().contains("personal-claude:"), "{uri}: {v}");
    }
}

/// Two keys of one endpoint (two LiteLLM teams) stay two entries, so a view can name each key; the
/// ledger, which has no key, still sums them under the endpoint's model.
#[tokio::test]
async fn two_keys_on_one_endpoint_are_counted_apart_and_summed_in_the_ledger() {
    let r = rig().await;
    let a = agent(&r, "teams", "claude-code").await;
    let first = key(&r, a, "Team A", "team").await;
    let second = key(&r, a, "Team B", "team").await;
    store(
        &r,
        a,
        json!({"large": level(second, "m-shared"), "small": level(first, "m-shared")}),
        "inherit",
    )
    .await;
    let (lv, _) = r.boot_agent_with(a, ROUTER).await;
    let turn = r.deliver().await;
    assert_eq!(
        turn["model"]["roles"],
        json!({"large": "team-b:m-shared", "small": "m-shared"})
    );
    let id = turn["turn_id"].as_str().unwrap().to_owned();
    started(&r, &lv, &id).await;
    let s = r
        .report(
            &lv,
            json!({"kind": "turn.result", "turn_id": id, "status": "done", "usage": {"by_model": [
                entry("m-def", 1), entry("m-shared", 10), entry("team-b:m-shared", 100)]}}),
        )
        .await;
    assert_eq!(s, "applied");
    let u: Value = sqlx::query_scalar("SELECT usage FROM turns WHERE id = $1::uuid")
        .bind(&id)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(
        u["by_model"],
        json!([
            {"model": "m-def", "input_tokens": 1, "output_tokens": 1,
             "cache_read_tokens": 0, "cache_write_tokens": 0},
            {"model": "m-shared", "input_tokens": 10, "output_tokens": 1,
             "cache_read_tokens": 0, "cache_write_tokens": 0},
            {"model": "m-shared", "secret_id": second, "input_tokens": 100, "output_tokens": 1,
             "cache_read_tokens": 0, "cache_write_tokens": 0},
        ]),
        "{u}"
    );
    assert_eq!(u.get("unverified_models"), None, "{u}");
    assert_eq!(
        ledger(&r, a).await,
        vec![
            row("litellm", "team", "m-def", 1),
            row("litellm", "team", "m-shared", 110),
        ]
    );
}

/// `(model, key, key name, input tokens)` of each line of a usage view's `by_model`.
fn lines(v: &Value) -> Vec<(String, Value, Value, i64)> {
    let mut out: Vec<_> = v["by_model"]
        .as_array()
        .unwrap_or_else(|| panic!("{v}"))
        .iter()
        .map(|m| {
            (
                m["model"].as_str().unwrap().to_owned(),
                m["secret_id"].clone(),
                m["key_name"].clone(),
                m["input_tokens"].as_i64().unwrap(),
            )
        })
        .collect();
    out.sort_by_key(|l| (l.0.clone(), l.3));
    out
}

fn line(m: &str, key: Value, name: Value, input: i64) -> (String, Value, Value, i64) {
    (m.into(), key, name, input)
}

/// An organization admin who is not one of the workspace's people: they may read its usage.
async fn org_admin(r: &Rig) -> String {
    let u = r.h.user("org-admin@x.io", false).await;
    r.h.member(r.org, u, "admin", "active").await;
    let (_, s) = r.h.good_session(u).await;
    cookie(&s)
}

/// One turn on an organization key (`Team A`, on the second route) and a workspace key (`Team B`,
/// the default, since a workspace key comes first on its endpoint), both on `team`.
async fn two_team_turn(r: &Rig) -> (Uuid, Uuid, Live, String) {
    let a = agent(r, "lines", "claude-code").await;
    let org_key = key(r, a, "Team A", "team").await;
    let ws_key = secret_in(r, Some(r.ws), "Team B", "team", "active").await;
    grant(r, a, ws_key).await;
    store(
        r,
        a,
        json!({"large": level(org_key, "m-shared"), "small": level(ws_key, "m-shared")}),
        "inherit",
    )
    .await;
    let (lv, _) = r.boot_agent_with(a, ROUTER).await;
    let turn = r.deliver().await;
    assert_eq!(
        turn["model"]["roles"],
        json!({"large": "team-a:m-shared", "small": "m-shared"})
    );
    let id = turn["turn_id"].as_str().unwrap().to_owned();
    started(r, &lv, &id).await;
    (org_key, ws_key, lv, id)
}

/// (FIX-307) The usage views show one line per model and key. A key's name is shown to those who
/// can see the key (a workspace's own keys: its owners; the organization's: its admins and any
/// workspace owner); anyone else gets the line without a name. The turn counts on the default
/// key's line, idle usage on its own key's line, and tokens written before keys were recorded make
/// a line with no key.
#[tokio::test]
async fn the_usage_views_split_each_model_by_key_and_name_only_visible_keys() {
    let r = rig().await;
    let ck = owner(&r).await;
    let (a_key, b_key, lv, turn) = two_team_turn(&r).await;
    let s = r
        .report(
            &lv,
            json!({"kind": "turn.result", "turn_id": turn, "status": "done", "usage": {"by_model": [
                entry("m-def", 1), entry("m-shared", 10), entry("team-a:m-shared", 100)]}}),
        )
        .await;
    assert_eq!(s, "applied");
    let s = r
        .report(
            &lv,
            json!({"kind": "turn.idle.events", "turn_id": turn, "events": [
                {"n": 1, "event": {"kind": "usage", "usage": {"by_model": [
                    entry("m-shared", 5), entry("team-a:m-shared", 7)]}}}]}),
        )
        .await;
    assert_eq!(s, "applied");
    // Counted before the ledger knew keys: the same endpoint and model, no key.
    sqlx::query(
        "UPDATE usage_daily SET input_tokens = input_tokens + 1000 WHERE model = 'm-shared'",
    )
    .execute(r.h.pool())
    .await
    .unwrap();

    let uri = format!("/v1/workspaces/{}/usage", r.ws);
    let (s, v) = call(&r, &ck, Method::GET, &uri, None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        lines(&v),
        vec![
            line("m-def", json!(b_key), json!("Team B"), 1),
            line("m-shared", json!(b_key), json!("Team B"), 15),
            line("m-shared", json!(a_key), json!("Team A"), 107),
            line("m-shared", Value::Null, Value::Null, 1000),
        ],
        "{v}"
    );
    let turns: i64 = v["by_model"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["turns"].as_i64().unwrap())
        .sum();
    assert_eq!(turns, 1, "{v}");
    assert_eq!(v["totals"]["input_tokens"], 1123, "{v}");
    assert_eq!(
        ledger(&r, lv.agent).await,
        vec![
            row("litellm", "team", "m-def", 1),
            row("litellm", "team", "m-shared", 1122),
        ],
        "the per-endpoint sums are unchanged"
    );

    // The organization's admin administers the workspace but is not one of its people.
    let admin = org_admin(&r).await;
    for uri in [
        uri.clone(),
        format!("/v1/orgs/{}/usage", r.org),
        format!("/v1/orgs/{}/usage?workspace_id={}", r.org, r.ws),
    ] {
        let (s, v) = call(&r, &admin, Method::GET, &uri, None).await;
        assert_eq!(s, 200, "{uri}: {v}");
        assert_eq!(
            lines(&v),
            vec![
                line("m-def", json!(b_key), Value::Null, 1),
                line("m-shared", json!(b_key), Value::Null, 15),
                line("m-shared", json!(a_key), json!("Team A"), 107),
                line("m-shared", Value::Null, Value::Null, 1000),
            ],
            "{uri}: {v}"
        );
        assert!(!v.to_string().contains("Team B"), "{uri}: {v}");
    }

    // An instance admin with no role in the organization sees no key's name.
    let root = r.h.user("root@x.io", true).await;
    let (_, s) = r.h.good_session(root).await;
    let (s, v) = call(&r, &cookie(&s), Method::GET, "/v1/admin/usage", None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(lines(&v).len(), 4, "{v}");
    assert!(!v.to_string().contains("Team "), "{v}");
}

/// Idle-run usage goes through the same function, with its turn's basis.
#[tokio::test]
async fn idle_usage_is_mapped_through_the_same_routes() {
    let r = rig().await;
    let (a, _, lv, turn) = routed_turn(&r).await;
    let s = r
        .report(
            &lv,
            json!({"kind": "turn.result", "turn_id": turn, "status": "done",
                   "usage": {"by_model": [entry("m-def", 1)]}}),
        )
        .await;
    assert_eq!(s, "applied");
    let s = r
        .report(
            &lv,
            json!({"kind": "turn.idle.events", "turn_id": turn, "events": [
                {"n": 1, "event": {"kind": "usage", "usage": {"by_model": [
                    entry("personal-claude:claude-big", 40), entry("other:claude-big", 2)]}}}]}),
        )
        .await;
    assert_eq!(s, "applied");
    assert_eq!(
        ledger(&r, a).await,
        vec![
            row("anthropic", "anthropic-listed", "claude-big", 40),
            row("litellm", "listed", "m-def", 3),
        ]
    );
}

// ---- The grouped listing (C-1210) ----

/// LiteLLM: key `sk-a` serves `m-a`; key `sk-b` serves `emb-b` and `m-b`.
async fn litellm() -> MockServer {
    let s = MockServer::start().await;
    for (key, models) in [
        ("sk-a", json!({"data": [{"id": "m-a"}]})),
        ("sk-b", json!({"data": [{"id": "emb-b"}, {"id": "m-b"}]})),
    ] {
        let bearer = format!("Bearer {key}");
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("authorization", bearer.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(models))
            .mount(&s)
            .await;
    }
    s
}

/// A key saved through the API (so its value can be read back to list its models), granted to `a`.
async fn real_key(r: &Rig, ck: &str, a: Uuid, name: &str, value: &str) -> Uuid {
    let (s, v) = call(
        r,
        ck,
        Method::POST,
        &format!("/v1/workspaces/{}/secrets", r.ws),
        Some(json!({"name": name, "kind": "llm", "llm": {"endpoint_id": "aigw"}, "value": value})),
    )
    .await;
    assert_eq!(s, 201, "{v}");
    let id: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    grant(r, a, id).await;
    id
}

async fn by_key(r: &Rig, ck: &str, a: Uuid) -> (u16, Value) {
    call(
        r,
        ck,
        Method::GET,
        &format!("/v1/agents/{a}/models/by-key"),
        None,
    )
    .await
}

#[tokio::test]
async fn the_listing_groups_each_usable_keys_models_default_first() {
    let lite = litellm().await;
    let r = rig_at(Some(lite.uri())).await;
    let ck = owner(&r).await;
    let a = agent(&r, "listing", "claude-code").await;
    let first = real_key(&r, &ck, a, "Alpha", "sk-a").await;
    let second = real_key(&r, &ck, a, "Beta", "sk-b").await;
    // A key in another format comes after every other, marked; one whose listing cannot be read
    // is listed with its error.
    let chat = key(&r, a, "Chat only", "oai").await;
    let broken = key(&r, a, "Broken", "anthropic").await;

    let (s, v) = by_key(&r, &ck, a).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["dialect"], "anthropic_messages");
    let groups = v["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 4, "{v}");
    assert_eq!(groups[3]["secret_id"], chat.to_string(), "{v}");
    assert_eq!(groups[3]["translated"], true, "{v}");
    assert!(groups[..3].iter().all(|g| g["translated"] == false), "{v}");
    assert_eq!(
        groups[0],
        json!({"secret_id": first, "key_name": "Alpha", "scope": "workspace", "endpoint_id": "aigw",
               "provider": "litellm", "default_key": true, "prefix": null, "translated": false,
               "items": [{"model_id": "m-a", "harness_model_id": "m-a", "display_name": null}],
               "error": null})
    );
    assert_eq!(groups[1]["secret_id"], second.to_string(), "{v}");
    assert_eq!(groups[1]["prefix"], "beta");
    assert_eq!(groups[1]["default_key"], false);
    assert_eq!(
        groups[1]["items"],
        json!([{"model_id": "emb-b", "harness_model_id": "beta:emb-b", "display_name": null},
               {"model_id": "m-b", "harness_model_id": "beta:m-b", "display_name": null}])
    );
    // A listing that fails is an error group; the others are unaffected.
    assert_eq!(groups[2]["secret_id"], broken.to_string());
    assert_eq!(groups[2]["error"], "llm_endpoint_unreachable", "{v}");
    assert_eq!(groups[2]["items"], json!([]));
    transparent(&v);

    // The route carries the levels first, then the key's own listing; a level its own listing lacks
    // is warned against that key.
    store(&r, a, json!({"large": level(second, "m-b")}), "inherit").await;
    let d = readiness(&r, &ck, a).await["default"].clone();
    assert_eq!(d["roles"]["large"]["warning"], Value::Null, "{d}");
    r.boot_agent_with(a, ROUTER).await;
    let m = r.deliver().await["model"].clone();
    assert_eq!(m["routes"][0]["models"], json!(["m-b", "emb-b"]), "{m}");
    store(&r, a, json!({"large": level(second, "m-a")}), "inherit").await;
    let d = readiness(&r, &ck, a).await["default"].clone();
    assert_eq!(d["roles"]["large"]["warning"], "role_not_served", "{d}");
    // (FIX-307) It is only warned: the size is still used and stays stored.
    assert_eq!(d["roles"]["large"]["model_id"], "m-a", "{d}");
    assert_eq!(d["roles_dropped"], json!([]), "{d}");
    assert_eq!(
        stored(&r, a).await,
        Some(json!({"large": level(second, "m-a")}))
    );
}

/// One page view must not read every provider again: a listing that failed is remembered for a
/// minute (one that worked already is, for the model cache's time).
#[tokio::test]
async fn the_listing_does_not_ask_a_provider_again_at_once_working_or_not() {
    let lite = litellm().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", "Bearer sk-down"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&lite)
        .await;
    let r = rig_at(Some(lite.uri())).await;
    let ck = owner(&r).await;
    let a = agent(&r, "again", "claude-code").await;
    real_key(&r, &ck, a, "Alpha", "sk-a").await;
    real_key(&r, &ck, a, "Beta", "sk-b").await;
    // Not the first key of its endpoint, and no size uses it: only the listing reads it.
    let down = real_key(&r, &ck, a, "Down", "sk-down").await;
    let (s, v) = by_key(&r, &ck, a).await;
    assert_eq!(s, 200, "{v}");
    let asked = || async {
        let mut by_key = std::collections::BTreeMap::new();
        for q in lite.received_requests().await.unwrap() {
            if q.url.path() == "/v1/models" {
                let k = q.headers["authorization"].to_str().unwrap().to_owned();
                *by_key.entry(k).or_insert(0) += 1;
            }
        }
        by_key
    };
    let first = asked().await;
    for _ in 0..2 {
        let (s, v) = by_key(&r, &ck, a).await;
        assert_eq!(s, 200, "{v}");
        let group = &v["groups"][2];
        assert_eq!(group["secret_id"], down.to_string(), "{v}");
        assert_eq!(group["error"], "llm_endpoint_unreachable", "{v}");
    }
    assert_eq!(asked().await, first);
}

#[tokio::test]
async fn the_listing_is_for_the_agents_owners_only() {
    let r = rig().await;
    let ck = owner(&r).await;
    let a = agent(&r, "whose", "claude-code").await;
    let (s, v) = by_key(&r, &ck, a).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v, json!({"dialect": null, "groups": []}));
    // The rig's member can use the workspace's agents but does not own them.
    let (s, v) = by_key(&r, &r.cookie, a).await;
    assert_eq!(s, 403, "{v}");
    let u = r.h.user("stranger@x.io", false).await;
    r.h.member(r.org, u, "member", "active").await;
    let (_, sess) = r.h.good_session(u).await;
    let (s, v) = by_key(&r, &cookie(&sess), a).await;
    assert_eq!(s, 404, "{v}");
    sqlx::query("UPDATE agents SET kind = 'byo', harness = NULL WHERE id = $1")
        .bind(a)
        .execute(r.h.pool())
        .await
        .unwrap();
    let (s, v) = by_key(&r, &ck, a).await;
    assert_eq!((s, code(&v)), (422, Some("not_hosted")), "{v}");
}

// ---- Transparent (D-528(p)) ----

/// No string a person can read in the hosted and agent domains names the router. Comments and Rust
/// paths (`axum::Router`) are not strings; `model_router` is the capability's wire name.
#[test]
fn no_user_facing_string_names_the_router() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/domains");
    let mut files = Vec::new();
    walk(&root.join("hosted"), &mut files);
    walk(&root.join("agents"), &mut files);
    assert!(files.len() > 10);
    let mut found = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        // Drop line comments (doc comments become API descriptions, so they are checked), then
        // take what is between unescaped double quotes.
        let mut code = String::new();
        for line in text.lines() {
            let t = line.trim_start();
            if let Some(doc) = t.strip_prefix("///") {
                code.push('"');
                code.push_str(&doc.replace('"', " "));
                code.push_str("\"\n");
            } else if !t.starts_with("//") {
                code.push_str(line);
                code.push('\n');
            }
        }
        let mut chars = code.chars();
        let mut cur: Option<String> = None;
        while let Some(c) = chars.next() {
            match (&mut cur, c) {
                (Some(s), '\\') => s.extend(chars.next()),
                (Some(s), '"') => {
                    if s.to_lowercase()
                        .replace("model_router", "")
                        .contains("router")
                    {
                        found.push(format!("{}: {s}", f.display()));
                    }
                    cur = None;
                }
                (Some(s), c) => s.push(c),
                (None, '"') => cur = Some(String::new()),
                // a char literal may hold a quote
                (None, '\'') => {
                    let mut look = chars.clone();
                    if look.next() == Some('"') && look.next() == Some('\'') {
                        chars = look;
                    }
                }
                (None, _) => {}
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}
