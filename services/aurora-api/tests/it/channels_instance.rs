#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-ICH-1 (docs/13 §5.14; C-1215..C-1221; SEC-183 (1), (3), (5), (6), (7); 18 §Instance
//! integrations: Data, Routes, Connector contract). Two organizations, A (the `channels_mgmt`
//! world) and B, and one platform tenant connected by the instance administrator.

use crate::channels_mgmt::{W, hd, plane, validate_ok};
use crate::common::*;
use aurora_api::domains::connectors::{integration_seal_ctx, presence_seal_ctx};
use aurora_core::Secret;
use aurora_secrets::{Purpose, SealContext, SecretRef};
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

// P6-ICH-2: traffic, linking, the shared bot across organizations and "not served" (same world).
#[path = "channels_instance_traffic.rs"]
mod traffic;

const SECRET: &str = "SECRET-credential-123";
const ADMIN_BASE: &str = "/v1/admin/channel-integrations";

/// Organization B beside the world's organization A: its owner, a plain member, a workspace and
/// the name an organization-A caller must never read.
pub(crate) struct B {
    pub(crate) org: Uuid,
    pub(crate) ws: Uuid,
    pub(crate) owner: String,
    owner_id: Uuid,
    pub(crate) member: String,
    member_id: Uuid,
}

pub(crate) const B_NAME: &str = "Beta-organization-name";
const A_NAME: &str = "Alpha-organization-name";

pub(crate) async fn org_b(w: &W) -> B {
    sqlx::query("UPDATE organizations SET name = $2 WHERE id = $1")
        .bind(w.org)
        .bind(A_NAME)
        .execute(w.h.pool())
        .await
        .unwrap();
    let org = w.h.org().await;
    sqlx::query("UPDATE organizations SET name = $2 WHERE id = $1")
        .bind(org)
        .bind(B_NAME)
        .execute(w.h.pool())
        .await
        .unwrap();
    let ws = w.h.workspace(org).await;
    let owner_id = w.h.user("bowner@x.io", false).await;
    let member_id = w.h.user("bmember@x.io", false).await;
    w.h.member(org, owner_id, "owner", "active").await;
    w.h.member(org, member_id, "member", "active").await;
    w.h.bind_ws(ws, owner_id, "owner").await;
    B {
        org,
        ws,
        owner: cookie(&w.h.good_session(owner_id).await.1),
        owner_id,
        member: cookie(&w.h.good_session(member_id).await.1),
        member_id,
    }
}

/// `POST /v1/admin/channel-integrations` answered by the connector with `tenant`.
async fn admin_create(w: &W, tenant: &str, extra: Value) -> (u16, Value) {
    let mut body = w.create_body(&w.fake);
    if let (Some(b), Some(e)) = (body.as_object_mut(), extra.as_object()) {
        b.extend(e.clone());
    }
    let tenant = tenant.to_owned();
    let (r, _) = tokio::join!(
        w.call(&w.root, Method::POST, ADMIN_BASE, Some(body)),
        w.serve(&w.fake, 1, move |_| validate_ok(&tenant))
    );
    r
}

/// An active instance integration, owned by the connector's replica.
pub(crate) async fn instance(w: &W, tenant: &str, extra: Value) -> Uuid {
    let (s, v) = admin_create(w, tenant, extra).await;
    assert_eq!(s, 201, "{v}");
    w.feed_etag(&w.fake).await;
    v["id"].as_str().unwrap().parse().unwrap()
}

async fn feed(w: &W) -> Value {
    let (s, _, v) = plane(
        &w.h,
        &w.fake.tok,
        Some(w.fake.replica),
        Method::GET,
        "/config",
        None,
    )
    .await;
    assert_eq!(s, 200, "{v}");
    v
}

fn ids(v: &Value, key: &str) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|i| i[key].as_str().unwrap().to_owned())
        .collect()
}

async fn credentials_ref(w: &W, integ: Uuid) -> SecretRef {
    let col: String =
        sqlx::query_scalar("SELECT credentials_ref FROM channel_integrations WHERE id = $1")
            .bind(integ)
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    col.parse().unwrap()
}

async fn seal(w: &W, ctx: &SealContext, value: &Value) -> String {
    w.h.state
        .vault
        .seal(ctx, Secret::from(serde_json::to_vec(value).unwrap()))
        .await
        .unwrap()
        .to_column()
}

async fn opens(w: &W, ctx: &SealContext, column: &str) -> bool {
    let r: SecretRef = column.parse().unwrap();
    w.h.state.vault.open(ctx, &r).await.is_ok()
}

/// A presence written straight into the database (attaching to an instance integration is
/// P6-ICH-2's); a dedicated one gets credentials sealed under the **agent's** organization.
pub(crate) async fn presence(w: &W, agent: Uuid, agent_org: Uuid, integ: Uuid, mode: &str) -> Uuid {
    let id = Uuid::now_v7();
    let (user_ref, creds) = if mode == "dedicated" {
        let sealed = seal(
            w,
            &presence_seal_ctx(id, agent_org),
            &json!({"t": format!("bot-token-{id}")}),
        )
        .await;
        (Some(format!("BOT-{id}")), Some(sealed))
    } else {
        (None, None)
    };
    sqlx::query(
        "INSERT INTO channel_presences (id, agent_id, integration_id, mode, platform_user_ref,
             handle, credentials_ref, status)
         VALUES ($1,$2,$3,$4,$5,'h',$6,'active')",
    )
    .bind(id)
    .bind(agent)
    .bind(integ)
    .bind(mode)
    .bind(user_ref)
    .bind(creds)
    .execute(w.h.pool())
    .await
    .unwrap();
    id
}

pub(crate) async fn binding(w: &W, agent: Uuid, integ: Uuid, space: &str) {
    sqlx::query(
        "INSERT INTO space_bindings (id, integration_id, space_ref, space_label, agent_id)
         VALUES ($1,$2,$3,$3,$4)",
    )
    .bind(Uuid::now_v7())
    .bind(integ)
    .bind(space)
    .bind(agent)
    .execute(w.h.pool())
    .await
    .unwrap();
}

async fn dm_default(w: &W, agent: Uuid, integ: Uuid, platform_user: &str) {
    sqlx::query(
        "INSERT INTO dm_defaults (integration_id, platform_user_ref, agent_id) VALUES ($1,$2,$3)",
    )
    .bind(integ)
    .bind(platform_user)
    .bind(agent)
    .execute(w.h.pool())
    .await
    .unwrap();
}

async fn link(w: &W, integ: Uuid, user: Uuid, platform_user: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO user_links (id, integration_id, platform_user_ref, user_id, method)
         VALUES ($1,$2,$3,$4,'sign_in_link')",
    )
    .bind(id)
    .bind(integ)
    .bind(platform_user)
    .bind(user)
    .execute(w.h.pool())
    .await
    .unwrap();
    id
}

/// `(org_id, actor_kind, critical)` of every audit row of `action` on `target`.
async fn audits(w: &W, action: &str, target: Uuid) -> Vec<(Option<Uuid>, String, bool)> {
    sqlx::query_as(
        "SELECT org_id, actor_kind, critical FROM audit_log
          WHERE action = $1 AND target_id = $2 ORDER BY org_id NULLS FIRST",
    )
    .bind(action)
    .bind(target.to_string())
    .fetch_all(w.h.pool())
    .await
    .unwrap()
}

async fn mails_to(w: &W) -> Vec<String> {
    w.h.state.notices.idle().await;
    let mut to: Vec<String> = w.h.mail.sent().into_iter().map(|m| m.to).collect();
    to.sort();
    to
}

async fn serve_org_ids(w: &W, id: Uuid, serves: &str, org_ids: &[Uuid]) -> (u16, Value) {
    let mut body = json!({"serves": serves});
    if serves == "selected" {
        body["org_ids"] = json!(org_ids);
    }
    w.call(
        &w.root,
        Method::PUT,
        &format!("{ADMIN_BASE}/{id}/served-orgs"),
        Some(body),
    )
    .await
}

async fn switch(w: &W, who: &str, org: Uuid, id: Uuid, in_use: bool) -> (u16, Value) {
    w.call(
        who,
        Method::PUT,
        &format!("/v1/orgs/{org}/channel-integrations/{id}/use"),
        Some(json!({"in_use": in_use})),
    )
    .await
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or_default()
}

// ------------------------------------------------------------------ admin routes

/// C-1216, C-1217, C-1219: every admin route is the instance administrator's. An organization's
/// owner is refused on each, before anything is looked up or queued.
#[tokio::test]
async fn the_admin_routes_need_an_instance_admin() {
    let w = W::new().await;
    let integ = instance(&w, "T1", json!({})).await;
    let create = w.create_body(&w.fake);
    for (method, path, body) in [
        (Method::GET, ADMIN_BASE.to_owned(), None),
        (Method::POST, ADMIN_BASE.to_owned(), Some(create.clone())),
        (
            Method::POST,
            format!("{ADMIN_BASE}:probe"),
            Some(create.clone()),
        ),
        (
            Method::PUT,
            format!("{ADMIN_BASE}/{integ}/served-orgs"),
            Some(json!({"serves": "all"})),
        ),
        (
            Method::POST,
            format!("{ADMIN_BASE}/{integ}/promote"),
            Some(json!({"serves": "all"})),
        ),
    ] {
        for who in [&w.owner, &w.plain] {
            let (s, v) = w.call(who, method.clone(), &path, body.clone()).await;
            assert_eq!(s, 403, "{method} {path}: {v}");
            assert_eq!(code(&v), "instance_admin_required", "{method} {path}");
        }
    }
    assert_eq!(
        w.ops_of("credentials.validate").await.len(),
        1,
        "only the create that set the test up asked the connector"
    );
}

/// C-1216: create seals under the nil organization, audits in the instance log, and the list
/// shows each organization's usage.
#[tokio::test]
async fn an_instance_admin_connects_a_tenant_for_every_organization() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let (s, v) = admin_create(&w, "T1", json!({})).await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["org_id"], Value::Null);
    assert_eq!(v["scope"], "instance");
    assert_eq!(v["serves"], "all");
    assert_eq!(v["served_org_ids"], json!([]));
    assert_eq!(v["status"], "active");
    assert_eq!(v["doorbell"], Value::Null);
    assert!(!v.to_string().contains(SECRET));
    let id: Uuid = v["id"].as_str().unwrap().parse().unwrap();

    // SEC-183 (6): the nil-organization context opens it, and only for this integration.
    let col = credentials_ref(&w, id).await.to_column();
    assert!(opens(&w, &integration_seal_ctx(id, None), &col).await);
    assert!(!opens(&w, &integration_seal_ctx(id, Some(w.org)), &col).await);
    assert!(!opens(&w, &integration_seal_ctx(id, Some(b.org)), &col).await);
    assert!(!opens(&w, &integration_seal_ctx(Uuid::now_v7(), None), &col).await);

    assert_eq!(
        audits(&w, "channel_integration.create", id).await,
        vec![(None, "instance_admin".to_owned(), true)]
    );

    let a1 = w.agent("a1").await;
    let b1 = w.h.hosted_agent(b.org, b.ws, "b1").await;
    presence(&w, a1, w.org, id, "shared").await;
    presence(&w, b1, b.org, id, "shared").await;
    binding(&w, b1, id, "SP1").await;
    dm_default(&w, b1, id, "U1").await;
    let (s, list) = w
        .call(
            &w.root,
            Method::GET,
            &format!("{ADMIN_BASE}?scope=instance&connector_id=fake"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{list}");
    let item = &list["items"][0];
    assert_eq!(item["id"], json!(id));
    assert_eq!(item["org"], Value::Null);
    let usage = item["usage"].as_array().unwrap();
    assert_eq!(usage.len(), 2, "{usage:?}");
    let of = |org: Uuid| {
        usage
            .iter()
            .find(|u| u["org_id"] == json!(org))
            .unwrap()
            .clone()
    };
    assert_eq!(
        of(b.org),
        json!({"org_id": b.org, "org_name": B_NAME, "presences": 1, "bindings": 1, "dm_defaults": 1})
    );
    assert_eq!(of(w.org)["presences"], 1);
    assert_eq!(of(w.org)["bindings"], 0);

    // The promote picker: organizations' integrations of the connector, with their organization.
    let own = w.integration(&w.fake, "T2").await;
    let (s, list) = w
        .call(
            &w.root,
            Method::GET,
            &format!("{ADMIN_BASE}?scope=org&connector_id=fake"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{list}");
    assert_eq!(ids(&list["items"], "id"), vec![own.to_string()]);
    assert_eq!(
        list["items"][0]["org"],
        json!({"id": w.org, "name": A_NAME})
    );
    assert_eq!(list["items"][0]["scope"], "org");
    let (s, list) = w
        .call(
            &w.root,
            Method::GET,
            &format!("{ADMIN_BASE}?connector_id=manual"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{list}");
    assert_eq!(list["items"], json!([]));
}

#[tokio::test]
async fn served_organizations_are_checked_at_create_and_change() {
    let w = W::new().await;
    let b = org_b(&w).await;
    for extra in [
        json!({"serves": "all", "org_ids": [b.org]}),
        json!({"org_ids": [b.org]}),
        json!({"serves": "selected", "org_ids": [Uuid::now_v7()]}),
    ] {
        let mut body = w.create_body(&w.fake);
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (s, v) = w.call(&w.root, Method::POST, ADMIN_BASE, Some(body)).await;
        assert_eq!(s, 422, "{extra}: {v}");
        assert_eq!(code(&v), "invalid_request");
        assert_eq!(
            v["error"]["details"]["fields"][0]["path"], "/org_ids",
            "{v}"
        );
    }
    assert!(w.ops_of("credentials.validate").await.is_empty());
    let id = instance(&w, "T1", json!({"serves": "selected", "org_ids": [b.org]})).await;
    let (s, v) = w
        .call(
            &w.root,
            Method::GET,
            &format!("/v1/channel-integrations/{id}"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["serves"], "selected");
    assert_eq!(v["served_org_ids"], json!([b.org]));
    let (s, v) = serve_org_ids(&w, id, "selected", &[Uuid::now_v7()]).await;
    assert_eq!(s, 422, "{v}");
    assert_eq!(v["error"]["details"]["fields"][0]["path"], "/org_ids");
}

#[tokio::test]
async fn the_admin_probe_stores_nothing() {
    let w = W::new().await;
    let body = w.create_body(&w.fake);
    let path = format!("{ADMIN_BASE}:probe");
    let ((s, v), _) = tokio::join!(
        w.call(&w.root, Method::POST, &path, Some(body)),
        w.serve(&w.fake, 1, |op| {
            assert_eq!(op["payload"]["mode"], "probe");
            json!({"outcome": "ok", "data": {"tenant_ref": "", "tenant_label": "Acme",
                "choices": {"team": [{"value": "t1", "label": "Team one"}]}}})
        })
    );
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["choices"]["team"][0]["value"], "t1");
    assert_eq!(
        w.count("SELECT count(*) FROM channel_integrations").await,
        0
    );
}

/// C-1216: a tenant is bound once, whichever scope has it; only the instance administrator is
/// told which organization has it (SEC-183 (3)).
#[tokio::test]
async fn a_bound_tenant_answers_for_each_scope_and_names_no_organization_to_one() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let instance_id = instance(
        &w,
        "T-INST",
        json!({"serves": "selected", "org_ids": [w.org]}),
    )
    .await;
    let org_owned = w.integration(&w.fake, "T-ORG").await;

    let org_create = |who: String, org: Uuid, tenant: &'static str| {
        let w = &w;
        async move {
            let path = format!("/v1/orgs/{org}/channel-integrations");
            let (r, _) = tokio::join!(
                w.call(&who, Method::POST, &path, Some(w.create_body(&w.fake))),
                w.serve(&w.fake, 1, move |_| validate_ok(tenant))
            );
            r
        }
    };
    // Bound at the instance: offered to A, not to B.
    for (who, org, offered) in [
        (w.owner.clone(), w.org, true),
        (b.owner.clone(), b.org, false),
    ] {
        let (s, v) = org_create(who, org, "T-INST").await;
        assert_eq!(s, 409, "{v}");
        assert_eq!(code(&v), "tenant_already_bound");
        assert_eq!(
            v["error"]["details"],
            json!({"bound_scope": "instance", "offered": offered})
        );
        assert!(!v.to_string().contains(A_NAME) && !v.to_string().contains(&w.org.to_string()));
    }
    // Bound to A: B learns only that an organization has it.
    let (s, v) = org_create(b.owner.clone(), b.org, "T-ORG").await;
    assert_eq!(s, 409, "{v}");
    assert_eq!(v["error"]["details"], json!({"bound_scope": "org"}));
    let text = v.to_string();
    assert!(
        !text.contains(A_NAME) && !text.contains(&w.org.to_string()),
        "{text}"
    );

    // The instance administrator is told which one, and that it can be promoted.
    let (s, v) = admin_create(&w, "T-ORG", json!({})).await;
    assert_eq!(s, 409, "{v}");
    assert_eq!(code(&v), "tenant_already_bound");
    assert_eq!(
        v["error"]["details"],
        json!({"bound_scope": "org", "org": {"id": w.org, "name": A_NAME}, "promotable": true,
               "integration_id": org_owned, "tenant_label": "Tenant T-ORG"})
    );
    let (s, v) = admin_create(&w, "T-INST", json!({})).await;
    assert_eq!(s, 409, "{v}");
    assert_eq!(v["error"]["details"], json!({"bound_scope": "instance"}));
    // The refused creates left nothing behind.
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM channel_integrations ORDER BY id")
        .fetch_all(w.h.pool())
        .await
        .unwrap();
    let mut want = vec![instance_id, org_owned];
    want.sort();
    assert_eq!(left, want);
}

// ------------------------------------------------------------ served organizations

#[tokio::test]
async fn served_organizations_and_the_organizations_switch() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let id = instance(&w, "T1", json!({})).await;
    let b1 = w.h.hosted_agent(b.org, b.ws, "b1").await;
    presence(&w, b1, b.org, id, "shared").await;
    let list_of = |who: String, org: Uuid| {
        let w = &w;
        async move {
            let (s, v) = w
                .call(
                    &who,
                    Method::GET,
                    &format!("/v1/orgs/{org}/channel-integrations"),
                    None,
                )
                .await;
            assert_eq!(s, 200, "{v}");
            v["items"].as_array().unwrap().clone()
        }
    };
    assert_eq!(list_of(b.owner.clone(), b.org).await.len(), 1);

    // B switches it off: still listed (offered), not in use. Only owners and admins may.
    assert_eq!(switch(&w, &b.member, b.org, id, false).await.0, 403);
    assert_eq!(switch(&w, &w.owner, b.org, id, false).await.0, 404);
    let (s, v) = switch(&w, &b.owner, b.org, id, false).await;
    assert_eq!((s, &v), (200, &json!({"in_use": false})));
    let listed = list_of(b.owner.clone(), b.org).await;
    assert_eq!(listed[0]["in_use"], false);
    assert_eq!(
        audits(&w, "channel_integration.org_use_off", id).await,
        vec![(Some(b.org), "user".to_owned(), false)]
    );
    // Nothing was deleted.
    assert_eq!(w.count("SELECT count(*) FROM channel_presences").await, 1);
    w.h.state.notices.idle().await;
    w.h.mail.clear();

    // The instance administrator offers it to A only: B loses the offer and is told once each.
    let (s, v) = serve_org_ids(&w, id, "selected", &[w.org]).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["serves"], "selected");
    assert_eq!(v["served_org_ids"], json!([w.org]));
    assert_eq!(list_of(b.owner.clone(), b.org).await, Vec::<Value>::new());
    assert_eq!(
        switch(&w, &b.owner, b.org, id, true).await.0,
        404,
        "not offered"
    );
    assert_eq!(
        audits(&w, "channel_integration.unserve", id).await,
        vec![
            (None, "instance_admin".to_owned(), false),
            (Some(b.org), "instance_admin".to_owned(), false)
        ]
    );
    assert!(audits(&w, "channel_integration.serve", id).await.is_empty());
    assert_eq!(mails_to(&w).await, vec!["bowner@x.io".to_owned()]);
    let body = w.h.mail.sent()[0].body.clone();
    assert!(body.contains("Tenant T1"), "{body}");
    assert!(body.contains("1 agent "), "{body}");
    assert!(!body.contains(A_NAME), "{body}");

    // Offered again: B's own switch is kept (tighten-only) until B turns it on.
    let (s, _) = serve_org_ids(&w, id, "all", &[]).await;
    assert_eq!(s, 200);
    let listed = list_of(b.owner.clone(), b.org).await;
    assert_eq!(listed[0]["in_use"], false, "the switch survived");
    assert_eq!(
        audits(&w, "channel_integration.serve", id).await,
        vec![
            (None, "instance_admin".to_owned(), false),
            (Some(b.org), "instance_admin".to_owned(), false)
        ]
    );
    let (s, v) = switch(&w, &b.owner, b.org, id, true).await;
    assert_eq!((s, &v), (200, &json!({"in_use": true})));
    assert_eq!(
        w.count("SELECT count(*) FROM channel_integration_orgs")
            .await,
        0,
        "a row with both flags false is deleted"
    );

    // An organization's own integration has neither route.
    let own = w.integration(&w.fake, "T2").await;
    let (s, v) = serve_org_ids(&w, own, "all", &[]).await;
    assert_eq!(s, 409, "{v}");
    assert_eq!(code(&v), "not_instance_integration");
    assert_eq!(switch(&w, &w.owner, w.org, own, false).await.0, 404);
    assert_eq!(serve_org_ids(&w, Uuid::now_v7(), "all", &[]).await.0, 404);
}

// ---------------------------------------------------------------- routes by scope

/// C-1218, C-1220, SEC-183 (1), (3): an offered organization reads its own view only; nothing
/// is changed through an organization's rights.
#[tokio::test]
async fn an_organizations_rights_read_an_offered_integration_and_change_nothing() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let id = instance(&w, "T1", json!({"serves": "selected", "org_ids": [b.org]})).await;
    let a1 = w.agent("a1").await;
    let b1 = w.h.hosted_agent(b.org, b.ws, "b1").await;
    // A row of an organization that is not offered must not show in anyone else's counts.
    presence(&w, a1, w.org, id, "shared").await;
    presence(&w, b1, b.org, id, "shared").await;
    binding(&w, a1, id, "SP-A").await;
    dm_default(&w, a1, id, "UA").await;

    let (s, v) = w
        .call(
            &b.owner,
            Method::GET,
            &format!("/v1/orgs/{}/channel-integrations", b.org),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let item = &v["items"][0];
    assert_eq!(item["scope"], "instance");
    assert_eq!(item["org_id"], Value::Null);
    assert_eq!(item["editable"], false);
    assert_eq!(item["in_use"], true);
    assert_eq!(
        item["usage_here"],
        json!({"presences": 1, "bindings": 0, "dm_defaults": 0})
    );
    assert!(item.get("served_org_ids").is_none(), "{item}");
    assert!(!item.to_string().contains(&w.org.to_string()), "{item}");

    let one = format!("/v1/channel-integrations/{id}");
    let (s, v) = w.call(&b.owner, Method::GET, &one, None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["editable"], false);
    assert_eq!(v["usage_here"]["presences"], 1);
    assert!(v.get("served_org_ids").is_none(), "{v}");
    assert!(!v.to_string().contains(SECRET));
    // A plain member of an offered organization: forbidden. An unoffered owner: no such thing.
    assert_eq!(w.call(&b.member, Method::GET, &one, None).await.0, 403);
    assert_eq!(w.call(&w.owner, Method::GET, &one, None).await.0, 404);
    assert_eq!(w.call(&w.outsider, Method::GET, &one, None).await.0, 404);
    // A's list does not show it.
    let (_, v) = w
        .call(
            &w.owner,
            Method::GET,
            &format!("/v1/orgs/{}/channel-integrations", w.org),
            None,
        )
        .await;
    assert_eq!(v["items"], json!([]));

    for (method, path, body) in [
        (
            Method::PATCH,
            one.clone(),
            Some(json!({"status": "disabled"})),
        ),
        (
            Method::PATCH,
            one.clone(),
            Some(json!({"config": {"verified_email_autolink": true}})),
        ),
        (Method::DELETE, one.clone(), None),
        (Method::POST, format!("{one}/doorbell-secret"), None),
    ] {
        let (s, v) = w.call(&b.owner, method.clone(), &path, body.clone()).await;
        assert_eq!(s, 403, "offered owner {method} {path}: {v}");
        let (s, _) = w.call(&w.owner, method.clone(), &path, body.clone()).await;
        assert_eq!(s, 404, "unoffered owner {method} {path}");
    }
    assert_eq!(
        w.count("SELECT count(*) FROM channel_integrations WHERE status = 'active'")
            .await,
        1
    );

    // The instance administrator may, and the change is audited in the instance log.
    let (s, v) = w
        .call(
            &w.root,
            Method::PATCH,
            &one,
            Some(json!({"status": "disabled"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["status"], "disabled");
    assert_eq!(v["scope"], "instance");
    assert_eq!(
        audits(&w, "channel_integration.update", id).await,
        vec![(None, "instance_admin".to_owned(), true)]
    );
    // The doorbell rule is reached (this connector has none).
    let (s, v) = w
        .call(
            &w.root,
            Method::POST,
            &format!("{one}/doorbell-secret"),
            None,
        )
        .await;
    assert_eq!(s, 422, "{v}");
    assert_eq!(code(&v), "doorbell_unsupported");
}

/// C-1216 with credentials: an instance admin's new credentials are sealed under the nil
/// organization too.
#[tokio::test]
async fn new_credentials_of_an_instance_integration_stay_under_the_nil_organization() {
    let w = W::new().await;
    let id = instance(&w, "T1", json!({})).await;
    let one = format!("/v1/channel-integrations/{id}");
    let ((s, v), _) = tokio::join!(
        w.call(
            &w.root,
            Method::PATCH,
            &one,
            Some(json!({"credentials": {"token": "second"}})),
        ),
        w.serve(&w.fake, 1, |_| validate_ok("T1"))
    );
    assert_eq!(s, 200, "{v}");
    let col = credentials_ref(&w, id).await.to_column();
    assert!(opens(&w, &integration_seal_ctx(id, None), &col).await);
    assert_eq!(
        feed(&w).await["integrations"][0]["credentials"]["token"],
        "second"
    );
}

/// C-1218: user links of an instance integration.
#[tokio::test]
async fn an_organization_sees_its_own_members_links_and_changes_none() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let id = instance(
        &w,
        "T1",
        json!({"serves": "selected", "org_ids": [w.org, b.org]}),
    )
    .await;
    let links = format!("/v1/channel-integrations/{id}/user-links");
    let a_link = link(&w, id, w.users.plain, "UA").await;
    let b_link = link(&w, id, b.member_id, "UB").await;
    let outsider_link = link(&w, id, w.users.outsider, "UO").await;

    let listed = |who: String| {
        let w = &w;
        let links = links.clone();
        async move {
            let (s, v) = w.call(&who, Method::GET, &links, None).await;
            assert_eq!(s, 200, "{v}");
            let mut got = ids(&v["items"], "id");
            got.sort();
            got
        }
    };
    assert_eq!(listed(b.owner.clone()).await, vec![b_link.to_string()]);
    assert_eq!(listed(w.owner.clone()).await, vec![a_link.to_string()]);
    let mut all = vec![
        a_link.to_string(),
        b_link.to_string(),
        outsider_link.to_string(),
    ];
    all.sort();
    assert_eq!(listed(w.root.clone()).await, all);
    assert_eq!(w.call(&b.member, Method::GET, &links, None).await.0, 403);
    assert_eq!(w.call(&w.outsider, Method::GET, &links, None).await.0, 404);

    let body = json!({"platform_user_ref": "UB2", "user_id": b.owner_id});
    let (s, v) = w
        .call(&b.owner, Method::POST, &links, Some(body.clone()))
        .await;
    assert_eq!(s, 403, "{v}");
    assert_eq!(code(&v), "instance_integration");
    let (s, v) = w
        .call(
            &b.owner,
            Method::DELETE,
            &format!("/v1/user-links/{b_link}"),
            None,
        )
        .await;
    assert_eq!(s, 403, "{v}");
    assert_eq!(code(&v), "instance_integration");
    // Another organization's member's link is not even there for B.
    let (s, _) = w
        .call(
            &b.owner,
            Method::DELETE,
            &format!("/v1/user-links/{a_link}"),
            None,
        )
        .await;
    assert_eq!(s, 404);
    assert_eq!(w.count("SELECT count(*) FROM user_links").await, 3);

    // The instance administrator links an active member of a served organization only.
    let (s, v) = w
        .call(
            &w.root,
            Method::POST,
            &links,
            Some(json!({"platform_user_ref": "UX", "user_id": w.users.outsider})),
        )
        .await;
    assert_eq!(s, 400, "{v}");
    let (s, v) = w.call(&w.root, Method::POST, &links, Some(body)).await;
    assert_eq!(s, 201, "{v}");
    let made: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        audits(&w, "user_link.create", made).await,
        vec![(None, "instance_admin".to_owned(), true)]
    );
    let (s, v) = w
        .call(
            &w.root,
            Method::DELETE,
            &format!("/v1/user-links/{made}"),
            None,
        )
        .await;
    assert_eq!(s, 204, "{v}");
    assert_eq!(
        audits(&w, "user_link.delete", made).await,
        vec![(None, "instance_admin".to_owned(), true)]
    );
    // A person still deletes their own.
    let (s, v) = w
        .call(
            &b.member,
            Method::DELETE,
            &format!("/v1/me/channel-links/{b_link}"),
            None,
        )
        .await;
    assert_eq!(s, 204, "{v}");
}

#[tokio::test]
async fn connector_availability_names_the_integrations_offered_to_the_caller() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let id = instance(&w, "T1", json!({"serves": "selected", "org_ids": [b.org]})).await;
    let of = |who: String| {
        let w = &w;
        async move {
            let (s, v) = w
                .call(&who, Method::GET, "/v1/connector-availability", None)
                .await;
            assert_eq!(s, 200, "{v}");
            v["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["connector_id"] == "fake")
                .unwrap()
                .clone()
        }
    };
    let seen = of(b.owner.clone()).await;
    assert_eq!(
        seen["instance_integrations"],
        json!([{"integration_id": id, "tenant_label": "Tenant T1", "in_use": true,
                "org_ids": [b.org]}])
    );
    assert_eq!(seen["can_connect"], true);
    assert_eq!(
        of(w.owner.clone()).await["instance_integrations"],
        json!([])
    );
    assert_eq!(switch(&w, &b.owner, b.org, id, false).await.0, 200);
    assert_eq!(
        of(b.owner.clone()).await["instance_integrations"][0]["in_use"],
        false
    );
}

// ------------------------------------------- the shapes the screens need (P6-ICH-3)

/// C-1216: the instance administrator's 409 for an organization's tenant names the
/// integration to promote; the organization route names no organization and no integration.
#[tokio::test]
async fn only_the_admin_409_names_the_integration_to_promote() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let owned = w.integration(&w.fake, "T-ORG").await;

    let (s, v) = admin_create(&w, "T-ORG", json!({})).await;
    assert_eq!(s, 409, "{v}");
    assert_eq!(
        v["error"]["details"],
        json!({
            "bound_scope": "org",
            "org": {"id": w.org, "name": A_NAME},
            "promotable": true,
            "integration_id": owned,
            "tenant_label": "Tenant T-ORG",
        })
    );

    let path = format!("/v1/orgs/{}/channel-integrations", b.org);
    let ((s, v), _) = tokio::join!(
        w.call(&b.owner, Method::POST, &path, Some(w.create_body(&w.fake))),
        w.serve(&w.fake, 1, |_| validate_ok("T-ORG"))
    );
    assert_eq!(s, 409, "{v}");
    assert_eq!(v["error"]["details"], json!({"bound_scope": "org"}));
    let text = v.to_string();
    for secret in [
        owned.to_string(),
        w.org.to_string(),
        A_NAME.to_owned(),
        "Tenant T-ORG".to_owned(),
    ] {
        assert!(!text.contains(&secret), "{secret} in {text}");
    }
}

/// C-1218: the instance administrator's list of an instance integration's links says through
/// which served organizations each person is there. Nobody else is told, and no other list
/// carries it.
#[tokio::test]
async fn only_the_instance_admins_link_list_names_each_persons_served_organizations() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let id = instance(&w, "T1", json!({})).await;
    // `plain` is in A and, suspended, in a third organization; B's member also joins A, which
    // then switches the integration off.
    let third = w.h.org().await;
    w.h.member(third, w.users.plain, "member", "suspended")
        .await;
    w.h.member(w.org, b.member_id, "member", "active").await;
    let a_link = link(&w, id, w.users.plain, "UA").await;
    let b_link = link(&w, id, b.member_id, "UB").await;
    let nowhere = w.h.user("nowhere@x.io", false).await;
    let lone_link = link(&w, id, nowhere, "UN").await;
    let links = format!("/v1/channel-integrations/{id}/user-links");

    let orgs_of = |v: &Value, link: Uuid| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == json!(link))
            .unwrap()["orgs"]
            .clone()
    };
    let (s, v) = w.call(&w.root, Method::GET, &links, None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(orgs_of(&v, a_link), json!([{"id": w.org, "name": A_NAME}]));
    assert_eq!(
        orgs_of(&v, b_link),
        json!([{"id": w.org, "name": A_NAME}, {"id": b.org, "name": B_NAME}])
    );
    assert_eq!(orgs_of(&v, lone_link), json!([]));

    // Served, not merely offered: A switched it off.
    assert_eq!(switch(&w, &w.owner, w.org, id, false).await.0, 200);
    let (_, v) = w.call(&w.root, Method::GET, &links, None).await;
    assert_eq!(orgs_of(&v, a_link), json!([]));
    assert_eq!(orgs_of(&v, b_link), json!([{"id": b.org, "name": B_NAME}]));

    // An organization's filtered list carries no `orgs` at all.
    for who in [&w.owner, &b.owner] {
        let (s, v) = w.call(who, Method::GET, &links, None).await;
        assert_eq!(s, 200, "{v}");
        assert!(!v["items"].as_array().unwrap().is_empty(), "{v}");
        for item in v["items"].as_array().unwrap() {
            assert!(item.get("orgs").is_none(), "{item}");
        }
    }
    // Nor does the person's own list, or an organization integration's, even for the instance
    // administrator who administers that organization.
    let (_, v) = w
        .call(&b.member, Method::GET, "/v1/me/channel-links", None)
        .await;
    assert!(v["items"][0].get("orgs").is_none(), "{v}");
    let own = w.integration(&w.fake, "T2").await;
    link(&w, own, w.users.plain, "UA2").await;
    let root_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'root@x.io'")
        .fetch_one(w.h.pool())
        .await
        .unwrap();
    w.h.member(w.org, root_id, "admin", "active").await;
    let (s, v) = w
        .call(
            &w.root,
            Method::GET,
            &format!("/v1/channel-integrations/{own}/user-links"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert!(v["items"][0].get("orgs").is_none(), "{v}");
}

/// C-1220: `org_ids` lists the caller's own served organizations: never one they are not an
/// active member of, nor one that switched the integration off.
#[tokio::test]
async fn availability_lists_only_the_callers_served_organizations() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let id = instance(&w, "T1", json!({})).await;
    // B's member is also in A; a third organization suspended them; a fourth they never joined.
    w.h.member(w.org, b.member_id, "member", "active").await;
    let suspended = w.h.org().await;
    w.h.member(suspended, b.member_id, "member", "suspended")
        .await;
    let stranger = w.h.org().await;
    let item = || async {
        let (s, v) = w
            .call(&b.member, Method::GET, "/v1/connector-availability", None)
            .await;
        assert_eq!(s, 200, "{v}");
        let text = v.to_string();
        for other in [suspended, stranger] {
            assert!(!text.contains(&other.to_string()), "{other} in {text}");
        }
        let found = v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["connector_id"] == "fake")
            .unwrap()["instance_integrations"][0]
            .clone();
        assert_eq!(found["integration_id"], json!(id));
        found
    };
    let mut both = vec![w.org, b.org];
    both.sort();
    let seen = item().await;
    assert_eq!(seen["org_ids"], json!(both));
    assert_eq!(seen["in_use"], true);

    assert_eq!(switch(&w, &w.owner, w.org, id, false).await.0, 200);
    assert_eq!(item().await["org_ids"], json!([b.org]));

    // Offered everywhere it still is, served nowhere of theirs.
    assert_eq!(switch(&w, &b.owner, b.org, id, false).await.0, 200);
    let seen = item().await;
    assert_eq!(seen["org_ids"], json!([]));
    assert_eq!(seen["in_use"], false);
}

// --------------------------------------------------------- the connector contract

/// C-1221, SEC-183 (5) the feed half and (7): the nil organization with `scope: "instance"`,
/// and an unserved organization's presences and bindings are not there at all.
#[tokio::test]
async fn the_feed_carries_the_nil_organization_and_omits_unserved_organizations() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let id = instance(&w, "T1", json!({})).await;
    let a1 = w.agent("a1").await;
    let a2 = w.agent("a2").await;
    let b1 = w.h.hosted_agent(b.org, b.ws, "b1").await;
    let b2 = w.h.hosted_agent(b.org, b.ws, "b2").await;
    let pa = presence(&w, a1, w.org, id, "shared").await;
    let pa2 = presence(&w, a2, w.org, id, "dedicated").await;
    let pb = presence(&w, b1, b.org, id, "shared").await;
    let pb2 = presence(&w, b2, b.org, id, "dedicated").await;
    binding(&w, a1, id, "SP-A").await;
    binding(&w, b1, id, "SP-B").await;

    let all = feed(&w).await;
    let integ = &all["integrations"][0];
    assert_eq!(integ["org_id"], json!(Uuid::nil()));
    assert_eq!(integ["scope"], "instance");
    assert_eq!(integ["credentials"]["token"], SECRET);
    let typed: aurora_protocol::connector::ConfigResponse =
        serde_json::from_value(all.clone()).unwrap();
    assert_eq!(typed.integrations[0].org_id, Uuid::nil());
    let mut got = ids(&all["presences"], "id");
    got.sort();
    let mut want: Vec<String> = [pa, pa2, pb, pb2].iter().map(Uuid::to_string).collect();
    want.sort();
    assert_eq!(got, want);
    // A dedicated presence's credentials opened under its agent's organization.
    let served = all["presences"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == json!(pb2))
        .unwrap()
        .clone();
    assert_eq!(served["credentials"]["t"], format!("bot-token-{pb2}"));
    let etag = w.feed_etag(&w.fake).await;

    let only_a = |feed: Value| {
        let mut got = ids(&feed["presences"], "id");
        got.sort();
        let mut want = vec![pa.to_string(), pa2.to_string()];
        want.sort();
        assert_eq!(got, want);
        assert_eq!(ids(&feed["space_bindings"], "space_ref"), vec!["SP-A"]);
        assert!(!feed.to_string().contains(&b1.to_string()));
    };
    // B switches it off.
    assert_eq!(switch(&w, &b.owner, b.org, id, false).await.0, 200);
    only_a(feed(&w).await);
    assert_ne!(w.feed_etag(&w.fake).await, etag, "the connector re-reads");
    // Offered to selected organizations without B.
    assert_eq!(switch(&w, &b.owner, b.org, id, true).await.0, 200);
    assert_eq!(serve_org_ids(&w, id, "selected", &[w.org]).await.0, 200);
    only_a(feed(&w).await);
    // The rows stay, and serving again brings them back.
    assert_eq!(w.count("SELECT count(*) FROM channel_presences").await, 4);
    assert_eq!(serve_org_ids(&w, id, "all", &[]).await.0, 200);
    assert_eq!(feed(&w).await["presences"].as_array().unwrap().len(), 4);
}

/// An organization's own integration is served as before, without `scope`.
#[tokio::test]
async fn the_feed_of_an_organizations_integration_is_unchanged() {
    let w = W::new().await;
    w.integration(&w.fake, "T1").await;
    let v = feed(&w).await;
    assert_eq!(v["integrations"][0]["org_id"], json!(w.org));
    assert!(v["integrations"][0].get("scope").is_none(), "{v}");
}

/// The connector's write-back keeps each credential under the context it is sealed in.
#[tokio::test]
async fn a_write_back_keeps_each_credential_under_its_own_organization() {
    let w = W::new().await;
    let b = org_b(&w).await;
    let id = instance(&w, "T1", json!({})).await;
    let b1 = w.h.hosted_agent(b.org, b.ws, "b1").await;
    let pb = presence(&w, b1, b.org, id, "dedicated").await;
    for target in [json!({"integration_id": id}), json!({"presence_id": pb})] {
        let (s, _, v) = plane(
            &w.h,
            &w.fake.tok,
            Some(w.fake.replica),
            Method::POST,
            "/credentials",
            Some(json!({"target": target, "expected_version": 1, "credentials": {"t": "rotated"}})),
        )
        .await;
        assert_eq!(s, 200, "{target}: {v}");
    }
    let col = credentials_ref(&w, id).await.to_column();
    assert!(opens(&w, &integration_seal_ctx(id, None), &col).await);
    let col: String =
        sqlx::query_scalar("SELECT credentials_ref FROM channel_presences WHERE id = $1")
            .bind(pb)
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    assert!(opens(&w, &presence_seal_ctx(pb, b.org), &col).await);
    assert!(!opens(&w, &presence_seal_ctx(pb, Uuid::nil()), &col).await);
}

/// SEC-183 (5): a connector whose config is stale cannot write a presence's credentials once its
/// agent's organization is no longer served: the presence is as unknown, and nothing changes.
#[tokio::test]
async fn a_write_back_for_an_unserved_organizations_presence_is_refused() {
    let (w, mem) = W::with_memory_store().await;
    let b = org_b(&w).await;
    let id = instance(&w, "T1", json!({})).await;
    let b1 = w.h.hosted_agent(b.org, b.ws, "b1").await;
    let pb = presence(&w, b1, b.org, id, "dedicated").await;
    let write = |target: Value, version: i64| {
        let w = &w;
        async move {
            let (s, _, v) = plane(
                &w.h,
                &w.fake.tok,
                Some(w.fake.replica),
                Method::POST,
                "/credentials",
                Some(json!({"target": target, "expected_version": version,
                            "credentials": {"t": "rotated"}})),
            )
            .await;
            (s, v)
        }
    };
    let stored = || async {
        sqlx::query_as::<_, (String, i64)>(
            "SELECT credentials_ref, credentials_version FROM channel_presences WHERE id = $1",
        )
        .bind(pb)
        .fetch_one(w.h.pool())
        .await
        .unwrap()
    };
    let (s, v) = write(json!({"presence_id": pb}), 1).await;
    assert_eq!(s, 200, "{v}");
    let unknown = write(json!({"presence_id": Uuid::now_v7()}), 2).await;
    assert_eq!(unknown.0, 404, "{}", unknown.1);

    // Switched off by the organization, then no longer offered by the instance administrator.
    assert_eq!(switch(&w, &b.owner, b.org, id, false).await.0, 200);
    let before = (stored().await, mem.managed_count());
    for version in [2, 1] {
        assert_eq!(write(json!({"presence_id": pb}), version).await, unknown);
    }
    assert_eq!(switch(&w, &b.owner, b.org, id, true).await.0, 200);
    assert_eq!(serve_org_ids(&w, id, "selected", &[w.org]).await.0, 200);
    assert_eq!(write(json!({"presence_id": pb}), 2).await, unknown);
    assert_eq!((stored().await, mem.managed_count()), before);
    // The integration's own credential is still the connector's to rotate.
    let (s, v) = write(json!({"integration_id": id}), 1).await;
    assert_eq!(s, 200, "{v}");

    // Served again: the write-back works again.
    assert_eq!(serve_org_ids(&w, id, "all", &[]).await.0, 200);
    let (s, v) = write(json!({"presence_id": pb}), 2).await;
    assert_eq!(s, 200, "{v}");
}

/// `secrets migrate` follows the same rules: nil for an instance integration, the agent's
/// organization for a presence.
#[tokio::test]
async fn secrets_migrate_moves_an_instance_integration_and_its_presences() {
    let (w, mem) = W::with_memory_store().await;
    let b = org_b(&w).await;
    let id = instance(&w, "T1", json!({})).await;
    let b1 = w.h.hosted_agent(b.org, b.ws, "b1").await;
    let pb = presence(&w, b1, b.org, id, "dedicated").await;
    let token = Uuid::now_v7();
    user_token(&w, token, b.member_id, id, "UB", None).await;
    let before = mem.managed_count();
    assert!(before >= 3);
    let summary = aurora_api::secrets_migrate::run(
        w.h.pool(),
        &w.h.state.vault,
        &aurora_api::secrets_migrate::Options {
            to: "inline".into(),
            purpose: None,
            dry_run: false,
            discard_grace: std::time::Duration::ZERO,
            batch: 100,
            rekey_active: None,
            keep_instance_settings_inline: true,
            progress: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(summary.failed(), 0, "{}", summary.render(false));
    let col = credentials_ref(&w, id).await.to_column();
    assert!(col.starts_with("inline:") || !col.contains("memory"));
    assert!(opens(&w, &integration_seal_ctx(id, None), &col).await);
    let col: String =
        sqlx::query_scalar("SELECT credentials_ref FROM channel_presences WHERE id = $1")
            .bind(pb)
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    assert!(opens(&w, &presence_seal_ctx(pb, b.org), &col).await);
    let col: String = sqlx::query_scalar("SELECT token_ref FROM user_tokens WHERE id = $1")
        .bind(token)
        .fetch_one(w.h.pool())
        .await
        .unwrap();
    assert!(opens(&w, &user_token_ctx(token, Uuid::nil()), &col).await);
}

// ------------------------------------------------------------------------ promote

fn user_token_ctx(token: Uuid, org: Uuid) -> SealContext {
    SealContext {
        purpose: Purpose::UserToken,
        owner_id: token,
        org_id: org,
        workspace_id: None,
    }
}

/// A person's chat token, sealed as `user_tokens` seals it (`org` `None`: the nil organization).
async fn user_token(w: &W, id: Uuid, user: Uuid, integ: Uuid, platform: &str, org: Option<Uuid>) {
    let ctx = user_token_ctx(id, org.unwrap_or_else(Uuid::nil));
    let sealed =
        w.h.state
            .vault
            .seal(&ctx, Secret::from(b"personal-token".to_vec()))
            .await
            .unwrap()
            .to_column();
    sqlx::query(
        "INSERT INTO user_tokens (id, user_id, integration_id, platform_user_ref,
             platform_user_label, token_ref, status)
         VALUES ($1,$2,$3,$4,'me',$5,'active')",
    )
    .bind(id)
    .bind(user)
    .bind(integ)
    .bind(platform)
    .bind(sealed)
    .execute(w.h.pool())
    .await
    .unwrap();
}

/// Every row hanging off an integration, so a promote can be seen to keep all of them.
async fn rows_of(w: &W, integ: Uuid) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    for table in [
        "channel_presences",
        "space_bindings",
        "user_links",
        "dm_defaults",
        "thread_links",
        "user_tokens",
    ] {
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM {table} WHERE integration_id = $1"
        )))
        .bind(integ)
        .fetch_one(w.h.pool())
        .await
        .unwrap();
        out.push((table.to_owned(), n));
    }
    out
}

/// An organization's integration with one of everything.
async fn furnished(w: &W) -> (Uuid, Uuid, Uuid, String) {
    let integ = w.integration(&w.fake, "T1").await;
    let a1 = w.agent("a1").await;
    let a2 = w.agent("a2").await;
    let p = w.dedicated(a1, integ, "BOT-1").await;
    assert_eq!(w.attach(&w.owner, a2, integ, "shared").await.0, 201);
    binding(w, a2, integ, "SP1").await;
    dm_default(w, a2, integ, "U1").await;
    link(w, integ, w.users.plain, "U1").await;
    let conv = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO conversations (id, agent_id, workspace_id, kind, external_ref, last_activity_at)
         VALUES ($1,$2,$3,'api',$1::text, now())",
    )
    .bind(conv)
    .bind(a2)
    .bind(w.ws)
    .execute(w.h.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO thread_links (id, integration_id, agent_id, conversation_id, kind, space_ref,
             thread_ref, sender) VALUES ($1,$2,$3,$4,'group','SP1','m1','\"shared\"')",
    )
    .bind(Uuid::now_v7())
    .bind(integ)
    .bind(a2)
    .bind(conv)
    .execute(w.h.pool())
    .await
    .unwrap();
    let token = Uuid::now_v7();
    user_token(w, token, w.users.plain, integ, "U1", Some(w.org)).await;
    let presence_ref: String =
        sqlx::query_scalar("SELECT credentials_ref FROM channel_presences WHERE id = $1")
            .bind(p)
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    (integ, p, token, presence_ref)
}

async fn token_ref(w: &W, token: Uuid) -> String {
    sqlx::query_scalar("SELECT token_ref FROM user_tokens WHERE id = $1")
        .bind(token)
        .fetch_one(w.h.pool())
        .await
        .unwrap()
}

async fn promote(w: &W, id: Uuid, body: Value) -> (u16, Value) {
    w.call(
        &w.root,
        Method::POST,
        &format!("{ADMIN_BASE}/{id}/promote"),
        Some(body),
    )
    .await
}

/// C-1219, SEC-183 (6): promote keeps every row, re-seals under the nil organization and
/// discards the old copies; the former organization is always selected.
#[tokio::test]
async fn promote_keeps_every_row_and_the_old_references_no_longer_open() {
    let (w, mem) = W::with_memory_store().await;
    let b = org_b(&w).await;
    let (integ, p, token, presence_ref) = furnished(&w).await;
    sqlx::query(
        "UPDATE channel_integrations SET config = config || '{\"verified_email_autolink\": true}'
          WHERE id = $1",
    )
    .bind(integ)
    .execute(w.h.pool())
    .await
    .unwrap();
    let before = rows_of(&w, integ).await;
    assert!(before.iter().all(|(_, n)| *n >= 1), "{before:?}");
    let old_integration = credentials_ref(&w, integ).await.to_column();
    let old_token = token_ref(&w, token).await;
    let stored = mem.managed_count();
    w.h.state.notices.idle().await;
    w.h.mail.clear();

    let (s, v) = promote(&w, integ, json!({"serves": "selected", "org_ids": [b.org]})).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["id"], json!(integ));
    assert_eq!(v["scope"], "instance");
    assert_eq!(v["org_id"], Value::Null);
    assert_eq!(v["serves"], "selected");
    assert_eq!(v["config"]["verified_email_autolink"], true);
    assert_eq!(v["shared_bot"]["handle"], "daneel");
    let mut served: Vec<String> = v["served_org_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    served.sort();
    let mut want = vec![w.org.to_string(), b.org.to_string()];
    want.sort();
    assert_eq!(served, want, "the former organization is always selected");
    assert_eq!(rows_of(&w, integ).await, before, "every row is kept");

    let new_integration = credentials_ref(&w, integ).await.to_column();
    let new_token = token_ref(&w, token).await;
    assert_ne!(new_integration, old_integration);
    assert_ne!(new_token, old_token);
    assert!(opens(&w, &integration_seal_ctx(integ, None), &new_integration).await);
    assert!(
        !opens(
            &w,
            &integration_seal_ctx(integ, Some(w.org)),
            &new_integration
        )
        .await
    );
    assert!(opens(&w, &user_token_ctx(token, Uuid::nil()), &new_token).await);
    for ctx in [
        integration_seal_ctx(integ, Some(w.org)),
        integration_seal_ctx(integ, None),
    ] {
        assert!(
            !opens(&w, &ctx, &old_integration).await,
            "old reference discarded"
        );
    }
    for org in [w.org, Uuid::nil()] {
        assert!(!opens(&w, &user_token_ctx(token, org), &old_token).await);
    }
    assert_eq!(
        mem.managed_count(),
        stored,
        "nothing orphaned, nothing lost"
    );
    // A presence's credentials stay as they are, under the agent's organization.
    let now: String =
        sqlx::query_scalar("SELECT credentials_ref FROM channel_presences WHERE id = $1")
            .bind(p)
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    assert_eq!(now, presence_ref);
    assert!(opens(&w, &presence_seal_ctx(p, w.org), &now).await);

    assert_eq!(
        audits(&w, "channel_integration.promote", integ).await,
        vec![
            (None, "instance_admin".to_owned(), true),
            (Some(w.org), "instance_admin".to_owned(), true)
        ]
    );
    assert_eq!(
        mails_to(&w).await,
        vec!["adm@x.io".to_owned(), "owner@x.io".to_owned()],
        "the former organization's owners and admins"
    );
    // The connector still serves it, now as an instance integration.
    let f = feed(&w).await;
    assert_eq!(f["integrations"][0]["scope"], "instance");
    assert_eq!(f["integrations"][0]["credentials"]["token"], SECRET);
    assert_eq!(f["presences"].as_array().unwrap().len(), 2);
    // There is no second promote and no demotion.
    let (s, v) = promote(&w, integ, json!({"serves": "all"})).await;
    assert_eq!(s, 409, "{v}");
    assert_eq!(code(&v), "not_org_integration");
    assert_eq!(
        promote(&w, Uuid::now_v7(), json!({"serves": "all"}))
            .await
            .0,
        404
    );
}

/// C-1219: a seal that cannot be made leaves everything as it was.
#[tokio::test]
async fn promote_changes_nothing_when_the_secret_store_is_unavailable() {
    let (w, mem) = W::with_memory_store().await;
    let (integ, _, token, _) = furnished(&w).await;
    let before = (
        rows_of(&w, integ).await,
        credentials_ref(&w, integ).await.to_column(),
        token_ref(&w, token).await,
        mem.managed_count(),
    );
    mem.set_unavailable(true);
    let (s, v) = promote(&w, integ, json!({"serves": "all"})).await;
    mem.set_unavailable(false);
    assert_eq!(s, 503, "{v}");
    assert_eq!(code(&v), "secret_store_unavailable");
    let org: Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM channel_integrations WHERE id = $1")
            .bind(integ)
            .fetch_one(w.h.pool())
            .await
            .unwrap();
    assert_eq!(org, Some(w.org));
    assert_eq!(
        (
            rows_of(&w, integ).await,
            credentials_ref(&w, integ).await.to_column(),
            token_ref(&w, token).await,
            mem.managed_count(),
        ),
        before
    );
    assert!(
        audits(&w, "channel_integration.promote", integ)
            .await
            .is_empty()
    );
}

/// Until P6-ICH-2 moves the traffic rules onto `served()`, they refuse an instance integration
/// instead of falling back to some organization.
#[tokio::test]
async fn traffic_routes_refuse_an_instance_integration_that_does_not_serve_the_organization() {
    let w = W::new().await;
    let id = instance(&w, "T1", json!({})).await;
    let a1 = w.agent("a1").await;
    let (s, v) = switch(&w, &w.owner, w.org, id, false).await;
    assert_eq!(s, 200, "{v}");
    for mode in ["shared", "dedicated"] {
        let (s, v) = w.attach(&w.owner, a1, id, mode).await;
        assert_eq!(s, 422, "{v}");
        assert_eq!(code(&v), "integration_not_served");
    }
    link(&w, id, w.users.owner, "UO").await;
    // The choices are for members of a served organization (as the sign-in link's page).
    let (s, v) = w
        .call(
            &w.owner,
            Method::GET,
            &format!("/v1/me/dm-default-options?integration_id={id}"),
            None,
        )
        .await;
    assert_eq!(s, 403, "{v}");
    assert_eq!(code(&v), "not_org_member");
    for (who, method, path, body) in [
        (
            &w.owner,
            Method::PUT,
            "/v1/me/dm-defaults".to_owned(),
            Some(json!({"integration_id": id, "agent_id": a1})),
        ),
        (
            &w.owner,
            Method::POST,
            format!("/v1/agents/{a1}/space-bindings"),
            Some(json!({"integration_id": id, "space_ref": "SP1"})),
        ),
        (
            &w.owner,
            Method::POST,
            "/v1/me/user-tokens".to_owned(),
            Some(json!({"integration_id": id, "token": "t"})),
        ),
    ] {
        let (s, v) = w.call(who, method.clone(), &path, body).await;
        assert_eq!(s, 422, "{method} {path}: {v}");
        assert_eq!(code(&v), "integration_not_served", "{method} {path}");
    }
    // The agent's attach options offer nothing it would refuse.
    let (s, v) = w
        .call(
            &w.owner,
            Method::GET,
            &format!("/v1/agents/{a1}/presence-options"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["items"], json!([]));
    // The person's own links still list.
    let (s, _, v) =
        w.h.send(Method::GET, "/v1/me/channel-links", &hd(&w.owner), None)
            .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["items"][0]["integration_id"], json!(id));
}

// ----------------------------------------------------------------------- deletes

/// C-1218 with C-362: the delete's ops carry the **agent's** organization, the owners of every
/// affected workspace are told, and deleting an organization leaves the instance integration.
#[tokio::test]
async fn deleting_an_instance_integration_deprovisions_each_agent_in_its_organization() {
    let (w, _mem) = W::with_memory_store().await;
    let b = org_b(&w).await;
    let id = instance(&w, "T1", json!({})).await;
    let a1 = w.agent("a1").await;
    let b1 = w.h.hosted_agent(b.org, b.ws, "b1").await;
    let pa = presence(&w, a1, w.org, id, "dedicated").await;
    let pb = presence(&w, b1, b.org, id, "dedicated").await;
    w.h.state.notices.idle().await;
    w.h.mail.clear();
    let (s, v) = w
        .call(
            &w.root,
            Method::DELETE,
            &format!("/v1/channel-integrations/{id}"),
            None,
        )
        .await;
    assert_eq!(s, 204, "{v}");
    for (p, org) in [(pa, w.org), (pb, b.org)] {
        let (_, op_integ, _, _, payload) = w.dep_op(p).await;
        assert_eq!(op_integ, None);
        assert_eq!(payload["org_id"], json!(org));
    }
    let ops = w.claim_now(&w.fake).await;
    assert_eq!(ops.len(), 2, "{ops:?}");
    for op in &ops {
        assert_eq!(op["credentials"]["token"], SECRET, "{op}");
    }
    assert_eq!(
        audits(&w, "channel_integration.delete", id).await,
        vec![(None, "instance_admin".to_owned(), true)]
    );
    assert_eq!(
        mails_to(&w).await,
        vec![
            "bowner@x.io".to_owned(),
            "owner@x.io".to_owned(),
            "wso@x.io".to_owned()
        ],
        "one e-mail to each owner of an affected workspace"
    );
}

#[tokio::test]
async fn deleting_an_organization_removes_its_agents_bots_and_keeps_the_instance_integration() {
    let (w, _mem) = W::with_memory_store().await;
    let b = org_b(&w).await;
    let id = instance(
        &w,
        "T1",
        json!({"serves": "selected", "org_ids": [b.org, w.org]}),
    )
    .await;
    let b1 = w.h.hosted_agent(b.org, b.ws, "b1").await;
    let pb = presence(&w, b1, b.org, id, "dedicated").await;
    link(&w, id, b.member_id, "UB").await;
    let slug: String = sqlx::query_scalar("SELECT slug FROM organizations WHERE id=$1")
        .bind(b.org)
        .fetch_one(w.h.pool())
        .await
        .unwrap();
    let (s, v) = w
        .call(
            &b.owner,
            Method::DELETE,
            &format!("/v1/orgs/{}", b.org),
            Some(json!({"confirm": slug})),
        )
        .await;
    assert_eq!(s, 204, "{v}");
    let (_, _, _, _, payload) = w.dep_op(pb).await;
    assert_eq!(payload["org_id"], json!(b.org));
    assert_eq!(payload["reason"], "org_deleted");
    assert_eq!(
        w.count("SELECT count(*) FROM channel_integrations").await,
        1
    );
    assert_eq!(
        w.count("SELECT count(*) FROM user_links").await,
        1,
        "links belong to people"
    );
    let rows: Vec<Uuid> = sqlx::query_scalar("SELECT org_id FROM channel_integration_orgs")
        .fetch_all(w.h.pool())
        .await
        .unwrap();
    assert_eq!(rows, vec![w.org]);
}
