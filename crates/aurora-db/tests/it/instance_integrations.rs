#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-ICH-1, C-1215, SEC-183; 18 §Instance integrations › Data) Migration `20261201000306`:
//! an instance integration (`org_id` null), its served organizations, and the one `served()`
//! predicate.

use aurora_db::PgPool;
use aurora_db::repo::channel_integrations as repo;
use aurora_db::repo::orgs;
use aurora_testkit::TestDb;
use uuid::Uuid;

async fn org(pool: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO organizations (id, slug, name, external_id) VALUES ($1, $2, 'o', $2)")
        .bind(id)
        .bind(id.to_string())
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn connector(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO connectors (id, display_name, token_hash, status)
         VALUES ('chat', 'Chat', $1, 'active')",
    )
    .bind(vec![1u8; 32])
    .execute(pool)
    .await
    .unwrap();
}

async fn integration(
    pool: &PgPool,
    org: Option<Uuid>,
    serves: &str,
    tenant: &str,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO channel_integrations (id, org_id, serves, connector_id, tenant_ref,
             tenant_label, config, credentials_ref, status)
         VALUES ($1, $2, $3, 'chat', $4, 'T', '{}', 'ref', 'active')",
    )
    .bind(id)
    .bind(org)
    .bind(serves)
    .bind(tenant)
    .execute(pool)
    .await
    .map(|_| id)
}

async fn row(pool: &PgPool, integ: Uuid, org: Uuid, selected: bool, off: bool) {
    sqlx::query(
        "INSERT INTO channel_integration_orgs (integration_id, org_id, selected, switched_off)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(integ)
    .bind(org)
    .bind(selected)
    .bind(off)
    .execute(pool)
    .await
    .unwrap();
}

fn constraint(e: &sqlx::Error) -> String {
    e.as_database_error()
        .and_then(|d| d.constraint())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn only_an_instance_integration_may_choose_its_organizations() {
    let (_db, pool) = TestDb::with_pool().await;
    connector(&pool).await;
    let a = org(&pool).await;
    integration(&pool, None, "all", "t1").await.unwrap();
    integration(&pool, None, "selected", "t2").await.unwrap();
    integration(&pool, Some(a), "all", "t3").await.unwrap();
    let e = integration(&pool, Some(a), "selected", "t4")
        .await
        .unwrap_err();
    assert_eq!(constraint(&e), "channel_integrations_serves_check");
    assert!(integration(&pool, None, "some", "t5").await.is_err());
    // The column defaults to `all`.
    let serves: Vec<String> = sqlx::query_scalar(
        "SELECT column_default FROM information_schema.columns
          WHERE table_name = 'channel_integrations' AND column_name = 'serves'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(serves[0].starts_with("'all'"), "{serves:?}");
}

#[tokio::test]
async fn a_tenant_is_bound_once_whichever_scope_has_it() {
    let (_db, pool) = TestDb::with_pool().await;
    connector(&pool).await;
    let a = org(&pool).await;
    let b = org(&pool).await;
    integration(&pool, None, "all", "t1").await.unwrap();
    integration(&pool, Some(a), "all", "t2").await.unwrap();
    for (scope, tenant) in [(None, "t1"), (Some(a), "t1"), (None, "t2"), (Some(b), "t2")] {
        let e = integration(&pool, scope, "all", tenant).await.unwrap_err();
        assert_eq!(
            constraint(&e),
            "channel_integrations_connector_id_tenant_ref_key",
            "{scope:?} {tenant}"
        );
    }
}

/// `served(i, o)` and `offered(i, o)` for `all`, `selected`, switched off and an org
/// integration (docs/03 §channel_integration_orgs).
#[tokio::test]
async fn served_and_offered() {
    let (_db, pool) = TestDb::with_pool().await;
    connector(&pool).await;
    let a = org(&pool).await;
    let b = org(&pool).await;
    let all = integration(&pool, None, "all", "t1").await.unwrap();
    let selected = integration(&pool, None, "selected", "t2").await.unwrap();
    let own = integration(&pool, Some(a), "all", "t3").await.unwrap();

    let check = |integ: Uuid, org: Uuid| {
        let pool = pool.clone();
        async move {
            (
                repo::offered(&pool, integ, org).await.unwrap(),
                repo::served(&pool, integ, org).await.unwrap(),
            )
        }
    };
    assert_eq!(check(all, a).await, (true, true));
    assert_eq!(check(selected, a).await, (false, false));
    assert_eq!(check(own, a).await, (true, true));
    assert_eq!(check(own, b).await, (false, false));

    row(&pool, selected, a, true, false).await;
    assert_eq!(check(selected, a).await, (true, true));
    assert_eq!(check(selected, b).await, (false, false));

    // The organization's switch tightens either kind and never widens.
    row(&pool, all, b, false, true).await;
    assert_eq!(check(all, b).await, (true, false));
    assert_eq!(check(all, a).await, (true, true));
    row(&pool, selected, b, false, true).await;
    assert_eq!(check(selected, b).await, (false, false));
    // A row never serves an org integration's other organizations.
    row(&pool, own, b, true, false).await;
    assert_eq!(check(own, b).await, (false, false));
    // Unknown ids are served by nothing.
    assert_eq!(check(Uuid::now_v7(), a).await, (false, false));
}

#[tokio::test]
async fn deleting_an_organization_leaves_instance_integrations_and_drops_its_rows() {
    let (_db, pool) = TestDb::with_pool().await;
    connector(&pool).await;
    let a = org(&pool).await;
    let b = org(&pool).await;
    let instance = integration(&pool, None, "selected", "t1").await.unwrap();
    integration(&pool, Some(a), "all", "t2").await.unwrap();
    row(&pool, instance, a, true, false).await;
    row(&pool, instance, b, true, false).await;
    let mut tx = pool.begin().await.unwrap();
    orgs::delete_cascade(&mut tx, a).await.unwrap();
    tx.commit().await.unwrap();
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM channel_integrations")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(left, vec![instance]);
    let rows: Vec<Uuid> = sqlx::query_scalar("SELECT org_id FROM channel_integration_orgs")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows, vec![b]);
}
