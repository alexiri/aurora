#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common::*;
use aurora_db::bus::{BusEvent, Channel, Listener};
use http::{Method, Request};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

pub struct Fx {
    pub org: Uuid,
    pub ws: Uuid,
    pub agent: Uuid,
    pub gw: Uuid,
}

pub async fn fixture(h: &Harness) -> Fx {
    let org = h.org().await;
    let ws = h.workspace(org).await;
    let agent = agent(h, org, ws, "bot").await;
    let gw = Uuid::now_v7();
    sqlx::query("INSERT INTO gateway_instances (id, hostname, version, started_at, last_seen_at) VALUES ($1,'h','0',now(),now())")
        .bind(gw).execute(h.pool()).await.unwrap();
    Fx { org, ws, agent, gw }
}

pub async fn agent(h: &Harness, org: Uuid, ws: Uuid, handle: &str) -> Uuid {
    h.byo_agent(org, ws, handle, "Bot").await
}

pub async fn approval(h: &Harness, f: &Fx, ws: Uuid, agent: Uuid, batch: Option<&str>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO approvals (id, org_id, workspace_id, agent_id, gateway_instance_id, method, host, path,
            summary, batch_id, status, deadline)
         VALUES ($1,$2,$3,$4,$5,'POST','api.example.com','/x',
            '{\"title\":\"T\",\"fields\":[{\"label\":\"a\",\"value\":\"b\"}],\"text\":null,\"link\":null,\"group\":null,\"source\":\"generic\"}',
            $6,'pending', now() + interval '5 minutes')",
    )
    .bind(id).bind(f.org).bind(ws).bind(agent).bind(f.gw).bind(batch)
    .execute(h.pool()).await.unwrap();
    id
}

/// (P6-GL2-4C, C-1264) `summary.raw` is true for a stored raw card (the gateway test
/// `a_raw_card_hold_shows_the_request_and_is_never_parked` proves the gateway writes it) and
/// reads false for an older card that has no such key.
#[tokio::test]
async fn the_card_says_whether_it_is_raw() {
    let h = Harness::new().await;
    let f = fixture(&h).await;
    let o = h.user("o@x.io", false).await;
    h.member(f.org, o, "owner", "active").await;
    h.bind_ws(f.ws, o, "approver").await;
    let (_, t) = h.good_session(o).await;
    let older = approval(&h, &f, f.ws, f.agent, None).await;
    let raw = approval(&h, &f, f.ws, f.agent, None).await;
    sqlx::query("UPDATE approvals SET summary = jsonb_set(summary, '{raw}', 'true') WHERE id = $1")
        .bind(raw)
        .execute(h.pool())
        .await
        .unwrap();
    let (s, v) = h
        .call(
            &cookie(&t),
            Method::GET,
            &format!("/v1/workspaces/{}/approvals?status=pending", f.ws),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let of = |id: Uuid| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == id.to_string())
            .unwrap_or_else(|| panic!("{id} not listed: {v}"))["summary"]["raw"]
            .clone()
    };
    assert_eq!(of(raw), json!(true), "{v}");
    assert_eq!(of(older), json!(false), "{v}");
}

async fn notify(h: &Harness, id: Uuid, ws: Uuid, ev: &str) {
    aurora_db::bus::notify(
        h.pool(),
        Channel::Approval,
        &json!({"id": id, "workspace_id": ws, "event": ev}),
    )
    .await
    .unwrap();
}

async fn post(h: &Harness, uri: &str, auth: (&str, &str), body: Value) -> (u16, Value) {
    let (s, _, v) = h
        .send(
            Method::POST,
            uri,
            &[(auth.0, auth.1), ("origin", ORIGIN)],
            Some(body),
        )
        .await;
    (s.as_u16(), v)
}

/// (FIX-109, 07 §Approval deadlines "Expiry still denies") An approval still `pending` past its
/// deadline (the 10 s sweep with its 30 s grace has not run, or is down) cannot be approved,
/// denied or batch-approved: the answer is 409 `already_decided` and the approval is `expired`
/// in the same transaction.
#[tokio::test]
async fn a_decision_after_the_deadline_is_refused_and_expires_the_approval() {
    let h = Harness::new().await;
    let f = fixture(&h).await;
    let approver = h.user("ap@x.io", false).await;
    h.member(f.org, approver, "member", "active").await;
    h.bind_ws(f.ws, approver, "approver").await;
    let (_, t) = h.good_session(approver).await;
    let c = cookie(&t);
    let overdue = |id: Uuid| {
        let pool = h.pool().clone();
        async move {
            sqlx::query(
                "UPDATE approvals SET deadline = now() - interval '5 seconds' WHERE id = $1",
            )
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    let status = |id: Uuid| {
        let pool = h.pool().clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT status FROM approvals WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    for decision in ["approve", "deny"] {
        let id = approval(&h, &f, f.ws, f.agent, None).await;
        overdue(id).await;
        let (s, v) = post(
            &h,
            &format!("/v1/approvals/{id}/decision"),
            ("cookie", &c),
            json!({"decision": decision}),
        )
        .await;
        assert_eq!(
            (s, v["error"]["code"].as_str()),
            (409, Some("already_decided")),
            "{decision}: {v}"
        );
        assert_eq!(status(id).await, "expired", "{decision}");
    }
    // Batch: every member overdue -> 409 and all expired; a mixed batch decides the live ones.
    let (b1, b2) = (
        approval(&h, &f, f.ws, f.agent, Some("late")).await,
        approval(&h, &f, f.ws, f.agent, Some("late")).await,
    );
    overdue(b1).await;
    overdue(b2).await;
    let (s, v) = post(
        &h,
        "/v1/approvals/batches/late/decision",
        ("cookie", &c),
        json!({"decision": "approve", "agent_id": f.agent, "ids": [b1, b2]}),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("already_decided")),
        "{v}"
    );
    assert_eq!(
        (status(b1).await.as_str(), status(b2).await.as_str()),
        ("expired", "expired")
    );
    let (m1, m2) = (
        approval(&h, &f, f.ws, f.agent, Some("mixed")).await,
        approval(&h, &f, f.ws, f.agent, Some("mixed")).await,
    );
    overdue(m1).await;
    let (s, v) = post(
        &h,
        "/v1/approvals/batches/mixed/decision",
        ("cookie", &c),
        json!({"decision": "approve", "agent_id": f.agent, "ids": [m1, m2]}),
    )
    .await;
    assert_eq!((s, v["decided"].as_u64()), (200, Some(1)), "{v}");
    assert_eq!(v["not_decided"], json!([m1]), "{v}");
    assert_eq!(
        (status(m1).await.as_str(), status(m2).await.as_str()),
        ("expired", "approved")
    );
}

#[tokio::test]
async fn decide_first_wins_authz_and_notify() {
    let h = Harness::new().await;
    let f = fixture(&h).await;
    let member = h.user("m@x.io", false).await;
    let outsider = h.user("o@x.io", false).await;
    let unbound = h.user("u@x.io", false).await;
    h.member(f.org, member, "member", "active").await;
    h.member(f.org, unbound, "member", "active").await;
    h.bind_ws(f.ws, member, "approver").await;
    let (_, mt) = h.good_session(member).await;
    let (_, ot) = h.good_session(outsider).await;
    let (_, ut) = h.good_session(unbound).await;
    let (_, key) = h.api_key(member, f.org, Some(f.ws), false).await;
    let a1 = approval(&h, &f, f.ws, f.agent, None).await;
    let a2 = approval(&h, &f, f.ws, f.agent, None).await;

    let mut l = Listener::connect(h.pool(), &[Channel::Approval])
        .await
        .unwrap();
    let c = cookie(&mt);
    let uri = format!("/v1/approvals/{a1}/decision");
    let (s, v) = post(&h, &uri, ("cookie", &c), json!({"decision":"approve"})).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["status"], "approved");
    assert_eq!(v["decided_via"], "dashboard");
    assert_eq!(v["decided_by"]["id"], json!(member));
    assert_eq!(v["agent"]["handle"], "bot");
    let got = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let BusEvent::Notification { payload, .. } = l.next().await {
                break payload;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(got["event"], "decided");
    assert_eq!(got["id"], json!(a1));

    let (s, v) = post(&h, &uri, ("cookie", &c), json!({"decision":"deny"})).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("already_decided"))
    );

    // non-member and unbound member: 404
    let oc = cookie(&ot);
    let uri2 = format!("/v1/approvals/{a2}/decision");
    let (s, _) = post(&h, &uri2, ("cookie", &oc), json!({"decision":"deny"})).await;
    assert_eq!(s, 404);
    let uc = cookie(&ut);
    let (s, _) = post(&h, &uri2, ("cookie", &uc), json!({"decision":"deny"})).await;
    assert_eq!(s, 404);
    let (s, _) = post(
        &h,
        "/v1/approvals/00000000-0000-7000-8000-000000000000/decision",
        ("cookie", &c),
        json!({"decision":"deny"}),
    )
    .await;
    assert_eq!(s, 404);

    // bearer key of the member
    let b = bearer(&key);
    let (s, v) = post(&h, &uri2, ("authorization", &b), json!({"decision":"deny"})).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        (v["status"].as_str(), v["decided_via"].as_str()),
        (Some("denied"), Some("api"))
    );
}

#[tokio::test]
async fn batch_decides_only_agents_rows_caller_may_decide() {
    let h = Harness::new().await;
    let f = fixture(&h).await;
    let ws2 = h.workspace(f.org).await;
    let other_agent = agent(&h, f.org, f.ws, "other").await;
    let agent2 = agent(&h, f.org, ws2, "bot").await;
    let member = h.user("m@x.io", false).await;
    h.member(f.org, member, "member", "active").await;
    h.bind_ws(f.ws, member, "approver").await;
    let (_, mt) = h.good_session(member).await;
    let mine1 = approval(&h, &f, f.ws, f.agent, Some("b1")).await;
    let mine2 = approval(&h, &f, f.ws, f.agent, Some("b1")).await;
    let not_mine = approval(&h, &f, ws2, agent2, Some("b1")).await;
    let other = approval(&h, &f, f.ws, other_agent, Some("b1")).await;
    // Same agent id, ws2 unbound: not decidable.
    sqlx::query("UPDATE approvals SET agent_id = $2 WHERE id = $1")
        .bind(not_mine)
        .bind(f.agent)
        .execute(h.pool())
        .await
        .unwrap();

    // A member that arrived after the person looked: not named, so not allowed.
    let late = approval(&h, &f, f.ws, f.agent, Some("b1")).await;
    let c = cookie(&mt);
    // (FIX-331, D-555) An older page names nothing: nothing is allowed, and it is told to
    // reload.
    let (s, v) = post(
        &h,
        "/v1/approvals/batches/b1/decision",
        ("cookie", &c),
        json!({"decision":"approve","agent_id":f.agent}),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (409, Some("batch_ids_required")),
        "{v}"
    );
    assert!(
        v["error"]["message"].as_str().unwrap().contains("Reload"),
        "{v}"
    );
    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM approvals WHERE status = 'pending'")
            .fetch_one(h.pool())
            .await
            .unwrap();
    assert_eq!(pending, 5);
    // Too many at once.
    let many: Vec<Uuid> = (0..=aurora_core::limits::APPROVAL_DECIDE_IDS_MAX)
        .map(|_| Uuid::now_v7())
        .collect();
    let (s, _) = post(
        &h,
        "/v1/approvals/batches/b1/decision",
        ("cookie", &c),
        json!({"decision":"approve","agent_id":f.agent,"ids":many}),
    )
    .await;
    assert_eq!(s, 400);
    // Of the named ids only the waiting members of this batch and agent that the caller may
    // decide are decided; the others (another workspace, another agent, no such approval) change
    // nothing and are reported. A name given twice counts once.
    let unknown = Uuid::now_v7();
    let (s, v) = post(
        &h,
        "/v1/approvals/batches/b1/decision",
        ("cookie", &c),
        json!({"decision":"approve","agent_id":f.agent,
               "ids":[mine1, mine2, mine2, not_mine, other, unknown, unknown]}),
    )
    .await;
    assert_eq!((s, v["decided"].as_u64()), (200, Some(2)), "{v}");
    assert_eq!(v["not_decided"], json!([not_mine, other, unknown]), "{v}");
    let status = |id: Uuid| {
        let p = h.pool().clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT status FROM approvals WHERE id=$1")
                .bind(id)
                .fetch_one(&p)
                .await
                .unwrap()
        }
    };
    assert_eq!(status(mine1).await, "approved");
    assert_eq!(status(mine2).await, "approved");
    assert_eq!(status(not_mine).await, "pending");
    assert_eq!(status(other).await, "pending");
    assert_eq!(status(late).await, "pending");
    // Named again: answered already.
    let (s, v) = post(
        &h,
        "/v1/approvals/batches/b1/decision",
        ("cookie", &c),
        json!({"decision":"approve","agent_id":f.agent,"ids":[mine1]}),
    )
    .await;
    assert_eq!((s, v["decided"].as_u64()), (200, Some(0)));
    assert_eq!(v["not_decided"], json!([mine1]), "{v}");
    // "Block all" without ids denies every waiting member: it lets nothing through.
    let (s, v) = post(
        &h,
        "/v1/approvals/batches/b1/decision",
        ("cookie", &c),
        json!({"decision":"deny","agent_id":f.agent}),
    )
    .await;
    assert_eq!((s, v["decided"].as_u64()), (200, Some(1)));
    assert_eq!(status(late).await, "denied");
    // Repeat: nothing pending left -> 0
    let (s, v) = post(
        &h,
        "/v1/approvals/batches/b1/decision",
        ("cookie", &c),
        json!({"decision":"deny","agent_id":f.agent}),
    )
    .await;
    assert_eq!((s, v["decided"].as_u64()), (200, Some(0)));
    let (s, _) = post(
        &h,
        "/v1/approvals/batches/nope/decision",
        ("cookie", &c),
        json!({"decision":"deny","agent_id":f.agent}),
    )
    .await;
    assert_eq!(s, 404);
    let (s, _) = post(
        &h,
        "/v1/approvals/batches/b1/decision",
        ("cookie", &c),
        json!({"decision":"deny"}),
    )
    .await;
    assert_eq!(s, 400);
}

#[tokio::test]
async fn list_filters_and_pagination() {
    let h = Harness::new().await;
    let f = fixture(&h).await;
    let member = h.user("m@x.io", false).await;
    h.member(f.org, member, "member", "active").await;
    h.bind_ws(f.ws, member, "approver").await;
    let (_, mt) = h.good_session(member).await;
    let c = cookie(&mt);
    let mut ids = vec![];
    for _ in 0..3 {
        ids.push(approval(&h, &f, f.ws, f.agent, None).await);
    }
    sqlx::query("UPDATE approvals SET status='expired' WHERE id=$1")
        .bind(ids[0])
        .execute(h.pool())
        .await
        .unwrap();
    let (s, v) = h
        .get(
            &format!("/v1/workspaces/{}/approvals?status=pending", f.ws),
            &[("cookie", &c)],
        )
        .await;
    assert_eq!(s, 200);
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    let (_, v) = h
        .get(
            &format!("/v1/workspaces/{}/approvals?limit=2", f.ws),
            &[("cookie", &c)],
        )
        .await;
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    let cur = v["next_cursor"].as_str().unwrap().to_owned();
    let (_, v2) = h
        .get(
            &format!("/v1/workspaces/{}/approvals?limit=2&cursor={cur}", f.ws),
            &[("cookie", &c)],
        )
        .await;
    assert_eq!(v2["items"].as_array().unwrap().len(), 1);
    assert!(v2["next_cursor"].is_null());
    let (s, _) = h
        .get(
            &format!("/v1/workspaces/{}/approvals?status=bogus", f.ws),
            &[("cookie", &c)],
        )
        .await;
    assert_eq!(s, 400);
    let (_, ot) = h.good_session(h.user("z@x.io", false).await).await;
    let oc = cookie(&ot);
    let (s, _) = h
        .get(
            &format!("/v1/workspaces/{}/approvals", f.ws),
            &[("cookie", &oc)],
        )
        .await;
    assert_eq!(s, 404);
    // pending (no wait) only for decidable
    let (_, v) = h.get("/v1/approvals/pending", &[("cookie", &c)]).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    let (_, v) = h.get("/v1/approvals/pending", &[("cookie", &oc)]).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 0);
}

/// P5-AGENT-1 (C-700): `agent_id` filters in SQL before pagination, combines with `status`,
/// yields an empty page for foreign/unknown agents and 400 for a malformed id.
#[tokio::test]
async fn list_filters_by_agent_id() {
    let h = Harness::new().await;
    let f = fixture(&h).await;
    let other = agent(&h, f.org, f.ws, "other").await;
    let member = h.user("m@x.io", false).await;
    h.member(f.org, member, "member", "active").await;
    h.bind_ws(f.ws, member, "approver").await;
    let (_, mt) = h.good_session(member).await;
    let c = cookie(&mt);
    let mut mine = vec![];
    for i in 0..3 {
        mine.push(approval(&h, &f, f.ws, f.agent, None).await);
        // interleave the other agent's rows so a post-filter would short-page
        approval(&h, &f, f.ws, other, None).await;
        if i == 0 {
            sqlx::query("UPDATE approvals SET status='denied' WHERE id=$1")
                .bind(mine[0])
                .execute(h.pool())
                .await
                .unwrap();
        }
    }
    let base = format!("/v1/workspaces/{}/approvals", f.ws);
    let ids_of = |v: &Value| -> Vec<String> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let (s, v) = h
        .get(&format!("{base}?agent_id={}", f.agent), &[("cookie", &c)])
        .await;
    assert_eq!(s, 200);
    assert_eq!(ids_of(&v).len(), 3);
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["agent"]["id"] == json!(f.agent))
    );
    // status + agent_id combine
    let (_, v) = h
        .get(
            &format!("{base}?agent_id={}&status=pending", f.agent),
            &[("cookie", &c)],
        )
        .await;
    assert_eq!(ids_of(&v).len(), 2);
    // the cursor walks only the filtered set
    let (_, p1) = h
        .get(
            &format!("{base}?agent_id={}&limit=2", f.agent),
            &[("cookie", &c)],
        )
        .await;
    assert_eq!(ids_of(&p1).len(), 2);
    let cur = p1["next_cursor"].as_str().unwrap().to_owned();
    let (_, p2) = h
        .get(
            &format!("{base}?agent_id={}&limit=2&cursor={cur}", f.agent),
            &[("cookie", &c)],
        )
        .await;
    assert_eq!(ids_of(&p2).len(), 1);
    assert!(p2["next_cursor"].is_null());
    // unknown agent, and an agent of another workspace: empty page
    let org2 = h.org().await;
    let ws2 = h.workspace(org2).await;
    let foreign = agent(&h, org2, ws2, "foreign").await;
    for a in [Uuid::now_v7(), foreign] {
        let (s, v) = h
            .get(&format!("{base}?agent_id={a}"), &[("cookie", &c)])
            .await;
        assert_eq!(s, 200);
        assert!(ids_of(&v).is_empty());
    }
    // malformed
    let (s, _) = h
        .get(&format!("{base}?agent_id=nope"), &[("cookie", &c)])
        .await;
    assert_eq!(s, 400);
    // without the filter: both agents
    let (_, v) = h.get(&base, &[("cookie", &c)]).await;
    assert_eq!(ids_of(&v).len(), 6);
}

#[tokio::test]
async fn long_poll_returns_early_and_times_out_empty() {
    let h = Harness::new().await;
    let f = fixture(&h).await;
    let member = h.user("m@x.io", false).await;
    h.member(f.org, member, "member", "active").await;
    h.bind_ws(f.ws, member, "approver").await;
    let (_, mt) = h.good_session(member).await;
    let c = cookie(&mt);

    let started = std::time::Instant::now();
    let (s, v) = h
        .get("/v1/approvals/pending?wait=1", &[("cookie", &c)])
        .await;
    assert_eq!(s, 200);
    assert!(v["items"].as_array().unwrap().is_empty());
    assert!(started.elapsed() >= Duration::from_millis(900));

    let started = std::time::Instant::now();
    let hd = [("cookie", c.as_str())];
    let poll = h.get("/v1/approvals/pending?wait=20", &hd);
    let creator = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let id = approval(&h, &f, f.ws, f.agent, None).await;
        notify(&h, id, f.ws, "created").await;
        id
    };
    let ((s, v), id) = tokio::join!(poll, creator);
    assert_eq!(s, 200);
    assert_eq!(v["items"][0]["id"], json!(id));
    assert!(started.elapsed() < Duration::from_secs(10));
}

async fn next_text(body: &mut axum::body::Body, secs: u64) -> String {
    let frame = tokio::time::timeout(Duration::from_secs(secs), body.frame())
        .await
        .expect("frame in time")
        .expect("body open")
        .unwrap();
    String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap()
}

#[tokio::test]
async fn sse_emits_created_decided_and_keepalive() {
    let h = Harness::new().await;
    let f = fixture(&h).await;
    let member = h.user("m@x.io", false).await;
    let stranger = h.user("s@x.io", false).await;
    h.member(f.org, member, "member", "active").await;
    h.bind_ws(f.ws, member, "approver").await;
    let (_, mt) = h.good_session(member).await;
    let (_, st) = h.good_session(stranger).await;
    let (_, key) = h.api_key(member, f.org, Some(f.ws), false).await;
    let state = h
        .state
        .clone()
        .with_sse_keepalive(Duration::from_millis(200));
    let app = test_router(state);
    let req = |tok: &str| {
        Request::builder()
            .uri("/v1/approvals/stream")
            .header("cookie", cookie(tok))
            .body(axum::body::Body::empty())
            .unwrap()
    };
    // API keys are refused (session only)
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/approvals/stream")
                .header("authorization", bearer(&key))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);

    let res = app.clone().oneshot(req(&mt)).await.unwrap();
    assert_eq!(res.status(), 200);
    assert!(
        res.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let mut body = res.into_body();
    let res2 = app.clone().oneshot(req(&st)).await.unwrap();
    let mut stranger_body = res2.into_body();

    let id = approval(&h, &f, f.ws, f.agent, None).await;
    notify(&h, id, f.ws, "created").await;
    let mut seen = String::new();
    while !seen.contains("event: approval") {
        seen.push_str(&next_text(&mut body, 5).await);
    }
    assert!(seen.contains("\"event\":\"created\""), "{seen}");
    assert!(!seen.contains("\nid:"), "no SSE ids (C-10)");

    let c = cookie(&mt);
    let (s, _) = post(
        &h,
        &format!("/v1/approvals/{id}/decision"),
        ("cookie", &c),
        json!({"decision":"deny"}),
    )
    .await;
    assert_eq!(s, 200);
    let mut seen = String::new();
    while !seen.contains("\"event\":\"decided\"") {
        seen.push_str(&next_text(&mut body, 5).await);
    }
    assert!(seen.contains("\"status\":\"denied\""), "{seen}");

    // Keepalive comment arrives on an idle stream.
    let mut seen = String::new();
    while !seen.contains(':') {
        seen.push_str(&next_text(&mut body, 5).await);
    }
    // The stranger never sees approval events, only keepalives.
    let mut txt = String::new();
    for _ in 0..3 {
        txt.push_str(&next_text(&mut stranger_body, 5).await);
    }
    assert!(!txt.contains("event: approval"), "{txt}");
}

/// FIX-099 / C-10: a stream whose receiver lagged (the bus replays nothing) says so with a `resync`
/// frame, so the dashboard refetches instead of showing decided approvals as pending.
#[tokio::test]
async fn sse_lagged_receiver_gets_a_resync_frame() {
    let h = Harness::new().await;
    let f = fixture(&h).await;
    let member = h.user("m@x.io", false).await;
    h.member(f.org, member, "member", "active").await;
    h.bind_ws(f.ws, member, "approver").await;
    let (_, mt) = h.good_session(member).await;
    let app = test_router(h.state.clone());
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/approvals/stream")
                .header("cookie", cookie(&mt))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let mut body = res.into_body();
    // The body is not read while the bus broadcasts more than its 256-message capacity: the
    // stream's receiver lags.
    let id = approval(&h, &f, f.ws, f.agent, None).await;
    for _ in 0..300 {
        notify(&h, id, f.ws, "created").await;
    }
    let mut seen = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !seen.contains("event: resync") {
        assert!(
            tokio::time::Instant::now() < deadline,
            "no resync frame in: {seen}"
        );
        seen.push_str(&next_text(&mut body, 5).await);
    }
    assert!(!seen.contains("\nid:"), "no SSE ids (C-10)");
}

/// SEC-32: an approval decision is audited.
#[tokio::test]
async fn sec32_approval_decision_is_audited() {
    let h = Harness::new().await;
    let f = fixture(&h).await;
    let member = h.user("m@x.io", false).await;
    h.member(f.org, member, "member", "active").await;
    h.bind_ws(f.ws, member, "approver").await;
    let (_, mt) = h.good_session(member).await;
    let a1 = approval(&h, &f, f.ws, f.agent, None).await;
    let c = cookie(&mt);
    let (s, v) = post(
        &h,
        &format!("/v1/approvals/{a1}/decision"),
        ("cookie", &c),
        json!({"decision":"approve"}),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let mut n = 0i64;
    for _ in 0..100 {
        n = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action='approval.decide'")
            .fetch_one(h.pool())
            .await
            .unwrap();
        if n > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(n, 1);
}

#[tokio::test]
async fn member_cannot_decide_or_see_approvals_approver_can() {
    // RFE-012 (D-55, SEC-28): `can_use` is not enough; `can_approve` is.
    let h = Harness::new().await;
    let f = fixture(&h).await;
    let member = h.user("m@x.io", false).await;
    let approver = h.user("a@x.io", false).await;
    let owner = h.user("o@x.io", false).await;
    let admin = h.user("ad@x.io", false).await;
    for (u, role) in [(member, "member"), (approver, "member"), (owner, "member")] {
        h.member(f.org, u, role, "active").await;
    }
    h.member(f.org, admin, "admin", "active").await;
    h.bind_ws(f.ws, member, "member").await;
    h.bind_ws(f.ws, approver, "approver").await;
    h.bind_ws(f.ws, owner, "owner").await;
    let ck = |u: Uuid| {
        let h = &h;
        async move { cookie(&h.good_session(u).await.1) }
    };
    let (mc, ac, oc, adc) = (
        ck(member).await,
        ck(approver).await,
        ck(owner).await,
        ck(admin).await,
    );
    let batch1 = approval(&h, &f, f.ws, f.agent, Some("bb")).await;
    let single = approval(&h, &f, f.ws, f.agent, None).await;

    // Member: 403 approver_required on decide, list and batch; feed is empty.
    let (s, v) = post(
        &h,
        &format!("/v1/approvals/{single}/decision"),
        ("cookie", &mc),
        json!({"decision":"approve"}),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (403, Some("approver_required")),
        "{v}"
    );
    let (s, v) = h
        .get(
            &format!("/v1/workspaces/{}/approvals", f.ws),
            &[("cookie", &mc)],
        )
        .await;
    assert_eq!(
        (s.as_u16(), v["error"]["code"].as_str()),
        (403, Some("approver_required"))
    );
    let (s, v) = post(
        &h,
        "/v1/approvals/batches/bb/decision",
        ("cookie", &mc),
        json!({"decision":"approve","agent_id":f.agent}),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (403, Some("approver_required")),
        "{v}"
    );
    let (s, v) = h.get("/v1/approvals/pending", &[("cookie", &mc)]).await;
    assert_eq!(
        (s.as_u16(), v["items"].as_array().map(Vec::len)),
        (200, Some(0))
    );
    let st = |id: Uuid| {
        let p = h.pool().clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT status FROM approvals WHERE id=$1")
                .bind(id)
                .fetch_one(&p)
                .await
                .unwrap()
        }
    };
    assert_eq!(st(single).await, "pending");
    assert_eq!(st(batch1).await, "pending");

    // Approver and owner see the feed and can decide; the org admin without a binding holds no
    // `can_approve` (FIX-234, D-477): empty feed, and the decide route's own-access gate refuses
    // them first (C-1160), before the approver check.
    for c in [&ac, &oc] {
        let (s, v) = h.get("/v1/approvals/pending", &[("cookie", c)]).await;
        assert_eq!(s.as_u16(), 200);
        assert_eq!(v["items"].as_array().unwrap().len(), 2, "{v}");
    }
    let (s, v) = h.get("/v1/approvals/pending", &[("cookie", &adc)]).await;
    assert_eq!(s.as_u16(), 200);
    assert_eq!(v["items"].as_array().unwrap().len(), 0, "{v}");
    let (s, v) = post(
        &h,
        &format!("/v1/approvals/{single}/decision"),
        ("cookie", &adc),
        json!({"decision":"approve"}),
    )
    .await;
    assert_eq!(s, 403, "{v}");
    assert_eq!(v["error"]["code"], "workspace_access_required", "{v}");
    let (s, v) = post(
        &h,
        &format!("/v1/approvals/{single}/decision"),
        ("cookie", &ac),
        json!({"decision":"approve"}),
    )
    .await;
    assert_eq!(s, 200, "{v}");

    // Role change applies on the next request: promote the member.
    sqlx::query(
        "UPDATE workspace_access SET role = 'approver' WHERE workspace_id = $1 AND user_id = $2",
    )
    .bind(f.ws)
    .bind(member)
    .execute(h.pool())
    .await
    .unwrap();
    let (s, v) = post(
        &h,
        "/v1/approvals/batches/bb/decision",
        ("cookie", &mc),
        json!({"decision":"deny","agent_id":f.agent}),
    )
    .await;
    assert_eq!((s, v["decided"].as_u64()), (200, Some(1)), "{v}");
}
