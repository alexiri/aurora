//! Files travelling with a peer task's report. Everything is driven the way the product does it:
//! the person's message, `message_agent`, the helper's `send_file` through the runner plane,
//! `complete_task`, and the asking agent's next turn through the dispatcher.

use super::*;
use aurora_api::domains::attachments::sweep;
use aurora_api::domains::tools::{ToolCallContext, ToolContext, registry};
use aurora_protocol::tools::{ToolContent, ToolResult};
use std::time::Duration;

const CSV: &[u8] = b"month,total\njan,12\n";

/// The asking agent (its person turn delivered, still running) and the helper working on the task.
struct Task {
    r: Rig,
    asker: Uuid,
    helper: Uuid,
    task: Uuid,
    /// The asking agent's sandbox, with its conversation and first turn.
    a: Live,
    /// The helper's sandbox, with the task conversation and its turn.
    b: Live,
}

async fn tool(r: &Rig, agent: Uuid, conv: Uuid, turn: &str, name: &str, args: Value) -> ToolResult {
    let (ws, org): (Uuid, Uuid) =
        sqlx::query_as("SELECT workspace_id, org_id FROM agents WHERE id = $1")
            .bind(agent)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
    let ctx = ToolCallContext {
        agent: ToolContext {
            pool: r.h.pool().clone(),
            agent_id: agent,
            workspace_id: ws,
            org_id: org,
        },
        conversation_id: conv,
        turn_id: turn.parse().ok(),
        call_id: "c1".into(),
        state: r.h.state.clone(),
    };
    registry()
        .call(&ctx, name, args, Duration::from_secs(20))
        .await
}

fn ok(res: &ToolResult) -> Value {
    assert!(res.ok, "tool failed: {:?}", res.error);
    match &res.content.as_ref().unwrap()[0] {
        ToolContent::Json(j) => j.value.clone(),
        other => panic!("unexpected content {other:?}"),
    }
}

fn err(res: &ToolResult) -> String {
    assert!(!res.ok, "tool unexpectedly succeeded: {:?}", res.content);
    res.error.as_ref().unwrap().message.clone()
}

async fn agent_of(r: &Rig, conv: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT agent_id FROM conversations WHERE id = $1")
        .bind(conv)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

/// Ask `@bravo` from the asker's running turn and start the helper on the task.
async fn delegate(r: &Rig, a: &Live, helper: Option<&Live>) -> (Uuid, Live) {
    let asker = agent_of(r, a.conv).await;
    let v = ok(&tool(
        r,
        asker,
        a.conv,
        &a.turn,
        "message_agent",
        json!({"agent": "@bravo", "text": "make the table"}),
    )
    .await);
    let task: Uuid = v["peer_task_id"].as_str().unwrap().parse().unwrap();
    let (conv, turn): (Uuid, Uuid) = sqlx::query_as(
        "SELECT p.task_conversation_id, t.id FROM peer_tasks p
           JOIN turns t ON t.conversation_id = p.task_conversation_id WHERE p.id = $1",
    )
    .bind(task)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    let b = match helper {
        // The helper's sandbox is running already: the task turn is delivered to it.
        Some(h) => Live {
            conv,
            sb: h.sb.clone(),
            boot: h.boot.clone(),
            turn: turn.to_string(),
            att: Uuid::nil(),
        },
        None => r.start_sandbox(conv, turn.to_string(), Uuid::nil()).await,
    };
    deliver_syncing(r, &b).await;
    (task, b)
}

/// [`deliver_for`] for a sandbox that has been running a while: what its home renders may have
/// changed since (a new link), and the `home.sync` asking for it went out with another sandbox's
/// work. The runner's acknowledgement comes first, as the real one would.
async fn deliver_syncing(r: &Rig, lv: &Live) -> Value {
    let generation: i64 = sqlx::query_scalar(
        "SELECT (a.home_sync_generation + w.home_sync_generation + 1)::bigint FROM sandboxes s
           JOIN agents a ON a.id = s.agent_id JOIN workspaces w ON w.id = a.workspace_id
          WHERE s.id = $1::uuid",
    )
    .bind(&lv.sb)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    r.report(lv, json!({"kind": "home.synced", "generation": generation}))
        .await;
    deliver_for(r, lv.conv).await
}

async fn setup() -> Task {
    let r = rig().await;
    let a = r.boot("alpha").await;
    deliver_for(&r, a.conv).await;
    let helper = r.agent("bravo").await;
    let asker = agent_of(&r, a.conv).await;
    let (task, b) = delegate(&r, &a, None).await;
    Task {
        r,
        asker,
        helper,
        task,
        a,
        b,
    }
}

async fn deliver_for(r: &Rig, conv: Uuid) -> Value {
    r.work()
        .await
        .into_iter()
        .find(|i| i["kind"] == "turn.deliver" && i["conversation_id"] == json!(conv))
        .expect("turn.deliver")
}

async fn finish(r: &Rig, lv: &Live) {
    r.report(lv, json!({"kind": "turn.started", "turn_id": lv.turn}))
        .await;
    r.report(
        lv,
        json!({"kind": "turn.result", "turn_id": lv.turn, "status": "done"}),
    )
    .await;
}

/// `send_file` by the agent working in `lv`.
async fn send(r: &Rig, lv: &Live, name: &str, data: &[u8]) -> Uuid {
    let (s, v) = r.send_out(lv, name, data.to_vec()).await;
    assert_eq!(s, 200, "{v}");
    v["attachment_id"].as_str().unwrap().parse().unwrap()
}

async fn complete(t: &Task, files: &[Uuid]) -> ToolResult {
    tool(
        &t.r,
        t.helper,
        t.b.conv,
        &t.b.turn,
        "complete_task",
        json!({"report": "the table is attached", "files": files}),
    )
    .await
}

#[derive(sqlx::FromRow)]
struct Copy {
    id: Uuid,
    workspace_id: Uuid,
    turn_id: Option<Uuid>,
    direction: String,
    status: String,
    filename: String,
    size_bytes: i64,
    sha256: String,
    blob_key: String,
    peer_task_id: Option<Uuid>,
}

/// Inbound rows of the asking conversation that came with a report.
async fn copies(r: &Rig, conv: Uuid) -> Vec<Copy> {
    sqlx::query_as(
        "SELECT id, workspace_id, turn_id, direction, status, filename, size_bytes, sha256,
                blob_key, peer_task_id
           FROM attachments WHERE conversation_id = $1 AND direction = 'in'
            AND blob_key LIKE 'attachments/%' ORDER BY created_at, id",
    )
    .bind(conv)
    .fetch_all(r.h.pool())
    .await
    .unwrap()
}

async fn blob(r: &Rig, key: &str) -> Option<Vec<u8>> {
    sqlx::query_scalar("SELECT content FROM blobs WHERE key = $1")
        .bind(key)
        .fetch_optional(r.h.pool())
        .await
        .unwrap()
}

async fn notices(r: &Rig, conv: Uuid, code: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT payload FROM transcript_events WHERE conversation_id = $1 AND type = 'notice'
           AND payload->>'code' = $2 ORDER BY seq",
    )
    .bind(conv)
    .bind(code)
    .fetch_all(r.h.pool())
    .await
    .unwrap()
}

async fn status_of(r: &Rig, task: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM peer_tasks WHERE id = $1")
        .bind(task)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

/// The newest turn of `conv` with role `turn`.
async fn latest_turn(r: &Rig, conv: Uuid) -> (Uuid, String, String) {
    sqlx::query_as(
        "SELECT id, speaker_kind, text FROM turns WHERE conversation_id = $1 AND role = 'turn'
          ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(conv)
    .fetch_one(r.h.pool())
    .await
    .unwrap()
}

async fn download_as_runner(r: &Rig, id: Uuid) -> (u16, Vec<u8>) {
    let (s, _, body) = r
        .runner_raw(
            &r.tok,
            r.rep,
            Method::GET,
            &format!("/v1/runner/attachments/{id}"),
            &[],
            vec![],
        )
        .await;
    (s, body)
}

/// Nothing crossed and the task is still open.
async fn assert_nothing_sent(t: &Task, why: &str) {
    assert_eq!(status_of(&t.r, t.task).await, "open", "{why}");
    assert!(copies(&t.r, t.a.conv).await.is_empty(), "{why}");
    assert!(
        notices(&t.r, t.a.conv, "peer_task_report").await.is_empty(),
        "{why}"
    );
}

#[tokio::test]
async fn peer_task_file_arrives_with_the_report_and_is_delivered_to_the_follow_up() {
    let t = setup().await;
    let src = send(&t.r, &t.b, "table.csv", CSV).await;
    finish(&t.r, &t.a).await;

    // A repeated id counts once.
    let v = ok(&complete(&t, &[src, src]).await);
    assert_eq!(v["status"], "completed");

    let got = copies(&t.r, t.a.conv).await;
    assert_eq!(got.len(), 1);
    let c = &got[0];
    assert_ne!(c.id, src);
    assert_eq!(c.workspace_id, t.r.ws);
    assert_eq!((c.direction.as_str(), c.status.as_str()), ("in", "pending"));
    assert_eq!(c.turn_id, None);
    assert_eq!(c.peer_task_id, Some(t.task));
    assert_eq!(c.filename, "table.csv");
    assert_eq!(c.size_bytes, CSV.len() as i64);
    assert_eq!(c.blob_key, format!("attachments/{}/{}", t.r.org, c.id));
    assert_eq!(blob(&t.r, &c.blob_key).await.as_deref(), Some(CSV));
    let (src_sha, src_key): (String, String) =
        sqlx::query_as("SELECT sha256, blob_key FROM attachments WHERE id = $1")
            .bind(src)
            .fetch_one(t.r.h.pool())
            .await
            .unwrap();
    assert_eq!(c.sha256, src_sha);
    assert_ne!(c.blob_key, src_key);

    let n = notices(&t.r, t.a.conv, "peer_task_report").await;
    assert_eq!(
        n[0]["files"],
        json!([{"attachment_id": c.id, "filename": "table.csv",
            "content_type": "application/octet-stream", "size_bytes": CSV.len()}])
    );

    let (turn, speaker, text) = latest_turn(&t.r, t.a.conv).await;
    assert_eq!(speaker, "system");
    let (before_fence, inside) = text.split_once("<<<AGENT-REPORT").unwrap();
    assert!(before_fence.contains("\"table.csv\""), "{text}");
    assert!(before_fence.contains("your next turn"), "{text}");
    assert!(!before_fence.contains("this turn's inbox"), "{text}");
    assert!(before_fence.contains("inbox"), "{text}");
    assert!(before_fence.contains("untrusted"), "{text}");
    assert!(!inside.contains("table.csv"), "{text}");

    let d = deliver_syncing(&t.r, &t.a).await;
    assert_eq!(d["turn_id"], json!(turn));
    assert_eq!(
        d["attachments"],
        json!([{"attachment_id": c.id, "filename": "table.csv", "size": CSV.len()}])
    );
    assert_came_from_peer(&d, t.task, "table.csv");
    assert_eq!(download_as_runner(&t.r, c.id).await, (200, CSV.to_vec()));
    let bound = &copies(&t.r, t.a.conv).await[0];
    assert_eq!(
        (bound.status.as_str(), bound.turn_id),
        ("bound", Some(turn))
    );
    // Never one of the files a channel would be sent.
    assert!(
        aurora_db::repo::attachments::out_for_turn(t.r.h.pool(), turn)
            .await
            .unwrap()
            .is_empty()
    );
    // The person downloads it from the dashboard.
    let (s, _, body) = raw(
        &t.r.h,
        Method::GET,
        &format!("/v1/attachments/{}/content", c.id),
        &[("cookie", &t.r.cookie)],
        vec![],
    )
    .await;
    assert_eq!((s, body), (200, CSV.to_vec()));
}

#[tokio::test]
async fn peer_task_file_waits_for_the_next_turn_when_the_asker_is_busy() {
    let t = setup().await;
    let src = send(&t.r, &t.b, "table.csv", CSV).await;
    ok(&complete(&t, &[src]).await);
    // No follow-up while the asking agent's turn runs.
    assert_eq!(latest_turn(&t.r, t.a.conv).await.0.to_string(), t.a.turn);
    assert_eq!(copies(&t.r, t.a.conv).await[0].status, "pending");

    // The sweep keeps it however old it grows (aged here, as no clock can be moved).
    sqlx::query("UPDATE attachments SET created_at = now() - interval '25 hours'")
        .execute(t.r.h.pool())
        .await
        .unwrap();
    aurora_api::jobs::sweep_attachments(t.r.h.pool())
        .await
        .unwrap();
    assert_eq!(copies(&t.r, t.a.conv).await.len(), 1);

    // Deleting the helper's task conversation takes the task, not the copy.
    finish(&t.r, &t.b).await;
    let owner = t.r.h.user("owner@x.io", false).await;
    t.r.h.member(t.r.org, owner, "member", "active").await;
    t.r.h.bind_ws(t.r.ws, owner, "owner").await;
    let (_, tok) = t.r.h.good_session(owner).await;
    let (s, v) =
        t.r.h
            .call(
                &cookie(&tok),
                Method::DELETE,
                &format!("/v1/conversations/{}", t.b.conv),
                None,
            )
            .await;
    assert!(s < 300, "{s} {v}");
    let tasks: i64 = sqlx::query_scalar("SELECT count(*) FROM peer_tasks")
        .fetch_one(t.r.h.pool())
        .await
        .unwrap();
    assert_eq!(tasks, 0);
    aurora_api::jobs::sweep_attachments(t.r.h.pool())
        .await
        .unwrap();
    assert_eq!(copies(&t.r, t.a.conv).await.len(), 1);

    finish(&t.r, &t.a).await;
    let copy = copies(&t.r, t.a.conv).await[0].id;
    // The person cannot take it into a message of their own.
    let (s, v) =
        t.r.user_call(
            Method::POST,
            &format!("/v1/conversations/{}/messages", t.a.conv),
            Some(json!({"text": "mine", "attachment_ids": [copy]})),
        )
        .await;
    assert_eq!(s, 400, "{v}");
    assert_eq!(
        v["error"]["details"]["fields"][0]["path"],
        "/attachment_ids"
    );
    let (s, v) =
        t.r.user_call(
            Method::POST,
            &format!("/v1/conversations/{}/messages", t.a.conv),
            Some(json!({"text": "and now?"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let d = deliver_syncing(&t.r, &t.a).await;
    assert_eq!(d["turn_id"], v["turn"]["id"]);
    assert_eq!(d["attachments"][0]["attachment_id"], json!(copy));
    // The person's turn says whose file it is, though the task row is gone by now.
    assert_came_from_peer(&d, t.task, "table.csv");
}

/// The one platform notice of a delivered turn that carries a peer task's file.
fn assert_came_from_peer(delivery: &Value, task: Uuid, filename: &str) {
    let notices: Vec<&str> = delivery["input"]["notices"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .filter(|n| n.contains(filename))
        .collect();
    assert_eq!(notices.len(), 1, "{delivery}");
    assert!(
        notices[0].contains(&format!(
            "\"{filename}\" from bravo (@bravo), peer task {task}"
        )),
        "{}",
        notices[0]
    );
    assert!(
        notices[0].contains("sent with its report") && notices[0].contains("untrusted"),
        "{}",
        notices[0]
    );
}

#[tokio::test]
async fn peer_task_files_of_a_turn_that_never_started_go_to_the_next_one() {
    let t = setup().await;
    let src = send(&t.r, &t.b, "table.csv", CSV).await;
    finish(&t.r, &t.a).await;
    ok(&complete(&t, &[src]).await);
    let first = deliver_syncing(&t.r, &t.a).await;
    let copy = copies(&t.r, t.a.conv).await[0].id;
    assert_eq!(first["attachments"][0]["attachment_id"], json!(copy));
    // The supervisor refuses the turn: no `turn.started`.
    t.r.report(
        &t.a,
        json!({"kind": "turn.result", "turn_id": first["turn_id"], "status": "failed",
            "error_code": "turn_in_progress"}),
    )
    .await;
    let back = &copies(&t.r, t.a.conv).await[0];
    assert_eq!((back.status.as_str(), back.turn_id), ("pending", None));
    let (s, v) =
        t.r.user_call(
            Method::POST,
            &format!("/v1/conversations/{}/messages", t.a.conv),
            Some(json!({"text": "again"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let d = deliver_syncing(&t.r, &t.a).await;
    assert_eq!(d["turn_id"], v["turn"]["id"]);
    assert_eq!(d["attachments"][0]["attachment_id"], json!(copy));
    assert_came_from_peer(&d, t.task, "table.csv");
}

#[tokio::test]
async fn peer_task_files_of_a_quiet_gated_run_go_to_the_next_turn() {
    let t = setup().await;
    // A one-time schedule made in the person's own chat runs there, behind its gate.
    ok(&tool(
        &t.r,
        t.asker,
        t.a.conv,
        &t.a.turn,
        "schedule_create",
        json!({"name": "later", "prompt": "check", "run_at": "2027-06-01T09:00",
            "timezone": "UTC", "gate_command": "./check.sh"}),
    )
    .await);
    let src = send(&t.r, &t.b, "table.csv", CSV).await;
    ok(&complete(&t, &[src]).await);
    finish(&t.r, &t.a).await;
    // Due now (no clock can be moved); the next poll fires it into the chat.
    sqlx::query("UPDATE schedules SET next_fire_at = now() - interval '1 minute'")
        .execute(t.r.h.pool())
        .await
        .unwrap();
    t.r.work().await;
    let run = deliver_syncing(&t.r, &t.a).await;
    let copy = copies(&t.r, t.a.conv).await[0].id;
    assert_eq!(run["gate"]["command"], "./check.sh");
    assert_eq!(run["attachments"][0]["attachment_id"], json!(copy));
    // Quiet: the turn ends `done` and the agent never ran.
    t.r.report(
        &t.a,
        json!({"kind": "gate.result", "turn_id": run["turn_id"], "outcome": "quiet",
            "output": ""}),
    )
    .await;
    let status: String = sqlx::query_scalar("SELECT status FROM turns WHERE id = $1::uuid")
        .bind(run["turn_id"].as_str().unwrap())
        .fetch_one(t.r.h.pool())
        .await
        .unwrap();
    assert_eq!(status, "done");
    let back = &copies(&t.r, t.a.conv).await[0];
    assert_eq!((back.status.as_str(), back.turn_id), ("pending", None));
    let (s, v) =
        t.r.user_call(
            Method::POST,
            &format!("/v1/conversations/{}/messages", t.a.conv),
            Some(json!({"text": "anything new?"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let d = deliver_syncing(&t.r, &t.a).await;
    assert_eq!(d["turn_id"], v["turn"]["id"]);
    assert_eq!(d["attachments"][0]["attachment_id"], json!(copy));
    assert_came_from_peer(&d, t.task, "table.csv");
}

#[tokio::test]
async fn peer_task_file_deleted_while_the_report_is_being_sent_is_refused() {
    let t = setup().await;
    let src = send(&t.r, &t.b, "table.csv", CSV).await;
    // The delete's own transaction (`purge_one`), caught before it commits.
    let mut delete = t.r.h.pool().begin().await.unwrap();
    aurora_db::repo::attachments::purge_one(&mut delete, src, "deleted")
        .await
        .unwrap()
        .unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *delete)
        .await
        .unwrap();
    let done = std::cell::Cell::new(false);
    let report = async {
        let res = complete(&t, &[src]).await;
        done.set(true);
        res
    };
    let commit = async {
        // Until the report waits on the delete, or has gone through without waiting.
        tokio::time::timeout(Duration::from_secs(10), async {
            while !done.get() {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                      WHERE $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(pid)
                .fetch_one(t.r.h.pool())
                .await
                .unwrap();
                if waiting {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        delete.commit().await.unwrap();
    };
    let (res, ()) = tokio::join!(report, commit);
    let e = err(&res);
    assert_eq!(e, format!("{src} was deleted."));
    assert_nothing_sent(&t, &e).await;
}

#[tokio::test]
async fn peer_task_files_are_independent_of_their_source() {
    let t = setup().await;
    let src = send(&t.r, &t.b, "table.csv", CSV).await;
    ok(&complete(&t, &[src]).await);
    let key = copies(&t.r, t.a.conv).await[0].blob_key.clone();
    let owner = t.r.h.user("owner@x.io", false).await;
    t.r.h.member(t.r.org, owner, "member", "active").await;
    t.r.h.bind_ws(t.r.ws, owner, "owner").await;
    let (_, tok) = t.r.h.good_session(owner).await;
    let (s, v) =
        t.r.h
            .call(
                &cookie(&tok),
                Method::DELETE,
                &format!("/v1/attachments/{src}"),
                None,
            )
            .await;
    assert_eq!(s, 204, "{v}");
    assert_eq!(blob(&t.r, &key).await.as_deref(), Some(CSV));

    finish(&t.r, &t.a).await;
    let (s, v) =
        t.r.user_call(
            Method::DELETE,
            &format!("/v1/conversations/{}", t.a.conv),
            None,
        )
        .await;
    assert!(s < 300, "{s} {v}");
    assert!(copies(&t.r, t.a.conv).await.is_empty());
    assert_eq!(blob(&t.r, &key).await, None);
}

#[tokio::test]
async fn peer_task_pending_file_is_removed_by_the_organizations_retention() {
    let t = setup().await;
    let src = send(&t.r, &t.b, "table.csv", CSV).await;
    ok(&complete(&t, &[src]).await);
    sqlx::query("UPDATE organizations SET settings = jsonb_set(settings, '{retention}', '{\"attachments_days\": 7}') WHERE id = $1")
        .bind(t.r.org)
        .execute(t.r.h.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE attachments SET created_at = now() - interval '8 days'")
        .execute(t.r.h.pool())
        .await
        .unwrap();
    sweep::run(t.r.h.pool(), &t.r.h.state.config.attachments)
        .await
        .unwrap();
    let (purged, key): (bool, String) = sqlx::query_as(
        "SELECT purged_at IS NOT NULL, blob_key FROM attachments
          WHERE conversation_id = $1 AND filename = 'table.csv'",
    )
    .bind(t.a.conv)
    .fetch_one(t.r.h.pool())
    .await
    .unwrap();
    assert!(purged && key.is_empty());
    // The transcript page marks the report's file as gone.
    let id =
        notices(&t.r, t.a.conv, "peer_task_report").await[0]["files"][0]["attachment_id"].clone();
    let (s, v) =
        t.r.user_call(
            Method::GET,
            &format!("/v1/conversations/{}/events", t.a.conv),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert!(
        v["purged_attachments"]
            .as_array()
            .unwrap()
            .contains(&json!({"id": id, "reason": "retention"})),
        "{v}"
    );
}

#[tokio::test]
async fn peer_task_refuses_every_file_the_helper_did_not_send_in_this_task() {
    let r = rig().await;
    let a = r.boot("alpha").await;
    deliver_for(&r, a.conv).await;
    // The helper has sent a file in another conversation of its own.
    let own = r.boot("bravo").await;
    deliver_for(&r, own.conv).await;
    let elsewhere = send(&r, &own, "elsewhere.csv", CSV).await;
    finish(&r, &own).await;
    // A third agent of the same workspace (another organization's id: the cross-organization
    // test below).
    let third = r.boot("carol").await;
    deliver_for(&r, third.conv).await;
    let others = send(&r, &third, "carol.csv", CSV).await;
    let asker = agent_of(&r, a.conv).await;
    let helper = agent_of(&r, own.conv).await;
    let asked_for = send(&r, &a, "askers.csv", CSV).await;

    let (task, b) = delegate(&r, &a, Some(&own)).await;
    let t = Task {
        r,
        asker,
        helper,
        task,
        a,
        b,
    };
    // A person's own upload into the task conversation.
    let (s, v) = t.r.upload(t.b.conv, "persons.txt", NOTES).await;
    assert_eq!(s, 201, "{v}");
    let persons: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    let good = send(&t.r, &t.b, "good.csv", CSV).await;

    for id in [elsewhere, others, asked_for, persons, Uuid::now_v7()] {
        // Refused as a whole, though another file named with it is fine.
        let e = err(&complete(&t, &[good, id]).await);
        assert_eq!(e, format!("{id} is not a file you sent in this task."));
        assert_nothing_sent(&t, &e).await;
    }
    let e = err(&tool(
        &t.r,
        t.helper,
        t.b.conv,
        &t.b.turn,
        "complete_task",
        json!({"report": "done", "files": ["table.csv"]}),
    )
    .await);
    assert_eq!(e, "table.csv is not a file you sent in this task.");
    assert_nothing_sent(&t, &e).await;

    // The requester cannot name files, here or at home.
    for (conv, turn) in [(t.b.conv, &t.b.turn), (t.a.conv, &t.a.turn)] {
        let res = tool(
            &t.r,
            t.asker,
            conv,
            turn,
            "complete_task",
            json!({"report": "done", "files": [good]}),
        )
        .await;
        assert!(err(&res).starts_with("complete_task works only"), "{res:?}");
        assert_nothing_sent(&t, "requester").await;
    }

    // Too large for an inbound file.
    let big = send(
        &t.r,
        &t.b,
        "big.bin",
        &vec![0u8; ATTACH_IN_FILE_MAX as usize + 1],
    )
    .await;
    let e = err(&complete(&t, &[big]).await);
    assert_eq!(e, format!("{big} is larger than 10 MiB."));
    assert_nothing_sent(&t, &e).await;

    // More than five.
    let mut many = vec![good];
    for i in 0..5 {
        many.push(send(&t.r, &t.b, &format!("{i}.csv"), CSV).await);
    }
    let e = err(&complete(&t, &many).await);
    assert_eq!(e, "A report can carry at most 5 files.");
    assert_nothing_sent(&t, &e).await;

    // Deleted.
    let owner = t.r.h.user("owner@x.io", false).await;
    t.r.h.member(t.r.org, owner, "member", "active").await;
    t.r.h.bind_ws(t.r.ws, owner, "owner").await;
    let (_, tok) = t.r.h.good_session(owner).await;
    let (s, v) =
        t.r.h
            .call(
                &cookie(&tok),
                Method::DELETE,
                &format!("/v1/attachments/{good}"),
                None,
            )
            .await;
    assert_eq!(s, 204, "{v}");
    let e = err(&complete(&t, &[good]).await);
    assert_eq!(e, format!("{good} was deleted."));
    assert_nothing_sent(&t, &e).await;
}

#[tokio::test]
async fn peer_task_file_over_the_storage_quota_keeps_the_task_open() {
    let t = setup().await;
    let src = send(&t.r, &t.b, "big.bin", &vec![7u8; 600 * 1024]).await;
    sqlx::query("UPDATE organizations SET settings = jsonb_set(settings, '{retention}', '{\"attachment_quota_mib\": 1}') WHERE id = $1")
        .bind(t.r.org)
        .execute(t.r.h.pool())
        .await
        .unwrap();
    let e = err(&complete(&t, &[src]).await);
    assert_eq!(
        e,
        "The files could not be sent: the requester has no room for them. Send the report \
         without files, or with fewer or smaller ones."
    );
    assert_nothing_sent(&t, &e).await;
}

/// The asker in the rig's organization, the helper in a second one, linked by a person who can
/// use both workspaces.
async fn cross_setup() -> (Task, Uuid) {
    let r = rig().await;
    let a = r.boot("alpha").await;
    deliver_for(&r, a.conv).await;
    let asker = agent_of(&r, a.conv).await;
    let org_b = r.h.org().await;
    let ws_b = r.h.workspace(org_b).await;
    r.h.member(org_b, r.user, "member", "active").await;
    r.h.bind_ws(ws_b, r.user, "approver").await;
    sqlx::query(
        "UPDATE workspace_access SET role = 'approver' WHERE workspace_id = $1 AND user_id = $2",
    )
    .bind(r.ws)
    .bind(r.user)
    .execute(r.h.pool())
    .await
    .unwrap();
    for org in [r.org, org_b] {
        allow_links(&r, org, true).await;
    }
    let home = Rig {
        org: org_b,
        ws: ws_b,
        h: r.h,
        ..r
    };
    let helper = home.agent("bravo").await;
    let r = Rig {
        org: sqlx::query_scalar("SELECT org_id FROM agents WHERE id = $1")
            .bind(asker)
            .fetch_one(home.h.pool())
            .await
            .unwrap(),
        ws: sqlx::query_scalar("SELECT workspace_id FROM agents WHERE id = $1")
            .bind(asker)
            .fetch_one(home.h.pool())
            .await
            .unwrap(),
        ..home
    };
    let (s, v) = r
        .user_call(
            Method::POST,
            &format!("/v1/agents/{asker}/links"),
            Some(json!({"peer_agent_id": helper, "direction": "both"})),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    let (task, b) = delegate(&r, &a, None).await;
    (
        Task {
            r,
            asker,
            helper,
            task,
            a,
            b,
        },
        org_b,
    )
}

async fn allow_links(r: &Rig, org: Uuid, on: bool) {
    sqlx::query("UPDATE organizations SET settings = jsonb_set(settings, '{agent_links_cross_org}', $2) WHERE id = $1")
        .bind(org)
        .bind(json!({"enabled": on, "partners": null, "governance_gate": true}))
        .execute(r.h.pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn peer_task_cross_org_files_cross_with_the_report_and_are_audited_without_names() {
    let (t, org_b) = cross_setup().await;
    let src = send(&t.r, &t.b, "table.csv", CSV).await;
    // A file of the asking organization is not the helper's to name.
    let theirs = send(&t.r, &t.a, "theirs.csv", CSV).await;
    let e = err(&complete(&t, &[src, theirs]).await);
    assert_eq!(e, format!("{theirs} is not a file you sent in this task."));
    assert_nothing_sent(&t, &e).await;
    finish(&t.r, &t.a).await;
    ok(&complete(&t, &[src]).await);
    let c = &copies(&t.r, t.a.conv).await[0];
    assert_eq!(c.blob_key, format!("attachments/{}/{}", t.r.org, c.id));
    assert_eq!(c.workspace_id, t.r.ws);
    assert_eq!(blob(&t.r, &c.blob_key).await.as_deref(), Some(CSV));
    let (src_org,): (Uuid,) = sqlx::query_as(
        "SELECT w.org_id FROM attachments a JOIN workspaces w ON w.id = a.workspace_id WHERE a.id = $1",
    )
    .bind(src)
    .fetch_one(t.r.h.pool())
    .await
    .unwrap();
    assert_eq!(src_org, org_b);
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT metadata FROM audit_log WHERE action = 'peer_task.cross_org.report'",
    )
    .fetch_all(t.r.h.pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    for m in rows {
        assert_eq!(m["files"], 1, "{m}");
        assert_eq!(m["file_bytes"], CSV.len(), "{m}");
        assert!(!m.to_string().contains("table"), "{m}");
    }
    let d = deliver_syncing(&t.r, &t.a).await;
    assert_eq!(d["attachments"][0]["attachment_id"], json!(c.id));
}

#[tokio::test]
async fn peer_task_cross_org_stop_sends_neither_the_report_nor_the_files() {
    // A withdrawn organization allowance, then a side of the link set to blocked.
    for blocked_link in [false, true] {
        let (t, org_b) = cross_setup().await;
        let src = send(&t.r, &t.b, "table.csv", CSV).await;
        let blobs_before: i64 = sqlx::query_scalar("SELECT count(*) FROM blobs")
            .fetch_one(t.r.h.pool())
            .await
            .unwrap();
        if blocked_link {
            let (link, revision): (Uuid, i64) =
                sqlx::query_as("SELECT id, revision FROM agent_links")
                    .fetch_one(t.r.h.pool())
                    .await
                    .unwrap();
            let (s, v) =
                t.r.user_call(
                    Method::PUT,
                    &format!("/v1/agent-links/{link}/policy"),
                    Some(json!({"agent_id": t.asker, "policy": "blocked", "revision": revision})),
                )
                .await;
            assert_eq!(s, 200, "{v}");
        } else {
            allow_links(&t.r, org_b, false).await;
        }
        let res = complete(&t, &[src]).await;
        let e = err(&res);
        // Blocking a side through its route ends the task there and then.
        assert!(
            e.contains("not sent") || e.contains("already closed"),
            "{e}"
        );
        assert!(copies(&t.r, t.a.conv).await.is_empty());
        assert!(notices(&t.r, t.a.conv, "peer_task_report").await.is_empty());
        assert_eq!(status_of(&t.r, t.task).await, "cancelled");
        let blobs: i64 = sqlx::query_scalar("SELECT count(*) FROM blobs")
            .fetch_one(t.r.h.pool())
            .await
            .unwrap();
        assert_eq!(blobs, blobs_before);
    }
}
