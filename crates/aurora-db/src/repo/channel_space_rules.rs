//! Channel allow and deny entries and the member limits below the instance's (docs/13 §5.15;
//! schema `channel_space_rules`, `workspaces.channel_max_members`,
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
    Workspace { org: Uuid, workspace: Uuid },
}

impl Scope {
    #[must_use]
    pub const fn level(self) -> &'static str {
        match self {
            Self::Instance => "instance",
            Self::Org(_) => "org",
            Self::Workspace { .. } => "workspace",
        }
    }

    #[must_use]
    pub const fn org_id(self) -> Option<Uuid> {
        match self {
            Self::Instance => None,
            Self::Org(org) | Self::Workspace { org, .. } => Some(org),
        }
    }

    #[must_use]
    pub const fn workspace_id(self) -> Option<Uuid> {
        match self {
            Self::Instance | Self::Org(_) => None,
            Self::Workspace { workspace, .. } => Some(workspace),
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
    pub space_ref: String,
    pub space_label: String,
    /// `channel` | `private`, as it was when the entry was made.
    pub space_kind: String,
    pub effect: String,
    pub created_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

const SELECT: &str =
    "SELECT r.id, r.level, r.integration_id, i.tenant_label AS integration_label,
        i.org_id AS integration_org_id, r.space_ref, r.space_label, r.space_kind, r.effect,
        u.display_name AS created_by_name, r.created_at
    FROM channel_space_rules r
    JOIN channel_integrations i ON i.id = r.integration_id
    LEFT JOIN users u ON u.id = r.created_by";

/// The rows of one scope: `$1` level, `$2` organization, `$3` workspace.
const IN_SCOPE: &str = "r.level = $1 AND r.org_id IS NOT DISTINCT FROM $2 \
    AND r.workspace_id IS NOT DISTINCT FROM $3";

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
        "{SELECT} WHERE {IN_SCOPE} AND ($4::uuid IS NULL OR r.integration_id = $4)
           AND ($5::timestamptz IS NULL OR (r.created_at, r.id) < ($5, $6))
         ORDER BY r.created_at DESC, r.id DESC LIMIT $7"
    )))
    .bind(scope.level())
    .bind(scope.org_id())
    .bind(scope.workspace_id())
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
        "{SELECT} WHERE {IN_SCOPE} AND r.id = $4"
    )))
    .bind(scope.level())
    .bind(scope.org_id())
    .bind(scope.workspace_id())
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
          WHERE {IN_SCOPE} AND r.integration_id = $4 AND r.space_ref = $5"
    )))
    .bind(scope.level())
    .bind(scope.org_id())
    .bind(scope.workspace_id())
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
        .bind(format!(
            "channel_space_rules:{}:{:?}:{:?}:{integration}",
            scope.level(),
            scope.org_id(),
            scope.workspace_id()
        ))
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
        "SELECT count(*) FROM channel_space_rules r WHERE {IN_SCOPE} AND r.integration_id = $4"
    )))
    .bind(scope.level())
    .bind(scope.org_id())
    .bind(scope.workspace_id())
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
             (id, level, org_id, workspace_id, integration_id, space_ref, space_label,
              space_kind, effect, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(n.id)
    .bind(n.scope.level())
    .bind(n.scope.org_id())
    .bind(n.scope.workspace_id())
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

/// `false`: it was already gone.
pub async fn delete<'e, E: PgExecutor<'e>>(exec: E, id: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query("DELETE FROM channel_space_rules WHERE id = $1")
        .bind(id)
        .execute(exec)
        .await?
        .rows_affected()
        > 0)
}

/// The entries of the instance, and of the given organization and workspace: `$2`, `$3` (a null
/// one matches nothing).
const APPLYING: &str = "(r.level = 'instance' OR (r.level = 'org' AND r.org_id = $2) \
    OR (r.level = 'workspace' AND r.workspace_id = $3))";

/// Every entry of the applying levels for one integration: instance first, then organization,
/// then workspace, each newest first. At most the three lists' caps.
pub async fn applying<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    org: Option<Uuid>,
    workspace: Option<Uuid>,
) -> Result<Vec<RuleRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} WHERE r.integration_id = $1 AND {APPLYING}
         ORDER BY CASE r.level WHEN 'instance' THEN 0 WHEN 'org' THEN 1 ELSE 2 END,
                  r.created_at DESC, r.id DESC"
    )))
    .bind(integration)
    .bind(org)
    .bind(workspace)
    .fetch_all(exec)
    .await?)
}

/// What one level's list for an integration says about one space.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct LevelEntries {
    /// `instance` | `org` | `workspace`.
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
    space_ref: &str,
) -> Result<Vec<LevelEntries>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT r.level, bool_or(r.effect = 'allow') AS has_allow,
                bool_or(r.effect = 'allow' AND r.space_ref = $4) AS allows,
                bool_or(r.effect = 'deny' AND r.space_ref = $4) AS denies
           FROM channel_space_rules r
          WHERE r.integration_id = $1 AND {APPLYING}
          GROUP BY r.level"
    )))
    .bind(integration)
    .bind(org)
    .bind(workspace)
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
