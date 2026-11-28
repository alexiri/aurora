#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-PING-1 (security review): `20261201000297_connection_token_expiry.sql` widens the actor
//! kinds of the audit log without reading the table under its exclusive lock: the new check is
//! added `NOT VALID` (every row it holds already satisfies the narrower list it replaces), and is
//! enforced for every row written from then on.
use aurora_testkit::TestDb;

#[tokio::test]
async fn the_wider_actor_kind_check_scans_nothing_and_still_binds_new_rows() {
    let (_db, pool) = TestDb::with_pool().await;
    // One row per table of the constraint: the log itself and any partition of it.
    let validated: Vec<bool> = sqlx::query_scalar(
        "SELECT convalidated FROM pg_constraint WHERE conname = 'audit_log_actor_kind_check'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(!validated.is_empty(), "the check exists");
    assert!(
        validated.iter().all(|v| !v),
        "the migration validated the check, which scans the whole log: {validated:?}"
    );
    let insert = |kind: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO audit_log (id, actor_kind, actor_label, source, action, outcome) \
                 VALUES (gen_random_uuid(), $1, 'x', 'channel', 'test.action', 'success')",
            )
            .bind(kind)
            .execute(&pool)
            .await
        }
    };
    insert("connector").await.unwrap();
    let refused = insert("robot").await.unwrap_err().to_string();
    assert!(refused.contains("audit_log_actor_kind_check"), "{refused}");
}
