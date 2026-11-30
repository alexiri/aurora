//! The connector plane of a connection-backed presence (docs/13 §4, §5.13; `08 §8.1`; C-1185,
//! C-1186, C-1187; SEC-176): what the config feed may hand the host, the rotation write-back and
//! the presence report.
//!
//! The connector is the token's one writer besides a person. A write-back is a compare-and-set on
//! the connection's `credentials_version` under the connection's credential lock (the one the
//! gateway's OAuth refresh takes), replaces only the field the manifest names, is audited in the
//! same transaction (critical) and invalidates the gateways' cached credential after it commits.

use super::auth::ConnectorCtx;
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::domains::attachments::sweep::QuotaMail;
use crate::domains::channels::presence_connection::{
    self as backed, POLL_SLOWED, connection_spec, connection_usable, presence_live,
};
use crate::domains::connect::probe::ProbeCause;
use crate::domains::plugins::registry;
use aurora_core::{ApiError, Secret};
use aurora_db::DbError;
use aurora_db::locks::RefreshLocks;
use aurora_db::repo::channel_integrations::{self as integrations, FeedPresence, IntegrationRow};
use aurora_db::repo::connections::{self, ConnectionRow};
use aurora_db::repo::connectors::{self as connector_repo, ConnectorRow};
use aurora_db::repo::{credentials, memory};
use aurora_protocol::connector::{
    CredentialsRequest, CredentialsResponse, PollState, PresenceConnection, PresenceReport,
};
use aurora_registry::snapshot::Snapshot;
use aurora_secrets::{SecretRef, ValueSource};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;
use uuid::Uuid;

/// Longest a write-back waits for a refresh of the same connection to finish.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The in-process stripes of this API replica (the advisory lock is what spans replicas).
static LOCKS: LazyLock<RefreshLocks> = LazyLock::new(RefreshLocks::new);

/// What the feed may serve for one connection-backed presence.
pub struct Backing {
    /// The connection's credential version, part of the config etag.
    pub version: i64,
    /// `Some` only while every host-access condition holds.
    pub usable: Option<ConnectionRow>,
}

/// The backing of every connection-backed presence of `presences`, judged against every
/// host-access condition of `13 §5.13`: the presence active (or only slowed), the connection
/// active, a `fields` connection of the method the approved manifest names, on the integration's
/// own server, and a managed connector (whose bound type the host token's authentication already
/// checked).
pub async fn backings(
    s: &AppState,
    connector: &ConnectorRow,
    integrations: &[IntegrationRow],
    presences: &[FeedPresence],
) -> Result<HashMap<Uuid, Backing>, ApiError> {
    let mut out = HashMap::new();
    if presences.iter().all(|p| p.connection_id.is_none()) {
        return Ok(out);
    }
    let spec = connection_spec(connector);
    let snap = registry::active_typed(s).await?;
    for p in presences {
        let Some(id) = p.connection_id else {
            continue;
        };
        let version = connections::credentials_state(&s.pool, id)
            .await?
            .map_or(0, |(_, v)| v);
        let row = connections::get(&s.pool, id).await?;
        let integration = integrations.iter().find(|i| i.id == p.integration_id);
        let live = presence_live(&p.status, p.status_reason.as_deref());
        let usable = match (&spec, row, integration) {
            (Some(spec), Some(row), Some(i))
                if live && connection_usable(&row, spec, snap.as_ref(), i, p.org_id) =>
            {
                Some(row)
            }
            _ => None,
        };
        out.insert(p.id, Backing { version, usable });
    }
    Ok(out)
}

/// `{ "token": … }` opened from the connection's `credential_field`; `None` when it cannot be
/// opened now.
pub async fn host_credentials(
    s: &AppState,
    connector: &ConnectorRow,
    connection: &ConnectionRow,
) -> Option<Value> {
    let spec = connection_spec(connector)?;
    let creds = backed::open_credential(s, connection).await.ok()?;
    let token = creds.get(&spec.credential_field)?.as_str()?;
    Some(json!({ "token": token }))
}

fn forbidden() -> ApiError {
    ApiError::new(
        http::StatusCode::FORBIDDEN,
        "credential_target_forbidden",
        "No active presence of this connector may write that credential.",
    )
}

fn stale() -> ApiError {
    ApiError::conflict(
        "stale_version",
        "The credential version changed; re-read the config.",
    )
}

/// The active presence on an integration this replica owns that points at `connection`.
async fn owned_presence(
    s: &AppState,
    c: &ConnectorCtx,
    connection: Uuid,
) -> Result<Option<(Uuid, Uuid)>, ApiError> {
    // (SEC-183 (5)) A presence of an organization that is not served is not there, whatever
    // the connector's older config says.
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT p.id, p.integration_id FROM channel_presences p
           JOIN channel_integrations ci ON ci.id = p.integration_id
           JOIN agents a ON a.id = p.agent_id
          WHERE p.connection_id = $1 AND ci.connector_id = $2 AND ci.owner_replica_id = $3
            AND ci.status = 'active' AND {served}
            AND (p.status = 'active'
                 OR (p.status = 'needs_attention' AND p.status_reason = $4))
          ORDER BY p.id LIMIT 1",
        served = integrations::served_sql("ci", "a.org_id"),
    )))
    .bind(connection)
    .bind(&c.connector.id)
    .bind(c.replica)
    .bind(POLL_SLOWED)
    .fetch_optional(&s.pool)
    .await
    .map_err(DbError::from)?)
}

fn parse_expiry(v: Option<&str>) -> Result<Option<DateTime<Utc>>, ApiError> {
    v.map(|v| {
        DateTime::parse_from_rfc3339(v)
            .map(|t| t.with_timezone(&Utc))
            .map_err(|_| ApiError::invalid_field("Invalid request.", "/expires_at", "not RFC 3339"))
    })
    .transpose()
}

/// `POST /v1/connector/credentials` with `target: { connection_id }` (`08 §8.1`).
pub async fn write_back(
    s: &AppState,
    c: &ConnectorCtx,
    connection_id: Uuid,
    req: &CredentialsRequest,
) -> Result<CredentialsResponse, ApiError> {
    let expected = i64::try_from(req.expected_version).map_err(|_| stale())?;
    let token = req
        .credentials
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            ApiError::invalid_field("Invalid request.", "/credentials/token", "required")
        })?
        .to_owned();
    let expires_at = parse_expiry(req.expires_at.as_deref())?;
    // 1. Authorize before anything of the connection is read.
    let connector = connector_repo::get(&s.pool, &c.connector.id)
        .await?
        .ok_or_else(forbidden)?;
    let spec = connection_spec(&connector).ok_or_else(forbidden)?;
    let (presence_id, integration_id) = owned_presence(s, c, connection_id)
        .await?
        .ok_or_else(forbidden)?;
    // 2. The connection's credential lock, shared with the gateway's refresh.
    let lock = LOCKS
        .acquire(&s.pool, connection_id, LOCK_WAIT)
        .await?
        .ok_or_else(|| ApiError::unavailable("credential_locked", "Try again shortly."))?;
    let done = locked_write(
        s,
        c,
        &spec,
        connection_id,
        presence_id,
        integration_id,
        expected,
        token,
        expires_at,
    )
    .await;
    lock.release().await;
    done
}

/// Steps 3 to 5, under the lock.
#[allow(clippy::too_many_arguments)]
async fn locked_write(
    s: &AppState,
    c: &ConnectorCtx,
    spec: &PresenceConnection,
    connection_id: Uuid,
    presence_id: Uuid,
    integration_id: Uuid,
    expected: i64,
    token: String,
    expires_at: Option<DateTime<Utc>>,
) -> Result<CredentialsResponse, ApiError> {
    // 3. Re-read under the lock.
    let row = connections::get(&s.pool, connection_id)
        .await?
        .ok_or_else(forbidden)?;
    let (_, version) = connections::credentials_state(&s.pool, connection_id)
        .await?
        .ok_or_else(forbidden)?;
    if version != expected {
        return Err(stale());
    }
    let integration = integrations::get(&s.pool, integration_id)
        .await?
        .ok_or_else(forbidden)?;
    let snap: Option<Snapshot> = registry::active_typed(s).await?;
    let agent_org = aurora_db::repo::channel_presences::get(&s.pool, presence_id)
        .await?
        .ok_or_else(forbidden)?
        .org_id;
    if !connection_usable(&row, spec, snap.as_ref(), &integration, agent_org) {
        return Err(forbidden());
    }
    // 4. Replace only the manifest's field, seal before the transaction, swap in it.
    let mut doc = backed::open_credential(s, &row).await?;
    doc.insert(spec.credential_field.clone(), Value::String(token));
    check_account(s, snap.as_ref(), spec, &row, &doc).await?;
    let bytes = serde_json::to_vec(&doc).map_err(|_| ApiError::internal("Internal error."))?;
    let ctx = backed::credential_ctx(&row);
    let sealed = s
        .vault
        .seal(&ctx, Secret::from(bytes))
        .await
        .map_err(crate::domains::secrets::service::secret_err)?;
    let done = swap(
        s,
        c,
        &row,
        presence_id,
        integration_id,
        expected,
        &sealed.to_column(),
        expires_at,
    )
    .await;
    let old = match done {
        Ok(old) => old,
        Err(e) => {
            if let Err(d) = s.vault.discard(&ctx, &sealed, ValueSource::Managed).await {
                tracing::warn!(error = %d, "rotated credential copy not discarded");
            }
            return Err(e);
        }
    };
    // 5. After the commit: the old value goes.
    if let Ok(old) = old.parse::<SecretRef>()
        && let Err(e) = s.vault.discard(&ctx, &old, ValueSource::Managed).await
    {
        tracing::warn!(error = %e, "discarding replaced credentials failed");
    }
    Ok(CredentialsResponse {
        version: u64::try_from(expected + 1).unwrap_or(0),
    })
}

/// The app's own probe, with the rotated token, must read the account the connection was made
/// for (`account_metadata`): the connection is that account's, to the agent and to the person.
/// Anything short of that changes nothing.
async fn check_account(
    s: &AppState,
    snap: Option<&Snapshot>,
    spec: &PresenceConnection,
    row: &ConnectionRow,
    doc: &serde_json::Map<String, Value>,
) -> Result<(), ApiError> {
    use crate::domains::accounts::test::{probe_of, probe_with};
    let other_account = || {
        ApiError::unprocessable(
            "presence_account_mismatch",
            "The new token belongs to a different account.",
        )
    };
    let (snap, app) = snap
        .and_then(|sn| Some((sn, sn.app(&row.app_id)?)))
        .ok_or_else(forbidden)?;
    let probe = probe_of(app, row.connect_method.as_deref()).ok_or_else(other_account)?;
    let read = probe_with(s, snap, app, row, doc, probe)
        .await
        .map_err(|f| match f.cause {
            ProbeCause::Rejected => ApiError::unprocessable(
                "credentials_invalid",
                "The platform did not accept the new token.",
            ),
            ProbeCause::Unreachable | ProbeCause::Unexpected => ApiError::unavailable(
                "credential_check_failed",
                "The new token couldn't be checked. Try again shortly.",
            ),
        })?;
    let name = &spec.account_metadata;
    let stored = row.metadata.get(name).and_then(Value::as_str);
    let found = read.metadata.get(name).and_then(Value::as_str);
    match (stored, found) {
        (Some(a), Some(b)) if backed::same_account(a, b) => Ok(()),
        _ => Err(other_account()),
    }
}

/// The compare-and-set, its critical audit row and the gateway invalidation, in one transaction;
/// returns the replaced reference.
#[allow(clippy::too_many_arguments)]
async fn swap(
    s: &AppState,
    c: &ConnectorCtx,
    row: &ConnectionRow,
    presence_id: Uuid,
    integration_id: Uuid,
    expected: i64,
    new_ref: &str,
    expires_at: Option<DateTime<Utc>>,
) -> Result<String, ApiError> {
    let mut tx = audit::begin(s).await?;
    let old: Option<String> = sqlx::query_scalar(
        "WITH o AS (SELECT credentials_ref FROM app_connections WHERE id = $1 FOR UPDATE)
         UPDATE app_connections a
            SET credentials_ref = $3, credentials_version = a.credentials_version + 1,
                token_expires_at = $4, token_renewal = 'automatic',
                token_renewal_reason = NULL, token_unsaved_at = NULL,
                token_unsaved_notified_at = NULL, updated_at = now()
           FROM o
          WHERE a.id = $1 AND a.credentials_version = $2
         RETURNING o.credentials_ref",
    )
    .bind(row.id)
    .bind(expected)
    .bind(new_ref)
    .bind(expires_at)
    .fetch_optional(&mut *tx)
    .await
    .map_err(DbError::from)?;
    let Some(old) = old else {
        return Err(stale());
    };
    // Delivered on commit: every gateway drops what it cached.
    credentials::notify_gateway_invalidate(&mut *tx, "connection", row.id).await?;
    let mut ev = AuditEvent::new(
        AuditActor {
            kind: "connector",
            id: None,
            label: c.connector.id.clone(),
            source: "channel",
            ip: None,
        },
        "connection.credential_rotate",
        Outcome::Success,
    )
    .org(row.org_id)
    .target("connection", row.id)
    .metadata(json!({
        "presence_id": presence_id,
        "integration_id": integration_id,
        "from_version": expected,
        "to_version": expected + 1,
        "expires_at": expires_at,
    }));
    if let Some(ws) = row.workspace_id {
        ev = ev.workspace(ws);
    }
    audit::commit_critical(tx, &ev).await?;
    Ok(old)
}

/// The one e-mail of a token that has to be replaced goes with the report that says so, not
/// with the next daily pass (which sends it only if this did not). Never fails the report.
/// `approvals.email_notifications = false` switches it off with the other attention mail.
async fn notify_replace(s: &AppState, connection: Uuid) {
    if !s.ops().approvals.email_notifications {
        return;
    }
    let mail = QuotaMail {
        mailer: s.mailer.clone(),
        external_url: s.config.external_url.clone(),
    };
    if let Err(e) = crate::jobs::send_replace_notices(&s.pool, &mail, Some(connection)).await {
        tracing::warn!(error = %e.message(), "token replacement e-mail not sent");
    }
}

/// `(agent_id, status, status_reason, connection_id, owned by the reporting replica)`.
type ReportedPresence = (Uuid, String, Option<String>, Option<Uuid>, bool);

/// `POST /v1/connector/presence-report` (C-1187): what the connector learned about a presence's
/// token and polling. Writes only on a change.
pub async fn report(s: &AppState, c: &ConnectorCtx, req: &PresenceReport) -> Result<(), ApiError> {
    // A presence of an organization that is not served is as an unknown one (SEC-183 (5)).
    let found: Option<ReportedPresence> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT p.agent_id, p.status, p.status_reason, p.connection_id,
                COALESCE(ci.owner_replica_id = $3, false) AS owned
           FROM channel_presences p
           JOIN channel_integrations ci ON ci.id = p.integration_id
           JOIN agents a ON a.id = p.agent_id
          WHERE p.id = $1 AND ci.connector_id = $2 AND {served}",
        served = integrations::served_sql("ci", "a.org_id"),
    )))
    .bind(req.presence_id)
    .bind(&c.connector.id)
    .bind(c.replica)
    .fetch_optional(&s.pool)
    .await
    .map_err(DbError::from)?;
    let Some((agent, status, reason, connection, owned)) = found else {
        return Err(ApiError::not_found("Presence not found."));
    };
    if !owned || !presence_live(&status, reason.as_deref()) {
        return Err(ApiError::forbidden(
            "This replica does not serve that presence.",
        ));
    }
    if let (Some(token), Some(connection)) = (&req.token, connection) {
        let expires_at = parse_expiry(token.expires_at.as_deref())?;
        let renewal = token.renewal.as_str();
        let reason = (renewal == "manual")
            .then(|| token.reason.as_ref().map(|r| r.as_str().to_owned()))
            .flatten();
        // `unsaved_rotation` says the stored token itself has to be replaced: only storing a
        // token ends it (the write-back, a person's Replace), so no later report overwrites it.
        // The date is always what the platform said.
        sqlx::query(
            "UPDATE app_connections
                SET token_expires_at = $2,
                    token_renewal =
                        CASE WHEN token_unsaved_at IS NULL THEN $3 ELSE token_renewal END,
                    token_renewal_reason =
                        CASE WHEN token_unsaved_at IS NULL THEN $4 ELSE token_renewal_reason END,
                    token_unsaved_at = COALESCE(token_unsaved_at,
                        CASE WHEN $4 = 'unsaved_rotation' THEN now() END)
              WHERE id = $1
                AND (token_expires_at IS DISTINCT FROM $2
                     OR (token_unsaved_at IS NULL
                         AND (token_renewal, token_renewal_reason) IS DISTINCT FROM ($3, $4)))",
        )
        .bind(connection)
        .bind(expires_at)
        .bind(renewal)
        .bind(reason)
        .execute(&s.pool)
        .await
        .map_err(DbError::from)?;
        notify_replace(s, connection).await;
    }
    if let Some(poll) = &req.poll {
        let (new_status, new_reason) = match poll.state {
            PollState::Slowed => ("needs_attention", Some(POLL_SLOWED)),
            _ => ("active", None),
        };
        let mut tx = s.pool.begin().await.map_err(DbError::from)?;
        let changed = sqlx::query(
            "UPDATE channel_presences SET status = $2, status_reason = $3, updated_at = now()
              WHERE id = $1 AND (status, status_reason) IS DISTINCT FROM ($2, $3)
                AND (status = 'active' OR status_reason = $4)",
        )
        .bind(req.presence_id)
        .bind(new_status)
        .bind(new_reason)
        .bind(POLL_SLOWED)
        .execute(&mut *tx)
        .await
        .map_err(DbError::from)?
        .rows_affected();
        if changed > 0 {
            memory::bump_agent_sync(&mut tx, agent).await?;
        }
        tx.commit().await.map_err(DbError::from)?;
    }
    Ok(())
}
