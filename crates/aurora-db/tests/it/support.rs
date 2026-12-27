//! Rows several database tests start from.
#![allow(clippy::unwrap_used)]

use aurora_db::PgPool;
use uuid::Uuid;

pub async fn org(pool: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO organizations (id, slug, name, external_id) VALUES ($1, $2, 'o', $2)")
        .bind(id)
        .bind(id.to_string())
        .execute(pool)
        .await
        .unwrap();
    id
}

pub async fn workspace(pool: &PgPool, org: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO workspaces (id, org_id, slug, name) VALUES ($1, $2, $3, 'w')")
        .bind(id)
        .bind(org)
        .bind(id.to_string())
        .execute(pool)
        .await
        .unwrap();
    id
}
