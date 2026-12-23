#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-DETAILS (C-1286, D-605, SEC-213): details are stored from supervisor reports through the
//! real report path, read by exactly the transcript's readers without the emergency reader, and
//! reach no other surface.

use crate::common::*;
use crate::hosted::{Live, Rig, rig};
use http::Method;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const CANARY: &str = "canaryQx7Lm";

fn ev(n: u64, kind: &str, data: Value) -> Value {
    let mut data = data;
    data["kind"] = json!(kind);
    json!({"n": n, "event": data})
}

fn detail(n: u64, part: &str, call: &str, body: &str) -> Value {
    let mut d = json!({"part": part, "call_id": call, "body": body});
    if part == "tool_input" {
        d["name"] = json!("Bash");
    } else {
        d["ok"] = json!(true);
    }
    ev(n, "detail", d)
}

/// A booted agent whose first turn (in the person's direct chat) is running.
async fn running(r: &Rig, handle: &str) -> (Live, String) {
    let lv = r.boot(handle).await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    start(r, &lv, &turn).await;
    (lv, turn)
}

async fn start(r: &Rig, lv: &Live, turn: &str) {
    assert_eq!(
        r.report(lv, json!({"kind": "turn.started", "turn_id": turn}))
            .await,
        "applied"
    );
}

async fn events(r: &Rig, lv: &Live, turn: &str, events: Vec<Value>) -> String {
    r.report(
        lv,
        json!({"kind": "turn.events", "turn_id": turn, "events": events}),
    )
    .await
}

async fn done(r: &Rig, lv: &Live, turn: &str) {
    r.report(
        lv,
        json!({"kind": "turn.result", "turn_id": turn, "status": "done"}),
    )
    .await;
}

fn base(conv: Uuid, turn: &str) -> String {
    format!("/v1/conversations/{conv}/turns/{turn}/details")
}

async fn list(r: &Rig, lv: &Live, turn: &str) -> (u16, Value) {
    r.user_call(Method::GET, &base(lv.conv, turn), None).await
}

async fn rows(r: &Rig, turn: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM turn_details WHERE turn_id = $1::uuid")
        .bind(turn)
        .fetch_one(r.h.pool())
        .await
        .unwrap()
}

/// One call with its input and output, between two pieces of the answer.
fn one_call(turn_text: &str, input: &str, output: &str) -> Vec<Value> {
    vec![
        ev(
            1,
            "text.delta",
            json!({"message_id": "m1", "delta": turn_text}),
        ),
        ev(
            2,
            "tool.started",
            json!({"call_id": "c1", "name": "Bash", "summary": "Bash: ls"}),
        ),
        detail(3, "tool_input", "c1", input),
        detail(4, "tool_output", "c1", output),
        ev(
            5,
            "tool.finished",
            json!({"call_id": "c1", "ok": true, "summary": "ok"}),
        ),
        ev(
            6,
            "text.delta",
            json!({"message_id": "m2", "delta": "Done."}),
        ),
    ]
}

#[tokio::test]
async fn details_are_stored_listed_and_read_and_leave_the_transcript_as_it_was() {
    let r = rig().await;
    let (lv, turn) = running(&r, "det").await;
    let long = format!("ls -la {}\n\n  indented\tline", "x".repeat(400));
    let mut batch = one_call("Looking.", &long, "total 0\n");
    // A kind this API does not know (a newer supervisor) is ignored.
    batch.push(ev(7, "detail_v2", json!({"body": "nothing"})));
    batch.push(ev(
        8,
        "detail",
        json!({"part": "hologram", "body": "nothing"}),
    ));
    assert_eq!(events(&r, &lv, &turn, batch.clone()).await, "applied");
    assert_eq!(events(&r, &lv, &turn, batch).await, "duplicate");
    done(&r, &lv, &turn).await;

    let (s, v) = list(&r, &lv, &turn).await;
    assert_eq!(s, 200, "{v}");
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{v}");
    assert_eq!(items[0]["part"], "tool_input");
    assert_eq!(items[0]["name"], "Bash");
    assert_eq!(items[0]["call_id"], "c1");
    assert_eq!(items[0]["size"], long.len());
    assert_eq!(items[0]["preview"].as_str().unwrap().chars().count(), 200);
    assert!(items[0].get("body").is_none());
    assert_eq!(v["capped"], false);
    assert_eq!(v["removed"], false);
    assert_eq!(v["withheld"], false);
    assert_eq!(v["next_after"], 4);

    let id = items[0]["id"].as_str().unwrap();
    let (s, one) = r
        .user_call(Method::GET, &format!("{}/{id}", base(lv.conv, &turn)), None)
        .await;
    assert_eq!(s, 200, "{one}");
    assert_eq!(one["body"], long);

    // Paging.
    let (_, page) = r
        .user_call(
            Method::GET,
            &format!("{}?limit=1&after=3", base(lv.conv, &turn)),
            None,
        )
        .await;
    assert_eq!(page["items"][0]["part"], "tool_output");

    // The transcript is what it was without details: the same events, the short summaries, and
    // the answer is the text after the call, untouched by the details in between.
    let transcript = r.events(lv.conv).await;
    let types: Vec<&str> = transcript.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(
        types,
        [
            "turn.queued",
            "turn.started",
            "text",
            "tool.started",
            "tool.finished",
            "text",
            "turn.finished"
        ]
    );
    assert_eq!(transcript[3].1["summary"], "Bash: ls");
    assert_eq!(transcript[5].1["text"], "Done.");
}

#[tokio::test]
async fn bodies_are_masked_again_and_capped_per_turn() {
    let r = rig().await;
    let (lv, turn) = running(&r, "cap").await;
    let secret = "{\n  \"password\": \"hunter2-very-secret\"\n}";
    events(&r, &lv, &turn, vec![detail(1, "tool_input", "s", secret)]).await;
    let (_, v) = list(&r, &lv, &turn).await;
    assert!(!v.to_string().contains("hunter2"), "{v}");

    // 8 MiB of bodies: 140 of 64 000 bytes, ten to a report.
    let big = "y".repeat(64_000);
    let mut n = 1;
    for _ in 0..14 {
        let batch: Vec<Value> = (0..10)
            .map(|_| {
                n += 1;
                detail(n, "tool_output", "c", &big)
            })
            .collect();
        assert_eq!(events(&r, &lv, &turn, batch).await, "applied");
    }
    let (_, v) = list(&r, &lv, &turn).await;
    assert_eq!(v["capped"], true);
    let bytes: i64 = sqlx::query_scalar(
        "SELECT sum(octet_length(body))::bigint FROM turn_details WHERE turn_id = $1::uuid",
    )
    .bind(&turn)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    assert!(bytes <= 8 * 1024 * 1024, "{bytes}");
    // Then nothing more is stored, however small.
    let before = rows(&r, &turn).await;
    events(
        &r,
        &lv,
        &turn,
        vec![detail(n + 1, "tool_output", "c", "small")],
    )
    .await;
    assert_eq!(rows(&r, &turn).await, before);
}

#[tokio::test]
async fn at_most_two_thousand_rows_are_kept_for_a_turn() {
    let r = rig().await;
    let (lv, turn) = running(&r, "many").await;
    let mut n = 0;
    for _ in 0..11 {
        let batch: Vec<Value> = (0..200)
            .map(|_| {
                n += 1;
                detail(n, "tool_output", "c", "z")
            })
            .collect();
        assert_eq!(events(&r, &lv, &turn, batch).await, "applied");
    }
    assert_eq!(rows(&r, &turn).await, 2000);
    let (_, v) = list(&r, &lv, &turn).await;
    assert_eq!(v["capped"], true);
}

/// Who reads details is who reads the transcript, without the emergency reader.
#[tokio::test]
async fn the_readers_are_those_of_the_transcript_without_the_emergency_reader() {
    let r = rig().await;
    let lv = r.boot("readers").await;
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    start(&r, &lv, &turn).await;
    events(&r, &lv, &turn, one_call("a", "in", "out")).await;
    let id: Uuid =
        sqlx::query_scalar("SELECT id FROM turn_details WHERE turn_id = $1::uuid LIMIT 1")
            .bind(&turn)
            .fetch_one(r.h.pool())
            .await
            .unwrap();

    let person = |email: &'static str, org_role: &'static str, ws_role: Option<&'static str>| {
        let r = &r;
        async move {
            let u = r.h.user(email, false).await;
            r.h.member(r.org, u, org_role, "active").await;
            if let Some(role) = ws_role {
                r.h.bind_ws(r.ws, u, role).await;
            }
            let (_, s) = r.h.good_session(u).await;
            let (_, key) = r.h.api_key(u, r.org, Some(r.ws), false).await;
            (u, s, key)
        }
    };
    let (_, member, member_key) = person("other@x.io", "member", Some("member")).await;
    let (_, owner, owner_key) = person("wsowner@x.io", "member", Some("owner")).await;
    let (_, admin, admin_key) = person("orgadmin@x.io", "admin", None).await;
    let (_, org_owner, org_owner_key) = person("orgowner@x.io", "owner", None).await;
    let me: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'm@x.io'")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let (_, my_key) = r.h.api_key(me, r.org, Some(r.ws), false).await;

    let paths = [
        base(lv.conv, &turn),
        format!("{}/{id}", base(lv.conv, &turn)),
    ];
    let status = |auth: (&'static str, String), uri: String| {
        let r = &r;
        async move {
            let (s, _, v) =
                r.h.send(Method::GET, &uri, &[(auth.0, &auth.1)], None)
                    .await;
            (s.as_u16(), v)
        }
    };
    let events_uri = format!("/v1/conversations/{}/events", lv.conv);
    // Before emergency access is opened.
    for (auth, expected) in [
        (("cookie", r.cookie.clone()), 200),
        (("authorization", bearer(&my_key)), 200),
        (("cookie", cookie(&member)), 404),
        (("authorization", bearer(&member_key)), 404),
        (("cookie", cookie(&owner)), 200),
        (("authorization", bearer(&owner_key)), 200),
        // They manage the workspace and are not its people: refused as the transcript refuses them.
        (("cookie", cookie(&admin)), 403),
        (("authorization", bearer(&admin_key)), 403),
        (("cookie", cookie(&org_owner)), 403),
        (("authorization", bearer(&org_owner_key)), 403),
    ] {
        let (events_status, _) = status(auth.clone(), events_uri.clone()).await;
        for uri in &paths {
            let (s, v) = status(auth.clone(), uri.clone()).await;
            assert_eq!(s, expected, "{auth:?} {uri} {v}");
            assert_eq!(
                s, events_status,
                "the same answer as the transcript: {auth:?}"
            );
        }
    }
    // The agent's own credential.
    let cred = d["context_credential"].as_str().unwrap();
    for uri in &paths {
        let (s, v) = status(("authorization", bearer(cred)), uri.clone()).await;
        assert_eq!(s, 401, "{v}");
    }

    // With emergency access the org owner reads the transcript, and still no details.
    let (s, v) =
        r.h.call_tok(
            &org_owner,
            Method::POST,
            &format!("/v1/workspaces/{}/emergency-access", r.ws),
            Some(json!({"reason": "incident review of the reported messages"})),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    let (s, _) = status(("cookie", cookie(&org_owner)), events_uri.clone()).await;
    assert_eq!(s, 200);
    for uri in &paths {
        let (s, v) = status(("cookie", cookie(&org_owner)), uri.clone()).await;
        assert_eq!(s, 403, "{v}");
        assert_eq!(v["error"]["code"], "details_emergency", "{v}");
        assert!(!v.to_string().contains("\"in\""), "{v}");
    }

    // Their export leaves the details out; the person's carries them.
    let export = format!("/v1/conversations/{}/export", lv.conv);
    let (s, v) = status(("cookie", cookie(&org_owner)), export.clone()).await;
    assert_eq!(s, 200, "{v}");
    assert!(v.get("details").is_none(), "{v}");
    let (s, v) = status(("cookie", r.cookie.clone()), export).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["details"].as_array().unwrap().len(), 2);
    assert_eq!(v["details"][0]["body"], "in");

    // A turn of another conversation, and a detail of another turn, are not found.
    let other = r.boot("readers2").await;
    let od = r.deliver().await;
    let other_turn = od["turn_id"].as_str().unwrap().to_owned();
    start(&r, &other, &other_turn).await;
    let (s, v) = r
        .user_call(Method::GET, &base(lv.conv, &other_turn), None)
        .await;
    assert_eq!(s, 404, "{v}");
    let (s, v) = r
        .user_call(
            Method::GET,
            &format!("{}/{id}", base(other.conv, &other_turn)),
            None,
        )
        .await;
    assert_eq!(s, 404, "{v}");
}

#[tokio::test]
async fn redaction_removes_a_turns_details_for_good_and_deletion_takes_them_too() {
    let r = rig().await;
    let (lv, turn) = running(&r, "red").await;
    events(&r, &lv, &turn, one_call("a", "in", "out")).await;
    assert_eq!(rows(&r, &turn).await, 2);

    // Redacting one event of the running turn removes all its details.
    let seq: i64 = sqlx::query_scalar(
        "SELECT seq FROM transcript_events WHERE conversation_id = $1 AND type = 'turn.queued'",
    )
    .bind(lv.conv)
    .fetch_one(r.h.pool())
    .await
    .unwrap();
    let (s, v) = r
        .user_call(
            Method::POST,
            &format!("/v1/conversations/{}/events/{seq}/redact", lv.conv),
            Some(json!({})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(rows(&r, &turn).await, 0);
    // A later report stores nothing.
    events(
        &r,
        &lv,
        &turn,
        vec![detail(7, "tool_output", "c1", "again")],
    )
    .await;
    assert_eq!(rows(&r, &turn).await, 0);
    let (_, v) = list(&r, &lv, &turn).await;
    assert_eq!(v["removed"], true, "{v}");

    // Redacting the whole turn does the same.
    let (lv2, turn2) = running(&r, "red2").await;
    events(&r, &lv2, &turn2, one_call("a", "in", "out")).await;
    let (s, v) = r
        .user_call(
            Method::POST,
            &format!("/v1/turns/{turn2}/redact"),
            Some(json!({})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(rows(&r, &turn2).await, 0);

    // Deleting a conversation deletes its details.
    let (lv3, turn3) = running(&r, "del").await;
    events(&r, &lv3, &turn3, one_call("a", "in", "out")).await;
    done(&r, &lv3, &turn3).await;
    let (s, v) = r
        .user_call(
            Method::DELETE,
            &format!("/v1/conversations/{}", lv3.conv),
            None,
        )
        .await;
    assert_eq!(s, 204, "{v}");
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM turn_details")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    assert_eq!(left, 0);
}

/// Every stored row outside `turn_details` that holds `needle`, as `table: row`.
async fn anywhere(r: &Rig, needle: &str) -> Vec<String> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
          WHERE table_schema = current_schema() AND table_type = 'BASE TABLE' \
            AND table_name <> 'turn_details'",
    )
    .fetch_all(r.h.pool())
    .await
    .unwrap();
    assert!(
        tables.iter().any(|t| t == "transcript_events"),
        "{tables:?}"
    );
    let mut found = Vec::new();
    for t in tables {
        let hits: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT to_jsonb(x)::text FROM \"{t}\" x WHERE strpos(to_jsonb(x)::text, $1) > 0"
        )))
        .bind(needle)
        .fetch_all(r.h.pool())
        .await
        .unwrap();
        found.extend(hits.into_iter().map(|row| format!("{t}: {row}")));
    }
    found
}

#[tokio::test]
async fn a_detail_reaches_no_other_surface() {
    let r = rig().await;
    let (lv, turn) = running(&r, "canary").await;
    let mut all = one_call(
        "Looking.",
        &format!("echo {CANARY}-in"),
        &format!("{CANARY}-out"),
    );
    // A subagent's text and a finished block of thinking, its own and the turn's.
    for (n, part, parent) in [
        (7, "text", Some("c1")),
        (8, "thinking", Some("c1")),
        (9, "thinking", None),
    ] {
        all.push(ev(
            n,
            "detail",
            json!({"part": part, "parent_call_id": parent, "body": format!("{CANARY}-{part}")}),
        ));
    }
    events(&r, &lv, &turn, all).await;
    done(&r, &lv, &turn).await;
    assert_eq!(rows(&r, &turn).await, 5);
    // No row of any other table: transcript, search, timeline, channel operations, webhooks,
    // notifications, audit, evals, memory.
    assert_eq!(anywhere(&r, CANARY).await, Vec::<String>::new());
    let agent = lv.agent;
    for uri in [
        format!("/v1/conversations/{}/events", lv.conv),
        format!("/v1/conversations/{}", lv.conv),
        format!("/v1/agents/{agent}/conversations"),
        format!("/v1/agents/{agent}/timeline"),
        format!("/v1/workspaces/{}/messages/search?q={CANARY}", r.ws),
    ] {
        let (s, v) = r.user_call(Method::GET, &uri, None).await;
        assert_eq!(s, 200, "{uri} {v}");
        assert!(!v.to_string().contains(&format!("{CANARY}-")), "{uri} {v}");
    }
}

async fn tool(r: &Rig, lv: &Live, conv: Uuid, turn: &str, name: &str, args: Value) -> Value {
    let (s, v) = r
        .runner(
            Some(r.rep),
            "/v1/runner/tool-calls",
            json!({"sandbox_id": lv.sb, "boot_id": lv.boot, "call_id": format!("t-{}", Uuid::now_v7()),
                   "conversation_id": conv, "turn_id": turn, "tool": name, "args": args}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    v
}

/// SEC-213 (4): a turn outside the person's direct chat that reads it stores no details and
/// streams no thinking from then on. The tool call is the one both the harness's tools and
/// `aurora-agent` in a shell make.
#[tokio::test]
async fn a_turn_that_reads_a_private_chat_elsewhere_stores_no_more_details() {
    let r = rig().await;
    let (lv, first) = running(&r, "private").await;
    // Said in the direct chat.
    events(
        &r,
        &lv,
        &first,
        vec![ev(
            1,
            "text.delta",
            json!({"message_id": "m", "delta": "the pelican password is in the drawer"}),
        )],
    )
    .await;
    done(&r, &lv, &first).await;

    for (label, read) in [("search", true), ("read", false)] {
        // Another conversation of the same person with the agent, not their direct chat.
        let (_, key) = {
            let me: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'm@x.io'")
                .fetch_one(r.h.pool())
                .await
                .unwrap();
            r.h.api_key(me, r.org, Some(r.ws), false).await
        };
        let auth = bearer(&key);
        let (s, _, c) =
            r.h.send(
                Method::POST,
                &format!("/v1/agents/{}/conversations", lv.agent),
                &[("authorization", &auth)],
                Some(json!({"external_ref": format!("chan-{label}")})),
            )
            .await;
        assert!(s.is_success(), "{c}");
        let conv: Uuid = c["id"].as_str().unwrap().parse().unwrap();
        let (s, _, m) =
            r.h.send(
                Method::POST,
                &format!("/v1/conversations/{conv}/messages"),
                &[("authorization", &auth)],
                Some(json!({"text": "what did I say?"})),
            )
            .await;
        assert_eq!(s, 202, "{m}");
        let d = r.deliver().await;
        let turn = d["turn_id"].as_str().unwrap().to_owned();
        start(&r, &lv, &turn).await;
        // Before the read, details are stored.
        events(&r, &lv, &turn, vec![detail(1, "tool_input", "a", "before")]).await;
        assert_eq!(rows(&r, &turn).await, 1);

        let got = if read {
            tool(
                &r,
                &lv,
                conv,
                &turn,
                "conversation_search",
                json!({"query": "pelican"}),
            )
            .await
        } else {
            let seq: i64 = sqlx::query_scalar(
                "SELECT seq FROM transcript_events WHERE conversation_id = $1 AND type = 'text'",
            )
            .bind(lv.conv)
            .fetch_one(r.h.pool())
            .await
            .unwrap();
            tool(
                &r,
                &lv,
                conv,
                &turn,
                "conversation_read",
                json!({"conversation_id": lv.conv, "seq": seq}),
            )
            .await
        };
        assert!(got.to_string().contains("pelican"), "{got}");

        let mut bus =
            r.h.state
                .conversation_bus
                .subscribe(r.h.pool())
                .await
                .unwrap();
        events(
            &r,
            &lv,
            &turn,
            vec![
                detail(
                    2,
                    "tool_output",
                    "a",
                    "the pelican password is in the drawer",
                ),
                ev(3, "thinking.delta", json!({"delta": "pelican thought"})),
                ev(4, "activity", json!({"line": "still working"})),
            ],
        )
        .await;
        assert_eq!(rows(&r, &turn).await, 1, "{label}");
        // The next delta on the bus is the activity line: the thinking was not published.
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(10), bus.recv())
                .await
                .expect("no delta")
                .unwrap()
            {
                aurora_api::domains::conversations::bus::BusMsg::Delta { kind, .. } => {
                    assert_eq!(kind, "activity", "{label}");
                    break;
                }
                _ => continue,
            }
        }
        let (_, v) = r.user_call(Method::GET, &base(conv, &turn), None).await;
        assert_eq!(v["withheld"], true, "{v}");
        done(&r, &lv, &turn).await;
    }
}

/// The harness session keeps what it read, so a later turn of the same conversation can show it: that
/// turn stores nothing and publishes no thinking either. Turns before the read keep theirs.
#[tokio::test]
async fn the_turns_after_a_private_read_store_no_details_either() {
    let r = rig().await;
    let (lv, first) = running(&r, "later").await;
    events(
        &r,
        &lv,
        &first,
        vec![ev(
            1,
            "text.delta",
            json!({"message_id": "m", "delta": "the pelican password is in the drawer"}),
        )],
    )
    .await;
    done(&r, &lv, &first).await;

    let me: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'm@x.io'")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let (_, key) = r.h.api_key(me, r.org, Some(r.ws), false).await;
    let auth = bearer(&key);
    let (s, _, c) =
        r.h.send(
            Method::POST,
            &format!("/v1/agents/{}/conversations", lv.agent),
            &[("authorization", &auth)],
            Some(json!({"external_ref": "chan-later"})),
        )
        .await;
    assert!(s.is_success(), "{c}");
    let conv: Uuid = c["id"].as_str().unwrap().parse().unwrap();
    let mut turns = Vec::new();
    for (i, text) in ["hello", "what did I say?", "and now?"].iter().enumerate() {
        let (s, _, m) =
            r.h.send(
                Method::POST,
                &format!("/v1/conversations/{conv}/messages"),
                &[("authorization", &auth)],
                Some(json!({"text": text})),
            )
            .await;
        assert_eq!(s, 202, "{m}");
        let d = r.deliver().await;
        let turn = d["turn_id"].as_str().unwrap().to_owned();
        start(&r, &lv, &turn).await;
        let mut bus =
            r.h.state
                .conversation_bus
                .subscribe(r.h.pool())
                .await
                .unwrap();
        if i == 1 {
            let got = tool(
                &r,
                &lv,
                conv,
                &turn,
                "conversation_search",
                json!({"query": "pelican"}),
            )
            .await;
            assert!(got.to_string().contains("pelican"), "{got}");
        }
        events(
            &r,
            &lv,
            &turn,
            vec![
                ev(1, "thinking.delta", json!({"delta": "a thought"})),
                detail(2, "tool_input", "a", "cat notes.txt"),
                ev(3, "activity", json!({"line": "still working"})),
            ],
        )
        .await;
        // The first delta on the bus says whether the thought went out.
        let expected = if i == 0 { "thinking.delta" } else { "activity" };
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(10), bus.recv())
                .await
                .expect("no delta")
                .unwrap()
            {
                aurora_api::domains::conversations::bus::BusMsg::Delta { kind, .. } => {
                    assert_eq!(kind, expected, "turn {i}");
                    break;
                }
                _ => continue,
            }
        }
        done(&r, &lv, &turn).await;
        turns.push(turn);
    }
    for (i, turn) in turns.iter().enumerate() {
        let before_the_read = i == 0;
        assert_eq!(rows(&r, turn).await, i64::from(before_the_read), "turn {i}");
        let (_, v) = r.user_call(Method::GET, &base(conv, turn), None).await;
        assert_eq!(v["withheld"], !before_the_read, "turn {i}: {v}");
    }
}

/// A subagent's prompt, text and calls are listed under the call that started it, not among the
/// turn's own rows, and add no transcript event.
#[tokio::test]
async fn a_subagents_thread_is_listed_under_its_call() {
    let r = rig().await;
    let (lv, turn) = running(&r, "sub").await;
    let said = |n: u64, part: &str, parent: &str, body: &str| {
        ev(
            n,
            "detail",
            json!({"part": part, "parent_call_id": parent, "message_id": "m9", "body": body}),
        )
    };
    let mut inner = detail(4, "tool_input", "b1", "echo hi");
    inner["event"]["parent_call_id"] = json!("a1");
    let status = events(
        &r,
        &lv,
        &turn,
        vec![
            detail(1, "tool_input", "a1", "{}"),
            said(2, "prompt", "a1", "find it"),
            said(3, "text", "a1", "looking, token=s3cr3t-value"),
            inner,
            // Text with no call it belongs to is nobody's thread.
            ev(5, "detail", json!({"part": "text", "body": "stray"})),
        ],
    )
    .await;
    assert_eq!(status, "applied");

    let (s, top) = list(&r, &lv, &turn).await;
    assert_eq!(s, 200, "{top}");
    let top = top["items"].as_array().unwrap().clone();
    assert_eq!(top.len(), 1, "{top:?}");
    assert_eq!(
        (&top[0]["call_id"], &top[0]["children"]),
        (&json!("a1"), &json!(3))
    );
    let (_, thread) = r
        .user_call(
            Method::GET,
            &format!("{}?parent=a1", base(lv.conv, &turn)),
            None,
        )
        .await;
    let parts: Vec<&str> = thread["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["part"].as_str().unwrap())
        .collect();
    assert_eq!(parts, ["prompt", "text", "tool_input"], "{thread}");
    assert!(!thread.to_string().contains("s3cr3t"), "{thread}");
    let (_, transcript) = r
        .user_call(
            Method::GET,
            &format!("/v1/conversations/{}/events", lv.conv),
            None,
        )
        .await;
    assert!(!transcript.to_string().contains("looking"), "{transcript}");
}

/// Reading only the conversation the turn is in, or one that is not direct, withholds nothing.
#[tokio::test]
async fn a_turn_that_reads_its_own_chat_keeps_its_details() {
    let r = rig().await;
    let (lv, turn) = running(&r, "own").await;
    let got = tool(
        &r,
        &lv,
        lv.conv,
        &turn,
        "conversation_search",
        json!({"query": "hello"}),
    )
    .await;
    assert!(got.to_string().contains("hello"), "{got}");
    events(&r, &lv, &turn, vec![detail(1, "tool_input", "a", "x")]).await;
    assert_eq!(rows(&r, &turn).await, 1);
}

/// What a conversation's live stream carries for `token` until the activity line `last`.
async fn read_stream(body: &mut axum::body::Body, last: &str) -> String {
    let mut got = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    while !got.contains(last) {
        let frame = tokio::time::timeout_at(deadline, body.frame())
            .await
            .unwrap_or_else(|_| panic!("no {last:?} in {got}"))
            .expect("the stream ended")
            .unwrap();
        if let Some(data) = frame.data_ref() {
            got.push_str(&String::from_utf8_lossy(data));
        }
    }
    got
}

#[tokio::test]
async fn an_emergency_readers_stream_has_no_thinking_and_no_details_ping() {
    let r = rig().await;
    let (lv, turn) = running(&r, "stream").await;
    let org_owner = r.h.user("orgowner@x.io", false).await;
    r.h.member(r.org, org_owner, "owner", "active").await;
    let (_, owner_session) = r.h.good_session(org_owner).await;
    let (s, v) =
        r.h.call_tok(
            &owner_session,
            Method::POST,
            &format!("/v1/workspaces/{}/emergency-access", r.ws),
            Some(json!({"reason": "incident review of the reported messages"})),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    let app = test_router(r.h.state.clone());
    let mut streams = Vec::new();
    for who in [r.cookie.clone(), cookie(&owner_session)] {
        let res = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri(format!("/v1/conversations/{}/stream", lv.conv))
                    .header("cookie", who)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), 200);
        streams.push(axum::body::Body::new(res.into_body()));
    }
    let working = |n: u64, line: &str| ev(n, "activity", json!({ "line": line }));
    events(
        &r,
        &lv,
        &turn,
        vec![
            working(1, "first marker"),
            ev(2, "thinking.delta", json!({"delta": "a private thought"})),
            detail(3, "tool_input", "a", "ls"),
        ],
    )
    .await;
    // Past the details ping, which goes at most once a second.
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    events(&r, &lv, &turn, vec![working(4, "last marker")]).await;
    let own = read_stream(&mut streams[0], "last marker").await;
    assert!(own.contains("a private thought"), "{own}");
    assert!(own.contains("details.changed"), "{own}");
    let emergency = read_stream(&mut streams[1], "last marker").await;
    assert!(emergency.contains("first marker"), "{emergency}");
    assert!(!emergency.contains("a private thought"), "{emergency}");
    assert!(!emergency.contains("details.changed"), "{emergency}");
}

/// A report may carry far more than a detail may hold: such a body is refused before anything
/// reads through it.
#[tokio::test]
async fn a_body_over_the_limit_is_not_stored() {
    let r = rig().await;
    let (lv, turn) = running(&r, "over").await;
    let hostile = "sk-".repeat(80_000);
    let status = events(
        &r,
        &lv,
        &turn,
        vec![
            detail(1, "tool_output", "a", &hostile),
            detail(2, "tool_output", "b", "small"),
        ],
    )
    .await;
    assert_eq!(status, "applied");
    assert_eq!(rows(&r, &turn).await, 1);
}

#[tokio::test]
async fn ids_and_names_lose_control_characters() {
    let r = rig().await;
    let (lv, turn) = running(&r, "ids").await;
    let status = events(
        &r,
        &lv,
        &turn,
        vec![ev(
            1,
            "detail",
            json!({"part": "tool_input\u{0}", "call_id": "c\u{0}-1\n", "name": "Ba\u{0}sh\u{202e}", "body": "x"}),
        )],
    )
    .await;
    assert_eq!(status, "applied");
    let (_, v) = list(&r, &lv, &turn).await;
    assert_eq!(v["items"][0]["part"], "tool_input", "{v}");
    assert_eq!(v["items"][0]["call_id"], "c-1", "{v}");
    assert_eq!(v["items"][0]["name"], "Bash", "{v}");
}

/// The marks are read on every report: finding a conversation's marked turn must not read every
/// turn there is.
#[tokio::test]
async fn the_marks_are_found_by_an_index() {
    let r = rig().await;
    let mut conn = r.h.pool().acquire().await.unwrap();
    sqlx::query("SET enable_seqscan = off")
        .execute(&mut *conn)
        .await
        .unwrap();
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN {}",
        aurora_db::repo::turn_details::MARKS_SQL.replace("$1", &format!("'{}'", Uuid::nil()))
    )))
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    sqlx::query("RESET enable_seqscan")
        .execute(&mut *conn)
        .await
        .unwrap();
    assert!(
        plan.join("\n").contains("turns_details_withheld_idx"),
        "{plan:#?}"
    );
}

/// The next turn of the person's direct chat, running.
async fn next_turn(r: &Rig, lv: &Live, text: &str) -> String {
    let me: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'm@x.io'")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let (_, key) = r.h.api_key(me, r.org, Some(r.ws), false).await;
    let auth = bearer(&key);
    let (s, _, m) =
        r.h.send(
            Method::POST,
            &format!("/v1/conversations/{}/messages", lv.conv),
            &[("authorization", &auth)],
            Some(json!({"text": text})),
        )
        .await;
    assert_eq!(s, 202, "{m}");
    let d = r.deliver().await;
    let turn = d["turn_id"].as_str().unwrap().to_owned();
    start(r, lv, &turn).await;
    turn
}

/// A later turn that read the redacted words back has a copy of them in what the read returned.
#[tokio::test]
async fn redaction_removes_the_details_of_later_turns_that_read_conversations() {
    let r = rig().await;
    let (lv, first) = running(&r, "copies").await;
    events(
        &r,
        &lv,
        &first,
        vec![ev(
            1,
            "text.delta",
            json!({"message_id": "m", "delta": "the pelican password is in the drawer"}),
        )],
    )
    .await;
    done(&r, &lv, &first).await;
    let seq: i64 = sqlx::query_scalar(
        "SELECT seq FROM transcript_events WHERE conversation_id = $1 AND type = 'text'",
    )
    .bind(lv.conv)
    .fetch_one(r.h.pool())
    .await
    .unwrap();

    let mut turns = Vec::new();
    for (text, read) in [
        (
            "search",
            Some(("conversation_search", json!({"query": "pelican"}))),
        ),
        (
            "read",
            Some((
                "conversation_read",
                json!({"conversation_id": lv.conv, "seq": seq}),
            )),
        ),
        ("neither", None),
    ] {
        let turn = next_turn(&r, &lv, text).await;
        if let Some((name, args)) = read {
            let got = tool(&r, &lv, lv.conv, &turn, name, args).await;
            assert!(got.to_string().contains("pelican"), "{got}");
        }
        events(
            &r,
            &lv,
            &turn,
            vec![detail(1, "tool_output", "a", "pelican")],
        )
        .await;
        assert_eq!(rows(&r, &turn).await, 1, "{text}");
        done(&r, &lv, &turn).await;
        turns.push(turn);
    }

    let (s, v) = r
        .user_call(
            Method::POST,
            &format!("/v1/conversations/{}/events/{seq}/redact", lv.conv),
            Some(json!({})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    for (turn, kept) in turns.iter().zip([0, 0, 1]) {
        assert_eq!(rows(&r, turn).await, kept);
        let (_, v) = list(&r, &lv, turn).await;
        assert_eq!(v["removed"], kept == 0, "{v}");
    }
}

/// The ping goes out only once what it speaks of is committed: a report that fails at its
/// commit sends none. (The failing commit is a trigger of this test's own database.)
#[tokio::test]
async fn details_changed_is_not_sent_for_a_report_that_did_not_commit() {
    let r = rig().await;
    let (lv, turn) = running(&r, "nocommit").await;
    for sql in [
        "CREATE FUNCTION fail_at_commit() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'fails at commit'; END $$",
        "CREATE CONSTRAINT TRIGGER fail_at_commit AFTER INSERT ON turn_details \
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_at_commit()",
    ] {
        sqlx::query(sql).execute(r.h.pool()).await.unwrap();
    }
    let mut bus =
        r.h.state
            .conversation_bus
            .subscribe(r.h.pool())
            .await
            .unwrap();
    let (s, v) = r
        .runner(
            Some(r.rep),
            "/v1/runner/reports",
            json!({"reports": [{"report_id": Uuid::now_v7(), "sandbox_id": lv.sb,
                "boot_id": lv.boot, "kind": "turn.events", "turn_id": turn,
                "events": [detail(1, "tool_output", "a", "x")]}]}),
        )
        .await;
    assert!(s >= 500, "{s} {v}");
    let got = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let aurora_api::domains::conversations::bus::BusMsg::Delta { kind, .. } =
                bus.recv().await.unwrap()
                && kind == "details.changed"
            {
                break;
            }
        }
    })
    .await;
    assert!(got.is_err(), "a ping for rows that were never committed");
}

struct Person {
    cookie: String,
}

async fn person(r: &Rig, email: &str, ws_role: &str) -> Person {
    let id = r.h.user(email, false).await;
    r.h.member(r.org, id, "member", "active").await;
    r.h.bind_ws(r.ws, id, ws_role).await;
    let (_, tok) = r.h.good_session(id).await;
    Person {
        cookie: cookie(&tok),
    }
}

/// A conversation of the agent that every member of the workspace reads.
async fn shared_conversation(r: &Rig, lv: &Live, name: &str) -> Uuid {
    let me: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'm@x.io'")
        .fetch_one(r.h.pool())
        .await
        .unwrap();
    let (_, key) = r.h.api_key(me, r.org, Some(r.ws), false).await;
    let (s, _, c) =
        r.h.send(
            Method::POST,
            &format!("/v1/agents/{}/conversations", lv.agent),
            &[("authorization", &bearer(&key))],
            Some(json!({"external_ref": name})),
        )
        .await;
    assert!(s.is_success(), "{c}");
    c["id"].as_str().unwrap().parse().unwrap()
}

/// A turn that `who` starts in `conv`, running.
async fn turn_of(r: &Rig, lv: &Live, who: &str, conv: Uuid, text: &str) -> String {
    let (s, v) =
        r.h.call(
            who,
            Method::POST,
            &format!("/v1/conversations/{conv}/messages"),
            Some(json!({"text": text})),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    let turn = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
    start(r, lv, &turn).await;
    turn
}

/// The `seq` of the message that started `turn`.
async fn queued_seq(r: &Rig, turn: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT seq FROM transcript_events WHERE turn_id = $1::uuid AND type = 'turn.queued'",
    )
    .bind(turn)
    .fetch_one(r.h.pool())
    .await
    .unwrap()
}

async fn redact_event(r: &Rig, who: &str, conv: Uuid, seq: i64) {
    let (s, v) =
        r.h.call(
            who,
            Method::POST,
            &format!("/v1/conversations/{conv}/events/{seq}/redact"),
            Some(json!({})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
}

async fn other_turns_audited(r: &Rig, conv: Uuid) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT (metadata->>'details_other_turns')::bigint FROM audit_log \
          WHERE action = 'transcript_event.redact' AND target_id = $1 ORDER BY created_at",
    )
    .bind(conv.to_string())
    .fetch_all(r.h.pool())
    .await
    .unwrap()
}

/// A turn with one stored detail, after it read what `read` names, if anything.
async fn turn_that_read(
    r: &Rig,
    lv: &Live,
    who: &str,
    conv: Uuid,
    text: &str,
    read: Option<(&str, Value)>,
) -> String {
    let turn = turn_of(r, lv, who, conv, text).await;
    if let Some((name, args)) = read {
        tool(r, lv, conv, &turn, name, args).await;
    }
    events(r, lv, &turn, vec![detail(1, "tool_output", "a", "x")]).await;
    assert_eq!(rows(r, &turn).await, 1, "{text}");
    done(r, lv, &turn).await;
    turn
}

/// A redaction takes the details of the turns that read this conversation, and of no other turn
/// that merely used a conversation tool; each removal is audited with how many.
#[tokio::test]
async fn redaction_takes_only_the_turns_that_read_this_conversation() {
    let r = rig().await;
    let (lv, first) = running(&r, "narrow").await;
    done(&r, &lv, &first).await;
    let shared = shared_conversation(&r, &lv, "chan-narrow").await;
    let a = r.cookie.clone();
    let said = turn_of(&r, &lv, &a, shared, "the pelican password is in the drawer").await;
    done(&r, &lv, &said).await;

    let b = person(&r, "b@x.io", "member").await;
    let (s, v) =
        r.h.call(
            &b.cookie,
            Method::POST,
            &format!("/v1/agents/{}/conversations/direct", lv.agent),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let own: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    let walrus = turn_of(&r, &lv, &b.cookie, own, "my walrus").await;
    done(&r, &lv, &walrus).await;

    let search = |q: &str| Some(("conversation_search", json!({"query": q})));
    let kept = turn_that_read(&r, &lv, &b.cookie, own, "one", search("walrus")).await;
    let searched = turn_that_read(&r, &lv, &b.cookie, own, "two", search("pelican")).await;
    let seq = queued_seq(&r, &said).await;
    let read = Some((
        "conversation_read",
        json!({"conversation_id": shared, "seq": seq}),
    ));
    let read_it = turn_that_read(&r, &lv, &b.cookie, own, "three", read).await;

    redact_event(&r, &a, shared, seq).await;
    assert_eq!(rows(&r, &kept).await, 1);
    assert_eq!(rows(&r, &searched).await, 0);
    assert_eq!(rows(&r, &read_it).await, 0);
    assert_eq!(other_turns_audited(&r, shared).await, [2]);
    // A repeat removes by the same rule, and is audited too.
    redact_event(&r, &a, shared, seq).await;
    assert_eq!(rows(&r, &kept).await, 1);
    assert_eq!(other_turns_audited(&r, shared).await, [2, 2]);
}

/// Deleting a conversation takes the details of the turns that read it.
#[tokio::test]
async fn deleting_a_conversation_takes_the_details_of_the_turns_that_read_it() {
    let r = rig().await;
    let (lv, first) = running(&r, "delread").await;
    done(&r, &lv, &first).await;
    let shared = shared_conversation(&r, &lv, "chan-delread").await;
    let a = r.cookie.clone();
    let said = turn_of(&r, &lv, &a, shared, "the pelican password is in the drawer").await;
    done(&r, &lv, &said).await;
    let read = Some(("conversation_search", json!({"query": "pelican"})));
    let reader = turn_that_read(&r, &lv, &a, lv.conv, "one", read).await;
    let other = turn_that_read(&r, &lv, &a, lv.conv, "two", None).await;

    let owner = person(&r, "owner@x.io", "owner").await;
    let (s, v) =
        r.h.call(
            &owner.cookie,
            Method::DELETE,
            &format!("/v1/conversations/{shared}"),
            None,
        )
        .await;
    assert_eq!(s, 204, "{v}");
    assert_eq!(rows(&r, &reader).await, 0);
    assert_eq!(rows(&r, &other).await, 1);
    let (_, v) = list(&r, &lv, &reader).await;
    assert_eq!(v["removed"], true, "{v}");
}

/// A redaction that is under way while a turn reads: either the redaction finds the turn, or the
/// read returns the redacted message. Never the words and no record of them.
#[tokio::test]
async fn a_read_cannot_slip_between_a_redaction_and_its_record() {
    for name in ["conversation_read", "conversation_search"] {
        let r = rig().await;
        let (lv, first) = running(&r, "race").await;
        done(&r, &lv, &first).await;
        let shared = shared_conversation(&r, &lv, "chan-race").await;
        let a = r.cookie.clone();
        let said = turn_of(&r, &lv, &a, shared, "the pelican password is in the drawer").await;
        events(&r, &lv, &said, vec![detail(1, "tool_output", "a", "x")]).await;
        done(&r, &lv, &said).await;
        let seq = queued_seq(&r, &said).await;
        let turn = turn_of(&r, &lv, &a, lv.conv, "read it").await;
        let args = if name == "conversation_read" {
            json!({"conversation_id": shared, "seq": seq})
        } else {
            json!({"query": "pelican"})
        };

        // Holds the redaction where it has looked for readers and not committed: it waits for
        // the row of the turn whose details it removes.
        let mut held = r.h.pool().begin().await.unwrap();
        sqlx::query("SELECT id FROM turns WHERE id = $1::uuid FOR UPDATE")
            .bind(&said)
            .execute(&mut *held)
            .await
            .unwrap();
        let read_done = std::sync::atomic::AtomicBool::new(false);
        let waiting = async |n: i64| {
            let w: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                  WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(r.h.pool())
            .await
            .unwrap();
            w >= n
        };
        let pause = || tokio::time::sleep(std::time::Duration::from_millis(20));
        let (_, got, ()) = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            futures::future::join3(
                redact_event(&r, &a, shared, seq),
                async {
                    while !waiting(1).await {
                        pause().await;
                    }
                    let got = tool(&r, &lv, lv.conv, &turn, name, args.clone()).await;
                    read_done.store(true, std::sync::atomic::Ordering::SeqCst);
                    got
                },
                async {
                    while !(waiting(2).await || read_done.load(std::sync::atomic::Ordering::SeqCst))
                    {
                        pause().await;
                    }
                    held.commit().await.unwrap();
                },
            ),
        )
        .await
        .expect("the race did not finish");
        // (The conversation's title is another matter: it is not what a redaction changes.)
        let value = &got["content"][0]["value"];
        let said: Vec<String> = [("messages", "text"), ("hits", "snippet")]
            .iter()
            .flat_map(|(list, key)| {
                value[*list]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(move |v| v[*key].to_string())
            })
            .collect();
        assert!(!said.join(" ").contains("drawer"), "{name}: {got}");
    }
}

/// A message sent while a turn runs is an event of its own follow-up, but the turn that used it is
/// the one it was steered into, or the one it became: redacting it takes that turn's details.
#[tokio::test]
async fn redacting_a_follow_up_takes_the_details_of_the_turn_that_used_it() {
    for how in ["delivered", "joined", "promoted"] {
        let r = rig().await;
        let (lv, parent) = running(&r, "follow").await;
        events(&r, &lv, &parent, vec![detail(1, "tool_output", "a", "x")]).await;
        let v = r.say(lv.conv, "the heron password").await;
        let followup = v["followup"]["id"].as_str().unwrap().to_owned();
        let used = if how == "promoted" {
            done(&r, &lv, &parent).await;
            let turn = r.deliver().await["turn_id"].as_str().unwrap().to_owned();
            start(&r, &lv, &turn).await;
            events(&r, &lv, &turn, vec![detail(1, "tool_output", "b", "heron")]).await;
            turn
        } else {
            let (s, v) = r
                .user_call(
                    Method::POST,
                    &format!("/v1/followups/{followup}/steer"),
                    None,
                )
                .await;
            assert_eq!(s, 202, "{v}");
            let items = r.work().await;
            assert!(
                items.iter().any(|i| i["kind"] == "turn.message"),
                "{items:?}"
            );
            if how == "joined" {
                let joined = ev(2, "message.joined", json!({"followup_id": followup}));
                events(&r, &lv, &parent, vec![joined]).await;
                let status: String =
                    sqlx::query_scalar("SELECT status FROM turns WHERE id = $1::uuid")
                        .bind(&followup)
                        .fetch_one(r.h.pool())
                        .await
                        .unwrap();
                assert_eq!(status, "joined");
            }
            parent.clone()
        };
        assert_eq!(rows(&r, &used).await, 1, "{how}");

        let seq = queued_seq(&r, &followup).await;
        redact_event(&r, &r.cookie, lv.conv, seq).await;
        assert_eq!(rows(&r, &used).await, 0, "{how}");
        let (_, v) = list(&r, &lv, &used).await;
        assert_eq!(v["removed"], true, "{how}: {v}");
    }
}
