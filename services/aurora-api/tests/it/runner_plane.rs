#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common::*;
use aurora_core::token;
use base64::Engine;
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

struct Rig {
    h: Harness,
    org: Uuid,
    ws: Uuid,
    tok: String,
    runner_id: Uuid,
}

fn caps(max: u32) -> Value {
    caps_with(max, None)
}

fn caps_with(max: u32, ceiling: Option<u32>) -> Value {
    let mut v = caps_base(max);
    if let Some(c) = ceiling {
        v["held_awake_ceiling"] = json!(c);
    }
    v
}

fn caps_base(max: u32) -> Value {
    json!({
        "backend": "fake", "home_durability": "resident",
        "resources": {"cpu": {"min": 250, "max": 4000}, "memory_mib": {"min": 256, "max": 8192},
                      "pids": {"min": 64, "max": 4096}, "home_gib": {"min": 1, "max": 100}},
        "max_sandboxes": max, "harnesses": ["fake"], "max_attachment_bytes": 1048576
    })
}

async fn rig() -> Rig {
    rig_cfg(|_| {}).await
}

async fn rig_cfg(extra: impl FnOnce(&mut aurora_config::ApiConfig) + 'static) -> Rig {
    let dir = std::env::temp_dir().join(format!("aurora-ca-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ca.pem"), "-----BEGIN CERTIFICATE-----\nX\n").unwrap();
    let d = dir.to_string_lossy().into_owned();
    let h = Harness::with_config(move |c| {
        c.gateway_ca_dir = d;
        c.hosted.allow_fake_harness = true;
        extra(c);
    })
    .await;
    let admin = h.user("admin@x.io", true).await;
    let (_, sess) = h.good_session(admin).await;
    let c = cookie(&sess);
    let (s, _, v) = h
        .send(
            Method::POST,
            "/v1/admin/runners",
            &[("cookie", &c), ("origin", ORIGIN)],
            Some(json!({"name": "r1"})),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    let tok = v["token"].as_str().unwrap().to_owned();
    assert!(tok.starts_with("aur_"));
    let runner_id = v["runner"]["id"].as_str().unwrap().parse().unwrap();
    let org = h.org().await;
    let ws = h.workspace(org).await;
    Rig {
        h,
        org,
        ws,
        tok,
        runner_id,
    }
}

impl Rig {
    async fn call(&self, replica: Option<Uuid>, uri: &str, body: Option<Value>) -> (u16, Value) {
        self.call_as(&self.tok, replica, uri, body).await
    }

    async fn call_as(
        &self,
        token: &str,
        replica: Option<Uuid>,
        uri: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let b = bearer(token);
        let rid = replica.map(|r| r.to_string());
        let mut hd = vec![("authorization", b.as_str())];
        if let Some(r) = &rid {
            hd.push(("x-aurora-replica", r.as_str()));
        }
        let m = if body.is_some() || !uri.ends_with("/sandboxes") {
            Method::POST
        } else {
            Method::GET
        };
        let (s, _, v) = self.h.send(m, uri, &hd, body).await;
        (s.as_u16(), v)
    }

    async fn register(&self, host: &str, max: u32) -> Uuid {
        self.register_with(host, caps(max)).await
    }

    async fn register_with(&self, host: &str, capabilities: Value) -> Uuid {
        let (s, v) = self
            .call(
                None,
                "/v1/runner/register",
                Some(
                    json!({"version": "0.1", "backend": "fake", "capabilities": capabilities,
                            "advertised_host": host}),
                ),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v["replica_id"].as_str().unwrap().parse().unwrap()
    }

    /// A registration attempt that must be refused; returns (status, body).
    async fn register_raw(&self, host: &str) -> (u16, Value) {
        self.call(
            None,
            "/v1/runner/register",
            Some(
                json!({"version": "0.1", "backend": "fake", "capabilities": caps(1),
                        "advertised_host": host}),
            ),
        )
        .await
    }

    async fn work(&self, replica: Uuid, wait: u32) -> Value {
        let (s, v) = self
            .call(
                Some(replica),
                "/v1/runner/work",
                Some(json!({"wait_secs": wait, "capacity": {"running": 0, "max": 8}})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v
    }

    /// Hosted agent with a queued turn; returns (agent, conversation).
    async fn agent_with_turn(&self, handle: &str) -> Uuid {
        let agent = self.agent(handle).await;
        self.turn(agent).await;
        agent
    }

    async fn agent(&self, handle: &str) -> Uuid {
        self.h.hosted_agent(self.org, self.ws, handle).await
    }

    async fn turn(&self, agent: Uuid) -> Uuid {
        let conv = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO conversations (id, agent_id, workspace_id, kind, external_ref, last_activity_at)
             VALUES ($1,$2,$3,'api',$1::text, now())",
        )
        .bind(conv)
        .bind(agent)
        .bind(self.ws)
        .execute(self.h.pool())
        .await
        .unwrap();
        let t = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO turns (id, conversation_id, agent_id, role, status, door, speaker_kind, speaker_label, text)
             VALUES ($1,$2,$3,'turn','queued','{}','system','s','hi')",
        )
        .bind(t)
        .bind(conv)
        .bind(agent)
        .execute(self.h.pool())
        .await
        .unwrap();
        t
    }

    async fn report(&self, replica: Uuid, rid: Uuid, sb: &str, boot: &str, state: &str) -> Value {
        let (s, v) = self
            .call(
                Some(replica),
                "/v1/runner/reports",
                Some(
                    json!({"reports": [{"report_id": rid, "kind": "sandbox.status",
                    "sandbox_id": sb, "boot_id": boot, "state": state, "container_ref": "c1"}]}),
                ),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v
    }

    async fn sandbox_state(&self, sb: &str) -> String {
        sqlx::query_scalar("SELECT state FROM sandboxes WHERE id = $1::uuid")
            .bind(sb)
            .fetch_one(self.h.pool())
            .await
            .unwrap()
    }
}

/// FIX-090: the relay dials `advertised_host` with a live stream grant, so a runner credential
/// may register only a host name or IP literal with an optional port.
#[tokio::test]
async fn registration_refuses_an_advertised_host_that_is_not_a_plain_authority() {
    let r = rig().await;
    for bad in [
        "evil.example/x",
        "user@evil.example",
        "evil.example?x=1",
        "evil example",
        "ws://evil.example",
        "evil.example:0",
    ] {
        let (s, v) = r.register_raw(bad).await;
        assert_eq!(s, 400, "{bad}: {v}");
        assert_eq!(v["error"]["code"], "invalid_request", "{bad}: {v}");
    }
    // Nothing was registered by the refused attempts; plain forms are accepted.
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM runner_replicas")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(n, 0);
    for ok in [
        "runner-a",
        "runner-a.ns.svc:4108",
        "10.0.0.7",
        "[fd00::1]:4108",
    ] {
        let (s, v) = r.register_raw(ok).await;
        assert_eq!(s, 200, "{ok}: {v}");
    }
}

fn first<'a>(w: &'a Value, kind: &str) -> &'a Value {
    w["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == kind)
        .unwrap_or_else(|| panic!("no {kind} in {w}"))
}

fn boot_doc(item: &Value) -> Value {
    let raw = item["spec"]["boot_secret"].as_str().unwrap();
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// (P5-REFINE-4, C-1057, D-416; UX review 5's bug) Every work poll answers the stream
/// listener's flags from the live configuration, with registration's rule: a runner that
/// registered while the terminal was off learns it is on at its next poll.
#[tokio::test]
async fn every_poll_answers_the_stream_flags_registration_would() {
    let r = rig_cfg(|c| {
        c.terminal.enabled = false;
        c.terminal.available = false;
        c.previews.enabled = false;
    })
    .await;
    let mut capabilities = caps(2);
    capabilities["terminal"] = json!(true);
    capabilities["ssh"] = json!(true);
    let rr = &r;
    let reg = |caps: Value| async move {
        let (s, v) = rr
            .call(
                None,
                "/v1/runner/register",
                Some(
                    json!({"version": "0.1", "backend": "fake", "capabilities": caps,
                            "advertised_host": "runner-a"}),
                ),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v
    };
    let flags = |config: &Value| {
        json!({
            "previews": config["previews"].as_bool().unwrap_or(false),
            "terminal": config["terminal"].as_bool().unwrap_or(false),
            "ssh_enabled": config["ssh_enabled"].as_bool().unwrap_or(false),
        })
    };
    let v = reg(capabilities.clone()).await;
    let replica: Uuid = v["replica_id"].as_str().unwrap().parse().unwrap();
    let off = json!({"previews": false, "terminal": false, "ssh_enabled": false});
    assert_eq!(flags(&v["config"]), off);
    let w = r.work(replica, 0).await;
    assert_eq!(w["streams"], off, "{w}");

    // The setting turns on (a `helm upgrade`, or the admin switch): the next poll says so.
    let mut c = (*r.h.state.ops()).clone();
    c.terminal.enabled = true;
    c.previews.enabled = true;
    r.h.state.ops_live.store(std::sync::Arc::new(c));
    let w = r.work(replica, 0).await;
    let on = json!({"previews": true, "terminal": true, "ssh_enabled": false});
    assert_eq!(w["streams"], on, "{w}");
    // Registration and the poll use one function: the same inputs give the same answer.
    let v = reg(capabilities.clone()).await;
    assert_eq!(flags(&v["config"]), on);
    let replica: Uuid = v["replica_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(r.work(replica, 0).await["streams"], on);

    // A runner that does not advertise the terminal is never told to serve it.
    let v = reg(caps(2)).await;
    let replica: Uuid = v["replica_id"].as_str().unwrap().parse().unwrap();
    let no_term = json!({"previews": true, "terminal": false, "ssh_enabled": false});
    assert_eq!(flags(&v["config"]), no_term);
    assert_eq!(r.work(replica, 0).await["streams"], no_term);
}

#[tokio::test]
async fn admin_provision_register_and_list() {
    let r = rig().await;
    // Unauthenticated / wrong token / missing replica.
    let (s, _, _) =
        r.h.send(Method::POST, "/v1/runner/work", &[], Some(json!({})))
            .await;
    assert_eq!(s, 401);
    let rep = r.register("runner-a", 4).await;
    let caps_db: Value = sqlx::query_scalar("SELECT capabilities FROM runners WHERE id = $1")
        .bind(r.runner_id)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(caps_db["max_sandboxes"], 4);
    let (s, _) = r
        .call(
            None,
            "/v1/runner/work",
            Some(json!({"wait_secs":0,"capacity":{"running":0,"max":1}})),
        )
        .await;
    assert_eq!(s, 403, "work without replica header");
    let _ = rep;

    let admin = r.h.user("a2@x.io", true).await;
    let (_, sess) = r.h.good_session(admin).await;
    let c = cookie(&sess);
    let (s, _, v) =
        r.h.send(Method::GET, "/v1/admin/runners", &[("cookie", &c)], None)
            .await;
    assert_eq!(s, 200);
    assert_eq!(v["items"][0]["live_replicas"], 1);
    assert_eq!(v["items"][0]["replicas"][0]["advertised_host"], "runner-a");
    assert!(v["items"][0].get("token").is_none());
    // Rotate with no grace: the old token dies at once.
    let id = r.runner_id;
    let (s, _, v2) =
        r.h.send(
            Method::POST,
            &format!("/v1/admin/runners/{id}/token?grace_secs=0"),
            &[("cookie", &c), ("origin", ORIGIN)],
            None,
        )
        .await;
    assert_eq!(s, 200, "{v2}");
    let (s, _) = r.call(Some(rep), "/v1/runner/retire", None).await;
    assert_eq!(s, 401);
    // Duplicate name conflicts.
    let (s, _, _) =
        r.h.send(
            Method::POST,
            "/v1/admin/runners",
            &[("cookie", &c), ("origin", ORIGIN)],
            Some(json!({"name":"r1"})),
        )
        .await;
    assert_eq!(s, 409);
}

/// (FIX-121, C-694) The admin list carries each runner's capacity and replicas; only an
/// instance admin may read it.
#[tokio::test]
async fn admin_runner_list_shows_capacity_and_refuses_non_admins() {
    let r = rig().await;
    r.register("runner-cap", 7).await;
    let admin = r.h.user("cap-admin@x.io", true).await;
    let (_, sess) = r.h.good_session(admin).await;
    let c = cookie(&sess);
    let (s, _, v) =
        r.h.send(Method::GET, "/v1/admin/runners", &[("cookie", &c)], None)
            .await;
    assert_eq!(s, 200, "{v}");
    let item = &v["items"][0];
    assert_eq!(item["max_sandboxes"], 7);
    assert_eq!(item["backend"], "fake");
    assert_eq!(item["live_replicas"], 1);
    assert_eq!(item["running_sandboxes"], 0);
    assert_eq!(item["replicas"][0]["version"], "0.1");
    assert!(item["previous_token_expires_at"].is_null());
    let plain = r.h.user("cap-plain@x.io", false).await;
    let (_, sess) = r.h.good_session(plain).await;
    let (s, _, _) =
        r.h.send(
            Method::GET,
            "/v1/admin/runners",
            &[("cookie", &cookie(&sess))],
            None,
        )
        .await;
    assert_eq!(s, 403);
}

/// (FIX-121, C-695) A rotation keeps the replaced token working for the grace period, then
/// refuses it; the new token works throughout and the rotation is audited with its grace.
#[tokio::test]
async fn rotated_runner_token_works_during_the_grace_and_is_refused_after() {
    let r = rig().await;
    let rep = r.register("runner-g", 4).await;
    let admin = r.h.user("rot-admin@x.io", true).await;
    let (_, sess) = r.h.good_session(admin).await;
    let c = cookie(&sess);
    let id = r.runner_id;
    let (s, _, v) =
        r.h.send(
            Method::POST,
            &format!("/v1/admin/runners/{id}/token?grace_secs=300"),
            &[("cookie", &c), ("origin", ORIGIN)],
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let new_tok = v["token"].as_str().unwrap().to_owned();
    assert!(v["runner"]["previous_token_expires_at"].is_string());
    let poll = |tok: String| {
        let h = &r.h;
        let rep = rep.to_string();
        async move {
            let b = bearer(&tok);
            h.send(
                Method::POST,
                "/v1/runner/work",
                &[("authorization", b.as_str()), ("x-aurora-replica", &rep)],
                Some(json!({"wait_secs":0,"capacity":{"running":0,"max":1}})),
            )
            .await
            .0
            .as_u16()
        }
    };
    assert_eq!(poll(r.tok.clone()).await, 200, "old token within the grace");
    assert_eq!(poll(new_tok.clone()).await, 200, "new token");
    // The grace ends (the clock is the row: drive it deterministically).
    sqlx::query(
        "UPDATE runners SET previous_token_expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(id)
    .execute(r.h.pool())
    .await
    .unwrap();
    assert_eq!(poll(r.tok.clone()).await, 401, "old token after the grace");
    assert_eq!(poll(new_tok).await, 200, "new token after the grace");
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'admin.runner_rotate' AND target_id = $1 AND metadata->>'grace_secs' = '300'",
    )
    .bind(id.to_string())
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(audited, 1);
    // An out-of-range grace is refused.
    let (s, _, _) =
        r.h.send(
            Method::POST,
            &format!("/v1/admin/runners/{id}/token?grace_secs=86401"),
            &[("cookie", &c), ("origin", ORIGIN)],
            None,
        )
        .await;
    assert_eq!(s, 400);
}

#[tokio::test]
async fn start_item_has_valid_boot_document_and_tokens_match_db() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent_with_turn("daneel").await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let sb = item["sandbox_id"].as_str().unwrap();
    let boot = item["boot_id"].as_str().unwrap();
    // A runner that advertises no image gets the versioned default in the start item.
    assert_eq!(
        item["spec"]["image"],
        format!("aurora-sandbox:{}", env!("CARGO_PKG_VERSION"))
    );
    let doc = boot_doc(item);
    assert_eq!(doc["v"], 1);
    assert_eq!(doc["boot_id"], boot);
    assert_eq!(doc["agent"]["handle"], "daneel");
    assert_eq!(doc["runner_url"], "ws://runner-a:4105/v1/supervisor");
    assert!(
        doc["ca_pem"]
            .as_str()
            .unwrap()
            .contains("BEGIN CERTIFICATE")
    );
    assert_eq!(doc["harness"]["id"], "fake");
    let bootstrap = doc["bootstrap_token"].as_str().unwrap();
    let boot_tok = doc["gateway"]["boot_token"].as_str().unwrap();
    assert!(bootstrap.starts_with("aup_") && boot_tok.starts_with("aub_"));
    assert!(!doc["gateway"]["proxy"].as_str().unwrap().contains("://"));
    // (phase 1, RFE-002) the supervisor dials the gateway over TLS, verifying the proxy host
    assert_eq!(doc["gateway"]["tls"], true);
    let proxy = doc["gateway"]["proxy"].as_str().unwrap();
    assert_eq!(
        doc["gateway"]["server_name"].as_str().unwrap(),
        proxy.rsplit_once(':').map_or(proxy, |(h, _)| h)
    );

    let (h, owner, state): (Vec<u8>, Uuid, String) = sqlx::query_as(
        "SELECT bootstrap_token_hash, owner_replica_id, state FROM sandboxes WHERE id = $1::uuid",
    )
    .bind(sb)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(h, token::hash(bootstrap).to_vec());
    assert_eq!(owner, rep);
    assert_eq!(state, "starting");
    let (kind, aid, cboot, revoked): (String, Uuid, Option<Uuid>, bool) = sqlx::query_as(
        "SELECT kind, agent_id, boot_id, revoked_at IS NOT NULL FROM gateway_credentials WHERE token_hash = $1",
    )
    .bind(&token::hash(boot_tok)[..])
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!((kind.as_str(), aid, revoked), ("boot", agent, false));
    assert_eq!(cboot.unwrap().to_string(), boot);
    // Nothing more is due.
    assert!(r.work(rep, 0).await["items"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn concurrent_pollers_never_receive_the_same_start() {
    let r = rig().await;
    let a = r.register("runner-a", 8).await;
    let b = r.register("runner-b", 8).await;
    for i in 0..3 {
        r.agent_with_turn(&format!("bot{i}")).await;
    }
    let (w1, w2, w3, w4) = tokio::join!(r.work(a, 0), r.work(b, 0), r.work(a, 0), r.work(b, 0));
    let mut ids = vec![];
    for w in [w1, w2, w3, w4] {
        for i in w["items"].as_array().unwrap() {
            assert_eq!(i["kind"], "sandbox.start");
            ids.push(i["sandbox_id"].as_str().unwrap().to_owned());
        }
    }
    let n = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(n, 3, "all three started");
    assert_eq!(ids.len(), 3, "no duplicates");
}

#[tokio::test]
async fn long_poll_wakes_on_work_notify() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let started = std::time::Instant::now();
    let poll = r.work(rep, 20);
    let feed = async {
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        r.agent_with_turn("late").await;
        sqlx::query("SELECT pg_notify('aurora_work', '{}')")
            .execute(r.h.pool())
            .await
            .unwrap();
    };
    let (w, ()) = tokio::join!(poll, feed);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    first(&w, "sandbox.start");
}

#[tokio::test]
async fn idle_stop_then_stopped_report_revokes_boot_token() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent_with_turn("idler").await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let (sb, boot) = (
        item["sandbox_id"].as_str().unwrap(),
        item["boot_id"].as_str().unwrap(),
    );
    let doc = boot_doc(item);
    let boot_hash = token::hash(doc["gateway"]["boot_token"].as_str().unwrap());
    let v = r.report(rep, Uuid::now_v7(), sb, boot, "running").await;
    assert_eq!(v["results"][0]["status"], "applied");
    assert_eq!(r.sandbox_state(sb).await, "running");
    let open: i64 =
        sqlx::query_scalar("SELECT count(*) FROM runtime_intervals WHERE ended_at IS NULL")
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(open, 1);

    // Active turn keeps it awake even when old.
    sqlx::query("UPDATE sandboxes SET last_engaged_at = now() - interval '3 hours', last_active_at = now() - interval '3 hours'")
        .execute(r.h.pool()).await.unwrap();
    assert!(r.work(rep, 0).await["items"].as_array().unwrap().is_empty());
    sqlx::query("UPDATE turns SET status = 'done' WHERE agent_id = $1")
        .bind(agent)
        .execute(r.h.pool())
        .await
        .unwrap();
    let w = r.work(rep, 0).await;
    let stop = first(&w, "sandbox.stop");
    assert_eq!(stop["reason"], "idle");
    assert_eq!(stop["boot_id"], boot);
    assert_eq!(r.sandbox_state(sb).await, "stopping");

    let v = r.report(rep, Uuid::now_v7(), sb, boot, "stopped").await;
    assert_eq!(v["results"][0]["status"], "applied");
    assert_eq!(r.sandbox_state(sb).await, "stopped");
    let revoked: bool = sqlx::query_scalar(
        "SELECT revoked_at IS NOT NULL FROM gateway_credentials WHERE token_hash = $1",
    )
    .bind(&boot_hash[..])
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert!(revoked);
    let open: i64 =
        sqlx::query_scalar("SELECT count(*) FROM runtime_intervals WHERE ended_at IS NULL")
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(open, 0);
    // A new turn wakes it with a fresh boot.
    r.turn(agent).await;
    let w = r.work(rep, 0).await;
    let again = first(&w, "sandbox.start");
    assert_ne!(again["boot_id"], boot);
}

#[tokio::test]
async fn restart_request_stops_running_sandbox() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    r.agent_with_turn("rs").await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let (sb, boot) = (
        item["sandbox_id"].as_str().unwrap(),
        item["boot_id"].as_str().unwrap(),
    );
    r.report(rep, Uuid::now_v7(), sb, boot, "running").await;
    sqlx::query("UPDATE sandboxes SET restart_requested_at = now()")
        .execute(r.h.pool())
        .await
        .unwrap();
    let w = r.work(rep, 0).await;
    assert_eq!(first(&w, "sandbox.stop")["reason"], "restart");
}

#[tokio::test]
async fn ownership_fencing_takeover_and_duplicates() {
    let r = rig().await;
    let a = r.register("runner-a", 4).await;
    let b = r.register("runner-b", 4).await;
    r.agent_with_turn("own").await;
    let w = r.work(a, 0).await;
    let item = first(&w, "sandbox.start");
    let (sb, boot) = (
        item["sandbox_id"].as_str().unwrap(),
        item["boot_id"].as_str().unwrap(),
    );

    // Non-owner report is fenced.
    let v = r.report(b, Uuid::now_v7(), sb, boot, "running").await;
    assert_eq!(v["results"][0]["status"], "fenced");
    assert_eq!(r.sandbox_state(sb).await, "starting");

    // Owner report applies; replay of the same id is a duplicate.
    let rid = Uuid::now_v7();
    assert_eq!(
        r.report(a, rid, sb, boot, "running").await["results"][0]["status"],
        "applied"
    );
    assert_eq!(
        r.report(a, rid, sb, boot, "running").await["results"][0]["status"],
        "duplicate"
    );
    // Same transition under a new id: state-based duplicate.
    assert_eq!(
        r.report(a, Uuid::now_v7(), sb, boot, "running").await["results"][0]["status"],
        "duplicate"
    );

    // Reconciler: oldest live replica only.
    assert_eq!(r.work(a, 0).await["reconciler"], true);
    assert_eq!(r.work(b, 0).await["reconciler"], false);

    // Owner dies: B takes over and may then report.
    sqlx::query(
        "UPDATE runner_replicas SET last_seen_at = now() - interval '10 minutes' WHERE id = $1",
    )
    .bind(a)
    .execute(r.h.pool())
    .await
    .unwrap();
    assert_eq!(r.work(b, 0).await["reconciler"], true);
    let owner: Uuid =
        sqlx::query_scalar("SELECT owner_replica_id FROM sandboxes WHERE id = $1::uuid")
            .bind(sb)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(owner, b);
    assert_eq!(
        r.report(b, Uuid::now_v7(), sb, boot, "stopped").await["results"][0]["status"],
        "applied"
    );
    // Stale boot id from the old owner is fenced too.
    assert_eq!(
        r.report(
            b,
            Uuid::now_v7(),
            sb,
            &Uuid::now_v7().to_string(),
            "running"
        )
        .await["results"][0]["status"],
        "fenced"
    );
}

#[tokio::test]
async fn channel_claim_is_single_use_and_hold_is_fenced() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    r.agent_with_turn("chan").await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let (sb, boot) = (
        item["sandbox_id"].as_str().unwrap(),
        item["boot_id"].as_str().unwrap(),
    );
    let tok = boot_doc(item)["bootstrap_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let (s, v) = r
        .call(
            Some(rep),
            "/v1/runner/channel/claim",
            Some(json!({"bootstrap_token": tok})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        (
            v["sandbox_id"].as_str().unwrap(),
            v["boot_id"].as_str().unwrap()
        ),
        (sb, boot)
    );
    // FIX-094 (SEC-25): the claim is idempotent while the boot has never held a channel — a
    // claim whose response was lost is answered again with the same `(sandbox, boot)`.
    let (s, v) = r
        .call(
            Some(rep),
            "/v1/runner/channel/claim",
            Some(json!({"bootstrap_token": tok})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        (
            v["sandbox_id"].as_str().unwrap(),
            v["boot_id"].as_str().unwrap()
        ),
        (sb, boot),
        "the same (sandbox, boot) is returned"
    );
    let (s, _) = r
        .call(
            Some(rep),
            "/v1/runner/channel/claim",
            Some(json!({"bootstrap_token": "aup_nope"})),
        )
        .await;
    assert_eq!(s, 404);
    let (s, _) = r
        .call(
            Some(rep),
            "/v1/runner/channel/hold",
            Some(json!({"sandbox_id": sb, "boot_id": boot})),
        )
        .await;
    assert_eq!(s, 200);
    // Once a channel was held the token is spent, even after the channel is released.
    let (s, v) = r
        .call(
            Some(rep),
            "/v1/runner/channel/claim",
            Some(json!({"bootstrap_token": tok})),
        )
        .await;
    assert_eq!(s, 409);
    assert_eq!(v["error"]["code"], "bootstrap_spent");
    let (s, v) = r
        .call(
            Some(rep),
            "/v1/runner/channel/hold",
            Some(json!({"sandbox_id": sb, "boot_id": Uuid::now_v7()})),
        )
        .await;
    assert_eq!(s, 409);
    assert_eq!(v["error"]["code"], "fenced");
    let (s, _) = r
        .call(
            Some(rep),
            "/v1/runner/channel/release",
            Some(json!({"sandbox_id": sb, "boot_id": boot})),
        )
        .await;
    assert_eq!(s, 200);
    // Reconcile calls and placeholders.
    let (s, v) = r.call(Some(rep), "/v1/runner/sandboxes", None).await;
    assert_eq!(s, 200);
    assert_eq!(v["sandboxes"][0]["desired"], "running");
    let (s, v) = r
        .call(
            Some(rep),
            "/v1/runner/sandboxes/check",
            Some(json!({"sandbox_ids": [sb, Uuid::now_v7()]})),
        )
        .await;
    assert_eq!(s, 200);
    assert_eq!(v["known"].as_array().unwrap().len(), 1);
    // After the release the spent token still answers 409 (the boot did hold a channel).
    let (s, _) = r
        .call(
            Some(rep),
            "/v1/runner/channel/claim",
            Some(json!({"bootstrap_token": tok})),
        )
        .await;
    assert_eq!(s, 409, "a released channel does not unspend the token");
    let (s, v) = r
        .call(Some(rep), "/v1/runner/tool-calls", Some(json!({})))
        .await;
    // Implemented by BE-053 (see tests/tools.rs): an empty body is now a 4xx.
    assert_eq!(s, 400, "{v}");
}

/// FIX-094 (SEC-1): `sandboxes/check` answers only for the calling runner's own sandboxes — a
/// runner cannot learn (or keep alive) another runner's sandbox ids.
#[tokio::test]
async fn sandboxes_check_knows_only_the_callers_sandboxes() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    r.agent_with_turn("chk").await;
    let w = r.work(rep, 0).await;
    let sb: Uuid = first(&w, "sandbox.start")["sandbox_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    // The owner knows it (through the route)…
    let (s, v) = r
        .call(
            Some(rep),
            "/v1/runner/sandboxes/check",
            Some(json!({"sandbox_ids": [sb]})),
        )
        .await;
    assert_eq!(s, 200);
    assert_eq!(v["known"].as_array().unwrap().len(), 1);
    // …another runner does not.
    let mut conn = r.h.pool().acquire().await.unwrap();
    let other = aurora_db::repo::sandboxes::known_ids(&mut conn, Uuid::now_v7(), &[sb])
        .await
        .unwrap();
    assert!(
        other.is_empty(),
        "another runner's id is not known: {other:?}"
    );
    let own = aurora_db::repo::sandboxes::known_ids(&mut conn, r.runner_id, &[sb])
        .await
        .unwrap();
    assert_eq!(own, [sb]);
}

/// FIX-303: `existing` answers whether a sandbox row exists at all, so a runner removes a home only
/// once its agent is deleted. After a lost runner the sandbox is held by no runner (not `known`)
/// and still exists.
#[tokio::test]
async fn sandboxes_check_says_which_sandboxes_exist_whoever_holds_them() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent_with_turn("lost").await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let sb: Uuid = item["sandbox_id"].as_str().unwrap().parse().unwrap();
    let boot: Uuid = item["boot_id"].as_str().unwrap().parse().unwrap();
    let check = async || {
        let (s, v) = r
            .call(
                Some(rep),
                "/v1/runner/sandboxes/check",
                Some(json!({"sandbox_ids": [sb, Uuid::now_v7()]})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v
    };
    let v = check().await;
    assert_eq!((&v["known"], &v["existing"]), (&json!([sb]), &json!([sb])));

    let mut conn = r.h.pool().acquire().await.unwrap();
    aurora_db::repo::sandboxes::fail_attempt(
        &mut conn,
        sb,
        boot,
        "runner_unavailable",
        "gone",
        true,
    )
    .await
    .unwrap()
    .expect("the attempt ends");
    let v = check().await;
    assert_eq!((&v["known"], &v["existing"]), (&json!([]), &json!([sb])));

    sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(agent)
        .execute(r.h.pool())
        .await
        .unwrap();
    let v = check().await;
    assert_eq!((&v["known"], &v["existing"]), (&json!([]), &json!([])));
}

#[tokio::test]
async fn failed_start_backs_off() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent_with_turn("flaky").await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let (sb, boot) = (
        item["sandbox_id"].as_str().unwrap(),
        item["boot_id"].as_str().unwrap(),
    );
    assert_eq!(
        r.report(rep, Uuid::now_v7(), sb, boot, "failed").await["results"][0]["status"],
        "applied"
    );
    assert_eq!(r.sandbox_state(sb).await, "failed");
    // The start failure fails the queued turn (10 §Failure semantics); a new one wants a retry.
    let failed: i64 = sqlx::query_scalar("SELECT count(*) FROM turns WHERE status = 'failed'")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(failed, 1);
    r.turn(agent).await;
    assert!(
        r.work(rep, 0).await["items"].as_array().unwrap().is_empty(),
        "backoff holds"
    );
    sqlx::query("UPDATE sandboxes SET lifecycle_lease_until = now() - interval '1 second'")
        .execute(r.h.pool())
        .await
        .unwrap();
    first(&r.work(rep, 0).await, "sandbox.start");
}

/// (FIX-025, D-158) Regression for the owner's "Sandbox starting" forever: a start that takes
/// longer than the old 300 s lease (capacity wait + pod start) was re-claimed with a new boot, and
/// the runner's failure for the old boot was fenced and dropped. Now the lease outlives the
/// runner's own bound, `starting`/`held` progress renews it, the start is never re-claimed while
/// the runner reports progress, and the failure of the current attempt fails the turn with its
/// reason.
#[tokio::test]
async fn slow_start_is_never_reclaimed_and_its_failure_reaches_the_turn() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent_with_turn("slow").await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let (sb, boot) = (
        item["sandbox_id"].as_str().unwrap().to_owned(),
        item["boot_id"].as_str().unwrap().to_owned(),
    );
    // The runner's bound is strictly inside the lease.
    assert_eq!(item["start_timeout_secs"], 270);
    let lease_left: f64 = sqlx::query_scalar(
        "SELECT extract(epoch from lifecycle_lease_until - now())::float8 FROM sandboxes WHERE id = $1::uuid",
    )
    .bind(&sb)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert!(lease_left > 270.0 + 50.0, "lease {lease_left} s");

    let progress = |state: &str, phase: Option<&str>, msg: &str| {
        let mut rep_body = json!({"report_id": Uuid::now_v7(), "kind": "sandbox.status",
            "sandbox_id": sb, "boot_id": boot, "state": state, "message": msg});
        if let Some(p) = phase {
            rep_body["reason_code"] = json!(p);
        }
        json!({"reports": [rep_body]})
    };
    // Time passes beyond the old 300 s lease while the runner waits for capacity and the pod:
    // each time the lease is about to lapse, a progress report renews it.
    for (state, phase, msg) in [
        ("held", None, ""),
        (
            "starting",
            Some("scheduling"),
            "pod unschedulable: 0/3 nodes are available",
        ),
        ("starting", Some("creating"), "ContainerCreating"),
    ] {
        sqlx::query(
            "UPDATE sandboxes SET lifecycle_lease_until = now() + interval '1 second',
                 start_attempt_at = start_attempt_at - interval '200 seconds'
             WHERE id = $1::uuid",
        )
        .bind(&sb)
        .execute(r.h.pool())
        .await
        .unwrap();
        let (s, v) = r
            .call(
                Some(rep),
                "/v1/runner/reports",
                Some(progress(state, phase, msg)),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["results"][0]["status"], "applied", "{v}");
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        let w = r.work(rep, 0).await;
        assert!(
            !w["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["kind"] == "sandbox.start"),
            "a start the runner still works on is never re-claimed: {w}"
        );
        let (cur_boot, st, phase_now): (Option<Uuid>, String, Option<String>) =
            sqlx::query_as("SELECT boot_id, state, start_phase FROM sandboxes WHERE id = $1::uuid")
                .bind(&sb)
                .fetch_one(r.h.pool())
                .await
                .unwrap();
        assert_eq!(cur_boot.map(|b| b.to_string()), Some(boot.clone()));
        assert_eq!(st, "starting");
        assert_eq!(
            phase_now.as_deref(),
            Some(phase.unwrap_or("waiting_capacity"))
        );
    }
    // The current attempt's failure is applied (not fenced) and reaches the queued turn.
    let fail = json!({"reports": [{"report_id": Uuid::now_v7(), "kind": "sandbox.status",
        "sandbox_id": sb, "boot_id": boot, "state": "failed",
        "reason_code": "home_volume_unbound",
        "message": "the sandbox home volume `home-x` cannot be bound: FailedBinding: no storage class is set",
        "events": ["FailedBinding: no persistent volumes available for this claim and no storage class is set"]}]});
    let (s, v) = r.call(Some(rep), "/v1/runner/reports", Some(fail)).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["results"][0]["status"], "applied", "{v}");
    let (code, msg): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT error_code, error_message FROM turns WHERE agent_id = $1 AND role = 'turn'",
    )
    .bind(agent)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(code.as_deref(), Some("home_volume_unbound"));
    assert!(msg.unwrap().contains("no storage class is set"));
    let (fcode, fphase, events): (String, Option<String>, Value) = sqlx::query_as(
        "SELECT code, phase, events FROM sandbox_start_failures WHERE sandbox_id = $1::uuid",
    )
    .bind(&sb)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(fcode, "home_volume_unbound");
    assert_eq!(fphase.as_deref(), Some("creating"));
    assert_eq!(events.as_array().unwrap().len(), 1);
}

async fn post_reports(r: &Rig, rep: Uuid, reports: Value) -> Value {
    let (s, v) = r
        .call(
            Some(rep),
            "/v1/runner/reports",
            Some(json!({ "reports": reports })),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    v
}

async fn turn_error(r: &Rig, turn: Uuid) -> (String, Option<String>, Option<String>) {
    sqlx::query_as("SELECT status, error_code, error_message FROM turns WHERE id = $1")
        .bind(turn)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

async fn sweep(r: &Rig) -> aurora_api::domains::hosted::readiness::Swept {
    aurora_api::domains::hosted::readiness::sweep_once(&r.h.state)
        .await
        .unwrap()
}

/// (FIX-025, C-583) The pod runs but the supervisor never connects (egress to runner:4105 blocked,
/// e.g. Cilium): after `RUNNER_SUPERVISOR_HELLO` the turn fails with `supervisor_unreachable`,
/// the runner address and the NetworkPolicy hint; the sandbox is stopped and ends `failed` with the
/// backoff; the failure is recorded for admins.
#[tokio::test]
async fn supervisor_that_never_connects_fails_the_turn_as_supervisor_unreachable() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent("mute").await;
    let turn = r.turn(agent).await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let (sb, boot) = (
        item["sandbox_id"].as_str().unwrap().to_owned(),
        item["boot_id"].as_str().unwrap().to_owned(),
    );
    post_reports(&r, rep, json!([{"report_id": Uuid::now_v7(), "kind": "sandbox.status",
        "sandbox_id": sb, "boot_id": boot, "state": "running", "container_ref": "p1",
        "message": "waiting for the supervisor to connect to the runner at aurora-runner.aurora (10.0.0.9):4105"}]))
    .await;
    // Not yet overdue: nothing happens.
    assert_eq!(sweep(&r).await.unreachable, 0);
    sqlx::query(
        "UPDATE sandboxes SET running_at = now() - interval '61 seconds' WHERE id = $1::uuid",
    )
    .bind(&sb)
    .execute(r.h.pool())
    .await
    .unwrap();
    assert_eq!(sweep(&r).await.unreachable, 1);
    let (status, code, msg) = turn_error(&r, turn).await;
    assert_eq!(status, "failed");
    assert_eq!(code.as_deref(), Some("supervisor_unreachable"));
    let msg = msg.unwrap();
    // (FIX-093) The turn text (member-facing) carries no address; the admin record does.
    assert!(
        !msg.contains("10.0.0.9") && !msg.contains("aurora-runner.aurora"),
        "{msg}"
    );
    assert!(msg.contains("networkPolicy.cilium.enabled"), "{msg}");
    let admin_msg: String = sqlx::query_scalar(
        "SELECT message FROM sandbox_start_failures WHERE sandbox_id = $1::uuid
           AND code = 'supervisor_unreachable'",
    )
    .bind(&sb)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert!(
        admin_msg.contains("aurora-runner.aurora (10.0.0.9):4105"),
        "{admin_msg}"
    );
    // The chat shows it as an error event.
    let ev: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM transcript_events WHERE turn_id = $1 AND type = 'error'
           AND payload->>'code' = 'supervisor_unreachable'",
    )
    .bind(turn)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(ev, 1);
    assert_eq!(r.sandbox_state(&sb).await, "stopping");
    // The runner is told to stop it; the stop lands in `failed` with the backoff.
    let w = r.work(rep, 0).await;
    let stop = first(&w, "sandbox.stop");
    assert_eq!(stop["reason"], "failure");
    post_reports(
        &r,
        rep,
        json!([{"report_id": Uuid::now_v7(), "kind": "sandbox.status",
        "sandbox_id": sb, "boot_id": boot, "state": "stopped"}]),
    )
    .await;
    let (state, code, backoff): (String, Option<String>, bool) = sqlx::query_as(
        "SELECT state, failure_code, lifecycle_lease_until > now() FROM sandboxes WHERE id = $1::uuid",
    )
    .bind(&sb)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(
        (state.as_str(), code.as_deref(), backoff),
        ("failed", Some("supervisor_unreachable"), true)
    );
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sandbox_start_failures WHERE sandbox_id = $1::uuid AND code = 'supervisor_unreachable'",
    )
    .bind(&sb)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(n, 1);
}

/// (FIX-025, C-582) No runner connected: the readiness deadline fails the turn with
/// `runner_unavailable` (the arms never run without a poll); a turn not yet due is untouched, and
/// the failed turn's joining follow-up is promoted (kept), not lost.
#[tokio::test]
async fn readiness_deadline_without_a_runner_is_runner_unavailable_and_keeps_followups() {
    let r = rig().await;
    let agent = r.agent("lonely").await;
    let turn = r.turn(agent).await;
    let conv: Uuid = sqlx::query_scalar("SELECT conversation_id FROM turns WHERE id = $1")
        .bind(turn)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let fu = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO turns (id, conversation_id, agent_id, role, status, parent_turn_id, door, speaker_kind, speaker_label, text)
         VALUES ($1,$2,$3,'followup','joining',$4,'{}','system','s','and also')",
    )
    .bind(fu)
    .bind(conv)
    .bind(agent)
    .bind(turn)
    .execute(r.h.pool())
    .await
    .unwrap();
    assert_eq!(sweep(&r).await.turns_failed, 0, "not yet due");
    sqlx::query("UPDATE turns SET created_at = now() - interval '301 seconds' WHERE id = $1")
        .bind(turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(sweep(&r).await.turns_failed, 1);
    let (status, code, msg) = turn_error(&r, turn).await;
    assert_eq!(
        (status.as_str(), code.as_deref()),
        ("failed", Some("runner_unavailable"))
    );
    assert!(msg.unwrap().contains("No runner is connected"));
    let promoted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM turns WHERE conversation_id = $1 AND role = 'turn' AND status = 'queued' AND text = 'and also'",
    )
    .bind(conv)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(promoted, 1, "the follow-up stays queued as the next turn");
    // Idempotent: a second sweep does nothing more.
    assert_eq!(sweep(&r).await, Default::default());
}

/// (FIX-025, C-582) A start still in flight at the deadline is given up with its last phase,
/// stopped, and its other queued turns fail with the same reason.
#[tokio::test]
async fn start_in_flight_at_the_deadline_is_given_up_with_its_last_phase() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent("pulling").await;
    let t1 = r.turn(agent).await;
    let t2 = r.turn(agent).await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let (sb, boot) = (
        item["sandbox_id"].as_str().unwrap().to_owned(),
        item["boot_id"].as_str().unwrap().to_owned(),
    );
    post_reports(
        &r,
        rep,
        json!([{"report_id": Uuid::now_v7(), "kind": "sandbox.status",
        "sandbox_id": sb, "boot_id": boot, "state": "starting", "reason_code": "creating",
        "message": "ContainerCreating"}]),
    )
    .await;
    sqlx::query("UPDATE turns SET created_at = now() - interval '301 seconds' WHERE id = $1")
        .bind(t1)
        .execute(r.h.pool())
        .await
        .unwrap();
    sweep(&r).await;
    for t in [t1, t2] {
        let (status, code, msg) = turn_error(&r, t).await;
        assert_eq!(
            (status.as_str(), code.as_deref()),
            ("failed", Some("sandbox_start_failed"))
        );
        assert!(
            msg.unwrap()
                .contains("last phase: creating: ContainerCreating")
        );
    }
    assert_eq!(r.sandbox_state(&sb).await, "stopping");
    // A late `running` from the runner for that boot is fenced; the stop goes out.
    let v = post_reports(
        &r,
        rep,
        json!([{"report_id": Uuid::now_v7(), "kind": "sandbox.status",
        "sandbox_id": sb, "boot_id": boot, "state": "running", "container_ref": "p1"}]),
    )
    .await;
    assert_eq!(v["results"][0]["status"], "fenced");
    first(&r.work(rep, 0).await, "sandbox.stop");
}

/// (FIX-025, coordinator) An upgraded deployment with a sandbox already stuck after many failed
/// starts (start_failures above the threshold, `last_engaged_at` never written): automatic retries
/// stay stopped, an overdue turn says so and until when, and the next message starts it again
/// without any manual database edit.
#[tokio::test]
async fn sandbox_stuck_after_many_failures_recovers_on_the_next_message() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent("daneel").await;
    r.turn(agent).await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let (sb, boot) = (
        item["sandbox_id"].as_str().unwrap().to_owned(),
        item["boot_id"].as_str().unwrap().to_owned(),
    );
    post_reports(
        &r,
        rep,
        json!([{"report_id": Uuid::now_v7(), "kind": "sandbox.status",
        "sandbox_id": sb, "boot_id": boot, "state": "failed", "reason_code": "at_capacity",
        "message": "wake capacity wait expired"}]),
    )
    .await;
    // The state the owner's Daneel is in: many failures, backoff long over, never engaged.
    sqlx::query(
        "UPDATE sandboxes SET start_failures = 6, last_engaged_at = NULL,
             lifecycle_lease_until = now() - interval '1 hour', updated_at = now() - interval '2 hours'
         WHERE id = $1::uuid",
    )
    .bind(&sb)
    .execute(r.h.pool())
    .await
    .unwrap();
    // A turn queued before the last failure (as on the cluster) does not restart it automatically…
    let old = r.turn(agent).await;
    sqlx::query("UPDATE turns SET created_at = now() - interval '3 hours' WHERE id = $1")
        .bind(old)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert!(
        !r.work(rep, 0).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "sandbox.start"),
        "automatic retries stay stopped"
    );
    // …and the deadline explains it instead of waiting forever.
    sweep(&r).await;
    let (status, code, msg) = turn_error(&r, old).await;
    assert_eq!(
        (status.as_str(), code.as_deref()),
        ("failed", Some("at_capacity"))
    );
    assert!(
        msg.unwrap()
            .contains("Automatic retries stopped after 6 failed starts")
    );
    // The next message starts it again.
    r.turn(agent).await;
    let w = r.work(rep, 0).await;
    let again = first(&w, "sandbox.start");
    assert_eq!(again["sandbox_id"].as_str().unwrap(), sb);
    assert_ne!(again["boot_id"].as_str().unwrap(), boot);
}

/// (FIX-025, C-582) An overdue turn during the failure backoff names the backoff and its end.
#[tokio::test]
async fn overdue_turn_in_backoff_says_until_when() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent("backoff").await;
    r.turn(agent).await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let (sb, boot) = (
        item["sandbox_id"].as_str().unwrap().to_owned(),
        item["boot_id"].as_str().unwrap().to_owned(),
    );
    post_reports(
        &r,
        rep,
        json!([{"report_id": Uuid::now_v7(), "kind": "sandbox.status",
        "sandbox_id": sb, "boot_id": boot, "state": "failed", "reason_code": "image_unavailable",
        "message": "image unavailable: `reg/x:1`: ErrImagePull"}]),
    )
    .await;
    let t = r.turn(agent).await;
    sqlx::query("UPDATE turns SET created_at = now() - interval '301 seconds' WHERE id = $1")
        .bind(t)
        .execute(r.h.pool())
        .await
        .unwrap();
    sweep(&r).await;
    let (status, code, msg) = turn_error(&r, t).await;
    assert_eq!(
        (status.as_str(), code.as_deref()),
        ("failed", Some("image_unavailable"))
    );
    let msg = msg.unwrap();
    assert!(
        msg.contains("ErrImagePull") && msg.contains("next start attempt is allowed after"),
        "{msg}"
    );
}

/// (FIX-025) Without progress (the runner is gone), an expired lease is still re-driven.
#[tokio::test]
async fn silent_start_lease_still_expires_and_is_redriven() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    r.agent_with_turn("gone").await;
    let w = r.work(rep, 0).await;
    let boot = first(&w, "sandbox.start")["boot_id"]
        .as_str()
        .unwrap()
        .to_owned();
    sqlx::query("UPDATE sandboxes SET lifecycle_lease_until = now() - interval '1 second'")
        .execute(r.h.pool())
        .await
        .unwrap();
    let w = r.work(rep, 0).await;
    assert_ne!(
        first(&w, "sandbox.start")["boot_id"].as_str().unwrap(),
        boot
    );
}

#[tokio::test]
async fn replayed_reports_through_a_second_app_state_have_no_double_effects() {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let r = rig().await;
    // A second API replica: fresh in-memory state, same database.
    let state2 = aurora_api::app::AppState::new(r.h.pool().clone(), config(|_| {}));
    let app2 = test_router(state2);
    let post2 = |replica: Uuid, body: Value| {
        let app2 = app2.clone();
        let tok = r.tok.clone();
        async move {
            let req = http::Request::builder()
                .method(Method::POST)
                .uri("/v1/runner/reports")
                .header("authorization", bearer(&tok))
                .header("x-aurora-replica", replica.to_string())
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let res = app2.oneshot(req).await.unwrap();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };
    let rep = r.register("runner-a", 4).await;
    r.agent_with_turn("replay").await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let (sb, boot) = (
        item["sandbox_id"].as_str().unwrap(),
        item["boot_id"].as_str().unwrap(),
    );
    let body = |rid: Uuid, state: &str| {
        json!({"reports": [{"report_id": rid, "kind": "sandbox.status", "sandbox_id": sb,
            "boot_id": boot, "state": state, "container_ref": "c1"}]})
    };
    let (run_id, stop_id) = (Uuid::now_v7(), Uuid::now_v7());
    assert_eq!(
        r.report(rep, run_id, sb, boot, "running").await["results"][0]["status"],
        "applied"
    );
    let v = post2(rep, body(run_id, "running")).await;
    assert_eq!(v["results"][0]["status"], "duplicate");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM runtime_intervals")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(r.sandbox_state(sb).await, "running");

    sqlx::query("UPDATE sandboxes SET stop_reason = 'idle', state = 'stopping'")
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(
        r.report(rep, stop_id, sb, boot, "stopped").await["results"][0]["status"],
        "applied"
    );
    let revoked_at = || async {
        sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
            "SELECT revoked_at FROM gateway_credentials WHERE kind = 'boot'",
        )
        .fetch_one(r.h.pool())
        .await
        .unwrap()
    };
    let (t1, ended1): (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>) = (
        revoked_at().await,
        sqlx::query_scalar("SELECT ended_at FROM runtime_intervals")
            .fetch_one(r.h.pool())
            .await
            .unwrap(),
    );
    let v = post2(rep, body(stop_id, "stopped")).await;
    assert_eq!(v["results"][0]["status"], "duplicate");
    // Replaying the older `running` report after the stop must not resurrect anything.
    let v = post2(rep, body(run_id, "running")).await;
    assert_eq!(v["results"][0]["status"], "fenced");
    assert_eq!(r.sandbox_state(sb).await, "stopped");
    assert_eq!(revoked_at().await, t1);
    let ended2: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT ended_at FROM runtime_intervals")
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(ended1, ended2);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM runtime_intervals")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

/// Two idle running sandboxes, then a third agent's start: eviction happens iff the idle count
/// exceeds the runner's registered ceiling (default `max(1, max_sandboxes - 1)`).
async fn evicts(ceiling: Option<u32>) -> bool {
    let r = rig().await;
    let rep = r.register_with("runner-a", caps_with(4, ceiling)).await;
    for h in ["idle-a", "idle-b"] {
        let agent = r.agent_with_turn(h).await;
        let w = r.work(rep, 0).await;
        let item = first(&w, "sandbox.start");
        let (sb, boot) = (
            item["sandbox_id"].as_str().unwrap(),
            item["boot_id"].as_str().unwrap(),
        );
        r.report(rep, Uuid::now_v7(), sb, boot, "running").await;
        sqlx::query("UPDATE turns SET status = 'done' WHERE agent_id = $1")
            .bind(agent)
            .execute(r.h.pool())
            .await
            .unwrap();
    }
    r.agent_with_turn("waiting").await;
    let w = r.work(rep, 0).await;
    w["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["kind"] == "sandbox.stop" && i["reason"] == "evict")
}

#[tokio::test]
async fn eviction_uses_the_runners_registered_ceiling() {
    assert!(evicts(Some(1)).await, "2 idle > ceiling 1 must evict");
    assert!(!evicts(None).await, "default ceiling is not exceeded");
}

impl Rig {
    /// Start `agent`'s sandbox and report it running; returns (sandbox, boot).
    async fn boot_running(&self, rep: Uuid) -> (String, String) {
        let w = self.work(rep, 0).await;
        let item = first(&w, "sandbox.start");
        let (sb, boot) = (
            item["sandbox_id"].as_str().unwrap().to_owned(),
            item["boot_id"].as_str().unwrap().to_owned(),
        );
        self.report(rep, Uuid::now_v7(), &sb, &boot, "running")
            .await;
        (sb, boot)
    }

    async fn finish_turns(&self, agent: Uuid) {
        sqlx::query("UPDATE turns SET status = 'done' WHERE agent_id = $1")
            .bind(agent)
            .execute(self.h.pool())
            .await
            .unwrap();
    }

    async fn process(&self, agent: Uuid, sb: &str, boot: &str, busy: bool) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO processes (id, agent_id, sandbox_id, boot_id, name, command, status, busy, started_at)
             VALUES ($1,$2,$3::uuid,$4::uuid,'dev','sleep 1000','running',$5,now())",
        )
        .bind(id)
        .bind(agent)
        .bind(sb)
        .bind(boot)
        .bind(busy)
        .execute(self.h.pool())
        .await
        .unwrap();
        id
    }

    async fn age(&self, sb: &str, hours: i32) {
        sqlx::query(
            "UPDATE sandboxes SET last_engaged_at = now() - make_interval(hours => $2),
                 last_active_at = now() - make_interval(hours => $2) WHERE id = $1::uuid",
        )
        .bind(sb)
        .bind(hours)
        .execute(self.h.pool())
        .await
        .unwrap();
    }
}

/// TEST-014 (arm 2): a busy process holds the box awake past `IDLE_STOP`, only until
/// `BACKGROUND_CAP`, then the stop reason is `cap`.
#[tokio::test]
async fn background_process_holds_awake_until_the_cap() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent_with_turn("bg").await;
    let (sb, boot) = r.boot_running(rep).await;
    r.finish_turns(agent).await;
    r.process(agent, &sb, &boot, true).await;
    // Idle (3 h > 30 min) but background-busy: stays awake.
    r.age(&sb, 3).await;
    assert!(r.work(rep, 0).await["items"].as_array().unwrap().is_empty());
    assert_eq!(r.sandbox_state(&sb).await, "running");
    // Beyond the 12 h cap: stopped with reason `cap`.
    r.age(&sb, 13).await;
    let w = r.work(rep, 0).await;
    let stop = first(&w, "sandbox.stop");
    assert_eq!(
        (stop["reason"].as_str(), stop["boot_id"].as_str()),
        (Some("cap"), Some(boot.as_str()))
    );
}

/// P4-011B-2 (D-264(e), `07 §Sandbox lifecycle`): a pending **parked** approval is not a
/// keep-awake reason, so the sandbox stops after `IDLE_STOP`; approving writes a system follow-up
/// whose queued turn starts a **new boot**, and the conversation still carries the harness
/// session reference the new boot restores (nothing of the old boot is needed).
#[tokio::test]
async fn a_parked_approval_does_not_keep_the_sandbox_awake_and_the_resume_turn_boots_a_new_one() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent_with_turn("parked").await;
    let (sb, boot) = r.boot_running(rep).await;
    let conv: Uuid = sqlx::query_scalar("SELECT conversation_id FROM turns WHERE agent_id = $1")
        .bind(agent)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE conversations SET harness_session_ref = 'sess-1' WHERE id = $1")
        .bind(conv)
        .execute(r.h.pool())
        .await
        .unwrap();
    r.finish_turns(agent).await;
    // The agent was refused `approval_parked` and ended its turn: a pending parked approval.
    let gw = Uuid::now_v7();
    sqlx::query("INSERT INTO gateway_instances (id, hostname, version, started_at, last_seen_at) VALUES ($1,'h','0',now(),now())")
        .bind(gw)
        .execute(r.h.pool())
        .await
        .unwrap();
    let approval = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO approvals (id, org_id, workspace_id, agent_id, conversation_id, \
            gateway_instance_id, method, host, path, summary, status, deadline, parked, \
            fp_salt, fingerprint) \
         VALUES ($1,$2,$3,$4,$5,$6,'POST','api.example.com','/items', \
            jsonb_build_object('title','Deploy','fields','[]'::jsonb,'source','generic'), \
            'pending', now() + interval '1 day', true, '\\x0102'::bytea, '\\x0304'::bytea)",
    )
    .bind(approval)
    .bind(r.org)
    .bind(r.ws)
    .bind(agent)
    .bind(conv)
    .bind(gw)
    .execute(r.h.pool())
    .await
    .unwrap();
    // Idle past IDLE_STOP with the parked approval pending: the box stops, reason `idle`.
    r.age(&sb, 1).await;
    let w = r.work(rep, 0).await;
    let stop = first(&w, "sandbox.stop");
    assert_eq!(
        (stop["reason"].as_str(), stop["boot_id"].as_str()),
        (Some("idle"), Some(boot.as_str())),
        "a parked approval is not a keep-awake reason: {w}"
    );
    r.report(rep, Uuid::now_v7(), &sb, &boot, "stopped").await;
    assert_eq!(r.sandbox_state(&sb).await, "stopped");
    // An approver decides: the follow-up is a queued system turn that needs a box.
    let approver = r.h.user("ap@x.io", false).await;
    r.h.member(r.org, approver, "member", "active").await;
    r.h.bind_ws(r.ws, approver, "approver").await;
    let (_, t) = r.h.good_session(approver).await;
    let (s, _, v) =
        r.h.send(
            Method::POST,
            &format!("/v1/approvals/{approval}/decision"),
            &[("cookie", &cookie(&t)), ("origin", ORIGIN)],
            Some(json!({"decision": "approve"})),
        )
        .await;
    assert_eq!(s.as_u16(), 200, "{v}");
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM turns WHERE conversation_id = $1 AND speaker_kind = 'system' \
         AND status = 'queued'",
    )
    .bind(conv)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(queued, 1);
    let w = r.work(rep, 0).await;
    let start = first(&w, "sandbox.start");
    assert_ne!(
        start["boot_id"].as_str(),
        Some(boot.as_str()),
        "a new boot, not the old one: {w}"
    );
    let session: Option<String> =
        sqlx::query_scalar("SELECT harness_session_ref FROM conversations WHERE id = $1")
            .bind(conv)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(
        session.as_deref(),
        Some("sess-1"),
        "the session is restored"
    );
}

/// TEST-014 (arm 2): with a start waiting and held-awake boxes over the ceiling, the
/// longest-idle one is evicted.
#[tokio::test]
async fn eviction_stops_the_longest_idle_when_a_start_is_waiting() {
    let r = rig().await;
    let rep = r.register("runner-a", 2).await;
    let work2 = || async {
        let (s, v) = r
            .call(
                Some(rep),
                "/v1/runner/work",
                Some(json!({"wait_secs": 0, "capacity": {"running": 2, "max": 2}})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v
    };
    let a1 = r.agent_with_turn("e1").await;
    let a2 = r.agent_with_turn("e2").await;
    let w = r.work(rep, 0).await;
    let starts: Vec<&Value> = w["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "sandbox.start")
        .collect();
    assert_eq!(starts.len(), 2, "{w}");
    let mut ids = Vec::new();
    for it in starts {
        let (sb, boot) = (
            it["sandbox_id"].as_str().unwrap(),
            it["boot_id"].as_str().unwrap(),
        );
        r.report(rep, Uuid::now_v7(), sb, boot, "running").await;
        ids.push(sb.to_owned());
    }
    let (s1, s2) = (ids[0].clone(), ids[1].clone());
    r.finish_turns(a1).await;
    r.finish_turns(a2).await;
    // Both are idle but younger than IDLE_STOP; s1 has been idle longer. Nothing is waiting yet.
    // (The idle clock is the later of the engagement and the boot's `running`: both move.)
    sqlx::query(
        "UPDATE sandboxes SET last_engaged_at = now() - interval '10 minutes',
             last_active_at = now() - interval '10 minutes' WHERE id = $1::uuid",
    )
    .bind(&s1)
    .execute(r.h.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE sandboxes SET last_engaged_at = now() - interval '1 minute',
             last_active_at = now() - interval '1 minute' WHERE id = $1::uuid",
    )
    .bind(&s2)
    .execute(r.h.pool())
    .await
    .unwrap();
    assert!(work2().await["items"].as_array().unwrap().is_empty());
    // A third agent needs a box: the longest-idle one is evicted.
    r.agent_with_turn("e3").await;
    let w = work2().await;
    let stop = first(&w, "sandbox.stop");
    assert_eq!(stop["reason"], "evict");
    assert_eq!(stop["sandbox_id"], s1.as_str());
    assert_eq!(r.sandbox_state(&s2).await, "running");
}

/// TEST-014 (arm 10/11): on boot end, running processes become `parked` (platform stop) or
/// `lost` (container died) and their armed watches convert likewise with a notice.
#[tokio::test]
async fn boot_end_parks_or_loses_processes_and_converts_watches() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    for (kind, state, expect) in [("park", "stopped", "parked"), ("die", "failed", "lost")] {
        let agent = r.agent_with_turn(kind).await;
        let (sb, boot) = r.boot_running(rep).await;
        let conv: Uuid =
            sqlx::query_scalar("SELECT conversation_id FROM turns WHERE agent_id = $1")
                .bind(agent)
                .fetch_one(r.h.pool())
                .await
                .unwrap();
        let p = r.process(agent, &sb, &boot, false).await;
        let w = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO watches (id, process_id, agent_id, conversation_id, kind, status, expires_at)
             VALUES ($1,$2,$3,$4,'exit','armed', now() + interval '1 hour')",
        )
        .bind(w)
        .bind(p)
        .bind(agent)
        .bind(conv)
        .execute(r.h.pool())
        .await
        .unwrap();
        if state == "stopped" {
            sqlx::query(
                "UPDATE sandboxes SET state = 'stopping', stop_reason = 'idle' WHERE id = $1::uuid",
            )
            .bind(&sb)
            .execute(r.h.pool())
            .await
            .unwrap();
        }
        let v = r.report(rep, Uuid::now_v7(), &sb, &boot, state).await;
        assert_eq!(v["results"][0]["status"], "applied", "{v}");
        let ps: String = sqlx::query_scalar("SELECT status FROM processes WHERE id = $1")
            .bind(p)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
        let ws: String = sqlx::query_scalar("SELECT status FROM watches WHERE id = $1")
            .bind(w)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
        assert_eq!((ps.as_str(), ws.as_str()), (expect, expect));
        let notice: serde_json::Value = sqlx::query_scalar(
            "SELECT payload FROM transcript_events WHERE conversation_id = $1 AND type = 'notice'",
        )
        .bind(conv)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
        assert_eq!(notice["code"], format!("watch_{expect}"));
        // A duplicate stop report does not notify twice.
        r.report(rep, Uuid::now_v7(), &sb, &boot, state).await;
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM transcript_events WHERE conversation_id = $1 AND type = 'notice'",
        )
        .bind(conv)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
        assert_eq!(n, 1);
    }
}

// ---- P1-003 (RFE-003, SEC-41): the browser capability of a boot ----

fn caps_with_image(declared: &[&str]) -> Value {
    let mut v = caps_base(4);
    v["image_capabilities"] = json!(declared);
    v
}

/// Boot document capabilities and the capabilities of the minted `aub_` credential.
async fn start_caps(
    r: &Rig,
    rep_host: &str,
    declared: Option<&[&str]>,
    handle: &str,
) -> (Value, Vec<String>) {
    let rep = match declared {
        Some(d) => r.register_with(rep_host, caps_with_image(d)).await,
        None => r.register(rep_host, 4).await,
    };
    r.agent_with_turn(handle).await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    let doc = boot_doc(item);
    let tok = doc["gateway"]["boot_token"].as_str().unwrap();
    let db: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(capabilities) FROM gateway_credentials WHERE token_hash = $1",
    )
    .bind(&token::hash(tok)[..])
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    (doc["capabilities"].clone(), db)
}

/// FIX-092 (STRM-12, C-623): `terminal` rides the boot document only when the operator enabled
/// it **and** the runner advertised it — a runner that did not could not serve the `pty.*`
/// frames the boot would promise.
#[tokio::test]
async fn boot_terminal_capability_needs_the_runner_to_advertise_it() {
    let r = rig_cfg(|c| c.terminal.enabled = true).await;
    // runner-a registers without `terminal`.
    let (doc, db) = start_caps(&r, "runner-a", Some(&[]), "daneel").await;
    assert_eq!(
        doc,
        json!([]),
        "no terminal without the runner's advertisement"
    );
    assert!(db.is_empty(), "{db:?}");
}

/// The other half: the same instance with a runner that advertised `terminal` gets it.
#[tokio::test]
async fn boot_terminal_capability_is_present_when_both_sides_agree() {
    let r = rig_cfg(|c| c.terminal.enabled = true).await;
    let mut caps = caps_with_image(&[]);
    caps["terminal"] = json!(true);
    let rep = r.register_with("runner-a", caps).await;
    r.agent_with_turn("daneel").await;
    let w = r.work(rep, 0).await;
    let doc = boot_doc(first(&w, "sandbox.start"));
    assert_eq!(doc["capabilities"], json!(["terminal"]));
}

#[tokio::test]
async fn image_label_sets_boot_capability_and_credential_capability() {
    let r = rig().await;
    let (doc, db) = start_caps(&r, "runner-a", Some(&["browser"]), "daneel").await;
    assert_eq!(doc, json!(["browser"]));
    assert_eq!(db, ["browser"]);
}

#[tokio::test]
async fn image_without_the_label_gets_no_capability_fail_closed() {
    let r = rig().await;
    let (doc, db) = start_caps(&r, "runner-a", None, "daneel").await;
    assert_eq!(doc, json!([]));
    assert!(db.is_empty());
    let r = rig().await;
    let (doc, db) = start_caps(&r, "runner-a", Some(&["unknown"]), "daneel").await;
    assert_eq!(doc, json!([]), "unknown capabilities are ignored");
    assert!(db.is_empty());
}

#[tokio::test]
async fn disabled_posture_removes_the_capability() {
    // workspace posture
    let r = rig().await;
    sqlx::query(
        "INSERT INTO policy_generations (id, org_id, workspace_id, number, status, open_lane_posture)
         VALUES ($1,$2,$3,1,'published','disabled')",
    )
    .bind(Uuid::now_v7())
    .bind(r.org)
    .bind(r.ws)
    .execute(r.h.pool())
    .await
    .unwrap();
    let (doc, db) = start_caps(&r, "runner-a", Some(&["browser"]), "daneel").await;
    assert_eq!((doc, db.len()), (json!([]), 0));
    // org posture
    let r = rig().await;
    sqlx::query("UPDATE organizations SET governance = $2 WHERE id = $1")
        .bind(r.org)
        .bind(json!({"egress": {"open_lane": "disabled"}}))
        .execute(r.h.pool())
        .await
        .unwrap();
    let (doc, db) = start_caps(&r, "runner-a", Some(&["browser"]), "daneel").await;
    assert_eq!((doc, db.len()), (json!([]), 0));
    // allowlist_only keeps the capability (the gateway enforces the list)
    let r = rig().await;
    sqlx::query("UPDATE organizations SET governance = $2 WHERE id = $1")
        .bind(r.org)
        .bind(json!({"egress": {"open_lane": "allowlist_only"}}))
        .execute(r.h.pool())
        .await
        .unwrap();
    let (doc, _) = start_caps(&r, "runner-a", Some(&["browser"]), "daneel").await;
    assert_eq!(doc, json!(["browser"]));
}

/// (FIX-058) Claims a start for `agent` and returns `(sandbox, boot, turn)`.
async fn claimed_start(r: &Rig, rep: Uuid, agent: Uuid) -> (Uuid, Uuid, Uuid) {
    let turn = r.turn(agent).await;
    let w = r.work(rep, 0).await;
    let item = first(&w, "sandbox.start");
    (
        item["sandbox_id"].as_str().unwrap().parse().unwrap(),
        item["boot_id"].as_str().unwrap().parse().unwrap(),
        turn,
    )
}

/// (FIX-058) The runner holding the attempt is gone: the give-up keeps `runner_unavailable`
/// (not rewritten to `agent_start_failed`) and the sandbox ends `failed` with the backoff, in
/// the same sweep — never `stopping` (nothing would send the stop), whether the attempt was
/// `starting` or already `stopping`.
#[tokio::test]
async fn give_up_on_a_dead_runner_keeps_runner_unavailable_and_ends_failed() {
    for state in ["starting", "stopping"] {
        let r = rig().await;
        let rep = r.register("runner-a", 4).await;
        let agent = r.agent("orphan").await;
        let (sb, _boot, turn) = claimed_start(&r, rep, agent).await;
        // Another replica keeps the platform "up" is not needed: every replica is silent.
        sqlx::query("UPDATE runner_replicas SET last_seen_at = now() - interval '1 hour'")
            .execute(r.h.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE sandboxes SET state = $2 WHERE id = $1")
            .bind(sb)
            .bind(state)
            .execute(r.h.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE turns SET created_at = now() - interval '301 seconds' WHERE id = $1")
            .bind(turn)
            .execute(r.h.pool())
            .await
            .unwrap();
        assert_eq!(sweep(&r).await.turns_failed, 1, "{state}");
        let (status, code, msg) = turn_error(&r, turn).await;
        assert_eq!(
            (status.as_str(), code.as_deref()),
            ("failed", Some("runner_unavailable")),
            "{state}"
        );
        assert!(msg.unwrap().contains("No runner is connected"), "{state}");
        let (st, failures, lease_live, code): (String, i32, bool, Option<String>) = sqlx::query_as(
            "SELECT state, start_failures, coalesce(lifecycle_lease_until > now(), false),
                        failure_code FROM sandboxes WHERE id = $1",
        )
        .bind(sb)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
        assert_eq!(st, "failed", "{state}: not wedged in stopping");
        assert_eq!(
            (failures, lease_live),
            (1, true),
            "{state}: backoff applies"
        );
        assert_eq!(code.as_deref(), Some("runner_unavailable"), "{state}");
    }
}

/// (FIX-071) A sandbox selected as hello-overdue whose supervisor connects before the update —
/// but which is not yet fully ready (no channel/harness/home) — is not given up as
/// `supervisor_unreachable`; while still unconnected it is.
#[tokio::test]
async fn hello_overdue_give_up_is_fenced_on_still_unconnected() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent("half-ready").await;
    let (sb, boot, _turn) = claimed_start(&r, rep, agent).await;
    sqlx::query(
        "UPDATE sandboxes SET state = 'running', running_at = now() - interval '1 hour',
             bootstrap_used_at = NULL WHERE id = $1",
    )
    .bind(sb)
    .execute(r.h.pool())
    .await
    .unwrap();
    let mut conn = r.h.pool().acquire().await.unwrap();
    let overdue = aurora_db::repo::sandboxes::hello_overdue(&mut conn, 60.0, 10)
        .await
        .unwrap();
    assert!(
        overdue.iter().any(|(s, b, _)| (*s, *b) == (sb, boot)),
        "selected"
    );
    // The supervisor connects (hello) but the sandbox is not ready: no channel, harness, home.
    sqlx::query("UPDATE sandboxes SET bootstrap_used_at = now() WHERE id = $1")
        .bind(sb)
        .execute(r.h.pool())
        .await
        .unwrap();
    let ran = aurora_db::repo::sandboxes::fail_attempt_unconnected(
        &mut conn,
        sb,
        boot,
        "supervisor_unreachable",
        "x",
    )
    .await
    .unwrap();
    assert!(ran.is_none(), "a connected supervisor is not given up on");
    let (st, failures): (String, i32) =
        sqlx::query_as("SELECT state, start_failures FROM sandboxes WHERE id = $1")
            .bind(sb)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!((st.as_str(), failures), ("running", 0));
    // Still unconnected: given up.
    sqlx::query("UPDATE sandboxes SET bootstrap_used_at = NULL WHERE id = $1")
        .bind(sb)
        .execute(r.h.pool())
        .await
        .unwrap();
    let ran = aurora_db::repo::sandboxes::fail_attempt_unconnected(
        &mut conn,
        sb,
        boot,
        "supervisor_unreachable",
        "x",
    )
    .await
    .unwrap();
    assert!(ran.is_some());
}

/// (FIX-071) The hello-overdue give-up goes through `fail_attempt`: a sandbox selected as
/// hello-overdue whose supervisor then connected and became ready before the update is not
/// failed, and is no longer selected on the next pass.
#[tokio::test]
async fn hello_overdue_selection_that_became_ready_is_not_failed() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent("late-hello").await;
    let (sb, boot, _turn) = claimed_start(&r, rep, agent).await;
    sqlx::query(
        "UPDATE sandboxes SET state = 'running', running_at = now() - interval '1 hour',
             bootstrap_used_at = NULL WHERE id = $1",
    )
    .bind(sb)
    .execute(r.h.pool())
    .await
    .unwrap();
    let mut conn = r.h.pool().acquire().await.unwrap();
    let overdue = aurora_db::repo::sandboxes::hello_overdue(&mut conn, 60.0, 10)
        .await
        .unwrap();
    assert!(
        overdue.iter().any(|(s, b, _)| (*s, *b) == (sb, boot)),
        "selected"
    );
    // Between the selection and the update the supervisor connects and the sandbox is ready.
    sqlx::query(
        "UPDATE sandboxes SET bootstrap_used_at = now(), channel_replica_id = $2,
             resource_profile = '{\"harness\": {}}', home_applied_generation = 1000000
         WHERE id = $1",
    )
    .bind(sb)
    .bind(rep)
    .execute(r.h.pool())
    .await
    .unwrap();
    let ran = aurora_db::repo::sandboxes::fail_attempt(
        &mut conn,
        sb,
        boot,
        "supervisor_unreachable",
        "x",
        false,
    )
    .await
    .unwrap();
    assert!(ran.is_none(), "a sandbox that became ready is not failed");
    let (st, failures): (String, i32) =
        sqlx::query_as("SELECT state, start_failures FROM sandboxes WHERE id = $1")
            .bind(sb)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!((st.as_str(), failures), ("running", 0));
    let overdue = aurora_db::repo::sandboxes::hello_overdue(&mut conn, 60.0, 10)
        .await
        .unwrap();
    assert!(
        overdue.iter().all(|(s, _, _)| *s != sb),
        "no longer selected"
    );
}

/// (FIX-058) A sandbox the sweep selected as overdue that became ready before the update is left
/// alone: `fail_attempt` returns `None` and counts no failure; a not-yet-ready one is failed.
#[tokio::test]
async fn fail_attempt_leaves_a_sandbox_that_became_ready() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent("lucky").await;
    let (sb, boot, _turn) = claimed_start(&r, rep, agent).await;
    // Ready: running, supervisor bootstrapped, channel held, harness ready, home synced.
    sqlx::query(
        "UPDATE sandboxes SET state = 'running', running_at = now(), bootstrap_used_at = now(),
             channel_replica_id = $2, resource_profile = '{\"harness\": {}}',
             home_applied_generation = 1000000 WHERE id = $1",
    )
    .bind(sb)
    .bind(rep)
    .execute(r.h.pool())
    .await
    .unwrap();
    let mut conn = r.h.pool().acquire().await.unwrap();
    let ran =
        aurora_db::repo::sandboxes::fail_attempt(&mut conn, sb, boot, "pod_failed", "x", false)
            .await
            .unwrap();
    assert!(ran.is_none(), "a ready sandbox is not failed");
    let (st, failures): (String, i32) =
        sqlx::query_as("SELECT state, start_failures FROM sandboxes WHERE id = $1")
            .bind(sb)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!((st.as_str(), failures), ("running", 0));
    // The same row, no longer ready (channel dropped), is given up.
    sqlx::query("UPDATE sandboxes SET channel_replica_id = NULL WHERE id = $1")
        .bind(sb)
        .execute(r.h.pool())
        .await
        .unwrap();
    let ran =
        aurora_db::repo::sandboxes::fail_attempt(&mut conn, sb, boot, "pod_failed", "x", false)
            .await
            .unwrap();
    assert!(ran.is_some());
    let st: String = sqlx::query_scalar("SELECT state FROM sandboxes WHERE id = $1")
        .bind(sb)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(st, "stopping");
}

/// Make a claimed `starting` sandbox ready for dispatch (supervisor, channel, harness, home).
async fn make_ready(r: &Rig, sb: Uuid, rep: Uuid) {
    sqlx::query(
        "UPDATE sandboxes SET state = 'running', running_at = now(), bootstrap_used_at = now(),
             channel_replica_id = $2, resource_profile = '{\"harness\": {}}',
             home_applied_generation = 1000000 WHERE id = $1",
    )
    .bind(sb)
    .bind(rep)
    .execute(r.h.pool())
    .await
    .unwrap();
}

/// (FIX-093) The sweep works from a snapshot. A sandbox that became ready — and a turn dispatch
/// handed to it — between the snapshot and the transaction is not failed: not when the turn is
/// already `dispatched`, and not when it is still `queued` (dispatch owns it now).
#[tokio::test]
async fn sweep_never_fails_a_turn_a_ready_sandbox_took() {
    for dispatched in [true, false] {
        let r = rig().await;
        let rep = r.register("runner-a", 4).await;
        let agent = r.agent("snap").await;
        let (sb, _boot, turn) = claimed_start(&r, rep, agent).await;
        sqlx::query("UPDATE turns SET created_at = now() - interval '301 seconds' WHERE id = $1")
            .bind(turn)
            .execute(r.h.pool())
            .await
            .unwrap();
        let snapshot = aurora_api::domains::hosted::readiness::overdue_snapshot(&r.h.state)
            .await
            .unwrap();
        assert_eq!(snapshot.len(), 1, "the starting attempt is overdue");
        // Between the snapshot and the transaction: the sandbox becomes ready, dispatch runs.
        make_ready(&r, sb, rep).await;
        if dispatched {
            sqlx::query("UPDATE turns SET status = 'dispatched' WHERE id = $1")
                .bind(turn)
                .execute(r.h.pool())
                .await
                .unwrap();
        }
        let mut out = aurora_api::domains::hosted::readiness::Swept::default();
        let mut woke = false;
        aurora_api::domains::hosted::readiness::sweep_turns(
            &r.h.state, snapshot, &mut out, &mut woke,
        )
        .await
        .unwrap();
        let (status, code, _) = turn_error(&r, turn).await;
        assert_eq!(
            (status.as_str(), code),
            (if dispatched { "dispatched" } else { "queued" }, None),
            "dispatched = {dispatched}"
        );
        assert_eq!(out.turns_failed, 0);
        assert_eq!(r.sandbox_state(&sb.to_string()).await, "running");
    }
}

/// (FIX-093, C-580) A start with no queued turn (a preview or terminal demand, a due schedule) is
/// bounded too. Runner gone: failed with `runner_unavailable` and the runner pin cleared, so
/// another runner can claim the next start; runner live past the deadline: given up as
/// `sandbox_start_failed`.
#[tokio::test]
async fn starting_without_a_turn_is_bounded_and_the_pin_is_cleared() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent("demand").await;
    let (sb, _boot, turn) = claimed_start(&r, rep, agent).await;
    // No waiting turn: the start was claimed for some other demand.
    sqlx::query("UPDATE turns SET status = 'aborted' WHERE id = $1")
        .bind(turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    // Within the deadline nothing happens.
    assert_eq!(sweep(&r).await.starts_failed, 0);
    assert_eq!(r.sandbox_state(&sb.to_string()).await, "starting");
    // The runner dies and the lease lapses.
    sqlx::query("UPDATE runner_replicas SET last_seen_at = now() - interval '1 hour'")
        .execute(r.h.pool())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE sandboxes SET lifecycle_lease_until = now() - interval '1 second' WHERE id = $1",
    )
    .bind(sb)
    .execute(r.h.pool())
    .await
    .unwrap();
    assert_eq!(sweep(&r).await.starts_failed, 1);
    let (state, code, runner, failures): (String, Option<String>, Option<Uuid>, i32) =
        sqlx::query_as(
            "SELECT state, failure_code, runner_id, start_failures FROM sandboxes WHERE id = $1",
        )
        .bind(sb)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(
        (state.as_str(), code.as_deref(), runner, failures),
        ("failed", Some("runner_unavailable"), None, 1)
    );
    // Another runner claims the next start (demand again, backoff over).
    let rep_b = r.register("runner-b", 4).await;
    sqlx::query("UPDATE sandboxes SET lifecycle_lease_until = NULL WHERE id = $1")
        .bind(sb)
        .execute(r.h.pool())
        .await
        .unwrap();
    let _turn2 = r.turn(agent).await;
    let w = r.work(rep_b, 0).await;
    assert_eq!(first(&w, "sandbox.start")["sandbox_id"], sb.to_string());

    // A live runner that never progresses: the attempt is older than the deadline.
    sqlx::query(
        "UPDATE sandboxes SET start_attempt_at = now() - interval '301 seconds' WHERE id = $1",
    )
    .bind(sb)
    .execute(r.h.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE turns SET status = 'aborted' WHERE agent_id = $1")
        .bind(agent)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(sweep(&r).await.starts_failed, 1);
    let code: Option<String> =
        sqlx::query_scalar("SELECT failure_code FROM sandboxes WHERE id = $1")
            .bind(sb)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(code.as_deref(), Some("sandbox_start_failed"));
}

/// (FIX-115, `10` §The answer rule) A turn the API ends (here the readiness sweep) keeps the
/// answer text buffered after its last tool call: a durable `text` event before the `error`,
/// and no buffer row left behind.
#[tokio::test]
async fn failed_turn_keeps_its_buffered_answer_text() {
    let r = rig().await;
    let agent = r.agent("answerer").await;
    let turn = r.turn(agent).await;
    sqlx::query("INSERT INTO turn_answer_buffers (turn_id, msgs) VALUES ($1, $2)")
        .bind(turn)
        .bind(json!([{"id": "m1", "text": "Here is what I found so far.", "reply_to": null}]))
        .execute(r.h.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE turns SET created_at = now() - interval '301 seconds' WHERE id = $1")
        .bind(turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(sweep(&r).await.turns_failed, 1);
    let (status, ..) = turn_error(&r, turn).await;
    assert_eq!(status, "failed");
    let kinds: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT type, payload->>'text' FROM transcript_events WHERE turn_id = $1
           AND type IN ('text', 'error') ORDER BY seq",
    )
    .bind(turn)
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    assert_eq!(
        kinds,
        vec![
            (
                "text".to_owned(),
                Some("Here is what I found so far.".to_owned())
            ),
            ("error".to_owned(), None)
        ]
    );
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM turn_answer_buffers WHERE turn_id = $1")
            .bind(turn)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(left, 0);
}

/// (FIX-093) After the API's give-up, the runner's late `failed` for the same boot lands the
/// sandbox in `failed` without counting a second failure or overwriting the specific reason.
#[tokio::test]
async fn late_runner_failed_report_after_give_up_counts_once() {
    let r = rig().await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent("late").await;
    let (sb, boot, turn) = claimed_start(&r, rep, agent).await;
    sqlx::query("UPDATE turns SET created_at = now() - interval '301 seconds' WHERE id = $1")
        .bind(turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(sweep(&r).await.turns_failed, 1);
    assert_eq!(r.sandbox_state(&sb.to_string()).await, "stopping");
    post_reports(
        &r,
        rep,
        json!([{"report_id": Uuid::now_v7(), "kind": "sandbox.status",
            "sandbox_id": sb, "boot_id": boot, "state": "failed",
            "reason_code": "pod_failed", "message": "the pod crashed"}]),
    )
    .await;
    let (state, code, failures): (String, Option<String>, i32) =
        sqlx::query_as("SELECT state, failure_code, start_failures FROM sandboxes WHERE id = $1")
            .bind(sb)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(
        (state.as_str(), code.as_deref(), failures),
        ("failed", Some("sandbox_start_failed"), 1)
    );
}

/// FIX-116: `terminal.awake_cap_secs` bounds a terminal-only keep-awake on its own clock: with
/// the terminal cap at 600 s and the preview cap at 4 h, a boot whose terminal stamp is 700 s
/// old is stopped by the arm-2 sweep (the preview cap used to decide, so it stayed awake).
#[tokio::test]
async fn terminal_awake_cap_is_its_own_clock() {
    let r = rig_cfg(|c| {
        c.terminal.enabled = true;
        c.terminal.awake_cap_secs = 600;
        c.previews.awake_cap_secs = 4 * 3600;
    })
    .await;
    let rep = r.register("runner-a", 4).await;
    let agent = r.agent_with_turn("term").await;
    let (sb, boot) = r.boot_running(rep).await;
    r.finish_turns(agent).await;
    // Idle past IDLE_STOP, with a live terminal stamp.
    r.age(&sb, 3).await;
    let stamp = |secs: i32| {
        let sb = sb.clone();
        let pool = r.h.pool().clone();
        async move {
            sqlx::query(
                "UPDATE sandboxes SET terminal_active_until = now() + interval '2 minutes',
                     terminal_awake_since = now() - make_interval(secs => $2) WHERE id = $1::uuid",
            )
            .bind(&sb)
            .bind(secs)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    // Within the terminal cap the stamp keeps the box awake.
    stamp(300).await;
    assert!(r.work(rep, 0).await["items"].as_array().unwrap().is_empty());
    assert_eq!(r.sandbox_state(&sb).await, "running");
    // Past the terminal cap (but far inside the preview cap) it is stopped.
    stamp(700).await;
    let w = r.work(rep, 0).await;
    let stop = first(&w, "sandbox.stop");
    assert_eq!(
        (stop["reason"].as_str(), stop["boot_id"].as_str()),
        (Some("idle"), Some(boot.as_str())),
        "{w}"
    );
}

// ---------------------------------------------- an agent that moves keeps its home

const HERE: &str = "sbx/6f1c2a9e-cluster-one";
const ELSEWHERE: &str = "sbx/0b7d4e51-cluster-two";

/// One runner of the installation, as it registered last.
#[derive(Clone)]
struct Computer {
    token: String,
    id: Uuid,
    replica: Uuid,
}

impl Rig {
    /// Creates a runner and registers it with `backend` and, for Kubernetes, where its homes are.
    async fn computer(&self, name: &str, backend: &str, location: Option<&str>) -> Computer {
        let admin = self.h.user(&format!("{name}@x.io"), true).await;
        let (_, sess) = self.h.good_session(admin).await;
        let c = cookie(&sess);
        let (s, _, v) = self
            .h
            .send(
                Method::POST,
                "/v1/admin/runners",
                &[("cookie", &c), ("origin", ORIGIN)],
                Some(json!({ "name": name })),
            )
            .await;
        assert_eq!(s, 201, "{v}");
        let mut computer = Computer {
            token: v["token"].as_str().unwrap().to_owned(),
            id: v["runner"]["id"].as_str().unwrap().parse().unwrap(),
            replica: Uuid::nil(),
        };
        self.join(&mut computer, backend, location).await;
        computer
    }

    /// (Re-)registers the runner: a new replica.
    async fn join(&self, c: &mut Computer, backend: &str, location: Option<&str>) {
        self.join_with_harnesses(c, backend, location, json!(["fake"]))
            .await;
    }

    async fn join_with_harnesses(
        &self,
        c: &mut Computer,
        backend: &str,
        location: Option<&str>,
        harnesses: Value,
    ) {
        let mut capabilities = caps(4);
        capabilities["harnesses"] = harnesses;
        capabilities["backend"] = json!(backend);
        if let Some(l) = location {
            capabilities["home_location"] = json!(l);
        }
        let (s, v) = self
            .call_as(
                &c.token,
                None,
                "/v1/runner/register",
                Some(
                    json!({"version": "0.1", "backend": backend, "capabilities": capabilities,
                            "advertised_host": "h"}),
                ),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        c.replica = v["replica_id"].as_str().unwrap().parse().unwrap();
    }

    /// The `sandbox.start` item of one poll by `c`, when it got one.
    async fn start_for(&self, c: &Computer) -> Option<Value> {
        let (s, v) = self
            .call_as(
                &c.token,
                Some(c.replica),
                "/v1/runner/work",
                Some(json!({"wait_secs": 0, "capacity": {"running": 0, "max": 4}})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["kind"] == "sandbox.start")
            .cloned()
    }

    /// `c` claims the agent's start; returns `(sandbox, boot)`.
    async fn claimed_by(&self, c: &Computer) -> (Uuid, Uuid) {
        let item = self.start_for(c).await.expect("a start for this runner");
        (
            item["sandbox_id"].as_str().unwrap().parse().unwrap(),
            item["boot_id"].as_str().unwrap().parse().unwrap(),
        )
    }

    async fn says_running(&self, c: &Computer, sandbox: Uuid, boot: Uuid) {
        let (s, v) = self
            .call_as(
                &c.token,
                Some(c.replica),
                "/v1/runner/reports",
                Some(
                    json!({"reports": [{"report_id": Uuid::now_v7(), "kind": "sandbox.status",
                    "sandbox_id": sandbox, "boot_id": boot, "state": "running",
                    "container_ref": "c1"}]}),
                ),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["results"][0]["status"], "applied", "{v}");
    }

    async fn silence(&self, c: &Computer) {
        sqlx::query(
            "UPDATE runner_replicas SET last_seen_at = now() - interval '1 hour'
             WHERE runner_id = $1",
        )
        .bind(c.id)
        .execute(self.h.pool())
        .await
        .unwrap();
    }

    /// `c` is lost: the attempt is given up as `runner_gone`, the backoff passes and a new message
    /// waits for the agent.
    async fn lose(&self, c: &Computer, agent: Uuid, sandbox: Uuid, boot: Uuid) -> Uuid {
        self.silence(c).await;
        let mut conn = self.h.pool().acquire().await.unwrap();
        aurora_db::repo::sandboxes::fail_attempt(
            &mut conn,
            sandbox,
            boot,
            "runner_unavailable",
            "gone",
            true,
        )
        .await
        .unwrap()
        .expect("the attempt ends");
        self.next_message(agent, sandbox).await
    }

    async fn next_message(&self, agent: Uuid, sandbox: Uuid) -> Uuid {
        self.finish_turns(agent).await;
        sqlx::query("UPDATE sandboxes SET lifecycle_lease_until = NULL WHERE id = $1")
            .bind(sandbox)
            .execute(self.h.pool())
            .await
            .unwrap();
        self.turn(agent).await
    }

    /// An agent whose computer ran on `c`, which was then lost.
    async fn ran_then_lost(&self, c: &Computer, handle: &str) -> (Uuid, Uuid, Uuid) {
        let agent = self.agent_with_turn(handle).await;
        let (sandbox, boot) = self.claimed_by(c).await;
        self.says_running(c, sandbox, boot).await;
        let turn = self.lose(c, agent, sandbox, boot).await;
        (agent, sandbox, turn)
    }

    /// `computer.waiting_for_runner` of the agent, as an admin's dashboard reads it.
    async fn waiting_for_runner(&self, agent: Uuid) -> bool {
        let admin = self
            .h
            .user(&format!("viewer-{}@x.io", Uuid::new_v4()), true)
            .await;
        self.h.member(self.org, admin, "member", "active").await;
        self.h.bind_ws(self.ws, admin, "owner").await;
        let (_, sess) = self.h.good_session(admin).await;
        let c = cookie(&sess);
        let (s, _, v) = self
            .h
            .send(
                Method::GET,
                &format!("/v1/agents/{agent}/sandbox"),
                &[("cookie", &c)],
                None,
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v["computer"]["waiting_for_runner"]
            .as_bool()
            .unwrap_or_else(|| panic!("no waiting_for_runner in {v}"))
    }
}

/// A Podman volume cannot leave its host: only the runner that holds the home gets the start,
/// also after that runner was lost and its pin on the sandbox cleared.
#[tokio::test]
async fn a_podman_home_is_claimed_only_by_the_runner_that_holds_it() {
    let r = rig().await;
    let mut a = r.computer("host-a", "podman", None).await;
    let (_, sandbox, _) = r.ran_then_lost(&a, "podman-home").await;
    let b = r.computer("host-b", "podman", None).await;
    // Nor a Kubernetes runner: it cannot see the volume either.
    let k = r.computer("cluster", "kubernetes", Some(HERE)).await;

    assert!(r.start_for(&b).await.is_none(), "another Podman host");
    assert!(r.start_for(&k).await.is_none(), "another backend");

    r.join(&mut a, "podman", None).await;
    assert_eq!(r.claimed_by(&a).await.0, sandbox);
}

/// A Kubernetes home moves to any runner that sees the same namespace of the same cluster, and to
/// no other: one that reports another place, or none (an older runner), never gets the start.
#[tokio::test]
async fn a_kubernetes_home_moves_only_within_its_namespace_and_cluster() {
    let r = rig().await;
    let mut a = r.computer("k8s-a", "kubernetes", Some(HERE)).await;
    let (agent, sandbox, _) = r.ran_then_lost(&a, "k8s-home").await;
    let far = r.computer("k8s-far", "kubernetes", Some(ELSEWHERE)).await;
    let old = r.computer("k8s-old", "kubernetes", None).await;
    let podman = r.computer("a-host", "podman", None).await;
    for (who, c) in [("far", &far), ("older", &old), ("podman", &podman)] {
        assert!(r.start_for(c).await.is_none(), "{who}");
    }
    // The holder itself, moved to another namespace, does not see the home either.
    r.join(&mut a, "kubernetes", Some(ELSEWHERE)).await;
    assert!(r.start_for(&a).await.is_none(), "the holder, moved away");

    let b = r.computer("k8s-b", "kubernetes", Some(HERE)).await;
    let (claimed, boot) = r.claimed_by(&b).await;
    assert_eq!(claimed, sandbox);
    r.says_running(&b, sandbox, boot).await;
    let (holder, location): (Uuid, String) =
        sqlx::query_as("SELECT home_runner_id, home_location FROM sandboxes WHERE id = $1")
            .bind(sandbox)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!((holder, location.as_str()), (b.id, HERE));
    assert!(!r.waiting_for_runner(agent).await);
}

/// A runner that does not report where its homes are keeps the ones it holds. Once it does, they
/// can move to the other runners of that place.
#[tokio::test]
async fn a_home_with_no_known_place_stays_until_its_runner_reports_one() {
    let r = rig().await;
    let mut a = r.computer("k8s-a", "kubernetes", None).await;
    let (agent, sandbox, _) = r.ran_then_lost(&a, "unknown-place").await;
    let b = r.computer("k8s-b", "kubernetes", Some(HERE)).await;
    assert!(
        r.start_for(&b).await.is_none(),
        "the place is not known yet"
    );

    // The holder is upgraded, then lost again before it takes the start.
    r.join(&mut a, "kubernetes", Some(HERE)).await;
    r.silence(&a).await;
    r.next_message(agent, sandbox).await;
    assert_eq!(r.claimed_by(&b).await.0, sandbox);
}

/// A holder that registers without saying where it is may have moved: the boot it then runs
/// records no location, so the old one is not left behind for another runner to match.
#[tokio::test]
async fn a_holder_that_stops_saying_where_it_is_leaves_no_stale_location() {
    let r = rig().await;
    let mut a = r.computer("k8s-a", "kubernetes", Some(HERE)).await;
    let (agent, sandbox, _) = r.ran_then_lost(&a, "moved-holder").await;
    r.join(&mut a, "kubernetes", None).await;
    let (_, boot) = r.claimed_by(&a).await;
    r.says_running(&a, sandbox, boot).await;
    let location: Option<String> =
        sqlx::query_scalar("SELECT home_location FROM sandboxes WHERE id = $1")
            .bind(sandbox)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(location, None);

    r.lose(&a, agent, sandbox, boot).await;
    let b = r.computer("k8s-b", "kubernetes", Some(HERE)).await;
    assert!(
        r.start_for(&b).await.is_none(),
        "the old place no longer says where the home is"
    );
}

/// A runner that reaches the home but cannot run the agent's harness cannot start it: the
/// agent waits for its computer, it is not "at capacity".
#[tokio::test]
async fn an_agent_whose_runner_lacks_its_harness_is_shown_as_waiting() {
    let r = rig().await;
    let mut a = r.computer("host-a", "podman", None).await;
    let (agent, _, turn) = r.ran_then_lost(&a, "no-harness").await;
    // Another runner offers the harness (so the agent's harness is not "unavailable"), but
    // it cannot reach the home.
    r.computer("host-b", "podman", None).await;
    r.join_with_harnesses(&mut a, "podman", None, json!(["codex"]))
        .await;
    assert!(r.start_for(&a).await.is_none());
    assert!(r.waiting_for_runner(agent).await);

    sqlx::query("UPDATE turns SET created_at = now() - interval '301 seconds' WHERE id = $1")
        .bind(turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(sweep(&r).await.turns_failed, 1);
    let (_, code, message) = turn_error(&r, turn).await;
    assert_eq!(code.as_deref(), Some("runner_unavailable"));
    let message = message.unwrap();
    assert!(
        message.starts_with("Waiting for its computer to come back") && message.contains("harness"),
        "{message}"
    );

    r.join(&mut a, "podman", None).await;
    assert!(!r.waiting_for_runner(agent).await);
}

/// A start that never ran left nothing worth keeping: any runner takes the next one.
#[tokio::test]
async fn a_sandbox_that_never_ran_is_not_tied_to_a_runner() {
    let r = rig().await;
    let a = r.computer("host-a", "podman", None).await;
    let agent = r.agent_with_turn("never-ran").await;
    let (sandbox, boot) = r.claimed_by(&a).await;
    r.lose(&a, agent, sandbox, boot).await;
    let b = r.computer("host-b", "podman", None).await;
    assert_eq!(r.claimed_by(&b).await.0, sandbox);
}

/// While the only runners that can reach the home are down the agent waits, and says so: in the
/// computer view and, once the turn's deadline passes, as the turn's reason, with another runner
/// live all along.
#[tokio::test]
async fn an_agent_waiting_for_its_runner_says_why() {
    let r = rig().await;
    let mut a = r.computer("host-a", "podman", None).await;
    let (agent, sandbox, turn) = r.ran_then_lost(&a, "waits").await;
    let b = r.computer("host-b", "podman", None).await;
    assert!(r.start_for(&b).await.is_none());
    assert!(r.waiting_for_runner(agent).await);

    for state in ["failed", "stopped"] {
        sqlx::query(
            "UPDATE sandboxes SET state = $2,
                 failure_code = CASE WHEN $2 = 'failed' THEN 'runner_unavailable' END
             WHERE id = $1",
        )
        .bind(sandbox)
        .bind(state)
        .execute(r.h.pool())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE turns SET status = 'queued', error_code = NULL, error_message = NULL,
                 created_at = now() - interval '301 seconds' WHERE id = $1",
        )
        .bind(turn)
        .execute(r.h.pool())
        .await
        .unwrap();
        assert_eq!(sweep(&r).await.turns_failed, 1, "{state}");
        let (status, code, message) = turn_error(&r, turn).await;
        assert_eq!(
            (status.as_str(), code.as_deref()),
            ("failed", Some("runner_unavailable")),
            "{state}"
        );
        let message = message.unwrap();
        assert!(
            message.starts_with("Waiting for its computer to come back"),
            "{state}: {message}"
        );
    }

    r.join(&mut a, "podman", None).await;
    assert!(!r.waiting_for_runner(agent).await, "its runner is back");
}

/// The upgrade records the home of every sandbox that has run and still names its runner. One
/// that never ran, or whose runner is no longer named, is left unrestricted.
#[tokio::test]
async fn the_migration_records_the_holder_of_every_home_in_use() {
    let r = rig().await;
    let a = r.computer("host-a", "podman", None).await;
    let mut sandboxes = vec![];
    for handle in ["ran", "never", "unnamed"] {
        r.agent_with_turn(handle).await;
        sandboxes.push(r.claimed_by(&a).await);
    }
    for i in [0, 2] {
        r.says_running(&a, sandboxes[i].0, sandboxes[i].1).await;
    }
    sqlx::query("UPDATE sandboxes SET home_backend = NULL, home_runner_id = NULL")
        .execute(r.h.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE sandboxes SET runner_id = NULL WHERE id = $1")
        .bind(sandboxes[2].0)
        .execute(r.h.pool())
        .await
        .unwrap();

    let migration = include_str!(
        "../../../../crates/aurora-db/migrations/20261201000299_sandbox_home_placement.sql"
    );
    let (_, backfill) = migration.split_once("-- Backfill.").unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("-- {backfill}")))
        .execute(r.h.pool())
        .await
        .unwrap();

    for (i, want) in [(0, Some(a.id)), (1, None), (2, None)] {
        let got: (Option<String>, Option<Uuid>) =
            sqlx::query_as("SELECT home_backend, home_runner_id FROM sandboxes WHERE id = $1")
                .bind(sandboxes[i].0)
                .fetch_one(r.h.pool())
                .await
                .unwrap();
        assert_eq!(got, (want.map(|_| "podman".to_owned()), want), "{i}");
    }
}
