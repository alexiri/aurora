#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! C-1190 (docs/13 §5.13): an integration's doorbell. A connector's manifest names the callback's
//! path; the core generates its secret when the integration is created, shows it once and can
//! make a new one. The test plays the connector: its doorbell accepts exactly the secret the
//! config feed serves it.

use crate::channel_presence_connection::{Logs, W, manifest, world_with};
use crate::common::*;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::Method;
use serde_json::{Value, json};

const HEADER_PATH: &str = "/gl/doorbell/{integration_id}";
const SECRET_PATH: &str = "/jira/doorbell/{integration_id}/{secret}";
const PUBLIC: &str = "https://hooks.example.net/connectors/tracker";

fn with_doorbell(path: &str, secret_in: &str) -> Value {
    let mut m = manifest();
    m["integration_setup"]["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "doorbell_secret", "label": "Webhook secret",
            "type": "generated_secret", "advanced": true, "store": "credentials"}));
    m["public_callbacks"] = json!(["doorbell"]);
    m["doorbell"] = json!({"path": path, "secret_in": secret_in});
    m["instance_setup"] =
        json!({"fields": [{"name": "public_url", "label": "Public URL", "type": "url"}]});
    m
}

/// The secret the connector's doorbell accepts now: the one in its served config.
async fn served_secret(w: &W) -> String {
    let config = w.config().await;
    config["integrations"][0]["credentials"]["doorbell_secret"]
        .as_str()
        .unwrap_or_else(|| panic!("{config}"))
        .to_owned()
}

async fn stored_ref(w: &W) -> String {
    sqlx::query_scalar("SELECT credentials_ref FROM channel_integrations WHERE id=$1")
        .bind(w.integ)
        .fetch_one(w.m.h.pool())
        .await
        .unwrap()
}

fn assert_random_secret(secret: &str) {
    assert_eq!(
        URL_SAFE_NO_PAD.decode(secret).unwrap().len(),
        32,
        "{secret}"
    );
}

/// No read of the integration, and nothing stored in clear, holds `secret`.
async fn assert_never_read_back(w: &W, secret: &str) {
    for path in [
        format!("/v1/channel-integrations/{}", w.integ),
        format!("/v1/orgs/{}/channel-integrations", w.org),
    ] {
        let (s, v) = w.call(&w.admin, Method::GET, &path, None).await;
        assert_eq!(s, 200, "{v}");
        assert!(!v.to_string().contains(secret), "{v}");
        assert!(!v.to_string().contains("\"doorbell\""), "{v}");
    }
    assert!(!stored_ref(w).await.contains(secret));
    assert!(!w.stored_text().await.contains(secret));
    let row: String =
        sqlx::query_scalar("SELECT to_jsonb(i)::text FROM channel_integrations i WHERE id=$1")
            .bind(w.integ)
            .fetch_one(w.m.h.pool())
            .await
            .unwrap();
    assert!(!row.contains(secret), "{row}");
}

fn capture() -> (Logs, tracing::subscriber::DefaultGuard) {
    let logs = Logs::default();
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(logs.clone())
            .finish(),
    );
    tracing::callsite::rebuild_interest_cache();
    (logs, guard)
}

fn logged(logs: &Logs) -> String {
    String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned()
}

#[tokio::test]
async fn creating_an_integration_shows_the_header_doorbell_once() {
    let (logs, _guard) = capture();
    let (w, created) = world_with(with_doorbell(HEADER_PATH, "header"), Value::Null).await;
    let external =
        w.m.h
            .state
            .config
            .external_url
            .trim_end_matches('/')
            .to_owned();
    assert_eq!(
        created["doorbell"]["url"],
        json!(format!(
            "{external}/connectors/tracker/gl/doorbell/{}",
            w.integ
        )),
        "{created}"
    );
    let secret = created["doorbell"]["secret"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    assert_random_secret(&secret);
    // The host gets it like any other integration credential.
    assert_eq!(served_secret(&w).await, secret);
    assert_never_read_back(&w, &secret).await;
    let logs = logged(&logs);
    assert!(!logs.is_empty());
    assert!(!logs.contains(&secret), "the doorbell secret was logged");
}

#[tokio::test]
async fn a_path_doorbell_puts_the_secret_in_the_address_only() {
    let (logs, _guard) = capture();
    let (w, created) = world_with(
        with_doorbell(SECRET_PATH, "path"),
        json!({"public_url": format!("{PUBLIC}/")}),
    )
    .await;
    let secret = served_secret(&w).await;
    assert_random_secret(&secret);
    assert_eq!(
        created["doorbell"],
        json!({"url": format!("{PUBLIC}/jira/doorbell/{}/{secret}", w.integ), "secret": null}),
        "{created}"
    );
    assert_never_read_back(&w, &secret).await;
    assert!(!logged(&logs).contains(&secret));
}

#[tokio::test]
async fn a_connector_without_a_doorbell_has_none() {
    let (w, created) = world_with(manifest(), Value::Null).await;
    assert!(
        created.get("doorbell").is_some_and(Value::is_null),
        "{created}"
    );
    let config = w.config().await;
    assert_eq!(config["integrations"][0]["credentials"], json!({}));
    let path = format!("/v1/channel-integrations/{}/doorbell-secret", w.integ);
    let (s, v) = w.call(&w.admin, Method::POST, &path, None).await;
    assert_eq!(s, 422, "{v}");
    assert_eq!(v["error"]["code"], "doorbell_unsupported", "{v}");
}

#[tokio::test]
async fn only_the_organizations_admins_make_a_new_secret_and_the_old_one_stops() {
    let (logs, _guard) = capture();
    let (w, created) = world_with(with_doorbell(HEADER_PATH, "header"), Value::Null).await;
    let old = served_secret(&w).await;
    let etag = w.config().await["etag"].clone();
    let path = format!("/v1/channel-integrations/{}/doorbell-secret", w.integ);

    // A member, also one who owns a workspace, may not.
    for who in [&w.member, &w.owner] {
        let (s, v) = w.call(who, Method::POST, &path, None).await;
        assert_eq!(s, 403, "{v}");
    }
    let outsider = w.m.h.user("outsider@x.io", false).await;
    let outsider = cookie(&w.m.h.good_session(outsider).await.1);
    let (s, v) = w.call(&outsider, Method::POST, &path, None).await;
    assert_eq!(s, 404, "{v}");
    assert_eq!(served_secret(&w).await, old);

    let (s, headers, v) =
        w.m.h
            .send(
                Method::POST,
                &path,
                &[("cookie", &w.admin), ("origin", ORIGIN)],
                None,
            )
            .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(v["url"], created["doorbell"]["url"], "{v}");
    let new = v["secret"]
        .as_str()
        .unwrap_or_else(|| panic!("{v}"))
        .to_owned();
    assert_random_secret(&new);
    assert_ne!(new, old);
    // The connector's doorbell now accepts the new one only, and sees a changed config.
    assert_eq!(served_secret(&w).await, new);
    assert_ne!(w.config().await["etag"], etag);
    assert!(!w.config().await.to_string().contains(&old));
    assert_never_read_back(&w, &new).await;

    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT target_id::text, to_jsonb(a)::text FROM audit_log a \
         WHERE action='channel_integration.doorbell_rotate'",
    )
    .fetch_all(w.m.h.pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, w.integ.to_string());
    assert!(!rows[0].1.contains(&new) && !rows[0].1.contains(&old));
    let logs = logged(&logs);
    assert!(!logs.contains(&new) && !logs.contains(&old));
}

#[tokio::test]
async fn a_path_doorbell_is_made_again_as_a_new_address() {
    let (w, _) = world_with(with_doorbell(SECRET_PATH, "path"), Value::Null).await;
    let old = served_secret(&w).await;
    let path = format!("/v1/channel-integrations/{}/doorbell-secret", w.integ);
    let (s, v) = w.call(&w.admin, Method::POST, &path, None).await;
    assert_eq!(s, 200, "{v}");
    let new = served_secret(&w).await;
    assert_ne!(new, old);
    assert!(v["secret"].is_null(), "{v}");
    assert!(
        v["url"].as_str().unwrap().ends_with(&format!("/{new}")),
        "{v}"
    );
}

/// Replacing the platform credentials, by a person or by the connector's own write-back, never
/// changes or removes the doorbell secret, and nobody can choose it.
#[tokio::test]
async fn the_secret_survives_new_credentials_and_cannot_be_chosen() {
    let (w, _) = world_with(with_doorbell(HEADER_PATH, "header"), Value::Null).await;
    let secret = served_secret(&w).await;
    let one = format!("/v1/channel-integrations/{}", w.integ);
    let ok = |_: &Value| {
        json!({"outcome": "ok",
            "data": {"tenant_ref": "https://git.test", "tenant_label": "git.test"}})
    };

    let (reply, ops) = tokio::join!(
        w.call(
            &w.admin,
            Method::PATCH,
            &one,
            Some(json!({"credentials": {"platform_token": "replaced"}})),
        ),
        w.play(1, ok),
    );
    assert_eq!(reply.0, 200, "{}", reply.1);
    assert!(reply.1.get("doorbell").is_none(), "{}", reply.1);
    assert!(!ops[0].to_string().contains(&secret), "{}", ops[0]);
    let config = w.config().await;
    assert_eq!(
        config["integrations"][0]["credentials"],
        json!({"platform_token": "replaced", "doorbell_secret": secret}),
    );

    // A settings change re-checks the stored credentials without sending the secret along.
    let (reply, ops) = tokio::join!(
        w.call(
            &w.admin,
            Method::PATCH,
            &one,
            Some(json!({"config": {"server_url": "https://git.test"}})),
        ),
        w.play(1, ok),
    );
    assert_eq!(reply.0, 200, "{}", reply.1);
    assert_eq!(
        ops[0]["payload"]["credentials"],
        json!({"platform_token": "replaced"})
    );

    // The connector's write-back of the integration's credentials keeps the stored secret.
    let version = w.config().await["integrations"][0]["credentials_version"]
        .as_i64()
        .unwrap();
    let (s, v) = w
        .plane(
            w.replica,
            Method::POST,
            "/credentials",
            Some(
                json!({"target": {"integration_id": w.integ}, "expected_version": version,
                "credentials": {"platform_token": "rotated", "doorbell_secret": "chosen"}}),
            ),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        w.config().await["integrations"][0]["credentials"],
        json!({"platform_token": "rotated", "doorbell_secret": secret}),
    );

    // Nobody chooses it: not as a credential, not as a (readable) setting.
    for body in [
        json!({"credentials": {"doorbell_secret": "chosen"}}),
        json!({"config": {"server_url": "https://git.test", "doorbell_secret": "chosen"}}),
    ] {
        let (s, v) = w
            .call(&w.admin, Method::PATCH, &one, Some(body.clone()))
            .await;
        assert_eq!(s, 400, "{body} {v}");
    }
    let all = format!("/v1/orgs/{}/channel-integrations", w.org);
    for (config, credentials) in [
        (json!({}), json!({"doorbell_secret": "chosen"})),
        (json!({"doorbell_secret": "chosen"}), json!({})),
    ] {
        let mut config = config;
        config["server_url"] = json!("https://other.test");
        let (s, v) = w
            .call(
                &w.admin,
                Method::POST,
                &all,
                Some(json!({"connector_id": "tracker", "config": config,
                            "credentials": credentials})),
            )
            .await;
        assert_eq!(s, 400, "{v}");
    }
    assert_eq!(served_secret(&w).await, secret);
}

/// A doorbell is for a managed connector of a built-in type, like a presence connection.
#[tokio::test]
async fn a_self_hosted_connector_cannot_declare_a_doorbell() {
    let (w, _) = world_with(manifest(), Value::Null).await;
    let (s, v) =
        w.m.admin(
            Method::POST,
            "/v1/admin/connectors",
            Some(json!({"id": "selfy", "display_name": "Self-hosted"})),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    let b = bearer(v["token"].as_str().unwrap());
    let register = async |man: Value| {
        let (s, _, v) =
            w.m.h
                .send(
                    Method::POST,
                    "/v1/connector/register",
                    &[("authorization", b.as_str())],
                    Some(json!({"manifest": man, "signature": w.m.sign(&man), "version": "1.0.0"})),
                )
                .await;
        (s.as_u16(), v)
    };
    let mut man = with_doorbell(HEADER_PATH, "header");
    man["package"]["id"] = json!("selfy");
    man["presence_setup"] = json!({});
    man.as_object_mut().unwrap().remove("instance_setup");
    let (s, v) = register(man.clone()).await;
    assert_eq!(s, 400, "{v}");
    assert_eq!(
        v["error"]["details"]["fields"][0]["path"], "/manifest/doorbell",
        "{v}"
    );
    // Without it the same connector registers: the callback name alone is no doorbell.
    man.as_object_mut().unwrap().remove("doorbell");
    let (s, v) = register(man).await;
    assert_eq!(s, 200, "{v}");
}
