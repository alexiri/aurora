#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-CHL-1 (docs/13 §5.15; C-1223..C-1225; SEC-184 (1), (3), (5); 18 §Channel lists): the
//! channel allow and deny entries and member limits at three levels, the picker, the effective
//! rule and `space_open` against the database. The world is `channels_mgmt`'s organization A
//! (with the `channels_instance` organization B beside it).

use crate::channels_instance::{B, instance, org_b};
use crate::channels_mgmt::{Conn, W, plane};
use crate::common::*;
use aurora_api::domains::channels::space_rules::{
    Closed, ClosedReason, Levels, RuleLevel, SpaceFacts, space_open,
};
use aurora_protocol::connector::SpaceKind;
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

fn bot_spaces() -> [Value; 6] {
    [
        json!({"ref": "C1", "kind": "channel", "label": "town", "member_count": 150}),
        json!({"ref": "C2", "kind": "channel", "label": "dev"}),
        json!({"ref": "P1", "kind": "private", "label": "secret-plans", "member_count": 5}),
        json!({"ref": "P2", "kind": "private", "label": "secret-other", "member_count": 7}),
        json!({"ref": "D1", "kind": "dm", "label": "dm"}),
        json!({"ref": "G1", "kind": "group_dm", "label": "group"}),
    ]
}

/// A public channel only an agent's own bot is in: `space.info` knows it, the shared bot's
/// `spaces.list` does not.
const DEDICATED_ONLY: &str = "CD";

/// The bot's spaces. C1 is a big public channel, C2 a public one whose count the platform does
/// not send; P1 and P2 are private (P1's member is `U-member`, P2's is `U-other`); D1 is a
/// direct and G1 a group conversation. `space.info` knows the same spaces, and
/// [`DEDICATED_ONLY`].
fn platform(op: &Value) -> Value {
    match op["kind"].as_str().unwrap() {
        "space.info" => {
            let want = &op["payload"]["space_ref"];
            let dedicated = json!({"ref": DEDICATED_ONLY, "kind": "channel", "label": "theirs"});
            match bot_spaces()
                .into_iter()
                .chain([dedicated])
                .find(|s| &s["ref"] == want)
            {
                Some(space) => json!({"outcome": "ok", "data": {"space": space}}),
                None => json!({"outcome": "error",
                               "error": {"code": "not_found", "message": "no such space"}}),
            }
        }
        "spaces.list" => {
            let q = op["payload"]["query"].as_str().map(str::to_lowercase);
            let limit = op["payload"]["limit"].as_u64().unwrap() as usize;
            let spaces: Vec<Value> = bot_spaces()
                .into_iter()
                .filter(|s| {
                    q.as_ref()
                        .is_none_or(|q| s["label"].as_str().unwrap().contains(q.as_str()))
                })
                .take(limit)
                .collect();
            json!({"outcome": "ok", "data": {"spaces": spaces}})
        }
        "space.members" => {
            let user = |r: &str| {
                json!({"ref": r, "display_name": r, "handle": r, "email_verified": false,
                       "is_bot": false})
            };
            let members = match op["payload"]["space_ref"].as_str().unwrap() {
                "P2" => vec![user("U-other")],
                _ => vec![user("U-member")],
            };
            json!({"outcome": "ok", "data": {"users": members}})
        }
        _ => json!({"outcome": "ok", "data": {"message_ref": "m1", "thread_ref": "m1"}}),
    }
}

async fn serve_forever(w: &W, c: &Conn) {
    loop {
        w.serve(c, 1000, platform).await;
    }
}

/// A call during which the platform answers whatever the core asks it.
async fn call(w: &W, who: &str, m: Method, path: &str, body: Option<Value>) -> (u16, Value) {
    tokio::select! {
        r = w.call(who, m, path, body) => r,
        () = serve_forever(w, &w.fake) => unreachable!(),
    }
}

async fn get(w: &W, who: &str, path: &str) -> (u16, Value) {
    call(w, who, Method::GET, path, None).await
}

async fn post(w: &W, who: &str, path: &str, body: Value) -> (u16, Value) {
    call(w, who, Method::POST, path, Some(body)).await
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or_default()
}

fn id_of(v: &Value) -> Uuid {
    v["id"].as_str().unwrap().parse().unwrap()
}

fn entry(integ: Uuid, space: &str, effect: &str) -> Value {
    json!({"integration_id": integ, "space_ref": space, "effect": effect})
}

const ADMIN_RULES: &str = "/v1/admin/channel-space-rules";

fn org_rules(org: Uuid) -> String {
    format!("/v1/orgs/{org}/channel-space-rules")
}

fn ws_rules(ws: Uuid) -> String {
    format!("/v1/workspaces/{ws}/channel-space-rules")
}

fn agent_rules(agent: Uuid) -> String {
    format!("/v1/agents/{agent}/channel-space-rules")
}

/// The chat account `platform_user` is `user`'s.
async fn link(w: &W, integ: Uuid, user: Uuid, platform_user: &str) {
    sqlx::query(
        "INSERT INTO user_links (id, integration_id, platform_user_ref, user_id, method)
         VALUES ($1, $2, $3, $4, 'admin')",
    )
    .bind(Uuid::now_v7())
    .bind(integ)
    .bind(platform_user)
    .bind(user)
    .execute(w.h.pool())
    .await
    .unwrap();
}

async fn user_id(w: &W, email: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(email)
        .fetch_one(w.h.pool())
        .await
        .unwrap()
}

/// An organization API key of the instance administrator, made an admin of organization A.
async fn root_org_key(w: &W) -> String {
    let root = user_id(w, "root@x.io").await;
    w.h.member(w.org, root, "admin", "active").await;
    w.h.api_key(root, w.org, None, false).await.1
}

/// An org owner who is bound to no workspace: an administrator without own access.
async fn org_admin_session(w: &W, email: &str) -> (Uuid, String) {
    let user = w.h.user(email, false).await;
    w.h.member(w.org, user, "admin", "active").await;
    (user, cookie(&w.h.good_session(user).await.1))
}

/// Rows written without the platform, for lists the test does not make through the API.
#[allow(clippy::too_many_arguments)]
async fn row(
    w: &W,
    level: &str,
    org: Option<Uuid>,
    ws: Option<Uuid>,
    integ: Uuid,
    space: &str,
    kind: &str,
    effect: &str,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO channel_space_rules (id, level, org_id, workspace_id, integration_id,
             space_ref, space_label, space_kind, effect)
         VALUES ($1, $2, $3, $4, $5, $6, 'label-' || $6, $7, $8)",
    )
    .bind(id)
    .bind(level)
    .bind(org)
    .bind(ws)
    .bind(integ)
    .bind(space)
    .bind(kind)
    .bind(effect)
    .execute(w.h.pool())
    .await
    .unwrap();
    id
}

/// An entry of an agent's own list, written without the platform.
async fn agent_row(w: &W, agent: Uuid, integ: Uuid, space: &str, kind: &str, effect: &str) {
    sqlx::query(
        "INSERT INTO channel_space_rules (id, level, org_id, workspace_id, agent_id,
             integration_id, space_ref, space_label, space_kind, effect)
         SELECT $1, 'agent', org_id, workspace_id, id, $3, $4, 'label-' || $4, $5, $6
           FROM agents WHERE id = $2",
    )
    .bind(Uuid::now_v7())
    .bind(agent)
    .bind(integ)
    .bind(space)
    .bind(kind)
    .bind(effect)
    .execute(w.h.pool())
    .await
    .unwrap();
}

/// Posting the private channel `space` is answered exactly as posting one the bot is not in.
async fn refused_as_unknown(w: &W, who: &str, url: &str, integ: Uuid, space: &str) {
    let (s, unknown) = post(w, who, url, entry(integ, "C9", "deny")).await;
    assert_eq!(
        (s, code(&unknown)),
        (422, "space_not_listable"),
        "{unknown}"
    );
    let (s, v) = post(w, who, url, entry(integ, space, "deny")).await;
    assert_eq!(s, 422, "{space}: {v}");
    for field in ["code", "message", "details"] {
        assert_eq!(v["error"][field], unknown["error"][field], "{space}: {v}");
    }
}

fn items(v: &Value) -> &Vec<Value> {
    v["items"].as_array().unwrap()
}

fn refs(v: &Value) -> Vec<&str> {
    items(v)
        .iter()
        .map(|i| i["space_ref"].as_str().unwrap())
        .collect()
}

fn label_of<'a>(v: &'a Value, space: &str) -> &'a Value {
    &items(v).iter().find(|i| i["space_ref"] == space).unwrap()["space_label"]
}

// ------------------------------------------------------------------ authorization

#[tokio::test]
async fn each_level_is_read_and_edited_by_its_own_editors() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let integ = instance(&w, "T1", json!({})).await;
    let (_, admin_only) = org_admin_session(&w, "admin-only@x.io").await;
    let root_key = root_org_key(&w).await;

    // Instance: instance admins, by session.
    for (who, want) in [
        (&w.root, 200),
        (&w.owner, 403),
        (&w.admin, 403),
        (&w.wsowner, 403),
    ] {
        let (s, v) = get(&w, who, ADMIN_RULES).await;
        assert_eq!(s, want, "{v}");
        let (s, v) = w
            .call(
                who,
                Method::DELETE,
                &format!("{ADMIN_RULES}/{}", Uuid::now_v7()),
                None,
            )
            .await;
        assert_eq!(s, if want == 200 { 404 } else { 403 }, "{v}");
    }
    let auth = bearer(&root_key);
    let (s, _, v) =
        w.h.send(
            Method::GET,
            ADMIN_RULES,
            &[("authorization", auth.as_str())],
            None,
        )
        .await;
    assert_eq!(s, 403, "an API key is not the instance admin: {v}");

    // Organization: its owners and admins.
    let url = org_rules(w.org);
    for (who, want) in [
        (&w.owner, 200),
        (&w.admin, 200),
        (&admin_only, 200),
        (&w.wsowner, 403),
        (&w.wsmember, 403),
        (&w.plain, 403),
        (&w.outsider, 404),
        (&b.owner, 404),
    ] {
        let (s, v) = get(&w, who, &url).await;
        assert_eq!(s, want, "GET {v}");
        let (s, v) = w
            .call(
                who,
                Method::DELETE,
                &format!("{url}/{}", Uuid::now_v7()),
                None,
            )
            .await;
        assert_eq!(s, if want == 200 { 404 } else { want }, "DELETE {v}");
        if want != 200 {
            let (s, v) = w
                .call(who, Method::POST, &url, Some(entry(integ, "C1", "deny")))
                .await;
            assert_eq!(s, want, "POST {v}");
        }
    }

    // Workspace and agent: owners of the workspace in their own right; an organization admin
    // without own access is not one.
    let agent = w.agent("a1").await;
    for url in [ws_rules(w.ws), agent_rules(agent)] {
        for (who, want) in [
            (&w.wsowner, 200),
            (&w.owner, 200),
            (&admin_only, 403),
            (&w.admin, 403),
            (&w.wsmember, 403),
            (&w.plain, 404),
            (&w.outsider, 404),
            (&b.owner, 404),
        ] {
            let (s, v) = get(&w, who, &url).await;
            assert_eq!(s, want, "GET {url} {v}");
            let (s, v) = w
                .call(
                    who,
                    Method::DELETE,
                    &format!("{url}/{}", Uuid::now_v7()),
                    None,
                )
                .await;
            assert_eq!(s, if want == 200 { 404 } else { want }, "DELETE {url} {v}");
            if want != 200 {
                let (s, v) = w
                    .call(who, Method::POST, &url, Some(entry(integ, "C1", "deny")))
                    .await;
                assert_eq!(s, want, "POST {url} {v}");
            }
        }
    }
    // Nothing was written by any refused call.
    assert_eq!(w.count("SELECT count(*) FROM channel_space_rules").await, 0);
}

// ------------------------------------------------------------------ create, list, delete

#[tokio::test]
async fn an_entry_takes_its_label_and_kind_from_the_platform_and_is_audited() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    let url = org_rules(w.org);
    let (s, v) = post(&w, &w.admin, &url, entry(integ, "C1", "deny")).await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["level"], "org");
    assert_eq!(v["integration_id"], json!(integ));
    assert_eq!(v["integration_label"], "Tenant T1");
    assert_eq!(v["space_ref"], "C1");
    assert_eq!(v["space_label"], "town");
    assert_eq!(v["space_kind"], "channel");
    assert_eq!(v["effect"], "deny");
    assert_eq!(v["created_by_label"], "U");
    let id = id_of(&v);

    // The same space at the same level: change is delete and create.
    let (s, v) = post(&w, &w.owner, &url, entry(integ, "C1", "allow")).await;
    assert_eq!((s, code(&v)), (409, "already_listed"), "{v}");
    assert_eq!(v["error"]["details"]["id"], json!(id), "{v}");
    // Another level's list is another list.
    let (s, v) = post(&w, &w.wsowner, &ws_rules(w.ws), entry(integ, "C1", "allow")).await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["level"], "workspace");
    let ws_entry = id_of(&v);
    let (s, v) = post(&w, &w.root, ADMIN_RULES, entry(integ, "C2", "allow")).await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["level"], "instance");
    let instance_entry = id_of(&v);

    // Each list holds its own level's entries, filtered by integration on request.
    let (_, v) = get(&w, &w.admin, &url).await;
    assert_eq!(refs(&v), ["C1"], "{v}");
    assert!(v["next_cursor"].is_null(), "{v}");
    let (_, v) = get(
        &w,
        &w.admin,
        &format!("{url}?integration_id={}", Uuid::now_v7()),
    )
    .await;
    assert!(items(&v).is_empty(), "{v}");
    let (_, v) = get(&w, &w.root, ADMIN_RULES).await;
    assert_eq!(refs(&v), ["C2"], "{v}");

    // One level's route deletes that level's entries only.
    for (who, path) in [
        (&w.admin, format!("{url}/{ws_entry}")),
        (&w.admin, format!("{url}/{instance_entry}")),
        (&w.wsowner, format!("{}/{id}", ws_rules(w.ws))),
        (&w.root, format!("{ADMIN_RULES}/{id}")),
    ] {
        let (s, v) = w.call(who, Method::DELETE, &path, None).await;
        assert_eq!(s, 404, "{path}: {v}");
    }
    assert_eq!(w.count("SELECT count(*) FROM channel_space_rules").await, 3);
    for (who, path) in [
        (&w.admin, format!("{url}/{id}")),
        (&w.wsowner, format!("{}/{ws_entry}", ws_rules(w.ws))),
        (&w.root, format!("{ADMIN_RULES}/{instance_entry}")),
    ] {
        let (s, v) = w.call(who, Method::DELETE, &path, None).await;
        assert_eq!(s, 204, "{path}: {v}");
    }
    assert_eq!(w.count("SELECT count(*) FROM channel_space_rules").await, 0);

    // The rows are in the level's log, with what the entry said.
    for action in ["channel_space_rule.create", "channel_space_rule.delete"] {
        w.h.wait_audit_rows(action, None, 3).await;
        assert_eq!(w.h.audit_rows(action, None).await, 3, "{action}");
    }
    let rows: Vec<(Option<Uuid>, Option<Uuid>, Value)> = sqlx::query_as(
        "SELECT org_id, workspace_id, metadata FROM audit_log
          WHERE action = 'channel_space_rule.create' ORDER BY metadata->>'level'",
    )
    .fetch_all(w.h.pool())
    .await
    .unwrap();
    assert_eq!(
        rows.iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(),
        [(None, None), (Some(w.org), None), (Some(w.org), Some(w.ws))]
    );
    assert_eq!(
        rows[1].2,
        json!({"level": "org", "integration_id": integ, "space_ref": "C1",
               "space_kind": "channel", "space_label": "town", "effect": "deny"})
    );
}

/// An audit log is read by people who may not see the channel (every organization owner and
/// admin; a workspace's owners): a private channel is named there by ref and kind only.
#[tokio::test]
async fn audit_rows_never_carry_a_private_channels_label() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    link(&w, integ, w.users.wsowner, "U-member").await;
    let url = ws_rules(w.ws);
    let (s, v) = post(&w, &w.wsowner, &url, entry(integ, "P1", "deny")).await;
    assert_eq!(s, 201, "{v}");
    let id = id_of(&v);
    let (s, v) = w
        .call(&w.wsowner, Method::DELETE, &format!("{url}/{id}"), None)
        .await;
    assert_eq!(s, 204, "{v}");
    for action in ["channel_space_rule.create", "channel_space_rule.delete"] {
        w.h.wait_audit_rows(action, Some(id), 1).await;
        let metadata: Value =
            sqlx::query_scalar("SELECT metadata FROM audit_log WHERE action = $1")
                .bind(action)
                .fetch_one(w.h.pool())
                .await
                .unwrap();
        assert_eq!(
            metadata,
            json!({"level": "workspace", "integration_id": integ, "space_ref": "P1",
                   "space_kind": "private", "effect": "deny"}),
            "{action}"
        );
    }
    assert_eq!(
        w.count("SELECT count(*) FROM audit_log WHERE metadata::text LIKE '%secret-plans%'")
            .await,
        0
    );
}

#[tokio::test]
async fn only_a_listable_space_of_a_serving_integration_can_be_listed() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let integ = instance(&w, "T1", json!({})).await;
    let url = org_rules(w.org);
    // A direct and a group conversation, and a space the bot is not in.
    for space in ["D1", "G1", "C9"] {
        for (who, path) in [(&w.admin, url.as_str()), (&w.root, ADMIN_RULES)] {
            let (s, v) = post(&w, who, path, entry(integ, space, "deny")).await;
            assert_eq!((s, code(&v)), (422, "space_not_listable"), "{space}: {v}");
        }
    }
    // Bad input.
    for body in [
        entry(integ, "", "deny"),
        entry(integ, &"x".repeat(257), "deny"),
        entry(integ, "C1", "block"),
    ] {
        let (s, v) = w.call(&w.admin, Method::POST, &url, Some(body)).await;
        assert!(s == 400 || s == 422, "{v}");
    }
    let (s, v) = post(&w, &w.admin, &url, entry(Uuid::now_v7(), "C1", "deny")).await;
    assert_eq!((s, code(&v)), (404, "integration_not_found"), "{v}");

    // An instance integration that does not serve the organization: not offered, or switched off
    // by the organization.
    sqlx::query("UPDATE channel_integrations SET serves = 'selected' WHERE id = $1")
        .bind(integ)
        .execute(w.h.pool())
        .await
        .unwrap();
    for (who, path) in [(&w.admin, url.clone()), (&w.wsowner, ws_rules(w.ws))] {
        let (s, v) = w
            .call(who, Method::POST, &path, Some(entry(integ, "C1", "deny")))
            .await;
        assert_eq!((s, code(&v)), (422, "integration_not_served"), "{v}");
    }
    sqlx::query("UPDATE channel_integrations SET serves = 'all' WHERE id = $1")
        .bind(integ)
        .execute(w.h.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO channel_integration_orgs (integration_id, org_id, switched_off)
         VALUES ($1, $2, true)",
    )
    .bind(integ)
    .bind(w.org)
    .execute(w.h.pool())
    .await
    .unwrap();
    let (s, v) = w
        .call(
            &w.admin,
            Method::POST,
            &url,
            Some(entry(integ, "C1", "deny")),
        )
        .await;
    assert_eq!((s, code(&v)), (422, "integration_not_served"), "{v}");
    // The instance's own list does not depend on any organization.
    let (s, v) = post(&w, &w.root, ADMIN_RULES, entry(integ, "C1", "deny")).await;
    assert_eq!(s, 201, "{v}");

    // Another organization's own integration is as a missing one.
    let own = w.integration(&w.fake, "T2").await;
    let (s, v) = w
        .call(
            &b.owner,
            Method::POST,
            &org_rules(b.org),
            Some(entry(own, "C1", "deny")),
        )
        .await;
    assert_eq!((s, code(&v)), (404, "integration_not_found"), "{v}");
    assert_eq!(w.count("SELECT count(*) FROM channel_space_rules").await, 1);
}

#[tokio::test]
async fn a_private_channel_can_be_listed_only_by_its_members_whatever_their_role() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    let url = org_rules(w.org);
    // No linked chat account: public channels need none, private ones do.
    let (s, v) = post(&w, &w.admin, &url, entry(integ, "C1", "deny")).await;
    assert_eq!(s, 201, "{v}");
    let (s, v) = post(&w, &w.admin, &url, entry(integ, "P1", "deny")).await;
    assert_eq!((s, code(&v)), (409, "link_required"), "{v}");
    // A member lists theirs; a private channel they are not in reads as one that cannot be
    // listed.
    link(&w, integ, user_id(&w, "adm@x.io").await, "U-member").await;
    let (s, v) = post(&w, &w.admin, &url, entry(integ, "P2", "deny")).await;
    assert_eq!((s, code(&v)), (422, "space_not_listable"), "{v}");
    let (s, v) = post(&w, &w.admin, &url, entry(integ, "P1", "deny")).await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["space_kind"], "private");
    assert_eq!(v["space_label"], "secret-plans");
    // The same for the instance admin, and for the admins of an organization's own
    // integration (D-539): without a chat account, then with one that is not in the channel,
    // then as a member.
    let own = w.integration(&w.fake, "T2").await;
    for (who, email, integration, list) in [
        (&w.root, "root@x.io", integ, ADMIN_RULES),
        (&w.owner, "owner@x.io", own, url.as_str()),
    ] {
        let user = user_id(&w, email).await;
        let (s, v) = post(&w, who, list, entry(integration, "P2", "deny")).await;
        assert_eq!((s, code(&v)), (409, "link_required"), "{email}: {v}");
        link(&w, integration, user, &format!("U-nobody-{user}")).await;
        refused_as_unknown(&w, who, list, integration, "P2").await;
        link(&w, integration, user, "U-other").await;
        let (s, v) = post(&w, who, list, entry(integration, "P2", "deny")).await;
        assert_eq!(s, 201, "{email}: {v}");
        assert_eq!(v["space_label"], "secret-other", "{v}");
        refused_as_unknown(&w, who, list, integration, "P1").await;
    }
    // Nor does a workspace owner of that organization.
    let (s, v) = post(&w, &w.wsowner, &ws_rules(w.ws), entry(own, "P2", "deny")).await;
    assert_eq!((s, code(&v)), (409, "link_required"), "{v}");
}

#[tokio::test]
async fn a_list_holds_at_most_two_hundred_entries_per_integration() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    let other = instance(&w, "T2", json!({})).await;
    for n in 0..200 {
        row(
            &w,
            "org",
            Some(w.org),
            None,
            integ,
            &format!("X{n}"),
            "channel",
            "deny",
        )
        .await;
    }
    let url = org_rules(w.org);
    let (s, v) = post(&w, &w.admin, &url, entry(integ, "C1", "deny")).await;
    assert_eq!((s, code(&v)), (422, "too_many_entries"), "{v}");
    // Another integration's list, and another level's, have their own room.
    let (s, v) = post(&w, &w.admin, &url, entry(other, "C1", "deny")).await;
    assert_eq!(s, 201, "{v}");
    let (s, v) = post(&w, &w.wsowner, &ws_rules(w.ws), entry(integ, "C1", "deny")).await;
    assert_eq!(s, 201, "{v}");
    // Paging reaches every entry once.
    let (_, first) = get(
        &w,
        &w.admin,
        &format!("{url}?integration_id={integ}&limit=150"),
    )
    .await;
    assert_eq!(items(&first).len(), 150);
    let cursor = first["next_cursor"].as_str().unwrap();
    let (_, second) = get(
        &w,
        &w.admin,
        &format!("{url}?integration_id={integ}&limit=150&cursor={cursor}"),
    )
    .await;
    assert_eq!(items(&second).len(), 50);
}

#[tokio::test]
async fn a_silent_connector_adds_nothing() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    let (s, v) = w
        .call(
            &w.root,
            Method::POST,
            ADMIN_RULES,
            Some(entry(integ, "C1", "deny")),
        )
        .await;
    assert_eq!((s, code(&v)), (503, "connector_unavailable"), "{v}");
    assert_eq!(w.count("SELECT count(*) FROM channel_space_rules").await, 0);
}

/// The lists' editors choose among the **shared** bot's channels. `space.info` also answers for
/// a channel only an agent's own bot is in, which would let an editor find out where another
/// organization's bot is: such a channel is not listable, like one no bot is in.
#[tokio::test]
async fn a_channel_only_a_dedicated_bot_is_in_cannot_be_listed() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    link(&w, integ, w.users.wsowner, "U-member").await;
    for (who, path) in [
        (&w.root, ADMIN_RULES.to_owned()),
        (&w.admin, org_rules(w.org)),
        (&w.wsowner, ws_rules(w.ws)),
    ] {
        for space in [DEDICATED_ONLY, "C9"] {
            let (s, v) = post(&w, who, &path, entry(integ, space, "deny")).await;
            assert_eq!((s, code(&v)), (422, "space_not_listable"), "{space}: {v}");
        }
    }
    assert_eq!(w.count("SELECT count(*) FROM channel_space_rules").await, 0);
}

/// P6-CHL-1's security review, finding 2: an entry's stored kind decides who reads its label,
/// so it follows what the platform says the space is now: here a channel listed while public
/// and then reported private.
#[tokio::test]
async fn a_channel_made_private_hides_its_label_from_a_non_member() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    let url = org_rules(w.org);
    let (s, v) = post(&w, &w.admin, &url, entry(integ, "C1", "deny")).await;
    assert_eq!(s, 201, "{v}");
    let (_, other) = org_admin_session(&w, "admin2@x.io").await;
    let (_, v) = get(&w, &other, &url).await;
    assert_eq!(label_of(&v, "C1"), "town", "{v}");

    // An event reports the channel as private now.
    let (s, _, v) = plane(
        &w.h,
        &w.fake.tok,
        Some(w.fake.replica),
        Method::POST,
        "/events",
        Some(json!({"events": [{
        "event_id": "converted", "integration_id": integ, "kind": "message.posted",
        "occurred_at": "2026-12-01T00:00:00Z",
        "payload": {
            "space": {"ref": "C1", "kind": "private", "label": "town-private",
                      "member_count": 3},
            "message_ref": "m1",
            "author": {"ref": "U-someone", "kind": "person", "display_name": "S"},
            "text": "hello", "bot_mentioned": false, "addressed_bot_ref": "B1"
        }}]})),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    aurora_api::domains::connectors::inbox::process_batch(
        &w.h.state,
        &aurora_api::domains::channels::inbox::handlers(),
    )
    .await
    .unwrap();

    let (_, v) = get(&w, &other, &url).await;
    assert_eq!(label_of(&v, "C1"), &Value::Null, "{v}");
    assert_eq!(items(&v)[0]["space_kind"], "private", "{v}");
    assert!(!v.to_string().contains("town"), "{v}");
}

// ------------------------------------------------------------------ the agent level (D-536)

#[tokio::test]
async fn an_agent_has_its_own_list_logged_with_its_workspace() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    let agent = w.agent("a1").await;
    let other = w.agent("a2").await;
    let url = agent_rules(agent);
    let (s, v) = post(&w, &w.wsowner, &url, entry(integ, "C1", "allow")).await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["level"], "agent");
    assert_eq!(v["space_label"], "town");
    let id = id_of(&v);
    let (s, v) = post(&w, &w.wsowner, &url, entry(integ, "C1", "deny")).await;
    assert_eq!((s, code(&v)), (409, "already_listed"), "{v}");
    // Another agent's list, and the workspace's, are other lists.
    for (_, path) in [(0, agent_rules(other)), (1, ws_rules(w.ws))] {
        let (_, v) = get(&w, &w.wsowner, &path).await;
        assert!(items(&v).is_empty(), "{path}: {v}");
        let (s, v) = w
            .call(&w.wsowner, Method::DELETE, &format!("{path}/{id}"), None)
            .await;
        assert_eq!(s, 404, "{path}: {v}");
    }
    let (_, v) = get(&w, &w.wsowner, &url).await;
    assert_eq!(refs(&v), ["C1"], "{v}");
    let (s, v) = w
        .call(&w.wsowner, Method::DELETE, &format!("{url}/{id}"), None)
        .await;
    assert_eq!(s, 204, "{v}");
    for action in ["channel_space_rule.create", "channel_space_rule.delete"] {
        w.h.wait_audit_rows(action, Some(id), 1).await;
        let row: (Option<Uuid>, Option<Uuid>, Value) = sqlx::query_as(
            "SELECT org_id, workspace_id, metadata FROM audit_log WHERE action = $1",
        )
        .bind(action)
        .fetch_one(w.h.pool())
        .await
        .unwrap();
        assert_eq!((row.0, row.1), (Some(w.org), Some(w.ws)), "{action}");
        assert_eq!(row.2["level"], "agent", "{action}");
        assert_eq!(row.2["agent_id"], json!(agent), "{action}");
    }
    // An instance integration that does not serve the agent's organization.
    sqlx::query("UPDATE channel_integrations SET serves = 'selected' WHERE id = $1")
        .bind(integ)
        .execute(w.h.pool())
        .await
        .unwrap();
    let (s, v) = w
        .call(
            &w.wsowner,
            Method::POST,
            &url,
            Some(entry(integ, "C1", "deny")),
        )
        .await;
    assert_eq!((s, code(&v)), (422, "integration_not_served"), "{v}");
}

#[tokio::test]
async fn an_agents_limit_only_tightens_its_workspaces_and_is_its_owners_to_set() {
    let w = W::new().await;
    let agent = w.agent("a1").await;
    let url = format!("/v1/agents/{agent}");
    let patch = |who: &str, body: Value| {
        let (w, url, who) = (&w, url.clone(), who.to_owned());
        async move { w.call(&who, Method::PATCH, &url, Some(body)).await }
    };
    let view = || async {
        let (s, v) = get(&w, &w.wsowner, &url).await;
        assert_eq!(s, 200, "{v}");
        (
            v["channel_max_members"].clone(),
            v["effective_channel_max_members"].clone(),
        )
    };
    assert_eq!(view().await, (Value::Null, at(100, "instance")));
    assert_eq!(set_ws_limit(&w, &w.wsowner, json!(50)).await.0, 200);

    let (s, v) = patch(&w.wsowner, json!({"channel_max_members": 51})).await;
    assert_eq!((s, code(&v)), (422, "channel_limit_above_ceiling"), "{v}");
    assert_eq!(
        v["error"]["details"],
        json!({"ceiling": 50, "level": "workspace"}),
        "{v}"
    );
    assert_eq!(
        patch(&w.wsowner, json!({"channel_max_members": 1})).await.0,
        400
    );
    let (s, v) = patch(&w.wsowner, json!({"channel_max_members": 20})).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["channel_max_members"], 20);
    assert_eq!(v["effective_channel_max_members"], at(20, "agent"), "{v}");

    // A member may rename an agent but not change where it answers, and a refused request
    // changes nothing at all.
    let (_, admin_only) = org_admin_session(&w, "admin-only@x.io").await;
    for (who, want) in [(&w.wsmember, 403), (&admin_only, 403), (&w.plain, 404)] {
        let (s, v) = patch(who, json!({"name": "x", "channel_max_members": null})).await;
        assert_eq!(s, want, "{v}");
    }
    let (s, v) = patch(&w.wsmember, json!({"name": "renamed"})).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(view().await, (json!(20), at(20, "agent")));
    let (s, v) = patch(&w.wsowner, json!({"name": "y", "channel_max_members": 60})).await;
    assert_eq!((s, code(&v)), (422, "channel_limit_above_ceiling"), "{v}");
    let (_, v) = get(&w, &w.wsowner, &url).await;
    assert_eq!(v["name"], "renamed", "{v}");

    // The workspace tightens below the agent: clamped, the stored value kept.
    assert_eq!(set_ws_limit(&w, &w.wsowner, json!(10)).await.0, 200);
    assert_eq!(view().await, (json!(20), at(10, "workspace")));
    let (s, v) = patch(&w.wsowner, json!({"channel_max_members": null})).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(view().await, (Value::Null, at(10, "workspace")));

    let rows: Vec<(Option<Uuid>, Option<Uuid>, String, Value)> = sqlx::query_as(
        "SELECT org_id, workspace_id, target_id, metadata FROM audit_log
          WHERE action = 'channel_limits.update' AND target_kind = 'agent'
          ORDER BY created_at, id",
    )
    .fetch_all(w.h.pool())
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            (
                Some(w.org),
                Some(w.ws),
                agent.to_string(),
                json!({"level": "agent", "before": null, "after": 20})
            ),
            (
                Some(w.org),
                Some(w.ws),
                agent.to_string(),
                json!({"level": "agent", "before": 20, "after": null})
            ),
        ]
    );
}

// ------------------------------------------------------------------ who sees what

#[tokio::test]
async fn a_private_label_is_shown_only_to_who_may_see_the_channel() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    let url = org_rules(w.org);
    link(&w, integ, user_id(&w, "adm@x.io").await, "U-member").await;
    for space in ["C1", "P1"] {
        let (s, v) = post(&w, &w.admin, &url, entry(integ, space, "deny")).await;
        assert_eq!(s, 201, "{v}");
    }
    // The member reads it.
    let (_, v) = get(&w, &w.admin, &url).await;
    assert_eq!(label_of(&v, "P1"), "secret-plans", "{v}");
    // Another admin of the organization, with no chat account, then with one that is not in it.
    let (other, other_c) = org_admin_session(&w, "admin2@x.io").await;
    for linked in [false, true] {
        if linked {
            link(&w, integ, other, "U-nobody").await;
        }
        let (s, v) = get(&w, &other_c, &url).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(label_of(&v, "P1"), &Value::Null, "{v}");
        assert_eq!(label_of(&v, "C1"), "town", "{v}");
        assert!(!v.to_string().contains("secret-plans"), "{v}");
        // The create refusal names no label either.
        let (s, v) = post(&w, &other_c, &url, entry(integ, "P1", "deny")).await;
        assert_eq!((s, code(&v)), (409, "already_listed"), "{v}");
        assert!(!v.to_string().contains("secret-plans"), "{v}");
    }
    // An instance admin is no exception (D-539): without a chat account no private label, with
    // one the labels of the channels it is in.
    for space in ["P1", "P2"] {
        row(&w, "instance", None, None, integ, space, "private", "deny").await;
    }
    let (_, v) = get(&w, &w.root, ADMIN_RULES).await;
    assert_eq!(label_of(&v, "P1"), &Value::Null, "{v}");
    assert_eq!(label_of(&v, "P2"), &Value::Null, "{v}");
    assert!(!v.to_string().contains("label-P"), "{v}");
    link(&w, integ, user_id(&w, "root@x.io").await, "U-other").await;
    let (_, v) = get(&w, &w.root, ADMIN_RULES).await;
    assert_eq!(label_of(&v, "P1"), &Value::Null, "{v}");
    assert_eq!(label_of(&v, "P2"), "label-P2", "{v}");

    // Nor are the admins of the integration's own organization, in a list or in the effective
    // rule.
    let own = w.integration(&w.fake, "T2").await;
    for space in ["P1", "P2"] {
        row(&w, "org", Some(w.org), None, own, space, "private", "deny").await;
    }
    row(
        &w,
        "workspace",
        Some(w.org),
        Some(w.ws),
        own,
        "P2",
        "private",
        "deny",
    )
    .await;
    let own_list = format!("{url}?integration_id={own}");
    let (_, v) = get(&w, &other_c, &own_list).await;
    assert_eq!(label_of(&v, "P1"), &Value::Null, "{v}");
    assert_eq!(label_of(&v, "P2"), &Value::Null, "{v}");
    assert!(!v.to_string().contains("label-P"), "{v}");
    let agent = w.agent("a1").await;
    let effective = format!("/v1/agents/{agent}/channel-rules?integration_id={own}");
    for who in [&w.owner, &w.wsowner] {
        let (s, v) = get(&w, who, &effective).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["entries"].as_array().unwrap().len(), 3, "{v}");
        assert!(!v.to_string().contains("label-P"), "{v}");
        let (_, v) = get(&w, who, &ws_rules(w.ws)).await;
        assert_eq!(label_of(&v, "P2"), &Value::Null, "{v}");
    }
    link(&w, own, other, "U-other").await;
    let (_, v) = get(&w, &other_c, &own_list).await;
    assert_eq!(label_of(&v, "P1"), &Value::Null, "{v}");
    assert_eq!(label_of(&v, "P2"), "label-P2", "{v}");
    link(&w, own, user_id(&w, "owner@x.io").await, "U-member").await;
    let (_, v) = get(&w, &w.owner, &effective).await;
    let labels: Vec<(&str, &Value)> = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["space_ref"].as_str().unwrap(), &e["space_label"]))
        .collect();
    for (space, label) in labels {
        let want = if space == "P1" {
            json!("label-P1")
        } else {
            Value::Null
        };
        assert_eq!(label, &want, "{space}: {v}");
    }
}

async fn membership_questions(w: &W) -> i64 {
    w.count("SELECT count(*) FROM channel_ops WHERE kind = 'space.members'")
        .await
}

/// The platform's answer to "is this person in the channel" is kept for a short while, per
/// person: a second reading asks nothing, and another person gets their own answer.
#[tokio::test]
async fn a_membership_answer_is_reused_for_the_same_person_only() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    link(&w, integ, user_id(&w, "adm@x.io").await, "U-member").await;
    let (other, other_c) = org_admin_session(&w, "admin2@x.io").await;
    link(&w, integ, other, "U-nobody").await;
    row(&w, "org", Some(w.org), None, integ, "P1", "private", "deny").await;
    let url = org_rules(w.org);

    let (_, v) = get(&w, &w.admin, &url).await;
    assert_eq!(label_of(&v, "P1"), "label-P1", "{v}");
    assert_eq!(membership_questions(&w).await, 1);
    // Nobody answers now: the kept answer does.
    let (_, v) = w.call(&w.admin, Method::GET, &url, None).await;
    assert_eq!(label_of(&v, "P1"), "label-P1", "{v}");
    assert_eq!(membership_questions(&w).await, 1);
    // The member's answer is not another person's.
    let (_, v) = get(&w, &other_c, &url).await;
    assert_eq!(label_of(&v, "P1"), &Value::Null, "{v}");
    assert_eq!(membership_questions(&w).await, 2);
    let (_, v) = w.call(&other_c, Method::GET, &url, None).await;
    assert_eq!(label_of(&v, "P1"), &Value::Null, "{v}");
    assert_eq!(membership_questions(&w).await, 2);
    // A person whose chat account is gone is no member, whatever was kept.
    sqlx::query("DELETE FROM user_links WHERE integration_id = $1 AND platform_user_ref = $2")
        .bind(integ)
        .bind("U-member")
        .execute(w.h.pool())
        .await
        .unwrap();
    let (_, v) = w.call(&w.admin, Method::GET, &url, None).await;
    assert_eq!(label_of(&v, "P1"), &Value::Null, "{v}");
}

/// A list with many private channels asks about a few at a time, and stops asking a platform
/// that does not answer: one wait, not one per channel.
#[tokio::test]
async fn membership_questions_are_bounded_and_stop_at_a_silent_platform() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    link(&w, integ, user_id(&w, "adm@x.io").await, "U-member").await;
    for n in 0..20 {
        let space = format!("P{n}");
        row(
            &w,
            "org",
            Some(w.org),
            None,
            integ,
            &space,
            "private",
            "deny",
        )
        .await;
    }
    let started = std::time::Instant::now();
    let (s, v) = w.call(&w.admin, Method::GET, &org_rules(w.org), None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(items(&v).len(), 20);
    assert!(items(&v).iter().all(|i| i["space_label"].is_null()), "{v}");
    assert_eq!(membership_questions(&w).await, 8);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(19),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_label_that_cannot_be_checked_stays_hidden() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    link(&w, integ, user_id(&w, "adm@x.io").await, "U-member").await;
    row(&w, "org", Some(w.org), None, integ, "P1", "private", "deny").await;
    // Nobody answers the membership question.
    let (s, v) = w.call(&w.admin, Method::GET, &org_rules(w.org), None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(label_of(&v, "P1"), &Value::Null, "{v}");
}

#[tokio::test]
async fn an_organization_cannot_read_or_remove_anothers_entries() {
    let w = W::new().await;
    let b: B = org_b(&w).await;
    let integ = instance(&w, "T1", json!({})).await;
    let a_entry = row(&w, "org", Some(w.org), None, integ, "A1", "channel", "deny").await;
    let a_ws_entry = row(
        &w,
        "workspace",
        Some(w.org),
        Some(w.ws),
        integ,
        "A2",
        "channel",
        "deny",
    )
    .await;
    row(&w, "org", Some(b.org), None, integ, "B1", "channel", "deny").await;
    for path in [org_rules(w.org), ws_rules(w.ws)] {
        let (s, v) = get(&w, &b.owner, &path).await;
        assert_eq!(s, 404, "{v}");
        assert!(!v.to_string().contains("label-A"), "{v}");
    }
    let (_, v) = get(&w, &b.owner, &org_rules(b.org)).await;
    assert_eq!(refs(&v), ["B1"], "{v}");
    let (_, v) = get(&w, &b.owner, &ws_rules(b.ws)).await;
    assert!(items(&v).is_empty(), "{v}");
    // B's own routes do not reach A's entries.
    for path in [
        format!("{}/{a_entry}", org_rules(b.org)),
        format!("{}/{a_ws_entry}", ws_rules(b.ws)),
    ] {
        let (s, v) = w.call(&b.owner, Method::DELETE, &path, None).await;
        assert_eq!(s, 404, "{v}");
    }
    assert_eq!(w.count("SELECT count(*) FROM channel_space_rules").await, 3);
    // And B's effective rule holds none of A's.
    let agent = w.h.hosted_agent(b.org, b.ws, "bee").await;
    let (s, v) = get(
        &w,
        &b.owner,
        &format!("/v1/agents/{agent}/channel-rules?integration_id={integ}"),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["space_ref"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["B1"],
        "{v}"
    );
}

// ------------------------------------------------------------------ the effective rule

#[tokio::test]
async fn the_effective_rule_holds_the_four_applying_levels_for_one_integration() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let integ = instance(&w, "T1", json!({})).await;
    let other = instance(&w, "T2", json!({})).await;
    let ws2 = w.h.workspace(w.org).await;
    let agent = w.agent("a1").await;
    row(&w, "instance", None, None, integ, "I1", "channel", "deny").await;
    row(
        &w,
        "org",
        Some(w.org),
        None,
        integ,
        "O1",
        "channel",
        "allow",
    )
    .await;
    row(
        &w,
        "workspace",
        Some(w.org),
        Some(w.ws),
        integ,
        "P2",
        "private",
        "deny",
    )
    .await;
    // Not applying: another integration, another workspace, another organization.
    row(&w, "instance", None, None, other, "X1", "channel", "deny").await;
    row(
        &w,
        "workspace",
        Some(w.org),
        Some(ws2),
        integ,
        "X2",
        "channel",
        "deny",
    )
    .await;
    row(&w, "org", Some(b.org), None, integ, "X3", "channel", "deny").await;
    let sibling = w.agent("a2").await;
    agent_row(&w, agent, integ, "G1", "channel", "deny").await;
    agent_row(&w, sibling, integ, "X4", "channel", "deny").await;
    sqlx::query("UPDATE workspaces SET channel_max_members = 40 WHERE id = $1")
        .bind(w.ws)
        .execute(w.h.pool())
        .await
        .unwrap();

    let url = format!("/v1/agents/{agent}/channel-rules?integration_id={integ}");
    let (s, v) = get(&w, &w.wsowner, &url).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v["max_members"],
        json!({"value": 40, "level": "workspace"}),
        "{v}"
    );
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|e| (
                e["level"].as_str().unwrap(),
                e["space_ref"].as_str().unwrap()
            ))
            .collect::<Vec<_>>(),
        [
            ("instance", "I1"),
            ("org", "O1"),
            ("workspace", "P2"),
            ("agent", "G1")
        ],
        "{v}"
    );
    assert_eq!(entries[0]["space_label"], "label-I1");
    assert_eq!(entries[2]["space_label"], Value::Null, "{v}");

    // `can_own` of the agent's workspace only.
    let (_, admin_only) = org_admin_session(&w, "admin-only@x.io").await;
    for (who, want) in [
        (&w.wsmember, 403),
        (&admin_only, 403),
        (&w.plain, 404),
        (&b.owner, 404),
    ] {
        let (s, v) = get(&w, who, &url).await;
        assert_eq!(s, want, "{v}");
    }
    let (s, v) = get(&w, &w.wsowner, &format!("/v1/agents/{agent}/channel-rules")).await;
    assert_eq!(s, 400, "{v}");
    let (s, v) = get(
        &w,
        &w.wsowner,
        &format!(
            "/v1/agents/{agent}/channel-rules?integration_id={}",
            Uuid::now_v7()
        ),
    )
    .await;
    assert_eq!((s, code(&v)), (404, "integration_not_found"), "{v}");
    // An instance integration not offered to the agent's organization shows it nothing.
    sqlx::query("UPDATE channel_integrations SET serves = 'selected' WHERE id = $1")
        .bind(integ)
        .execute(w.h.pool())
        .await
        .unwrap();
    let (s, v) = get(&w, &w.wsowner, &url).await;
    assert_eq!((s, code(&v)), (404, "integration_not_found"), "{v}");
}

// ------------------------------------------------------------------ the member limits

async fn set_org_limit(w: &W, who: &str, value: Value) -> (u16, Value) {
    w.call(
        who,
        Method::PATCH,
        &format!("/v1/orgs/{}", w.org),
        Some(json!({"settings": {"channel_max_members": value}})),
    )
    .await
}

async fn set_ws_limit(w: &W, who: &str, value: Value) -> (u16, Value) {
    w.call(
        who,
        Method::PATCH,
        &format!("/v1/workspaces/{}", w.ws),
        Some(json!({"channel_max_members": value})),
    )
    .await
}

async fn org_view(w: &W) -> (Value, Value) {
    let (s, v) = get(w, &w.admin, &format!("/v1/orgs/{}", w.org)).await;
    assert_eq!(s, 200, "{v}");
    (
        v["settings"]["channel_max_members"].clone(),
        v["effective_channel_max_members"].clone(),
    )
}

async fn ws_view(w: &W) -> (Value, Value) {
    let (s, v) = get(w, &w.wsowner, &format!("/v1/workspaces/{}", w.ws)).await;
    assert_eq!(s, 200, "{v}");
    (
        v["channel_max_members"].clone(),
        v["effective_channel_max_members"].clone(),
    )
}

async fn set_instance_limit(w: &W, value: u32) -> (u16, Value) {
    let (s, v) = get(w, &w.root, "/v1/admin/settings/channels").await;
    assert_eq!(s, 200, "{v}");
    w.call(
        &w.root,
        Method::PUT,
        "/v1/admin/settings/channels",
        Some(json!({"generation": v["generation"], "values": {"channels.max_members": value}})),
    )
    .await
}

/// The world with a deployment configuration behind its settings, so that a saved instance
/// setting takes effect as it does in a running instance.
async fn with_live_settings() -> W {
    let mut w = W::new().await;
    w.h = w.h.with_helm("");
    w
}

fn at(value: u32, level: &str) -> Value {
    json!({"value": value, "level": level})
}

#[tokio::test]
async fn a_limit_only_tightens_and_a_later_tightening_above_clamps_it() {
    let w = with_live_settings().await;
    assert_eq!(org_view(&w).await, (Value::Null, at(100, "instance")));
    assert_eq!(ws_view(&w).await, (Value::Null, at(100, "instance")));

    // Above what is in force above: refused, naming it.
    let (s, v) = set_org_limit(&w, &w.owner, json!(101)).await;
    assert_eq!((s, code(&v)), (422, "channel_limit_above_ceiling"), "{v}");
    assert_eq!(
        v["error"]["details"],
        json!({"ceiling": 100, "level": "instance"}),
        "{v}"
    );
    let (s, v) = set_ws_limit(&w, &w.wsowner, json!(3_000_000_000_i64)).await;
    assert_eq!((s, code(&v)), (422, "channel_limit_above_ceiling"), "{v}");
    for bad in [json!(1), json!(0), json!(-5)] {
        assert_eq!(set_org_limit(&w, &w.owner, bad.clone()).await.0, 400);
        assert_eq!(set_ws_limit(&w, &w.wsowner, bad).await.0, 400);
    }
    // Equal to the level above: allowed, and the higher level is the one named.
    let (s, v) = set_org_limit(&w, &w.owner, json!(100)).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v["effective_channel_max_members"],
        at(100, "instance"),
        "{v}"
    );

    let (s, v) = set_org_limit(&w, &w.admin, json!(60)).await;
    assert_eq!(s, 200, "an org admin may: {v}");
    assert_eq!(v["settings"]["channel_max_members"], 60);
    assert_eq!(v["effective_channel_max_members"], at(60, "org"), "{v}");
    let (s, v) = set_ws_limit(&w, &w.wsowner, json!(61)).await;
    assert_eq!((s, code(&v)), (422, "channel_limit_above_ceiling"), "{v}");
    assert_eq!(
        v["error"]["details"],
        json!({"ceiling": 60, "level": "org"}),
        "{v}"
    );
    let (s, v) = set_ws_limit(&w, &w.wsowner, json!(50)).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["channel_max_members"], 50);
    assert_eq!(
        v["effective_channel_max_members"],
        at(50, "workspace"),
        "{v}"
    );

    // The organization tightens below the workspace: clamped, the stored value kept.
    assert_eq!(set_org_limit(&w, &w.owner, json!(40)).await.0, 200);
    assert_eq!(ws_view(&w).await, (json!(50), at(40, "org")));
    // The instance tightens below both.
    let (s, v) = set_instance_limit(&w, 30).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(org_view(&w).await, (json!(40), at(30, "instance")));
    assert_eq!(ws_view(&w).await, (json!(50), at(30, "instance")));
    let (s, v) = set_org_limit(&w, &w.owner, json!(31)).await;
    assert_eq!(
        v["error"]["details"],
        json!({"ceiling": 30, "level": "instance"}),
        "{s} {v}"
    );
    assert_eq!(set_instance_limit(&w, 100).await.0, 200);
    assert_eq!(ws_view(&w).await, (json!(50), at(40, "org")));

    // `null` clears; an absent field changes nothing.
    assert_eq!(set_ws_limit(&w, &w.wsowner, Value::Null).await.0, 200);
    let (s, v) = w
        .call(
            &w.wsowner,
            Method::PATCH,
            &format!("/v1/workspaces/{}", w.ws),
            Some(json!({"name": "renamed"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(ws_view(&w).await, (Value::Null, at(40, "org")));
    assert_eq!(set_org_limit(&w, &w.owner, Value::Null).await.0, 200);
    assert_eq!(org_view(&w).await, (Value::Null, at(100, "instance")));

    // Audited with what it was and what it is.
    // Six accepted changes: refusals and the instance's own setting write none.
    assert_eq!(w.h.audit_rows("channel_limits.update", None).await, 6);
    let rows: Vec<(Option<Uuid>, Option<Uuid>, Value)> = sqlx::query_as(
        "SELECT org_id, workspace_id, metadata FROM audit_log
          WHERE action = 'channel_limits.update' ORDER BY created_at, id",
    )
    .fetch_all(w.h.pool())
    .await
    .unwrap();
    assert_eq!(
        rows[1],
        (
            Some(w.org),
            None,
            json!({"level": "org", "before": 100, "after": 60})
        )
    );
    assert_eq!(
        rows[2],
        (
            Some(w.org),
            Some(w.ws),
            json!({"level": "workspace", "before": null, "after": 50})
        )
    );
}

#[tokio::test]
async fn limits_are_set_by_their_own_editors_and_a_refusal_changes_nothing_else() {
    let w = W::new().await;
    let (_, admin_only) = org_admin_session(&w, "admin-only@x.io").await;
    for who in [&w.wsowner, &w.wsmember, &w.plain] {
        assert_eq!(set_org_limit(&w, who, json!(10)).await.0, 403);
    }
    assert_eq!(set_org_limit(&w, &w.outsider, json!(10)).await.0, 404);
    for (who, want) in [(&w.wsmember, 403), (&admin_only, 403), (&w.plain, 404)] {
        let (s, v) = set_ws_limit(&w, who, json!(10)).await;
        assert_eq!(s, want, "{v}");
    }
    // The limit beside anything an admin may not change needs the owner.
    let org = format!("/v1/orgs/{}", w.org);
    for body in [
        json!({"name": "x", "settings": {"channel_max_members": 10}}),
        json!({"settings": {"channel_max_members": 10, "max_agents": 5}}),
    ] {
        let (s, v) = w.call(&w.admin, Method::PATCH, &org, Some(body)).await;
        assert_eq!(s, 403, "{v}");
    }
    // A refused limit leaves the rest of the request undone.
    let name = |id: Uuid, table: &'static str| {
        let pool = w.h.pool().clone();
        async move {
            sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
                "SELECT name FROM {table} WHERE id = $1"
            )))
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let before = (
        name(w.org, "organizations").await,
        name(w.ws, "workspaces").await,
    );
    let (s, v) = w
        .call(
            &w.owner,
            Method::PATCH,
            &org,
            Some(json!({"name": "renamed", "settings": {"channel_max_members": 500}})),
        )
        .await;
    assert_eq!((s, code(&v)), (422, "channel_limit_above_ceiling"), "{v}");
    let (s, v) = w
        .call(
            &w.wsowner,
            Method::PATCH,
            &format!("/v1/workspaces/{}", w.ws),
            Some(json!({"name": "renamed", "channel_max_members": 500})),
        )
        .await;
    assert_eq!((s, code(&v)), (422, "channel_limit_above_ceiling"), "{v}");
    assert_eq!(
        (
            name(w.org, "organizations").await,
            name(w.ws, "workspaces").await
        ),
        before
    );
    assert_eq!(w.h.audit_rows("channel_limits.update", None).await, 0);
}

#[tokio::test]
async fn the_instance_limit_is_a_setting_with_bounds_whose_raise_loosens() {
    let w = with_live_settings().await;
    let (s, v) = get(&w, &w.root, "/v1/admin/settings/channels").await;
    assert_eq!(s, 200, "{v}");
    let setting = &v["settings"][0];
    assert_eq!(setting["key"], "channels.max_members", "{v}");
    assert_eq!(setting["value"], 100, "{v}");
    for (bad, ok) in [(1, false), (1_000_001, false), (2, true), (1_000_000, true)] {
        let (s, v) = set_instance_limit(&w, bad).await;
        assert_eq!(s == 200, ok, "{bad}: {v}");
    }
    assert_eq!(w.h.state.ops().channels.max_members, 1_000_000);
    for (to, loosens) in [(50, false), (2_000, true)] {
        assert_eq!(set_instance_limit(&w, 100).await.0, 200);
        let (_, v) = get(&w, &w.root, "/v1/admin/settings/channels").await;
        let (s, v) = w
            .call(
                &w.root,
                Method::POST,
                "/v1/admin/settings/channels/preview",
                Some(json!({"generation": v["generation"],
                            "values": {"channels.max_members": to}})),
            )
            .await;
        assert_eq!(s, 200, "{v}");
        let flagged = v["loosening"].as_array().unwrap();
        assert_eq!(!flagged.is_empty(), loosens, "{to}: {v}");
    }
}

// ------------------------------------------------------------------ the picker

fn picker(integ: Uuid) -> String {
    format!("/v1/integrations/{integ}/spaces?for=rules")
}

#[tokio::test]
async fn the_picker_shows_an_instance_admin_only_the_private_channels_they_are_in() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    let root = user_id(&w, "root@x.io").await;
    // Without a chat account, then with one that is in no private channel (D-539).
    for linked in [false, true] {
        if linked {
            link(&w, integ, root, "U-nobody").await;
        }
        let (s, v) = get(&w, &w.root, &picker(integ)).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(refs(&v), ["C1", "C2"], "{v}");
        assert!(!v.to_string().contains("secret"), "{v}");
        let (_, v) = get(&w, &w.root, &format!("{}&query=secret", picker(integ))).await;
        assert!(items(&v).is_empty(), "{v}");
    }
    link(&w, integ, root, "U-member").await;
    let (s, v) = get(&w, &w.root, &picker(integ)).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(refs(&v), ["C1", "C2", "P1"], "{v}");
    assert_eq!(items(&v)[0]["label"], "town");
    assert_eq!(items(&v)[0]["kind"], "channel");
    assert_eq!(items(&v)[0]["member_count"], 150);
    assert!(items(&v)[1].get("member_count").is_none(), "{v}");
    assert_eq!(items(&v)[2]["kind"], "private");
    // The query goes to the platform.
    let (_, v) = get(&w, &w.root, &format!("{}&query=secret", picker(integ))).await;
    assert_eq!(refs(&v), ["P1"], "{v}");
}

#[tokio::test]
async fn the_picker_shows_others_public_channels_and_their_own_private_ones() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    // An admin of an organization that uses the instance integration, and a workspace owner:
    // without a chat account, the public channels; with one, their private ones too.
    for (who, email, chat) in [
        (&w.admin, "adm@x.io", "U-member"),
        (&w.wsowner, "wso@x.io", "U-other"),
    ] {
        let (s, v) = get(&w, who, &picker(integ)).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(refs(&v), ["C1", "C2"], "{v}");
        assert!(!v.to_string().contains("secret"), "{v}");
        link(&w, integ, user_id(&w, email).await, chat).await;
        let (s, v) = get(&w, who, &picker(integ)).await;
        assert_eq!(s, 200, "{v}");
        let own = if chat == "U-member" { "P1" } else { "P2" };
        assert_eq!(refs(&v), ["C1", "C2", own], "{v}");
    }
    // The admins of the integration's own organization are no exception (D-539), no more than
    // its workspace owners.
    let own = w.integration(&w.fake, "T2").await;
    for who in [&w.owner, &w.admin, &w.wsowner] {
        let (s, v) = get(&w, who, &picker(own)).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(refs(&v), ["C1", "C2"], "{v}");
        assert!(!v.to_string().contains("secret"), "{v}");
    }
    // An admin who is a member sees that channel.
    link(&w, own, user_id(&w, "adm@x.io").await, "U-other").await;
    let (_, v) = get(&w, &w.admin, &picker(own)).await;
    assert_eq!(refs(&v), ["C1", "C2", "P2"], "{v}");
}

#[tokio::test]
async fn the_picker_is_for_people_who_may_edit_a_list() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let integ = instance(&w, "T1", json!({})).await;
    let own = w.integration(&w.fake, "T2").await;
    // Nothing reaches the connector for a refusal.
    for who in [&w.wsmember, &w.plain, &b.member] {
        let (s, v) = w.call(who, Method::GET, &picker(integ), None).await;
        assert_eq!(s, 403, "{v}");
    }
    for who in [&w.outsider, &b.owner] {
        let (s, v) = w.call(who, Method::GET, &picker(own), None).await;
        assert_eq!((s, code(&v)), (404, "integration_not_found"), "{v}");
    }
    let (s, v) = w
        .call(&w.root, Method::GET, &picker(Uuid::now_v7()), None)
        .await;
    assert_eq!((s, code(&v)), (404, "integration_not_found"), "{v}");
    // An instance admin's API key is no instance admin: it gets what the key's user is in the
    // key's organization, an admin of an organization that uses the instance integration, so
    // no private channel.
    let auth = bearer(&root_org_key(&w).await);
    let uri = picker(integ);
    let headers = [("authorization", auth.as_str())];
    let (s, v) = tokio::select! {
        (s, _, v) = w.h.send(Method::GET, &uri, &headers, None) => (s.as_u16(), v),
        () = serve_forever(&w, &w.fake) => unreachable!(),
    };
    assert_eq!(s, 200, "{v}");
    assert_eq!(refs(&v), ["C1", "C2"], "{v}");
    // Not served to the caller's organization.
    sqlx::query("UPDATE channel_integrations SET serves = 'selected' WHERE id = $1")
        .bind(integ)
        .execute(w.h.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO channel_integration_orgs (integration_id, org_id, selected, switched_off)
         VALUES ($1, $2, true, true)",
    )
    .bind(integ)
    .bind(w.org)
    .execute(w.h.pool())
    .await
    .unwrap();
    let (s, v) = w.call(&w.admin, Method::GET, &picker(integ), None).await;
    assert_eq!((s, code(&v)), (422, "integration_not_served"), "{v}");
    // Exactly one of the two views.
    for q in ["", "?for=other", "?mine=false", "?for=rules&mine=true"] {
        let (s, v) = w
            .call(
                &w.root,
                Method::GET,
                &format!("/v1/integrations/{integ}/spaces{q}"),
                None,
            )
            .await;
        assert_eq!(s, 400, "{q}: {v}");
    }
}

#[tokio::test]
async fn my_spaces_carry_the_member_count_the_platform_sent() {
    let w = W::new().await;
    let integ = w.integration(&w.fake, "T1").await;
    link(&w, integ, w.users.wsowner, "U-member").await;
    let (s, v) = get(
        &w,
        &w.wsowner,
        &format!("/v1/integrations/{integ}/spaces?mine=true"),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(refs(&v), ["C1", "C2", "P1"], "{v}");
    assert_eq!(items(&v)[0]["member_count"], 150, "{v}");
    assert!(items(&v)[1].get("member_count").is_none(), "{v}");
}

// ------------------------------------------------------------ a workspace's platforms

fn rule_platforms(ws: Uuid) -> String {
    format!("/v1/workspaces/{ws}/channel-rule-platforms")
}

async fn relabel(w: &W, integ: Uuid, label: &str) {
    sqlx::query("UPDATE channel_integrations SET tenant_label = $2 WHERE id = $1")
        .bind(integ)
        .bind(label)
        .execute(w.h.pool())
        .await
        .unwrap();
}

/// (FIX-317, D-540, C-1232) What a workspace's lists can name: the active connections serving
/// its organization, and of each only what any agent's presence options already say.
#[tokio::test]
async fn a_workspaces_owner_lists_the_connections_serving_its_organization() {
    let w = W::new().await;
    let b = org_b(&w).await;
    // Created in the reverse of the order they are listed in.
    let own = w.integration(&w.fake, "T1").await;
    let shared = instance(&w, "T2", json!({})).await;
    let elsewhere = instance(&w, "T3", json!({"serves": "selected", "org_ids": [b.org]})).await;
    let switched_off = instance(&w, "T4", json!({})).await;
    sqlx::query(
        "INSERT INTO channel_integration_orgs (integration_id, org_id, selected, switched_off)
         VALUES ($1, $2, false, true)",
    )
    .bind(switched_off)
    .bind(w.org)
    .execute(w.h.pool())
    .await
    .unwrap();
    let inactive = w.integration(&w.fake, "T5").await;
    sqlx::query("UPDATE channel_integrations SET status = 'disabled' WHERE id = $1")
        .bind(inactive)
        .execute(w.h.pool())
        .await
        .unwrap();
    relabel(&w, own, "zulu.example.org").await;
    relabel(&w, shared, "alpha.example.org").await;

    // With no agent in the workspace: exactly these fields, ordered by platform then label.
    let (s, v) = w
        .call(&w.wsowner, Method::GET, &rule_platforms(w.ws), None)
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v,
        json!({"items": [
            {"integration_id": shared, "connector_id": w.fake.id, "platform_label": w.fake.id,
             "tenant_label": "alpha.example.org", "scope": "instance"},
            {"integration_id": own, "connector_id": w.fake.id, "platform_label": w.fake.id,
             "tenant_label": "zulu.example.org", "scope": "org"},
        ]}),
        "{v}"
    );
    for hidden in [elsewhere, switched_off, inactive] {
        assert!(!v.to_string().contains(&hidden.to_string()), "{v}");
    }

    // The same connections and values a member reads from an agent's presence options.
    let agent = w.agent("dani").await;
    let (s, options) = w
        .call(
            &w.wsmember,
            Method::GET,
            &format!("/v1/agents/{agent}/presence-options"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{options}");
    let mut offered: Vec<Value> = items(&options)
        .iter()
        .map(|o| {
            json!({"integration_id": o["integration_id"], "connector_id": o["connector_id"],
                   "platform_label": o["connector_name"], "tenant_label": o["tenant_label"],
                   "scope": o["scope"]})
        })
        .collect();
    offered.sort_by_key(|o| o["tenant_label"].as_str().unwrap().to_owned());
    assert_eq!(&offered, items(&v), "{options}");

    // The platform is the connector's display name, and sorts before the label.
    sqlx::query("UPDATE connectors SET display_name = 'Fake chat' WHERE id = $1")
        .bind(&w.fake.id)
        .execute(w.h.pool())
        .await
        .unwrap();
    let (s, v) = w
        .call(&w.wsowner, Method::GET, &rule_platforms(w.ws), None)
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(items(&v)[0]["platform_label"], "Fake chat", "{v}");
}

#[tokio::test]
async fn only_an_own_right_owner_reads_a_workspaces_platforms() {
    let w = W::new().await;
    let b = org_b(&w).await;
    w.integration(&w.fake, "T1").await;
    let url = rule_platforms(w.ws);
    // A plain member of the workspace.
    let (s, v) = w.call(&w.wsmember, Method::GET, &url, None).await;
    assert_eq!((s, code(&v)), (403, "forbidden"), "{v}");
    // An organization admin who is not one of the workspace's people.
    let (admin_id, admin) = org_admin_session(&w, "admin2@x.io").await;
    let (s, v) = w.call(&admin, Method::GET, &url, None).await;
    assert_eq!((s, code(&v)), (403, "workspace_access_required"), "{v}");
    assert!(v.get("items").is_none(), "{v}");
    // Someone of the organization without any access, and another organization's owner.
    for who in [&w.plain, &w.outsider, &b.owner] {
        let (s, v) = w.call(who, Method::GET, &url, None).await;
        assert_eq!(s, 404, "{v}");
    }
    // Keys: the owner's works inside the workspace's organization only; an administrator's
    // reads no more than their session.
    let owner = w.users.wsowner;
    w.h.member(b.org, owner, "member", "active").await;
    w.h.bind_ws(b.ws, owner, "owner").await;
    for (user, org, ws, expect) in [
        (owner, w.org, None, 200),
        (owner, w.org, Some(w.ws), 200),
        (owner, b.org, None, 404),
        (owner, b.org, Some(b.ws), 403),
        (admin_id, w.org, None, 403),
    ] {
        let (_, key) = w.h.api_key(user, org, ws, false).await;
        let auth = bearer(&key);
        let (s, _, v) =
            w.h.send(Method::GET, &url, &[("authorization", auth.as_str())], None)
                .await;
        assert_eq!(s.as_u16(), expect, "{org} {ws:?}: {v}");
        if expect != 200 {
            assert!(v.get("items").is_none(), "{v}");
        }
    }
}

// ------------------------------------------------------------------ space_open

async fn open(w: &W, levels: Levels, integ: Uuid, space: &str, count: u32) -> Option<Closed> {
    let integration = aurora_db::repo::channel_integrations::get(w.h.pool(), integ)
        .await
        .unwrap()
        .unwrap();
    space_open(
        w.h.pool(),
        100,
        levels,
        &integration,
        &SpaceFacts {
            space_ref: space.to_owned(),
            kind: SpaceKind::Channel,
            member_count: Some(count),
            open_spaces: false,
        },
    )
    .await
    .unwrap()
}

async fn agent_levels(w: &W, agent: Uuid) -> Levels {
    let row = aurora_db::repo::agents::get(w.h.pool(), agent)
        .await
        .unwrap()
        .unwrap();
    Levels::for_agent(&row)
}

#[tokio::test]
async fn space_open_applies_each_agents_own_levels() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let integ = instance(&w, "T1", json!({})).await;
    let ws2 = w.h.workspace(w.org).await;
    let a1 = w.agent("a1").await;
    let a1_id = a1;
    let sibling = w.agent("a1-sibling").await;
    let a2 = w.h.hosted_agent(w.org, ws2, "a2").await;
    let bee = w.h.hosted_agent(b.org, b.ws, "bee").await;
    let sibling = agent_levels(&w, sibling).await;
    let (a1, a2, bee) = (
        agent_levels(&w, a1).await,
        agent_levels(&w, a2).await,
        agent_levels(&w, bee).await,
    );

    // A workspace limit closes a bigger channel for that workspace's agents only.
    sqlx::query("UPDATE workspaces SET channel_max_members = 50 WHERE id = $1")
        .bind(w.ws)
        .execute(w.h.pool())
        .await
        .unwrap();
    assert_eq!(
        open(&w, a1, integ, "C1", 60).await,
        Some(Closed {
            reason: ClosedReason::TooManyMembers,
            level: Some(RuleLevel::Workspace),
            limit: Some(50),
            member_count: Some(60),
        })
    );
    assert_eq!(open(&w, a2, integ, "C1", 60).await, None);
    assert_eq!(open(&w, bee, integ, "C1", 60).await, None);
    // The organization's limit, from its settings.
    sqlx::query(
        "UPDATE organizations SET settings = settings || '{\"channels\":{\"max_members\":55}}'
          WHERE id = $1",
    )
    .bind(w.org)
    .execute(w.h.pool())
    .await
    .unwrap();
    assert_eq!(
        open(&w, a2, integ, "C1", 60)
            .await
            .map(|c| (c.level, c.limit)),
        Some((Some(RuleLevel::Org), Some(55)))
    );
    assert_eq!(open(&w, bee, integ, "C1", 60).await, None);

    // An organization's deny closes the space for its agents, not another organization's.
    row(&w, "org", Some(w.org), None, integ, "C2", "channel", "deny").await;
    for levels in [a1, a2] {
        assert_eq!(
            open(&w, levels, integ, "C2", 3).await.map(|c| c.reason),
            Some(ClosedReason::Denied)
        );
    }
    assert_eq!(open(&w, bee, integ, "C2", 3).await, None);
    // A workspace's allow list restricts that workspace's agents only.
    row(
        &w,
        "workspace",
        Some(w.org),
        Some(w.ws),
        integ,
        "C3",
        "channel",
        "allow",
    )
    .await;
    assert_eq!(
        open(&w, a1, integ, "C4", 3)
            .await
            .map(|c| (c.reason, c.level)),
        Some((ClosedReason::NotAllowed, Some(RuleLevel::Workspace)))
    );
    assert_eq!(open(&w, a1, integ, "C3", 3).await, None);
    assert_eq!(open(&w, a2, integ, "C4", 3).await, None);

    // An agent's own deny and limit close for that agent only, not its workspace's others.
    agent_row(&w, a1_id, integ, "C3", "channel", "deny").await;
    assert_eq!(
        open(&w, a1, integ, "C3", 3)
            .await
            .map(|c| (c.reason, c.level)),
        Some((ClosedReason::Denied, Some(RuleLevel::Agent)))
    );
    sqlx::query("UPDATE agents SET channel_max_members = 10 WHERE id = $1")
        .bind(a1_id)
        .execute(w.h.pool())
        .await
        .unwrap();
    assert_eq!(
        open(&w, sibling, integ, "C3", 30).await,
        None,
        "the workspace's allow entry and 50 still hold"
    );
    sqlx::query("DELETE FROM channel_space_rules WHERE level = 'agent'")
        .execute(w.h.pool())
        .await
        .unwrap();
    assert_eq!(
        open(&w, a1, integ, "C3", 30)
            .await
            .map(|c| (c.reason, c.level, c.limit)),
        Some((
            ClosedReason::TooManyMembers,
            Some(RuleLevel::Agent),
            Some(10)
        ))
    );

    // Before an agent: only the instance for an instance integration, with the organization for
    // its own.
    let row_of = |id| aurora_db::repo::channel_integrations::get(w.h.pool(), id);
    let instance_row = row_of(integ).await.unwrap().unwrap();
    assert_eq!(
        Levels::before_agent(&instance_row),
        Levels {
            org: None,
            workspace: None,
            agent: None
        }
    );
    let before = Levels::before_agent(&instance_row);
    assert_eq!(open(&w, before, integ, "C2", 60).await, None);
    row(&w, "instance", None, None, integ, "C2", "channel", "deny").await;
    assert!(open(&w, before, integ, "C2", 3).await.is_some());
    let own = w.integration(&w.fake, "T2").await;
    let own_row = row_of(own).await.unwrap().unwrap();
    assert_eq!(
        Levels::before_agent(&own_row),
        Levels {
            org: Some(w.org),
            workspace: None,
            agent: None
        }
    );
    assert_eq!(
        open(&w, Levels::before_agent(&own_row), own, "C1", 60)
            .await
            .map(|c| c.level),
        Some(Some(RuleLevel::Org))
    );
}

#[tokio::test]
async fn space_open_fails_rather_than_open_when_a_rule_cannot_be_read() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    let agent = w.agent("a1").await;
    let levels = agent_levels(&w, agent).await;
    sqlx::query(
        "UPDATE organizations SET settings = settings || '{\"channels\":{\"max_members\":\"x\"}}'
          WHERE id = $1",
    )
    .bind(w.org)
    .execute(w.h.pool())
    .await
    .unwrap();
    let integration = aurora_db::repo::channel_integrations::get(w.h.pool(), integ)
        .await
        .unwrap()
        .unwrap();
    let ask = |kind| {
        let space = SpaceFacts {
            space_ref: "C1".to_owned(),
            kind,
            member_count: Some(3),
            open_spaces: false,
        };
        let (pool, integration) = (w.h.pool().clone(), integration.clone());
        async move { space_open(&pool, 100, levels, &integration, &space).await }
    };
    assert!(ask(SpaceKind::Channel).await.is_err());
    // A direct message needs no rule.
    assert!(matches!(ask(SpaceKind::Dm).await, Ok(None)));
    sqlx::query("ALTER TABLE channel_space_rules RENAME TO gone")
        .execute(w.h.pool())
        .await
        .unwrap();
    assert!(ask(SpaceKind::Channel).await.is_err());
}
