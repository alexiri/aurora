//! (P6-GL2-4A, C-1266, SEC-202) The conversion at activation: a package version that changes an
//! app's tool ids converts the grants and rules made from the old ones, in the activation's
//! transaction, and expires the approvals that waited under them. Real path: grants come from
//! `PUT …/grants`, the versions from a package upload and approve.
//!
//! The old version (1.0.0) has one tool per request shape; the new one is the Phase 6 fixture
//! (`plugins/fixtures/fixture-fallbacks`, here as 2.0.0): "Other changes" replaces `old_change`
//! and always asks, "Notes" takes `add_note` as a route, "Other reads" is off by default and has no
//! old tool, `merge` and `read_things` keep their ids.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common::*;
use crate::grants_roles::{FALLBACK_TESTS, SETUP_DOC, YAML as NEW_YAML};
use crate::plugins_lifecycle::{Admin, setup};
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

/// 1.x of the fixture: one tool per request shape.
pub(crate) const OLD_YAML: &str = r#"package:
  id: fixture-fallbacks
  version: 1.0.0
  contract: 1
  min_core: 0.1.0
  publisher: acme
  name: Fixture Fallbacks
  description: The old shape of the Phase 6 fixture
apps:
  - about:
      id: store-demo
      name: Store demo
      description: A service whose API is read by family and changed by named routes
      category: testing
      web_hosts: [app.store.example.test]
    credentials:
      - { name: token, secret: true }
    connect:
      - id: api_key
        kind: fields
        fields:
          - { name: token, label: Access token, type: secret, required: true }
    hosts:
      - match: { host: api.store.example.test }
        inject:
          - bearer: "{credentials.token}"
    grants: { block_untooled: true }
    tools:
      read:
        items:
          - { id: read_things, name: Read things, description: Things, host: api.store.example.test, path: "/api/v4/things/**", methods: [GET] }
      write:
        items:
          - { id: merge, name: Merge, description: Merge a thing, host: api.store.example.test, path: "/api/v4/things/*/merge", methods: [PUT], number_segments: [4] }
          - { id: add_note, name: Add a note, description: Add a note through GraphQL, host: api.store.example.test, path: /graphql, methods: [POST], graphql: mutation }
          - { id: old_change, name: Change a project, description: Any change of a project, host: api.store.example.test, path: "/api/v4/projects/**", methods: [POST, PUT, PATCH, DELETE] }
    approvals:
      merge:
        title: Merge a thing
        fields:
          - { label: Thing, source: path, segment: 4 }
      add_note:
        title: Add a note
        fields:
          - { label: Fields, source: body, steps: [ { graphql: field_names } ] }
      old_change: { title: A change of a project, raw: true }
"#;

pub(crate) fn new_yaml() -> String {
    NEW_YAML
        .replace("publisher: fixtures", "publisher: acme")
        .replacen("version: 1.0.0", "version: 2.0.0", 1)
}

pub(crate) struct Cv {
    pub(crate) w: crate::grants_roles::W,
    pub(crate) admin_cookie: String,
    pub(crate) key: aurora_crypto::SigningKey,
}

/// The world with the OLD version active.
pub(crate) async fn world_old() -> Cv {
    let w = crate::grants_roles::world_without_package().await;
    let u = w.h.user("root2@x.io", true).await;
    let (_, tok) = w.h.good_session(u).await;
    let a = Admin::trust(&w.h, cookie(&tok)).await;
    let v = a.upload(OLD_YAML).await;
    assert_eq!(v["status"], "pending_approval", "{}", v["violations"]);
    let (s, b) = a.act(&v["id"], "approve").await;
    assert_eq!(s, 200, "{b}");
    let Admin { key, .. } = a;
    Cv {
        w,
        admin_cookie: cookie(&tok),
        key,
    }
}

impl Cv {
    /// The instance admin who installed the old version (same trusted key).
    pub(crate) async fn admin(&self) -> Admin<'_> {
        Admin {
            h: &self.w.h,
            cookie: self.admin_cookie.clone(),
            key: self.key.clone(),
        }
    }

    /// Uploads the new version; returns the package row.
    pub(crate) async fn upload_new(&self) -> Value {
        let a = self.admin().await;
        a.upload_with(
            &new_yaml(),
            &[
                ("tests/fallbacks.yaml", FALLBACK_TESTS),
                ("docs/setup.md", SETUP_DOC),
            ],
        )
        .await
    }

    pub(crate) async fn approve(&self, id: &Value) -> (u16, Value) {
        self.admin().await.act(id, "approve").await
    }

    pub(crate) async fn grant_row(
        &self,
        agent: Uuid,
        conn: Uuid,
    ) -> (String, Vec<String>, Vec<String>) {
        sqlx::query_as(
            "SELECT mode, allow_tools, ask_tools FROM grants WHERE agent_id = $1 AND connection_id = $2",
        )
        .bind(agent)
        .bind(conn)
        .fetch_one(self.w.h.pool())
        .await
        .unwrap()
    }

    pub(crate) async fn active_version(&self) -> String {
        sqlx::query_scalar(
            "SELECT version FROM plugin_packages WHERE package_id = 'fixture-fallbacks' AND status = 'active'",
        )
        .fetch_one(self.w.h.pool())
        .await
        .unwrap()
    }
}

pub(crate) fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_owned()).collect()
}

impl Cv {
    async fn agent(&self, handle: &str) -> Uuid {
        self.w
            .h
            .byo_agent(self.w.org, self.w.ws, handle, handle)
            .await
    }

    async fn put(&self, agent: Uuid, conn: Uuid, body: Value) {
        let (st, v) = self
            .w
            .call(
                Method::PUT,
                &format!("/v1/agents/{agent}/grants/connections/{conn}"),
                Some(body),
            )
            .await;
        assert_eq!(st, 200, "{v}");
    }

    async fn sim(&self, agent: Uuid, method: &str, path: &str, body: Option<&str>) -> Value {
        let (st, v) = self
            .w
            .call(
                Method::POST,
                &format!("/v1/workspaces/{}/policy/simulate", self.w.ws),
                Some(json!({
                    "agent_id": agent,
                    "method": method,
                    "url": format!("https://{}{path}", crate::grants_roles::HOST),
                    "body": body,
                })),
            )
            .await;
        assert_eq!(st, 200, "{v}");
        v
    }

    /// Publishes the organization's rules (replacing the draft).
    async fn publish_org(&self, rules: Value) {
        let u = format!("/v1/orgs/{}/policy", self.w.org);
        let (st, v) = self
            .w
            .call(
                Method::PUT,
                &format!("{u}/draft"),
                Some(json!({"revision": 0, "default_action": "none", "rules": rules})),
            )
            .await;
        assert_eq!(st, 200, "{v}");
        let (st, v) = self
            .w
            .call(
                Method::POST,
                &format!("{u}/publish"),
                Some(json!({"revision": 1})),
            )
            .await;
        assert_eq!(st, 200, "{v}");
    }

    /// The tools of every published or draft rule of the organization, by rule name.
    async fn rule_tools(&self, name: &str) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT targets->0->'tools' FROM policy_rules WHERE name = $1 ORDER BY created_at",
        )
        .bind(name)
        .fetch_all(self.w.h.pool())
        .await
        .unwrap()
    }

    /// A waiting approval of the account for the stored tool id (held, or parked).
    async fn waiting(&self, agent: Uuid, conn: Uuid, tool: &str, parked: bool) -> Uuid {
        let conv = Uuid::now_v7();
        sqlx::query("INSERT INTO conversations (id, agent_id, workspace_id, kind, external_ref, last_activity_at) VALUES ($1,$2,$3,'api',$1::text, now())")
            .bind(conv).bind(agent).bind(self.w.ws).execute(self.w.h.pool()).await.unwrap();
        let gw = Uuid::now_v7();
        sqlx::query("INSERT INTO gateway_instances (id, hostname, version, started_at, last_seen_at) VALUES ($1,'h','0',now(),now())")
            .bind(gw).execute(self.w.h.pool()).await.unwrap();
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO approvals (id, org_id, workspace_id, agent_id, conversation_id, gateway_instance_id, \
                method, host, path, app_id, tool_id, connection_id, rule_name, summary, status, deadline, \
                parked, fp_salt, fingerprint) \
             VALUES ($1,$2,$3,$4,$5,$6,'POST','api.store.example.test','/api/v4/projects','store-demo',$7,$8,'Grant: x', \
                '{\"title\":\"change a project\",\"fields\":[],\"text\":null,\"link\":null,\"group\":null,\"source\":\"template\"}', \
                'pending', now() + interval '5 minutes', $9, \
                CASE WHEN $9 THEN '\\x0102'::bytea END, CASE WHEN $9 THEN '\\x0304'::bytea END)",
        )
        .bind(id).bind(self.w.org).bind(self.w.ws).bind(agent).bind(conv).bind(gw)
        .bind(tool).bind(conn).bind(parked)
        .execute(self.w.h.pool()).await.unwrap();
        id
    }

    async fn approval_state(&self, id: Uuid) -> (String, Option<String>) {
        sqlx::query_as("SELECT status, expired_reason FROM approvals WHERE id = $1")
            .bind(id)
            .fetch_one(self.w.h.pool())
            .await
            .unwrap()
    }

    async fn audit(&self, action: &str) -> Vec<Value> {
        sqlx::query_scalar("SELECT metadata FROM audit_log WHERE action = $1 ORDER BY created_at")
            .bind(action)
            .fetch_all(self.w.h.pool())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_version_that_changes_tool_ids_converts_grants_rules_and_waiting_approvals() {
    let cv = world_old().await;
    let conn = cv.w.conn().await;
    let (a1, a2, a3, a4, a5) = (
        cv.agent("a1").await,
        cv.agent("a2").await,
        cv.agent("a3").await,
        cv.agent("a4").await,
        cv.agent("a5").await,
    );
    // All old tools Allowed; part Allowed, part Asks you; one Allowed; only Asks you; full.
    cv.put(a1, conn, json!({"mode":"custom","allow_tools":["read_things","merge","add_note","old_change"],"ask_tools":[]})).await;
    cv.put(
        a2,
        conn,
        json!({"mode":"custom","allow_tools":["read_things"],"ask_tools":["merge","add_note"]}),
    )
    .await;
    cv.put(
        a3,
        conn,
        json!({"mode":"custom","allow_tools":["merge"],"ask_tools":[]}),
    )
    .await;
    cv.put(
        a4,
        conn,
        json!({"mode":"custom","allow_tools":[],"ask_tools":["old_change"]}),
    )
    .await;
    cv.put(a5, conn, json!({"mode":"full"})).await;
    cv.publish_org(json!([
        {"name": "no project changes", "action": "block",
         "targets": [{"type": "app", "app_id": "store-demo", "tools": ["old_change"]}]},
        {"name": "allow notes", "action": "allow",
         "targets": [{"type": "app", "app_id": "store-demo", "tools": ["add_note"]}]},
    ]))
    .await;
    let held = cv.waiting(a2, conn, "add_note", false).await;
    let parked = cv.waiting(a1, conn, "old_change", true).await;

    // The old version asks about a note under its own tool.
    let note = r#"{"query":"mutation { addNote(input: {}) { id } }"}"#;
    let before = cv.sim(a2, "POST", "/graphql", Some(note)).await;
    assert_eq!(before["app"]["tool_id"], "add_note", "{before}");

    // The new version is held for an administrator; nothing changes until it is approved.
    let v = cv.upload_new().await;
    assert_eq!(v["status"], "pending_approval", "{v}");
    assert_eq!(v["status_reason"], "converts_grants", "{v}");
    let st = cv.admin().await.status(&v["id"]).await;
    let app = &st["impact"]["by_app"][0];
    assert_eq!(app["app_id"], "store-demo", "{st}");
    assert_eq!(app["rules_block_rewritten"], 1, "{app}");
    assert_eq!(app["rules_inert"], 1, "{app}");
    assert_eq!(app["approvals_expired"], 2, "{app}");
    assert_eq!(app["grants_asking_more"], 1, "{app}");
    assert_eq!(app["tools_converted"], 8, "{app}");
    assert_eq!(app["routes_added"], 2, "{app}");
    assert_eq!(app["asking_more_tools"], json!(["other_changes"]), "{app}");
    assert_eq!(st["impact"]["approvals_expired"], 2, "{st}");
    for a in [&app["connections"], &app["needing_reauth"]] {
        assert!(a.is_number(), "{app}");
    }
    let text = st["impact"].to_string();
    for private in ["a1", "a2", "a3", "a4", "a5", "Store"] {
        assert!(!text.contains(&format!("\"{private}\"")), "{text}");
    }
    assert_eq!(cv.active_version().await, "1.0.0");
    assert_eq!(cv.grant_row(a2, conn).await.2, s(&["merge", "add_note"]));
    assert_eq!(cv.approval_state(held).await.0, "pending");

    let (code, b) = cv.approve(&v["id"]).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(cv.active_version().await, "2.0.0");

    // The law: Allowed only where every old tool was Allowed; an `always` tool asks; a tool with
    // no old tool ("Other reads") is in neither list.
    let g1 = cv.grant_row(a1, conn).await;
    assert_eq!(
        (g1.0.as_str(), g1.1.clone(), g1.2.clone()),
        (
            "custom",
            s(&["read_things", "merge", "notes"]),
            s(&["other_changes"])
        )
    );
    let g2 = cv.grant_row(a2, conn).await;
    assert_eq!(
        (g2.1.clone(), g2.2.clone()),
        (s(&["read_things"]), s(&["merge", "notes"]))
    );
    let g3 = cv.grant_row(a3, conn).await;
    assert_eq!((g3.1, g3.2), (s(&["merge"]), vec![]));
    let g4 = cv.grant_row(a4, conn).await;
    assert_eq!(
        (g4.1.clone(), g4.2.clone()),
        (vec![], s(&["other_changes"]))
    );
    // A full grant stays full; what always asks asks first under it, which it did not before.
    assert_eq!(cv.grant_row(a5, conn).await.0, "full");
    for g in [&g1, &g2, &g4] {
        assert!(
            !g.1.contains(&"other_reads".to_owned()) && !g.2.contains(&"other_reads".to_owned())
        );
    }
    // The organization's rewritten block rule blocks it for the full grant too.
    let full = cv.sim(a5, "POST", "/api/v4/projects", None).await;
    assert_eq!(full["verdict"], "block", "{full}");
    assert_eq!(full["app"]["tool_id"], "other_changes", "{full}");

    // The block rule blocks every new tool its old id maps to; the allow rule is left alone.
    for t in cv.rule_tools("no project changes").await {
        assert_eq!(t, json!(["other_changes"]), "block rule rewritten");
    }
    for t in cv.rule_tools("allow notes").await {
        assert_eq!(t, json!(["add_note"]), "a hand allow rule is not converted");
    }
    let blocked = cv.sim(a1, "POST", "/api/v4/projects", None).await;
    assert_eq!(blocked["verdict"], "block", "{blocked}");

    // One audit row per converted grant (three) and per rewritten or listed rule.
    let rows = cv.audit("grant.converted_by_app").await;
    assert!(rows.len() >= 3, "{rows:?}");

    // Waiting approvals, held and parked, are expired and never released.
    for id in [held, parked] {
        assert_eq!(
            cv.approval_state(id).await,
            ("expired".to_owned(), Some("app_updated".to_owned())),
            "{id}"
        );
    }
    // The repeated request is asked about under the new tool.
    let after = cv.sim(a2, "POST", "/graphql", Some(note)).await;
    assert_eq!(after["verdict"], "needs_approval", "{after}");
    assert_eq!(after["app"]["tool_id"], "notes", "{after}");

    // History is read through the new version: a route id of the old tool resolves, an id that
    // is neither is returned as stored.
    let (st, list) =
        cv.w.call(
            Method::GET,
            &format!("/v1/workspaces/{}/approvals?status=expired", cv.w.ws),
            None,
        )
        .await;
    assert_eq!(st, 200, "{list}");
    let items = list["items"].as_array().unwrap();
    let find = |id: Uuid| items.iter().find(|i| i["id"] == id.to_string()).unwrap();
    assert_eq!(find(held)["tool"]["id"], "notes", "{list}");
    assert_eq!(find(held)["tool"]["route"]["id"], "add_note", "{list}");
    assert!(find(parked)["tool"].is_null(), "{list}");

    // A second activation of the same tool ids changes nothing.
    let n = cv.audit("grant.converted_by_app").await.len();
    let again = cv
        .admin()
        .await
        .upload_with(
            &new_yaml().replacen("version: 2.0.0", "version: 2.0.1", 1),
            &[
                ("tests/fallbacks.yaml", FALLBACK_TESTS),
                ("docs/setup.md", SETUP_DOC),
            ],
        )
        .await;
    if again["status"] == "pending_approval" {
        assert_eq!(cv.approve(&again["id"]).await.0, 200);
    }
    assert_eq!(cv.audit("grant.converted_by_app").await.len(), n);
    let g2b = cv.grant_row(a2, conn).await;
    assert_eq!(
        (g2b.1, g2b.2),
        (s(&["read_things"]), s(&["merge", "notes"]))
    );
}

#[tokio::test]
async fn a_full_grant_stays_full_and_what_always_asks_asks_first() {
    let cv = world_old().await;
    let conn = cv.w.conn().await;
    let a = cv.agent("a").await;
    cv.put(a, conn, json!({"mode": "full"})).await;
    let before = cv.sim(a, "POST", "/api/v4/projects", None).await;
    assert_eq!(before["verdict"], "allow", "{before}");
    assert_eq!(before["app"]["tool_id"], "old_change", "{before}");
    let v = cv.upload_new().await;
    if v["status"] == "pending_approval" {
        assert_eq!(cv.approve(&v["id"]).await.0, 200);
    }
    assert_eq!(cv.active_version().await, "2.0.0");
    assert_eq!(cv.grant_row(a, conn).await.0, "full");
    let after = cv.sim(a, "POST", "/api/v4/projects", None).await;
    assert_eq!(after["verdict"], "needs_approval", "{after}");
    assert_eq!(after["app"]["tool_id"], "other_changes", "{after}");
    // "Other reads" is off by default: a full grant never turns it on.
    let off = cv.sim(a, "GET", "/api/v4/users", None).await;
    assert_eq!(off["verdict"], "block", "{off}");
    assert_eq!(off["app"]["tool_id"], "other_reads", "{off}");
}

#[tokio::test]
async fn a_failing_activation_leaves_grants_rules_and_approvals_untouched() {
    let cv = world_old().await;
    let conn = cv.w.conn().await;
    let a1 = cv.agent("a1").await;
    cv.put(
        a1,
        conn,
        json!({"mode":"custom","allow_tools":["read_things","old_change"],"ask_tools":[]}),
    )
    .await;
    cv.publish_org(json!([
        {"name": "no project changes", "action": "block",
         "targets": [{"type": "app", "app_id": "store-demo", "tools": ["old_change"]}]},
    ]))
    .await;
    let waiting = cv.waiting(a1, conn, "old_change", false).await;
    // `other` owns `shared.example`; the new version claims it too, so the activation fails
    // after the conversion ran.
    let a = cv.admin().await;
    let other = "package: { id: other, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: acme, name: O }\napps:\n  - about: { id: other_app, name: O }\n    credentials: [ { name: k, secret: true } ]\n    connect:\n      - id: api_key\n        kind: fields\n        fields: [ { name: k, label: k, type: secret, store: credentials, required: true } ]\n    hosts:\n      - match: { host: shared.example }\n        inject:\n          - bearer: \"{credentials.k}\"\n";
    let o = a.upload(other).await;
    assert_eq!(a.act(&o["id"], "approve").await.0, 200);
    let yaml = new_yaml().replacen(
        "    hosts:\n",
        "    hosts:\n      - match: { host: shared.example }\n        inject:\n          - bearer: \"{credentials.token}\"\n",
        1,
    );
    let v = a
        .upload_with(
            &yaml,
            &[
                ("tests/fallbacks.yaml", FALLBACK_TESTS),
                ("docs/setup.md", SETUP_DOC),
            ],
        )
        .await;
    let (st, e) = a.act(&v["id"], "approve").await;
    assert_eq!(
        (st, e["error"]["code"].as_str()),
        (409, Some("claim_conflict_unresolved")),
        "{e}"
    );
    assert_eq!(cv.active_version().await, "1.0.0");
    let g = cv.grant_row(a1, conn).await;
    assert_eq!((g.1, g.2), (s(&["read_things", "old_change"]), vec![]));
    for t in cv.rule_tools("no project changes").await {
        assert_eq!(t, json!(["old_change"]));
    }
    assert_eq!(cv.approval_state(waiting).await.0, "pending");
    assert!(cv.audit("grant.converted_by_app").await.is_empty());
}
