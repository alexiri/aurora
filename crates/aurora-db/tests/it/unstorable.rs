#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (FIX-392) Which database errors mean "the same data would fail again": SQLSTATE class 22 and
//! the check, not-null and foreign-key violations. Every other failure stays one to try again.

use aurora_core::ApiError;
use aurora_db::DbError;
use aurora_testkit::TestDb;

async fn error_of(pool: &sqlx::PgPool, sql: &'static str) -> ApiError {
    DbError::from(sqlx::query(sql).execute(pool).await.unwrap_err()).into()
}

#[tokio::test]
async fn only_refused_data_is_marked() {
    let (_db, pool) = TestDb::with_pool().await;
    for sql in [
        "SELECT 1 / 0",
        "SELECT 9223372036854775807::bigint + 1",
        "SELECT '\"\\u0000\"'::jsonb",
        "DO $$ BEGIN RAISE SQLSTATE '23514'; END $$",
        "DO $$ BEGIN RAISE SQLSTATE '23502'; END $$",
        "DO $$ BEGIN RAISE SQLSTATE '23503'; END $$",
    ] {
        let e = error_of(&pool, sql).await;
        assert!(e.unstorable().is_some(), "{sql}");
        assert_eq!(e.status().as_u16(), 500, "{sql}");
    }
    for sql in [
        // serialization failure, deadlock, a bug, the rest of class 23
        "DO $$ BEGIN RAISE SQLSTATE '40001'; END $$",
        "DO $$ BEGIN RAISE SQLSTATE '40P01'; END $$",
        "SELECT no_such_column",
        "DO $$ BEGIN RAISE SQLSTATE '23505'; END $$",
        "DO $$ BEGIN RAISE SQLSTATE '23P01'; END $$",
        "DO $$ BEGIN RAISE SQLSTATE '23001'; END $$",
    ] {
        assert!(error_of(&pool, sql).await.unstorable().is_none(), "{sql}");
    }
    pool.close().await;
    assert!(error_of(&pool, "SELECT 1").await.unstorable().is_none());
}
