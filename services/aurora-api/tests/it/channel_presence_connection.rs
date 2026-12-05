#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-PING-1 (docs/13 §5.13, docs/08 §8.1; SEC-176, C-1182, C-1185..C-1187): a presence backed by
//! an app connection. A managed tracker connector, run through a connector-host token, plays the
//! platform; a test app with a personal-token method is the connection. The canary token must
//! appear only in what the host is served.

use crate::common::*;
use crate::managed_support::{M, hd};
use aurora_testkit::oauth::MockOAuth;
use http::Method;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const CANARY: &str = "CANARY-tracker-token-7c1e0d9a";
/// A rotated token of the same account (the mock reads the account from it).
const ROTATED_CANARY: &str = "account:me@acme.io#CANARY-rotated-token-5b2f8e41";
const SERVER: &str = "https://git.test";
const ACCOUNT: &str = "me@acme.io";

const APP: &str = r#"package: { id: pingpkg, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: acme, name: P }
apps:
  - about: { id: pingapp, name: Tracker, description: D, category: dev, web_hosts: [git.test] }
    instances: { label: Server, default_host: git.test }
    credentials:
      - { name: access_token, secret: true }
    metadata:
      - { name: username }
    connect:
      - id: token
        kind: fields
        fields:
          - { name: access_token, label: T, type: secret, store: credentials, required: true }
        probe:
          method: GET
          url: "https://{instance}/me"
          expect_status: [200]
          label: /org/name
          metadata: { username: /email }
    refuse:
      token_scopes:
        scopes: [sudo]
        path: /api/v4/personal_access_tokens/self
        at: /scopes
        message: "This token can act as other users (sudo scope). Create one without it."
    hosts:
      - match: { host: "{instance}" }
        inject:
          - bearer: "{credentials.access_token}"
    tools:
      read:
        items:
          - { id: list_things, name: List, host: "{instance}", path: /things, methods: [GET] }
  - about: { id: otherapp, name: Other, description: D, category: dev, web_hosts: [other.test] }
    credentials:
      - { name: access_token, secret: true }
    connect:
      - id: token
        kind: fields
        fields:
          - { name: access_token, label: T, type: secret, store: credentials, required: true }
    hosts:
      - match: { host: "api.other.test" }
        inject:
          - bearer: "{credentials.access_token}"
"#;

pub(crate) fn manifest() -> Value {
    json!({
        "package": {"id": "tracker", "version": "1.0.0", "contract": 1, "publisher": "acme"},
        "about": {"name": "Tracker"},
        "capabilities": {"threads": true, "edits": true, "reactions": true, "history": true,
            "presence_dedicated": true, "presence_shared": false, "open_spaces": true,
            "dm": false, "addressed": ["assigned"]},
        "integration_setup": {"fields": [
            {"name": "server_url", "label": "Server", "type": "url", "required": true,
             "store": "config"}]},
        "presence_setup": {"dedicated": {
            "fields": [
                {"name": "token", "label": "Token", "type": "secret", "required": true},
                {"name": "projects", "label": "Projects", "type": "text", "required": false}],
            "connection": {"app_id": "pingapp", "method_id": "token",
                "credential_field": "access_token", "account_metadata": "username"}}},
        "limits": {},
        "public_callbacks": []
    })
}

pub(crate) struct W {
    pub(crate) m: M,
    pub(crate) org: Uuid,
    ws: Uuid,
    pub(crate) integ: Uuid,
    pub(crate) replica: Uuid,
    pub(crate) owner: String,
    owner_id: Uuid,
    pub(crate) member: String,
    pub(crate) admin: String,
}

fn headers(c: &str) -> [(&str, &str); 2] {
    [("cookie", c), ("origin", ORIGIN)]
}

async fn world() -> W {
    world_with(manifest(), Value::Null).await.0
}

/// A world whose tracker type announces `man`, added with the instance `settings` (null: none).
/// Also returns the body the create of its integration answered.
pub(crate) async fn world_with(man: Value, settings: Value) -> (W, Value) {
    let oauth = MockOAuth::start().await;
    let mut m = M::new().await;
    m.h.state = m.h.state.clone().with_connect_override(oauth.base());
    m.h.app = test_router(m.h.state.clone());
    // The mock lives as long as the process: probes of any host go to it.
    std::mem::forget(oauth);
    {
        let a = crate::plugins_lifecycle::Admin::trust(&m.h, m.admin.clone()).await;
        a.install(APP).await;
    }
    let host = Uuid::now_v7();
    let (s, v) = m.host_register(host, "1.0.0", &[&man]).await;
    assert_eq!(s, 200, "{v}");
    let mut add = json!({"id": "tracker", "managed": true,
                         "approve_manifest_digest": m.digest(&man)});
    if !settings.is_null() {
        add["settings"] = settings;
    }
    let (s, v) = m
        .admin(Method::POST, "/v1/admin/connectors", Some(add))
        .await;
    assert_eq!(s, 201, "{v}");
    let b = bearer(&m.host_token);
    let (s, _, v) =
        m.h.send(
            Method::POST,
            "/v1/connector/register",
            &[
                ("authorization", b.as_str()),
                ("aurora-connector", "tracker"),
            ],
            Some(json!({"manifest": man, "signature": m.sign(&man), "version": "1.0.0"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["status"], "active", "{v}");
    let replica: Uuid = v["replica_id"].as_str().unwrap().parse().unwrap();

    let org = m.h.org().await;
    let ws = m.h.workspace(org).await;
    let owner_id = m.h.user("owner@x.io", false).await;
    let member_id = m.h.user("member@x.io", false).await;
    let admin_id = m.h.user("orgadmin@x.io", false).await;
    m.h.member(org, owner_id, "member", "active").await;
    m.h.member(org, member_id, "member", "active").await;
    m.h.member(org, admin_id, "owner", "active").await;
    m.h.bind_ws(ws, owner_id, "owner").await;
    m.h.bind_ws(ws, member_id, "member").await;
    let owner = cookie(&m.h.good_session(owner_id).await.1);
    let member = cookie(&m.h.good_session(member_id).await.1);
    let admin = cookie(&m.h.good_session(admin_id).await.1);
    let mut w = W {
        m,
        org,
        ws,
        integ: Uuid::nil(),
        replica,
        owner,
        owner_id,
        member,
        admin,
    };
    let path = format!("/v1/orgs/{org}/channel-integrations");
    let admin = w.admin.clone();
    let (reply, _) = tokio::join!(
        w.call(
            &admin,
            Method::POST,
            &path,
            Some(
                json!({"connector_id": "tracker", "config": {"server_url": SERVER},
                        "credentials": {}})
            ),
        ),
        w.play(1, |_| json!({"outcome": "ok",
            "data": {"tenant_ref": SERVER, "tenant_label": "git.test"}})),
    );
    assert_eq!(reply.0, 201, "{}", reply.1);
    w.integ = reply.1["id"].as_str().unwrap().parse().unwrap();
    w.config().await;
    (w, reply.1)
}

/// What the connector answers a presence token check with.
fn account(handle: &str) -> Value {
    json!({"outcome": "ok", "data": {"tenant_ref": SERVER, "tenant_label": "git.test",
        "presence": {"platform_user_ref": format!("u-{handle}"), "handle": format!("@{handle}"),
                     "display_name": "Night Manager"}}})
}

impl W {
    pub(crate) async fn plane(
        &self,
        replica: Uuid,
        m: Method,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let b = bearer(&self.m.host_token);
        let r = replica.to_string();
        let (s, _, v) = self
            .m
            .h
            .send(
                m,
                &format!("/v1/connector{path}"),
                &[
                    ("authorization", b.as_str()),
                    ("aurora-connector", "tracker"),
                    ("x-aurora-replica", r.as_str()),
                ],
                body,
            )
            .await;
        (s.as_u16(), v)
    }

    pub(crate) async fn config(&self) -> Value {
        let (s, v) = self.plane(self.replica, Method::GET, "/config", None).await;
        assert_eq!(s, 200, "{v}");
        v
    }

    /// Plays the connector until `n` ops were answered; returns them as claimed.
    pub(crate) async fn play(&self, n: usize, f: impl Fn(&Value) -> Value) -> Vec<Value> {
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while seen.len() < n && Instant::now() < deadline {
            let (s, v) = self
                .plane(
                    self.replica,
                    Method::POST,
                    "/ops/claim",
                    Some(json!({"max": 10, "wait_secs": 1})),
                )
                .await;
            assert_eq!(s, 200, "{v}");
            for op in v["ops"].as_array().unwrap() {
                let mut r = f(op);
                r["op_id"] = op["op_id"].clone();
                let (s, v) = self
                    .plane(
                        self.replica,
                        Method::POST,
                        "/ops/results",
                        Some(json!({"results": [r]})),
                    )
                    .await;
                assert_eq!(s, 200, "{v}");
                seen.push(op.clone());
            }
        }
        seen
    }

    pub(crate) async fn call(
        &self,
        who: &str,
        m: Method,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let (s, _, v) = self.m.h.send(m, path, &headers(who), body).await;
        (s.as_u16(), v)
    }

    async fn agent(&self, handle: &str) -> Uuid {
        self.m.h.hosted_agent(self.org, self.ws, handle).await
    }

    /// `POST …/presences` as the owner, playing the connector's one token check with `answer`.
    async fn attach(&self, agent: Uuid, body: Value, answer: Value) -> (u16, Value, Vec<Value>) {
        let path = format!("/v1/agents/{agent}/presences");
        let mut full = json!({"integration_id": self.integ, "mode": "dedicated"});
        for (k, v) in body.as_object().unwrap() {
            full[k] = v.clone();
        }
        let call = self.call(&self.owner, Method::POST, &path, Some(full));
        tokio::pin!(call);
        // The check may never come (a refusal before the platform is asked); any other op
        // (a pending deprovision) is answered with success.
        let mut checks = Vec::new();
        let (s, v) = loop {
            tokio::select! {
                r = &mut call => break r,
                ops = self.play(1, |op| if op["kind"] == "credentials.validate" {
                    answer.clone()
                } else {
                    json!({"outcome": "ok", "data": {}})
                }) => checks.extend(
                    ops.into_iter().filter(|o| o["kind"] == "credentials.validate")),
            }
        };
        (s, v, checks)
    }

    /// An attached presence with a pasted token and read access.
    async fn attached(&self, agent: Uuid) -> (Uuid, Uuid) {
        let (s, v, _) = self
            .attach(
                agent,
                json!({"connection": {"token": CANARY}, "grant": {"level": "read"}}),
                account(ACCOUNT),
            )
            .await;
        assert_eq!(s, 201, "{v}");
        (
            v["id"].as_str().unwrap().parse().unwrap(),
            v["connection"]["id"].as_str().unwrap().parse().unwrap(),
        )
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(self.m.h.pool())
            .await
            .unwrap()
    }

    async fn served_presence(&self, id: Uuid) -> Value {
        self.config().await["presences"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == json!(id))
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// Every stored op payload and audit row as text.
    pub(crate) async fn stored_text(&self) -> String {
        let ops: Vec<(Value,)> = sqlx::query_as("SELECT payload FROM channel_ops")
            .fetch_all(self.m.h.pool())
            .await
            .unwrap();
        let audit: Vec<(Value,)> = sqlx::query_as("SELECT to_jsonb(a) FROM audit_log a")
            .fetch_all(self.m.h.pool())
            .await
            .unwrap();
        ops.iter()
            .chain(audit.iter())
            .map(|r| r.0.to_string())
            .collect()
    }

    async fn write_back(&self, replica: Uuid, connection: Uuid, version: i64) -> (u16, Value) {
        self.write_token(replica, connection, version, "rotated-token-9")
            .await
    }

    async fn write_token(
        &self,
        replica: Uuid,
        connection: Uuid,
        version: i64,
        token: &str,
    ) -> (u16, Value) {
        self.plane(
            replica,
            Method::POST,
            "/credentials",
            Some(
                json!({"target": {"connection_id": connection}, "expected_version": version,
                "credentials": {"token": token},
                "expires_at": "2027-06-01T00:00:00Z"}),
            ),
        )
        .await
    }

    async fn connection_state(&self, id: Uuid) -> (i64, Option<String>, Option<String>) {
        sqlx::query_as(
            "SELECT credentials_version::int8, token_renewal, token_expires_at::text \
             FROM app_connections WHERE id=$1",
        )
        .bind(id)
        .fetch_one(self.m.h.pool())
        .await
        .unwrap()
    }
}

// ------------------------------------------------------------------ attach

/// Everything logged while the guard is held (this test's thread).
#[derive(Clone, Default)]
pub(crate) struct Logs(pub(crate) std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Logs;
    fn make_writer(&'a self) -> Logs {
        self.clone()
    }
}

#[tokio::test]
async fn a_pasted_token_makes_the_connection_grant_and_presence_at_once() {
    let logs = Logs::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(logs.clone())
            .finish(),
    );
    tracing::callsite::rebuild_interest_cache();
    let w = world().await;
    let agent = w.agent("rex").await;
    let (s, v, ops) = w
        .attach(
            agent,
            json!({"connection": {"token": CANARY}, "grant": {"level": "read"},
                   "setup": {"projects": "OPS"}}),
            account(ACCOUNT),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["status"], "active", "{v}");
    assert_eq!(v["connection"]["scope"], "workspace", "{v}");
    assert_eq!(v["setup"]["projects"], "OPS", "{v}");
    assert!(!v.to_string().contains(CANARY), "{v}");
    // The connector got the token (from the claim), the stored op never held it.
    assert_eq!(ops[0]["payload"]["credentials"]["token"], CANARY);
    assert!(ops[0]["payload"].get("presence_token_ref").is_none());
    let connection: Uuid = v["connection"]["id"].as_str().unwrap().parse().unwrap();
    let row: (Option<Uuid>, String, Option<String>) = sqlx::query_as(
        "SELECT workspace_id, access, connect_method FROM app_connections WHERE id=$1",
    )
    .bind(connection)
    .fetch_one(w.m.h.pool())
    .await
    .unwrap();
    assert_eq!(row, (Some(w.ws), "read".into(), Some("token".into())));
    assert_eq!(
        w.count("SELECT count(*) FROM channel_presences WHERE connection_id IS NOT NULL AND credentials_ref IS NULL").await,
        1
    );
    assert_eq!(
        w.count("SELECT count(*) FROM grants WHERE connection_id IS NOT NULL")
            .await,
        1
    );
    for action in [
        "connection.create",
        "grant.create",
        "channel_presence.attach",
    ] {
        assert_eq!(
            w.count(&format!(
                "SELECT count(*) FROM audit_log WHERE action='{action}'"
            ))
            .await,
            1,
            "{action}"
        );
    }
    let stored = w.stored_text().await;
    assert!(
        !stored.contains(CANARY),
        "the token is stored nowhere readable"
    );
    // The connection API shows what it backs, never the token.
    let (s, c) = w
        .call(
            &w.owner,
            Method::GET,
            &format!("/v1/connections/{connection}"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{c}");
    assert_eq!(c["backs_presences"][0]["agent"]["name"], "rex", "{c}");
    assert!(!c.to_string().contains(CANARY));
    // The host receives it while every condition holds.
    let id: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    let served = w.served_presence(id).await;
    assert_eq!(served["credentials"], json!({"token": CANARY}), "{served}");
    assert_eq!(served["connection_id"], json!(connection));
    assert_eq!(served["credentials_version"], 1);
    assert_eq!(served["setup"]["projects"], "OPS");
    // The connector rotates it: the new token is as secret as the first.
    let (s, v) = w
        .write_token(w.replica, connection, 1, ROTATED_CANARY)
        .await;
    assert_eq!((s, v["version"].as_i64()), (200, Some(2)), "{v}");
    assert!(!v.to_string().contains(ROTATED_CANARY), "{v}");
    assert_eq!(
        w.served_presence(id).await["credentials"],
        json!({"token": ROTATED_CANARY})
    );
    let stored = w.stored_text().await;
    assert!(!stored.contains(ROTATED_CANARY), "{stored}");
    assert!(!stored.contains(CANARY), "{stored}");
    // Nothing logged along the way holds either.
    let logged = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(logged.len() > 1_000, "the log was captured");
    for secret in [CANARY, ROTATED_CANARY] {
        assert!(
            !logged.contains(secret),
            "{}",
            logged.lines().find(|l| l.contains(secret)).unwrap_or("")
        );
    }
}

#[tokio::test]
async fn the_host_gets_no_token_when_any_condition_fails() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let (presence, connection) = w.attached(agent).await;
    let etag = w.config().await["etag"].clone();
    let pool = w.m.h.pool().clone();
    let sql = |q: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(q)
                .bind(connection)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    let mut seen = vec![etag];
    for (break_it, mend) in [
        (
            "UPDATE app_connections SET status='disabled' WHERE id=$1",
            "UPDATE app_connections SET status='active' WHERE id=$1",
        ),
        (
            "UPDATE app_connections SET connect_method='oauth' WHERE id=$1",
            "UPDATE app_connections SET connect_method='token' WHERE id=$1",
        ),
        (
            "UPDATE channel_integrations SET tenant_ref='https://other.test' WHERE id=(SELECT integration_id FROM channel_presences WHERE connection_id=$1)",
            "UPDATE channel_integrations SET tenant_ref='https://git.test' WHERE id=(SELECT integration_id FROM channel_presences WHERE connection_id=$1)",
        ),
    ] {
        sql(break_it).await;
        let served = w.served_presence(presence).await;
        assert!(served.get("credentials").is_none(), "{break_it}: {served}");
        assert_eq!(served["status"], "needs_attention", "{break_it}: {served}");
        assert_eq!(
            served["status_reason"], "connection_unavailable",
            "{break_it}"
        );
        let (_, list) = w
            .call(
                &w.owner,
                Method::GET,
                &format!("/v1/agents/{agent}/presences"),
                None,
            )
            .await;
        assert_eq!(
            list["items"][0]["status_reason"], "connection_unavailable",
            "{list}"
        );
        let now = w.config().await["etag"].clone();
        assert_ne!(now, seen[0], "{break_it}: the etag moves");
        seen.push(now);
        sql(mend).await;
        assert!(
            w.served_presence(presence)
                .await
                .get("credentials")
                .is_some()
        );
    }
}

/// (P6-ICH-2, 13 §5.14) On an instance integration the connection behind a presence is in the
/// **agent's** organization: probe, attach, the feed, the views and the connector's write-back
/// work, and a connection of another organization is never handed out.
#[tokio::test]
async fn an_instance_integrations_backed_presence_takes_the_agents_organizations_connection() {
    let w = world().await;
    let (s, v) =
        w.m.admin(
            Method::POST,
            &format!("/v1/admin/channel-integrations/{}/promote", w.integ),
            Some(json!({"serves": "all"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let agent = w.agent("rex").await;
    let path = format!("/v1/agents/{agent}/presences:probe");
    let body = json!({"integration_id": w.integ, "connection": {"token": CANARY}});
    let ((s, v), ops) = tokio::join!(
        w.call(&w.owner, Method::POST, &path, Some(body)),
        w.play(1, |_| account(ACCOUNT)),
    );
    assert_eq!(s, 200, "{v}");
    assert_eq!(ops[0]["payload"]["credentials"]["token"], CANARY);

    let (presence, connection) = w.attached(agent).await;
    let served = w.served_presence(presence).await;
    assert_eq!(served["credentials"], json!({"token": CANARY}), "{served}");
    let (_, list) = w
        .call(
            &w.owner,
            Method::GET,
            &format!("/v1/agents/{agent}/presences"),
            None,
        )
        .await;
    assert_eq!(list["items"][0]["status"], "active", "{list}");
    assert_eq!(list["items"][0]["served"], true, "{list}");
    let (s, v) = w.write_back(w.replica, connection, 1).await;
    assert_eq!(s, 200, "{v}");

    let other = w.m.h.org().await;
    sqlx::query("UPDATE app_connections SET org_id = $2, workspace_id = NULL WHERE id = $1")
        .bind(connection)
        .bind(other)
        .execute(w.m.h.pool())
        .await
        .unwrap();
    let served = w.served_presence(presence).await;
    assert!(served.get("credentials").is_none(), "{served}");
    assert_eq!(served["status_reason"], "connection_unavailable");
}

/// A world whose tracker integration an instance admin connected, with one attached presence.
async fn instance_backed() -> (W, Uuid, Uuid) {
    let w = world().await;
    let (s, v) =
        w.m.admin(
            Method::POST,
            &format!("/v1/admin/channel-integrations/{}/promote", w.integ),
            Some(json!({"serves": "all"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let agent = w.agent("rex").await;
    let (presence, connection) = w.attached(agent).await;
    (w, presence, connection)
}

/// The organization's **Use in <Org>** switch.
async fn use_in_org(w: &W, in_use: bool) {
    let (s, v) = w
        .call(
            &w.admin,
            Method::PUT,
            &format!("/v1/orgs/{}/channel-integrations/{}/use", w.org, w.integ),
            Some(json!({"in_use": in_use})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
}

/// (P6-ICH-2, SEC-183 (5)) The token write-back of a presence whose agent's organization is not
/// served is as for an unknown presence, whatever the connector's older config says.
#[tokio::test]
async fn an_unserved_presences_connection_takes_no_write_back() {
    let (w, _, connection) = instance_backed().await;
    use_in_org(&w, false).await;
    let before = w.connection_state(connection).await;
    let (s, v) = w.write_back(w.replica, connection, 1).await;
    assert_eq!(s, 403, "{v}");
    assert_eq!(v["error"]["code"], "credential_target_forbidden", "{v}");
    assert_eq!(w.connection_state(connection).await, before);
    use_in_org(&w, true).await;
    let (s, v) = w.write_back(w.replica, connection, 1).await;
    assert_eq!(s, 200, "{v}");
}

/// (P6-ICH-2, SEC-183 (5)) And its presence report is 404, and writes nothing.
#[tokio::test]
async fn a_report_about_an_unserved_presence_is_not_found() {
    let (w, presence, connection) = instance_backed().await;
    use_in_org(&w, false).await;
    let before = w.connection_state(connection).await;
    let body = json!({"presence_id": presence,
        "token": {"expires_at": "2027-03-01T00:00:00Z", "renewal": "manual", "reason": "refused"},
        "poll": {"state": "slowed", "interval_secs": 120}});
    let (s, v) = w
        .plane(
            w.replica,
            Method::POST,
            "/presence-report",
            Some(body.clone()),
        )
        .await;
    assert_eq!(s, 404, "{v}");
    assert_eq!(w.connection_state(connection).await, before);
    assert_eq!(
        w.count("SELECT count(*) FROM channel_presences WHERE status = 'active'")
            .await,
        1
    );
    use_in_org(&w, true).await;
    let (s, v) = w
        .plane(w.replica, Method::POST, "/presence-report", Some(body))
        .await;
    assert_eq!(s, 200, "{v}");
}

/// (C-1180) The host learns when a presence was attached: its creation, then its last
/// re-attach, and the config's ETag moves with it.
#[tokio::test]
async fn the_config_says_when_a_presence_was_attached() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let (presence, _) = w.attached(agent).await;
    let at = |v: &Value| {
        chrono::DateTime::parse_from_rfc3339(v["attached_at"].as_str().unwrap_or_default())
            .unwrap_or_else(|_| panic!("{v}"))
    };
    // A presence attached a day ago.
    sqlx::query("UPDATE channel_presences SET created_at = now() - interval '1 day' WHERE id=$1")
        .bind(presence)
        .execute(w.m.h.pool())
        .await
        .unwrap();
    let before = at(&w.served_presence(presence).await);
    let age = chrono::Utc::now().signed_duration_since(before);
    assert!(age > chrono::Duration::hours(23), "{before}");
    let etag = w.config().await["etag"].clone();
    let path = format!("/v1/presences/{presence}/reattach");
    let (reply, _) = tokio::join!(
        w.call(&w.owner, Method::POST, &path, Some(json!({}))),
        w.play(1, |_| account(ACCOUNT)),
    );
    assert_eq!(reply.0, 200, "{}", reply.1);
    let after = at(&w.served_presence(presence).await);
    assert!(
        after.signed_duration_since(before) > chrono::Duration::hours(23),
        "{after}"
    );
    assert_ne!(w.config().await["etag"], etag, "the host reads it again");
}

#[tokio::test]
async fn a_failed_attach_leaves_nothing_behind() {
    let w = world().await;
    let agent = w.agent("rex").await;
    // Another agent already is that account on this integration: the presence insert fails
    // after the connection was written in the same transaction.
    let other = w.agent("max").await;
    w.attached(other).await;
    let before = w.count("SELECT count(*) FROM app_connections").await;
    let (s, v, _) = w
        .attach(
            agent,
            json!({"connection": {"token": CANARY}}),
            account(ACCOUNT),
        )
        .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("conflict")),
        "{v}"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM app_connections").await,
        before
    );
    assert_eq!(w.count("SELECT count(*) FROM channel_presences").await, 1);
    assert_eq!(
        w.count("SELECT count(*) FROM audit_log WHERE action='connection.create'")
            .await,
        1
    );
}

/// (FIX-339) A pasted account token that carries a scope the app refuses: nothing is attached,
/// even when the connector takes it.
#[tokio::test]
async fn a_pasted_token_with_a_refused_scope_attaches_nothing() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let (s, v, _) = w
        .attach(
            agent,
            json!({"connection": {"token": format!("sudo-{CANARY}")}}),
            account(ACCOUNT),
        )
        .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (422, Some("token_scope_refused")),
        "{v}"
    );
    assert!(!v.to_string().contains(CANARY), "{v}");
    for table in ["app_connections", "channel_presences"] {
        assert_eq!(w.count(&format!("SELECT count(*) FROM {table}")).await, 0);
    }
}

#[tokio::test]
async fn the_account_server_and_connection_must_match() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let pasted = json!({"connection": {"token": CANARY}});
    let refused = |s: u16, v: &Value, code: &str| {
        assert_eq!((s, v["error"]["code"].as_str()), (422, Some(code)), "{v}");
    };
    // The app's probe and the connector read different accounts.
    let (s, v, _) = w
        .attach(agent, pasted.clone(), account("someone-else"))
        .await;
    refused(s, &v, "presence_account_mismatch");
    // The token belongs to another server.
    let mut elsewhere = account(ACCOUNT);
    elsewhere["data"]["tenant_ref"] = json!("https://other.test");
    let (s, v, _) = w.attach(agent, pasted.clone(), elsewhere).await;
    refused(s, &v, "presence_server_mismatch");
    // A rejected token.
    let (s, v, _) = w
        .attach(
            agent,
            pasted,
            json!({"outcome": "error", "error": {"code": "credential_dead", "message": "no"}}),
        )
        .await;
    refused(s, &v, "credentials_invalid");
    // A member without can_own may not attach at all.
    let (s, v) = w
        .call(
            &w.member,
            Method::POST,
            &format!("/v1/agents/{agent}/presences"),
            Some(json!({"integration_id": w.integ, "mode": "dedicated",
                        "connection": {"token": CANARY}})),
        )
        .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (403, Some("presence_attach_owner_only")),
        "{v}"
    );
    assert_eq!(w.count("SELECT count(*) FROM app_connections").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM channel_presences").await, 0);
    assert!(!w.stored_text().await.contains(CANARY));
}

/// An integration whose address cannot be read matches no account, whatever the connector says.
#[tokio::test]
async fn two_unreadable_server_addresses_do_not_match() {
    let w = world().await;
    let agent = w.agent("rex").await;
    sqlx::query("UPDATE channel_integrations SET tenant_ref='http://git.test' WHERE id=$1")
        .bind(w.integ)
        .execute(w.m.h.pool())
        .await
        .unwrap();
    let mut answer = account(ACCOUNT);
    answer["data"]["tenant_ref"] = json!("http://elsewhere.test");
    let (s, v, _) = w
        .attach(agent, json!({"connection": {"token": CANARY}}), answer)
        .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (422, Some("presence_server_mismatch")),
        "{v}"
    );
}

#[tokio::test]
async fn an_existing_connection_is_checked_before_it_is_used() {
    let w = world().await;
    // The connection of one agent's attach, then offered to another after the first detaches.
    let first = w.agent("one").await;
    let (presence, connection) = w.attached(first).await;
    let (s, _) = w
        .call(
            &w.owner,
            Method::DELETE,
            &format!("/v1/presences/{presence}"),
            None,
        )
        .await;
    assert_eq!(s, 204);
    let agent = w.agent("rex").await;
    let existing = json!({"connection": {"connection_id": connection}});
    let pool = w.m.h.pool().clone();
    let set = |q: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(q)
                .bind(connection)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    for (break_it, mend, code) in [
        (
            "UPDATE app_connections SET connect_method='oauth' WHERE id=$1",
            "UPDATE app_connections SET connect_method='token' WHERE id=$1",
            "presence_connection_kind",
        ),
        (
            "UPDATE app_connections SET app_id='otherapp' WHERE id=$1",
            "UPDATE app_connections SET app_id='pingapp' WHERE id=$1",
            "presence_connection_kind",
        ),
        (
            "UPDATE app_connections SET status='disabled' WHERE id=$1",
            "UPDATE app_connections SET status='active' WHERE id=$1",
            "connection_not_givable",
        ),
    ] {
        set(break_it).await;
        let (s, v, _) = w.attach(agent, existing.clone(), account(ACCOUNT)).await;
        assert_eq!(
            (s, v["error"]["code"].as_str()),
            (422, Some(code)),
            "{break_it}: {v}"
        );
        set(mend).await;
    }
    // Another server: the integration moved.
    sqlx::query("UPDATE channel_integrations SET tenant_ref='https://other.test' WHERE id=$1")
        .bind(w.integ)
        .execute(w.m.h.pool())
        .await
        .unwrap();
    let (s, v, _) = w.attach(agent, existing.clone(), account(ACCOUNT)).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (422, Some("presence_server_mismatch")),
        "{v}"
    );
    sqlx::query("UPDATE channel_integrations SET tenant_ref='https://git.test' WHERE id=$1")
        .bind(w.integ)
        .execute(w.m.h.pool())
        .await
        .unwrap();
    let (s, v, _) = w.attach(agent, existing.clone(), account("not-it")).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (422, Some("presence_account_mismatch")),
        "{v}"
    );
    let (s, v, _) = w.attach(agent, existing, account(ACCOUNT)).await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["connection"]["id"], json!(connection), "{v}");
}

/// (D-519(k)) An agent's answers are posted as its account: an organization account that is
/// limited to reading backs no presence, at the attach and afterwards.
#[tokio::test]
async fn an_organization_account_limited_to_reading_backs_no_presence() {
    let w = world().await;
    let (s, v) = w
        .call(
            &w.admin,
            Method::POST,
            "/v1/apps/pingapp/connect",
            Some(
                json!({"scope": "organization", "org_id": w.org, "method_id": "token",
                        "fields": {"access_token": CANARY}, "limit": "read"}),
            ),
        )
        .await;
    assert!(s == 200 || s == 201, "{s} {v}");
    let (connection, limit): (Uuid, Option<String>) =
        sqlx::query_as("SELECT id, limit_level FROM app_connections WHERE workspace_id IS NULL")
            .fetch_one(w.m.h.pool())
            .await
            .unwrap();
    assert_eq!(limit.as_deref(), Some("read"));
    let pool = w.m.h.pool().clone();
    let limit_to = |level: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "UPDATE app_connections SET limit_level = $2, \
                 access = CASE WHEN $2 = 'read' THEN 'read' ELSE 'write' END WHERE id = $1",
            )
            .bind(connection)
            .bind(level)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    let agent = w.agent("rex").await;
    let existing = json!({"connection": {"connection_id": connection}});
    let (s, v, checks) = w.attach(agent, existing.clone(), account(ACCOUNT)).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (422, Some("presence_connection_read_only")),
        "{v}"
    );
    let said = v["error"]["message"].as_str().unwrap();
    assert!(
        said.contains("organization limits this account to reading"),
        "{said}"
    );
    assert!(checks.is_empty(), "the token went nowhere: {checks:?}");
    // It is not offered either.
    let (s, options) = w
        .call(
            &w.owner,
            Method::GET,
            &format!("/v1/agents/{agent}/presence-options"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{options}");
    assert!(
        !options.to_string().contains(&connection.to_string()),
        "{options}"
    );

    limit_to("act").await;
    let (s, v, _) = w.attach(agent, existing, account(ACCOUNT)).await;
    assert_eq!(s, 201, "{v}");
    let presence: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    assert!(
        w.served_presence(presence)
            .await
            .get("credentials")
            .is_some()
    );
    // Limited afterwards: the host loses the token and cannot write one back.
    limit_to("read").await;
    let served = w.served_presence(presence).await;
    assert!(served.get("credentials").is_none(), "{served}");
    assert_eq!(
        served["status_reason"], "connection_unavailable",
        "{served}"
    );
    let (s, v) = w.write_back(w.replica, connection, 1).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (403, Some("credential_target_forbidden")),
        "{v}"
    );
}

/// An organization account may back agents of several workspaces: a person is told of those in
/// workspaces they can see, never the names of agents in others. The organization's owners and
/// admins, who administer every agent and the account, see them all.
#[tokio::test]
async fn backed_presences_name_only_agents_the_caller_may_see() {
    let w = world().await;
    let (s, v) = w
        .call(
            &w.admin,
            Method::POST,
            "/v1/apps/pingapp/connect",
            Some(
                json!({"scope": "organization", "org_id": w.org, "method_id": "token",
                        "fields": {"access_token": CANARY}, "limit": "act"}),
            ),
        )
        .await;
    assert!(s == 200 || s == 201, "{s} {v}");
    let connection: Uuid =
        sqlx::query_scalar("SELECT id FROM app_connections WHERE workspace_id IS NULL")
            .fetch_one(w.m.h.pool())
            .await
            .unwrap();
    let agent = w.agent("rex").await;
    let (s, v, _) = w
        .attach(
            agent,
            json!({"connection": {"connection_id": connection}}),
            account(ACCOUNT),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    let elsewhere = w.m.h.workspace(w.org).await;
    let secret = w.m.h.hosted_agent(w.org, elsewhere, "secretproject").await;
    sqlx::query(
        "INSERT INTO channel_presences (id, agent_id, integration_id, mode, platform_user_ref, \
         handle, status, connection_id) VALUES ($1,$2,$3,'dedicated','u-other','other','active',$4)",
    )
    .bind(Uuid::now_v7())
    .bind(secret)
    .bind(w.integ)
    .bind(connection)
    .execute(w.m.h.pool())
    .await
    .unwrap();
    for path in [
        format!("/v1/connections/{connection}"),
        format!("/v1/orgs/{}/connections", w.org),
        format!("/v1/workspaces/{}/accounts", w.ws),
        format!("/v1/orgs/{}/accounts", w.org),
    ] {
        let (s, v) = w.call(&w.owner, Method::GET, &path, None).await;
        if s == 403 {
            continue;
        }
        assert_eq!(s, 200, "{path}: {v}");
        let backed = backed_names(&v);
        assert!(!backed.contains(&"secretproject".to_owned()), "{path}: {v}");
        if path.contains(&connection.to_string()) {
            assert_eq!(backed, vec!["rex".to_owned()], "{path}: {v}");
        }
    }
    let (s, v) = w
        .call(
            &w.admin,
            Method::GET,
            &format!("/v1/connections/{connection}"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        backed_names(&v),
        vec!["rex".to_owned(), "secretproject".to_owned()]
    );
}

/// The agent names of every `backs_presences` entry anywhere in `v`.
fn backed_names(v: &Value) -> Vec<String> {
    let mut out = Vec::new();
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                if k == "backs_presences" {
                    out.extend(
                        x.as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|p| p["agent"]["name"].as_str().map(str::to_owned)),
                    );
                } else {
                    out.extend(backed_names(x));
                }
            }
        }
        Value::Array(a) => out.extend(a.iter().flat_map(backed_names)),
        _ => {}
    }
    out
}

#[tokio::test]
async fn a_probe_names_the_account_and_stores_nothing() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let path = format!("/v1/agents/{agent}/presences:probe");
    let body = json!({"integration_id": w.integ, "connection": {"token": CANARY}});
    let mut answer = account(ACCOUNT);
    answer["data"]["choices"] = json!({"projects": [{"value": "OPS", "label": "Ops"}]});
    answer["data"]["presence"]["token_expires_at"] = json!("2027-01-01T00:00:00Z");
    let (reply, ops) = tokio::join!(
        w.call(&w.owner, Method::POST, &path, Some(body.clone())),
        w.play(1, |_| answer.clone())
    );
    assert_eq!(reply.0, 200, "{}", reply.1);
    assert_eq!(reply.1["account"]["handle"], format!("@{ACCOUNT}"));
    assert_eq!(reply.1["choices"]["projects"][0]["value"], "OPS");
    assert_eq!(reply.1["token_expires_at"], "2027-01-01T00:00:00Z");
    assert!(!reply.1.to_string().contains(CANARY));
    assert_eq!(ops[0]["payload"]["mode"], "probe");
    assert_eq!(w.count("SELECT count(*) FROM app_connections").await, 0);
    assert!(!w.stored_text().await.contains(CANARY));
    let (s, v) = w.call(&w.member, Method::POST, &path, Some(body)).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (403, Some("forbidden")),
        "{v}"
    );
}

/// (FIX-321) A probe hands the connector the text to search a field's choices for, and says
/// which of the answered lists were cut.
#[tokio::test]
async fn a_probe_passes_the_search_on_and_says_which_choices_were_cut() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let path = format!("/v1/agents/{agent}/presences:probe");
    let plain = json!({"integration_id": w.integ, "connection": {"token": CANARY}});

    // Complete choices: no search is sent and nothing says "cut".
    let mut answer = account(ACCOUNT);
    answer["data"]["choices"] = json!({"projects": [{"value": "OPS", "label": "Ops"}]});
    let (reply, ops) = tokio::join!(
        w.call(&w.owner, Method::POST, &path, Some(plain.clone())),
        w.play(1, |_| answer.clone())
    );
    assert_eq!(reply.0, 200, "{}", reply.1);
    assert!(ops[0]["payload"].get("choices_query").is_none(), "{ops:?}");
    assert!(reply.1.get("choices_truncated").is_none(), "{}", reply.1);

    let mut search = plain.clone();
    search["choices_query"] = json!({"projects": "netw"});
    answer["data"]["choices_truncated"] = json!({"projects": true});
    let (reply, ops) = tokio::join!(
        w.call(&w.owner, Method::POST, &path, Some(search)),
        w.play(1, |_| answer.clone())
    );
    assert_eq!(reply.0, 200, "{}", reply.1);
    assert_eq!(
        ops[0]["payload"]["choices_query"],
        json!({"projects": "netw"})
    );
    assert_eq!(ops[0]["payload"]["mode"], "probe");
    assert_eq!(reply.1["choices_truncated"], json!({"projects": true}));

    // A search that is too long is refused before the platform is asked.
    let mut long = plain;
    long["choices_query"] = json!({"projects": "x".repeat(201)});
    let (s, v) = w.call(&w.owner, Method::POST, &path, Some(long)).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (400, Some("invalid_request")),
        "{v}"
    );
    assert_eq!(v["error"]["details"]["fields"][0]["path"], "/choices_query");
}

/// (FIX-321) A full list (5 000 projects with the longest names a Jira connector sends) fits
/// through the connector's result route and reaches the caller whole; a longer list is cut
/// there and says so.
#[tokio::test]
async fn a_probe_carries_five_thousand_choices_and_never_cuts_quietly() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let path = format!("/v1/agents/{agent}/presences:probe");
    let body = json!({"integration_id": w.integ, "connection": {"token": CANARY}});
    for (count, cut) in [(5_000_usize, false), (5_001, true)] {
        let mut answer = account(ACCOUNT);
        // 100 characters of two bytes each.
        let projects: Vec<Value> = (0..count)
            .map(|n| json!({"value": format!("PROJECT{n:04}"), "label": "é".repeat(100)}))
            .collect();
        answer["data"]["choices"] = json!({"projects": projects});
        let (reply, _) = tokio::join!(
            w.call(&w.owner, Method::POST, &path, Some(body.clone())),
            w.play(1, |_| answer.clone())
        );
        assert_eq!(reply.0, 200, "{count}");
        let got = reply.1["choices"]["projects"].as_array().unwrap();
        assert_eq!(got.len(), 5_000, "{count}");
        assert_eq!(got[4_999]["value"], "PROJECT4999");
        assert_eq!(
            reply.1["choices_truncated"]["projects"].as_bool(),
            cut.then_some(true),
            "{count}"
        );
    }
}

// ------------------------------------------------------------------ removal

#[tokio::test]
async fn the_connection_cannot_be_removed_while_a_presence_uses_it() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let (presence, connection) = w.attached(agent).await;
    let path = format!("/v1/connections/{connection}");
    let (s, v) = w.call(&w.owner, Method::DELETE, &path, None).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("connection_in_use")),
        "{v}"
    );
    assert_eq!(v["error"]["details"]["agent"]["name"], "rex", "{v}");
    assert_eq!(
        v["error"]["details"]["integration_label"], "git.test",
        "{v}"
    );
    // Detaching leaves the connection and its grants; the deprovision op carries no credential.
    let (s, _) = w
        .call(
            &w.owner,
            Method::DELETE,
            &format!("/v1/presences/{presence}"),
            None,
        )
        .await;
    assert_eq!(s, 204);
    assert_eq!(w.count("SELECT count(*) FROM app_connections").await, 1);
    assert_eq!(
        w.count("SELECT count(*) FROM grants WHERE connection_id IS NOT NULL")
            .await,
        1
    );
    let payload: Value =
        sqlx::query_scalar("SELECT payload FROM channel_ops WHERE kind='presence.deprovision'")
            .fetch_one(w.m.h.pool())
            .await
            .unwrap();
    assert!(payload.get("credentials_ref").is_none(), "{payload}");
    let claimed = w.play(1, |_| json!({"outcome": "ok", "data": {}})).await;
    assert!(claimed[0].get("credentials").is_none(), "{claimed:?}");
    let (s, _) = w.call(&w.owner, Method::DELETE, &path, None).await;
    assert_eq!(s, 204);
}

#[tokio::test]
async fn deleting_the_agent_or_the_workspace_takes_the_presence_with_it() {
    let w = world().await;
    let a = w.agent("rex").await;
    w.attached(a).await;
    let (s, v) = w
        .call(&w.owner, Method::DELETE, &format!("/v1/agents/{a}"), None)
        .await;
    assert_eq!(s, 204, "{v}");
    assert_eq!(w.count("SELECT count(*) FROM channel_presences").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM app_connections").await, 1);
    // A workspace delete removes the connection and the presence in one go.
    sqlx::query("DELETE FROM app_connections")
        .execute(w.m.h.pool())
        .await
        .unwrap();
    let b = w.agent("max").await;
    w.attached(b).await;
    let slug: String = sqlx::query_scalar("SELECT slug FROM workspaces WHERE id=$1")
        .bind(w.ws)
        .fetch_one(w.m.h.pool())
        .await
        .unwrap();
    let (s, v) = w
        .call(
            &w.admin,
            Method::DELETE,
            &format!("/v1/workspaces/{}", w.ws),
            Some(json!({"confirm": slug})),
        )
        .await;
    assert_eq!(s, 204, "{v}");
    assert_eq!(w.count("SELECT count(*) FROM channel_presences").await, 0);
}

#[tokio::test]
async fn only_a_built_in_connector_may_name_a_backing_connection() {
    let w = world().await;
    let (s, v) =
        w.m.admin(
            Method::POST,
            "/v1/admin/connectors",
            Some(json!({"id": "selfy", "display_name": "selfy"})),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    let tok = bearer(v["token"].as_str().unwrap());
    let mut man = manifest();
    man["package"]["id"] = json!("selfy");
    let (s, _, v) =
        w.m.h
            .send(
                Method::POST,
                "/v1/connector/register",
                &[("authorization", tok.as_str())],
                Some(json!({"manifest": man, "signature": w.m.sign(&man), "version": "1.0.0"})),
            )
            .await;
    assert_eq!(s, 400, "{v}");
    assert!(
        v.to_string()
            .contains("presence connections are reserved for built-in connectors"),
        "{v}"
    );
}

// ------------------------------------------------------------------ the rotation write-back

#[tokio::test]
async fn a_write_back_is_a_compare_and_set_by_the_owning_replica_and_audited() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let (presence, connection) = w.attached(agent).await;
    w.config().await;
    let mut listener = sqlx::postgres::PgListener::connect_with(w.m.h.pool())
        .await
        .unwrap();
    listener.listen("aurora_gateway_invalidate").await.unwrap();

    // A stale version: nothing changes and nothing is audited.
    let (s, v) = w.write_back(w.replica, connection, 7).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("stale_version")),
        "{v}"
    );
    assert_eq!(w.connection_state(connection).await, (1, None, None));
    assert_eq!(
        w.count("SELECT count(*) FROM audit_log WHERE action='connection.credential_rotate'")
            .await,
        0
    );
    // Another replica of the connector does not own the integration.
    let man = manifest();
    let b = bearer(&w.m.host_token);
    let (s, _, v) =
        w.m.h
            .send(
                Method::POST,
                "/v1/connector/register",
                &[
                    ("authorization", b.as_str()),
                    ("aurora-connector", "tracker"),
                ],
                Some(json!({"manifest": man, "signature": w.m.sign(&man), "version": "1.0.0"})),
            )
            .await;
    assert_eq!(s, 200, "{v}");
    let other: Uuid = v["replica_id"].as_str().unwrap().parse().unwrap();
    let (s, v) = w.write_back(other, connection, 1).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (403, Some("credential_target_forbidden")),
        "{v}"
    );
    // A failed audit insert changes nothing.
    for q in [
        "CREATE FUNCTION no_rotate_audit() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'audit down'; END $$",
        "CREATE TRIGGER no_rotate_audit BEFORE INSERT ON audit_log FOR EACH ROW \
         WHEN (NEW.action = 'connection.credential_rotate') EXECUTE FUNCTION no_rotate_audit()",
    ] {
        sqlx::query(q).execute(w.m.h.pool()).await.unwrap();
    }
    let (s, v) = w.write_back(w.replica, connection, 1).await;
    assert_eq!(s, 503, "{v}");
    assert_eq!(w.connection_state(connection).await, (1, None, None));
    sqlx::query("DROP TRIGGER no_rotate_audit ON audit_log")
        .execute(w.m.h.pool())
        .await
        .unwrap();

    let (s, v) = w.write_back(w.replica, connection, 1).await;
    assert_eq!((s, v["version"].as_i64()), (200, Some(2)), "{v}");
    let state = w.connection_state(connection).await;
    assert_eq!((state.0, state.1.as_deref()), (2, Some("automatic")));
    assert!(state.2.unwrap().starts_with("2027-06-01"));
    // The gateways are told to drop what they cached for it.
    let note = tokio::time::timeout(Duration::from_secs(5), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        note.payload().contains(&connection.to_string()),
        "{}",
        note.payload()
    );
    let row: (String, Option<String>, Value) = sqlx::query_as(
        "SELECT actor_kind, actor_label, metadata FROM audit_log \
         WHERE action='connection.credential_rotate'",
    )
    .fetch_one(w.m.h.pool())
    .await
    .unwrap();
    assert_eq!(
        (row.0.as_str(), row.1.as_deref()),
        ("connector", Some("tracker"))
    );
    assert_eq!(row.2["from_version"], 1);
    assert_eq!(row.2["to_version"], 2);
    assert!(!row.2.to_string().contains("rotated-token"));
    let served = w.served_presence(presence).await;
    assert_eq!(served["credentials"], json!({"token": "rotated-token-9"}));
    assert_eq!(served["credentials_version"], 2);
    assert!(!w.stored_text().await.contains("rotated-token"));
    // Detached: no presence points at it any more.
    let (s, _) = w
        .call(
            &w.owner,
            Method::DELETE,
            &format!("/v1/presences/{presence}"),
            None,
        )
        .await;
    assert_eq!(s, 204);
    let (s, v) = w.write_back(w.replica, connection, 2).await;
    assert_eq!(s, 403, "{v}");
}

/// The app's own probe reads the account of a rotated token before it replaces the stored one:
/// a token of another account, or one the platform does not accept, changes nothing.
#[tokio::test]
async fn a_rotated_token_of_another_account_is_refused() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let (presence, connection) = w.attached(agent).await;
    w.config().await;
    for (token, status, code) in [
        ("account:somebody@else.io", 422, "presence_account_mismatch"),
        ("nope", 422, "credentials_invalid"),
        ("boom", 503, "credential_check_failed"),
    ] {
        let (s, v) = w.write_token(w.replica, connection, 1, token).await;
        assert_eq!(
            (s, v["error"]["code"].as_str()),
            (status, Some(code)),
            "{token}: {v}"
        );
        assert!(!v.to_string().contains(token), "{v}");
        assert_eq!(w.connection_state(connection).await, (1, None, None));
    }
    assert_eq!(
        w.count("SELECT count(*) FROM audit_log WHERE action='connection.credential_rotate'")
            .await,
        0
    );
    assert_eq!(
        w.served_presence(presence).await["credentials"],
        json!({"token": CANARY})
    );
    // The same account's new token is stored.
    let own = format!("account:{ACCOUNT}");
    let (s, v) = w.write_token(w.replica, connection, 1, &own).await;
    assert_eq!((s, v["version"].as_i64()), (200, Some(2)), "{v}");
}

// ------------------------------------------------------------------ reports and expiry

/// The dashboard's "renewed automatically, next on …" date: the expiry minus the integration's
/// `rotate_days_before`, also for a member who cannot read the integration's settings.
#[tokio::test]
async fn the_connection_says_when_an_automatically_renewed_token_is_next_renewed() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let (presence, connection) = w.attached(agent).await;
    w.config().await;
    let report = async |token: Value| {
        let (s, v) = w
            .plane(
                w.replica,
                Method::POST,
                "/presence-report",
                Some(json!({"presence_id": presence, "token": token})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
    };
    // Neither a workspace's owner nor its member can read the integration, and so not its
    // settings.
    for who in [&w.owner, &w.member] {
        let (s, _) = w
            .call(
                who,
                Method::GET,
                &format!("/v1/channel-integrations/{}", w.integ),
                None,
            )
            .await;
        assert_eq!(s, 403);
    }
    let read = async || {
        let (s, v) = w
            .call(
                &w.owner,
                Method::GET,
                &format!("/v1/connections/{connection}"),
                None,
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v["token"].clone()
    };
    let configure = async |days: Value| {
        sqlx::query(
            "UPDATE channel_integrations SET config = config || jsonb_build_object(\
             'rotate_days_before', $2::jsonb) WHERE id=$1",
        )
        .bind(w.integ)
        .bind(days)
        .execute(w.m.h.pool())
        .await
        .unwrap();
    };
    let instant = |v: &Value| {
        chrono::DateTime::parse_from_rfc3339(v.as_str().unwrap_or_else(|| panic!("{v}")))
            .unwrap()
            .to_utc()
    };
    let at = |s: &str| instant(&json!(s));
    let automatic = json!({"expires_at": "2027-06-01T00:00:00Z", "renewal": "automatic"});
    report(automatic.clone()).await;
    // The connectors' own default is 30 days.
    assert_eq!(
        instant(&read().await["renews_at"]),
        at("2027-05-02T00:00:00Z")
    );
    configure(json!(10)).await;
    assert_eq!(
        instant(&read().await["renews_at"]),
        at("2027-05-22T00:00:00Z")
    );
    // A setting nobody can read as days never breaks the read: the default applies.
    for junk in [
        json!("soon"),
        json!(0),
        json!(100000),
        json!(2.5),
        json!([7]),
    ] {
        configure(junk.clone()).await;
        assert_eq!(
            instant(&read().await["renews_at"]),
            at("2027-05-02T00:00:00Z"),
            "{junk}"
        );
    }
    configure(json!(10)).await;
    // The same date wherever a `ConnectionToken` is returned.
    let (s, list) = w
        .call(
            &w.member,
            Method::GET,
            &format!("/v1/workspaces/{}/accounts", w.ws),
            None,
        )
        .await;
    assert_eq!(s, 200, "{list}");
    let row = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["token"].is_object())
        .unwrap_or_else(|| panic!("{list}"));
    assert_eq!(
        instant(&row["token"]["renews_at"]),
        at("2027-05-22T00:00:00Z")
    );
    assert!(!list.to_string().contains("rotate_days_before"), "{list}");

    report(json!({"expires_at": null, "renewal": "automatic"})).await;
    let token = read().await;
    assert!(
        token.get("renews_at").is_some_and(Value::is_null),
        "{token}"
    );
    report(
        json!({"expires_at": "2027-06-01T00:00:00Z", "renewal": "manual",
                  "reason": "refused"}),
    )
    .await;
    let token = read().await;
    assert!(
        token.get("renews_at").is_some_and(Value::is_null),
        "{token}"
    );
}

fn soon() -> String {
    (chrono::Utc::now() + chrono::Duration::days(10)).to_rfc3339()
}

#[tokio::test]
async fn a_report_writes_only_a_change_and_slows_the_presence() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let (presence, connection) = w.attached(agent).await;
    w.config().await;
    let body = json!({"presence_id": presence,
        "token": {"expires_at": "2027-03-01T00:00:00Z", "renewal": "manual", "reason": "refused"},
        "poll": {"state": "slowed", "interval_secs": 120}});
    let (s, v) = w
        .plane(
            w.replica,
            Method::POST,
            "/presence-report",
            Some(body.clone()),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let xmin = "SELECT xmin::text::int8 FROM app_connections LIMIT 1";
    let (before, state) = (w.count(xmin).await, w.connection_state(connection).await);
    assert_eq!(state.1.as_deref(), Some("manual"));
    let generation: i64 = w
        .count("SELECT home_sync_generation::int8 FROM agents WHERE handle='rex'")
        .await;
    let (s, _) = w
        .plane(w.replica, Method::POST, "/presence-report", Some(body))
        .await;
    assert_eq!(s, 200);
    assert_eq!(
        w.count(xmin).await,
        before,
        "an unchanged report writes nothing"
    );
    assert_eq!(
        w.count("SELECT home_sync_generation::int8 FROM agents WHERE handle='rex'")
            .await,
        generation
    );
    // A slowed presence keeps its token and still receives.
    let served = w.served_presence(presence).await;
    assert!(served.get("credentials").is_some(), "{served}");
    let (_, list) = w
        .call(
            &w.owner,
            Method::GET,
            &format!("/v1/agents/{agent}/presences"),
            None,
        )
        .await;
    assert_eq!(list["items"][0]["poll"], "slowed", "{list}");
    assert_eq!(list["items"][0]["status_reason"], "poll_slowed", "{list}");
    let (s, v) = w
        .plane(
            w.replica,
            Method::POST,
            "/presence-report",
            Some(
                json!({"presence_id": presence, "poll": {"state": "normal", "interval_secs": 30}}),
            ),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        w.count(
            "SELECT count(*) FROM channel_presences WHERE status='active' AND status_reason IS NULL"
        )
        .await,
        1
    );
}

/// A rotation whose new token could not be stored: the stored one is no longer the account's
/// working token, whatever its expiry date says. The owners are asked to replace it at once, by
/// one e-mail, until a new token is stored; the date stays the true one.
#[tokio::test]
async fn an_unsaved_rotation_asks_for_a_new_token_at_once_and_mails_once() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let (presence, connection) = w.attached(agent).await;
    w.config().await;
    let feed = format!("/v1/workspaces/{}/attention", w.ws);
    let items = async || {
        let (s, v) = w.call(&w.owner, Method::GET, &feed, None).await;
        assert_eq!(s, 200, "{v}");
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["kind"] == "account_expiring")
            .cloned()
            .collect::<Vec<_>>()
    };
    let report = async |token: Value| {
        let (s, v) = w
            .plane(
                w.replica,
                Method::POST,
                "/presence-report",
                Some(json!({"presence_id": presence, "token": token})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
    };
    let far = (chrono::Utc::now() + chrono::Duration::days(300)).to_rfc3339();
    let unsaved = |expires: Value| json!({"expires_at": expires, "renewal": "manual", "reason": "unsaved_rotation"});
    let sweep = async || {
        let mail = aurora_api::domains::attachments::sweep::QuotaMail {
            mailer: w.m.h.mail.clone(),
            external_url: "https://aurora.test".into(),
        };
        aurora_api::jobs::sweep_token_expiry(w.m.h.pool(), Some(&mail))
            .await
            .unwrap()
    };
    w.m.h.mail.clear();
    report(unsaved(json!(far))).await;

    // Now, although the date is most of a year away.
    let now = items().await;
    assert_eq!(now.len(), 1, "{now:?}");
    let label: String = sqlx::query_scalar("SELECT label FROM app_connections WHERE id=$1")
        .bind(connection)
        .fetch_one(w.m.h.pool())
        .await
        .unwrap();
    let title = format!("The {label} token must be replaced");
    assert_eq!(now[0]["title"], title.as_str(), "{now:?}");
    assert_eq!(
        now[0]["detail"],
        "A new token couldn't be saved. rex stops answering on git.test when its connector \
         restarts. Paste a new token now."
    );
    assert_eq!(now[0]["action"]["label"], "Replace token");
    // One e-mail, at once.
    let sent = w.m.h.mail.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        (sent[0].to.as_str(), sent[0].subject.as_str()),
        ("owner@x.io", title.as_str())
    );
    // The stored date is what the platform said, nothing made up.
    let stored: (Option<chrono::DateTime<chrono::Utc>>, Option<String>) = sqlx::query_as(
        "SELECT token_expires_at, token_renewal_reason FROM app_connections WHERE id=$1",
    )
    .bind(connection)
    .fetch_one(w.m.h.pool())
    .await
    .unwrap();
    assert_eq!(
        stored.0.map(|d| d.timestamp()),
        Some(
            chrono::DateTime::parse_from_rfc3339(&far)
                .unwrap()
                .timestamp()
        )
    );
    assert_eq!(stored.1.as_deref(), Some("unsaved_rotation"));

    // Never a second one: not for the next report, another date (near enough for the expiry
    // warning, or none), a report that says otherwise, or the daily pass. Only a new token ends
    // it.
    report(unsaved(json!(far))).await;
    report(unsaved(json!(soon()))).await;
    sweep().await;
    report(unsaved(Value::Null)).await;
    report(json!({"expires_at": far, "renewal": "automatic"})).await;
    sweep().await;
    assert_eq!(w.m.h.mail.sent().len(), 1, "{:?}", w.m.h.mail.sent());
    assert_eq!(items().await[0]["title"], title.as_str());

    // The connector's write-back gets through after all: the item goes.
    let (s, v) = w.write_back(w.replica, connection, 1).await;
    assert_eq!(s, 200, "{v}");
    assert!(items().await.is_empty());
    // It happens again, a new event with its own e-mail, and this time a person pastes a token.
    report(unsaved(Value::Null)).await;
    assert_eq!(items().await.len(), 1, "no date at all");
    assert_eq!(w.m.h.mail.sent().len(), 2);
    let (s, v) = w
        .call(
            &w.owner,
            Method::POST,
            "/v1/apps/pingapp/connect",
            Some(
                json!({"scope": "workspace", "workspace_id": w.ws, "method_id": "token",
                        "fields": {"access_token": "pasted-by-a-person"},
                        "reconnect_connection_id": connection}),
            ),
        )
        .await;
    assert!(s == 200 || s == 201, "{s} {v}");
    assert!(items().await.is_empty());
    let left: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT token_renewal_reason, token_expires_at::text FROM app_connections WHERE id=$1",
    )
    .bind(connection)
    .fetch_one(w.m.h.pool())
    .await
    .unwrap();
    assert_eq!(left, (None, None), "nothing is known of the new token yet");
    sweep().await;
    assert_eq!(w.m.h.mail.sent().len(), 2);
}

#[tokio::test]
async fn a_token_about_to_expire_asks_for_attention_and_mails_once() {
    let w = world().await;
    let agent = w.agent("rex").await;
    let (presence, _) = w.attached(agent).await;
    w.config().await;
    let report = |renewal: &'static str, expires: String| json!({"presence_id": presence, "token": {"expires_at": expires, "renewal": renewal}});
    let feed = format!("/v1/workspaces/{}/attention", w.ws);
    let kinds = |v: &Value| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["kind"] == "account_expiring")
            .cloned()
            .collect::<Vec<_>>()
    };
    // Renewed automatically: nothing to do.
    let (s, v) = w
        .plane(
            w.replica,
            Method::POST,
            "/presence-report",
            Some(report("automatic", soon())),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let (_, v) = w.call(&w.owner, Method::GET, &feed, None).await;
    assert!(kinds(&v).is_empty(), "{v}");

    let expires = soon();
    w.plane(
        w.replica,
        Method::POST,
        "/presence-report",
        Some(report("manual", expires)),
    )
    .await;
    let (_, v) = w.call(&w.owner, Method::GET, &feed, None).await;
    let items = kinds(&v);
    assert_eq!(items.len(), 1, "{v}");
    assert!(
        items[0]["title"]
            .as_str()
            .unwrap()
            .ends_with("token expires on ")
            || items[0]["title"]
                .as_str()
                .unwrap()
                .contains("token expires on "),
        "{v}"
    );
    assert_eq!(
        items[0]["detail"],
        "rex stops answering on git.test then. Paste a new token before it expires."
    );
    assert_eq!(items[0]["action"]["label"], "Replace token");
    let (_, v) = w.call(&w.member, Method::GET, &feed, None).await;
    assert!(kinds(&v)[0]["action"].is_null(), "{v}");
    assert!(
        kinds(&v)[0]["detail"]
            .as_str()
            .unwrap()
            .ends_with("Ask a workspace owner."),
        "{v}"
    );

    // One e-mail per expiry date, even from two replicas at once.
    let mail = aurora_api::domains::attachments::sweep::QuotaMail {
        mailer: w.m.h.mail.clone(),
        external_url: "https://aurora.test".into(),
    };
    w.m.h.mail.clear();
    let (a, b) = tokio::join!(
        aurora_api::jobs::sweep_token_expiry(w.m.h.pool(), Some(&mail)),
        aurora_api::jobs::sweep_token_expiry(w.m.h.pool(), Some(&mail))
    );
    assert_eq!(a.unwrap() + b.unwrap(), 1);
    let sent = w.m.h.mail.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].to, "owner@x.io");
    assert!(
        sent[0].subject.contains("token expires on"),
        "{}",
        sent[0].subject
    );
    assert_eq!(
        aurora_api::jobs::sweep_token_expiry(w.m.h.pool(), Some(&mail))
            .await
            .unwrap(),
        0
    );
    // A new expiry date is a new warning.
    let next = (chrono::Utc::now() + chrono::Duration::days(5)).to_rfc3339();
    w.plane(
        w.replica,
        Method::POST,
        "/presence-report",
        Some(report("manual", next)),
    )
    .await;
    assert_eq!(
        aurora_api::jobs::sweep_token_expiry(w.m.h.pool(), Some(&mail))
            .await
            .unwrap(),
        1
    );
    let _ = (w.owner_id, hd);
}
