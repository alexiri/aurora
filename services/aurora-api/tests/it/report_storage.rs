#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (FIX-392, SEC-215) A sandbox's report that the database cannot store never stops the
//! runner's other reports.

use crate::hosted::{Live, Rig, rig, rig_with};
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

fn invalid(detail: &str) -> (String, Option<String>) {
    ("invalid".to_owned(), Some(detail.to_owned()))
}

async fn sql(r: &Rig, statement: &'static str) {
    sqlx::query(statement).execute(r.h.pool()).await.unwrap();
}

fn processes(list: &[(&str, &str, Option<i32>)]) -> Value {
    let list: Vec<Value> = list
        .iter()
        .map(|(name, state, exit_code)| {
            json!({"process_id": Uuid::now_v7(), "state": state, "name": name,
                "command": name, "exit_code": exit_code})
        })
        .collect();
    json!({"kind": "process.state", "processes": list})
}

async fn process_names(r: &Rig) -> Vec<String> {
    sqlx::query_scalar("SELECT name FROM processes ORDER BY name")
        .fetch_all(r.h.pool())
        .await
        .unwrap()
}

/// No report the API accepts today is known to break these, so the test adds rules to its own
/// database: what is refused because of the data is refused alone, a unique violation is not.
#[tokio::test]
async fn a_report_the_database_refuses_is_invalid_alone() {
    let r = rig().await;
    let (a, _) = running(&r, "refused").await;
    let (b, _) = running(&r, "bystander").await;
    sql(&r, "CREATE TABLE t_no_codes (code integer PRIMARY KEY)").await;
    // (the rule, the exit code of the reports' good processes, the process that breaks it)
    let cases = [
        // not null (23502); first, while no stored row lacks a code
        (
            "ALTER TABLE processes ALTER COLUMN exit_code SET NOT NULL",
            Some(0),
            ("no code", None),
        ),
        // check (23514)
        (
            "ALTER TABLE processes ADD CONSTRAINT t_check CHECK (name <> 'check')",
            None,
            ("check", None),
        ),
        // data exception (22012)
        (
            "ALTER TABLE processes ADD CONSTRAINT t_data CHECK (1 / (length(name) - 4) IS NOT NULL)",
            None,
            ("data", None),
        ),
        // foreign key (23503): nothing is in the other table
        (
            "ALTER TABLE processes ADD CONSTRAINT t_fk FOREIGN KEY (exit_code) \
             REFERENCES t_no_codes NOT VALID",
            None,
            ("no such code", Some(7)),
        ),
    ];
    for (i, (rule, code, bad)) in cases.into_iter().enumerate() {
        sql(&r, rule).await;
        if i == 1 {
            sql(
                &r,
                "ALTER TABLE processes ALTER COLUMN exit_code DROP NOT NULL",
            )
            .await;
        }
        let (first, fine) = (format!("first {i}"), format!("fine {i}"));
        // The report's first process is fine: nothing of a refused report stays.
        let refused = processes(&[(&first, "running", code), (bad.0, "running", bad.1)]);
        let good = processes(&[(&fine, "running", code)]);
        let (s, v) = batch(&r, vec![(&a, refused), (&b, good)]).await;
        assert_eq!(s, 200, "{bad:?}: {v}");
        assert_eq!(
            outcomes(&v),
            [invalid("unstorable"), ("applied".to_owned(), None)],
            "{bad:?}"
        );
    }
    assert_eq!(
        process_names(&r).await,
        ["fine 0", "fine 1", "fine 2", "fine 3"]
    );
    // A unique violation can be a race: it stays an error for the whole batch.
    sql(&r, "CREATE UNIQUE INDEX t_unique ON processes (command)").await;
    let twice = processes(&[("twice", "running", None), ("twice", "running", None)]);
    let (s, v) = batch(&r, vec![(&a, twice)]).await;
    assert_ne!(s, 200, "{v}");
}

/// A word the API does not know never reaches the database.
#[tokio::test]
async fn an_unknown_status_or_state_is_refused() {
    let r = rig_with(|c| c.hosted.turn_stall_secs = 1).await;
    let (a, ta) = running(&r, "unknown").await;
    let result = |status: &str| json!({"kind": "turn.result", "turn_id": ta, "status": status});
    let states = processes(&[("ok", "running", None), ("odd", "bogus", None)]);
    let (s, v) = batch(
        &r,
        vec![(&a, result("bogus")), (&a, result("queued")), (&a, states)],
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        outcomes(&v),
        [
            invalid("unknown_status"),
            invalid("unknown_status"),
            invalid("unknown_state")
        ]
    );
    assert!(process_names(&r).await.is_empty());
    assert_eq!(r.turn_status(&ta).await.0, "running");
    // With no further progress the turn ends as any stalled one does.
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    r.work().await;
    assert_eq!(
        r.turn_status(&ta).await,
        ("failed".to_owned(), Some("turn_stalled".to_owned()))
    );
}

/// The most tokens one claimed count is stored as.
const CAP: i64 = 1_000_000_000_000;

#[tokio::test]
async fn a_huge_usage_claim_is_capped_and_cannot_fail_the_work_poll() {
    let r = rig_with(|c| c.hosted.turn_stall_secs = 1).await;
    let (a, ta) = running(&r, "greedy").await;
    let usage = json!({"input_tokens": u64::MAX, "output_tokens": -5,
        "cache_read_tokens": 1e30, "cache_write_tokens": 7});
    let claim = |turn: &str| {
        json!({"kind": "turn.events", "turn_id": turn,
            "events": [ev(1, "usage", json!({"usage": usage}))]})
    };
    let (s, v) = batch(&r, vec![(&a, claim(&ta))]).await;
    assert_eq!((s, outcomes(&v)), (200, applied(1)), "{v}");
    let stored: Value = sqlx::query_scalar("SELECT usage FROM turns WHERE id = $1::uuid")
        .bind(&ta)
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    for (key, want) in [
        ("input_tokens", CAP),
        ("output_tokens", 0),
        ("cache_read_tokens", CAP),
        ("cache_write_tokens", 7),
    ] {
        assert_eq!(stored[key], want, "{stored}");
    }
    let (s, v) = batch(&r, vec![(&a, done(&ta))]).await;
    assert_eq!((s, outcomes(&v)), (200, applied(1)), "{v}");

    let (b, tb) = running(&r, "other").await;
    r.report(&b, done(&tb)).await;

    // A ledger row as claims could leave it before they were capped: full.
    for statement in [
        "UPDATE usage_daily SET input_tokens = 9223372036854775807",
        "UPDATE usage_daily_keys SET input_tokens = 9223372036854775807",
    ] {
        sql(&r, statement).await;
    }
    r.say(a.conv, "again").await;
    let next = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
    r.report(&a, json!({"kind": "turn.started", "turn_id": next}))
        .await;
    let (s, v) = batch(&r, vec![(&a, claim(&next))]).await;
    assert_eq!((s, outcomes(&v)), (200, applied(1)), "{v}");

    // The work poll ends the stalled turn, adds its claim to the full row, and serves others.
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    r.say(b.conv, "and you").await;
    let delivered = r.deliver().await;
    assert_ne!(delivered["turn_id"], next.as_str());
    assert_eq!(
        r.turn_status(&next).await,
        ("failed".to_owned(), Some("turn_stalled".to_owned()))
    );
    // The reports route adds to the same full row.
    let idle = json!({"kind": "turn.idle.events", "turn_id": next,
        "events": [ev(1, "usage", json!({"usage": usage}))]});
    let (s, v) = batch(&r, vec![(&a, idle)]).await;
    assert_eq!((s, outcomes(&v)), (200, applied(1)), "{v}");
    let most: i64 =
        sqlx::query_scalar("SELECT max(input_tokens) FROM usage_daily WHERE agent_id = $1")
            .bind(a.agent)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(most, i64::MAX);
}

/// The `detail` events are read by their own code: their strings are cleaned like all others.
#[tokio::test]
async fn a_nul_in_a_detail_event_is_stored_clean() {
    let r = rig().await;
    let (a, ta) = running(&r, "detailed").await;
    let events = json!({"kind": "turn.events", "turn_id": ta, "events": [
        ev(1, "detail", json!({"part": "tool_input", "call_id": "c\u{0}1",
            "name": "Ba\u{0}sh", "body": "l\u{0}s"}))]});
    let (s, v) = batch(&r, vec![(&a, events)]).await;
    assert_eq!((s, outcomes(&v)), (200, applied(1)), "{v}");
    let stored: (String, String, String) =
        sqlx::query_as("SELECT call_id, name, body FROM turn_details WHERE turn_id = $1::uuid")
            .bind(&ta)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    assert_eq!(
        stored,
        ("c1".to_owned(), "Bash".to_owned(), "ls".to_owned())
    );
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
