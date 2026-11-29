#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-FRIC-2, C-1204, D-472(g)) Failed calls without a report: the daily counts from the request
//! log and the platform tool calls, their link to an issue, the route, the issue's `failed_calls`
//! and the line of Copy feedback. Counts only.

use crate::common::*;
use crate::runner_rig::Rig;
use crate::tool_problems_common::*;
use aurora_api::jobs;
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

const ADMIN: &str = "/v1/admin/tool-problems";
const FAILED: &str = "/v1/admin/tool-problems/failed-operations";

/// The rig's world, its snapshot active for the last month.
async fn old_world() -> World {
    let w = world().await;
    // Their order stays: only how long ago they were activated changes.
    sqlx::query("UPDATE registry_snapshots SET activated_at = activated_at - interval '30 days'")
        .execute(w.r.h.pool())
        .await
        .unwrap();
    w
}

fn today() -> NaiveDate {
    Utc::now().date_naive()
}

fn yesterday() -> NaiveDate {
    today() - Duration::days(1)
}

/// `second` seconds after noon of `day`.
fn noon(day: NaiveDate, second: i64) -> DateTime<Utc> {
    Utc.from_utc_datetime(&day.and_hms_opt(12, 0, 0).unwrap()) + Duration::seconds(second)
}

/// One logged request.
#[derive(Clone, Copy)]
struct Req<'a> {
    org: Uuid,
    agent: Uuid,
    turn: Option<Uuid>,
    app: Option<&'a str>,
    tool: Option<&'a str>,
    decision: &'a str,
    status: i32,
    error_code: Option<&'a str>,
}

impl<'a> Req<'a> {
    fn new(org: Uuid, agent: Uuid, turn: Uuid, status: i32) -> Self {
        Self {
            org,
            agent,
            turn: Some(turn),
            app: Some(APP),
            tool: Some("list_things"),
            decision: "allow",
            status,
            error_code: None,
        }
    }

    async fn at(self, r: &Rig, ts: DateTime<Utc>) {
        sqlx::query(
            "INSERT INTO request_log (id, ts, org_id, workspace_id, agent_id, conversation_id,
                turn_id, credential_kind, lane, method, host, path, app_id, tool_id, decision,
                status, error_code, latency_ms)
             VALUES ($1,$2,$3,$4,$5,$6,$7,'agent','mitm','GET','secret-host.example',
                '/secret/path/42',$8,$9,$10,$11,$12,1)",
        )
        .bind(Uuid::now_v7())
        .bind(ts)
        .bind(self.org)
        .bind(r.ws)
        .bind(self.agent)
        .bind(Uuid::now_v7())
        .bind(self.turn)
        .bind(self.app)
        .bind(self.tool)
        .bind(self.decision)
        .bind(self.status)
        .bind(self.error_code)
        .execute(r.h.pool())
        .await
        .unwrap();
    }
}

#[allow(clippy::too_many_arguments)]
async fn tool_call(
    r: &Rig,
    org: Uuid,
    agent: Uuid,
    turn: Uuid,
    ts: DateTime<Utc>,
    tool: &str,
    ok: bool,
    error_code: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO platform_tool_calls (id, ts, org_id, workspace_id, agent_id, conversation_id,
            turn_id, tool, ok, error_code, latency_ms)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,1)",
    )
    .bind(Uuid::now_v7())
    .bind(ts)
    .bind(org)
    .bind(r.ws)
    .bind(agent)
    .bind(Uuid::now_v7())
    .bind(turn)
    .bind(tool)
    .bind(ok)
    .bind(error_code)
    .execute(r.h.pool())
    .await
    .unwrap();
}

/// `(target_kind, target, version, signal, failed, recovered, unrecovered, agents, organizations)`
type Row = (String, String, String, String, i32, i32, i32, i32, i32);

async fn rows(r: &Rig, day: NaiveDate) -> Vec<Row> {
    sqlx::query_as(
        "SELECT target_kind, target, version, signal, failed, recovered, unrecovered, agents,
            organizations FROM friction_signals WHERE day = $1
          ORDER BY target_kind, target, version, signal",
    )
    .bind(day)
    .fetch_all(r.h.pool())
    .await
    .unwrap()
}

fn row(kind: &str, target: &str, version: &str, signal: &str, n: (i32, i32, i32, i32, i32)) -> Row {
    (
        kind.into(),
        target.into(),
        version.into(),
        signal.into(),
        n.0,
        n.1,
        n.2,
        n.3,
        n.4,
    )
}

async fn compute(r: &Rig, day: NaiveDate) {
    jobs::compute_friction_signals_day(r.h.pool(), day)
        .await
        .unwrap();
}

const RELEASE: &str = env!("CARGO_PKG_VERSION");

#[tokio::test]
async fn failed_recovered_and_unrecovered_are_counted_per_day_and_target() {
    let w = old_world().await;
    let r = &w.r;
    let (one, two, org2) = (w.b.agent, Uuid::now_v7(), Uuid::now_v7());
    let day = yesterday();
    let [a, b, c] = [Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()];
    let req = |turn, status| Req::new(r.org, one, turn, status);
    // Turn a: failed, then it worked.
    req(a, 400).at(r, noon(day, 1)).await;
    req(a, 200).at(r, noon(day, 2)).await;
    // Turn b: it worked, then failed. Another tool's success recovers nothing.
    req(b, 200).at(r, noon(day, 3)).await;
    req(b, 400).at(r, noon(day, 4)).await;
    Req {
        tool: Some("create_thing"),
        ..req(b, 201)
    }
    .at(r, noon(day, 5))
    .await;
    // Turn c: failed twice, another organization's agent.
    for s in [6, 7] {
        Req::new(org2, two, c, 400).at(r, noon(day, s)).await;
    }
    // A gateway error code is the signal when there is one; a call with no turn is failed only.
    Req {
        turn: None,
        decision: "error",
        error_code: Some("upstream_bad"),
        ..req(a, 502)
    }
    .at(r, noon(day, 8))
    .await;
    // Not counted: no app, no tool, a success.
    Req {
        app: None,
        tool: None,
        ..req(a, 500)
    }
    .at(r, noon(day, 9))
    .await;
    Req {
        tool: None,
        ..req(a, 500)
    }
    .at(r, noon(day, 10))
    .await;
    // A platform tool: failed then ok in turn a; failed in turn b, where another tool worked.
    tool_call(
        r,
        r.org,
        one,
        a,
        noon(day, 11),
        "memory_search",
        false,
        Some("invalid_arguments"),
    )
    .await;
    tool_call(r, r.org, one, a, noon(day, 12), "memory_search", true, None).await;
    tool_call(
        r,
        org2,
        two,
        b,
        noon(day, 13),
        "memory_search",
        false,
        Some("invalid_arguments"),
    )
    .await;
    tool_call(r, org2, two, b, noon(day, 14), "memory_save", true, None).await;
    // The day before is another day.
    req(a, 400).at(r, noon(day - Duration::days(1), 1)).await;

    compute(r, day).await;
    assert_eq!(
        rows(r, day).await,
        vec![
            row(
                "app_operation",
                "fr-app/list_things",
                "1.2.3",
                "http_400",
                (4, 1, 3, 2, 2)
            ),
            row(
                "app_operation",
                "fr-app/list_things",
                "1.2.3",
                "upstream_bad",
                (1, 0, 0, 1, 1)
            ),
            row(
                "platform_tool",
                "aurora/memory_search",
                RELEASE,
                "invalid_arguments",
                (2, 1, 1, 2, 2)
            ),
        ]
    );
    assert!(rows(r, day - Duration::days(1)).await.is_empty());
}

#[tokio::test]
async fn refusals_by_policy_are_left_out() {
    let w = old_world().await;
    let r = &w.r;
    let day = yesterday();
    let turn = Uuid::now_v7();
    let req = |status| Req::new(r.org, w.b.agent, turn, status);
    req(400).at(r, noon(day, 1)).await;
    for (i, (decision, code)) in [
        ("blocked", Some("blocked_by_policy")),
        ("default_denied", Some("blocked_by_default_policy")),
        ("egress_denied", None),
        ("governance_refused", None),
        ("approval_denied", Some("manual_approval_denied")),
        ("approval_expired", None),
        ("approval_parked", Some("approval_parked")),
        ("eval_read_only", Some("eval_read_only")),
        ("guard_refused", None),
        ("error", Some("read_only_connection")),
        ("app_untooled_blocked", Some("blocked_by_policy")),
    ]
    .into_iter()
    .enumerate()
    {
        Req {
            decision,
            error_code: code,
            ..req(403)
        }
        .at(r, noon(day, 2 + i64::try_from(i).unwrap()))
        .await;
    }
    for (i, code) in [
        "eval_read_only",
        "approval_denied",
        "read_only_connection",
        "blocked",
    ]
    .into_iter()
    .enumerate()
    {
        tool_call(
            r,
            r.org,
            w.b.agent,
            turn,
            noon(day, 20 + i64::try_from(i).unwrap()),
            "memory_save",
            false,
            Some(code),
        )
        .await;
    }
    // A failure with no error code is not a refusal.
    tool_call(
        r,
        r.org,
        w.b.agent,
        turn,
        noon(day, 30),
        "memory_search",
        false,
        None,
    )
    .await;
    compute(r, day).await;
    assert_eq!(
        rows(r, day).await,
        vec![
            // The refusals that follow neither recover the failure nor count as the last call.
            row(
                "app_operation",
                "fr-app/list_things",
                "1.2.3",
                "http_400",
                (1, 0, 1, 1, 1)
            ),
            row(
                "platform_tool",
                "aurora/memory_search",
                RELEASE,
                "tool_failed",
                (1, 0, 1, 1, 1)
            ),
        ]
    );
}

#[tokio::test]
async fn a_rerun_of_a_day_replaces_it_with_the_same_rows() {
    let w = old_world().await;
    let r = &w.r;
    let day = yesterday();
    Req::new(r.org, w.b.agent, Uuid::now_v7(), 500)
        .at(r, noon(day, 1))
        .await;
    compute(r, day).await;
    let first = rows(r, day).await;
    assert_eq!(first.len(), 1, "{first:?}");
    // A row an earlier run left behind goes.
    sqlx::query(
        "INSERT INTO friction_signals (day, target_kind, target, version, signal, failed,
            recovered, unrecovered, agents, organizations, fingerprint_prefix)
         VALUES ($1,'app_operation','gone/gone','','x',1,0,0,1,1,'p')",
    )
    .bind(day)
    .execute(r.h.pool())
    .await
    .unwrap();
    compute(r, day).await;
    compute(r, day).await;
    assert_eq!(rows(r, day).await, first);
}

#[tokio::test]
async fn the_version_is_the_one_active_at_the_call_else_the_reports_else_none() {
    let w = old_world().await;
    let r = &w.r;
    let day = yesterday();
    let req = |s| Req::new(r.org, w.b.agent, Uuid::now_v7(), s);
    // A report, which stays today's until the last step moves it to the day.
    ok_value(&file(r, &w.b, args("fr-app/list_things")).await);
    // 1.2.3 until noon of the day, then 1.2.4.
    {
        let a = new_admin(r, "up@x.io").await;
        install(&a, PKG, APP, "1.2.4").await;
    }
    sqlx::query(
        "UPDATE registry_snapshots SET activated_at = CASE
            WHEN snapshot->'packages' @> '[{\"package_id\":\"fr\",\"version\":\"1.2.4\"}]'
            THEN $1 ELSE now() - interval '30 days' END",
    )
    .bind(noon(day, 0))
    .execute(r.h.pool())
    .await
    .unwrap();
    req(400).at(r, noon(day, -10)).await;
    req(400).at(r, noon(day, 10)).await;
    compute(r, day).await;
    assert_eq!(
        rows(r, day).await,
        vec![
            row(
                "app_operation",
                "fr-app/list_things",
                "1.2.3",
                "http_400",
                (1, 0, 1, 1, 1)
            ),
            row(
                "app_operation",
                "fr-app/list_things",
                "1.2.4",
                "http_400",
                (1, 0, 1, 1, 1)
            ),
        ]
    );
    // No snapshot was active yet: the version the day's reports name, else none.
    sqlx::query("UPDATE registry_snapshots SET activated_at = now() + interval '1 day'")
        .execute(r.h.pool())
        .await
        .unwrap();
    compute(r, day).await;
    assert_eq!(
        rows(r, day).await,
        vec![row(
            "app_operation",
            "fr-app/list_things",
            "",
            "http_400",
            (2, 0, 2, 1, 1)
        )]
    );
    sqlx::query("UPDATE friction_reports SET created_at = $1, day = $2, version = '9.9.9'")
        .bind(noon(day, 0))
        .bind(day)
        .execute(r.h.pool())
        .await
        .unwrap();
    compute(r, day).await;
    assert_eq!(
        rows(r, day).await,
        vec![row(
            "app_operation",
            "fr-app/list_things",
            "9.9.9",
            "http_400",
            (2, 0, 2, 1, 1)
        )]
    );
}

/// Files a report on `target` whose evidence is one failed request with `code`.
async fn report_with_signal(w: &World, b: &crate::runner_rig::Booted, category: &str, code: &str) {
    sqlx::query("DELETE FROM request_log WHERE turn_id = $1")
        .bind(b.turn)
        .execute(w.r.h.pool())
        .await
        .unwrap();
    log_row(
        &w.r,
        w.r.ws,
        b.agent,
        b.conv,
        b.turn,
        APP,
        Some("list_things"),
        "allow",
        400,
        Some(code),
    )
    .await;
    let mut a = args("fr-app/list_things");
    a["category"] = json!(category);
    ok_value(&file(&w.r, b, a).await);
    sqlx::query("DELETE FROM request_log WHERE turn_id = $1")
        .bind(b.turn)
        .execute(w.r.h.pool())
        .await
        .unwrap();
}

async fn issue_of(r: &Rig, category: &str) -> (Uuid, String) {
    let (id, n): (Uuid, i64) =
        sqlx::query_as("SELECT id, number FROM friction_issues WHERE category = $1")
            .bind(category)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    (id, format!("TP-{n}"))
}

/// `n` failed requests with `code` on `day`, each in a turn of its own.
async fn failures(w: &World, day: NaiveDate, agent: Uuid, code: &str, n: i64) {
    for i in 0..n {
        Req {
            decision: "error",
            error_code: Some(code),
            ..Req::new(w.r.org, agent, Uuid::now_v7(), 400)
        }
        .at(&w.r, noon(day, i))
        .await;
    }
}

async fn ok_get(r: &Rig, c: &str, uri: &str) -> Value {
    let (s, v) = r.h.call(c, Method::GET, uri, None).await;
    assert_eq!(s, 200, "{uri}: {v}");
    v
}

#[tokio::test]
async fn a_row_links_the_issue_of_the_same_target_and_signal_whatever_its_category() {
    let w = old_world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    // Two issues share target and signal: the one more agents reported is the link.
    let z = r.booted("zed").await;
    grant(r, r.ws, z.agent, PKG, APP).await;
    report_with_signal(&w, &w.b, "docs_wrong", "upstream_bad").await;
    report_with_signal(&w, &w.b, "limits", "upstream_bad").await;
    report_with_signal(&w, &z, "limits", "upstream_bad").await;
    let (_, limits_ref) = issue_of(r, "limits").await;
    let day = yesterday();
    failures(&w, day, w.b.agent, "upstream_bad", 3).await;
    failures(&w, day, w.b.agent, "other_code", 2).await;
    compute(r, day).await;
    let v = ok_get(r, &admin, FAILED).await;
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{v}");
    assert_eq!(items[0]["signal"], "upstream_bad", "most failed first: {v}");
    assert_eq!(items[0]["target_kind"], "app_operation");
    assert_eq!(items[0]["target"], "fr-app/list_things");
    assert_eq!(items[0]["version"], "1.2.3");
    assert_eq!(items[0]["failed"], 3);
    assert_eq!(items[0]["unrecovered"], 3);
    assert_eq!(items[0]["recovered"], 0);
    assert_eq!(items[0]["agents"], 1);
    assert_eq!(items[0]["organizations"], 1);
    assert_eq!(items[0]["issue"]["ref"], json!(limits_ref), "{v}");
    assert!(
        items[0]["issue"]["title"]
            .as_str()
            .unwrap()
            .starts_with("fr-app/list_things"),
        "{v}"
    );
    assert!(items[0]["issue"]["id"].is_string());
    assert_eq!(items[1]["signal"], "other_code");
    assert!(items[1]["issue"].is_null(), "{v}");
    // Counts only: nothing of a request is in the answer.
    assert!(!v.to_string().contains("secret"), "{v}");
}

#[tokio::test]
async fn the_route_sums_the_window_and_gives_the_largest_single_day_of_agents() {
    let w = old_world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    let insert = |ago: i64, target: String, version: &'static str, n: [i32; 5]| {
        let pool = r.h.pool().clone();
        async move {
            sqlx::query(
                "INSERT INTO friction_signals (day, target_kind, target, version, signal, failed,
                    recovered, unrecovered, agents, organizations, fingerprint_prefix)
                 VALUES ($1,'platform_tool',$2,$3,'x',$4,$5,$6,$7,$8,'p')",
            )
            .bind(today() - Duration::days(ago))
            .bind(target)
            .bind(version)
            .bind(n[0])
            .bind(n[1])
            .bind(n[2])
            .bind(n[3])
            .bind(n[4])
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    insert(1, "aurora/a".into(), "", [5, 2, 3, 4, 2]).await;
    insert(7, "aurora/a".into(), "", [6, 1, 5, 3, 3]).await;
    insert(8, "aurora/a".into(), "", [100, 0, 0, 9, 9]).await;
    insert(2, "aurora/b".into(), "", [20, 0, 0, 1, 1]).await;
    let v = ok_get(r, &admin, FAILED).await;
    assert_eq!(v["items"][0]["target"], "aurora/b", "{v}");
    let a = &v["items"][1];
    assert_eq!(
        (&a["failed"], &a["recovered"], &a["unrecovered"]),
        (&json!(11), &json!(3), &json!(8)),
        "{v}"
    );
    assert_eq!(
        (&a["agents"], &a["organizations"]),
        (&json!(4), &json!(3)),
        "{v}"
    );
    assert!(
        a.get("version").is_none(),
        "an empty version is left out: {v}"
    );
    let v = ok_get(r, &admin, &format!("{FAILED}?days=1")).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["items"][0]["failed"], 5);
    let v = ok_get(r, &admin, &format!("{FAILED}?days=30")).await;
    assert_eq!(v["items"][0]["failed"], 111, "{v}");
    // At most fifty.
    for i in 0..60 {
        insert(1, format!("aurora/t{i}"), "", [1, 0, 0, 1, 1]).await;
    }
    let v = ok_get(r, &admin, FAILED).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 50);
    for bad in ["0", "31", "-1", "x"] {
        let (s, v) =
            r.h.call(&admin, Method::GET, &format!("{FAILED}?days={bad}"), None)
                .await;
        assert_eq!(s, 400, "{bad}: {v}");
    }
    // Instance administrators only.
    let u = r.h.user("own@x.io", false).await;
    r.h.member(r.org, u, "owner", "active").await;
    let (_, t) = r.h.good_session(u).await;
    let (s, v) = r.h.call(&cookie(&t), Method::GET, FAILED, None).await;
    assert_eq!(s, 403, "{v}");
}

#[tokio::test]
async fn the_issue_and_the_instance_copy_carry_the_failed_calls_of_seven_days() {
    let w = old_world().await;
    let r = &w.r;
    let admin = instance_admin(&r.h, "ia@x.io").await;
    let u = r.h.user("own@x.io", false).await;
    r.h.member(r.org, u, "owner", "active").await;
    let (_, t) = r.h.good_session(u).await;
    let owner = cookie(&t);
    report_with_signal(&w, &w.b, "limits", "upstream_bad").await;
    let (id, _) = issue_of(r, "limits").await;
    let page = format!("{ADMIN}/{id}");
    let v = ok_get(r, &admin, &page).await;
    assert!(v["failed_calls"].is_null(), "nothing counted yet: {v}");
    // Yesterday: one recovered, two not. Seven days ago counts; eight days ago and another
    // signal don't.
    let day = yesterday();
    let turn = Uuid::now_v7();
    let bad = |turn| Req {
        decision: "error",
        error_code: Some("upstream_bad"),
        ..Req::new(r.org, w.b.agent, turn, 400)
    };
    bad(turn).at(r, noon(day, 1)).await;
    Req::new(r.org, w.b.agent, turn, 200)
        .at(r, noon(day, 2))
        .await;
    failures(&w, day, w.b.agent, "upstream_bad", 1).await;
    failures(&w, day, w.b.agent, "other_code", 5).await;
    failures(
        &w,
        today() - Duration::days(7),
        w.b.agent,
        "upstream_bad",
        1,
    )
    .await;
    failures(
        &w,
        today() - Duration::days(8),
        w.b.agent,
        "upstream_bad",
        9,
    )
    .await;
    for ago in [1, 7, 8] {
        compute(r, today() - Duration::days(ago)).await;
    }
    let v = ok_get(r, &admin, &page).await;
    assert_eq!(
        v["failed_calls"],
        json!({"days": 7, "failed": 3, "recovered": 1, "unrecovered": 2}),
        "{v}"
    );
    let org_page = format!("/v1/orgs/{}/tool-problems/{id}", r.org);
    let v = ok_get(r, &owner, &org_page).await;
    assert!(v["failed_calls"].is_null(), "the instance's only: {v}");
    let line = "failed calls (7 days): 3, recovered 1, unrecovered 2\n";
    let copy = text(r, &admin, &format!("{page}/export")).await;
    assert!(copy.contains(line), "{copy}");
    let copy = text(r, &owner, &format!("{org_page}/export")).await;
    assert!(!copy.contains("failed calls"), "{copy}");
}

async fn text(r: &Rig, c: &str, uri: &str) -> String {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let req = http::Request::builder()
        .uri(uri)
        .header("cookie", c)
        .header("origin", ORIGIN)
        .body(axum::body::Body::empty())
        .unwrap();
    let res = r.h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), 200, "{uri}");
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// Rows on both sides of a month's boundary, each month in a partition of its own: a day reads its
/// own rows, and the request log's query touches its partition only.
#[tokio::test]
async fn a_day_at_a_partition_boundary_reads_its_own_day_only() {
    let w = old_world().await;
    let r = &w.r;
    let march = Utc.with_ymd_and_hms(2026, 3, 15, 0, 0, 0).unwrap();
    aurora_db::repo::request_log::ensure_partitions(r.h.pool(), march, 1)
        .await
        .unwrap();
    let first = NaiveDate::from_ymd_opt(2026, 4, 1).unwrap();
    let last = first - Duration::days(1);
    let midnight = Utc.from_utc_datetime(&first.and_hms_opt(0, 0, 0).unwrap());
    let before = midnight - Duration::microseconds(1);
    let turn = Uuid::now_v7();
    Req::new(r.org, w.b.agent, turn, 400).at(r, before).await;
    Req::new(r.org, w.b.agent, turn, 500).at(r, midnight).await;
    tool_call(
        r,
        r.org,
        w.b.agent,
        turn,
        before,
        "memory_search",
        false,
        Some("a"),
    )
    .await;
    tool_call(
        r,
        r.org,
        w.b.agent,
        turn,
        midnight,
        "memory_search",
        false,
        Some("b"),
    )
    .await;
    for day in [last, first] {
        compute(r, day).await;
    }
    let signals = |v: Vec<Row>| v.into_iter().map(|r| (r.3, r.4)).collect::<Vec<_>>();
    assert_eq!(
        signals(rows(r, last).await),
        vec![("http_400".into(), 1), ("a".into(), 1)]
    );
    assert_eq!(
        signals(rows(r, first).await),
        vec![("http_500".into(), 1), ("b".into(), 1)]
    );
    // The plan of the job's own statement.
    let plan = aurora_db::repo::friction_signals::explain_requests(r.h.pool(), last)
        .await
        .unwrap()
        .join("\n");
    println!("{plan}");
    assert!(plan.contains("request_log_p202603"), "{plan}");
    assert!(
        !plan.contains("request_log_p202604") && !plan.contains("request_log_default"),
        "{plan}"
    );
}

#[tokio::test]
async fn the_sweep_computes_the_missed_days_of_the_last_seven_and_prunes_old_rows() {
    let w = old_world().await;
    let r = &w.r;
    let now = noon(today(), 0);
    for ago in [1, 3, 7, 8] {
        Req::new(r.org, w.b.agent, Uuid::now_v7(), 400)
            .at(r, noon(today() - Duration::days(ago), 1))
            .await;
    }
    // Day 3 was done already; a row older than the retention goes.
    for ago in [3, 91, 89] {
        sqlx::query(
            "INSERT INTO friction_signals (day, target_kind, target, version, signal, failed,
                recovered, unrecovered, agents, organizations, fingerprint_prefix)
             VALUES ($1,'platform_tool','aurora/kept','','x',1,0,0,1,1,'p')",
        )
        .bind(today() - Duration::days(ago))
        .execute(r.h.pool())
        .await
        .unwrap();
    }
    let days = || async {
        let d: Vec<(NaiveDate, String)> =
            sqlx::query_as("SELECT day, target FROM friction_signals ORDER BY day DESC, target")
                .fetch_all(r.h.pool())
                .await
                .unwrap();
        d.into_iter()
            .map(|(d, t)| ((today() - d).num_days(), t))
            .collect::<Vec<_>>()
    };
    // Before 00:30 UTC yesterday is not due yet.
    let early = Utc.from_utc_datetime(&today().and_hms_opt(0, 29, 0).unwrap());
    jobs::sweep_friction_signals(r.h.pool(), early, 90)
        .await
        .unwrap();
    let op = || "fr-app/list_things".to_owned();
    let kept = || "aurora/kept".to_owned();
    assert_eq!(
        days().await,
        vec![(3, kept()), (7, op()), (8, op()), (89, kept())]
    );
    jobs::sweep_friction_signals(r.h.pool(), now, 90)
        .await
        .unwrap();
    assert_eq!(
        days().await,
        vec![(1, op()), (3, kept()), (7, op()), (8, op()), (89, kept())]
    );
}
