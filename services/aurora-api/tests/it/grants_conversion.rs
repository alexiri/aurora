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
use crate::plugins_lifecycle::Admin;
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

/// A waiting approval of the account for the stored tool id (held, or parked).
async fn waiting_row(
    w: &crate::grants_roles::W,
    app: &str,
    agent: Uuid,
    conn: Uuid,
    tool: &str,
    parked: bool,
) -> Uuid {
    let conv = Uuid::now_v7();
    sqlx::query("INSERT INTO conversations (id, agent_id, workspace_id, kind, external_ref, last_activity_at) VALUES ($1,$2,$3,'api',$1::text, now())")
        .bind(conv).bind(agent).bind(w.ws).execute(w.h.pool()).await.unwrap();
    let gw = Uuid::now_v7();
    sqlx::query("INSERT INTO gateway_instances (id, hostname, version, started_at, last_seen_at) VALUES ($1,'h','0',now(),now())")
        .bind(gw).execute(w.h.pool()).await.unwrap();
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO approvals (id, org_id, workspace_id, agent_id, conversation_id, gateway_instance_id, \
            method, host, path, app_id, tool_id, connection_id, rule_name, summary, status, deadline, \
            parked, fp_salt, fingerprint) \
         VALUES ($1,$2,$3,$4,$5,$6,'POST','api.store.example.test','/api/v4/projects',$10,$7,$8,'Grant: x', \
            '{\"title\":\"change a project\",\"fields\":[],\"text\":null,\"link\":null,\"group\":null,\"source\":\"template\"}', \
            'pending', now() + interval '5 minutes', $9, \
            CASE WHEN $9 THEN '\\x0102'::bytea END, CASE WHEN $9 THEN '\\x0304'::bytea END)",
    )
    .bind(id).bind(w.org).bind(w.ws).bind(agent).bind(conv).bind(gw)
    .bind(tool).bind(conn).bind(parked).bind(app)
    .execute(w.h.pool()).await.unwrap();
    id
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
        waiting_row(&self.w, "store-demo", agent, conn, tool, parked).await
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
    // (FIX-361) Two grants ask more: the one custom grant that did, and the full grant `a5`, which
    // stays full and now asks for `other_changes` (this fixture pinned 1: only the custom one).
    assert_eq!(app["grants_asking_more"], 2, "{app}");
    assert_eq!(app["tools_converted"], 8, "{app}");
    assert_eq!(app["routes_added"], 2, "{app}");
    assert_eq!(
        app["asking_more_tools"],
        json!([{ "id": "other_changes", "name": "Other changes" }]),
        "{app}"
    );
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

/// Every file of a shipped package folder except its manifest: `(path, bytes, executable)`.
fn ship_files(dir: &std::path::Path) -> Vec<(String, Vec<u8>, bool)> {
    use std::os::unix::fs::PermissionsExt;
    fn walk(root: &std::path::Path, at: &std::path::Path, out: &mut Vec<(String, Vec<u8>, bool)>) {
        for e in std::fs::read_dir(at).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                let exec = std::fs::metadata(&p).unwrap().permissions().mode() & 0o111 != 0;
                if rel != "plugin.yaml" {
                    out.push((rel, std::fs::read(&p).unwrap(), exec));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out
}

/// GitLab 2.0.0 (the shipped package) over 1.20.0 (the fixture of the previous version), with a
/// custom grant, a full grant, a block rule naming `delete_branch` and a waiting approval: the
/// version is held for an administrator, the review counts are right, and after the approval the
/// grants are what the law says (P6-GL2-4A, C-1266, SEC-202).
#[tokio::test]
async fn gitlab_2_0_0_converts_from_1_20_0() {
    use aurora_registry::Manifest;
    let root = env!("CARGO_MANIFEST_DIR");
    let load = |p: &str| {
        std::fs::read_to_string(format!("{root}/{p}"))
            .unwrap()
            .replace("publisher: aurora", "publisher: acme")
    };
    // The fixture names an operations file of its own release; only its tools matter here.
    let old_yaml = load("../../crates/aurora-registry/tests/fixtures/previous/gitlab-1.20.0.yaml")
        .replace("      operations: operations.json\n", "");
    let new_yaml = load("../../plugins/builtin/gitlab/plugin.yaml");
    let old_m = Manifest::parse(&old_yaml, "9.9.9").unwrap();
    let new_m = Manifest::parse(&new_yaml, "9.9.9").unwrap();
    // The shipped package, whatever its patch release; a new major needs a new look here.
    assert!(
        new_m.package.version.starts_with("2."),
        "{}",
        new_m.package.version
    );

    let w = crate::grants_roles::world_without_package().await;
    let u = w.h.user("root3@x.io", true).await;
    let (_, tok) = w.h.good_session(u).await;
    let a = Admin::trust(&w.h, cookie(&tok)).await;
    let v = a.upload(&old_yaml).await;
    assert_eq!(v["status"], "pending_approval", "{}", v["violations"]);
    assert_eq!(a.act(&v["id"], "approve").await.0, 200);

    let conn = Uuid::now_v7();
    sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref, access) VALUES ($1,$2,NULL,'gitlab','gitlab',$3,'GitLab','active','x','write')")
        .bind(conn).bind(w.org).bind(&old_m.package.version).execute(w.h.pool()).await.unwrap();
    let custom = w.agent;
    let full = w.h.byo_agent(w.org, w.ws, "full", "full").await;
    let put = |agent: Uuid, body: Value| {
        let w = &w;
        async move {
            let (s, v) = w
                .call(
                    Method::PUT,
                    &format!("/v1/agents/{agent}/grants/connections/{conn}"),
                    Some(body),
                )
                .await;
            assert_eq!(s, 200, "{v}");
        }
    };
    let allow_old = [
        "list_issues",
        "get_issue",
        "list_merge_requests",
        "create_issue",
        "merge_merge_request",
        "git_push",
        "git_fetch",
    ];
    let ask_old = ["delete_branch", "create_branch"];
    put(
        custom,
        json!({"mode":"custom","allow_tools":allow_old,"ask_tools":ask_old}),
    )
    .await;
    put(full, json!({"mode":"full"})).await;
    let u = format!("/v1/orgs/{}/policy", w.org);
    let (s, r) = w
        .call(
            Method::PUT,
            &format!("{u}/draft"),
            Some(json!({"revision": 0, "default_action": "none", "rules": [
                {"name": "no branch deletes", "action": "block",
                 "targets": [{"type": "app", "app_id": "gitlab", "tools": ["delete_branch"]}]},
                {"name": "project reads", "action": "allow",
                 "targets": [{"type": "app", "app_id": "gitlab", "tools": ["get_project"]}]}]})),
        )
        .await;
    assert_eq!(s, 200, "{r}");
    let (s, r) = w
        .call(
            Method::POST,
            &format!("{u}/publish"),
            Some(json!({"revision": 1})),
        )
        .await;
    assert_eq!(s, 200, "{r}");
    // Before the upgrade `get_project` is a tool of the app: no warning.
    let (s, before) = w.call(Method::GET, &format!("{u}/warnings"), None).await;
    assert_eq!(s, 200, "{before}");
    assert!(
        before["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["code"] != "app_tool_inert"),
        "{before}"
    );
    // The transcript listener runs, as in the service: it writes the card's closing event. Started
    // before there is anything to tell it, and listening before the upgrade: it writes only what
    // it is told about.
    aurora_api::domains::approvals::transcript::spawn(w.h.state.clone());
    let _listening = w.h.state.approval_bus.subscribe(w.h.pool()).await.unwrap();
    let waiting = waiting_row(&w, "gitlab", custom, conn, "create_issue", false).await;

    // The shipped package, with every file of its folder.
    let base = std::path::Path::new(root).join("../../plugins/builtin/gitlab");
    // What a release archive holds: the overlay that generates the operations file is not shipped.
    let files: Vec<_> = ship_files(&base)
        .into_iter()
        .filter(|f| !f.0.starts_with("overlay/"))
        .collect();
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(p, b, _)| (p.as_str(), b.as_slice()))
        .collect();
    let exec: Vec<&str> = files.iter().filter(|f| f.2).map(|f| f.0.as_str()).collect();
    let v = a.upload_with_exec(&new_yaml, &refs, &exec).await;
    assert_eq!(v["version"], new_m.package.version, "{v}");
    assert_eq!(v["status"], "pending_approval", "{v}");
    assert_eq!(v["status_reason"], "converts_grants", "{v}");
    let st = a.status(&v["id"]).await;
    let app = &st["impact"]["by_app"][0];
    assert_eq!(app["app_id"], "gitlab", "{st}");
    assert_eq!(app["rules_block_rewritten"], 1, "{app}");
    assert_eq!(app["approvals_expired"], 1, "{app}");
    assert!(
        app["grants_to_convert"].as_i64().unwrap_or(0)
            + app["tools_converted"].as_i64().unwrap_or(0)
            > 0,
        "{app}"
    );
    assert_eq!(st["impact"]["approvals_expired"], 1, "{st}");
    // The review names the tools that ask first now (id and name, never agents or workspaces).
    let asking: Vec<(&str, &str)> = app["asking_more_tools"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|t| (t["id"].as_str().unwrap(), t["name"].as_str().unwrap()))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        asking.contains(&("delete_or_overwrite", "Delete or overwrite")),
        "{app}"
    );
    // The full grant counts too: under it Merge and Delete or overwrite ask first now, so two
    // grants ask more (the custom one and the full one), and Merge is named although the custom
    // grant (which allowed `merge_merge_request`) keeps Merge Allowed. "Other changes" has no old
    // tool: it is new, and a full grant does not ask more for it.
    assert!(asking.contains(&("merge", "Merge")), "{app}");
    assert!(
        !asking.iter().any(|(id, _)| *id == "other_changes"),
        "{app}"
    );
    assert_eq!(app["grants_asking_more"], 2, "{app}");
    let kinds: Vec<&str> = st["widenings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"role_added"), "{kinds:?}");
    assert!(kinds.contains(&"route_added"), "{kinds:?}");

    let (s, b) = a.act(&v["id"], "approve").await;
    assert_eq!(s, 200, "{b}");

    // The law, checked against the two manifests themselves: a new tool is Allowed only when
    // every old tool that maps to it was Allowed; an `always` tool is never Allowed.
    let mapping = aurora_registry::diff::old_tools_of(&new_m, &old_m);
    let (mode, allow, ask): (String, Vec<String>, Vec<String>) = sqlx::query_as(
        "SELECT mode, allow_tools, ask_tools FROM grants WHERE agent_id = $1 AND connection_id = $2",
    )
    .bind(custom)
    .bind(conn)
    .fetch_one(w.h.pool())
    .await
    .unwrap();
    assert_eq!(mode, "custom");
    for t in &allow {
        let olds = &mapping[t];
        assert!(
            !olds.is_empty() && olds.iter().all(|o| allow_old.contains(&o.as_str())),
            "{t} is Allowed but its old tools {olds:?} were not all Allowed"
        );
    }
    for t in &ask {
        let olds = &mapping[t];
        assert!(
            olds.iter()
                .any(|o| allow_old.contains(&o.as_str()) || ask_old.contains(&o.as_str())),
            "{t} asks with no old tool Allowed or asking: {olds:?}"
        );
    }
    assert!(allow.contains(&"merge".to_owned()), "{allow:?}");
    assert!(
        !allow.contains(&"other_changes".to_owned()),
        "an always tool is never Allowed"
    );
    assert!(!allow.contains(&"other_reads".to_owned()) && !ask.contains(&"other_reads".to_owned()));
    // A mixed tool asks: "Delete or overwrite" had `delete_branch` asking.
    assert!(
        ask.contains(&"delete_or_overwrite".to_owned())
            && !allow.contains(&"delete_or_overwrite".to_owned()),
        "{allow:?} {ask:?}"
    );

    // The full grant stays full; Merge and the delete tool ask first under it now.
    let fm: String =
        sqlx::query_scalar("SELECT mode FROM grants WHERE agent_id = $1 AND connection_id = $2")
            .bind(full)
            .bind(conn)
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    assert_eq!(fm, "full");

    // The block rule blocks every tool `delete_branch` maps to.
    let tools: Vec<Value> = sqlx::query_scalar(
        "SELECT targets->0->'tools' FROM policy_rules WHERE name = 'no branch deletes'",
    )
    .fetch_all(w.h.pool())
    .await
    .unwrap();
    let want: Vec<&String> = mapping
        .iter()
        .filter(|(_, o)| o.contains("delete_branch"))
        .map(|(t, _)| t)
        .collect();
    assert!(!want.is_empty());
    for t in tools {
        let got: Vec<String> = serde_json::from_value(t).unwrap();
        for x in &want {
            assert!(got.contains(x), "{x} missing from {got:?}");
        }
    }
    let (status, reason): (String, Option<String>) =
        sqlx::query_as("SELECT status, expired_reason FROM approvals WHERE id = $1")
            .bind(waiting)
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("expired", Some("app_updated"))
    );

    // (FIX-361) The transcript says why it ended: the app was updated, not the deadline.
    let mut reasons: Vec<String> = Vec::new();
    for _ in 0..200 {
        reasons = sqlx::query_scalar(
            "SELECT payload->>'reason' FROM transcript_events \
             WHERE type = 'approval.expired' AND payload->>'approval_id' = $1",
        )
        .bind(waiting.to_string())
        .fetch_all(w.h.pool())
        .await
        .unwrap();
        if !reasons.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        reasons,
        ["app_updated"],
        "the transcript's approval.expired"
    );

    // The hand-written allow rule naming `get_project` was left inert by the conversion (a real
    // one, made through the API before the upgrade): the warnings panel lists it.
    let (s, after) = w.call(Method::GET, &format!("{u}/warnings"), None).await;
    assert_eq!(s, 200, "{after}");
    let inert: Vec<&Value> = after["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["code"] == "app_tool_inert")
        .collect();
    assert_eq!(inert.len(), 1, "{after}");
    assert_eq!(inert[0]["details"]["app_id"], "gitlab", "{after}");
    assert_eq!(
        inert[0]["details"]["tool_ids"],
        json!(["get_project"]),
        "{after}"
    );
    assert_eq!(
        inert[0]["message"],
        "The rule \"project reads\" names GitLab tools that no longer exist (get_project); it does nothing. Write it again with the current tools.",
        "{after}"
    );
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

/// GitHub 3.0.0 (the shipped package) over 2.9.0 (the fixture of the previous version), with a
/// custom grant naming `graphql_mutation` and `merge_pull`, a full grant, a block rule naming
/// `merge_pull` and one naming `graphql_mutation`, and a waiting approval: the version is held for
/// an administrator, and after the approval the grants are what the law says (P6-GL2-6).
#[tokio::test]
async fn github_3_0_0_converts_from_2_9_0() {
    use aurora_registry::Manifest;
    let root = env!("CARGO_MANIFEST_DIR");
    let load = |p: &str| {
        std::fs::read_to_string(format!("{root}/{p}"))
            .unwrap()
            .replace("publisher: aurora", "publisher: acme")
    };
    // The fixture names an operations file of its own release; only its tools matter here.
    let old_yaml = load("../../crates/aurora-registry/tests/fixtures/previous/github-2.9.0.yaml")
        .replace("      operations: operations.json\n", "");
    let new_yaml = load("../../plugins/builtin/github/plugin.yaml");
    // Both manifests declare hooks, so both archives carry a hook component: the fixture guest
    // stands in for GitHub's, which the conversion does not exercise.
    let wasm = crate::connect::hooks_wasm();
    let old_m = Manifest::parse(&old_yaml, "9.9.9").unwrap();
    let new_m = Manifest::parse(&new_yaml, "9.9.9").unwrap();
    // The shipped package, whatever its patch release; a new major needs a new look here.
    assert!(
        new_m.package.version.starts_with("3."),
        "{}",
        new_m.package.version
    );

    let w = crate::grants_roles::world_without_package().await;
    let u = w.h.user("root4@x.io", true).await;
    let (_, tok) = w.h.good_session(u).await;
    let a = Admin::trust(&w.h, cookie(&tok)).await;
    let v = a.upload_with(&old_yaml, &[("hooks.wasm", &wasm)]).await;
    assert_eq!(v["status"], "pending_approval", "{}", v["violations"]);
    assert_eq!(a.act(&v["id"], "approve").await.0, 200);

    let conn = Uuid::now_v7();
    sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref, access) VALUES ($1,$2,NULL,'github','github',$3,'GitHub','active','x','write')")
        .bind(conn).bind(w.org).bind(&old_m.package.version).execute(w.h.pool()).await.unwrap();
    let custom = w.agent;
    let full = w.h.byo_agent(w.org, w.ws, "full", "full").await;
    let put = |agent: Uuid, body: Value| {
        let w = &w;
        async move {
            let (s, v) = w
                .call(
                    Method::PUT,
                    &format!("/v1/agents/{agent}/grants/connections/{conn}"),
                    Some(body),
                )
                .await;
            assert_eq!(s, 200, "{v}");
        }
    };
    let allow_old = [
        "list_issues",
        "get_issue",
        "create_issue",
        "merge_pull",
        "graphql_mutation",
        "git_push",
        "git_fetch",
    ];
    let ask_old = ["create_ref", "git_lfs_force_unlock"];
    put(
        custom,
        json!({"mode":"custom","allow_tools":allow_old,"ask_tools":ask_old}),
    )
    .await;
    put(full, json!({"mode":"full"})).await;
    let u = format!("/v1/orgs/{}/policy", w.org);
    let (s, r) = w
        .call(
            Method::PUT,
            &format!("{u}/draft"),
            Some(json!({"revision": 0, "default_action": "none", "rules": [
                {"name": "no merges", "action": "block",
                 "targets": [{"type": "app", "app_id": "github", "tools": ["merge_pull"]}]},
                {"name": "no raw graphql", "action": "block",
                 "targets": [{"type": "app", "app_id": "github", "tools": ["graphql_mutation"]}]}]})),
        )
        .await;
    assert_eq!(s, 200, "{r}");
    let (s, r) = w
        .call(
            Method::POST,
            &format!("{u}/publish"),
            Some(json!({"revision": 1})),
        )
        .await;
    assert_eq!(s, 200, "{r}");
    let waiting = waiting_row(&w, "github", custom, conn, "create_issue", false).await;

    // The shipped package: every file of its folder a release archive holds.
    let base = std::path::Path::new(root).join("../../plugins/builtin/github");
    let mut files: Vec<_> = ship_files(&base)
        .into_iter()
        .filter(|f| !f.0.starts_with("overlay/") && !f.0.starts_with("hooks/"))
        .collect();
    files.push(("hooks.wasm".to_owned(), wasm.clone(), false));
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(p, b, _)| (p.as_str(), b.as_slice()))
        .collect();
    let exec: Vec<&str> = files.iter().filter(|f| f.2).map(|f| f.0.as_str()).collect();
    let v = a.upload_with_exec(&new_yaml, &refs, &exec).await;
    assert_eq!(v["version"], new_m.package.version, "{v}");
    assert_eq!(v["status"], "pending_approval", "{v}");
    assert_eq!(v["status_reason"], "converts_grants", "{v}");
    let st = a.status(&v["id"]).await;
    let app = st["impact"]["by_app"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["app_id"] == "github")
        .unwrap_or_else(|| panic!("{st}"));
    assert_eq!(app["rules_block_rewritten"], 2, "{app}");
    assert_eq!(app["approvals_expired"], 1, "{app}");
    assert!(
        app["grants_to_convert"].as_i64().unwrap_or(0)
            + app["tools_converted"].as_i64().unwrap_or(0)
            > 0,
        "{app}"
    );
    assert_eq!(st["impact"]["approvals_expired"], 1, "{st}");
    let kinds: Vec<&str> = st["widenings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"role_added"), "{kinds:?}");
    assert!(kinds.contains(&"route_added"), "{kinds:?}");

    let (s, b) = a.act(&v["id"], "approve").await;
    assert_eq!(s, 200, "{b}");

    // The law, checked against the two manifests themselves.
    let mapping = aurora_registry::diff::old_tools_of(&new_m, &old_m);
    let (mode, allow, ask): (String, Vec<String>, Vec<String>) = sqlx::query_as(
        "SELECT mode, allow_tools, ask_tools FROM grants WHERE agent_id = $1 AND connection_id = $2",
    )
    .bind(custom)
    .bind(conn)
    .fetch_one(w.h.pool())
    .await
    .unwrap();
    assert_eq!(mode, "custom");
    for t in &allow {
        let olds = &mapping[t];
        assert!(
            !olds.is_empty() && olds.iter().all(|o| allow_old.contains(&o.as_str())),
            "{t} is Allowed but its old tools {olds:?} were not all Allowed"
        );
    }
    for t in &ask {
        let olds = &mapping[t];
        assert!(
            olds.iter()
                .any(|o| allow_old.contains(&o.as_str()) || ask_old.contains(&o.as_str())),
            "{t} asks with no old tool Allowed or asking: {olds:?}"
        );
    }
    // Merge had only `merge_pull` and `graphql_mutation`, both Allowed.
    assert!(allow.contains(&"merge".to_owned()), "{allow:?}");
    // Comment had `graphql_mutation` Allowed but its own endpoint tools not: it asks.
    assert!(
        ask.contains(&"comment".to_owned()) && !allow.contains(&"comment".to_owned()),
        "{allow:?} {ask:?}"
    );
    // Delete or overwrite takes `git_lfs_force_unlock`, which only asked: a mixed tool asks.
    assert!(
        ask.contains(&"delete_or_overwrite".to_owned())
            && !allow.contains(&"delete_or_overwrite".to_owned()),
        "{allow:?} {ask:?}"
    );
    assert!(
        !allow.contains(&"other_changes".to_owned()),
        "an always tool is never Allowed"
    );
    assert!(!allow.contains(&"other_reads".to_owned()) && !ask.contains(&"other_reads".to_owned()));

    // The full grant stays full.
    let fm: String =
        sqlx::query_scalar("SELECT mode FROM grants WHERE agent_id = $1 AND connection_id = $2")
            .bind(full)
            .bind(conn)
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    assert_eq!(fm, "full");

    // Each block rule blocks every tool its old id maps to: Merge for `merge_pull`, the seven
    // tools that hold GraphQL changes for `graphql_mutation`.
    for (rule, old, expect) in [
        ("no merges", "merge_pull", 1),
        ("no raw graphql", "graphql_mutation", 7),
    ] {
        let tools: Vec<Value> =
            sqlx::query_scalar("SELECT targets->0->'tools' FROM policy_rules WHERE name = $1")
                .bind(rule)
                .fetch_all(w.h.pool())
                .await
                .unwrap();
        let want: Vec<&String> = mapping
            .iter()
            .filter(|(_, o)| o.contains(old))
            .map(|(t, _)| t)
            .collect();
        assert_eq!(want.len(), expect, "{old}: {want:?}");
        assert!(!tools.is_empty());
        for t in tools {
            let got: Vec<String> = serde_json::from_value(t).unwrap();
            for x in &want {
                assert!(got.contains(x), "{rule}: {x} missing from {got:?}");
            }
            assert!(
                !got.iter().any(|g| g == old),
                "{rule}: the old id is gone from {got:?}"
            );
        }
    }
    let (status, reason): (String, Option<String>) =
        sqlx::query_as("SELECT status, expired_reason FROM approvals WHERE id = $1")
            .bind(waiting)
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("expired", Some("app_updated"))
    );
}
