#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! FIX-148 (AUDIT-004 F-6): `PUT /v1/orgs/{org}/scim` answers with what it stored.

use crate::scim_common::*;
use http::Method;
use serde_json::{Value, json};

#[tokio::test]
async fn settings_put_returns_what_it_stored() {
    let fx = ScimFx::new().await;
    let org = fx.org;
    let (s, v) = fx
        .mgmt(
            Method::PUT,
            &format!("/v1/orgs/{org}/scim"),
            Some(json!({"enabled": true, "email_domains": ["a.io", "b.io"], "exclusive": true})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["enabled"], true, "{v}");
    assert_eq!(v["email_domains"], json!(["a.io", "b.io"]), "{v}");
    assert_eq!(v["exclusive"], true, "{v}");
    let (s, g) = fx
        .mgmt(Method::GET, &format!("/v1/orgs/{org}/scim"), None)
        .await;
    assert_eq!(s, 200, "{g}");
    assert_eq!(g["enabled"], v["enabled"]);
    assert_eq!(g["email_domains"], v["email_domains"]);
    assert_eq!(g["exclusive"], v["exclusive"]);
}

/// (P6-FRIC-1A, SEC-181 (2)) The SCIM settings are one key of `organizations.settings`: saving
/// them while another change to the organization is committing must not write the old document
/// back. Here an owner turns tool-problem sharing off; were it undone, the report text would be
/// readable by instance admins again while the audit says it is not.
///
/// The barrier is the database's own: the other change holds the organization's row until
/// Postgres reports that the SCIM request waits for it.
#[tokio::test]
async fn a_scim_save_never_undoes_a_settings_change_made_beside_it() {
    let fx = ScimFx::new().await;
    let org = fx.org;
    let mut other = fx.h.pool().begin().await.unwrap();
    sqlx::query(
        "UPDATE organizations SET settings = settings || '{\"tool_problems\":{\"share\":false}}'
          WHERE id = $1",
    )
    .bind(org)
    .execute(&mut *other)
    .await
    .unwrap();
    let uri = format!("/v1/orgs/{org}/scim");
    let save = fx.mgmt(Method::PUT, &uri, Some(json!({"exclusive": true})));
    let release = async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                  WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(fx.h.pool())
            .await
            .unwrap();
            if waiting > 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the SCIM save never waited for the organization's row"
            );
            tokio::task::yield_now().await;
        }
        other.commit().await.unwrap();
    };
    let ((status, body), ()) = tokio::join!(save, release);
    assert_eq!(status, 200, "{body}");
    let stored: Value = sqlx::query_scalar("SELECT settings FROM organizations WHERE id = $1")
        .bind(org)
        .fetch_one(fx.h.pool())
        .await
        .unwrap();
    assert_eq!(stored["tool_problems"], json!({"share": false}), "{stored}");
    assert_eq!(stored["scim"]["exclusive"], true, "{stored}");
    assert_eq!(stored["scim"]["enabled"], true, "{stored}");
}
