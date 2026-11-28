//! (P5-REFINE-8, D-417, C-1080, C-1082) The attention feeds' sources. The workspace feed's account source: the accounts of a
//! workspace's accounts list (its own and the organization's, `GET /v1/workspaces/{ws}/accounts`) whose
//! health may be `failing` or `sign_in_expired`, in one bounded query. The API decides the state with
//! the same function the accounts list uses (`accounts::health::state_of`); this query only narrows the
//! rows to the candidates, so the feed and the counts read exactly the same set.

use crate::DbError;
use chrono::{DateTime, Utc};
use sqlx::PgExecutor;
use uuid::Uuid;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AccountHealthRow {
    /// An app connection (`true`) or a secret (a website token or an AI key).
    pub is_connection: bool,
    pub id: Uuid,
    /// The connection's label or the secret's name.
    pub name: String,
    pub app_id: Option<String>,
    /// `secrets.kind` for a secret.
    pub secret_kind: Option<String>,
    /// The organization's account (`workspace_id IS NULL`).
    pub org_account: bool,
    /// The connection's status; `None` for a secret (its health has no status, C-1033).
    pub status: Option<String>,
    pub last_ok_at: Option<DateTime<Utc>>,
    pub last_error_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    /// When it started needing attention: the failure, or the status change.
    pub since: DateTime<Utc>,
}

/// A library with proposed updates to an organization's own skills.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct LibraryUpdatesRow {
    pub library_id: Uuid,
    pub label: String,
    /// How many of the organization's skills have an update waiting.
    pub updates: i64,
    /// The oldest waiting proposal.
    pub since: DateTime<Utc>,
}

/// One row per library with pending updates to **organization-tier** skills of `org`: the updates
/// its owners and admins decide (a workspace's or an agent's skills are decided there). The
/// organization is the skill's, so a library shared by the whole instance counts only this
/// organization's skills. A paused library is left out: nothing of it can be approved.
pub async fn org_library_updates<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    limit: i64,
) -> Result<Vec<LibraryUpdatesRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT l.id AS library_id, l.label, count(*) AS updates, min(u.created_at) AS since \
         FROM skill_library_updates u \
         JOIN skills s ON s.id = u.skill_id \
         JOIN skill_libraries l ON l.id = s.library_id \
         WHERE s.org_id = $1 AND s.workspace_id IS NULL AND s.agent_id IS NULL \
           AND u.status = 'pending' AND l.status <> 'paused' \
         GROUP BY l.id, l.label ORDER BY since, l.id LIMIT $2",
    )
    .bind(org)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// An agent's access request with the agent's name and a website's host, for the workspace feed. The
/// agent's own words (`reason`) are not read: the feed never shows them.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AccessRow {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub agent_name: String,
    /// `app` | `website`.
    pub kind: String,
    pub app_id: Option<String>,
    pub host: Option<String>,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

/// `done = false`: the workspace's open access requests, oldest first. `done = true`: those given or
/// dismissed in the last `days`, newest first.
pub async fn access_requests<'e, E: PgExecutor<'e>>(
    exec: E,
    workspace: Uuid,
    done: bool,
    days: i32,
    limit: i64,
) -> Result<Vec<AccessRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT r.id, r.agent_id, ag.name AS agent_name, r.kind, r.app_id, s.host_pattern AS host, \
                r.status, r.created_at, r.resolved_at \
         FROM agent_access_requests r JOIN agents ag ON ag.id = r.agent_id \
         LEFT JOIN secrets s ON s.id = r.secret_id \
         WHERE r.workspace_id = $1 AND CASE WHEN $2 \
             THEN r.status IN ('given', 'dismissed') AND r.resolved_at >= now() - make_interval(days => $3) \
             ELSE r.status = 'open' END \
         ORDER BY CASE WHEN $2 THEN r.resolved_at END DESC, r.created_at, r.id LIMIT $4",
    )
    .bind(workspace)
    .bind(done)
    .bind(days)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// A hosted agent of a workspace that is not paused: the candidates for "can't answer".
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct HostedAgentRow {
    pub id: Uuid,
    pub name: String,
    pub harness: Option<String>,
    pub created_at: DateTime<Utc>,
    /// When the agent last lost an AI key (the newest `grant.delete` of a secret grant on it), else when it was created:
    /// "Since" of the "can't answer" item is when the agent stopped being able to answer, not when it was made.
    pub since: DateTime<Utc>,
}

/// The workspace's hosted agents that are not paused (the agent, its workspace and its organization
/// are not frozen), oldest first. The API decides who cannot answer with the dispatcher's own readiness.
pub async fn hosted_agents_running<'e, E: PgExecutor<'e>>(
    exec: E,
    workspace: Uuid,
    limit: i64,
) -> Result<Vec<HostedAgentRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT a.id, a.name, a.harness, a.created_at, \
                GREATEST(a.created_at, COALESCE((SELECT max(l.created_at) FROM audit_log l \
                   WHERE l.workspace_id = a.workspace_id AND l.action = 'grant.delete' AND l.outcome = 'success' \
                     AND l.target_kind = 'agent' AND l.target_id = a.id::text AND l.metadata ? 'secret_id'), \
                   a.created_at)) AS since \
         FROM agents a \
         JOIN workspaces w ON w.id = a.workspace_id JOIN organizations o ON o.id = a.org_id \
         WHERE a.workspace_id = $1 AND a.kind = 'hosted' \
           AND a.frozen_at IS NULL AND w.frozen_at IS NULL AND o.frozen_at IS NULL \
         ORDER BY a.created_at, a.id LIMIT $2",
    )
    .bind(workspace)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// `(id, name)` of agents.
pub async fn agent_names<'e, E: PgExecutor<'e>>(
    exec: E,
    ids: &[Uuid],
) -> Result<Vec<(Uuid, String)>, DbError> {
    Ok(
        sqlx::query_as("SELECT id, name FROM agents WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(exec)
            .await?,
    )
}

/// The candidates: a connection that must sign in again, or any account whose newest recorded call
/// failed. Orphaned connections and inactive secrets are not in the accounts list, so not here either.
pub async fn accounts_needing_attention<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    workspace: Uuid,
    limit: i64,
) -> Result<Vec<AccountHealthRow>, DbError> {
    candidates(exec, org, Some(workspace), limit).await
}

/// The same candidates among the organization's own accounts only (no workspace's).
pub async fn org_accounts_needing_attention<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    limit: i64,
) -> Result<Vec<AccountHealthRow>, DbError> {
    candidates(exec, org, None, limit).await
}

/// How long before a token expires its account needs attention (C-1187).
pub const TOKEN_WARNING_DAYS: i32 = 14;

/// (C-1187) A token that backs a chat presence and needs a person: it is not renewed
/// automatically and expires soon, or it has to be replaced now (`replace_since`).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ExpiringTokenRow {
    pub id: Uuid,
    pub name: String,
    /// The date the platform gave, if any.
    pub expires_at: Option<DateTime<Utc>>,
    /// Since when a rotation that could not be stored has left the stored token to be replaced,
    /// whatever its date.
    pub replace_since: Option<DateTime<Utc>>,
    /// How many agents use it, and one of them.
    pub agents: i64,
    pub agent: String,
    /// The tracker it is used on.
    pub host: String,
}

/// The tokens needing a person among the workspace's own accounts (`workspace`), or the
/// organization's (`None`): those to replace now first, then the expiring ones, soonest first.
pub async fn expiring_tokens<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    workspace: Option<Uuid>,
    limit: i64,
) -> Result<Vec<ExpiringTokenRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT c.id, c.label AS name, c.token_expires_at AS expires_at, \
                c.token_unsaved_at AS replace_since, \
                count(DISTINCT p.agent_id) AS agents, min(a.name) AS agent, \
                min(i.tenant_label) AS host \
           FROM app_connections c \
           JOIN channel_presences p ON p.connection_id = c.id \
           JOIN agents a ON a.id = p.agent_id \
           JOIN channel_integrations i ON i.id = p.integration_id \
          WHERE c.org_id = $1 AND c.workspace_id IS NOT DISTINCT FROM $2 AND c.status = 'active' \
            AND (c.token_unsaved_at IS NOT NULL \
                 OR (c.token_renewal IS DISTINCT FROM 'automatic' AND c.token_expires_at > now() \
                     AND c.token_expires_at <= now() + make_interval(days => $3))) \
          GROUP BY c.id \
          ORDER BY (c.token_unsaved_at IS NULL), c.token_expires_at, c.id LIMIT $4",
    )
    .bind(org)
    .bind(workspace)
    .bind(TOKEN_WARNING_DAYS)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// A warning this call claimed (the e-mail goes once per expiry date).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ClaimedExpiry {
    pub id: Uuid,
    pub org_id: Uuid,
    pub workspace_id: Option<Uuid>,
}

/// Claims every due expiry warning not yet sent for its current expiry date: one `UPDATE`, so
/// two replicas never both get a row.
pub async fn claim_expiry_notices<'e, E: PgExecutor<'e>>(
    exec: E,
) -> Result<Vec<ClaimedExpiry>, DbError> {
    Ok(sqlx::query_as(
        "UPDATE app_connections c SET token_expiry_notified_for = c.token_expires_at \
          WHERE c.status = 'active' AND c.token_renewal IS DISTINCT FROM 'automatic' \
            AND c.token_unsaved_at IS NULL \
            AND c.token_expires_at > now() \
            AND c.token_expires_at <= now() + make_interval(days => $1) \
            AND c.token_expiry_notified_for IS DISTINCT FROM c.token_expires_at \
            AND EXISTS (SELECT 1 FROM channel_presences p WHERE p.connection_id = c.id) \
         RETURNING c.id, c.org_id, c.workspace_id",
    )
    .bind(TOKEN_WARNING_DAYS)
    .fetch_all(exec)
    .await?)
}

/// Claims the "replace this token now" notices not yet sent (of `only`, when given): one
/// `UPDATE`, one claim until a new token is stored, however often the connector reports it.
pub async fn claim_replace_notices<'e, E: PgExecutor<'e>>(
    exec: E,
    only: Option<Uuid>,
) -> Result<Vec<ClaimedExpiry>, DbError> {
    Ok(sqlx::query_as(
        "UPDATE app_connections c SET token_unsaved_notified_at = now() \
          WHERE c.status = 'active' AND c.token_unsaved_at IS NOT NULL \
            AND c.token_unsaved_notified_at IS NULL \
            AND ($1::uuid IS NULL OR c.id = $1) \
            AND EXISTS (SELECT 1 FROM channel_presences p WHERE p.connection_id = c.id) \
         RETURNING c.id, c.org_id, c.workspace_id",
    )
    .bind(only)
    .fetch_all(exec)
    .await?)
}

/// `workspace = None` matches no workspace row (`= NULL` is never true).
async fn candidates<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    workspace: Option<Uuid>,
    limit: i64,
) -> Result<Vec<AccountHealthRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT * FROM ( \
           SELECT true AS is_connection, c.id, c.label AS name, c.app_id, NULL::text AS secret_kind, \
                  c.workspace_id IS NULL AS org_account, c.status, c.last_ok_at, c.last_error_at, \
                  c.last_error, \
                  CASE WHEN c.status = 'reauth_required' THEN c.updated_at \
                       ELSE COALESCE(c.last_error_at, c.updated_at) END AS since \
           FROM app_connections c \
           WHERE c.org_id = $1 AND (c.workspace_id IS NULL OR c.workspace_id = $2) \
             AND c.status <> 'orphaned' \
             AND (c.status = 'reauth_required' OR (c.status <> 'disabled' AND c.last_error_at IS NOT NULL \
                  AND (c.last_ok_at IS NULL OR c.last_error_at >= c.last_ok_at))) \
           UNION ALL \
           SELECT false, s.id, s.name, NULL, s.kind, s.workspace_id IS NULL, NULL, s.last_ok_at, \
                  s.last_error_at, s.last_error, COALESCE(s.last_error_at, s.updated_at) \
           FROM secrets s \
           WHERE s.org_id = $1 AND (s.workspace_id IS NULL OR s.workspace_id = $2) \
             AND s.status = 'active' AND s.last_error_at IS NOT NULL \
             AND (s.last_ok_at IS NULL OR s.last_error_at >= s.last_ok_at) \
         ) x ORDER BY x.since, x.id LIMIT $3",
    )
    .bind(org)
    .bind(workspace)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}
