#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (FIX-392) Only SQLSTATE class 22 marks an error as "the same data would fail again": every
//! other failure stays one that is tried again.

use aurora_core::ApiError;
use aurora_db::DbError;
use aurora_testkit::TestDb;

async fn error_of(pool: &sqlx::PgPool, sql: &'static str) -> ApiError {
    DbError::from(sqlx::query(sql).execute(pool).await.unwrap_err()).into()
}

#[tokio::test]
async fn only_a_data_exception_is_marked() {
    let (_db, pool) = TestDb::with_pool().await;
    for sql in [
        "SELECT 1 / 0",
        "SELECT 9223372036854775807::bigint + 1",
        "SELECT '\"\\u0000\"'::jsonb",
    ] {
        let e = error_of(&pool, sql).await;
        assert!(e.is_data_exception(), "{sql}");
        assert_eq!(e.status().as_u16(), 500, "{sql}");
    }
    for sql in [
        // serialization failure, deadlock, a bug, a constraint
        "DO $$ BEGIN RAISE SQLSTATE '40001'; END $$",
        "DO $$ BEGIN RAISE SQLSTATE '40P01'; END $$",
        "SELECT no_such_column",
        "DO $$ BEGIN RAISE SQLSTATE '23514'; END $$",
    ] {
        assert!(!error_of(&pool, sql).await.is_data_exception(), "{sql}");
    }
    pool.close().await;
    assert!(!error_of(&pool, "SELECT 1").await.is_data_exception());
}
