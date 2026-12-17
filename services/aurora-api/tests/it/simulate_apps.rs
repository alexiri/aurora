//! FIX-159 (D-329, C-930; SEC-67, SEC-68, D-240): "Check what would happen" decides app requests
//! the way the gateway does. The owner's walkthrough: an AWS connection that is read-only, reads
//! allowed and writes set to ask; the simulator said **allow, no credential** for an S3 upload and
//! a bare STS POST because it never identified the app, so no connection rule ever applied.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common::*;
use crate::plugins_lifecycle::{Admin, setup};
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

const S3: &str = "s3.eu-west-1.aws.test.example";
const STS: &str = "sts.eu-west-1.aws.test.example";

/// The shape of the builtin `aws-keys` app on test hosts: S3 reads and writes, STS only for
/// `GetCallerIdentity` (a `params` form tool), everything else untooled and blocked.
fn yaml() -> String {
    r#"package: { id: awst, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: acme, name: P }
apps:
  - about: { id: awst_app, name: AwsT }
    credentials: [ { name: api_token, secret: true } ]
    connect:
      - id: keys
        kind: fields
        fields: [ { name: api_token, label: T, type: secret, required: true } ]
    grants: { block_untooled: true }
    tools:
      read:
        items:
          - { id: s3_list_buckets, name: List buckets, host: "s3.*.aws.test.example", path: /, methods: [GET] }
          - { id: s3_get_object, name: Get object, host: "s3.*.aws.test.example", path: "/*/*/**", methods: [GET, HEAD] }
          - id: sts_get_caller_identity
            name: Who am I
            host: "sts.*.aws.test.example"
            path: /
            methods: [POST]
            params: [ { source: form, name: Action, match: { equals: GetCallerIdentity } } ]
      write:
        items:
          - { id: s3_put_object, name: Upload, host: "s3.*.aws.test.example", path: "/*/*/**", methods: [PUT] }
          - { id: s3_delete_object, name: Delete, host: "s3.*.aws.test.example", path: "/*/*/**", methods: [DELETE] }
    hosts:
      - match: { host: "s3.*.aws.test.example" }
        inject:
          - bearer: "{credentials.api_token}"
      - match: { host: "sts.*.aws.test.example" }
        inject:
          - bearer: "{credentials.api_token}"
"#
    .to_owned()
}

/// The `params` fixtures the package linter requires for the STS tool (the cases of the builtin
/// `aws-keys` package, on the test hosts).
fn fixtures() -> String {
    let form = "headers: { content-type: application/x-www-form-urlencoded }";
    let url = format!("https://{STS}/");
    let case = |name: &str, extra: &str, body: &str, expect: &str| {
        format!(
            "- name: \"{name}\"\n  connection: {{ credentials: {{ api_token: tok }}, metadata: {{ region: eu-west-1 }} }}\n  request: {{ method: POST, url: \"{url}{extra}\", {form}, body: \"{body}\" }}\n  expect: {expect}\n"
        )
    };
    let none = "{ app: awst_app, no_tool: true }";
    let mut s = case(
        "sts_get_caller_identity: positive",
        "",
        "Action=GetCallerIdentity&Version=2011-06-15",
        "{ app: awst_app, tool: sts_get_caller_identity }",
    );
    s += &case("negative: other value", "", "Action=AssumeRole", none);
    s += &case("negative: missing", "", "Version=2011-06-15", none);
    s += &case(
        "negative: repeated",
        "",
        "Action=GetCallerIdentity&Action=AssumeRole",
        none,
    );
    s += &case(
        "negative: query and body conflict",
        "?Action=AssumeRole",
        "Action=GetCallerIdentity",
        none,
    );
    s += &format!(
        "- name: \"negative: wrong content type\"\n  connection: {{ credentials: {{ api_token: tok }}, metadata: {{ region: eu-west-1 }} }}\n  request: {{ method: POST, url: \"{url}\", headers: {{ content-type: text/plain }}, body: \"Action=GetCallerIdentity\" }}\n  expect: {none}\n"
    );
    s += &format!(
        "- name: \"negative: truncated body\"\n  connection: {{ credentials: {{ api_token: tok }}, metadata: {{ region: eu-west-1 }} }}\n  request: {{ method: POST, url: \"{url}\", {form}, body: \"Action=GetCallerIdentity\", body_truncated: true }}\n  expect: {none}\n"
    );
    s
}

struct W<'a> {
    h: &'a Harness,
    org: Uuid,
    ws: Uuid,
    owner: String,
    agent: Uuid,
}

async fn world(h: &Harness) -> W<'_> {
    let org = h.org().await;
    let ws = h.workspace(org).await;
    let o = h.user("owner@x.io", false).await;
    h.member(org, o, "owner", "active").await;
    h.bind_ws(ws, o, "owner").await;
    let (_, ot) = h.good_session(o).await;
    let agent = h.byo_agent(org, ws, "daneel", "Daneel").await;
    W {
        h,
        org,
        ws,
        owner: cookie(&ot),
        agent,
    }
}

impl W<'_> {
    async fn call(&self, m: Method, uri: &str, body: Option<Value>) -> (u16, Value) {
        self.h.call(&self.owner, m, uri, body).await
    }

    /// An org-level connection of the app with the given `access` (`read` | `write`).
    async fn conn(&self, access: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref, access) VALUES ($1,$2,NULL,'awst_app','awst','1.0.0','aws prod','active','x',$3)")
            .bind(id).bind(self.org).bind(access).execute(self.h.pool()).await.unwrap();
        id
    }

    /// The agent's custom access: reads allowed, writes asked.
    async fn grant(&self, conn: Uuid) {
        let (s, v) = self
            .call(
                Method::PUT,
                &format!("/v1/agents/{}/grants/connections/{conn}", self.agent),
                Some(json!({
                    "mode": "custom",
                    "allow_tools": ["s3_list_buckets", "s3_get_object", "sts_get_caller_identity"],
                    "ask_tools": ["s3_put_object", "s3_delete_object"],
                })),
            )
            .await;
        assert_eq!(s, 200, "{v}");
    }

    async fn sim(&self, method: &str, url: &str, body: Option<&str>) -> Value {
        let (s, v) = self
            .call(
                Method::POST,
                &format!("/v1/workspaces/{}/policy/simulate", self.ws),
                Some(json!({"agent_id": self.agent, "method": method, "url": url, "body": body})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v
    }
}

async fn install(a: &Admin<'_>) {
    let v = a
        .upload_with(&yaml(), &[("tests/params.yaml", fixtures().as_bytes())])
        .await;
    let v = if v["status"] == "pending_approval" {
        let (s, b) = a.act(&v["id"], "approve").await;
        assert_eq!(s, 200, "{b}");
        b
    } else {
        v
    };
    assert_eq!(v["status"], "active", "{v}");
}

/// One case of the table: what the gateway decides for it (`gateway` is the gateway's own verdict,
/// asserted by `services/aurora-gateway/tests/it/apps.rs` for the same classification and by the
/// shared-code unit tests of `aurora_registry::identify`).
struct Case {
    what: &'static str,
    access: &'static str,
    method: &'static str,
    url: String,
    body: Option<&'static str>,
    verdict: &'static str,
    tool: Option<&'static str>,
}

#[tokio::test]
async fn simulate_connection_custom_grant_matches_gateway() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    install(&a).await;
    let w = world(&h).await;
    // (P5-UX-4, C-980) A grant above an organization account's limit can no longer be written, so
    // the state this case needs (writes asked on a read-limited account: data saved before the
    // limit, or a limit lowered later) is made the way it arises: grant first, lower the limit.
    let conn = w.conn("write").await;
    w.grant(conn).await;
    sqlx::query("UPDATE app_connections SET access = 'read' WHERE id = $1")
        .bind(conn)
        .execute(h.pool())
        .await
        .unwrap();

    let cases = [
        Case {
            what: "an upload on a read-only connection is blocked, even though the grant asks",
            access: "read",
            method: "PUT",
            url: format!("https://{S3}/bucket/key.txt"),
            body: None,
            verdict: "block",
            tool: Some("s3_put_object"),
        },
        Case {
            what: "list buckets is a read the grant allows",
            access: "read",
            method: "GET",
            url: format!("https://{S3}/"),
            body: None,
            verdict: "allow",
            tool: Some("s3_list_buckets"),
        },
        Case {
            what: "a bare STS POST is untooled and blocked",
            access: "read",
            method: "POST",
            url: format!("https://{STS}/"),
            body: None,
            verdict: "block",
            tool: None,
        },
        Case {
            what: "GetCallerIdentity is the one STS action that is catalogued",
            access: "read",
            method: "POST",
            url: format!("https://{STS}/"),
            body: Some("Action=GetCallerIdentity&Version=2011-06-15"),
            verdict: "allow",
            tool: Some("sts_get_caller_identity"),
        },
        Case {
            what: "any other STS action is untooled and blocked",
            access: "read",
            method: "POST",
            url: format!("https://{STS}/"),
            body: Some("Action=AssumeRole"),
            verdict: "block",
            tool: None,
        },
    ];
    for c in &cases {
        let v = w.sim(c.method, &c.url, c.body).await;
        assert_eq!(
            v["verdict"], c.verdict,
            "{} (access {}): {v}",
            c.what, c.access
        );
        assert_eq!(
            v["winning_credential"]["id"],
            conn.to_string(),
            "{}: winner {v}",
            c.what
        );
        assert_eq!(v["winning_credential"]["kind"], "connection", "{}", c.what);
        assert_eq!(v["app"]["app_id"], "awst_app", "{}", c.what);
        assert_eq!(
            v["app"]["tool_id"],
            c.tool.map_or(Value::Null, Value::from),
            "{}: {v}",
            c.what
        );
        assert_eq!(v["candidates"][0]["kind"], "connection", "{}", c.what);
    }
    // The deciding check is in the trace, not hidden behind "no rule".
    let v = w
        .sim("PUT", &format!("https://{S3}/bucket/key.txt"), None)
        .await;
    let ws_trace = v["trace"]["workspace"]["considered"].to_string();
    assert!(ws_trace.contains("read_only_connection"), "{v}");
    let v = w.sim("POST", &format!("https://{STS}/"), None).await;
    assert!(
        v["trace"]["workspace"]["considered"]
            .to_string()
            .contains("block_untooled"),
        "{v}"
    );

    // The same connection switched to write: a delete is asked, a put is asked.
    sqlx::query("UPDATE app_connections SET access = 'write' WHERE id = $1")
        .bind(conn)
        .execute(h.pool())
        .await
        .unwrap();
    let v = w
        .sim("DELETE", &format!("https://{S3}/bucket/key.txt"), None)
        .await;
    assert_eq!(v["verdict"], "needs_approval", "{v}");
    assert_eq!(v["app"]["tool_id"], "s3_delete_object", "{v}");
    // (P6-GL2-1) The dry run names the route too: the tool's own id for a tool without routes.
    assert_eq!(v["app"]["route_id"], "s3_delete_object", "{v}");
    let v = w.sim("GET", &format!("https://{S3}/"), None).await;
    assert_eq!(v["verdict"], "allow", "{v}");

    // Plain HTTP is never injected (SEC-04): no connection is a candidate, the request is
    // uncredentialed.
    let v = w
        .sim("PUT", &format!("http://{S3}/bucket/key.txt"), None)
        .await;
    assert_eq!(v["winning_credential"], Value::Null, "{v}");
    assert_eq!(v["candidates"].as_array().unwrap().len(), 0, "{v}");
}

/// A path a git tool and another tool both reach is refused in the simulator as the gateway
/// refuses it, under a full grant of an app that lets untooled requests through one.
#[tokio::test]
async fn simulate_refuses_a_rest_path_that_ends_like_git_under_a_full_grant() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    let manifest = r#"package: { id: forge, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: acme, name: F }
apps:
  - about: { id: forge_app, name: Forge }
    credentials: [ { name: api_token, secret: true } ]
    connect:
      - id: keys
        kind: fields
        fields: [ { name: api_token, label: T, type: secret, required: true } ]
    tools:
      read:
        items:
          - { id: get_contents, name: Contents, host: forge.test.example, path: "/contents/**", methods: [GET] }
          - { id: git_fetch, name: Fetch, host: forge.test.example, path: "/**", methods: [GET, POST], git: fetch }
      write:
        items:
          - { id: git_push, name: Push, host: forge.test.example, path: "/**", methods: [GET, POST], git: push }
    hosts:
      - match: { host: forge.test.example }
        inject:
          - bearer: "{credentials.api_token}"
"#;
    let v = a.upload_with(manifest, &[]).await;
    let v = if v["status"] == "pending_approval" {
        a.act(&v["id"], "approve").await.1
    } else {
        v
    };
    assert_eq!(v["status"], "active", "{v}");
    let w = world(&h).await;
    let conn = Uuid::now_v7();
    sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref, access) VALUES ($1,$2,NULL,'forge_app','forge','1.0.0','forge','active','x','write')")
        .bind(conn).bind(w.org).execute(h.pool()).await.unwrap();
    let (s, v) = w
        .call(
            Method::PUT,
            &format!("/v1/agents/{}/grants/connections/{conn}", w.agent),
            Some(json!({"mode": "full"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let v = w
        .sim(
            "GET",
            "https://forge.test.example/contents/dir/git-upload-pack",
            None,
        )
        .await;
    assert_eq!(v["verdict"], "block", "{v}");
    assert_eq!(v["app"]["tool_id"], Value::Null, "{v}");
    assert_eq!(v["reason"], "rule", "{v}");
    assert_eq!(v["guidance_code"], "blocked_by_policy", "{v}");
    for scope in ["organization", "workspace"] {
        let t = &v["trace"][scope];
        assert_eq!(t["verdict"], "block", "{v}");
        let considered = t["considered"].as_array().unwrap();
        assert_eq!(considered.len(), 1, "no rule was consulted: {v}");
        assert_eq!(considered[0]["reason"], "ambiguous_tool", "{v}");
        assert_eq!(considered[0]["matched"], true, "{v}");
        assert_eq!(
            considered[0]["rule_name"],
            "This address could be a git operation or another of the app's tools, so it is refused",
            "{v}"
        );
    }
    for url in [
        "https://forge.test.example/o/r.git/git-upload-pack",
        "https://forge.test.example/anything",
    ] {
        let v = w.sim("GET", url, None).await;
        assert_eq!(v["verdict"], "allow", "{url}: {v}");
    }
}

/// (P6-GL2-3, SEC-199) The dry run of a push names the route by the update list in the body, as
/// the gateway does: a delete or a list it cannot read is the stricter route, the discovery and
/// a plain push the milder one.
#[tokio::test]
async fn simulate_a_push_names_the_route_by_its_update_list() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    let manifest = r#"package: { id: forge, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: acme, name: F }
apps:
  - about: { id: forge_app, name: Forge }
    credentials: [ { name: api_token, secret: true } ]
    connect:
      - id: keys
        kind: fields
        fields: [ { name: api_token, label: T, type: secret, required: true } ]
    tools:
      write:
        items:
          - id: change_code
            name: Change code
            description: Push branches and new tags
            host: forge.test.example
            path: "/**"
            methods: [GET, POST]
            routes:
              - { id: push_plain, path: "/*/*/**", methods: [GET, POST], git: push, push_updates: plain }
          - id: delete_or_overwrite
            name: Delete or overwrite
            description: Delete a branch or tag, or move a tag
            host: forge.test.example
            path: "/**"
            methods: [POST]
            routes:
              - { id: push_destructive, path: "/*/*/**", methods: [POST], git: push, push_updates: destructive_or_unreadable }
    approvals:
      push_plain: { title: Change code, fields: [{ label: Branches and tags, source: push_updates }] }
      push_destructive: { title: Delete or overwrite, fields: [{ label: Branches and tags, source: push_updates }] }
    hosts:
      - match: { host: forge.test.example }
        inject:
          - bearer: "{credentials.api_token}"
"#;
    let v = a.upload_with(manifest, &[]).await;
    let v = if v["status"] == "pending_approval" {
        a.act(&v["id"], "approve").await.1
    } else {
        v
    };
    assert_eq!(v["status"], "active", "{v}");
    let w = world(&h).await;
    let z = "0".repeat(40);
    let (o, n) = ("1".repeat(40), "2".repeat(40));
    let pkt = |d: String| format!("{:04x}{d}", d.len() + 4);
    let list = |old: &str, new: &str, name: &str| {
        format!("{}0000", pkt(format!("{old} {new} {name}\0report-status")))
    };
    let url = "https://forge.test.example/o/r.git/git-receive-pack";
    for (body, route) in [
        (list(&z, &o, "refs/heads/new"), "push_plain"),
        (list(&o, &n, "refs/heads/main"), "push_plain"),
        (list(&z, &o, "refs/tags/v1"), "push_plain"),
        ("0000".to_owned(), "push_plain"),
        (list(&o, &z, "refs/heads/gone"), "push_destructive"),
        (list(&o, &n, "refs/tags/v1"), "push_destructive"),
        ("garbage".to_owned(), "push_destructive"),
    ] {
        let v = w.sim("POST", url, Some(body.as_str())).await;
        assert_eq!(v["app"]["route_id"], route, "{body:?}: {v}");
    }
    let v = w
        .sim(
            "GET",
            "https://forge.test.example/o/r.git/info/refs?service=git-receive-pack",
            None,
        )
        .await;
    assert_eq!(v["app"]["route_id"], "push_plain", "{v}");
}

#[tokio::test]
async fn simulate_without_an_app_is_unchanged() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    install(&a).await;
    let w = world(&h).await;
    let v = w.sim("GET", "https://unrelated.example/x", None).await;
    assert_eq!(v["verdict"], "allow", "{v}");
    assert_eq!(v["app"], Value::Null, "{v}");
    assert_eq!(v["winning_credential"], Value::Null, "{v}");
    let _ = w.org;
}

/// (P5-CALDAV, D-275, SEC-109) A person-pinned server: the simulator identifies the `own_server`
/// app and its connection exactly as the gateway does: only the pinned `host:port`, over https, is
/// credentialed; another port, plain http, another host, a disabled connection get none.
#[tokio::test]
async fn simulate_an_own_server_origin_matches_the_gateway() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    let manifest = include_str!("../../../../plugins/builtin/caldav/plugin.yaml")
        .replace("publisher: aurora", "publisher: acme");
    let v = a
        .upload_with(
            &manifest,
            &[(
                "tests/dav.yaml",
                include_bytes!("../../../../plugins/builtin/caldav/tests/dav.yaml"),
            )],
        )
        .await;
    let v = if v["status"] == "pending_approval" {
        a.act(&v["id"], "approve").await.1
    } else {
        v
    };
    assert_eq!(v["status"], "active", "{v}");
    let w = world(&h).await;
    let conn = Uuid::now_v7();
    sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref, access, metadata) VALUES ($1,$2,NULL,'caldav','caldav','1.0.0','alice at dav','active','x','write', $3)")
        .bind(conn).bind(w.org)
        .bind(json!({"url": "https://dav.example.test/dav/", "hosts": ["dav.example.test:443"]}))
        .execute(h.pool()).await.unwrap();
    let (s, v) = w
        .call(
            Method::PUT,
            &format!("/v1/agents/{}/grants/connections/{conn}", w.agent),
            Some(json!({
                "mode": "custom",
                "allow_tools": ["discover_calendars", "query_events"],
                "ask_tools": ["put_event"],
            })),
        )
        .await;
    assert_eq!(s, 200, "{v}");

    let v = w
        .sim(
            "PROPFIND",
            "https://dav.example.test/dav/calendars/alice/",
            None,
        )
        .await;
    assert_eq!(v["verdict"], "allow", "{v}");
    assert_eq!(v["app"]["app_id"], "caldav", "{v}");
    assert_eq!(v["app"]["tool_id"], "discover_calendars", "{v}");
    assert_eq!(v["winning_credential"]["id"], conn.to_string(), "{v}");
    assert_eq!(v["winning_credential"]["kind"], "connection", "{v}");
    let v = w
        .sim(
            "PUT",
            "https://DAV.example.test/dav/calendars/alice/e.ics",
            Some("BEGIN:VCALENDAR"),
        )
        .await;
    assert_eq!(v["verdict"], "needs_approval", "{v}");
    assert_eq!(v["app"]["tool_id"], "put_event", "{v}");

    // Nothing is credentialed anywhere else.
    for url in [
        "https://dav.example.test:8443/dav/",
        "http://dav.example.test/dav/",
        "https://other.example.test/dav/",
    ] {
        let v = w.sim("PROPFIND", url, None).await;
        assert_eq!(v["winning_credential"], Value::Null, "{url}: {v}");
        assert_eq!(v["candidates"].as_array().unwrap().len(), 0, "{url}: {v}");
    }
    // A disabled connection is no candidate either.
    sqlx::query("UPDATE app_connections SET status = 'disabled' WHERE id = $1")
        .bind(conn)
        .execute(h.pool())
        .await
        .unwrap();
    let v = w
        .sim("PROPFIND", "https://dav.example.test/dav/", None)
        .await;
    assert_eq!(v["winning_credential"], Value::Null, "{v}");
}

/// (FIX-382, C-1283) An app with `grants.block_untooled: writes`: the grant response carries
/// `block_untooled_writes` (and `block_untooled: false`), and the dry run decides by method under
/// a full grant as the gateway does: an untooled change is blocked before any rule, an untooled
/// read and a tooled change are allowed.
#[tokio::test]
async fn block_untooled_writes_is_reported_and_simulated_by_method() {
    let h = Harness::new().await;
    let a = setup(&h).await;
    let manifest = r#"package: { id: forge, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: acme, name: F }
apps:
  - about: { id: forge_app, name: Forge }
    credentials: [ { name: api_token, secret: true } ]
    connect:
      - id: keys
        kind: fields
        fields: [ { name: api_token, label: T, type: secret, required: true } ]
    grants: { block_untooled: writes }
    tools:
      read:
        items:
          - { id: get_contents, name: Contents, host: forge.test.example, path: "/contents/*", methods: [GET] }
      write:
        items:
          - { id: put_contents, name: Put contents, host: forge.test.example, path: "/contents/*", methods: [PUT] }
    hosts:
      - match: { host: forge.test.example }
        inject:
          - bearer: "{credentials.api_token}"
"#;
    let v = a.upload_with(manifest, &[]).await;
    let v = if v["status"] == "pending_approval" {
        a.act(&v["id"], "approve").await.1
    } else {
        v
    };
    assert_eq!(v["status"], "active", "{v}");
    let w = world(&h).await;
    let conn = Uuid::now_v7();
    sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref, access) VALUES ($1,$2,NULL,'forge_app','forge','1.0.0','forge','active','x','write')")
        .bind(conn).bind(w.org).execute(h.pool()).await.unwrap();
    let (s, v) = w
        .call(
            Method::PUT,
            &format!("/v1/agents/{}/grants/connections/{conn}", w.agent),
            Some(json!({"mode": "full"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v["app_restrictions"],
        json!({"custom_only": false, "block_untooled": false, "block_untooled_writes": true}),
        "{v}"
    );
    for (method, url, verdict) in [
        ("PUT", "https://forge.test.example/contents/a", "allow"),
        ("GET", "https://forge.test.example/contents/a", "allow"),
        ("GET", "https://forge.test.example/other", "allow"),
        ("DELETE", "https://forge.test.example/contents/a", "block"),
        ("POST", "https://forge.test.example/other", "block"),
        ("PUT", "https://forge.test.example/other", "block"),
    ] {
        let v = w.sim(method, url, None).await;
        assert_eq!(v["verdict"], verdict, "{method} {url}: {v}");
        if verdict == "block" {
            assert_eq!(v["app"]["tool_id"], Value::Null, "{v}");
            let t = &v["trace"]["workspace"];
            assert_eq!(
                t["considered"][0]["reason"], "block_untooled",
                "{method} {url}: {v}"
            );
        }
    }
}
