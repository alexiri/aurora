#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (FIX-392, SEC-215) A sandbox's report that the database cannot store never stops the
//! runner's other reports.

use crate::hosted::{Live, Rig, rig};
use serde_json::{Value, json};
use uuid::Uuid;

/// One `POST /runner/reports` with several reports, as the runner's single queue sends them.
async fn batch(r: &Rig, reports: Vec<(&Live, Value)>) -> (u16, Value) {
    let reports: Vec<Value> = reports
        .into_iter()
        .map(|(lv, mut body)| {
            body["report_id"] = json!(Uuid::now_v7());
            body["sandbox_id"] = json!(lv.sb);
            body["boot_id"] = json!(lv.boot);
            body
        })
        .collect();
    r.runner(
        Some(r.rep),
        "/v1/runner/reports",
        json!({"reports": reports}),
    )
    .await
}

fn outcomes(v: &Value) -> Vec<(String, Option<String>)> {
    v["results"]
        .as_array()
        .unwrap_or_else(|| panic!("{v}"))
        .iter()
        .map(|r| {
            (
                r["status"].as_str().unwrap().to_owned(),
                r["detail"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

fn applied(n: usize) -> Vec<(String, Option<String>)> {
    vec![("applied".to_owned(), None); n]
}

fn ev(n: u64, kind: &str, mut data: Value) -> Value {
    data["kind"] = json!(kind);
    json!({"n": n, "event": data})
}

/// A booted agent with one running turn.
async fn running(r: &Rig, handle: &str) -> (Live, String) {
    let lv = r.boot(handle).await;
    let turn = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
    assert_eq!(
        r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
            .await,
        "applied"
    );
    (lv, turn)
}

fn done(turn: &str) -> Value {
    json!({"kind": "turn.result", "turn_id": turn, "status": "done"})
}

async fn payloads(r: &Rig, turn: &str, kind: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT payload FROM transcript_events WHERE turn_id = $1::uuid AND type = $2 ORDER BY seq",
    )
    .bind(turn)
    .bind(kind)
    .fetch_all(r.h.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_nul_in_one_sandboxes_events_does_not_stop_anothers_result() {
    let r = rig().await;
    let (a, ta) = running(&r, "nul").await;
    let (b, tb) = running(&r, "neighbour").await;
    let events = json!({"kind": "turn.events", "turn_id": ta, "events": [
        ev(1, "text.delta", json!({"message_id": "m\u{0}0", "delta": "be\u{0}fore"})),
        ev(2, "tool.started", json!({"call_id": "c\u{0}1", "name": "memory\u{0}_list",
            "summary": "li\u{0}st"})),
        ev(3, "tool.finished", json!({"call_id": "c\u{0}1", "ok": true, "summary": "o\u{0}k"})),
        ev(4, "text.delta", json!({"message_id": "m1", "delta": "Hel\u{0}lo"})),
    ]});
    let (s, v) = batch(&r, vec![(&a, events), (&b, done(&tb))]).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(outcomes(&v), applied(2));
    assert_eq!(r.turn_status(&tb).await.0, "done");

    let started = payloads(&r, &ta, "tool.started").await;
    assert_eq!(started[0]["call_id"], "c1");
    assert_eq!(started[0]["name"], "memory_list");
    assert_eq!(started[0]["summary"], "list");
    let finished = payloads(&r, &ta, "tool.finished").await;
    assert_eq!(finished[0]["call_id"], "c1");
    assert_eq!(finished[0]["summary"], "ok");
    let interim = payloads(&r, &ta, "text").await;
    assert_eq!(interim[0]["message_id"], "m0");
    assert_eq!(interim[0]["text"], "before");

    let (s, v) = batch(&r, vec![(&a, done(&ta))]).await;
    assert_eq!((s, outcomes(&v)), (200, applied(1)), "{v}");
    assert_eq!(payloads(&r, &ta, "text").await[1]["text"], "Hello");
}

/// The other report kinds, an object key included.
#[tokio::test]
async fn a_nul_is_removed_from_results_and_session_references() {
    let r = rig().await;
    let (a, ta) = running(&r, "failing").await;
    let session = json!({"kind": "session", "conversation_id": a.conv,
        "session_ref": "se\u{0}ss", "epoch": 1});
    let failed = json!({"kind": "turn.result", "turn_id": ta, "status": "failed",
        "error_message": "bo\u{0}om",
        "usage": {"input_tokens": 1, "no\u{0}te": {"in\u{0}ner": ["x\u{0}y"]}}});
    let (s, v) = batch(&r, vec![(&a, session), (&a, failed)]).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(outcomes(&v), applied(2));
    assert_eq!(r.turn_status(&ta).await.0, "failed");
    let error = payloads(&r, &ta, "error").await;
    assert!(error[0].to_string().contains("boom"), "{error:?}");
    let session_ref: String =
        sqlx::query_scalar("SELECT harness_session_ref FROM conversations WHERE id = $1")
            .bind(a.conv)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(session_ref, "sess");
}

/// A data error that removing U+0000 cannot prevent: the usage ledger's counters are `bigint`,
/// and each turn may claim up to 18 digits.
#[tokio::test]
async fn a_report_the_database_refuses_is_invalid_alone() {
    let r = rig().await;
    let (a, mut ta) = running(&r, "overflow").await;
    let (b, tb) = running(&r, "bystander").await;
    let claim = |turn: &str| {
        json!({"kind": "turn.result", "turn_id": turn, "status": "done",
            "usage": {"input_tokens": 999_999_999_999_999_999_u64}})
    };
    // Nine such turns fit in a `bigint`; the tenth does not.
    for _ in 0..9 {
        let (s, v) = batch(&r, vec![(&a, claim(&ta))]).await;
        assert_eq!((s, outcomes(&v)), (200, applied(1)), "{v}");
        r.say(a.conv, "again").await;
        ta = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
        r.report(&a, json!({"kind": "turn.started", "turn_id": ta}))
            .await;
    }
    let (s, v) = batch(&r, vec![(&a, claim(&ta)), (&b, done(&tb))]).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        outcomes(&v),
        [
            ("invalid".to_owned(), Some("unstorable".to_owned())),
            ("applied".to_owned(), None)
        ]
    );
    assert_eq!(r.turn_status(&tb).await.0, "done");
    // Nothing of the refused report stayed: the turn still runs and has no end in its transcript.
    assert_eq!(r.turn_status(&ta).await.0, "running");
    assert!(payloads(&r, &ta, "turn.finished").await.is_empty());
}

#[tokio::test]
async fn an_unreachable_database_is_still_a_server_error() {
    let r = rig().await;
    let (a, ta) = running(&r, "offline").await;
    r.h.pool().close().await;
    let (s, v) = batch(&r, vec![(&a, done(&ta))]).await;
    assert!(s >= 500, "{s} {v}");
}

/// What a sandbox sends outside the reports route, where its words are stored as they came.
#[tokio::test]
async fn a_nul_is_removed_from_a_memory_write() {
    let r = rig().await;
    let (a, _) = running(&r, "rememberer").await;
    let (s, v) = r
        .runner(
            Some(r.rep),
            "/v1/runner/memory-writes",
            json!({"sandbox_id": a.sb, "boot_id": a.boot, "key": "no\u{0}tes",
                "content": "be\u{0}fore"}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let stored: (String, String) =
        sqlx::query_as("SELECT key, content FROM memories WHERE agent_id = $1")
            .bind(a.agent)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(stored, ("notes".to_owned(), "before".to_owned()));
}
