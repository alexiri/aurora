//! P6-CHL-2 (docs/13 §5.15, §6 invariant 8; C-1225..C-1227; SEC-184 (1), (2), (4); 18 §Channel
//! lists): a closed space is silent, inbound and outbound. The world is `channels_inbox`'s; the
//! fake connector's events and `space.info` answers carry the member counts.

use super::*;
use aurora_api::domains::channels::messaging::{self as m, Fail, SendArgs, Where};

/// A message in `space` (a channel of `members` members) that mentions the shared bot.
fn mention_in(space: &str, members: u32, user: &str, text: &str) -> Value {
    let mut p = chan(user, text, None, true);
    p["space"] = json!({"ref": space, "kind": "channel", "label": "general",
                        "member_count": members});
    p["message_ref"] = json!(format!("m-{space}-{text}"));
    p
}

/// One entry of a level's list.
#[allow(clippy::too_many_arguments)]
async fn rule(
    w: &W,
    level: &str,
    org: Option<Uuid>,
    ws: Option<Uuid>,
    agent: Option<Uuid>,
    integ: Uuid,
    space: &str,
    effect: &str,
) {
    sqlx::query(
        "INSERT INTO channel_space_rules (id, level, org_id, workspace_id, agent_id,
             integration_id, space_ref, space_label, space_kind, effect)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $7, 'channel', $8)",
    )
    .bind(Uuid::now_v7())
    .bind(level)
    .bind(org)
    .bind(ws)
    .bind(agent)
    .bind(integ)
    .bind(space)
    .bind(effect)
    .execute(w.h.pool())
    .await
    .unwrap();
}

/// A shared-bot agent bound to `space`.
async fn bound_agent(w: &W, handle: &str, space: &str) -> Uuid {
    let a = w.agent(handle).await;
    w.presence(w.integ, a, "shared", None).await;
    w.bind_space(w.integ, space, a, "mentions", false).await;
    a
}

/// Everything that a closed space must leave alone.
async fn assert_silence(w: &W, what: &str) {
    for sql in [
        "SELECT count(*) FROM channel_ops",
        "SELECT count(*) FROM link_requests",
        "SELECT count(*) FROM reach_grants",
        "SELECT count(*) FROM turns",
        "SELECT count(*) FROM conversations",
        "SELECT count(*) FROM thread_links",
        "SELECT count(*) FROM audit_log WHERE action = 'reach.requested'",
    ] {
        assert_eq!(w.count(sql).await, 0, "{what}: {sql}");
    }
}

fn closed_by(reason: &str, level: Value) -> Value {
    json!({"reason": reason, "level": level})
}

async fn assert_closed(w: &W, id: &str, closed: Value) {
    let out = w.outcome(id).await;
    assert_eq!(
        out,
        json!({"result": "ignored", "reason": "space_closed", "closed": closed}),
        "{id}"
    );
}

fn too_many(level: &str, limit: u32, count: u32) -> Value {
    json!({"reason": "too_many_members", "level": level, "limit": limit, "member_count": count})
}

// ------------------------------------------------------------------ inbound

/// The default limit: in a channel of 101 members nobody draws anything: not an unlinked person,
/// not a linked one without access, not one with access.
#[tokio::test]
async fn a_channel_over_the_default_limit_is_silent_for_everybody() {
    let w = world().await;
    bound_agent(&w, "rex", "C1").await;
    w.link(w.integ, "U_OUT", w.outsider).await;
    w.link(w.integ, "U_OK", w.member).await;
    w.link(w.integ, "U_OWNER", w.owner).await;
    for (id, user) in [("c1", "U_NEW"), ("c2", "U_OUT"), ("c3", "U_OK")] {
        w.post(w.integ, id, mention_in("C1", 101, user, id)).await;
        assert_closed(&w, id, too_many("instance", 100, 101)).await;
    }
    assert_silence(&w, "101 members").await;

    // At the limit the same channel routes.
    w.post(w.integ, "c4", mention_in("C1", 100, "U_OK", "at the limit"))
        .await;
    assert_eq!(w.outcome("c4").await["result"], "turn_created");
}

/// A workspace's own limit closes the channel for its agents only.
#[tokio::test]
async fn a_workspaces_limit_closes_its_own_agents_only() {
    let w = world().await;
    bound_agent(&w, "rex", "C1").await;
    let other_ws = w.h.workspace(w.org).await;
    w.h.bind_ws(other_ws, w.member, "approver").await;
    let other = w.h.hosted_agent(w.org, other_ws, "max").await;
    w.presence(w.integ, other, "shared", None).await;
    w.bind_space(w.integ, "C2", other, "mentions", false).await;
    w.link(w.integ, "U1", w.member).await;
    sqlx::query("UPDATE workspaces SET channel_max_members = 50 WHERE id = $1")
        .bind(w.ws)
        .execute(w.h.pool())
        .await
        .unwrap();

    w.post(w.integ, "w1", mention_in("C1", 60, "U1", "mine"))
        .await;
    assert_closed(&w, "w1", too_many("workspace", 50, 60)).await;
    assert_silence(&w, "the workspace's channel").await;
    w.post(w.integ, "w2", mention_in("C2", 60, "U1", "theirs"))
        .await;
    assert_eq!(w.outcome("w2").await["result"], "turn_created");
}

/// An organization's deny on an instance integration closes the space for that organization's
/// agents only; on an organization's own integration it also silences the "not set up" reply.
#[tokio::test]
async fn an_organizations_deny_follows_its_agents_and_its_own_integration() {
    let w = world().await;
    bound_agent(&w, "rex", "C1").await;
    w.link(w.integ, "U1", w.member).await;

    // Before an agent is known, on the organization's own integration.
    rule(&w, "org", Some(w.org), None, None, w.integ, "C7", "deny").await;
    w.post(w.integ, "o1", mention_in("C7", 3, "U1", "unbound"))
        .await;
    assert_closed(&w, "o1", closed_by("denied", json!("org"))).await;
    assert_silence(&w, "an unbound denied channel").await;
    // Elsewhere the unbound reply is as it was.
    w.post(w.integ, "o2", mention_in("C8", 3, "U1", "elsewhere"))
        .await;
    assert_eq!(w.outcome("o2").await["result"], "not_set_up");

    // The same organization's deny on an instance integration: its agents only.
    let org_b = w.h.org().await;
    let ws_b = w.h.workspace(org_b).await;
    w.h.member(org_b, w.member, "member", "active").await;
    w.h.bind_ws(ws_b, w.member, "approver").await;
    let beta = w.h.hosted_agent(org_b, ws_b, "beta").await;
    w.presence(w.integ, beta, "shared", None).await;
    sqlx::query("UPDATE channel_integrations SET org_id = NULL WHERE id = $1")
        .bind(w.integ)
        .execute(w.h.pool())
        .await
        .unwrap();
    rule(&w, "org", Some(w.org), None, None, w.integ, "C1", "deny").await;
    w.bind_space(w.integ, "C2", beta, "mentions", false).await;
    rule(&w, "org", Some(w.org), None, None, w.integ, "C2", "deny").await;
    let posts = w.ops("message.post").await.len();
    w.post(w.integ, "o3", mention_in("C1", 3, "U1", "a's"))
        .await;
    assert_closed(&w, "o3", closed_by("denied", json!("org"))).await;
    assert_eq!(w.ops("message.post").await.len(), posts);
    w.post(w.integ, "o4", mention_in("C2", 3, "U1", "b's"))
        .await;
    assert_eq!(w.outcome("o4").await["result"], "turn_created");
}

/// A workspace's allow list: the listed channel routes, another is silent, a group conversation
/// (which no list can name) is not affected.
#[tokio::test]
async fn an_allow_list_closes_what_it_does_not_name() {
    let w = world().await;
    let a = bound_agent(&w, "rex", "C1").await;
    w.bind_space(w.integ, "C2", a, "mentions", false).await;
    w.bind_space(w.integ, "G1", a, "mentions", false).await;
    w.link(w.integ, "U1", w.member).await;
    rule(
        &w,
        "workspace",
        Some(w.org),
        Some(w.ws),
        None,
        w.integ,
        "C1",
        "allow",
    )
    .await;
    w.post(w.integ, "a1", mention_in("C2", 3, "U1", "unlisted"))
        .await;
    assert_closed(&w, "a1", closed_by("not_allowed", json!("workspace"))).await;
    assert_silence(&w, "an unlisted channel").await;
    w.post(w.integ, "a2", mention_in("C1", 3, "U1", "listed"))
        .await;
    assert_eq!(w.outcome("a2").await["result"], "turn_created");
    let mut group = mention_in("G1", 3, "U1", "group");
    group["space"]["kind"] = json!("group_dm");
    w.post(w.integ, "a3", group).await;
    assert_eq!(w.outcome("a3").await["result"], "turn_created");
}

/// An event without a member count closes a channel at once, whatever an earlier event said; a
/// direct message needs none.
#[tokio::test]
async fn an_event_without_a_member_count_is_silent_in_a_channel_and_routes_in_a_dm() {
    let w = world().await;
    bound_agent(&w, "rex", "C1").await;
    w.link(w.integ, "U1", w.member).await;
    w.post(w.integ, "n1", mention_in("C1", 3, "U1", "counted"))
        .await;
    assert_eq!(w.outcome("n1").await["result"], "turn_created");
    let before = (
        w.count("SELECT count(*) FROM channel_ops").await,
        w.count("SELECT count(*) FROM turns").await,
    );
    let mut silent = mention_in("C1", 3, "U1", "uncounted");
    silent["space"]
        .as_object_mut()
        .unwrap()
        .remove("member_count");
    w.post(w.integ, "n2", silent).await;
    assert_closed(&w, "n2", closed_by("member_count_unknown", Value::Null)).await;
    assert_eq!(
        before,
        (
            w.count("SELECT count(*) FROM channel_ops").await,
            w.count("SELECT count(*) FROM turns").await,
        )
    );
    w.post(w.integ, "n3", dm("U1", "private", "B1")).await;
    assert_eq!(w.outcome("n3").await["result"], "turn_created");
}

/// A rule that cannot be read stops the event, to be tried again: it never opens the space.
#[tokio::test]
async fn a_failed_rule_read_stops_the_event_and_posts_nothing() {
    let w = world().await;
    w.link(w.integ, "U1", w.member).await;
    sqlx::query("ALTER TABLE channel_space_rules RENAME TO channel_space_rules_gone")
        .execute(w.h.pool())
        .await
        .unwrap();
    w.send(
        w.integ,
        "f1",
        "message.posted",
        mention_in("C1", 3, "U1", "hello"),
    )
    .await;
    processor::process_batch(&w.h.state, &inbox::handlers())
        .await
        .unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM channel_inbox WHERE event_id='f1'")
        .fetch_one(w.h.pool())
        .await
        .unwrap();
    assert_ne!(status, "done");
    assert_eq!(w.count("SELECT count(*) FROM channel_ops").await, 0);
}

/// Neither the paused line nor the not-served line is ever posted in a closed space.
#[tokio::test]
async fn a_paused_or_unserved_agent_says_nothing_in_a_closed_space() {
    let w = world().await;
    let a = bound_agent(&w, "rex", "C1").await;
    w.link(w.integ, "U1", w.member).await;
    sqlx::query(
        "UPDATE agents SET frozen_at = now(), frozen_reason = 'drill', frozen_authority = 'org_admin' WHERE id = $1",
    )
    .bind(a)
    .execute(w.h.pool())
    .await
    .unwrap();
    rule(
        &w,
        "agent",
        Some(w.org),
        Some(w.ws),
        Some(a),
        w.integ,
        "C1",
        "deny",
    )
    .await;
    w.post(w.integ, "p1", mention_in("C1", 3, "U1", "paused"))
        .await;
    assert_closed(&w, "p1", closed_by("denied", json!("agent"))).await;
    assert_silence(&w, "a paused agent").await;

    // An instance integration the organization is no longer served by, through the agent's own
    // bot (a binding of an unserved agent routes nothing).
    let d = w.agent("dd").await;
    w.presence(w.integ, d, "dedicated", Some("BD1")).await;
    sqlx::query("UPDATE channel_integrations SET org_id = NULL, serves = 'selected' WHERE id = $1")
        .bind(w.integ)
        .execute(w.h.pool())
        .await
        .unwrap();
    rule(
        &w,
        "agent",
        Some(w.org),
        Some(w.ws),
        Some(d),
        w.integ,
        "C2",
        "deny",
    )
    .await;
    let mut p = mention_in("C2", 3, "U1", "unserved");
    p["addressed_bot_ref"] = json!("BD1");
    w.post(w.integ, "p2", p).await;
    assert_closed(&w, "p2", closed_by("denied", json!("agent"))).await;
    assert_silence(&w, "an unserved agent").await;
    // The control: in an open space the line is as it was.
    let mut p = mention_in("C3", 3, "U1", "unserved elsewhere");
    p["addressed_bot_ref"] = json!("BD1");
    w.post(w.integ, "p3", p).await;
    assert_eq!(w.outcome("p3").await["result"], "not_served");
}

// ------------------------------------------------------------------ bot.added and commands

fn added(space: &str, members: u32, actor: &str) -> Value {
    json!({"space": {"ref": space, "kind": "channel", "label": "general",
                     "member_count": members},
           "bot_ref": "B1", "actor_ref": actor})
}

#[tokio::test]
async fn being_added_to_a_closed_space_sends_nothing_and_offers_open_agents_only() {
    let w = world().await;
    let open = w.agent("open").await;
    let shut = w.agent("shut").await;
    for a in [open, shut] {
        w.presence(w.integ, a, "shared", None).await;
    }
    w.link(w.integ, "U1", w.owner).await;
    // Closed before any agent is known: nothing, for an owner as for anybody.
    for (id, actor) in [("b1", "U1"), ("b2", "U404")] {
        w.send(w.integ, id, "bot.added", added("C1", 500, actor))
            .await;
        w.run().await;
        assert_closed(&w, id, too_many("instance", 100, 500)).await;
    }
    assert_silence(&w, "bot.added in a closed space").await;

    // One agent's rules close the space: the select offers the other.
    rule(
        &w,
        "agent",
        Some(w.org),
        Some(w.ws),
        Some(shut),
        w.integ,
        "C2",
        "deny",
    )
    .await;
    w.send(w.integ, "b3", "bot.added", added("C2", 3, "U1"))
        .await;
    w.run().await;
    assert_eq!(w.outcome("b3").await["result"], "binding_requested");
    let card = w.ops("message.post").await[0].to_string();
    assert!(card.contains(&open.to_string()), "{card}");
    assert!(!card.contains(&shut.to_string()), "{card}");

    // Every agent closed: only the private "not set up".
    rule(
        &w,
        "agent",
        Some(w.org),
        Some(w.ws),
        Some(open),
        w.integ,
        "C2",
        "deny",
    )
    .await;
    w.send(w.integ, "b4", "bot.added", added("C2", 3, "U1"))
        .await;
    w.run().await;
    assert_eq!(w.outcome("b4").await["result"], "not_set_up");
    let posts = w.ops("message.post").await;
    assert_eq!(posts.len(), 2, "{posts:?}");
    assert_eq!(posts[1]["ephemeral_to"], "U1");
}

fn command_in(space: &str, members: u32, name: &str, args: &str) -> Value {
    json!({"name": name, "args": args, "user_ref": "U1",
           "space": {"ref": space, "kind": "channel", "label": "general",
                     "member_count": members}})
}

#[tokio::test]
async fn commands_in_a_closed_space_do_nothing_and_say_nothing() {
    let w = world().await;
    let a = bound_agent(&w, "rex", "C9").await;
    w.link(w.integ, "U1", w.owner).await;
    // Closed before an agent: no command replies or acts, whoever types it.
    for (id, name, args) in [
        ("k1", "help", ""),
        ("k2", "agents", ""),
        ("k3", "bind", "rex"),
        ("k4", "unbind", ""),
        ("k5", "link", ""),
        ("k6", "nonsense", ""),
    ] {
        w.send(
            w.integ,
            id,
            "command.invoked",
            command_in("C9", 101, name, args),
        )
        .await;
        w.run().await;
        assert_closed(&w, id, too_many("instance", 100, 101)).await;
    }
    assert_silence(&w, "commands in a closed space").await;
    assert_eq!(
        w.count("SELECT count(*) FROM space_bindings WHERE active")
            .await,
        1,
        "not unbound"
    );

    // Open before an agent, closed for the one named: `bind` is silent and binds nothing.
    rule(
        &w,
        "agent",
        Some(w.org),
        Some(w.ws),
        Some(a),
        w.integ,
        "C2",
        "deny",
    )
    .await;
    w.send(
        w.integ,
        "k7",
        "command.invoked",
        command_in("C2", 3, "bind", "rex"),
    )
    .await;
    w.run().await;
    assert_closed(&w, "k7", closed_by("denied", json!("agent"))).await;
    assert_silence(&w, "bind for a closed agent").await;
    assert_eq!(
        w.count("SELECT count(*) FROM space_bindings WHERE space_ref = 'C2'")
            .await,
        0
    );
    // In a space open for it, `bind` works as before.
    w.send(
        w.integ,
        "k8",
        "command.invoked",
        command_in("C3", 3, "bind", "rex"),
    )
    .await;
    w.run().await;
    assert_eq!(w.outcome("k8").await["result"], "bound");
}

// ------------------------------------------------------------------ the dashboard's bindings

/// The platform as the correlated ops see it: every space a channel with `members` members (`None`:
/// `space.info` and `spaces.list` send no count), the caller `U1` a member, and nothing else.
fn spaces_answer(op: &Value, spaces: &[(&str, &str, Option<u32>)]) -> Value {
    let item = |(r, label, n): &(&str, &str, Option<u32>)| {
        let mut s = json!({"ref": r, "kind": "channel", "label": label});
        if let Some(n) = n {
            s["member_count"] = json!(n);
        }
        s
    };
    let data = match op["kind"].as_str().unwrap() {
        "spaces.list" => json!({"spaces": spaces.iter().map(item).collect::<Vec<_>>()}),
        "space.info" => {
            let want = op["payload"]["space_ref"].as_str().unwrap();
            match spaces.iter().find(|s| s.0 == want) {
                Some(s) => json!({"space": item(s)}),
                None => {
                    return json!({"outcome": "error",
                                  "error": {"code": "not_found", "message": "no such space"}});
                }
            }
        }
        "space.members" => json!({"users": [
            {"ref": "U1", "display_name": "U1", "handle": "u1", "email_verified": false,
             "is_bot": false}]}),
        "user.lookup" => json!({"users": []}),
        "history.read" => json!({"messages": []}),
        _ => json!({"message_ref": "m1", "thread_ref": "m1"}),
    };
    json!({"outcome": "ok", "data": data})
}

/// Answers every correlated op with [`spaces_answer`] while `work` runs.
///
/// The server stops only between two rounds: a round is one claim and the answers to what it
/// claimed. Dropping it in the middle (what `select!` did) could leave an op claimed, under a
/// 60-second lease, that nobody answered: the post `work` had just queued was claimed by the
/// round being dropped, and the next `delivered` found nothing to claim, so the message was never
/// recorded delivered and an edit of it answered "has not been delivered yet".
async fn with_platform<T>(
    w: &W,
    spaces: &[(&str, &str, Option<u32>)],
    work: impl std::future::Future<Output = T>,
) -> T {
    let done = std::sync::atomic::AtomicBool::new(false);
    let serve = async {
        while !done.load(std::sync::atomic::Ordering::SeqCst) {
            let (s, v) = w
                .plane(
                    Method::POST,
                    "/ops/claim",
                    Some(json!({"max": 10, "wait_secs": 1})),
                )
                .await;
            assert_eq!(s, 200, "{v}");
            for op in v["ops"].as_array().unwrap() {
                let mut r = spaces_answer(op, spaces);
                r["op_id"] = op["op_id"].clone();
                let (s, v) = w
                    .plane(Method::POST, "/ops/results", Some(json!({"results": [r]})))
                    .await;
                assert_eq!(s, 200, "{v}");
            }
        }
    };
    let work = async {
        let out = work.await;
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        out
    };
    let (out, ()) = tokio::join!(work, serve);
    out
}

async fn api(w: &W, user: Uuid, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
    let c = cookie(&w.h.good_session(user).await.1);
    let (s, _, v) = w.h.send(method, path, &hd(&c), body).await;
    (s.as_u16(), v)
}

#[tokio::test]
async fn the_dashboard_refuses_to_bind_a_closed_space_and_marks_a_binding_that_closed() {
    let w = world().await;
    let a = w.agent("rex").await;
    w.presence(w.integ, a, "shared", None).await;
    w.link(w.integ, "U1", w.owner).await;
    let url = format!("/v1/agents/{a}/space-bindings");
    let big = [("C1", "town", Some(101)), ("C2", "dev", Some(5))];

    let (s, v) = with_platform(
        &w,
        &big,
        api(
            &w,
            w.owner,
            Method::POST,
            &url,
            Some(json!({"integration_id": w.integ, "space_ref": "C1"})),
        ),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (422, Some("space_closed")),
        "{v}"
    );
    assert_eq!(v["error"]["details"], too_many("instance", 100, 101), "{v}");
    assert_eq!(w.count("SELECT count(*) FROM space_bindings").await, 0);
    assert_eq!(w.ops("message.post").await.len(), 0, "no announcement");

    // The picker says which space is closed for the agent, and why.
    let picker = format!("/v1/integrations/{}/spaces?mine=true&agent_id={a}", w.integ);
    let (s, v) = with_platform(&w, &big, api(&w, w.owner, Method::GET, &picker, None)).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v["items"][0]["closed"],
        too_many("instance", 100, 101),
        "{v}"
    );
    assert!(
        v["items"][1].as_object().unwrap().contains_key("closed"),
        "{v}"
    );
    assert!(v["items"][1]["closed"].is_null(), "{v}");
    // Without an agent the items say nothing about it.
    let plain = format!("/v1/integrations/{}/spaces?mine=true", w.integ);
    let (_, v) = with_platform(&w, &big, api(&w, w.owner, Method::GET, &plain, None)).await;
    assert!(
        !v["items"][0].as_object().unwrap().contains_key("closed"),
        "{v}"
    );

    let (s, v) = with_platform(
        &w,
        &big,
        api(
            &w,
            w.owner,
            Method::POST,
            &url,
            Some(json!({"integration_id": w.integ, "space_ref": "C2"})),
        ),
    )
    .await;
    assert_eq!(s, 201, "{v}");
    assert!(v["closed"].is_null(), "{v}");

    // The space grows: the binding stays, routes nothing and says why; it works again when
    // the count drops.
    w.link(w.integ, "U2", w.member).await;
    w.post(w.integ, "g1", mention_in("C2", 101, "U2", "grown"))
        .await;
    assert_closed(&w, "g1", too_many("instance", 100, 101)).await;
    let (s, v) = with_platform(&w, &big, api(&w, w.owner, Method::GET, &url, None)).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v["items"][0]["closed"],
        too_many("instance", 100, 101),
        "{v}"
    );
    assert_eq!(v["items"][0]["active"], true);
    w.post(w.integ, "g2", mention_in("C2", 40, "U2", "shrunk"))
        .await;
    assert_eq!(w.outcome("g2").await["result"], "turn_created");
    let (_, v) = with_platform(&w, &big, api(&w, w.owner, Method::GET, &url, None)).await;
    assert!(v["items"][0]["closed"].is_null(), "{v}");
}

/// A count the core does not hold is asked for with `space.info`; one that cannot be had closes.
#[tokio::test]
async fn a_binding_whose_count_the_core_does_not_hold_asks_the_platform() {
    let w = world().await;
    let a = bound_agent(&w, "rex", "C1").await;
    let url = format!("/v1/agents/{a}/space-bindings");
    let (_, v) = with_platform(
        &w,
        &[("C1", "town", None)],
        api(&w, w.owner, Method::GET, &url, None),
    )
    .await;
    assert_eq!(
        v["items"][0]["closed"],
        closed_by("member_count_unknown", Value::Null),
        "{v}"
    );
    let (_, v) = with_platform(
        &w,
        &[("C1", "town", Some(7))],
        api(&w, w.owner, Method::GET, &url, None),
    )
    .await;
    assert!(v["items"][0]["closed"].is_null(), "{v}");
    let asked = w.ops("space.info").await;
    assert!(
        !asked.is_empty() && asked[0] == json!({"space_ref": "C1"}),
        "{asked:?}"
    );
    // The count is kept: the next reading asks nothing.
    let n = asked.len();
    let (_, v) = api(&w, w.owner, Method::GET, &url, None).await;
    assert!(v["items"][0]["closed"].is_null(), "{v}");
    assert_eq!(w.ops("space.info").await.len(), n);
}

// ------------------------------------------------------------------ outbound

/// An agent bound to `C_BIG` and `C_OK` with a presence, and a conversation to call tools from.
async fn outbound(proactive: &str) -> (W, Uuid, Where) {
    let w = world().await;
    let a = bound_agent(&w, "rex", "C_BIG").await;
    w.bind_space(w.integ, "C_OK", a, "mentions", false).await;
    sqlx::query("UPDATE agents SET proactive_messaging = $2 WHERE id = $1")
        .bind(a)
        .bind(proactive)
        .execute(w.h.pool())
        .await
        .unwrap();
    let conversation = Uuid::now_v7();
    sqlx::query("INSERT INTO conversations (id, agent_id, workspace_id, kind, external_ref, last_activity_at) VALUES ($1,$2,$3,'api',$1::text, now())")
        .bind(conversation).bind(a).bind(w.ws).execute(w.h.pool()).await.unwrap();
    (
        w,
        a,
        Where {
            conversation_id: conversation,
            turn_id: None,
        },
    )
}

const OUTBOUND: [(&str, &str, Option<u32>); 2] =
    [("C_BIG", "big", Some(101)), ("C_OK", "ok", Some(3))];

const CLOSED_TEXT: &str = "Aurora does not post in ~big: it has more than 100 members.";

fn assert_space_closed(r: Result<Value, Fail>, text: &str) {
    match r {
        Err(Fail::Coded("space_closed", t)) => assert_eq!(t, text),
        other => panic!("expected space_closed, got {other:?}"),
    }
}

fn send_args<'a>(to: &'a str, call: &'a str) -> SendArgs<'a> {
    SendArgs {
        to,
        text: "news",
        files: &[],
        platform: None,
        call_id: call,
    }
}

#[tokio::test]
async fn a_closed_space_is_not_a_recipient_and_nothing_is_held_or_read() {
    for proactive in ["ask", "allow"] {
        let (w, a, at) = outbound(proactive).await;
        let agent = aurora_db::repo::agents::get(w.h.pool(), a)
            .await
            .unwrap()
            .unwrap();
        let found = with_platform(
            &w,
            &OUTBOUND,
            m::find_recipient(&w.h.state, &agent, &at, "o", None),
        )
        .await
        .unwrap();
        let labels: Vec<&str> = found["recipients"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["label"].as_str().unwrap())
            .collect();
        assert_eq!(labels, ["ok"], "{found}");

        // By id, by exact name and (for reading) by name: all refused with the same code.
        let id = format!("{}:space:C_BIG", w.integ);
        for (n, to) in [id.as_str(), "big"].into_iter().enumerate() {
            let call = format!("c{n}");
            let sent = with_platform(
                &w,
                &OUTBOUND,
                m::send_message(&w.h.state, a, &at, send_args(to, &call)),
            )
            .await;
            let want = if to == "big" {
                CLOSED_TEXT
            } else {
                // An id nothing pinned is named by its ref.
                "Aurora does not post in ~C_BIG: it has more than 100 members."
            };
            assert_space_closed(sent, want);
        }
        let read = with_platform(
            &w,
            &OUTBOUND,
            m::read_conversation(&w.h.state, &agent, &at, Some(&id), None),
        )
        .await;
        assert!(
            matches!(read, Err(Fail::Coded("space_closed", _))),
            "{read:?}"
        );
        assert_eq!(w.count("SELECT count(*) FROM action_approvals").await, 0);
        assert_eq!(w.ops("message.post").await.len(), 0);
        assert_eq!(w.ops("history.read").await.len(), 0);

        // The open one works as before.
        let ok = format!("{}:space:C_OK", w.integ);
        let sent = with_platform(
            &w,
            &OUTBOUND,
            m::send_message(&w.h.state, a, &at, send_args(&ok, "c9")),
        )
        .await
        .unwrap();
        let want = if proactive == "ask" {
            "pending_approval"
        } else {
            "sent"
        };
        assert_eq!(sent["status"], want, "{sent}");
    }
}

/// A space whose count cannot be had is closed for sending too.
#[tokio::test]
async fn a_send_with_an_unknown_member_count_is_refused() {
    let (w, a, at) = outbound("allow").await;
    let id = format!("{}:space:C_OK", w.integ);
    let sent = with_platform(
        &w,
        &[("C_OK", "ok", None)],
        m::send_message(&w.h.state, a, &at, send_args(&id, "u1")),
    )
    .await;
    assert_space_closed(
        sent,
        "Aurora does not post in ~C_OK: its member count could not be read.",
    );
    assert_eq!(w.ops("message.post").await.len(), 0);
}

/// A send held for approval while the space was open does not post once it has closed.
#[tokio::test]
async fn an_approved_send_to_a_space_that_closed_meanwhile_is_not_posted() {
    let (w, a, at) = outbound("ask").await;
    let id = format!("{}:space:C_OK", w.integ);
    let sent = with_platform(
        &w,
        &OUTBOUND,
        m::send_message(&w.h.state, a, &at, send_args(&id, "h1")),
    )
    .await
    .unwrap();
    assert_eq!(sent["status"], "pending_approval", "{sent}");
    rule(&w, "instance", None, None, None, w.integ, "C_OK", "deny").await;
    let approval = sent["approval_id"].as_str().unwrap();
    let (s, v) = with_platform(
        &w,
        &OUTBOUND,
        api(
            &w,
            w.owner,
            Method::POST,
            &format!("/v1/action-approvals/{approval}/decision"),
            Some(json!({"decision": "approve"})),
        ),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["status"], "failed", "{v}");
    assert_eq!(w.ops("message.post").await.len(), 0);
}

/// A turn accepted while the space was open still answers in its thread, and `send_message` to
/// that thread is not refused.
#[tokio::test]
async fn a_turn_accepted_while_open_still_finishes_in_its_thread() {
    let w = world().await;
    let a = bound_agent(&w, "rex", "C1").await;
    w.link(w.integ, "U1", w.member).await;
    w.post(w.integ, "t1", mention_in("C1", 3, "U1", "question"))
        .await;
    assert_eq!(w.outcome("t1").await["result"], "turn_created");
    rule(&w, "instance", None, None, None, w.integ, "C1", "deny").await;
    let (turn, conversation): (Uuid, Uuid) =
        sqlx::query_as("SELECT id, conversation_id FROM turns")
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    let at = Where {
        conversation_id: conversation,
        turn_id: Some(turn),
    };
    let sent = m::send_message(&w.h.state, a, &at, send_args("here", "own"))
        .await
        .unwrap();
    assert_eq!(sent["status"], "sent", "{sent}");
    w.finish("done", Some("the answer"), None).await;
    // It reaches the connector.
    let delivered = delivered(&w, &[("C1", "general", Some(3))]).await;
    assert!(says(&delivered, "C1", "the answer"), "{delivered:?}");
}

// ------------------------------------------------------------------ turns with no door

/// What the connector is handed: claims and answers ops until none has come for three polls
/// (long enough for what is held behind a question about its space to be decided).
async fn delivered(w: &W, spaces: &[(&str, &str, Option<u32>)]) -> Vec<Value> {
    let mut got = Vec::new();
    let mut quiet = 0;
    while quiet < 3 {
        let (s, v) = w
            .plane(
                Method::POST,
                "/ops/claim",
                Some(json!({"max": 10, "wait_secs": 1})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        let ops = v["ops"].as_array().unwrap();
        quiet = if ops.is_empty() { quiet + 1 } else { 0 };
        for op in ops {
            let mut r = spaces_answer(op, spaces);
            r["op_id"] = op["op_id"].clone();
            let (s, v) = w
                .plane(Method::POST, "/ops/results", Some(json!({"results": [r]})))
                .await;
            assert_eq!(s, 200, "{v}");
            got.push(op.clone());
        }
    }
    got
}

/// Whether one of the posts handed to the connector says `text` in `space`.
fn says(ops: &[Value], space: &str, text: &str) -> bool {
    ops.iter().any(|o| {
        o["kind"] == "message.post"
            && o["payload"]["target"]["space_ref"] == space
            && o["payload"]["content"]["text"]
                .as_str()
                .is_some_and(|t| t.contains(text))
    })
}

/// A turn with no door (a watch, a webhook) in `conversation`, running.
async fn doorless_turn(w: &W, conversation: Uuid, door: &str) -> Uuid {
    let mut tx = w.h.pool().begin().await.unwrap();
    let c = aurora_db::repo::conversations::get(&mut *tx, conversation)
        .await
        .unwrap()
        .unwrap();
    let created = conv::create_turn_tx(
        &mut tx,
        &c,
        &conv::NewMessage {
            door: json!({"kind": door, "ref": Uuid::now_v7().to_string()}),
            speaker_kind: "system",
            speaker_user_id: None,
            speaker_label: "System",
            text: "something happened",
            source_event_id: None,
            attachment_ids: &[],
            reply_to_seq: None,
        },
    )
    .await
    .unwrap();
    let aurora_db::repo::turns::Created::Turn(turn) = created else {
        panic!("the conversation is busy");
    };
    aurora_api::domains::channels::mirror::on_turn_started(&mut tx, &turn)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    turn.id
}

/// An answered mention in `C1`: the conversation that lives in that channel's thread.
async fn answered_thread(w: &W) -> (Uuid, Uuid) {
    let a = bound_agent(w, "rex", "C1").await;
    w.link(w.integ, "U1", w.member).await;
    w.post(w.integ, "d1", mention_in("C1", 3, "U1", "watch this"))
        .await;
    w.finish("done", Some("watching"), None).await;
    let conversation: Uuid = sqlx::query_scalar("SELECT conversation_id FROM thread_links")
        .fetch_one(w.h.pool())
        .await
        .unwrap();
    delivered(w, &[("C1", "general", Some(3))]).await;
    (a, conversation)
}

/// (`13 §6` invariant 8) A turn nobody's message in the channel started posts nothing there
/// once the channel is closed: not a schedule run's answer, not another doorless turn's answer,
/// failure line or working status. Open again, it posts as before.
#[tokio::test]
async fn a_turn_with_no_door_posts_nothing_into_a_space_closed_since() {
    let w = world().await;
    let (a, conversation) = answered_thread(&w).await;
    let open = [("C1", "general", Some(3))];

    // Open: delivered.
    start_schedule_run(&w, a, conversation).await;
    w.finish("done", Some("news while open"), None).await;
    let got = delivered(&w, &open).await;
    assert!(says(&got, "C1", "news while open"), "{got:?}");

    rule(&w, "instance", None, None, None, w.integ, "C1", "deny").await;
    // A schedule run reporting into its origin's thread.
    start_schedule_run(&w, a, conversation).await;
    w.finish("done", Some("news after closing"), None).await;
    let mut got = delivered(&w, &open).await;
    // A watch's turn in the thread's own conversation: its answer, and one that fails.
    doorless_turn(&w, conversation, "system").await;
    w.finish("done", Some("the watch fired"), None).await;
    got.extend(delivered(&w, &open).await);
    doorless_turn(&w, conversation, "webhook").await;
    w.finish("failed", None, Some("harness_failed")).await;
    got.extend(delivered(&w, &open).await);
    let shown: Vec<&Value> = got
        .iter()
        .filter(|o| {
            matches!(
                o["kind"].as_str(),
                Some("message.post" | "message.update" | "status.set" | "reaction.add")
            )
        })
        .collect();
    assert!(shown.is_empty(), "{shown:?}");
    // The answers stay in their conversations, and nothing is left waiting to go out.
    assert_eq!(
        w.count("SELECT count(*) FROM transcript_events WHERE type='text' AND payload->>'text' IN ('news after closing', 'the watch fired')").await,
        2
    );
    assert_eq!(
        w.count("SELECT count(*) FROM channel_ops WHERE status IN ('pending', 'claimed')")
            .await,
        0
    );

    // A channel that grew past the limit closes it the same way, on the platform's own count.
    sqlx::query("DELETE FROM channel_space_rules")
        .execute(w.h.pool())
        .await
        .unwrap();
    w.post(w.integ, "d2", mention_in("C1", 500, "U1", "grown"))
        .await;
    doorless_turn(&w, conversation, "system").await;
    w.finish("done", Some("said to five hundred"), None).await;
    let got = delivered(&w, &[("C1", "general", Some(500))]).await;
    assert!(!says(&got, "C1", "said to five hundred"), "{got:?}");
}

/// A held request of the agent's, for the gateway or an action, raised by `turn`.
async fn held_requests(w: &W, agent: Uuid, conversation: Uuid, turn: Uuid) {
    let gateway = Uuid::now_v7();
    sqlx::query("INSERT INTO gateway_instances (id, hostname, version, started_at, last_seen_at) VALUES ($1,'h','0',now(),now())")
        .bind(gateway).execute(w.h.pool()).await.unwrap();
    sqlx::query(
        "INSERT INTO approvals (id, org_id, workspace_id, agent_id, conversation_id, turn_id,
            gateway_instance_id, method, host, path, summary, status, deadline)
         VALUES ($1,$2,$3,$4,$5,$6,$7,'POST','api.example.com','/x',
            '{\"title\":\"Send mail\",\"fields\":[],\"text\":null,\"link\":null,\"group\":null,\"source\":\"template\"}',
            'pending', now() + interval '5 minutes')",
    )
    .bind(Uuid::now_v7()).bind(w.org).bind(w.ws).bind(agent).bind(conversation).bind(turn)
    .bind(gateway)
    .execute(w.h.pool()).await.unwrap();
    sqlx::query("INSERT INTO action_approvals (id, workspace_id, agent_id, conversation_id, turn_id, action_key, payload, summary, status, expires_at) VALUES ($1,$2,$3,$4,$5,'message_agent','{}','Talk to max','pending', now() + interval '1 hour')")
        .bind(Uuid::now_v7()).bind(w.ws).bind(agent).bind(conversation).bind(turn)
        .execute(w.h.pool()).await.unwrap();
}

async fn fan_cards_out(w: &W) {
    aurora_api::domains::channels::cards::fanout::run_once(&w.h.state)
        .await
        .unwrap();
}

/// Approval cards and the narration card follow the same rule: a request raised by a turn with
/// no door gets no card in a closed channel (the dashboard has it); one raised by the turn
/// accepted from the channel still does.
#[tokio::test]
async fn a_turn_with_no_door_puts_no_card_into_a_closed_space() {
    let w = world().await;
    let (a, conversation) = answered_thread(&w).await;
    sqlx::query("UPDATE agents SET narration_cards = true WHERE id = $1")
        .bind(a)
        .execute(w.h.pool())
        .await
        .unwrap();
    rule(&w, "instance", None, None, None, w.integ, "C1", "deny").await;
    let open = [("C1", "general", Some(3))];

    let turn = doorless_turn(&w, conversation, "system").await;
    held_requests(&w, a, conversation, turn).await;
    fan_cards_out(&w).await;
    let got = delivered(&w, &open).await;
    assert!(
        got.iter()
            .all(|o| o["payload"]["target"]["space_ref"] != "C1"
                && o["payload"]["space_ref"] != "C1"),
        "{got:?}"
    );
    w.finish("done", Some("quiet"), None).await;
    assert_eq!(delivered(&w, &open).await.len(), 0);

    // The turn the channel's own message started was accepted: its cards still post.
    let accepted: Uuid = sqlx::query_scalar("SELECT id FROM turns WHERE door->>'kind' = 'thread'")
        .fetch_one(w.h.pool())
        .await
        .unwrap();
    held_requests(&w, a, conversation, accepted).await;
    fan_cards_out(&w).await;
    let got = delivered(&w, &open).await;
    let cards = got
        .iter()
        .filter(|o| o["kind"] == "message.post" && o["payload"]["target"]["space_ref"] == "C1")
        .count();
    assert_eq!(cards, 2, "{got:?}");
}

/// A platform line about a control that failed (a missed steer) goes into the thread for the
/// turn accepted there, and not into a closed channel for a turn with no door.
#[tokio::test]
async fn a_platform_note_of_a_turn_with_no_door_stays_out_of_a_closed_space() {
    use aurora_api::domains::channels::mirror;
    let w = world().await;
    let (_, conversation) = answered_thread(&w).await;
    rule(&w, "instance", None, None, None, w.integ, "C1", "deny").await;
    let open = [("C1", "general", Some(3))];
    let note = |turn: Uuid, text: &'static str| {
        let w = &w;
        async move {
            let row = aurora_db::repo::turns::get(w.h.pool(), turn)
                .await
                .unwrap()
                .unwrap();
            let mut conn = w.h.pool().acquire().await.unwrap();
            mirror::post_platform_note(
                &mut conn,
                row.conversation_id,
                &row.door,
                &format!("note:{turn}"),
                text,
            )
            .await;
        }
    };
    let accepted: Uuid = sqlx::query_scalar("SELECT id FROM turns WHERE door->>'kind' = 'thread'")
        .fetch_one(w.h.pool())
        .await
        .unwrap();
    let turn = doorless_turn(&w, conversation, "system").await;
    note(turn, "missed in the background").await;
    let got = delivered(&w, &open).await;
    assert!(!says(&got, "C1", "missed in the background"), "{got:?}");
    note(accepted, "missed in the thread").await;
    let got = delivered(&w, &open).await;
    assert!(says(&got, "C1", "missed in the thread"), "{got:?}");
}

/// The channel's members are not the workspace owner's business: a closed binding of a private
/// channel says why, not how many are in it.
#[tokio::test]
async fn a_closed_private_binding_does_not_say_how_many_are_in_the_channel() {
    let w = world().await;
    let a = bound_agent(&w, "rex", "P1").await;
    w.bind_space(w.integ, "C1", a, "mentions", false).await;
    for (space, kind) in [("P1", "private"), ("C1", "channel")] {
        let mut p = mention_in(space, 101, "U1", "big");
        p["space"]["kind"] = json!(kind);
        w.post(w.integ, space, p).await;
    }
    let url = format!("/v1/agents/{a}/space-bindings");
    let (s, v) = api(&w, w.owner, Method::GET, &url, None).await;
    assert_eq!(s, 200, "{v}");
    let closed = |space: &str| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["space_ref"] == space)
            .unwrap()["closed"]
            .clone()
    };
    assert_eq!(closed("C1"), too_many("instance", 100, 101), "{v}");
    assert_eq!(
        closed("P1"),
        json!({"reason": "too_many_members", "level": "instance", "limit": 100}),
        "{v}"
    );
    // The same through the edit of a binding.
    let id = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["space_ref"] == "P1")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (s, v) = api(
        &w,
        w.owner,
        Method::PATCH,
        &format!("/v1/space-bindings/{id}"),
        Some(json!({"listen": "all"})),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert!(
        !v["closed"]
            .as_object()
            .unwrap()
            .contains_key("member_count"),
        "{v}"
    );
}

/// Deciding a held send asks the platform about the space before it locks the approval: a
/// slow connector holds no lock.
#[tokio::test]
async fn an_approval_is_not_locked_while_the_space_is_asked_about() {
    let (w, a, at) = outbound("ask").await;
    let id = format!("{}:space:C_OK", w.integ);
    let sent = with_platform(
        &w,
        &OUTBOUND,
        m::send_message(&w.h.state, a, &at, send_args(&id, "g1")),
    )
    .await
    .unwrap();
    let approval: Uuid = sent["approval_id"].as_str().unwrap().parse().unwrap();
    // An event without a count: the one held is forgotten, so the platform must be asked.
    let mut forgotten = mention_in("C_OK", 3, "U1", "forget");
    forgotten["space"]
        .as_object_mut()
        .unwrap()
        .remove("member_count");
    w.post(w.integ, "forget", forgotten).await;
    let asked_before = w.ops("space.info").await.len();

    let url = format!("/v1/action-approvals/{approval}/decision");
    let decide = api(
        &w,
        w.owner,
        Method::POST,
        &url,
        Some(json!({"decision": "approve"})),
    );
    let probe = async {
        // While the question is open and unanswered, the row can be locked by somebody else.
        while w.ops("space.info").await.len() == asked_before {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut tx = w.h.pool().begin().await.unwrap();
        let free = sqlx::query("SELECT id FROM action_approvals WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(approval)
            .execute(&mut *tx)
            .await;
        tx.rollback().await.unwrap();
        free.map(|_| ()).map_err(|e| e.to_string())
    };
    // Nobody answers: the decision ends after the wait, the space unknown, so closed.
    let ((s, v), free) = tokio::join!(decide, probe);
    assert_eq!(free, Ok(()), "the approval was locked during the question");
    assert_eq!((s, v["status"].as_str()), (200, Some("failed")), "{v}");
    assert_eq!(w.ops("message.post").await.len(), 0);
}

/// A held post does not wait for ever: one whose question keeps failing is dropped once it is
/// too old, and is never sent, whatever the answer would be by then.
#[tokio::test]
async fn a_held_post_that_cannot_be_decided_is_dropped_when_it_is_too_old() {
    let w = world().await;
    let (a, conversation) = answered_thread(&w).await;
    let open = [("C1", "general", Some(3))];
    // The question cannot be answered: the rules cannot be read.
    sqlx::query("ALTER TABLE channel_space_rules RENAME TO channel_space_rules_gone")
        .execute(w.h.pool())
        .await
        .unwrap();
    start_schedule_run(&w, a, conversation).await;
    w.finish("done", Some("this morning's news"), None).await;
    let got = delivered(&w, &open).await;
    assert!(!says(&got, "C1", "this morning's news"), "{got:?}");
    let held =
        "SELECT count(*) FROM channel_ops WHERE status = 'pending' AND kind = 'message.post'";
    assert_eq!(w.count(held).await, 1, "still waiting while it is young");

    // Eleven minutes later it is given up on, while the question still fails.
    sqlx::query("UPDATE channel_ops SET created_at = now() - interval '11 minutes' WHERE status = 'pending'")
        .execute(w.h.pool())
        .await
        .unwrap();
    let got = delivered(&w, &open).await;
    assert!(!says(&got, "C1", "this morning's news"), "{got:?}");
    assert_eq!(
        w.count("SELECT count(*) FROM channel_ops WHERE kind = 'message.post' AND status = 'dropped' AND error_code = 'space_unknown' AND NOT payload ? 'space_check'").await,
        1
    );
    // The rules are back and the space is open: the old post stays unsent.
    sqlx::query("ALTER TABLE channel_space_rules_gone RENAME TO channel_space_rules")
        .execute(w.h.pool())
        .await
        .unwrap();
    let got = delivered(&w, &open).await;
    assert!(!says(&got, "C1", "this morning's news"), "{got:?}");

    // The same for one nobody asked about in time (the connector was away).
    start_schedule_run(&w, a, conversation).await;
    w.finish("done", Some("news from a quiet week"), None).await;
    sqlx::query(
        "UPDATE channel_ops SET created_at = now() - interval '4 days' WHERE status = 'pending'",
    )
    .execute(w.h.pool())
    .await
    .unwrap();
    let got = delivered(&w, &open).await;
    assert!(!says(&got, "C1", "news from a quiet week"), "{got:?}");
    assert_eq!(
        w.count("SELECT count(*) FROM channel_ops WHERE error_code = 'space_unknown' AND kind = 'message.post'").await,
        2
    );

    // And without any connector asking for work, the connector-op sweep gives it up.
    start_schedule_run(&w, a, conversation).await;
    w.finish("done", Some("news nobody collects"), None).await;
    sqlx::query("UPDATE channel_ops SET created_at = now() - interval '11 minutes' WHERE status = 'pending'")
        .execute(w.h.pool())
        .await
        .unwrap();
    aurora_api::domains::channels::space_gate::drop_stale(w.h.pool())
        .await
        .unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM channel_ops WHERE error_code = 'space_unknown' AND kind = 'message.post'").await,
        3
    );
}

/// On a platform that cannot edit, saying who decided a card is a new post in its thread: none
/// into a closed channel, whoever raised the request.
#[tokio::test]
async fn a_card_is_not_settled_with_a_new_post_into_a_closed_space() {
    let caps: serde_json::Map<String, Value> = ALL_CAPS
        .iter()
        .filter(|c| **c != "edits")
        .map(|c| ((*c).to_owned(), json!(true)))
        .collect();
    let w = world_caps(json!({}), Value::Object(caps)).await;
    let (a, conversation) = answered_thread(&w).await;
    let open = [("C1", "general", Some(3))];
    let accepted: Uuid = sqlx::query_scalar("SELECT id FROM turns WHERE door->>'kind' = 'thread'")
        .fetch_one(w.h.pool())
        .await
        .unwrap();
    let decide = |status: &'static str| {
        let w = &w;
        async move {
            sqlx::query("UPDATE approvals SET status = $1, decided_via = 'dashboard', decided_at = now(), decided_by_user_id = $2 WHERE status = 'pending'")
                .bind(status)
                .bind(w.owner)
                .execute(w.h.pool())
                .await
                .unwrap();
            sqlx::query("UPDATE action_approvals SET status = 'rejected', decided_at = now() WHERE status = 'pending'")
                .execute(w.h.pool())
                .await
                .unwrap();
        }
    };
    let in_channel = |ops: &[Value], text: &str| {
        ops.iter()
            .filter(|o| {
                o["kind"] == "message.post"
                    && o["payload"]["target"]["space_ref"] == "C1"
                    && o["payload"]["content"]["text"]
                        .as_str()
                        .is_some_and(|t| t.contains(text))
            })
            .count()
    };

    // Open: both cards post, and both outcomes follow in the thread.
    held_requests(&w, a, conversation, accepted).await;
    fan_cards_out(&w).await;
    delivered(&w, &open).await;
    // (The pass that learns the cards were delivered.)
    fan_cards_out(&w).await;
    decide("denied").await;
    fan_cards_out(&w).await;
    let got = delivered(&w, &open).await;
    assert_eq!(in_channel(&got, "Denied by"), 2, "{got:?}");

    // Closed after the cards went up: the decision is on the dashboard only.
    sqlx::query(
        "DELETE FROM gateway_instances WHERE id NOT IN (SELECT gateway_instance_id FROM approvals)",
    )
    .execute(w.h.pool())
    .await
    .unwrap();
    held_requests(&w, a, conversation, accepted).await;
    fan_cards_out(&w).await;
    let got = delivered(&w, &open).await;
    assert_eq!(
        got.iter().filter(|o| o["kind"] == "message.post").count(),
        2,
        "{got:?}"
    );
    fan_cards_out(&w).await;
    rule(&w, "instance", None, None, None, w.integ, "C1", "deny").await;
    decide("expired").await;
    fan_cards_out(&w).await;
    let got = delivered(&w, &open).await;
    assert!(
        got.iter()
            .all(|o| o["payload"]["target"]["space_ref"] != "C1"),
        "{got:?}"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM channel_cards WHERE state = 'settled'")
            .await,
        4
    );
}

fn tool_call<'a>(
    w: &'a W,
    agent: Uuid,
    conversation: Uuid,
    turn: Option<Uuid>,
    tool: &'a str,
    args: Value,
) -> impl std::future::Future<Output = Value> + 'a {
    use aurora_api::domains::tools::{ToolCallContext, ToolContext, registry};
    let ctx = ToolCallContext {
        agent: ToolContext {
            pool: w.h.pool().clone(),
            agent_id: agent,
            workspace_id: w.ws,
            org_id: w.org,
        },
        conversation_id: conversation,
        turn_id: turn,
        call_id: Uuid::now_v7().to_string(),
        state: w.h.state.clone(),
    };
    async move {
        let r = registry()
            .call(&ctx, tool, args, Duration::from_secs(30))
            .await;
        serde_json::to_value(&r).unwrap()
    }
}

/// From a turn with no door, "here" is a channel like any other once it is closed: refused
/// before anything is held, and not read. While it is open, it is the conversation's own thread
/// as before: no approval, whatever the agent's proactive setting.
#[tokio::test]
async fn send_here_from_a_turn_with_no_door_is_refused_in_a_closed_space() {
    let w = world().await;
    let (a, conversation) = answered_thread(&w).await;
    sqlx::query("UPDATE agents SET proactive_messaging = 'off' WHERE id = $1")
        .bind(a)
        .execute(w.h.pool())
        .await
        .unwrap();
    let turn = doorless_turn(&w, conversation, "system").await;
    let open = [("C1", "general", Some(3))];
    let here = json!({"to": "here", "text": "from the watch"});
    let v = with_platform(
        &w,
        &open,
        tool_call(
            &w,
            a,
            conversation,
            Some(turn),
            "send_message",
            here.clone(),
        ),
    )
    .await;
    assert_eq!(v["content"][0]["value"]["status"], "sent", "{v}");

    rule(&w, "instance", None, None, None, w.integ, "C1", "deny").await;
    let before = w.ops("message.post").await.len();
    for proactive in ["off", "ask", "allow"] {
        sqlx::query("UPDATE agents SET proactive_messaging = $2 WHERE id = $1")
            .bind(a)
            .bind(proactive)
            .execute(w.h.pool())
            .await
            .unwrap();
        let v = with_platform(
            &w,
            &open,
            tool_call(
                &w,
                a,
                conversation,
                Some(turn),
                "send_message",
                here.clone(),
            ),
        )
        .await;
        assert_eq!(v["error"]["code"], "space_closed", "{proactive}: {v}");
        assert_eq!(
            v["error"]["message"], "Aurora does not post in ~c: it is on a deny list.",
            "{proactive}: {v}"
        );
    }
    let v = with_platform(
        &w,
        &open,
        tool_call(
            &w,
            a,
            conversation,
            Some(turn),
            "read_conversation",
            json!({}),
        ),
    )
    .await;
    assert_eq!(v["error"]["code"], "space_closed", "{v}");
    assert_eq!(w.ops("message.post").await.len(), before);
    assert_eq!(w.count("SELECT count(*) FROM action_approvals").await, 0);
}

/// An agent cannot put new text into its own message in a space that has closed; removing the
/// message stays possible.
#[tokio::test]
async fn an_own_message_in_a_closed_space_can_be_deleted_but_not_edited() {
    let (w, a, at) = outbound("allow").await;
    let id = format!("{}:space:C_OK", w.integ);
    let sent = with_platform(
        &w,
        &OUTBOUND,
        m::send_message(&w.h.state, a, &at, send_args(&id, "e1")),
    )
    .await
    .unwrap();
    let message = sent["message_id"].as_str().unwrap().to_owned();
    delivered(&w, &OUTBOUND).await;
    let edit = json!({"message_id": message, "text": "new words"});
    let v = with_platform(
        &w,
        &OUTBOUND,
        tool_call(
            &w,
            a,
            at.conversation_id,
            None,
            "edit_my_message",
            edit.clone(),
        ),
    )
    .await;
    assert_eq!(v["ok"], true, "open: {v}");
    delivered(&w, &OUTBOUND).await;

    rule(&w, "instance", None, None, None, w.integ, "C_OK", "deny").await;
    let updates = w.ops("message.update").await.len();
    let v = with_platform(
        &w,
        &OUTBOUND,
        tool_call(&w, a, at.conversation_id, None, "edit_my_message", edit),
    )
    .await;
    assert_eq!(v["error"]["code"], "space_closed", "{v}");
    assert_eq!(
        v["error"]["message"], "Aurora does not post in ~c: it is on a deny list.",
        "{v}"
    );
    assert_eq!(w.ops("message.update").await.len(), updates);
    assert_eq!(w.count("SELECT count(*) FROM action_approvals").await, 0);

    let v = tool_call(
        &w,
        a,
        at.conversation_id,
        None,
        "delete_my_message",
        json!({"message_id": message}),
    )
    .await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(w.ops("message.delete").await.len(), 1);
}

// ------------------------------------------------------------------ labels follow the kind

/// (P6-CHL-1 security review, finding 2) What an event says a space is now replaces what an
/// entry stored when it was made.
#[tokio::test]
async fn an_events_space_kind_replaces_an_entrys_stored_one() {
    let w = world().await;
    rule(&w, "instance", None, None, None, w.integ, "C1", "deny").await;
    rule(&w, "org", Some(w.org), None, None, w.integ, "C1", "deny").await;
    let stored = || async {
        sqlx::query_as::<_, (String, String)>(
            "SELECT space_kind, space_label FROM channel_space_rules WHERE space_ref = 'C1'
              ORDER BY level",
        )
        .fetch_all(w.h.pool())
        .await
        .unwrap()
    };
    let mut p = mention_in("C1", 3, "U1", "now private");
    p["space"]["kind"] = json!("private");
    p["space"]["label"] = json!("war-room");
    w.post(w.integ, "k1", p).await;
    assert_eq!(
        stored().await,
        vec![("private".into(), "war-room".into()); 2]
    );
    // An event tried again describes the space as it was: it replaces nothing.
    let mut old = mention_in("C1", 3, "U1", "said while public");
    old["space"]["label"] = json!("war-room-before");
    w.send(w.integ, "k-old", "message.posted", old).await;
    sqlx::query("UPDATE channel_inbox SET attempts = 1 WHERE event_id = 'k-old'")
        .execute(w.h.pool())
        .await
        .unwrap();
    w.run().await;
    assert_eq!(w.outcome("k-old").await["reason"], "space_closed");
    assert_eq!(
        stored().await,
        vec![("private".into(), "war-room".into()); 2]
    );
    // Toward private it applies on any attempt: a first attempt that failed must not leave a
    // converted channel's label readable.
    sqlx::query(
        "UPDATE channel_space_rules SET space_kind = 'channel', space_label = 'public-name'",
    )
    .execute(w.h.pool())
    .await
    .unwrap();
    let mut again = mention_in("C1", 3, "U1", "private, tried again");
    again["space"]["kind"] = json!("private");
    again["space"]["label"] = json!("war-room");
    w.send(w.integ, "k-again", "message.posted", again).await;
    sqlx::query("UPDATE channel_inbox SET attempts = 1 WHERE event_id = 'k-again'")
        .execute(w.h.pool())
        .await
        .unwrap();
    w.run().await;
    assert_eq!(
        stored().await,
        vec![("private".into(), "war-room".into()); 2]
    );
    // And back to public, from a command.
    let mut c = command_in("C1", 3, "help", "");
    c["space"]["label"] = json!("open-room");
    w.send(w.integ, "k2", "command.invoked", c).await;
    w.run().await;
    assert_eq!(
        stored().await,
        vec![("channel".into(), "open-room".into()); 2]
    );
}
