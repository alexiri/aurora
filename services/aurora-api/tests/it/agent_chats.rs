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

    // The names: `can_own` and `can_administer`, never a plain member.
    let bindings = format!("/v1/agents/{a}/space-bindings");
    for who in [&w.wsowner, &w.admin] {
        let (s, v) = w.call(who, Method::GET, &bindings, None).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["items"].as_array().unwrap().len(), 2, "{v}");
    }
    let (s, v) = w.call(&w.wsmember, Method::GET, &bindings, None).await;
    assert_eq!(s, 403, "{v}");
    let (s, v) = w.call(&w.plain, Method::GET, &bindings, None).await;
    assert_eq!(s, 404, "{v}");

    // An administrator reads and changes nothing.
    let (_, v) = w.call(&w.admin, Method::GET, &bindings, None).await;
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
