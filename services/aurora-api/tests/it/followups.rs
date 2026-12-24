#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! FIX-225 (D-469, D-470, C-1152..C-1156, SEC-152): a follow-up waits for a person; Steer, Edit and
//! Cancel through the API with the authority and race rules of SEC-152. A fake runner (`hosted.rs`'s
//! rig) drives a real hosted turn on the `fake` harness, which steers.

use crate::common::*;
use crate::hosted::{Live, Rig, rig};
use aurora_api::domains::conversations::service;
use aurora_db::repo::conversations as convs;
use aurora_db::repo::turns;
use http::Method;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

struct Who {
    id: Uuid,
    cookie: String,
}

async fn person(r: &Rig, email: &str, ws_role: Option<&str>) -> Who {
    let id = r.h.user(email, false).await;
    r.h.member(r.org, id, "member", "active").await;
    if let Some(role) = ws_role {
        r.h.bind_ws(r.ws, id, role).await;
    }
    let (_, tok) = r.h.good_session(id).await;
    Who {
        id,
        cookie: cookie(&tok),
    }
}

struct W {
    r: Rig,
    lv: Live,
    /// The follow-ups' author: the rig's own member.
    a: Who,
    /// Another member of the workspace.
    b: Who,
    /// An owner of the workspace.
    owner: Who,
    /// In the organization, but not in the workspace.
    stranger: Who,
    /// The conversation whose turn is running.
    conv: Uuid,
    turn: Uuid,
}

fn ev(n: u64, kind: &str, data: Value) -> Value {
    let mut e = data;
    e["kind"] = json!(kind);
    json!({"n": n, "event": e})
}

/// A hosted agent on the `fake` harness (it steers), a running turn, and the people around it.
/// `shared`: the turn runs in an `api` conversation every member sees; otherwise in `a`'s direct one.
async fn world(shared: bool) -> W {
    let r = rig().await;
    let lv = r.boot("fup").await;
    let a_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'm@x.io'")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let a = Who {
        id: a_id,
        cookie: r.cookie.clone(),
    };
    let b = person(&r, "b@x.io", Some("member")).await;
    let owner = person(&r, "owner@x.io", Some("owner")).await;
    let stranger = person(&r, "stranger@x.io", None).await;
    let mut conv = lv.conv;
    let d = r.deliver().await;
    let mut turn: Uuid = d["turn_id"].as_str().unwrap().parse().unwrap();
    r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
        .await;
    if shared {
        // End the direct conversation's first turn and run the next one in a shared conversation.
        r.report(
            &lv,
            json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
        )
        .await;
        let (_, key) = r.h.api_key(a.id, r.org, Some(r.ws), false).await;
        let (s, _, v) =
            r.h.send(
                Method::POST,
                &format!("/v1/agents/{}/conversations", lv.agent),
                &[("authorization", &bearer(&key)), ("origin", ORIGIN)],
                Some(json!({"external_ref": "fup-shared"})),
            )
            .await;
        assert_eq!(s, 201, "{v}");
        conv = v["id"].as_str().unwrap().parse().unwrap();
        let (s, v) =
            r.h.call(
                &a.cookie,
                Method::POST,
                &format!("/v1/conversations/{conv}/messages"),
                Some(json!({"text": "go"})),
            )
            .await;
        assert_eq!(s, 202, "{v}");
        let d = r.deliver().await;
        turn = d["turn_id"].as_str().unwrap().parse().unwrap();
        r.report(&lv, json!({"kind": "turn.started", "turn_id": turn}))
            .await;
    }
    W {
        r,
        lv,
        a,
        b,
        owner,
        stranger,
        conv,
        turn,
    }
}

impl W {
    async fn call(&self, who: &Who, m: Method, uri: &str, body: Option<Value>) -> (u16, Value) {
        self.r.h.call(&who.cookie, m, uri, body).await
    }

    /// `who` sends a message while the turn runs: a follow-up. Returns its id.
    async fn followup(&self, who: &Who, text: &str) -> Uuid {
        let (s, v) = self
            .call(
                who,
                Method::POST,
                &format!("/v1/conversations/{}/messages", self.conv),
                Some(json!({"text": text})),
            )
            .await;
        assert_eq!(s, 202, "{v}");
        assert_eq!(v["followup"]["status"], "joining", "{v}");
        v["followup"]["id"].as_str().unwrap().parse().unwrap()
    }

    async fn steer(&self, who: &Who, id: Uuid) -> (u16, Value) {
        self.call(
            who,
            Method::POST,
            &format!("/v1/followups/{id}/steer"),
            None,
        )
        .await
    }

    async fn cancel(&self, who: &Who, id: Uuid) -> (u16, Value) {
        self.call(
            who,
            Method::POST,
            &format!("/v1/followups/{id}/cancel"),
            None,
        )
        .await
    }

    async fn edit(&self, who: &Who, id: Uuid, text: &str) -> (u16, Value) {
        self.call(
            who,
            Method::PATCH,
            &format!("/v1/followups/{id}"),
            Some(json!({"text": text})),
        )
        .await
    }

    async fn list(&self, who: &Who) -> (u16, Value) {
        self.call(
            who,
            Method::GET,
            &format!("/v1/conversations/{}/followups", self.conv),
            None,
        )
        .await
    }

    /// What the runner is handed: the `turn.message` items of one poll.
    async fn steered(&self) -> Vec<Value> {
        self.r
            .work()
            .await
            .into_iter()
            .filter(|i| i["kind"] == "turn.message")
            .collect()
    }

    async fn row(&self, id: Uuid) -> (String, String, bool, bool, Option<String>) {
        sqlx::query_as(
            "SELECT status, text, steer_requested_at IS NOT NULL, steer_delivered_at IS NOT NULL, steer_error
             FROM turns WHERE id = $1",
        )
        .bind(id)
        .fetch_one(self.r.h.pool())
        .await
        .unwrap()
    }

    async fn count_events(&self, ty: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM transcript_events WHERE conversation_id = $1 AND type = $2",
        )
        .bind(self.conv)
        .bind(ty)
        .fetch_one(self.r.h.pool())
        .await
        .unwrap()
    }

    async fn finish(&self) -> String {
        self.r
            .report(
                &self.lv,
                json!({"kind": "turn.result", "turn_id": self.turn, "status": "done"}),
            )
            .await
    }

    async fn promoted_turns(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM turns WHERE conversation_id = $1 AND role = 'turn' AND status IN ('queued','dispatched')",
        )
        .bind(self.conv)
        .fetch_one(self.r.h.pool())
        .await
        .unwrap()
    }
}

fn flags(c: &Value) -> (bool, bool, bool, bool) {
    (
        c["steer"].as_bool().unwrap(),
        c["send_now"].as_bool().unwrap(),
        c["edit"].as_bool().unwrap(),
        c["cancel"].as_bool().unwrap(),
    )
}

// ---- C-1153: a follow-up waits -------------------------------------------------------------

#[tokio::test]
async fn a_follow_up_waits_until_steer_is_clicked_then_joins_and_is_handed_over_once() {
    let w = world(false).await;
    let f = w.followup(&w.a, "also this").await;
    // Nobody asked: it is never handed to the harness, however often the engine looks (arm 7).
    for _ in 0..3 {
        assert!(
            w.steered().await.is_empty(),
            "a waiting follow-up is not steered"
        );
    }
    assert_eq!(
        w.row(f).await,
        ("joining".into(), "also this".into(), false, false, None)
    );

    let (s, v) = w.steer(&w.a, f).await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(v["steer_requested"], true);
    // Asked, not yet handed over: still waiting, so still editable and cancellable.
    assert_eq!(flags(&v["controls"]), (false, false, true, true));
    let items = w.steered().await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["followup_id"], json!(f));
    assert_eq!(items[0]["turn_id"], json!(w.turn));
    assert_eq!(items[0]["text"], "also this");
    assert!(w.steered().await.is_empty(), "handed over once");
    assert_eq!(
        w.row(f).await,
        ("joining".into(), "also this".into(), true, true, None)
    );
    // Durable: asked once.
    assert_eq!(w.count_events("followup.steer_requested").await, 1);

    // Handed over: nothing may change it (409), neither author nor anyone else.
    for who in [&w.a, &w.owner] {
        for (s, v) in [
            w.steer(who, f).await,
            w.cancel(who, f).await,
            w.edit(who, f, "too late").await,
        ] {
            if who.id == w.owner.id && v["error"]["code"] == "followup_forbidden" {
                continue; // the owner is not the author: the edit is refused before the state
            }
            assert_eq!(
                (s, v["error"]["code"].as_str()),
                (409, Some("followup_not_waiting")),
                "{v}"
            );
        }
    }
    assert_eq!(
        w.row(f).await.1,
        "also this",
        "what the agent got is what is stored"
    );

    // The harness takes it: joined.
    let r = &w.r;
    r.report(
        &w.lv,
        json!({"kind": "turn.events", "turn_id": w.turn, "events": [
            ev(1, "message.joined", json!({"followup_id": f}))]}),
    )
    .await;
    assert_eq!(w.row(f).await.0, "joined");
    let (_, v) = w.list(&w.a).await;
    assert!(v["items"].as_array().unwrap().is_empty(), "{v}");
}

#[tokio::test]
async fn a_repeated_steer_is_a_no_op_and_a_double_click_asks_once() {
    let w = world(false).await;
    let f = w.followup(&w.a, "once").await;
    let ((s1, v1), (s2, v2)) = tokio::join!(w.steer(&w.a, f), w.steer(&w.a, f));
    assert_eq!((s1, s2), (202, 202), "{v1} {v2}");
    assert_eq!(w.count_events("followup.steer_requested").await, 1);
    let (s3, _) = w.steer(&w.a, f).await;
    assert_eq!(s3, 202);
    assert_eq!(w.count_events("followup.steer_requested").await, 1);
    assert_eq!(w.steered().await.len(), 1, "one delivery for one follow-up");
    assert!(w.steered().await.is_empty());
}

#[tokio::test]
async fn approval_resume_follow_ups_still_steer_by_themselves() {
    let w = world(false).await;
    // A platform-made follow-up (door `system`, C-824): no person asked, the engine hands it over.
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO turns (id, conversation_id, agent_id, role, status, parent_turn_id, door, speaker_kind, speaker_label, text)
         VALUES ($1,$2,$3,'followup','joining',$4,'{\"kind\":\"system\",\"ref\":\"approval:x\"}','system','','The request was approved.')",
    )
    .bind(id)
    .bind(w.conv)
    .bind(w.lv.agent)
    .bind(w.turn)
    .execute(w.r.h.pool())
    .await
    .unwrap();
    let items = w.steered().await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["followup_id"], json!(id));
    // …while a person's follow-up beside it waits.
    let f = w.followup(&w.a, "waits").await;
    assert!(w.steered().await.is_empty());
    assert!(!w.row(f).await.2);
}

// ---- C-1154: list and per-caller controls ----------------------------------------------------

#[tokio::test]
async fn the_list_shows_waiting_follow_ups_oldest_first_with_controls_for_the_caller() {
    let w = world(true).await;
    let f1 = w.followup(&w.a, "first").await;
    let f2 = w.followup(&w.b, "second").await;
    let (s, v) = w.list(&w.a).await;
    assert_eq!(s, 200, "{v}");
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], json!(f1));
    assert_eq!(items[1]["id"], json!(f2));
    assert_eq!(items[0]["speaker_label"], "U");
    // The author may steer, edit and cancel; for someone else's message: steer and cancel, not edit.
    assert_eq!(flags(&items[0]["controls"]), (true, false, true, true));
    assert_eq!(flags(&items[1]["controls"]), (true, false, false, true));
    let (_, v) = w.list(&w.b).await;
    let items = v["items"].as_array().unwrap();
    assert_eq!(flags(&items[0]["controls"]), (true, false, false, true));
    assert_eq!(flags(&items[1]["controls"]), (true, false, true, true));
    // A person who cannot see the conversation gets 404, not an empty list.
    let (s, v) = w.list(&w.stranger).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (404, Some("not_found")),
        "{v}"
    );
    // Cancelled and finished-parent follow-ups are not listed.
    w.cancel(&w.a, f1).await;
    let (_, v) = w.list(&w.a).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn the_post_answer_carries_the_controls_for_the_sender() {
    let w = world(false).await;
    let (s, v) = w
        .call(
            &w.a,
            Method::POST,
            &format!("/v1/conversations/{}/messages", w.conv),
            Some(json!({"text": "hi"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(flags(&v["followup"]["controls"]), (true, false, true, true));
    assert_eq!(v["followup"]["steer_requested"], false);
    assert!(v["followup"]["steer_error"].is_null());
}

// ---- C-1155 / SEC-152: who may do what -------------------------------------------------------

#[tokio::test]
async fn only_the_author_edits_and_anyone_who_may_stop_cancels() {
    let w = world(true).await;
    let f = w.followup(&w.a, "mine").await;
    // Another member sees it but may not edit it: 403 followup_forbidden, and nothing changes.
    let (s, v) = w.edit(&w.b, f, "hijacked").await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (403, Some("followup_forbidden")),
        "{v}"
    );
    assert_eq!(w.row(f).await.1, "mine");
    assert_eq!(w.count_events("followup.edited").await, 0);
    // The owner is not the author either.
    let (s, v) = w.edit(&w.owner, f, "also no").await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (403, Some("followup_forbidden")),
        "{v}"
    );
    // Someone who cannot see the conversation learns nothing: 404 on every action (visibility first).
    for (s, v) in [
        w.edit(&w.stranger, f, "x").await,
        w.steer(&w.stranger, f).await,
        w.cancel(&w.stranger, f).await,
    ] {
        assert_eq!(
            (s, v["error"]["code"].as_str()),
            (404, Some("not_found")),
            "{v}"
        );
    }
    assert_eq!(w.row(f).await.0, "joining");
    // The author edits…
    let (s, v) = w.edit(&w.a, f, "mine, corrected").await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["text"], "mine, corrected");
    assert!(!v["edited_at"].is_null());
    // …through their API key too (same person).
    let (_, key) = w.r.h.api_key(w.a.id, w.r.org, Some(w.r.ws), false).await;
    let (s, _, v) =
        w.r.h
            .send(
                Method::PATCH,
                &format!("/v1/followups/{f}"),
                &[("authorization", &bearer(&key)), ("origin", ORIGIN)],
                Some(json!({"text": "mine, via key"})),
            )
            .await;
    assert_eq!(s.as_u16(), 200, "{v}");
    // Another member with Stop authority cancels it.
    let (s, v) = w.cancel(&w.b, f).await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(v["status"], "cancelled");
    assert_eq!(flags(&v["controls"]), (false, false, false, false));
    let cancelled = sqlx::query_scalar::<_, Value>(
        "SELECT payload FROM transcript_events WHERE conversation_id = $1 AND type = 'followup.cancelled'",
    )
    .bind(w.conv)
    .fetch_one(w.r.h.pool())
    .await
    .unwrap();
    assert_eq!(
        cancelled,
        json!({"followup_id": f, "by": {"id": w.b.id, "display_name": "U"}})
    );
}

#[tokio::test]
async fn in_a_direct_conversation_an_owner_may_cancel_and_steer_but_a_member_gets_404() {
    let w = world(false).await;
    let f = w.followup(&w.a, "private").await;
    // A member who is not the direct person cannot even see the conversation.
    for (s, v) in [
        w.cancel(&w.b, f).await,
        w.steer(&w.b, f).await,
        w.edit(&w.b, f, "x").await,
    ] {
        assert_eq!(
            (s, v["error"]["code"].as_str()),
            (404, Some("not_found")),
            "{v}"
        );
    }
    let (s, _) = w.list(&w.b).await;
    assert_eq!(s, 404);
    // An owner can see a direct conversation: Stop authority. They cancel, not edit.
    let (s, v) = w.edit(&w.owner, f, "x").await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (403, Some("followup_forbidden")),
        "{v}"
    );
    let (s, v) = w.cancel(&w.owner, f).await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(w.row(f).await.0, "cancelled");
    let g = w.followup(&w.a, "another").await;
    let (s, v) = w.steer(&w.owner, g).await;
    assert_eq!(s, 202, "{v}");
}

#[tokio::test]
async fn an_agent_token_cannot_reach_a_follow_up_route() {
    let w = world(false).await;
    let f = w.followup(&w.a, "x").await;
    // A BYO agent's own token is not a person: 401 on every follow-up route.
    let byo = w.r.h.byo_agent(w.r.org, w.r.ws, "byo-token", "Byo").await;
    let (s, v) = w
        .call(
            &w.owner,
            Method::POST,
            &format!("/v1/agents/{byo}/token"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let tok = bearer(v["token"].as_str().unwrap());
    for (m, uri, body) in [
        (
            Method::GET,
            format!("/v1/conversations/{}/followups", w.conv),
            None,
        ),
        (Method::POST, format!("/v1/followups/{f}/steer"), None),
        (Method::POST, format!("/v1/followups/{f}/cancel"), None),
        (
            Method::PATCH,
            format!("/v1/followups/{f}"),
            Some(json!({"text": "y"})),
        ),
    ] {
        let (s, _, v) =
            w.r.h
                .send(
                    m,
                    &uri,
                    &[("authorization", &tok), ("origin", ORIGIN)],
                    body,
                )
                .await;
        assert_eq!(s.as_u16(), 401, "{uri} {v}");
    }
    assert_eq!(w.row(f).await.1, "x");
}

#[tokio::test]
async fn edited_text_has_the_limits_of_a_new_message_and_an_edit_after_promotion_is_refused() {
    let w = world(false).await;
    let f = w.followup(&w.a, "short").await;
    let (s, v) = w.edit(&w.a, f, "   ").await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (400, Some("invalid_request")),
        "{v}"
    );
    let (s, v) = w
        .edit(&w.a, f, &"x".repeat(aurora_core::limits::TURN_TEXT_MAX + 1))
        .await;
    assert_eq!(s, 413, "{v}");
    let ok = "y".repeat(aurora_core::limits::TURN_TEXT_MAX);
    let (s, _) = w.edit(&w.a, f, &ok).await;
    assert_eq!(s, 200);
    assert_eq!(w.row(f).await.1, ok);
    // Unknown fields are refused, as for a new message.
    let (s, _) = w
        .call(
            &w.a,
            Method::PATCH,
            &format!("/v1/followups/{f}"),
            Some(json!({"text": "z", "status": "joined"})),
        )
        .await;
    assert!(matches!(s, 400 | 422), "{s}");
    // The turn ends: the follow-up is promoted; now an edit is refused and the new turn keeps the text.
    w.finish().await;
    assert_eq!(w.row(f).await.0, "promoted");
    let (s, v) = w.edit(&w.a, f, "late").await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("followup_not_waiting")),
        "{v}"
    );
    let (s, v) = w.cancel(&w.a, f).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("followup_not_waiting")),
        "{v}"
    );
    // The block and the text together stay within the turn limit (C-1236): of a text at the very
    // limit the tail gives way, never the block.
    let d = w.r.deliver().await;
    let shown = delivered_text(&d);
    assert!(
        ok.starts_with(shown) && shown.len() < ok.len(),
        "{}",
        shown.len()
    );
    assert!(
        d["input"]["text"].as_str().unwrap().chars().count() <= aurora_core::limits::TURN_TEXT_MAX
    );
}

#[tokio::test]
async fn an_edit_is_what_gets_steered_and_what_gets_promoted() {
    let w = world(false).await;
    let f = w.followup(&w.a, "draft").await;
    let (s, _) = w.edit(&w.a, f, "final words").await;
    assert_eq!(s, 200);
    assert_eq!(w.count_events("followup.edited").await, 1);
    w.steer(&w.a, f).await;
    let items = w.steered().await;
    assert_eq!(items[0]["text"], "final words");
    // The harness takes it into the run: joined, so it is not run again at the turn's end.
    w.r.report(
        &w.lv,
        json!({"kind": "turn.events", "turn_id": w.turn, "events": [
            ev(1, "message.joined", json!({"followup_id": f}))]}),
    )
    .await;

    let g = w.followup(&w.a, "second draft").await;
    w.edit(&w.a, g, "second final").await;
    w.finish().await;
    let d = w.r.deliver().await;
    assert_eq!(delivered_text(&d), "second final");
}

#[tokio::test]
async fn a_cancelled_follow_up_is_never_promoted_or_steered() {
    let w = world(false).await;
    let f = w.followup(&w.a, "never mind").await;
    let g = w.followup(&w.a, "keep").await;
    let (s, _) = w.cancel(&w.a, f).await;
    assert_eq!(s, 202);
    let (s, v) = w.cancel(&w.a, f).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("followup_not_waiting")),
        "{v}"
    );
    let (s, v) = w.steer(&w.a, f).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("followup_not_waiting")),
        "{v}"
    );
    assert!(w.steered().await.is_empty());
    w.finish().await;
    assert_eq!(w.row(f).await.0, "cancelled");
    assert_eq!(w.row(g).await.0, "promoted");
    assert_eq!(
        w.promoted_turns().await,
        1,
        "only the one that was not cancelled runs"
    );
}

// ---- C-1153: a missed steer is shown and runs next -------------------------------------------

#[tokio::test]
async fn a_steer_the_harness_missed_is_recorded_shown_and_the_follow_up_runs_as_the_next_turn() {
    for reason in ["missed", "refused"] {
        let w = world(false).await;
        let f = w.followup(&w.a, "try").await;
        w.steer(&w.a, f).await;
        assert_eq!(w.steered().await.len(), 1);
        assert_eq!(
            w.r.report(
                &w.lv,
                json!({"kind": "steer.result", "followup_id": f, "outcome": reason})
            )
            .await,
            "applied"
        );
        let (st, _, requested, delivered, err) = w.row(f).await;
        assert_eq!(
            (st.as_str(), requested, delivered, err.as_deref()),
            ("joining", true, true, Some(reason))
        );
        let evs = w.r.events(w.conv).await;
        let failed: Vec<_> = evs
            .iter()
            .filter(|e| e.0 == "followup.steer_failed")
            .collect();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].1, json!({"followup_id": f, "reason": reason}));
        // Not re-sent; still on the list, with Edit and Cancel but no Steer.
        assert!(w.steered().await.is_empty());
        let (_, v) = w.list(&w.a).await;
        let it = &v["items"][0];
        assert_eq!(it["steer_error"], reason);
        assert_eq!(flags(&it["controls"]), (false, false, true, true));
        // Editable again (the harness never had the text), then it runs next.
        let (s, _) = w.edit(&w.a, f, "try again").await;
        assert_eq!(s, 200);
        w.finish().await;
        assert_eq!(w.row(f).await.0, "promoted");
        assert_eq!(delivered_text(&w.r.deliver().await), "try again");
    }
}

#[tokio::test]
async fn a_delivered_report_changes_nothing_and_a_late_miss_after_joining_is_ignored() {
    let w = world(false).await;
    let f = w.followup(&w.a, "x").await;
    w.steer(&w.a, f).await;
    w.steered().await;
    w.r.report(
        &w.lv,
        json!({"kind": "turn.events", "turn_id": w.turn, "events": [ev(1, "message.joined", json!({"followup_id": f}))]}),
    )
    .await;
    for outcome in ["delivered", "missed"] {
        w.r.report(
            &w.lv,
            json!({"kind": "steer.result", "followup_id": f, "outcome": outcome}),
        )
        .await;
    }
    assert_eq!(w.row(f).await.0, "joined");
    assert_eq!(w.count_events("followup.steer_failed").await, 0);
}

// ---- frozen agents ---------------------------------------------------------------------------

#[tokio::test]
async fn a_frozen_agent_takes_no_steer_but_a_message_can_still_be_withdrawn() {
    let w = world(false).await;
    let f = w.followup(&w.a, "x").await;
    let (s, v) = w
        .call(
            &w.owner,
            Method::POST,
            &format!("/v1/agents/{}/freeze", w.lv.agent),
            Some(json!({"reason": "test"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = w.steer(&w.a, f).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (423, Some("frozen")),
        "{v}"
    );
    // Nothing was asked: the harness is never handed it. (Freezing also ends the running turn, so
    // the message is promoted and waits for the unfreeze; the per-control rules for a frozen agent
    // with a live turn are the unit tests of `followups::controls`.)
    assert!(w.steered().await.is_empty());
    assert!(!w.row(f).await.2);
}

// ---- C-1156: send now ------------------------------------------------------------------------

#[tokio::test]
async fn send_now_is_refused_up_front_when_the_harness_steers_or_cannot_background() {
    let w = world(false).await;
    // `fake` steers: Send now never applies (Steer does).
    let (s, v) = w
        .call(
            &w.a,
            Method::POST,
            &format!("/v1/turns/{}/send-now", w.turn),
            None,
        )
        .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("send_now_unsupported")),
        "{v}"
    );
    let sent: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT send_now_requested_at FROM turns WHERE id = $1")
            .bind(w.turn)
            .fetch_one(w.r.h.pool())
            .await
            .unwrap();
    assert!(
        sent.is_none(),
        "nothing was queued for a harness that cannot do it"
    );
}

#[tokio::test]
async fn a_send_now_the_supervisor_could_not_do_is_a_durable_event_and_moved_is_not() {
    let w = world(false).await;
    for outcome in ["nothing_running", "unsupported"] {
        assert_eq!(
            w.r.report(
                &w.lv,
                json!({"kind": "send_now.result", "turn_id": w.turn, "outcome": outcome})
            )
            .await,
            "applied"
        );
    }
    let evs = w.r.events(w.conv).await;
    let failed: Vec<&Value> = evs
        .iter()
        .filter(|e| e.0 == "turn.send_now_failed")
        .map(|e| &e.1)
        .collect();
    assert_eq!(
        failed,
        [
            &json!({"turn_id": w.turn, "outcome": "nothing_running"}),
            &json!({"turn_id": w.turn, "outcome": "unsupported"})
        ]
    );
    w.r.report(
        &w.lv,
        json!({"kind": "send_now.result", "turn_id": w.turn, "outcome": "moved"}),
    )
    .await;
    assert_eq!(w.count_events("turn.send_now_failed").await, 2);
}

// ---- Part B §4: races, two connections -------------------------------------------------------
// Every action takes the conversation lock, then the follow-up row FOR UPDATE; arm 7's claim and
// the promotion take the same conversation lock and re-check the row. The tests hold the lock in a
// second connection, start the competing operation, release, and look for exactly one outcome.

const HOLD: Duration = Duration::from_millis(400);

async fn locked(w: &W, f: Uuid) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = w.r.h.pool().begin().await.unwrap();
    assert!(convs::lock(&mut tx, w.conv).await.unwrap());
    turns::lock_followup(&mut tx, f).await.unwrap().unwrap();
    tx
}

#[tokio::test]
async fn race_cancel_vs_promotion_cancel_first_means_never_promoted() {
    let w = world(false).await;
    let f = w.followup(&w.a, "race").await;
    let mut tx = locked(&w, f).await;
    // The cancel's critical section is open; the turn ends meanwhile and waits for the lock.
    turns::cancel_followup(&mut tx, f).await.unwrap().unwrap();
    let release = async {
        tokio::time::sleep(HOLD).await;
        tx.commit().await.unwrap();
    };
    let (st, ()) = tokio::join!(w.finish(), release);
    assert_eq!(st, "applied");
    assert_eq!(w.row(f).await.0, "cancelled");
    assert_eq!(
        w.promoted_turns().await,
        0,
        "a cancelled message is never run"
    );
}

#[tokio::test]
async fn race_cancel_vs_promotion_promotion_first_means_cancel_is_refused() {
    let w = world(false).await;
    let f = w.followup(&w.a, "race").await;
    let mut tx = w.r.h.pool().begin().await.unwrap();
    // The turn ends (and promotes) in a transaction that has not committed yet.
    service::finish_turn(&mut tx, w.turn, "done", None, None, None)
        .await
        .unwrap()
        .unwrap();
    let release = async {
        tokio::time::sleep(HOLD).await;
        tx.commit().await.unwrap();
    };
    let ((s, v), ()) = tokio::join!(w.cancel(&w.a, f), release);
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("followup_not_waiting")),
        "{v}"
    );
    assert_eq!(w.row(f).await.0, "promoted");
    assert_eq!(
        w.promoted_turns().await,
        1,
        "run once, as the author sent it"
    );
}

#[tokio::test]
async fn race_edit_vs_delivery_edit_first_delivers_the_edited_text() {
    let w = world(false).await;
    let f = w.followup(&w.a, "old text").await;
    w.steer(&w.a, f).await;
    // Arm 7 is about to hand it over (it has read the candidate); the edit commits first.
    let mut tx = locked(&w, f).await;
    turns::edit_followup(&mut tx, f, "new text")
        .await
        .unwrap()
        .unwrap();
    let release = async {
        tokio::time::sleep(HOLD).await;
        tx.commit().await.unwrap();
    };
    let (items, ()) = tokio::join!(w.steered(), release);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(
        items[0]["text"], "new text",
        "what the agent got is what is stored"
    );
    assert_eq!(w.row(f).await.1, "new text");
}

#[tokio::test]
async fn race_edit_vs_delivery_delivery_first_refuses_the_edit() {
    let w = world(false).await;
    let f = w.followup(&w.a, "old text").await;
    w.steer(&w.a, f).await;
    // The engine's claim commits first; the edit that was waiting for the lock is refused.
    let mut tx = w.r.h.pool().begin().await.unwrap();
    assert!(convs::lock(&mut tx, w.conv).await.unwrap());
    let row = turns::claim_steer(&mut tx, f).await.unwrap().unwrap();
    assert_eq!(row.text, "old text");
    let release = async {
        tokio::time::sleep(HOLD).await;
        tx.commit().await.unwrap();
    };
    let ((s, v), ()) = tokio::join!(w.edit(&w.a, f, "new text"), release);
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("followup_not_waiting")),
        "{v}"
    );
    assert_eq!(w.row(f).await.1, "old text", "stored = delivered");
}

#[tokio::test]
async fn race_cancel_vs_delivery_cancel_first_hands_nothing_over() {
    let w = world(false).await;
    let f = w.followup(&w.a, "x").await;
    w.steer(&w.a, f).await;
    let mut tx = locked(&w, f).await;
    turns::cancel_followup(&mut tx, f).await.unwrap().unwrap();
    let release = async {
        tokio::time::sleep(HOLD).await;
        tx.commit().await.unwrap();
    };
    let (items, ()) = tokio::join!(w.steered(), release);
    assert!(
        items.is_empty(),
        "a cancelled message is not delivered: {items:?}"
    );
    assert_eq!(
        w.row(f).await,
        ("cancelled".into(), "x".into(), true, false, None)
    );
}

#[tokio::test]
async fn race_cancel_vs_delivery_delivery_first_refuses_the_cancel() {
    let w = world(false).await;
    let f = w.followup(&w.a, "x").await;
    w.steer(&w.a, f).await;
    let mut tx = w.r.h.pool().begin().await.unwrap();
    assert!(convs::lock(&mut tx, w.conv).await.unwrap());
    turns::claim_steer(&mut tx, f).await.unwrap().unwrap();
    let release = async {
        tokio::time::sleep(HOLD).await;
        tx.commit().await.unwrap();
    };
    let ((s, v), ()) = tokio::join!(w.cancel(&w.a, f), release);
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("followup_not_waiting")),
        "{v}"
    );
    assert_eq!(w.row(f).await.0, "joining");
}

#[tokio::test]
async fn race_edit_vs_steer_request_both_apply_in_lock_order() {
    let w = world(false).await;
    let f = w.followup(&w.a, "old").await;
    // The edit holds the lock; the steer request queues behind it, then both are in effect and the
    // delivery carries the edit.
    let mut tx = locked(&w, f).await;
    turns::edit_followup(&mut tx, f, "edited")
        .await
        .unwrap()
        .unwrap();
    let release = async {
        tokio::time::sleep(HOLD).await;
        tx.commit().await.unwrap();
    };
    let ((s, v), ()) = tokio::join!(w.steer(&w.a, f), release);
    assert_eq!(s, 202, "{v}");
    assert_eq!(v["text"], "edited");
    let items = w.steered().await;
    assert_eq!(items[0]["text"], "edited");
}

#[tokio::test]
async fn race_steer_vs_the_turn_ending_one_outcome_never_both() {
    // The turn ends first: the follow-up is promoted and the steer is refused; nothing is handed over.
    let w = world(false).await;
    let f = w.followup(&w.a, "late steer").await;
    let mut tx = w.r.h.pool().begin().await.unwrap();
    service::finish_turn(&mut tx, w.turn, "done", None, None, None)
        .await
        .unwrap()
        .unwrap();
    let release = async {
        tokio::time::sleep(HOLD).await;
        tx.commit().await.unwrap();
    };
    let ((s, v), ()) = tokio::join!(w.steer(&w.a, f), release);
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("followup_not_waiting")),
        "{v}"
    );
    assert!(w.steered().await.is_empty());
    assert_eq!(w.row(f).await.0, "promoted");

    // The steer is requested first, then the turn ends before the engine delivers it: promoted,
    // never handed over, so it runs once (as the next turn).
    let w = world(false).await;
    let f = w.followup(&w.a, "early steer").await;
    let (s, _) = w.steer(&w.a, f).await;
    assert_eq!(s, 202);
    w.finish().await;
    assert_eq!(w.row(f).await.0, "promoted");
    assert!(
        w.steered().await.is_empty(),
        "not delivered into a finished turn"
    );
    assert_eq!(w.promoted_turns().await, 1);
}

#[tokio::test]
async fn double_click_steer_across_connections_hands_over_exactly_one_message() {
    let w = world(false).await;
    let f = w.followup(&w.a, "once only").await;
    let (a, b, c) = tokio::join!(w.steer(&w.a, f), w.steer(&w.a, f), w.steered());
    // A click that lands after the engine already handed the message over is refused (409): one outcome
    // per click, never an error of another kind, and at least the first click asked.
    let ok = |s: u16| s == 202 || s == 409;
    assert!(
        ok(a.0) && ok(b.0) && (a.0 == 202 || b.0 == 202),
        "{} {}",
        a.0,
        b.0
    );
    let rest = w.steered().await;
    assert_eq!(
        c.len() + rest.len(),
        1,
        "exactly one delivery: {c:?} {rest:?}"
    );
}

// ---- C-1152: the harness list says what each one can do --------------------------------------

#[tokio::test]
async fn the_harness_list_carries_the_turn_controls_from_the_one_table() {
    let w = world(false).await;
    let (s, v) = w.call(&w.a, Method::GET, "/v1/harnesses", None).await;
    assert_eq!(s, 200, "{v}");
    for h in v["items"].as_array().unwrap() {
        let id = h["id"].as_str().unwrap();
        let want = aurora_protocol::runner::harness_turn_controls(id);
        assert_eq!(h["steer"], want.steer, "{id}");
        assert_eq!(h["background_tool"], want.background_tool, "{id}");
    }
}

// ---- C-1236 (FIX-322): a follow-up from a platform says where it was written ------------------

/// A steered follow-up whose message came from a platform reaches the harness behind a short
/// block with **its own** place; a dashboard follow-up (above) is handed over as typed.
#[tokio::test]
async fn a_steered_platform_follow_up_says_where_it_was_written() {
    let w = world(false).await;
    let f = w.followup(&w.a, "and this line too").await;
    let pool = w.r.h.pool();
    sqlx::query("INSERT INTO connectors (id, token_hash, display_name, manifest, status) VALUES ('chat', $1, 'Tracker', '{}', 'active')")
        .bind(vec![7u8; 32])
        .execute(pool)
        .await
        .unwrap();
    let integration = Uuid::now_v7();
    sqlx::query("INSERT INTO channel_integrations (id, org_id, connector_id, tenant_ref, tenant_label, config, credentials_ref, status) VALUES ($1,$2,'chat','https://git.test','T','{}','x','active')")
        .bind(integration)
        .bind(w.r.org)
        .execute(pool)
        .await
        .unwrap();
    let link = aurora_db::repo::thread_links::upsert_thread_link(
        pool,
        &aurora_db::repo::thread_links::UpsertThreadLink {
            integration_id: integration,
            agent_id: w.lv.agent,
            conversation_id: w.conv,
            kind: "group",
            space_ref: "p1",
            thread_ref: "grp/proj#1",
            sender: &json!("shared"),
        },
    )
    .await
    .unwrap();
    let door = json!({
        "kind": "thread", "thread_link_id": link.id, "ref": "n9",
        "space": {"ref": "p1", "kind": "private", "label": "grp/proj"},
        "location": {
            "discussion_ref": "abc123", "reply": true,
            "code": {"new_path": "src/other.rs", "line": {"old": 4}},
            "ids": [{"name": "iid", "value": "12"}],
            "url": "https://git.test/grp/proj/-/merge_requests/12#note_9"
        }
    });
    sqlx::query("UPDATE turns SET door=$2 WHERE id=$1")
        .bind(f)
        .bind(door)
        .execute(pool)
        .await
        .unwrap();
    let (s, v) = w.steer(&w.a, f).await;
    assert_eq!(s, 202, "{v}");
    let items = w.steered().await;
    assert_eq!(items.len(), 1, "{items:?}");
    let text = items[0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("<turn_context>\nWhere this follow-up message was written."),
        "{text}"
    );
    for want in [
        "- Platform: Tracker, server git.test",
        "- Space: \"grp/proj\", private, space id p1",
        "- The message is a reply in discussion abc123.",
        "- Comment on code: file \"src/other.rs\", removed line 4 (old side)",
        "- Link to the message: https://git.test/grp/proj/-/merge_requests/12#note_9",
        "- Ids for your tools: iid=12",
    ] {
        assert!(text.lines().any(|l| l == want), "{want}: {text}");
    }
    assert!(
        text.ends_with("</turn_context>\n\nand this line too"),
        "{text}"
    );
    assert!(!text.contains('@'), "no e-mail address: {text}");
    // What is stored is what the person wrote.
    assert_eq!(w.row(f).await.1, "and this line too");
}

// ---- FIX-369: the files of a follow-up reach the agent with its text --------------------------

const NOTES: &[u8] = b"the quarterly numbers";

impl W {
    async fn upload(&self, conv: Uuid, name: &str) -> Uuid {
        let (ct, body) = crate::attachments::multipart("file", name, "text/plain", NOTES);
        let (s, _, v) = crate::attachments::raw(
            &self.r.h,
            Method::POST,
            &format!("/v1/conversations/{conv}/attachments"),
            &[
                ("cookie", &self.a.cookie),
                ("origin", ORIGIN),
                ("content-type", &ct),
            ],
            body,
        )
        .await;
        let v: Value = serde_json::from_slice(&v).unwrap();
        assert_eq!(s, 201, "{v}");
        v["id"].as_str().unwrap().parse().unwrap()
    }

    /// `a` sends a message with one file while the turn runs. Returns (follow-up, file).
    async fn followup_with_file(&self, text: &str) -> (Uuid, Uuid) {
        let att = self.upload(self.conv, "numbers.txt").await;
        let (s, v) = self
            .call(
                &self.a,
                Method::POST,
                &format!("/v1/conversations/{}/messages", self.conv),
                Some(json!({"text": text, "attachment_ids": [att]})),
            )
            .await;
        assert_eq!(s, 202, "{v}");
        assert_eq!(v["followup"]["status"], "joining", "{v}");
        (v["followup"]["id"].as_str().unwrap().parse().unwrap(), att)
    }

    /// The runner downloads `att`: status and bytes.
    async fn fetch(&self, att: Uuid) -> (u16, Vec<u8>) {
        let (s, _, b) = crate::attachments::raw(
            &self.r.h,
            Method::GET,
            &format!("/v1/runner/attachments/{att}"),
            &[
                ("authorization", &bearer(&self.r.tok)),
                ("x-aurora-replica", &self.r.rep.to_string()),
            ],
            vec![],
        )
        .await;
        (s, b)
    }

    async fn turn_of(&self, att: Uuid) -> Option<Uuid> {
        sqlx::query_scalar("SELECT turn_id FROM attachments WHERE id = $1")
            .bind(att)
            .fetch_one(self.r.h.pool())
            .await
            .unwrap()
    }
}

fn listed(att: Uuid) -> Value {
    json!([{"attachment_id": att, "filename": "numbers.txt", "size": NOTES.len()}])
}

#[tokio::test]
async fn a_follow_up_file_goes_with_the_promoted_turn() {
    for (text, delivered) in [("see this", "see this"), ("", "(sent 1 file)")] {
        let w = world(false).await;
        let (_, att) = w.followup_with_file(text).await;
        w.finish().await;
        let d = w.r.deliver().await;
        assert_eq!(d["attachments"], listed(att), "{d}");
        assert_eq!(delivered_text(&d), delivered);
        assert_eq!(w.fetch(att).await, (200, NOTES.to_vec()));
    }
}

#[tokio::test]
async fn a_steered_follow_up_file_goes_with_the_message_into_the_running_turn() {
    let w = world(false).await;
    let (f, att) = w.followup_with_file("see this").await;
    w.steer(&w.a, f).await;
    let items = w.steered().await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["turn_id"], json!(w.turn));
    assert_eq!(items[0]["attachments"], listed(att), "{}", items[0]);
    assert_eq!(w.fetch(att).await, (200, NOTES.to_vec()));
    // Joined: the file stays with the turn that got it.
    w.r.report(
        &w.lv,
        json!({"kind": "turn.events", "turn_id": w.turn,
               "events": [ev(1, "message.joined", json!({"followup_id": f}))]}),
    )
    .await;
    assert_eq!(w.row(f).await.0, "joined");
    w.finish().await;
    assert_eq!(w.turn_of(att).await, Some(w.turn));
    assert_eq!(w.promoted_turns().await, 0);
}

#[tokio::test]
async fn a_failed_steer_keeps_the_file_for_the_next_turn() {
    for reason in ["missed", "refused"] {
        let w = world(false).await;
        let (f, att) = w.followup_with_file("see this").await;
        w.steer(&w.a, f).await;
        assert_eq!(w.steered().await.len(), 1);
        w.r.report(
            &w.lv,
            json!({"kind": "steer.result", "followup_id": f, "outcome": reason}),
        )
        .await;
        // The message waits again, with its file.
        assert_eq!(w.turn_of(att).await, Some(f));
        // (a follow-up may be edited to no text only while it has files)
        let (s, v) = w.edit(&w.a, f, "").await;
        assert_eq!(s, 200, "{v}");
        w.finish().await;
        let d = w.r.deliver().await;
        assert_eq!(d["attachments"], listed(att), "{d}");
        assert_eq!(delivered_text(&d), "(sent 1 file)");
        assert_eq!(w.fetch(att).await, (200, NOTES.to_vec()));
    }
}

#[tokio::test]
async fn a_steer_still_unanswered_when_the_turn_ends_takes_the_file_to_the_next_turn() {
    let w = world(false).await;
    let (f, att) = w.followup_with_file("see this").await;
    w.steer(&w.a, f).await;
    assert_eq!(w.steered().await.len(), 1);
    w.finish().await;
    assert_eq!(w.row(f).await.0, "promoted");
    let d = w.r.deliver().await;
    assert_eq!(d["attachments"], listed(att), "{d}");
    assert_eq!(w.fetch(att).await, (200, NOTES.to_vec()));
}

#[tokio::test]
async fn a_follow_up_file_never_moves_to_a_turn_of_another_conversation() {
    let w = world(false).await;
    let (f, att) = w.followup_with_file("see this").await;
    // A second conversation of the same agent, with its own turn.
    let (_, key) = w.r.h.api_key(w.a.id, w.r.org, Some(w.r.ws), false).await;
    let (s, _, v) =
        w.r.h
            .send(
                Method::POST,
                &format!("/v1/agents/{}/conversations", w.lv.agent),
                &[("authorization", &bearer(&key)), ("origin", ORIGIN)],
                Some(json!({"external_ref": "fup-other"})),
            )
            .await;
    assert_eq!(s, 201, "{v}");
    let other: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    let v = w.r.say(other, "go").await;
    let other_turn: Uuid = v["turn"]["id"].as_str().unwrap().parse().unwrap();
    let mut conn = w.r.h.pool().acquire().await.unwrap();
    let moved = turns::hand_followup_files(&mut conn, f, other_turn)
        .await
        .unwrap();
    assert!(moved.is_empty());
    assert_eq!(w.turn_of(att).await, Some(f));
    // Its own running turn takes it.
    let moved = turns::hand_followup_files(&mut conn, f, w.turn)
        .await
        .unwrap();
    assert_eq!(moved.len(), 1);
    assert_eq!(w.turn_of(att).await, Some(w.turn));
}

#[tokio::test]
async fn two_follow_ups_each_keep_their_own_file_across_two_promotions() {
    let w = world(false).await;
    let (f1, a1) = w.followup_with_file("one").await;
    let (f2, a2) = w.followup_with_file("two").await;
    w.steer(&w.a, f1).await;
    w.steer(&w.a, f2).await;
    assert_eq!(w.steered().await.len(), 2);
    w.finish().await;
    let d = w.r.deliver().await;
    assert_eq!(d["attachments"], listed(a1), "{d}");
    let next = d["turn_id"].as_str().unwrap().to_owned();
    // The second one waits behind the first and still holds its own file.
    assert_eq!(w.turn_of(a2).await, Some(f2));
    w.r.report(&w.lv, json!({"kind": "turn.started", "turn_id": next}))
        .await;
    w.r.report(
        &w.lv,
        json!({"kind": "turn.result", "turn_id": next, "status": "done"}),
    )
    .await;
    let d = w.r.deliver().await;
    assert_eq!(d["attachments"], listed(a2), "{d}");
}

// ---- FIX-393: what is redacted is gone everywhere -------------------------------------------

impl W {
    async fn title(&self) -> Value {
        let (s, v) = self
            .call(
                &self.a,
                Method::GET,
                &format!("/v1/conversations/{}", self.conv),
                None,
            )
            .await;
        assert_eq!(s, 200, "{v}");
        v["title"].clone()
    }

    /// The seq of the `turn.queued` event of `turn` (a turn or a follow-up).
    async fn queued_seq(&self, turn: Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT seq FROM transcript_events WHERE conversation_id = $1 AND turn_id = $2
             AND type = 'turn.queued'",
        )
        .bind(self.conv)
        .bind(turn)
        .fetch_one(self.r.h.pool())
        .await
        .unwrap()
    }

    /// Ends the running turn, which promotes `followup`; returns the turn it became.
    async fn promote(&self, followup: Uuid) -> Uuid {
        self.finish().await;
        sqlx::query_scalar(
            "SELECT turn_id FROM transcript_events WHERE conversation_id = $1
             AND type = 'turn.queued' AND payload->>'promoted_from' = $2",
        )
        .bind(self.conv)
        .bind(followup.to_string())
        .fetch_one(self.r.h.pool())
        .await
        .unwrap()
    }

    async fn redact_event(&self, who: &Who, seq: i64) -> (u16, Value) {
        let uri = format!("/v1/conversations/{}/events/{seq}/redact", self.conv);
        self.call(who, Method::POST, &uri, Some(json!({}))).await
    }

    async fn redact_turn(&self, who: &Who, turn: Uuid) -> (u16, Value) {
        let uri = format!("/v1/turns/{turn}/redact");
        self.call(who, Method::POST, &uri, Some(json!({}))).await
    }

    /// The words are in no turn row, event, conversation, list or export.
    async fn assert_gone(&self, words: &str) {
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM turns WHERE conversation_id = $1
                       AND (strpos(text, $2) > 0 OR strpos(door::text, $2) > 0))
                  + (SELECT count(*) FROM transcript_events WHERE conversation_id = $1
                       AND strpos(payload::text, $2) > 0)
                  + (SELECT count(*) FROM transcript_search WHERE conversation_id = $1
                       AND strpos(body, $2) > 0)",
        )
        .bind(self.conv)
        .bind(words)
        .fetch_one(self.r.h.pool())
        .await
        .unwrap();
        assert_eq!(left, 0, "{words}");
        let agent = self.lv.agent;
        for uri in [
            format!("/v1/conversations/{}", self.conv),
            format!("/v1/agents/{agent}/conversations"),
            format!("/v1/conversations/{}/export", self.conv),
        ] {
            let (s, v) = self.call(&self.owner, Method::GET, &uri, None).await;
            assert_eq!(s, 200, "{uri}: {v}");
            assert!(!v.to_string().contains(words), "{uri}: {v}");
        }
    }
}

/// The conversation's automatic title follows the redaction: the next message names it, none
/// with none left; a title a person chose stays.
#[tokio::test]
async fn a_redacted_first_message_leaves_no_trace_in_the_title() {
    let w = world(true).await;
    let first = w.turn;
    w.finish().await;
    let (s, v) = w
        .call(
            &w.a,
            Method::POST,
            &format!("/v1/conversations/{}/messages", w.conv),
            Some(json!({"text": "second swordfish"})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let second: Uuid = v["turn"]["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(w.title().await, "go");

    let (s, v) = w.redact_event(&w.a, w.queued_seq(first).await).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(w.title().await, "second swordfish", "the next message");

    let (s, v) = w.redact_turn(&w.a, second).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(w.title().await, Value::Null);
    w.assert_gone("swordfish").await;
}

#[tokio::test]
async fn a_title_a_person_chose_stays_through_a_redaction() {
    let w = world(true).await;
    let uri = format!("/v1/conversations/{}", w.conv);
    let (s, v) = w
        .call(
            &w.owner,
            Method::PATCH,
            &uri,
            Some(json!({"title": "Chosen"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = w.redact_event(&w.a, w.queued_seq(w.turn).await).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(w.title().await, "Chosen");
}

/// A follow-up and the turn it was promoted to are one message: redacting either redacts both,
/// by the follow-up's event, the promoted turn's event, or the promoted turn. (A follow-up is no
/// target of the turn route.)
#[tokio::test]
async fn redacting_either_half_of_a_promoted_follow_up_redacts_both() {
    for target in ["followup event", "promoted event", "promoted turn"] {
        let w = world(true).await;
        let f = w.followup(&w.b, "the swordfish").await;
        let (s, v) = w.edit(&w.b, f, "the edited swordfish").await;
        assert_eq!(s, 200, "{v}");
        let t = w.promote(f).await;
        let (fq, tq) = (w.queued_seq(f).await, w.queued_seq(t).await);
        // The follow-up is the first message left, so it names the conversation.
        let (s, v) = w.redact_event(&w.a, w.queued_seq(w.turn).await).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(w.title().await, "the edited swordfish", "{target}");

        // Neither the other member nor the author of the earlier turn may redact it.
        for (s, v) in [
            w.redact_event(&w.a, fq).await,
            w.redact_event(&w.a, tq).await,
            w.redact_turn(&w.a, t).await,
        ] {
            assert_eq!(s, 403, "{target}: {v}");
        }
        let (s, v) = match target {
            "followup event" => w.redact_event(&w.b, fq).await,
            "promoted event" => w.redact_event(&w.b, tq).await,
            _ => w.redact_turn(&w.b, t).await,
        };
        assert_eq!(s, 200, "{target}: {v}");
        let seqs: Vec<i64> = v["redacted_seqs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_i64().unwrap())
            .collect();
        assert!(seqs.contains(&fq) && seqs.contains(&tq), "{target}: {v}");
        assert_eq!(w.title().await, Value::Null, "{target}");
        w.assert_gone("swordfish").await;
        let audit: Vec<Value> = sqlx::query_scalar(
            "SELECT metadata FROM audit_log WHERE action = 'transcript_event.redact'
             ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .fetch_all(w.r.h.pool())
        .await
        .unwrap();
        let audited = audit[0]["seqs"].to_string();
        assert!(
            audited.contains(&fq.to_string()) && audited.contains(&tq.to_string()),
            "{target}: {audited}"
        );
    }
}

/// A redaction made before both halves and the title were covered is completed by redacting
/// again. It is made here with the repository calls that redaction made then, in the marker it
/// wrote then (no `promoted_from`).
#[tokio::test]
async fn redacting_again_completes_what_an_earlier_redaction_left() {
    for half in ["followup", "promoted"] {
        let w = world(true).await;
        let f = w.followup(&w.a, "the swordfish").await;
        let t = w.promote(f).await;
        let (s, v) = w.redact_event(&w.a, w.queued_seq(w.turn).await).await;
        assert_eq!(s, 200, "{v}");
        let old = if half == "followup" { f } else { t };
        let seq = w.queued_seq(old).await;
        let mut tx = w.r.h.pool().begin().await.unwrap();
        aurora_db::repo::lifecycle::write_redaction(
            &mut tx,
            w.conv,
            seq,
            &json!({"turn_id": old, "redacted": true, "redacted_by": "Someone"}),
            Some(w.a.id),
        )
        .await
        .unwrap();
        aurora_db::repo::lifecycle::scrub_turn_text(&mut tx, old)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(w.title().await, "the swordfish", "what was left: {half}");

        let (s, v) = w.redact_event(&w.a, seq).await;
        assert_eq!(s, 200, "{half}: {v}");
        assert_eq!(w.title().await, Value::Null, "{half}");
        w.assert_gone("swordfish").await;
        let rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_log WHERE action = 'transcript_event.redact'",
        )
        .fetch_one(w.r.h.pool())
        .await
        .unwrap();
        assert_eq!(rows, 2, "{half}: the completion is audited");
        // With nothing left, a repeat changes and audits nothing.
        let (s, v) = w.redact_event(&w.a, seq).await;
        assert_eq!((s, &v["redacted_seqs"]), (200, &json!([])), "{half}");
        let after: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_log WHERE action = 'transcript_event.redact'",
        )
        .fetch_one(w.r.h.pool())
        .await
        .unwrap();
        assert_eq!(after, rows, "{half}");
    }
}

// ---- FIX-393 review: which follow-up became which turn; whose edit is whose ------------------

impl W {
    /// Freezes the agent: every turn ends, and each waiting follow-up is promoted and ended in
    /// turn, all in one transaction.
    async fn freeze(&self) {
        let uri = format!("/v1/agents/{}/freeze", self.lv.agent);
        let (s, v) = self
            .call(
                &self.owner,
                Method::POST,
                &uri,
                Some(json!({"reason": "t"})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
    }

    async fn became(&self, followup: Uuid) -> Uuid {
        sqlx::query_scalar(
            "SELECT turn_id FROM transcript_events WHERE conversation_id = $1
             AND type = 'turn.queued' AND payload->>'promoted_from' = $2",
        )
        .bind(self.conv)
        .bind(followup.to_string())
        .fetch_one(self.r.h.pool())
        .await
        .unwrap()
    }

    /// The text of the turn row, and whether its `turn.queued` event is redacted.
    async fn words(&self, turn: Uuid) -> (String, bool) {
        sqlx::query_as(
            "SELECT t.text, e.redacted_at IS NOT NULL FROM turns t
             JOIN transcript_events e ON e.turn_id = t.id AND e.type = 'turn.queued'
             WHERE t.id = $1",
        )
        .bind(turn)
        .fetch_one(self.r.h.pool())
        .await
        .unwrap()
    }

    /// What a redaction did before: the event's marker without `promoted_from`, the turn's text.
    async fn redact_as_before(&self, turn: Uuid) {
        let seq = self.queued_seq(turn).await;
        let mut tx = self.r.h.pool().begin().await.unwrap();
        aurora_db::repo::lifecycle::write_redaction(
            &mut tx,
            self.conv,
            seq,
            &json!({"turn_id": turn, "redacted": true, "redacted_by": "Someone"}),
            Some(self.a.id),
        )
        .await
        .unwrap();
        aurora_db::repo::lifecycle::scrub_turn_text(&mut tx, turn)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
}

/// A freeze promotes several follow-ups in one transaction, so their turns share a creation
/// time. Each follow-up is still redacted with its own turn and no other.
#[tokio::test]
async fn follow_ups_promoted_by_a_freeze_are_each_redacted_with_their_own_turn() {
    let words = ["alpha marlin", "beta walrus", "gamma swordfish"];
    for (target, half) in [
        (0, "followup"),
        (0, "promoted"),
        (2, "followup"),
        (2, "promoted"),
    ] {
        let case = format!("{half} {target}");
        let w = world(true).await;
        let mut f = Vec::new();
        for text in words {
            f.push(w.followup(&w.a, text).await);
        }
        w.freeze().await;
        let mut t = Vec::new();
        for f in &f {
            t.push(w.became(*f).await);
        }
        let (s, v) = w.redact_event(&w.a, w.queued_seq(w.turn).await).await;
        assert_eq!(s, 200, "{v}");

        let of = if half == "followup" { &f } else { &t };
        let (s, v) = w.redact_event(&w.a, w.queued_seq(of[target]).await).await;
        assert_eq!(s, 200, "{case}: {v}");
        for (i, text) in words.iter().enumerate() {
            for turn in [f[i], t[i]] {
                let want = if i == target {
                    (String::new(), true)
                } else {
                    ((*text).to_owned(), false)
                };
                assert_eq!(w.words(turn).await, want, "{case}: {text}");
            }
        }
        let next = if target == 0 { words[1] } else { words[0] };
        assert_eq!(w.title().await, next, "{case}");
        w.assert_gone(words[target]).await;
    }
}

/// Without the events' link, the times decide only when one follow-up and one turn are left.
#[tokio::test]
async fn an_old_redaction_is_completed_only_when_its_other_half_is_certain() {
    for both_unlinked in [true, false] {
        let w = world(true).await;
        let f1 = w.followup(&w.a, "alpha marlin").await;
        let f2 = w.followup(&w.a, "beta walrus").await;
        w.freeze().await;
        let (t1, t2) = (w.became(f1).await, w.became(f2).await);
        w.redact_as_before(t1).await;
        if both_unlinked {
            w.redact_as_before(t2).await;
        }
        let (s, v) = w.redact_event(&w.a, w.queued_seq(t1).await).await;
        assert_eq!(s, 200, "{v}");
        let kept = ("alpha marlin".to_owned(), false);
        if both_unlinked {
            // Two candidates on each side: nothing but the target.
            assert_eq!(v["redacted_seqs"], json!([]), "{v}");
            assert_eq!(w.words(f1).await, kept);
        } else {
            assert_eq!(w.words(f1).await, (String::new(), true));
        }
        assert_eq!(w.words(f2).await, ("beta walrus".to_owned(), false));
    }
}

/// An edit of a waiting follow-up is filed under the running turn but is its author's: redacting
/// that turn leaves it, and only its author (or an owner) redacts it.
#[tokio::test]
async fn an_edit_belongs_to_the_follow_up_not_to_the_running_turn() {
    let w = world(true).await;
    let f = w.followup(&w.b, "bob walrus").await;
    let (s, v) = w.edit(&w.b, f, "bob swordfish").await;
    assert_eq!(s, 200, "{v}");
    let edit: i64 = sqlx::query_scalar(
        "SELECT seq FROM transcript_events WHERE conversation_id = $1 AND type = 'followup.edited'",
    )
    .bind(w.conv)
    .fetch_one(w.r.h.pool())
    .await
    .unwrap();
    let edit_redacted = || async {
        sqlx::query_scalar::<_, bool>(
            "SELECT redacted_at IS NOT NULL FROM transcript_events
             WHERE conversation_id = $1 AND seq = $2",
        )
        .bind(w.conv)
        .bind(edit)
        .fetch_one(w.r.h.pool())
        .await
        .unwrap()
    };

    let (s, v) = w.redact_turn(&w.a, w.turn).await;
    assert_eq!(s, 200, "{v}");
    assert!(!edit_redacted().await, "another person's edit");
    assert_eq!(w.words(f).await, ("bob swordfish".to_owned(), false));

    let (s, v) = w.redact_event(&w.a, edit).await;
    assert_eq!(s, 403, "{v}");
    assert!(!edit_redacted().await);
    let (s, v) = w.redact_event(&w.b, edit).await;
    assert_eq!(s, 200, "{v}");
    assert!(edit_redacted().await);
    assert_eq!(w.words(f).await, (String::new(), true));
    w.assert_gone("swordfish").await;
}
