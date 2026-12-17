//! Outbound operation engine (docs/13 §4, §4.2; BE-071): `POST /ops/claim` (leased,
//! `SKIP LOCKED`, long-polling on `aurora_ops`), `POST /ops/results` (neutral error-code table),
//! the enqueue API for other domains, correlated calls and the lease-lapse sweeper.
//!
//! Decisions:
//! * `maybe_sent` is derived from the old row's `lease_until` (a lapsed claim leaves it set,
//!   whether or not the sweeper already moved the op back to `pending`); definitive answers
//!   that put an op back to `pending` clear it;
//! * only the claiming replica may report (403 otherwise, 404 for an unknown op); a repeated
//!   result for an op that already finished is an idempotent no-op;
//! * within one `results` batch every item is applied independently; the first failure is
//!   returned after the rest were processed;
//! * claim, events, files and link-start require an `active` connector; results do not (in-flight
//!   work may still finish after a manifest-widening re-registration);
//! * a correlated caller that gives up drops its op if it is still `pending`.

use super::auth::ConnectorCtx;
use super::bus::Msg;
use crate::app::AppState;
use crate::http::json::Json;
use aurora_core::ApiError;
use aurora_core::limits::{
    CONNECTOR_OPS_WAIT, DEPROVISION_RETRY_WINDOW, OP_BACKOFF_INITIAL, OP_BACKOFF_MAX, OP_LEASE,
    OP_MAX_ATTEMPTS,
};
use aurora_db::DbError;
use aurora_db::bus::Channel;
use aurora_db::repo::channel_integrations as integrations;
use aurora_db::repo::channel_ops::{self as ops, InsertOp};
use aurora_protocol::common::Validate;
use aurora_protocol::connector::{
    ClaimRequest, ClaimResponse, OkResponse, OpKind, OpResult, Operation, Outcome, ResultsRequest,
};
use axum::extract::State;
use axum::routing::post;
use http::StatusCode;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::Duration;
use tokio::time::Instant;
use utoipa_axum::router::OpenApiRouter;
use uuid::Uuid;

/// Default `retry_after_secs` of a `rate_limited` answer.
const RATE_LIMIT_DEFAULT_SECS: u32 = 30;
/// Cap on a connector-supplied `retry_after_secs`.
const RATE_LIMIT_MAX_SECS: u32 = 24 * 3600;
/// Wait of a correlated call (`file.fetch`: [`FILE_FETCH_WAIT`]).
pub const CORRELATED_WAIT: Duration = Duration::from_secs(10);
pub const FILE_FETCH_WAIT: Duration = Duration::from_secs(30);
/// Re-read interval while waiting (notifications are only hints).
const POLL_EVERY: Duration = Duration::from_secs(1);

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .route("/connector/ops/claim", post(claim))
        .route("/connector/ops/results", post(results))
}

/// (C-1181) On a `message.update` that must not be lost: `{ dedupe_key, post }`, the whole
/// `message.post` it stands for. The core's own; a claim never hands it to the connector.
pub const REPOST_KEY: &str = "repost";

/// The edit `id` failed for good: queue the post it stands for, in the caller's transaction. It
/// carries the same `reply_to`, so a connector restricts it as it restricted the message that
/// was to be edited, and refuses it when the message it replies to is gone too.
async fn repost_failed_edit(
    tx: &mut PgConnection,
    id: Uuid,
    integration_id: Option<Uuid>,
    presence_id: Option<Uuid>,
    payload: &Value,
) -> Result<(), ApiError> {
    let Some(repost) = payload.get(REPOST_KEY) else {
        return Ok(());
    };
    let (Some(key), Some(post)) = (
        repost.get("dedupe_key").and_then(Value::as_str),
        repost.get("post"),
    ) else {
        tracing::error!(op_id = %id, "an edit's stored post is unreadable; nothing is posted");
        return Ok(());
    };
    tracing::info!(op_id = %id, "an edit failed; posting its content anew");
    enqueue(
        tx,
        NewOp {
            kind: "message.post".to_owned(),
            connector_id: None,
            integration_id,
            presence_id,
            payload: post.clone(),
            dedupe_key: Some(key.to_owned()),
        },
    )
    .await?;
    Ok(())
}

/// Wait to use for a correlated op of this kind.
pub fn wait_for(kind: &str) -> Duration {
    if kind == "file.fetch" {
        FILE_FETCH_WAIT
    } else {
        CORRELATED_WAIT
    }
}

pub(super) fn require_active(c: &ConnectorCtx) -> Result<(), ApiError> {
    if c.connector.status == "active" {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "connector_not_active",
            "This connector is not active.",
        ))
    }
}

/// `NOTIFY` on the caller's connection (delivered on commit inside a transaction).
pub(super) async fn notify(
    conn: &mut PgConnection,
    channel: Channel,
    payload: &Value,
) -> Result<(), ApiError> {
    aurora_db::bus::notify(conn, channel, payload)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))
}

/// Wake the connector's claim long-poll: ops of it became claimable without being enqueued.
pub(crate) async fn wake(conn: &mut PgConnection, connector: &str) -> Result<(), ApiError> {
    notify(conn, Channel::Ops, &json!({"connector": connector})).await
}

/// Drop the queued ops of agents that are gone or whose organization their integration no
/// longer serves ([`ops::drop_unserved`]) and wake whoever waits for one. Call in the
/// transaction that stops serving or deletes: with `integration` for a change of who is
/// served, with `None` after deleting agents.
pub async fn drop_unserved(
    conn: &mut PgConnection,
    integration: Option<Uuid>,
) -> Result<(), ApiError> {
    for id in ops::drop_unserved(conn, integration).await? {
        settled_not_served(conn, id).await?;
    }
    Ok(())
}

async fn settled_not_served(conn: &mut PgConnection, id: Uuid) -> Result<(), ApiError> {
    tracing::info!(op_id = %id, reason = ops::NOT_SERVED, "operation dropped");
    notify_op_result(conn, id).await
}

/// Tell correlated waiters that op `id` reached a terminal state.
pub async fn notify_op_result(conn: &mut PgConnection, id: Uuid) -> Result<(), ApiError> {
    notify(conn, Channel::OpResult, &json!({"op_id": id})).await
}

pub(super) fn invalid(e: impl std::fmt::Display) -> ApiError {
    ApiError::invalid_request(e.to_string(), vec![])
}

// ------------------------------------------------------------------ enqueue API

/// An operation to queue for a connector.
#[derive(Debug, Clone)]
pub struct NewOp {
    pub kind: String,
    /// Needed when `integration_id` is `None` (e.g. `credentials.validate` for a new
    /// integration); ignored otherwise (the integration's connector is used).
    pub connector_id: Option<String>,
    pub integration_id: Option<Uuid>,
    pub presence_id: Option<Uuid>,
    pub payload: Value,
    /// A second enqueue with the same key returns the first op.
    pub dedupe_key: Option<String>,
}

/// Queue `op` in the caller's transaction and `NOTIFY aurora_ops` (delivered on commit).
/// Returns the op id (the existing one when `dedupe_key` already exists).
pub async fn enqueue(tx: &mut PgConnection, op: NewOp) -> Result<Uuid, ApiError> {
    enqueue_with(tx, Uuid::now_v7(), op, None).await
}

/// As [`enqueue`] with a caller-chosen op id (the self-contained deprovision copy is sealed
/// under it before the op exists). A second enqueue under the same `dedupe_key` returns the
/// first op's id, so callers compare it with `id`.
pub async fn enqueue_with_id(tx: &mut PgConnection, id: Uuid, op: NewOp) -> Result<Uuid, ApiError> {
    enqueue_with(tx, id, op, None).await
}

async fn enqueue_with(
    tx: &mut PgConnection,
    id: Uuid,
    op: NewOp,
    correlation_id: Option<Uuid>,
) -> Result<Uuid, ApiError> {
    // Every `message.post` carries its op id as the invisible marker (docs/13 §4.2).
    let mut payload = op.payload.clone();
    if op.kind == "message.post"
        && let Some(o) = payload.as_object_mut()
    {
        o.insert("op_marker".to_owned(), json!(id));
    }
    let ins = ops::insert(
        tx,
        &InsertOp {
            id,
            connector_id: op.connector_id.as_deref(),
            integration_id: op.integration_id,
            presence_id: op.presence_id,
            kind: &op.kind,
            payload: &payload,
            dedupe_key: op.dedupe_key.as_deref(),
            correlation_id,
        },
    )
    .await?;
    let (id, connector, inserted) = ins.ok_or_else(|| {
        ApiError::invalid_request("An operation needs a connector or an integration.", vec![])
    })?;
    if inserted {
        notify(&mut *tx, Channel::Ops, &json!({"connector": connector})).await?;
    }
    Ok(id)
}

/// Why a correlated call did not produce a result.
#[derive(Debug, Clone, PartialEq)]
pub enum CorrelatedError {
    /// No answer in time (or the bus is down): `connector_unavailable`.
    Unavailable,
    /// The connector answered with a definitive error (`failed` / `dropped`).
    Failed { code: String, message: String },
}

impl From<CorrelatedError> for ApiError {
    fn from(e: CorrelatedError) -> Self {
        match e {
            CorrelatedError::Unavailable => ApiError::unavailable(
                "connector_unavailable",
                "The connector did not answer in time.",
            ),
            CorrelatedError::Failed { code, message } => {
                ApiError::new(StatusCode::BAD_GATEWAY, "connector_error", message)
                    .with_details(json!({"connector_code": code}))
            }
        }
    }
}

/// Queue `op` with a `correlation_id` and wait up to `timeout` (see [`wait_for`]) for its
/// result on `aurora_op_result`. A still-`pending` op is dropped when the wait times out.
pub async fn call_correlated(
    state: &AppState,
    op: NewOp,
    timeout: Duration,
) -> Result<Value, CorrelatedError> {
    call_correlated_with_id(state, Uuid::now_v7(), op, timeout).await
}

/// As [`call_correlated`] with a caller-chosen op id (a person's token copy is sealed under it
/// before the op exists, P4-UTOK).
pub async fn call_correlated_with_id(
    state: &AppState,
    op_id: Uuid,
    op: NewOp,
    timeout: Duration,
) -> Result<Value, CorrelatedError> {
    // Subscribe before inserting so the result notification cannot be missed.
    let mut rx = state
        .connector_bus
        .subscribe(&state.pool)
        .await
        .map_err(|_| CorrelatedError::Unavailable)?;
    let correlation = Uuid::now_v7();
    let id = async {
        let mut tx = state.pool.begin().await.map_err(DbError::from)?;
        let id = enqueue_with(&mut tx, op_id, op, Some(correlation)).await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok::<_, ApiError>(id)
    }
    .await
    .map_err(|e| {
        tracing::error!(error = %e.message(), "correlated op not queued");
        CorrelatedError::Unavailable
    })?;
    let deadline = Instant::now() + timeout;
    loop {
        match ops::get(&state.pool, id).await {
            Ok(Some(row)) => match row.status.as_str() {
                "done" => return Ok(row.result.unwrap_or(Value::Null)),
                "failed" | "dropped" => {
                    let message = row
                        .result
                        .as_ref()
                        .and_then(|r| r.pointer("/error/message"))
                        .and_then(Value::as_str)
                        .unwrap_or("The operation failed.")
                        .to_owned();
                    return Err(CorrelatedError::Failed {
                        code: row.error_code.unwrap_or_else(|| row.status.clone()),
                        message,
                    });
                }
                _ => {}
            },
            Ok(None) => return Err(CorrelatedError::Unavailable),
            Err(e) => tracing::warn!(error = %e, "correlated op read failed"),
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            if let Err(e) = ops::drop_pending(&state.pool, id).await {
                tracing::warn!(error = %e, "abandoned correlated op not dropped");
            }
            return Err(CorrelatedError::Unavailable);
        }
        // Wake on the matching notification, any resync, or the poll interval.
        let _ = tokio::time::timeout(left.min(POLL_EVERY), async {
            loop {
                match rx.recv().await {
                    Ok(Msg::OpResult { op_id }) if op_id == id => break,
                    Ok(Msg::OpResult { .. } | Msg::Ops { .. } | Msg::Inbox | Msg::Assignments) => {}
                    Ok(Msg::Resync) | Err(_) => break,
                }
            }
        })
        .await;
    }
}

// ------------------------------------------------------------------------ claim

/// The decrypted credentials of a claimed `presence.deprovision` op. `Ok(None)` for every other
/// op (and for a legacy deprovision that never had a copy); `Err(())` when the copy exists but
/// cannot be opened right now.
async fn open_deprovision_copy(s: &AppState, r: &ops::Claimed) -> Result<Option<Value>, ()> {
    let Some(sealed) = r.credentials_ref.as_deref() else {
        return Ok(None);
    };
    let (Some(org), Ok(sealed)) = (r.org_id, sealed.parse::<aurora_secrets::SecretRef>()) else {
        tracing::error!(op_id = %r.id, "deprovision credential copy is malformed; op stays pending");
        return Err(());
    };
    match s
        .vault
        .open(&crate::domains::channels::deprovision::op_seal_ctx(r.id, org), &sealed)
        .await
    {
        Ok(plain) => serde_json::from_slice(plain.expose()).map(Some).map_err(|_| {
            tracing::error!(op_id = %r.id, "deprovision credential copy is unreadable; op stays pending");
        }),
        Err(e) => {
            tracing::warn!(op_id = %r.id, error = %e, "deprovision credential copy not opened; op stays pending");
            Err(())
        }
    }
}

/// The payload of a claimed op: for a presence token check, the sealed copy becomes
/// `credentials: { token }` (or, for pasted presence fields, the fields) and the internal keys
/// are dropped.
async fn open_presence_token(s: &AppState, r: &ops::Claimed) -> Result<Value, ()> {
    use crate::domains::channels::presence_connection::{
        FIELDS_REF, TOKEN_ORG, TOKEN_REF, token_copy_ctx,
    };
    let mut payload = r.payload.clone();
    let key = if payload.get(FIELDS_REF).is_some() {
        FIELDS_REF
    } else {
        TOKEN_REF
    };
    if r.kind != "credentials.validate" || payload.get(key).is_none() {
        return Ok(payload);
    }
    let sealed = payload
        .get(key)
        .and_then(Value::as_str)
        .and_then(|v| v.parse::<aurora_secrets::SecretRef>().ok());
    let org = payload
        .get(TOKEN_ORG)
        .and_then(Value::as_str)
        .and_then(|v| v.parse::<Uuid>().ok());
    let (Some(sealed), Some(org)) = (sealed, org) else {
        return Err(());
    };
    let plain = s
        .vault
        .open(&token_copy_ctx(r.id, org), &sealed)
        .await
        .map_err(|e| {
            tracing::warn!(op_id = %r.id, error = %e, "presence token copy not opened");
        })?;
    let credentials = if key == FIELDS_REF {
        serde_json::from_slice::<Value>(plain.expose()).map_err(|_| ())?
    } else {
        json!({ "token": String::from_utf8(plain.expose().clone()).map_err(|_| ())? })
    };
    if let Some(o) = payload.as_object_mut() {
        o.remove(key);
        o.remove(TOKEN_ORG);
        o.insert("credentials".into(), credentials);
    }
    Ok(payload)
}

async fn claim(
    c: ConnectorCtx,
    State(s): State<AppState>,
    Json(req): Json<ClaimRequest>,
) -> Result<Json<ClaimResponse>, ApiError> {
    req.validate().map_err(invalid)?;
    require_active(&c)?;
    let wait = Duration::from_secs(u64::from(req.wait_secs)).min(CONNECTOR_OPS_WAIT);
    let mut rx = if wait.is_zero() {
        None
    } else {
        Some(s.connector_bus.subscribe(&s.pool).await?)
    };
    let deadline = Instant::now() + wait;
    loop {
        // (13 §5.15) Posts waiting for the question about their space are decided while the
        // connector that would send them is here to answer it.
        crate::domains::channels::space_gate::kick(&s, &c.connector.id);
        let rows = ops::claim(
            &s.pool,
            &c.connector.id,
            c.replica,
            i64::from(req.max),
            OP_LEASE.as_secs_f64(),
            OP_MAX_ATTEMPTS as i32,
            DEPROVISION_RETRY_WINDOW.as_secs_f64(),
        )
        .await?;
        // (13 §5.14 *Not served*) What the claim settled instead of taking never goes out.
        let (dropped, rows): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.not_served);
        if !dropped.is_empty() {
            let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
            for r in &dropped {
                settled_not_served(&mut conn, r.id).await?;
            }
            if rows.is_empty() {
                // They no longer count: there may be deliverable ops behind them.
                continue;
            }
        }
        if !rows.is_empty() {
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                let kind =
                    OpKind::from_wire(&r.kind).map_err(|e| ApiError::internal(e.to_string()))?;
                // (RFE-024, C-363) A self-contained deprovision is never handed out without
                // its credentials: when the copy cannot be opened the op goes back to
                // `pending` (the time counts against its retry window).
                let credentials = match open_deprovision_copy(&s, &r).await {
                    Ok(c) => c,
                    Err(()) => {
                        ops::reschedule(&s.pool, r.id, backoff_secs(r.attempts), true).await?;
                        continue;
                    }
                };
                // (P4-UTOK, C-857) An op that acts with a person's token is handed out only while
                // the token, its grant and the owner's link stand; the copy is opened here.
                let user_credential = if r.user_op {
                    use crate::domains::user_tokens::claim::{Outcome as UserClaim, on_claim};
                    match on_claim(&s, &r).await? {
                        UserClaim::Deliver(token) => Some(token),
                        UserClaim::Refused => continue,
                        UserClaim::Retry => {
                            ops::reschedule(&s.pool, r.id, backoff_secs(r.attempts), true).await?;
                            continue;
                        }
                    }
                } else {
                    None
                };
                // (SEC-176) A presence token travels as a sealed copy: opened only here, into
                // the payload the connector receives; the stored row never holds it.
                let mut payload = match open_presence_token(&s, &r).await {
                    Ok(p) => p,
                    Err(()) => {
                        ops::reschedule(&s.pool, r.id, backoff_secs(r.attempts), true).await?;
                        continue;
                    }
                };
                if let Some(o) = payload.as_object_mut() {
                    o.remove(REPOST_KEY);
                }
                out.push(Operation {
                    op_id: r.id,
                    kind,
                    integration_id: r.integration_id,
                    presence_id: r.presence_id,
                    attempt: u32::try_from(r.attempts).unwrap_or(1),
                    maybe_sent: r.was_leased,
                    payload,
                    credentials,
                    user_credential,
                });
            }
            if !out.is_empty() {
                return Ok(Json(ClaimResponse { ops: out }));
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let Some(rx) = rx.as_mut().filter(|_| !left.is_zero()) else {
            return Ok(Json(ClaimResponse { ops: Vec::new() }));
        };
        // Wake for this connector's ops or a resync; poll too, for ops whose `not_before`
        // arrives without a notification.
        let mine = c.connector.id.as_str();
        let _ = tokio::time::timeout(left.min(Duration::from_secs(2)), async {
            loop {
                match rx.recv().await {
                    Ok(Msg::Ops { connector }) if connector == mine => break,
                    Ok(Msg::Ops { .. } | Msg::OpResult { .. } | Msg::Inbox | Msg::Assignments) => {}
                    Ok(Msg::Resync) | Err(_) => break,
                }
            }
        })
        .await;
    }
}

// ---------------------------------------------------------------------- results

async fn results(
    c: ConnectorCtx,
    State(s): State<AppState>,
    Json(req): Json<ResultsRequest>,
) -> Result<Json<OkResponse>, ApiError> {
    req.validate().map_err(invalid)?;
    let mut first_err = None;
    for r in req.results {
        if let Err(e) = apply_result(&s, &c, r).await {
            first_err.get_or_insert(e);
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(Json(OkResponse { ok: true })),
    }
}

/// Backoff before retry number `attempts` (1-based) of an `unavailable` op.
fn backoff_secs(attempts: i32) -> f64 {
    let exp = u32::try_from(attempts.saturating_sub(1))
        .unwrap_or(0)
        .min(30);
    (OP_BACKOFF_INITIAL.as_secs_f64() * f64::from(2u32.saturating_pow(exp)))
        .min(OP_BACKOFF_MAX.as_secs_f64())
}

/// What the core knows when a connector reports a dead credential.
pub struct CredentialDead<'a> {
    pub connector_id: &'a str,
    pub op_id: Uuid,
    pub kind: &'a str,
    pub integration_id: Option<Uuid>,
    pub presence_id: Option<Uuid>,
}

/// Notice hook for `credential_dead`; the presence/integration is already `disabled` when it
/// runs (same transaction). Operators are told through the channels domain.
pub async fn on_credential_dead(
    s: &AppState,
    tx: &mut PgConnection,
    ev: &CredentialDead<'_>,
) -> Result<(), ApiError> {
    tracing::warn!(
        connector = ev.connector_id, op_id = %ev.op_id, kind = ev.kind,
        integration_id = ?ev.integration_id, presence_id = ?ev.presence_id,
        "connector reported a dead credential"
    );
    crate::domains::channels::presences::on_credential_dead(
        tx,
        s,
        ev.integration_id,
        ev.presence_id,
        ev.connector_id,
    )
    .await
}

async fn apply_result(s: &AppState, c: &ConnectorCtx, mut r: OpResult) -> Result<(), ApiError> {
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let op = ops::lock(&mut tx, r.op_id, &c.connector.id)
        .await?
        .ok_or_else(|| ApiError::not_found("Operation not found."))?;
    if op.claimed_by_replica != Some(c.replica) {
        return Err(ApiError::forbidden(
            "Only the claiming replica may report this operation.",
        ));
    }
    if !matches!(op.status.as_str(), "claimed" | "pending") {
        return Ok(()); // already finished: idempotent retry
    }
    // (C-1282) `shown_as` is for a `receipt` post only; an empty `message_ref` is valid only with
    // it. Anything else that says it made no message is a failed post.
    if op.kind == "message.post"
        && r.outcome == Outcome::Ok
        && let Some(data) = r.data.as_mut().and_then(Value::as_object_mut)
    {
        let receipt = op.payload.get("receipt").and_then(Value::as_bool) == Some(true);
        if !receipt {
            data.remove("shown_as");
        }
        let shown = data.get("shown_as").is_some_and(|v| !v.is_null());
        if !shown && data.get("message_ref").and_then(Value::as_str) == Some("") {
            r.outcome = Outcome::Error;
            r.data = None;
            r.error = Some(aurora_protocol::connector::OpError::new(
                aurora_protocol::connector::ErrorCode::Invalid,
                "the connector made no message",
            ));
        }
    }
    let fail = |code: &str, message: &str| json!({"error": {"code": code, "message": message}});
    let deprovision = op.kind == "presence.deprovision";
    // (P4-UTOK) An op that acts with a person's token: a verify, or a send (`sender.user_token`).
    let user_send_token: Option<Uuid> = op
        .payload
        .pointer("/sender/user_token")
        .and_then(Value::as_str)
        .and_then(|t| t.parse().ok());
    let user_op = op.kind == "user_token.verify" || user_send_token.is_some();
    let mut user_discards = crate::domains::user_tokens::custody::Discards::default();
    // Set when a self-contained deprovision reaches a terminal state: `(status, error code)`.
    let mut ended: Option<(&str, Option<String>)> = None;
    match (r.outcome, r.error) {
        (Outcome::Ok, _) => {
            let data = r.data.unwrap_or_else(|| json!({}));
            ops::finish(&mut *tx, op.id, "done", Some(&data), None).await?;
            ended = Some(("done", None));
            if op.kind == "presence.provision"
                && let Some(p) = op.presence_id
            {
                crate::domains::channels::presences::on_provision_done(s, &mut tx, p, &data)
                    .await?;
            }
            // (FIX-193, C-1053) A queued `user.lookup { user_ref }` (made when a link is created)
            // caches the person's handle on their link; a bot is never written.
            if op.kind == "user.lookup"
                && let (Some(integ), Some(want)) = (
                    op.integration_id,
                    op.payload.get("user_ref").and_then(Value::as_str),
                )
                && let Ok(res) =
                    serde_json::from_value::<aurora_protocol::connector::UsersResult>(data.clone())
                && let Some(u) = res.users.iter().find(|u| u.reference == want && !u.is_bot)
            {
                let handle = aurora_core::sanitize::one_line(u.handle.trim_start_matches('@'), 80);
                if !handle.is_empty() {
                    aurora_db::repo::user_links::set_handle(&mut *tx, integ, want, &handle).await?;
                }
            }
            notify(&mut tx, Channel::OpResult, &json!({"op_id": op.id})).await?;
        }
        (Outcome::Error, None) => return Err(invalid("error required when outcome is error")),
        (Outcome::Error, Some(e)) => {
            let code = e.code.as_str().to_owned();
            let mut terminal = Some("failed");
            // (P4-NARR, C-849) A rate-limited narration update is dropped: the next state
            // replaces it. The card's post and its collapse are retried like any op.
            let narr_drop = code == "rate_limited"
                && ops::is_droppable_narration_update(&mut *tx, op.id).await?;
            match code.as_str() {
                "rate_limited" if narr_drop => terminal = Some("dropped"),
                "rate_limited" => {
                    let secs = e.retry_after_secs.unwrap_or(RATE_LIMIT_DEFAULT_SECS);
                    ops::reschedule(
                        &mut *tx,
                        op.id,
                        f64::from(secs.min(RATE_LIMIT_MAX_SECS)),
                        true,
                    )
                    .await?;
                    notify(
                        &mut tx,
                        Channel::Ops,
                        &json!({"connector": op.connector_id}),
                    )
                    .await?;
                    terminal = None;
                }
                "unavailable" => {
                    // A self-contained deprovision is retried for a time window, not a
                    // number of attempts (C-363).
                    let retry = if deprovision {
                        ops::deprovision_window_open(
                            &mut *tx,
                            op.id,
                            DEPROVISION_RETRY_WINDOW.as_secs_f64(),
                        )
                        .await?
                    } else {
                        op.attempts < OP_MAX_ATTEMPTS as i32
                    };
                    if retry {
                        ops::reschedule(&mut *tx, op.id, backoff_secs(op.attempts), false).await?;
                        notify(
                            &mut tx,
                            Channel::Ops,
                            &json!({"connector": op.connector_id}),
                        )
                        .await?;
                        terminal = None;
                    }
                }
                // The presence row is gone: nothing to disable or tell an operator about
                // (the failure audit row says it).
                "credential_dead" if deprovision => {}
                // (C-1233) A check of pasted credentials: what was rejected is what a person
                // just pasted, not what the presence holds. It stays as it is.
                "credential_dead"
                    if op.kind == "credentials.validate" && op.presence_id.is_some() => {}
                // (C-1233) Refusals of a pasted account: the caller says them.
                "account_too_powerful" | "account_not_in_team" | "bot_in_use" => {}
                // (P4-UTOK, C-857) A person's token was rejected: the token ends `invalid`; the
                // presence and the integration are untouched.
                "credential_dead" if user_op => {
                    if let Some(token) = user_send_token {
                        user_discards.extend(
                            crate::domains::user_tokens::end::invalidate(&mut tx, token).await?,
                        );
                    }
                }
                "credential_dead" => {
                    if let Some(p) = op.presence_id {
                        ops::disable_presence(&mut *tx, p, "credential_dead").await?;
                    } else if let Some(i) = op.integration_id {
                        integrations::set_status(&mut *tx, i, "disabled", Some("credential_dead"))
                            .await?;
                    }
                    on_credential_dead(
                        s,
                        &mut tx,
                        &CredentialDead {
                            connector_id: &op.connector_id,
                            op_id: op.id,
                            kind: &op.kind,
                            integration_id: op.integration_id,
                            presence_id: op.presence_id,
                        },
                    )
                    .await?;
                }
                "forbidden" => {}
                "not_found" => terminal = Some("dropped"),
                // Core bug or capability mismatch (and any code this build does not know).
                other => tracing::error!(
                    op_id = %op.id, kind = %op.kind, code = other, message = %e.message,
                    "connector rejected an operation as invalid"
                ),
            }
            if let Some(status) = terminal {
                if op.kind == "presence.provision"
                    && let Some(p) = op.presence_id
                {
                    crate::domains::channels::presences::on_provision_failed(&mut tx, p, &code)
                        .await?;
                }
                ops::finish(
                    &mut *tx,
                    op.id,
                    status,
                    Some(&fail(&code, &e.message)),
                    Some(&code),
                )
                .await?;
                notify(&mut tx, Channel::OpResult, &json!({"op_id": op.id})).await?;
                if op.kind == "message.update" {
                    repost_failed_edit(
                        &mut tx,
                        op.id,
                        op.integration_id,
                        op.presence_id,
                        &op.payload,
                    )
                    .await?;
                }
                ended = Some((status, Some(code.clone())));
            }
        }
    }
    tx.commit().await.map_err(DbError::from)?;
    if user_op && let Some((status, code)) = &ended {
        use crate::domains::user_tokens::{custody, events};
        user_discards.run(s).await;
        // The per-op copy goes at the terminal state (a failed discard is retried by the sweep).
        let org = op
            .payload
            .get("user_org_id")
            .and_then(Value::as_str)
            .and_then(|v| v.parse::<Uuid>().ok());
        if let Some(sealed) = op
            .payload
            .get("user_credential_ref")
            .and_then(Value::as_str)
        {
            custody::discard_op_copy(s, op.id, org, sealed).await;
        }
        if let (Some(token), Some(org)) = (user_send_token, org) {
            let meta = op.payload.get("user_meta").cloned().unwrap_or_default();
            let ok = *status == "done";
            events::record_send(s, org, token, None, &meta, ok, code.as_deref());
        }
    }
    if deprovision && let Some((status, code)) = ended {
        use crate::domains::channels::deprovision as dep;
        // The copy is discarded once the terminal state is committed (a failed discard is
        // retried by the pruning job).
        if let Some(sealed) = op.payload.get("credentials_ref").and_then(Value::as_str) {
            let org = op
                .payload
                .get("org_id")
                .and_then(Value::as_str)
                .and_then(|v| v.parse().ok());
            dep::discard_op_copy(s, op.id, org, sealed).await;
        }
        // `dropped` means the bot was already gone: not a residual.
        if status == "failed" {
            dep::record_op_failure(s, &op, code.as_deref().unwrap_or("failed"));
        }
    }
    Ok(())
}

// ----------------------------------------------------------------------- sweeper

/// Lease-lapse sweep (idempotent, every replica): lapsed `claimed` ops go back to `pending`
/// (their next claim reports `maybe_sent`) or `failed` when all attempts are used. Returns the
/// number of ops moved.
pub async fn sweep_lapsed(pool: &aurora_db::PgPool) -> Result<usize, ApiError> {
    let mut tx = pool.begin().await.map_err(DbError::from)?;
    let moved = ops::sweep_lapsed(&mut tx, OP_MAX_ATTEMPTS as i32).await?;
    let mut seen = std::collections::HashSet::new();
    for (id, connector, status) in &moved {
        if status == "failed" {
            notify(&mut tx, Channel::OpResult, &json!({"op_id": id})).await?;
            if let Some(row) = ops::get(&mut *tx, *id).await?
                && row.kind == "message.update"
            {
                repost_failed_edit(
                    &mut tx,
                    row.id,
                    row.integration_id,
                    row.presence_id,
                    &row.payload,
                )
                .await?;
            }
        } else if seen.insert(connector.clone()) {
            notify(&mut tx, Channel::Ops, &json!({"connector": connector})).await?;
        }
    }
    tx.commit().await.map_err(DbError::from)?;
    Ok(moved.len())
}
