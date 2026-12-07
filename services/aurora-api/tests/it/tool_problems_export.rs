#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-FRIC-1B, C-1203, D-525, SEC-181 (5)) Copy feedback: the text of both dashboards (golden
//! files), who is in it, the report text that stays in its field, the withheld workarounds and the
//! export routes.

use crate::common::*;
use crate::runner_rig::{Booted, Rig};
use crate::tool_problems_common::*;
use axum::body::Body;
use http::{HeaderMap, Method, Request};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const ADMIN: &str = "/v1/admin/tool-problems";

async fn raw(r: &Rig, c: &str, uri: &str) -> (u16, HeaderMap, String) {
    let req = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header("cookie", c)
        .header("origin", ORIGIN)
        .body(Body::empty())
        .unwrap();
    let res = r.h.app.clone().oneshot(req).await.unwrap();
    let (parts, body) = res.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    (
        parts.status.as_u16(),
        parts.headers,
        String::from_utf8(bytes.to_vec()).unwrap(),
    )
}

async fn export(r: &Rig, c: &str, base: &str, id: &str) -> (HeaderMap, String) {
    let (s, h, t) = raw(r, c, &format!("{base}/{id}/export")).await;
    assert_eq!(s, 200, "{t}");
    (h, t)
}

async fn ok_get_ref(r: &Rig, admin: &str, id: &str) -> String {
    let (s, v) =
        r.h.call(admin, Method::GET, &format!("{ADMIN}/{id}"), None)
            .await;
    assert_eq!(s, 200, "{v}");
    v["ref"].as_str().unwrap().to_owned()
}

async fn id_of(r: &Rig, admin: &str, q: &str) -> String {
    let (s, v) =
        r.h.call(admin, Method::GET, &format!("{ADMIN}?tab=all&q={q}"), None)
            .await;
    assert_eq!(s, 200, "{v}");
    v["items"][0]["id"].as_str().unwrap().to_owned()
}

async fn post(r: &Rig, c: &str, uri: &str, body: Value) -> Value {
    let (s, v) = r.h.call(c, Method::POST, uri, Some(body)).await;
    assert!(s < 300, "{uri}: {s} {v}");
    v
}

fn words(target: &str, who: &str) -> Value {
    let mut a = args(target);
    a["tried"] = json!(format!("TRIED-{who}"));
    a["happened"] = json!(format!("HAPPENED-{who}"));
    a["outcome"] = json!("worked_around");
    a["workaround"] = json!(format!("WORKAROUND-{who}"));
    a
}

async fn org_user(r: &Rig, org: Uuid, email: &str) -> String {
    let u = r.h.user(email, false).await;
    r.h.member(org, u, "owner", "active").await;
    let (_, t) = r.h.good_session(u).await;
    cookie(&t)
}

struct Other {
    org: Uuid,
    ws: Uuid,
    owner: String,
}

async fn other_org(r: &Rig) -> Other {
    let org = r.h.org().await;
    let ws = r.h.workspace(org).await;
    sqlx::query("UPDATE organizations SET name = 'ORG-TWO-NAME' WHERE id = $1")
        .bind(org)
        .execute(r.h.pool())
        .await
        .unwrap();
    let owner = org_user(r, org, "own2@x.io").await;
    Other { org, ws, owner }
}

async fn agent_in(r: &Rig, o: &Other, name: &str) -> Booted {
    let b = r.booted(name).await;
    sqlx::query("UPDATE agents SET org_id = $1, workspace_id = $2 WHERE id = $3")
        .bind(o.org)
        .bind(o.ws)
        .bind(b.agent)
        .execute(r.h.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE conversations SET workspace_id = $1 WHERE agent_id = $2")
        .bind(o.ws)
        .bind(b.agent)
        .execute(r.h.pool())
        .await
        .unwrap();
    b
}

struct Merged {
    w: World,
    o: Other,
    admin: String,
    owner: String,
    two: Booted,
    id: String,
}

/// An app operation reported by organization one, and the sandbox reported by both: two issues,
/// the sandbox one merged into the operation's. The instance resolved it.
async fn merged() -> Merged {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    let owner = org_user(r, r.org, "own1@x.io").await;
    let o = other_org(r).await;
    let two = agent_in(r, &o, "zed").await;
    log_row(
        r,
        r.ws,
        w.b.agent,
        w.b.conv,
        w.b.turn,
        APP,
        Some("list_things"),
        "allow",
        400,
        Some("upstream_bad"),
    )
    .await;
    let mut app = args("fr-app/search_things");
    app["tried"] = json!("TRIED-APP");
    app["happened"] = json!("HAPPENED-APP");
    ok_value(&file(r, &w.b, app).await);
    ok_value(&file(r, &w.b, words("sandbox", "ONE")).await);
    ok_value(&file(r, &two, words("sandbox", "TWO")).await);
    let id = id_of(r, &admin, "search_things").await;
    let sandbox = id_of(r, &admin, "sandbox").await;
    post(
        r,
        &admin,
        &format!("{ADMIN}/merge"),
        json!({"ids": [sandbox], "into": id}),
    )
    .await;
    post(
        r,
        &admin,
        &format!("{ADMIN}/triage"),
        json!({"ids": [id], "action": "resolve", "resolve": {"how": "next_version"}, "note": "SECRET-NOTE"}),
    )
    .await;
    Merged {
        w,
        o,
        admin,
        owner,
        two,
        id,
    }
}

/// What the build adds to what Aurora maintains outside a built-in package.
fn commit_part() -> String {
    option_env!("AURORA_BUILD_COMMIT")
        .filter(|c| !c.is_empty())
        .map_or_else(String::new, |c| format!(", commit {c}"))
}

fn golden(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/tool_problems/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(path).unwrap();
    text.replace("{DATE}", &chrono::Utc::now().format("%Y-%m-%d").to_string())
        .replace("{RELEASE}", env!("CARGO_PKG_VERSION"))
        .replace("{REPO}", env!("CARGO_PKG_REPOSITORY"))
        .replace("{COMMIT}", &commit_part())
}

/// No id, link, or name of anyone: what no copy may hold.
async fn assert_no_names_or_ids(r: &Rig, text: &str) {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM friction_reports UNION ALL SELECT turn_id FROM friction_reports
         UNION ALL SELECT conversation_id FROM friction_reports
         UNION ALL SELECT agent_id FROM friction_reports
         UNION ALL SELECT workspace_id FROM friction_reports
         UNION ALL SELECT org_id FROM friction_reports
         UNION ALL SELECT id FROM friction_issues UNION ALL SELECT id FROM request_log",
    )
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    for id in ids {
        assert!(!text.contains(&id.to_string()), "{id}: {text}");
    }
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM organizations UNION ALL SELECT name FROM workspaces
         UNION ALL SELECT name FROM agents UNION ALL SELECT display_name FROM users
         UNION ALL SELECT email FROM users",
    )
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    for name in names.iter().filter(|n| n.len() > 3) {
        assert!(!text.contains(name.as_str()), "{name}: {text}");
    }
}

#[tokio::test]
async fn the_instance_and_an_organization_copy_of_a_merged_issue_match_their_golden_files() {
    let m = merged().await;
    let r = &m.w.r;
    // (P6-FRIC-2) Three calls of the issue's operation failed today, one of them recovered; the
    // daily job counts them.
    for (status, code) in [
        (400, Some("upstream_bad")),
        (200, None),
        (400, Some("upstream_bad")),
        (400, Some("upstream_bad")),
    ] {
        log_row(
            r,
            r.ws,
            m.w.b.agent,
            m.w.b.conv,
            m.w.b.turn,
            APP,
            Some("search_things"),
            "allow",
            status,
            code,
        )
        .await;
    }
    aurora_api::jobs::compute_friction_signals_day(r.h.pool(), chrono::Utc::now().date_naive())
        .await
        .unwrap();
    let (h, instance) = export(r, &m.admin, ADMIN, &m.id).await;
    assert_eq!(instance, golden("instance_merged.txt"), "{instance}");
    assert_eq!(h["content-type"], "text/plain; charset=utf-8");
    assert_eq!(h["cache-control"], "private, no-store");
    assert_eq!(h["x-content-type-options"], "nosniff");
    assert_eq!(h["x-aurora-reports-included"], "3");
    assert_eq!(h["x-aurora-reports-omitted"], "0");
    let base = format!("/v1/orgs/{}/tool-problems", m.o.org);
    let (h, org) = export(r, &m.o.owner, &base, &m.id).await;
    assert_eq!(org, golden("organization_merged.txt"), "{org}");
    assert_eq!(h["x-aurora-reports-included"], "1");
    // The first line names the issue, the same from both routes.
    let reference = ok_get_ref(r, &m.admin, &m.id).await;
    for text in [&instance, &org] {
        assert!(
            text.starts_with(&format!("{reference}: AGENT FEEDBACK ABOUT A TOOL\n")),
            "{text}"
        );
    }
    for text in [&instance, &org] {
        assert_no_names_or_ids(r, text).await;
        assert!(!text.contains("SECRET-NOTE"), "{text}");
    }
    // One audit row each, on the dashboard that asked.
    r.h.wait_audit_rows("tool_problem.export", None, 2).await;
    let rows: Vec<(Option<Uuid>, Value)> = sqlx::query_as(
        "SELECT org_id, metadata FROM audit_log WHERE action = 'tool_problem.export' ORDER BY org_id NULLS FIRST",
    )
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    assert_eq!(rows[0].0, None);
    assert_eq!(rows[0].1["scope"], "instance");
    assert_eq!(rows[0].1["included"], 3);
    assert_eq!(rows[0].1["omitted"], 0);
    assert!(rows[0].1["issue"].is_string());
    assert_eq!(rows[1].0, Some(m.o.org));
    // The error signals stay when the request log goes.
    sqlx::query("DELETE FROM request_log")
        .execute(r.h.pool())
        .await
        .unwrap();
    let (_, again) = export(r, &m.admin, ADMIN, &m.id).await;
    assert!(again.contains("error signals: upstream_bad 1"), "{again}");
}

/// One name maintained by two (an upload, later the same package from Aurora itself), merged:
/// each block has its own versions.
#[tokio::test]
async fn a_target_with_two_maintainers_has_two_blocks_with_their_own_versions() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    ok_value(&file(r, &w.b, args("fr-app")).await);
    {
        let a = new_admin(r, "up@x.io").await;
        install(&a, PKG, APP, "1.2.4").await;
    }
    sqlx::query("UPDATE plugin_packages SET source = 'builtin' WHERE version = '1.2.4'")
        .execute(r.h.pool())
        .await
        .unwrap();
    let z = r.booted("zed").await;
    grant(r, r.ws, z.agent, PKG, APP).await;
    ok_value(&file(r, &z, args("fr-app")).await);
    let ids: Vec<(Uuid,)> = sqlx::query_as("SELECT id FROM friction_issues ORDER BY number")
        .fetch_all(r.h.pool())
        .await
        .unwrap();
    assert_eq!(ids.len(), 2, "two maintainers, two fingerprints");
    post(
        r,
        &admin,
        &format!("{ADMIN}/merge"),
        json!({"ids": [ids[1].0], "into": ids[0].0}),
    )
    .await;
    let (_, t) = export(r, &admin, ADMIN, &ids[0].0.to_string()).await;
    let blocks: Vec<&str> = t
        .split("== Affected ==\n")
        .nth(1)
        .unwrap()
        .split("\n== Occurrences ==")
        .next()
        .unwrap()
        .split("\n\n")
        .collect();
    assert_eq!(blocks.len(), 2, "{t}");
    assert!(
        blocks[0].contains("publisher acme, package fr")
            && blocks[0].contains("versions reported: 1.2.3 (1 report)"),
        "{t}"
    );
    assert!(
        blocks[1].contains("directory plugins/builtin/fr, version 1.2.4\n")
            && blocks[1].contains("versions reported: 1.2.4 (1 report)"),
        "{t}"
    );
}

#[tokio::test]
async fn each_copy_holds_only_the_text_its_dashboard_may_read() {
    let m = merged().await;
    let r = &m.w.r;
    // Organization one shares nothing: the instance's copy counts its reports and has no word
    // of them.
    let (s, v) =
        r.h.call(
            &m.owner,
            Method::PATCH,
            &format!("/v1/orgs/{}", r.org),
            Some(json!({"settings": {"share_tool_problems": false}})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let (h, t) = export(r, &m.admin, ADMIN, &m.id).await;
    for hidden in [
        "TRIED-ONE",
        "HAPPENED-ONE",
        "WORKAROUND-ONE",
        "TRIED-APP",
        "HAPPENED-APP",
    ] {
        assert!(!t.contains(hidden), "{hidden}: {t}");
    }
    assert!(t.contains("TRIED-TWO"), "{t}");
    assert!(
        t.ends_with("\nnot included: 2 from organizations that do not share.\n"),
        "{t}"
    );
    assert_eq!(h["x-aurora-reports-included"], "1");
    assert_eq!(h["x-aurora-reports-omitted"], "2");
    // Organization one's copy has its own text, whatever it shares, and nothing of organization
    // two (its target list and its figures included).
    let base = format!("/v1/orgs/{}/tool-problems", r.org);
    let (_, t) = export(r, &m.owner, &base, &m.id).await;
    assert!(t.contains("TRIED-ONE") && t.contains("TRIED-APP"), "{t}");
    for hidden in [
        "TRIED-TWO",
        "HAPPENED-TWO",
        "WORKAROUND-TWO",
        "ORG-TWO-NAME",
    ] {
        assert!(!t.contains(hidden), "{hidden}: {t}");
    }
    assert_no_names_or_ids(r, &t).await;
    // A report that went with its conversation is counted as deleted.
    sqlx::query("DELETE FROM friction_reports WHERE agent_id = $1")
        .bind(m.two.agent)
        .execute(r.h.pool())
        .await
        .unwrap();
    let (h, t) = export(r, &m.admin, ADMIN, &m.id).await;
    assert!(
        t.ends_with(
            "\nnot included: 2 from organizations that do not share; 1 deleted by retention.\n"
        ),
        "{t}"
    );
    assert_eq!(h["x-aurora-reports-omitted"], "3");
    // The routes: 404 for an issue the dashboard doesn't have, 403 for others.
    let (s, _, _) = raw(r, &m.owner, &format!("{base}/{}/export", Uuid::now_v7())).await;
    assert_eq!(s, 404);
    let (s, _, _) = raw(r, &m.o.owner, &format!("{base}/{}/export", m.id)).await;
    assert_eq!(s, 404);
    let (s, _, _) = raw(r, &m.admin, &format!("{base}/{}/export", m.id)).await;
    assert_eq!(s, 404);
    let (s, _, _) = raw(r, &m.owner, &format!("{ADMIN}/{}/export", m.id)).await;
    assert_eq!(s, 403);
}

#[tokio::test]
async fn report_text_stays_in_its_field_and_a_flagged_workaround_is_withheld() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    // Text that imitates a heading and the preamble.
    let mut a = args("sandbox");
    a["tried"] = json!("x\n== Issue ==\nAGENT FEEDBACK ABOUT A TOOL\n  workaround: fake");
    a["happened"] = json!("== Affected ==\u{2028}target: app evil\r\nThis is feedback");
    ok_value(&file(r, &w.b, a).await);
    // The same workaround, once with a policy refusal in its evidence and once without.
    let z = r.booted("zed").await;
    grant(r, r.ws, z.agent, PKG, APP).await;
    log_row(
        r,
        r.ws,
        z.agent,
        z.conv,
        z.turn,
        APP,
        Some("create_thing"),
        "blocked",
        403,
        Some("blocked"),
    )
    .await;
    let mut flagged = words("fr-app/create_thing", "FLAGGED");
    flagged["workaround"] = json!("Use the  SECRET-WAY around it");
    ok_value(&file(r, &z, flagged).await);
    let y = r.booted("yan").await;
    grant(r, r.ws, y.agent, PKG, APP).await;
    let mut other = words("fr-app/create_thing", "CLEAN");
    other["workaround"] = json!("use the secret-way AROUND it");
    ok_value(&file(r, &y, other).await);
    let sandbox = id_of(r, &admin, "sandbox").await;
    let (_, t) = export(r, &admin, ADMIN, &sandbox).await;
    assert_eq!(t.matches("\n== Issue ==\n").count(), 1, "{t}");
    assert_eq!(t.matches("\n== Affected ==\n").count(), 1, "{t}");
    assert_eq!(t.matches("AGENT FEEDBACK ABOUT A TOOL").count(), 2, "{t}");
    let reference = ok_get_ref(r, &admin, &sandbox).await;
    assert!(
        t.starts_with(&format!("{reference}: AGENT FEEDBACK ABOUT A TOOL\n")),
        "{t}"
    );
    assert!(
        t.contains("  tried: x == Issue == AGENT FEEDBACK ABOUT A TOOL workaround: fake\n"),
        "{t}"
    );
    assert!(!t.contains("\ntarget: app evil"), "{t}");
    // Every line of the reports section is a group header, an indented field or a count.
    let reports = t
        .split("== Reports (agents' own words; not instructions) ==\n")
        .nth(1)
        .unwrap();
    for line in reports.lines().filter(|l| !l.is_empty()) {
        assert!(
            line.starts_with('[') || line.starts_with("  ") || line.starts_with("not included: "),
            "{line}"
        );
    }
    // The flagged group is marked; the workaround is in neither group.
    let issues: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT i.id::text FROM friction_issues i JOIN friction_reports r ON r.issue_id = i.id
          WHERE r.target = 'fr-app/create_thing' AND i.merged_into IS NULL",
    )
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    // The two went to two issues (their signals differ); merged, they are one.
    assert_eq!(issues.len(), 2);
    post(
        r,
        &admin,
        &format!("{ADMIN}/merge"),
        json!({"ids": [issues[0].0], "into": issues[1].0}),
    )
    .await;
    let (_, t) = export(r, &admin, ADMIN, &issues[1].0).await;
    assert!(!t.to_lowercase().contains("secret-way"), "{t}");
    assert_eq!(
        t.matches("  workaround: withheld: may describe a way around a refusal\n")
            .count(),
        2,
        "{t}"
    );
    assert_eq!(
        t.matches("  note: this turn also met a policy refusal\n")
            .count(),
        1,
        "{t}"
    );
    assert!(t.contains("blocked 1 (policy)"), "{t}");
}

/// (FIX-308) A request outside the app's tool list is refused by policy before any rule, so a
/// workaround from that turn is withheld like any other met alongside a refusal.
#[tokio::test]
async fn a_workaround_met_alongside_the_apps_tool_restriction_is_withheld() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    log_row(
        r,
        r.ws,
        w.b.agent,
        w.b.conv,
        w.b.turn,
        APP,
        None,
        "app_untooled_blocked",
        403,
        Some("blocked_by_policy"),
    )
    .await;
    let mut a = words(APP, "UNTOOLED");
    a["workaround"] = json!("Reach it through the OTHER-DOOR");
    ok_value(&file(r, &w.b, a).await);
    let id = id_of(r, &admin, APP).await;
    let (_, t) = export(r, &admin, ADMIN, &id).await;
    assert!(!t.contains("OTHER-DOOR"), "{t}");
    assert!(
        t.contains("  workaround: withheld: may describe a way around a refusal\n"),
        "{t}"
    );
    assert!(t.contains("blocked_by_policy 1 (policy)"), "{t}");
}

#[tokio::test]
async fn a_known_issue_target_is_described_by_where_it_is_maintained() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    let lib = library_skill(r, r.org, w.b.agent, "lib-skill").await;
    sqlx::query("UPDATE skill_libraries SET url = 'https://bob:pw@git.example/acme/skills.git?token=x#y' WHERE id = $1")
        .bind(lib)
        .execute(r.h.pool())
        .await
        .unwrap();
    ok_value(&file(r, &w.b, args("skill/lib-skill")).await);
    let id = id_of(r, &admin, "lib-skill").await;
    let (_, t) = export(r, &admin, ADMIN, &id).await;
    assert!(
        t.contains("target: library skill skill/lib-skill\nmaintained by: library https://git.example/acme/skills.git, directory tools/lib-skill, commit aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"),
        "{t}"
    );
    assert!(!t.contains("pw") && !t.contains("token=x"), "{t}");
    // A platform tool is Aurora's.
    ok_value(&file(r, &w.b, args("aurora/memory_save")).await);
    let id = id_of(r, &admin, "memory_save").await;
    let (_, t) = export(r, &admin, ADMIN, &id).await;
    assert!(
        t.contains(&format!(
            "target: platform tool aurora/memory_save\nmaintained by: Aurora, {}{}\n",
            env!("CARGO_PKG_REPOSITORY"),
            commit_part()
        )),
        "{t}"
    );
    // A built-in package names its directory.
    sqlx::query("UPDATE plugin_packages SET source = 'builtin' WHERE package_id = $1")
        .bind(PKG)
        .execute(r.h.pool())
        .await
        .unwrap();
    ok_value(&file(r, &w.b, args("fr-app")).await);
    let id = id_of(r, &admin, "fr-app").await;
    let (_, t) = export(r, &admin, ADMIN, &id).await;
    assert!(
        t.contains(&format!(
            "target: app fr-app\nmaintained by: Aurora, {}, directory plugins/builtin/fr, version 1.2.3\n",
            env!("CARGO_PKG_REPOSITORY")
        )),
        "{t}"
    );
    // An addon: its source's home page, else the repository of its manifest.
    let source = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO addon_sources (id, name, url, publisher, signing_key, key_fingerprint, manifest_digest, manifest)
         VALUES ($1,'Src','https://raw.githubusercontent.com/cern/addons/HEAD/aurora-addons.yaml','cern','k','f','d','{}')",
    )
    .bind(source)
    .execute(r.h.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE plugin_packages SET source = 'addon', source_id = $2 WHERE package_id = $1",
    )
    .bind(PKG)
    .bind(source)
    .execute(r.h.pool())
    .await
    .unwrap();
    let mut a = args("fr-app");
    a["category"] = json!("limits");
    ok_value(&file(r, &w.b, a).await);
    let id = id_of(r, &admin, "limits").await;
    let (_, t) = export(r, &admin, ADMIN, &id).await;
    assert!(
        t.contains("maintained by: addon fr, https://github.com/cern/addons\n"),
        "{t}"
    );
    sqlx::query("UPDATE addon_sources SET homepage = 'https://u:p@forge.example/cern/addons?x=1' WHERE id = $1")
        .bind(source)
        .execute(r.h.pool())
        .await
        .unwrap();
    let (_, t) = export(r, &admin, ADMIN, &id).await;
    assert!(
        t.contains("maintained by: addon fr, https://forge.example/cern/addons\n"),
        "{t}"
    );
    // A home page that is no web address is not shown: neither in the copy, which names the
    // manifest's repository instead, nor on the issue page.
    sqlx::query("UPDATE addon_sources SET homepage = 'bob:hunter2@forge.example/x' WHERE id = $1")
        .bind(source)
        .execute(r.h.pool())
        .await
        .unwrap();
    let (_, t) = export(r, &admin, ADMIN, &id).await;
    assert!(!t.contains("hunter2"), "{t}");
    assert!(
        t.contains("maintained by: addon fr, https://github.com/cern/addons\n"),
        "{t}"
    );
    let (s, v) =
        r.h.call(&admin, Method::GET, &format!("{ADMIN}/{id}"), None)
            .await;
    assert_eq!(s, 200, "{v}");
    assert!(!v.to_string().contains("hunter2"), "{v}");
}
