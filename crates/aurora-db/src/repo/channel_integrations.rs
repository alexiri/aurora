//! Channel integrations: status, ownership leases and the connector config feed
//! (docs/13 §2, §4; schema `channel_integrations`, `channel_presences`, `space_bindings`).
//!
//! `credentials_ref` values are sealed secret references; nothing here decrypts them.

use crate::DbError;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

#[derive(Clone, sqlx::FromRow)]
pub struct IntegrationRow {
    pub id: Uuid,
    /// The organization of an **org integration**; `None` for an **instance integration**
    /// (docs/13 §5.14). Never read it to decide whether an organization may use the
    /// integration: that is [`served`].
    pub org_id: Option<Uuid>,
    /// `all` | `selected`; meaningful for an instance integration only.
    pub serves: String,
    pub connector_id: String,
    pub tenant_ref: String,
    pub tenant_label: String,
    pub config: serde_json::Value,
    /// Sealed reference (`aurora_secrets::SecretRef` text), never plaintext.
    pub credentials_ref: String,
    pub credentials_version: i64,
    pub shared_bot: Option<serde_json::Value>,
    pub status: String,
    pub status_reason: Option<String>,
    pub owner_replica_id: Option<Uuid>,
    pub owner_lease_until: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl std::fmt::Debug for IntegrationRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IntegrationRow")
            .field("id", &self.id)
            .field("connector_id", &self.connector_id)
            .field("tenant_ref", &self.tenant_ref)
            .field("status", &self.status)
            .field("credentials_ref", &"[sealed]")
            .finish_non_exhaustive()
    }
}

impl IntegrationRow {
    /// An instance integration (docs/13 §5.14).
    #[must_use]
    pub fn is_instance(&self) -> bool {
        self.org_id.is_none()
    }

    /// The organization that **owns** the integration, `None` for an instance one: the log of
    /// the integration's own audit events and the wire fields that name it. Never a way to
    /// decide whether an organization may use the integration: that is [`served`].
    #[must_use]
    pub fn owner_org(&self) -> Option<Uuid> {
        self.org_id
    }
}

const COLS: &str = "id, org_id, serves, connector_id, tenant_ref, tenant_label, config, \
    credentials_ref, credentials_version, shared_bot, status, status_reason, owner_replica_id, \
    owner_lease_until, created_at, updated_at";

// ------------------------------------------------- which organizations (docs/13 §5.14)

/// SQL form of `offered(i, o)`: the integration of row alias `i` is the organization `org`'s own,
/// or an instance integration the instance admin offers to it. `i` and `org` are SQL expressions
/// written in the code (an alias, a column, a placeholder), never input.
#[must_use]
pub fn offered_sql(i: &str, org: &str) -> String {
    // The first arm is never NULL (an instance integration's `org_id` is), so the predicate is
    // a boolean where it is selected as a column too, not only in a `WHERE`.
    format!(
        "(({i}.org_id IS NOT NULL AND {i}.org_id = {org}) OR ({i}.org_id IS NULL AND ({i}.serves = 'all' OR EXISTS (
            SELECT 1 FROM channel_integration_orgs cio
             WHERE cio.integration_id = {i}.id AND cio.org_id = {org} AND cio.selected))))"
    )
}

/// SQL form of `served(i, o)`, **the one predicate** every organization question on an
/// integration uses (SEC-183 (1)): [`offered_sql`], and for an instance integration the
/// organization has not switched it off.
#[must_use]
pub fn served_sql(i: &str, org: &str) -> String {
    format!(
        "({offered} AND ({i}.org_id IS NOT NULL OR NOT EXISTS (
            SELECT 1 FROM channel_integration_orgs cio
             WHERE cio.integration_id = {i}.id AND cio.org_id = {org} AND cio.switched_off)))",
        offered = offered_sql(i, org),
    )
}

async fn holds<'e, E: PgExecutor<'e>>(
    exec: E,
    predicate: &str,
    integration: Uuid,
    org: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM channel_integrations i WHERE i.id = $1 AND {predicate})"
    )))
    .bind(integration)
    .bind(org)
    .fetch_one(exec)
    .await?)
}

/// Does the integration serve the organization (`false` for an unknown integration)?
pub async fn served<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    org: Uuid,
) -> Result<bool, DbError> {
    holds(exec, &served_sql("i", "$2"), integration, org).await
}

/// Is the integration the organization's own, or an instance integration offered to it (whether
/// or not the organization switched it off)?
pub async fn offered<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    org: Uuid,
) -> Result<bool, DbError> {
    holds(exec, &offered_sql("i", "$2"), integration, org).await
}

/// Does the integration serve the **agent's** organization (`false` for an unknown agent or
/// integration)? The question every rule about an agent's channel traffic asks.
pub async fn served_agent<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    agent: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM channel_integrations i, agents a
          WHERE i.id = $1 AND a.id = $2 AND {})",
        served_sql("i", "a.org_id")
    )))
    .bind(integration)
    .bind(agent)
    .fetch_one(exec)
    .await?)
}

/// Every organization the integration serves, by id.
pub async fn served_org_ids<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT o.id FROM organizations o, channel_integrations i
          WHERE i.id = $1 AND {} ORDER BY o.id",
        served_sql("i", "o.id")
    )))
    .bind(integration)
    .fetch_all(exec)
    .await?)
}

/// The organizations the integration serves that `user` is an active member of, by id.
pub async fn served_orgs_of_user<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    user: Uuid,
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT m.org_id FROM org_members m, channel_integrations i
          WHERE i.id = $1 AND m.user_id = $2 AND m.status = 'active' AND {} ORDER BY m.org_id",
        served_sql("i", "m.org_id")
    )))
    .bind(integration)
    .bind(user)
    .fetch_all(exec)
    .await?)
}

/// The integration's owning organization, with the row share-locked: it cannot be promoted or
/// deleted while the caller's transaction is open. `None`: the integration is gone.
pub async fn lock_owner_shared(
    conn: &mut PgConnection,
    integration: Uuid,
) -> Result<Option<Option<Uuid>>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT org_id FROM channel_integrations WHERE id = $1 FOR SHARE")
            .bind(integration)
            .fetch_optional(conn)
            .await?,
    )
}

/// Every organization an instance integration is offered to, by id.
pub async fn offered_org_ids<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT o.id FROM organizations o, channel_integrations i
          WHERE i.id = $1 AND {} ORDER BY o.id",
        offered_sql("i", "o.id")
    )))
    .bind(integration)
    .fetch_all(exec)
    .await?)
}

/// The organizations `user` is an active member of (the effective roles) that the integration
/// is offered to, with the effective organization role, by organization id.
pub async fn offered_orgs_of_user<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    user: Uuid,
) -> Result<Vec<(Uuid, String)>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT m.org_id, m.role FROM effective_org_members m, channel_integrations i
          WHERE i.id = $1 AND m.user_id = $2 AND {} ORDER BY m.org_id",
        offered_sql("i", "m.org_id")
    )))
    .bind(integration)
    .bind(user)
    .fetch_all(exec)
    .await?)
}

/// Is `user` an active member of an organization the integration serves?
pub async fn is_member_of_served_org<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    user: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM org_members m, channel_integrations i
          WHERE i.id = $1 AND m.user_id = $2 AND m.status = 'active' AND {})",
        served_sql("i", "m.org_id")
    )))
    .bind(integration)
    .bind(user)
    .fetch_one(exec)
    .await?)
}

/// The instance admin's selection of an integration that `serves` `selected`, by id.
pub async fn selected_org_ids<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT org_id FROM channel_integration_orgs
          WHERE integration_id = $1 AND selected ORDER BY org_id",
    )
    .bind(integration)
    .fetch_all(exec)
    .await?)
}

/// The instance admin's choice: `serves` and, for `selected`, the organizations. The
/// organizations' own switches are kept; a row with both flags false is removed. Call inside a
/// transaction that holds the integration's row ([`get_for_update`]).
pub async fn set_serves(
    conn: &mut PgConnection,
    integration: Uuid,
    serves: &str,
    org_ids: &[Uuid],
) -> Result<(), DbError> {
    sqlx::query("UPDATE channel_integrations SET serves = $2, updated_at = now() WHERE id = $1")
        .bind(integration)
        .bind(serves)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "UPDATE channel_integration_orgs SET selected = false
          WHERE integration_id = $1 AND selected AND NOT (org_id = ANY($2))",
    )
    .bind(integration)
    .bind(org_ids)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO channel_integration_orgs (integration_id, org_id, selected)
         SELECT $1, o.id, true FROM organizations o WHERE o.id = ANY($2)
         ON CONFLICT (integration_id, org_id) DO UPDATE SET selected = true",
    )
    .bind(integration)
    .bind(org_ids)
    .execute(&mut *conn)
    .await?;
    prune_org_rows(conn, integration).await
}

/// The organization's **Use in <Org>** switch. Returns whether it changed. Call inside a
/// transaction that holds the integration's row.
pub async fn set_switched_off(
    conn: &mut PgConnection,
    integration: Uuid,
    org: Uuid,
    off: bool,
    by: Uuid,
) -> Result<bool, DbError> {
    let was: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM channel_integration_orgs
          WHERE integration_id = $1 AND org_id = $2 AND switched_off)",
    )
    .bind(integration)
    .bind(org)
    .fetch_one(&mut *conn)
    .await?;
    if was == off {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO channel_integration_orgs
             (integration_id, org_id, switched_off, switched_off_by, switched_off_at)
         VALUES ($1, $2, $3, CASE WHEN $3 THEN $4::uuid END, CASE WHEN $3 THEN now() END)
         ON CONFLICT (integration_id, org_id) DO UPDATE
            SET switched_off = excluded.switched_off,
                switched_off_by = excluded.switched_off_by,
                switched_off_at = excluded.switched_off_at",
    )
    .bind(integration)
    .bind(org)
    .bind(off)
    .bind(by)
    .execute(&mut *conn)
    .await?;
    prune_org_rows(conn, integration).await?;
    Ok(true)
}

async fn prune_org_rows(conn: &mut PgConnection, integration: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "DELETE FROM channel_integration_orgs
          WHERE integration_id = $1 AND NOT selected AND NOT switched_off",
    )
    .bind(integration)
    .execute(conn)
    .await?;
    Ok(())
}

/// What one organization's agents have on an integration (C-1216 `usage`, C-1215 `usage_here`).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OrgUsage {
    pub integration_id: Uuid,
    pub org_id: Uuid,
    pub org_name: String,
    pub presences: i64,
    pub bindings: i64,
    pub dm_defaults: i64,
}

/// Per integration and per organization with any: its agents' presences, space bindings and
/// people's DM defaults. `only_org` restricts the answer to one organization.
pub async fn usage<'e, E: PgExecutor<'e>>(
    exec: E,
    integrations: &[Uuid],
    only_org: Option<Uuid>,
) -> Result<Vec<OrgUsage>, DbError> {
    Ok(sqlx::query_as(
        "SELECT u.integration_id, a.org_id, o.name AS org_name,
                count(*) FILTER (WHERE u.what = 'p') AS presences,
                count(*) FILTER (WHERE u.what = 'b') AS bindings,
                count(*) FILTER (WHERE u.what = 'd') AS dm_defaults
           FROM (SELECT integration_id, agent_id, 'p' AS what FROM channel_presences
                  WHERE integration_id = ANY($1)
                 UNION ALL
                 SELECT integration_id, agent_id, 'b' FROM space_bindings
                  WHERE integration_id = ANY($1) AND active
                 UNION ALL
                 SELECT integration_id, agent_id, 'd' FROM dm_defaults
                  WHERE integration_id = ANY($1)) u
           JOIN agents a ON a.id = u.agent_id
           JOIN organizations o ON o.id = a.org_id
          WHERE $2::uuid IS NULL OR a.org_id = $2
          GROUP BY u.integration_id, a.org_id, o.name
          ORDER BY u.integration_id, o.name, a.org_id",
    )
    .bind(integrations)
    .bind(only_org)
    .fetch_all(exec)
    .await?)
}

/// The instance integrations of any connector offered to one of `orgs`: `(connector_id, id,
/// tenant_label, served by one of them)`, oldest first (C-1220, connector availability).
pub async fn instance_offered_to<'e, E: PgExecutor<'e>>(
    exec: E,
    orgs: &[Uuid],
) -> Result<Vec<(String, Uuid, String, bool)>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT i.connector_id, i.id, i.tenant_label,
                EXISTS (SELECT 1 FROM unnest($1::uuid[]) s(id) WHERE {served}) AS in_use
           FROM channel_integrations i
          WHERE i.org_id IS NULL AND i.status <> 'validating'
            AND EXISTS (SELECT 1 FROM unnest($1::uuid[]) s(id) WHERE {offered})
          ORDER BY i.created_at, i.id",
        served = served_sql("i", "s.id"),
        offered = offered_sql("i", "s.id"),
    )))
    .bind(orgs)
    .fetch_all(exec)
    .await?)
}

/// The integration that holds a tenant, if any (the unique key).
pub async fn by_tenant<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: &str,
    tenant_ref: &str,
) -> Result<Option<IntegrationRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM channel_integrations WHERE connector_id=$1 AND tenant_ref=$2"
    )))
    .bind(connector_id)
    .bind(tenant_ref)
    .fetch_optional(exec)
    .await?)
}

/// Keyset page for the instance administration, newest first: every integration, or those of
/// one scope (`Some(true)`: instance integrations).
pub async fn page_for_admin<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: Option<&str>,
    instance: Option<bool>,
    after: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
) -> Result<Vec<IntegrationRow>, DbError> {
    let (t, id) = after.unzip();
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM channel_integrations
          WHERE ($1::text IS NULL OR connector_id = $1)
            AND ($2::boolean IS NULL OR (org_id IS NULL) = $2)
            AND ($3::timestamptz IS NULL OR (created_at, id) < ($3, $4))
          ORDER BY created_at DESC, id DESC LIMIT $5"
    )))
    .bind(connector_id)
    .bind(instance)
    .bind(t)
    .bind(id)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// (C-1219) Promote in place: `org_id` becomes null and the credential reference is swapped for
/// the one sealed under the instance. `serves` and the selection follow with [`set_serves`].
pub async fn make_instance<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    credentials_ref: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE channel_integrations
            SET org_id=NULL, credentials_ref=$2, credentials_version=credentials_version+1,
                updated_at=now()
          WHERE id=$1",
    )
    .bind(id)
    .bind(credentials_ref)
    .execute(exec)
    .await?;
    Ok(())
}

pub async fn get<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
) -> Result<Option<IntegrationRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM channel_integrations WHERE id=$1"
    )))
    .bind(id)
    .fetch_optional(exec)
    .await?)
}

/// Number of integrations of the connector (any status).
pub async fn count_for_connector<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: &str,
) -> Result<i64, DbError> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM channel_integrations WHERE connector_id=$1")
            .bind(connector_id)
            .fetch_one(exec)
            .await?,
    )
}

/// Integration counts per connector id.
pub async fn counts_by_connector<'e, E: PgExecutor<'e>>(
    exec: E,
) -> Result<Vec<(String, i64)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT connector_id, count(*) FROM channel_integrations GROUP BY connector_id",
    )
    .fetch_all(exec)
    .await?)
}

/// Sets status and reason (for later tasks: validation outcome, needs-attention).
pub async fn set_status<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    status: &str,
    reason: Option<&str>,
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE channel_integrations SET status=$2, status_reason=$3, updated_at=now() WHERE id=$1",
    )
    .bind(id)
    .bind(status)
    .bind(reason)
    .execute(exec)
    .await?
    .rows_affected()
        > 0)
}

/// The integration when `replica` currently owns it (lease not required to be live: the
/// owner may write back a rotated credential just as its lease lapses; any takeover has
/// already changed `owner_replica_id`).
pub async fn get_owned<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: &str,
    replica: Uuid,
    id: Uuid,
) -> Result<Option<IntegrationRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM channel_integrations
         WHERE id=$1 AND connector_id=$2 AND owner_replica_id=$3"
    )))
    .bind(id)
    .bind(connector_id)
    .bind(replica)
    .fetch_optional(exec)
    .await?)
}

/// Compare-and-set of the integration credential. Returns `(new_version, old_ref)` or `None`
/// when `expected_version` no longer matches or `replica` no longer owns the row.
pub async fn cas_credentials<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: &str,
    replica: Uuid,
    id: Uuid,
    expected_version: i64,
    new_ref: &str,
) -> Result<Option<(i64, String)>, DbError> {
    // The sub-select reads the pre-update row, so `old_ref` is the replaced reference.
    Ok(sqlx::query_as(
        "UPDATE channel_integrations ci
            SET credentials_ref=$5, credentials_version=ci.credentials_version+1, updated_at=now()
           FROM (SELECT id, credentials_ref FROM channel_integrations WHERE id=$1 FOR UPDATE) old
          WHERE ci.id=old.id AND ci.connector_id=$2 AND ci.owner_replica_id=$3
            AND ci.credentials_version=$4
        RETURNING ci.credentials_version, old.credentials_ref",
    )
    .bind(id)
    .bind(connector_id)
    .bind(replica)
    .bind(expected_version)
    .bind(new_ref)
    .fetch_optional(exec)
    .await?)
}

/// Compare-and-set of a dedicated presence credential; same contract as
/// [`cas_credentials`], scoped through the presence's integration.
pub async fn cas_presence_credentials<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: &str,
    replica: Uuid,
    id: Uuid,
    expected_version: i64,
    new_ref: &str,
) -> Result<Option<(i64, Option<String>)>, DbError> {
    Ok(sqlx::query_as(
        "UPDATE channel_presences p
            SET credentials_ref=$5, credentials_version=p.credentials_version+1, updated_at=now()
           FROM (SELECT id, credentials_ref FROM channel_presences WHERE id=$1 FOR UPDATE) old,
                channel_integrations ci
          WHERE p.id=old.id AND ci.id=p.integration_id AND ci.connector_id=$2
            AND ci.owner_replica_id=$3 AND p.credentials_version=$4
        RETURNING p.credentials_version, old.credentials_ref",
    )
    .bind(id)
    .bind(connector_id)
    .bind(replica)
    .bind(expected_version)
    .bind(new_ref)
    .fetch_optional(exec)
    .await?)
}

/// A presence of an integration the replica owns (for credential write-back).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OwnedPresence {
    pub id: Uuid,
    /// The **agent's** organization: a presence's credentials are sealed under it.
    pub org_id: Uuid,
    pub credentials_version: i64,
}

pub async fn get_owned_presence<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: &str,
    replica: Uuid,
    id: Uuid,
) -> Result<Option<OwnedPresence>, DbError> {
    // (SEC-183 (5)) As in the config feed: a presence of an organization that is not served is
    // not there, whatever a connector's older config says.
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT p.id, a.org_id, p.credentials_version
           FROM channel_presences p JOIN channel_integrations ci ON ci.id=p.integration_id
           JOIN agents a ON a.id=p.agent_id
          WHERE p.id=$1 AND ci.connector_id=$2 AND ci.owner_replica_id=$3 AND {served}",
        served = served_sql("ci", "a.org_id"),
    )))
    .bind(id)
    .bind(connector_id)
    .bind(replica)
    .fetch_optional(exec)
    .await?)
}

/// Releases every lease held by `replica` (clean retire).
pub async fn release_replica<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: &str,
    replica: Uuid,
) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "UPDATE channel_integrations SET owner_replica_id=NULL, owner_lease_until=NULL
         WHERE connector_id=$1 AND owner_replica_id=$2",
    )
    .bind(connector_id)
    .bind(replica)
    .execute(exec)
    .await?
    .rows_affected())
}

/// One config poll's ownership step, run inside the caller's transaction.
///
/// 1. renews this replica's leases;
/// 2. computes `quota = ceil(active integrations / live replicas)`;
/// 3. releases owned integrations above the quota (so a newly started replica can take them);
/// 4. takes lapsed or unowned active integrations up to the quota.
///
/// Returns the active integrations owned by `replica` afterwards, in a stable order.
pub async fn claim_owned(
    conn: &mut PgConnection,
    connector_id: &str,
    replica: Uuid,
    lease_secs: f64,
    live_within_secs: f64,
) -> Result<Vec<IntegrationRow>, DbError> {
    sqlx::query(
        "UPDATE channel_integrations
            SET owner_lease_until = now() + make_interval(secs => $3)
          WHERE connector_id=$1 AND owner_replica_id=$2",
    )
    .bind(connector_id)
    .bind(replica)
    .bind(lease_secs)
    .execute(&mut *conn)
    .await?;

    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM connector_replicas
         WHERE connector_id=$1 AND retired_at IS NULL
           AND last_seen_at > now() - make_interval(secs => $2)",
    )
    .bind(connector_id)
    .bind(live_within_secs)
    .fetch_one(&mut *conn)
    .await?;
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM channel_integrations WHERE connector_id=$1 AND status='active'",
    )
    .bind(connector_id)
    .fetch_one(&mut *conn)
    .await?;
    let live = live.max(1);
    let quota = (active + live - 1) / live;

    let owned: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM channel_integrations
         WHERE connector_id=$1 AND owner_replica_id=$2 AND status='active'",
    )
    .bind(connector_id)
    .bind(replica)
    .fetch_one(&mut *conn)
    .await?;

    if owned > quota {
        sqlx::query(
            "UPDATE channel_integrations SET owner_replica_id=NULL, owner_lease_until=NULL
             WHERE id IN (SELECT id FROM channel_integrations
                          WHERE connector_id=$1 AND owner_replica_id=$2 AND status='active'
                          ORDER BY created_at DESC, id DESC LIMIT $3)",
        )
        .bind(connector_id)
        .bind(replica)
        .bind(owned - quota)
        .execute(&mut *conn)
        .await?;
    } else if owned < quota {
        sqlx::query(
            "UPDATE channel_integrations
                SET owner_replica_id=$2, owner_lease_until = now() + make_interval(secs => $4)
              WHERE id IN (SELECT id FROM channel_integrations
                           WHERE connector_id=$1 AND status='active'
                             AND (owner_replica_id IS NULL OR owner_lease_until IS NULL
                                  OR owner_lease_until < now())
                           ORDER BY created_at, id LIMIT $3 FOR UPDATE SKIP LOCKED)",
        )
        .bind(connector_id)
        .bind(replica)
        .bind(quota - owned)
        .bind(lease_secs)
        .execute(&mut *conn)
        .await?;
    }

    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM channel_integrations
         WHERE connector_id=$1 AND owner_replica_id=$2 AND status='active'
         ORDER BY created_at, id"
    )))
    .bind(connector_id)
    .bind(replica)
    .fetch_all(&mut *conn)
    .await?)
}

/// An active presence with its agent, as served in the config feed.
#[derive(Clone, sqlx::FromRow)]
pub struct FeedPresence {
    pub id: Uuid,
    pub integration_id: Uuid,
    /// The **agent's** organization (the seal context of the presence's credentials).
    pub org_id: Uuid,
    pub mode: String,
    pub platform_user_ref: Option<String>,
    pub handle: Option<String>,
    pub credentials_ref: Option<String>,
    pub credentials_version: i64,
    pub status: String,
    pub agent_id: Uuid,
    pub agent_handle: String,
    pub agent_name: String,
    pub agent_avatar_public_key: Option<String>,
    /// (C-1185) A connection-backed presence has no credential of its own.
    pub connection_id: Option<Uuid>,
    pub setup: Option<serde_json::Value>,
    pub status_reason: Option<String>,
    /// (C-1180) The presence's creation, or its last re-attach.
    pub attached_at: DateTime<Utc>,
    /// (C-1233) `created` or `pasted`.
    pub origin: String,
}

impl std::fmt::Debug for FeedPresence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeedPresence")
            .field("id", &self.id)
            .field("integration_id", &self.integration_id)
            .field("mode", &self.mode)
            .field("credentials_ref", &"[sealed]")
            .finish_non_exhaustive()
    }
}

/// `active` presences of the given integrations whose agent's organization is served
/// (SEC-183 (5): an unserved organization's agents are not in the connector's config at all).
pub async fn active_presences<'e, E: PgExecutor<'e>>(
    exec: E,
    integration_ids: &[Uuid],
) -> Result<Vec<FeedPresence>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT p.id, p.integration_id, a.org_id, p.mode, p.platform_user_ref, p.handle,
                p.credentials_ref, p.credentials_version, p.status,
                a.id AS agent_id, a.handle AS agent_handle, a.name AS agent_name,
                a.avatar_public_key AS agent_avatar_public_key, p.connection_id, p.setup,
                p.status_reason, COALESCE(p.attached_at, p.created_at) AS attached_at, p.origin
           FROM channel_presences p
           JOIN channel_integrations ci ON ci.id=p.integration_id
           JOIN agents a ON a.id=p.agent_id
          WHERE p.integration_id = ANY($1) AND {served}
            AND (p.status='active'
                 -- A connection-backed presence stays in the feed while it is slowed or its
                 -- connection is unusable: without credentials then (13 §5.13).
                 OR (p.connection_id IS NOT NULL AND p.status='needs_attention'))
          ORDER BY p.created_at, p.id",
        served = served_sql("ci", "a.org_id"),
    )))
    .bind(integration_ids)
    .fetch_all(exec)
    .await?)
}

/// An active space binding as served in the config feed.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FeedBinding {
    pub id: Uuid,
    pub integration_id: Uuid,
    pub space_ref: String,
    pub agent_id: Uuid,
    pub listen: String,
    pub followups_need_mention: bool,
}

pub async fn active_bindings<'e, E: PgExecutor<'e>>(
    exec: E,
    integration_ids: &[Uuid],
) -> Result<Vec<FeedBinding>, DbError> {
    // As the presences: a binding of an unserved organization's agent is not served.
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT b.id, b.integration_id, b.space_ref, b.agent_id, b.listen,
                b.followups_need_mention
           FROM space_bindings b
           JOIN channel_integrations ci ON ci.id=b.integration_id
           JOIN agents a ON a.id=b.agent_id
          WHERE b.integration_id = ANY($1) AND b.active AND {served}
          ORDER BY b.created_at, b.id",
        served = served_sql("ci", "a.org_id"),
    )))
    .bind(integration_ids)
    .fetch_all(exec)
    .await?)
}

// ------------------------------------------------------- management (BE-074)

pub struct NewIntegration<'a> {
    pub id: Uuid,
    /// `None` creates an instance integration (`serves` `all` until [`set_serves`]).
    pub org_id: Option<Uuid>,
    pub connector_id: &'a str,
    /// Placeholder until `credentials.validate` answers (`UNIQUE (connector_id, tenant_ref)`).
    pub tenant_ref: &'a str,
    pub config: &'a serde_json::Value,
    pub credentials_ref: &'a str,
    pub created_by: Option<Uuid>,
}

/// Insert a `validating` integration.
pub async fn insert<'e, E: PgExecutor<'e>>(exec: E, n: &NewIntegration<'_>) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO channel_integrations (id, org_id, connector_id, tenant_ref, tenant_label,
             config, credentials_ref, status, created_by)
         VALUES ($1,$2,$3,$4,'',$5,$6,'validating',$7)",
    )
    .bind(n.id)
    .bind(n.org_id)
    .bind(n.connector_id)
    .bind(n.tenant_ref)
    .bind(n.config)
    .bind(n.credentials_ref)
    .bind(n.created_by)
    .execute(exec)
    .await?;
    Ok(())
}

/// What a workspace's channel lists need of a connection, and nothing else (C-1232).
#[derive(Debug, sqlx::FromRow)]
pub struct RulePlatformRow {
    pub id: Uuid,
    pub org_id: Option<Uuid>,
    pub connector_id: String,
    /// The connector's display name; its id while it has none.
    pub platform_label: String,
    pub tenant_label: String,
}

/// The active integrations that serve the organization ([`served_sql`]), by platform, then
/// label.
pub async fn active_serving<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
) -> Result<Vec<RulePlatformRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT i.id, i.org_id, i.connector_id,
                COALESCE(NULLIF(btrim(co.display_name), ''), i.connector_id) AS platform_label,
                i.tenant_label
           FROM channel_integrations i LEFT JOIN connectors co ON co.id = i.connector_id
          WHERE i.status = 'active' AND {served}
          ORDER BY platform_label, i.tenant_label, i.id",
        served = served_sql("i", "$1"),
    )))
    .bind(org)
    .fetch_all(exec)
    .await?)
}

/// Keyset page of what an organization sees, newest first: its own integrations and the
/// instance integrations offered to it (C-1220; one still being validated is not listed).
pub async fn page_for_org<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    after: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
) -> Result<Vec<IntegrationRow>, DbError> {
    let (t, id) = after.unzip();
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM channel_integrations i
          WHERE {offered} AND (i.org_id IS NOT NULL OR i.status <> 'validating')
            AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3))
          ORDER BY created_at DESC, id DESC LIMIT $4",
        offered = offered_sql("i", "$1"),
    )))
    .bind(org)
    .bind(t)
    .bind(id)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// `FOR UPDATE` read inside a transaction.
pub async fn get_for_update(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<IntegrationRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM channel_integrations WHERE id=$1 FOR UPDATE"
    )))
    .bind(id)
    .fetch_optional(conn)
    .await?)
}

/// Record the outcome of a successful validation: tenant identity, shared bot, config and
/// `active` status. Unique violation `channel_integrations_connector_id_tenant_ref_key` means
/// the tenant is already bound.
pub async fn complete_validation<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    tenant_ref: &str,
    tenant_label: &str,
    config: &serde_json::Value,
    shared_bot: Option<&serde_json::Value>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE channel_integrations
            SET tenant_ref=$2, tenant_label=$3, config=$4, shared_bot=$5,
                status='active', status_reason=NULL, updated_at=now()
          WHERE id=$1",
    )
    .bind(id)
    .bind(tenant_ref)
    .bind(tenant_label)
    .bind(config)
    .bind(shared_bot)
    .execute(exec)
    .await?;
    Ok(())
}

/// Replace config, shared bot and credentials after a successful re-validation. Returns the
/// replaced sealed credential reference (to discard).
pub async fn replace_settings<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    tenant_label: &str,
    config: &serde_json::Value,
    shared_bot: Option<&serde_json::Value>,
    credentials_ref: Option<&str>,
) -> Result<Option<String>, DbError> {
    Ok(sqlx::query_scalar(
        "UPDATE channel_integrations n
            SET tenant_label=$2, config=$3, shared_bot=$4,
                credentials_ref = COALESCE($5, n.credentials_ref),
                credentials_version = n.credentials_version + CASE WHEN $5::text IS NULL THEN 0 ELSE 1 END,
                status = CASE WHEN n.status IN ('needs_attention') OR (n.status='disabled' AND n.status_reason='credential_dead')
                              THEN 'active' ELSE n.status END,
                status_reason = CASE WHEN n.status IN ('needs_attention') OR (n.status='disabled' AND n.status_reason='credential_dead')
                              THEN NULL ELSE n.status_reason END,
                updated_at=now()
           FROM (SELECT id, credentials_ref AS old_ref FROM channel_integrations WHERE id=$1 FOR UPDATE) o
          WHERE n.id = o.id
          RETURNING o.old_ref",
    )
    .bind(id)
    .bind(tenant_label)
    .bind(config)
    .bind(shared_bot)
    .bind(credentials_ref)
    .fetch_optional(exec)
    .await?)
}

/// (C-1190) Put another sealed credentials document in place and nothing else: the version moves,
/// so the config feed changes and a connector's older write-back is refused.
pub async fn swap_credentials<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    credentials_ref: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE channel_integrations
            SET credentials_ref=$2, credentials_version=credentials_version+1, updated_at=now()
          WHERE id=$1",
    )
    .bind(id)
    .bind(credentials_ref)
    .execute(exec)
    .await?;
    Ok(())
}

pub async fn delete<'e, E: PgExecutor<'e>>(exec: E, id: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query("DELETE FROM channel_integrations WHERE id=$1")
        .bind(id)
        .execute(exec)
        .await?
        .rows_affected()
        > 0)
}

/// Sealed credential references of an integration and its presences (to discard on delete):
/// `(presence, its agent's organization, reference)`, both `None` for the integration's own.
pub async fn sealed_refs<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
) -> Result<Vec<(Option<Uuid>, Option<Uuid>, String)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT NULL::uuid, NULL::uuid, credentials_ref FROM channel_integrations WHERE id=$1
         UNION ALL
         SELECT p.id, a.org_id, p.credentials_ref
           FROM channel_presences p JOIN agents a ON a.id=p.agent_id
          WHERE p.integration_id=$1 AND p.credentials_ref IS NOT NULL",
    )
    .bind(integration)
    .fetch_all(exec)
    .await?)
}

/// (C-1219) The sealed references of the people's chat tokens on an integration, oldest first:
/// `(token id, reference)`. Ended tokens whose value is not discarded yet are included.
pub async fn user_token_refs<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
) -> Result<Vec<(Uuid, String)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, token_ref FROM user_tokens
          WHERE integration_id=$1 AND token_ref IS NOT NULL ORDER BY id",
    )
    .bind(integration)
    .fetch_all(exec)
    .await?)
}

/// [`user_token_refs`], locking the rows for the rest of the transaction.
pub async fn user_token_refs_for_update(
    conn: &mut PgConnection,
    integration: Uuid,
) -> Result<Vec<(Uuid, String)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, token_ref FROM user_tokens
          WHERE integration_id=$1 AND token_ref IS NOT NULL ORDER BY id FOR UPDATE",
    )
    .bind(integration)
    .fetch_all(conn)
    .await?)
}

/// Put another sealed copy of a token's value in place.
pub async fn swap_user_token_ref<'e, E: PgExecutor<'e>>(
    exec: E,
    token: Uuid,
    token_ref: &str,
) -> Result<(), DbError> {
    sqlx::query("UPDATE user_tokens SET token_ref=$2, updated_at=now() WHERE id=$1")
        .bind(token)
        .bind(token_ref)
        .execute(exec)
        .await?;
    Ok(())
}

/// (P5-REFINE-6, C-1089) A connected chat platform a person can link: one row per active
/// integration of an organization the person is an active member of.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MyPlatformRow {
    /// The connector type (`type_id`, else the connector id).
    pub kind: String,
    pub display_name: String,
    /// The shared bot's handle, when the connector reported one.
    pub bot_handle: Option<String>,
    /// The person has linked their chat account on this integration.
    pub linked: bool,
}

/// `only_org`: an API key sees its own organization's platforms only.
pub async fn platforms_for_user<'e, E: PgExecutor<'e>>(
    exec: E,
    user: Uuid,
    only_org: Option<Uuid>,
) -> Result<Vec<MyPlatformRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT COALESCE(c.type_id, c.id) AS kind, c.display_name,
                NULLIF(i.shared_bot->>'handle', '') AS bot_handle,
                EXISTS (SELECT 1 FROM user_links l
                         WHERE l.integration_id = i.id AND l.user_id = $1) AS linked
           FROM channel_integrations i
           JOIN connectors c ON c.id = i.connector_id
          WHERE i.status = 'active'
            AND EXISTS (SELECT 1 FROM org_members m
                         WHERE m.user_id = $1 AND m.status = 'active'
                           AND ($2::uuid IS NULL OR m.org_id = $2) AND {})
          ORDER BY c.display_name, i.created_at, i.id",
        served_sql("i", "m.org_id")
    )))
    .bind(user)
    .bind(only_org)
    .fetch_all(exec)
    .await?)
}
