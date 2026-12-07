#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-FRIC-1B, C-1199..C-1202, SEC-181 (2), (4), C-1274) The instance's triage, the automatic returns,
//! bulk and Undo, the instance administrators' merge, split, delete and edits, the history, and
//! what an organization is shown of an issue that was merged, split or edited.

use crate::common::*;
use crate::runner_rig::{Booted, Rig};
use crate::tool_problems_common::*;
use aurora_api::jobs;
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

const ADMIN: &str = "/v1/admin/tool-problems";

fn org_base(org: Uuid) -> String {
    format!("/v1/orgs/{org}/tool-problems")
}

async fn ok_get(r: &Rig, c: &str, uri: &str) -> Value {
    let (s, v) = r.h.call(c, Method::GET, uri, None).await;
    assert_eq!(s, 200, "{uri}: {v}");
    v
}

async fn post(r: &Rig, c: &str, uri: &str, body: Value) -> (u16, Value) {
    r.h.call(c, Method::POST, uri, Some(body)).await
}

/// Triage `ids` on the dashboard at `base`; asserts 200 and returns the body.
async fn triage(r: &Rig, c: &str, base: &str, body: Value) -> Value {
    let (s, v) = post(r, c, &format!("{base}/triage"), body).await;
    assert_eq!(s, 200, "{v}");
    v
}

/// The one issue of the instance with `target` among its targets.
async fn id_of(r: &Rig, admin: &str, target: &str) -> String {
    let v = ok_get(r, admin, &format!("{ADMIN}?tab=all&q={target}")).await;
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{target}: {v}");
    items[0]["id"].as_str().unwrap().to_owned()
}

async fn page(r: &Rig, c: &str, base: &str, id: &str) -> Value {
    ok_get(r, c, &format!("{base}/{id}")).await
}

/// Moves a booted agent into `org` (a new workspace).
async fn move_to(r: &Rig, b: &Booted, org: Uuid, ws: Uuid) {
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
}

async fn org_user(r: &Rig, org: Uuid, email: &str, role: &str) -> String {
    let u = r.h.user(email, false).await;
    r.h.member(org, u, role, "active").await;
    let (_, t) = r.h.good_session(u).await;
    cookie(&t)
}

/// A second organization with its own agent `name`.
struct Second {
    org: Uuid,
    ws: Uuid,
    owner: String,
}

async fn second_org(r: &Rig) -> Second {
    let org = r.h.org().await;
    let ws = r.h.workspace(org).await;
    let owner = org_user(r, org, "own2@x.io", "owner").await;
    Second { org, ws, owner }
}

/// A new booted agent of the second organization.
async fn agent_in(r: &Rig, s: &Second, name: &str) -> Booted {
    let b = r.booted(name).await;
    move_to(r, &b, s.org, s.ws).await;
    b
}

struct Fx {
    w: World,
    admin: String,
    owner: String,
}

async fn fx() -> Fx {
    let w = world().await;
    let admin = instance_admin(&w.r.h, "ia@x.io").await;
    let owner = org_user(&w.r, w.r.org, "own1@x.io", "owner").await;
    Fx { w, admin, owner }
}

fn about(target: &str, category: &str) -> Value {
    let mut a = args(target);
    a["category"] = json!(category);
    a
}

async fn filed(r: &Rig, b: &Booted, a: Value) {
    ok_value(&file(r, b, a).await);
}

/// The state an instance dashboard shows for `id`: `(status, badges)`.
async fn state_of(r: &Rig, c: &str, base: &str, id: &str) -> (String, Value) {
    let v = page(r, c, base, id).await;
    (
        v["status"].as_str().unwrap().to_owned(),
        v["badges"].clone(),
    )
}

#[tokio::test]
async fn a_report_joins_a_resolved_or_ignored_issue_and_triage_clears_badges() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    filed(r, b, args("sandbox")).await;
    filed(r, b, args("aurora-agent")).await;
    let a = id_of(r, &f.admin, "sandbox").await;
    let c = id_of(r, &f.admin, "aurora-agent").await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &a).await.1, json!(["new"]));
    let v = triage(r, &f.admin, ADMIN, json!({"ids": [a], "action": "resolve"})).await;
    assert_eq!(v["results"][0]["ok"], true, "{v}");
    assert_eq!(v["results"][0]["state"]["status"], "resolved");
    assert_eq!(v["results"][0]["state"]["badges"], json!([]));
    assert_eq!(v["results"][0]["state"]["resolved"]["how"], "now");
    assert!(v["action_id"].is_string());
    triage(r, &f.admin, ADMIN, json!({"ids": [c], "action": "ignore"})).await;
    let tabs = ok_get(r, &f.admin, ADMIN).await;
    assert_eq!(
        tabs["counts"],
        json!({"unresolved": 0, "resolved": 1, "ignored": 1, "all": 2})
    );
    // Another agent's reports join them: no new issue. The `now` regression is for turns that
    // started after the resolve; this agent's turn started before it.
    let z = r.booted("zed").await;
    sqlx::query("UPDATE turns SET created_at = now() - interval '1 hour' WHERE id = $1")
        .bind(z.turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    filed(r, &z, args("sandbox")).await;
    filed(r, &z, args("aurora-agent")).await;
    let all = ok_get(r, &f.admin, &format!("{ADMIN}?tab=all")).await;
    assert_eq!(all["counts"]["all"], 2, "{all}");
    assert_eq!(state_of(r, &f.admin, ADMIN, &a).await.0, "resolved");
    assert_eq!(state_of(r, &f.admin, ADMIN, &c).await.0, "ignored");
    assert_eq!(
        page(r, &f.admin, ADMIN, &c).await["ignore"]["until"],
        "forever"
    );
    // Unresolve; then the same again is no change; review of an unbadged issue too.
    let v = triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [a], "action": "unresolve"}),
    )
    .await;
    assert_eq!(v["results"][0]["state"]["status"], "unresolved", "{v}");
    for action in ["unresolve", "review"] {
        let v = triage(r, &f.admin, ADMIN, json!({"ids": [a], "action": action})).await;
        assert_eq!(v["results"][0]["code"], "no_change", "{action}: {v}");
    }
    // Mark reviewed clears the New badge alone.
    filed(r, b, about("sandbox", "limits")).await;
    let list = ok_get(r, &f.admin, &format!("{ADMIN}?badge=new")).await;
    let n = list["items"][0]["id"].as_str().unwrap().to_owned();
    let v = triage(r, &f.admin, ADMIN, json!({"ids": [n], "action": "review"})).await;
    assert_eq!(v["results"][0]["state"]["status"], "unresolved");
    assert_eq!(v["results"][0]["state"]["badges"], json!([]));
}

/// The three ways of resolving, against a package: reports on an older version only count.
#[tokio::test]
async fn a_regression_for_each_way_of_resolving_a_package() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    let target = "fr-app/search_things";
    filed(r, b, args(target)).await;
    let id = id_of(r, &f.admin, target).await;
    // `now`: a turn that started before the resolve only counts.
    triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [id], "action": "resolve"}),
    )
    .await;
    let early = r.booted("early").await;
    grant(r, r.ws, early.agent, PKG, APP).await;
    sqlx::query("UPDATE turns SET created_at = now() - interval '1 hour' WHERE id = $1")
        .bind(early.turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    filed(r, &early, args(target)).await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &id).await.0, "resolved");
    // A turn started after it is a regression.
    let late = r.booted("late").await;
    grant(r, r.ws, late.agent, PKG, APP).await;
    filed(r, &late, args(target)).await;
    let (status, badges) = state_of(r, &f.admin, ADMIN, &id).await;
    assert_eq!(
        (status.as_str(), badges),
        ("unresolved", json!(["regressed"]))
    );
    // `version`: 1.2.3 is older than the fix, so it only counts; the fix's version or later
    // regresses.
    let resolve = |v: &str| json!({"ids": [id], "action": "resolve", "resolve": {"how": "version", "version": v}});
    let v = triage(r, &f.admin, ADMIN, resolve("1.3.0")).await;
    assert_eq!(
        v["results"][0]["state"]["resolved"]["version"], "1.3.0",
        "{v}"
    );
    let old = r.booted("old").await;
    grant(r, r.ws, old.agent, PKG, APP).await;
    filed(r, &old, args(target)).await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &id).await.0, "resolved");
    let v = triage(r, &f.admin, ADMIN, resolve("1.2.3")).await;
    assert_eq!(v["results"][0]["ok"], true, "{v}");
    let same = r.booted("same").await;
    grant(r, r.ws, same.agent, PKG, APP).await;
    filed(r, &same, args(target)).await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &id).await.0, "unresolved");
    // `next_version`: a version newer than every one seen by then.
    triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [id], "action": "resolve", "resolve": {"how": "next_version"}}),
    )
    .await;
    let again = r.booted("again").await;
    grant(r, r.ws, again.agent, PKG, APP).await;
    filed(r, &again, args(target)).await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &id).await.0, "resolved");
    {
        let a = new_admin(r, "up@x.io").await;
        install(&a, PKG, APP, "1.2.4").await;
    }
    let newer = r.booted("newer").await;
    grant(r, r.ws, newer.agent, PKG, APP).await;
    filed(r, &newer, args(target)).await;
    assert_eq!(
        state_of(r, &f.admin, ADMIN, &id).await.1,
        json!(["regressed"])
    );
    // The history has the regressions, automatic ones with no actor.
    let h = page(r, &f.admin, ADMIN, &id).await["history"].clone();
    let regressed: Vec<&Value> = h
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "regressed")
        .collect();
    assert_eq!(regressed.len(), 3, "{h}");
    assert!(regressed.iter().all(|e| e["by"].is_null()));
}

#[tokio::test]
async fn a_regression_of_aurora_and_of_a_library_goes_by_their_own_order() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    // Aurora's release.
    filed(r, b, args("sandbox")).await;
    let id = id_of(r, &f.admin, "sandbox").await;
    let resolve = |how: Value| json!({"ids": [id], "action": "resolve", "resolve": how});
    triage(
        r,
        &f.admin,
        ADMIN,
        resolve(json!({"how": "version", "version": "99.0.0"})),
    )
    .await;
    let z = r.booted("zed").await;
    filed(r, &z, args("sandbox")).await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &id).await.0, "resolved");
    triage(r, &f.admin, ADMIN, resolve(json!({"how": "next_version"}))).await;
    let y = r.booted("yan").await;
    filed(r, &y, args("sandbox")).await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &id).await.0, "resolved");
    triage(
        r,
        &f.admin,
        ADMIN,
        resolve(json!({"how": "version", "version": "0.0.1"})),
    )
    .await;
    let x = r.booted("xio").await;
    filed(r, &x, args("sandbox")).await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &id).await.0, "unresolved");
    // A library: pin order, not text order.
    let lib = library_skill(r, r.org, b.agent, "lib-skill").await;
    filed(r, b, about("skill/lib-skill", "docs_wrong")).await;
    let id = id_of(r, &f.admin, "skill/lib-skill").await;
    let resolve = |how: Value| json!({"ids": [id], "action": "resolve", "resolve": how});
    // A bad version for a library is refused per issue.
    let v = triage(
        r,
        &f.admin,
        ADMIN,
        resolve(json!({"how": "version", "version": "1.0.0"})),
    )
    .await;
    assert_eq!(v["results"][0]["code"], "version_invalid", "{v}");
    triage(r, &f.admin, ADMIN, resolve(json!({"how": "next_version"}))).await;
    // A pin made before the resolve is not newer.
    let old = r.booted("older").await;
    pin(
        r,
        old.agent,
        lib,
        "lib-skill",
        &"b".repeat(40),
        "2020-01-01T00:00:00Z",
    )
    .await;
    filed(r, &old, about("skill/lib-skill", "docs_wrong")).await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &id).await.0, "resolved");
    let new = r.booted("newpin").await;
    pin(
        r,
        new.agent,
        lib,
        "lib-skill",
        &"0".repeat(40),
        "2999-01-01T00:00:00Z",
    )
    .await;
    filed(r, &new, about("skill/lib-skill", "docs_wrong")).await;
    assert_eq!(
        state_of(r, &f.admin, ADMIN, &id).await.1,
        json!(["regressed"])
    );
    // `version`: the named commit's first record orders the others. `c…` was recorded as a head
    // an hour ago, `d…` before it, `e…` after it.
    let record = |sha: String, ago: &'static str| async move {
        sqlx::query(
            "INSERT INTO skill_library_heads (library_id, commit_sha, seen_at, created_at)
             VALUES ($1, $2, now(), now() - $3::interval)",
        )
        .bind(lib)
        .bind(sha)
        .bind(ago)
        .execute(r.h.pool())
        .await
        .unwrap();
    };
    record("c".repeat(40), "1 hour").await;
    record("d".repeat(40), "2 hours").await;
    record("e".repeat(40), "1 minute").await;
    triage(
        r,
        &f.admin,
        ADMIN,
        resolve(json!({"how": "version", "version": "c".repeat(40)})),
    )
    .await;
    let before = r.booted("before").await;
    pin(
        r,
        before.agent,
        lib,
        "lib-skill",
        &"d".repeat(40),
        "2999-01-01T00:00:00Z",
    )
    .await;
    filed(r, &before, about("skill/lib-skill", "docs_wrong")).await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &id).await.0, "resolved");
    let after = r.booted("after").await;
    pin(
        r,
        after.agent,
        lib,
        "lib-skill",
        &"e".repeat(40),
        "2020-01-01T00:00:00Z",
    )
    .await;
    filed(r, &after, about("skill/lib-skill", "docs_wrong")).await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &id).await.0, "unresolved");
}

#[tokio::test]
async fn each_ignore_condition_returns_counting_agents_of_every_organization() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    let s = second_org(r).await;
    let b2 = agent_in(r, &s, "two").await;
    filed(r, b, args("sandbox")).await;
    filed(r, &b2, args("sandbox")).await;
    let id = id_of(r, &f.admin, "sandbox").await;
    let o1 = org_base(r.org);
    let o2 = org_base(s.org);
    // The instance waits for 2 more agents; both organizations read that same condition.
    triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [id], "action": "ignore", "ignore": {"until": "agents", "agents": 2}}),
    )
    .await;
    for (cookie, base) in [(&f.admin, ADMIN), (&f.owner, &o1), (&s.owner, &o2)] {
        assert_eq!(
            page(r, cookie, base, &id).await["ignore"],
            json!({"until": "agents", "agents": 2, "agents_seen": 2}),
            "{base}"
        );
    }
    // A new agent of organization two: one more.
    let two_b = agent_in(r, &s, "two-b").await;
    filed(r, &two_b, args("sandbox")).await;
    assert_eq!(state_of(r, &f.owner, &o1, &id).await.0, "ignored");
    // A repeat by a known agent counts for nothing.
    filed(r, b, args("sandbox")).await;
    assert_eq!(state_of(r, &f.admin, ADMIN, &id).await.0, "ignored");
    // A new agent of organization one: two more in all, so it is back everywhere.
    let one_b = r.booted("one-b").await;
    filed(r, &one_b, args("sandbox")).await;
    for (cookie, base) in [(&f.admin, ADMIN), (&f.owner, &o1), (&s.owner, &o2)] {
        assert_eq!(
            state_of(r, cookie, base, &id).await,
            ("unresolved".into(), json!(["back_from_ignore"])),
            "{base}"
        );
    }
    // A date condition: the job returns it once the time has passed, not before.
    triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [id], "action": "ignore", "ignore": {"until": "date", "days": 7}}),
    )
    .await;
    let ends = page(r, &f.admin, ADMIN, &id).await["ignore"]["ends_at"].clone();
    assert!(ends.is_string(), "{ends}");
    assert_eq!(
        jobs::sweep_friction_ignore_expiry(r.h.pool())
            .await
            .unwrap(),
        Some(0)
    );
    sqlx::query("UPDATE friction_issue_states SET ignore_ends_at = now() - interval '1 second' WHERE issue_id = $1::uuid AND org_id IS NULL")
        .bind(&id)
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(
        jobs::sweep_friction_ignore_expiry(r.h.pool())
            .await
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        state_of(r, &f.admin, ADMIN, &id).await,
        ("unresolved".into(), json!(["back_from_ignore"]))
    );
    assert_eq!(
        jobs::sweep_friction_ignore_expiry(r.h.pool())
            .await
            .unwrap(),
        Some(0)
    );
    // Forever is never returned.
    triage(r, &f.admin, ADMIN, json!({"ids": [id], "action": "ignore"})).await;
    let three = agent_in(r, &s, "three").await;
    filed(r, &three, args("sandbox")).await;
    assert_eq!(state_of(r, &s.owner, &o2, &id).await.0, "ignored");
}

/// The instance's status is the organizations' status: their list, tab counts and issue page.
#[tokio::test]
async fn an_instance_resolve_is_the_organizations_status_and_a_regression_reopens_it() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    let s = second_org(r).await;
    filed(r, b, args("sandbox")).await;
    let id = id_of(r, &f.admin, "sandbox").await;
    let o1 = org_base(r.org);
    triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [id], "action": "resolve"}),
    )
    .await;
    let tab = ok_get(r, &f.owner, &o1).await;
    assert_eq!(tab["items"], json!([]), "{tab}");
    assert_eq!(
        tab["counts"],
        json!({"unresolved": 0, "resolved": 1, "ignored": 0, "all": 1})
    );
    let resolved = ok_get(r, &f.owner, &format!("{o1}?tab=resolved")).await;
    assert_eq!(resolved["items"][0]["id"], id.as_str(), "{resolved}");
    assert_eq!(resolved["items"][0]["status"], "resolved");
    assert_eq!(resolved["items"][0]["badges"], json!([]));
    assert_eq!(resolved["items"][0]["resolved"]["how"], "now");
    let one = page(r, &f.owner, &o1, &id).await;
    assert_eq!(one["status"], "resolved");
    assert_eq!(one["resolved"]["how"], "now");
    // Another organization's report, from a turn after the resolve, brings it back for this one too.
    let b2 = agent_in(r, &s, "two").await;
    filed(r, &b2, args("sandbox")).await;
    assert_eq!(
        state_of(r, &f.owner, &o1, &id).await,
        ("unresolved".into(), json!(["regressed"]))
    );
}

/// The organization routes are gone, and nothing can write an organization's state or history.
#[tokio::test]
async fn no_organization_state_can_be_written() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    filed(r, b, args("sandbox")).await;
    let id = id_of(r, &f.admin, "sandbox").await;
    let o1 = org_base(r.org);
    for (uri, body) in [
        (
            format!("{o1}/triage"),
            json!({"ids": [id], "action": "resolve"}),
        ),
        (format!("{o1}/actions/{}/undo", Uuid::now_v7()), json!({})),
    ] {
        let (st, v) = post(r, &f.owner, &uri, body).await;
        assert!(st == 404 || st == 405, "{uri}: {st} {v}");
    }
    let state = sqlx::query(
        "INSERT INTO friction_issue_states (id, issue_id, org_id, status, new, regressed, back_from_ignore)
         VALUES ($1,$2::uuid,$3,'resolved',false,false,false)",
    )
    .bind(Uuid::now_v7())
    .bind(&id)
    .bind(r.org)
    .execute(r.h.pool())
    .await;
    let event = sqlx::query(
        "INSERT INTO friction_issue_events (id, issue_id, org_id, kind) VALUES ($1,$2::uuid,$3,'resolved')",
    )
    .bind(Uuid::now_v7())
    .bind(&id)
    .bind(r.org)
    .execute(r.h.pool())
    .await;
    for refused in [state, event] {
        let e = refused.expect_err("an organization row is refused");
        let code = e.as_database_error().and_then(|d| d.code());
        assert_eq!(code.as_deref(), Some("23514"), "{e}");
    }
}

#[tokio::test]
async fn an_organization_has_no_triage_and_none_of_the_instances_actions() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    let s = second_org(r).await;
    let b2 = agent_in(r, &s, "two").await;
    filed(r, b, args("sandbox")).await;
    filed(r, &b2, args("sandbox")).await;
    filed(r, &b2, args("aurora-agent")).await;
    let id = id_of(r, &f.admin, "sandbox").await;
    let only_two = id_of(r, &f.admin, "aurora-agent").await;
    let o1 = org_base(r.org);
    let ghost = Uuid::now_v7();
    // An organization writes nothing: no route, whatever the action or the caller's role there.
    for action in [
        "resolve",
        "ignore",
        "unresolve",
        "review",
        "merge",
        "split",
        "delete",
        "edit",
        "publish",
    ] {
        let (st, v) = post(
            r,
            &f.owner,
            &format!("{o1}/triage"),
            json!({"ids": [id], "action": action}),
        )
        .await;
        assert!(st == 404 || st == 405, "{action}: {st} {v}");
    }
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM friction_issue_states")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(rows, 0, "nothing was written");
    assert_eq!(
        state_of(r, &f.admin, ADMIN, &id).await,
        ("unresolved".into(), json!(["new"]))
    );
    // The organization's dashboard says what it can do.
    assert_eq!(
        page(r, &f.owner, &o1, &id).await["can"],
        json!({"triage": false, "edit": false, "merge": false, "split": false, "delete": false, "publish": false, "export": true})
    );
    assert_eq!(
        page(r, &f.admin, ADMIN, &id).await["can"],
        json!({"triage": true, "edit": true, "merge": true, "split": true, "delete": true, "publish": false, "export": true})
    );
    // No instance action on an organization's routes.
    for (m, uri, body) in [
        (Method::PATCH, format!("{o1}/{id}"), json!({"title": "x"})),
        (
            Method::POST,
            format!("{o1}/merge"),
            json!({"ids": [id], "into": only_two}),
        ),
        (
            Method::POST,
            format!("{o1}/{id}/split"),
            json!({"report_ids": [ghost]}),
        ),
        (
            Method::POST,
            format!("{o1}/delete"),
            json!({"ids": [id], "confirm_count": 1}),
        ),
        (Method::DELETE, format!("{o1}/{id}"), json!({})),
        (
            Method::PUT,
            format!("{o1}/{id}/known-issue"),
            json!({"text": "x"}),
        ),
    ] {
        let (st, v) = r.h.call(&f.owner, m.clone(), &uri, Some(body)).await;
        assert!(st == 404 || st == 405, "{m} {uri}: {st} {v}");
    }
    // Nor on the instance's routes for an organization owner.
    for (m, uri, body) in [
        (
            Method::PATCH,
            format!("{ADMIN}/{id}"),
            json!({"title": "x"}),
        ),
        (
            Method::POST,
            format!("{ADMIN}/merge"),
            json!({"ids": [only_two], "into": id}),
        ),
        (
            Method::POST,
            format!("{ADMIN}/{id}/split"),
            json!({"report_ids": [ghost]}),
        ),
        (
            Method::POST,
            format!("{ADMIN}/delete"),
            json!({"ids": [id], "confirm_count": 1}),
        ),
        (Method::DELETE, format!("{ADMIN}/{id}"), json!({})),
        (
            Method::POST,
            format!("{ADMIN}/triage"),
            json!({"ids": [id], "action": "resolve"}),
        ),
    ] {
        let (st, v) = r.h.call(&f.owner, m.clone(), &uri, Some(body)).await;
        assert_eq!(st, 403, "{m} {uri}: {v}");
    }
    // A plain member of the organization gets nothing of the dashboard.
    let member = org_user(r, r.org, "plain@x.io", "member").await;
    let (st, v) = r.h.call(&member, Method::GET, &o1, None).await;
    assert_eq!(st, 403, "{v}");
}

#[tokio::test]
async fn bulk_takes_a_hundred_ids_the_body_is_checked_and_the_note_is_one_clean_line() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    filed(r, b, args("sandbox")).await;
    let id = id_of(r, &f.admin, "sandbox").await;
    let mut ids: Vec<String> = (0..99).map(|_| Uuid::now_v7().to_string()).collect();
    ids.push(id.clone());
    let v = triage(r, &f.admin, ADMIN, json!({"ids": ids, "action": "resolve"})).await;
    assert_eq!(v["results"].as_array().unwrap().len(), 100);
    assert_eq!(v["results"][99]["ok"], true, "{v}");
    ids.push(Uuid::now_v7().to_string());
    let tri = format!("{ADMIN}/triage");
    for bad in [
        json!({"ids": ids, "action": "unresolve"}),
        json!({"ids": [], "action": "unresolve"}),
        json!({"ids": [id], "action": "nonsense"}),
        json!({"ids": [id], "action": "unresolve", "note": "why"}),
        json!({"ids": [id], "action": "unresolve", "resolve": {"how": "now"}}),
        json!({"ids": [id], "action": "resolve", "ignore": {"until": "forever"}}),
        json!({"ids": [id], "action": "resolve", "resolve": {"how": "version"}}),
        json!({"ids": [id], "action": "resolve", "resolve": {"how": "now", "version": "1.0.0"}}),
        json!({"ids": [id], "action": "resolve", "resolve": {"how": "version", "version": "x".repeat(101)}}),
        json!({"ids": [id], "action": "ignore", "ignore": {"until": "date"}}),
        json!({"ids": [id], "action": "ignore", "ignore": {"until": "date", "days": 8}}),
        json!({"ids": [id], "action": "ignore", "ignore": {"until": "agents", "agents": 0}}),
        json!({"ids": [id], "action": "ignore", "ignore": {"until": "agents", "agents": 1001}}),
        json!({"ids": [id], "action": "ignore", "ignore": {"until": "forever", "days": 7}}),
        json!({"ids": [id], "action": "resolve", "note": "x".repeat(301)}),
        json!({"ids": [id], "action": "resolve", "surprise": true}),
    ] {
        let (st, v) = post(r, &f.admin, &tri, bad.clone()).await;
        assert_eq!(st, 400, "{bad}: {v}");
    }
    // A semver that is not one is refused for the issue.
    let v = triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [id], "action": "resolve", "resolve": {"how": "version", "version": "abc"}}),
    )
    .await;
    assert_eq!(v["results"][0]["code"], "version_invalid", "{v}");
    // The `agents` default is 10.
    triage(r, &f.admin, ADMIN, json!({"ids": [id], "action": "ignore", "ignore": {"until": "agents"}, "note": "one\ntwo  ghp_abcdefghij0123456789abcd"})).await;
    let v = page(r, &f.admin, ADMIN, &id).await;
    assert_eq!(v["ignore"]["agents"], 10, "{v}");
    let note = v["history"][0]["note"].as_str().unwrap();
    assert!(
        !note.contains('\n') && !note.contains("ghp_abc") && note.starts_with("one two"),
        "{note}"
    );
    assert!(v["history"][0]["by"]["display_name"].is_string());
    assert_eq!(v["history"][0]["kind"], "ignored");
}

#[tokio::test]
async fn undo_restores_what_the_action_found_only_where_nothing_changed_since() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    let s = second_org(r).await;
    let b2 = agent_in(r, &s, "two").await;
    filed(r, b, args("sandbox")).await;
    filed(r, &b2, args("sandbox")).await;
    filed(r, b, args("aurora-agent")).await;
    let a = id_of(r, &f.admin, "sandbox").await;
    let c = id_of(r, &f.admin, "aurora-agent").await;
    // `a` starts ignored for ever; the bulk resolve is undone back to that.
    triage(r, &f.admin, ADMIN, json!({"ids": [a], "action": "ignore"})).await;
    let v = triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [a, c], "action": "resolve"}),
    )
    .await;
    let action = v["action_id"].as_str().unwrap().to_owned();
    // An organization has no Undo, not even of an action that exists.
    for (cookie, org) in [(&f.owner, r.org), (&s.owner, s.org)] {
        let uri = format!("{}/actions/{action}/undo", org_base(org));
        let st = post(r, cookie, &uri, json!({})).await.0;
        assert!(st == 404 || st == 405, "{uri}: {st}");
    }
    let unknown = format!("{ADMIN}/actions/{}/undo", Uuid::now_v7());
    assert_eq!(post(r, &f.admin, &unknown, json!({})).await.0, 404);
    // `c` changes after the action: its Undo is refused, `a`'s is not.
    triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [c], "action": "unresolve"}),
    )
    .await;
    let (st, u) = post(
        r,
        &f.admin,
        &format!("{ADMIN}/actions/{action}/undo"),
        json!({}),
    )
    .await;
    assert_eq!(st, 200, "{u}");
    let by = |id: &str| {
        u["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(by(&a)["ok"], true, "{u}");
    assert_eq!(by(&a)["state"]["status"], "ignored");
    assert_eq!(by(&a)["state"]["ignore"]["until"], "forever");
    assert_eq!(by(&c)["code"], "changed", "{u}");
    assert_eq!(state_of(r, &f.admin, ADMIN, &c).await.0, "unresolved");
    assert_eq!(
        page(r, &f.admin, ADMIN, &a).await["history"][0]["kind"],
        "undone"
    );
    // Undoing twice changes nothing.
    let (_, u) = post(
        r,
        &f.admin,
        &format!("{ADMIN}/actions/{action}/undo"),
        json!({}),
    )
    .await;
    assert!(
        u["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["code"] == "changed"),
        "{u}"
    );
    // The first action on an untouched issue restores the New badge.
    filed(r, &b2, about("sandbox", "limits")).await;
    let fresh = id_of(r, &f.admin, "limits").await;
    let v = triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [fresh], "action": "resolve"}),
    )
    .await;
    let action = v["action_id"].as_str().unwrap().to_owned();
    let (st, u) = post(
        r,
        &f.admin,
        &format!("{ADMIN}/actions/{action}/undo"),
        json!({}),
    )
    .await;
    assert_eq!(st, 200, "{u}");
    let o2 = org_base(s.org);
    assert_eq!(
        state_of(r, &s.owner, &o2, &fresh).await,
        ("unresolved".into(), json!(["new"]))
    );
    assert_eq!(state_of(r, &s.owner, &o2, &a).await.0, "ignored");
    // After the window: 409.
    let v = triage(r, &f.admin, ADMIN, json!({"ids": [c], "action": "resolve"})).await;
    let action = v["action_id"].as_str().unwrap().to_owned();
    sqlx::query("UPDATE friction_issue_events SET at = at - interval '11 minutes' WHERE action_id = $1::uuid")
        .bind(&action)
        .execute(r.h.pool())
        .await
        .unwrap();
    let (st, u) = post(
        r,
        &f.admin,
        &format!("{ADMIN}/actions/{action}/undo"),
        json!({}),
    )
    .await;
    assert_eq!(
        (st, u["error"]["code"].as_str()),
        (409, Some("undo_expired")),
        "{u}"
    );
    // The audit rows: one per issue and action, with no note.
    r.h.wait_audit_rows("tool_problem.undo", None, 2).await;
    r.h.wait_audit_rows("tool_problem.resolve", None, 4).await;
    let meta: Vec<Value> =
        sqlx::query_scalar("SELECT metadata FROM audit_log WHERE action LIKE 'tool_problem.%'")
            .fetch_all(r.h.pool())
            .await
            .unwrap();
    assert!(
        meta.iter().all(|m| m["issue"].is_string()
            && m["action_id"].is_string()
            && m["scope"].is_string()
            && m.get("note").is_none()),
        "{meta:?}"
    );
    let orgs: Vec<(Option<Uuid>, String)> = sqlx::query_as(
        "SELECT org_id, metadata->>'scope' FROM audit_log WHERE action = 'tool_problem.resolve'",
    )
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    assert!(
        orgs.iter()
            .all(|(o, scope)| scope == "instance" && o.is_none()),
        "{orgs:?}"
    );
}

#[tokio::test]
async fn merge_moves_everything_into_one_issue_and_aliases_route_later_reports() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    let s = second_org(r).await;
    let b2 = agent_in(r, &s, "two").await;
    filed(r, b, args("sandbox")).await;
    filed(r, b, args("aurora-agent")).await;
    filed(r, &b2, args("aurora-agent")).await;
    filed(r, b, about("aurora-agent", "limits")).await;
    let into = id_of(r, &f.admin, "sandbox").await;
    let src = ok_get(
        r,
        &f.admin,
        &format!("{ADMIN}?tab=all&q=aurora-agent%20%E2%80%94%20error"),
    )
    .await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let third = ok_get(
        r,
        &f.admin,
        &format!("{ADMIN}?tab=all&q=aurora-agent%20%E2%80%94%20limits"),
    )
    .await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // `into` keeps its own status, whatever the source's.
    triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [src], "action": "resolve"}),
    )
    .await;
    triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [into], "action": "ignore"}),
    )
    .await;
    // A first merge of `third` into `src`, then `src` into `into`: no alias is two deep.
    let (st, v) = post(
        r,
        &f.admin,
        &format!("{ADMIN}/merge"),
        json!({"ids": [third], "into": src}),
    )
    .await;
    assert_eq!(st, 200, "{v}");
    let (st, v) = post(
        r,
        &f.admin,
        &format!("{ADMIN}/merge"),
        json!({"ids": [into], "into": into}),
    )
    .await;
    assert_eq!(
        (st, v["error"]["code"].as_str()),
        (422, Some("merge_into_self")),
        "{v}"
    );
    for bad in [
        json!({"ids": [src], "into": Uuid::now_v7()}),
        json!({"ids": [third], "into": into}),
    ] {
        let (st, v) = post(r, &f.admin, &format!("{ADMIN}/merge"), bad.clone()).await;
        assert_eq!(st, 404, "{bad}: {v}");
    }
    let (st, v) = post(
        r,
        &f.admin,
        &format!("{ADMIN}/merge"),
        json!({"ids": [src], "into": into}),
    )
    .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["id"], into.as_str());
    assert_eq!(v["status"], "ignored");
    assert_eq!(
        v["counts"],
        json!({"reports": 4,"repeats": 0, "agents": 2, "workspaces": 2, "organizations": 2}),
        "{v}"
    );
    let mut merged = v["merged_from"].as_array().unwrap().clone();
    merged.sort_by_key(|x| x.as_str().unwrap().to_owned());
    assert_eq!(merged, vec![json!("TP-2"), json!("TP-3")]);
    let aliases: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT merged_into FROM friction_issues WHERE merged_into IS NOT NULL")
            .fetch_all(r.h.pool())
            .await
            .unwrap();
    assert_eq!(aliases.len(), 2);
    assert!(
        aliases
            .iter()
            .all(|a| a.map(|a| a.to_string()) == Some(into.clone())),
        "{aliases:?}"
    );
    assert_eq!(
        r.h.call(&f.admin, Method::GET, &format!("{ADMIN}/{src}"), None)
            .await
            .0,
        404
    );
    // Both organizations read the destination's status.
    for (cookie, org) in [(&s.owner, s.org), (&f.owner, r.org)] {
        assert_eq!(
            state_of(r, cookie, &org_base(org), &into).await.0,
            "ignored"
        );
    }
    // Both sides have the event.
    let kinds: Vec<String> = v["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_owned())
        .collect();
    assert!(kinds.contains(&"merged_from".to_owned()), "{kinds:?}");
    let src_events: i64 = sqlx::query_scalar("SELECT count(*) FROM friction_issue_events WHERE issue_id = $1::uuid AND kind = 'merged_into'")
        .bind(&src)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(src_events, 1);
    // A later report on a source's fingerprint lands on `into`.
    let z = r.booted("zed").await;
    filed(r, &z, args("aurora-agent")).await;
    filed(r, &z, about("aurora-agent", "limits")).await;
    assert_eq!(
        page(r, &f.admin, ADMIN, &into).await["counts"]["reports"],
        6
    );
    assert_eq!(
        ok_get(r, &f.admin, &format!("{ADMIN}?tab=all")).await["counts"]["all"],
        1
    );
    // One audit row.
    r.h.wait_audit_rows("tool_problem.merge", None, 2).await;
}

/// A merged issue that two organizations each reported part of, with an edited title, is shown to
/// each organization with only its own target and no admin text: in the list, the page, the search
/// and the history.
#[tokio::test]
async fn an_organization_is_never_shown_another_organizations_target_or_admin_text() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    let s = second_org(r).await;
    let b2 = agent_in(r, &s, "two").await;
    filed(r, b, args("sandbox")).await;
    filed(r, &b2, args("aurora-agent")).await;
    let mine = id_of(r, &f.admin, "sandbox").await;
    let theirs = id_of(r, &f.admin, "aurora-agent").await;
    // Organization one's issue is merged into organization two's, so the stored automatic title
    // names organization two's target.
    let (st, v) = post(
        r,
        &f.admin,
        &format!("{ADMIN}/merge"),
        json!({"ids": [mine], "into": theirs}),
    )
    .await;
    assert_eq!(st, 200, "{v}");
    let (st, v) = r.h.call(&f.admin, Method::PATCH, &format!("{ADMIN}/{theirs}"), Some(json!({"title": "SECRET-TITLE about aurora-agent", "description": "SECRET-DESC aurora-agent"}))).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["title"], "SECRET-TITLE about aurora-agent");
    assert_eq!(v["automatic_title"], "aurora-agent \u{2014} error unclear");
    let o1 = org_base(r.org);
    triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [theirs], "action": "resolve"}),
    )
    .await;
    let list = ok_get(r, &f.owner, &format!("{o1}?tab=all")).await;
    assert_eq!(
        list["items"][0]["title"], "sandbox \u{2014} error unclear",
        "{list}"
    );
    assert_eq!(list["items"][0]["targets"], json!(["sandbox"]));
    assert_eq!(list["items"][0]["target_kind"], "sandbox");
    let one = page(r, &f.owner, &o1, &theirs).await;
    assert_eq!(one["automatic_title"], "sandbox \u{2014} error unclear");
    assert_eq!(one["description"], Value::Null);
    assert_eq!(one["merged_from"], json!([]));
    for text in [list.to_string(), one.to_string()] {
        for hidden in [
            "aurora-agent",
            "aurora_agent",
            "SECRET-TITLE",
            "SECRET-DESC",
        ] {
            assert!(!text.contains(hidden), "{hidden}: {text}");
        }
    }
    // The search finds only what the organization is shown.
    for (q, found) in [("sandbox", 1), ("aurora-agent", 0), ("SECRET", 0)] {
        let v = ok_get(r, &f.owner, &format!("{o1}?tab=all&q={q}")).await;
        assert_eq!(v["items"].as_array().unwrap().len(), found, "{q}: {v}");
    }
    assert_eq!(
        ok_get(r, &f.owner, &format!("{o1}?tab=all&kind=aurora_agent")).await["items"],
        json!([])
    );
    // The instance sees the admin's title and both targets, and searches by it.
    let v = ok_get(r, &f.admin, &format!("{ADMIN}?tab=all&q=SECRET-TITLE")).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["items"][0]["targets"].as_array().unwrap().len(), 2);
    // `title: null` restores the automatic title.
    let (st, v) =
        r.h.call(
            &f.admin,
            Method::PATCH,
            &format!("{ADMIN}/{theirs}"),
            Some(json!({"title": null})),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["title"], "aurora-agent \u{2014} error unclear");
    assert_eq!(
        v["description"], "SECRET-DESC aurora-agent",
        "an omitted field stays"
    );
    for bad in [
        json!({"title": ""}),
        json!({"title": "x".repeat(201)}),
        json!({"description": "x".repeat(2001)}),
        json!({"surprise": 1}),
    ] {
        let (st, v) =
            r.h.call(
                &f.admin,
                Method::PATCH,
                &format!("{ADMIN}/{theirs}"),
                Some(bad.clone()),
            )
            .await;
        assert_eq!(st, 400, "{bad}: {v}");
    }
}

/// A split issue has no fingerprint: its targets come from its reports, an organization sees only
/// its own, and the issue it was split into is not found by another's target.
#[tokio::test]
async fn split_makes_a_new_issue_that_new_reports_do_not_reach() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    let s = second_org(r).await;
    let b2 = agent_in(r, &s, "two").await;
    filed(r, b, args("sandbox")).await;
    filed(r, &b2, args("sandbox")).await;
    let z = r.booted("zed").await;
    filed(r, &z, args("sandbox")).await;
    filed(r, &z, args("sandbox")).await;
    let id = id_of(r, &f.admin, "sandbox").await;
    triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [id], "action": "resolve"}),
    )
    .await;
    let moved: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM friction_reports WHERE agent_id = ANY($1) ORDER BY created_at",
    )
    .bind(vec![b2.agent, z.agent])
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    let uri = format!("{ADMIN}/{id}/split");
    for (bad, want) in [
        (json!({"report_ids": []}), 400),
        (json!({"report_ids": [Uuid::now_v7()]}), 404),
        (
            json!({"report_ids": (0..101).map(|_| Uuid::now_v7()).collect::<Vec<_>>()}),
            400,
        ),
    ] {
        let (st, v) = post(r, &f.admin, &uri, bad.clone()).await;
        assert_eq!(st, want, "{bad}: {v}");
    }
    let (st, v) = post(r, &f.admin, &uri, json!({"report_ids": moved})).await;
    assert_eq!(st, 201, "{v}");
    let new = v["id"].as_str().unwrap().to_owned();
    assert_ne!(new, id);
    assert_eq!(v["status"], "unresolved");
    assert_eq!(v["badges"], json!(["new"]));
    assert_eq!(v["title"], "sandbox \u{2014} error unclear");
    assert_eq!(v["targets"], json!(["sandbox"]));
    assert_eq!(
        v["counts"],
        json!({"reports": 2, "repeats": 1, "agents": 2, "workspaces": 2, "organizations": 2}),
        "{v}"
    );
    let old = page(r, &f.admin, ADMIN, &id).await;
    assert_eq!(old["status"], "resolved");
    assert_eq!(
        old["counts"],
        json!({"reports": 1, "repeats": 0, "agents": 1, "workspaces": 1, "organizations": 1}),
        "{old}"
    );
    for (h, other) in [(&old["history"], &v["ref"]), (&v["history"], &old["ref"])] {
        let split = h
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "split")
            .unwrap();
        assert_eq!(&split["other_issue"], other, "{h}");
    }
    // Organization one sees the old issue only; organization two both are its... it moved all
    // of its reports, so it sees the new one only.
    let two = ok_get(r, &s.owner, &format!("{}?tab=all", org_base(s.org))).await;
    assert_eq!(two["items"].as_array().unwrap().len(), 1, "{two}");
    assert_eq!(two["items"][0]["id"], new.as_str());
    assert_eq!(two["items"][0]["targets"], json!(["sandbox"]));
    assert_eq!(two["items"][0]["title"], "sandbox \u{2014} error unclear");
    // New reports follow the fingerprint to the old issue.
    let y = r.booted("yan").await;
    filed(r, &y, args("sandbox")).await;
    assert_eq!(page(r, &f.admin, ADMIN, &id).await["counts"]["reports"], 2);
    assert_eq!(page(r, &f.admin, ADMIN, &new).await["counts"]["reports"], 2);
    r.h.wait_audit_rows("tool_problem.split", None, 1).await;
}

#[tokio::test]
async fn delete_removes_everything_and_a_later_report_opens_a_new_issue() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    filed(r, b, args("sandbox")).await;
    filed(r, b, args("aurora-agent")).await;
    filed(r, b, about("aurora-agent", "limits")).await;
    let a = id_of(r, &f.admin, "sandbox").await;
    let list = ok_get(r, &f.admin, &format!("{ADMIN}?tab=all")).await;
    let ids: Vec<String> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_owned())
        .filter(|x| *x != a)
        .collect();
    // `ids[0]` has an alias: it goes with its destination.
    let (st, v) = post(
        r,
        &f.admin,
        &format!("{ADMIN}/merge"),
        json!({"ids": [ids[1]], "into": ids[0]}),
    )
    .await;
    assert_eq!(st, 200, "{v}");
    triage(r, &f.admin, ADMIN, json!({"ids": [a], "action": "resolve"})).await;
    let del = format!("{ADMIN}/delete");
    for bad in [
        json!({"ids": [a], "confirm_count": 2}),
        json!({"ids": [a]}),
        json!({"ids": [], "confirm_count": 0}),
    ] {
        assert_eq!(post(r, &f.admin, &del, bad.clone()).await.0, 400, "{bad}");
    }
    assert_eq!(
        post(
            r,
            &f.admin,
            &del,
            json!({"ids": [Uuid::now_v7()], "confirm_count": 1})
        )
        .await
        .0,
        404
    );
    let (st, v) = post(
        r,
        &f.admin,
        &del,
        json!({"ids": [ids[0]], "confirm_count": 1}),
    )
    .await;
    assert_eq!((st, v), (200, json!({"deleted": 1})));
    let (st, _) =
        r.h.call(&f.admin, Method::DELETE, &format!("{ADMIN}/{a}"), None)
            .await;
    assert_eq!(st, 204);
    assert_eq!(
        r.h.call(&f.admin, Method::DELETE, &format!("{ADMIN}/{a}"), None)
            .await
            .0,
        404
    );
    for table in [
        "friction_issues",
        "friction_fingerprints",
        "friction_reports",
        "friction_issue_reporters",
        "friction_issue_states",
        "friction_issue_events",
    ] {
        assert_eq!(
            scalar_i64(r, &format!("SELECT count(*) FROM {table}")).await,
            0,
            "{table}"
        );
    }
    assert_eq!(r.h.audit_rows("tool_problem.delete", None).await, 2);
    // The same problem opens a new issue, new.
    let z = r.booted("zed").await;
    filed(r, &z, args("sandbox")).await;
    let v = ok_get(r, &f.admin, ADMIN).await;
    assert_eq!(v["items"][0]["badges"], json!(["new"]));
    assert_eq!(v["items"][0]["ref"], "TP-4");
}

#[tokio::test]
async fn an_organizations_history_holds_the_instances_status_events_without_notes_or_ids() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    let s = second_org(r).await;
    let b2 = agent_in(r, &s, "two").await;
    filed(r, b, args("sandbox")).await;
    filed(r, &b2, args("sandbox")).await;
    filed(r, b, args("aurora-agent")).await;
    let id = id_of(r, &f.admin, "sandbox").await;
    let other = id_of(r, &f.admin, "aurora-agent").await;
    triage(
        r,
        &f.admin,
        ADMIN,
        json!({"ids": [id], "action": "ignore", "note": "NOTE-INSTANCE"}),
    )
    .await;
    let o1 = org_base(r.org);
    let o2 = org_base(s.org);
    let (st, v) = post(
        r,
        &f.admin,
        &format!("{ADMIN}/merge"),
        json!({"ids": [other], "into": id}),
    )
    .await;
    assert_eq!(st, 200, "{v}");
    for (cookie, base, noted) in [
        (&f.admin, ADMIN.to_owned(), true),
        (&f.owner, o1.clone(), false),
        (&s.owner, o2, false),
    ] {
        let v = page(r, cookie, &base, &id).await;
        let h = v["history"].as_array().unwrap().clone();
        let text = v["history"].to_string();
        assert_eq!(text.contains("NOTE-INSTANCE"), noted, "{base}: {text}");
        // Newest first: the merge, the instance's status change, then the first sighting.
        let kinds: Vec<&str> = h.iter().map(|e| e["kind"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            ["merged_from", "ignored", "first_seen"],
            "{base}: {v}"
        );
        assert_eq!(h[1]["ignore"]["until"], "forever", "{base}: {v}");
        assert_eq!(v["history_more"], false);
        // Who did it: the instance is given the person's id; an organization the name only,
        // the instance administrator's on the merge included.
        for e in h.iter().filter(|e| e["kind"] != "first_seen") {
            assert!(e["by"]["display_name"].is_string(), "{base}: {e}");
            let id = e["by"].get("id").expect("`id` is present");
            if base == ADMIN {
                assert!(id.is_string(), "{base}: {e}");
            } else {
                assert!(id.is_null(), "{base}: {e}");
            }
        }
    }
    // At most 100, newest first, `history_more` for the rest.
    for i in 0..101 {
        let action = if i % 2 == 0 { "unresolve" } else { "ignore" };
        triage(r, &f.admin, ADMIN, json!({"ids": [id], "action": action})).await;
    }
    let v = page(r, &f.admin, ADMIN, &id).await;
    assert_eq!(v["history"].as_array().unwrap().len(), 100);
    assert_eq!(v["history_more"], true);
}

/// The `other_issue` of every history entry of `kind` on one dashboard's issue page.
async fn others_of(r: &Rig, c: &str, base: &str, id: &str, kind: &str) -> Vec<Value> {
    let v = page(r, c, base, id).await;
    let found: Vec<Value> = v["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == kind)
        .map(|e| e["other_issue"].clone())
        .collect();
    assert!(!found.is_empty(), "no {kind} entry: {v}");
    found
}

/// Splits the reports of one agent off `issue`; returns the new issue's id and ref.
async fn split_off(r: &Rig, admin: &str, issue: &str, agent: Uuid) -> (String, Value) {
    let reports: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM friction_reports WHERE issue_id = $1::uuid AND agent_id = $2",
    )
    .bind(issue)
    .bind(agent)
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    let (st, v) = post(
        r,
        admin,
        &format!("{ADMIN}/{issue}/split"),
        json!({"report_ids": reports}),
    )
    .await;
    assert_eq!(st, 201, "{v}");
    (v["id"].as_str().unwrap().to_owned(), v["ref"].clone())
}

/// An organization's history names another issue only when its dashboard has it: never a merged
/// source (an alias, 404 for everyone), nor the other side of a split none of its agents is on.
#[tokio::test]
async fn an_organizations_history_names_only_issues_it_can_see() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    let s = second_org(r).await;
    let b2 = agent_in(r, &s, "two").await;
    let (o1, o2) = (org_base(r.org), org_base(s.org));
    // Only organization two reported the source of the merge.
    filed(r, b, args("sandbox")).await;
    filed(r, &b2, args("aurora-agent")).await;
    let into = id_of(r, &f.admin, "sandbox").await;
    let source = id_of(r, &f.admin, "aurora-agent").await;
    let source_ref = page(r, &f.admin, ADMIN, &source).await["ref"].clone();
    let (st, v) = post(
        r,
        &f.admin,
        &format!("{ADMIN}/merge"),
        json!({"ids": [source], "into": into}),
    )
    .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(
        others_of(r, &f.admin, ADMIN, &into, "merged_from").await,
        [source_ref]
    );
    for (cookie, base) in [(&f.owner, &o1), (&s.owner, &o2)] {
        assert_eq!(
            others_of(r, cookie, base, &into, "merged_from").await,
            [Value::Null],
            "{base}"
        );
    }
    // Split off a report of organization two alone: organization one cannot see the new issue,
    // and organization two, which moved everything it had here, cannot see the old one.
    let z = r.booted("zed").await;
    filed(r, &z, about("sandbox", "limits")).await;
    let shared = id_of(r, &f.admin, "limits").await;
    let b3 = agent_in(r, &s, "three").await;
    filed(r, &b3, about("sandbox", "limits")).await;
    let old = shared;
    let (new, new_ref) = split_off(r, &f.admin, &old, b3.agent).await;
    let old_ref = page(r, &f.admin, ADMIN, &old).await["ref"].clone();
    assert_eq!(
        others_of(r, &f.admin, ADMIN, &old, "split").await,
        [new_ref]
    );
    assert_eq!(
        others_of(r, &f.owner, &o1, &old, "split").await,
        [Value::Null]
    );
    assert_eq!(
        others_of(r, &s.owner, &o2, &new, "split").await,
        [Value::Null]
    );
    // An organization with reporters on both sides sees the number on each: organization one
    // reports the old issue again with a second agent, and that report alone is split off.
    let y = r.booted("yan").await;
    filed(r, &y, about("sandbox", "limits")).await;
    let (second, second_ref) = split_off(r, &f.admin, &old, y.agent).await;
    assert!(
        others_of(r, &f.owner, &o1, &old, "split")
            .await
            .contains(&second_ref)
    );
    assert_eq!(
        others_of(r, &f.owner, &o1, &second, "split").await,
        [old_ref]
    );
}

/// A filing that read the route of a source before a merge committed does not leave its report on
/// the alias.
#[tokio::test]
async fn a_filing_that_waits_for_a_merge_lands_on_the_destination() {
    let f = fx().await;
    let (r, b) = (&f.w.r, &f.w.b);
    filed(r, b, args("sandbox")).await;
    filed(r, b, args("aurora-agent")).await;
    let src = id_of(r, &f.admin, "aurora-agent").await;
    let into = id_of(r, &f.admin, "sandbox").await;
    let z = r.booted("zed").await;
    // A merge in another transaction: it holds the issue rows, then moves the route.
    let mut merge = r.h.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM friction_issues WHERE id = ANY($1::uuid[]) ORDER BY id FOR UPDATE")
        .bind(vec![src.clone(), into.clone()])
        .fetch_all(&mut *merge)
        .await
        .unwrap();
    let filing = file(r, &z, args("aurora-agent"));
    let release = async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                  WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(r.h.pool())
            .await
            .unwrap();
            if waiting > 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the filing never waited"
            );
            tokio::task::yield_now().await;
        }
        sqlx::query(
            "UPDATE friction_fingerprints SET issue_id = $2::uuid WHERE issue_id = $1::uuid",
        )
        .bind(&src)
        .bind(&into)
        .execute(&mut *merge)
        .await
        .unwrap();
        sqlx::query("UPDATE friction_issues SET merged_into = $2::uuid WHERE id = $1::uuid")
            .bind(&src)
            .bind(&into)
            .execute(&mut *merge)
            .await
            .unwrap();
        merge.commit().await.unwrap();
    };
    let (v, ()) = tokio::join!(filing, release);
    assert_eq!(ok_value(&v)["issue"], "TP-1", "{v}");
    let on_alias: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM friction_reports WHERE issue_id = $1::uuid AND agent_id = $2",
    )
    .bind(&src)
    .bind(z.agent)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(on_alias, 0);
}
