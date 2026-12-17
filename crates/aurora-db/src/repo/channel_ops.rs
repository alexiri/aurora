//! Outbound connector operation queue (docs/13 §4.2; schema `channel_ops`): leased claims,
//! retries and the neutral error-code transitions. Notifications are the caller's business.

use crate::DbError;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OpRow {
    pub id: Uuid,
    pub connector_id: String,
    pub integration_id: Option<Uuid>,
    pub presence_id: Option<Uuid>,
    pub kind: String,
    pub payload: serde_json::Value,
    pub correlation_id: Option<Uuid>,
    pub status: String,
    pub attempts: i32,
    pub not_before: DateTime<Utc>,
    pub lease_until: Option<DateTime<Utc>>,
    pub claimed_by_replica: Option<Uuid>,
    pub result: Option<serde_json::Value>,
    pub error_code: Option<String>,
}

const COLS: &str = "id, connector_id, integration_id, presence_id, kind, payload, correlation_id, \
    status, attempts, not_before, lease_until, claimed_by_replica, result, error_code";

pub struct InsertOp<'a> {
    pub id: Uuid,
    /// Required when `integration_id` is `None`; otherwise the integration's connector is used.
    pub connector_id: Option<&'a str>,
    pub integration_id: Option<Uuid>,
    pub presence_id: Option<Uuid>,
    pub kind: &'a str,
    pub payload: &'a serde_json::Value,
    pub dedupe_key: Option<&'a str>,
    pub correlation_id: Option<Uuid>,
}

/// Insert a `pending` op. Returns `(id, connector_id, inserted)`; with a `dedupe_key` that already
/// exists the earlier op is returned with `inserted = false`. `None` when no connector can be
/// determined.
pub async fn insert(
    conn: &mut PgConnection,
    n: &InsertOp<'_>,
) -> Result<Option<(Uuid, String, bool)>, DbError> {
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "INSERT INTO channel_ops (id, connector_id, integration_id, presence_id, kind, payload,
             dedupe_key, correlation_id, status)
         SELECT $1, COALESCE(i.connector_id, $2::text), $3::uuid, $4, $5, $6, $7, $8, 'pending'
           FROM (SELECT 1) x
           LEFT JOIN channel_integrations i ON i.id = $3::uuid
          WHERE COALESCE(i.connector_id, $2::text) IS NOT NULL
         ON CONFLICT (dedupe_key) DO NOTHING
         RETURNING id, connector_id",
    )
    .bind(n.id)
    .bind(n.connector_id)
    .bind(n.integration_id)
    .bind(n.presence_id)
    .bind(n.kind)
    .bind(n.payload)
    .bind(n.dedupe_key)
    .bind(n.correlation_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((id, c)) = row {
        return Ok(Some((id, c, true)));
    }
    let Some(key) = n.dedupe_key else {
        return Ok(None);
    };
    let existing: Option<(Uuid, String)> =
        sqlx::query_as("SELECT id, connector_id FROM channel_ops WHERE dedupe_key = $1")
            .bind(key)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(existing.map(|(id, c)| (id, c, false)))
}

pub async fn get<'e, E: PgExecutor<'e>>(exec: E, id: Uuid) -> Result<Option<OpRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM channel_ops WHERE id=$1"
    )))
    .bind(id)
    .fetch_optional(exec)
    .await?)
}

/// An op as handed to a connector.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Claimed {
    pub id: Uuid,
    pub kind: String,
    pub integration_id: Option<Uuid>,
    pub presence_id: Option<Uuid>,
    pub attempts: i32,
    pub payload: serde_json::Value,
    /// A previous claim's lease lapsed: the platform call may already have happened.
    pub was_leased: bool,
    /// Self-contained `presence.deprovision` only: the sealed credential copy (internal; the
    /// caller opens it and must not hand the reference out).
    pub credentials_ref: Option<String>,
    /// Self-contained `presence.deprovision` only: the org the copy was sealed for.
    pub org_id: Option<Uuid>,
    /// (P4-UTOK) The op acts with a person's token: a `user_token.verify`, or a `message.post`
    /// whose sender is a `user_token`. Its internal keys are stripped from `payload`.
    pub user_op: bool,
    /// (P4-UTOK) The sealed per-op copy of the person's token (internal; `None` when revoked).
    pub user_credential_ref: Option<String>,
    /// (P4-UTOK) The org the copy was sealed for.
    pub user_org_id: Option<Uuid>,
    /// (P4-UTOK) `sender.user_token` of a send.
    pub user_token_id: Option<String>,
    /// (P4-UTOK) The send's internal audit data (`user_meta`: agent, conversation, approval); the
    /// agent is the one whose grant the send rides on.
    pub user_meta: Option<serde_json::Value>,
    /// The claim did **not** take this op: its agent is gone or not served, so the same
    /// statement settled it `dropped` ([`NOT_SERVED`]). It must not reach the connector.
    pub not_served: bool,
}

/// The internal payload key of an op that speaks **for an agent** (its answers, cards,
/// narration, tool posts) on an instance integration; a claim never hands it to the connector.
pub const SPEAKS_FOR: &str = "speaks_for";

/// The internal payload key of an op **held** until its space has been asked about: a post of a
/// turn nothing in that space started (docs/13 §5.15). It lists the agents the space must be
/// open for. No claim takes a
/// held op; [`release_held`] removes the key, [`drop_closed`] settles the op unsent.
pub const SPACE_CHECK: &str = "space_check";

/// The `error_code` of an op dropped because its space is closed for the agent.
pub const SPACE_CLOSED: &str = "space_closed";

/// An op waiting for the question about its space.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Held {
    pub id: Uuid,
    pub integration_id: Uuid,
    pub payload: serde_json::Value,
}

/// The held ops of a connector's integrations, oldest first.
pub async fn held<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: &str,
    limit: i64,
) -> Result<Vec<Held>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, integration_id, payload FROM channel_ops
          WHERE connector_id = $1 AND status = 'pending' AND integration_id IS NOT NULL
            AND payload ? $2
          ORDER BY created_at, id LIMIT $3",
    )
    .bind(connector_id)
    .bind(SPACE_CHECK)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// The `error_code` of an op dropped because it waited too long for the answer.
pub const SPACE_UNKNOWN: &str = "space_unknown";

/// The space is open: these ops can be claimed, all at once. One older than `max_age_secs` is
/// not released, however late the answer ([`drop_stale`] settles it). Returns how many were.
pub async fn release_held<'e, E: PgExecutor<'e>>(
    exec: E,
    ids: &[Uuid],
    max_age_secs: f64,
) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "UPDATE channel_ops SET payload = payload - $2, updated_at = now()
          WHERE id = ANY($1) AND status = 'pending' AND payload ? $2
            AND created_at > now() - make_interval(secs => $3)",
    )
    .bind(ids)
    .bind(SPACE_CHECK)
    .bind(max_age_secs)
    .execute(exec)
    .await?
    .rows_affected())
}

/// Gives up on the ops held longer than `max_age_secs`: dropped unsent as [`SPACE_UNKNOWN`].
/// Returns how many.
pub async fn drop_stale<'e, E: PgExecutor<'e>>(exec: E, max_age_secs: f64) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "UPDATE channel_ops SET status = 'dropped', error_code = $2, completed_at = now(),
                payload = payload - $1, updated_at = now()
          WHERE status = 'pending' AND payload ? $1
            AND created_at <= now() - make_interval(secs => $3)",
    )
    .bind(SPACE_CHECK)
    .bind(SPACE_UNKNOWN)
    .bind(max_age_secs)
    .execute(exec)
    .await?
    .rows_affected())
}

/// The space is closed: these ops are never sent.
pub async fn drop_closed<'e, E: PgExecutor<'e>>(exec: E, ids: &[Uuid]) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "UPDATE channel_ops SET status = 'dropped', error_code = $3, completed_at = now(),
                payload = payload - $2, updated_at = now()
          WHERE id = ANY($1) AND status = 'pending' AND payload ? $2",
    )
    .bind(ids)
    .bind(SPACE_CHECK)
    .bind(SPACE_CLOSED)
    .execute(exec)
    .await?
    .rows_affected())
}

/// The `error_code` of an op dropped because the integration does not serve the agent's
/// organization.
pub const NOT_SERVED: &str = "integration_not_served";

/// The `result` of a dropped op: why it never went out.
const NOT_SERVED_RESULT: &str = "jsonb_build_object('error', jsonb_build_object(
    'code', 'integration_not_served',
    'message', 'the platform connection does not serve the agent''s organization'))";

/// SQL form of "the op of row alias `o` would show something on the platform for an agent that
/// is gone, or whose organization its integration does not serve". The agent is the one the op
/// speaks for ([`SPEAKS_FOR`], or a person's send's `user_meta`); an op that names none is the
/// platform's own. Removals (a reaction, a status, a deleted message) are never held back.
/// Never `NULL`.
fn unreachable_speaker_sql(o: &str) -> String {
    let speaker =
        format!("COALESCE({o}.payload->>'{SPEAKS_FOR}', {o}.payload->'user_meta'->>'agent_id')");
    format!(
        "({o}.integration_id IS NOT NULL
          AND {o}.kind IN ('message.post', 'message.update', 'reaction.add', 'status.set')
          AND {speaker} IS NOT NULL
          AND NOT EXISTS (SELECT 1 FROM agents sa, channel_integrations si
               WHERE sa.id = {speaker}::uuid AND si.id = {o}.integration_id AND {served}))",
        served = crate::repo::channel_integrations::served_sql("si", "sa.org_id"),
    )
}

/// (13 §5.14 *Not served*) Settle, as `dropped` with [`NOT_SERVED`], every op not yet in a
/// connector's hands that [`unreachable_speaker_sql`] holds: the agent is deleted or its
/// organization is not served. Run where that happens; a [`claim`] settles whatever was queued
/// after. `integration` narrows the pass. Returns the ops settled; the caller wakes their
/// correlated waiters.
pub async fn drop_unserved(
    conn: &mut PgConnection,
    integration: Option<Uuid>,
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "UPDATE channel_ops o
            SET status = 'dropped', error_code = $2, completed_at = now(), lease_until = NULL,
                updated_at = now(), result = {NOT_SERVED_RESULT}
          WHERE ($1::uuid IS NULL OR o.integration_id = $1)
            AND (o.status = 'pending' OR (o.status = 'claimed' AND o.lease_until < now()))
            AND {unreachable}
        RETURNING o.id",
        unreachable = unreachable_speaker_sql("o"),
    )))
    .bind(integration)
    .bind(NOT_SERVED)
    .fetch_all(conn)
    .await?)
}

/// `SKIP LOCKED` claim of up to `max` due ops of `connector_id` that `replica` may run: ops of
/// integrations it owns, or without an integration. Also takes over `claimed` ops whose lease
/// lapsed. A non-null `lease_until` on the old row (lapsed claim, possibly already reset to
/// `pending` by the sweeper) marks `was_leased`. `presence.deprovision` ops are limited by
/// `deprovision_window_secs` from their creation instead of `max_attempts`; their internal
/// payload keys are stripped from `payload` and returned separately. A due op whose speaking
/// agent is gone or not served is settled instead of claimed, in this one statement, and comes
/// back marked [`Claimed::not_served`].
pub async fn claim<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: &str,
    replica: Uuid,
    max: i64,
    lease_secs: f64,
    max_attempts: i32,
    deprovision_window_secs: f64,
) -> Result<Vec<Claimed>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH c AS (
             SELECT o.id, (o.lease_until IS NOT NULL) AS was_leased,
                    {unreachable} AS not_served
               FROM channel_ops o
              WHERE o.connector_id = $1
                AND (CASE WHEN o.kind = 'presence.deprovision'
                          THEN o.created_at + make_interval(secs => $6) > now()
                          ELSE o.attempts < $5 END)
                AND ((o.status='pending' AND o.not_before <= now())
                     OR (o.status='claimed' AND o.lease_until < now()))
                -- held until its space has been asked about
                AND NOT (o.payload ? '{SPACE_CHECK}')
                AND (o.integration_id IS NULL OR EXISTS (
                        SELECT 1 FROM channel_integrations i
                         WHERE i.id = o.integration_id AND i.owner_replica_id = $2))
                -- (FIX-158) a reaction is never removed while its add is still queued or running
                AND NOT (o.kind = 'reaction.remove' AND EXISTS (
                        SELECT 1 FROM channel_ops a
                         WHERE a.kind = 'reaction.add' AND a.status IN ('pending', 'claimed')
                           AND a.integration_id IS NOT DISTINCT FROM o.integration_id
                           AND a.payload->>'space_ref' = o.payload->>'space_ref'
                           AND a.payload->>'message_ref' = o.payload->>'message_ref'
                           AND a.created_at <= o.created_at))
              ORDER BY o.not_before, o.id LIMIT $3
                FOR UPDATE OF o SKIP LOCKED)
         UPDATE channel_ops o
            SET status = CASE WHEN c.not_served THEN 'dropped' ELSE 'claimed' END,
                lease_until = CASE WHEN c.not_served THEN NULL
                                   ELSE now() + make_interval(secs => $4) END,
                claimed_by_replica = CASE WHEN c.not_served THEN o.claimed_by_replica
                                          ELSE $2 END,
                attempts = o.attempts + CASE WHEN c.not_served THEN 0 ELSE 1 END,
                error_code = CASE WHEN c.not_served THEN $7 ELSE o.error_code END,
                result = CASE WHEN c.not_served THEN {NOT_SERVED_RESULT} ELSE o.result END,
                completed_at = CASE WHEN c.not_served THEN now() ELSE o.completed_at END,
                updated_at = now()
           FROM c WHERE o.id = c.id
       RETURNING o.id, o.kind, o.integration_id, o.presence_id, o.attempts, c.was_leased,
                 c.not_served,
                 CASE WHEN o.kind = 'presence.deprovision'
                      THEN o.payload - 'credentials_ref' - 'org_id'
                      WHEN jsonb_typeof(o.payload) = 'object'
                      THEN o.payload - 'user_credential_ref' - 'user_org_id' - 'user_meta'
                           - 'speaks_for'
                      ELSE o.payload
                 END AS payload,
                 CASE WHEN o.kind = 'presence.deprovision'
                      THEN o.payload->>'credentials_ref' END AS credentials_ref,
                 CASE WHEN o.kind = 'presence.deprovision'
                      THEN (o.payload->>'org_id')::uuid END AS org_id,
                 COALESCE(o.kind = 'user_token.verify' OR o.payload ? 'user_credential_ref'
                  OR (jsonb_typeof(o.payload->'sender') = 'object'
                      AND o.payload->'sender' ? 'user_token'), false) AS user_op,
                 o.payload->>'user_credential_ref' AS user_credential_ref,
                 (o.payload->>'user_org_id')::uuid AS user_org_id,
                 o.payload->'sender'->>'user_token' AS user_token_id,
                 o.payload->'user_meta' AS user_meta",
        unreachable = unreachable_speaker_sql("o"),
    )))
    .bind(connector_id)
    .bind(replica)
    .bind(max)
    .bind(lease_secs)
    .bind(max_attempts)
    .bind(deprovision_window_secs)
    .bind(NOT_SERVED)
    .fetch_all(exec)
    .await?)
}

/// Whether a `presence.deprovision` op is still inside its retry window (from its creation).
pub async fn deprovision_window_open<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    window_secs: f64,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT created_at + make_interval(secs => $2) > now() FROM channel_ops WHERE id = $1",
    )
    .bind(id)
    .bind(window_secs)
    .fetch_optional(exec)
    .await?
    .unwrap_or(false))
}

/// A self-contained deprovision op that ended (or never started) without a clean discard.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DeprovisionEnd {
    pub id: Uuid,
    pub connector_id: String,
    /// Full payload (with the internal keys); never log.
    pub payload: serde_json::Value,
}

impl DeprovisionEnd {
    pub fn credentials_ref(&self) -> Option<&str> {
        self.payload.get("credentials_ref").and_then(|v| v.as_str())
    }

    pub fn org_id(&self) -> Option<Uuid> {
        self.payload
            .get("org_id")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
    }
}

/// `pending` (or lapsed `claimed`) deprovision ops past `window_secs` from creation become
/// `failed` / `unavailable`. The sealed copy stays until the caller discards it.
pub async fn expire_deprovision(
    conn: &mut PgConnection,
    window_secs: f64,
) -> Result<Vec<DeprovisionEnd>, DbError> {
    Ok(sqlx::query_as(
        "UPDATE channel_ops o
            SET status = 'failed', error_code = 'unavailable', completed_at = now(),
                lease_until = NULL, updated_at = now(),
                result = '{\"error\":{\"code\":\"unavailable\",\"message\":\"retry window exhausted\"}}'::jsonb
           FROM (SELECT id FROM channel_ops
                  WHERE kind = 'presence.deprovision'
                    AND created_at + make_interval(secs => $1) <= now()
                    AND (status = 'pending' OR (status = 'claimed' AND lease_until < now()))
                  ORDER BY created_at LIMIT 200 FOR UPDATE SKIP LOCKED) s
          WHERE o.id = s.id
      RETURNING o.id, o.connector_id, o.payload",
    )
    .bind(window_secs)
    .fetch_all(conn)
    .await?)
}

/// Finished deprovision ops whose sealed copy is still referenced (a discard failed or never ran).
pub async fn finished_with_copy<'e, E: PgExecutor<'e>>(
    exec: E,
    limit: i64,
) -> Result<Vec<DeprovisionEnd>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, connector_id, payload FROM channel_ops
          WHERE kind = 'presence.deprovision' AND status IN ('done','failed','dropped')
            AND payload->>'credentials_ref' IS NOT NULL
          ORDER BY updated_at LIMIT $1",
    )
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// Replace the sealed reference with JSON `null` once its copy was discarded.
pub async fn clear_credentials_ref<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE channel_ops SET payload = jsonb_set(payload, '{credentials_ref}', 'null'::jsonb),
                updated_at = now()
          WHERE id = $1 AND kind = 'presence.deprovision'",
    )
    .bind(id)
    .execute(exec)
    .await?;
    Ok(())
}

/// (P4-UTOK) A finished op whose per-op copy of a person's token is still referenced.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UserCopyEnd {
    pub id: Uuid,
    pub sealed: String,
    pub org_id: Option<Uuid>,
}

/// Finished ops (`done`, `failed`, `dropped`) whose per-op token copy was not discarded yet
/// (a discard failed or never ran); the sweep retries them.
pub async fn finished_with_user_copy<'e, E: PgExecutor<'e>>(
    exec: E,
    limit: i64,
) -> Result<Vec<UserCopyEnd>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, payload->>'user_credential_ref' AS sealed,
                (payload->>'user_org_id')::uuid AS org_id
           FROM channel_ops
          WHERE status IN ('done','failed','dropped') AND payload->>'user_credential_ref' IS NOT NULL
          ORDER BY updated_at LIMIT $1",
    )
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// Replace the per-op token reference with JSON `null` once its copy was discarded.
pub async fn clear_user_copy_ref<'e, E: PgExecutor<'e>>(exec: E, id: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE channel_ops SET payload = jsonb_set(payload, '{user_credential_ref}', 'null'::jsonb),
                updated_at = now()
          WHERE id = $1 AND payload ? 'user_credential_ref'",
    )
    .bind(id)
    .execute(exec)
    .await?;
    Ok(())
}

/// Lock an op of `connector_id` for a result transition.
pub async fn lock(
    conn: &mut PgConnection,
    id: Uuid,
    connector_id: &str,
) -> Result<Option<OpRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM channel_ops WHERE id=$1 AND connector_id=$2 FOR UPDATE"
    )))
    .bind(id)
    .bind(connector_id)
    .fetch_optional(conn)
    .await?)
}

/// Terminal transition (`done` | `failed` | `dropped`).
pub async fn finish<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    status: &str,
    result: Option<&serde_json::Value>,
    error_code: Option<&str>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE channel_ops SET status=$2, result=$3, error_code=$4, completed_at=now(),
                lease_until=NULL, updated_at=now() WHERE id=$1",
    )
    .bind(id)
    .bind(status)
    .bind(result)
    .bind(error_code)
    .execute(exec)
    .await?;
    Ok(())
}

/// Back to `pending` after a definitive (not-sent) answer: lease and claimant cleared,
/// `not_before` moved by `delay_secs`, one attempt refunded when `refund`.
pub async fn reschedule<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    delay_secs: f64,
    refund: bool,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE channel_ops SET status='pending', lease_until=NULL, claimed_by_replica=NULL,
                not_before = now() + make_interval(secs => $2),
                attempts = CASE WHEN $3 THEN GREATEST(attempts - 1, 0) ELSE attempts END,
                updated_at=now() WHERE id=$1",
    )
    .bind(id)
    .bind(delay_secs)
    .bind(refund)
    .execute(exec)
    .await?;
    Ok(())
}

/// Lapsed `claimed` ops go back to `pending` (the lease stays set so the next claim reports
/// `maybe_sent`), or `failed` once `max_attempts` claims are used. Returns
/// `(id, connector_id, new_status)`.
pub async fn sweep_lapsed(
    conn: &mut PgConnection,
    max_attempts: i32,
) -> Result<Vec<(Uuid, String, String)>, DbError> {
    Ok(sqlx::query_as(
        "UPDATE channel_ops o
            SET status = CASE WHEN o.attempts >= $1 AND o.kind <> 'presence.deprovision'
                              THEN 'failed' ELSE 'pending' END,
                error_code = CASE WHEN o.attempts >= $1 AND o.kind <> 'presence.deprovision'
                                  THEN 'unavailable' END,
                result = CASE WHEN o.attempts >= $1 AND o.kind <> 'presence.deprovision' THEN
                    '{\"error\":{\"code\":\"unavailable\",\"message\":\"lease lapsed; attempts exhausted\"}}'::jsonb END,
                completed_at = CASE WHEN o.attempts >= $1 AND o.kind <> 'presence.deprovision'
                                    THEN now() END,
                updated_at = now()
           FROM (SELECT id FROM channel_ops WHERE status='claimed' AND lease_until < now()
                  ORDER BY lease_until LIMIT 500 FOR UPDATE SKIP LOCKED) s
          WHERE o.id = s.id
      RETURNING o.id, o.connector_id, o.status",
    )
    .bind(max_attempts)
    .fetch_all(conn)
    .await?)
}

/// (C-1181) Renames an op's dedupe key: a "Working…" placeholder that became the answer stops
/// being a receipt, so nothing clears (deletes) it.
pub async fn set_dedupe_key<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    key: &str,
) -> Result<(), DbError> {
    sqlx::query("UPDATE channel_ops SET dedupe_key=$2, updated_at=now() WHERE id=$1")
        .bind(id)
        .bind(key)
        .execute(exec)
        .await?;
    Ok(())
}

/// Cancel a still-`pending` op (a correlated caller gave up).
pub async fn drop_pending<'e, E: PgExecutor<'e>>(exec: E, id: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE channel_ops SET status='dropped', completed_at=now(), updated_at=now()
          WHERE id=$1 AND status='pending'",
    )
    .bind(id)
    .execute(exec)
    .await?
    .rows_affected()
        == 1)
}

/// A `message.post` op of `connector_id` claimed by `replica` that references the attachment.
pub async fn claimed_post_references<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: &str,
    replica: Uuid,
    attachment_id: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM channel_ops
          WHERE connector_id=$1 AND kind='message.post' AND status='claimed'
            AND claimed_by_replica=$2
            AND payload->'files' @> jsonb_build_array(jsonb_build_object('attachment_id', $3::text)))",
    )
    .bind(connector_id)
    .bind(replica)
    .bind(attachment_id.to_string())
    .fetch_one(exec)
    .await?)
}

/// Presence -> `disabled` with a reason.
pub async fn disable_presence<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    reason: &str,
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE channel_presences SET status='disabled', status_reason=$2, updated_at=now()
          WHERE id=$1",
    )
    .bind(id)
    .bind(reason)
    .execute(exec)
    .await?
    .rows_affected()
        == 1)
}

/// Record the attachment a `file.fetch` op produced (private payload keys `_attachment_id`,
/// `_attachment_sha256`). Call under the op's row lock.
pub async fn record_upload<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    attachment_id: Uuid,
    sha256: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE channel_ops SET payload = payload || jsonb_build_object(
             '_attachment_id', $2::text, '_attachment_sha256', $3::text), updated_at=now()
          WHERE id=$1",
    )
    .bind(id)
    .bind(attachment_id.to_string())
    .bind(sha256)
    .execute(exec)
    .await?;
    Ok(())
}

/// Blank the payload of finished `credentials.validate` ops of a connector so the plaintext
/// credentials sent for validation do not stay at rest. Idempotent; unfinished ops are untouched.
pub async fn scrub_validate_payloads<'e, E: PgExecutor<'e>>(
    exec: E,
    connector_id: &str,
) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "UPDATE channel_ops SET payload='{}'::jsonb, updated_at=now()
          WHERE connector_id=$1 AND kind='credentials.validate'
            AND status IN ('done','failed','dropped') AND payload <> '{}'::jsonb",
    )
    .bind(connector_id)
    .execute(exec)
    .await?
    .rows_affected())
}

/// The op queued under a dedupe key.
pub async fn by_dedupe_key<'e, E: PgExecutor<'e>>(
    exec: E,
    key: &str,
) -> Result<Option<OpRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM channel_ops WHERE dedupe_key=$1"
    )))
    .bind(key)
    .fetch_optional(exec)
    .await?)
}

/// (P4-NARR, C-849) A narration-card update that a `rate_limited` answer drops instead of
/// retrying: dedupe key `narr:<turn>:<seq>`; the post (`narr:<turn>`) and the collapse
/// (`narr:<turn>:end`) are retried like any op.
pub async fn is_droppable_narration_update<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT coalesce(dedupe_key ~ '^narr:[0-9a-f-]{36}:[0-9]+$', false)
           FROM channel_ops WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(exec)
    .await?
    .unwrap_or(false))
}

/// A chat receipt (👀 reaction, native status or "Working…" placeholder) that has not been
/// removed yet, with the thread link its message came in through (FIX-158, D-319).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OpenReceipt {
    pub event_id: String,
    pub conversation_id: Uuid,
    pub thread_link_id: Uuid,
}

/// Open receipts of the last three days whose message's turn is no longer being worked on
/// (`done`/`failed`/`aborted`/`joined`/`promoted`): a `receipt:<event>` (or `placeholder:<event>`)
/// op that was or may still be delivered, with no `receipt-clear:` / `placeholder-clear:` op.
/// `link` limits them to one thread link; `older_than_secs` to receipts at least that old.
pub async fn open_receipts<'e, E: PgExecutor<'e>>(
    exec: E,
    link: Option<Uuid>,
    older_than_secs: Option<f64>,
    limit: i64,
) -> Result<Vec<OpenReceipt>, DbError> {
    Ok(sqlx::query_as(
        "WITH r0 AS (
             SELECT substr(dedupe_key, CASE WHEN dedupe_key LIKE 'receipt:%' THEN 9 ELSE 13 END) AS ev
               FROM channel_ops
              WHERE (dedupe_key LIKE 'receipt:%' OR dedupe_key LIKE 'placeholder:%')
                AND status IN ('pending', 'claimed', 'done')
                AND NOT (dedupe_key LIKE 'placeholder:%' AND status = 'done'
                         AND result->>'shown_as' IS NOT NULL)
                AND created_at > now() - interval '3 days'
                AND ($2::float8 IS NULL OR created_at < now() - make_interval(secs => $2))),
         r AS (
             SELECT ev FROM r0
              WHERE NOT EXISTS (SELECT 1 FROM channel_ops c
                                 WHERE c.dedupe_key IN ('receipt-clear:' || r0.ev,
                                                        'placeholder-clear:' || r0.ev)))
         SELECT DISTINCT r.ev AS event_id, t.conversation_id,
                (t.door->>'thread_link_id')::uuid AS thread_link_id
           FROM r JOIN turns t ON t.source_event_id = r.ev
          WHERE t.door->>'thread_link_id' IS NOT NULL
            AND ($1::uuid IS NULL OR t.door->>'thread_link_id' = $1::text)
            AND t.status NOT IN ('queued', 'dispatched', 'running', 'joining')
          LIMIT $3",
    )
    .bind(link)
    .bind(older_than_secs)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// Is there work in `conversation` that will post to its thread later: an armed watch, a pending
/// action approval or gateway hold (of `turn` when given, else of the conversation), a `joining`
/// follow-up, or a `queued`/`dispatched`/`running` turn other than `turn`?
pub async fn follow_on_pending<'e, E: PgExecutor<'e>>(
    exec: E,
    conversation: Uuid,
    turn: Option<Uuid>,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM watches w
                         WHERE w.conversation_id = $1 AND w.status = 'armed')
             OR EXISTS (SELECT 1 FROM action_approvals a
                         WHERE a.conversation_id = $1 AND a.status = 'pending'
                           AND ($2::uuid IS NULL OR a.turn_id = $2))
             OR EXISTS (SELECT 1 FROM approvals g
                         WHERE g.conversation_id = $1 AND g.status = 'pending'
                           AND ($2::uuid IS NULL OR g.turn_id = $2))
             OR EXISTS (SELECT 1 FROM turns t
                         WHERE t.conversation_id = $1
                           AND ($2::uuid IS NULL OR t.id <> $2)
                           AND t.status IN ('queued', 'dispatched', 'running', 'joining'))",
    )
    .bind(conversation)
    .bind(turn)
    .fetch_one(exec)
    .await?)
}

/// Has `conversation` had no active turn and no turn created or finished in the last `secs`?
pub async fn conversation_quiet<'e, E: PgExecutor<'e>>(
    exec: E,
    conversation: Uuid,
    secs: f64,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM turns t
                             WHERE t.conversation_id = $1
                               AND (t.status IN ('queued', 'dispatched', 'running', 'joining')
                                    OR coalesce(t.finished_at, t.created_at)
                                       > now() - make_interval(secs => $2)))",
    )
    .bind(conversation)
    .bind(secs)
    .fetch_one(exec)
    .await?)
}
