#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! FIX-314 (D-537; C-1229..C-1231): where an agent is in chat, on the agent, in its workspace and
//! in its organization. Same world as `channels_mgmt` (`admin` is an organization admin without
//! own access to the workspace) and `channels_instance` (organization B beside it).

use crate::channels_instance::{B_NAME, binding, instance, org_b, presence};
use crate::channels_mgmt::W;
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

/// A binding that was removed with the bot: history only, never counted.
async fn inactive_binding(w: &W, agent: Uuid, integ: Uuid, space: &str) {
    binding(w, agent, integ, space).await;
    sqlx::query("UPDATE space_bindings SET active = false WHERE space_ref = $1")
        .bind(space)
        .execute(w.h.pool())
        .await
        .unwrap();
}

fn item<'a>(v: &'a Value, key: &str, value: &str) -> &'a Value {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i[key] == value)
        .unwrap_or_else(|| panic!("no item with {key}={value} in {v}"))
}

/// A connection of the workspace, and a presence that has every piece of detail: why it needs
/// attention, settings and the connection behind it.
async fn with_detail(w: &W, agent: Uuid) -> Uuid {
    let connection = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version,
             label, status, credentials_ref)
         VALUES ($1,$2,$3,'acme_app','acme','1.0.0','SECRET-account-label','active','x')",
    )
    .bind(connection)
    .bind(w.org)
    .bind(w.ws)
    .execute(w.h.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE channel_presences SET connection_id = $2, status = 'needs_attention',
             status_reason = 'SECRET-reason', setup = '{\"projects\": [\"SECRET-project\"]}'
          WHERE agent_id = $1",
    )
    .bind(agent)
    .bind(connection)
    .execute(w.h.pool())
    .await
    .unwrap();
    connection
}

/// The organization admin without own access (`W::admin`) becomes one of the workspace's people.
async fn make_admin_a_member(w: &W) {
    let admin_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'adm@x.io'")
        .fetch_one(w.h.pool())
        .await
        .unwrap();
    w.h.bind_ws(w.ws, admin_id, "member").await;
}

/// D-538: on an issue tracker the "bot" is an account, whose handle an administrator without own
/// access does not read, in any of the three reads. A chat platform's bot keeps its handle.
#[tokio::test]
async fn an_administrator_without_own_access_reads_a_bots_handle_and_no_accounts() {
    let w = W::new().await;
    let chat = w.integration(&w.fake, "T1").await;
    let tracker = w.integration(&w.manual, "T2").await;
    // The second platform is an issue tracker: anyone can write in its spaces.
    sqlx::query(
        "UPDATE connectors SET manifest = jsonb_set(manifest, '{capabilities,open_spaces}', 'true')
          WHERE id = 'manual'",
    )
    .execute(w.h.pool())
    .await
    .unwrap();
    let a = w.agent("a1").await;
    w.dedicated(a, chat, "BOT1").await;
    let account = presence(&w, a, w.org, tracker, "dedicated").await;
    sqlx::query("UPDATE channel_presences SET handle = 'alice-account' WHERE id = $1")
        .bind(account)
        .execute(w.h.pool())
        .await
        .unwrap();

    // (who, the integration whose agents they list, whether they read the account's handle)
    let read = |who: &String, whole: bool| {
        let (w, who) = (&w, who.clone());
        async move {
            let want = if whole {
                json!("alice-account")
            } else {
                Value::Null
            };
            for path in [
                format!("/v1/agents/{a}/presences"),
                format!("/v1/workspaces/{}/agent-chats", w.ws),
            ] {
                let (s, v) = w.call(&who, Method::GET, &path, None).await;
                assert_eq!(s, 200, "{v}");
                let items = if v["items"][0]["presences"].is_array() {
                    json!({"items": v["items"][0]["presences"]})
                } else {
                    v.clone()
                };
                let of = |i: Uuid| item(&items, "integration_id", &i.to_string())["handle"].clone();
                assert_eq!(of(tracker), want, "{path}: {v}");
                assert_eq!(of(chat), "h", "{path}: {v}");
                assert_eq!(v.to_string().contains("alice-account"), whole, "{v}");
            }
        }
    };
    let on_connection = |who: &String, integration: Uuid, want: Value| {
        let (w, who) = (&w, who.clone());
        async move {
            let path = format!(
                "/v1/orgs/{}/channel-integrations/{integration}/agents",
                w.org
            );
            let (s, v) = w.call(&who, Method::GET, &path, None).await;
            assert_eq!(s, 200, "{v}");
            assert_eq!(v["items"][0]["handle"], want, "{v}");
        }
    };

    read(&w.wsmember, true).await;
    read(&w.wsowner, true).await;
    read(&w.admin, false).await;
    // The organization's list: decided per agent, by the caller's own access to its workspace.
    on_connection(&w.owner, tracker, json!("alice-account")).await;
    on_connection(&w.admin, tracker, Value::Null).await;
    on_connection(&w.owner, chat, json!("h")).await;
    on_connection(&w.admin, chat, json!("h")).await;

    make_admin_a_member(&w).await;
    read(&w.admin, true).await;
    on_connection(&w.admin, tracker, json!("alice-account")).await;
}

/// A handle is shown to such an administrator only when the platform is known to be a chat
/// platform: when what the connector is cannot be read, it counts as an account's.
#[tokio::test]
async fn a_handle_of_an_unknown_kind_is_not_an_administrators() {
    let w = W::new().await;
    let integ = w.integration(&w.fake, "T1").await;
    let a = w.agent("a1").await;
    let (s, v) = w.attach(&w.wsowner, a, integ, "shared").await;
    assert_eq!(s, 201, "{v}");
    sqlx::query("UPDATE connectors SET manifest = NULL WHERE id = 'fake'")
        .execute(w.h.pool())
        .await
        .unwrap();
    let path = format!("/v1/agents/{a}/presences");
    let (s, v) = w.call(&w.admin, Method::GET, &path, None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["items"][0]["handle"], Value::Null, "{v}");
    let (_, v) = w.call(&w.wsmember, Method::GET, &path, None).await;
    assert_eq!(v["items"][0]["handle"], "daneel", "{v}");
}

/// D-538: an administrator who is not one of the workspace's people reads the summary of a
/// presence and none of its detail; its people read it whole.
#[tokio::test]
async fn an_administrator_without_own_access_reads_the_summary_of_a_presence_only() {
    let w = W::new().await;
    let integ = w.integration(&w.fake, "T1").await;
    let a = w.agent("a1").await;
    let (s, v) = w.attach(&w.wsowner, a, integ, "shared").await;
    assert_eq!(s, 201, "{v}");
    binding(&w, a, integ, "c-secret-room").await;
    let connection = with_detail(&w, a).await;
    let presences = format!("/v1/agents/{a}/presences");

    // Its people, a plain member included, and the organization's owner who is one of them.
    for who in [&w.wsmember, &w.wsowner, &w.owner] {
        let (s, v) = w.call(who, Method::GET, &presences, None).await;
        assert_eq!(s, 200, "{v}");
        let p = &v["items"][0];
        assert_eq!(p["connection"]["id"], connection.to_string(), "{v}");
        assert_eq!(p["connection"]["label"], "SECRET-account-label", "{v}");
        assert_eq!(p["setup"], json!({"projects": ["SECRET-project"]}), "{v}");
        assert!(p["status_reason"].is_string(), "{v}");
    }

    let summary_only = |v: &Value| {
        let p = &v["items"][0];
        for detail in ["connection", "setup", "status_reason"] {
            assert_eq!(p[detail], Value::Null, "{detail}: {v}");
        }
        assert_eq!(p["poll"], "normal", "{v}");
        // The bot, its state and how many channels.
        assert_eq!(p["mode"], "shared", "{v}");
        // Backed by an app connection, the handle is that account's: not an administrator's.
        assert_eq!(p["handle"], Value::Null, "{v}");
        assert_eq!(p["status"], "needs_attention", "{v}");
        assert_eq!(p["served"], true, "{v}");
        assert_eq!(p["bindings"], json!({"count": 1}), "{v}");
        let text = v.to_string();
        assert!(
            !text.contains("SECRET") && !text.contains("secret-room"),
            "{v}"
        );
        assert!(!text.contains(&connection.to_string()), "{v}");
    };
    let (s, v) = w.call(&w.admin, Method::GET, &presences, None).await;
    assert_eq!(s, 200, "{v}");
    summary_only(&v);
    // The workspace list is the summary already.
    let (s, v) = w
        .call(
            &w.admin,
            Method::GET,
            &format!("/v1/workspaces/{}/agent-chats", w.ws),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert!(!v.to_string().contains("SECRET"), "{v}");

    // A slowed poll is a reason too.
    sqlx::query(
        "UPDATE channel_presences SET connection_id = NULL, status_reason = 'poll_slowed'
          WHERE agent_id = $1",
    )
    .bind(a)
    .execute(w.h.pool())
    .await
    .unwrap();
    let (_, v) = w.call(&w.wsmember, Method::GET, &presences, None).await;
    assert_eq!(v["items"][0]["poll"], "slowed", "{v}");
    let (_, v) = w.call(&w.admin, Method::GET, &presences, None).await;
    assert_eq!(v["items"][0]["poll"], "normal", "{v}");
    assert_eq!(v["items"][0]["status_reason"], Value::Null, "{v}");
    // With no account behind it, it is the platform's shared bot again.
    assert_eq!(v["items"][0]["handle"], "daneel", "{v}");

    // An administrator who is made one of its people reads as one: the detail, still no names.
    make_admin_a_member(&w).await;
    let (s, v) = w.call(&w.admin, Method::GET, &presences, None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["items"][0]["status_reason"], "poll_slowed", "{v}");
    let (s, v) = w
        .call(
            &w.admin,
            Method::GET,
            &format!("/v1/agents/{a}/space-bindings"),
            None,
        )
        .await;
    assert_eq!(s, 403, "{v}");
}

#[tokio::test]
async fn presences_are_read_by_users_and_administrators_with_their_binding_count() {
    let w = W::new().await;
    let integ = w.integration(&w.fake, "T1").await;
    let a = w.agent("a1").await;
    let (s, v) = w.attach(&w.wsmember, a, integ, "shared").await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["bindings"], json!({"count": 0}), "{v}");
    binding(&w, a, integ, "c-secret-room").await;
    binding(&w, a, integ, "c-ops").await;
    inactive_binding(&w, a, integ, "c-gone").await;

    let presences = format!("/v1/agents/{a}/presences");
    // `can_use` (a member) and `can_administer` (an org admin without own access).
    for who in [&w.wsmember, &w.wsowner, &w.admin] {
        let (s, v) = w.call(who, Method::GET, &presences, None).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["items"][0]["bindings"], json!({"count": 2}), "{v}");
        assert_eq!(v["items"][0]["handle"], "daneel", "{v}");
        // No channel names in a presence.
        assert!(!v.to_string().contains("secret-room"), "{v}");
    }
    for who in [&w.plain, &w.outsider] {
        let (s, v) = w.call(who, Method::GET, &presences, None).await;
        assert_eq!(s, 404, "{v}");
    }

    // The names: the workspace's owners in their own right (D-538), never a plain member or
    // an administrator who is not one of its people.
    let bindings = format!("/v1/agents/{a}/space-bindings");
    for who in [&w.wsowner, &w.owner] {
        let (s, v) = w.call(who, Method::GET, &bindings, None).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["items"].as_array().unwrap().len(), 2, "{v}");
    }
    let (s, v) = w.call(&w.wsmember, Method::GET, &bindings, None).await;
    assert_eq!(s, 403, "{v}");
    let (s, v) = w.call(&w.admin, Method::GET, &bindings, None).await;
    assert_eq!(s, 403, "{v}");
    assert_eq!(v["error"]["code"], "workspace_access_required", "{v}");
    assert!(!v.to_string().contains("secret-room"), "{v}");
    let (s, v) = w.call(&w.plain, Method::GET, &bindings, None).await;
    assert_eq!(s, 404, "{v}");

    // An administrator reads the summary and changes nothing.
    let (_, v) = w.call(&w.wsowner, Method::GET, &bindings, None).await;
    let id = v["items"][0]["id"].as_str().unwrap().to_owned();
    for (m, path, body) in [
        (
            Method::PATCH,
            format!("/v1/space-bindings/{id}"),
            Some(json!({"listen": "all"})),
        ),
        (Method::DELETE, format!("/v1/space-bindings/{id}"), None),
        (
            Method::POST,
            bindings.clone(),
            Some(json!({"integration_id": integ, "space_ref": "c-new"})),
        ),
        (
            Method::POST,
            presences.clone(),
            Some(json!({"integration_id": integ, "mode": "shared"})),
        ),
    ] {
        let (s, v) = w.call(&w.admin, m.clone(), &path, body).await;
        assert_eq!(s, 403, "{m} {path}: {v}");
    }
    assert_eq!(
        w.count("SELECT count(*) FROM space_bindings WHERE active AND listen = 'mentions'")
            .await,
        2
    );
}

#[tokio::test]
async fn a_workspaces_chats_come_in_one_list_for_its_people_and_administrators() {
    let w = W::new().await;
    let integ = w.integration(&w.fake, "T1").await;
    let a = w.agent("a1").await;
    let b = w.agent("a2").await;
    let quiet = w.agent("quiet").await;
    for agent in [a, b] {
        let (s, v) = w.attach(&w.wsowner, agent, integ, "shared").await;
        assert_eq!(s, 201, "{v}");
    }
    binding(&w, a, integ, "c-secret-room").await;
    // Another workspace of the same organization, with its own person and agent in the chat.
    let other_ws = w.h.workspace(w.org).await;
    w.h.bind_ws(other_ws, w.users.plain, "owner").await;
    let elsewhere = w.h.hosted_agent(w.org, other_ws, "elsewhere").await;
    let (s, v) = w.attach(&w.plain, elsewhere, integ, "shared").await;
    assert_eq!(s, 201, "{v}");

    let path = format!("/v1/workspaces/{}/agent-chats", w.ws);
    for who in [&w.wsmember, &w.wsowner, &w.admin] {
        let (s, v) = w.call(who, Method::GET, &path, None).await;
        assert_eq!(s, 200, "{v}");
        let mut ids: Vec<&str> = v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["agent_id"].as_str().unwrap())
            .collect();
        ids.sort_unstable();
        let mut want = [a.to_string(), b.to_string()];
        want.sort_unstable();
        assert_eq!(
            ids, want,
            "neither the quiet agent nor another workspace's: {v}"
        );
        assert_eq!(
            item(&v, "agent_id", &a.to_string())["presences"],
            json!([{
                "integration_id": integ,
                "connector_id": "fake",
                "platform_label": "fake",
                "tenant_label": "Tenant T1",
                "mode": "shared",
                "handle": "daneel",
                "status": "active",
                "served": true,
                "bindings_count": 1,
            }]),
            "{v}"
        );
        assert!(!v.to_string().contains("secret-room"), "{v}");
        assert!(!v.to_string().contains(&quiet.to_string()), "{v}");
    }

    // A person of another workspace only, and a person of another organization.
    for who in [&w.plain, &w.outsider] {
        let (s, v) = w.call(who, Method::GET, &path, None).await;
        assert_eq!(s, 404, "{v}");
    }
}

#[tokio::test]
async fn a_connections_agents_are_the_organizations_own() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let shared = instance(&w, "T1", json!({"serves": "all"})).await;
    let mine = w.agent("mine").await;
    let theirs = w.h.hosted_agent(b.org, b.ws, "theirs-agent").await;
    presence(&w, mine, w.org, shared, "shared").await;
    presence(&w, theirs, b.org, shared, "dedicated").await;
    binding(&w, mine, shared, "c-secret-room").await;
    binding(&w, theirs, shared, "c-beta-room").await;

    let path =
        |org: Uuid, integ: Uuid| format!("/v1/orgs/{org}/channel-integrations/{integ}/agents");
    for who in [&w.owner, &w.admin] {
        let (s, v) = w.call(who, Method::GET, &path(w.org, shared), None).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(
            v["items"],
            json!([{
                "agent_id": mine,
                "agent_name": "mine",
                "agent_handle": "mine",
                "workspace_id": w.ws,
                "workspace_name": "w",
                "mode": "shared",
                "handle": "h",
                "status": "active",
                "served": true,
                "bindings_count": 1,
            }]),
            "{v}"
        );
        // SEC-183 (3): nothing of the other organization.
        for hidden in ["theirs-agent", B_NAME, "secret-room", "beta-room"] {
            assert!(!v.to_string().contains(hidden), "{hidden}: {v}");
        }
    }
    let (s, v) = w
        .call(&b.owner, Method::GET, &path(b.org, shared), None)
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["items"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["items"][0]["agent_id"], theirs.to_string(), "{v}");

    // Switched off by the organization: still listed, as not served.
    let (s, v) = w
        .call(
            &w.owner,
            Method::PUT,
            &format!("/v1/orgs/{}/channel-integrations/{shared}/use", w.org),
            Some(json!({"in_use": false})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = w
        .call(&w.owner, Method::GET, &path(w.org, shared), None)
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["items"][0]["served"], false, "{v}");

    // Owners and admins only; another organization's own connection is unknown here.
    for who in [&w.wsmember, &w.wsowner, &w.plain] {
        let (s, v) = w.call(who, Method::GET, &path(w.org, shared), None).await;
        assert_eq!(s, 403, "{v}");
    }
    let (s, v) = w
        .call(&b.owner, Method::GET, &path(w.org, shared), None)
        .await;
    assert_eq!(s, 404, "{v}");
    let beta_own = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO channel_integrations (id, org_id, connector_id, tenant_ref, tenant_label,
             config, credentials_ref, status)
         VALUES ($1,$2,'fake','TB','Beta tenant','{}','x','active')",
    )
    .bind(beta_own)
    .bind(b.org)
    .execute(w.h.pool())
    .await
    .unwrap();
    for integ in [beta_own, Uuid::now_v7()] {
        let (s, v) = w
            .call(&w.owner, Method::GET, &path(w.org, integ), None)
            .await;
        assert_eq!(s, 404, "{v}");
    }
}
