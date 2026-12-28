//! (P6-GL2-4A, C-1260..C-1267, SEC-202, SEC-203) Role grants, the levels and `default: off`, the
//! organization's limit by role, the effective view. The package is the Phase 6 fixture
//! `plugins/fixtures/fixture-fallbacks`: a read family, an "Other reads" tool that is off by
//! default, a merge and a note, and "Other changes" that always asks; roles `reader` and `changer`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common::*;
use crate::plugins_lifecycle::setup;
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) const YAML: &str =
    include_str!("../../../../plugins/fixtures/fixture-fallbacks/plugin.yaml");
pub(crate) const FALLBACK_TESTS: &[u8] =
    include_bytes!("../../../../plugins/fixtures/fixture-fallbacks/tests/fallbacks.yaml");
pub(crate) const SETUP_DOC: &[u8] =
    include_bytes!("../../../../plugins/fixtures/fixture-fallbacks/docs/setup.md");

pub(crate) const HOST: &str = "api.store.example.test";

pub(crate) struct W {
    pub(crate) h: Harness,
    pub(crate) org: Uuid,
    pub(crate) ws: Uuid,
    pub(crate) owner: String,
    pub(crate) agent: Uuid,
}

/// An organization with an owner, a workspace, one BYO agent and the fixture package installed.
pub(crate) async fn world() -> W {
    let w = world_without_package().await;
    {
        let a = setup(&w.h).await;
        // The harness trusts the signing key as publisher `acme`.
        let yaml = YAML.replace("publisher: fixtures", "publisher: acme");
        a.install_with(
            &yaml,
            &[
                ("tests/fallbacks.yaml", FALLBACK_TESTS),
                ("docs/setup.md", SETUP_DOC),
            ],
        )
        .await;
        a.install(PLAIN).await;
    }
    w
}

/// An app that declares no roles.
const PLAIN: &str = r#"package: { id: plain, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: acme, name: P }
apps:
  - about: { id: plain_app, name: Plain, description: D, category: dev }
    credentials: [ { name: api_token, secret: true } ]
    connect:
      - id: api_key
        kind: fields
        fields: [ { name: api_token, label: T, type: secret, required: true } ]
    tools:
      read:
        items:
          - { id: list_items, name: List, host: api.plain.example, path: /items, methods: [GET] }
      write:
        items:
          - { id: create_item, name: Create, host: api.plain.example, path: /items, methods: [POST] }
    hosts:
      - match: { host: "api.plain.example" }
        inject:
          - bearer: "{credentials.api_token}"
"#;

/// The same world, nothing installed.
pub(crate) async fn world_without_package() -> W {
    let h = Harness::new().await;
    let org = h.org().await;
    let ws = h.workspace(org).await;
    let o = h.user("owner@x.io", false).await;
    h.member(org, o, "owner", "active").await;
    h.bind_ws(ws, o, "owner").await;
    let (_, ot) = h.good_session(o).await;
    let agent = h.byo_agent(org, ws, "bot", "Bot").await;
    W {
        h,
        org,
        ws,
        owner: cookie(&ot),
        agent,
    }
}

impl W {
    pub(crate) async fn call(&self, m: Method, uri: &str, body: Option<Value>) -> (u16, Value) {
        self.h.call(&self.owner, m, uri, body).await
    }

    /// An organization-level account of the app.
    pub(crate) async fn conn(&self) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref, access) VALUES ($1,$2,NULL,'store-demo','fixture-fallbacks','1.0.0','Store','active','x','write')")
            .bind(id).bind(self.org).execute(self.h.pool()).await.unwrap();
        id
    }

    pub(crate) fn gurl(&self, conn: Uuid) -> String {
        format!("/v1/agents/{}/grants/connections/{conn}", self.agent)
    }

    pub(crate) async fn put_grant(&self, conn: Uuid, body: Value) -> (u16, Value) {
        self.call(Method::PUT, &self.gurl(conn), Some(body)).await
    }

    pub(crate) async fn sim(&self, method: &str, path: &str) -> Value {
        let (s, v) = self
            .call(
                Method::POST,
                &format!("/v1/workspaces/{}/policy/simulate", self.ws),
                Some(json!({
                    "agent_id": self.agent,
                    "method": method,
                    "url": format!("https://{HOST}{path}"),
                    "body": null,
                })),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v
    }
}

/// The request "Other reads" takes: a read no named route reaches.
const OTHER_READ: &str = "/api/v4/users";
const MERGE: &str = "/api/v4/things/5/merge";
const NOTE_READ: &str = "/api/v4/things/5/notes";
const OTHER_CHANGE: &str = "/api/v4/projects";

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_owned()).collect()
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or_default()
}

impl W {
    async fn patch_conn(&self, conn: Uuid, body: Value) -> (u16, Value) {
        self.call(
            Method::PATCH,
            &format!("/v1/connections/{conn}"),
            Some(body),
        )
        .await
    }

    async fn plain_conn(&self) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref, access) VALUES ($1,$2,NULL,'plain_app','plain','1.0.0','Plain','active','x','write')")
            .bind(id).bind(self.org).execute(self.h.pool()).await.unwrap();
        id
    }

    async fn role(&self, conn: Uuid, role: &str, ask_changes: bool, allow: &[&str]) -> Value {
        let (st, v) = self
            .put_grant(
                conn,
                json!({"mode": "role", "role_id": role, "ask_changes": ask_changes, "allow_tools": allow}),
            )
            .await;
        assert_eq!(st, 200, "{v}");
        v
    }

    async fn derived_names(&self, conn: Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT d.rule->>'name' FROM derived_rules d JOIN grants g ON g.id = d.source_id \
             WHERE d.source_kind = 'grant' AND g.agent_id = $1 AND g.connection_id = $2 ORDER BY d.ordinal",
        )
        .bind(self.agent)
        .bind(conn)
        .fetch_all(self.h.pool())
        .await
        .unwrap()
    }

    async fn stored_grant(
        &self,
        conn: Uuid,
    ) -> (String, Vec<String>, Option<String>, Option<bool>) {
        sqlx::query_as(
            "SELECT mode, allow_tools, role_id, ask_changes FROM grants WHERE agent_id = $1 AND connection_id = $2",
        )
        .bind(self.agent)
        .bind(conn)
        .fetch_one(self.h.pool())
        .await
        .unwrap()
    }

    async fn sim_body(&self, method: &str, path: &str) -> (String, Option<String>) {
        let v = self.sim(method, path).await;
        (
            v["verdict"].as_str().unwrap().to_owned(),
            v["app"]["tool_id"].as_str().map(str::to_owned),
        )
    }
}

#[tokio::test]
async fn every_validation_of_a_role_grant_has_its_code() {
    let w = world().await;
    let c = w.conn().await;
    let (st, v) = w
        .put_grant(c, json!({"mode":"role","role_id":"nope"}))
        .await;
    assert_eq!((st, code(&v)), (422, "role_unknown"), "{v}");
    assert_eq!(v["error"]["details"]["role_id"], "nope");
    let plain = w.plain_conn().await;
    let (st, v) = w
        .put_grant(plain, json!({"mode":"role","role_id":"reader"}))
        .await;
    assert_eq!((st, code(&v)), (422, "roles_not_supported"), "{v}");
    for (body, reason) in [
        (json!({"mode":"role"}), "role_missing"),
        (
            json!({"mode":"role","role_id":"reader","ask_tools":["merge"]}),
            "ask_tools_not_empty",
        ),
        // `merge` is not a tool of the Reader role.
        (
            json!({"mode":"role","role_id":"reader","allow_tools":["merge"]}),
            "exception_not_allowed",
        ),
        // A tool that always asks is never an exception.
        (
            json!({"mode":"role","role_id":"changer","allow_tools":["other_changes"]}),
            "exception_not_allowed",
        ),
        // A read tool is not an exception either: only changes are.
        (
            json!({"mode":"role","role_id":"changer","allow_tools":["read_things"]}),
            "exception_not_allowed",
        ),
    ] {
        let (st, v) = w.put_grant(c, body.clone()).await;
        assert_eq!((st, code(&v)), (422, "role_grant_invalid"), "{body}: {v}");
        assert_eq!(v["error"]["details"]["reason"], reason, "{body}: {v}");
    }
    // Allowed is never saved for a tool that always asks, in a custom grant either.
    let (st, v) = w
        .put_grant(
            c,
            json!({"mode":"custom","allow_tools":["other_changes"],"ask_tools":[]}),
        )
        .await;
    assert_eq!((st, code(&v)), (422, "tool_always_asks"), "{v}");
    assert_eq!(v["error"]["details"]["tool_id"], "other_changes");
    // A role and a level together are refused.
    let (st, v) = w
        .put_grant(c, json!({"mode":"role","role_id":"reader","level":"ask"}))
        .await;
    assert_eq!(st, 422, "{v}");
    // Nothing was written by any refusal.
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM grants WHERE agent_id = $1")
            .bind(w.agent)
            .fetch_one(w.h.pool())
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn a_role_compiles_by_role_ask_choice_and_tool_kind() {
    let w = world().await;
    let c = w.conn().await;

    // Reader: reads only, whatever the ask choice.
    for ask in [true, false] {
        let v = w.role(c, "reader", ask, &[]).await;
        assert_eq!(v["mode"], "role");
        assert_eq!(v["role"]["name"], "Reader", "{v}");
        assert_eq!(v["compiled"]["allow_tools"], json!(["read_things"]), "{v}");
        assert_eq!(v["compiled"]["ask_tools"], json!([]), "{v}");
        assert_eq!(w.sim_body("PUT", MERGE).await.0, "block");
        assert_eq!(w.sim_body("GET", NOTE_READ).await.0, "allow");
    }

    // Changer, Ask before changes: the role's changes ask first.
    let v = w.role(c, "changer", true, &[]).await;
    assert_eq!(v["compiled"]["allow_tools"], json!(["read_things"]), "{v}");
    assert_eq!(v["compiled"]["ask_tools"], json!(["merge", "notes"]), "{v}");
    assert_eq!(
        w.derived_names(c).await,
        [
            "Changer: allowed",
            "Changer: asks first",
            "Changer: everything else is blocked"
        ]
        .map(str::to_owned)
        .to_vec()
    );
    assert_eq!(w.sim_body("PUT", MERGE).await.0, "needs_approval");
    // Without asking, the role's changes are allowed.
    let v = w.role(c, "changer", false, &[]).await;
    assert_eq!(
        v["compiled"]["allow_tools"],
        json!(["read_things", "merge", "notes"]),
        "{v}"
    );
    assert_eq!(w.sim_body("PUT", MERGE).await.0, "allow");
    // An exception: one change of the role allowed under Ask before changes.
    let v = w.role(c, "changer", true, &["merge"]).await;
    assert_eq!(
        (&v["compiled"]["allow_tools"], &v["compiled"]["ask_tools"]),
        (&json!(["read_things", "merge"]), &json!(["notes"])),
        "{v}"
    );
    assert_eq!(
        w.stored_grant(c).await,
        (
            "role".to_owned(),
            s(&["merge"]),
            Some("changer".into()),
            Some(true)
        )
    );
    assert_eq!(w.sim_body("PUT", MERGE).await.0, "allow");

    // What no role lists stays out under every role and choice: the tool that always asks is
    // blocked, and "Other reads" is off.
    for ask in [true, false] {
        w.role(c, "changer", ask, &[]).await;
        assert_eq!(w.sim_body("POST", OTHER_CHANGE).await.0, "block");
        assert_eq!(w.sim_body("GET", OTHER_READ).await.0, "block");
    }
}

#[tokio::test]
async fn the_limit_by_role_refuses_at_save_and_lowers_with_the_limit() {
    let w = world().await;
    let c = w.conn().await;
    let patch = |body: Value| w.patch_conn(c, body);
    // The limit names a role of the app.
    let (st, v) = patch(json!({"max_role_id": "nope"})).await;
    assert_eq!((st, code(&v)), (422, "role_unknown"), "{v}");
    let plain = w.plain_conn().await;
    let (st, v) = w
        .call(
            Method::PATCH,
            &format!("/v1/connections/{plain}"),
            Some(json!({"max_role_id": "reader"})),
        )
        .await;
    assert_eq!((st, code(&v)), (422, "roles_not_supported"), "{v}");

    // A grant above the limit is refused at save, naming both roles.
    let (st, v) = patch(json!({"max_role_id": "reader"})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["max_role_id"], "reader", "{v}");
    let (st, v) = w
        .put_grant(
            c,
            json!({"mode":"role","role_id":"changer","ask_changes":true}),
        )
        .await;
    assert_eq!((st, code(&v)), (422, "above_account_limit"), "{v}");
    assert_eq!(v["error"]["details"]["limit_role_id"], "reader", "{v}");
    assert_eq!(v["error"]["details"]["role_id"], "changer", "{v}");
    w.role(c, "reader", true, &[]).await;
    let (_, accounts) = w
        .call(
            Method::GET,
            &format!("/v1/workspaces/{}/accounts", w.ws),
            None,
        )
        .await;
    let acc = accounts["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["ref"]["id"] == c.to_string())
        .unwrap();
    let roles: Vec<&str> = acc["roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        ["reader"],
        "the account offers only the roles under its limit: {acc}"
    );

    // Lowering: with no limit a Changer grant (with an exception) is saved; a limit of Reader
    // lowers it in the same transaction, and the preview says so first.
    let (st, v) = patch(json!({"max_role_id": null})).await;
    assert_eq!(st, 200, "{v}");
    w.role(c, "changer", true, &["merge"]).await;
    let (st, v) = w
        .call(
            Method::GET,
            &format!("/v1/connections/{c}/limit-preview?max_role_id=reader"),
            None,
        )
        .await;
    assert_eq!(st, 200, "{v}");
    let low = &v["lowered"][0];
    assert_eq!(
        (&low["from"], &low["to"]),
        (&json!("Changer"), &json!("Reader")),
        "{v}"
    );
    assert_eq!(
        w.stored_grant(c).await.2.as_deref(),
        Some("changer"),
        "a preview writes nothing"
    );
    let (st, v) = patch(json!({"max_role_id": "reader"})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(
        w.stored_grant(c).await,
        ("role".to_owned(), vec![], Some("reader".into()), Some(true)),
        "the role is the widest the limit allows and the exception it no longer lists is gone"
    );
    let via: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'grant.create' AND metadata->>'via' = 'limit' AND org_id = $1",
    )
    .bind(w.org)
    .fetch_one(w.h.pool())
    .await
    .unwrap();
    assert_eq!(via, 1);
    assert_eq!(w.sim_body("PUT", MERGE).await.0, "block");

    // The grant says who lowered it; a person's save clears it.
    let marker = |v: &Value| v["connections"].as_array().and_then(|a| a.first()).cloned();
    let (st, list) = w
        .call(Method::GET, &format!("/v1/agents/{}/grants", w.agent), None)
        .await;
    assert_eq!(st, 200, "{list}");
    let g = marker(&list).unwrap_or_else(|| panic!("no grant listed: {list}"));
    let (org_name,): (String,) = sqlx::query_as("SELECT name FROM organizations WHERE id = $1")
        .bind(w.org)
        .fetch_one(w.h.pool())
        .await
        .unwrap();
    assert_eq!(g["lowered_by_limit"]["org_name"], json!(org_name), "{g}");
    assert!(g["lowered_by_limit"]["at"].is_string(), "{g}");
    let v = w.role(c, "reader", true, &[]).await;
    assert_eq!(v["lowered_by_limit"], Value::Null, "{v}");
    let (_, list) = w
        .call(Method::GET, &format!("/v1/agents/{}/grants", w.agent), None)
        .await;
    assert_eq!(
        marker(&list).unwrap()["lowered_by_limit"],
        Value::Null,
        "{list}"
    );
}

#[tokio::test]
async fn the_effective_view_has_one_decision_per_tool_and_agrees_with_the_access_table() {
    let w = world().await;
    let c = w.conn().await;
    w.role(c, "changer", true, &[]).await;
    let (st, acc) = w
        .call(
            Method::GET,
            &format!("/v1/agents/{}/apps/store-demo/access", w.agent),
            None,
        )
        .await;
    assert_eq!(st, 200, "{acc}");
    let tools = acc["accounts"][0]["tools"].as_array().unwrap();
    let mut ids: Vec<&str> = tools
        .iter()
        .map(|t| t["tool_id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        [
            "merge",
            "notes",
            "other_changes",
            "other_reads",
            "read_things"
        ],
        "one entry per tool, never per route"
    );
    let tool = |id: &str| tools.iter().find(|t| t["tool_id"] == id).unwrap();
    assert_eq!(tool("read_things")["decision"], "allow");
    assert_eq!(tool("merge")["decision"], "ask");
    assert_eq!(tool("other_reads")["decision"], "block");
    assert_eq!(tool("other_reads")["default"], "off");
    assert_eq!(tool("other_changes")["decision"], "block");
    assert_eq!(tool("other_changes")["approval"], "always");
    // Under a role the grant's own block of everything else decides; the words of the package
    // appear where the package decides, which is a full grant.
    let (st, _) = w.put_grant(c, json!({"level": "act"})).await;
    assert_eq!(st, 200);
    let (_, full) = w
        .call(
            Method::GET,
            &format!("/v1/agents/{}/apps/store-demo/access", w.agent),
            None,
        )
        .await;
    let ft = |id: &str| {
        full["accounts"][0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["tool_id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(ft("other_reads")["decision"], "block");
    assert_eq!(
        ft("other_reads")["reason"]["label"],
        "Off until someone turns it on."
    );
    assert_eq!(ft("other_changes")["decision"], "ask");
    assert_eq!(
        ft("other_changes")["reason"]["label"],
        "A person always decides this."
    );
    w.role(c, "changer", true, &[]).await;
    // The routes of a tool come with the tool; none carries a decision of its own, since no rule,
    // grant or role can make two routes of one tool differ.
    assert_eq!(tool("other_changes")["routes"].as_array().unwrap().len(), 2);
    assert_eq!(tool("notes")["routes"].as_array().unwrap().len(), 1);
    for t in tools {
        for r in t["routes"].as_array().unwrap() {
            assert!(
                r.get("decision").is_none() && r.get("reason").is_none(),
                "{r}"
            );
        }
    }
    // The access table and the effective view agree for every tool.
    let (_, e) = w
        .call(
            Method::GET,
            &format!("/v1/agents/{}/effective", w.agent),
            None,
        )
        .await;
    let mut n = 0;
    for et in e["tools"].as_array().unwrap() {
        let want = match et["decision"].as_str().unwrap() {
            "needs_approval" => "ask",
            other => other,
        };
        assert_eq!(
            tool(et["tool_id"].as_str().unwrap())["decision"],
            want,
            "{et}"
        );
        n += 1;
    }
    assert_eq!(n, 5, "{e}");
    // A read-only account is a technical limit no person decides per tool: the tool and its
    // routes still agree, and the reason says why.
    sqlx::query("UPDATE app_connections SET access = 'read', limit_level = 'read' WHERE id = $1")
        .bind(c)
        .execute(w.h.pool())
        .await
        .unwrap();
    let (_, acc) = w
        .call(
            Method::GET,
            &format!("/v1/agents/{}/apps/store-demo/access", w.agent),
            None,
        )
        .await;
    let merge = acc["accounts"][0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tool_id"] == "merge")
        .unwrap();
    assert_eq!(merge["decision"], "block", "{merge}");
    assert!(merge["reason"].is_object(), "{merge}");
}

/// A held request of the agent's for `tool`, as the gateway leaves it.
async fn held(w: &W, conn: Uuid, tool: &str) -> Uuid {
    held_under(w, conn, tool, "Changer: asks first").await
}

#[tokio::test]
async fn lowering_the_limit_that_removes_a_grant_ends_its_pending_approvals() {
    let w = world().await;
    let c = w.conn().await;
    let (st, v) = w
        .put_grant(c, json!({"mode": "custom", "ask_tools": ["merge"]}))
        .await;
    assert_eq!(st, 200, "{v}");
    let rule: String = sqlx::query_scalar(
        "SELECT d.rule->>'name' FROM derived_rules d JOIN grants g ON g.id = d.source_id \
         WHERE d.source_kind = 'grant' AND g.agent_id = $1 AND d.rule->>'name' LIKE '%(ask)'",
    )
    .bind(w.agent)
    .fetch_one(w.h.pool())
    .await
    .unwrap();
    let id = held_under(&w, c, "merge", &rule).await;
    let status = || async {
        sqlx::query_scalar::<_, String>("SELECT status FROM approvals WHERE id = $1")
            .bind(id)
            .fetch_one(w.h.pool())
            .await
            .unwrap()
    };
    assert_eq!(status().await, "pending");
    // A grant of nothing but a change has nothing left under Read only: it is removed.
    let (st, v) = w.patch_conn(c, json!({"limit": "read"})).await;
    assert_eq!(st, 200, "{v}");
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM grants WHERE agent_id = $1")
        .bind(w.agent)
        .fetch_one(w.h.pool())
        .await
        .unwrap();
    assert_eq!(left, 0);
    assert_eq!(status().await, "abandoned");
}

/// A pending approval under the named rule, written by the function the gateway holds with.
async fn held_under(w: &W, conn: Uuid, tool: &str, rule_name: &str) -> Uuid {
    let conv = w.h.conversation(w.agent, w.ws, "api").await;
    let gw = w.h.gateway_instance().await;
    let id = Uuid::now_v7();
    let rule: Uuid = sqlx::query_scalar(
        "SELECT d.logical_id FROM derived_rules d JOIN grants g ON g.id = d.source_id \
         WHERE d.source_kind = 'grant' AND g.agent_id = $1 AND d.rule->>'name' = $2",
    )
    .bind(w.agent)
    .bind(rule_name)
    .fetch_one(w.h.pool())
    .await
    .unwrap();
    let row = aurora_db::repo::gateway::NewApproval {
        id,
        org_id: w.org,
        workspace_id: w.ws,
        agent_id: w.agent,
        conversation_id: Some(conv),
        turn_id: None,
        gateway_instance_id: gw,
        method: "PUT".to_owned(),
        host: "api.store.example.test".to_owned(),
        path: "/api/v4/things/5/merge".to_owned(),
        connection_id: Some(conn),
        app_id: Some("store-demo".to_owned()),
        tool_id: Some(tool.to_owned()),
        route_id: Some(tool.to_owned()),
        rule_logical_id: Some(rule),
        rule_name: Some(rule_name.to_owned()),
        summary: json!({
            "title": "merge a thing", "fields": [], "text": null, "link": null, "group": null,
            "source": "template",
        }),
        batch_id: None,
        batch_label: None,
        batch_total: None,
        context_label: None,
        timeout_secs: 300.0,
    };
    aurora_db::repo::gateway::insert_approval(w.h.pool(), &row)
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn always_allow_on_a_role_grant_allows_the_tool_never_one_that_always_asks() {
    let w = world().await;
    let c = w.conn().await;
    w.role(c, "changer", true, &[]).await;
    let id = held(&w, c, "merge").await;
    let (st, v) = w
        .call(
            Method::POST,
            &format!("/v1/approvals/{id}/decision"),
            Some(json!({"decision": "approve", "always": true})),
        )
        .await;
    assert_eq!(st, 200, "{v}"); // (see the error body when this fails)
    assert_eq!(v["always_applied"]["tool"]["id"], "merge", "{v}");
    assert_eq!(v["always_applied"]["covers"], "Merge a thing", "{v}");
    // The grant stays a role grant with the tool as an exception; the tool, not the one route
    // that was asked about, is allowed now.
    assert_eq!(
        w.stored_grant(c).await,
        (
            "role".to_owned(),
            s(&["merge"]),
            Some("changer".into()),
            Some(true)
        )
    );
    assert_eq!(w.sim_body("PUT", MERGE).await.0, "allow");
    // A tool that always asks has no Always allow.
    let id = held(&w, c, "other_changes").await;
    let (st, v) = w
        .call(
            Method::POST,
            &format!("/v1/approvals/{id}/decision"),
            Some(json!({"decision": "approve", "always": true})),
        )
        .await;
    assert_eq!((st, code(&v)), (422, "always_not_available"), "{v}");
}

#[tokio::test]
async fn no_level_switches_other_reads_on() {
    let w = world().await;
    let c = w.conn().await;
    for level in ["read", "ask", "act"] {
        let (s, v) = w.put_grant(c, json!({"level": level})).await;
        assert_eq!(s, 200, "{level}: {v}");
        // The tool is never named by a level, so nothing allows it.
        let stored = sqlx::query_as::<_, (Vec<String>, Vec<String>)>(
            "SELECT allow_tools, ask_tools FROM grants WHERE agent_id = $1 AND connection_id = $2",
        )
        .bind(w.agent)
        .bind(c)
        .fetch_one(w.h.pool())
        .await
        .unwrap();
        for list in [&stored.0, &stored.1] {
            assert!(
                !list.contains(&"other_reads".to_owned()),
                "{level}: {stored:?}"
            );
        }
        // A tool that always asks is never in the allow list.
        assert!(
            !stored.0.contains(&"other_changes".to_owned()),
            "{level}: {stored:?}"
        );
        let v = w.sim("GET", OTHER_READ).await;
        assert_eq!(v["verdict"], "block", "{level}: {v}");
        assert_eq!(v["app"]["tool_id"], "other_reads", "{level}: {v}");
        // Under a full grant nothing else blocks it, so the default decides; under a level the
        // grant's own "block rest" rule blocks what it does not name.
        if level == "act" {
            assert!(
                v["trace"]["workspace"]["considered"]
                    .to_string()
                    .contains("tool_default_off"),
                "{level}: {v}"
            );
        }
    }
}

/// (P6-GL2-4C, C-1259) `GET /v1/apps/{app}` lists the roles the active version declares,
/// narrowest first, and an app without roles lists none.
#[tokio::test]
async fn app_detail_lists_the_declared_roles_and_none_without() {
    let w = world().await;
    let (s, v) = w.call(Method::GET, "/v1/apps/store-demo", None).await;
    assert_eq!(s, 200, "{v}");
    let ids: Vec<&str> = v["roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["reader", "changer"], "{v}");
    let changer = &v["roles"][1];
    assert!(changer["name"].is_string() && changer["description"].is_string());
    assert!(!changer["tools"].as_array().unwrap().is_empty(), "{v}");
    // Declared data only.
    assert!(v["roles"][0].get("grants").is_none());

    let (s, v) = w.call(Method::GET, "/v1/apps/plain_app", None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["roles"], json!([]), "{v}");
}
