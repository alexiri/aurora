//! Action-approval lifecycle: create, decide (`approved` is durable before the handler runs),
//! outcome notices and the 60 s expiry sweep.

use super::dto::{ActionApproval, ActionDecision, STATUSES};
use super::handlers::{self, ActionContext};
use crate::app::AppState;
use crate::audit::{self, AuditEvent};
use crate::domains::conversations::service::{self as conv, NewMessage};
use crate::http::auth::Caller;
use aurora_core::{ApiError, limits, sanitize};
use aurora_db::repo::action_approvals::{self as repo, ActionApprovalRow, NewActionApproval};
use aurora_db::repo::{conversations as convs, turns};
use aurora_db::{DbError, PgPool};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

/// Longest handler error kept on the row.
const ERROR_MAX: usize = 500;
/// Rows expired per sweep run.
const SWEEP_BATCH: i64 = 100;

pub fn validate_status(status: Option<&str>) -> Result<(), ApiError> {
    match status {
        Some(s) if !STATUSES.contains(&s) => Err(ApiError::invalid_field(
            "Invalid status.",
            "/status",
            "unknown status",
        )),
        _ => Ok(()),
    }
}

pub struct NewAction<'a> {
    pub workspace_id: Uuid,
    pub agent_id: Uuid,
    pub conversation_id: Option<Uuid>,
    pub turn_id: Option<Uuid>,
    pub action_key: &'a str,
    /// Frozen arguments, executed verbatim after approval.
    pub payload: &'a Value,
    /// Platform-composed one-liner (never raw model text).
    pub summary: &'a str,
}

/// Insert a `pending` row expiring after `ACTION_APPROVAL_TTL`.
pub async fn create(
    conn: &mut PgConnection,
    n: NewAction<'_>,
) -> Result<ActionApprovalRow, ApiError> {
    if handlers::handler(n.action_key).is_none() {
        tracing::error!(
            key = n.action_key,
            "action approval for an unregistered key"
        );
        return Err(ApiError::internal("Unknown action."));
    }
    let summary = sanitize::one_line(n.summary, 300);
    Ok(repo::insert(
        conn,
        &NewActionApproval {
            workspace_id: n.workspace_id,
            agent_id: n.agent_id,
            conversation_id: n.conversation_id,
            turn_id: n.turn_id,
            action_key: n.action_key,
            payload: n.payload,
            summary: &summary,
            expires_in_secs: limits::ACTION_APPROVAL_TTL.as_secs_f64(),
        },
    )
    .await?)
}

fn already_decided() -> ApiError {
    ApiError::conflict(
        "already_decided",
        "This action approval has already been resolved.",
    )
}

/// Append the outcome to the origin conversation as a durable `notice` and, when asked and the
/// origin turn has finished, queue a system follow-up turn carrying the line (07 step 4).
async fn report_outcome(
    conn: &mut PgConnection,
    row: &ActionApprovalRow,
    code: &str,
    line: &str,
    notify_agent: bool,
) -> Result<(), ApiError> {
    let Some(cid) = row.conversation_id else {
        return Ok(());
    };
    if !convs::lock(&mut *conn, cid).await? {
        return Ok(());
    }
    conv::append_event(
        conn,
        cid,
        row.turn_id,
        "notice",
        &json!({"code": code, "text": line, "approval_id": row.id, "status": row.status}),
    )
    .await?;
    if !notify_agent {
        return Ok(());
    }
    let finished = match row.turn_id {
        None => true,
        Some(t) => turns::get(&mut *conn, t)
            .await?
            .is_none_or(|t| matches!(t.status.as_str(), "done" | "failed" | "aborted")),
    };
    if !finished {
        return Ok(());
    }
    let Some(c) = convs::get(&mut *conn, cid).await? else {
        return Ok(());
    };
    conv::create_turn_tx(
        conn,
        &c,
        &NewMessage {
            door: json!({"kind": "system"}),
            speaker_kind: "system",
            speaker_user_id: None,
            speaker_label: "Approval",
            text: line,
            source_event_id: None,
            attachment_ids: &[],
            reply_to_seq: None,
        },
    )
    .await?;
    Ok(())
}

fn decision_event(c: &Caller, org: Uuid, row: &ActionApprovalRow, decision: &str) -> AuditEvent {
    AuditEvent::by(c, "action_approval.decide")
        .org(org)
        .workspace(row.workspace_id)
        .target("action_approval", row.id)
        .metadata(json!({"decision": decision, "action_key": row.action_key,
        "agent_id": row.agent_id, "status": row.status}))
}

pub async fn decide(
    s: &AppState,
    c: &Caller,
    id: Uuid,
    decision: ActionDecision,
) -> Result<ActionApproval, ApiError> {
    let not_found = || ApiError::not_found("Action approval not found.");
    let existing = repo::get(&s.pool, id).await?.ok_or_else(not_found)?;
    // 404 when the workspace is invisible; key confinement applies.
    // (A `WorkspaceAuth` exists only for an active member with a workspace role, so there is no
    // separate `can_use` check, FIX-181 F10.)
    let auth = c.workspace(s, existing.workspace_id).await?;
    // RFE-009: an approval naming a direct conversation the caller cannot see does not exist.
    // (Clarification C of D-47: only within the conversation's own workspace.)
    if !aurora_db::repo::approvals::conversation_visible(
        &s.pool,
        c.user_id,
        existing.workspace_id,
        existing.conversation_id,
    )
    .await?
    {
        return Err(not_found());
    }
    if existing.action_key == "send_as_me" {
        // (P4-UTOK, D-283(b), SEC-113) A post as a person is decided by that person alone,
        // whatever other approval rights the decider holds, and by a person (a dashboard session
        // or their own chat click), never by an API key.
        let owner = existing.payload.get("owner_id").and_then(Value::as_str);
        let by_key = matches!(c.principal, crate::http::auth::Principal::ApiKey { .. });
        if owner != Some(c.user_id.to_string().as_str()) || by_key {
            return Err(ApiError::new(
                http::StatusCode::FORBIDDEN,
                "not_token_owner",
                "Only the person whose token this is can decide this.",
            ));
        }
    } else {
        // RFE-012 (D-55, SEC-28): only `can_approve` decides; a plain member gets 403.
        crate::http::auth::require_approve(&auth)?;
    }
    // Fail loud (07): an unregistered key is a deployment defect, not a client error.
    let Some(handler) = handlers::handler(&existing.action_key) else {
        tracing::error!(approval = %id, key = %existing.action_key,
            "no handler registered for action approval");
        return Err(ApiError::internal("No handler for this action."));
    };

    // Step 1: record the decision durably.
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let row = repo::get_for_update(&mut tx, id)
        .await?
        .ok_or_else(not_found)?;
    if row.status != "pending" {
        return Err(already_decided());
    }
    if row.expires_at <= chrono::Utc::now() {
        // Past its deadline: close it as expired (and tell the origin) rather than act on it.
        expire_one(&mut tx, &row).await?;
        tx.commit().await.map_err(DbError::from)?;
        return Err(already_decided());
    }
    let approve = decision == ActionDecision::Approve;
    let decided = repo::decide(&mut tx, id, approve, c.user_id)
        .await?
        .ok_or_else(already_decided)?;
    if !approve {
        let line = format!("The request \"{}\" was denied.", decided.summary);
        report_outcome(&mut tx, &decided, "action_approval_rejected", &line, true).await?;
        // RFE-008: the decision commits with its audit row, or does not happen.
        audit::commit_critical(tx, &decision_event(c, auth.org_id, &decided, "deny")).await?;
        return Ok(decided.into());
    }
    audit::commit_critical(tx, &decision_event(c, auth.org_id, &decided, "approve")).await?;

    // What may wait for a platform is asked now, with nothing locked.
    let space = handler.prepare(s, &decided).await;

    // Step 2: execute. The row is durably `approved`, so a crash here stays visible.
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let row = repo::get_for_update(&mut tx, id)
        .await?
        .ok_or_else(not_found)?;
    if row.status != "approved" {
        tx.commit().await.map_err(DbError::from)?;
        return Ok(row.into());
    }
    let result = {
        let mut sp = tx.begin().await.map_err(DbError::from)?;
        let ctx = ActionContext {
            approval: &row,
            decided_by: c.user_id,
            state: s,
            space,
        };
        match handler.execute(&mut sp, &ctx).await {
            Ok(out) => {
                sp.commit().await.map_err(DbError::from)?;
                Ok(out)
            }
            Err(e) => {
                sp.rollback().await.map_err(DbError::from)?;
                Err(e)
            }
        }
    };
    let done = match result {
        Ok(out) => {
            let done = repo::mark_executed(&mut tx, id)
                .await?
                .ok_or_else(already_decided)?;
            report_outcome(
                &mut tx,
                &done,
                "action_approval_executed",
                &out.line,
                out.notify_agent,
            )
            .await?;
            done
        }
        Err(e) => {
            let msg = sanitize::one_line(&e.0, ERROR_MAX);
            let done = repo::mark_failed(&mut tx, id, &msg)
                .await?
                .ok_or_else(already_decided)?;
            let line = format!(
                "The request \"{}\" was approved but could not be completed: {msg}",
                done.summary
            );
            report_outcome(&mut tx, &done, "action_approval_failed", &line, true).await?;
            done
        }
    };
    tx.commit().await.map_err(DbError::from)?;
    Ok(done.into())
}

/// Expire one locked pending row and tell the origin conversation.
async fn expire_one(conn: &mut PgConnection, row: &ActionApprovalRow) -> Result<bool, ApiError> {
    expire_with_reason(conn, row.id, None).await
}

/// Expire the locked pending row `id` (no-op when it is no longer pending) and tell the origin
/// conversation, with `reason` after "ended without a decision" when the platform ended it early
/// (P5-REFINE-10: a removed agent link).
pub async fn expire_with_reason(
    conn: &mut PgConnection,
    id: Uuid,
    reason: Option<&str>,
) -> Result<bool, ApiError> {
    let Some(done) = repo::expire(&mut *conn, id).await? else {
        return Ok(false);
    };
    let line = match reason {
        None => format!(
            "The request \"{}\" expired without a decision.",
            done.summary
        ),
        Some(why) => format!(
            "The request \"{}\" ended without a decision: {why}.",
            done.summary
        ),
    };
    report_outcome(conn, &done, "action_approval_expired", &line, true).await?;
    Ok(true)
}

/// Expire pending rows past `expires_at` (every 60 s, idempotent). Returns how many expired.
pub async fn sweep(pool: &PgPool) -> Result<usize, ApiError> {
    let mut n = 0;
    for id in repo::overdue_ids(pool, SWEEP_BATCH).await? {
        let mut tx = pool.begin().await.map_err(DbError::from)?;
        if let Some(row) = repo::get_for_update(&mut tx, id).await?
            && row.status == "pending"
            && expire_one(&mut tx, &row).await?
        {
            n += 1;
        }
        tx.commit().await.map_err(DbError::from)?;
    }
    Ok(n)
}
