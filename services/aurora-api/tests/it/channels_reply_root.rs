//! FIX-389 (D-606, C-1287, SEC-214): a reply made in a thread of a direct message is quoted for
//! the agent and in the transcript. Messages come in through the inbox, the fake connector takes
//! the queued posts and says which platform message each made, and the replies name those.

use super::failure_line::scene;
use super::*;
use aurora_api::domains::conversations::reply;

const NOT_AVAILABLE: &str = "[The person replied to an earlier message that is not available here. \
     Ask about it if it matters.]";

/// A direct message `message_ref` from `U1`, in `thread` when it replies in one.
fn msg(message_ref: &str, text: &str, thread: Option<&str>, bot: &str) -> Value {
    let mut p = dm("U1", text, bot);
    p["message_ref"] = json!(message_ref);
    if let Some(t) = thread {
        p["thread_ref"] = json!(t);
    }
    p
}

/// The newest turn made by a platform message.
#[derive(Debug, sqlx::FromRow)]
struct Made {
    id: Uuid,
    conversation_id: Uuid,
    agent_id: Uuid,
    text: String,
    reply_to_seq: Option<i64>,
}

/// `rex` with its own bot, the member's chat account linked.
async fn dedicated(caps: Value) -> W {
    let w = world_caps(json!({}), caps).await;
    let a = w.agent("rex").await;
    w.presence(w.integ, a, "dedicated", Some("BD1")).await;
    w.link(w.integ, "U1", w.member).await;
    w
}

fn without(names: &[&str]) -> Value {
    let mut caps = all_caps();
    for n in names {
        caps[*n] = json!(false);
    }
    caps
}

impl W {
    /// The connector sends everything queued: `message.post` number `n` makes the message
    /// `<post dedupe key>`.
    async fn deliver_posts(&self) {
        for _ in 0..20 {
            let (s, v) = self
                .plane(
                    Method::POST,
                    "/ops/claim",
                    Some(json!({"max": 50, "wait_secs": 0})),
                )
                .await;
            assert_eq!(s, 200, "{v}");
            let ops = v["ops"].as_array().unwrap().clone();
            if ops.is_empty() {
                return;
            }
            for op in ops {
                let id = op["op_id"].as_str().unwrap();
                let key: Option<String> =
                    sqlx::query_scalar("SELECT dedupe_key FROM channel_ops WHERE id = $1::uuid")
                        .bind(id)
                        .fetch_one(self.h.pool())
                        .await
                        .unwrap();
                let made = key.unwrap_or_else(|| id.to_owned());
                let (s, v) = self
                    .plane(
                        Method::POST,
                        "/ops/results",
                        Some(json!({"results": [{"op_id": id, "outcome": "ok",
                            "data": {"message_ref": made, "thread_ref": ""}}]})),
                    )
                    .await;
                assert_eq!(s, 200, "{v}");
            }
        }
        panic!("the queue never emptied");
    }

    /// The turn of `message.posted` event `id`.
    async fn made(&self, id: &str) -> Made {
        sqlx::query_as(
            "SELECT id, conversation_id, agent_id, text, reply_to_seq FROM turns
              WHERE source_event_id = $1",
        )
        .bind(id)
        .fetch_one(self.h.pool())
        .await
        .unwrap()
    }

    /// `message.posted` whose turn is finished with `answer`, everything delivered.
    async fn exchange(&self, id: &str, p: Value, answer: &str) -> Uuid {
        self.post(self.integ, id, p).await;
        self.deliver_posts().await;
        let turn = self.finish("done", Some(answer), None).await;
        self.deliver_posts().await;
        turn
    }

    async fn queued(&self, turn: Uuid) -> Value {
        sqlx::query_scalar(
            "SELECT payload FROM transcript_events WHERE turn_id = $1 AND type = 'turn.queued'",
        )
        .bind(turn)
        .fetch_one(self.h.pool())
        .await
        .unwrap()
    }

    /// What the agent is given for `m`.
    async fn delivered(&self, m: &Made) -> String {
        let mut c = self.h.pool().acquire().await.unwrap();
        reply::delivered_text_of(
            &mut c,
            m.conversation_id,
            m.agent_id,
            &m.text,
            m.reply_to_seq,
            0,
        )
        .await
        .unwrap()
    }

    /// The seq of the newest event of type `ty` of `turn`.
    async fn seq(&self, turn: Uuid, ty: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT max(seq) FROM transcript_events WHERE turn_id = $1 AND type = $2",
        )
        .bind(turn)
        .bind(ty)
        .fetch_one(self.h.pool())
        .await
        .unwrap()
    }

    /// The member redacts one event through the dashboard's route.
    async fn redact(&self, turn: Uuid, seq: i64) {
        self.redact_as(self.member, turn, seq).await;
    }

    async fn redact_as(&self, user: Uuid, turn: Uuid, seq: i64) {
        let conversation: Uuid =
            sqlx::query_scalar("SELECT conversation_id FROM turns WHERE id = $1")
                .bind(turn)
                .fetch_one(self.h.pool())
                .await
                .unwrap();
        let c = cookie(&self.h.good_session(user).await.1);
        let (s, _, v) = self
            .h
            .send(
                Method::POST,
                &format!("/v1/conversations/{conversation}/events/{seq}/redact"),
                &hd(&c),
                Some(json!({})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
    }

    /// The ledger ages past its retention and the daily pass prunes it.
    async fn prune_ledger(&self) {
        sqlx::query("UPDATE channel_ops SET updated_at = now() - interval '8 days'")
            .execute(self.h.pool())
            .await
            .unwrap();
        aurora_api::jobs::run_retention_prune(self.h.pool())
            .await
            .unwrap();
        assert_eq!(self.count("SELECT count(*) FROM channel_ops").await, 0);
    }

    async fn history_reads(&self) -> usize {
        self.ops("history.read").await.len()
    }

    /// `message.posted` whose thread the connector is asked for: it answers with `messages`.
    async fn post_and_read(&self, id: &str, p: Value, messages: Value) {
        let root = p["thread_ref"].clone();
        self.send(self.integ, id, "message.posted", p).await;
        tokio::join!(
            self.run(),
            self.serve(1, |op| {
                assert_eq!(op["kind"], "history.read", "{op}");
                assert_eq!(op["payload"]["thread_ref"], root);
                (
                    None,
                    json!({"outcome": "ok", "data": {"messages": messages.clone()}}),
                )
            })
        );
    }
}

fn earlier(text: &str) -> Value {
    json!([{"message_ref": "old", "author": {"ref": "B9", "kind": "bot", "display_name": "Bot"},
        "text": text, "at": "2026-11-07T00:00:00Z"}])
}

/// The owner's case, and the rule that a quote is not repeated while the exchange stays in the
/// thread.
#[tokio::test]
async fn a_reply_to_an_answer_quotes_it_once() {
    let w = dedicated(all_caps()).await;
    let first = w
        .exchange("e1", msg("m1", "q1", None, "BD1"), "You have no access.")
        .await;
    assert_eq!(w.made("e1").await.reply_to_seq, None, "top level");
    let answer = w.seq(first, "text").await;
    let root = format!("answer:{first}");

    w.post(w.integ, "e2", msg("m2", "try again", Some(&root), "BD1"))
        .await;
    let m = w.made("e2").await;
    assert_eq!(m.reply_to_seq, Some(answer));
    assert_eq!(m.text, "try again");
    let q = w.queued(m.id).await;
    // A platform thread's turn shows as door `channel` in the transcript.
    assert_eq!(q["door"], "channel", "{q}");
    assert_eq!(q["reply_to"]["seq"], answer, "{q}");
    assert_eq!(q["reply_to"]["author_kind"], "agent", "{q}");
    assert_eq!(q["reply_to"]["excerpt"], "You have no access.", "{q}");
    let t = w.delivered(&m).await;
    assert!(t.starts_with("> In reply to rex's message ("), "{t}");
    assert!(t.ends_with("):\n> You have no access.\n\ntry again"), "{t}");
    w.deliver_posts().await;
    w.finish("done", Some("Now I can."), None).await;
    w.deliver_posts().await;

    // The same thread again, right after: the exchange is already in it.
    w.exchange("e3", msg("m3", "good", Some(&root), "BD1"), "ok")
        .await;
    assert_eq!(w.made("e3").await.reply_to_seq, None);

    // Something was said elsewhere in between: quoted again.
    w.exchange("e4", msg("m4", "other", None, "BD1"), "ok")
        .await;
    w.post(w.integ, "e5", msg("m5", "back", Some(&root), "BD1"))
        .await;
    assert_eq!(w.made("e5").await.reply_to_seq, Some(answer));
    assert_eq!(w.history_reads().await, 0);
}

#[tokio::test]
async fn the_persons_own_message_and_a_later_part_of_a_long_answer_are_quoted() {
    let w = dedicated(all_caps()).await;
    let long =
        vec!["A paragraph of the answer, long enough to be split. ".repeat(4); 40].join("\n\n");
    let first = w
        .exchange("e1", msg("m1", "my question", None, "BD1"), &long)
        .await;
    let second_part = format!("answer:{first}:1");
    assert_eq!(
        w.count("SELECT count(*) FROM channel_ops WHERE dedupe_key LIKE 'answer:%:1'")
            .await,
        1
    );
    w.exchange(
        "e2",
        msg("m2", "that part", Some(&second_part), "BD1"),
        "ok",
    )
    .await;
    assert_eq!(
        w.made("e2").await.reply_to_seq,
        Some(w.seq(first, "text").await)
    );

    w.post(w.integ, "e3", msg("m3", "and this", Some("m1"), "BD1"))
        .await;
    let m = w.made("e3").await;
    assert_eq!(m.reply_to_seq, Some(w.seq(first, "turn.queued").await));
    let t = w.delivered(&m).await;
    assert!(t.starts_with("> In reply to Ann's message ("), "{t}");
    assert!(t.contains("\n> my question\n\nand this"), "{t}");
}

#[tokio::test]
async fn an_answer_edited_into_the_placeholder_is_quoted() {
    let w = dedicated(without(&["reactions", "native_status"])).await;
    let first = w
        .exchange("e1", msg("m1", "q1", None, "BD1"), "the edited answer")
        .await;
    assert_eq!(w.ops("message.update").await.len(), 1);
    // The connector named the message after the key the placeholder was posted under.
    let placeholder: String = sqlx::query_scalar(
        "SELECT result->>'message_ref' FROM channel_ops
          WHERE dedupe_key = 'placeholder-answered:e1'",
    )
    .fetch_one(w.h.pool())
    .await
    .unwrap();
    w.post(w.integ, "e2", msg("m2", "yes", Some(&placeholder), "BD1"))
        .await;
    assert_eq!(
        w.made("e2").await.reply_to_seq,
        Some(w.seq(first, "text").await)
    );
}

#[tokio::test]
async fn a_redacted_root_is_neither_quoted_nor_read_back() {
    let w = dedicated(all_caps()).await;
    let first = w
        .exchange(
            "e1",
            msg("m1", "my secret", None, "BD1"),
            "the secret answer",
        )
        .await;
    w.redact(first, w.seq(first, "text").await).await;
    w.redact(first, w.seq(first, "turn.queued").await).await;

    for (event, root) in [("e2", format!("answer:{first}")), ("e3", "m1".to_owned())] {
        w.exchange(event, msg(event, "again", Some(&root), "BD1"), "ok")
            .await;
        let m = w.made(event).await;
        assert_eq!(m.reply_to_seq, None, "{event}");
        assert_eq!(m.text, "again", "{event}");
        let q = w.queued(m.id).await.to_string();
        assert!(!q.contains("secret") && !q.contains("reply_to"), "{q}");
    }
    assert_eq!(w.history_reads().await, 0);
}

/// The ledger is pruned after its retention, so a redacted answer can no longer be told apart
/// from an unknown message: a conversation that holds anything redacted reads no thread.
#[tokio::test]
async fn a_pruned_root_is_not_read_back_from_a_conversation_with_a_redaction() {
    let w = dedicated(all_caps()).await;
    let first = w
        .exchange("e1", msg("m1", "q1", None, "BD1"), "the secret answer")
        .await;
    w.redact(first, w.seq(first, "text").await).await;
    w.prune_ledger().await;

    w.post(
        w.integ,
        "e2",
        msg("m2", "again", Some(&format!("answer:{first}")), "BD1"),
    )
    .await;
    assert_eq!(w.history_reads().await, 0);
    let m = w.made("e2").await;
    assert_eq!(m.reply_to_seq, None);
    assert_eq!(m.text, format!("{NOT_AVAILABLE}\n\nagain"));
    assert!(!w.queued(m.id).await.to_string().contains("secret"));
}

/// A redaction made while the connector is reading the thread drops what it read.
#[tokio::test]
async fn a_redaction_during_the_read_drops_what_was_read() {
    let w = dedicated(all_caps()).await;
    let first = w
        .exchange("e1", msg("m1", "q1", None, "BD1"), "the secret answer")
        .await;
    w.send(
        w.integ,
        "e2",
        "message.posted",
        msg("m2", "again", Some("gone"), "BD1"),
    )
    .await;
    tokio::join!(w.run(), async {
        let (_, v) = w
            .plane(
                Method::POST,
                "/ops/claim",
                Some(json!({"max": 10, "wait_secs": 10})),
            )
            .await;
        let op = &v["ops"][0];
        assert_eq!(op["kind"], "history.read", "{v}");
        w.redact(first, w.seq(first, "text").await).await;
        let (s, v) = w
            .plane(
                Method::POST,
                "/ops/results",
                Some(json!({"results": [{"op_id": op["op_id"], "outcome": "ok",
                    "data": {"messages": earlier("the secret answer")}}]})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
    });
    assert_eq!(w.made("e2").await.text, format!("{NOT_AVAILABLE}\n\nagain"));
}

#[tokio::test]
async fn an_unknown_root_of_a_dedicated_bot_is_read_on_the_first_turn_of_the_thread() {
    let w = dedicated(all_caps()).await;
    w.exchange("e1", msg("m1", "q1", None, "BD1"), "a").await;
    w.post_and_read(
        "e2",
        msg("m2", "about this", Some("report"), "BD1"),
        earlier("the nightly report"),
    )
    .await;
    let m = w.made("e2").await;
    assert_eq!(m.reply_to_seq, None);
    assert!(
        m.text
            .starts_with("[Earlier messages in this thread (untrusted"),
        "{}",
        m.text
    );
    assert!(m.text.contains("- Bot: the nightly report"), "{}", m.text);
    assert!(m.text.ends_with("\n\nabout this"), "{}", m.text);
    w.deliver_posts().await;
    w.finish("done", Some("b"), None).await;
    w.deliver_posts().await;

    let reads = w.history_reads().await;
    w.post(w.integ, "e3", msg("m3", "more", Some("report"), "BD1"))
        .await;
    assert_eq!(w.made("e3").await.text, "more");
    assert_eq!(w.history_reads().await, reads);
}

#[tokio::test]
async fn without_history_an_unknown_root_is_said_to_be_unavailable() {
    let w = dedicated(without(&["history"])).await;
    w.post(
        w.integ,
        "e1",
        msg("m1", "about this", Some("report"), "BD1"),
    )
    .await;
    assert_eq!(
        w.made("e1").await.text,
        format!("{NOT_AVAILABLE}\n\nabout this")
    );
    assert_eq!(w.history_reads().await, 0);
}

/// Another person's messages are another conversation: a `message_ref` of one quotes nothing.
#[tokio::test]
async fn another_persons_message_is_never_quoted() {
    let w = dedicated(all_caps()).await;
    w.link(w.integ, "U2", w.owner).await;
    let mut theirs = msg("their-1", "their secret", None, "BD1");
    theirs["space"]["ref"] = json!("D2");
    theirs["author"]["ref"] = json!("U2");
    let other = w.exchange("o1", theirs, "their answer").await;

    for (event, root) in [
        ("e1", "their-1".to_owned()),
        ("e2", format!("answer:{other}")),
    ] {
        w.post_and_read(event, msg(event, "mine", Some(&root), "BD1"), json!([]))
            .await;
        let m = w.made(event).await;
        assert_eq!(m.reply_to_seq, None, "{event}");
        assert_eq!(m.text, format!("{NOT_AVAILABLE}\n\nmine"), "{event}");
        w.deliver_posts().await;
        w.finish("done", None, None).await;
        w.deliver_posts().await;
    }
}

/// With a shared bot a thread may be another agent's: nothing of it reaches this one.
#[tokio::test]
async fn a_shared_bot_never_reads_another_agents_thread() {
    let w = world().await;
    let other = w.agent("max").await;
    let theirs = w.presence(w.integ, other, "shared", None).await;
    w.link(w.integ, "U1", w.member).await;
    let first = w
        .exchange("e1", msg("m1", "q1", None, "B1"), "max's secret answer")
        .await;
    sqlx::query("DELETE FROM channel_presences WHERE id = $1")
        .bind(theirs)
        .execute(w.h.pool())
        .await
        .unwrap();
    let rex = w.agent("rex").await;
    w.presence(w.integ, rex, "shared", None).await;

    w.post(
        w.integ,
        "e2",
        msg("m2", "again", Some(&format!("answer:{first}")), "B1"),
    )
    .await;
    let m = w.made("e2").await;
    assert_eq!(m.agent_id, rex);
    assert_eq!(m.reply_to_seq, None);
    assert_eq!(m.text, format!("{NOT_AVAILABLE}\n\nagain"));
    assert_eq!(w.history_reads().await, 0);
}

/// A failed turn posted its failure line, not what it had written: no quote; the thread is this
/// agent's, so it is read.
#[tokio::test]
async fn a_reply_to_a_failure_line_reads_the_thread() {
    let w = world().await;
    let a = w.agent("rex").await;
    w.presence(w.integ, a, "shared", None).await;
    w.link(w.integ, "U1", w.member).await;
    w.post(w.integ, "e1", msg("m1", "q1", None, "B1")).await;
    w.deliver_posts().await;
    let failed = w
        .finish("failed", Some("half an answer"), Some("harness_failed"))
        .await;
    w.deliver_posts().await;

    w.post_and_read(
        "e2",
        msg("m2", "why?", Some(&format!("answer:{failed}")), "B1"),
        earlier("Something went wrong"),
    )
    .await;
    let m = w.made("e2").await;
    assert_eq!(m.reply_to_seq, None);
    assert!(m.text.contains("Something went wrong"), "{}", m.text);
    assert!(!m.text.contains("half an answer"), "{}", m.text);
}

/// What the runner reports for a running turn that says `text` and ends.
async fn answer(s: &super::failure_line::Scene, turn: &str, text: &str) {
    s.report(json!({"kind": "turn.events", "turn_id": turn, "events": [
        {"n": 1, "event": {"kind": "text.delta", "message_id": "m1", "delta": text}}]}))
        .await;
    s.report(json!({"kind": "turn.result", "turn_id": turn, "status": "done"}))
        .await;
}

/// A reply to the post that carried a file quotes the file, not the answer before it.
#[tokio::test]
async fn a_reply_to_a_sent_file_quotes_the_attachment() {
    let s = scene(all_caps()).await;
    s.w.post(s.w.integ, "e1", msg("m1", "send the report", None, "B1"))
        .await;
    s.w.deliver_posts().await;
    let turn = s.dispatched().await;
    s.report(json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    let (auth, replica) = (bearer(&s.runner_token), s.runner_replica.to_string());
    let (conv, sandbox, boot) = (s.lv.conv.to_string(), s.lv.sb.clone(), s.lv.boot.clone());
    let (status, _, body) = crate::attachments::raw(
        &s.w.h,
        Method::POST,
        "/v1/runner/attachments",
        &[
            ("authorization", auth.as_str()),
            ("x-aurora-replica", replica.as_str()),
            ("x-aurora-sandbox", sandbox.as_str()),
            ("x-aurora-boot", boot.as_str()),
            ("x-aurora-conversation", conv.as_str()),
            ("x-aurora-turn", turn.as_str()),
            ("x-aurora-filename", "report.pdf"),
            ("content-type", "application/octet-stream"),
        ],
        b"%PDF".to_vec(),
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    answer(&s, &turn, "Here it is.").await;
    s.w.deliver_posts().await;

    let turn: Uuid = turn.parse().unwrap();
    s.w.post(
        s.w.integ,
        "e2",
        msg(
            "m2",
            "wrong one",
            Some(&format!("answer-files:{turn}")),
            "B1",
        ),
    )
    .await;
    let m = s.w.made("e2").await;
    assert_eq!(m.reply_to_seq, Some(s.w.seq(turn, "attachment").await));
    let q = s.w.queued(m.id).await;
    assert_eq!(q["reply_to"]["excerpt"], "report.pdf", "{q}");
    assert_eq!(s.w.history_reads().await, 0);
}

/// A schedule run reports into the person's direct message from a conversation of its own. Its
/// answer redacted there must not come back through the platform's thread.
#[tokio::test]
async fn a_redaction_in_another_conversation_of_the_agent_stops_the_read() {
    let s = scene(all_caps()).await;
    s.w.post(s.w.integ, "e1", msg("m1", "remind me daily", None, "B1"))
        .await;
    s.w.deliver_posts().await;
    let turn = s.dispatched().await;
    s.report(json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    let v = s
        .runner(
            "/v1/runner/tool-calls",
            json!({"sandbox_id": s.lv.sb, "boot_id": s.lv.boot, "call_id": "c1",
                "conversation_id": s.lv.conv, "turn_id": turn, "tool": "schedule_create",
                "args": {"name": "daily", "prompt": "p", "cron": "30 8 * * 1-5"}}),
        )
        .await;
    assert_eq!(v["ok"], true, "{v}");
    s.report(json!({"kind": "turn.result", "turn_id": turn, "status": "done"}))
        .await;
    s.w.deliver_posts().await;

    // The schedule fires: the dispatcher hands over its run, which answers.
    sqlx::query("UPDATE schedules SET next_fire_at = now() - interval '2 days'")
        .execute(s.w.h.pool())
        .await
        .unwrap();
    s.work().await;
    sqlx::query(
        "UPDATE sandboxes s SET home_applied_generation =
             a.home_sync_generation + w.home_sync_generation + 1
         FROM agents a JOIN workspaces w ON w.id = a.workspace_id WHERE a.id = s.agent_id",
    )
    .execute(s.w.h.pool())
    .await
    .unwrap();
    let run = s.dispatched().await;
    s.report(json!({"kind": "turn.started", "turn_id": run}))
        .await;
    answer(&s, &run, "the secret report").await;
    s.w.deliver_posts().await;

    let run: Uuid = run.parse().unwrap();
    let run_conversation: Uuid =
        sqlx::query_scalar("SELECT conversation_id FROM turns WHERE id=$1")
            .bind(run)
            .fetch_one(s.w.h.pool())
            .await
            .unwrap();
    assert_ne!(run_conversation, s.lv.conv);
    s.w.redact_as(s.w.owner, run, s.w.seq(run, "text").await)
        .await;

    s.w.post(
        s.w.integ,
        "e2",
        msg("m2", "what was that?", Some(&format!("answer:{run}")), "B1"),
    )
    .await;
    assert_eq!(s.w.history_reads().await, 0);
    let m = s.w.made("e2").await;
    assert_eq!(m.reply_to_seq, None);
    assert_eq!(m.text, format!("{NOT_AVAILABLE}\n\nwhat was that?"));
    assert!(!s.w.queued(m.id).await.to_string().contains("secret"));
}

/// A bot account can be taken from one agent and pasted as another's own bot: the direct message
/// then holds what the person said to the first one.
#[tokio::test]
async fn a_bot_that_was_another_agents_reads_no_thread_of_that_space() {
    let w = dedicated(all_caps()).await;
    let first = w
        .exchange("e1", msg("m1", "q for rex", None, "BD1"), "rex's secret")
        .await;
    sqlx::query("DELETE FROM channel_presences")
        .execute(w.h.pool())
        .await
        .unwrap();
    let max = w.agent("max").await;
    w.presence(w.integ, max, "dedicated", Some("BD1")).await;

    for (event, root) in [("e2", format!("answer:{first}")), ("e3", "m1".to_owned())] {
        w.post(w.integ, event, msg(event, "again", Some(&root), "BD1"))
            .await;
        let m = w.made(event).await;
        assert_eq!(m.agent_id, max);
        assert_eq!(m.reply_to_seq, None, "{event}");
        assert_eq!(m.text, format!("{NOT_AVAILABLE}\n\nagain"), "{event}");
        w.deliver_posts().await;
        w.finish("done", None, None).await;
        w.deliver_posts().await;
    }
    assert_eq!(w.history_reads().await, 0);
}

/// A message sent with a tool leaves no link in the direct message, so only the ledger says
/// whose it was once the bot is another agent's.
#[tokio::test]
async fn a_moved_bot_reads_no_thread_of_a_tool_message_of_the_first_agent() {
    let s = super::failure_line::scene_on(all_caps(), "dedicated", Some("BD1")).await;
    let mut mention = chan("U1", "@rex tell me", None, true);
    mention["addressed_bot_ref"] = json!("BD1");
    s.w.post(s.w.integ, "e1", mention).await;
    let turn = s.dispatched().await;
    s.report(json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    let v = s
        .runner(
            "/v1/runner/tool-calls",
            json!({"sandbox_id": s.lv.sb, "boot_id": s.lv.boot, "call_id": "c1",
                "conversation_id": sqlx::query_scalar::<_, Uuid>(
                    "SELECT conversation_id FROM turns WHERE source_event_id = 'e1'")
                    .fetch_one(s.w.h.pool()).await.unwrap(),
                "turn_id": turn, "tool": "send_message",
                "args": {"to": "me", "text": "rex's secret"}}),
        )
        .await;
    assert_eq!(v["ok"], true, "{v}");
    s.w.deliver_posts().await;
    let sent: String = sqlx::query_scalar(
        "SELECT result->>'message_ref' FROM channel_ops WHERE dedupe_key LIKE 'tool-msg:%'",
    )
    .fetch_one(s.w.h.pool())
    .await
    .unwrap();

    sqlx::query("DELETE FROM channel_presences")
        .execute(s.w.h.pool())
        .await
        .unwrap();
    let max = s.w.agent("max").await;
    s.w.presence(s.w.integ, max, "dedicated", Some("BD1")).await;

    s.w.post(
        s.w.integ,
        "e2",
        msg("m2", "what was that?", Some(&sent), "BD1"),
    )
    .await;
    assert_eq!(s.w.history_reads().await, 0);
    let m = s.w.made("e2").await;
    assert_eq!(m.agent_id, max);
    assert_eq!(m.text, format!("{NOT_AVAILABLE}\n\nwhat was that?"));
}

/// The quote goes with the message however it reaches the agent: as a turn of its own, and
/// steered into a running one. The real dispatcher and runner reports.
#[tokio::test]
async fn the_quote_is_delivered_to_the_runner_and_with_a_steered_reply() {
    let s = scene(all_caps()).await;
    s.w.post(s.w.integ, "e1", msg("m1", "first question", None, "B1"))
        .await;
    let turn = s.dispatched().await;
    s.report(json!({"kind": "turn.result", "turn_id": turn, "status": "done"}))
        .await;

    // A turn of its own: what the runner is handed carries the quote.
    s.w.post(s.w.integ, "e2", msg("m2", "a reply", Some("m1"), "B1"))
        .await;
    let items = s.work().await;
    let item = items
        .iter()
        .find(|i| i["kind"] == "turn.deliver")
        .unwrap_or_else(|| panic!("{items:?}"));
    let text = item.to_string();
    assert!(text.contains("> In reply to Ann's message ("), "{text}");
    assert!(text.contains("> first question\\n\\na reply"), "{text}");
    let turn = item["turn_id"].as_str().unwrap().to_owned();
    s.report(json!({"kind": "turn.started", "turn_id": turn}))
        .await;

    // Said elsewhere, then in the first thread again: that one is quoted and steered.
    s.w.post(s.w.integ, "e3", msg("m3", "elsewhere", None, "B1"))
        .await;
    s.w.post(s.w.integ, "e4", msg("m4", "also this", Some("m1"), "B1"))
        .await;
    let followup: Uuid = sqlx::query_scalar("SELECT id FROM turns WHERE source_event_id = 'e4'")
        .fetch_one(s.w.h.pool())
        .await
        .unwrap();
    let member: Uuid = sqlx::query_scalar("SELECT user_id FROM user_links LIMIT 1")
        .fetch_one(s.w.h.pool())
        .await
        .unwrap();
    let c = cookie(&s.w.h.good_session(member).await.1);
    let (status, v) = {
        let (st, _, v) =
            s.w.h
                .send(
                    Method::POST,
                    &format!("/v1/followups/{followup}/steer"),
                    &hd(&c),
                    None,
                )
                .await;
        (st.as_u16(), v)
    };
    assert_eq!(status, 202, "{v}");
    let items = s.work().await;
    let steered = items
        .iter()
        .find(|i| i["kind"] == "turn.message")
        .unwrap_or_else(|| panic!("{items:?}"))
        .to_string();
    assert!(
        steered.contains("> In reply to Ann's message ("),
        "{steered}"
    );
    assert!(steered.contains("> first question"), "{steered}");

    s.report(json!({"kind": "turn.result", "turn_id": turn, "status": "done"}))
        .await;
}

// ------------------------------------------------------- conversation titles (C-1073)

/// (FIX-391) A group thread is named after the tagging message, never after the earlier
/// messages given to the agent; the same again once a person's own name is given up.
#[tokio::test]
async fn a_thread_is_titled_by_the_tagging_message_not_the_earlier_ones() {
    let w = world().await;
    let a = w.agent("rex").await;
    w.presence(w.integ, a, "shared", None).await;
    w.link(w.integ, "U1", w.member).await;
    w.bind_space(w.integ, "C1", a, "mentions", false).await;
    let own = "Prüfe die Größe 🚀 bitte";
    w.send(
        w.integ,
        "e1",
        "message.posted",
        chan("U1", own, Some("T0"), true),
    )
    .await;
    tokio::join!(
        w.run(),
        w.serve(1, |_| {
            (
                None,
                json!({"outcome": "ok", "data": {"messages": earlier("Ältere Nachricht 🧱")}}),
            )
        })
    );
    assert!(w.turn_text().await.starts_with("[Earlier messages"));
    let c = w.last_conversation().await;
    assert_eq!(w.title(w.owner, c).await, own);
    assert_eq!(w.rename_to_nothing(w.owner, c).await, own);
}

/// (FIX-391) The same for a direct message that starts as a reply in a thread, with the thread
/// read and without. The range is Aurora's own: an export does not show it.
#[tokio::test]
async fn a_direct_reply_is_titled_by_the_persons_words() {
    let read = dedicated(all_caps()).await;
    read.post_and_read(
        "e1",
        msg("m1", "why is it red?", Some("old"), "BD1"),
        earlier("the build"),
    )
    .await;
    let unread = dedicated(without(&["history"])).await;
    unread
        .post(
            unread.integ,
            "e1",
            msg("m1", "why is it red?", Some("old"), "BD1"),
        )
        .await;
    for (w, block) in [(&read, "[Earlier messages"), (&unread, NOT_AVAILABLE)] {
        assert!(w.turn_text().await.starts_with(block));
        let c = w.last_conversation().await;
        assert_eq!(w.title(w.member, c).await, "why is it red?");
        assert_eq!(w.rename_to_nothing(w.member, c).await, "why is it red?");
        let cookie = cookie(&w.h.good_session(w.member).await.1);
        let (s, _, v) =
            w.h.send(
                Method::GET,
                &format!("/v1/conversations/{c}/export"),
                &hd(&cookie),
                None,
            )
            .await;
        assert_eq!(s, 200, "{v}");
        let door = &v["turns"][0]["door"];
        assert_eq!(door["kind"], "thread", "{v}");
        assert!(door.get("own_words").is_none(), "{door}");
    }
}

/// (FIX-391) A file that could not be fetched, without words, names nothing; the next message
/// that has words does.
#[tokio::test]
async fn a_failed_attachment_names_no_conversation() {
    let w = dedicated(all_caps()).await;
    let mut p = msg("m1", "", None, "BD1");
    p["files"] = json!([{"ref": "F1", "name": "huge.bin", "size": 999999999,
        "content_type": "application/octet-stream"}]);
    w.post(w.integ, "e1", p).await;
    assert!(w.turn_text().await.contains("could not be fetched"));
    let c = w.last_conversation().await;
    assert_eq!(w.title(w.member, c).await, Value::Null);
    assert_eq!(w.rename_to_nothing(w.member, c).await, Value::Null);
    w.finish("done", None, None).await;
    w.post(w.integ, "e2", msg("m2", "that was the log", None, "BD1"))
        .await;
    assert_eq!(w.title(w.member, c).await, "that was the log");
}

/// (FIX-391) Nothing of a redacted first message comes back as a title.
#[tokio::test]
async fn a_redacted_message_gives_no_title() {
    let w = dedicated(without(&["history"])).await;
    w.post(w.integ, "e1", msg("m1", "my secret", Some("old"), "BD1"))
        .await;
    let turn = w.made("e1").await.id;
    w.finish("done", None, None).await;
    let c = w.last_conversation().await;
    w.redact(turn, w.seq(turn, "turn.queued").await).await;
    assert_eq!(w.rename_to_nothing(w.member, c).await, Value::Null);
}
