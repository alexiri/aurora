#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! C-1289 (D-608, SEC-217): a person who types to an agent starts its computer, without taking
//! anything from anyone else. Every state here is made through the real routes, work arms and
//! reports; a test only moves a row's clocks, to stand for time passing.

use crate::common::*;
use crate::hosted::{Live, Rig, rig, rig_with};
use base64::Engine as _;
use chrono::{DateTime, Duration, Utc};
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

/// The default `hosted.idle_stop_secs`.
const IDLE: i64 = 1800;

// ------------------------------------------------------------------------------- helpers

async fn warm_as(r: &Rig, cookie: &str, agent: Uuid) -> (u16, Value) {
    r.h.call(
        cookie,
        Method::POST,
        &format!("/v1/agents/{agent}/sandbox/warm"),
        None,
    )
    .await
}

/// The call as the rig's person: always 204 with no body.
async fn warm(r: &Rig, agent: Uuid) {
    let (s, v) = warm_as(r, &r.cookie, agent).await;
    assert_eq!((s, &v), (204, &Value::Null), "{v}");
}

async fn caller(r: &Rig, email: &str, ws_role: &str) -> String {
    let u = r.h.user(email, false).await;
    r.h.member(r.org, u, "member", "active").await;
    r.h.bind_ws(r.ws, u, ws_role).await;
    let (_, sess) = r.h.good_session(u).await;
    cookie(&sess)
}

/// One work poll of a runner that reports `running` of `max` slots taken.
async fn poll(r: &Rig, running: u32, max: u32) -> Vec<Value> {
    let (s, v) = r
        .runner(
            Some(r.rep),
            "/v1/runner/work",
            json!({"wait_secs": 0, "capacity": {"running": running, "max": max}}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    v["items"].as_array().unwrap().clone()
}

fn of_kind<'a>(items: &'a [Value], kind: &str) -> Vec<&'a Value> {
    items.iter().filter(|i| i["kind"] == kind).collect()
}

fn starts(items: &[Value]) -> Vec<&Value> {
    of_kind(items, "sandbox.start")
}

/// A claimed start: its boot and the bootstrap token.
fn started(item: &Value, lv: &Live) -> (Live, String) {
    let doc: Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(item["spec"]["boot_secret"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    (
        Live {
            agent: lv.agent,
            conv: lv.conv,
            sb: item["sandbox_id"].as_str().unwrap().to_owned(),
            boot: item["boot_id"].as_str().unwrap().to_owned(),
        },
        doc["bootstrap_token"].as_str().unwrap().to_owned(),
    )
}

async fn status(r: &Rig, lv: &Live, state: &str, reason: Option<&str>) -> String {
    let mut body = json!({"kind": "sandbox.status", "state": state, "container_ref": "c"});
    if let Some(reason) = reason {
        body["reason_code"] = json!(reason);
    }
    r.report(lv, body).await
}

/// `running`, supervisor connected, harness ready and home synced: the computer is on.
async fn bring_up(r: &Rig, lv: &Live, token: &str) {
    assert_eq!(status(r, lv, "running", None).await, "applied");
    let (s, v) = r
        .runner(
            Some(r.rep),
            "/v1/runner/channel/claim",
            json!({"bootstrap_token": token}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = r
        .runner(
            Some(r.rep),
            "/v1/runner/channel/hold",
            json!({"sandbox_id": lv.sb, "boot_id": lv.boot}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    r.report(
        lv,
        json!({"kind": "supervisor.ready", "version": "0.1",
            "harness": {"id": "fake", "capabilities": ["steer", "resume"]}}),
    )
    .await;
    let items = r.work().await;
    let last = of_kind(&items, "home.sync")
        .last()
        .map(|p| p["generation"].as_u64().unwrap())
        .expect("home sync");
    assert_eq!(
        r.report(lv, json!({"kind": "home.synced", "generation": last}))
            .await,
        "applied"
    );
}

/// Runs the delivered turn to its end.
async fn finish_turn(r: &Rig, lv: &Live, deliver: &Value) {
    let turn = deliver["turn_id"].as_str().unwrap();
    assert_eq!(
        r.report(lv, json!({"kind": "turn.started", "turn_id": turn}))
            .await,
        "applied"
    );
    assert_eq!(
        r.report(
            lv,
            json!({"kind": "turn.result", "turn_id": turn, "status": "done"})
        )
        .await,
        "applied"
    );
}

async fn sleep(r: &Rig, agent: Uuid) {
    let (s, v) =
        r.h.call(
            &r.cookie,
            Method::POST,
            &format!("/v1/agents/{agent}/sandbox/sleep"),
            None,
        )
        .await;
    assert_eq!(s, 202, "{v}");
}

/// Polls until the stop of this computer is handed out, and reports it done.
async fn stop(r: &Rig, lv: &Live, reason: &str) {
    let items = r.work().await;
    let item = items
        .iter()
        .find(|i| i["kind"] == "sandbox.stop" && i["sandbox_id"] == lv.sb.as_str())
        .unwrap_or_else(|| panic!("no stop in {items:?}"));
    assert_eq!(item["reason"], reason, "{item}");
    assert_eq!(status(r, lv, "stopped", None).await, "applied");
}

/// A computer that ran one turn and was put to sleep.
async fn asleep(r: &Rig, handle: &str) -> Live {
    let lv = r.boot(handle).await;
    let d = r.deliver().await;
    finish_turn(r, &lv, &d).await;
    sleep(r, lv.agent).await;
    stop(r, &lv, "idle").await;
    lv
}

/// Warms a sleeping computer, claims the start and reports it on.
async fn warmed(r: &Rig, lv: &Live) -> Live {
    warm(r, lv.agent).await;
    let items = r.work().await;
    let (new, token) = started(starts(&items).first().expect("a warm start"), lv);
    bring_up(r, &new, &token).await;
    new
}

/// `secs` pass for this computer: every clock on its row moves back.
async fn pass(r: &Rig, lv: &Live, secs: i64) {
    sqlx::query(
        "UPDATE sandboxes SET
             warm_wake_at = warm_wake_at - make_interval(secs => $2),
             running_at = running_at - make_interval(secs => $2),
             start_attempt_at = start_attempt_at - make_interval(secs => $2),
             last_active_at = last_active_at - make_interval(secs => $2),
             last_engaged_at = last_engaged_at - make_interval(secs => $2),
             terminal_wake_at = terminal_wake_at - make_interval(secs => $2),
             terminal_active_until = terminal_active_until - make_interval(secs => $2),
             ssh_active_until = ssh_active_until - make_interval(secs => $2),
             files_active_until = files_active_until - make_interval(secs => $2),
             lifecycle_lease_until = lifecycle_lease_until - make_interval(secs => $2),
             created_at = created_at - make_interval(secs => $2)
         WHERE id = $1::uuid",
    )
    .bind(&lv.sb)
    .bind(secs as f64)
    .execute(r.h.pool())
    .await
    .unwrap();
}

#[derive(sqlx::FromRow)]
struct Row {
    state: String,
    warm_wake_at: Option<DateTime<Utc>>,
    warm_boot: bool,
    start_failures: i32,
}

async fn row(r: &Rig, agent: Uuid) -> Row {
    sqlx::query_as(
        "SELECT state, warm_wake_at, warm_boot, start_failures FROM sandboxes WHERE agent_id = $1",
    )
    .bind(agent)
    .fetch_one(r.h.pool())
    .await
    .unwrap()
}

/// `(warm, warm_unused, outcome)` of one boot's start.
async fn start_row(r: &Rig, boot: &str) -> (bool, bool, Option<String>) {
    sqlx::query_as("SELECT warm, warm_unused, outcome FROM sandbox_starts WHERE boot_id = $1::uuid")
        .bind(boot)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

async fn view(r: &Rig, agent: Uuid) -> Value {
    let (s, v) =
        r.h.get(
            &format!("/v1/agents/{agent}/sandbox"),
            &[("cookie", &r.cookie)],
        )
        .await;
    assert_eq!(s, 200, "{v}");
    v
}

fn has_warm(view: &Value) -> bool {
    view["keep_awake_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x == "warm")
}

/// Nothing came of the call: no stamp and no start.
async fn nothing_happened(r: &Rig, agent: Uuid) {
    assert_eq!(row(r, agent).await.warm_wake_at, None);
    let items = r.work().await;
    assert!(starts(&items).is_empty(), "{items:?}");
}

async fn freeze(r: &Rig, owner: &str, agent: Uuid) {
    let (s, v) =
        r.h.call(
            owner,
            Method::POST,
            &format!("/v1/agents/{agent}/freeze"),
            Some(json!({"reason": "look"})),
        )
        .await;
    assert!(s < 300, "{s} {v}");
}

// ------------------------------------------------------------------------------- the start

#[tokio::test]
async fn typing_starts_a_sleeping_computer_and_a_message_runs_on_that_boot() {
    let r = rig().await;
    let lv = asleep(&r, "warm-used").await;
    warm(&r, lv.agent).await;
    let items = r.work().await;
    assert_eq!(starts(&items).len(), 1, "{items:?}");
    let (new, token) = started(starts(&items)[0], &lv);
    assert!(row(&r, lv.agent).await.warm_boot);
    assert!(start_row(&r, &new.boot).await.0);

    // Sent while it starts: no second start, the same boot.
    r.say(lv.conv, "go").await;
    assert!(starts(&r.work().await).is_empty());
    bring_up(&r, &new, &token).await;
    let d = r.deliver().await;
    assert_eq!(d["sandbox_id"], new.sb.as_str(), "{d}");
    assert_eq!(d["boot_id"], new.boot.as_str(), "{d}");
    finish_turn(&r, &new, &d).await;

    // It was used: the ordinary idle rules, long after the warm-up's grace and cap.
    pass(&r, &new, 700).await;
    let items = r.work().await;
    assert!(of_kind(&items, "sandbox.stop").is_empty(), "{items:?}");
    assert!(!has_warm(&view(&r, lv.agent).await));
    pass(&r, &new, IDLE).await;
    stop(&r, &new, "idle").await;
    assert_eq!(
        start_row(&r, &new.boot).await,
        (true, false, Some("ready".into()))
    );
}

#[tokio::test]
async fn an_unused_warm_boot_stops_at_the_grace_not_at_the_idle_timeout() {
    let r = rig().await;
    let lv = asleep(&r, "warm-grace").await;
    let new = warmed(&r, &lv).await;
    let v = view(&r, lv.agent).await;
    assert!(has_warm(&v), "{v}");
    let left = v["computer"]["sleeps_in_secs"].as_u64().unwrap();
    assert!((100..=120).contains(&left), "{v}");
    assert_eq!(v["computer"]["working"], false, "{v}");

    pass(&r, &new, 90).await;
    assert!(of_kind(&r.work().await, "sandbox.stop").is_empty());
    pass(&r, &new, 40).await;
    stop(&r, &new, "idle").await;
    assert_eq!(
        start_row(&r, &new.boot).await,
        (true, true, Some("ready".into()))
    );
    assert!(starts(&r.work().await).is_empty());
}

#[tokio::test]
async fn an_unused_warm_boot_stays_while_typing_goes_on_and_stops_at_the_cap() {
    let r = rig().await;
    let lv = asleep(&r, "warm-cap").await;
    let new = warmed(&r, &lv).await;
    for minute in 1..10 {
        pass(&r, &new, 60).await;
        warm(&r, lv.agent).await;
        let items = r.work().await;
        assert!(
            of_kind(&items, "sandbox.stop").is_empty(),
            "minute {minute}: {items:?}"
        );
    }
    let v = view(&r, lv.agent).await;
    assert!(
        v["computer"]["sleeps_in_secs"].as_u64().unwrap() <= 60,
        "{v}"
    );
    pass(&r, &new, 61).await;
    warm(&r, lv.agent).await;
    stop(&r, &new, "idle").await;
    assert!(start_row(&r, &new.boot).await.1);
}

#[tokio::test]
async fn a_computer_in_use_that_nears_its_idle_stop_stays_while_someone_types() {
    let r = rig_with(|c| c.hosted.idle_stop_secs = 600).await;
    let lv = r.boot("warm-near").await;
    let d = r.deliver().await;
    finish_turn(&r, &lv, &d).await;
    // Far from its idle stop: the call writes nothing.
    warm(&r, lv.agent).await;
    assert_eq!(row(&r, lv.agent).await.warm_wake_at, None);

    pass(&r, &lv, 570).await;
    warm(&r, lv.agent).await;
    assert!(row(&r, lv.agent).await.warm_wake_at.is_some());
    pass(&r, &lv, 60).await;
    assert!(of_kind(&r.work().await, "sandbox.stop").is_empty());
    assert!(has_warm(&view(&r, lv.agent).await));
    // Nobody types any more.
    pass(&r, &lv, 70).await;
    stop(&r, &lv, "idle").await;
    assert!(!start_row(&r, &lv.boot).await.1);
}

#[tokio::test]
async fn typing_holds_a_used_computer_no_longer_than_the_cap_past_its_idle_stop() {
    let r = rig_with(|c| c.hosted.idle_stop_secs = 600).await;
    let lv = r.boot("warm-long").await;
    let d = r.deliver().await;
    finish_turn(&r, &lv, &d).await;
    pass(&r, &lv, 570).await;
    for _ in 0..10 {
        warm(&r, lv.agent).await;
        assert!(of_kind(&r.work().await, "sandbox.stop").is_empty());
        pass(&r, &lv, 60).await;
    }
    // 1170 s quiet; the next minute is past 600 + 600.
    warm(&r, lv.agent).await;
    pass(&r, &lv, 40).await;
    stop(&r, &lv, "idle").await;
}

#[tokio::test]
async fn a_session_makes_a_warm_boot_an_ordinary_computer() {
    // SSH on, or its stamp is ignored; the terminal on, or Files is refused.
    let r = rig_with(|c| {
        c.terminal.enabled = true;
        c.ssh.enabled = true;
        c.ssh.public_host = "ssh.example.org".into();
        c.ssh_ca_key = Some(aurora_config::Redacted::new(format!(
            "ed25519:{}",
            base64::engine::general_purpose::STANDARD.encode([0x5a; 32])
        )));
    })
    .await;
    // A terminal, an SSH channel and a Files request, each on its own computer.
    for session in ["terminal", "ssh", "files"] {
        let lv = asleep(&r, &format!("warm-{session}")).await;
        let new = warmed(&r, &lv).await;
        if session == "files" {
            // The stamp precedes the proxying, which has no computer to reach here.
            r.user_call(
                Method::GET,
                &format!("/v1/agents/{}/files", new.agent),
                None,
            )
            .await;
        } else {
            let (s, v) = r
                .runner(
                    Some(r.rep),
                    "/v1/runner/terminal/keep-awake",
                    json!({ "sandbox_id": new.sb, "kind": session }),
                )
                .await;
            assert_eq!(s, 200, "{v}");
        }
        // The session ends; the computer keeps the ordinary idle time.
        pass(&r, &new, 700).await;
        let items = r.work().await;
        assert!(
            of_kind(&items, "sandbox.stop").is_empty(),
            "{session} {}: {items:?}",
            new.sb
        );
    }
}

#[tokio::test]
async fn a_warm_boot_that_ran_a_turn_stays_used_after_its_conversation_is_deleted() {
    let r = rig().await;
    let lv = asleep(&r, "warm-deleted").await;
    let new = warmed(&r, &lv).await;
    r.say(new.conv, "go").await;
    let d = r.deliver().await;
    finish_turn(&r, &new, &d).await;
    assert_eq!(
        r.report(
            &new,
            json!({"kind": "process.state", "processes": [{"process_id": Uuid::now_v7(),
                "state": "running", "name": "dev", "command": "sleep 1000", "busy": true}]}),
        )
        .await,
        "applied"
    );
    let (s, v) = r
        .user_call(
            Method::DELETE,
            &format!("/v1/conversations/{}", new.conv),
            None,
        )
        .await;
    assert_eq!(s, 204, "{v}");
    pass(&r, &new, 130).await;
    let items = r.work().await;
    assert!(of_kind(&items, "sandbox.stop").is_empty(), "{items:?}");
}

#[tokio::test]
async fn wake_during_a_warm_start_gives_the_ordinary_idle_time() {
    let r = rig().await;
    let lv = asleep(&r, "warm-wake").await;
    warm(&r, lv.agent).await;
    let items = r.work().await;
    let (new, token) = started(starts(&items)[0], &lv);
    let (s, v) =
        r.h.call(
            &r.cookie,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/wake", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert!(!row(&r, lv.agent).await.warm_boot);
    bring_up(&r, &new, &token).await;
    pass(&r, &new, 700).await;
    let items = r.work().await;
    assert!(of_kind(&items, "sandbox.stop").is_empty(), "{items:?}");
}

#[tokio::test]
async fn two_people_typing_make_one_start() {
    let r = rig().await;
    let other = caller(&r, "second@x.io", "member").await;
    let lv = asleep(&r, "warm-two").await;
    let (a, b) = tokio::join!(
        warm_as(&r, &r.cookie, lv.agent),
        warm_as(&r, &other, lv.agent)
    );
    assert_eq!((a.0, b.0), (204, 204));
    let items = r.work().await;
    assert_eq!(starts(&items).len(), 1, "{items:?}");
}

#[tokio::test]
async fn an_agent_gets_six_warm_starts_an_hour_and_messages_are_not_counted() {
    let r = rig().await;
    let lv = asleep(&r, "warm-budget").await;
    // Typing that no runner claimed in time costs nothing.
    for _ in 0..8 {
        warm(&r, lv.agent).await;
        pass(&r, &lv, 61).await;
    }
    for unit in 1..=6 {
        let new = warmed(&r, &lv).await;
        assert!(start_row(&r, &new.boot).await.0, "start {unit}");
        pass(&r, &new, 130).await;
        stop(&r, &new, "idle").await;
    }
    warm(&r, lv.agent).await;
    assert!(starts(&r.work().await).is_empty(), "a seventh warm start");
    r.say(lv.conv, "go").await;
    assert_eq!(starts(&r.work().await).len(), 1);
}

// ------------------------------------------------------------------------------- capacity

#[tokio::test]
async fn a_warm_up_never_takes_the_last_free_slot_and_evicts_nothing() {
    let r = rig().await;
    let lv = asleep(&r, "warm-slots").await;
    warm(&r, lv.agent).await;
    for (running, max) in [(4, 4), (3, 4), (0, 1)] {
        let items = poll(&r, running, max).await;
        assert!(starts(&items).is_empty(), "{running}/{max}: {items:?}");
        assert!(
            of_kind(&items, "sandbox.stop").is_empty(),
            "{running}/{max}: {items:?}"
        );
    }
    let items = poll(&r, 2, 4).await;
    assert_eq!(starts(&items).len(), 1, "{items:?}");
}

#[tokio::test]
async fn a_real_start_in_the_same_poll_goes_first() {
    let r = rig().await;
    let lv = asleep(&r, "warm-after").await;
    let real = asleep(&r, "real-first").await;
    // Made now: the helper's own polls would claim a warm-up that is already waiting.
    let real2 = asleep(&r, "real-second").await;
    // Two free slots: the real start takes one, the other is the last.
    warm(&r, lv.agent).await;
    r.say(real.conv, "now").await;
    let items = poll(&r, 2, 4).await;
    assert_eq!(starts(&items).len(), 1, "{items:?}");
    assert_eq!(starts(&items)[0]["sandbox_id"], real.sb.as_str());
    assert!(!row(&r, real.agent).await.warm_boot);
    // Three: both, the real one first.
    warm(&r, lv.agent).await;
    r.say(real2.conv, "now").await;
    let items = poll(&r, 1, 4).await;
    let got: Vec<&str> = starts(&items)
        .iter()
        .map(|i| i["sandbox_id"].as_str().unwrap())
        .collect();
    assert_eq!(got, [real2.sb.as_str(), lv.sb.as_str()], "{items:?}");
}

#[tokio::test]
async fn an_unused_warm_boot_is_evicted_before_an_idle_used_one() {
    let r = rig().await;
    let used = r.boot("evict-used").await;
    let d = r.deliver().await;
    finish_turn(&r, &used, &d).await;
    pass(&r, &used, 300).await;
    let sleeper = asleep(&r, "evict-warm").await;
    let warm_boot = warmed(&r, &sleeper).await;
    let real = asleep(&r, "evict-real").await;
    r.say(real.conv, "now").await;
    let items = poll(&r, 2, 2).await;
    let stops = of_kind(&items, "sandbox.stop");
    assert_eq!(stops.len(), 1, "{items:?}");
    assert_eq!(stops[0]["sandbox_id"], warm_boot.sb.as_str(), "{items:?}");
    assert_eq!(stops[0]["reason"], "evict");
    assert!(start_row(&r, &warm_boot.boot).await.1);
}

/// Warms a sleeping computer, claims the start and reports it held for capacity.
async fn held_warm_up(r: &Rig, lv: &Live) -> (Live, String) {
    warm(r, lv.agent).await;
    let items = r.work().await;
    let (new, token) = started(starts(&items).first().expect("a warm start"), lv);
    assert_eq!(status(r, &new, "held", None).await, "applied");
    (new, token)
}

async fn start_failure_rows(r: &Rig, agent: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM sandbox_start_failures WHERE agent_id = $1")
        .bind(agent)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

async fn queued_turns(r: &Rig, agent: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM turns WHERE agent_id = $1 AND status = 'queued'")
        .bind(agent)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

/// No room is no failure: the computer is asleep again, nothing is counted.
async fn ended_without_a_failure(r: &Rig, lv: &Live) {
    let state = row(r, lv.agent).await;
    assert_eq!((state.state.as_str(), state.start_failures), ("stopped", 0));
    assert_eq!(start_failure_rows(r, lv.agent).await, 0);
}

#[tokio::test]
async fn a_held_warm_up_is_kept_and_a_message_runs_on_it() {
    let r = rig().await;
    let lv = asleep(&r, "warm-held-kept").await;
    let (new, token) = held_warm_up(&r, &lv).await;
    let items = r.work().await;
    assert!(of_kind(&items, "sandbox.stop").is_empty(), "{items:?}");
    r.say(lv.conv, "go").await;
    let items = r.work().await;
    assert!(starts(&items).is_empty(), "a second start: {items:?}");
    bring_up(&r, &new, &token).await;
    let d = r.deliver().await;
    finish_turn(&r, &new, &d).await;
}

#[tokio::test]
async fn a_warm_up_that_found_no_room_ends_without_a_failure() {
    // The runner's capacity wait expiring, and its start bound while it still waits.
    for (i, code) in ["at_capacity", "sandbox_start_failed"]
        .into_iter()
        .enumerate()
    {
        let r = rig().await;
        let lv = asleep(&r, &format!("warm-noroom-{i}")).await;
        let (new, _) = held_warm_up(&r, &lv).await;
        assert_eq!(status(&r, &new, "failed", Some(code)).await, "applied");
        ended_without_a_failure(&r, &lv).await;
        assert_eq!(
            start_row(&r, &new.boot).await,
            (true, true, Some("stopped".into())),
            "{code}"
        );
        // Not tried again by itself.
        assert!(starts(&r.work().await).is_empty(), "{code}");
    }
}

#[tokio::test]
async fn a_message_waiting_when_a_warm_up_finds_no_room_gets_a_real_start() {
    let r = rig().await;
    let lv = asleep(&r, "warm-noroom-turn").await;
    let (new, _) = held_warm_up(&r, &lv).await;
    r.say(lv.conv, "go").await;
    assert_eq!(
        status(&r, &new, "failed", Some("at_capacity")).await,
        "applied"
    );
    ended_without_a_failure(&r, &lv).await;
    assert_eq!(queued_turns(&r, lv.agent).await, 1);
    assert!(!start_row(&r, &new.boot).await.1, "somebody wanted it");
    let items = r.work().await;
    assert_eq!(starts(&items).len(), 1, "{items:?}");
    assert!(!row(&r, lv.agent).await.warm_boot);
    let (next, token) = started(starts(&items)[0], &lv);
    bring_up(&r, &next, &token).await;
    let d = r.deliver().await;
    finish_turn(&r, &next, &d).await;
}

#[tokio::test]
async fn the_readiness_sweep_ends_a_held_warm_up_without_a_failure() {
    let r = rig().await;
    let lv = asleep(&r, "warm-sweep").await;
    let (new, _) = held_warm_up(&r, &lv).await;
    pass(&r, &new, 301).await;
    r.say(lv.conv, "go").await;
    aurora_api::domains::hosted::readiness::sweep_once(&r.h.state)
        .await
        .unwrap();
    assert_eq!(queued_turns(&r, lv.agent).await, 1);
    assert_eq!(start_failure_rows(&r, lv.agent).await, 0);
    assert_eq!(row(&r, lv.agent).await.start_failures, 0);
    stop(&r, &new, "idle").await;
    ended_without_a_failure(&r, &lv).await;
    assert_eq!(starts(&r.work().await).len(), 1);
}

#[tokio::test]
async fn any_other_end_of_a_warm_up_is_an_ordinary_failure() {
    let r = rig().await;
    let lv = asleep(&r, "warm-slow").await;
    warm(&r, lv.agent).await;
    let items = r.work().await;
    let (new, _) = started(starts(&items)[0], &lv);
    // The start bound while it was doing something else than waiting for room.
    assert_eq!(
        status(&r, &new, "failed", Some("sandbox_start_failed")).await,
        "applied"
    );
    let state = row(&r, lv.agent).await;
    assert_eq!((state.state.as_str(), state.start_failures), ("failed", 1));
    assert_eq!(start_failure_rows(&r, lv.agent).await, 1);
}

// ------------------------------------------------------------------------------- giving way

/// Four slots: one turn at work, two idle computers in use and an unused warm-up.
async fn full_runner(r: &Rig) -> (Live, Live) {
    let sleeper = asleep(r, "full-warm").await;
    let real = asleep(r, "full-real").await;
    r.boot("full-busy").await;
    r.deliver().await;
    let used = r.boot("full-used").await;
    let d = r.deliver().await;
    finish_turn(r, &used, &d).await;
    let warm_boot = warmed(r, &sleeper).await;
    let used = r.boot("full-used-2").await;
    let d = r.deliver().await;
    finish_turn(r, &used, &d).await;
    (warm_boot, real)
}

#[tokio::test]
async fn an_unused_warm_up_gives_way_to_a_message_whatever_the_ceiling() {
    let r = rig().await;
    let (warm_boot, real) = full_runner(&r).await;
    r.say(real.conv, "now").await;
    let items = poll(&r, 4, 4).await;
    let stops = of_kind(&items, "sandbox.stop");
    assert_eq!(stops.len(), 1, "{items:?}");
    assert_eq!(stops[0]["sandbox_id"], warm_boot.sb.as_str(), "{items:?}");
    assert_eq!(stops[0]["reason"], "evict");
    assert!(start_row(&r, &warm_boot.boot).await.1);
}

#[tokio::test]
async fn a_warm_up_still_starting_gives_way_too_and_its_capacity_failure_counts_nothing() {
    let r = rig().await;
    let sleeper = asleep(&r, "starting-warm").await;
    let real = asleep(&r, "starting-real").await;
    r.boot("starting-busy").await;
    r.deliver().await;
    warm(&r, sleeper.agent).await;
    let items = r.work().await;
    let (new, _) = started(starts(&items)[0], &sleeper);
    r.say(real.conv, "now").await;
    let items = poll(&r, 2, 2).await;
    let stops = of_kind(&items, "sandbox.stop");
    assert_eq!(stops.len(), 1, "{items:?}");
    assert_eq!(stops[0]["boot_id"], new.boot.as_str(), "{items:?}");
    assert_eq!(stops[0]["reason"], "evict");
    // A runner that cannot cancel the start reports its own end of it behind the stop.
    assert_eq!(status(&r, &new, "running", None).await, "fenced");
    assert_eq!(
        status(&r, &new, "failed", Some("at_capacity")).await,
        "applied"
    );
    ended_without_a_failure(&r, &sleeper).await;
}

#[tokio::test]
async fn a_real_start_held_for_room_evicts_one_warm_up_at_a_time() {
    let r = rig().await;
    let first = asleep(&r, "room-warm-1").await;
    let second = asleep(&r, "room-warm-2").await;
    let third = asleep(&r, "room-warm-3").await;
    let real = asleep(&r, "room-real").await;
    let first = warmed(&r, &first).await;
    let second = warmed(&r, &second).await;
    r.say(real.conv, "now").await;
    let items = poll(&r, 0, 8).await;
    assert!(of_kind(&items, "sandbox.stop").is_empty(), "{items:?}");
    let (held, _) = started(starts(&items)[0], &real);
    // Starting, but not for lack of room: nothing gives way.
    assert!(of_kind(&poll(&r, 0, 8).await, "sandbox.stop").is_empty());
    assert_eq!(status(&r, &held, "held", None).await, "applied");
    // A warm-up is not started into a cluster a message is waiting for.
    warm(&r, third.agent).await;
    let items = poll(&r, 0, 8).await;
    assert!(starts(&items).is_empty(), "{items:?}");
    let stops = of_kind(&items, "sandbox.stop");
    assert_eq!(stops.len(), 1, "{items:?}");
    let gone = stops[0]["sandbox_id"].as_str().unwrap().to_owned();
    assert!(gone == first.sb || gone == second.sb, "{gone}");
    // One is on its way out: the other stays.
    assert!(of_kind(&poll(&r, 0, 8).await, "sandbox.stop").is_empty());
}

/// Registers (again) a replica of the rig's runner, with `ceiling` as its held-awake ceiling.
async fn replica(r: &Rig, host: &str, ceiling: Option<u32>) -> Uuid {
    let mut capabilities = crate::hosted::caps();
    if let Some(ceiling) = ceiling {
        capabilities["held_awake_ceiling"] = json!(ceiling);
    }
    let (s, v) = r
        .runner(
            None,
            "/v1/runner/register",
            json!({"version": "0.1", "backend": "fake", "capabilities": capabilities,
                "advertised_host": host}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    v["replica_id"].as_str().unwrap().parse().unwrap()
}

#[tokio::test]
async fn a_warm_up_gives_way_to_a_start_only_another_replica_may_claim() {
    let mut r = rig().await;
    let first = r.rep;
    let second = replica(&r, "runner-b", None).await;
    r.rep = second;
    let real = asleep(&r, "replica-real").await;
    r.rep = first;
    let sleeper = asleep(&r, "replica-warm").await;
    let warm_boot = warmed(&r, &sleeper).await;
    r.say(real.conv, "now").await;
    // The runner is full: the replica that owns the warm-up gives it up.
    let items = poll(&r, 1, 1).await;
    let stops = of_kind(&items, "sandbox.stop");
    assert_eq!(stops.len(), 1, "{items:?}");
    assert_eq!(stops[0]["sandbox_id"], warm_boot.sb.as_str(), "{items:?}");
}

#[tokio::test]
async fn a_low_ceiling_takes_the_unused_warm_up_still_starting_before_a_used_computer() {
    let mut r = rig().await;
    r.rep = replica(&r, "runner-a", Some(1)).await;
    let sleeper = asleep(&r, "ceiling-warm").await;
    let real = asleep(&r, "ceiling-real").await;
    for handle in ["ceiling-used-1", "ceiling-used-2"] {
        let used = r.boot(handle).await;
        let d = r.deliver().await;
        finish_turn(&r, &used, &d).await;
    }
    warm(&r, sleeper.agent).await;
    let items = r.work().await;
    let (warming, _) = started(starts(&items)[0], &sleeper);
    r.say(real.conv, "now").await;
    let items = poll(&r, 3, 4).await;
    let stops = of_kind(&items, "sandbox.stop");
    assert_eq!(stops.len(), 1, "{items:?}");
    assert_eq!(stops[0]["boot_id"], warming.boot.as_str(), "{items:?}");
}

#[tokio::test]
async fn dispatch_does_not_wait_for_a_sandbox_row_someone_else_holds() {
    let r = rig().await;
    let lv = r.boot("row-held").await;
    let d = r.deliver().await;
    finish_turn(&r, &lv, &d).await;
    r.say(lv.conv, "again").await;
    // As a restart or a status report does: the row first, the conversation after it.
    let mut other = r.h.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM sandboxes WHERE agent_id = $1 FOR NO KEY UPDATE")
        .bind(lv.agent)
        .execute(&mut *other)
        .await
        .unwrap();
    // A long poll comes back at once, neither blocked by the row nor waiting for other news.
    let long_poll = r.runner(
        Some(r.rep),
        "/v1/runner/work",
        json!({"wait_secs": 20, "capacity": {"running": 1, "max": 4}}),
    );
    let (s, v) = tokio::time::timeout(std::time::Duration::from_secs(10), long_poll)
        .await
        .expect("the poll waited");
    assert_eq!(s, 200, "{v}");
    let items = v["items"].as_array().unwrap();
    assert!(of_kind(items, "turn.deliver").is_empty(), "{items:?}");
    other.rollback().await.unwrap();
    r.deliver().await;
}

#[tokio::test]
async fn nothing_is_evicted_while_a_slot_is_free() {
    let r = rig().await;
    let sleeper = asleep(&r, "free-warm").await;
    let real = asleep(&r, "free-real").await;
    warmed(&r, &sleeper).await;
    r.say(real.conv, "now").await;
    let items = poll(&r, 1, 4).await;
    assert_eq!(starts(&items).len(), 1, "{items:?}");
    assert!(of_kind(&items, "sandbox.stop").is_empty(), "{items:?}");
}

// ------------------------------------------------------------------------------- refusals

#[tokio::test]
async fn nothing_happens_when_the_setting_is_off() {
    let r = rig_with(|c| c.hosted.warm_on_intent = false).await;
    let lv = asleep(&r, "warm-off").await;
    warm(&r, lv.agent).await;
    nothing_happened(&r, lv.agent).await;
}

#[tokio::test]
async fn nothing_happens_for_a_frozen_or_self_hosted_agent_or_one_without_a_computer() {
    let r = rig().await;
    let owner = caller(&r, "owner@x.io", "owner").await;
    let lv = asleep(&r, "warm-frozen").await;
    freeze(&r, &owner, lv.agent).await;
    warm(&r, lv.agent).await;
    nothing_happened(&r, lv.agent).await;

    let byo = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO agents (id, org_id, workspace_id, handle, name, kind, harness) \
         VALUES ($1,$2,$3,$1::text,$1::text,'byo','claude_code')",
    )
    .bind(byo)
    .bind(r.org)
    .bind(r.ws)
    .execute(r.h.pool())
    .await
    .unwrap();
    warm(&r, byo).await;
    let none = r.agent("warm-no-row", false).await;
    warm(&r, none).await;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM sandboxes WHERE agent_id = ANY($1)")
        .bind(vec![byo, none])
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn a_failed_computer_is_not_tried_again_by_typing() {
    let r = rig().await;
    let lv = asleep(&r, "warm-failed").await;
    warm(&r, lv.agent).await;
    let items = r.work().await;
    let (new, _) = started(starts(&items)[0], &lv);
    assert_eq!(
        status(&r, &new, "failed", Some("image_pull")).await,
        "applied"
    );
    pass(&r, &new, 3600).await;
    warm(&r, lv.agent).await;
    let state = row(&r, lv.agent).await;
    assert_eq!((state.state.as_str(), state.start_failures), ("failed", 1));
    assert!(starts(&r.work().await).is_empty());

    // A message retries it; while its failure count stands, typing does nothing even asleep.
    let sent = r.say(lv.conv, "again").await;
    let items = r.work().await;
    let (retry, _) = started(starts(&items)[0], &lv);
    assert_eq!(status(&r, &retry, "running", None).await, "applied");
    let turn: Uuid =
        sqlx::query_scalar("SELECT id FROM turns WHERE agent_id = $1 AND status = 'queued'")
            .bind(lv.agent)
            .fetch_one(r.h.pool())
            .await
            .unwrap_or_else(|e| panic!("{e}: {sent}"));
    let (s, v) = r
        .user_call(Method::POST, &format!("/v1/turns/{turn}/abort"), None)
        .await;
    assert!(s < 300, "{s} {v}");
    sleep(&r, lv.agent).await;
    stop(&r, &retry, "idle").await;
    let state = row(&r, lv.agent).await;
    assert_eq!((state.state.as_str(), state.start_failures), ("stopped", 1));
    let stamp = state.warm_wake_at;
    pass(&r, &retry, 3600).await;
    let before = row(&r, lv.agent).await.warm_wake_at;
    warm(&r, lv.agent).await;
    assert_eq!(row(&r, lv.agent).await.warm_wake_at, before, "{stamp:?}");
    assert!(starts(&r.work().await).is_empty());
}

#[tokio::test]
async fn nothing_happens_while_the_files_have_a_removal_order() {
    let r = rig().await;
    let owner = caller(&r, "owner@x.io", "owner").await;
    // Asked for by a person.
    let lv = asleep(&r, "warm-requested").await;
    let (s, v) =
        r.h.call(
            &owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "warm-requested"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    warm(&r, lv.agent).await;
    assert_eq!(row(&r, lv.agent).await.warm_wake_at, None);
    // And claimed by the runner.
    let items = r.work().await;
    assert_eq!(of_kind(&items, "home.delete").len(), 1, "{items:?}");
    assert!(starts(&items).is_empty(), "{items:?}");
    warm(&r, lv.agent).await;
    nothing_happened(&r, lv.agent).await;
}

#[tokio::test]
async fn a_warm_up_leaves_an_idle_removal_order_alone_and_a_message_cancels_it() {
    let r = rig().await;
    let lv = asleep(&r, "warm-idle-order").await;
    for days in [23, 29, 31] {
        aurora_api::jobs::sweep_home_retention(
            r.h.pool(),
            None,
            30,
            Utc::now() + Duration::days(days),
        )
        .await
        .unwrap();
    }
    let order = || async {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT home_delete_reason FROM sandboxes WHERE agent_id = $1",
        )
        .bind(lv.agent)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
    };
    assert_eq!(order().await.as_deref(), Some("idle"));
    warm(&r, lv.agent).await;
    assert_eq!(row(&r, lv.agent).await.warm_wake_at, None);
    assert_eq!(order().await.as_deref(), Some("idle"));
    r.say(lv.conv, "go").await;
    let items = r.work().await;
    assert_eq!(starts(&items).len(), 1, "{items:?}");
    assert_eq!(order().await, None);
}

#[tokio::test]
async fn a_removal_ordered_after_the_typing_wins() {
    let r = rig().await;
    let owner = caller(&r, "owner@x.io", "owner").await;
    let lv = asleep(&r, "warm-then-delete").await;
    warm(&r, lv.agent).await;
    let (s, v) =
        r.h.call(
            &owner,
            Method::POST,
            &format!("/v1/agents/{}/sandbox/delete-files", lv.agent),
            Some(json!({"confirm": "warm-then-delete"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let items = r.work().await;
    assert!(starts(&items).is_empty(), "{items:?}");
    assert_eq!(of_kind(&items, "home.delete").len(), 1, "{items:?}");
}

#[tokio::test]
async fn a_person_over_their_rate_gets_the_same_answer_and_nothing_else() {
    let r = rig().await;
    let first = asleep(&r, "warm-rate-a").await;
    let second = asleep(&r, "warm-rate-b").await;
    for _ in 0..20 {
        warm(&r, first.agent).await;
    }
    warm(&r, second.agent).await;
    assert_eq!(row(&r, second.agent).await.warm_wake_at, None);
    // Another person is not held back.
    let other = caller(&r, "second@x.io", "member").await;
    assert_eq!(warm_as(&r, &other, second.agent).await.0, 204);
    assert!(row(&r, second.agent).await.warm_wake_at.is_some());
}

#[tokio::test]
async fn only_a_session_that_can_use_the_agent_may_call() {
    let r = rig().await;
    let lv = asleep(&r, "warm-who").await;
    let outsider = r.h.user("outsider@x.io", false).await;
    r.h.member(r.org, outsider, "member", "active").await;
    let (_, sess) = r.h.good_session(outsider).await;
    let (s, v) = warm_as(&r, &cookie(&sess), lv.agent).await;
    assert_eq!(s, 404, "{v}");
    let person = r.h.user("keyed@x.io", false).await;
    r.h.member(r.org, person, "member", "active").await;
    r.h.bind_ws(r.ws, person, "member").await;
    let (_, key) = r.h.api_key(person, r.org, Some(r.ws), false).await;
    let (s, _, v) =
        r.h.send(
            Method::POST,
            &format!("/v1/agents/{}/sandbox/warm", lv.agent),
            &[("authorization", &bearer(&key))],
            None,
        )
        .await;
    assert_eq!(
        (s.as_u16(), v["error"]["code"].as_str()),
        (403, Some("session_required")),
        "{v}"
    );
    nothing_happened(&r, lv.agent).await;
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE target_id = $1 AND action LIKE '%warm%'",
    )
    .bind(lv.agent.to_string())
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!(audits, 0);
}

// ------------------------------------------------------------------------------- what wins

#[tokio::test]
async fn sleep_now_wins_over_a_warm_up() {
    let r = rig().await;
    let lv = asleep(&r, "warm-sleep").await;
    let new = warmed(&r, &lv).await;
    sleep(&r, lv.agent).await;
    stop(&r, &new, "idle").await;
    // The keystroke of a moment ago does not bring it back.
    assert!(starts(&r.work().await).is_empty());
}

#[tokio::test]
async fn a_freeze_wins_over_a_warm_up() {
    let r = rig().await;
    let owner = caller(&r, "owner@x.io", "owner").await;
    let lv = asleep(&r, "warm-freeze").await;
    let new = warmed(&r, &lv).await;
    freeze(&r, &owner, lv.agent).await;
    stop(&r, &new, "frozen").await;
    warm(&r, lv.agent).await;
    assert!(starts(&r.work().await).is_empty());
}

#[tokio::test]
async fn the_runner_start_times_count_warm_ups_and_the_unused_ones() {
    let r = rig().await;
    let lv = asleep(&r, "warm-count").await;
    let new = warmed(&r, &lv).await;
    pass(&r, &new, 200).await;
    stop(&r, &new, "idle").await;
    let admin = r.h.user("counts@x.io", true).await;
    let (_, sess) = r.h.good_session(admin).await;
    let runner: Uuid = sqlx::query_scalar("SELECT runner_id FROM sandbox_starts LIMIT 1")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let (s, v) =
        r.h.get(
            &format!("/v1/admin/runners/{runner}/start-times"),
            &[("cookie", &cookie(&sess))],
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["warm"], json!({"starts": 1, "unused": 1}), "{v}");
}
