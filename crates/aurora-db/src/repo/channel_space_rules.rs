//! Channel allow and deny entries and the member limits below the instance's (docs/13 §5.15;
//! schema `channel_space_rules`, `workspaces.channel_max_members`, `agents.channel_max_members`,
//! `organizations.settings.channels.max_members`).

use super::{After, split};
use crate::DbError;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

/// One level scope: whose list an entry is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Instance,
    Org(Uuid),
    Workspace {
        org: Uuid,
        workspace: Uuid,
    },
    Agent {
        org: Uuid,
        workspace: Uuid,
        agent: Uuid,
    },
}

impl Scope {
    #[must_use]
    pub const fn level(self) -> &'static str {
        match self {
            Self::Instance => "instance",
            Self::Org(_) => "org",
            Self::Workspace { .. } => "workspace",
            Self::Agent { .. } => "agent",
        }
    }

    #[must_use]
    pub const fn org_id(self) -> Option<Uuid> {
        match self {
            Self::Instance => None,
            Self::Org(org) | Self::Workspace { org, .. } | Self::Agent { org, .. } => Some(org),
        }
    }

    #[must_use]
    pub const fn workspace_id(self) -> Option<Uuid> {
        match self {
            Self::Instance | Self::Org(_) => None,
            Self::Workspace { workspace, .. } | Self::Agent { workspace, .. } => Some(workspace),
        }
    }

    #[must_use]
    pub const fn agent_id(self) -> Option<Uuid> {
        match self {
            Self::Instance | Self::Org(_) | Self::Workspace { .. } => None,
            Self::Agent { agent, .. } => Some(agent),
        }
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RuleRow {
    pub id: Uuid,
    pub level: String,
    pub integration_id: Uuid,
    /// The integration's tenant label.
    pub integration_label: String,
    /// The organization that owns the integration; `None` for an instance integration.
    pub integration_org_id: Option<Uuid>,
    pub integration_status: String,
    pub space_ref: String,
    pub space_label: String,
    /// `channel` | `private`, as it was when the entry was made.
    pub space_kind: String,
    pub effect: String,
    pub created_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

const SELECT: &str = "SELECT r.id, r.level, r.integration_id, i.tenant_label AS integration_label,
        i.org_id AS integration_org_id, i.status AS integration_status, r.space_ref,
        r.space_label, r.space_kind, r.effect,
        u.display_name AS created_by_name, r.created_at
    FROM channel_space_rules r
    JOIN channel_integrations i ON i.id = r.integration_id
    LEFT JOIN users u ON u.id = r.created_by";

/// The rows of one scope: `$1` level, `$2` organization, `$3` workspace, `$4` agent.
const IN_SCOPE: &str = "r.level = $1 AND r.org_id IS NOT DISTINCT FROM $2 \
    AND r.workspace_id IS NOT DISTINCT FROM $3 AND r.agent_id IS NOT DISTINCT FROM $4";

/// A keyset page of one scope's entries, newest first.
pub async fn page<'e, E: PgExecutor<'e>>(
    exec: E,
    scope: Scope,
    integration: Option<Uuid>,
    after: After,
    limit: i64,
) -> Result<Vec<RuleRow>, DbError> {
    let (t, id) = split(after);
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} WHERE {IN_SCOPE} AND ($5::uuid IS NULL OR r.integration_id = $5)
           AND ($6::timestamptz IS NULL OR (r.created_at, r.id) < ($6, $7))
         ORDER BY r.created_at DESC, r.id DESC LIMIT $8"
    )))
    .bind(scope.level())
    .bind(scope.org_id())
    .bind(scope.workspace_id())
    .bind(scope.agent_id())
    .bind(integration)
    .bind(t)
    .bind(id)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// One entry of the scope; another scope's entry is as a missing one.
pub async fn get_in_scope<'e, E: PgExecutor<'e>>(
    exec: E,
    scope: Scope,
    id: Uuid,
) -> Result<Option<RuleRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} WHERE {IN_SCOPE} AND r.id = $5"
    )))
    .bind(scope.level())
    .bind(scope.org_id())
    .bind(scope.workspace_id())
    .bind(scope.agent_id())
    .bind(id)
    .fetch_optional(exec)
    .await?)
}

/// The scope's entry for one space of an integration (at most one).
pub async fn find<'e, E: PgExecutor<'e>>(
    exec: E,
    scope: Scope,
    integration: Uuid,
    space_ref: &str,
) -> Result<Option<Uuid>, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT r.id FROM channel_space_rules r
          WHERE {IN_SCOPE} AND r.integration_id = $5 AND r.space_ref = $6"
    )))
    .bind(scope.level())
    .bind(scope.org_id())
    .bind(scope.workspace_id())
    .bind(scope.agent_id())
    .bind(integration)
    .bind(space_ref)
    .fetch_optional(exec)
    .await?)
}

/// Serializes writers of one (scope, integration) list until the transaction ends, so that the
/// cap on its length holds.
pub async fn lock_list(
    conn: &mut PgConnection,
    scope: Scope,
    integration: Uuid,
) -> Result<(), DbError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("channel_space_rules:{scope:?}:{integration}"))
        .execute(conn)
        .await?;
    Ok(())
}

/// How many entries the scope has for the integration.
pub async fn count<'e, E: PgExecutor<'e>>(
    exec: E,
    scope: Scope,
    integration: Uuid,
) -> Result<i64, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM channel_space_rules r WHERE {IN_SCOPE} AND r.integration_id = $5"
    )))
    .bind(scope.level())
    .bind(scope.org_id())
    .bind(scope.workspace_id())
    .bind(scope.agent_id())
    .bind(integration)
    .fetch_one(exec)
    .await?)
}

pub struct NewRule<'a> {
    pub id: Uuid,
    pub scope: Scope,
    pub integration_id: Uuid,
    pub space_ref: &'a str,
    pub space_label: &'a str,
    /// `channel` | `private`.
    pub space_kind: &'a str,
    /// `allow` | `deny`.
    pub effect: &'a str,
    pub created_by: Uuid,
}

pub async fn insert<'e, E: PgExecutor<'e>>(exec: E, n: &NewRule<'_>) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO channel_space_rules
             (id, level, org_id, workspace_id, agent_id, integration_id, space_ref, space_label,
              space_kind, effect, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(n.id)
    .bind(n.scope.level())
    .bind(n.scope.org_id())
    .bind(n.scope.workspace_id())
    .bind(n.scope.agent_id())
    .bind(n.integration_id)
    .bind(n.space_ref)
    .bind(n.space_label)
    .bind(n.space_kind)
    .bind(n.effect)
    .bind(n.created_by)
    .execute(exec)
    .await?;
    Ok(())
}

/// What the platform now says one space is: entries stored with another kind take the kind and
/// the label (the stored kind decides who may read the label). `kind` is `channel` for a public
/// channel and `private` for anything else; an empty label keeps the stored one. One indexed
/// update that matches nothing while the kind is unchanged.
pub async fn refresh_space<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    space_ref: &str,
    kind: &str,
    label: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE channel_space_rules
            SET space_kind = $3, space_label = COALESCE(NULLIF($4, ''), space_label)
          WHERE integration_id = $1 AND space_ref = $2 AND space_kind IS DISTINCT FROM $3",
    )
    .bind(integration)
    .bind(space_ref)
    .bind(kind)
    .bind(label)
    .execute(exec)
    .await?;
    Ok(())
}

/// `false`: it was already gone.
pub async fn delete<'e, E: PgExecutor<'e>>(exec: E, id: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query("DELETE FROM channel_space_rules WHERE id = $1")
        .bind(id)
        .execute(exec)
        .await?
        .rows_affected()
        > 0)
}

/// The entries of the instance, and of the given organization, workspace and agent: `$2`, `$3`,
/// `$4` (a null one matches nothing).
const APPLYING: &str = "(r.level = 'instance' OR (r.level = 'org' AND r.org_id = $2) \
    OR (r.level = 'workspace' AND r.workspace_id = $3) \
    OR (r.level = 'agent' AND r.agent_id = $4))";

/// Every entry of the applying levels for one integration: instance first, then organization,
/// workspace and agent, each newest first. At most the four lists' caps.
pub async fn applying<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    org: Option<Uuid>,
    workspace: Option<Uuid>,
    agent: Option<Uuid>,
) -> Result<Vec<RuleRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} WHERE r.integration_id = $1 AND {APPLYING}
         ORDER BY CASE r.level WHEN 'instance' THEN 0 WHEN 'org' THEN 1
                               WHEN 'workspace' THEN 2 ELSE 3 END,
                  r.created_at DESC, r.id DESC"
    )))
    .bind(integration)
    .bind(org)
    .bind(workspace)
    .bind(agent)
    .fetch_all(exec)
    .await?)
}

/// What one level's list for an integration says about one space.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct LevelEntries {
    /// `instance` | `org` | `workspace` | `agent`.
    pub level: String,
    /// The list has at least one allow entry for the integration.
    pub has_allow: bool,
    /// An allow entry names this space.
    pub allows: bool,
    /// A deny entry names this space.
    pub denies: bool,
}

/// The one read of the entries behind `space_open`: a row per applying level that has any entry
/// for the integration.
pub async fn entries_for<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    org: Option<Uuid>,
    workspace: Option<Uuid>,
    agent: Option<Uuid>,
    space_ref: &str,
) -> Result<Vec<LevelEntries>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT r.level, bool_or(r.effect = 'allow') AS has_allow,
                bool_or(r.effect = 'allow' AND r.space_ref = $5) AS allows,
                bool_or(r.effect = 'deny' AND r.space_ref = $5) AS denies
           FROM channel_space_rules r
          WHERE r.integration_id = $1 AND {APPLYING}
          GROUP BY r.level"
    )))
    .bind(integration)
    .bind(org)
    .bind(workspace)
    .bind(agent)
    .bind(space_ref)
    .fetch_all(exec)
    .await?)
}

/// The organization's own member limit (`settings.channels.max_members`); `None` = inherit. A
/// stored value that is not a number is an error, never "no limit".
pub async fn org_limit<'e, E: PgExecutor<'e>>(exec: E, org: Uuid) -> Result<Option<i64>, DbError> {
    Ok(sqlx::query_scalar::<_, Option<i64>>(
        "SELECT (settings #>> '{channels,max_members}')::bigint FROM organizations WHERE id = $1",
    )
    .bind(org)
    .fetch_optional(exec)
    .await?
    .flatten())
}

/// The agent's own member limit; `None` = inherit.
pub async fn agent_limit<'e, E: PgExecutor<'e>>(
    exec: E,
    agent: Uuid,
) -> Result<Option<i64>, DbError> {
    Ok(sqlx::query_scalar::<_, Option<i64>>(
        "SELECT channel_max_members::bigint FROM agents WHERE id = $1",
    )
    .bind(agent)
    .fetch_optional(exec)
    .await?
    .flatten())
}

/// The workspace's own member limit; `None` = inherit.
pub async fn workspace_limit<'e, E: PgExecutor<'e>>(
    exec: E,
    workspace: Uuid,
) -> Result<Option<i64>, DbError> {
    Ok(sqlx::query_scalar::<_, Option<i64>>(
        "SELECT channel_max_members::bigint FROM workspaces WHERE id = $1",
    )
    .bind(workspace)
    .fetch_optional(exec)
    .await?
    .flatten())
}
