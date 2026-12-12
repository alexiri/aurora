#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! BE-052: a fake runner drives the HTTP plane through a whole hosted turn.

use crate::common::*;
use axum::body::Body;
use base64::Engine;
use http::{Method, Request};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

pub(crate) struct Rig {
    pub(crate) h: Harness,
    pub(crate) org: Uuid,
    pub(crate) ws: Uuid,
    pub(crate) tok: String,
    pub(crate) cookie: String,
    pub(crate) rep: Uuid,
}

pub(crate) struct Live {
    pub(crate) agent: Uuid,
    pub(crate) conv: Uuid,
    pub(crate) sb: String,
    pub(crate) boot: String,
}

pub(crate) fn caps() -> Value {
    json!({
        "backend": "fake", "home_durability": "resident",
        "resources": {"cpu": {"min": 250, "max": 4000}, "memory_mib": {"min": 256, "max": 8192},
                      "pids": {"min": 64, "max": 4096}, "home_gib": {"min": 1, "max": 100}},
        "max_sandboxes": 4, "harnesses": ["fake", "claude-code", "codex"], "max_attachment_bytes": 1048576,
        "image": "registry.example/aurora-sandbox:9.9.9",
        // (P6-LIM-8) This runner carries out a `home.delete` order.
        "home_delete": true
    })
}

pub(crate) async fn rig() -> Rig {
    rig_with(|_| {}).await
}

/// [`rig`] with extra instance configuration (endpoints, governance) applied last.
pub(crate) async fn rig_with(extra: impl FnOnce(&mut aurora_config::ApiConfig) + 'static) -> Rig {
    let h = Harness::with_config(move |c| {
        hosted_config(c);
        extra(c);
    })
    .await;
    let org = h.org().await;
    let ws = h.workspace(org).await;
    let user = h.user("m@x.io", false).await;
    h.member(org, user, "member", "active").await;
    h.bind_ws(ws, user, "member").await;
    rig_on(h, org, ws, user).await
}

/// The instance configuration a hosted turn needs: a gateway CA, proxy addresses and one AI
/// endpoint.
pub(crate) fn hosted_config(c: &mut aurora_config::ApiConfig) {
    let dir = std::env::temp_dir().join(format!("aurora-ca-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ca.pem"), "-----BEGIN CERTIFICATE-----\nX\n").unwrap();
    c.gateway_ca_dir = dir.to_string_lossy().into_owned();
    c.advertised_proxy_url = "https://aurora.example.org:4102".into();
    c.sandbox_proxy_url = "https://aurora-gateway:4102".into();
    c.llm.endpoints.push(aurora_config::LlmEndpoint {
        id: "anthropic".into(),
        provider: "anthropic".into(),
        default_model: Some("claude-test".into()),
        ..Default::default()
    });
}

/// A registered runner on a harness built with [`hosted_config`]; `user` (of `org` and `ws`) is
/// the rig's person.
pub(crate) async fn rig_on(h: Harness, org: Uuid, ws: Uuid, user: Uuid) -> Rig {
    let admin = h.user("admin@x.io", true).await;
    let (_, sess) = h.good_session(admin).await;
    let (s, _, v) = h
        .send(
            Method::POST,
            "/v1/admin/runners",
            &[("cookie", &cookie(&sess)), ("origin", ORIGIN)],
            Some(json!({"name": "r1"})),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    let tok = v["token"].as_str().unwrap().to_owned();
    let (_, st) = h.good_session(user).await;
    let mut r = Rig {
        h,
        org,
        ws,
        tok,
        cookie: cookie(&st),
        rep: Uuid::nil(),
    };
    let (s, v) = r
        .runner(
            None,
            "/v1/runner/register",
            json!({"version": "0.1", "backend": "fake", "capabilities": caps(), "advertised_host": "runner-a"}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    r.rep = v["replica_id"].as_str().unwrap().parse().unwrap();
    r
}

impl Rig {
    pub(crate) async fn runner(
        &self,
        replica: Option<Uuid>,
        uri: &str,
        body: Value,
    ) -> (u16, Value) {
        let b = bearer(&self.tok);
        let rid = replica.map(|r| r.to_string());
        let mut hd = vec![("authorization", b.as_str())];
        if let Some(r) = &rid {
            hd.push(("x-aurora-replica", r.as_str()));
        }
        let (s, _, v) = self.h.send(Method::POST, uri, &hd, Some(body)).await;
        (s.as_u16(), v)
    }

    pub(crate) async fn work(&self) -> Vec<Value> {
        let (s, v) = self
            .runner(
                Some(self.rep),
                "/v1/runner/work",
                json!({"wait_secs": 0, "capacity": {"running": 0, "max": 4}}),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v["items"].as_array().unwrap().clone()
    }

    pub(crate) async fn report(&self, lv: &Live, body: Value) -> String {
        self.report_on(&self.h.app, lv, body).await
    }

    pub(crate) async fn report_on(&self, app: &axum::Router, lv: &Live, mut body: Value) -> String {
        body["report_id"] = json!(Uuid::now_v7());
        body["sandbox_id"] = json!(lv.sb);
        body["boot_id"] = json!(lv.boot);
        let rid = self.rep.to_string();
        let b = bearer(&self.tok);
        let req = Request::builder()
            .method(Method::POST)
            .uri("/v1/runner/reports")
            .header("authorization", b)
            .header("x-aurora-replica", rid)
            .header("content-type", "application/json")
            .body(Body::from(json!({"reports": [body]}).to_string()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        v["results"][0]["status"]
            .as_str()
            .unwrap_or_else(|| panic!("{v}"))
            .to_owned()
    }

    pub(crate) async fn user_call(
        &self,
        m: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        self.h.call(&self.cookie, m, uri, body).await
    }

    pub(crate) async fn agent(&self, handle: &str, grant: bool) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO agents (id, org_id, workspace_id, handle, name, kind, harness) VALUES ($1,$2,$3,$4,$4,'hosted','fake')")
            .bind(id).bind(self.org).bind(self.ws).bind(handle).execute(self.h.pool()).await.unwrap();
        if grant {
            let sec = Uuid::now_v7();
            sqlx::query("INSERT INTO secrets (id, org_id, name, kind, llm_provider, llm_auth_mode, llm_endpoint_id, host_pattern, injection, value_source, value_ref) VALUES ($1,$2,$3,'llm','anthropic','api_key','anthropic','api.anthropic.com','{}','managed','x')")
                .bind(sec).bind(self.org).bind(format!("k-{handle}")).execute(self.h.pool()).await.unwrap();
            sqlx::query(
                "INSERT INTO grants (id, workspace_id, agent_id, secret_id) VALUES ($1,$2,$3,$4)",
            )
            .bind(Uuid::now_v7())
            .bind(self.ws)
            .bind(id)
            .bind(sec)
            .execute(self.h.pool())
            .await
            .unwrap();
        }
        id
    }

    pub(crate) async fn direct(&self, agent: Uuid) -> Uuid {
        let (s, v) = self
            .user_call(
                Method::POST,
                &format!("/v1/agents/{agent}/conversations/direct"),
                None,
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v["id"].as_str().unwrap().parse().unwrap()
    }

    pub(crate) async fn say(&self, conv: Uuid, text: &str) -> Value {
        let (s, v) = self
            .user_call(
                Method::POST,
                &format!("/v1/conversations/{conv}/messages"),
                Some(json!({"text": text})),
            )
            .await;
        assert_eq!(s, 202, "{v}");
        v
    }

    /// Message, start, running, channel, ready, home sync; returns after `home.synced`.
    pub(crate) async fn boot(&self, handle: &str) -> Live {
        let agent = self.agent(handle, true).await;
        self.boot_agent(agent).await
    }

    /// [`Rig::boot`] for an agent the test set up itself (its own harness, keys and fields).
    pub(crate) async fn boot_agent(&self, agent: Uuid) -> Live {
        self.boot_agent_with(agent, &["steer", "resume"]).await.0
    }

    /// [`Rig::boot_agent`] with the capabilities the supervisor reports; also returns the home sync items.
    pub(crate) async fn boot_agent_with(
        &self,
        agent: Uuid,
        capabilities: &[&str],
    ) -> (Live, Vec<Value>) {
        let conv = self.direct(agent).await;
        self.say(conv, "hello").await;
        let items = self.work().await;
        let start = items.iter().find(|i| i["kind"] == "sandbox.start").unwrap();
        let (sb, boot) = (
            start["sandbox_id"].as_str().unwrap().to_owned(),
            start["boot_id"].as_str().unwrap().to_owned(),
        );
        assert_eq!(
            start["spec"]["image"],
            "registry.example/aurora-sandbox:9.9.9"
        );
        let raw = start["spec"]["boot_secret"].as_str().unwrap();
        let doc: Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(raw)
                .unwrap(),
        )
        .unwrap();
        // FIX-010 (C-300): the supervisor dials the sandbox address (`rig` sets one that differs
        // from the advertised URL), and verifies the certificate against its host.
        assert_eq!(doc["gateway"]["proxy"], "aurora-gateway:4102");
        assert_eq!(doc["gateway"]["server_name"], "aurora-gateway");
        assert_eq!(doc["gateway"]["tls"], true);
        let lv = Live {
            agent,
            conv,
            sb,
            boot,
        };
        assert_eq!(
            self.report(
                &lv,
                json!({"kind": "sandbox.status", "state": "running", "container_ref": "c"})
            )
            .await,
            "applied"
        );
        let (s, _) = self
            .runner(
                Some(self.rep),
                "/v1/runner/channel/claim",
                json!({"bootstrap_token": doc["bootstrap_token"]}),
            )
            .await;
        assert_eq!(s, 200);
        let (s, _) = self
            .runner(
                Some(self.rep),
                "/v1/runner/channel/hold",
                json!({"sandbox_id": lv.sb, "boot_id": lv.boot}),
            )
            .await;
        assert_eq!(s, 200);
        // No dispatch before ready + home sync.
        assert!(
            self.work()
                .await
                .iter()
                .all(|i| i["kind"] != "turn.deliver")
        );
        self.report(
            &lv,
            json!({"kind": "supervisor.ready", "version": "0.1",
                "harness": {"id": "fake", "capabilities": capabilities}}),
        )
        .await;
        let items = self.work().await;
        let home = items.clone();
        let parts: Vec<&Value> = items.iter().filter(|i| i["kind"] == "home.sync").collect();
        assert!(!parts.is_empty());
        assert!(items.iter().all(|i| i["kind"] != "turn.deliver"));
        let last = parts.last().unwrap();
        assert_eq!(last["part"]["kind"], "final");
        assert_eq!(last["part_index"].as_u64().unwrap() + 1, last["part_count"]);
        let generation_n = last["generation"].as_u64().unwrap();
        assert!(!serde_json::to_string(&items).unwrap().contains("auc_"));
        assert_eq!(
            self.report(
                &lv,
                json!({"kind": "home.synced", "generation": generation_n})
            )
            .await,
            "applied"
        );
        (lv, home)
    }

    pub(crate) async fn deliver(&self) -> Value {
        let items = self.work().await;
        items
            .into_iter()
            .find(|i| i["kind"] == "turn.deliver")
            .expect("turn.deliver")
    }

    pub(crate) async fn events(&self, conv: Uuid) -> Vec<(String, Value)> {
        let rows: Vec<(String, Value)> = sqlx::query_as(
            "SELECT type, payload FROM transcript_events WHERE conversation_id = $1 ORDER BY seq",
        )
        .bind(conv)
        .fetch_all(self.h.pool())
        .await
        .unwrap();
        rows
    }

    pub(crate) async fn turn_status(&self, id: &str) -> (String, Option<String>) {
        sqlx::query_as("SELECT status, error_code FROM turns WHERE id = $1::uuid")
            .bind(id)
            .fetch_one(self.h.pool())
            .await
            .unwrap()
    }
}

fn types(ev: &[(String, Value)]) -> Vec<&str> {
    ev.iter().map(|e| e.0.as_str()).collect()
}

fn ev(n: u64, kind: &str, data: Value) -> Value {
    let mut e = data;
    e["kind"] = json!(kind);
    json!({"n": n, "event": e})
}

#[tokio::test]
async fn end_to_end_turn_with_steer_credential_and_replay() {
    let r = rig().await;
    let lv = r.boot("daneel").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    assert_eq!(delivered_text(&d), "hello");
    assert_eq!(d["model"]["dialect"], "anthropic_messages");
    assert!(!d["model"]["model"].as_str().unwrap().is_empty());
    let cred = d["context_credential"].as_str().unwrap();
    assert!(cred.starts_with("auc_"));
    let (kind, tconv, exp_ok): (String, Option<Uuid>, bool) = sqlx::query_as(
        "SELECT kind, conversation_id, expires_at > now() + interval '5 hours' FROM gateway_credentials WHERE token_hash = $1",
    )
    .bind(&aurora_core::token::hash(cred)[..])
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(
        (kind.as_str(), tconv, exp_ok),
        ("context", Some(lv.conv), true)
    );
    assert_eq!(r.turn_status(&turn).await.0, "dispatched");
    // RFE-005 (SEC-44): the context credential carries the speaker of a person-authored turn.
    let (speaker_kind, turn_speaker, cred_speaker): (String, Option<Uuid>, Option<Uuid>) =
        sqlx::query_as(
            "SELECT t.speaker_kind, t.speaker_user_id, c.speaker_user_id FROM gateway_credentials c \
             JOIN turns t ON t.id = c.turn_id WHERE c.token_hash = $1",
        )
        .bind(&aurora_core::token::hash(cred)[..])
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(speaker_kind, "person");
    assert!(turn_speaker.is_some());
    assert_eq!(
        cred_speaker, turn_speaker,
        "credential speaker = turn speaker"
    );

    assert_eq!(
        r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
            .await,
        "applied"
    );
    assert_eq!(
        r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
            .await,
        "duplicate"
    );
    let batch = json!({"kind": "turn.events", "turn_id": turn, "events": [
        ev(1, "text.delta", json!({"message_id": "m0", "delta": "thinking aloud"})),
        ev(2, "tool.started", json!({"call_id": "c1", "name": "memory_list", "summary": "list"})),
        ev(3, "tool.finished", json!({"call_id": "c1", "ok": true})),
        ev(4, "text.delta", json!({"message_id": "m1", "delta": "Hel"})),
        ev(5, "text.delta", json!({"message_id": "m1", "delta": "lo"})),
    ]});
    assert_eq!(r.report(&lv, batch.clone()).await, "applied");
    assert_eq!(r.report(&lv, batch.clone()).await, "duplicate");

    // (FIX-225, C-1153) A follow-up while running waits; it is steered once a person clicks Steer.
    let f = r.say(lv.conv, "also this").await;
    let fid = f["followup"]["id"].as_str().unwrap().to_owned();
    assert!(
        r.work().await.iter().all(|i| i["kind"] != "turn.message"),
        "a waiting follow-up is not steered by itself"
    );
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/followups/{fid}/steer"), None)
        .await;
    assert_eq!(s, 202, "{v}");
    let items = r.work().await;
    let msg = items.iter().find(|i| i["kind"] == "turn.message").unwrap();
    assert_eq!(msg["followup_id"], fid);
    assert_eq!(msg["turn_id"], turn);
    assert!(
        r.work().await.iter().all(|i| i["kind"] != "turn.message"),
        "steered once"
    );
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [
            ev(6, "message.joined", json!({"followup_id": fid}))]}),
    )
    .await;
    let st: String = sqlx::query_scalar("SELECT status FROM turns WHERE id = $1::uuid")
        .bind(&fid)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(st, "joined");

    let res = json!({"kind": "turn.result", "turn_id": turn, "status": "done",
        "usage": {"input_tokens": 10, "output_tokens": 5}});
    assert_eq!(r.report(&lv, res.clone()).await, "applied");
    assert_eq!(r.report(&lv, res).await, "duplicate");
    let (status, usage): (String, Value) =
        sqlx::query_as("SELECT status, usage FROM turns WHERE id = $1::uuid")
            .bind(&turn)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(status, "done");
    assert_eq!(usage["output_tokens"], 5);
    let evs = r.events(lv.conv).await;
    assert_eq!(
        types(&evs),
        [
            "turn.queued",
            "turn.started",
            "text",
            "tool.started",
            "tool.finished",
            "turn.queued",
            "followup.steer_requested",
            "message.joined",
            "text",
            "turn.finished"
        ]
    );
    // (FIX-378, D-599) What was said before the tool call is kept as interim text, in front of
    // the call; the answer is the text after the last call.
    let texts: Vec<&Value> = evs.iter().filter(|e| e.0 == "text").map(|e| &e.1).collect();
    assert_eq!(texts[0]["text"], "thinking aloud");
    assert_eq!(texts[0]["interim"], true);
    assert_eq!(texts[1]["text"], "Hello");
    assert!(
        texts[1].get("interim").is_none(),
        "the answer is not interim"
    );
    // Context credential now expires within the grace window.
    let soon: bool = sqlx::query_scalar(
        "SELECT expires_at <= now() + interval '301 seconds' FROM gateway_credentials WHERE token_hash = $1",
    )
    .bind(&aurora_core::token::hash(cred)[..])
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert!(soon);

    // Replay of the whole event report on a second AppState writes nothing new.
    let state2 = aurora_api::app::AppState::new(r.h.pool().clone(), config(|_| {}));
    let app2 = test_router(state2);
    let before = r.events(lv.conv).await.len();
    for body in [
        batch,
        json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
    ] {
        let st = r.report_on(&app2, &lv, body).await;
        assert_ne!(st, "applied");
    }
    assert_eq!(r.events(lv.conv).await.len(), before);
}

#[tokio::test]
async fn followup_is_promoted_when_the_turn_ends_unjoined() {
    let r = rig().await;
    let lv = r.boot("promo").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    let f = r.say(lv.conv, "second").await;
    let fid = f["followup"]["id"].as_str().unwrap().to_owned();
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
    )
    .await;
    let evs = r.events(lv.conv).await;
    let promoted: Vec<_> = evs
        .iter()
        .filter(|e| e.0 == "turn.queued" && e.1.get("promoted_from").is_some())
        .collect();
    assert_eq!(promoted.len(), 1);
    assert_eq!(promoted[0].1["promoted_from"], fid);
    let (st, n): (String, i64) = sqlx::query_as(
        "SELECT (SELECT status FROM turns WHERE id = $1::uuid),
                (SELECT count(*) FROM turns WHERE conversation_id = $2 AND role = 'turn' AND status = 'queued')",
    )
    .bind(&fid)
    .bind(lv.conv)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!((st.as_str(), n), ("promoted", 1));
    // The promoted turn is dispatched next.
    let d2 = r.deliver().await;
    assert_eq!(delivered_text(&d2), "second");
}

#[tokio::test]
async fn abort_running_turn_is_delivered_and_ends_aborted() {
    let r = rig().await;
    let lv = r.boot("abortme").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    let (s, _) = r
        .user_call(Method::POST, &format!("/v1/turns/{turn}/abort"), None)
        .await;
    assert_eq!(s, 202);
    let items = r.work().await;
    assert_eq!(
        items.iter().filter(|i| i["kind"] == "turn.abort").count(),
        1
    );
    assert!(
        r.work().await.iter().all(|i| i["kind"] != "turn.abort"),
        "leased"
    );
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "aborted"}),
    )
    .await;
    assert_eq!(r.turn_status(&turn).await.0, "aborted");
}

/// The durable events of one turn, in order: `(type, payload)`.
async fn turn_events(r: &Rig, turn: &str) -> Vec<(String, Value)> {
    sqlx::query_as(
        "SELECT type, payload FROM transcript_events WHERE turn_id = $1::uuid ORDER BY seq",
    )
    .bind(turn)
    .fetch_all(r.h.pool())
    .await
    .unwrap()
}

/// The `background_*` notices of the test conversation, in order.
async fn background_notices(r: &Rig) -> Vec<(String, Value)> {
    sqlx::query_as::<_, (String, Value)>(
        "SELECT payload->>'code', payload FROM transcript_events
         WHERE type = 'notice' AND payload->>'code' IN
           ('background_activity','background_stop_requested','background_stopped')
         ORDER BY seq",
    )
    .fetch_all(r.h.pool())
    .await
    .unwrap()
}

/// (FIX-253 review) The commands in the **Background activity** entry are masked like every
/// other displayed text (tokens, `Authorization:` values, `KEY=value` env assignments) and
/// capped: at most 10 items, each at most 200 characters.
#[tokio::test]
async fn background_activity_commands_are_masked_and_capped() {
    let r = rig().await;
    let lv = r.boot("bgmask").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    let mut items: Vec<Value> = vec![
        json!({"command": "curl -H 'Authorization: aub_secret123' https://x", "started_at": 1700000000u64}),
        json!({"command": "API_KEY=hunter2 ./deploy.sh", "started_at": 1700000000u64}),
        json!({"command": format!("long-{}", "x".repeat(300)), "started_at": 1700000000u64}),
    ];
    for i in 0..12 {
        items.push(json!({"command": format!("job{i}"), "started_at": 1700000000u64}));
    }
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [ev(1, "background", json!({"items": items}))]}),
    )
    .await;
    let evs = background_notices(&r).await;
    assert_eq!(evs.len(), 1, "{evs:?}");
    let items = evs[0].1["items"].as_array().unwrap();
    assert_eq!(items.len(), 10, "at most 10 items: {items:?}");
    assert_eq!(
        // (FIX-253 fixes2 F) The whole `Authorization:` value is masked, not just its tail.
        items[0]["command"],
        "curl -H 'Authorization: *** https://x",
        "{items:?}"
    );
    assert_eq!(items[1]["command"], "API_KEY=*** ./deploy.sh", "{items:?}");
    let long = items[2]["command"].as_str().unwrap();
    assert!(
        long.chars().count() <= 200,
        "each command is capped: {}",
        long.chars().count()
    );
}

/// (FIX-253 review) A turn's own Stop ends at the terminal transition: an aborted turn's
/// `abort_requested_at` is cleared at finish, so the answer-Stop never turns into a
/// background-stop request — the **Background activity** entry stands with its Stop, no release
/// is dispatched and no stopped notice appears by itself.
#[tokio::test]
async fn an_aborted_turns_stop_does_not_release_the_background_activity() {
    let r = rig().await;
    let lv = r.boot("bgnostop").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [ev(
            1, "background",
            json!({"items": [{"command": "npm run e2e:full", "started_at": 1700000000u64}]}),
        )]}),
    )
    .await;
    // The person stops the answer while it runs.
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/turns/{turn}/abort"), None)
        .await;
    assert_eq!(s, 202, "{v}");
    // The turn ends aborted.
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "aborted"}),
    )
    .await;
    let (armed,): (bool,) =
        sqlx::query_as("SELECT abort_requested_at IS NOT NULL FROM turns WHERE id = $1::uuid")
            .bind(&turn)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert!(!armed, "the answer-Stop is cleared at finish");
    assert!(
        r.work()
            .await
            .iter()
            .all(|i| i["kind"] != "session.release"),
        "no background-stop release is dispatched"
    );
    let codes: Vec<String> = background_notices(&r)
        .await
        .iter()
        .map(|n| n.0.clone())
        .collect();
    assert_eq!(
        codes,
        ["background_activity"],
        "no stop request, no stopped notice: {codes:?}"
    );
}

/// (FIX-253, part B) What the idle child did after the turn (`12 §The idle reader`) becomes the
/// conversation's durable **after the turn** entries: text and tool calls, masked like every
/// displayed text, anchored on the finished turn — and a redelivered report duplicates nothing.
#[tokio::test]
async fn turn_idle_events_become_after_the_turn_entries() {
    let r = rig().await;
    let lv = r.boot("idlewatch").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
    )
    .await;
    assert_eq!(r.turn_status(&turn).await.0, "done");

    let idle = json!({"kind": "turn.idle.events", "turn_id": turn, "events": [
        ev(1, "text.delta", json!({"message_id": "m1",
            "delta": "The e2e run failed; I pushed a fix and started it again."})),
        ev(2, "tool.started", json!({"call_id": "c1", "name": "Bash",
            "summary": "Bash: curl -H 'Authorization: aub_secret123' https://x"})),
        ev(3, "tool.finished", json!({"call_id": "c1", "ok": true, "summary": "exit 0"})),
        ev(4, "usage", json!({"usage": {"input_tokens": 5}})),
    ]});
    r.report(&lv, idle.clone()).await;
    let evs = r.events(lv.conv).await;
    let after: Vec<&(String, Value)> = evs
        .iter()
        .filter(|(t, _)| t.starts_with("after_turn."))
        .collect();
    assert_eq!(
        after.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(),
        ["after_turn.text", "after_turn.tool", "after_turn.tool_end"],
        "the idle run's text and tool calls, in order; `usage` is not an entry: {after:?}"
    );
    assert_eq!(
        after[0].1["text"],
        "The e2e run failed; I pushed a fix and started it again."
    );
    assert_eq!(
        after[0].1["turn_id"], turn,
        "anchored on the turn that ended"
    );
    assert_eq!(after[0].1["message_id"], "m1");
    assert!(
        !after[1].1["summary"]
            .as_str()
            .unwrap()
            .contains("aub_secret123"),
        "masked: {}",
        after[1].1["summary"]
    );
    assert_eq!(after[2].1["ok"], true);

    // A redelivered report (the wire replays on a reconnect) records nothing again.
    r.report(&lv, idle).await;
    let evs2 = r.events(lv.conv).await;
    assert_eq!(
        evs2.iter()
            .filter(|(t, _)| t.starts_with("after_turn."))
            .count(),
        3
    );

    // Not the reporting sandbox's turn: refused.
    let st = r
        .report(
            &lv,
            json!({"kind": "turn.idle.events", "turn_id": Uuid::now_v7().to_string(), "events": []}),
        )
        .await;
    assert_eq!(st, "invalid", "an unknown anchor turn is refused");
}

/// A booted agent whose first turn ran and ended `done`: `(lv, turn)`.
async fn idle_after_one_turn(r: &Rig, handle: &str) -> (Live, String) {
    let lv = r.boot(handle).await;
    let turn = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
    run_turn_to_done(r, &lv, &turn).await;
    (lv, turn)
}

async fn run_turn_to_done(r: &Rig, lv: &Live, turn: &str) {
    r.report(lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    r.report(
        lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
    )
    .await;
}

/// `count` idle tool calls with ids from `from`, anchored on `turn`.
fn idle_calls(turn: &str, from: usize, count: usize) -> Value {
    let events: Vec<Value> = (from..from + count)
        .enumerate()
        .map(|(i, c)| {
            ev(
                i as u64 + 1,
                "tool.started",
                json!({"call_id": format!("c{c}"), "name": "Bash", "summary": "Bash: true"}),
            )
        })
        .collect();
    json!({"kind": "turn.idle.events", "turn_id": turn, "events": events})
}

async fn after_turn_entries(r: &Rig, conv: Uuid) -> (usize, Vec<Value>) {
    let evs = r.events(conv).await;
    let entries = evs
        .iter()
        .filter(|(t, _)| t.starts_with("after_turn."))
        .count();
    let capped = evs
        .into_iter()
        .filter(|(t, p)| t == "notice" && p["code"] == "after_turn_capped")
        .map(|(_, p)| p)
        .collect();
    (entries, capped)
}

/// (FIX-253 review, medium 4) Only the conversation's latest finished turn can be the anchor of
/// idle work: an earlier one is refused and records nothing.
#[tokio::test]
async fn idle_events_anchor_only_on_the_latest_finished_turn() {
    let r = rig().await;
    let (lv, first) = idle_after_one_turn(&r, "idlestale").await;
    r.say(lv.conv, "again").await;
    let second = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
    run_turn_to_done(&r, &lv, &second).await;

    assert_eq!(r.report(&lv, idle_calls(&first, 0, 1)).await, "invalid");
    assert_eq!(after_turn_entries(&r, lv.conv).await.0, 0);
    assert_eq!(r.report(&lv, idle_calls(&second, 0, 1)).await, "applied");
    assert_eq!(after_turn_entries(&r, lv.conv).await.0, 1);
}

/// (FIX-253 review, medium 4) The anchor must have run on the sandbox's current boot, and a
/// report of another boot is fenced: an older boot's turn anchors nothing.
#[tokio::test]
async fn idle_events_of_another_boot_are_fenced() {
    let r = rig().await;
    let (mut lv, turn) = idle_after_one_turn(&r, "idleboot").await;

    sqlx::query("UPDATE turns SET boot_id = $2 WHERE id = $1::uuid")
        .bind(&turn)
        .bind(Uuid::now_v7())
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(r.report(&lv, idle_calls(&turn, 0, 1)).await, "fenced");

    lv.boot = Uuid::now_v7().to_string();
    assert_eq!(r.report(&lv, idle_calls(&turn, 0, 1)).await, "fenced");
    assert_eq!(after_turn_entries(&r, lv.conv).await.0, 0);
}

/// (FIX-253 review, medium 4) At most 500 after-the-turn entries per anchor turn: then one line
/// says more was not recorded, and nothing else is added.
#[tokio::test]
async fn idle_events_are_capped_per_anchor_turn() {
    let r = rig().await;
    let (lv, turn) = idle_after_one_turn(&r, "idlecap").await;
    for batch in 0..7 {
        r.report(&lv, idle_calls(&turn, batch * 100, 100)).await;
    }
    let (entries, capped) = after_turn_entries(&r, lv.conv).await;
    assert_eq!(entries, 500);
    assert_eq!(capped.len(), 1, "{capped:?}");
    assert!(
        capped[0]["text"]
            .as_str()
            .unwrap()
            .contains("was not recorded"),
        "{}",
        capped[0]
    );
}

/// (FIX-253 review, medium 4) At most 2,000 after-the-turn entries per conversation, whatever
/// the anchors: then one line says so, once.
#[tokio::test]
async fn idle_events_are_capped_per_conversation() {
    let r = rig().await;
    let (lv, turn) = idle_after_one_turn(&r, "idleconvcap").await;
    let mut conn = r.h.pool().acquire().await.unwrap();
    for i in 0..1990 {
        aurora_api::domains::conversations::service::append_event(
            &mut conn,
            lv.conv,
            None,
            "after_turn.tool",
            &json!({"call_id": format!("earlier{i}")}),
        )
        .await
        .unwrap();
    }
    drop(conn);
    r.report(&lv, idle_calls(&turn, 0, 20)).await;
    r.report(&lv, idle_calls(&turn, 20, 20)).await;
    let (entries, capped) = after_turn_entries(&r, lv.conv).await;
    assert_eq!(entries, 2000);
    assert_eq!(capped.len(), 1, "{capped:?}");
}

/// (FIX-253 review 2, item 6) A report with more entries than one report may add says so, with
/// the same one line the caps use: nothing is left out silently.
#[tokio::test]
async fn idle_events_beyond_one_reports_limit_are_said_to_be_unrecorded() {
    let r = rig().await;
    let (lv, turn) = idle_after_one_turn(&r, "idleflood").await;
    r.report(&lv, idle_calls(&turn, 0, 100)).await;
    assert_eq!(after_turn_entries(&r, lv.conv).await.1.len(), 0, "all fit");
    r.report(&lv, idle_calls(&turn, 100, 101)).await;
    r.report(&lv, idle_calls(&turn, 300, 101)).await;
    let (entries, capped) = after_turn_entries(&r, lv.conv).await;
    assert_eq!(entries, 300);
    assert_eq!(capped.len(), 1, "{capped:?}");
    assert_eq!(capped[0]["text"], "More activity was not recorded.");
}

/// (FIX-253 review, low 8) An idle event without a call or message id is still recorded once:
/// its place in the watch's numbering is its key, so a redelivery adds nothing and a later
/// event does.
#[tokio::test]
async fn idle_events_without_ids_are_deduplicated_by_their_number() {
    let r = rig().await;
    let (lv, turn) = idle_after_one_turn(&r, "idlenoid").await;
    let batch = |from: u64| {
        json!({"kind": "turn.idle.events", "turn_id": turn, "events": [
            ev(from, "text.delta", json!({"message_id": "", "delta": "still watching"})),
            ev(from + 1, "tool.started", json!({"call_id": "", "name": "Bash",
                "summary": "Bash: true"})),
            ev(from + 2, "tool.finished", json!({"call_id": "", "ok": true})),
        ]})
    };
    r.report(&lv, batch(1)).await;
    r.report(&lv, batch(1)).await;
    assert_eq!(after_turn_entries(&r, lv.conv).await.0, 3, "redelivery");
    r.report(&lv, batch(4)).await;
    assert_eq!(after_turn_entries(&r, lv.conv).await.0, 6, "later events");
}

/// `(turns, input tokens, output tokens)` of the agent in the usage ledger.
async fn ledger(r: &Rig, agent: Uuid) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT COALESCE(sum(turns), 0)::bigint, COALESCE(sum(input_tokens), 0)::bigint,
                COALESCE(sum(output_tokens), 0)::bigint
         FROM usage_daily WHERE agent_id = $1",
    )
    .bind(agent)
    .fetch_one(r.h.pool())
    .await
    .unwrap()
}

/// One idle run's usage event, numbered `n`.
fn idle_usage(n: u64) -> Value {
    ev(
        n,
        "usage",
        json!({"usage": {"input_tokens": 100, "output_tokens": 10}}),
    )
}

/// (FIX-253 review, medium 5) An idle run's tokens are counted like a turn's: added to the usage
/// ledger (no extra turn), once however often the report is redelivered — also when the anchor
/// is no longer the latest turn and nothing else of the report is recorded.
#[tokio::test]
async fn idle_usage_is_added_to_the_usage_ledger_once() {
    let r = rig().await;
    let (lv, first) = idle_after_one_turn(&r, "idleusage").await;
    let (turns, input, output) = ledger(&r, lv.agent).await;
    assert_eq!((turns, input, output), (1, 0, 0));

    let report = |turn: &str, n: u64| {
        json!({"kind": "turn.idle.events", "turn_id": turn,
        "events": [idle_usage(n)]})
    };
    r.report(&lv, report(&first, 1)).await;
    r.report(&lv, report(&first, 1)).await;
    assert_eq!(ledger(&r, lv.agent).await, (1, 100, 10), "redelivery");
    r.report(&lv, report(&first, 2)).await;
    assert_eq!(ledger(&r, lv.agent).await, (1, 200, 20));
    assert_eq!(after_turn_entries(&r, lv.conv).await.0, 0, "no entry");

    r.say(lv.conv, "again").await;
    let second = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
    run_turn_to_done(&r, &lv, &second).await;
    assert_eq!(r.report(&lv, report(&first, 3)).await, "invalid");
    assert_eq!(ledger(&r, lv.agent).await, (2, 300, 30), "spent is spent");
}

/// (FIX-257) Each idle run is counted by its own event, not by a high-water number: a report that
/// arrives after a later one is still counted, and a repeat of either one is not.
#[tokio::test]
async fn idle_usage_delivered_later_first_is_counted_once_each() {
    let r = rig().await;
    let (lv, turn) = idle_after_one_turn(&r, "idleorder").await;
    let report =
        |n: u64| json!({"kind": "turn.idle.events", "turn_id": turn, "events": [idle_usage(n)]});
    r.report(&lv, report(7)).await;
    r.report(&lv, report(3)).await;
    assert_eq!(ledger(&r, lv.agent).await, (1, 200, 20), "both counted");
    r.report(&lv, report(7)).await;
    r.report(&lv, report(3)).await;
    assert_eq!(ledger(&r, lv.agent).await, (1, 200, 20), "no repeat");
}

/// How many background-list rows the idle watch of the test conversation added.
async fn idle_list_rows(r: &Rig) -> usize {
    background_notices(r)
        .await
        .iter()
        .filter(|(_, p)| p.get("event").is_some())
        .count()
}

/// (FIX-257) The idle watch's background lists are bounded per anchor turn: a child that toggles
/// short commands adds at most the cap's rows, then the one line the other caps use.
#[tokio::test]
async fn idle_background_lists_are_capped_per_anchor_turn() {
    let r = rig().await;
    let (lv, turn) = idle_after_one_turn(&r, "idlebgcap").await;
    let events: Vec<Value> = (1..=80u64)
        .map(|n| {
            if n % 2 == 1 {
                bg_event(n, &["sleep 1"])
            } else {
                bg_event(n, &[])
            }
        })
        .collect();
    let report = json!({"kind": "turn.idle.events", "turn_id": turn, "events": events});
    r.report(&lv, report.clone()).await;
    r.report(&lv, report).await;
    assert_eq!(idle_list_rows(&r).await, 50);
    let (_, capped) = after_turn_entries(&r, lv.conv).await;
    assert_eq!(capped.len(), 1, "{capped:?}");
    assert_eq!(capped[0]["text"], "More activity was not recorded.");

    // The after-the-turn entries have their own room, and add no second line.
    r.report(&lv, idle_calls(&turn, 0, 101)).await;
    let (entries, capped) = after_turn_entries(&r, lv.conv).await;
    assert_eq!(entries, 100);
    assert_eq!(capped.len(), 1, "{capped:?}");
}

/// (FIX-257) At the cap, the end of the list that stands is still recorded (nothing claims to run
/// after it ended); no further list is.
#[tokio::test]
async fn idle_background_cap_still_records_the_end_of_the_standing_list() {
    let r = rig().await;
    let (lv, turn) = idle_after_one_turn(&r, "idlebgend").await;
    let mut events: Vec<Value> = (1..=60u64)
        .map(|n| bg_event(n, &[format!("job {n}").as_str()]))
        .collect();
    events.push(bg_event(61, &[]));
    events.push(bg_event(62, &["job 62"]));
    events.push(bg_event(63, &[]));
    r.report(
        &lv,
        json!({"kind": "turn.idle.events", "turn_id": turn, "events": events}),
    )
    .await;
    let lines = background_lines(&r).await;
    assert_eq!(lines.len(), 51, "{lines:?}");
    assert_eq!(lines[49], line("background_activity", &turn, &["job 50"]));
    assert_eq!(lines[50], line("background_stopped", &turn, &[]));
    assert_eq!(after_turn_entries(&r, lv.conv).await.1.len(), 1);
}

/// (FIX-257) The duplicate check of an idle list is served by an index on the event's name.
#[tokio::test]
async fn the_idle_list_duplicate_check_uses_an_index() {
    let r = rig().await;
    let mut tx = r.h.pool().begin().await.unwrap();
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let plan: Vec<String> = sqlx::query_scalar(
        "EXPLAIN SELECT EXISTS (SELECT 1 FROM transcript_events
           WHERE conversation_id = '00000000-0000-0000-0000-000000000000'
             AND type = 'notice' AND payload->>'event' = 'x')",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert!(
        plan.iter()
            .any(|l| l.contains("transcript_events_notice_event_idx")),
        "{plan:#?}"
    );
}

/// (FIX-253 review, medium 5) In a peer task's conversation whose message budget is used up,
/// nothing more is recorded and one line says so; the idle run's tokens are still counted.
#[tokio::test]
async fn idle_work_of_a_task_over_budget_is_counted_but_not_recorded() {
    let r = rig().await;
    let (lv, turn) = idle_after_one_turn(&r, "idlebudget").await;
    let sender = r.agent("idlesender", false).await;
    let origin = r.direct(sender).await;
    let mut conn = r.h.pool().acquire().await.unwrap();
    let (link, _) =
        aurora_db::repo::agent_links::get_or_create(&mut conn, sender, lv.agent, "allow")
            .await
            .unwrap();
    let task = aurora_db::repo::peer_tasks::insert(
        &mut conn,
        &aurora_db::repo::peer_tasks::NewPeerTask {
            id: Uuid::now_v7(),
            link_id: link.id,
            from_agent_id: sender,
            to_agent_id: lv.agent,
            requester_user_id: None,
            origin_conversation_id: origin,
            task_conversation_id: lv.conv,
            status: "open",
            message_budget: 20,
            ttl_secs: 3600.0,
        },
    )
    .await
    .unwrap();
    drop(conn);

    // Under budget: recorded as anywhere.
    r.report(&lv, idle_calls(&turn, 0, 1)).await;
    assert_eq!(after_turn_entries(&r, lv.conv).await.0, 1);

    sqlx::query("UPDATE peer_tasks SET messages_used = message_budget WHERE id = $1")
        .bind(task.id)
        .execute(r.h.pool())
        .await
        .unwrap();
    for n in [10, 20] {
        r.report(
            &lv,
            json!({"kind": "turn.idle.events", "turn_id": turn, "events": [
                ev(n, "tool.started", json!({"call_id": format!("late{n}"), "name": "Bash",
                    "summary": "Bash: true"})),
                idle_usage(n + 1),
            ]}),
        )
        .await;
    }
    let (entries, capped) = after_turn_entries(&r, lv.conv).await;
    assert_eq!(entries, 1, "nothing more is recorded");
    assert_eq!(capped.len(), 1, "{capped:?}");
    assert_eq!(
        capped[0]["text"],
        "More background activity happened but was not recorded: this task has used its message \
         budget."
    );
    assert_eq!(ledger(&r, lv.agent).await, (1, 200, 20), "still counted");
}

/// (FIX-253, D-490) The harness child's own background work, reported by the supervisor as a
/// `background` turn event: one visible **Background activity** notice (deduped while it keeps
/// running), and Stop on a finished turn records **Stop requested** and dispatches one
/// `session.release` (re-sent on its lease until acknowledged) — the durable **stopped** notice
/// is written only when the supervisor acknowledges the release (FIX-253 review).
#[tokio::test]
async fn background_activity_is_visible_deduped_and_stoppable() {
    let r = rig().await;
    let lv = r.boot("bg").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;

    let bg = |n: u64| {
        ev(
            n,
            "background",
            json!({"items": [{"command": "npm run e2e:full", "started_at": 1700000000u64}]}),
        )
    };
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [bg(1)]}),
    )
    .await;
    let notices = background_notices(&r).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "background_activity");
    assert_eq!(
        notices[0].1["text"],
        "Background activity, still running: `npm run e2e:full`"
    );
    assert_eq!(notices[0].1["items"][0]["command"], "npm run e2e:full");

    // Still running at the next turn end: one entry, not two.
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [bg(2)]}),
    )
    .await;
    assert_eq!(background_notices(&r).await.len(), 1);

    // Stop on the finished turn: the request mark, then one session.release (sent once per
    // lease until acknowledged).
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
    )
    .await;
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/turns/{turn}/abort"), None)
        .await;
    assert_eq!(s, 202, "{v}");
    let evs = background_notices(&r).await;
    assert_eq!(evs.len(), 2, "{evs:?}");
    assert_eq!(evs[1].0, "background_stop_requested", "{evs:?}");
    assert_eq!(evs[1].1["text"], "Stop requested.");
    let items = r.work().await;
    let rel = items
        .iter()
        .find(|i| i["kind"] == "session.release")
        .unwrap();
    assert_eq!(
        rel["conversation_id"],
        json!(lv.conv),
        "the idle session of the conversation is released"
    );
    assert!(
        r.work()
            .await
            .iter()
            .all(|i| i["kind"] != "session.release"),
        "sent once per lease, not every poll"
    );

    // Not acknowledged yet: the entry still stands, only **Stop requested**.
    assert_eq!(background_notices(&r).await.len(), 2);

    // The supervisor acknowledges the release: the durable **stopped** notice, once.
    let st = r
        .report(
            &lv,
            json!({"kind": "session.released", "conversation_id": lv.conv, "ok": true}),
        )
        .await;
    assert_eq!(st, "applied", "{st}");
    r.report(
        &lv,
        json!({"kind": "session.released", "conversation_id": lv.conv, "ok": true}),
    )
    .await;
    let evs = background_notices(&r).await;
    assert_eq!(evs.len(), 3, "{evs:?}");
    assert_eq!(evs[2].0, "background_stopped");
    assert_eq!(evs[2].1["text"], "Background activity stopped.");
    assert!(
        r.work()
            .await
            .iter()
            .all(|i| i["kind"] != "session.release"),
        "the acknowledged request is closed"
    );

    // Without an unstopped entry the same right is the ordinary finished-turn refusal.
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/turns/{turn}/abort"), None)
        .await;
    assert_eq!(s, 409, "{v}");
}

/// (FIX-253 review) A deferred background stop (the supervisor could not release yet — a turn
/// was running) stays **requested**: no stopped notice, the request stays armed, and only the
/// later acknowledgement writes the **stopped** notice.
#[tokio::test]
async fn a_deferred_background_stop_stays_requested_until_acknowledged() {
    let r = rig().await;
    let lv = r.boot("bgdefer").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [ev(
            1, "background",
            json!({"items": [{"command": "npm run e2e:full", "started_at": 1700000000u64}]}),
        )]}),
    )
    .await;
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
    )
    .await;
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/turns/{turn}/abort"), None)
        .await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(
        background_notices(&r)
            .await
            .iter()
            .map(|n| n.0.as_str())
            .collect::<Vec<_>>(),
        ["background_activity", "background_stop_requested"]
    );
    // The release is claimed but deferred: the request stays armed.
    let (armed,): (bool,) =
        sqlx::query_as("SELECT abort_requested_at IS NOT NULL FROM turns WHERE id = $1::uuid")
            .bind(&turn)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert!(armed, "the request stays armed while in flight");
    let st = r
        .report(
            &lv,
            json!({"kind": "session.released", "conversation_id": lv.conv, "ok": false}),
        )
        .await;
    assert_eq!(
        st, "duplicate",
        "the deferral changed nothing (like a purge)"
    );
    assert_eq!(
        background_notices(&r)
            .await
            .iter()
            .map(|n| n.0.as_str())
            .collect::<Vec<_>>(),
        ["background_activity", "background_stop_requested"],
        "a deferral writes no stopped notice"
    );
    // The release finally happens (the turn ended): the acknowledgement closes the request.
    r.report(
        &lv,
        json!({"kind": "session.released", "conversation_id": lv.conv, "ok": true}),
    )
    .await;
    let evs = background_notices(&r).await;
    assert_eq!(evs.last().unwrap().0, "background_stopped", "{evs:?}");
}

/// A `background` event listing `commands` (the supervisor's report of what still runs).
fn bg_event(n: u64, commands: &[&str]) -> Value {
    let items: Vec<Value> = commands
        .iter()
        .map(|c| json!({"command": c, "started_at": 1700000000u64}))
        .collect();
    ev(n, "background", json!({"items": items}))
}

/// `(code, turn, commands)` of every background notice, in order.
async fn background_lines(r: &Rig) -> Vec<(String, String, Vec<String>)> {
    background_notices(r)
        .await
        .into_iter()
        .map(|(code, p)| {
            let commands = p["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| i["command"].as_str().unwrap().to_owned())
                .collect();
            (code, p["turn_id"].as_str().unwrap().to_owned(), commands)
        })
        .collect()
}

fn line(code: &str, turn: &str, commands: &[&str]) -> (String, String, Vec<String>) {
    (
        code.to_owned(),
        turn.to_owned(),
        commands.iter().map(|c| (*c).to_owned()).collect(),
    )
}

/// (FIX-265) The list shows what still runs: a newer report replaces the **Background
/// activity** entry (also after the turn, from the idle child's watch), the same list adds
/// nothing, an empty one records that the activity stopped — and Stop belongs to the newest
/// entry only.
#[tokio::test]
async fn a_newer_background_report_replaces_the_entry_and_an_empty_one_ends_it() {
    let r = rig().await;
    let lv = r.boot("bgshrink").await;
    let first = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": first}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": first, "events": [bg_event(1, &["cmd-a"])]}),
    )
    .await;
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": first, "status": "done"}),
    )
    .await;

    // The next turn: the first command ended, another one runs.
    r.say(lv.conv, "again").await;
    let second = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": second}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": second,
            "events": [bg_event(1, &["cmd-b"])]}),
    )
    .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": second,
            "events": [bg_event(2, &["cmd-b"])]}),
    )
    .await;
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": second, "status": "done"}),
    )
    .await;
    assert_eq!(
        background_lines(&r).await,
        [
            line("background_activity", &first, &["cmd-a"]),
            line("background_activity", &second, &["cmd-b"]),
        ]
    );
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/turns/{first}/abort"), None)
        .await;
    assert_eq!(s, 409, "a replaced entry has no Stop: {v}");

    // The idle child's watch reports the change too.
    let st = r
        .report(
            &lv,
            json!({"kind": "turn.idle.events", "turn_id": second,
                "events": [bg_event(1, &["cmd-b", "cmd-c"])]}),
        )
        .await;
    assert_eq!(st, "applied");
    r.report(
        &lv,
        json!({"kind": "turn.idle.events", "turn_id": second, "events": [bg_event(2, &[])]}),
    )
    .await;
    r.report(
        &lv,
        json!({"kind": "turn.idle.events", "turn_id": second, "events": [bg_event(3, &[])]}),
    )
    .await;
    let lines = background_lines(&r).await;
    assert_eq!(
        lines[2..],
        [
            line("background_activity", &second, &["cmd-b", "cmd-c"]),
            line("background_stopped", &second, &[]),
        ]
    );
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/turns/{second}/abort"), None)
        .await;
    assert_eq!(s, 409, "nothing runs, nothing to stop: {v}");
}

/// (FIX-265) While a Stop is in flight no report replaces or ends the entry — only the
/// supervisor's acknowledgement says "stopped". And a session the supervisor released by itself
/// (a new tool list) ends the entry too: its background work is gone.
#[tokio::test]
async fn only_the_acknowledgement_ends_a_requested_stop() {
    let r = rig().await;
    let lv = r.boot("bgack").await;
    let turn = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [bg_event(1, &["cmd-a"])]}),
    )
    .await;
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
    )
    .await;
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/turns/{turn}/abort"), None)
        .await;
    assert_eq!(s, 202, "{v}");
    for (n, commands) in [(1, &[][..]), (2, &["cmd-z"][..])] {
        r.report(
            &lv,
            json!({"kind": "turn.idle.events", "turn_id": turn,
                "events": [bg_event(n, commands)]}),
        )
        .await;
    }
    let codes = || async {
        background_notices(&r)
            .await
            .into_iter()
            .map(|n| n.0)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        codes().await,
        ["background_activity", "background_stop_requested"]
    );
    let released =
        |ok: bool| json!({"kind": "session.released", "conversation_id": lv.conv, "ok": ok});
    assert_eq!(r.report(&lv, released(true)).await, "applied");
    assert_eq!(
        codes().await,
        [
            "background_activity",
            "background_stop_requested",
            "background_stopped"
        ]
    );

    // Released with nobody's Stop: a failure says nothing, success ends the entry.
    r.say(lv.conv, "again").await;
    let second = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": second}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": second, "events": [bg_event(1, &["cmd-b"])]}),
    )
    .await;
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": second, "status": "done"}),
    )
    .await;
    r.report(&lv, released(false)).await;
    assert_eq!(codes().await.len(), 4);
    assert_eq!(r.report(&lv, released(true)).await, "applied");
    assert_eq!(codes().await.last().unwrap(), "background_stopped");
    assert_eq!(codes().await.len(), 5);
    assert_eq!(r.report(&lv, released(true)).await, "duplicate");
}

/// (P5-REFINE-7, C-1075) Stop keeps what was written (`partial: true`) and leaves the
/// `turn_stopped` mark before `turn.finished`; a queued turn stopped before it ran gets the
/// mark alone.
#[tokio::test]
async fn stop_keeps_the_partial_answer_and_leaves_a_mark() {
    let r = rig().await;
    let lv = r.boot("stopper").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [
            ev(1, "text.delta", json!({"message_id": "m1", "delta": "The first half of "})),
            ev(2, "text.delta", json!({"message_id": "m1", "delta": "an answer"}))]}),
    )
    .await;
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/turns/{turn}/abort"), None)
        .await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(
        v["abort_requested"], true,
        "the header can clear Working at once"
    );
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "aborted"}),
    )
    .await;
    let evs = turn_events(&r, &turn).await;
    let tail: Vec<&str> = evs.iter().map(|e| e.0.as_str()).rev().take(3).collect();
    assert_eq!(tail, ["turn.finished", "notice", "text"]);
    let text = &evs[evs.len() - 3].1;
    assert_eq!(text["text"], "The first half of an answer");
    assert_eq!(text["partial"], true);
    let mark = &evs[evs.len() - 2].1;
    assert_eq!(
        (
            mark["code"].as_str(),
            mark["text"].as_str(),
            mark["turn_id"].as_str()
        ),
        (
            Some("turn_stopped"),
            Some("You stopped this answer."),
            Some(turn.as_str())
        )
    );

    // A queued turn stopped before it ran: aborted at once, the mark, no text.
    let v = r.say(lv.conv, "another question").await;
    let queued = v["turn"]["id"].as_str().unwrap().to_owned();
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/turns/{queued}/abort"), None)
        .await;
    assert!(s == 200 || s == 202, "{s} {v}");
    assert_eq!(r.turn_status(&queued).await.0, "aborted");
    let kinds: Vec<String> = turn_events(&r, &queued)
        .await
        .into_iter()
        .map(|e| e.0)
        .collect();
    assert_eq!(kinds, ["turn.queued", "notice", "turn.finished"]);
}

/// (P5-REFINE-7, C-1076) A failed turn shows its error once: the harness's "API Error" line is
/// the `error` event's `detail`, not an answer; text the agent wrote itself is kept.
#[tokio::test]
async fn a_failed_turn_shows_its_error_once() {
    let r = rig().await;
    let lv = r.boot("erring").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [
            ev(1, "text.delta", json!({"message_id": "m1", "delta": "API Error: 400 No connected db."}))]}),
    )
    .await;
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "failed",
               "error_code": "harness_failed", "error_message": "No connected db."}),
    )
    .await;
    let evs = turn_events(&r, &turn).await;
    assert!(evs.iter().all(|e| e.0 != "text"), "{evs:?}");
    let errors: Vec<&Value> = evs
        .iter()
        .filter(|e| e.0 == "error")
        .map(|e| &e.1)
        .collect();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["code"], "harness_failed");
    assert_eq!(errors[0]["message"], "No connected db.");
    assert_eq!(errors[0]["detail"], "API Error: 400 No connected db.");

    // The agent's own paragraph before a failure is kept.
    let v = r.say(lv.conv, "try again").await;
    let _ = v;
    let d = r.deliver().await;
    let t2 = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": t2}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": t2, "events": [
            ev(1, "text.delta", json!({"message_id": "m1", "delta": "I checked the deploy log first."}))]}),
    )
    .await;
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": t2, "status": "failed",
               "error_code": "provider_overloaded", "error_message": "overloaded"}),
    )
    .await;
    let evs = turn_events(&r, &t2).await;
    let kinds: Vec<&str> = evs.iter().map(|e| e.0.as_str()).collect();
    let ti = kinds.iter().position(|k| *k == "text").expect("text kept");
    let ei = kinds.iter().position(|k| *k == "error").unwrap();
    assert!(ti < ei);
    assert_eq!(evs[ti].1["text"], "I checked the deploy log first.");
    assert!(evs[ti].1.get("partial").is_none());
    assert_eq!(evs[ei].1["detail"], "overloaded");
}

/// (FIX-378, D-599) The text before a tool call is kept as interim `text`, in front of the call
/// so the seq order is the order the agent wrote in; the answer is the text after the last call
/// and the only thing `answer_texts` returns. A replay writes nothing twice; a stretch of only
/// whitespace writes nothing.
#[tokio::test]
async fn text_before_a_tool_call_is_kept_as_interim_and_is_never_the_answer() {
    let r = rig().await;
    let lv = r.boot("interim").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    let batch = json!({"kind": "turn.events", "turn_id": turn, "events": [
        ev(1, "text.delta", json!({"message_id": "m1", "delta": "First I look "})),
        ev(2, "text.delta", json!({"message_id": "m1", "delta": "at the log."})),
        ev(3, "tool.started", json!({"call_id": "c1", "name": "Bash", "summary": "one"})),
        ev(4, "tool.finished", json!({"call_id": "c1", "ok": true})),
        ev(5, "text.delta", json!({"message_id": "m2", "delta": "   \n"})),
        ev(6, "tool.started", json!({"call_id": "c2", "name": "Bash", "summary": "two"})),
        ev(7, "tool.finished", json!({"call_id": "c2", "ok": true})),
        ev(8, "text.delta", json!({"message_id": "m3", "delta": "Which one do you want?"})),
        ev(9, "tool.started", json!({"call_id": "c3", "name": "Bash", "summary": "three"})),
        ev(10, "tool.finished", json!({"call_id": "c3", "ok": true})),
        ev(11, "text.delta", json!({"message_id": "m4", "delta": "Done: it is the second."})),
    ]});
    assert_eq!(r.report(&lv, batch.clone()).await, "applied");
    // A replay of the same report writes nothing again.
    assert_eq!(r.report(&lv, batch).await, "duplicate");
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
    )
    .await;
    let evs = turn_events(&r, &turn).await;
    let kinds: Vec<&str> = evs.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "turn.queued",
            "turn.started",
            "text",
            "tool.started",
            "tool.finished",
            "tool.started",
            "tool.finished",
            "text",
            "tool.started",
            "tool.finished",
            "text",
            "turn.finished"
        ],
        "{evs:?}"
    );
    let texts: Vec<&Value> = evs.iter().filter(|e| e.0 == "text").map(|e| &e.1).collect();
    assert_eq!(texts[0]["text"], "First I look at the log.");
    assert_eq!(texts[0]["message_id"], "m1");
    assert_eq!(texts[0]["interim"], true);
    assert_eq!(texts[1]["text"], "Which one do you want?");
    assert_eq!(texts[1]["interim"], true);
    assert_eq!(texts[2]["text"], "Done: it is the second.");
    assert!(texts[2].get("interim").is_none());
    let tid: Uuid = turn.parse().unwrap();
    let mut c = r.h.pool().acquire().await.unwrap();
    let answer = aurora_db::repo::transcript::answer_texts(&mut *c, lv.conv, tid)
        .await
        .unwrap();
    assert_eq!(answer, ["Done: it is the second."]);
}

/// (FIX-378) A turn that fails or is stopped after a tool call keeps its interim text and
/// today's behaviour for the text since the last call (FIX-115, C-1075).
#[tokio::test]
async fn a_failed_or_stopped_turn_after_a_tool_call_keeps_interim_and_the_tail() {
    let r = rig().await;
    let lv = r.boot("interim-end").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [
            ev(1, "text.delta", json!({"message_id": "m1", "delta": "Looking."})),
            ev(2, "tool.started", json!({"call_id": "c1", "name": "Bash", "summary": "x"})),
            ev(3, "tool.finished", json!({"call_id": "c1", "ok": true})),
            ev(4, "text.delta", json!({"message_id": "m2", "delta": "Half an ans"}))]}),
    )
    .await;
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/turns/{turn}/abort"), None)
        .await;
    assert_eq!(s, 202, "{v}");
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "aborted"}),
    )
    .await;
    let evs = turn_events(&r, &turn).await;
    let texts: Vec<&Value> = evs.iter().filter(|e| e.0 == "text").map(|e| &e.1).collect();
    assert_eq!(texts.len(), 2, "{evs:?}");
    assert_eq!(
        (texts[0]["text"].as_str(), texts[0]["interim"].as_bool()),
        (Some("Looking."), Some(true))
    );
    assert_eq!(texts[1]["text"], "Half an ans");
    assert_eq!(texts[1]["partial"], true);
    assert!(texts[1].get("interim").is_none());

    // A failed turn: the interim text stays, the harness's own error line is the error detail.
    let _ = r.say(lv.conv, "again").await;
    let d = r.deliver().await;
    let t2 = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": t2}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": t2, "events": [
            ev(1, "text.delta", json!({"message_id": "m1", "delta": "Checking first."})),
            ev(2, "tool.started", json!({"call_id": "c1", "name": "Bash", "summary": "x"})),
            ev(3, "tool.finished", json!({"call_id": "c1", "ok": true})),
            ev(4, "text.delta", json!({"message_id": "m2", "delta": "API Error: 500 boom"}))]}),
    )
    .await;
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": t2, "status": "failed",
               "error_code": "harness_failed", "error_message": "boom"}),
    )
    .await;
    let evs = turn_events(&r, &t2).await;
    let texts: Vec<&Value> = evs.iter().filter(|e| e.0 == "text").map(|e| &e.1).collect();
    assert_eq!(texts.len(), 1, "{evs:?}");
    assert_eq!(texts[0]["text"], "Checking first.");
    assert_eq!(texts[0]["interim"], true);
    let err = evs.iter().find(|e| e.0 == "error").unwrap();
    assert_eq!(err.1["detail"], "API Error: 500 boom");
}

/// (FIX-378) A correction of a message already written as interim text is not lost: its
/// durable `correction` event names the message, as a correction always has, and the answer
/// stays the text after the last call.
#[tokio::test]
async fn a_correction_of_an_interim_message_is_kept() {
    let r = rig().await;
    let lv = r.boot("interim-fix").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [
            ev(1, "text.delta", json!({"message_id": "m1", "delta": "Wrong claim."})),
            ev(2, "tool.started", json!({"call_id": "c1", "name": "Bash", "summary": "x"})),
            ev(3, "tool.finished", json!({"call_id": "c1", "ok": true})),
            ev(4, "correction", json!({"message_id": "m1", "action": "replace", "text": "Right claim."})),
            ev(5, "text.delta", json!({"message_id": "m2", "delta": "Final."}))]}),
    )
    .await;
    // A correction of a message still in the buffer is applied before it is written.
    r.report(
        &lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": [
            ev(6, "text.delta", json!({"message_id": "m3", "delta": "Oops."})),
            ev(7, "correction", json!({"message_id": "m3", "action": "retract"})),
            ev(8, "tool.started", json!({"call_id": "c2", "name": "Bash", "summary": "y"}))]}),
    )
    .await;
    r.report(
        &lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
    )
    .await;
    let evs = turn_events(&r, &turn).await;
    let texts: Vec<&Value> = evs.iter().filter(|e| e.0 == "text").map(|e| &e.1).collect();
    // m1 interim (as said), m2 not written as the answer? m2 is cleared by the second call and
    // becomes interim; m3 was retracted before it was written.
    let said: Vec<(&str, bool)> = texts
        .iter()
        .map(|t| (t["message_id"].as_str().unwrap(), t["interim"] == true))
        .collect();
    assert_eq!(said, [("m1", true), ("m2", true)], "{evs:?}");
    let fixes: Vec<&Value> = evs
        .iter()
        .filter(|e| e.0 == "correction")
        .map(|e| &e.1)
        .collect();
    assert_eq!(fixes.len(), 2);
    assert_eq!(fixes[0]["message_id"], "m1");
    assert_eq!(fixes[0]["action"], "replace");
    assert_eq!(fixes[0]["text"], "Right claim.");
    assert_eq!(fixes[1]["message_id"], "m3");
    let tid: Uuid = turn.parse().unwrap();
    let mut c = r.h.pool().acquire().await.unwrap();
    assert!(
        aurora_db::repo::transcript::answer_texts(&mut *c, lv.conv, tid)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn never_started_is_revived_once_then_failed() {
    let r = rig().await;
    let lv = r.boot("slowboot").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    let age = || async {
        sqlx::query(
            "UPDATE turns SET dispatched_at = now() - interval '200 seconds' WHERE id = $1::uuid",
        )
        .bind(&turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    };
    age().await;
    r.work().await;
    assert_eq!(r.turn_status(&turn).await.0, "queued", "revived");
    let d2 = r.deliver().await;
    assert_eq!(d2["turn_id"], turn.as_str());
    age().await;
    r.work().await;
    assert_eq!(
        r.turn_status(&turn).await,
        ("failed".into(), Some("never_started".into()))
    );
    let evs = r.events(lv.conv).await;
    assert_eq!(types(&evs).iter().filter(|t| **t == "error").count(), 1);
    assert_eq!(*types(&evs).last().unwrap(), "turn.finished");
    let _ = lv.agent;
}

#[tokio::test]
async fn stalled_turn_fails_and_ceiling_warns_once_then_times_out() {
    let r = rig().await;
    let lv = r.boot("stally").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    // Warning window (ceiling 6h, warning 15m).
    sqlx::query("UPDATE turns SET dispatched_at = now() - interval '5 hours 50 minutes' WHERE id = $1::uuid")
        .bind(&turn).execute(r.h.pool()).await.unwrap();
    let items = r.work().await;
    assert_eq!(
        items.iter().filter(|i| i["kind"] == "turn.notice").count(),
        1
    );
    assert!(r.work().await.iter().all(|i| i["kind"] != "turn.notice"));
    let n = r
        .events(lv.conv)
        .await
        .iter()
        .filter(|e| e.0 == "notice")
        .count();
    assert_eq!(n, 1);
    // Ceiling.
    sqlx::query("UPDATE turns SET dispatched_at = now() - interval '7 hours' WHERE id = $1::uuid")
        .bind(&turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    let items = r.work().await;
    assert!(items.iter().any(|i| i["kind"] == "turn.abort"));
    assert_eq!(
        r.turn_status(&turn).await,
        ("failed".into(), Some("time_limit".into()))
    );

    // Stall on the next turn.
    r.say(lv.conv, "again").await;
    let d = r.deliver().await;
    let t2 = d["turn_id"].as_str().unwrap().to_owned();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": t2}))
        .await;
    sqlx::query(
        "UPDATE turns SET last_progress_at = now() - interval '11 minutes' WHERE id = $1::uuid",
    )
    .bind(&t2)
    .execute(r.h.pool())
    .await
    .unwrap();
    r.work().await;
    assert_eq!(
        r.turn_status(&t2).await,
        ("failed".into(), Some("turn_stalled".into()))
    );
}

#[tokio::test]
async fn no_model_key_fails_before_any_sandbox_start() {
    let r = rig().await;
    let agent = r.agent("keyless", false).await;
    let conv = r.direct(agent).await;
    let v = r.say(conv, "hi").await;
    let turn = v["turn"]["id"].as_str().unwrap().to_owned();
    let items = r.work().await;
    assert!(items.iter().all(|i| i["kind"] != "sandbox.start"));
    assert_eq!(
        r.turn_status(&turn).await,
        ("failed".into(), Some("no_model_key".into()))
    );
}

/// (FIX-115) The `no_model_key` check walks agents, not the sixteen oldest turns: seventeen
/// queued turns of a keyed agent ahead of a keyless agent's turn do not hide it, and no start is
/// claimed for the keyless agent.
#[tokio::test]
async fn keyless_agent_behind_many_queued_turns_still_fails_before_any_start() {
    let r = rig().await;
    let keyed = r.agent("keyed", true).await;
    let conv = r.direct(keyed).await;
    let v = r.say(conv, "hi").await;
    let first = v["turn"]["id"].as_str().unwrap().to_owned();
    // Sixteen more queued turns of the same agent, each in its own conversation.
    for _ in 0..16 {
        let c = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO conversations (id, agent_id, workspace_id, kind, external_ref, last_activity_at)
             VALUES ($1,$2,$3,'api',$1::text, now())",
        )
        .bind(c)
        .bind(keyed)
        .bind(r.ws)
        .execute(r.h.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO turns (id, conversation_id, agent_id, role, status, door, speaker_kind, speaker_label, text)
             VALUES ($1,$2,$3,'turn','queued','{}','system','s','hi')",
        )
        .bind(Uuid::now_v7())
        .bind(c)
        .bind(keyed)
        .execute(r.h.pool())
        .await
        .unwrap();
    }
    let keyless = r.agent("keyless2", false).await;
    let conv = r.direct(keyless).await;
    let v = r.say(conv, "hi").await;
    let turn = v["turn"]["id"].as_str().unwrap().to_owned();
    let _items = r.work().await;
    assert_eq!(
        r.turn_status(&turn).await,
        ("failed".into(), Some("no_model_key".into()))
    );
    let state: Option<String> =
        sqlx::query_scalar("SELECT state FROM sandboxes WHERE agent_id = $1")
            .bind(keyless)
            .fetch_optional(r.h.pool())
            .await
            .unwrap();
    assert!(
        matches!(state.as_deref(), None | Some("unprovisioned")),
        "no start was claimed for the keyless agent: {state:?}"
    );
    // The keyed agent's turns are untouched.
    assert_eq!(r.turn_status(&first).await.0, "queued");
}

#[tokio::test]
async fn sandbox_restart_and_models_routes() {
    let r = rig().await;
    let lv = r.boot("routes").await;
    let (s, v) = r
        .user_call(
            Method::GET,
            &format!("/v1/agents/{}/sandbox", lv.agent),
            None,
        )
        .await;
    assert_eq!((s, v["state"].as_str()), (200, Some("running")));
    // (D-412, SEC-141; amends D-178 Q-R5-5) A plain member and a workspace owner do not see the
    // image reference; an instance admin does: the runner-advertised image is the single source of
    // truth (`runner.image`).
    assert!(v["image"].is_null(), "{v}");
    let owner = r.h.user("ws-owner@x.io", false).await;
    r.h.member(r.org, owner, "member", "active").await;
    r.h.bind_ws(r.ws, owner, "owner").await;
    let (_, osess) = r.h.good_session(owner).await;
    let ocookie = cookie(&osess);
    let (_, ov) =
        r.h.get(
            &format!("/v1/agents/{}/sandbox", lv.agent),
            &[("cookie", &ocookie)],
        )
        .await;
    assert!(ov["image"].is_null(), "{ov}");
    let ia = r.h.user("ws-ia@x.io", true).await;
    r.h.member(r.org, ia, "member", "active").await;
    r.h.bind_ws(r.ws, ia, "member").await;
    let (_, isess) = r.h.good_session(ia).await;
    let (_, iv) =
        r.h.get(
            &format!("/v1/agents/{}/sandbox", lv.agent),
            &[("cookie", &cookie(&isess))],
        )
        .await;
    assert_eq!(iv["image"], "registry.example/aurora-sandbox:9.9.9", "{iv}");
    assert_eq!(v["keep_awake_reasons"][0], "turn");
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    let (s, v) = r
        .user_call(
            Method::POST,
            &format!("/v1/agents/{}/restart", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(
        r.turn_status(&turn).await,
        ("failed".into(), Some("agent_restarted".into()))
    );
    let items = r.work().await;
    assert_eq!(
        items.iter().find(|i| i["kind"] == "sandbox.stop").unwrap()["reason"],
        "restart"
    );
    let (s, v) = r
        .user_call(
            Method::GET,
            &format!("/v1/agents/{}/models", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert!(v["items"].is_array());
}

/// FUP-M4.1: the answer buffer is durable. Events land through one AppState, the result through
/// a fresh one (an API replica restart between `turn.events` and `turn.result`); the durable
/// `text` event is complete and the buffer row is consumed.
#[tokio::test]
async fn answer_text_survives_api_restart_between_events_and_result() {
    let r = rig().await;
    let lv = r.boot("daneel").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    assert_eq!(
        r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
            .await,
        "applied"
    );
    let batch1 = json!({"kind": "turn.events", "turn_id": turn, "events": [
        ev(1, "text.delta", json!({"message_id": "m0", "delta": "narration"})),
        ev(2, "tool.started", json!({"call_id": "c1", "name": "memory_list", "summary": "list"})),
        ev(3, "tool.finished", json!({"call_id": "c1", "ok": true})),
        ev(4, "text.delta", json!({"message_id": "m1", "delta": "The "})),
    ]});
    assert_eq!(r.report(&lv, batch1).await, "applied");
    // Buffer is in the database, not in process memory.
    let buf: Value =
        sqlx::query_scalar("SELECT msgs FROM turn_answer_buffers WHERE turn_id = $1::uuid")
            .bind(&turn)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(buf[0]["text"], "The ");

    // "Restart": a brand-new AppState/router continues the turn.
    let app2 = test_router(aurora_api::app::AppState::new(
        r.h.pool().clone(),
        config(|_| {}),
    ));
    let batch2 = json!({"kind": "turn.events", "turn_id": turn, "events": [
        ev(5, "text.delta", json!({"message_id": "m1", "delta": "full "})),
        ev(6, "text.delta", json!({"message_id": "m1", "delta": "answer"})),
    ]});
    assert_eq!(r.report_on(&app2, &lv, batch2).await, "applied");
    let app3 = test_router(aurora_api::app::AppState::new(
        r.h.pool().clone(),
        config(|_| {}),
    ));
    assert_eq!(
        r.report_on(
            &app3,
            &lv,
            json!({"kind": "turn.result", "turn_id": turn, "status": "done"})
        )
        .await,
        "applied"
    );
    let evs = r.events(lv.conv).await;
    // (FIX-378) "narration" before the call is interim text; the answer is the one without.
    let texts: Vec<&Value> = evs
        .iter()
        .filter(|e| e.0 == "text" && e.1.get("interim").is_none())
        .map(|e| &e.1)
        .collect();
    assert_eq!(texts.len(), 1, "{evs:?}");
    assert_eq!(texts[0]["text"], "The full answer");
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM turn_answer_buffers")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(left, 0, "buffer consumed by the result");
}
