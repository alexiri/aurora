//! An app's refused token scopes (`apps[].refuse.token_scopes`): a pasted token that carries one
//! is refused when it is connected or reconnected, and a stored one found with it stops being
//! used, with the reason on the account.
//!
//! A child module of `connect` (it reuses that file's world and mock provider).
use super::*;
use aurora_core::Secret;
use aurora_secrets::{Purpose, SealContext};

const MESSAGE: &str = "This token can act as other users (sudo scope). Create one without it.";

const SCOPED: &str = r#"package: { id: scoped, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: acme, name: P }
oauth_clients:
  - id: goog
    authorize_url: https://accounts.example.com/auth
    token_url: https://accounts.example.com/token
    pkce: true
    fields:
      - { name: client_id, label: Client ID }
      - { name: client_secret, label: Secret, secret: true }
permissions:
  token_hosts: [accounts.example.com]
apps:
  - about: { id: scoped_app, name: Scoped, description: D, category: dev, web_hosts: [app.acme.example] }
    credentials:
      - { name: access_token, secret: true }
      - { name: refresh_token, secret: true, optional: true }
    connect:
      - id: token
        kind: fields
        fields:
          - { name: access_token, label: T, type: secret, required: true }
        probe: { url: "https://api.acme.example/me", label: /email }
      - id: oauth
        kind: oauth2
        client: goog
        scopes:
          - { scope: read, name: Read, access: read }
        default_scopes: [read]
        callback: query
        token_response: { access_token: /access_token, scope: /scope }
        probe: { url: "https://api.acme.example/me", label: /email }
    refuse:
      token_scopes:
        scopes: [sudo]
        path: /api/v4/personal_access_tokens/self
        at: /scopes
        message: "This token can act as other users (sudo scope). Create one without it."
    hosts:
      - match: { host: "api.acme.example" }
        inject:
          - bearer: "{credentials.access_token}"
"#;

async fn scoped() -> W {
    world_with(None, SCOPED, false).await
}

async fn paste(w: &W, token: &str, reconnect: Option<Uuid>) -> (u16, Value) {
    let mut b = w.connect_body("token");
    b["fields"] = json!({ "access_token": token });
    if let Some(id) = reconnect {
        b["reconnect_connection_id"] = json!(id);
    }
    let (s, _, v) = w
        .call(
            &w.owner,
            Method::POST,
            "/v1/apps/scoped_app/connect",
            Some(b),
        )
        .await;
    (s, v)
}

async fn connections(w: &W) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM app_connections")
        .fetch_one(w.h.pool())
        .await
        .unwrap()
}

async fn row(w: &W, id: Uuid) -> (String, Option<String>, i64) {
    sqlx::query_as(
        "SELECT status, status_reason, credentials_version FROM app_connections WHERE id = $1",
    )
    .bind(id)
    .fetch_one(w.h.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn connecting_a_token_with_a_refused_scope_is_refused_and_stores_nothing() {
    let w = scoped().await;
    let (s, v) = paste(&w, "sudo-secret", None).await;
    assert_eq!(s, 422, "{v}");
    assert_eq!(v["error"]["code"], "token_scope_refused", "{v}");
    assert_eq!(v["error"]["message"], MESSAGE, "{v}");
    assert!(!v.to_string().contains("sudo-secret"), "{v}");
    assert_eq!(connections(&w).await, 0);
    // A token whose scopes cannot be read is not taken on trust.
    let (s, v) = paste(&w, "unreadable", None).await;
    assert_eq!(s, 422, "{v}");
    assert_eq!(v["error"]["code"], "connect_probe_failed", "{v}");
    assert_eq!(connections(&w).await, 0);
}

#[tokio::test]
async fn a_normal_token_connects_and_cannot_be_replaced_by_one_with_the_scope() {
    let w = scoped().await;
    let (s, v) = paste(&w, "fine", None).await;
    assert_eq!(s, 200, "{v}");
    let id: Uuid = v["connection"]["id"].as_str().unwrap().parse().unwrap();
    let before = row(&w, id).await;
    let (s, v) = paste(&w, "sudo-secret", Some(id)).await;
    assert_eq!(s, 422, "{v}");
    assert_eq!(v["error"]["code"], "token_scope_refused", "{v}");
    assert_eq!(row(&w, id).await, before);
}

#[tokio::test]
async fn a_sign_in_granted_a_refused_scope_is_refused() {
    let w = scoped().await;
    let (s, _, v) = w
        .call(&w.owner, Method::POST, &format!("/v1/workspaces/{}/oauth-clients", w.ws),
            Some(json!({"package_id": "scoped", "client_key": "goog", "fields": {"client_id": "cid", "client_secret": "csec"}})))
        .await;
    assert_eq!(s, 201, "{v}");
    w.oauth.set_extra(json!({"scope": "read sudo"}));
    let (s, sc, v) = w
        .call(
            &w.owner,
            Method::POST,
            "/v1/apps/scoped_app/connect",
            Some(w.connect_body("oauth")),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let cookie = sc[0].1.split(';').next().unwrap().to_owned();
    let loc = w.oauth.approve(v["url"].as_str().unwrap()).await;
    let (page, _) = w.page(&w.owner, Some(&cookie), &local(&loc)).await;
    assert!(page.contains("token_scope_refused"), "{page}");
    assert_eq!(connections(&w).await, 0);
}

#[tokio::test]
async fn a_stored_token_found_with_the_scope_stops_being_used_and_the_account_says_why() {
    let w = scoped().await;
    let (s, v) = paste(&w, "fine", None).await;
    assert_eq!(s, 200, "{v}");
    let id: Uuid = v["connection"]["id"].as_str().unwrap().parse().unwrap();
    // A token stored before the refusal existed: sealed the way a connect seals it.
    let ctx = SealContext {
        purpose: Purpose::ConnectionCredentials,
        owner_id: id,
        org_id: w.org,
        workspace_id: Some(w.ws),
    };
    let sealed =
        w.h.state
            .vault
            .seal(
                &ctx,
                Secret::from(json!({"access_token": "sudo-old"}).to_string().into_bytes()),
            )
            .await
            .unwrap();
    sqlx::query("UPDATE app_connections SET credentials_ref = $2 WHERE id = $1")
        .bind(id)
        .bind(sealed.to_column())
        .execute(w.h.pool())
        .await
        .unwrap();
    let (s, _, v) = w
        .call(
            &w.owner,
            Method::POST,
            &format!("/v1/accounts/connection/{id}/test"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["result"], "rejected", "{v}");
    assert_eq!(v["detail"]["code"], "token_scope_refused", "{v}");
    let reason = format!("token_refused: {MESSAGE}");
    let (status, why, _) = row(&w, id).await;
    assert_eq!(
        (status.as_str(), why.as_deref()),
        ("reauth_required", Some(reason.as_str()))
    );
    let (s, _, v) = w
        .call(
            &w.owner,
            Method::GET,
            &format!("/v1/workspaces/{}/accounts", w.ws),
            None,
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let account = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["ref"]["id"] == id.to_string())
        .unwrap();
    assert_eq!(account["status_reason"], reason, "{account}");
    assert_eq!(account["health"]["state"], "sign_in_expired", "{account}");
    // A token without the scope puts it right.
    let (s, v) = paste(&w, "fine", Some(id)).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(row(&w, id).await.0, "active");
}
