#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-FRIC-1A, C-1196..C-1198, D-527(f), SEC-181 (2)) Who reads what: the instance's and an
//! organization's lists, issues and reports, the list query, the sharing switch, settings and
//! retention.

use crate::common::*;
use crate::runner_rig::{Booted, Rig};
use crate::tool_problems_common::*;
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

/// A second organization with a booted agent that has no app (it reports platform targets).
struct Other {
    org: Uuid,
    b: Booted,
}

async fn other_org(r: &Rig) -> Other {
    let org = r.h.org().await;
    let ws = r.h.workspace(org).await;
    let b = r.booted("zed").await;
    // Move the booted agent into the other organization.
    sqlx::query("UPDATE agents SET org_id = $1, workspace_id = $2 WHERE id = $3")
        .bind(org)
        .bind(ws)
        .bind(b.agent)
        .execute(r.h.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE conversations SET workspace_id = $1 WHERE agent_id = $2")
        .bind(ws)
        .bind(b.agent)
        .execute(r.h.pool())
        .await
        .unwrap();
    Other { org, b }
}

/// An org `owner`/`admin`/`member` of `org` with a session cookie.
async fn org_user(r: &Rig, org: Uuid, email: &str, role: &str) -> String {
    let u = r.h.user(email, false).await;
    r.h.member(org, u, role, "active").await;
    let (_, t) = r.h.good_session(u).await;
    cookie(&t)
}

async fn get(r: &Rig, c: &str, uri: &str) -> (u16, Value) {
    r.h.call(c, Method::GET, uri, None).await
}

async fn ok_get(r: &Rig, c: &str, uri: &str) -> Value {
    let (s, v) = get(r, c, uri).await;
    assert_eq!(s, 200, "{uri}: {v}");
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

struct Setup {
    w: World,
    o: Other,
    admin: String,
    owner: String,
    owner2: String,
}

/// Org 1 (the rig's) and org 2 both report `sandbox`; org 2 shares nothing yet.
async fn two_orgs() -> Setup {
    let w = world().await;
    let o = other_org(&w.r).await;
    let admin = instance_admin(&w.r.h, "ia@x.io").await;
    let owner = org_user(&w.r, w.r.org, "own1@x.io", "owner").await;
    let owner2 = org_user(&w.r, o.org, "own2@x.io", "admin").await;
    ok_value(&file(&w.r, &w.b, words("sandbox", "ONE")).await);
    ok_value(&file(&w.r, &o.b, words("sandbox", "TWO")).await);
    Setup {
        w,
        o,
        admin,
        owner,
        owner2,
    }
}

async fn issue_id(r: &Rig, c: &str, base: &str) -> String {
    let v = ok_get(r, c, base).await;
    v["items"][0]["id"].as_str().unwrap().to_owned()
}

async fn set_share(r: &Rig, c: &str, org: Uuid, share: bool) -> (u16, Value) {
    r.h.call(
        c,
        Method::PATCH,
        &format!("/v1/orgs/{org}"),
        Some(json!({"settings": {"share_tool_problems": share}})),
    )
    .await
}

#[tokio::test]
async fn instance_admins_read_text_only_where_the_organization_shares_now() {
    let s = two_orgs().await;
    let r = &s.w.r;
    let id = issue_id(r, &s.admin, "/v1/admin/tool-problems").await;
    // Both share by default.
    let reports = ok_get(
        r,
        &s.admin,
        &format!("/v1/admin/tool-problems/{id}/reports"),
    )
    .await;
    let text = reports.to_string();
    assert!(
        text.contains("TRIED-ONE") && text.contains("TRIED-TWO"),
        "{text}"
    );
    assert_eq!(reports["hidden"], json!({"not_shared": 0, "deleted": 0}));
    assert!(reports["items"][0]["organization_label"].is_string());
    assert!(reports["items"][0]["evidence"]["conversation_id"].is_string());
    // Org 2 turns sharing off: its reports (filed while it shared) disappear at once, text,
    // labels and evidence links with them; the figures and structured fields stay.
    let (st, v) = set_share(r, &s.owner2, s.o.org, false).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["settings"]["share_tool_problems"], false);
    for uri in [
        "/v1/admin/tool-problems".to_owned(),
        format!("/v1/admin/tool-problems/{id}"),
        format!("/v1/admin/tool-problems/{id}/reports"),
    ] {
        let v = ok_get(r, &s.admin, &uri).await.to_string();
        for hidden in ["TRIED-TWO", "HAPPENED-TWO", "WORKAROUND-TWO"] {
            assert!(!v.contains(hidden), "{uri}: {v}");
        }
        assert!(!v.contains(&s.o.b.conv.to_string()), "{uri}: {v}");
    }
    let reports = ok_get(
        r,
        &s.admin,
        &format!("/v1/admin/tool-problems/{id}/reports"),
    )
    .await;
    assert_eq!(reports["items"].as_array().unwrap().len(), 1);
    assert_eq!(reports["hidden"], json!({"not_shared": 1, "deleted": 0}));
    let issue = ok_get(r, &s.admin, &format!("/v1/admin/tool-problems/{id}")).await;
    assert_eq!(
        issue["reports_hidden"],
        json!({"not_shared": 1, "deleted": 0})
    );
    assert_eq!(issue["counts"]["reports"], 2);
    assert_eq!(issue["counts"]["organizations"], 2);
    assert_eq!(issue["breakdown"]["outcome"]["worked_around"], 2);
    // A report filed while sharing is off is shown once it is on again (decided at reading).
    let mut a = words("aurora-agent", "WHILE-OFF");
    a["category"] = json!("limits");
    ok_value(&file(r, &s.o.b, a).await);
    let (st, v) = set_share(r, &s.owner2, s.o.org, true).await;
    assert_eq!(st, 200, "{v}");
    let list = ok_get(r, &s.admin, "/v1/admin/tool-problems?q=aurora-agent").await;
    let aid = list["items"][0]["id"].as_str().unwrap();
    let reports = ok_get(
        r,
        &s.admin,
        &format!("/v1/admin/tool-problems/{aid}/reports"),
    )
    .await;
    assert!(reports.to_string().contains("TRIED-WHILE-OFF"), "{reports}");
    let reports = ok_get(
        r,
        &s.admin,
        &format!("/v1/admin/tool-problems/{id}/reports"),
    )
    .await;
    assert!(reports.to_string().contains("TRIED-TWO"));
}

#[tokio::test]
async fn an_organization_sees_its_own_issues_and_text_and_nothing_of_another() {
    let s = two_orgs().await;
    let r = &s.w.r;
    let (o1, o2) = (r.org, s.o.org);
    // Org 2 alone also reports aurora-agent.
    ok_value(&file(r, &s.o.b, words("aurora-agent", "TWO-ONLY")).await);
    let l1 = ok_get(r, &s.owner, &format!("/v1/orgs/{o1}/tool-problems")).await;
    assert_eq!(l1["items"].as_array().unwrap().len(), 1, "{l1}");
    assert_eq!(l1["counts"]["all"], 1);
    let item = &l1["items"][0];
    assert_eq!(item["counts"]["reports"], 1);
    assert_eq!(item["counts"]["organizations"], 1);
    assert_eq!(
        item["global"],
        json!({"reports": 2, "agents": 2, "organizations": 2})
    );
    assert_eq!(item["daily"].as_array().unwrap().len(), 30);
    assert_eq!(item["daily"][29], 1);
    assert_eq!(item["trend"], 1);
    let id = item["id"].as_str().unwrap().to_owned();
    sqlx::query("UPDATE organizations SET name = 'ORG-TWO-NAME' WHERE id = $1")
        .bind(o2)
        .execute(r.h.pool())
        .await
        .unwrap();
    for uri in [
        format!("/v1/orgs/{o1}/tool-problems"),
        format!("/v1/orgs/{o1}/tool-problems/{id}"),
        format!("/v1/orgs/{o1}/tool-problems/{id}/reports"),
    ] {
        let v = ok_get(r, &s.owner, &uri).await.to_string();
        for hidden in [
            "TRIED-TWO",
            "HAPPENED-TWO",
            "WORKAROUND-TWO",
            "ORG-TWO-NAME",
            "organization_label",
        ] {
            assert!(!v.contains(hidden), "{uri}: {v}");
        }
        assert!(!v.contains(&s.o.b.conv.to_string()), "{uri}");
    }
    let reports = ok_get(
        r,
        &s.owner,
        &format!("/v1/orgs/{o1}/tool-problems/{id}/reports"),
    )
    .await;
    assert!(reports.to_string().contains("TRIED-ONE"));
    assert_eq!(reports["hidden"], json!({"not_shared": 0, "deleted": 0}));
    // The issue only org 2 reported is 404 for org 1.
    let l2 = ok_get(
        r,
        &s.owner2,
        &format!("/v1/orgs/{o2}/tool-problems?q=aurora-agent"),
    )
    .await;
    let only = l2["items"][0]["id"].as_str().unwrap();
    for uri in [
        format!("/v1/orgs/{o1}/tool-problems/{only}"),
        format!("/v1/orgs/{o1}/tool-problems/{only}/reports"),
        format!("/v1/orgs/{o1}/tool-problems/{}", Uuid::now_v7()),
    ] {
        assert_eq!(get(r, &s.owner, &uri).await.0, 404, "{uri}");
    }
    // A plain member is 403; a person of another org and an instance admin without a role are 404.
    let member = org_user(r, o1, "plain@x.io", "member").await;
    assert_eq!(
        get(r, &member, &format!("/v1/orgs/{o1}/tool-problems"))
            .await
            .0,
        403
    );
    for c in [&s.owner2, &s.admin] {
        for uri in [
            format!("/v1/orgs/{o1}/tool-problems"),
            format!("/v1/orgs/{o1}/tool-problems/{id}"),
            format!("/v1/orgs/{o1}/tool-problems/{id}/reports"),
        ] {
            assert_eq!(get(r, c, &uri).await.0, 404, "{uri}");
        }
    }
    // The instance routes are for instance admins only.
    for c in [&s.owner, &member] {
        assert_eq!(get(r, c, "/v1/admin/tool-problems").await.0, 403);
    }
}

#[tokio::test]
async fn the_issue_shows_targets_signals_breakdown_and_text_free_signals_outlive_the_request_log() {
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
        Some("list_things"),
        "allow",
        400,
        Some("upstream_bad"),
    )
    .await;
    ok_value(&file(r, &w.b, args("fr-app/search_things")).await);
    let id = issue_id(r, &admin, "/v1/admin/tool-problems").await;
    let before = ok_get(r, &admin, &format!("/v1/admin/tool-problems/{id}")).await;
    assert_eq!(
        before["signals"],
        json!([{"signal": "upstream_bad", "count": 1, "policy": false}])
    );
    assert_eq!(before["signal"], "upstream_bad");
    assert_eq!(before["ref"], "TP-1");
    assert_eq!(before["status"], "unresolved");
    assert_eq!(before["badges"], json!(["new"]));
    assert_eq!(before["known_issue"], false);
    // An issue nothing happened to has its first sighting only (P6-FRIC-1B).
    assert_eq!(
        before["history"],
        json!([{"at": before["first_seen_at"], "kind": "first_seen", "by": null}])
    );
    assert_eq!(before["history_more"], false);
    assert_eq!(before["merged_from"], json!([]));
    assert_eq!(before["description"], Value::Null);
    assert_eq!(
        before["can"],
        json!({"triage": true, "edit": true, "merge": true, "split": true, "delete": true, "publish": false, "export": true})
    );
    assert_eq!(before["targets"], json!(["fr-app/search_things"]));
    let d = &before["targets_detail"][0];
    assert_eq!(d["kind"], "app_operation");
    assert_eq!(d["maintainer"]["kind"], "publisher");
    assert_eq!(d["maintainer"]["label"], "acme");
    assert_eq!(d["versions"], json!([{"version": "1.2.3", "reports": 1}]));
    assert_eq!(
        before["breakdown"]["models"],
        json!([{"harness": "fake", "model": null, "reports": 1}])
    );
    assert_eq!(
        before["breakdown"]["versions"],
        json!([{"version": "1.2.3", "reports": 1}])
    );
    assert_eq!(
        before["versions"],
        json!([{"version": "1.2.3", "reports": 1}])
    );
    let rep = ok_get(r, &admin, &format!("/v1/admin/tool-problems/{id}/reports")).await;
    assert_eq!(
        rep["items"][0]["signals"],
        json!([{"signal": "upstream_bad", "count": 1, "policy": false}])
    );
    assert_eq!(rep["items"][0]["flagged"], false);
    assert_eq!(
        rep["items"][0]["evidence"]["request_log_ids"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    sqlx::query("DELETE FROM request_log")
        .execute(r.h.pool())
        .await
        .unwrap();
    let after = ok_get(r, &admin, &format!("/v1/admin/tool-problems/{id}")).await;
    assert_eq!(after["signals"], before["signals"]);
}

#[tokio::test]
async fn the_list_query_filters_sorts_counts_and_pages() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    let b2 = r.booted("bea").await;
    grant(r, r.ws, b2.agent, PKG, APP).await;
    // Three issues: sandbox (2 agents), fr-app (1), aurora-agent (1, 3 reports of one agent).
    ok_value(&file(r, &w.b, args("sandbox")).await);
    ok_value(&file(r, &b2, args("sandbox")).await);
    ok_value(&file(r, &w.b, args("fr-app/search_things")).await);
    ok_value(&file(r, &w.b, args("aurora-agent")).await);
    let base = "/v1/admin/tool-problems";
    let titles = |v: &Value| -> Vec<String> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"].as_str().unwrap().to_owned())
            .collect()
    };
    let all = ok_get(r, &admin, base).await;
    assert_eq!(
        all["counts"],
        json!({"unresolved": 3, "resolved": 0, "ignored": 0, "all": 3})
    );
    assert!(titles(&all)[0].starts_with("sandbox"), "{all}");
    assert_eq!(all["next_cursor"], Value::Null);
    // Paging.
    let p1 = ok_get(r, &admin, &format!("{base}?limit=2")).await;
    let cur = p1["next_cursor"].as_str().unwrap();
    let p2 = ok_get(r, &admin, &format!("{base}?limit=2&cursor={cur}")).await;
    let mut got = titles(&p1);
    got.extend(titles(&p2));
    assert_eq!(got.len(), 3);
    assert_eq!(got, titles(&all));
    for (q, n) in [
        ("q=sandbox", 1),
        ("q=SEARCH_things", 1),
        ("q=TRIED", 0),
        ("kind=app_operation", 1),
        ("kind=sandbox", 1),
        ("app=fr-app", 1),
        ("app=nothing", 0),
        ("package=fr", 1),
        ("package=zz", 0),
        ("badge=new", 3),
        ("badge=regressed", 0),
        ("badge=back_from_ignore", 0),
        ("known_issue=true", 0),
        ("tab=resolved", 0),
        ("tab=ignored", 0),
        ("tab=all", 3),
    ] {
        let v = ok_get(r, &admin, &format!("{base}?{q}")).await;
        assert_eq!(v["items"].as_array().unwrap().len(), n, "{q}: {v}");
    }
    for sort in ["agents", "reports", "last_seen", "first_seen", "trend"] {
        let v = ok_get(r, &admin, &format!("{base}?sort={sort}")).await;
        assert_eq!(v["items"].as_array().unwrap().len(), 3, "{sort}");
    }
    for bad in [
        "tab=nope",
        "kind=nope",
        "badge=nope",
        "sort=nope",
        "limit=0",
        "limit=101",
        "cursor=%25%25",
        "known_issue=maybe",
        "include_quiet=maybe",
    ] {
        let (s, v) = get(r, &admin, &format!("{base}?{bad}")).await;
        assert_eq!(s, 400, "{bad}: {v}");
    }
    let (s, _) = get(r, &admin, &format!("{base}?q={}", "a".repeat(101))).await;
    assert_eq!(s, 400);
    // A state row of this dashboard moves an issue to another tab and drops its badge.
    let sandbox = all["items"][0]["id"].as_str().unwrap().to_owned();
    sqlx::query(
        "INSERT INTO friction_issue_states (id, issue_id, org_id, status, new, regressed, back_from_ignore, ignore)
         VALUES ($1,$2,NULL,'ignored',false,true,false,'{\"until\":\"forever\"}')",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::parse_str(&sandbox).unwrap())
    .execute(r.h.pool())
    .await
    .unwrap();
    let v = ok_get(r, &admin, base).await;
    assert_eq!(
        v["counts"],
        json!({"unresolved": 2, "resolved": 0, "ignored": 1, "all": 3})
    );
    let v = ok_get(r, &admin, &format!("{base}?tab=ignored")).await;
    assert_eq!(v["items"][0]["status"], "ignored");
    assert_eq!(v["items"][0]["badges"], json!(["regressed"]));
    assert_eq!(v["items"][0]["ignore"]["until"], "forever");
    // Quiet issues (no report for 60 days) are left out unless asked for; status unchanged.
    sqlx::query("UPDATE friction_issues SET last_seen_at = now() - interval '61 days' WHERE target_kind = 'aurora_agent'")
        .execute(r.h.pool())
        .await
        .unwrap();
    let v = ok_get(r, &admin, base).await;
    assert_eq!(v["counts"]["all"], 2);
    let v = ok_get(r, &admin, &format!("{base}?include_quiet=true")).await;
    assert_eq!(v["counts"]["all"], 3);
}

/// A sharing setting nobody can read is not a yes: only an absent key or the boolean `true` in
/// an object shares.
#[tokio::test]
async fn a_malformed_sharing_setting_does_not_share() {
    let s = two_orgs().await;
    let r = &s.w.r;
    let o2 = s.o.org;
    let id = issue_id(r, &s.admin, "/v1/admin/tool-problems").await;
    for (stored, shares) in [
        (json!({}), true),
        (json!({"share": true}), true),
        (json!({"share": false}), false),
        (json!({"share": "true"}), false),
        (json!({"share": null}), false),
        (json!("off"), false),
        (json!(false), false),
        (json!(null), false),
        (json!([]), false),
        (json!([{"share": true}]), false),
    ] {
        sqlx::query(
            "UPDATE organizations SET settings = jsonb_set(settings, '{tool_problems}', $2) WHERE id = $1",
        )
        .bind(o2)
        .bind(&stored)
        .execute(r.h.pool())
        .await
        .unwrap();
        let reports = ok_get(
            r,
            &s.admin,
            &format!("/v1/admin/tool-problems/{id}/reports"),
        )
        .await;
        assert_eq!(
            reports.to_string().contains("TRIED-TWO"),
            shares,
            "the reading, {stored}: {reports}"
        );
        assert_eq!(
            reports["hidden"]["not_shared"],
            i64::from(!shares),
            "{stored}"
        );
        let org = ok_get(r, &s.owner2, &format!("/v1/orgs/{o2}")).await;
        assert_eq!(
            org["settings"]["share_tool_problems"], shares,
            "the switch, {stored}"
        );
    }
}

/// Every sort orders by its own figure, descending, ties by the last report, and pages follow
/// the same order.
#[tokio::test]
async fn each_sort_orders_by_its_own_figure_and_pages_follow_it() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    for target in ["sandbox", "aurora-agent", "fr-app"] {
        ok_value(&file(r, &w.b, args(target)).await);
    }
    // (kind, agents, reports, first seen days ago, last seen days ago, report age in days)
    for (kind, agents, reports, first, last, age) in [
        ("sandbox", 3, 1, 3, 3, 20),
        ("aurora_agent", 2, 3, 1, 2, 1),
        ("app", 1, 2, 2, 1, 20),
    ] {
        sqlx::query(
            "UPDATE friction_issues SET distinct_agents = $2, reports = $3,
                first_seen_at = now() - make_interval(days => $4),
                last_seen_at = now() - make_interval(days => $5) WHERE target_kind = $1",
        )
        .bind(kind)
        .bind(agents)
        .bind(reports)
        .bind(first)
        .bind(last)
        .execute(r.h.pool())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE friction_reports SET day = (now() AT TIME ZONE 'UTC')::date - $2 WHERE target_kind = $1",
        )
        .bind(kind)
        .bind(age)
        .execute(r.h.pool())
        .await
        .unwrap();
    }
    for (sort, want) in [
        ("agents", ["sandbox", "aurora_agent", "app"]),
        ("reports", ["aurora_agent", "app", "sandbox"]),
        ("last_seen", ["app", "aurora_agent", "sandbox"]),
        ("first_seen", ["aurora_agent", "app", "sandbox"]),
        // One report this week; the other two tie at none, the later seen first.
        ("trend", ["aurora_agent", "app", "sandbox"]),
    ] {
        let mut got = Vec::new();
        let mut cursor = String::new();
        loop {
            let v = ok_get(
                r,
                &admin,
                &format!("/v1/admin/tool-problems?sort={sort}&limit=1{cursor}"),
            )
            .await;
            assert_eq!(v["counts"]["all"], 3, "{sort}: counts are of every page");
            got.push(v["items"][0]["target_kind"].as_str().unwrap().to_owned());
            match v["next_cursor"].as_str() {
                Some(c) => cursor = format!("&cursor={c}"),
                None => break,
            }
        }
        assert_eq!(got, want, "{sort}");
    }
    // Past the end: an empty page that still counts.
    let past = base64_cursor(99);
    let v = ok_get(r, &admin, &format!("/v1/admin/tool-problems?cursor={past}")).await;
    assert_eq!(v["items"], json!([]));
    assert_eq!(v["counts"]["all"], 3);
}

fn base64_cursor(offset: usize) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("o:{offset}"))
}

// ---- settings and sharing ----

#[tokio::test]
async fn the_sharing_switch_is_for_org_owners_and_admins_and_is_critical_audited() {
    let s = two_orgs().await;
    let r = &s.w.r;
    let o2 = s.o.org;
    let v = ok_get(r, &s.owner2, &format!("/v1/orgs/{o2}")).await;
    assert_eq!(
        v["settings"]["share_tool_problems"], true,
        "absent is shared"
    );
    // An org admin (not an owner) may change the switch, and nothing else with it.
    assert_eq!(set_share(r, &s.owner2, o2, false).await.0, 200);
    assert_eq!(
        r.h.audit_rows("org.tool_problems_sharing.update", Some(o2))
            .await,
        1
    );
    let meta: Value = sqlx::query_scalar(
        "SELECT metadata FROM audit_log WHERE action = 'org.tool_problems_sharing.update'",
    )
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(meta["share"], false);
    let stored: Value = sqlx::query_scalar("SELECT settings FROM organizations WHERE id = $1")
        .bind(o2)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(stored["tool_problems"], json!({"share": false}));
    let (s2, _) =
        r.h.call(
            &s.owner2,
            Method::PATCH,
            &format!("/v1/orgs/{o2}"),
            Some(json!({"name": "x", "settings": {"share_tool_problems": true}})),
        )
        .await;
    assert_eq!(s2, 403, "anything else with it still needs the owner");
    let member = org_user(r, o2, "plain@x.io", "member").await;
    assert_eq!(set_share(r, &member, o2, true).await.0, 403);
    assert_eq!(set_share(r, &s.admin, o2, true).await.0, 404);
}

#[tokio::test]
async fn the_retention_setting_is_validated() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    let v = ok_get(r, &admin, "/v1/admin/settings/tool_problems").await;
    let generation = v["generation"].as_i64().unwrap();
    for bad in [6, 366] {
        let (s, v) =
            r.h.call(
                &admin,
                Method::PUT,
                "/v1/admin/settings/tool_problems",
                Some(json!({"generation": generation,
                    "values": {"tool_problems.report_retention_days": bad}})),
            )
            .await;
        assert!(s == 400 || s == 422, "{bad}: {s} {v}");
    }
    assert_eq!(r.h.state.ops().tool_problems.report_retention_days, 90);
}

// ---- retention and deletion ----

#[tokio::test]
async fn reports_go_after_the_retention_and_the_counters_stay() {
    let s = two_orgs().await;
    let r = &s.w.r;
    sqlx::query(
        "UPDATE friction_reports SET created_at = now() - interval '91 days' WHERE agent_id = $1",
    )
    .bind(s.w.b.agent)
    .execute(r.h.pool())
    .await
    .unwrap();
    // Two old platform tool calls beside a new one.
    r.tool(&s.w.b, "memory_list", json!({})).await;
    sqlx::query("UPDATE platform_tool_calls SET ts = now() - interval '31 days'")
        .execute(r.h.pool())
        .await
        .unwrap();
    r.tool(&s.w.b, "memory_list", json!({})).await;
    let out = aurora_api::jobs::sweep_tool_problem_retention(r.h.pool(), 90, 30)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out.reports, 1);
    assert!(out.tool_calls >= 1);
    assert_eq!(
        scalar_i64(r, "SELECT count(*) FROM friction_reports").await,
        1
    );
    assert_eq!(
        scalar_i64(r, "SELECT count(*) FROM platform_tool_calls").await,
        1
    );
    assert_eq!(
        scalar_i64(
            r,
            "SELECT reports::bigint + distinct_agents FROM friction_issues"
        )
        .await,
        4,
        "counters stay"
    );
    assert_eq!(
        scalar_i64(r, "SELECT count(*) FROM friction_issue_reporters").await,
        2
    );
    let id = issue_id(r, &s.admin, "/v1/admin/tool-problems").await;
    let issue = ok_get(r, &s.admin, &format!("/v1/admin/tool-problems/{id}")).await;
    assert_eq!(
        issue["reports_hidden"],
        json!({"not_shared": 0, "deleted": 1})
    );
    // The organization that lost its report still sees the issue and its figure.
    let l = ok_get(r, &s.owner, &format!("/v1/orgs/{}/tool-problems", r.org)).await;
    assert_eq!(l["items"][0]["counts"]["reports"], 1);
    let o = ok_get(
        r,
        &s.owner,
        &format!("/v1/orgs/{}/tool-problems/{id}", r.org),
    )
    .await;
    assert_eq!(o["reports_hidden"], json!({"not_shared": 0, "deleted": 1}));
}

#[tokio::test]
async fn reports_go_with_their_conversation_agent_and_organization_and_the_global_counters_stay() {
    let s = two_orgs().await;
    let r = &s.w.r;
    sqlx::query("DELETE FROM conversations WHERE id = $1")
        .bind(s.w.b.conv)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(
        scalar_i64(r, "SELECT count(*) FROM friction_reports").await,
        1
    );
    assert_eq!(
        scalar_i64(r, "SELECT reports::bigint FROM friction_issues").await,
        2
    );
    // The instance's status, set through its own route, stays when an organization goes.
    let issue: Uuid = sqlx::query_scalar("SELECT id FROM friction_issues")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let (st, v) =
        r.h.call(
            &s.admin,
            Method::POST,
            "/v1/admin/tool-problems/triage",
            Some(json!({"ids": [issue], "action": "resolve"})),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(s.o.b.agent)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(
        scalar_i64(r, "SELECT count(*) FROM friction_reports").await,
        0
    );
    assert_eq!(
        scalar_i64(r, "SELECT count(*) FROM friction_issue_reporters").await,
        2
    );
    // (An organization's deletion removes its workspaces first.)
    sqlx::query("DELETE FROM workspaces WHERE org_id = $1")
        .bind(s.o.org)
        .execute(r.h.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(s.o.org)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(
        scalar_i64(r, "SELECT count(*) FROM friction_issue_reporters").await,
        1
    );
    assert_eq!(
        scalar_i64(r, "SELECT count(*) FROM friction_issue_states").await,
        1
    );
    assert_eq!(
        scalar_i64(
            r,
            "SELECT reports::bigint + distinct_orgs FROM friction_issues"
        )
        .await,
        4,
        "the global counters never go down"
    );
}
