#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (FIX-357, D-578, C-1271) Unresolved tool problems are attention items: one per issue of a
//! level's default Unresolved view, counted in `GET /v1/attention/counts`, listed in the level's
//! attention feed, never an admin notice. Every issue is filed through the real report tool.

use crate::common::*;
use crate::runner_rig::{Booted, Rig};
use crate::tool_problems_common::*;
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

const ADMIN: &str = "/v1/admin/tool-problems";

fn org_base(org: Uuid) -> String {
    format!("/v1/orgs/{org}/tool-problems")
}

async fn get(r: &Rig, c: &str, uri: &str) -> (u16, Value) {
    r.h.call(c, Method::GET, uri, None).await
}

async fn ok_get(r: &Rig, c: &str, uri: &str) -> Value {
    let (s, v) = get(r, c, uri).await;
    assert_eq!(s, 200, "{uri}: {v}");
    v
}

async fn triage(r: &Rig, c: &str, base: &str, id: &str, action: &str) {
    let (s, v) =
        r.h.call(
            c,
            Method::POST,
            &format!("{base}/triage"),
            Some(json!({"ids": [id], "action": action})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["results"][0]["ok"], true, "{v}");
}

async fn org_user(r: &Rig, org: Uuid, email: &str, role: &str) -> String {
    let u = r.h.user(email, false).await;
    r.h.member(org, u, role, "active").await;
    let (_, t) = r.h.good_session(u).await;
    cookie(&t)
}

/// Moves a booted agent into a new organization and returns it.
async fn move_to_new_org(r: &Rig, b: &Booted) -> Uuid {
    let org = r.h.org().await;
    let ws = r.h.workspace(org).await;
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
    org
}

async fn filed(r: &Rig, b: &Booted, target: &str) {
    ok_value(&file(r, b, args(target)).await);
}

/// The rail topic count a level shows (0 when absent) and the level's total.
fn administration(v: &Value) -> (i64, i64) {
    let a = &v["administration"];
    (
        a["topics"]["tool-problems"].as_i64().unwrap_or(0),
        a["count"].as_i64().unwrap(),
    )
}

fn organization(v: &Value) -> (i64, i64) {
    let a = &v["organization"];
    (
        a["topics"]["tool-problems"].as_i64().unwrap_or(0),
        a["count"].as_i64().unwrap(),
    )
}

fn items(feed: &Value) -> Vec<&Value> {
    feed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "tool_problem")
        .collect()
}

async fn unresolved(r: &Rig, c: &str, base: &str) -> i64 {
    ok_get(r, c, base).await["counts"]["unresolved"]
        .as_i64()
        .unwrap()
}

/// The instance level: the badge equals the Unresolved tab, follows Resolve, Ignore and Unresolve,
/// leaves quiet issues out, and the feed lists the same issues, open only.
#[tokio::test]
async fn the_administration_badge_is_the_unresolved_tab() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    let counts = |c: &str| {
        let c = c.to_owned();
        async move { ok_get(r, &c, "/v1/attention/counts").await }
    };
    // The world has an item of its own (an organization without an owner): the baseline.
    let (topic, base) = administration(&counts(&admin).await);
    assert_eq!(topic, 0);
    let notices_before: i64 = scalar_i64(r, "SELECT count(*) FROM admin_attention_notices").await;

    filed(r, &w.b, "sandbox").await;
    filed(r, &w.b, "aurora-agent").await;
    assert_eq!(unresolved(r, &admin, ADMIN).await, 2);
    let c = counts(&admin).await;
    assert_eq!(administration(&c), (2, base + 2), "{c}");

    // The feed: one plain item per issue, as the list shows it.
    let feed = ok_get(r, &admin, "/v1/admin/attention").await;
    let its = items(&feed);
    assert_eq!(its.len(), 2, "{feed}");
    assert_eq!(feed["count"], base + 2, "{feed}");
    let list = ok_get(r, &admin, ADMIN).await;
    for i in &its {
        let row = list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == i["subject_id"])
            .unwrap_or_else(|| panic!("no such issue in the list: {i}"));
        assert_eq!(i["title"], row["title"], "{i}");
        assert_eq!(i["level"], "administration");
        assert_eq!(i["topic"], "tool-problems");
        assert_eq!(i["decision"], false, "{i}");
        let id = i["subject_id"].as_str().unwrap();
        assert_eq!(i["href"], format!("/admin/tool-problems/{id}"));
        assert_eq!(
            i["action"],
            json!({"label": "Review", "href": format!("/admin/tool-problems/{id}")})
        );
        let n = row["counts"]["agents"].as_i64().unwrap();
        let detail = i["detail"].as_str().unwrap();
        assert!(
            detail.starts_with(&format!("{n} agent")) && detail.contains(" · last seen "),
            "{detail}"
        );
        // Nothing of the reports reaches the item.
        let text = i.to_string();
        for secret in ["I searched for things", "The error did not say why"] {
            assert!(!text.contains(secret), "{text}");
        }
    }
    let done = ok_get(r, &admin, "/v1/admin/attention?state=done").await;
    assert!(items(&done).is_empty(), "{done}");

    // Resolve, Ignore, Unresolve.
    let a = its[0]["subject_id"].as_str().unwrap().to_owned();
    let b = its[1]["subject_id"].as_str().unwrap().to_owned();
    triage(r, &admin, ADMIN, &a, "resolve").await;
    assert_eq!(administration(&counts(&admin).await), (1, base + 1));
    assert_eq!(unresolved(r, &admin, ADMIN).await, 1);
    triage(r, &admin, ADMIN, &b, "ignore").await;
    let c = counts(&admin).await;
    assert_eq!(administration(&c), (0, base), "{c}");
    assert!(c["administration"]["topics"].get("tool-problems").is_none());
    triage(r, &admin, ADMIN, &a, "unresolve").await;
    assert_eq!(administration(&counts(&admin).await), (1, base + 1));
    let feed = ok_get(r, &admin, "/v1/admin/attention").await;
    assert_eq!(items(&feed).len(), 1, "{feed}");
    assert_eq!(items(&feed)[0]["subject_id"], a);

    // A quiet issue (no report for the quiet days) is not counted nor listed.
    sqlx::query("UPDATE friction_issues SET last_seen_at = now() - interval '61 days'")
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(unresolved(r, &admin, ADMIN).await, 0);
    assert_eq!(administration(&counts(&admin).await), (0, base));
    let feed = ok_get(r, &admin, "/v1/admin/attention").await;
    assert!(items(&feed).is_empty(), "{feed}");

    // Badge only: the filings and feed reads above wrote no notice row, nor does the e-mail sweep.
    aurora_api::domains::admin::attention::notify_once(&r.h.state)
        .await
        .unwrap();
    let notices: i64 = scalar_i64(r, "SELECT count(*) FROM admin_attention_notices").await;
    assert_eq!(notices, notices_before);
}

/// An organization is shown only its own issues and its own status, for its owners and admins.
#[tokio::test]
async fn an_organizations_badge_is_its_own_unresolved_tab() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    let org1 = r.org;
    let owner1 = org_user(r, org1, "own1@x.io", "owner").await;
    let admin1 = org_user(r, org1, "adm1@x.io", "admin").await;
    let member1 = org_user(r, org1, "mem1@x.io", "member").await;
    let zed = r.booted("zed").await;
    let org2 = move_to_new_org(r, &zed).await;
    let owner2 = org_user(r, org2, "own2@x.io", "owner").await;

    // Org 1's agent reports `sandbox`; org 2's agent reports `aurora-agent`.
    filed(r, &w.b, "sandbox").await;
    filed(r, &zed, "aurora-agent").await;
    let uri = |org: Uuid| format!("/v1/attention/counts?org={org}");
    let (b1, b2) = (org_base(org1), org_base(org2));
    assert_eq!(unresolved(r, &owner1, &b1).await, 1);
    assert_eq!(unresolved(r, &owner2, &b2).await, 1);
    assert_eq!(organization(&ok_get(r, &owner1, &uri(org1)).await), (1, 1));
    assert_eq!(organization(&ok_get(r, &admin1, &uri(org1)).await), (1, 1));
    assert_eq!(organization(&ok_get(r, &owner2, &uri(org2)).await), (1, 1));

    // The feed lists org 1's issue only, at org 1's own page.
    let feed = ok_get(r, &owner1, &format!("/v1/orgs/{org1}/attention")).await;
    let its = items(&feed);
    assert_eq!(its.len(), 1, "{feed}");
    assert_eq!(feed["count"], 1, "{feed}");
    let i = its[0];
    let list = ok_get(r, &owner1, &b1).await;
    assert_eq!(i["subject_id"], list["items"][0]["id"], "{i}");
    assert_eq!(i["title"], list["items"][0]["title"], "{i}");
    assert_eq!(i["level"], "organization");
    assert_eq!(i["topic"], "tool-problems");
    let id = i["subject_id"].as_str().unwrap().to_owned();
    let slug: String = sqlx::query_scalar("SELECT slug FROM organizations WHERE id = $1")
        .bind(org1)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(i["href"], format!("/o/{slug}/tool-problems/{id}"), "{i}");
    let done = ok_get(r, &owner1, &format!("/v1/orgs/{org1}/attention?state=done")).await;
    assert!(items(&done).is_empty(), "{done}");

    // Who the list refuses gets neither items nor topic: a member, and an instance admin with no
    // role in the organization. The administration level shows the instance's own status.
    let (s, _) = get(r, &member1, &b1).await;
    assert_eq!(s, 403);
    let (s, v) = get(r, &member1, &format!("/v1/orgs/{org1}/attention")).await;
    assert_eq!(s, 403, "{v}");
    let c = ok_get(r, &member1, &uri(org1)).await;
    assert_eq!(c["organization"], Value::Null, "{c}");
    let c = ok_get(r, &admin, &uri(org1)).await;
    assert_eq!(c["organization"], Value::Null, "{c}");
    let (s, _) = get(r, &admin, &b1).await;
    assert!(s == 403 || s == 404, "{s}");
    assert_eq!(administration(&ok_get(r, &admin, &uri(org1)).await).0, 2);

    // Resolving on Administration leaves each organization's own status alone.
    let inst = ok_get(r, &admin, ADMIN).await;
    for it in inst["items"].as_array().unwrap() {
        triage(r, &admin, ADMIN, it["id"].as_str().unwrap(), "resolve").await;
    }
    assert_eq!(administration(&ok_get(r, &admin, &uri(org1)).await).0, 0);
    assert_eq!(organization(&ok_get(r, &owner1, &uri(org1)).await), (1, 1));
    assert_eq!(organization(&ok_get(r, &owner2, &uri(org2)).await), (1, 1));
    // Resolving in org 1 drops org 1 only.
    triage(r, &owner1, &b1, &id, "resolve").await;
    assert_eq!(organization(&ok_get(r, &owner1, &uri(org1)).await), (0, 0));
    assert_eq!(organization(&ok_get(r, &owner2, &uri(org2)).await), (1, 1));
    // Another organization's id in the query gives the caller nothing of it.
    let c = ok_get(r, &owner1, &uri(org2)).await;
    assert_eq!(c["organization"], Value::Null, "{c}");
}

/// The setting switches the whole thing off, topic and items.
#[tokio::test]
async fn nothing_is_shown_while_tool_problems_are_switched_off() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    let owner = org_user(r, r.org, "own1@x.io", "owner").await;
    filed(r, &w.b, "sandbox").await;
    let uri = format!("/v1/attention/counts?org={}", r.org);
    assert_eq!(administration(&ok_get(r, &admin, &uri).await).0, 1);
    assert_eq!(organization(&ok_get(r, &owner, &uri).await).0, 1);

    let gen_ = ok_get(r, &admin, "/v1/admin/settings/tool_problems").await["generation"]
        .as_i64()
        .unwrap();
    let (s, v) =
        r.h.call(
            &admin,
            Method::PUT,
            "/v1/admin/settings/tool_problems",
            Some(json!({"generation": gen_, "values": {"tool_problems.enabled": false}})),
        )
        .await;
    assert_eq!(s, 200, "{v}");

    let c = ok_get(r, &admin, &uri).await;
    assert_eq!(administration(&c).0, 0, "{c}");
    assert!(c["administration"]["topics"].get("tool-problems").is_none());
    assert!(c["organization"].is_null(), "{c}");
    let c = ok_get(r, &owner, &uri).await;
    assert_eq!(organization(&c), (0, 0), "{c}");
    assert!(c["organization"]["topics"].get("tool-problems").is_none());
    let feed = ok_get(r, &admin, "/v1/admin/attention").await;
    assert!(items(&feed).is_empty(), "{feed}");
    let feed = ok_get(r, &owner, &format!("/v1/orgs/{}/attention", r.org)).await;
    assert!(items(&feed).is_empty(), "{feed}");
}

/// The same target reported from both organizations is one issue with three different faces:
/// each organization's item is built from its own figures and its own list row, Administration's
/// from the instance's.
#[tokio::test]
async fn the_same_target_from_two_organizations_shows_each_its_own_figures() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    let org1 = r.org;
    let owner1 = org_user(r, org1, "own1@x.io", "owner").await;
    let zed = r.booted("zed").await;
    let org2 = move_to_new_org(r, &zed).await;
    let owner2 = org_user(r, org2, "own2@x.io", "owner").await;
    filed(r, &w.b, "sandbox").await;
    filed(r, &zed, "sandbox").await;

    let one = |feed: &Value| {
        let its = items(feed);
        assert_eq!(its.len(), 1, "{feed}");
        its[0].clone()
    };
    for (who, base, feed_uri, agents) in [
        (
            &admin,
            ADMIN.to_owned(),
            "/v1/admin/attention".to_owned(),
            2,
        ),
        (
            &owner1,
            org_base(org1),
            format!("/v1/orgs/{org1}/attention"),
            1,
        ),
        (
            &owner2,
            org_base(org2),
            format!("/v1/orgs/{org2}/attention"),
            1,
        ),
    ] {
        let list = ok_get(r, who, &base).await;
        assert_eq!(list["items"].as_array().unwrap().len(), 1, "{list}");
        let item = one(&ok_get(r, who, &feed_uri).await);
        assert_eq!(item["title"], list["items"][0]["title"], "{base}: {item}");
        assert_eq!(item["subject_id"], list["items"][0]["id"], "{base}");
        assert_eq!(list["items"][0]["counts"]["agents"], agents, "{list}");
        let detail = item["detail"].as_str().unwrap();
        let word = if agents == 1 { "agent" } else { "agents" };
        assert!(
            detail.starts_with(&format!("{agents} {word} · last seen ")),
            "{base}: {detail}"
        );
    }
}

/// The feed cuts its items, never its count: whatever the cut, `count` is the counts value.
#[tokio::test]
async fn a_cut_feed_still_counts_every_unresolved_problem() {
    use aurora_api::domains::attention::service::{list_with_hidden, tool_problem_items_at};
    use aurora_api::domains::friction::visibility::Viewer;
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    filed(r, &w.b, "sandbox").await;
    filed(r, &w.b, "aurora-agent").await;
    let state = &r.h.state;

    let cut = tool_problem_items_at(state, Viewer::Instance, None, 1)
        .await
        .unwrap();
    assert_eq!((cut.items.len(), cut.hidden), (1, 1));
    let list = list_with_hidden(cut.items, false, cut.hidden);
    assert_eq!((list.items.len(), list.count), (1, 2));
    // Nothing is hidden when the cut is not reached.
    let all = tool_problem_items_at(state, Viewer::Instance, None, 5)
        .await
        .unwrap();
    assert_eq!((all.items.len(), all.hidden), (2, 0));
    // And the counts endpoint says the same total.
    let c = ok_get(r, &admin, "/v1/attention/counts").await;
    assert_eq!(administration(&c).0, 2, "{c}");
}

/// An organization's quiet issue is one whose reporters (its agents) have not reported for the
/// quiet days: it is neither counted nor listed there, and the list agrees.
#[tokio::test]
async fn an_organizations_quiet_issue_is_not_counted_or_listed() {
    let w = world().await;
    let r = &w.r;
    let owner1 = org_user(r, r.org, "own1@x.io", "owner").await;
    filed(r, &w.b, "sandbox").await;
    let uri = format!("/v1/attention/counts?org={}", r.org);
    assert_eq!(organization(&ok_get(r, &owner1, &uri).await), (1, 1));
    sqlx::query("UPDATE friction_issue_reporters SET last_report_at = now() - interval '61 days'")
        .execute(r.h.pool())
        .await
        .unwrap();
    assert_eq!(unresolved(r, &owner1, &org_base(r.org)).await, 0);
    let c = ok_get(r, &owner1, &uri).await;
    assert_eq!(organization(&c), (0, 0), "{c}");
    let feed = ok_get(r, &owner1, &format!("/v1/orgs/{}/attention", r.org)).await;
    assert!(items(&feed).is_empty(), "{feed}");
}

/// A rail that asks for a workspace alone is not given Administration (it never reads it, and
/// the workspace poll runs every 30 seconds); the plain request still is.
#[tokio::test]
async fn a_workspace_only_request_does_not_compute_administration() {
    let w = world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    filed(r, &w.b, "sandbox").await;
    let c = ok_get(
        r,
        &admin,
        &format!("/v1/attention/counts?workspace={}", r.ws),
    )
    .await;
    assert!(c["administration"].is_null(), "{c}");
    let c = ok_get(r, &admin, "/v1/attention/counts").await;
    assert_eq!(administration(&c).0, 1, "{c}");
}
