#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The idle clock runs from the delivery and the end of a turn, not from when the computer came
//! up. Every state here is made through the real routes, work arms and reports; a test only moves
//! a row's clocks, all by the same amount, to stand for time passing.

use crate::hosted::{Live, Rig, rig};
use chrono::{DateTime, Utc};
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

/// The default `hosted.idle_stop_secs`.
const IDLE: i64 = 1800;
const HOUR: i64 = 3600;

/// `secs` pass for one computer: the clocks the stop, eviction and view read.
async fn pass(r: &Rig, lv: &Live, secs: i64) {
    sqlx::query(
        "UPDATE sandboxes SET created_at = created_at - make_interval(secs => $2),
             last_engaged_at = last_engaged_at - make_interval(secs => $2),
             last_active_at = last_active_at - make_interval(secs => $2),
             running_at = running_at - make_interval(secs => $2)
         WHERE id = $1::uuid",
    )
    .bind(&lv.sb)
    .bind(secs as f64)
    .execute(r.h.pool())
    .await
    .unwrap();
}

async fn engaged(r: &Rig, lv: &Live) -> Option<DateTime<Utc>> {
    sqlx::query_scalar("SELECT last_engaged_at FROM sandboxes WHERE id = $1::uuid")
        .bind(&lv.sb)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

/// Polls until a turn is delivered, applying any home sync on the way (a new schedule or memory
/// changes the computer's home).
async fn deliver_and_start(r: &Rig, lv: &Live) -> Uuid {
    let mut delivered = None;
    for _ in 0..4 {
        let items = r.work().await;
        if let Some(d) = items.iter().find(|i| i["kind"] == "turn.deliver") {
            delivered = Some(d["turn_id"].as_str().unwrap().parse::<Uuid>().unwrap());
            break;
        }
        if let Some(part) = items.iter().rfind(|i| i["kind"] == "home.sync") {
            let synced = json!({"kind": "home.synced", "generation": part["generation"]});
            assert_eq!(r.report(lv, synced).await, "applied");
        }
    }
    let turn = delivered.expect("turn.deliver");
    assert_eq!(
        r.report(lv, json!({"kind": "turn.started", "turn_id": turn}))
            .await,
        "applied"
    );
    turn
}

async fn result(r: &Rig, lv: &Live, turn: Uuid, status: &str) {
    let mut body = json!({"kind": "turn.result", "turn_id": turn, "status": status});
    if status == "failed" {
        body["error_code"] = json!("harness_failed");
    }
    assert_eq!(r.report(lv, body).await, "applied");
}

/// A booted computer whose first turn is running.
async fn working(r: &Rig, handle: &str) -> (Live, Uuid) {
    let lv = r.boot(handle).await;
    let turn = deliver_and_start(r, &lv).await;
    (lv, turn)
}

fn stops(items: &[Value], lv: &Live) -> Option<String> {
    items
        .iter()
        .find(|i| i["kind"] == "sandbox.stop" && i["sandbox_id"] == lv.sb.as_str())
        .map(|i| i["reason"].as_str().unwrap().to_owned())
}

async fn sleeps_in(r: &Rig, agent: Uuid) -> i64 {
    let (s, v) = r
        .user_call(Method::GET, &format!("/v1/agents/{agent}/sandbox"), None)
        .await;
    assert_eq!(s, 200, "{v}");
    v["computer"]["sleeps_in_secs"]
        .as_i64()
        .unwrap_or_else(|| panic!("{v}"))
}

#[tokio::test]
async fn a_long_up_computer_keeps_its_idle_time_after_a_turn_however_it_ends() {
    for status in ["done", "failed", "aborted"] {
        let r = rig().await;
        let (lv, turn) = working(&r, "long-up").await;
        // Up, and in this turn, for two hours: the clock starts at the end.
        pass(&r, &lv, 2 * HOUR).await;
        if status == "aborted" {
            let (s, v) = r
                .user_call(Method::POST, &format!("/v1/turns/{turn}/abort"), None)
                .await;
            assert_eq!(s, 202, "{v}");
        }
        result(&r, &lv, turn, status).await;
        assert_eq!(stops(&r.work().await, &lv), None, "{status}");
        let left = sleeps_in(&r, lv.agent).await;
        assert!((IDLE - 60..=IDLE).contains(&left), "{status}: {left}");
        pass(&r, &lv, IDLE - 60).await;
        assert_eq!(stops(&r.work().await, &lv), None, "{status}");
        pass(&r, &lv, 120).await;
        assert_eq!(
            stops(&r.work().await, &lv).as_deref(),
            Some("idle"),
            "{status}"
        );
    }
}

#[tokio::test]
async fn the_delivery_of_a_turn_starts_the_clock() {
    let r = rig().await;
    let lv = r.boot("delivered").await;
    assert_eq!(engaged(&r, &lv).await, None);
    r.deliver().await;
    assert!(engaged(&r, &lv).await.is_some());
}

#[tokio::test]
async fn a_scheduled_turn_stamps_and_a_watch_turn_does_not_so_the_cap_still_ends_it() {
    let r = rig().await;
    let (lv, turn) = working(&r, "clockwork").await;
    result(&r, &lv, turn, "done").await;

    // A schedule's turn.
    let (s, v) = r
        .user_call(
            Method::POST,
            &format!("/v1/agents/{}/schedules", lv.agent),
            Some(json!({"name": "daily", "prompt": "do it", "cron": "0 9 * * *"})),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    sqlx::query(
        "UPDATE schedules SET next_fire_at = now() - interval '1 minute' WHERE id = $1::uuid",
    )
    .bind(v["id"].as_str().unwrap())
    .execute(r.h.pool())
    .await
    .unwrap();
    pass(&r, &lv, 60).await;
    let before = engaged(&r, &lv).await.unwrap();
    let scheduled = deliver_and_start(&r, &lv).await;
    let delivered = engaged(&r, &lv).await.unwrap();
    assert!(delivered > before);
    result(&r, &lv, scheduled, "done").await;
    assert!(engaged(&r, &lv).await.unwrap() > delivered);

    // A watch's turn: armed from a person's turn, then the watched process wakes the agent.
    r.say(lv.conv, "watch the build").await;
    let turn = deliver_and_start(&r, &lv).await;
    let process = Uuid::now_v7();
    let watch = crate::watches::armed(&r, &lv, turn, process).await;
    result(&r, &lv, turn, "done").await;
    pass(&r, &lv, 2 * HOUR).await;
    let before = engaged(&r, &lv).await.unwrap();
    assert_eq!(
        crate::watches::fire(&r, &lv, watch, "exit 0").await["status"],
        "applied"
    );
    let woken = deliver_and_start(&r, &lv).await;
    assert_eq!(engaged(&r, &lv).await.unwrap(), before, "at delivery");
    result(&r, &lv, woken, "done").await;
    assert_eq!(engaged(&r, &lv).await.unwrap(), before, "at the end");
    // A process that is still busy holds the computer only until the 12 hours from the last
    // engagement are over.
    assert_eq!(
        r.report(
            &lv,
            json!({"kind": "process.state", "processes": [{"process_id": process,
                "state": "running", "name": "ci", "command": "sleep 1000", "busy": true}]}),
        )
        .await,
        "applied"
    );
    assert_eq!(stops(&r.work().await, &lv), None);
    pass(&r, &lv, 11 * HOUR).await;
    assert_eq!(stops(&r.work().await, &lv).as_deref(), Some("cap"));
}

#[tokio::test]
async fn eviction_takes_the_computer_unused_for_longest_not_the_one_up_first() {
    let r = rig().await;
    let (first, turn) = working(&r, "up-first").await;
    result(&r, &first, turn, "done").await;
    let (second, turn) = working(&r, "up-second").await;
    result(&r, &second, turn, "done").await;
    // The one that came up first is used again.
    r.say(first.conv, "once more").await;
    let turn = deliver_and_start(&r, &first).await;
    result(&r, &first, turn, "done").await;
    // Both slots are taken and a third agent waits.
    let third = r.agent("waiting", true).await;
    let conv = r.direct(third).await;
    r.say(conv, "hello").await;
    let (s, v) = r
        .runner(
            Some(r.rep),
            "/v1/runner/work",
            json!({"wait_secs": 0, "capacity": {"running": 2, "max": 2}}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let items = v["items"].as_array().unwrap();
    assert_eq!(stops(items, &second).as_deref(), Some("evict"), "{v}");
    assert_eq!(stops(items, &first), None, "{v}");
}

#[tokio::test]
async fn a_late_end_of_a_turn_of_an_older_boot_leaves_the_new_boot_alone() {
    let r = rig().await;
    let (mut lv, turn) = working(&r, "rebooted").await;
    assert_eq!(
        r.report(
            &lv,
            json!({"kind": "sandbox.status", "state": "stopped", "container_ref": "c"}),
        )
        .await,
        "applied"
    );
    // Wake brings up a new boot while the old turn is still open.
    let (s, v) = r
        .user_call(
            Method::POST,
            &format!("/v1/agents/{}/sandbox/wake", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let start = r
        .work()
        .await
        .into_iter()
        .find(|i| i["kind"] == "sandbox.start")
        .expect("a new boot");
    lv.boot = start["boot_id"].as_str().unwrap().to_owned();
    assert_eq!(
        r.report(
            &lv,
            json!({"kind": "sandbox.status", "state": "running", "container_ref": "c"})
        )
        .await,
        "applied"
    );
    let before = engaged(&r, &lv).await;
    sqlx::query("UPDATE turns SET last_progress_at = now() - interval '1 day' WHERE id = $1")
        .bind(turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    r.work().await;
    assert_eq!(r.turn_status(&turn.to_string()).await.0, "failed");
    assert_eq!(engaged(&r, &lv).await, before);
}

#[tokio::test]
async fn ending_a_turn_takes_the_computer_before_the_conversation_and_the_poll_never_waits() {
    let r = rig().await;
    let (lv, turn) = working(&r, "locked").await;
    let mut holder = r.h.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM sandboxes WHERE id = $1::uuid FOR UPDATE")
        .bind(&lv.sb)
        .execute(&mut *holder)
        .await
        .unwrap();

    // The poll leaves a stalled turn for later rather than wait for the computer's row.
    sqlx::query("UPDATE turns SET last_progress_at = now() - interval '1 day' WHERE id = $1")
        .bind(turn)
        .execute(r.h.pool())
        .await
        .unwrap();
    r.work().await;
    assert_eq!(r.turn_status(&turn.to_string()).await.0, "running");

    // A report waits for the row, holding no conversation meanwhile.
    let report = result(&r, &lv, turn, "done");
    tokio::pin!(report);
    let waited = tokio::time::timeout(std::time::Duration::from_secs(1), &mut report).await;
    assert!(waited.is_err(), "the report waits for the computer's row");
    let mut probe = r.h.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM conversations WHERE id = $1 FOR UPDATE NOWAIT")
        .bind(lv.conv)
        .execute(&mut *probe)
        .await
        .expect("the conversation is free");
    probe.rollback().await.unwrap();
    holder.rollback().await.unwrap();
    report.await;
    assert!(engaged(&r, &lv).await.is_some());
}
