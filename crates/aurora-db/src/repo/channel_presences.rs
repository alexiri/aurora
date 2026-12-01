//! Agent presences on channel integrations (docs/13 §5.7; schema `channel_presences`).
//!
//! `credentials_ref` values are sealed references; nothing here decrypts them.

use crate::DbError;
use crate::repo::channel_integrations::served_sql;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

/// A presence joined with its integration (connector, tenant label) and its agent's
/// organization (`org_id`: where its audit rows go and what its credentials are sealed under).
#[derive(Clone, sqlx::FromRow)]
pub struct PresenceRow {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub integration_id: Uuid,
    pub mode: String,
    pub platform_user_ref: Option<String>,
    pub handle: Option<String>,
    pub credentials_ref: Option<String>,
    pub credentials_version: i64,
    pub status: String,
    pub status_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub connector_id: String,
    pub tenant_label: String,
    pub org_id: Uuid,
    /// (phase 6, C-1185) The app connection whose token a connection-backed presence uses.
    pub connection_id: Option<Uuid>,
    pub setup: Option<serde_json::Value>,
    /// (13 §5.14) The integration serves the agent's organization. While it does not, the
    /// presence keeps its status but the platform is silent for the agent.
    pub served: bool,
    /// (C-1230) The connector's display name; its id while it has none.
    pub platform_label: String,
    /// (C-1229) The agent's active space bindings on this integration.
    pub bindings_count: i64,
    /// (C-1233) `created` (Aurora had the account made) or `pasted` (it existed and a person
    /// pasted its token).
    pub origin: String,
    /// (D-542) `bot`, or `service_account`: a regular account a person said is one.
    pub account_kind: String,
}

impl std::fmt::Debug for PresenceRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PresenceRow")
            .field("id", &self.id)
            .field("agent_id", &self.agent_id)
            .field("integration_id", &self.integration_id)
            .field("mode", &self.mode)
            .field("status", &self.status)
            .field("credentials_ref", &"[sealed]")
            .finish_non_exhaustive()
    }
}

fn select() -> String {
    format!(
        "SELECT p.id, p.agent_id, p.integration_id, p.mode, p.platform_user_ref, p.handle,
        p.credentials_ref, p.credentials_version, p.status, p.status_reason, p.created_at,
        i.connector_id, i.tenant_label, pa.org_id, p.connection_id, p.setup, {served} AS served,
        COALESCE(NULLIF(btrim(co.display_name), ''), i.connector_id) AS platform_label,
        (SELECT count(*) FROM space_bindings sb WHERE sb.agent_id = p.agent_id
            AND sb.integration_id = p.integration_id AND sb.active) AS bindings_count,
        p.origin, p.account_kind
    FROM channel_presences p JOIN channel_integrations i ON i.id = p.integration_id
    JOIN agents pa ON pa.id = p.agent_id
    LEFT JOIN connectors co ON co.id = i.connector_id",
        served = served_sql("i", "pa.org_id"),
    )
}

pub async fn get<'e, E: PgExecutor<'e>>(exec: E, id: Uuid) -> Result<Option<PresenceRow>, DbError> {
    Ok(
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{} WHERE p.id=$1", select())))
            .bind(id)
            .fetch_optional(exec)
            .await?,
    )
}

/// `FOR UPDATE OF p` variant for read-modify-write.
pub async fn get_for_update(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<PresenceRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE p.id=$1 FOR UPDATE OF p",
        select()
    )))
    .bind(id)
    .fetch_optional(conn)
    .await?)
}

pub async fn list_for_agent<'e, E: PgExecutor<'e>>(
    exec: E,
    agent: Uuid,
) -> Result<Vec<PresenceRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE p.agent_id=$1 ORDER BY p.created_at, p.id",
        select()
    )))
    .bind(agent)
    .fetch_all(exec)
    .await?)
}

pub async fn list_for_integration<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
) -> Result<Vec<PresenceRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE p.integration_id=$1 ORDER BY p.created_at, p.id",
        select()
    )))
    .bind(integration)
    .fetch_all(exec)
    .await?)
}

/// (C-1230) The presences of every agent of a workspace, by agent.
pub async fn list_for_workspace<'e, E: PgExecutor<'e>>(
    exec: E,
    workspace: Uuid,
) -> Result<Vec<PresenceRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE pa.workspace_id=$1 ORDER BY p.agent_id, p.created_at, p.id",
        select()
    )))
    .bind(workspace)
    .fetch_all(exec)
    .await?)
}

/// (C-1231, SEC-183 (3)) The presences on an integration of **one organization's** agents.
pub async fn list_for_integration_in_org<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    org: Uuid,
) -> Result<Vec<PresenceRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE p.integration_id=$1 AND pa.org_id=$2 ORDER BY p.created_at, p.id",
        select()
    )))
    .bind(integration)
    .bind(org)
    .fetch_all(exec)
    .await?)
}

/// An agent's names and its workspace's.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentPlace {
    pub agent_id: Uuid,
    pub agent_name: String,
    pub agent_handle: String,
    pub workspace_id: Uuid,
    pub workspace_name: String,
}

pub async fn agent_places<'e, E: PgExecutor<'e>>(
    exec: E,
    agents: &[Uuid],
) -> Result<Vec<AgentPlace>, DbError> {
    Ok(sqlx::query_as(
        "SELECT a.id AS agent_id, a.name AS agent_name, a.handle AS agent_handle,
                a.workspace_id, w.name AS workspace_name
           FROM agents a JOIN workspaces w ON w.id = a.workspace_id
          WHERE a.id = ANY($1)",
    )
    .bind(agents)
    .fetch_all(exec)
    .await?)
}

pub struct NewPresence<'a> {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub integration_id: Uuid,
    pub mode: &'a str,
    pub status: &'a str,
    pub platform_user_ref: Option<&'a str>,
    pub handle: Option<&'a str>,
}

/// Unique violations: `channel_presences_agent_id_integration_id_key` (already attached),
/// `channel_presences_integration_id_platform_user_ref_key` (bot identity in use).
pub async fn insert<'e, E: PgExecutor<'e>>(exec: E, n: &NewPresence<'_>) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO channel_presences (id, agent_id, integration_id, mode, status,
             platform_user_ref, handle)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(n.id)
    .bind(n.agent_id)
    .bind(n.integration_id)
    .bind(n.mode)
    .bind(n.status)
    .bind(n.platform_user_ref)
    .bind(n.handle)
    .execute(exec)
    .await?;
    Ok(())
}

/// (C-1233) The presence's account is one whose token a person pasted.
pub async fn set_pasted<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    account_kind: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE channel_presences SET origin='pasted', account_kind=$2, updated_at=now()
          WHERE id=$1",
    )
    .bind(id)
    .bind(account_kind)
    .execute(exec)
    .await?;
    Ok(())
}

/// (D-542, SEC-185) Serializes, for the transaction, giving the platform account to an agent and
/// linking it to a person: both take this before they look at the other.
pub async fn lock_account(
    conn: &mut PgConnection,
    integration: Uuid,
    platform_user_ref: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(
             'channel-account:' || connector_id || ':' || $2, 0))
           FROM channel_integrations WHERE id = $1",
    )
    .bind(integration)
    .bind(platform_user_ref)
    .execute(conn)
    .await?;
    Ok(())
}

/// (SEC-185) **The integrations whose account ids mean the same accounts** as one
/// integration's: what every question "whose account is this?" is asked over. Account ids are
/// an integration's own, unless its connector says a whole host shares them (a chat server with
/// one integration per team). Ids of different servers may collide, so nothing wider is asked.
#[derive(Debug, Clone)]
pub struct AccountScope {
    pub integration: Uuid,
    pub connector_id: String,
    /// The part of `tenant_ref` before its first `/` that every integration in the scope
    /// shares; `None`: the scope is the integration alone.
    pub host: Option<String>,
}

/// The integrations (alias `i`) of a scope bound as `$1` connector, `$2` host, `$3` integration.
const IN_SCOPE: &str = "i.connector_id = $1 AND CASE WHEN $2::text IS NULL THEN i.id = $3
     ELSE split_part(i.tenant_ref, '/', 1) = $2 END";

/// (D-542, SEC-185) Whether the account is already an agent identity in the scope: a dedicated
/// presence's (other than `except`) or an integration's shared bot.
pub async fn account_in_use<'e, E: PgExecutor<'e>>(
    exec: E,
    scope: &AccountScope,
    platform_user_ref: &str,
    except: Option<Uuid>,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (
             SELECT 1 FROM channel_presences p
               JOIN channel_integrations i ON i.id = p.integration_id
              WHERE {IN_SCOPE} AND p.mode = 'dedicated' AND p.platform_user_ref = $4
                AND ($5::uuid IS NULL OR p.id <> $5))
          OR EXISTS (
             SELECT 1 FROM channel_integrations i
              WHERE {IN_SCOPE} AND i.shared_bot->>'platform_user_ref' = $4)"
    )))
    .bind(&scope.connector_id)
    .bind(&scope.host)
    .bind(scope.integration)
    .bind(platform_user_ref)
    .bind(except)
    .fetch_one(exec)
    .await?)
}

/// (D-542, SEC-185) Whether the account backs an agent's dedicated presence in the scope: what
/// an integration's shared bot may not be.
pub async fn account_has_presence<'e, E: PgExecutor<'e>>(
    exec: E,
    scope: &AccountScope,
    platform_user_ref: &str,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (
             SELECT 1 FROM channel_presences p
               JOIN channel_integrations i ON i.id = p.integration_id
              WHERE {IN_SCOPE} AND p.mode = 'dedicated' AND p.platform_user_ref = $4)"
    )))
    .bind(&scope.connector_id)
    .bind(&scope.host)
    .bind(scope.integration)
    .bind(platform_user_ref)
    .fetch_one(exec)
    .await?)
}

/// (D-542) Whether the account is a person's: anybody linked it on an integration of the scope.
pub async fn account_is_linked<'e, E: PgExecutor<'e>>(
    exec: E,
    scope: &AccountScope,
    platform_user_ref: &str,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM user_links l
           JOIN channel_integrations i ON i.id = l.integration_id
          WHERE {IN_SCOPE} AND l.platform_user_ref = $4)"
    )))
    .bind(&scope.connector_id)
    .bind(&scope.host)
    .bind(scope.integration)
    .bind(platform_user_ref)
    .fetch_one(exec)
    .await?)
}

/// The shared bot of every integration of the scope.
pub async fn shared_bot_refs<'e, E: PgExecutor<'e>>(
    exec: E,
    scope: &AccountScope,
) -> Result<Vec<String>, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT DISTINCT i.shared_bot->>'platform_user_ref' FROM channel_integrations i
          WHERE {IN_SCOPE} AND i.shared_bot->>'platform_user_ref' IS NOT NULL
          ORDER BY 1"
    )))
    .bind(&scope.connector_id)
    .bind(&scope.host)
    .bind(scope.integration)
    .fetch_all(exec)
    .await?)
}

/// Every integration of the scope with its settings.
pub async fn scope_configs<'e, E: PgExecutor<'e>>(
    exec: E,
    scope: &AccountScope,
) -> Result<Vec<(Uuid, serde_json::Value)>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT i.id, i.config FROM channel_integrations i WHERE {IN_SCOPE} ORDER BY i.id"
    )))
    .bind(&scope.connector_id)
    .bind(&scope.host)
    .bind(scope.integration)
    .fetch_all(exec)
    .await?)
}

/// (C-1185) Point a presence at the app connection that holds its token, with its setup fields.
pub async fn set_connection<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    connection_id: Uuid,
    setup: Option<&serde_json::Value>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE channel_presences SET connection_id=$2, setup=$3, updated_at=now() WHERE id=$1",
    )
    .bind(id)
    .bind(connection_id)
    .bind(setup)
    .execute(exec)
    .await?;
    Ok(())
}

pub async fn set_setup<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    setup: Option<&serde_json::Value>,
) -> Result<(), DbError> {
    sqlx::query("UPDATE channel_presences SET setup=$2, updated_at=now() WHERE id=$1")
        .bind(id)
        .bind(setup)
        .execute(exec)
        .await?;
    Ok(())
}

/// (C-1185, C-1187) A presence that points at a connection, with what a person reads of it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BackingPresence {
    pub presence_id: Uuid,
    pub connection_id: Uuid,
    pub agent_id: Uuid,
    pub agent_name: String,
    /// The agent's workspace: who may be told its name.
    pub workspace_id: Uuid,
    pub integration_label: String,
}

/// The presences backed by any of `connections`, oldest first.
pub async fn backed_by<'e, E: PgExecutor<'e>>(
    exec: E,
    connections: &[Uuid],
) -> Result<Vec<BackingPresence>, DbError> {
    Ok(sqlx::query_as(
        "SELECT p.id AS presence_id, p.connection_id, a.id AS agent_id, a.name AS agent_name,
                a.workspace_id, i.tenant_label AS integration_label
           FROM channel_presences p
           JOIN agents a ON a.id = p.agent_id
           JOIN channel_integrations i ON i.id = p.integration_id
          WHERE p.connection_id = ANY($1)
          ORDER BY p.created_at, p.id",
    )
    .bind(connections)
    .fetch_all(exec)
    .await?)
}

pub async fn delete<'e, E: PgExecutor<'e>>(exec: E, id: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query("DELETE FROM channel_presences WHERE id=$1")
        .bind(id)
        .execute(exec)
        .await?
        .rows_affected()
        > 0)
}

/// (C-1180) The presence was re-attached now.
pub async fn set_attached_now<'e, E: PgExecutor<'e>>(exec: E, id: Uuid) -> Result<(), DbError> {
    sqlx::query("UPDATE channel_presences SET attached_at=now(), updated_at=now() WHERE id=$1")
        .bind(id)
        .execute(exec)
        .await?;
    Ok(())
}

pub async fn set_status<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    status: &str,
    reason: Option<&str>,
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE channel_presences SET status=$2, status_reason=$3, updated_at=now() WHERE id=$1",
    )
    .bind(id)
    .bind(status)
    .bind(reason)
    .execute(exec)
    .await?
    .rows_affected()
        > 0)
}

/// Store a bot identity and (re)sealed credentials and mark the presence `active`
/// (provision result or manual setup). Bumps the credential version.
pub async fn activate<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    platform_user_ref: Option<&str>,
    handle: Option<&str>,
    credentials_ref: &str,
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE channel_presences
            SET platform_user_ref=$2, handle=$3, credentials_ref=$4,
                credentials_version = credentials_version + 1,
                status='active', status_reason=NULL, updated_at=now()
          WHERE id=$1",
    )
    .bind(id)
    .bind(platform_user_ref)
    .bind(handle)
    .bind(credentials_ref)
    .execute(exec)
    .await?
    .rows_affected()
        > 0)
}

/// The agent's `active` shared presence on an integration, if any.
pub async fn active_shared<'e, E: PgExecutor<'e>>(
    exec: E,
    agent: Uuid,
    integration: Uuid,
) -> Result<Option<PresenceRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE p.agent_id=$1 AND p.integration_id=$2 AND p.mode='shared' AND p.status='active'",
        select()
    )))
    .bind(agent)
    .bind(integration)
    .fetch_optional(exec)
    .await?)
}

/// A dedicated presence that must be deprovisioned before its rows disappear.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DeprovisionTarget {
    pub presence_id: Uuid,
    pub integration_id: Uuid,
    pub connector_id: String,
    pub agent_id: Uuid,
    pub handle: Option<String>,
    /// The **agent's** organization: the op's `org_id` (its credential copy's seal context and
    /// the failure audit's scope).
    pub org_id: Uuid,
    /// The integration's own organization (`None`: an instance integration); only the seal
    /// context of its credentials is taken from it.
    pub integration_org_id: Option<Uuid>,
    /// The bot's platform user; `None` while provisioning never produced one.
    pub platform_user_ref: Option<String>,
    pub tenant_ref: String,
    pub tenant_label: String,
    pub config: serde_json::Value,
    /// Sealed platform credentials of the integration (never decrypted here).
    pub integration_credentials_ref: String,
    /// (C-1185) Backed by an app connection: its deprovision carries no credential.
    pub connection_backed: bool,
    /// (C-1233) `created` or `pasted`.
    pub origin: String,
}

const TARGETS: &str = "SELECT p.id AS presence_id, p.integration_id, i.connector_id, p.agent_id,
        p.handle, a.org_id, i.org_id AS integration_org_id, p.platform_user_ref, i.tenant_ref,
        i.tenant_label, i.config,
        i.credentials_ref AS integration_credentials_ref,
        p.connection_id IS NOT NULL AS connection_backed, p.origin
    FROM channel_presences p
    JOIN channel_integrations i ON i.id = p.integration_id
    JOIN agents a ON a.id = p.agent_id
    WHERE p.mode='dedicated'";

pub async fn dedicated_for_agent<'e, E: PgExecutor<'e>>(
    exec: E,
    agent: Uuid,
) -> Result<Vec<DeprovisionTarget>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{TARGETS} AND p.agent_id=$1 ORDER BY p.id"
    )))
    .bind(agent)
    .fetch_all(exec)
    .await?)
}

/// Active dedicated presences of an agent (avatar sync).
pub async fn active_dedicated_for_agent<'e, E: PgExecutor<'e>>(
    exec: E,
    agent: Uuid,
) -> Result<Vec<DeprovisionTarget>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{TARGETS} AND p.agent_id=$1 AND p.status='active' ORDER BY p.id"
    )))
    .bind(agent)
    .fetch_all(exec)
    .await?)
}

pub async fn dedicated_for_workspace<'e, E: PgExecutor<'e>>(
    exec: E,
    workspace: Uuid,
) -> Result<Vec<DeprovisionTarget>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{TARGETS} AND a.workspace_id=$1 ORDER BY p.id"
    )))
    .bind(workspace)
    .fetch_all(exec)
    .await?)
}

/// Every dedicated presence of the integrations of `org`.
pub async fn dedicated_for_org<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
) -> Result<Vec<DeprovisionTarget>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{TARGETS} AND a.org_id=$1 ORDER BY p.id"
    )))
    .bind(org)
    .fetch_all(exec)
    .await?)
}

/// The presence as a deprovision target when it is dedicated (else empty).
pub async fn dedicated_for_presence<'e, E: PgExecutor<'e>>(
    exec: E,
    presence: Uuid,
) -> Result<Vec<DeprovisionTarget>, DbError> {
    Ok(
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{TARGETS} AND p.id=$1")))
            .bind(presence)
            .fetch_all(exec)
            .await?,
    )
}

pub async fn dedicated_for_integration<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
) -> Result<Vec<DeprovisionTarget>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{TARGETS} AND p.integration_id=$1 ORDER BY p.id"
    )))
    .bind(integration)
    .fetch_all(exec)
    .await?)
}

/// Bump the home sync generation of every agent with a presence on `integration`.
pub async fn bump_agents_of_integration(
    conn: &mut PgConnection,
    integration: Uuid,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE agents SET home_sync_generation = home_sync_generation + 1
          WHERE id IN (SELECT agent_id FROM channel_presences WHERE integration_id=$1)",
    )
    .bind(integration)
    .execute(conn)
    .await?;
    Ok(())
}

/// A shared presence went away: its bindings stop serving and DM defaults no longer point at
/// the agent on that integration.
pub async fn forget_agent_routing(
    conn: &mut PgConnection,
    agent: Uuid,
    integration: Uuid,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE space_bindings SET active=false, updated_at=now()
          WHERE agent_id=$1 AND integration_id=$2 AND active",
    )
    .bind(agent)
    .bind(integration)
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM dm_defaults WHERE agent_id=$1 AND integration_id=$2")
        .bind(agent)
        .bind(integration)
        .execute(conn)
        .await?;
    Ok(())
}

/// An active presence with its agent (inbox routing and commands).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PresenceAgent {
    pub presence_id: Uuid,
    pub mode: String,
    pub platform_user_ref: Option<String>,
    pub agent_id: Uuid,
    pub agent_handle: String,
    pub agent_name: String,
    pub workspace_id: Uuid,
    /// (FIX-230, D-473(d)) Every agent choice names its workspace.
    pub workspace_name: String,
    /// The agent's organization, and its name: choices that span organizations name it.
    pub org_id: Uuid,
    pub org_name: String,
    /// The integration serves the agent's organization. One that is not is never offered, and
    /// nothing reaches its agent.
    pub served: bool,
}

/// Every active presence of the integration, **served or not**: inbound routing resolves an
/// unserved agent to say it cannot answer; every choice offered filters on `served`.
pub async fn active_with_agents<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
) -> Result<Vec<PresenceAgent>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT p.id AS presence_id, p.mode, p.platform_user_ref, a.id AS agent_id,
                a.handle AS agent_handle, a.name AS agent_name, a.workspace_id,
                w.name AS workspace_name, o.id AS org_id, o.name AS org_name,
                {served} AS served
           FROM channel_presences p JOIN agents a ON a.id = p.agent_id
           JOIN channel_integrations i ON i.id = p.integration_id
           JOIN workspaces w ON w.id = a.workspace_id
           JOIN organizations o ON o.id = a.org_id
          WHERE p.integration_id=$1
            AND (p.status='active'
                 -- A slowed poll (C-1187) still receives what it polls.
                 OR (p.connection_id IS NOT NULL AND p.status='needs_attention'
                     AND p.status_reason='poll_slowed'))
          ORDER BY p.created_at, p.id",
        served = served_sql("i", "a.org_id"),
    )))
    .bind(integration)
    .fetch_all(exec)
    .await?)
}

/// Users who can own a workspace that has an active shared presence on the integration
/// (org owners/admins and workspace owners), for "who can set this up" replies. Only the
/// workspaces of served organizations, and of `orgs` when given: whoever passes `None` on an
/// instance integration would name people across organizations (SEC-183 (3)).
pub async fn setup_owners<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    orgs: Option<&[Uuid]>,
    limit: i64,
) -> Result<Vec<(Uuid, String)>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT DISTINCT u.id, u.display_name
           FROM channel_presences p
           JOIN channel_integrations i ON i.id = p.integration_id
           JOIN agents a ON a.id = p.agent_id
           JOIN workspaces w ON w.id = a.workspace_id
           JOIN effective_workspace_access ea ON ea.workspace_id = w.id AND ea.role = 'owner'
           JOIN users u ON u.id = ea.user_id
          WHERE p.integration_id=$1 AND p.mode='shared' AND p.status='active'
            AND {served} AND ($3::uuid[] IS NULL OR a.org_id = ANY($3))
          ORDER BY u.display_name, u.id LIMIT $2",
        served = served_sql("i", "a.org_id"),
    )))
    .bind(integration)
    .bind(limit)
    .bind(orgs)
    .fetch_all(exec)
    .await?)
}
