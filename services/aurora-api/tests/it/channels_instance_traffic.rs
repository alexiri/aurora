//! P6-ICH-2 (docs/13 §5.14; C-1218, C-1220, C-1222; SEC-183; 18 §Instance integrations:
//! Traffic, Not served, Linking): two organizations on one instance integration with the fake
//! connector. Events go in through the connector plane; assertions read turns, queued
//! operations and rows.

use super::*;
use aurora_api::domains::channels::cards::{self, fanout};
use aurora_api::domains::connectors::inbox as processor;
use aurora_channels::{ActionKind, Decision};

/// Two organizations served by one instance integration. `a1` is A's agent, `b1` B's; `both` is
/// an owner (in their own right) of both workspaces.
struct T {
    w: W,
    b: B,
    id: Uuid,
    a1: Uuid,
    b1: Uuid,
    both: Uuid,
    both_cookie: String,
}

const WS_A: &str = "Alpha-workspace";
const WS_B: &str = "Beta-workspace";

async fn two_orgs() -> T {
    let w = W::new().await;
    let b = org_b(&w).await;
    for (ws, name) in [(w.ws, WS_A), (b.ws, WS_B)] {
        sqlx::query("UPDATE workspaces SET name = $2 WHERE id = $1")
            .bind(ws)
            .bind(name)
            .execute(w.h.pool())
            .await
            .unwrap();
    }
    for (user, name) in [
        (w.users.owner, "Alice-of-alpha"),
        (w.users.wsowner, "Walt-of-alpha"),
        (b.owner_id, "Boris-of-beta"),
    ] {
        sqlx::query("UPDATE users SET display_name = $2 WHERE id = $1")
            .bind(user)
            .bind(name)
            .execute(w.h.pool())
            .await
            .unwrap();
    }
    w.h.bind_ws(b.ws, b.member_id, "member").await;
    // This platform has pickers and buttons, and people can tag an account without writing.
    sqlx::query(
        "UPDATE connectors SET manifest = jsonb_set(manifest, '{capabilities}',
             manifest->'capabilities'
             || '{\"buttons\": true, \"menus\": true, \"addressed\": [\"assigned\"]}'::jsonb)
          WHERE id = 'fake'",
    )
    .execute(w.h.pool())
    .await
    .unwrap();
    let id = instance(&w, "T1", json!({})).await;
    let a1 = w.agent("a1").await;
    let b1 = w.h.hosted_agent(b.org, b.ws, "b1").await;
    let both = w.h.user("both@x.io", false).await;
    w.h.member(w.org, both, "member", "active").await;
    w.h.member(b.org, both, "member", "active").await;
    w.h.bind_ws(w.ws, both, "owner").await;
    w.h.bind_ws(b.ws, both, "owner").await;
    let both_cookie = cookie(&w.h.good_session(both).await.1);
    T {
        w,
        b,
        id,
        a1,
        b1,
        both,
        both_cookie,
    }
}

impl T {
    /// Attach through the API, as a person who may.
    async fn attach_shared(&self) {
        for (who, agent) in [(&self.w.owner, self.a1), (&self.b.owner, self.b1)] {
            let (s, v) = self.w.attach(who, agent, self.id, "shared").await;
            assert_eq!(s, 201, "{v}");
        }
    }

    async fn send(&self, id: &str, kind: &str, payload: Value) {
        let (s, _, v) = plane(
            &self.w.h,
            &self.w.fake.tok,
            Some(self.w.fake.replica),
            Method::POST,
            "/events",
            Some(
                json!({"events": [{"event_id": id, "integration_id": self.id, "kind": kind,
                "occurred_at": "2026-11-30T00:00:00Z", "payload": payload}]}),
            ),
        )
        .await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["accepted"], json!([id]), "{v}");
        let handlers = processor::handlers();
        for _ in 0..20 {
            if processor::process_batch(&self.w.h.state, &handlers)
                .await
                .unwrap()
                == 0
            {
                break;
            }
        }
    }

    async fn outcome(&self, id: &str) -> Value {
        let (status, out): (String, Option<Value>) =
            sqlx::query_as("SELECT status, outcome FROM channel_inbox WHERE event_id=$1")
                .bind(id)
                .fetch_one(self.w.h.pool())
                .await
                .unwrap();
        assert_eq!(status, "done", "{id}");
        out.unwrap_or(Value::Null)
    }

    async fn result(&self, id: &str) -> String {
        self.outcome(id).await["result"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    async fn dm(&self, id: &str, user: &str, text: &str) -> String {
        self.send(id, "message.posted", dm_event(user, text, "B1"))
            .await;
        self.result(id).await
    }

    async fn mention(&self, id: &str, user: &str, space: &str, text: &str) -> String {
        self.send(id, "message.posted", channel_event(user, space, text))
            .await;
        self.result(id).await
    }

    async fn command(&self, id: &str, user: &str, space: &str, name: &str, args: &str) -> String {
        let kind = if space.starts_with('D') {
            "dm"
        } else {
            "channel"
        };
        self.send(
            id,
            "command.invoked",
            json!({"space": {"ref": space, "kind": kind, "label": "general", "member_count": 3},
                   "user_ref": user, "name": name, "args": args}),
        )
        .await;
        self.result(id).await
    }

    /// The text of every `message.post` queued so far, oldest first.
    async fn posts(&self) -> Vec<Value> {
        self.w
            .ops_of("message.post")
            .await
            .into_iter()
            .map(|o| o.4)
            .collect()
    }

    /// The text of the posts queued after the first `skip`.
    async fn texts_after(&self, skip: usize) -> Vec<String> {
        self.posts()
            .await
            .iter()
            .skip(skip)
            .map(|p| {
                p["content"]["text"]
                    .as_str()
                    .map_or_else(|| p["content"].to_string(), str::to_owned)
            })
            .collect()
    }

    async fn turn_agents(&self) -> Vec<Uuid> {
        sqlx::query_scalar("SELECT agent_id FROM turns WHERE role='turn' ORDER BY created_at, id")
            .fetch_all(self.w.h.pool())
            .await
            .unwrap()
    }

    async fn switch_b(&self, in_use: bool) {
        let (s, v) = switch(&self.w, &self.b.owner, self.b.org, self.id, in_use).await;
        assert_eq!(s, 200, "{v}");
        self.w.h.state.notices.idle().await;
    }

    async fn default_of(&self, user_ref: &str) -> Option<Uuid> {
        sqlx::query_scalar("SELECT agent_id FROM dm_defaults WHERE platform_user_ref = $1")
            .bind(user_ref)
            .fetch_optional(self.w.h.pool())
            .await
            .unwrap()
    }

    /// Finishes the newest turn with `answer`, the way the supervisor would.
    async fn finish(&self, answer: &str) {
        let (turn, cid): (Uuid, Uuid) = sqlx::query_as(
            "SELECT id, conversation_id FROM turns WHERE role='turn' AND status IN ('queued','running')
              ORDER BY created_at DESC LIMIT 1",
        )
        .fetch_one(self.w.h.pool())
        .await
        .unwrap();
        let mut tx = self.w.h.pool().begin().await.unwrap();
        sqlx::query("UPDATE turns SET status='running' WHERE id=$1")
            .bind(turn)
            .execute(&mut *tx)
            .await
            .unwrap();
        aurora_api::domains::conversations::service::append_event(
            &mut tx,
            cid,
            Some(turn),
            "text",
            &json!({"turn_id": turn, "message_id": "m1", "text": answer}),
        )
        .await
        .unwrap();
        aurora_api::domains::hosted::lifecycle::finish(&mut tx, turn, "done", None, None, None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// A pending approval of `agent` in the conversation of its newest turn.
    async fn approval(&self, agent: Uuid, org: Uuid, ws: Uuid) -> (Uuid, Uuid) {
        let pool = self.w.h.pool();
        let conv: Uuid = sqlx::query_scalar(
            "SELECT conversation_id FROM turns WHERE agent_id = $1 ORDER BY created_at DESC LIMIT 1",
        )
        .bind(agent)
        .fetch_one(pool)
        .await
        .unwrap();
        let gw = Uuid::now_v7();
        sqlx::query("INSERT INTO gateway_instances (id, hostname, version, started_at, last_seen_at) VALUES ($1,'h','0',now(),now())")
            .bind(gw).execute(pool).await.unwrap();
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO approvals (id, org_id, workspace_id, agent_id, conversation_id, gateway_instance_id,
                method, host, path, summary, status, deadline)
             VALUES ($1,$2,$3,$4,$5,$6,'POST','api.example.com','/x',
                '{\"title\":\"Send\",\"fields\":[],\"text\":null,\"link\":null,\"group\":null,\"source\":\"template\"}',
                'pending', now() + interval '5 minutes')",
        )
        .bind(id).bind(org).bind(ws).bind(agent).bind(conv).bind(gw)
        .execute(pool).await.unwrap();
        (id, conv)
    }

    async fn approval_status(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM approvals WHERE id = $1")
            .bind(id)
            .fetch_one(self.w.h.pool())
            .await
            .unwrap()
    }

    /// A click of `clicker` on a button that carries `action` on `subject`.
    async fn click(&self, event: &str, subject: Uuid, action: ActionKind, clicker: &str) -> Value {
        let token = cards::minter(&self.w.h.state, self.id)
            .mint(subject, action)
            .unwrap();
        self.send(
            event,
            "action.invoked",
            json!({"token": token, "clicker_ref": clicker}),
        )
        .await;
        self.outcome(event).await
    }
}

fn dm_event(user: &str, text: &str, addressed: &str) -> Value {
    json!({
        "space": {"ref": format!("D-{user}"), "kind": "dm", "label": ""},
        "message_ref": format!("m-{user}-{text}"),
        "author": {"ref": user, "kind": "person", "display_name": "Ann"},
        "text": text, "bot_mentioned": false, "addressed_bot_ref": addressed
    })
}

fn channel_event(user: &str, space: &str, text: &str) -> Value {
    json!({
        "space": {"ref": space, "kind": "channel", "label": "general", "member_count": 3},
        "message_ref": format!("m-{space}-{text}"),
        "author": {"ref": user, "kind": "person", "display_name": "Ann"},
        "text": text, "bot_mentioned": true, "addressed_bot_ref": "B1"
    })
}

/// Exactly one post, which only `person` can read.
fn only_to(posts: &[Value], person: &str) {
    assert_eq!(posts.len(), 1, "{posts:?}");
    let p = &posts[0];
    assert!(
        p["ephemeral_to"] == person || p["target"]["user_ref"] == person,
        "a post everyone can read: {p}"
    );
}

fn names_nothing_of(text: &str, words: &[&str]) {
    // A system line escapes names: an escaped one is still that name.
    let text = text.replace('\\', "");
    for word in words {
        assert!(!text.contains(word), "{word} in {text}");
    }
}

const OF_A: [&str; 4] = [A_NAME, WS_A, "Alice-of-alpha", "Walt-of-alpha"];
const OF_B: [&str; 3] = [B_NAME, WS_B, "Boris-of-beta"];

// ------------------------------------------------------------------ traffic

#[tokio::test]
async fn each_organizations_agents_attach_bind_and_answer() {
    let t = two_orgs().await;
    // The attach options of each organization's agent list the instance integration.
    for (who, agent) in [(&t.w.owner, t.a1), (&t.b.owner, t.b1)] {
        let (s, v) =
            t.w.call(
                who,
                Method::GET,
                &format!("/v1/agents/{agent}/presence-options"),
                None,
            )
            .await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["items"][0]["integration_id"], json!(t.id), "{v}");
        assert_eq!(v["items"][0]["scope"], "instance", "{v}");
    }
    t.attach_shared().await;
    let (s, v) =
        t.w.call(
            &t.b.owner,
            Method::GET,
            &format!("/v1/agents/{}/presences", t.b1),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["items"][0]["served"], true, "{v}");
    // The attach audit row is written by a spawned task after the answer: wait for both
    // organizations' rows before counting B's.
    t.w.h
        .wait_audit_rows("channel_presence.attach", None, 2)
        .await;
    assert_eq!(
        t.w.count(&format!(
            "SELECT count(*) FROM audit_log WHERE action='channel_presence.attach' AND org_id='{}'",
            t.b.org
        ))
        .await,
        1
    );

    // B's agent is bound from the dashboard by B's owner, in a space they are in.
    link(&t.w, t.id, t.b.owner_id, "UBO").await;
    let path = format!("/v1/agents/{}/space-bindings", t.b1);
    let ((s, v), _) = tokio::join!(
        t.w.call(
            &t.b.owner,
            Method::POST,
            &path,
            Some(json!({"integration_id": t.id, "space_ref": "SPB"})),
        ),
        t.w.serve(&t.w.fake, 2, |op| {
            if op["kind"] == "spaces.list" {
                json!({"outcome": "ok", "data": {"spaces": [{"ref": "SPB", "kind": "channel", "label": "beta", "member_count": 3}]}})
            } else {
                json!({"outcome": "ok", "data": {"users": [{"ref": "UBO", "handle": "b", "display_name": "B", "is_bot": false}]}})
            }
        })
    );
    assert_eq!(s, 201, "{v}");
    assert_eq!(
        t.mention("e-chan", "UBO", "SPB", "hello").await,
        "turn_created"
    );

    // And A's agent answers A's owner in a direct message.
    link(&t.w, t.id, t.w.users.owner, "UAO").await;
    assert_eq!(t.dm("e-dm", "UAO", "hi").await, "turn_created");
    assert_eq!(t.turn_agents().await, vec![t.b1, t.a1]);
}

/// C-1222, SEC-183 (3): choices that span organizations name each one's organization; a person
/// of one organization sees only their own agents there, and no organization.
#[tokio::test]
async fn choices_name_the_organization_only_when_they_span_several() {
    let t = two_orgs().await;
    t.attach_shared().await;
    link(&t.w, t.id, t.both, "UBOTH").await;
    link(&t.w, t.id, t.b.member_id, "UBM").await;
    let b2 = t.w.h.hosted_agent(t.b.org, t.b.ws, "b2").await;
    let (s, v) = t.w.attach(&t.b.owner, b2, t.id, "shared").await;
    assert_eq!(s, 201, "{v}");

    // The picker card.
    let before = t.posts().await.len();
    assert_eq!(t.dm("p1", "UBOTH", "hi").await, "picker");
    let card = t.texts_after(before).await.join("\n") + &t.posts().await[before].to_string();
    for (handle, ws, org) in [("a1", WS_A, A_NAME), ("b1", WS_B, B_NAME)] {
        assert!(
            card.contains(&format!("{handle} (@{handle}) · {ws} · {org}")),
            "{card}"
        );
    }
    let before = t.posts().await.len();
    assert_eq!(t.dm("p2", "UBM", "hi").await, "picker");
    let card = t.posts().await[before].to_string();
    assert!(card.contains(&format!("b1 (@b1) · {WS_B}")), "{card}");
    names_nothing_of(&card, &[B_NAME]);
    names_nothing_of(&card, &OF_A);
    // (By the label: a bare short handle also matches the token's characters by chance.)
    names_nothing_of(&card, &["(@a1)"]);

    // `agents`.
    let before = t.posts().await.len();
    assert_eq!(t.command("c1", "UBOTH", "C9", "agents", "").await, "agents");
    let text = t.texts_after(before).await.join("\n");
    assert!(
        text.contains(&format!("(a1 · {WS_A} · {A_NAME})")),
        "{text}"
    );
    assert!(
        text.contains(&format!("(b1 · {WS_B} · {B_NAME})")),
        "{text}"
    );
    let before = t.posts().await.len();
    assert_eq!(t.command("c2", "UBM", "C9", "agents", "").await, "agents");
    let text = t.texts_after(before).await.join("\n");
    assert!(text.contains(&format!("(b1 · {WS_B})")), "{text}");
    names_nothing_of(&text, &[B_NAME, "`a1`"]);
    names_nothing_of(&text, &OF_A);

    // `use` with a handle both organizations have.
    let a_b1 = t.w.agent("b1").await;
    let (s, v) = t.w.attach(&t.w.owner, a_b1, t.id, "shared").await;
    assert_eq!(s, 201, "{v}");
    let before = t.posts().await.len();
    assert_eq!(
        t.command("c3", "UBOTH", "C9", "use", "b1").await,
        "use_ambiguous"
    );
    let text = t.texts_after(before).await.join("\n");
    assert!(text.contains(A_NAME) && text.contains(B_NAME), "{text}");

    // The link page's and the account page's options (C-1222).
    let options = |who: String| {
        let (w, id) = (&t.w, t.id);
        async move {
            w.call(
                &who,
                Method::GET,
                &format!("/v1/me/dm-default-options?integration_id={id}"),
                None,
            )
            .await
        }
    };
    let (s, v) = options(t.both_cookie.clone()).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["org_id"], Value::Null, "{v}");
    let mut got: Vec<(String, String, String)> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["agent_id"].as_str().unwrap().to_owned(),
                i["org_id"].as_str().unwrap().to_owned(),
                i["org_name"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    got.sort();
    let mut want: Vec<(String, String, String)> = [
        (t.a1, t.w.org, A_NAME),
        (a_b1, t.w.org, A_NAME),
        (t.b1, t.b.org, B_NAME),
        (b2, t.b.org, B_NAME),
    ]
    .map(|(a, o, n)| (a.to_string(), o.to_string(), n.to_owned()))
    .to_vec();
    want.sort();
    assert_eq!(got, want);
    let (s, v) = options(t.b.member.clone()).await;
    assert_eq!(s, 200, "{v}");
    names_nothing_of(&v.to_string(), &OF_A);
    names_nothing_of(
        &v.to_string(),
        &[&t.a1.to_string(), &a_b1.to_string(), &t.w.org.to_string()],
    );
    // Someone of no organization the integration serves gets nothing of anyone.
    let (s, v) = options(t.w.outsider.clone()).await;
    assert_eq!(s, 403, "{v}");
    assert_eq!(code(&v), "not_org_member");

    // The PUT takes an own agent of either organization, and only an own one.
    let put = |who: String, agent: Uuid| {
        let (w, id) = (&t.w, t.id);
        async move {
            w.call(
                &who,
                Method::PUT,
                "/v1/me/dm-defaults",
                Some(json!({"integration_id": id, "agent_id": agent})),
            )
            .await
        }
    };
    for agent in [t.a1, t.b1] {
        let (s, v) = put(t.both_cookie.clone(), agent).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(t.default_of("UBOTH").await, Some(agent));
    }
    let (s, v) = put(t.b.member.clone(), t.a1).await;
    assert_eq!(s, 422, "{v}");
    assert_eq!(code(&v), "agent_not_reachable");
}

/// SEC-183 (3): the channel's "not set up" replies, sent only to the person who mentioned or
/// added the bot (FIX-313), name nobody on an instance integration; the direct-message reply
/// names only the owners of the person's own served organizations.
#[tokio::test]
async fn the_not_set_up_replies_name_nobody_of_another_organization() {
    let t = two_orgs().await;
    t.attach_shared().await;
    link(&t.w, t.id, t.b.member_id, "UBM").await;
    let nameless = "This channel isn't set up. An owner of an agent's workspace can set it up with `bind`, or from ";

    let before = t.posts().await.len();
    assert_eq!(t.mention("n1", "UBM", "SPN", "hi").await, "not_set_up");
    only_to(&t.posts().await[before..], "UBM");
    let text = t.texts_after(before).await.join("\n");
    assert!(text.contains(nameless), "{text}");
    names_nothing_of(&text, &OF_A);
    names_nothing_of(&text, &OF_B);

    let before = t.posts().await.len();
    t.send(
        "n2",
        "bot.added",
        json!({"space": {"ref": "SPN2", "kind": "channel", "label": "x", "member_count": 3}, "bot_ref": "B1",
               "actor_ref": "UADD"}),
    )
    .await;
    assert_eq!(t.result("n2").await, "not_set_up");
    only_to(&t.posts().await[before..], "UADD");
    let text = t.texts_after(before).await.join("\n");
    assert!(text.contains(nameless), "{text}");
    names_nothing_of(&text, &OF_A);
    names_nothing_of(&text, &OF_B);

    // A B member with no agent: B's owners only.
    let lone = t.w.h.user("lone@x.io", false).await;
    t.w.h.member(t.b.org, lone, "member", "active").await;
    link(&t.w, t.id, lone, "ULONE").await;
    let before = t.posts().await.len();
    assert_eq!(t.dm("n3", "ULONE", "hi").await, "not_set_up");
    let text = t.texts_after(before).await.join("\n");
    assert!(
        text.contains("You don't have an agent here yet") && text.contains(r"Boris\-of\-beta"),
        "{text}"
    );
    names_nothing_of(&text, &OF_A);
}

/// SEC-183 (3): `bind` by an organization admin binds that admin's organization's agents only,
/// and `binding.choose` offers the adder's own workspaces of served organizations.
#[tokio::test]
async fn an_organization_admin_binds_only_its_own_organizations_agents() {
    let t = two_orgs().await;
    t.attach_shared().await;
    link(&t.w, t.id, t.w.users.owner, "UAO").await;
    assert_eq!(
        t.command("b1", "UAO", "SPA", "bind", "b1").await,
        "bind_not_found"
    );
    let (s, v) =
        t.w.call(
            &t.w.owner,
            Method::POST,
            &format!("/v1/agents/{}/space-bindings", t.b1),
            Some(json!({"integration_id": t.id, "space_ref": "SPA"})),
        )
        .await;
    assert_eq!(s, 404, "{v}");
    assert_eq!(t.w.count("SELECT count(*) FROM space_bindings").await, 0);
    assert_eq!(t.command("b2", "UAO", "SPA", "bind", "a1").await, "bound");

    // `binding.choose`: only the agents of workspaces the adder owns.
    let before = t.posts().await.len();
    t.send(
        "b3",
        "bot.added",
        json!({"space": {"ref": "SPC", "kind": "channel", "label": "x", "member_count": 3}, "bot_ref": "B1",
               "actor_ref": "UAO"}),
    )
    .await;
    assert_eq!(t.result("b3").await, "binding_requested");
    let card = t.posts().await[before].to_string();
    assert!(card.contains("a1 (@a1)"), "{card}");
    names_nothing_of(&card, &["(@b1)"]);
    names_nothing_of(&card, &OF_B);
}

/// SEC-183 (2): a card click needs the access law on the subject's workspace, and the
/// integration to serve the subject's organization.
#[tokio::test]
async fn a_card_click_needs_the_access_law_and_a_served_organization() {
    let t = two_orgs().await;
    t.attach_shared().await;
    link(&t.w, t.id, t.b.owner_id, "UBO").await;
    link(&t.w, t.id, t.w.users.owner, "UAO").await;
    assert_eq!(t.dm("k0", "UBO", "go").await, "turn_created");
    let (approval, _) = t.approval(t.b1, t.b.org, t.b.ws).await;
    let approve = || ActionKind::ApprovalDecide {
        decision: Decision::Approve,
    };
    let out = t.click("k1", approval, approve(), "UAO").await;
    assert_eq!(out["result"], "refused", "{out}");
    assert_eq!(t.approval_status(approval).await, "pending");

    // The organization switched the platform off: even its own approver cannot click.
    t.switch_b(false).await;
    let out = t.click("k2", approval, approve(), "UBO").await;
    assert_eq!(out["result"], "refused", "{out}");
    assert_eq!(t.approval_status(approval).await, "pending");
    // A typed code is refused the same way.
    let code_text = cards::approval_code(approval);
    assert_eq!(
        t.command("k3", "UBO", "D-UBO", "approve", &code_text).await,
        "approval_not_found"
    );

    t.switch_b(true).await;
    let out = t.click("k4", approval, approve(), "UBO").await;
    assert_eq!(out["result"], "done", "{out}");
    assert_eq!(t.approval_status(approval).await, "approved");
}

/// SEC-183 (1), (3): one organization's owner reads nothing of the other's presences, bindings
/// or usage on the shared integration.
#[tokio::test]
async fn an_organizations_owner_reads_nothing_of_another_organization() {
    let t = two_orgs().await;
    t.attach_shared().await;
    binding(&t.w, t.a1, t.id, "SPA").await;
    dm_default(&t.w, t.a1, t.id, "UAO").await;
    for path in [
        format!("/v1/agents/{}/presences", t.a1),
        format!("/v1/agents/{}/space-bindings", t.a1),
        format!("/v1/agents/{}/presence-options", t.a1),
    ] {
        let (s, v) = t.w.call(&t.b.owner, Method::GET, &path, None).await;
        assert_eq!(s, 404, "{path}: {v}");
    }
    let (s, v) =
        t.w.call(
            &t.b.owner,
            Method::GET,
            &format!("/v1/orgs/{}/channel-integrations", t.b.org),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v["items"][0]["usage_here"],
        json!({"presences": 1, "bindings": 0, "dm_defaults": 0}),
        "{v}"
    );
    names_nothing_of(&v.to_string(), &OF_A);
    names_nothing_of(&v.to_string(), &[&t.a1.to_string(), &t.w.org.to_string()]);
}

// ------------------------------------------------------------------ not served

const CANT: &str = "b1 can't answer here any more.";

/// SEC-183 (5): the config the connector holds may be stale, so inbound re-checks `served()`.
#[tokio::test]
async fn an_unserved_agent_gets_no_turn_and_one_line_per_interval() {
    let t = two_orgs().await;
    t.attach_shared().await;
    let b2 = t.w.h.hosted_agent(t.b.org, t.b.ws, "b2").await;
    presence(&t.w, b2, t.b.org, t.id, "dedicated").await;
    link(&t.w, t.id, t.both, "UBOTH").await;
    dm_default(&t.w, t.b1, t.id, "UBOTH").await;
    t.switch_b(false).await;

    // The DM default: the line once, no turn, no fall-through to the person's other agents.
    let before = t.posts().await.len();
    assert_eq!(t.dm("u1", "UBOTH", "one").await, "not_served");
    assert_eq!(t.dm("u2", "UBOTH", "two").await, "ignored");
    assert_eq!(t.outcome("u2").await["reason"], "not_served");
    assert_eq!(t.texts_after(before).await, vec![CANT.to_owned()]);
    let line = t.posts().await.pop().unwrap();
    assert_eq!(line["content"]["notice"], true, "{line}");
    assert_eq!(t.default_of("UBOTH").await, Some(t.b1), "never deleted");
    // `use` offers served agents only.
    assert_eq!(
        t.command("u3", "UBOTH", "C9", "use", "b1").await,
        "use_not_found"
    );

    // A dedicated bot the connector still runs.
    let before = t.posts().await.len();
    let (s, _, v) = plane(
        &t.w.h,
        &t.w.fake.tok,
        Some(t.w.fake.replica),
        Method::GET,
        "/config",
        None,
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let bot: String =
        sqlx::query_scalar("SELECT platform_user_ref FROM channel_presences WHERE agent_id = $1")
            .bind(b2)
            .fetch_one(t.w.h.pool())
            .await
            .unwrap();
    // (Its own direct conversation, as on a platform.)
    let mut to_bot = dm_event("UBOTH", "three", &bot);
    to_bot["space"]["ref"] = json!("D-UBOTH-b2");
    t.send("u4", "message.posted", to_bot).await;
    assert_eq!(t.result("u4").await, "not_served");
    assert_eq!(
        t.texts_after(before).await,
        vec!["b2 can't answer here any more.".to_owned()]
    );
    assert!(t.turn_agents().await.is_empty());

    // An existing thread of an unserved agent.
    t.switch_b(true).await;
    let mut threaded = dm_event("UBOTH", "four", "B1");
    threaded["thread_ref"] = json!("TH1");
    t.send("u5", "message.posted", threaded.clone()).await;
    assert_eq!(t.result("u5").await, "turn_created");
    t.switch_b(false).await;
    sqlx::query("DELETE FROM dm_defaults")
        .execute(t.w.h.pool())
        .await
        .unwrap();
    threaded["message_ref"] = json!("m-five");
    t.send("u6", "message.posted", threaded.clone()).await;
    assert_eq!(t.result("u6").await, "not_served");
    assert_eq!(t.turn_agents().await.len(), 1);

    // Served again: everything resumes.
    t.switch_b(true).await;
    threaded["message_ref"] = json!("m-six");
    t.send("u7", "message.posted", threaded).await;
    assert_eq!(t.result("u7").await, "turn_created");
}

#[tokio::test]
async fn an_unserved_binding_routes_nothing_blocks_nobody_and_is_replaced() {
    let t = two_orgs().await;
    t.attach_shared().await;
    link(&t.w, t.id, t.w.users.owner, "UAO").await;
    binding(&t.w, t.b1, t.id, "SP1").await;
    binding(&t.w, t.b1, t.id, "SP2").await;
    t.switch_b(false).await;
    assert_eq!(t.mention("r1", "UAO", "SP1", "hi").await, "not_set_up");
    assert!(t.turn_agents().await.is_empty());

    // Bound from the dashboard.
    let path = format!("/v1/agents/{}/space-bindings", t.a1);
    // What is queued already goes first: the next claims are the binding's own checks.
    t.w.claim_now(&t.w.fake).await;
    let ((s, v), _) = tokio::join!(
        t.w.call(
            &t.w.owner,
            Method::POST,
            &path,
            Some(json!({"integration_id": t.id, "space_ref": "SP1"})),
        ),
        t.w.serve(&t.w.fake, 2, |op| {
            if op["kind"] == "spaces.list" {
                json!({"outcome": "ok", "data": {"spaces": [{"ref": "SP1", "kind": "channel", "label": "one", "member_count": 3}]}})
            } else {
                json!({"outcome": "ok", "data": {"users": [{"ref": "UAO", "handle": "a", "display_name": "A", "is_bot": false}]}})
            }
        })
    );
    assert_eq!(s, 201, "{v}");
    // And from the chat.
    assert_eq!(t.command("r2", "UAO", "SP2", "bind", "a1").await, "bound");
    assert_eq!(t.mention("r3", "UAO", "SP2", "now").await, "turn_created");

    // Each removal is in the removed agent's organization's log, naming nobody of A.
    let rows: Vec<(Uuid, Value, Option<Uuid>)> = sqlx::query_as(
        "SELECT org_id, metadata, actor_id::uuid FROM audit_log
          WHERE action = 'space_binding.delete' ORDER BY created_at, id",
    )
    .fetch_all(t.w.h.pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    for (org, meta, actor) in rows {
        assert_eq!(org, t.b.org);
        assert_eq!(meta["reason"], "replaced_not_served", "{meta}");
        assert_eq!(meta["agent_id"], json!(t.b1), "{meta}");
        assert_eq!(actor, None);
        names_nothing_of(
            &meta.to_string(),
            &[&t.a1.to_string(), &t.w.users.owner.to_string()],
        );
    }
    // Served again, the replaced bindings stay gone.
    t.switch_b(true).await;
    assert_eq!(
        t.w.count(&format!(
            "SELECT count(*) FROM space_bindings WHERE active AND agent_id = '{}'",
            t.b1
        ))
        .await,
        0
    );
}

#[tokio::test]
async fn an_unserved_agent_is_left_out_of_its_home_and_tools_and_its_views_say_so() {
    let t = two_orgs().await;
    t.attach_shared().await;
    let home = |agent: Uuid| {
        let pool = t.w.h.pool().clone();
        async move {
            let mut conn = pool.acquire().await.unwrap();
            aurora_db::repo::hosted::home_presences(&mut conn, agent)
                .await
                .unwrap()
                .len()
        }
    };
    let tools = |agent: Uuid| {
        let pool = t.w.h.pool().clone();
        async move {
            aurora_api::domains::channels::messaging::active_presences(&pool, agent)
                .await
                .unwrap()
                .len()
        }
    };
    assert_eq!((home(t.b1).await, tools(t.b1).await), (1, 1));
    t.switch_b(false).await;
    assert_eq!((home(t.b1).await, tools(t.b1).await), (0, 0));
    assert_eq!((home(t.a1).await, tools(t.a1).await), (1, 1));
    let (s, v) =
        t.w.call(
            &t.b.owner,
            Method::GET,
            &format!("/v1/agents/{}/presences", t.b1),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["items"][0]["served"], false, "{v}");
    assert_eq!(
        v["items"][0]["status"], "active",
        "the row keeps its status"
    );
    t.switch_b(true).await;
    assert_eq!((home(t.b1).await, tools(t.b1).await), (1, 1));
}

#[tokio::test]
async fn attach_bindings_and_dm_default_of_an_unserved_organization_are_422() {
    let t = two_orgs().await;
    t.attach_shared().await;
    link(&t.w, t.id, t.both, "UBOTH").await;
    let b3 = t.w.h.hosted_agent(t.b.org, t.b.ws, "b3").await;
    t.switch_b(false).await;
    for mode in ["shared", "dedicated"] {
        let (s, v) = t.w.attach(&t.b.owner, b3, t.id, mode).await;
        assert_eq!(s, 422, "{v}");
        assert_eq!(code(&v), "integration_not_served");
    }
    for (method, path, body) in [
        (
            Method::PUT,
            "/v1/me/dm-defaults".to_owned(),
            json!({"integration_id": t.id, "agent_id": t.b1}),
        ),
        (
            Method::POST,
            format!("/v1/agents/{}/space-bindings", t.b1),
            json!({"integration_id": t.id, "space_ref": "SP1"}),
        ),
    ] {
        let (s, v) =
            t.w.call(&t.both_cookie, method.clone(), &path, Some(body))
                .await;
        assert_eq!(s, 422, "{method} {path}: {v}");
        assert_eq!(code(&v), "integration_not_served", "{method} {path}");
    }
    let (s, v) =
        t.w.call(
            &t.b.owner,
            Method::GET,
            &format!("/v1/agents/{b3}/presence-options"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["items"], json!([]));
    let presence: Uuid = sqlx::query_scalar("SELECT id FROM channel_presences WHERE agent_id = $1")
        .bind(t.b1)
        .fetch_one(t.w.h.pool())
        .await
        .unwrap();
    let (s, v) =
        t.w.call(
            &t.b.owner,
            Method::POST,
            &format!("/v1/presences/{presence}/reattach"),
            Some(json!({})),
        )
        .await;
    assert_eq!(s, 422, "{v}");
    assert_eq!(code(&v), "integration_not_served");
}

/// Nothing queued for an unserved organization's agent reaches the platform: the operations are
/// settled `dropped` with the reason, never left pending and never retried; the approval stays
/// decidable in the dashboard. The other organization's go out.
#[tokio::test]
async fn queued_posts_of_an_unserved_agent_are_dropped() {
    let t = two_orgs().await;
    t.attach_shared().await;
    link(&t.w, t.id, t.b.owner_id, "UBO").await;
    link(&t.w, t.id, t.w.users.owner, "UAO").await;
    assert_eq!(t.dm("q-a", "UAO", "alpha").await, "turn_created");
    t.finish("answer-of-alpha").await;
    assert_eq!(t.dm("q-b", "UBO", "beta").await, "turn_created");
    // Queued before the switch: an answer.
    t.finish("answer-queued-before").await;
    assert_eq!(t.dm("q-b2", "UBO", "beta again").await, "turn_created");
    t.switch_b(false).await;
    // Queued after it: another answer, and an approval card.
    t.finish("answer-queued-after").await;
    let (approval, _) = t.approval(t.b1, t.b.org, t.b.ws).await;
    fanout::run_once(&t.w.h.state).await.unwrap();

    let claimed = t.w.claim_now(&t.w.fake).await;
    let sent = serde_json::to_string(&claimed).unwrap();
    assert!(sent.contains("answer-of-alpha"), "{sent}");
    names_nothing_of(
        &sent,
        &[
            "answer-queued-before",
            "answer-queued-after",
            "Approval needed",
        ],
    );
    let dropped: Vec<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT status, error_code, payload::text FROM channel_ops
          WHERE kind = 'message.post' AND payload::text LIKE '%answer-queued-%'",
    )
    .fetch_all(t.w.h.pool())
    .await
    .unwrap();
    assert!(!dropped.is_empty());
    for (status, error, payload) in dropped {
        assert_eq!(
            (status.as_str(), error.as_deref()),
            ("dropped", Some("integration_not_served")),
            "{payload}"
        );
    }
    assert_eq!(t.approval_status(approval).await, "pending");
    let (s, v) =
        t.w.call(
            &t.b.owner,
            Method::POST,
            &format!("/v1/approvals/{approval}/decision"),
            Some(json!({"decision": "approve"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");

    // Served again: the dropped ones are not revived, new ones go out.
    t.switch_b(true).await;
    assert_eq!(t.dm("q-b3", "UBO", "back").await, "turn_created");
    t.finish("answer-after-resume").await;
    let sent = serde_json::to_string(&t.w.claim_now(&t.w.fake).await).unwrap();
    assert!(sent.contains("answer-after-resume"), "{sent}");
    names_nothing_of(&sent, &["answer-queued-before", "answer-queued-after"]);
    names_nothing_of(&sent, &["speaks_for"]);
}

/// (13 §5.14) The owners of the affected agents' workspaces are told, with the platform and that
/// workspace's agents only, by both ways an organization stops being served.
#[tokio::test]
async fn the_owners_of_affected_workspaces_are_told_when_an_organization_stops_being_served() {
    let t = two_orgs().await;
    t.attach_shared().await;
    let label: String =
        sqlx::query_scalar("SELECT tenant_label FROM channel_integrations WHERE id = $1")
            .bind(t.id)
            .fetch_one(t.w.h.pool())
            .await
            .unwrap();
    let check = |expect: Vec<&'static str>| {
        let (w, label) = (&t.w, label.clone());
        async move {
            w.h.state.notices.idle().await;
            let mails = w.h.mail.sent();
            let mine: Vec<_> = mails
                .iter()
                .filter(|m| m.subject.contains("can't be reached"))
                .collect();
            let mut to: Vec<&str> = mine.iter().map(|m| m.to.as_str()).collect();
            to.sort_unstable();
            assert_eq!(to, expect, "{mails:?}");
            for m in mine {
                let text = format!("{}\n{}", m.subject, m.body);
                assert!(text.contains(&label) && text.contains("b1"), "{text}");
                names_nothing_of(&text, &OF_A);
                // The words, without the link (whose slugs are random).
                let words = text.split("http").next().unwrap_or_default();
                names_nothing_of(words, &["a1"]);
            }
            w.h.mail.clear();
        }
    };
    t.w.h.state.notices.idle().await;
    t.w.h.mail.clear();
    t.switch_b(false).await;
    check(vec!["both@x.io", "bowner@x.io"]).await;
    // Switching it off again changes nothing and tells nobody.
    t.switch_b(false).await;
    check(Vec::new()).await;
    t.switch_b(true).await;
    check(Vec::new()).await;

    let (s, v) = serve_org_ids(&t.w, t.id, "selected", &[t.w.org]).await;
    assert_eq!(s, 200, "{v}");
    check(vec!["both@x.io", "bowner@x.io"]).await;
    // An organization that had switched it off was already not served.
    let (s, v) = serve_org_ids(&t.w, t.id, "all", &[]).await;
    assert_eq!(s, 200, "{v}");
    t.switch_b(false).await;
    t.w.h.state.notices.idle().await;
    t.w.h.mail.clear();
    let (s, v) = serve_org_ids(&t.w, t.id, "selected", &[t.w.org]).await;
    assert_eq!(s, 200, "{v}");
    check(Vec::new()).await;
}

// ------------------------------------------------------------------ linking

async fn link_token(t: &T, user_ref: &str) -> String {
    let before = t.posts().await.len();
    let id = format!("lt-{user_ref}-{before}");
    assert_eq!(t.dm(&id, user_ref, &id).await, "link_prompt");
    let text = t.texts_after(before).await.join(" ");
    let at = text.find("token=").expect("a sign-in link") + "token=".len();
    text[at..].split_whitespace().next().unwrap().to_owned()
}

#[tokio::test]
async fn the_sign_in_link_needs_a_member_of_a_served_organization() {
    let t = two_orgs().await;
    t.attach_shared().await;
    let token = link_token(&t, "UNEW").await;
    let preview = |who: String| {
        let (w, token) = (&t.w, token.clone());
        async move {
            w.call(
                &who,
                Method::GET,
                &format!("/v1/channel-links/preview?token={token}"),
                None,
            )
            .await
        }
    };
    let confirm = |who: String| {
        let (w, token) = (&t.w, token.clone());
        async move {
            w.call(
                &who,
                Method::POST,
                "/v1/channel-links/confirm",
                Some(json!({"token": token, "platform_user_ref": "UNEW"})),
            )
            .await
        }
    };
    // A member of neither, and a member of an organization that is not served.
    t.switch_b(false).await;
    for who in [t.w.outsider.clone(), t.b.member.clone()] {
        for (s, v) in [preview(who.clone()).await, confirm(who.clone()).await] {
            assert_eq!(s, 403, "{v}");
            assert_eq!(code(&v), "not_org_member", "{v}");
        }
    }
    t.switch_b(true).await;
    let (s, v) = preview(t.b.member.clone()).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = confirm(t.b.member.clone()).await;
    assert_eq!(s, 200, "{v}");
    let link_id: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    // The link belongs to no organization: the instance log.
    assert_eq!(
        audits(&t.w, "user_link.create", link_id).await,
        vec![(None, "user".to_owned(), true)]
    );
}

async fn set_autolink(t: &T, config: Value) {
    sqlx::query("UPDATE channel_integrations SET config = config || $2 WHERE id = $1")
        .bind(t.id)
        .bind(config)
        .execute(t.w.h.pool())
        .await
        .unwrap();
}

async fn linked_user(t: &T, user_ref: &str) -> Option<Uuid> {
    sqlx::query_scalar("SELECT user_id FROM user_links WHERE platform_user_ref = $1")
        .bind(user_ref)
        .fetch_optional(t.w.h.pool())
        .await
        .unwrap()
}

/// SEC-183 (4): both auto-links count candidates over served organizations only.
#[tokio::test]
async fn auto_links_count_members_of_served_organizations_only() {
    let t = two_orgs().await;
    t.attach_shared().await;
    set_autolink(&t, json!({"verified_email_autolink": true})).await;
    let by_email = |user_ref: &str, email: &str| {
        let mut p = dm_event(user_ref, user_ref, "B1");
        p["author"]["email"] = json!(email);
        p["author"]["email_verified"] = json!(true);
        p
    };
    sqlx::query("UPDATE users SET email_verified_at = now()")
        .execute(t.w.h.pool())
        .await
        .unwrap();
    t.switch_b(false).await;
    t.send("m1", "message.posted", by_email("UE1", "bmember@x.io"))
        .await;
    assert_eq!(linked_user(&t, "UE1").await, None, "B is not served");
    t.switch_b(true).await;
    t.send("m2", "message.posted", by_email("UE2", "bmember@x.io"))
        .await;
    assert_eq!(linked_user(&t, "UE2").await, Some(t.b.member_id));

    set_autolink(
        &t,
        json!({"verified_email_autolink": false, "sso_username_autolink": true,
               "identity_provider": "dev"}),
    )
    .await;
    for (user, name) in [
        (t.b.owner_id, "boris"),
        (t.w.users.owner, "twin"),
        (t.b.member_id, "twin"),
    ] {
        sqlx::query("INSERT INTO user_identities (id, user_id, provider_id, subject, email_at_link, username) VALUES ($1,$2,'dev',$3,'x@x.io',$4)")
            .bind(Uuid::now_v7()).bind(user).bind(Uuid::now_v7().to_string()).bind(name)
            .execute(t.w.h.pool()).await.unwrap();
    }
    let by_name = |user_ref: &str, name: &str| {
        let mut p = dm_event(user_ref, user_ref, "B1");
        p["author"]["handle"] = json!(format!("@{name}"));
        p
    };
    // The only match belongs to an organization that is not served.
    t.switch_b(false).await;
    t.send("m3", "message.posted", by_name("US1", "boris"))
        .await;
    assert_eq!(linked_user(&t, "US1").await, None);
    // With B not served, A's member is the only "twin".
    t.send("m4", "message.posted", by_name("US2", "twin")).await;
    assert_eq!(linked_user(&t, "US2").await, Some(t.w.users.owner));
    sqlx::query("DELETE FROM user_links WHERE platform_user_ref = 'US2'")
        .execute(t.w.h.pool())
        .await
        .unwrap();
    t.switch_b(true).await;
    t.send("m5", "message.posted", by_name("US3", "boris"))
        .await;
    assert_eq!(linked_user(&t, "US3").await, Some(t.b.owner_id));
    // Exactly one over every served organization's members: two twins link nobody.
    t.send("m6", "message.posted", by_name("US4", "twin")).await;
    assert_eq!(linked_user(&t, "US4").await, None);
    let link_id: Uuid =
        sqlx::query_scalar("SELECT id FROM user_links WHERE platform_user_ref = 'US3'")
            .fetch_one(t.w.h.pool())
            .await
            .unwrap();
    assert_eq!(
        audits(&t.w, "user_link.create", link_id).await,
        vec![(None, "system".to_owned(), true)]
    );
    // The instance admin's settings say whether anyone there has such a username.
    let (s, v) =
        t.w.call(
            &t.w.root,
            Method::GET,
            &format!("/v1/channel-integrations/{}", t.id),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["sso_username_seen"], true, "{v}");
}

// ------------------------------------------------------------------ user tokens

/// D-533(m): one token serves the person in every organization, sealed under the nil one.
#[tokio::test]
async fn a_persons_token_on_an_instance_integration_serves_every_organization() {
    let t = two_orgs().await;
    sqlx::query(
        "UPDATE connectors SET manifest = jsonb_set(manifest, '{capabilities,user_tokens}', 'true')
          WHERE id = 'fake'",
    )
    .execute(t.w.h.pool())
    .await
    .unwrap();
    t.attach_shared().await;
    link(&t.w, t.id, t.both, "UBOTH").await;
    let ((s, v), ops) = tokio::join!(
        t.w.call(
            &t.both_cookie,
            Method::POST,
            "/v1/me/user-tokens",
            Some(json!({"integration_id": t.id, "token": "my-chat-token"})),
        ),
        t.w.serve(&t.w.fake, 1, |_| json!({"outcome": "ok", "data": {
            "platform_user_ref": "UBOTH", "handle": "both"}}))
    );
    assert_eq!(s, 201, "{v}");
    assert_eq!(ops[0]["kind"], "user_token.verify");
    let token: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    let org: String = sqlx::query_scalar(
        "SELECT payload->>'user_org_id' FROM channel_ops WHERE kind = 'user_token.verify'",
    )
    .fetch_one(t.w.h.pool())
    .await
    .unwrap();
    assert_eq!(org, Uuid::nil().to_string());
    let sealed = token_ref(&t.w, token).await;
    assert!(opens(&t.w, &user_token_ctx(token, Uuid::nil()), &sealed).await);

    for agent in [t.a1, t.b1] {
        let (s, v) =
            t.w.call(
                &t.both_cookie,
                Method::PUT,
                &format!("/v1/me/user-tokens/{token}/agents/{agent}"),
                None,
            )
            .await;
        assert_eq!(s, 204, "{v}");
    }
    // A row that names an agent is in the agent's organization's log.
    t.w.h
        .wait_audit_rows("user_token.grant", Some(token), 2)
        .await;
    let mut orgs: Vec<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM audit_log WHERE action = 'user_token.grant'")
            .fetch_all(t.w.h.pool())
            .await
            .unwrap();
    orgs.sort();
    let mut want = vec![t.w.org, t.b.org];
    want.sort();
    assert_eq!(orgs, want);

    // Standing follows `served()` for the agent's organization.
    let standing = |agent: Uuid| {
        let pool = t.w.h.pool().clone();
        async move {
            let mut conn = pool.acquire().await.unwrap();
            let row = aurora_db::repo::user_tokens::get(&mut *conn, token)
                .await
                .unwrap()
                .unwrap();
            aurora_api::domains::user_tokens::send::standing(&mut conn, &row, agent)
                .await
                .unwrap()
        }
    };
    assert!(standing(t.a1).await && standing(t.b1).await);
    t.switch_b(false).await;
    assert!(standing(t.a1).await && !standing(t.b1).await);
    let b3 = t.w.h.hosted_agent(t.b.org, t.b.ws, "b3").await;
    let (s, v) =
        t.w.call(
            &t.both_cookie,
            Method::PUT,
            &format!("/v1/me/user-tokens/{token}/agents/{b3}"),
            None,
        )
        .await;
    assert_eq!(s, 422, "{v}");
    assert_eq!(code(&v), "integration_not_served");
    t.switch_b(true).await;

    // Deleting B ends its agents' grants; the token itself stays.
    let slug: String = sqlx::query_scalar("SELECT slug FROM organizations WHERE id=$1")
        .bind(t.b.org)
        .fetch_one(t.w.h.pool())
        .await
        .unwrap();
    let (s, v) =
        t.w.call(
            &t.b.owner,
            Method::DELETE,
            &format!("/v1/orgs/{}", t.b.org),
            Some(json!({"confirm": slug})),
        )
        .await;
    assert_eq!(s, 204, "{v}");
    assert_eq!(
        t.w.count("SELECT count(*) FROM user_tokens WHERE status = 'active'")
            .await,
        1
    );
    assert_eq!(
        t.w.count(&format!(
            "SELECT count(*) FROM audit_log WHERE action = 'user_token.ungrant' AND org_id = '{}'",
            t.b.org
        ))
        .await,
        1
    );
}

// ------------------------------------------------------------------ reports

#[tokio::test]
async fn reports_count_the_instance_integrations_that_serve() {
    let t = two_orgs().await;
    t.attach_shared().await;
    let platforms = |who: String| {
        let w = &t.w;
        async move {
            let (s, v) = w
                .call(&who, Method::GET, "/v1/me/chat-platforms", None)
                .await;
            assert_eq!(s, 200, "{v}");
            v["platforms"].as_array().unwrap().len()
        }
    };
    let has = |org: Uuid| {
        let pool = t.w.h.pool().clone();
        async move {
            aurora_db::repo::app_setup_requests::has_chat_platform(&pool, org, Some("fake"))
                .await
                .unwrap()
        }
    };
    // Once, although the person is in both organizations.
    assert_eq!(platforms(t.both_cookie.clone()).await, 1);
    assert_eq!(platforms(t.b.member.clone()).await, 1);
    assert_eq!(platforms(t.w.outsider.clone()).await, 0, "no organization");
    assert!(has(t.b.org).await);
    t.switch_b(false).await;
    assert_eq!(platforms(t.b.member.clone()).await, 0);
    assert!(!has(t.b.org).await);
    assert!(has(t.w.org).await);
    t.switch_b(true).await;

    // A binding by someone with no access of their own to the agent's workspace is a tie of the
    // agent's organization.
    let adm: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'adm@x.io'")
        .fetch_one(t.w.h.pool())
        .await
        .unwrap();
    binding(&t.w, t.a1, t.id, "TIE").await;
    sqlx::query("UPDATE space_bindings SET bound_by_user_id = $1")
        .bind(adm)
        .execute(t.w.h.pool())
        .await
        .unwrap();
    let ties = |org: Uuid| {
        let state = t.w.h.state.clone();
        async move {
            let report = aurora_api::access_report::run(&state).await.unwrap();
            report
                .orgs
                .into_iter()
                .filter(|o| o.org_id == org)
                .flat_map(|o| o.channel_ties)
                .map(|tie| tie.label)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(ties(t.w.org).await, vec!["TIE".to_owned()]);
    assert_eq!(ties(t.b.org).await, Vec::<String>::new());
    let marked = |org: Uuid| {
        let state = t.w.h.state.clone();
        async move {
            let report = aurora_api::access_report::run(&state).await.unwrap();
            report
                .orgs
                .into_iter()
                .filter(|o| o.org_id == org)
                .flat_map(|o| o.channel_ties)
                .map(|tie| serde_json::to_value(tie).unwrap().get("served").cloned())
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(marked(t.w.org).await, vec![None], "served: not marked");
    // Switched off: the tie is still there (it comes back with the switch), marked.
    let (s, v) = switch(&t.w, &t.w.owner, t.w.org, t.id, false).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(ties(t.w.org).await, vec!["TIE".to_owned()]);
    assert_eq!(marked(t.w.org).await, vec![Some(json!(false))]);
    let report = aurora_api::access_report::run(&t.w.h.state).await.unwrap();
    let text = aurora_api::access_report::text(&report);
    assert!(
        text.contains("TIE") && text.contains("switched off"),
        "{text}"
    );
    // No longer offered: not the organization's at all.
    let (s, v) = serve_org_ids(&t.w, t.id, "selected", &[t.b.org]).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(ties(t.w.org).await, Vec::<String>::new());
}

// ------------------------------------------------- the P6-ICH-2 review's findings

/// B's agent with an answer and an approval card queued on the shared connection.
async fn queued_for_b1(t: &T) {
    t.attach_shared().await;
    link(&t.w, t.id, t.b.owner_id, "UBO").await;
    t.w.claim_now(&t.w.fake).await;
    assert_eq!(t.dm("r1-a", "UBO", "go").await, "turn_created");
    t.finish("answer-of-a-gone-agent").await;
    t.approval(t.b1, t.b.org, t.b.ws).await;
    fanout::run_once(&t.w.h.state).await.unwrap();
    let queued = queued_speaking(t, t.b1).await;
    assert!(
        queued.iter().filter(|q| q.1 == "pending").count() >= 2,
        "an answer and a card are queued: {queued:?}"
    );
}

/// `(kind, status, error_code)` of the speaking ops marked with `agent` (removals aside). The
/// receipts have their own test: a finished turn's pending one is cancelled by the mirror.
async fn queued_speaking(t: &T, agent: Uuid) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT kind, status, error_code FROM channel_ops
          WHERE payload->>'speaks_for' = $1::text
            AND kind IN ('message.post', 'message.update', 'reaction.add', 'status.set')
            AND dedupe_key NOT LIKE 'placeholder:%' AND dedupe_key NOT LIKE 'receipt:%'
          ORDER BY created_at, id",
    )
    .bind(agent)
    .fetch_all(t.w.h.pool())
    .await
    .unwrap()
}

async fn assert_all_dropped(t: &T, agent: Uuid) {
    let rows = queued_speaking(t, agent).await;
    assert!(rows.len() >= 2, "{rows:?}");
    for (kind, status, error) in rows {
        assert_eq!(
            (status.as_str(), error.as_deref()),
            ("dropped", Some("integration_not_served")),
            "{kind}"
        );
    }
}

async fn delete_ok(t: &T, who: &str, path: &str, body: Option<Value>) {
    let (s, v) = t.w.call(who, Method::DELETE, path, body).await;
    assert!(s == 204 || s == 200, "{path}: {s} {v}");
}

async fn org_slug(t: &T, org: Uuid) -> String {
    sqlx::query_scalar("SELECT slug FROM organizations WHERE id=$1")
        .bind(org)
        .fetch_one(t.w.h.pool())
        .await
        .unwrap()
}

/// R1: deleting the agent settles what it had queued, in the delete itself.
#[tokio::test]
async fn deleting_an_agent_drops_what_it_had_queued_on_a_shared_connection() {
    let t = two_orgs().await;
    queued_for_b1(&t).await;
    delete_ok(&t, &t.b.owner, &format!("/v1/agents/{}", t.b1), None).await;
    assert_all_dropped(&t, t.b1).await;
    let sent = serde_json::to_string(&t.w.claim_now(&t.w.fake).await).unwrap();
    names_nothing_of(&sent, &["answer-of-a-gone-agent", "Approval needed"]);
}

/// R1: and so does deleting its organization, which the instance integration outlives.
#[tokio::test]
async fn deleting_an_organization_drops_what_its_agents_had_queued_on_a_shared_connection() {
    let t = two_orgs().await;
    queued_for_b1(&t).await;
    let slug = org_slug(&t, t.b.org).await;
    delete_ok(
        &t,
        &t.b.owner,
        &format!("/v1/orgs/{}", t.b.org),
        Some(json!({"confirm": slug})),
    )
    .await;
    assert_all_dropped(&t, t.b1).await;
    let sent = serde_json::to_string(&t.w.claim_now(&t.w.fake).await).unwrap();
    names_nothing_of(&sent, &["answer-of-a-gone-agent", "Approval needed"]);
}

/// R1, R4: the claim itself never hands out an op whose agent is gone, however it went.
#[tokio::test]
async fn a_claim_never_hands_out_an_op_of_an_agent_that_is_gone_or_unserved() {
    let t = two_orgs().await;
    queued_for_b1(&t).await;
    // Gone without any of the platform's own delete paths.
    sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(t.b1)
        .execute(t.w.h.pool())
        .await
        .unwrap();
    let sent = serde_json::to_string(&t.w.claim_now(&t.w.fake).await).unwrap();
    names_nothing_of(&sent, &["answer-of-a-gone-agent", "Approval needed"]);
    assert_all_dropped(&t, t.b1).await;

    // And switched off without the switch's own pass.
    let t = two_orgs().await;
    queued_for_b1(&t).await;
    sqlx::query(
        "INSERT INTO channel_integration_orgs (integration_id, org_id, switched_off) VALUES ($1,$2,true)",
    )
    .bind(t.id)
    .bind(t.b.org)
    .execute(t.w.h.pool())
    .await
    .unwrap();
    let sent = serde_json::to_string(&t.w.claim_now(&t.w.fake).await).unwrap();
    names_nothing_of(&sent, &["answer-of-a-gone-agent", "Approval needed"]);
    assert_all_dropped(&t, t.b1).await;
}

/// R2: the receipt and the working status of an admitted message speak for the agent too.
#[tokio::test]
async fn a_receipt_not_yet_delivered_is_dropped_when_the_organization_stops_being_served() {
    let t = two_orgs().await;
    t.attach_shared().await;
    link(&t.w, t.id, t.b.owner_id, "UBO").await;
    for (n, caps, kind) in [
        ("rx", json!({"reactions": true}), "reaction.add"),
        (
            "st",
            json!({"reactions": false, "native_status": true}),
            "status.set",
        ),
        (
            "ph",
            json!({"reactions": false, "native_status": false}),
            "message.post",
        ),
    ] {
        sqlx::query(
            "UPDATE connectors SET manifest = jsonb_set(manifest, '{capabilities}',
                 manifest->'capabilities' || $1) WHERE id = 'fake'",
        )
        .bind(&caps)
        .execute(t.w.h.pool())
        .await
        .unwrap();
        t.w.claim_now(&t.w.fake).await;
        let mut message = dm_event("UBO", n, "B1");
        message["space"]["ref"] = json!(format!("D-{n}"));
        t.send(n, "message.posted", message).await;
        assert_eq!(t.result(n).await, "turn_created", "{n}");
        let key = format!("receipt:{n}");
        let key = if kind == "message.post" {
            format!("placeholder:{n}")
        } else {
            key
        };
        t.switch_b(false).await;
        let row: (String, String, Option<String>) = sqlx::query_as(
            "SELECT kind, status, error_code FROM channel_ops WHERE dedupe_key = $1",
        )
        .bind(&key)
        .fetch_one(t.w.h.pool())
        .await
        .unwrap();
        assert_eq!(
            row,
            (
                kind.to_owned(),
                "dropped".to_owned(),
                Some("integration_not_served".to_owned())
            ),
            "{n}"
        );
        t.switch_b(true).await;
        sqlx::query("UPDATE turns SET status='done' WHERE role='turn'")
            .execute(t.w.h.pool())
            .await
            .unwrap();
    }
}

/// A pending approval of B's `b1` raised in a peer task that B's owner asked `b2` for.
async fn peer_approval_of_b(t: &T) -> Uuid {
    t.attach_shared().await;
    link(&t.w, t.id, t.b.owner_id, "UBO").await;
    let b2 = t.w.h.hosted_agent(t.b.org, t.b.ws, "b2").await;
    let pool = t.w.h.pool();
    let task = Uuid::now_v7();
    let origin = Uuid::now_v7();
    for (id, agent, kind) in [(origin, b2, "api"), (task, t.b1, "peer")] {
        sqlx::query(
            "INSERT INTO conversations (id, agent_id, workspace_id, kind, external_ref, last_activity_at)
             VALUES ($1,$2,$3,$4,$1::text, now())",
        )
        .bind(id)
        .bind(agent)
        .bind(t.b.ws)
        .bind(kind)
        .execute(pool)
        .await
        .unwrap();
    }
    let (a, b) = if t.b1 < b2 { (t.b1, b2) } else { (b2, t.b1) };
    let peer_link = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO agent_links (id, agent_a_id, agent_b_id, policy_a, policy_b)
         VALUES ($1,$2,$3,'allow','allow')",
    )
    .bind(peer_link)
    .bind(a)
    .bind(b)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO peer_tasks (id, link_id, from_agent_id, to_agent_id, requester_user_id,
            origin_conversation_id, task_conversation_id, status, message_budget, expires_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,'open',20, now() + interval '1 day')",
    )
    .bind(Uuid::now_v7())
    .bind(peer_link)
    .bind(b2)
    .bind(t.b1)
    .bind(t.b.owner_id)
    .bind(origin)
    .bind(task)
    .execute(pool)
    .await
    .unwrap();
    let gw = Uuid::now_v7();
    sqlx::query("INSERT INTO gateway_instances (id, hostname, version, started_at, last_seen_at) VALUES ($1,'h','0',now(),now())")
        .bind(gw).execute(pool).await.unwrap();
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO approvals (id, org_id, workspace_id, agent_id, conversation_id, gateway_instance_id,
            method, host, path, summary, status, deadline)
         VALUES ($1,$2,$3,$4,$5,$6,'POST','api.example.com','/x',
            '{\"title\":\"Push\",\"fields\":[],\"source\":\"generic\"}',
            'pending', now() + interval '5 minutes')",
    )
    .bind(id).bind(t.b.org).bind(t.b.ws).bind(t.b1).bind(task).bind(gw)
    .execute(pool).await.unwrap();
    id
}

/// R3 (SEC-183 (2)): the requester's two buttons on a peer card need a served organization too.
#[tokio::test]
async fn ask_an_approver_and_cancel_the_task_need_a_served_organization() {
    let t = two_orgs().await;
    let approval = peer_approval_of_b(&t).await;
    t.switch_b(false).await;
    for (event, action) in [
        ("pa", ActionKind::PeerTaskAskApprover),
        ("pc", ActionKind::PeerTaskCancel),
    ] {
        let before = t.posts().await.len();
        let out = t.click(event, approval, action, "UBO").await;
        assert_eq!(out["result"], "refused", "{event}: {out}");
        assert_eq!(out["reason"], "forbidden", "{event}: {out}");
        assert_eq!(
            t.texts_after(before).await,
            vec!["You do not have access to do that.".to_owned()],
            "{event}"
        );
    }
    assert_eq!(t.approval_status(approval).await, "pending");
    assert_eq!(
        t.w.count("SELECT count(*) FROM peer_tasks WHERE status = 'open'")
            .await,
        1
    );
    assert_eq!(
        t.w.count("SELECT count(*) FROM action_token_uses").await,
        0,
        "the buttons stay usable"
    );
    // Served again, they work.
    t.switch_b(true).await;
    let out = t
        .click("pa2", approval, ActionKind::PeerTaskAskApprover, "UBO")
        .await;
    assert_eq!(out["result"], "done", "{out}");
    let out = t
        .click("pc2", approval, ActionKind::PeerTaskCancel, "UBO")
        .await;
    assert_eq!(out["result"], "done", "{out}");
}

/// R5: an unserved dedicated bot is no longer the connector's, so its line goes out through the
/// shared bot; with no shared bot there is nobody to say it, and the outcome records that.
#[tokio::test]
async fn the_line_of_an_unserved_dedicated_bot_needs_the_shared_bot() {
    let t = two_orgs().await;
    t.attach_shared().await;
    let b2 = t.w.h.hosted_agent(t.b.org, t.b.ws, "b2").await;
    let pb2 = presence(&t.w, b2, t.b.org, t.id, "dedicated").await;
    link(&t.w, t.id, t.b.owner_id, "UBO").await;
    sqlx::query("UPDATE channel_integrations SET shared_bot = NULL WHERE id = $1")
        .bind(t.id)
        .execute(t.w.h.pool())
        .await
        .unwrap();
    t.switch_b(false).await;
    let before = t.posts().await.len();
    t.send(
        "nb",
        "message.posted",
        dm_event("UBO", "x", &format!("BOT-{pb2}")),
    )
    .await;
    assert_eq!(
        t.outcome("nb").await,
        json!({"result": "not_served", "line": "no_shared_bot"})
    );
    assert_eq!(t.texts_after(before).await, Vec::<String>::new());
    assert!(t.turn_agents().await.is_empty());
}

/// R7: deleting an organization writes each ended grant once.
#[tokio::test]
async fn deleting_an_organization_writes_each_ended_grant_once() {
    let t = two_orgs().await;
    let own = Uuid::now_v7();
    sqlx::query("INSERT INTO channel_integrations (id, org_id, connector_id, tenant_ref, tenant_label, config, credentials_ref, status) VALUES ($1,$2,'fake','B-own','B own','{}','x','active')")
        .bind(own).bind(t.b.org).execute(t.w.h.pool()).await.unwrap();
    let (on_own, on_instance) = (Uuid::now_v7(), Uuid::now_v7());
    user_token(&t.w, on_own, t.b.owner_id, own, "U-OWN", Some(t.b.org)).await;
    user_token(&t.w, on_instance, t.b.owner_id, t.id, "U-INS", None).await;
    for token in [on_own, on_instance] {
        sqlx::query("INSERT INTO user_token_agents (user_token_id, agent_id) VALUES ($1,$2)")
            .bind(token)
            .bind(t.b1)
            .execute(t.w.h.pool())
            .await
            .unwrap();
    }
    let slug = org_slug(&t, t.b.org).await;
    delete_ok(
        &t,
        &t.b.owner,
        &format!("/v1/orgs/{}", t.b.org),
        Some(json!({"confirm": slug})),
    )
    .await;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT action, target_id FROM audit_log
          WHERE action IN ('user_token.revoke', 'user_token.ungrant') ORDER BY action",
    )
    .fetch_all(t.w.h.pool())
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            ("user_token.revoke".to_owned(), on_own.to_string()),
            ("user_token.ungrant".to_owned(), on_instance.to_string()),
        ]
    );
}

/// An organization admin's implicit owner role binds nobody's agent (D-473, D-477).
#[tokio::test]
async fn an_organization_admins_implicit_role_cannot_bind_its_agent() {
    let t = two_orgs().await;
    t.attach_shared().await;
    let admin = t.w.h.user("badmin@x.io", false).await;
    t.w.h.member(t.b.org, admin, "owner", "active").await;
    link(&t.w, t.id, admin, "UBADM").await;
    assert_eq!(
        t.command("ia", "UBADM", "SPI", "bind", "b1").await,
        "bind_not_found"
    );
    assert_eq!(t.w.count("SELECT count(*) FROM space_bindings").await, 0);
    t.w.h.bind_ws(t.b.ws, admin, "owner").await;
    assert_eq!(t.command("ib", "UBADM", "SPI", "bind", "b1").await, "bound");
}

// ------------------------------------------------- the P6-ICH-1 review's findings

/// F1: `bind` and `use` follow `13 §5.14` like every other path: an unserved organization's agent
/// is neither bound nor made a default, and nothing is left behind.
#[tokio::test]
async fn bind_and_use_leave_nothing_behind_for_an_unserved_organization() {
    let t = two_orgs().await;
    t.attach_shared().await;
    link(&t.w, t.id, t.both, "UBOTH").await;
    t.switch_b(false).await;
    assert_eq!(
        t.command("f1", "UBOTH", "SPF", "bind", "b1").await,
        "bind_not_found"
    );
    assert_eq!(
        t.command("f2", "UBOTH", "D-UBOTH", "use", "b1").await,
        "use_not_found"
    );
    assert_eq!(t.w.count("SELECT count(*) FROM space_bindings").await, 0);
    assert_eq!(t.w.count("SELECT count(*) FROM dm_defaults").await, 0);
    assert_eq!(
        t.w.count("SELECT count(*) FROM channel_inbox WHERE status <> 'done'")
            .await,
        0
    );

    t.switch_b(true).await;
    assert_eq!(t.command("f3", "UBOTH", "SPF", "bind", "b1").await, "bound");
    assert_eq!(
        t.command("f4", "UBOTH", "D-UBOTH", "use", "b1").await,
        "use"
    );
    assert_eq!(t.default_of("UBOTH").await, Some(t.b1));
    let rows: Vec<(Uuid, Value)> = sqlx::query_as(
        "SELECT org_id, metadata FROM audit_log WHERE action = 'space_binding.create'",
    )
    .fetch_all(t.w.h.pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, t.b.org);
}

/// F1: the binding and its audit row are one transaction, for an organization's integration too.
#[tokio::test]
async fn a_binding_from_chat_is_not_kept_without_its_audit_row() {
    let w = W::new().await;
    let id = w.integration(&w.fake, "T-ORG").await;
    let t = T {
        b: org_b(&w).await,
        id,
        a1: w.agent("a1").await,
        b1: Uuid::nil(),
        both: Uuid::nil(),
        both_cookie: String::new(),
        w,
    };
    let (s, v) = t.w.attach(&t.w.owner, t.a1, t.id, "shared").await;
    assert_eq!(s, 201, "{v}");
    link(&t.w, t.id, t.w.users.owner, "UAO").await;
    sqlx::query(
        "CREATE FUNCTION audit_binding_fail() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION 'audit down'; END $$ LANGUAGE plpgsql",
    )
    .execute(t.w.h.pool())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER audit_binding_fail BEFORE INSERT ON audit_log FOR EACH ROW \
         WHEN (NEW.action = 'space_binding.create') EXECUTE FUNCTION audit_binding_fail()",
    )
    .execute(t.w.h.pool())
    .await
    .unwrap();
    t.send(
        "t1",
        "command.invoked",
        json!({"space": {"ref": "SPT", "kind": "channel", "label": "x", "member_count": 3},
               "user_ref": "UAO", "name": "bind", "args": "a1"}),
    )
    .await;
    assert_eq!(t.w.count("SELECT count(*) FROM space_bindings").await, 0);
}

/// F3: a promote that commits while a token is being verified: the add is refused and its sealed
/// value is gone, never kept under the organization's seal.
#[tokio::test]
async fn a_token_added_across_a_promote_is_refused_and_discarded() {
    let (w, mem) = W::with_memory_store().await;
    sqlx::query(
        "UPDATE connectors SET manifest = jsonb_set(manifest, '{capabilities,user_tokens}', 'true')
          WHERE id = 'fake'",
    )
    .execute(w.h.pool())
    .await
    .unwrap();
    let id = w.integration(&w.fake, "T-ORG").await;
    link(&w, id, w.users.owner, "UAO").await;
    let managed_before = mem.managed_count();
    let add = w.call(
        &w.owner,
        Method::POST,
        "/v1/me/user-tokens",
        Some(json!({"integration_id": id, "token": "my-chat-token"})),
    );
    let connector = async {
        let mut ops = Vec::new();
        for _ in 0..100 {
            ops = w.claim_now(&w.fake).await;
            if !ops.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(ops[0]["kind"], "user_token.verify", "{ops:?}");
        let (s, v) = promote(&w, id, json!({"serves": "all"})).await;
        assert_eq!(s, 200, "{v}");
        w.report(
            &w.fake,
            &ops[0],
            json!({"outcome": "ok", "data": {"platform_user_ref": "UAO", "handle": "o"}}),
        )
        .await;
    };
    let ((s, v), ()) = tokio::join!(add, connector);
    assert_eq!(s, 409, "{v}");
    assert_eq!(code(&v), "conflict");
    assert_eq!(w.count("SELECT count(*) FROM user_tokens").await, 0);
    assert_eq!(
        mem.managed_count(),
        managed_before,
        "no sealed copy stays behind"
    );
}

/// F4: an organization's admin sees the links of its **active** members only.
#[tokio::test]
async fn a_pending_or_suspended_members_link_is_not_listed_to_the_organization() {
    let t = two_orgs().await;
    link(&t.w, t.id, t.b.member_id, "UBM").await;
    let sus = t.w.h.user("sus@x.io", false).await;
    t.w.h.member(t.b.org, sus, "member", "suspended").await;
    link(&t.w, t.id, sus, "USUS").await;
    let pending = t.w.h.user("pending@x.io", false).await;
    t.w.h.member(t.b.org, pending, "member", "pending").await;
    link(&t.w, t.id, pending, "UPEND").await;
    let (s, v) =
        t.w.call(
            &t.b.owner,
            Method::GET,
            &format!("/v1/channel-integrations/{}/user-links", t.id),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        ids(&v["items"], "platform_user_ref"),
        vec!["UBM".to_owned()]
    );
}

/// Every inbound event kind on an instance integration, for a served and an unserved
/// organization's agent (`message.posted`, `command.invoked`, `action.invoked` and `bot.added`
/// are asserted in detail above).
#[tokio::test]
async fn every_inbound_event_kind_follows_served() {
    let t = two_orgs().await;
    t.attach_shared().await;
    let b2 = t.w.h.hosted_agent(t.b.org, t.b.ws, "b2").await;
    let pb2 = presence(&t.w, b2, t.b.org, t.id, "dedicated").await;
    let bot = format!("BOT-{pb2}");
    link(&t.w, t.id, t.b.owner_id, "UBO").await;
    // A tagged item must be on the integration's own server.
    sqlx::query("UPDATE channel_integrations SET tenant_ref = 'https://x.test' WHERE id = $1")
        .bind(t.id)
        .execute(t.w.h.pool())
        .await
        .unwrap();
    let tagged = |n: &str| {
        json!({
            "space": {"ref": "P1", "kind": "channel", "label": "grp", "member_count": 3},
            "thread_ref": format!("item-{n}"),
            "item": {"ref": format!("item-{n}"), "kind": "issue", "title": "t",
                     "url": "https://x.test/1"},
            "actor": {"ref": "UBO", "kind": "person", "display_name": "Ann"},
            "reason": "assigned", "addressed_bot_ref": bot
        })
    };
    let space = |name: &str| json!({"space": {"ref": name, "kind": "channel", "label": "x", "member_count": 3}, "bot_ref": "B1"});
    let command = |name: &str| {
        json!({"space": {"ref": "SPK", "kind": "channel", "label": "x", "member_count": 3},
               "user_ref": "UBO", "name": name, "args": ""})
    };
    for (served, round) in [(true, "s"), (false, "u")] {
        t.switch_b(served).await;
        let turns = t.turn_agents().await.len();

        t.w.claim_now(&t.w.fake).await;
        t.send(
            &format!("{round}-msg"),
            "message.posted",
            dm_event("UBO", round, &bot),
        )
        .await;
        let got = t.result(&format!("{round}-msg")).await;
        assert_eq!(got, if served { "turn_created" } else { "not_served" });
        if !served {
            // The line reaches the connector, through the shared bot: the unserved dedicated
            // bot is no longer in its config.
            let claimed = t.w.claim_now(&t.w.fake).await;
            let line = claimed
                .iter()
                .find(|op| op.to_string().contains("b2 can't answer here any more."))
                .unwrap_or_else(|| panic!("the line is not delivered: {claimed:?}"));
            assert_eq!(line["payload"]["sender"], "shared", "{line}");
        }

        t.send(&format!("{round}-tag"), "item.addressed", tagged(round))
            .await;
        let got = t.result(&format!("{round}-tag")).await;
        assert_eq!(got, if served { "turn_created" } else { "not_served" });
        assert_eq!(
            t.turn_agents().await.len(),
            turns + if served { 2 } else { 0 }
        );

        t.send(
            &format!("{round}-cmd"),
            "command.invoked",
            command("agents"),
        )
        .await;
        let before = t.posts().await.len();
        t.send(
            &format!("{round}-cmd2"),
            "command.invoked",
            command("agents"),
        )
        .await;
        let text = t.texts_after(before).await.join("\n");
        assert_eq!(text.contains("`b1`"), served, "{text}");

        t.send(
            &format!("{round}-act"),
            "action.invoked",
            json!({"token": cards::minter(&t.w.h.state, t.id)
                .mint(Uuid::now_v7(), ActionKind::TurnStop { turn_id: Uuid::now_v7() })
                .unwrap(), "clicker_ref": "UBO"}),
        )
        .await;
        assert_eq!(t.result(&format!("{round}-act")).await, "refused");

        // `bot.added`: B's agent is offered to its owner only while B is served.
        let mut added = space(&format!("SPK-{round}"));
        added["actor_ref"] = json!("UBO");
        t.send(&format!("{round}-add"), "bot.added", added).await;
        assert_eq!(
            t.result(&format!("{round}-add")).await,
            if served {
                "binding_requested"
            } else {
                "not_set_up"
            }
        );

        // `bot.removed`: what the platform says happened is recorded, served or not.
        binding(&t.w, t.b1, t.id, &format!("SPR-{round}")).await;
        t.send(
            &format!("{round}-rem"),
            "bot.removed",
            space(&format!("SPR-{round}")),
        )
        .await;
        assert_eq!(t.result(&format!("{round}-rem")).await, "removed");
        assert_eq!(
            t.w.count(&format!(
                "SELECT count(*) FROM space_bindings WHERE active AND space_ref = 'SPR-{round}'"
            ))
            .await,
            0
        );
    }
    // `presence.removed`, for the unserved organization's bot too.
    t.send(
        "u-gone",
        "presence.removed",
        json!({"presence_id": pb2, "bot_ref": bot, "reason": "deleted"}),
    )
    .await;
    assert_eq!(t.result("u-gone").await, "presence_disabled");
}
