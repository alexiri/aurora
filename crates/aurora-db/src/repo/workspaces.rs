//! Workspaces and access bindings.

use super::{After, split};
use crate::DbError;
use chrono::{DateTime, Utc};
use sqlx::PgExecutor;
use uuid::Uuid;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WorkspaceRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub slug: String,
    pub name: String,
    pub timezone: String,
    pub memory_language: String,
    /// (RFE-025) `enabled` | `owners_only` | `disabled`; null = inherit.
    pub byo_posture: Option<String>,
    /// (P6-CHL-1) The workspace's own channel member limit; null = inherit.
    pub channel_max_members: Option<i32>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const COLS: &str = "id, org_id, slug, name, timezone, memory_language, byo_posture, \
    channel_max_members, created_at, updated_at";

pub const SLUG_CONSTRAINT: &str = "workspaces_org_id_slug_key";

pub async fn insert<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    org: Uuid,
    slug: &str,
    name: &str,
    timezone: &str,
    memory_language: &str,
) -> Result<WorkspaceRow, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO workspaces (id, org_id, slug, name, timezone, memory_language)
         VALUES ($1,$2,$3,$4,$5,$6) RETURNING {COLS}"
    )))
    .bind(id)
    .bind(org)
    .bind(slug)
    .bind(name)
    .bind(timezone)
    .bind(memory_language)
    .fetch_one(exec)
    .await?)
}

pub async fn slug_exists<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    slug: &str,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM workspaces WHERE org_id = $1 AND slug = $2)",
    )
    .bind(org)
    .bind(slug)
    .fetch_one(exec)
    .await?)
}

pub async fn get<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
) -> Result<Option<WorkspaceRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM workspaces WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(exec)
    .await?)
}

pub async fn get_by_slug<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    slug: &str,
) -> Result<Option<WorkspaceRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM workspaces WHERE org_id = $1 AND slug = $2"
    )))
    .bind(org)
    .bind(slug)
    .fetch_optional(exec)
    .await?)
}

/// Workspaces of `org` visible to `user`: all for org owner/admin (`all`),
/// otherwise those with a binding.
pub async fn list_visible<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    user: Uuid,
    all: bool,
    after: After,
    fetch: i64,
) -> Result<Vec<WorkspaceRow>, DbError> {
    let (t, id) = split(after);
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM workspaces w WHERE w.org_id = $1
         AND ($2 OR EXISTS (SELECT 1 FROM effective_workspace_access a WHERE a.workspace_id = w.id AND a.user_id = $3))
         AND ($4::timestamptz IS NULL OR (w.created_at, w.id) < ($4, $5))
         ORDER BY w.created_at DESC, w.id DESC LIMIT $6"
    )))
    .bind(org)
    .bind(all)
    .bind(user)
    .bind(t)
    .bind(id)
    .bind(fetch)
    .fetch_all(exec)
    .await?)
}

pub async fn update<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    name: Option<&str>,
    timezone: Option<&str>,
    memory_language: Option<&str>,
) -> Result<WorkspaceRow, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE workspaces SET name = COALESCE($2, name), timezone = COALESCE($3, timezone),
         home_sync_generation = home_sync_generation
             + CASE WHEN $4::text IS NOT NULL AND $4::text <> memory_language THEN 1 ELSE 0 END,
         memory_language = COALESCE($4, memory_language), updated_at = now()
         WHERE id = $1 RETURNING {COLS}"
    )))
    .bind(id)
    .bind(name)
    .bind(timezone)
    .bind(memory_language)
    .fetch_one(exec)
    .await?)
}

/// Tables with a `RESTRICT`/`NO ACTION` foreign key into `workspaces` (rows that must be gone
/// before the workspace row can be). The `deletion` test in `crates/aurora-db/tests` compares
/// this list with `pg_constraint`, so a new restricting table fails loudly there.
pub const WORKSPACE_RESTRICT_CHILDREN: &[&str] = &[];

pub async fn delete<'e, E: PgExecutor<'e>>(exec: E, id: Uuid) -> Result<(), DbError> {
    sqlx::query("DELETE FROM workspaces WHERE id = $1")
        .bind(id)
        .execute(exec)
        .await?;
    Ok(())
}

pub async fn memory_language_exists<'e, E: PgExecutor<'e>>(
    exec: E,
    name: &str,
) -> Result<bool, DbError> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_ts_config WHERE cfgname = $1)")
            .bind(name)
            .fetch_one(exec)
            .await?,
    )
}

pub async fn bind_user<'e, E: PgExecutor<'e>>(
    exec: E,
    ws: Uuid,
    user: Uuid,
    role: &str,
) -> Result<(), DbError> {
    sqlx::query(
        // P4-IDP-1: on a claim-managed row a manual role goes to `base_role` and the effective
        // role stays the stronger of the two, so a binding never undercuts the claim.
        "INSERT INTO workspace_access (workspace_id, user_id, role) VALUES ($1,$2,$3)
         ON CONFLICT (workspace_id, user_id) DO UPDATE SET
           role = CASE WHEN workspace_access.idp_role IS NULL THEN EXCLUDED.role
             WHEN array_position(ARRAY['member','approver','owner'], EXCLUDED.role)
                >= array_position(ARRAY['member','approver','owner'], workspace_access.idp_role)
             THEN EXCLUDED.role ELSE workspace_access.idp_role END,
           base_role = CASE WHEN workspace_access.idp_role IS NULL THEN workspace_access.base_role
             ELSE EXCLUDED.role END,
           updated_at = now()",
    )
    .bind(ws)
    .bind(user)
    .bind(role)
    .execute(exec)
    .await?;
    Ok(())
}

/// Explicit (direct) workspace roles of `user` among `ids` (phase 2, RFE-012:
/// member/approver/owner). For *what is bound* (placement); what the person **can do** is
/// [`effective_roles_of`].
pub async fn roles_of<'e, E: PgExecutor<'e>>(
    exec: E,
    user: Uuid,
    ids: &[Uuid],
) -> Result<Vec<(Uuid, String)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT workspace_id, role FROM workspace_access WHERE user_id = $1 AND workspace_id = ANY($2)",
    )
    .bind(user)
    .bind(ids)
    .fetch_all(exec)
    .await?)
}

/// **Effective** workspace roles of `user` among `ids` (FIX-083, D-130(b); FIX-234, D-477): from
/// the `effective_workspace_access` view — since migration `20261201000282` exactly the access
/// in one's own right — so a workspace's `my_role` agrees with `/v1/me` and the access law.
pub async fn effective_roles_of<'e, E: PgExecutor<'e>>(
    exec: E,
    user: Uuid,
    ids: &[Uuid],
) -> Result<Vec<(Uuid, String)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT workspace_id, role FROM effective_workspace_access \
         WHERE user_id = $1 AND workspace_id = ANY($2)",
    )
    .bind(user)
    .bind(ids)
    .fetch_all(exec)
    .await?)
}

/// Returns whether a row was removed.
pub async fn unbind_user<'e, E: PgExecutor<'e>>(
    exec: E,
    ws: Uuid,
    user: Uuid,
) -> Result<bool, DbError> {
    Ok(
        sqlx::query("DELETE FROM workspace_access WHERE workspace_id = $1 AND user_id = $2")
            .bind(ws)
            .bind(user)
            .execute(exec)
            .await?
            .rows_affected()
            > 0,
    )
}

/// (P5-APIGAP-4, C-1051) The direct binding of `user` in `ws`, locked for a status change:
/// `(role, status, idp_role)`; `None` when the person has no direct row.
pub async fn lock_binding(
    conn: &mut sqlx::PgConnection,
    ws: Uuid,
    user: Uuid,
) -> Result<Option<(String, String, Option<String>)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT role, status, idp_role FROM workspace_access
         WHERE workspace_id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(ws)
    .bind(user)
    .fetch_optional(&mut *conn)
    .await?)
}

/// (P5-APIGAP-4, C-1051) Sets the binding's `status` (`active` | `suspended`). The role,
/// `created_at` (the Joined date) and every IdP column are untouched.
pub async fn set_binding_status(
    conn: &mut sqlx::PgConnection,
    ws: Uuid,
    user: Uuid,
    status: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE workspace_access SET status = $3, updated_at = now()
         WHERE workspace_id = $1 AND user_id = $2",
    )
    .bind(ws)
    .bind(user)
    .bind(status)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// (P5-APIGAP-4, C-1051) Users other than `except` with an effective `owner` role in `ws`
/// (the access law's view: active, not suspended; FIX-234, D-477 — owners in their own right
/// only).
pub async fn other_active_owners(
    conn: &mut sqlx::PgConnection,
    ws: Uuid,
    except: Uuid,
) -> Result<i64, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM effective_workspace_access
         WHERE workspace_id = $1 AND role = 'owner' AND user_id <> $2",
    )
    .bind(ws)
    .bind(except)
    .fetch_one(&mut *conn)
    .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AccessRow {
    pub user_id: Uuid,
    pub email: String,
    pub display_name: String,
    pub role: String,
    pub implicit: bool,
    pub created_at: DateTime<Utc>,
    /// (P4-IDP-1) The IdP role value behind this binding; `None` for manual bindings.
    pub idp_value: Option<String>,
    /// (P5-APIGAP-4, C-1050) The direct row's creation time. Since FIX-234 (D-477) every row is
    /// a direct row, so this is always set (the field stays an `Option` one release).
    pub joined_at: Option<DateTime<Utc>>,
    /// (P5-APIGAP-4, C-1051) The direct row's `status` (`active` | `suspended`).
    pub status: String,
    /// (P5-REFINE-6, C-1086) The person has signed in at least once (`users.last_login_at`).
    pub signed_in: bool,
}

// FIX-234 (D-477, C-1160): direct rows of active members only — an organization role grants no
// workspace right, so the implicit org owner/admin rows are gone. `implicit` stays `false` for
// one release (the web still reads the field; FIX-235 removes that).
const ACCESS_SEL: &str = "SELECT u.id AS user_id, u.email::text AS email, u.display_name,
    a.role AS role,
    false AS implicit,
    COALESCE(a.created_at, m.created_at) AS created_at,
    substring(a.idp_source from '^idp:[^:]*:(.*)$') AS idp_value,
    a.created_at AS joined_at,
    a.status AS status,
    (u.last_login_at IS NOT NULL) AS signed_in
  FROM workspaces w
  JOIN org_members m ON m.org_id = w.org_id AND m.status = 'active'
  JOIN users u ON u.id = m.user_id
  JOIN workspace_access a ON a.workspace_id = w.id AND a.user_id = m.user_id
  WHERE w.id = $1";

/// The direct access bindings of a workspace's active members (no implicit rows).
pub async fn list_access<'e, E: PgExecutor<'e>>(
    exec: E,
    ws: Uuid,
    after: After,
    fetch: i64,
) -> Result<Vec<AccessRow>, DbError> {
    let (t, id) = split(after);
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT * FROM ({ACCESS_SEL}) x
         WHERE ($2::timestamptz IS NULL OR (x.created_at, x.user_id) < ($2, $3))
         ORDER BY x.created_at DESC, x.user_id DESC LIMIT $4"
    )))
    .bind(ws)
    .bind(t)
    .bind(id)
    .bind(fetch)
    .fetch_all(exec)
    .await?)
}

pub async fn get_access<'e, E: PgExecutor<'e>>(
    exec: E,
    ws: Uuid,
    user: Uuid,
) -> Result<Option<AccessRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT * FROM ({ACCESS_SEL}) x WHERE x.user_id = $2"
    )))
    .bind(ws)
    .bind(user)
    .fetch_optional(exec)
    .await?)
}

/// (P6-CHL-1) Sets the workspace channel member limit (`None` = inherit).
pub async fn set_channel_max_members<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    limit: Option<i32>,
) -> Result<Option<WorkspaceRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE workspaces SET channel_max_members = $2, updated_at = now() WHERE id = $1
         RETURNING {COLS}"
    )))
    .bind(id)
    .bind(limit)
    .fetch_optional(exec)
    .await?)
}

/// (RFE-025) Sets the workspace BYO posture (`None` = inherit).
pub async fn set_byo_posture<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    posture: Option<&str>,
) -> Result<Option<WorkspaceRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE workspaces SET byo_posture = $2, updated_at = now() WHERE id = $1 RETURNING {COLS}"
    )))
    .bind(id)
    .bind(posture)
    .fetch_optional(exec)
    .await?)
}
