#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! C-1288: how long computers take to start. Every `sandbox_starts` row here is made by a boot
//! through the runner plane; a test only moves a row's times, to stand for time passing.

use crate::common::*;
use crate::hosted::{Live, Rig, caps, rig, rig_with};
use aurora_api::domains::hosted::readiness;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Start {
    outcome: Option<String>,
    failure_code: Option<String>,
    first_boot: bool,
    backend: String,
    phases: Value,
    claimed_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
}

impl Start {
    /// Phase names in the order they were first seen.
    fn order(&self) -> Vec<String> {
        let mut seen: Vec<(DateTime<Utc>, String)> = self
            .phases
            .as_object()
            .unwrap()
            .iter()
            .map(|(phase, at)| {
                let at = DateTime::parse_from_rfc3339(at.as_str().unwrap()).unwrap();
                (at.with_timezone(&Utc), phase.clone())
            })
            .collect();
        seen.sort();
        seen.into_iter().map(|(_, p)| p).collect()
    }
}

async fn row(r: &Rig, boot: &str) -> Start {
    sqlx::query_as(
        "SELECT outcome, failure_code, first_boot, backend, phases, claimed_at, finished_at
         FROM sandbox_starts WHERE boot_id = $1::uuid",
    )
    .bind(boot)
    .fetch_one(r.h.pool())
    .await
    .unwrap()
}

/// Sends a message to the agent and polls as `rep` until the start is claimed; returns the boot
/// and its bootstrap token.
async fn claim(r: &Rig, agent: Uuid) -> (Live, String) {
    let conv = r.direct(agent).await;
    r.say(conv, "hello").await;
    next_start(r, agent, conv).await
}

async fn next_start(r: &Rig, agent: Uuid, conv: Uuid) -> (Live, String) {
    let items = r.work().await;
    let start = items
        .iter()
        .find(|i| i["kind"] == "sandbox.start")
        .unwrap_or_else(|| panic!("no start in {items:?}"));
    let doc: Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(start["spec"]["boot_secret"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    let lv = Live {
        agent,
        conv,
        sb: start["sandbox_id"].as_str().unwrap().to_owned(),
        boot: start["boot_id"].as_str().unwrap().to_owned(),
    };
    (lv, doc["bootstrap_token"].as_str().unwrap().to_owned())
}

async fn status(r: &Rig, lv: &Live, state: &str, reason: Option<&str>) -> String {
    let mut body = json!({"kind": "sandbox.status", "state": state, "container_ref": "c"});
    if let Some(reason) = reason {
        body["reason_code"] = json!(reason);
    }
    r.report(lv, body).await
}

async fn channel(r: &Rig, lv: &Live, token: &str) {
    let (s, v) = r
        .runner(
            Some(r.rep),
            "/v1/runner/channel/claim",
            json!({"bootstrap_token": token}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    hold(r, lv).await;
}

async fn hold(r: &Rig, lv: &Live) {
    let (s, v) = r
        .runner(
            Some(r.rep),
            "/v1/runner/channel/hold",
            json!({"sandbox_id": lv.sb, "boot_id": lv.boot}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
}

async fn supervisor_ready(r: &Rig, lv: &Live) -> String {
    r.report(
        lv,
        json!({"kind": "supervisor.ready", "version": "0.1",
               "harness": {"id": "fake", "capabilities": ["steer"]}}),
    )
    .await
}

/// The supervisor of a quick start is ready before the runner reports `running`: that report wakes
/// the waiting poll, which sends the home at once instead of at its timeout.
#[tokio::test]
async fn a_running_report_after_the_supervisor_was_ready_wakes_the_poll() {
    let r = rig().await;
    let agent = r.agent("quick", true).await;
    let (lv, token) = claim(&r, agent).await;
    channel(&r, &lv, &token).await;
    supervisor_ready(&r, &lv).await;
    assert!(r.work().await.is_empty());
    let long_poll = r.runner(
        Some(r.rep),
        "/v1/runner/work",
        json!({"wait_secs": 20, "capacity": {"running": 1, "max": 4}}),
    );
    let running = async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert_eq!(status(&r, &lv, "running", None).await, "applied");
    };
    let began = std::time::Instant::now();
    let ((s, v), ()) = tokio::join!(long_poll, running);
    assert_eq!(s, 200, "{v}");
    let items = v["items"].as_array().unwrap();
    assert!(items.iter().any(|i| i["kind"] == "home.sync"), "{v}");
    assert!(began.elapsed().as_secs() < 15, "only its timeout woke it");
}

#[tokio::test]
async fn a_boot_has_one_row_with_every_phase_once_and_in_order() {
    let r = rig().await;
    let agent = r.agent("timed", true).await;
    let (lv, token) = claim(&r, agent).await;
    let first = row(&r, &lv.boot).await;
    assert_eq!(first.order(), ["claimed"]);
    assert_eq!((first.outcome, first.finished_at), (None, None));
    assert_eq!((first.first_boot, first.backend.as_str()), (true, "fake"));

    status(&r, &lv, "held", None).await;
    status(&r, &lv, "starting", Some("scheduling")).await;
    let seen = row(&r, &lv.boot).await.phases["scheduling"].clone();
    status(&r, &lv, "starting", Some("scheduling")).await;
    assert_eq!(row(&r, &lv.boot).await.phases["scheduling"], seen);
    status(&r, &lv, "starting", Some("creating")).await;
    status(&r, &lv, "running", None).await;
    channel(&r, &lv, &token).await;
    supervisor_ready(&r, &lv).await;

    let done = row(&r, &lv.boot).await;
    assert_eq!(
        done.order(),
        [
            "claimed",
            "waiting_capacity",
            "scheduling",
            "creating",
            "waiting_supervisor",
            "booting",
            "ready"
        ]
    );
    assert_eq!(done.outcome.as_deref(), Some("ready"));
    assert_eq!(done.failure_code, None);
    assert!(done.finished_at.unwrap() >= done.claimed_at);

    // A repeated hold and a repeated `ready` change nothing; neither does the stop that follows.
    hold(&r, &lv).await;
    supervisor_ready(&r, &lv).await;
    assert_eq!(row(&r, &lv.boot).await, done);
    status(&r, &lv, "stopped", None).await;
    assert_eq!(row(&r, &lv.boot).await, done);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM sandbox_starts")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn a_supervisor_ahead_of_the_running_report_leaves_no_waiting_phase() {
    let r = rig().await;
    let agent = r.agent("early", true).await;
    let (lv, token) = claim(&r, agent).await;
    channel(&r, &lv, &token).await;
    status(&r, &lv, "running", None).await;
    supervisor_ready(&r, &lv).await;
    assert_eq!(
        row(&r, &lv.boot).await.order(),
        ["claimed", "booting", "ready"]
    );
}

#[tokio::test]
async fn a_second_boot_is_not_a_first_boot() {
    let r = rig().await;
    let lv = r.boot("again").await;
    assert!(row(&r, &lv.boot).await.first_boot);
    status(&r, &lv, "stopped", None).await;
    r.say(lv.conv, "once more").await;
    let (next, _) = next_start(&r, lv.agent, lv.conv).await;
    assert_ne!(next.boot, lv.boot);
    assert!(!row(&r, &next.boot).await.first_boot);
}

#[tokio::test]
async fn a_failed_start_keeps_its_code_and_a_stopped_one_is_stopped() {
    let r = rig().await;
    let failing = r.agent("failing", true).await;
    let (lv, _) = claim(&r, failing).await;
    status(&r, &lv, "failed", Some("home_volume_unbound")).await;
    let failed = row(&r, &lv.boot).await;
    assert_eq!(failed.outcome.as_deref(), Some("failed"));
    assert_eq!(failed.failure_code.as_deref(), Some("home_volume_unbound"));
    status(&r, &lv, "failed", Some("image_pull_failed")).await;
    status(&r, &lv, "stopped", None).await;
    assert_eq!(row(&r, &lv.boot).await, failed);

    let stopping = r.agent("stopping", true).await;
    let (lv, _) = claim(&r, stopping).await;
    status(&r, &lv, "running", None).await;
    status(&r, &lv, "stopped", None).await;
    let stopped = row(&r, &lv.boot).await;
    assert_eq!(stopped.outcome.as_deref(), Some("stopped"));
    assert_eq!(stopped.failure_code, None);
    assert!(!stopped.phases.as_object().unwrap().contains_key("ready"));
}

#[tokio::test]
async fn a_late_report_of_an_older_boot_changes_neither_boot() {
    let r = rig().await;
    let agent = r.agent("late", true).await;
    let (old, _) = claim(&r, agent).await;
    status(&r, &old, "stopped", None).await;
    let old_row = row(&r, &old.boot).await;
    let (new, _) = next_start(&r, agent, old.conv).await;
    let new_row = row(&r, &new.boot).await;
    for (state, reason) in [
        ("starting", Some("creating")),
        ("failed", Some("pod_failed")),
        ("running", None),
    ] {
        assert_eq!(status(&r, &old, state, reason).await, "fenced", "{state}");
    }
    assert_eq!(row(&r, &old.boot).await, old_row);
    assert_eq!(row(&r, &new.boot).await, new_row);
}

#[tokio::test]
async fn a_start_claimed_again_ends_the_earlier_boot_as_stopped() {
    let r = rig().await;
    let agent = r.agent("reclaimed", true).await;
    let (old, _) = claim(&r, agent).await;
    // The claim's lease lapses without a word from the runner.
    sqlx::query("UPDATE sandboxes SET lifecycle_lease_until = now() - interval '1 second'")
        .execute(r.h.pool())
        .await
        .unwrap();
    let (new, _) = next_start(&r, agent, old.conv).await;
    assert_eq!(row(&r, &old.boot).await.outcome.as_deref(), Some("stopped"));
    assert_eq!(row(&r, &new.boot).await.outcome, None);
}

#[tokio::test]
async fn a_start_the_api_gives_up_on_is_failed() {
    let r = rig_with(|c| c.hosted.sandbox_ready_timeout_secs = 1).await;
    let agent = r.agent("silent", true).await;
    let (lv, _) = claim(&r, agent).await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    readiness::sweep_once(&r.h.state).await.unwrap();
    let failed = row(&r, &lv.boot).await;
    assert_eq!(failed.outcome.as_deref(), Some("failed"));
    assert_eq!(failed.failure_code.as_deref(), Some("sandbox_start_failed"));
    // The runner's `stopped` for that boot comes afterwards.
    status(&r, &lv, "stopped", None).await;
    assert_eq!(row(&r, &lv.boot).await, failed);
}

#[tokio::test]
async fn the_daily_retention_pass_removes_starts_older_than_thirty_days() {
    let r = rig().await;
    let old = r.boot("aged").await;
    let kept = r.boot("recent").await;
    for (lv, days) in [(&old, 31), (&kept, 29)] {
        sqlx::query(
            "UPDATE sandbox_starts SET claimed_at = now() - make_interval(days => $2)
             WHERE boot_id = $1::uuid",
        )
        .bind(&lv.boot)
        .bind(days)
        .execute(r.h.pool())
        .await
        .unwrap();
    }
    let report = aurora_api::jobs::run_retention_prune(r.h.pool())
        .await
        .unwrap();
    assert_eq!(report.sandbox_starts, 1);
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT boot_id FROM sandbox_starts")
        .fetch_all(r.h.pool())
        .await
        .unwrap();
    assert_eq!(
        left.iter().map(Uuid::to_string).collect::<Vec<_>>(),
        [kept.boot]
    );
}

async fn admin_cookie(r: &Rig) -> String {
    let admin = r.h.user("times-admin@x.io", true).await;
    let (_, sess) = r.h.good_session(admin).await;
    cookie(&sess)
}

async fn start_times(r: &Rig, cookie: &str, runner: &str) -> (u16, Value) {
    let (s, _, v) =
        r.h.send(
            Method::GET,
            &format!("/v1/admin/runners/{runner}/start-times"),
            &[("cookie", cookie)],
            None,
        )
        .await;
    (s.as_u16(), v)
}

/// Gives a ready boot's row known times: claimed `ago` seconds ago, waiting for the supervisor
/// after 2 s, booting after 5 s, ready after `total`.
async fn set_times(r: &Rig, boot: &str, ago: i64, total: i64) {
    sqlx::query(
        "WITH t AS (SELECT now() - make_interval(secs => $2) AS c)
         UPDATE sandbox_starts SET claimed_at = t.c,
             finished_at = t.c + make_interval(secs => $3),
             phases = jsonb_build_object('claimed', t.c,
                 'waiting_supervisor', t.c + interval '2 seconds',
                 'booting', t.c + interval '5 seconds',
                 'ready', t.c + make_interval(secs => $3))
         FROM t WHERE boot_id = $1::uuid",
    )
    .bind(boot)
    .bind(ago as f64)
    .bind(total as f64)
    .execute(r.h.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn start_times_of_a_runner_over_the_last_day() {
    let r = rig().await;
    let admin = admin_cookie(&r).await;
    let runner: Uuid = sqlx::query_scalar("SELECT id FROM runners")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let runner = runner.to_string();

    let empty = json!({"count": 0, "median_secs": null, "p95_secs": null});
    let (s, v) = start_times(&r, &admin, &runner).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v,
        json!({"window_hours": 24, "starts": 0, "ready": 0, "failed": 0, "stopped": 0,
               "total": empty, "first_starts": empty, "later_starts": empty, "phases": [],
               "warm": {"starts": 0, "unused": 0}})
    );

    // Two first starts (10 s and 40 s), one later start (20 s), one from two days ago, one
    // failure and one stopped before it was ready.
    let a = r.boot("a").await;
    let b = r.boot("b").await;
    let c = r.boot("c").await;
    status(&r, &a, "stopped", None).await;
    r.say(a.conv, "again").await;
    let (later, token) = next_start(&r, a.agent, a.conv).await;
    status(&r, &later, "running", None).await;
    channel(&r, &later, &token).await;
    supervisor_ready(&r, &later).await;
    set_times(&r, &a.boot, 3600, 10).await;
    set_times(&r, &later.boot, 3000, 20).await;
    set_times(&r, &b.boot, 2400, 40).await;
    set_times(&r, &c.boot, 48 * 3600, 500).await;
    // `b` and `c` stay running: a poll would start a stopped computer with a waiting message.
    let failing = r.agent("d", true).await;
    let (lv, _) = claim(&r, failing).await;
    status(&r, &lv, "failed", Some("pod_failed")).await;
    let quitting = r.agent("e", true).await;
    let (quit, _) = claim(&r, quitting).await;
    status(&r, &quit, "stopped", None).await;

    let (s, v) = start_times(&r, &admin, &runner).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        (&v["starts"], &v["ready"], &v["failed"], &v["stopped"]),
        (&json!(5), &json!(3), &json!(1), &json!(1)),
        "{v}"
    );
    assert_eq!(
        v["total"],
        json!({"count": 3, "median_secs": 20.0, "p95_secs": 38.0})
    );
    assert_eq!(
        v["first_starts"],
        json!({"count": 2, "median_secs": 25.0, "p95_secs": 38.5})
    );
    assert_eq!(
        v["later_starts"],
        json!({"count": 1, "median_secs": 20.0, "p95_secs": 20.0})
    );
    assert_eq!(
        v["phases"],
        json!([
            {"phase": "claimed", "count": 3, "median_secs": 2.0, "p95_secs": 2.0},
            {"phase": "waiting_supervisor", "count": 3, "median_secs": 3.0, "p95_secs": 3.0},
            {"phase": "booting", "count": 3, "median_secs": 15.0, "p95_secs": 33.0},
        ])
    );

    // Another runner's starts are its own.
    let (s, _, made) =
        r.h.send(
            Method::POST,
            "/v1/admin/runners",
            &[("cookie", &admin), ("origin", ORIGIN)],
            Some(json!({"name": "r2"})),
        )
        .await;
    assert_eq!(s, 201, "{made}");
    let other = made["runner"]["id"].as_str().unwrap().to_owned();
    let b2 = bearer(made["token"].as_str().unwrap());
    let (s, _, reg) =
        r.h.send(
            Method::POST,
            "/v1/runner/register",
            &[("authorization", b2.as_str())],
            Some(
                json!({"version": "0.1", "backend": "fake", "capabilities": caps(),
                        "advertised_host": "runner-b"}),
            ),
        )
        .await;
    assert_eq!(s, 200, "{reg}");
    let elsewhere = r.agent("elsewhere", true).await;
    let conv = r.direct(elsewhere).await;
    r.say(conv, "hello").await;
    let (s, _, work) =
        r.h.send(
            Method::POST,
            "/v1/runner/work",
            &[
                ("authorization", b2.as_str()),
                ("x-aurora-replica", reg["replica_id"].as_str().unwrap()),
            ],
            Some(json!({"wait_secs": 0, "capacity": {"running": 0, "max": 4}})),
        )
        .await;
    assert_eq!(s, 200, "{work}");
    assert_eq!(start_times(&r, &admin, &other).await.1["starts"], 1);
    assert_eq!(start_times(&r, &admin, &runner).await.1["starts"], 5);

    let (s, v) = start_times(&r, &admin, &Uuid::now_v7().to_string()).await;
    assert_eq!(s, 404, "{v}");
    let (s, v) = start_times(&r, &r.cookie, &runner).await;
    assert_eq!(s, 403, "{v}");
}
