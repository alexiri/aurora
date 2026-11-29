#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-FRIC-1A) The world the tool-problem tests share: an installed app with an operations file,
//! catalogue tools and an app skill, an agent that can use it, and helpers to file a report over
//! the real runner plane.

use crate::common::*;
use crate::plugins_lifecycle::{Admin, setup};
use crate::runner_rig::{Booted, Rig, rig};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) const APP: &str = "fr-app";
pub(crate) const PKG: &str = "fr";

fn pkg_yaml(pkg: &str, app: &str, version: &str) -> String {
    format!(
        "package: {{ id: {pkg}, version: {version}, contract: 1, min_core: 0.1.0, publisher: acme, name: P }}\n\
apps:\n  - about: {{ id: {app}, name: {app} app }}\n    credentials: [ {{ name: api_token, secret: true }} ]\n    connect:\n      - id: api_key\n        kind: fields\n        fields: [ {{ name: api_token, label: T, type: secret, required: true }} ]\n    hosts:\n      - match: {{ host: \"api.{app}.example\" }}\n        inject:\n          - bearer: \"{{credentials.api_token}}\"\n    agent:\n      summary: \"Things.\"\n      operations: operations.json\n    tools:\n      read:\n        items:\n          - {{ id: list_things, name: List things, host: api.{app}.example, path: /things, methods: [GET] }}\n      write:\n        items:\n          - {{ id: create_thing, name: Create a thing, host: api.{app}.example, path: /things, methods: [POST] }}\n"
    )
}

const OPERATIONS: &str = r#"{"format":"aurora.operations/1","operations":[
 {"id":"search_things","method":"GET","path":"/things","summary":"Search things"},
 {"id":"odd_thing","method":"DELETE","path":"/nowhere","summary":"Not mapped"}
]}"#;

/// Uploads and approves the package `pkg` (app `app`) with one app skill named `<app>-steps`.
pub(crate) async fn install(a: &Admin<'_>, pkg: &str, app: &str, version: &str) {
    let skill = format!(
        "---\nname: {app}-steps\ndescription: Steps\n---\n\n# Steps\n\nUse search_things to find things.\n"
    );
    let skill_path = format!("skills/{app}/{app}-steps/SKILL.md");
    let ops_path = format!("agent/{app}/operations.json");
    let v = a
        .upload_with(
            &pkg_yaml(pkg, app, version),
            &[
                (skill_path.as_str(), skill.as_bytes()),
                (ops_path.as_str(), OPERATIONS.as_bytes()),
            ],
        )
        .await;
    assert_eq!(v["status"], "pending_approval", "{v}");
    let (s, p) = a.act(&v["id"], "approve").await;
    assert_eq!(s, 200, "{p}");
}

/// An active connection of `app` in `ws` with a full grant for `agent`.
pub(crate) async fn grant(r: &Rig, ws: Uuid, agent: Uuid, pkg: &str, app: &str) -> Uuid {
    let conn = Uuid::now_v7();
    sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref) VALUES ($1,$2,$3,$4,$5,'1.0.0',$6,'active','REF')")
        .bind(conn).bind(r.org).bind(ws).bind(app).bind(pkg).bind(format!("acct-{conn}")).execute(r.h.pool()).await.unwrap();
    sqlx::query("INSERT INTO grants (id, workspace_id, agent_id, connection_id, mode) VALUES ($1,$2,$3,$4,'full')")
        .bind(Uuid::now_v7()).bind(ws).bind(agent).bind(conn).execute(r.h.pool()).await.unwrap();
    conn
}

/// A library skill row held by `agent` (a skill with `library_id`), pinned at `aaaa…`.
pub(crate) async fn library_skill(r: &Rig, org: Uuid, agent: Uuid, name: &str) -> Uuid {
    let lib = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO skill_libraries (id, org_id, label, url, repo) VALUES ($1,$2,$3,$4,'git.example/acme/skills')",
    )
    .bind(lib)
    .bind(org)
    .bind(format!("lib-{name}-{lib}"))
    .bind(format!("https://git.example/acme/{name}"))
    .execute(r.h.pool())
    .await
    .unwrap();
    pin(r, agent, lib, name, &"a".repeat(40), "2026-01-02T03:04:05Z").await;
    lib
}

/// Pins `name` of the library for `agent` at `commit`, pinned at `at`.
pub(crate) async fn pin(r: &Rig, agent: Uuid, lib: Uuid, name: &str, commit: &str, at: &str) {
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM agents WHERE id = $1")
        .bind(agent)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO skills (id, org_id, agent_id, name, description, body, enabled, created_by_kind,
            library_id, library_label, library_repo, library_path, library_commit_sha, library_blobs,
            library_content_sha256, library_pinned_at)
         VALUES ($1,$2,$3,$4,'From the library','body',true,'user',$5,'lib','acme/skills',
                 'tools/' || $4, $6, '{\"SKILL.md\":\"b1\"}'::jsonb,'\\x00',$7::timestamptz)",
    )
    .bind(Uuid::now_v7())
    .bind(org)
    .bind(agent)
    .bind(name)
    .bind(lib)
    .bind(commit)
    .bind(at)
    .execute(r.h.pool())
    .await
    .unwrap();
}

/// Another instance administrator with a trusted `acme` key, to install more package versions.
pub(crate) async fn new_admin<'a>(r: &'a Rig, email: &str) -> Admin<'a> {
    let c = instance_admin(&r.h, email).await;
    Admin::trust(&r.h, c).await
}

pub(crate) struct World {
    pub(crate) r: Rig,
    pub(crate) b: Booted,
}

/// Instance settings written through the API take effect only on a harness that has the
/// deployment's configuration source.
fn with_settings(r: &mut Rig) {
    r.h.state = r.h.state.clone().with_config_source(config_source(""));
    r.h.app = test_router(r.h.state.clone());
}

/// The rig with the app installed and agent `ada` (booted) granted it.
pub(crate) async fn world() -> World {
    let mut r = rig().await;
    with_settings(&mut r);
    {
        let a = setup(&r.h).await;
        install(&a, PKG, APP, "1.2.3").await;
    }
    let b = r.booted("ada").await;
    grant(&r, r.ws, b.agent, PKG, APP).await;
    World { r, b }
}

pub(crate) fn args(target: &str) -> Value {
    json!({"target": target, "category": "error_unclear", "outcome": "gave_up",
           "tried": "I searched for things", "happened": "The error did not say why"})
}

/// Files `a` as booted agent `b`; returns the whole tool result.
pub(crate) async fn file(r: &Rig, b: &Booted, a: Value) -> Value {
    r.tool(b, "friction_report", a).await
}

/// The JSON value of a successful tool result.
pub(crate) fn ok_value(v: &Value) -> Value {
    assert_eq!(v["ok"], true, "{v}");
    v["content"][0]["value"].clone()
}

pub(crate) fn err_code(v: &Value) -> &str {
    assert_eq!(v["ok"], false, "{v}");
    v["error"]["code"].as_str().unwrap()
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn log_row(
    r: &Rig,
    ws: Uuid,
    agent: Uuid,
    conv: Uuid,
    turn: Uuid,
    app: &str,
    tool: Option<&str>,
    decision: &str,
    status: i32,
    error_code: Option<&str>,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO request_log (id, ts, org_id, workspace_id, agent_id, conversation_id, turn_id,
            credential_kind, lane, method, host, path, app_id, tool_id, decision, status,
            error_code, latency_ms)
         VALUES ($1, now(), $2,$3,$4,$5,$6,'agent','mitm','GET','secret-host.example','/secret/path/42',
            $7,$8,$9,$10,$11,1)",
    )
    .bind(id)
    .bind(r.org)
    .bind(ws)
    .bind(agent)
    .bind(conv)
    .bind(turn)
    .bind(app)
    .bind(tool)
    .bind(decision)
    .bind(status)
    .bind(error_code)
    .execute(r.h.pool())
    .await
    .unwrap();
    id
}

pub(crate) async fn scalar_i64(r: &Rig, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

/// The session cookie of a new instance admin.
pub(crate) async fn instance_admin(h: &Harness, email: &str) -> String {
    let u = h.user(email, true).await;
    let (_, t) = h.good_session(u).await;
    cookie(&t)
}
