//! FIX-308: `request_log.decision` allows every decision the gateway can log. A row the CHECK
//! refuses is a lost audit row.

use aurora_db::repo::gateway::RequestDecision;
use aurora_testkit::TestDb;
use std::collections::BTreeSet;
use uuid::Uuid;

async fn insert(pool: &sqlx::PgPool, decision: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO request_log (id, ts, org_id, workspace_id, agent_id, credential_kind, lane,
             method, host, path, decision, status, latency_ms)
         VALUES ($1, now(), $1, $1, $1, 'agent', 'mitm', 'GET', 'h', '/', $2, 403, 1)",
    )
    .bind(Uuid::now_v7())
    .bind(decision)
    .execute(pool)
    .await
    .map(|_| ())
}

/// The CHECK of `request_log` and of every partition allows exactly `RequestDecision::ALL`.
#[tokio::test]
async fn the_check_allows_exactly_the_one_decision_list() {
    let (_db, pool) = TestDb::with_pool().await;
    // Monthly maintenance makes a table like the parent and attaches it.
    let made = aurora_db::repo::request_log::ensure_partitions(&pool, chrono::Utc::now(), 1)
        .await
        .unwrap();
    assert_eq!(made.len(), 2);
    assert!(insert(&pool, "app_untooled_blocked").await.is_ok());
    assert!(insert(&pool, "made_up").await.is_err());
    let checks: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.relid::regclass::text, pg_get_constraintdef(c.oid)
           FROM pg_partition_tree('request_log') t
           JOIN pg_constraint c ON c.conrelid = t.relid
            AND c.conname = 'request_log_decision_check'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let relations: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_partition_tree('request_log')")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(relations, 4, "the parent, its default and two months");
    assert_eq!(checks.len() as i64, relations, "{checks:?}");
    let want: BTreeSet<&str> = RequestDecision::ALL.iter().map(|d| d.as_str()).collect();
    assert_eq!(want.len(), RequestDecision::ALL.len(), "no text twice");
    for (relation, def) in &checks {
        // `CHECK ((decision = ANY (ARRAY['allow'::text, …])))`: the quoted values.
        let allowed: BTreeSet<&str> = def.split('\'').skip(1).step_by(2).collect();
        assert_eq!(allowed, want, "{relation}: {def}");
    }
}

/// The refusal decisions the CHECK did not allow before migration 000304.
#[tokio::test]
async fn request_log_accepts_the_refusal_decisions_it_used_to_refuse() {
    let (_db, pool) = TestDb::with_pool().await;
    let mut refused = Vec::new();
    for decision in [
        "tool_body_refused",
        "tool_query_refused",
        "tool_scope_missing",
        "app_untooled_blocked",
        "read_only_connection",
    ] {
        if insert(&pool, decision).await.is_err() {
            refused.push(decision);
        }
    }
    assert!(refused.is_empty(), "the CHECK refuses {refused:?}");
    assert!(insert(&pool, "made_up").await.is_err());
}
