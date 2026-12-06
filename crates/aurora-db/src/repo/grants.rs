//! Agent grants (secret grants; connection grants arrive with M3).

use crate::DbError;
use chrono::{DateTime, Utc};
use sqlx::PgExecutor;
use uuid::Uuid;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SecretGrantRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub agent_id: Uuid,
    pub secret_id: Uuid,
    pub created_at: DateTime<Utc>,
}

/// Idempotent: returns the existing grant when `(agent, secret)` is already granted.
pub async fn upsert_secret_grant<'e, E: PgExecutor<'e>>(
    exec: E,
    workspace_id: Uuid,
    agent_id: Uuid,
    secret_id: Uuid,
    created_by: Option<Uuid>,
) -> Result<SecretGrantRow, DbError> {
    Ok(sqlx::query_as(
        "INSERT INTO grants (id, workspace_id, agent_id, secret_id, created_by) \
         VALUES ($1,$2,$3,$4,$5) \
         ON CONFLICT (agent_id, secret_id) DO UPDATE SET updated_at = now() \
         RETURNING id, workspace_id, agent_id, secret_id, created_at",
    )
    .bind(Uuid::now_v7())
    .bind(workspace_id)
    .bind(agent_id)
    .bind(secret_id)
    .bind(created_by)
    .fetch_one(exec)
    .await?)
}

/// (FIX-020) Insert the `(agent, secret)` grant only when absent; `None` = it already existed
/// (left untouched, `updated_at` included).
pub async fn insert_secret_grant_if_absent<'e, E: PgExecutor<'e>>(
    exec: E,
    workspace_id: Uuid,
    agent_id: Uuid,
    secret_id: Uuid,
    created_by: Option<Uuid>,
) -> Result<Option<SecretGrantRow>, DbError> {
    Ok(sqlx::query_as(
        "INSERT INTO grants (id, workspace_id, agent_id, secret_id, created_by) \
         VALUES ($1,$2,$3,$4,$5) ON CONFLICT (agent_id, secret_id) DO NOTHING \
         RETURNING id, workspace_id, agent_id, secret_id, created_at",
    )
    .bind(Uuid::now_v7())
    .bind(workspace_id)
    .bind(agent_id)
    .bind(secret_id)
    .bind(created_by)
    .fetch_optional(exec)
    .await?)
}

/// The `(agent, secret)` grant, if any.
pub async fn get_secret_grant<'e, E: PgExecutor<'e>>(
    exec: E,
    agent_id: Uuid,
    secret_id: Uuid,
) -> Result<Option<SecretGrantRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, workspace_id, agent_id, secret_id, created_at FROM grants \
         WHERE agent_id = $1 AND secret_id = $2",
    )
    .bind(agent_id)
    .bind(secret_id)
    .fetch_optional(exec)
    .await?)
}

/// A secret grant with its agent's and workspace's names (credential-side list, FIX-020).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SecretGrantViewRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub agent_id: Uuid,
    pub secret_id: Uuid,
    pub created_at: DateTime<Utc>,
    pub agent_name: String,
    pub workspace_name: String,
}

/// Grants on one secret with agent and workspace names, oldest first. Callers filter by
/// workspace visibility.
pub async fn list_for_secret<'e, E: PgExecutor<'e>>(
    exec: E,
    secret_id: Uuid,
) -> Result<Vec<SecretGrantViewRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT g.id, g.workspace_id, g.agent_id, g.secret_id, g.created_at, \
                a.name AS agent_name, w.name AS workspace_name \
         FROM grants g JOIN agents a ON a.id = g.agent_id JOIN workspaces w ON w.id = g.workspace_id \
         WHERE g.secret_id = $1 ORDER BY g.created_at, g.id",
    )
    .bind(secret_id)
    .fetch_all(exec)
    .await?)
}

/// A connection grant with its agent's and workspace's names (FIX-020).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ConnectionGrantViewRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub agent_id: Uuid,
    pub connection_id: Uuid,
    pub mode: String,
    pub allow_tools: Vec<String>,
    pub ask_tools: Vec<String>,
    pub ask_timeout_secs: Option<i32>,
    /// (P6-GL2-4A) Set only for `mode = 'role'`.
    pub role_id: Option<String>,
    pub ask_changes: Option<bool>,
    pub created_at: DateTime<Utc>,
    /// (P6-GL2-4C) When and by which organization's limit the grant was lowered; null otherwise.
    pub lowered_at: Option<DateTime<Utc>>,
    pub lowered_by_org_name: Option<String>,
    pub agent_name: String,
    pub workspace_name: String,
}

/// Grants on one connection with agent and workspace names, oldest first.
pub async fn list_views_for_connection<'e, E: PgExecutor<'e>>(
    exec: E,
    connection_id: Uuid,
) -> Result<Vec<ConnectionGrantViewRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT g.id, g.workspace_id, g.agent_id, g.connection_id, g.mode, g.allow_tools, \
                g.ask_tools, g.ask_timeout_secs, g.role_id, g.ask_changes, g.created_at, \
                g.lowered_at, (SELECT o.name FROM organizations o WHERE o.id = g.lowered_by_org_id) AS lowered_by_org_name, \
                a.name AS agent_name, w.name AS workspace_name \
         FROM grants g JOIN agents a ON a.id = g.agent_id JOIN workspaces w ON w.id = g.workspace_id \
         WHERE g.connection_id = $1 ORDER BY g.created_at, g.id",
    )
    .bind(connection_id)
    .fetch_all(exec)
    .await?)
}

/// (FIX-020) Insert the `(agent, connection)` grant only when absent; `None` = it already
/// existed (left unmodified).
#[allow(clippy::too_many_arguments)]
pub async fn insert_connection_grant_if_absent<'e, E: PgExecutor<'e>>(
    exec: E,
    workspace_id: Uuid,
    agent_id: Uuid,
    connection_id: Uuid,
    mode: &str,
    allow_tools: &[String],
    ask_tools: &[String],
    ask_timeout_secs: Option<i32>,
    role: Option<(&str, bool)>,
    created_by: Option<Uuid>,
) -> Result<Option<ConnectionGrantRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO grants (id, workspace_id, agent_id, connection_id, mode, allow_tools, ask_tools, \
         created_by, ask_timeout_secs, role_id, ask_changes) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT (agent_id, connection_id) DO NOTHING \
         RETURNING {CONN_COLS}"
    )))
    .bind(Uuid::now_v7())
    .bind(workspace_id)
    .bind(agent_id)
    .bind(connection_id)
    .bind(mode)
    .bind(allow_tools)
    .bind(ask_tools)
    .bind(created_by)
    .bind(ask_timeout_secs)
    .bind(role.map(|r| r.0))
    .bind(role.map(|r| r.1))
    .fetch_optional(exec)
    .await?)
}

/// The `(agent, connection)` grant, if any.
pub async fn get_connection_grant<'e, E: PgExecutor<'e>>(
    exec: E,
    agent_id: Uuid,
    connection_id: Uuid,
) -> Result<Option<ConnectionGrantRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {CONN_COLS} FROM grants WHERE agent_id = $1 AND connection_id = $2"
    )))
    .bind(agent_id)
    .bind(connection_id)
    .fetch_optional(exec)
    .await?)
}

/// Secret grants of one agent, oldest first.
pub async fn list_secret_grants<'e, E: PgExecutor<'e>>(
    exec: E,
    agent_id: Uuid,
) -> Result<Vec<SecretGrantRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, workspace_id, agent_id, secret_id, created_at FROM grants \
         WHERE agent_id = $1 AND secret_id IS NOT NULL ORDER BY created_at, id",
    )
    .bind(agent_id)
    .fetch_all(exec)
    .await?)
}

/// Delete the `(agent, secret)` grant; returns its id when it existed.
pub async fn delete_secret_grant<'e, E: PgExecutor<'e>>(
    exec: E,
    agent_id: Uuid,
    secret_id: Uuid,
) -> Result<Option<Uuid>, DbError> {
    Ok(
        sqlx::query_scalar(
            "DELETE FROM grants WHERE agent_id = $1 AND secret_id = $2 RETURNING id",
        )
        .bind(agent_id)
        .bind(secret_id)
        .fetch_optional(exec)
        .await?,
    )
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ConnectionGrantRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub agent_id: Uuid,
    pub connection_id: Uuid,
    pub mode: String,
    pub allow_tools: Vec<String>,
    pub ask_tools: Vec<String>,
    /// (RFE-011a) hold deadline preference of the ask rule, seconds.
    pub ask_timeout_secs: Option<i32>,
    /// (P6-GL2-4A) Set only for `mode = 'role'`.
    pub role_id: Option<String>,
    pub ask_changes: Option<bool>,
    pub created_at: DateTime<Utc>,
    /// (P6-GL2-4C) When and by which organization's limit the grant was lowered; null otherwise.
    pub lowered_at: Option<DateTime<Utc>>,
    pub lowered_by_org_name: Option<String>,
}

const CONN_COLS: &str = "id, workspace_id, agent_id, connection_id, mode, allow_tools, ask_tools, \
     ask_timeout_secs, role_id, ask_changes, created_at, lowered_at, \
     (SELECT o.name FROM organizations o WHERE o.id = grants.lowered_by_org_id) AS lowered_by_org_name";

/// (P6-GL2-4C, C-1261) Mark the grant as lowered by the organization's limit, now. A person's
/// save (`upsert_connection_grant`) clears the marker.
pub async fn mark_lowered_by_limit<'e, E: PgExecutor<'e>>(
    exec: E,
    agent_id: Uuid,
    connection_id: Uuid,
    org_id: Uuid,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE grants SET lowered_by_org_id = $3, lowered_at = now() \
         WHERE agent_id = $1 AND connection_id = $2",
    )
    .bind(agent_id)
    .bind(connection_id)
    .bind(org_id)
    .execute(exec)
    .await?;
    Ok(())
}

/// Create or replace the `(agent, connection)` grant (mode and tool lists are overwritten).
#[allow(clippy::too_many_arguments)]
pub async fn upsert_connection_grant<'e, E: PgExecutor<'e>>(
    exec: E,
    workspace_id: Uuid,
    agent_id: Uuid,
    connection_id: Uuid,
    mode: &str,
    allow_tools: &[String],
    ask_tools: &[String],
    ask_timeout_secs: Option<i32>,
    role: Option<(&str, bool)>,
    created_by: Option<Uuid>,
) -> Result<ConnectionGrantRow, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO grants (id, workspace_id, agent_id, connection_id, mode, allow_tools, ask_tools, \
         created_by, ask_timeout_secs, role_id, ask_changes) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) \
         ON CONFLICT (agent_id, connection_id) DO UPDATE SET mode = EXCLUDED.mode, \
         allow_tools = EXCLUDED.allow_tools, ask_tools = EXCLUDED.ask_tools, \
         ask_timeout_secs = EXCLUDED.ask_timeout_secs, role_id = EXCLUDED.role_id, \
         ask_changes = EXCLUDED.ask_changes, lowered_by_org_id = NULL, lowered_at = NULL, \
         updated_at = now() \
         RETURNING {CONN_COLS}"
    )))
    .bind(Uuid::now_v7())
    .bind(workspace_id)
    .bind(agent_id)
    .bind(connection_id)
    .bind(mode)
    .bind(allow_tools)
    .bind(ask_tools)
    .bind(created_by)
    .bind(ask_timeout_secs)
    .bind(role.map(|r| r.0))
    .bind(role.map(|r| r.1))
    .fetch_one(exec)
    .await?)
}

/// Connection grants of one agent, oldest first.
pub async fn list_connection_grants<'e, E: PgExecutor<'e>>(
    exec: E,
    agent_id: Uuid,
) -> Result<Vec<ConnectionGrantRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {CONN_COLS} FROM grants WHERE agent_id = $1 AND connection_id IS NOT NULL \
         ORDER BY created_at, id"
    )))
    .bind(agent_id)
    .fetch_all(exec)
    .await?)
}

/// Grants on one connection, oldest first.
pub async fn list_for_connection<'e, E: PgExecutor<'e>>(
    exec: E,
    connection_id: Uuid,
) -> Result<Vec<ConnectionGrantRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {CONN_COLS} FROM grants WHERE connection_id = $1 ORDER BY created_at, id"
    )))
    .bind(connection_id)
    .fetch_all(exec)
    .await?)
}

/// (P4-GRANTS) `(connection id, app id)` of the given connections.
pub async fn connection_apps<'e, E: PgExecutor<'e>>(
    exec: E,
    ids: &[Uuid],
) -> Result<Vec<(Uuid, String)>, DbError> {
    Ok(
        sqlx::query_as("SELECT id, app_id FROM app_connections WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(exec)
            .await?,
    )
}

/// A `full` connection grant of a connection of one of the asked apps (P4-GRANTS, D-123).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FullGrantRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub agent_id: Uuid,
    pub connection_id: Uuid,
    pub org_id: Uuid,
    pub app_id: String,
    pub label: String,
}

/// Every `full` connection grant, in any organization, on a connection of one of `app_ids`
/// (the grants an activation that introduces `custom_only` converts), by `id`.
pub async fn full_for_apps(
    conn: &mut sqlx::PgConnection,
    app_ids: &[String],
) -> Result<Vec<FullGrantRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT g.id, g.workspace_id, g.agent_id, g.connection_id, c.org_id, c.app_id, c.label \
         FROM grants g JOIN app_connections c ON c.id = g.connection_id \
         WHERE g.mode = 'full' AND c.app_id = ANY($1) ORDER BY g.id",
    )
    .bind(app_ids)
    .fetch_all(conn)
    .await?)
}

/// A connection grant of any mode on a connection of one of the asked apps, with what the
/// conversion needs to recompile it (P6-GL2-4A, C-1266).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AppGrantRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub agent_id: Uuid,
    pub connection_id: Uuid,
    pub org_id: Uuid,
    pub app_id: String,
    pub label: String,
    pub mode: String,
    pub allow_tools: Vec<String>,
    pub ask_tools: Vec<String>,
    pub ask_timeout_secs: Option<i32>,
    pub role_id: Option<String>,
    pub ask_changes: Option<bool>,
}

/// Every connection grant, in any organization, on a connection of one of `app_ids`, by `id`.
pub async fn for_apps(
    conn: &mut sqlx::PgConnection,
    app_ids: &[String],
) -> Result<Vec<AppGrantRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT g.id, g.workspace_id, g.agent_id, g.connection_id, c.org_id, c.app_id, c.label, \
                g.mode, g.allow_tools, g.ask_tools, g.ask_timeout_secs, g.role_id, g.ask_changes \
         FROM grants g JOIN app_connections c ON c.id = g.connection_id \
         WHERE c.app_id = ANY($1) AND g.mode IS NOT NULL ORDER BY g.id",
    )
    .bind(app_ids)
    .fetch_all(conn)
    .await?)
}

/// Rewrite a connection grant's mode and lists in an activation (the ask timeout is kept).
pub async fn rewrite_connection_grant(
    conn: &mut sqlx::PgConnection,
    id: Uuid,
    mode: &str,
    role: Option<(&str, bool)>,
    allow_tools: &[String],
    ask_tools: &[String],
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE grants SET mode = $2, role_id = $3, ask_changes = $4, allow_tools = $5, \
         ask_tools = $6, \
         ask_timeout_secs = CASE WHEN cardinality($6) > 0 THEN ask_timeout_secs END, \
         updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(mode)
    .bind(role.map(|r| r.0))
    .bind(role.map(|r| r.1))
    .bind(allow_tools)
    .bind(ask_tools)
    .execute(conn)
    .await?
    .rows_affected()
        == 1)
}

/// Rewrite a `full` grant to a custom grant with exactly `allow_tools` (nothing to ask, no ask
/// timeout); false when the grant is no longer `full`.
pub async fn convert_full_to_custom(
    conn: &mut sqlx::PgConnection,
    id: Uuid,
    allow_tools: &[String],
    ask_tools: &[String],
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE grants SET mode = 'custom', allow_tools = $2, ask_tools = $3, \
         ask_timeout_secs = NULL, role_id = NULL, ask_changes = NULL, updated_at = now() \
         WHERE id = $1 AND mode = 'full'",
    )
    .bind(id)
    .bind(allow_tools)
    .bind(ask_tools)
    .execute(conn)
    .await?
    .rows_affected()
        == 1)
}

/// A grant of an agent that an app update converted from full to custom access and nobody has
/// changed since (P4-GRANTS, D-123; read from the `grant.converted_by_app` audit rows).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct GrantConversionRow {
    pub connection_id: Uuid,
    pub app_id: String,
    pub converted_at: DateTime<Utc>,
}

/// The conversions still standing on the agent's grants, latest per connection.
pub async fn standing_conversions<'e, E: PgExecutor<'e>>(
    exec: E,
    agent_id: Uuid,
) -> Result<Vec<GrantConversionRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT DISTINCT ON (g.connection_id) g.connection_id, c.app_id, a.created_at AS converted_at \
         FROM audit_log a \
         JOIN grants g ON g.agent_id = $1 AND g.connection_id::text = a.metadata->>'connection_id' \
         JOIN app_connections c ON c.id = g.connection_id \
         WHERE a.action = 'grant.converted_by_app' AND a.target_kind = 'agent' \
           AND a.target_id = $1::text AND a.created_at >= g.updated_at \
         ORDER BY g.connection_id, a.created_at DESC",
    )
    .bind(agent_id)
    .fetch_all(exec)
    .await?)
}

/// Delete the `(agent, connection)` grant; returns its id when it existed.
pub async fn delete_connection_grant<'e, E: PgExecutor<'e>>(
    exec: E,
    agent_id: Uuid,
    connection_id: Uuid,
) -> Result<Option<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "DELETE FROM grants WHERE agent_id = $1 AND connection_id = $2 RETURNING id",
    )
    .bind(agent_id)
    .bind(connection_id)
    .fetch_optional(exec)
    .await?)
}

/// One agent's grant on an account (a connection or a secret) with the agent's and workspace's
/// names (P5-UX-4, C-917): the accounts lists read every grant of a scope in one query.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AccountGrantRow {
    pub connection_id: Option<Uuid>,
    pub secret_id: Option<Uuid>,
    pub agent_id: Uuid,
    pub agent_name: String,
    pub agent_handle: String,
    pub workspace_id: Uuid,
    pub workspace_name: String,
    pub mode: Option<String>,
    pub allow_tools: Vec<String>,
    pub ask_tools: Vec<String>,
    pub role_id: Option<String>,
    pub ask_changes: Option<bool>,
}

/// Every grant of the agents of one workspace (`workspace = Some`) or of the whole organization
/// (`None`), oldest first.
pub async fn list_account_grants<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    workspace: Option<Uuid>,
) -> Result<Vec<AccountGrantRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT g.connection_id, g.secret_id, g.agent_id, a.name AS agent_name, \
                a.handle AS agent_handle, g.workspace_id, w.name AS workspace_name, \
                g.mode, g.allow_tools, g.ask_tools, g.role_id, g.ask_changes \
         FROM grants g JOIN agents a ON a.id = g.agent_id JOIN workspaces w ON w.id = g.workspace_id \
         WHERE a.org_id = $1 AND ($2::uuid IS NULL OR g.workspace_id = $2) \
         ORDER BY g.created_at, g.id",
    )
    .bind(org)
    .bind(workspace)
    .fetch_all(exec)
    .await?)
}
