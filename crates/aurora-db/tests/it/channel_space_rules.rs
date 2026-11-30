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
    agent: Uuid,
    other_agent: Uuid,
    integ: Uuid,
    user: Uuid,
}

async fn agent(pool: &PgPool, org: Uuid, ws: Uuid, handle: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO agents (id, org_id, workspace_id, handle, name, kind, harness)
         VALUES ($1, $2, $3, $4, $4, 'hosted', 'fake')",
    )
    .bind(id)
    .bind(org)
    .bind(ws)
    .bind(handle)
    .execute(pool)
    .await
    .unwrap();
    id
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
        agent: agent(pool, org_id, ws, "a1").await,
        other_agent: agent(pool, org_id, ws, "a2").await,
        integ,
        user,
    }
}

/// The scope columns of one entry: organization, workspace, agent.
type Ids = (Option<Uuid>, Option<Uuid>, Option<Uuid>);

async fn insert(
    pool: &PgPool,
    w: &World,
    level: &str,
    (org, ws, agent): Ids,
    space: &str,
    effect: &str,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO channel_space_rules
             (id, level, org_id, workspace_id, agent_id, integration_id, space_ref, space_label,
              space_kind, effect, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'town', 'channel', $8, $9)",
    )
    .bind(id)
    .bind(level)
    .bind(org)
    .bind(ws)
    .bind(agent)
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
    let (o, s, a) = (Some(w.org), Some(w.ws), Some(w.agent));
    for (level, ids) in [
        ("instance", (o, None, None)),
        ("instance", (None, s, None)),
        ("instance", (None, None, a)),
        ("org", (None, None, None)),
        ("org", (o, s, None)),
        ("org", (o, None, a)),
        ("workspace", (o, None, None)),
        ("workspace", (None, s, None)),
        ("workspace", (o, s, a)),
        ("agent", (o, s, None)),
        ("agent", (None, None, a)),
        ("agent", (None, s, a)),
        ("agent", (o, None, a)),
    ] {
        let e = insert(&pool, &w, level, ids, "C1", "deny")
            .await
            .unwrap_err();
        assert_eq!(
            constraint(&e),
            "channel_space_rules_scope_check",
            "{level} {ids:?}: {e}"
        );
    }
    // A workspace entry names its workspace's own organization.
    let wrong_org = (Some(w.other_org), s, None);
    assert!(
        insert(&pool, &w, "workspace", wrong_org, "C1", "deny")
            .await
            .is_err()
    );
    let none = (None, None, None);
    assert!(insert(&pool, &w, "team", none, "C1", "deny").await.is_err());
    assert!(
        insert(&pool, &w, "instance", none, "C1", "block")
            .await
            .is_err()
    );
}

/// An agent entry carries the agent's own workspace, whoever writes the row.
#[tokio::test]
async fn an_agent_entry_names_the_agents_own_workspace() {
    let (_db, pool) = TestDb::with_pool().await;
    let w = world(&pool).await;
    let other_ws = Uuid::now_v7();
    sqlx::query("INSERT INTO workspaces (id, org_id, slug, name) VALUES ($1, $2, $3, 'w2')")
        .bind(other_ws)
        .bind(w.org)
        .bind(other_ws.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let ids = (Some(w.org), Some(other_ws), Some(w.agent));
    let e = insert(&pool, &w, "agent", ids, "C1", "deny")
        .await
        .unwrap_err();
    assert_eq!(constraint(&e), "channel_space_rules_agent_fk", "{e}");
    let own = (Some(w.org), Some(w.ws), Some(w.agent));
    insert(&pool, &w, "agent", own, "C1", "deny").await.unwrap();
}

#[tokio::test]
async fn one_entry_per_level_scope_integration_and_space() {
    let (_db, pool) = TestDb::with_pool().await;
    let w = world(&pool).await;
    let (o, s) = (Some(w.org), Some(w.ws));
    let scopes = [
        ("instance", (None, None, None)),
        ("org", (o, None, None)),
        ("org", (Some(w.other_org), None, None)),
        ("workspace", (o, s, None)),
        ("agent", (o, s, Some(w.agent))),
        ("agent", (o, s, Some(w.other_agent))),
    ];
    // The same space once in each scope.
    for (level, ids) in scopes {
        insert(&pool, &w, level, ids, "C1", "deny").await.unwrap();
    }
    // A second one in a scope, whatever its effect, is refused.
    for (level, ids) in scopes {
        let e = insert(&pool, &w, level, ids, "C1", "allow")
            .await
            .unwrap_err();
        assert_eq!(constraint(&e), "channel_space_rules_scope_space_uq", "{e}");
    }
    insert(&pool, &w, "instance", (None, None, None), "C2", "allow")
        .await
        .unwrap();
    assert_eq!(count(&pool).await, 7);
}

#[tokio::test]
async fn a_workspaces_and_an_agents_limit_are_at_least_two() {
    let (_db, pool) = TestDb::with_pool().await;
    let w = world(&pool).await;
    for (sql, id) in [
        (
            "UPDATE workspaces SET channel_max_members = $2 WHERE id = $1",
            w.ws,
        ),
        (
            "UPDATE agents SET channel_max_members = $2 WHERE id = $1",
            w.agent,
        ),
    ] {
        let set = |v: i32| sqlx::query(sql).bind(id).bind(v);
        assert!(set(1).execute(&pool).await.is_err(), "{sql}");
        set(2).execute(&pool).await.unwrap();
    }
}

#[tokio::test]
async fn entries_go_with_their_integration_organization_or_workspace_and_outlive_their_author() {
    let (_db, pool) = TestDb::with_pool().await;
    let w = world(&pool).await;
    let (o, s) = (Some(w.org), Some(w.ws));
    for (level, ids) in [
        ("instance", (None, None, None)),
        ("org", (o, None, None)),
        ("org", (Some(w.other_org), None, None)),
        ("workspace", (o, s, None)),
        ("agent", (o, s, Some(w.agent))),
        ("agent", (o, s, Some(w.other_agent))),
    ] {
        insert(&pool, &w, level, ids, "C1", "deny").await.unwrap();
    }

    // The author goes: the entries stay, unattributed.
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(w.user)
        .execute(&pool)
        .await
        .unwrap();
    let authored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM channel_space_rules WHERE created_by IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((authored, count(&pool).await), (0, 6));

    // An agent goes.
    sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(w.other_agent)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(count(&pool).await, 5);

    // The workspace goes, its agents first (they restrict it).
    for sql in [
        "DELETE FROM agents WHERE workspace_id = $1",
        "DELETE FROM workspaces WHERE id = $1",
    ] {
        sqlx::query(sql).bind(w.ws).execute(&pool).await.unwrap();
    }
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
