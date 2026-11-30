#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-CHL-1, C-1223, SEC-184; 18 §Channel lists) Migration `20261201000307`: the channel
//! allow/deny entries, one per (level scope, integration, space), and what deletes them.

use aurora_db::PgPool;
use aurora_db::repo::orgs;
use aurora_testkit::TestDb;
use uuid::Uuid;

struct World {
    org: Uuid,
    other_org: Uuid,
    ws: Uuid,
    integ: Uuid,
    user: Uuid,
}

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

async fn world(pool: &PgPool) -> World {
    let org_id = org(pool).await;
    let other_org = org(pool).await;
    let ws = Uuid::now_v7();
    sqlx::query("INSERT INTO workspaces (id, org_id, slug, name) VALUES ($1, $2, $3, 'w')")
        .bind(ws)
        .bind(org_id)
        .bind(ws.to_string())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO connectors (id, display_name, token_hash, status)
         VALUES ('chat', 'Chat', $1, 'active')",
    )
    .bind(vec![1u8; 32])
    .execute(pool)
    .await
    .unwrap();
    let integ = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO channel_integrations (id, org_id, serves, connector_id, tenant_ref,
             tenant_label, config, credentials_ref, status)
         VALUES ($1, NULL, 'all', 'chat', 't1', 'T', '{}', 'ref', 'active')",
    )
    .bind(integ)
    .execute(pool)
    .await
    .unwrap();
    let user = Uuid::now_v7();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'U')")
        .bind(user)
        .bind(format!("{user}@x.io"))
        .execute(pool)
        .await
        .unwrap();
    World {
        org: org_id,
        other_org,
        ws,
        integ,
        user,
    }
}

async fn insert(
    pool: &PgPool,
    w: &World,
    level: &str,
    org: Option<Uuid>,
    ws: Option<Uuid>,
    space: &str,
    effect: &str,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO channel_space_rules
             (id, level, org_id, workspace_id, integration_id, space_ref, space_label,
              space_kind, effect, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, 'town', 'channel', $7, $8)",
    )
    .bind(id)
    .bind(level)
    .bind(org)
    .bind(ws)
    .bind(w.integ)
    .bind(space)
    .bind(effect)
    .bind(w.user)
    .execute(pool)
    .await?;
    Ok(id)
}

fn constraint(e: &sqlx::Error) -> String {
    e.as_database_error()
        .and_then(|d| d.constraint())
        .unwrap_or_default()
        .to_owned()
}

async fn count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM channel_space_rules")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_level_fixes_which_scope_columns_are_set() {
    let (_db, pool) = TestDb::with_pool().await;
    let w = world(&pool).await;
    for (level, o, ws) in [
        ("instance", Some(w.org), None),
        ("instance", None, Some(w.ws)),
        ("org", None, None),
        ("org", Some(w.org), Some(w.ws)),
        ("workspace", Some(w.org), None),
        ("workspace", None, Some(w.ws)),
    ] {
        let e = insert(&pool, &w, level, o, ws, "C1", "deny")
            .await
            .unwrap_err();
        assert_eq!(
            constraint(&e),
            "channel_space_rules_scope_check",
            "{level}: {e}"
        );
    }
    // A workspace entry names its workspace's own organization.
    assert!(
        insert(&pool, &w, "workspace", Some(w.other_org), Some(w.ws), "C1", "deny")
            .await
            .is_err()
    );
    assert!(
        insert(&pool, &w, "team", None, None, "C1", "deny")
            .await
            .is_err()
    );
    assert!(
        insert(&pool, &w, "instance", None, None, "C1", "block")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn one_entry_per_level_scope_integration_and_space() {
    let (_db, pool) = TestDb::with_pool().await;
    let w = world(&pool).await;
    let scopes = [
        ("instance", None, None),
        ("org", Some(w.org), None),
        ("org", Some(w.other_org), None),
        ("workspace", Some(w.org), Some(w.ws)),
    ];
    // The same space once in each scope.
    for (level, o, ws) in scopes {
        insert(&pool, &w, level, o, ws, "C1", "deny").await.unwrap();
    }
    // A second one in a scope, whatever its effect, is refused.
    for (level, o, ws) in scopes {
        let e = insert(&pool, &w, level, o, ws, "C1", "allow")
            .await
            .unwrap_err();
        assert_eq!(constraint(&e), "channel_space_rules_scope_space_uq", "{e}");
    }
    insert(&pool, &w, "instance", None, None, "C2", "allow")
        .await
        .unwrap();
    assert_eq!(count(&pool).await, 5);
}

#[tokio::test]
async fn a_workspace_limit_is_at_least_two() {
    let (_db, pool) = TestDb::with_pool().await;
    let w = world(&pool).await;
    let set = |v: i32| {
        sqlx::query("UPDATE workspaces SET channel_max_members = $2 WHERE id = $1")
            .bind(w.ws)
            .bind(v)
    };
    assert!(set(1).execute(&pool).await.is_err());
    set(2).execute(&pool).await.unwrap();
}

#[tokio::test]
async fn entries_go_with_their_integration_organization_or_workspace_and_outlive_their_author() {
    let (_db, pool) = TestDb::with_pool().await;
    let w = world(&pool).await;
    insert(&pool, &w, "instance", None, None, "C1", "deny")
        .await
        .unwrap();
    insert(&pool, &w, "org", Some(w.org), None, "C1", "deny")
        .await
        .unwrap();
    insert(&pool, &w, "org", Some(w.other_org), None, "C1", "deny")
        .await
        .unwrap();
    insert(&pool, &w, "workspace", Some(w.org), Some(w.ws), "C1", "deny")
        .await
        .unwrap();

    // The author goes: the entries stay, unattributed.
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(w.user)
        .execute(&pool)
        .await
        .unwrap();
    let authored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM channel_space_rules WHERE created_by IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((authored, count(&pool).await), (0, 4));

    // The workspace goes.
    sqlx::query("DELETE FROM workspaces WHERE id = $1")
        .bind(w.ws)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(count(&pool).await, 3);

    // The organization goes, by the real cascade.
    let mut tx = pool.begin().await.unwrap();
    orgs::delete_cascade(&mut tx, w.org).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count(&pool).await, 2);

    // The integration goes.
    sqlx::query("DELETE FROM channel_integrations WHERE id = $1")
        .bind(w.integ)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(count(&pool).await, 0);
}
