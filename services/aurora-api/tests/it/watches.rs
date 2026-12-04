#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! FIX-334 (D-556, C-1257): a `process_watch` is armed through `POST /v1/runner/watch-arms`,
//! exactly as the runner sends it, and what it promises then happens. No test here inserts a
//! `watches` row: the production route is the only thing that creates one.

use crate::hosted::{Live, Rig, rig};
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

/// An exit watch on `process`, armed from the running `turn` through the runner route.
pub(crate) async fn armed(r: &Rig, lv: &Live, turn: Uuid, process: Uuid) -> Uuid {
    let watch = Uuid::now_v7();
    let (s, v) = arm(r, arm_body(lv, turn, watch, process, "exit")).await;
    assert_eq!(s, 200, "{v}");
    watch
}

/// A booted hosted agent whose first turn is running: the turn a watch is armed from.
pub(crate) async fn running(r: &Rig, handle: &str) -> (Live, Uuid) {
    let lv = r.boot(handle).await;
    let turn: Uuid = r.deliver().await["turn_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
            .await,
        "applied"
    );
    (lv, turn)
}

fn arm_body(lv: &Live, turn: Uuid, watch: Uuid, process: Uuid, kind: &str) -> Value {
    json!({
        "sandbox_id": lv.sb, "boot_id": lv.boot, "watch_id": watch,
        "conversation_id": lv.conv, "turn_id": turn, "kind": kind,
        "process": {"process_id": process, "state": "running", "name": "ci",
                    "command": "sleep 3; echo done", "busy": false},
    })
}

async fn arm(r: &Rig, body: Value) -> (u16, Value) {
    r.runner(Some(r.rep), "/v1/runner/watch-arms", body).await
}

pub(crate) async fn done(r: &Rig, lv: &Live, turn: Uuid) {
    assert_eq!(
        r.report(
            lv,
            json!({"kind": "turn.result", "turn_id": turn, "status": "done"})
        )
        .await,
        "applied"
    );
}

/// `watch.fired` as the runner reports it; the whole result (status and detail).
async fn fire(r: &Rig, lv: &Live, watch: Uuid, detail: &str) -> Value {
    let (s, v) = r
        .runner(
            Some(r.rep),
            "/v1/runner/reports",
            json!({"reports": [{"report_id": Uuid::now_v7(), "sandbox_id": lv.sb,
                "boot_id": lv.boot, "kind": "watch.fired", "watch_id": watch, "detail": detail}]}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    v["results"][0].clone()
}

async fn count_watches(r: &Rig) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM watches")
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

async fn status_of(r: &Rig, watch: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM watches WHERE id = $1")
        .bind(watch)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

/// The whole real path: armed through the runner route, the watch keeps the computer awake, the
/// fire starts a `watch` turn in the arming conversation with the detail, and only once.
#[tokio::test]
async fn an_armed_watch_keeps_the_computer_awake_and_its_fire_starts_a_watch_turn() {
    let r = rig().await;
    let (lv, turn) = running(&r, "wake").await;
    assert_eq!(count_watches(&r).await, 0, "nothing is seeded");
    let (watch, process) = (Uuid::now_v7(), Uuid::now_v7());
    let (s, v) = arm(&r, arm_body(&lv, turn, watch, process, "exit")).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["watch_id"], json!(watch), "{v}");

    let (kind, status, conv, agent, hours): (String, String, Uuid, Uuid, f64) = sqlx::query_as(
        "SELECT kind, status, conversation_id, agent_id,
                extract(epoch FROM expires_at - now())::float8 / 3600 FROM watches WHERE id = $1",
    )
    .bind(watch)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert_eq!((kind.as_str(), status.as_str()), ("exit", "armed"));
    assert_eq!((conv, agent), (lv.conv, lv.agent));
    assert!((11.9..=12.0).contains(&hours), "expires in {hours} h");
    // The process had not been reported yet (`process.state` is debounced): the arm carried it.
    let (name, state, sb): (String, String, Uuid) =
        sqlx::query_as("SELECT name, status, sandbox_id FROM processes WHERE id = $1")
            .bind(process)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!((name.as_str(), state.as_str()), ("ci", "running"));
    assert_eq!(sb.to_string(), lv.sb);

    done(&r, &lv, turn).await;
    // Keep-awake sees the armed watch (the process is not busy).
    let (s, v) = r
        .user_call(
            Method::POST,
            &format!("/v1/agents/{}/sandbox/sleep", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 409, "{v}");
    assert_eq!(v["error"]["details"]["reasons"], json!(["watch"]), "{v}");

    let out = fire(
        &r,
        &lv,
        watch,
        "process `ci` exited with code Some(0)\ndone",
    )
    .await;
    assert_eq!(out["status"], "applied", "{out}");
    let (fired, fired_turn): (String, Option<Uuid>) =
        sqlx::query_as("SELECT status, fired_turn_id FROM watches WHERE id = $1")
            .bind(watch)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(fired, "fired");
    let (door, conv, text): (String, Uuid, String) =
        sqlx::query_as("SELECT door->>'kind', conversation_id, text FROM turns WHERE id = $1")
            .bind(fired_turn.expect("the fire started a turn"))
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(door, "watch");
    assert_eq!(conv, lv.conv);
    assert!(text.contains("exited with code Some(0)"), "{text}");
    assert!(text.contains("done"), "{text}");

    let again = fire(&r, &lv, watch, "twice").await;
    assert_eq!(again["status"], "duplicate", "{again}");
}

/// Pattern and silence watches are stored with what they wait for.
#[tokio::test]
async fn pattern_and_silence_watches_are_recorded() {
    let r = rig().await;
    let (lv, turn) = running(&r, "kinds").await;
    let process = Uuid::now_v7();
    let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
    let mut body = arm_body(&lv, turn, a, process, "pattern");
    body["pattern"] = json!("READY");
    let (s, v) = arm(&r, body).await;
    assert_eq!(s, 200, "{v}");
    let mut body = arm_body(&lv, turn, b, process, "silence");
    body["silence_secs"] = json!(30);
    let (s, v) = arm(&r, body).await;
    assert_eq!(s, 200, "{v}");
    let rows: Vec<(String, Option<String>, Option<i32>)> =
        sqlx::query_as("SELECT kind, pattern, silence_secs FROM watches ORDER BY kind")
            .fetch_all(r.h.pool())
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![
            ("output".to_owned(), Some("READY".to_owned()), None),
            ("silence".to_owned(), None, Some(30)),
        ]
    );
}

/// Every refusal leaves no row behind: foreign or stale sandboxes, another conversation than the
/// turn's, a turn that is over, a frozen agent, a malformed watch.
#[tokio::test]
async fn arming_is_refused_outside_a_live_turn_of_this_boot() {
    let r = rig().await;
    let (lv, turn) = running(&r, "refuse").await;
    let good = || arm_body(&lv, turn, Uuid::now_v7(), Uuid::now_v7(), "exit");
    let code = |v: &Value| v["error"]["code"].as_str().unwrap_or_default().to_owned();

    let mut b = good();
    b["sandbox_id"] = json!(Uuid::now_v7());
    let (s, v) = arm(&r, b).await;
    assert_eq!(s, 404, "{v}");

    let mut b = good();
    b["boot_id"] = json!(Uuid::now_v7());
    let (s, v) = arm(&r, b).await;
    assert_eq!((s, code(&v).as_str()), (409, "fenced"), "{v}");

    // The conversation is the turn's: another conversation of the same agent is refused.
    let other = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO conversations (id, agent_id, workspace_id, kind, external_ref, last_activity_at)
         VALUES ($1,$2,$3,'api',$1::text, now())",
    )
    .bind(other)
    .bind(lv.agent)
    .bind(r.ws)
    .execute(r.h.pool())
    .await
    .unwrap();
    let mut b = good();
    b["conversation_id"] = json!(other);
    let (s, v) = arm(&r, b).await;
    assert_eq!((s, code(&v).as_str()), (409, "turn_not_active"), "{v}");

    let mut b = good();
    b["turn_id"] = json!(Uuid::now_v7());
    let (s, v) = arm(&r, b).await;
    assert_eq!((s, code(&v).as_str()), (409, "turn_not_active"), "{v}");

    let mut b = good();
    b["kind"] = json!("pattern");
    let (s, v) = arm(&r, b).await;
    assert_eq!(s, 400, "{v}");
    let mut b = good();
    b["kind"] = json!("silence");
    b["silence_secs"] = json!(0);
    let (s, v) = arm(&r, b).await;
    assert_eq!(s, 400, "{v}");
    let mut b = good();
    b["kind"] = json!("whenever");
    let (s, v) = arm(&r, b).await;
    assert_eq!(s, 400, "{v}");

    sqlx::query(
        "UPDATE agents SET frozen_at = now(), frozen_reason = 'drill',
            frozen_authority = 'workspace_owner' WHERE id = $1",
    )
    .bind(lv.agent)
    .execute(r.h.pool())
    .await
    .unwrap();
    let (s, v) = arm(&r, good()).await;
    assert_eq!((s, code(&v).as_str()), (409, "agent_frozen"), "{v}");
    sqlx::query(
        "UPDATE agents SET frozen_at = NULL, frozen_reason = NULL, frozen_authority = NULL
         WHERE id = $1",
    )
    .bind(lv.agent)
    .execute(r.h.pool())
    .await
    .unwrap();

    done(&r, &lv, turn).await;
    let (s, v) = arm(&r, good()).await;
    assert_eq!((s, code(&v).as_str()), (409, "turn_not_active"), "{v}");
    assert_eq!(count_watches(&r).await, 0, "a refusal writes nothing");
}

/// At most 8 armed watches per process; a repeated arm of the same watch is not a ninth.
#[tokio::test]
async fn arming_is_bounded_per_process_and_a_repeat_is_harmless() {
    let r = rig().await;
    let (lv, turn) = running(&r, "bounded").await;
    let process = Uuid::now_v7();
    let first = Uuid::now_v7();
    for i in 0..8 {
        let id = if i == 0 { first } else { Uuid::now_v7() };
        let (s, v) = arm(&r, arm_body(&lv, turn, id, process, "exit")).await;
        assert_eq!(s, 200, "watch {i}: {v}");
    }
    let (s, v) = arm(&r, arm_body(&lv, turn, first, process, "exit")).await;
    assert_eq!(s, 200, "a replayed arm: {v}");
    let (s, v) = arm(&r, arm_body(&lv, turn, Uuid::now_v7(), process, "exit")).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("watch_limit")),
        "{v}"
    );
    assert_eq!(count_watches(&r).await, 8);
    // The same id for something else is not a replay.
    let (s, v) = arm(&r, arm_body(&lv, turn, first, Uuid::now_v7(), "exit")).await;
    assert_eq!(s, 409, "{v}");
}

/// A process the API already knows is left as reported (a `process.state` that overtook the arm
/// is newer than the carried state); a process of another sandbox is never watched.
#[tokio::test]
async fn the_arm_never_rewrites_a_known_process_or_reaches_another_sandbox() {
    let r = rig().await;
    let (lv, turn) = running(&r, "known").await;
    let process = Uuid::now_v7();
    assert_eq!(
        r.report(
            &lv,
            json!({"kind": "process.state", "processes": [{"process_id": process,
                "state": "exited", "command": "true", "busy": false, "exit_code": 0}]})
        )
        .await,
        "applied"
    );
    let (s, v) = arm(&r, arm_body(&lv, turn, Uuid::now_v7(), process, "exit")).await;
    assert_eq!(s, 200, "{v}");
    let state: String = sqlx::query_scalar("SELECT status FROM processes WHERE id = $1")
        .bind(process)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(state, "exited");

    let (other, other_turn) = running(&r, "elsewhere").await;
    let (s, v) = arm(
        &r,
        arm_body(&other, other_turn, Uuid::now_v7(), process, "exit"),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("unknown_process")),
        "{v}"
    );
    assert_eq!(count_watches(&r).await, 1);
}

/// A fire for a watch the API never armed is refused and named, not swallowed as a duplicate.
#[tokio::test]
async fn a_fire_for_an_unknown_watch_is_invalid() {
    let r = rig().await;
    let (lv, _turn) = running(&r, "unknown").await;
    let out = fire(&r, &lv, Uuid::now_v7(), "nothing armed this").await;
    assert_eq!(
        (out["status"].as_str(), out["detail"].as_str()),
        (Some("invalid"), Some("unknown_watch")),
        "{out}"
    );
}

/// An armed watch past its expiry ends with a notice in the arming conversation; a frozen
/// agent's watches are kept.
#[tokio::test]
async fn an_expired_watch_ends_with_a_notice() {
    let r = rig().await;
    let (lv, turn) = running(&r, "expiry").await;
    let watch = Uuid::now_v7();
    let (s, v) = arm(&r, arm_body(&lv, turn, watch, Uuid::now_v7(), "exit")).await;
    assert_eq!(s, 200, "{v}");
    done(&r, &lv, turn).await;
    // The 12 h cannot be waited out: the expiry of the armed row is moved into the past.
    sqlx::query("UPDATE watches SET expires_at = now() - interval '1 minute' WHERE id = $1")
        .bind(watch)
        .execute(r.h.pool())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE agents SET frozen_at = now(), frozen_reason = 'drill',
            frozen_authority = 'workspace_owner' WHERE id = $1",
    )
    .bind(lv.agent)
    .execute(r.h.pool())
    .await
    .unwrap();
    r.work().await;
    assert_eq!(status_of(&r, watch).await, "armed", "frozen: kept");
    sqlx::query(
        "UPDATE agents SET frozen_at = NULL, frozen_reason = NULL, frozen_authority = NULL
         WHERE id = $1",
    )
    .bind(lv.agent)
    .execute(r.h.pool())
    .await
    .unwrap();
    r.work().await;
    assert_eq!(status_of(&r, watch).await, "expired");
    r.work().await;
    let notices: Vec<Value> = r
        .events(lv.conv)
        .await
        .into_iter()
        .filter(|(t, p)| t == "notice" && p["code"] == "watch_expired")
        .map(|(_, p)| p)
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(
        notices[0]["text"],
        "The watch on the process \"ci\" expired; its watch was cancelled."
    );
}
