#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-BOTTOKEN (13 §5.7; C-1233; D-541, D-542; SEC-185): an agent's own account whose token a
//! person pasted, a bot's or a service account's. The connector is played through the connector
//! plane (the `channels_mgmt` world, whose `fake` offers both ways to an own account).

use crate::channels_instance::{instance, org_b};
use crate::channels_mgmt::{W, hd, link_url, plane};
use http::Method;
use serde_json::{Value, json};
use uuid::Uuid;

const TOKEN: &str = "PASTED-account-token-123";
const ROTATED: &str = "PASTED-account-token-456";
const IN_USE: &str = "This account already answers for another agent.";

/// The connector's answer for a pasted token: the account `account`, a bot or a regular one.
fn identity(tenant: &str, account: &str, is_bot: bool) -> Value {
    json!({"outcome": "ok", "data": {"tenant_ref": tenant, "presence_identity": {
        "platform_user_ref": account, "handle": "helper", "is_bot": is_bot}}})
}

fn refusal(code: &str) -> Value {
    json!({"outcome": "error", "error": {"code": code, "message": "connector words"}})
}

/// An integration without an admin token: it cannot create accounts.
async fn no_admin_token(w: &W, tenant: &str) -> Uuid {
    let id = w.integration(&w.fake, tenant).await;
    sqlx::query(
        "UPDATE channel_integrations
            SET config = jsonb_set(config, '{_capabilities}', '{\"presence_provision\": false}')
          WHERE id=$1",
    )
    .bind(id)
    .execute(w.h.pool())
    .await
    .unwrap();
    w.feed_etag(&w.fake).await;
    id
}

fn presences_of(agent: Uuid) -> String {
    format!("/v1/agents/{agent}/presences")
}

fn paste_body(integ: Uuid, token: &str, extra: Value) -> Value {
    let mut body = json!({"integration_id": integ, "mode": "dedicated",
        "fields": {"bot_token": token}});
    if let (Some(b), Some(x)) = (body.as_object_mut(), extra.as_object()) {
        b.extend(x.clone());
    }
    body
}

/// An attach with a pasted token, the connector answering its one check with `answer`.
async fn paste_as(
    w: &W,
    who: &str,
    agent: Uuid,
    integ: Uuid,
    extra: Value,
    answer: Value,
) -> (u16, Value) {
    let path = presences_of(agent);
    let body = paste_body(integ, TOKEN, extra);
    let (r, ops) = tokio::join!(
        w.call(who, Method::POST, &path, Some(body)),
        w.serve(&w.fake, 1, move |_| answer.clone())
    );
    assert_eq!(ops.len(), 1, "{r:?}");
    r
}

async fn paste(w: &W, agent: Uuid, integ: Uuid, answer: Value) -> (u16, Value) {
    paste_as(w, &w.owner, agent, integ, json!({}), answer).await
}

/// A pasted bot presence of the account `account`.
async fn pasted(w: &W, agent: Uuid, integ: Uuid, tenant: &str, account: &str) -> Uuid {
    let (s, v) = paste(w, agent, integ, identity(tenant, account, true)).await;
    assert_eq!(s, 201, "{v}");
    v["id"].as_str().unwrap().parse().unwrap()
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or_default()
}

fn message(v: &Value) -> &str {
    v["error"]["message"].as_str().unwrap_or_default()
}

async fn no_token_stored(w: &W) {
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM channel_ops
          WHERE payload::text LIKE '%PASTED-account-token%'
             OR coalesce(result::text,'') LIKE '%PASTED-account-token%'",
    )
    .fetch_one(w.h.pool())
    .await
    .unwrap();
    assert_eq!(held, 0, "a token is in channel_ops");
    w.h.state.notices.idle().await;
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE metadata::text LIKE '%PASTED-account-token%'",
    )
    .fetch_one(w.h.pool())
    .await
    .unwrap();
    assert_eq!(audited, 0);
}

async fn rows(w: &W) -> i64 {
    w.count("SELECT count(*) FROM channel_presences").await
}

/// The credentials the connector is served for the presence.
async fn served_credentials(w: &W, presence: Uuid) -> Value {
    let (s, _, feed) = plane(
        &w.h,
        &w.fake.tok,
        Some(w.fake.replica),
        Method::GET,
        "/config",
        None,
    )
    .await;
    assert_eq!(s, 200, "{feed}");
    feed["presences"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == json!(presence))
        .map_or(Value::Null, |p| p["credentials"].clone())
}

async fn option(w: &W, agent: Uuid, integ: Uuid) -> Value {
    let (s, v) = w
        .call(
            &w.owner,
            Method::GET,
            &format!("/v1/agents/{agent}/presence-options"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["integration_id"] == json!(integ))
        .unwrap()
        .clone()
}

// ------------------------------------------------------------------ attach

/// Without an admin token an existing bot's token can still be pasted; creating one cannot.
#[tokio::test]
async fn pasting_works_without_an_admin_token_and_creating_does_not() {
    let w = W::pasting().await;
    let integ = no_admin_token(&w, "T1").await;
    let agent = w.agent("a1").await;
    let o = option(&w, agent, integ).await;
    assert_eq!(o["dedicated_ways"], json!(["paste"]), "{o}");
    assert_eq!(o["modes"], json!(["dedicated", "shared"]), "{o}");
    assert_eq!(
        o["presence_setup"]["dedicated"]["fields"][0]["name"],
        "bot_token"
    );

    let (s, v) = w.attach(&w.owner, agent, integ, "dedicated").await;
    assert_eq!((s, code(&v)), (422, "provision_unavailable"), "{v}");
    assert_eq!(
        message(&v),
        "This connection can't create bots; paste an existing bot's token instead."
    );
    assert_eq!(rows(&w).await, 0);
    assert!(w.ops_of("presence.provision").await.is_empty());

    // While the connector holds the check, the stored op carries no token.
    let path = presences_of(agent);
    let ((s, v), ()) = tokio::join!(
        w.call(
            &w.owner,
            Method::POST,
            &path,
            Some(paste_body(integ, TOKEN, json!({})))
        ),
        async {
            for _ in 0..40 {
                let (s, _, claimed) = plane(
                    &w.h,
                    &w.fake.tok,
                    Some(w.fake.replica),
                    Method::POST,
                    "/ops/claim",
                    Some(json!({"max": 1, "wait_secs": 1})),
                )
                .await;
                assert_eq!(s, 200, "{claimed}");
                let Some(op) = claimed["ops"].get(0) else {
                    continue;
                };
                assert_eq!(op["kind"], "credentials.validate");
                assert!(op["presence_id"].is_string(), "{op}");
                assert_eq!(op["payload"]["credentials"], json!({"bot_token": TOKEN}));
                assert_eq!(op["payload"]["config"]["_shared_bot_ref"], "B1");
                assert!(op["payload"].get("presence_fields_ref").is_none(), "{op}");
                no_token_stored(&w).await;
                let mut r = identity("T1", "BOT-7", true);
                r["op_id"] = op["op_id"].clone();
                let (s, _, done) = plane(
                    &w.h,
                    &w.fake.tok,
                    Some(w.fake.replica),
                    Method::POST,
                    "/ops/results",
                    Some(json!({"results": [r]})),
                )
                .await;
                assert_eq!(s, 200, "{done}");
                return;
            }
            panic!("no validate op");
        }
    );
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["status"], "active");
    assert_eq!(v["origin"], "pasted");
    assert_eq!(v["account_kind"], "bot");
    assert_eq!(v["handle"], "helper");
    assert!(!v.to_string().contains(TOKEN));
    let id: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        served_credentials(&w, id).await,
        json!({"bot_token": TOKEN})
    );
    let (_, listed) = w.call(&w.owner, Method::GET, &path, None).await;
    assert_eq!(listed["items"][0]["origin"], "pasted", "{listed}");
    assert!(!listed.to_string().contains(TOKEN));
    assert!(w.ops_of("presence.provision").await.is_empty());
    no_token_stored(&w).await;
}

/// With an admin token both ways are offered, and creating stays what it was.
#[tokio::test]
async fn a_created_bot_stays_created() {
    let w = W::pasting().await;
    let integ = w.integration(&w.fake, "T1").await;
    let agent = w.agent("a1").await;
    let o = option(&w, agent, integ).await;
    assert_eq!(o["dedicated_ways"], json!(["create", "paste"]), "{o}");
    let p = w.dedicated(agent, integ, "BOT-1").await;
    let (_, v) = w
        .call(&w.owner, Method::GET, &presences_of(agent), None)
        .await;
    assert_eq!(v["items"][0]["origin"], "created", "{v}");
    assert_eq!(v["items"][0]["account_kind"], "bot", "{v}");

    // It has no token of anyone's to replace, and re-attaching takes none.
    let (s, v) = replace(&w, &w.owner, p, TOKEN).await;
    assert_eq!((s, code(&v)), (422, "not_pasted"), "{v}");
    let path = format!("/v1/presences/{p}/reattach");
    let (s, v) = w
        .call(
            &w.owner,
            Method::POST,
            &path,
            Some(json!({"fields": {"bot_token": TOKEN}})),
        )
        .await;
    assert_eq!(s, 400, "{v}");
    assert!(w.ops_of("credentials.validate").await.len() == 1);
}

/// Every refusal fails closed: nothing is attached, and the answer names nobody.
#[tokio::test]
async fn a_refused_token_attaches_nothing() {
    let w = W::pasting().await;
    let integ = w.integration(&w.fake, "T1").await;
    let agent = w.agent("a1").await;
    for (answer, status, want) in [
        (refusal("account_too_powerful"), 422, "account_too_powerful"),
        (refusal("account_not_in_team"), 422, "account_not_in_team"),
        (refusal("bot_in_use"), 409, "bot_in_use"),
        (refusal("credential_dead"), 422, "credentials_invalid"),
        (refusal("unavailable_forever"), 502, "connector_error"),
        (
            identity("T-OTHER", "BOT-1", true),
            422,
            "credentials_invalid",
        ),
        // A result that does not say whose token it is.
        (
            json!({"outcome": "ok", "data": {"tenant_ref": "T1"}}),
            502,
            "connector_error",
        ),
        (identity("T1", "", true), 502, "connector_error"),
        // The connection's shared bot, even if a connector lets it through.
        (identity("T1", "B1", true), 409, "bot_in_use"),
    ] {
        let (s, v) = paste(&w, agent, integ, answer).await;
        assert_eq!((s, code(&v)), (status, want), "{v}");
        assert_eq!(rows(&w).await, 0, "{want}");
    }
    let (_, v) = paste(&w, agent, integ, refusal("account_not_in_team")).await;
    assert_eq!(message(&v), "Add the account to Tenant T1 first.");
    let (_, v) = paste(&w, agent, integ, identity("T1", "B1", true)).await;
    assert_eq!(message(&v), IN_USE);
    no_token_stored(&w).await;
}

/// Only an owner in their own right pastes an account for an agent; nothing is even checked for
/// anyone else.
#[tokio::test]
async fn only_an_own_right_owner_attaches_or_replaces() {
    let w = W::pasting().await;
    let integ = w.integration(&w.fake, "T1").await;
    let agent = w.agent("a1").await;
    let (s, v) = w
        .call(
            &w.wsmember,
            Method::POST,
            &presences_of(agent),
            Some(paste_body(integ, TOKEN, json!({}))),
        )
        .await;
    assert_eq!((s, code(&v)), (403, "presence_attach_owner_only"), "{v}");
    // The organization's administrator without a binding of their own (D-538: unchanged).
    let (s, v) = w
        .call(
            &w.admin,
            Method::POST,
            &presences_of(agent),
            Some(paste_body(integ, TOKEN, json!({}))),
        )
        .await;
    assert_eq!((s, code(&v)), (403, "workspace_access_required"), "{v}");
    let p = pasted(&w, agent, integ, "T1", "BOT-1").await;
    let checks = w.ops_of("credentials.validate").await.len();
    for (who, want) in [
        (&w.wsmember, "presence_attach_owner_only"),
        (&w.admin, "workspace_access_required"),
    ] {
        let (s, v) = replace(&w, who, p, ROTATED).await;
        assert_eq!((s, code(&v)), (403, want), "{v}");
    }
    assert_eq!(replace(&w, &w.outsider, p, ROTATED).await.0, 404);
    assert_eq!(w.ops_of("credentials.validate").await.len(), checks);
    // (D-538) The administrator's summary says no more than it did.
    let (_, v) = w
        .call(&w.admin, Method::GET, &presences_of(agent), None)
        .await;
    assert_eq!(v["items"][0]["connection"], Value::Null, "{v}");
    assert!(!v.to_string().contains(TOKEN));
    // Detach stays `can_use`.
    let (s, v) = w
        .call(
            &w.wsmember,
            Method::DELETE,
            &format!("/v1/presences/{p}"),
            None,
        )
        .await;
    assert_eq!(s, 204, "{v}");
}

/// (D-542) A regular account is accepted only when the owner says it is a service account.
#[tokio::test]
async fn a_regular_account_needs_the_owners_word_that_it_is_a_service_account() {
    let w = W::pasting().await;
    let integ = w.integration(&w.fake, "T1").await;
    let agent = w.agent("a1").await;
    for extra in [json!({}), json!({"service_account": false})] {
        let (s, v) = paste_as(
            &w,
            &w.owner,
            agent,
            integ,
            extra,
            identity("T1", "U-SVC", false),
        )
        .await;
        assert_eq!((s, code(&v)), (422, "attestation_required"), "{v}");
        assert_eq!(rows(&w).await, 0);
    }
    // A connector that does not say whether it is a bot: taken as a regular account.
    let silent = json!({"outcome": "ok", "data": {"tenant_ref": "T1", "presence_identity": {
        "platform_user_ref": "U-SVC", "handle": "svc"}}});
    let (s, v) = paste(&w, agent, integ, silent).await;
    assert_eq!((s, code(&v)), (422, "attestation_required"), "{v}");
    let (s, v) = paste_as(
        &w,
        &w.owner,
        agent,
        integ,
        json!({"service_account": true}),
        identity("T1", "U-SVC", false),
    )
    .await;
    assert_eq!(s, 201, "{v}");
    assert_eq!(v["account_kind"], "service_account");
    assert_eq!(v["origin"], "pasted");
    // The attach's audit row says what was attached and on whose word.
    let mut said = 0;
    for _ in 0..40 {
        said = w
            .count(
                "SELECT count(*) FROM audit_log WHERE action='channel_presence.attach'
                  AND metadata->>'account_kind'='service_account'
                  AND metadata->>'origin'='pasted'",
            )
            .await;
        if said > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(said, 1);
}

async fn link_row(w: &W, integ: Uuid, user: Uuid, account: &str) {
    sqlx::query(
        "INSERT INTO user_links (id, integration_id, platform_user_ref, user_id, method)
         VALUES ($1,$2,$3,$4,'admin')",
    )
    .bind(Uuid::now_v7())
    .bind(integ)
    .bind(account)
    .bind(user)
    .execute(w.h.pool())
    .await
    .unwrap();
}

/// (D-542) A person's own linked account is never an agent's, whatever the owner says: linked on
/// this connection by anyone, or by the person pasting it on any connection of the connector.
#[tokio::test]
async fn a_linked_persons_account_is_refused_and_names_nobody() {
    let w = W::pasting().await;
    let integ = w.integration(&w.fake, "T1").await;
    let elsewhere = w.integration(&w.fake, "T2").await;
    let agent = w.agent("a1").await;
    link_row(&w, integ, w.users.wsmember, "U-MEMBER").await;
    link_row(&w, elsewhere, w.users.owner, "U-OWNER").await;
    for (account, is_bot) in [("U-MEMBER", false), ("U-OWNER", false), ("U-MEMBER", true)] {
        let (s, v) = paste_as(
            &w,
            &w.owner,
            agent,
            integ,
            json!({"service_account": true}),
            identity("T1", account, is_bot),
        )
        .await;
        assert_eq!((s, code(&v)), (422, "linked_person_account"), "{v}");
        assert_eq!(
            message(&v),
            "This account is linked to a person in Aurora. Use a service account or a bot."
        );
        assert!(!v.to_string().contains("@x.io"), "{v}");
        assert_eq!(rows(&w).await, 0);
    }
    // Somebody else's link on a connection to another team says nothing about this one.
    link_row(&w, elsewhere, w.users.wsmember, "U-FAR").await;
    let (s, v) = paste_as(
        &w,
        &w.owner,
        agent,
        integ,
        json!({"service_account": true}),
        identity("T1", "U-FAR", false),
    )
    .await;
    assert_eq!(s, 201, "{v}");
}

/// (D-542) While an account backs a presence nobody can link it as their own: not by the sign-in
/// link and not by an administrator.
#[tokio::test]
async fn an_agents_account_cannot_be_linked_by_anyone() {
    let w = W::pasting().await;
    let integ = w.integration(&w.fake, "T1").await;
    let agent = w.agent("a1").await;
    let (s, v) = paste_as(
        &w,
        &w.owner,
        agent,
        integ,
        json!({"service_account": true}),
        identity("T1", "U-SVC", false),
    )
    .await;
    assert_eq!(s, 201, "{v}");
    let p: Uuid = v["id"].as_str().unwrap().parse().unwrap();
    let token = link_url(&w, integ, "U-SVC").await;
    let confirm = json!({"token": token, "platform_user_ref": "U-SVC"});
    let (s, v) = w
        .call(
            &w.wsmember,
            Method::POST,
            "/v1/channel-links/confirm",
            Some(confirm.clone()),
        )
        .await;
    assert_eq!((s, code(&v)), (422, "account_belongs_to_agent"), "{v}");
    assert_eq!(
        message(&v),
        "This chat account belongs to an agent, so nobody can link it."
    );
    let (s, v) = w
        .call(
            &w.owner,
            Method::POST,
            &format!("/v1/channel-integrations/{integ}/user-links"),
            Some(json!({"platform_user_ref": "U-SVC", "user_id": w.users.wsmember})),
        )
        .await;
    assert_eq!((s, code(&v)), (422, "account_belongs_to_agent"), "{v}");
    assert_eq!(w.count("SELECT count(*) FROM user_links").await, 0);
    // Once nothing uses it, the same link works.
    let (s, _) = w
        .call(
            &w.owner,
            Method::DELETE,
            &format!("/v1/presences/{p}"),
            None,
        )
        .await;
    assert_eq!(s, 204);
    let (s, v) = w
        .call(
            &w.wsmember,
            Method::POST,
            "/v1/channel-links/confirm",
            Some(confirm),
        )
        .await;
    assert_eq!(s, 200, "{v}");
}

/// One agent per account, also across organizations on an instance connection; the refusal says
/// nothing about who uses it.
#[tokio::test]
async fn an_account_in_use_is_refused_and_names_nobody() {
    let w = W::pasting().await;
    let integ = instance(&w, "T-I", json!({})).await;
    let first = w.agent("alphabot").await;
    pasted(&w, first, integ, "T-I", "BOT-1").await;
    let second = w.agent("a2").await;
    let (s, v) = paste(&w, second, integ, identity("T-I", "BOT-1", true)).await;
    assert_eq!((s, code(&v)), (409, "bot_in_use"), "{v}");
    assert_eq!(message(&v), IN_USE);

    let b = org_b(&w).await;
    let theirs = w.h.hosted_agent(b.org, b.ws, "betabot").await;
    let (s, v) = paste_as(
        &w,
        &b.owner,
        theirs,
        integ,
        json!({}),
        identity("T-I", "BOT-1", true),
    )
    .await;
    assert_eq!((s, code(&v)), (409, "bot_in_use"), "{v}");
    assert_eq!(message(&v), IN_USE);
    let said = v.to_string();
    for private in [
        "alphabot",
        "Alpha-organization-name",
        &w.org.to_string(),
        &first.to_string(),
    ] {
        assert!(!said.contains(private), "{said}");
    }
    assert_eq!(rows(&w).await, 1);
}

// ------------------------------------------------------------------ detach, rename

/// Aurora does not own a pasted account: its detach carries no credential and says `pasted`, and
/// the agent's renames and avatars do not reach it. A created bot keeps all of that.
#[tokio::test]
async fn a_pasted_account_is_not_renamed_re_iconed_or_given_a_credential_on_detach() {
    let w = W::pasting().await;
    let integ = w.integration(&w.fake, "T1").await;
    let agent = w.agent("a1").await;
    let p = pasted(&w, agent, integ, "T1", "BOT-1").await;
    let (s, v) = w
        .call(
            &w.owner,
            Method::PATCH,
            &format!("/v1/agents/{agent}"),
            Some(json!({"name": "Renamed"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let png = {
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(32, 32))
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    };
    let req = http::Request::builder()
        .method(Method::PUT)
        .uri(format!("/v1/agents/{agent}/avatar"))
        .header("cookie", &w.owner)
        .header("origin", crate::common::ORIGIN)
        .body(axum::body::Body::from(png))
        .unwrap();
    use tower::ServiceExt;
    assert_eq!(w.h.app.clone().oneshot(req).await.unwrap().status(), 200);
    assert!(w.ops_of("presence.rename").await.is_empty());
    assert!(w.ops_of("presence.set_icon").await.is_empty());

    let (s, _) = w
        .call(
            &w.owner,
            Method::DELETE,
            &format!("/v1/presences/{p}"),
            None,
        )
        .await;
    assert_eq!(s, 204);
    let stored = w.ops_of("presence.deprovision").await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].4["origin"], "pasted", "{}", stored[0].4);
    assert!(
        stored[0].4.get("credentials_ref").is_none(),
        "{}",
        stored[0].4
    );
    let claimed = w
        .serve(&w.fake, 1, |_| json!({"outcome": "ok", "data": {}}))
        .await;
    assert_eq!(claimed[0]["payload"]["origin"], "pasted");
    assert!(claimed[0].get("credentials").is_none(), "{}", claimed[0]);
    no_token_stored(&w).await;

    // A created bot: `created`, with the credential the connector disables it with.
    let other = w.agent("a2").await;
    let p = w.dedicated(other, integ, "BOT-2").await;
    let (s, _) = w
        .call(
            &w.owner,
            Method::DELETE,
            &format!("/v1/presences/{p}"),
            None,
        )
        .await;
    assert_eq!(s, 204);
    let claimed = w
        .serve(&w.fake, 1, |_| json!({"outcome": "ok", "data": {}}))
        .await;
    assert_eq!(claimed[0]["payload"]["origin"], "created");
    assert!(claimed[0]["credentials"].is_object(), "{}", claimed[0]);
}

// ------------------------------------------------------------------ replace, re-attach

async fn replace(w: &W, who: &str, presence: Uuid, token: &str) -> (u16, Value) {
    let (s, _, v) =
        w.h.send(
            Method::PUT,
            &format!("/v1/presences/{presence}/credentials"),
            &hd(who),
            Some(json!({"fields": {"bot_token": token}})),
        )
        .await;
    (s.as_u16(), v)
}

async fn checked(
    w: &W,
    request: impl std::future::Future<Output = (u16, Value)>,
    answer: Value,
) -> (u16, Value) {
    let (r, ops) = tokio::join!(request, w.serve(&w.fake, 1, move |_| answer.clone()));
    assert_eq!(ops.len(), 1, "{r:?}");
    r
}

async fn state_of(w: &W, presence: Uuid) -> (String, Option<String>, String) {
    sqlx::query_as(
        "SELECT status, platform_user_ref, credentials_ref FROM channel_presences WHERE id=$1",
    )
    .bind(presence)
    .fetch_one(w.h.pool())
    .await
    .unwrap()
}

/// A new token of the same account replaces the old one; anything else leaves the presence as it
/// was, a rejected token included (it is not the stored one that died).
#[tokio::test]
async fn replacing_the_token_takes_only_the_same_account() {
    let w = W::pasting().await;
    let integ = w.integration(&w.fake, "T1").await;
    let agent = w.agent("a1").await;
    let p = pasted(&w, agent, integ, "T1", "BOT-1").await;
    let before = state_of(&w, p).await;
    for (answer, status, want) in [
        (identity("T1", "BOT-2", true), 422, "different_bot"),
        (refusal("credential_dead"), 422, "credentials_invalid"),
        (refusal("account_too_powerful"), 422, "account_too_powerful"),
        // Turned into a regular account meanwhile: nobody has said it is a service account.
        (identity("T1", "BOT-1", false), 422, "attestation_required"),
    ] {
        let (s, v) = checked(&w, replace(&w, &w.owner, p, ROTATED), answer).await;
        assert_eq!((s, code(&v)), (status, want), "{v}");
        assert_eq!(state_of(&w, p).await, before, "{want}");
    }
    let (s, v) = checked(
        &w,
        replace(&w, &w.owner, p, ROTATED),
        identity("T1", "BOT-1", true),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["status"], "active");
    assert!(!v.to_string().contains(ROTATED));
    assert_eq!(
        served_credentials(&w, p).await,
        json!({"bot_token": ROTATED})
    );
    assert_ne!(state_of(&w, p).await.2, before.2);
    no_token_stored(&w).await;
    // An unknown field is refused before anything is asked.
    let (s, _, v) =
        w.h.send(
            Method::PUT,
            &format!("/v1/presences/{p}/credentials"),
            &hd(&w.owner),
            Some(json!({"fields": {"admin_token": "x"}})),
        )
        .await;
    assert_eq!(s, 400, "{v}");
}

/// A pasted presence whose token died is re-attached with a token of the same account, never by
/// creating a bot.
#[tokio::test]
async fn reattaching_a_pasted_presence_takes_a_token_of_the_same_account() {
    let w = W::pasting().await;
    let integ = w.integration(&w.fake, "T1").await;
    let agent = w.agent("a1").await;
    let p = pasted(&w, agent, integ, "T1", "BOT-1").await;
    sqlx::query(
        "UPDATE channel_presences SET status='disabled', status_reason='credential_dead'
          WHERE id=$1",
    )
    .bind(p)
    .execute(w.h.pool())
    .await
    .unwrap();
    let path = format!("/v1/presences/{p}/reattach");
    let (s, v) = w.call(&w.owner, Method::POST, &path, None).await;
    assert_eq!(s, 400, "{v}");
    assert!(w.ops_of("presence.provision").await.is_empty());
    let body = json!({"fields": {"bot_token": ROTATED}});
    let (s, v) = checked(
        &w,
        w.call(&w.owner, Method::POST, &path, Some(body.clone())),
        identity("T1", "BOT-2", true),
    )
    .await;
    assert_eq!((s, code(&v)), (422, "different_bot"), "{v}");
    let (s, v) = checked(
        &w,
        w.call(&w.owner, Method::POST, &path, Some(body)),
        identity("T1", "BOT-1", true),
    )
    .await;
    assert_eq!((s, v["status"].as_str()), (200, Some("active")), "{v}");
    assert_eq!(v["origin"], "pasted");
    no_token_stored(&w).await;
}

/// A presence pasted before `origin` was recorded reads `created`. A refused re-attach leaves it
/// so; only a token that passes the checks makes it pasted.
#[tokio::test]
async fn a_refused_reattach_changes_nothing_of_a_presence_from_before_origin() {
    let w = W::new().await;
    let integ = w.integration(&w.manual, "M1").await;
    let agent = w.agent("a1").await;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO channel_presences (id, agent_id, integration_id, mode, platform_user_ref,
             handle, status)
         VALUES ($1,$2,$3,'dedicated','BOT-OLD','old','disabled')",
    )
    .bind(id)
    .bind(agent)
    .bind(integ)
    .execute(w.h.pool())
    .await
    .unwrap();
    let path = format!("/v1/presences/{id}/reattach");
    let again = async |answer: Value| {
        let body = json!({"fields": {"token": TOKEN}});
        let (r, _) = tokio::join!(
            w.call(&w.owner, Method::POST, &path, Some(body)),
            w.serve(&w.manual, 1, move |_| answer.clone())
        );
        r
    };
    let origin = || async {
        sqlx::query_scalar::<_, String>("SELECT origin FROM channel_presences WHERE id=$1")
            .bind(id)
            .fetch_one(w.h.pool())
            .await
            .unwrap()
    };
    let (s, v) = again(refusal("account_too_powerful")).await;
    assert_eq!((s, code(&v)), (422, "account_too_powerful"), "{v}");
    assert_eq!(origin().await, "created");
    let (s, v) = again(identity("M1", "BOT-OLD", true)).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(origin().await, "pasted");
}

/// Re-attaching a created bot provisions it again, so it needs a connection that can create one.
#[tokio::test]
async fn reattaching_a_created_bot_needs_a_connection_that_creates_bots() {
    let w = W::pasting().await;
    let integ = w.integration(&w.fake, "T1").await;
    let agent = w.agent("a1").await;
    let p = w.dedicated(agent, integ, "BOT-1").await;
    sqlx::query(
        "UPDATE channel_integrations
            SET config = jsonb_set(config, '{_capabilities}', '{\"presence_provision\": false}')
          WHERE id=$1",
    )
    .bind(integ)
    .execute(w.h.pool())
    .await
    .unwrap();
    let (s, v) = w
        .call(
            &w.owner,
            Method::POST,
            &format!("/v1/presences/{p}/reattach"),
            None,
        )
        .await;
    assert_eq!((s, code(&v)), (422, "provision_unavailable"), "{v}");
}

// ------------------------------------------------------------------ stored narrowing

/// A connection validated before creating bots had a capability of its own stored
/// `presence_dedicated: false` for "no admin token": once the manifest names
/// `presence_provision`, that offers pasting, without saving the connection again.
#[tokio::test]
async fn a_narrowing_stored_before_presence_provision_offers_pasting() {
    let w = W::pasting().await;
    let integ = w.integration(&w.fake, "T1").await;
    sqlx::query(
        "UPDATE channel_integrations
            SET config = jsonb_set(config, '{_capabilities}', '{\"presence_dedicated\": false}')
          WHERE id=$1",
    )
    .bind(integ)
    .execute(w.h.pool())
    .await
    .unwrap();
    let agent = w.agent("a1").await;
    let o = option(&w, agent, integ).await;
    assert_eq!(o["dedicated_ways"], json!(["paste"]), "{o}");
    assert_eq!(o["modes"], json!(["dedicated", "shared"]), "{o}");
    let (s, v) = w.attach(&w.owner, agent, integ, "dedicated").await;
    assert_eq!((s, code(&v)), (422, "provision_unavailable"), "{v}");
    pasted(&w, agent, integ, "T1", "BOT-1").await;
    // Stored by the new connector, `presence_dedicated: false` means what it says.
    sqlx::query(
        "UPDATE channel_integrations SET config = jsonb_set(config, '{_capabilities}',
             '{\"presence_dedicated\": false, \"presence_provision\": true}') WHERE id=$1",
    )
    .bind(integ)
    .execute(w.h.pool())
    .await
    .unwrap();
    let other = w.agent("a2").await;
    let o = option(&w, other, integ).await;
    assert_eq!(o["modes"], json!(["shared"]), "{o}");
    assert_eq!(o["dedicated_ways"], json!([]), "{o}");
}
