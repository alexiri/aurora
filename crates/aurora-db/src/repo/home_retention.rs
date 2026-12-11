//! An idle computer's files are removed, the agent kept (P6-LIM-8, D-593, D-523, C-1277, SEC-206).
//!
//! The statements here are the guards: every claim is one conditional `UPDATE … WHERE`, so two
//! replicas, a retry or a late report never act twice, and nothing here can order or carry out a
//! removal the conditions do not allow (docs/11 §Homes, docs/17 SEC-206).

use crate::DbError;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

/// A sandbox whose computer is down with a home on record (the only kind the sweep looks at).
/// `home_backend` is recorded when a boot reports `running` and cleared by a removal, so it is
/// what "has a home" means: a sandbox that never ran has none, and one whose files were removed
/// has none again until its next boot.
pub(crate) const HAS_HOME: &str = "s.state IN ('stopped', 'failed') AND s.home_ref IS NOT NULL
        AND s.home_backend IS NOT NULL";

/// Idle since: the latest of the last time the computer became `running`, was engaged, stopped
/// running (`home_stopped_at`, stamped by a trigger whenever the state leaves `running`) and Keep.
/// Time a computer spent running is never idle time.
pub(crate) const IDLE_SINCE: &str = "GREATEST(COALESCE(s.last_active_at, s.created_at),
                s.last_engaged_at, s.home_stopped_at, s.home_kept_at)";

/// (FIX-375, D-596, C-1278 (1)) The clock of a computer's files, once. Every view reads these
/// fragments (`s` is the sandbox row); nothing recomputes them in Rust or TypeScript.
///
/// The computer is in use now: it is not idle, so nothing is due.
pub(crate) const IN_USE: &str = "s.state IN ('starting', 'running', 'stopping')";

/// The sandbox has files on record (`home_backend` is cleared by a removal).
pub(crate) const HAS_FILES: &str = "(s.home_ref IS NOT NULL AND s.home_backend IS NOT NULL)";

/// When the computer was last used: `IDLE_SINCE`; null when the sandbox never ran (a boot
/// stamps `last_active_at` and the home's backend when it reaches `running`; a start that is only
/// claimed has neither).
pub(crate) const FILES_LAST_USED_AT: &str = "CASE WHEN s.last_active_at IS NULL
                AND s.home_backend IS NULL THEN NULL ELSE GREATEST(COALESCE(s.last_active_at,
                s.created_at), s.last_engaged_at, s.home_stopped_at, s.home_kept_at) END";

/// When the files go if nothing changes, for the retention in days at placeholder `days`
/// (`0` = off): the due date once a notice was sent (null while a removal is ordered or has failed, and unless the computer is down with files), else the idle date plus the retention but
/// never sooner than a full week from now (the sweep always gives the week, D-593); null while
/// the computer is in use, without files or with retention off.
pub(crate) fn files_removal_at(days: &str) -> String {
    removal_expr(days, true)
}

/// [`files_removal_at`] without the "never sooner than a week from now" floor: stable from one
/// request to the next, so a keyset cursor on it never repeats or skips a row as time passes. It
/// matches the displayed order (the floor only lifts the earliest dates to one common value)
/// except transiently, between a retention change and the next hourly sweep.
pub(crate) fn files_removal_sort_at(days: &str) -> String {
    removal_expr(days, false)
}

fn removal_expr(days: &str, floor: bool) -> String {
    let target = format!("{IDLE_SINCE} + {days}::int * interval '1 day'");
    let idle = if floor {
        format!("GREATEST({target}, now() + interval '7 days')")
    } else {
        target
    };
    format!(
        "CASE WHEN {IN_USE} OR {days}::int <= 0 THEN NULL
              WHEN s.home_delete_requested_at IS NOT NULL THEN NULL
              WHEN s.home_delete_failed_at IS NOT NULL THEN NULL
              WHEN NOT ({HAS_HOME}) THEN NULL
              WHEN s.home_removal_due_at IS NOT NULL THEN s.home_removal_due_at
              WHEN {HAS_HOME} THEN {idle}
              ELSE NULL END"
    )
}

/// What a boot reaching `running` and Keep clear (SEC-206 (1)): the due date, both notice stamps,
/// the failure of an earlier order, and an `idle` order that no runner has claimed yet. A
/// `requested` order and a claimed one are not touched.
pub(crate) const CLEAR_IDLE_CYCLE: &str = "home_removal_due_at = NULL, home_notice_week_at = NULL,
        home_notice_day_at = NULL, home_delete_failed_at = NULL, home_delete_failure = NULL,
        home_delete_refusals = 0, home_delete_retry_at = NULL,
        home_delete_requested_at = CASE WHEN home_delete_reason = 'idle'
                AND home_delete_order_id IS NULL THEN NULL ELSE home_delete_requested_at END,
        home_delete_reason = CASE WHEN home_delete_reason = 'idle'
                AND home_delete_order_id IS NULL THEN NULL ELSE home_delete_reason END";

/// A sandbox the sweep looks at.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Candidate {
    pub sandbox_id: Uuid,
    pub agent_id: Uuid,
    pub org_id: Uuid,
    pub workspace_id: Uuid,
    pub agent_name: String,
    pub idle_since: DateTime<Utc>,
    pub due_at: Option<DateTime<Utc>>,
    pub week_at: Option<DateTime<Utc>>,
    pub day_at: Option<DateTime<Utc>>,
    /// `idle` or `requested` while an order stands that no runner has finished (claimed or not).
    pub order_reason: Option<String>,
}

/// A page of the sandboxes with a home, down, after `after` (by id). Hosted agents only.
pub async fn candidates<'e, E: PgExecutor<'e>>(
    exec: E,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Candidate>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT s.id AS sandbox_id, s.agent_id, a.org_id, a.workspace_id, a.name AS agent_name,
                {IDLE_SINCE} AS idle_since,
                s.home_removal_due_at AS due_at, s.home_notice_week_at AS week_at,
                s.home_notice_day_at AS day_at,
                CASE WHEN s.home_delete_requested_at IS NOT NULL
                     THEN s.home_delete_reason END AS order_reason
         FROM sandboxes s JOIN agents a ON a.id = s.agent_id
         WHERE a.kind = 'hosted' AND {HAS_HOME} AND s.home_delete_order_id IS NULL
           AND s.home_delete_failed_at IS NULL
           AND ($1::uuid IS NULL OR s.id > $1)
         ORDER BY s.id LIMIT $2"
    )))
    .bind(after)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// Retention `0`, or a later target (retention lengthened): the cycle restarts. Clears the due
/// date, both stamps and an unclaimed `idle` order. `true` when something was cleared.
pub async fn reset_cycle<'e, E: PgExecutor<'e>>(exec: E, sandbox: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE sandboxes s SET {CLEAR_IDLE_CYCLE}, updated_at = now()
         WHERE s.id = $1 AND {HAS_HOME} AND s.home_delete_order_id IS NULL
           AND (home_removal_due_at IS NOT NULL OR home_notice_week_at IS NOT NULL
                OR home_notice_day_at IS NOT NULL OR home_delete_requested_at IS NOT NULL
                OR home_delete_failed_at IS NOT NULL)
           AND NOT (home_delete_reason = 'requested' AND home_delete_requested_at IS NOT NULL)"
    )))
    .bind(sandbox)
    .execute(exec)
    .await?
    .rows_affected()
        == 1)
}

/// Claim the week notice: stamps it and sets the due date. Only while no week notice is stamped,
/// so two replicas never both send it. `true` for the one that claimed.
pub async fn claim_week_notice<'e, E: PgExecutor<'e>>(
    exec: E,
    sandbox: Uuid,
    now: DateTime<Utc>,
    due: DateTime<Utc>,
) -> Result<bool, DbError> {
    Ok(sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE sandboxes s SET home_notice_week_at = $2, home_removal_due_at = $3,
             home_notice_day_at = NULL, updated_at = now()
         WHERE s.id = $1 AND {HAS_HOME} AND s.home_delete_order_id IS NULL
           AND s.home_notice_week_at IS NULL AND s.home_delete_requested_at IS NULL"
    )))
    .bind(sandbox)
    .bind(now)
    .bind(due)
    .execute(exec)
    .await?
    .rows_affected()
        == 1)
}

/// Claim the day notice: stamps it and keeps the last day whole (`due = max(due, now + 1 day)`).
/// Returns the due date after the claim; `None` when another replica claimed it or the week notice
/// is not out.
pub async fn claim_day_notice<'e, E: PgExecutor<'e>>(
    exec: E,
    sandbox: Uuid,
    now: DateTime<Utc>,
    floor: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "UPDATE sandboxes s SET home_notice_day_at = $2,
             home_removal_due_at = GREATEST(home_removal_due_at, $3), updated_at = now()
         WHERE s.id = $1 AND {HAS_HOME} AND s.home_delete_order_id IS NULL
           AND s.home_notice_week_at IS NOT NULL AND s.home_notice_day_at IS NULL
           AND s.home_removal_due_at IS NOT NULL AND s.home_delete_requested_at IS NULL
         RETURNING home_removal_due_at"
    )))
    .bind(sandbox)
    .bind(now)
    .bind(floor)
    .fetch_optional(exec)
    .await?)
}

/// Order an idle removal (SEC-206 (1)): only with both notices stamped and the due date passed,
/// no other order standing, and the computer still down with a home. `true` when ordered.
pub async fn order_idle_removal<'e, E: PgExecutor<'e>>(
    exec: E,
    sandbox: Uuid,
    now: DateTime<Utc>,
) -> Result<bool, DbError> {
    Ok(sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE sandboxes s SET home_delete_requested_at = $2, home_delete_reason = 'idle',
             home_delete_requested_by = NULL, home_delete_refusals = 0, home_delete_retry_at = NULL,
             updated_at = now()
         WHERE s.id = $1 AND {HAS_HOME} AND s.home_delete_order_id IS NULL
           AND s.home_delete_requested_at IS NULL AND s.home_delete_failed_at IS NULL
           AND s.home_notice_week_at IS NOT NULL AND s.home_notice_day_at IS NOT NULL
           AND s.home_removal_due_at IS NOT NULL AND s.home_removal_due_at <= $2
           AND s.home_notice_day_at <= $2"
    )))
    .bind(sandbox)
    .bind(now)
    .execute(exec)
    .await?
    .rows_affected()
        == 1)
}

/// An administrator orders a removal by hand (`requested`). The route has already checked the
/// rights, the typed handle and that the agent is not frozen, and has put an awake computer to
/// sleep; the order is placed while it is still stopping, and the runner plane claims it only once
/// the computer is `stopped` or `failed` (`claim_deletes`). The row's own conditions hold it to a
/// home on record and no claimed order. `true` when ordered.
pub async fn order_requested_removal(
    conn: &mut PgConnection,
    sandbox: Uuid,
    by: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query(
        "UPDATE sandboxes s SET home_delete_requested_at = now(), home_delete_reason = 'requested',
             home_delete_requested_by = $2, home_delete_refusals = 0, home_delete_retry_at = NULL,
             home_delete_failed_at = NULL, home_delete_failure = NULL, updated_at = now()
         WHERE s.id = $1 AND s.home_ref IS NOT NULL AND s.home_backend IS NOT NULL
           AND s.home_delete_order_id IS NULL
           AND (s.home_delete_requested_at IS NULL OR s.home_delete_reason = 'idle')",
    )
    .bind(sandbox)
    .bind(by)
    .execute(conn)
    .await?
    .rows_affected()
        == 1)
}

/// Keep (SEC-206 (1)): counts as use for the idle clock and clears the cycle. Refuses while an
/// order is claimed. Returns `Some(true)` when something was cleared, `Some(false)` when nothing
/// was due, `None` when a removal is in progress.
pub async fn keep(conn: &mut PgConnection, sandbox: Uuid) -> Result<Option<bool>, DbError> {
    let row: Option<(bool, bool)> = sqlx::query_as(
        "SELECT home_delete_order_id IS NOT NULL
                  OR (home_delete_requested_at IS NOT NULL AND home_delete_reason = 'requested'),
                home_removal_due_at IS NOT NULL OR home_notice_week_at IS NOT NULL
                  OR home_delete_requested_at IS NOT NULL OR home_delete_failed_at IS NOT NULL
         FROM sandboxes WHERE id = $1 FOR UPDATE",
    )
    .bind(sandbox)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((in_progress, due)) = row else {
        return Ok(Some(false));
    };
    // A claimed order, and a person's order (Keep never undoes what an administrator asked for;
    // an administrator withdraws it, `withdraw_requested`).
    if in_progress {
        return Ok(None);
    }
    if !due {
        return Ok(Some(false));
    }
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE sandboxes SET {CLEAR_IDLE_CYCLE}, home_kept_at = now(), updated_at = now()
         WHERE id = $1"
    )))
    .bind(sandbox)
    .execute(conn)
    .await?;
    Ok(Some(true))
}

/// An administrator withdraws a person's order (`requested`) that no runner holds yet.
/// `Some(true)` withdrawn, `Some(false)` no such order, `None` a runner holds it (too late).
pub async fn withdraw_requested(
    conn: &mut PgConnection,
    sandbox: Uuid,
) -> Result<Option<bool>, DbError> {
    let row: Option<(bool, bool)> = sqlx::query_as(
        "SELECT home_delete_order_id IS NOT NULL,
                home_delete_requested_at IS NOT NULL AND home_delete_reason = 'requested'
         FROM sandboxes WHERE id = $1 FOR UPDATE",
    )
    .bind(sandbox)
    .fetch_optional(&mut *conn)
    .await?;
    match row {
        Some((true, _)) => Ok(None),
        Some((false, true)) => {
            sqlx::query(
                "UPDATE sandboxes SET home_delete_requested_at = NULL, home_delete_reason = NULL,
                     home_delete_requested_by = NULL, home_delete_refusals = 0,
                     home_delete_retry_at = NULL, updated_at = now()
                 WHERE id = $1",
            )
            .bind(sandbox)
            .execute(conn)
            .await?;
            Ok(Some(true))
        }
        _ => Ok(Some(false)),
    }
}

/// Whether a runner holds a removal order of the sandbox (any reason).
pub async fn order_claimed(conn: &mut PgConnection, sandbox: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT coalesce(home_delete_order_id IS NOT NULL, false) FROM sandboxes WHERE id = $1",
    )
    .bind(sandbox)
    .fetch_optional(conn)
    .await?
    .unwrap_or(false))
}

/// A claimed removal order, as the runner is told.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DeleteClaim {
    pub sandbox_id: Uuid,
    pub boot_id: Option<Uuid>,
    pub home_ref: String,
    pub order_id: Uuid,
}

/// Claim up to `limit` removal orders for `runner` (SEC-206): only a sandbox that is `stopped` or
/// `failed` with a home on record, no live lifecycle lease, no claim yet, and a runner that reaches
/// the home. The caller has already checked that the runner reports `home_delete`.
///
/// * a `requested` order needs the administrator who asked on record, and the agent not frozen;
/// * an `idle` order needs both notices stamped, the due date and the day notice not later than
///   the order, retention still on (`idle_enabled`), and no start waiting (`start_demand`) unless
///   the agent is frozen (a frozen agent never starts). A wake wins.
pub async fn claim_deletes(
    conn: &mut PgConnection,
    runner: Uuid,
    lease_secs: f64,
    idle_enabled: bool,
    wake_window_secs: f64,
    limit: i64,
) -> Result<Vec<DeleteClaim>, DbError> {
    let sql = format!(
        "SELECT s.id FROM sandboxes s JOIN agents a ON a.id = s.agent_id
         WHERE a.kind = 'hosted' AND {HAS_HOME}
           AND s.home_delete_requested_at IS NOT NULL
           -- A claim whose lease lapsed (the runner went away) is claimed again, under a new order
           -- id: the old runner's late result is then ignored. The removal is idempotent: a home
           -- that is already gone ends as `absent`, with its audit row.
           AND (s.lifecycle_lease_until IS NULL OR s.lifecycle_lease_until < now())
           AND (s.home_delete_retry_at IS NULL OR s.home_delete_retry_at <= now())
           AND EXISTS (SELECT 1 FROM runners hr WHERE hr.id = $1 AND {reaches})
           AND (
             -- A claim that was handed out once (an order id on the row: a `pending` answer kept
             -- it) is always finished, whatever changed since (retention turned off, a freeze):
             -- the delete may already have run, and only a result writes its audit row.
             s.home_delete_order_id IS NOT NULL
             OR
             (s.home_delete_reason = 'requested' AND s.home_delete_requested_by IS NOT NULL
                AND NOT {frozen})
             OR
             (s.home_delete_reason = 'idle' AND $2
                AND s.home_notice_week_at IS NOT NULL AND s.home_notice_day_at IS NOT NULL
                AND s.home_removal_due_at IS NOT NULL
                AND s.home_removal_due_at <= s.home_delete_requested_at
                AND s.home_notice_day_at <= s.home_delete_requested_at
                AND (s.home_delete_order_id IS NOT NULL OR {frozen} OR NOT coalesce({demand}, false)))
           )
         ORDER BY s.home_delete_requested_at, s.id
         LIMIT $3 FOR UPDATE OF s SKIP LOCKED",
        reaches = super::sandboxes::reaches_home("hr"),
        frozen = super::freeze::frozen_agent_sql("a.id"),
        demand = super::sandboxes::start_demand(),
    );
    let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(&*sql))
        .bind(runner)
        .bind(idle_enabled)
        .bind(limit)
        .bind(0_f64)
        .bind(0_f64)
        .bind(wake_window_secs)
        .fetch_all(&mut *conn)
        .await?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let claim: Option<DeleteClaim> = sqlx::query_as(
            "UPDATE sandboxes s SET home_delete_order_id = $2, home_delete_runner_id = $3,
                 lifecycle_lease_until = now() + make_interval(secs => $4), updated_at = now()
             WHERE s.id = $1
             RETURNING s.id AS sandbox_id, s.boot_id, s.home_ref, s.home_delete_order_id AS order_id",
        )
        .bind(id)
        .bind(Uuid::now_v7())
        .bind(runner)
        .bind(lease_secs)
        .fetch_optional(&mut *conn)
        .await?;
        out.extend(claim);
    }
    Ok(out)
}

/// A claimed order, locked for the result.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Order {
    pub sandbox_id: Uuid,
    pub agent_id: Uuid,
    pub org_id: Uuid,
    pub workspace_id: Uuid,
    pub home_ref: String,
    pub reason: String,
    pub requested_by: Option<Uuid>,
    pub refusals: i32,
    pub idle_since: DateTime<Utc>,
}

/// Lock the sandbox row and check that `order_id` is its current claim, held by `runner`. A result
/// for another order, another runner or no order at all finds nothing and changes nothing.
pub async fn lock_order(
    conn: &mut PgConnection,
    sandbox: Uuid,
    order_id: Uuid,
    runner: Uuid,
) -> Result<Option<Order>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT s.id AS sandbox_id, s.agent_id, a.org_id, a.workspace_id,
                s.home_ref, s.home_delete_reason AS reason,
                s.home_delete_requested_by AS requested_by,
                s.home_delete_refusals AS refusals,
                {IDLE_SINCE} AS idle_since
         FROM sandboxes s JOIN agents a ON a.id = s.agent_id
         WHERE s.id = $1 AND s.home_delete_order_id = $2 AND s.home_delete_runner_id = $3
           AND s.home_delete_requested_at IS NOT NULL AND s.home_ref IS NOT NULL
           AND s.home_delete_reason IS NOT NULL
         FOR UPDATE OF s"
    )))
    .bind(sandbox)
    .bind(order_id)
    .bind(runner)
    .fetch_optional(conn)
    .await?)
}

/// `pending`, or the runner could not say how its delete went (a backend error after it may have
/// issued it): the deletion may already have happened, so the **claim stays** (the order id is
/// kept: the order is not unclaimed, a wake cannot cancel it, a start keeps waiting) and only
/// the lease is released and the retry time set. `claim_deletes` claims it again after that, under
/// a new order id, and the idempotent runner answers `deleted` or `absent`, which writes the
/// audit row.
pub async fn defer_claim(
    conn: &mut PgConnection,
    sandbox: Uuid,
    retry_secs: f64,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE sandboxes SET lifecycle_lease_until = NULL,
             home_delete_retry_at = now() + make_interval(secs => $2), updated_at = now()
         WHERE id = $1",
    )
    .bind(sandbox)
    .bind(retry_secs)
    .execute(conn)
    .await?;
    Ok(())
}

/// A `container_present` refusal still to be retried: nothing was deleted, the claim is released,
/// the order stays, and the arm tries again after `retry_secs`.
pub async fn release_claim(
    conn: &mut PgConnection,
    sandbox: Uuid,
    retry_secs: f64,
    count_refusal: bool,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE sandboxes SET home_delete_order_id = NULL, home_delete_runner_id = NULL,
             lifecycle_lease_until = NULL,
             home_delete_retry_at = now() + make_interval(secs => $2),
             home_delete_refusals = home_delete_refusals + $3, updated_at = now()
         WHERE id = $1",
    )
    .bind(sandbox)
    .bind(retry_secs)
    .bind(i32::from(count_refusal))
    .execute(conn)
    .await?;
    Ok(())
}

/// A refusal that ends the order: nothing was deleted, the failure is recorded for the people who
/// administer the agent, and the order is not retried until the next wake or Keep.
pub async fn record_failure(
    conn: &mut PgConnection,
    sandbox: Uuid,
    code: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE sandboxes SET home_delete_requested_at = NULL, home_delete_reason = NULL,
             home_delete_requested_by = NULL, home_delete_order_id = NULL,
             home_delete_runner_id = NULL, home_delete_retry_at = NULL,
             lifecycle_lease_until = NULL,
             home_removal_due_at = NULL, home_notice_week_at = NULL, home_notice_day_at = NULL,
             home_delete_failed_at = now(), home_delete_failure = $2, updated_at = now()
         WHERE id = $1",
    )
    .bind(sandbox)
    .bind(code)
    .execute(conn)
    .await?;
    Ok(())
}

/// The bookkeeping of a removal that happened (`deleted` or `absent`), in the caller's
/// transaction with its critical audit row: the order, due date and stamps are cleared, the home
/// placement is forgotten (any runner may start the next boot, which provisions afresh), and the
/// removal is recorded for the agent's first turn and the Computer section.
pub async fn record_deleted(
    conn: &mut PgConnection,
    o: &Order,
    idle_days: Option<i32>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE sandboxes SET home_deleted_at = now(), home_deleted_reason = $2,
             home_deleted_idle_days = $3, home_deleted_by = $4,
             home_delete_requested_at = NULL, home_delete_reason = NULL,
             home_delete_requested_by = NULL, home_delete_order_id = NULL,
             home_delete_runner_id = NULL, home_delete_retry_at = NULL, home_delete_refusals = 0,
             home_delete_failed_at = NULL, home_delete_failure = NULL,
             home_removal_due_at = NULL, home_notice_week_at = NULL, home_notice_day_at = NULL,
             home_backend = NULL, home_location = NULL, home_runner_id = NULL,
             runner_id = NULL, owner_replica_id = NULL, lifecycle_lease_until = NULL,
             updated_at = now()
         WHERE id = $1",
    )
    .bind(o.sandbox_id)
    .bind(&o.reason)
    .bind(idle_days)
    .bind(o.requested_by)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// After a removal: every conversation of the agent starts a new harness session (its files were
/// on the home), parked approvals end, parked processes are `lost` and the watches that belonged
/// to them end (`home_deleted`), and the pending session purges are done (the files they would
/// delete are gone).
pub async fn forget_home_state(
    conn: &mut PgConnection,
    agent: Uuid,
    sandbox: Uuid,
) -> Result<(), DbError> {
    super::approvals::end_parked_of(&mut *conn, super::approvals::Scope::Agent(agent)).await?;
    // (FIX-376, D-597) A removed home never shows an old size.
    sqlx::query(
        "UPDATE sandboxes SET home_used_bytes = NULL, home_capacity_bytes = NULL,
             home_used_method = NULL, home_used_complete = NULL, home_used_measured_at = NULL
         WHERE id = $1",
    )
    .bind(sandbox)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE conversations SET harness_session_epoch = harness_session_epoch + 1,
             harness_session_ref = NULL, updated_at = now() WHERE agent_id = $1",
    )
    .bind(agent)
    .execute(&mut *conn)
    .await?;
    // The same end path as a boot that ends (`sandboxes::end_boot`): processes `lost`, their
    // watches converted and a notice posted to the arming conversation.
    sqlx::query(
        "UPDATE processes SET status = 'lost', ended_at = coalesce(ended_at, now()),
             updated_at = now()
         WHERE sandbox_id = $1 AND status IN ('parked', 'running')",
    )
    .bind(sandbox)
    .execute(&mut *conn)
    .await?;
    let converted: Vec<(Uuid, String)> = sqlx::query_as(
        "UPDATE watches w SET status = 'lost', updated_at = now()
         FROM processes p
         WHERE p.id = w.process_id AND p.sandbox_id = $1 AND p.status = 'lost'
           AND w.status IN ('armed', 'parked')
         RETURNING w.conversation_id, p.name",
    )
    .bind(sandbox)
    .fetch_all(&mut *conn)
    .await?;
    for (conversation, name) in converted {
        super::transcript::append_durable_event(
            conn,
            conversation,
            None,
            "notice",
            &serde_json::json!({
                "code": "watch_lost",
                "reason": "home_deleted",
                "text": format!(
                    "The process \"{name}\" was lost with the computer's files; its watch was cancelled."
                ),
            }),
        )
        .await?;
    }
    sqlx::query(
        "UPDATE session_purges SET done_at = now() WHERE agent_id = $1 AND done_at IS NULL",
    )
    .bind(agent)
    .execute(conn)
    .await?;
    Ok(())
}

/// What `SandboxView.files` shows of one agent's computer.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FilesRow {
    pub due_at: Option<DateTime<Utc>>,
    pub week_at: Option<DateTime<Utc>>,
    pub order_reason: Option<String>,
    pub failure: Option<String>,
    /// The last removal, until the next boot reports `running`.
    pub deleted_at: Option<DateTime<Utc>>,
    pub deleted_reason: Option<String>,
    pub deleted_idle_days: Option<i32>,
    pub deleted_by_name: Option<String>,
    /// (FIX-375) The computer has files on record.
    pub has_files: bool,
    /// (FIX-375) [`FILES_LAST_USED_AT`].
    pub last_used_at: Option<DateTime<Utc>>,
    /// (FIX-375) [`files_removal_at`].
    pub removal_at: Option<DateTime<Utc>>,
    /// (FIX-376, D-597) What the supervisor measured; all `None` before the first measurement and
    /// after a removal. Display only.
    pub used_bytes: Option<i64>,
    pub capacity_bytes: Option<i64>,
    pub used_complete: Option<bool>,
    pub used_measured_at: Option<DateTime<Utc>>,
}

/// (FIX-376) The measured size of the files, as the four columns the views read.
pub(crate) const USAGE_COLUMNS: &str = "s.home_used_bytes AS used_bytes,
                s.home_capacity_bytes AS capacity_bytes, s.home_used_complete AS used_complete,
                s.home_used_measured_at AS used_measured_at";

/// `days` is the instance's retention (`0` = off).
pub async fn files_of<'e, E: PgExecutor<'e>>(
    exec: E,
    agent: Uuid,
    days: i32,
) -> Result<Option<FilesRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT s.home_removal_due_at AS due_at, s.home_notice_week_at AS week_at,
                CASE WHEN s.home_delete_requested_at IS NOT NULL
                     THEN s.home_delete_reason END AS order_reason,
                s.home_delete_failure AS failure,
                CASE WHEN s.running_at IS NULL OR s.running_at < s.home_deleted_at
                     THEN s.home_deleted_at END AS deleted_at,
                s.home_deleted_reason AS deleted_reason,
                s.home_deleted_idle_days AS deleted_idle_days,
                (SELECT u.display_name FROM users u WHERE u.id = s.home_deleted_by) AS deleted_by_name,
                {HAS_FILES} AS has_files, {FILES_LAST_USED_AT} AS last_used_at,
                {removal} AS removal_at, {USAGE_COLUMNS}
         FROM sandboxes s WHERE s.agent_id = $1",
        removal = files_removal_at("$2")
    )))
    .bind(agent)
    .bind(days)
    .fetch_optional(exec)
    .await?)
}

/// (FIX-375, D-596, SEC-207 (2)) A page of the hosted agents of one organization that have a
/// sandbox row, with the computer's clock only: no turn, conversation or removal failure. The
/// caller has already passed the organization owner/admin gate. Keyset on `(sort_key, id)`.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OrgComputerRow {
    pub agent_id: Uuid,
    pub agent_name: String,
    pub agent_handle: String,
    pub workspace_id: Uuid,
    pub workspace_slug: String,
    pub workspace_name: String,
    pub personal_owner_id: Option<Uuid>,
    pub personal_owner_name: Option<String>,
    pub state: String,
    pub start_phase: Option<String>,
    pub paused: bool,
    pub has_files: bool,
    pub last_used_at: Option<DateTime<Utc>>,
    pub removal_at: Option<DateTime<Utc>>,
    pub removal_notice_sent: bool,
    pub removal_pending: bool,
    pub removed_at: Option<DateTime<Utc>>,
    pub used_bytes: Option<i64>,
    pub capacity_bytes: Option<i64>,
    pub used_complete: Option<bool>,
    pub used_measured_at: Option<DateTime<Utc>>,
    pub sort_key: String,
}

/// The order of the organization list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrgComputerSort {
    LastUsed,
    Removal,
    Name,
    /// Largest measured size first; unmeasured last.
    Size,
}

/// A time as a fixed-width text key (microseconds since the epoch, zero-padded); `none` sorts
/// last.
fn time_key(expr: &str) -> String {
    format!(
        "COALESCE(lpad((extract(epoch FROM {expr}) * 1000000)::bigint::text, 20, '0'),
                  '99999999999999999999')"
    )
}

/// `has_files`: `Some(b)` keeps only computers with (or without) files.
pub async fn org_computers<'e, E: PgExecutor<'e>>(
    exec: E,
    org: Uuid,
    days: i32,
    sort: OrgComputerSort,
    has_files: Option<bool>,
    after: Option<(&str, Uuid)>,
    fetch: i64,
) -> Result<Vec<OrgComputerRow>, DbError> {
    let key = match sort {
        OrgComputerSort::LastUsed => time_key(FILES_LAST_USED_AT),
        OrgComputerSort::Removal => time_key(&files_removal_sort_at("$2")),
        OrgComputerSort::Name => "lower(a.name)".to_owned(),
        // Descending as ascending text: the distance from the largest value; none sorts last.
        OrgComputerSort::Size => {
            "COALESCE(lpad((9223372036854775807 - s.home_used_bytes)::text, 20, '0'),
                  '99999999999999999999')"
                .to_owned()
        }
    };
    let (k, id) = after.map_or((None, None), |(k, i)| (Some(k), Some(i)));
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT * FROM (
           SELECT a.id AS agent_id, a.name AS agent_name, a.handle AS agent_handle,
                  w.id AS workspace_id, w.slug AS workspace_slug, w.name AS workspace_name,
                  pu.id AS personal_owner_id, pu.display_name AS personal_owner_name,
                  s.state, s.start_phase,
                  (a.frozen_at IS NOT NULL OR w.frozen_at IS NOT NULL
                   OR o.frozen_at IS NOT NULL) AS paused,
                  {HAS_FILES} AS has_files, {FILES_LAST_USED_AT} AS last_used_at,
                  {removal} AS removal_at,
                  (s.home_removal_due_at IS NOT NULL) AS removal_notice_sent,
                  (s.home_delete_requested_at IS NOT NULL) AS removal_pending,
                  CASE WHEN s.running_at IS NULL OR s.running_at < s.home_deleted_at
                       THEN s.home_deleted_at END AS removed_at,
                  {USAGE_COLUMNS},
                  ({key}) AS sort_key
             FROM agents a
             JOIN sandboxes s ON s.agent_id = a.id
             JOIN workspaces w ON w.id = a.workspace_id
             JOIN organizations o ON o.id = a.org_id
             LEFT JOIN users pu ON pu.id = w.personal_owner_user_id
            WHERE a.org_id = $1 AND a.kind = 'hosted'
              AND ($3::bool IS NULL OR {HAS_FILES} = $3)
         ) c
         WHERE $4::text IS NULL OR (c.sort_key COLLATE \"C\", c.agent_id) > ($4::text COLLATE \"C\", $5)
         ORDER BY c.sort_key COLLATE \"C\", c.agent_id LIMIT $6",
        removal = files_removal_at("$2")
    )))
    .bind(org)
    .bind(days)
    .bind(has_files)
    .bind(k)
    .bind(id)
    .bind(fetch)
    .fetch_all(exec)
    .await?)
}

/// (FIX-375, D-596, SEC-207 (1)) One workspace's computers in aggregate, for instance
/// administrators: counts and dates, never an agent's id, name or handle, and for a personal
/// workspace neither the person nor the workspace's own name.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WorkspaceComputersRow {
    pub org_id: Uuid,
    pub org_slug: String,
    pub org_name: String,
    pub workspace_id: Uuid,
    pub workspace_slug: String,
    pub workspace_name: String,
    pub personal: bool,
    pub computers: i64,
    pub running: i64,
    pub oldest_last_used_at: Option<DateTime<Utc>>,
    pub next_removal_at: Option<DateTime<Utc>>,
    pub removals_this_week: i64,
    /// (FIX-376) The sum of the measured computers' sizes (`None` when none is measured), and how
    /// many of `computers` are measured.
    pub used_bytes: Option<i64>,
    pub measured: i64,
    pub sort_key: String,
}

/// The order of the instance list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceComputersSort {
    OldestUnused,
    NextRemoval,
    Computers,
    /// Largest measured total first; workspaces without a measurement last.
    Size,
}

/// The whole instance, for the totals line.
#[derive(Debug, Clone, Copy, sqlx::FromRow)]
pub struct ComputersTotals {
    pub computers: i64,
    pub running: i64,
    pub removals_this_week: i64,
    /// (FIX-376) The sum of every measured computer's size, and how many are measured.
    pub used_bytes: Option<i64>,
    pub measured: i64,
}

/// A page of workspaces with at least one hosted sandbox. One aggregate with `GROUP BY`; no
/// per-agent row leaves the database.
pub async fn workspace_computers<'e, E: PgExecutor<'e>>(
    exec: E,
    days: i32,
    sort: WorkspaceComputersSort,
    after: Option<(&str, Uuid)>,
    fetch: i64,
) -> Result<Vec<WorkspaceComputersRow>, DbError> {
    let key = match sort {
        WorkspaceComputersSort::OldestUnused => {
            time_key("min(g.last_used_at) FILTER (WHERE g.has_files)")
        }
        WorkspaceComputersSort::NextRemoval => time_key("min(g.removal_sort_at)"),
        WorkspaceComputersSort::Computers => {
            "lpad((1000000000 - count(*) FILTER (WHERE g.has_files))::text, 12, '0')".to_owned()
        }
        WorkspaceComputersSort::Size => "CASE WHEN count(*) FILTER (WHERE g.has_files AND g.used_bytes IS NOT NULL) = 0
                  THEN '99999999999999999999'
                  ELSE lpad((9999999999999999999::numeric
                       - least(sum(g.used_bytes) FILTER (WHERE g.has_files), 9999999999999999999::numeric))::text, 20, '0') END"
            .to_owned(),
    };
    let (k, id) = after.map_or((None, None), |(k, i)| (Some(k), Some(i)));
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT * FROM (
           SELECT o.id AS org_id, o.slug AS org_slug, o.name AS org_name,
                  w.id AS workspace_id,
                  CASE WHEN w.personal THEN w.id::text ELSE w.slug END AS workspace_slug,
                  CASE WHEN w.personal THEN 'Personal workspace' ELSE w.name END AS workspace_name,
                  w.personal,
                  count(*) FILTER (WHERE g.has_files) AS computers,
                  count(*) FILTER (WHERE g.in_use) AS running,
                  min(g.last_used_at) FILTER (WHERE g.has_files) AS oldest_last_used_at,
                  min(g.removal_at) AS next_removal_at,
                  count(*) FILTER (WHERE g.removal_at <= now() + interval '7 days')
                      AS removals_this_week,
                  CASE WHEN count(*) FILTER (WHERE g.has_files AND g.used_bytes IS NOT NULL) = 0 THEN NULL
                     ELSE least(sum(g.used_bytes) FILTER (WHERE g.has_files), 9223372036854775807::numeric)::bigint END
                      AS used_bytes,
                  count(*) FILTER (WHERE g.has_files AND g.used_bytes IS NOT NULL) AS measured,
                  ({key}) AS sort_key
             FROM ({inner}) g
             JOIN workspaces w ON w.id = g.workspace_id
             JOIN organizations o ON o.id = w.org_id
            GROUP BY o.id, o.slug, o.name, w.id, w.slug, w.name, w.personal
         ) c
         WHERE $2::text IS NULL OR (c.sort_key COLLATE \"C\", c.workspace_id) > ($2::text COLLATE \"C\", $3)
         ORDER BY c.sort_key COLLATE \"C\", c.workspace_id LIMIT $4",
        inner = workspace_inner(),
    )))
    .bind(days)
    .bind(k)
    .bind(id)
    .bind(fetch)
    .fetch_all(exec)
    .await?)
}

/// One row per hosted sandbox, with the clock; `$1` is the retention.
fn workspace_inner() -> String {
    format!(
        "SELECT a.workspace_id, {HAS_FILES} AS has_files, ({IN_USE}) AS in_use,
                {FILES_LAST_USED_AT} AS last_used_at, {removal} AS removal_at,
                {sort_at} AS removal_sort_at, s.home_used_bytes AS used_bytes
           FROM sandboxes s JOIN agents a ON a.id = s.agent_id WHERE a.kind = 'hosted'",
        removal = files_removal_at("$1"),
        sort_at = files_removal_sort_at("$1")
    )
}

/// Totals over every hosted sandbox of the instance.
pub async fn computers_totals<'e, E: PgExecutor<'e>>(
    exec: E,
    days: i32,
) -> Result<ComputersTotals, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FILTER (WHERE g.has_files) AS computers,
                count(*) FILTER (WHERE g.in_use) AS running,
                count(*) FILTER (WHERE g.removal_at <= now() + interval '7 days')
                    AS removals_this_week,
                CASE WHEN count(*) FILTER (WHERE g.has_files AND g.used_bytes IS NOT NULL) = 0 THEN NULL
                     ELSE least(sum(g.used_bytes) FILTER (WHERE g.has_files), 9223372036854775807::numeric)::bigint END
                    AS used_bytes,
                count(*) FILTER (WHERE g.has_files AND g.used_bytes IS NOT NULL) AS measured
           FROM ({}) g",
        workspace_inner()
    )))
    .bind(days)
    .fetch_one(exec)
    .await?)
}

/// The recipients predicate (SEC-206 (5)): who already administers the agent or its freeze.
/// `{u}` is the user column or placeholder; `a`, `w` and `o` are the agent, workspace and
/// organization rows. A personal workspace belongs to its person alone; an administrator of the
/// organization is told for every other workspace; a freeze by an instance administrator is
/// lifted by an instance administrator only, so one is told too.
pub(crate) fn recipient_sql(u: &str) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM own_workspace_access oa WHERE oa.workspace_id = a.workspace_id
                   AND oa.user_id = {u} AND oa.role = 'owner')
          OR (NOT w.personal AND EXISTS (SELECT 1 FROM effective_org_members m
                   WHERE m.org_id = a.org_id AND m.user_id = {u} AND m.role IN ('owner', 'admin')))
          OR (EXISTS (SELECT 1 FROM users ia WHERE ia.id = {u} AND ia.is_instance_admin)
              AND (a.frozen_authority = 'instance_admin' OR w.frozen_authority = 'instance_admin'
                   OR o.frozen_authority = 'instance_admin')))"
    )
}

/// A person who is told, with the address the e-mail goes to.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Recipient {
    pub user_id: Uuid,
    pub email: String,
}

/// Who is told about the agent's files (the notice e-mail): at most 50, active people only.
pub async fn recipients<'e, E: PgExecutor<'e>>(
    exec: E,
    agent: Uuid,
) -> Result<Vec<Recipient>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT u.id AS user_id, u.email::text AS email FROM users u, agents a
           JOIN workspaces w ON w.id = a.workspace_id JOIN organizations o ON o.id = a.org_id
         WHERE a.id = $1 AND u.disabled_at IS NULL AND {}
         ORDER BY u.id LIMIT 50",
        recipient_sql("u.id")
    )))
    .bind(agent)
    .fetch_all(exec)
    .await?)
}

/// An agent of the workspace whose files are about to be removed, for the attention item.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Expiring {
    pub agent_id: Uuid,
    pub agent_name: String,
    pub due_at: DateTime<Utc>,
    pub idle_since: DateTime<Utc>,
    pub since: DateTime<Utc>,
}

/// The agents of the workspace whose files are due for removal, for `user` when they are among the
/// people who are told: from the week notice until a wake, Keep or the removal.
pub async fn expiring_for<'e, E: PgExecutor<'e>>(
    exec: E,
    workspace: Uuid,
    user: Uuid,
    limit: i64,
) -> Result<Vec<Expiring>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT a.id AS agent_id, a.name AS agent_name, s.home_removal_due_at AS due_at,
                {IDLE_SINCE} AS idle_since,
                s.home_notice_week_at AS since
         FROM sandboxes s JOIN agents a ON a.id = s.agent_id
           JOIN workspaces w ON w.id = a.workspace_id JOIN organizations o ON o.id = a.org_id
         WHERE a.workspace_id = $1 AND {HAS_HOME} AND s.home_delete_order_id IS NULL
           AND s.home_notice_week_at IS NOT NULL AND s.home_removal_due_at IS NOT NULL
           AND NOT (s.home_delete_requested_at IS NOT NULL AND s.home_delete_reason = 'requested')
           AND {}
         ORDER BY s.home_removal_due_at, a.id LIMIT $3",
        recipient_sql("$2")
    )))
    .bind(workspace)
    .bind(user)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// The removal the first turn delivered in `conversation` says once (C-1277 (7)): the removal of
/// the agent's files that the conversation has not been told about. Marks it as told, in the
/// delivering transaction (a delivery that rolls back tells nothing). A conversation made after
/// the removal has nothing to be told.
pub async fn take_removal_notice(
    conn: &mut PgConnection,
    conversation: Uuid,
) -> Result<Option<RemovalNotice>, DbError> {
    Ok(sqlx::query_as(
        "UPDATE conversations c SET home_removed_notice_at = s.home_deleted_at
         FROM sandboxes s
         WHERE c.id = $1 AND s.agent_id = c.agent_id AND s.home_deleted_at IS NOT NULL
           AND c.created_at < s.home_deleted_at
           AND c.home_removed_notice_at IS DISTINCT FROM s.home_deleted_at
         RETURNING s.home_deleted_at AS at, s.home_deleted_reason AS reason,
                   s.home_deleted_idle_days AS idle_days,
                   (SELECT u.display_name FROM users u WHERE u.id = s.home_deleted_by) AS by_name",
    )
    .bind(conversation)
    .fetch_optional(conn)
    .await?)
}

/// See [`take_removal_notice`].
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RemovalNotice {
    pub at: DateTime<Utc>,
    pub reason: Option<String>,
    pub idle_days: Option<i32>,
    pub by_name: Option<String>,
}

impl RemovalNotice {
    /// The one line the agent reads: when, why, and what is unchanged. Plain words (no internal
    /// references).
    pub fn line(&self) -> String {
        let when = self.at.format("%Y-%m-%d");
        let why = match (self.reason.as_deref(), &self.by_name, self.idle_days) {
            (Some("requested"), Some(who), _) => format!("by {who}"),
            (Some("requested"), None, _) => "at a person's request".to_owned(),
            (_, _, Some(n)) => format!("because it hadn't been used for {n} days"),
            _ => "because it hadn't been used for a long time".to_owned(),
        };
        format!(
            "Your computer's files were removed on {when} {why}. Your memories, skills and \
             instructions are unchanged; repositories, installed tools and other files you kept \
             on the computer are gone."
        )
    }
}
