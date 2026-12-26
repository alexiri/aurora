//! Background jobs run by every API replica (docs/05 §Background jobs).
//! Idempotent jobs run everywhere; singleton jobs take an advisory lock per run.

use aurora_config::AttachmentsSection;
use aurora_core::limits::{
    CALENDAR_INVITATION_RETENTION, CALENDAR_REPEATING_RETENTION, CHANNEL_LEDGER_RETENTION,
    RETENTION_PRUNE_BATCH, SESSION_PRUNE_GRACE, WEBHOOK_DELIVERY_MAX_PER_WEBHOOK,
    WEBHOOK_DELIVERY_RETENTION,
};
use aurora_db::PgPool;
use aurora_db::repo::{approvals, request_log};
use chrono::Utc;
use std::time::Duration;

/// `pending` past `deadline + APPROVAL_EXPIRY_GRACE` becomes `expired`.
pub const APPROVAL_EXPIRY_GRACE: Duration = Duration::from_secs(30);
/// Pending rows of gateways unseen this long become `abandoned`.
pub const GATEWAY_UNSEEN: Duration = Duration::from_secs(60);
pub const APPROVAL_SWEEP_EVERY: Duration = Duration::from_secs(10);
/// Lapsed connector-op lease sweep (BE-071).
pub const OP_LEASE_SWEEP_EVERY: Duration = Duration::from_secs(10);
pub const ATTACHMENT_SWEEP_EVERY: Duration = Duration::from_secs(3600);
/// Action-approval and peer-task expiry (docs/05 §Background jobs).
pub const ACTION_SWEEP_EVERY: Duration = Duration::from_secs(60);
/// Conversation retention sweep (phase 2, RFE-010, singleton).
pub const RETENTION_SWEEP_EVERY: Duration = Duration::from_secs(24 * 3600);
const RETENTION_JOB: &str = "conversation_retention";
const ATTACHMENT_SWEEP_JOB: &str = "attachment_sweep";
const SCIM_EXPIRY_JOB: &str = "scim_token_expiry";
const RETENTION_PRUNE_JOB: &str = "retention_prune";
pub const PARTITION_EVERY: Duration = Duration::from_secs(24 * 3600);
pub const PARTITIONS_AHEAD: u32 = 2;
const PARTITION_JOB: &str = "request_log_partitions";
/// Runtime daily rollup (P5-USAGE-1, C-1002, singleton); the first tick runs at start-up, so a restart
/// after downtime catches up at once.
pub const RUNTIME_ROLLUP_EVERY: Duration = Duration::from_secs(3600);
const RUNTIME_ROLLUP_JOB: &str = "runtime_daily_rollup";

/// One approval sweep; returns `(expired, abandoned)` counts.
pub async fn sweep_approvals(pool: &PgPool) -> Result<(usize, usize), aurora_db::DbError> {
    let expired = approvals::expire_overdue(pool, APPROVAL_EXPIRY_GRACE.as_secs_f64()).await?;
    let abandoned = approvals::abandon_unseen(pool, GATEWAY_UNSEEN.as_secs_f64()).await?;
    Ok((expired.len(), abandoned.len()))
}

/// (P4-011B-2, C-828) Approved parked approvals whose resume window ended unused -> `expired`,
/// each with the `approval_window_ended` notice in its conversation (no turn), in one transaction;
/// also refreshes the `aurora_approvals_parked_pending` gauge. Runs whatever the parking switch
/// says (D-264(b)). Returns how many windows ended.
pub async fn sweep_resume_windows(pool: &PgPool) -> Result<usize, aurora_core::ApiError> {
    let mut tx = pool.begin().await.map_err(aurora_db::DbError::from)?;
    let ended = approvals::expire_resume_windows(&mut tx).await?;
    for (id, _, conversation) in &ended {
        crate::domains::approvals::resume::notice(
            &mut tx,
            *conversation,
            *id,
            "approval_window_ended",
            "The approved request was not repeated in time; a new approval is needed.",
        )
        .await?;
    }
    tx.commit().await.map_err(aurora_db::DbError::from)?;
    if !ended.is_empty() {
        metrics::counter!("aurora_approvals_resume_expired_total").increment(ended.len() as u64);
    }
    if let Ok(n) = approvals::count_parked_pending(pool).await {
        metrics::gauge!("aurora_approvals_parked_pending").set(n as f64);
    }
    Ok(ended.len())
}

/// Delete `pending` attachments older than `ATTACH_PENDING_TTL` with their blobs, then blobs no
/// attachment row references (older than 1 h). Idempotent, safe on every replica. Returns the
/// number of rows plus orphan blobs removed.
pub async fn sweep_attachments(pool: &PgPool) -> Result<usize, aurora_core::ApiError> {
    let rows = crate::domains::attachments::sweep_pending(pool).await?;
    let orphans = crate::domains::attachments::sweep_orphan_blobs(pool).await?;
    Ok(rows + orphans)
}

/// Delete conversations past their org's retention window (singleton). `Ok(None)` when another
/// replica holds the lock, otherwise the number of conversations deleted.
pub async fn sweep_conversation_retention(
    pool: &PgPool,
    ceiling: Option<u32>,
) -> Result<Option<usize>, aurora_core::ApiError> {
    let ran = aurora_db::jobs::try_singleton(pool, RETENTION_JOB, || {
        crate::domains::conversations::lifecycle::sweep_retention(pool, ceiling)
    })
    .await?;
    ran.transpose()
}

/// Daily attachment sweep (phase 2, RFE-015, singleton): purge bytes past the org windows, remove
/// orphan blobs, reconcile the usage counters, raise quota notices. `Ok(None)` when another
/// replica holds the lock.
pub async fn sweep_attachment_storage(
    pool: &PgPool,
    cfg: &AttachmentsSection,
    mail: Option<&crate::domains::attachments::sweep::QuotaMail>,
) -> Result<Option<crate::domains::attachments::sweep::SweepReport>, aurora_core::ApiError> {
    let ran = aurora_db::jobs::try_singleton(pool, ATTACHMENT_SWEEP_JOB, || {
        crate::domains::attachments::sweep::run_with(pool, cfg, mail)
    })
    .await?;
    ran.transpose()
}

/// Runtime daily rollup (P5-USAGE-1, C-1002, singleton): recompute `runtime_daily` for every UTC day
/// touched by an open interval or one changed since the watermark. `Ok(None)` when another replica holds
/// the lock, otherwise the number of (agent, day) rows written.
pub async fn rollup_runtime_daily(pool: &PgPool) -> Result<Option<u64>, aurora_db::DbError> {
    let ran = aurora_db::jobs::try_singleton(pool, RUNTIME_ROLLUP_JOB, || async {
        let mut conn = pool.acquire().await?;
        let at = aurora_db::repo::usage::clock(&mut conn).await?;
        aurora_db::repo::usage::rollup_runtime(&mut conn, at).await
    })
    .await?;
    ran.transpose()
}

/// Create upcoming partitions and drop expired ones (singleton). `Ok(false)` when
/// another replica holds the lock.
pub async fn maintain_request_log(
    pool: &PgPool,
    retention_days: u32,
) -> Result<bool, aurora_db::DbError> {
    let ran = aurora_db::jobs::try_singleton(pool, PARTITION_JOB, || async {
        let now = Utc::now();
        request_log::ensure_partitions(pool, now, PARTITIONS_AHEAD).await?;
        request_log::drop_expired(pool, now, retention_days).await?;
        Ok::<_, aurora_db::DbError>(())
    })
    .await?;
    match ran {
        None => Ok(false),
        Some(r) => r.map(|()| true),
    }
}

/// What one daily retention-pruning pass removed (FIX-111).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PruneReport {
    pub channel_inbox: u64,
    pub channel_ops: u64,
    pub channel_cards: u64,
    pub link_requests: u64,
    pub sessions: u64,
    pub cli_logins: u64,
    pub context_credentials: u64,
    pub webhook_deliveries: u64,
    /// (P5-CALINV) Calendar invitation rows past retention, and rate-limit ledger rows past two days.
    pub calendar_invitations: u64,
    /// (P5-SCHED-ONCE, C-1092) Done one-time schedules past `SCHEDULE_DONE_RETENTION`.
    pub schedules_done: u64,
    /// (FIX-236, C-1164) Emergency access rows past their 400-day retention.
    pub emergency_access: u64,
    /// (P5-SKILLS-1, C-1175) Skill uses past `SKILL_USE_RETENTION_DAYS`.
    pub skill_uses: u64,
    /// (C-1288) Start times of computers older than 30 days.
    pub sandbox_starts: u64,
}

/// Run one batched delete until a batch comes back short (each statement removes at most
/// `RETENTION_PRUNE_BATCH` rows, so no lock is held for long).
async fn drain<F, Fut>(mut one: F) -> Result<u64, aurora_db::DbError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<u64, aurora_db::DbError>>,
{
    let batch = u64::try_from(RETENTION_PRUNE_BATCH).unwrap_or(u64::MAX);
    let mut total = 0;
    loop {
        let n = one().await?;
        total += n;
        if n < batch {
            return Ok(total);
        }
    }
}

/// The body of the daily retention pass (docs/05 §Background jobs "Retention pruning"):
/// terminal channel ledger rows older than `CHANNEL_LEDGER_RETENTION` (a pending deprovision
/// op survives), expired link requests, sessions and context credentials past
/// `SESSION_PRUNE_GRACE`, webhook deliveries past `WEBHOOK_DELIVERY_RETENTION` or over the
/// per-webhook cap. Used action tokens are pruned where they are consumed.
pub async fn run_retention_prune(pool: &PgPool) -> Result<PruneReport, aurora_db::DbError> {
    use aurora_db::repo::retention as r;
    let ledger = CHANNEL_LEDGER_RETENTION.as_secs_f64();
    let grace = SESSION_PRUNE_GRACE.as_secs_f64();
    let hooks = WEBHOOK_DELIVERY_RETENTION.as_secs_f64();
    let b = RETENTION_PRUNE_BATCH;
    Ok(PruneReport {
        channel_inbox: drain(|| r::prune_channel_inbox(pool, ledger, b)).await?,
        channel_ops: drain(|| r::prune_channel_ops(pool, ledger, b)).await?,
        channel_cards: drain(|| r::prune_channel_cards(pool, ledger, b)).await?,
        link_requests: drain(|| r::prune_link_requests(pool, ledger, b)).await?,
        sessions: drain(|| r::prune_sessions(pool, grace, b)).await?,
        cli_logins: drain(|| r::prune_cli_logins(pool, grace, b)).await?,
        context_credentials: drain(|| r::prune_context_credentials(pool, grace, b)).await?,
        webhook_deliveries: drain(|| r::prune_webhook_deliveries_by_age(pool, hooks, b)).await?
            + drain(|| {
                r::prune_webhook_deliveries_over_cap(pool, WEBHOOK_DELIVERY_MAX_PER_WEBHOOK, b)
            })
            .await?,
        calendar_invitations: drain(|| {
            aurora_db::repo::calendar_invitations::prune_invitations(
                pool,
                CALENDAR_INVITATION_RETENTION.as_secs_f64(),
                CALENDAR_REPEATING_RETENTION.as_secs_f64(),
                b,
            )
        })
        .await?
            + drain(|| aurora_db::repo::calendar_invitations::prune_sends(pool, b)).await?,
        schedules_done: drain(|| crate::domains::schedules::service::prune_done(pool, b)).await?,
        emergency_access: drain(|| {
            aurora_db::repo::emergency_access::prune(
                pool,
                aurora_core::limits::EMERGENCY_ACCESS_RETENTION_DAYS,
            )
        })
        .await?,
        skill_uses: drain(|| {
            aurora_db::repo::skills::prune_uses(
                pool,
                aurora_core::limits::SKILL_USE_RETENTION_DAYS,
                b,
            )
        })
        .await?,
        sandbox_starts: drain(|| aurora_db::repo::sandbox_starts::prune(pool, b)).await?,
    })
}

/// The daily retention pass as a singleton: `Ok(None)` when another replica holds the lock.
pub async fn sweep_retention_prune(
    pool: &PgPool,
) -> Result<Option<PruneReport>, aurora_db::DbError> {
    aurora_db::jobs::try_singleton(pool, RETENTION_PRUNE_JOB, || run_retention_prune(pool))
        .await?
        .transpose()
}

/// What one tool-problem retention pass removed (P6-FRIC-1A, C-1198).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ToolProblemPrune {
    pub reports: u64,
    pub tool_calls: u64,
}

/// How often tool-problem ignores that were set for a time are looked at.
pub const FRICTION_IGNORE_EXPIRY_EVERY: Duration = Duration::from_secs(600);
const FRICTION_IGNORE_EXPIRY_JOB: &str = "friction_ignore_expiry";

/// (P6-FRIC-1B, C-1199) Tool-problem states ignored until a time that has passed go back to
/// unresolved. Singleton: `Ok(None)` when another replica holds the lock, otherwise how many.
pub async fn sweep_friction_ignore_expiry(
    pool: &PgPool,
) -> Result<Option<usize>, aurora_core::ApiError> {
    let ran = aurora_db::jobs::try_singleton(pool, FRICTION_IGNORE_EXPIRY_JOB, || {
        crate::domains::friction::triage::expire_ignores(pool)
    })
    .await?;
    ran.transpose()
}

/// Runs [`sweep_friction_ignore_expiry`] on its own timer.
fn spawn_friction_ignore_expiry(pool: PgPool) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(FRICTION_IGNORE_EXPIRY_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match sweep_friction_ignore_expiry(&pool).await {
                Ok(Some(n)) if n > 0 => tracing::info!(returned = n, "tool problem ignore expiry"),
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e.message(), "tool problem ignore expiry failed")
                }
            }
        }
    });
}

const TOOL_PROBLEM_PRUNE_JOB: &str = "tool_problem_retention";

/// Rows one statement of the tool-problem retention removes.
const TOOL_PROBLEM_PRUNE_BATCH: i64 = 1000;

/// (P6-FRIC-1A, C-1194, C-1198) Deletes tool-problem reports older than `report_days` and
/// `platform_tool_calls` older than `request_log_days`, in bounded batches. Issue counters and
/// reporter rows stay. Singleton: `Ok(None)` when another replica holds the lock.
pub async fn sweep_tool_problem_retention(
    pool: &PgPool,
    report_days: u32,
    request_log_days: u32,
) -> Result<Option<ToolProblemPrune>, aurora_db::DbError> {
    use aurora_db::repo::friction;
    let days = |d: u32| i32::try_from(d).unwrap_or(i32::MAX);
    let (reports, calls) = (days(report_days), days(request_log_days));
    aurora_db::jobs::try_singleton(pool, TOOL_PROBLEM_PRUNE_JOB, || async move {
        let mut out = ToolProblemPrune::default();
        loop {
            let n = friction::prune_reports(pool, reports, TOOL_PROBLEM_PRUNE_BATCH).await?;
            out.reports += n;
            if n < TOOL_PROBLEM_PRUNE_BATCH.unsigned_abs() {
                break;
            }
        }
        loop {
            let n = friction::prune_tool_calls(pool, calls, TOOL_PROBLEM_PRUNE_BATCH).await?;
            out.tool_calls += n;
            if n < TOOL_PROBLEM_PRUNE_BATCH.unsigned_abs() {
                break;
            }
        }
        Ok(out)
    })
    .await?
    .transpose()
}

/// How often a replica looks whether a day of failed-call counts is due.
pub const FRICTION_SIGNALS_EVERY: Duration = Duration::from_secs(600);
const FRICTION_SIGNALS_JOB: &str = "friction_signals";

/// (P6-FRIC-2, C-1204) Counts the failed calls of one UTC day, replacing its rows. Returns how
/// many rows the day has. [`sweep_friction_signals`] is the job.
pub async fn compute_friction_signals_day(
    pool: &PgPool,
    day: chrono::NaiveDate,
) -> Result<usize, aurora_db::DbError> {
    crate::domains::friction::signals::compute_day(pool, day).await
}

/// (P6-FRIC-2, C-1204) The `friction_signals` job at `now`: the due days of the last 7 that have
/// no rows (yesterday is due from 00:30 UTC), then the rows older than `retention_days` go.
/// Singleton: `Ok(None)` when another replica holds the lock.
pub async fn sweep_friction_signals(
    pool: &PgPool,
    now: chrono::DateTime<Utc>,
    retention_days: u32,
) -> Result<Option<crate::domains::friction::signals::SweepReport>, aurora_db::DbError> {
    aurora_db::jobs::try_singleton(pool, FRICTION_SIGNALS_JOB, || {
        crate::domains::friction::signals::sweep(pool, now, retention_days)
    })
    .await?
    .transpose()
}

/// Runs [`sweep_friction_signals`] at start-up and then once for each day that falls due.
fn spawn_friction_signals(
    pool: PgPool,
    ops: std::sync::Arc<arc_swap::ArcSwap<aurora_config::ApiConfig>>,
) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(FRICTION_SIGNALS_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The newest due day this replica has swept.
        let mut swept = None;
        loop {
            tick.tick().await;
            let now = Utc::now();
            let due = crate::domains::friction::signals::last_due_day(now);
            if swept == Some(due) {
                continue;
            }
            let retention = ops.load().tool_problems.report_retention_days;
            match sweep_friction_signals(&pool, now, retention).await {
                Ok(Some(r)) => {
                    swept = Some(due);
                    tracing::info!(report = ?r, "tool problem failed-call counts");
                }
                // Another replica is at it: look again at the next tick.
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "tool problem failed-call counts failed"),
            }
        }
    });
}

/// (FIX-111) Approved reach grants past `expires_at` become `expired` (every 60 s,
/// idempotent). Returns how many expired.
pub async fn expire_reach_grants(pool: &PgPool) -> Result<u64, aurora_db::DbError> {
    aurora_db::repo::reach_grants::expire_due(pool).await
}

/// (P4-GRP-2, FIX-081) One SCIM token expiry-notice pass: for every live token expiring within
/// 14 days (and again within 1 day) write a non-critical `scim_token.expiry_notice` audit row
/// (the in-app notice; once per token per threshold — the repo query checks the audit log) and
/// e-mail the organization's owners and admins through the channel quota notices use (`mail`:
/// `None` = e-mail off). Singleton: `Ok(None)` when another replica holds the lock. Returns the
/// number of notices written.
pub async fn sweep_scim_token_expiry(
    pool: &PgPool,
    mail: Option<&crate::domains::attachments::sweep::QuotaMail>,
) -> Result<Option<usize>, aurora_core::ApiError> {
    let ran = aurora_db::jobs::try_singleton(pool, SCIM_EXPIRY_JOB, || {
        run_scim_expiry_notices(pool, mail)
    })
    .await?
    .transpose()
    .map_err(aurora_core::ApiError::from)?;
    Ok(ran)
}

/// E-mail the owners/admins of `org` that the SCIM token `name` expires (platform voice: the
/// token name, the date and a dashboard link; never token material).
async fn mail_scim_expiry(
    pool: &PgPool,
    m: &crate::domains::attachments::sweep::QuotaMail,
    org: uuid::Uuid,
    token_name: &str,
    expires_at: chrono::DateTime<Utc>,
    days: i64,
) {
    use crate::domains::auth::mail::Mail;
    let Ok((org_name, slug, owners)) =
        aurora_db::repo::approval_notify::org_owners(pool, org).await
    else {
        return;
    };
    let when = if days <= 1 {
        "within a day"
    } else {
        "within 14 days"
    };
    let subject = format!(
        "{}: a directory-sync token expires {when}",
        aurora_core::sanitize::one_line(&org_name, 80)
    );
    let intro = format!(
        "The provisioning token \"{}\" of {} expires on {}. Create a new token under \
         Organization settings → Directory sync before then, or your identity provider's \
         provisioning stops.",
        aurora_core::sanitize::one_line(token_name, 80),
        aurora_core::sanitize::one_line(&org_name, 80),
        expires_at.format("%Y-%m-%d %H:%M UTC"),
    );
    let link = format!(
        "{}/o/{slug}/settings/directory",
        m.external_url.trim_end_matches('/')
    );
    for (_, email) in owners {
        if let Err(e) = m
            .mailer
            .send(Mail::new(&email, &subject, &intro, &link))
            .await
        {
            tracing::error!(error = %e, "scim token expiry e-mail failed");
        }
    }
}

/// The body of the SCIM token expiry-notice pass (the singleton's closure; returns the
/// number of notices written).
async fn run_scim_expiry_notices(
    pool: &PgPool,
    mail: Option<&crate::domains::attachments::sweep::QuotaMail>,
) -> Result<usize, aurora_db::DbError> {
    let now = Utc::now();
    let mut notices = 0;
    for days in [14i64, 1] {
        let due = aurora_db::repo::scim::tokens_expiring_within(pool, days, now).await?;
        for (id, org, name, expires_at) in due {
            let ev = crate::audit::AuditEvent::new(
                crate::audit::AuditActor {
                    kind: "service",
                    id: None,
                    label: "scim".to_owned(),
                    source: "api",
                    ip: None,
                },
                "scim_token.expiry_notice",
                crate::audit::Outcome::Success,
            )
            .org(org)
            .target("scim_token", id)
            .metadata(serde_json::json!({
                "name": name,
                "expires_at": expires_at,
                "threshold_days": days,
            }));
            // Non-critical: a lost notice row is re-raised on the next daily pass.
            if let Err(e) = crate::audit::insert_tx(&mut *pool.acquire().await?, &ev).await {
                tracing::warn!(error = %e, "scim: expiry notice failed");
            } else {
                notices += 1;
                // The e-mail follows the audit row, so it is sent once per token and
                // threshold (the row is what the next pass looks for).
                if let Some(m) = mail {
                    mail_scim_expiry(pool, m, org, &name, expires_at, days).await;
                }
            }
        }
    }
    Ok(notices)
}

/// (P6-LIM-8, C-1277) The idle-retention sweep of agents' computer files runs hourly.
pub const HOME_RETENTION_EVERY: Duration = Duration::from_secs(3600);
const HOME_RETENTION_JOB: &str = "home_idle_retention";

/// (P6-LIM-8, D-593, C-1277) One pass of the idle-retention sweep: notices, due dates and the
/// idle removal *orders* (never a deletion: a runner carries an order out). Singleton: `Ok(None)`
/// when another replica holds the lock. `now` is the clock the pass is driven by; the job passes
/// the wall clock and a test a later one. `retention_days` is `hosted.home_idle_retention_days`
/// (`0` = never remove). `mail = None`: e-mail off.
pub async fn sweep_home_retention(
    pool: &PgPool,
    mail: Option<&crate::domains::attachments::sweep::QuotaMail>,
    retention_days: u32,
    now: chrono::DateTime<Utc>,
) -> Result<Option<crate::domains::hosted::home_retention::SweepReport>, aurora_core::ApiError> {
    aurora_db::jobs::try_singleton(pool, HOME_RETENTION_JOB, || {
        crate::domains::hosted::home_retention::sweep(pool, mail, retention_days, now)
    })
    .await?
    .transpose()
}

/// The hourly tick of [`sweep_home_retention`]; the setting and the e-mail switch are read at
/// every tick, so a changed setting applies to the next pass.
pub fn spawn_home_retention(
    pool: PgPool,
    ops: std::sync::Arc<arc_swap::ArcSwap<aurora_config::ApiConfig>>,
    quota_mail: crate::domains::attachments::sweep::QuotaMail,
) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(HOME_RETENTION_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let cfg = ops.load_full();
            let mail = cfg
                .approvals
                .email_notifications
                .then(|| quota_mail.clone());
            match sweep_home_retention(
                &pool,
                mail.as_ref(),
                cfg.hosted.home_idle_retention_days,
                Utc::now(),
            )
            .await
            {
                Ok(Some(r)) if r != Default::default() => {
                    tracing::info!(report = ?r, "home retention sweep")
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e.message(), "home retention sweep failed"),
            }
        }
    });
}

/// (P6-PINGS, D-519(f), C-1187) One e-mail per expiry date of a token that backs a chat presence
/// and is not renewed automatically, 14 days before: to the people who manage the account (the
/// workspace's own owners, or the organization's owners and admins). The claim is one `UPDATE`,
/// so every replica may run this; `mail = None` (e-mail off) claims nothing, so the notice goes
/// once e-mail is on. The pass also sends any "replace this token now" e-mail its report did not.
/// Returns the e-mails sent.
pub async fn sweep_token_expiry(
    pool: &PgPool,
    mail: Option<&crate::domains::attachments::sweep::QuotaMail>,
) -> Result<usize, aurora_core::ApiError> {
    let Some(mail) = mail else {
        return Ok(0);
    };
    let mut sent = send_replace_notices(pool, mail, None).await?;
    for claimed in aurora_db::repo::attention::claim_expiry_notices(pool).await? {
        sent += mail_token_expiry(pool, mail, &claimed).await?;
    }
    Ok(sent)
}

/// (C-1187) One e-mail per token that has to be replaced now (a rotation that could not be
/// stored), to the same people, until a new token is stored. `only` limits it to a connection.
pub async fn send_replace_notices(
    pool: &PgPool,
    mail: &crate::domains::attachments::sweep::QuotaMail,
    only: Option<uuid::Uuid>,
) -> Result<usize, aurora_core::ApiError> {
    let mut sent = 0;
    for claimed in aurora_db::repo::attention::claim_replace_notices(pool, only).await? {
        sent += mail_token_expiry(pool, mail, &claimed).await?;
    }
    Ok(sent)
}

async fn mail_token_expiry(
    pool: &PgPool,
    m: &crate::domains::attachments::sweep::QuotaMail,
    claimed: &aurora_db::repo::attention::ClaimedExpiry,
) -> Result<usize, aurora_core::ApiError> {
    use crate::domains::auth::mail::Mail;
    let rows = aurora_db::repo::attention::expiring_tokens(
        pool,
        claimed.org_id,
        claimed.workspace_id,
        i64::from(i32::MAX),
    )
    .await?;
    let Some(row) = rows.into_iter().find(|r| r.id == claimed.id) else {
        return Ok(0);
    };
    let (subject, detail) = crate::domains::attention::text::token_text(&row);
    let Some((org_slug, ws_slug)) =
        aurora_db::repo::contacts::slugs(pool, claimed.org_id, claimed.workspace_id).await?
    else {
        return Ok(0);
    };
    let path = match &ws_slug {
        Some(ws) => aurora_core::dash_paths::ws_accounts(&org_slug, ws),
        None => aurora_core::dash_paths::org_accounts(&org_slug),
    };
    let to: Vec<String> = sqlx::query_scalar(match claimed.workspace_id {
        Some(_) => {
            "SELECT u.email::text FROM own_workspace_access a \
             JOIN users u ON u.id = a.user_id AND u.disabled_at IS NULL \
             WHERE a.workspace_id = $1 AND a.role = 'owner' ORDER BY u.id LIMIT 50"
        }
        None => {
            "SELECT u.email::text FROM effective_org_members m \
             JOIN users u ON u.id = m.user_id AND u.disabled_at IS NULL \
             WHERE m.org_id = $1 AND m.role IN ('owner', 'admin') ORDER BY u.id LIMIT 50"
        }
    })
    .bind(claimed.workspace_id.unwrap_or(claimed.org_id))
    .fetch_all(pool)
    .await
    .map_err(aurora_db::DbError::from)?;
    let link = format!("{}{path}", m.external_url.trim_end_matches('/'));
    let mut sent = 0;
    for email in to {
        match m
            .mailer
            .send(Mail::new(&email, &subject, &detail, &link))
            .await
        {
            Ok(()) => sent += 1,
            Err(e) => tracing::error!(error = %e, "token expiry e-mail failed"),
        }
    }
    Ok(sent)
}

/// `COUNTER_PRUNE_INTERVAL`.
pub const COUNTER_PRUNE_INTERVAL: Duration = Duration::from_secs(60);
/// `COUNTER_PRUNE_BATCH`.
pub const COUNTER_PRUNE_BATCH: i64 = 5_000;

/// Preview housekeeping (docs/05 §Background jobs): clear the stale wake/start stamps of
/// `sandboxes` past their windows, prune expired preview sessions/grants and stale relay
/// replicas, and set the `aurora_preview_shares` gauge (active shares per org). Idempotent,
/// safe on every replica (P4-PRV-2).
pub async fn preview_housekeeping(pool: &PgPool) -> Result<u64, aurora_db::DbError> {
    let cleared = {
        let mut conn = pool.acquire().await.map_err(aurora_db::DbError::from)?;
        let cleared =
            aurora_db::repo::preview_shares::clear_stale_sandbox_stamps(&mut conn).await?;
        drop(conn);
        let pruned = aurora_db::repo::preview_relay::prune_preview_expiries(pool).await?;
        let replicas = aurora_db::repo::preview_relay::prune_stale_relay_replicas(pool).await?;
        tracing::debug!(cleared, pruned, replicas, "preview housekeeping");
        cleared + pruned + replicas
    };
    // Labelled by `state` only (FIX-090): a tenant's slug is not a metric label.
    let counts: Vec<(String, i64)> =
        sqlx::query_as("SELECT state, count(*) FROM preview_shares GROUP BY state")
            .fetch_all(pool)
            .await?;
    for state in ["active", "paused"] {
        let n = counts
            .iter()
            .find(|(s, _)| s == state)
            .map_or(0, |(_, n)| *n);
        metrics::gauge!("aurora_preview_shares", "state" => state).set(n as f64);
        tracing::trace!(state, shares = n, "preview shares gauge");
    }
    Ok(cleared)
}

/// (FIX-236, C-1164) The emergency-access expiry sweep: every API replica, every minute, ends
/// the grants whose `expires_at` passed (`end_reason = 'expired'`, one critical audit row each).
/// Use never waits for it: every check reads `expires_at > now()` itself. Idempotent.
pub const EMERGENCY_SWEEP_EVERY: Duration = Duration::from_secs(60);

pub fn spawn_emergency_expiry(state: crate::app::AppState) {
    crate::domains::emergency_access::service::spawn_emergency_expiry(state);
}

/// (P6-XORG-1 security review) The stored reach of the organizations with links across
/// organizations, recomputed every minute under the instance ceiling in force (see
/// `governance::service::refresh_cross_org_reaches`): the bound on how long the governance gate
/// can compare a reach older than an instance change. Every API replica; idempotent (a reach
/// that did not move writes nothing).
pub const CROSS_ORG_REACH_EVERY: Duration = Duration::from_secs(60);

pub fn spawn_cross_org_reach_refresh(state: crate::app::AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(CROSS_ORG_REACH_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match crate::domains::governance::service::refresh_cross_org_reaches(&state).await {
                Ok(c) if !c.is_empty() => {
                    tracing::info!(
                        organizations = c.len(),
                        "cross-organization reach refreshed"
                    );
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e.message(), "cross-organization reach refresh failed");
                }
            }
        }
    });
}

/// (P4-SSH-2, C-794) The stale-session sweep: every API replica, every 30 s, closes the open
/// `ssh_sessions` rows whose lease passed (`SKIP LOCKED`, the guarded close-exactly-once
/// transition, one `agent.ssh.close` row each). A no-op while `ssh.enabled` is off.
pub const SSH_SWEEP_EVERY: Duration = Duration::from_secs(30);

pub fn spawn_ssh_sweep(state: crate::app::AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SSH_SWEEP_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if !state.config.ssh.enabled {
                continue;
            }
            match crate::domains::ssh::sessions::sweep(&state).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(closed = n, "ssh sessions closed: lease expired"),
                Err(e) => tracing::warn!(error = %e.message(), "ssh session sweep failed"),
            }
        }
    });
}

/// (P4-UTOK, SEC-112) The token custody sweep: every API replica, every minute, discards the
/// per-op token copies of finished ops and the sealed values of ended tokens that an earlier
/// discard left behind. Idempotent.
pub const USER_TOKEN_SWEEP_EVERY: Duration = Duration::from_secs(60);

pub fn spawn_user_token_sweep(state: crate::app::AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(USER_TOKEN_SWEEP_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match crate::domains::user_tokens::custody::sweep(&state).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(pruned = n, "user token custody sweep"),
                Err(e) => tracing::warn!(error = %e.message(), "user token custody sweep failed"),
            }
        }
    });
}

/// (P4-EVAL-2, D-294) Eval retention: finished runs older than `EVAL_RUN_RETENTION`, their results
/// and their eval conversations are deleted through the normal delete path. Singleton across
/// replicas; `Ok(None)` when another replica holds the lock.
pub const EVAL_RETENTION_EVERY: Duration = Duration::from_secs(3600);
const EVAL_RETENTION_JOB: &str = "eval_retention";

pub async fn sweep_eval_retention(pool: &PgPool) -> Result<Option<usize>, aurora_core::ApiError> {
    let ran = aurora_db::jobs::try_singleton(pool, EVAL_RETENTION_JOB, || {
        crate::domains::evals::runs::sweep_retention(pool)
    })
    .await?;
    ran.transpose()
}

pub fn spawn_eval_retention(pool: PgPool) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(EVAL_RETENTION_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match sweep_eval_retention(&pool).await {
                Ok(Some(n)) if n > 0 => tracing::info!(deleted = n, "eval retention"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e.message(), "eval retention failed"),
            }
        }
    });
}

/// Run the preview-housekeeping arm on this replica every [`PREVIEW_HOUSEKEEPING_EVERY`].
pub const PREVIEW_HOUSEKEEPING_EVERY: Duration = Duration::from_secs(60);

pub fn spawn_preview_housekeeping(pool: PgPool) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(PREVIEW_HOUSEKEEPING_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match preview_housekeeping(&pool).await {
                Ok(n) if n > 0 => tracing::debug!(cleared = n, "preview housekeeping"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "preview housekeeping failed"),
            }
        }
    });
}

/// (phase 4, P4-CNT) One `counters_prune` pass: delete dead rows (`expires_at < now()`) of
/// `rate_limit_windows` and `rate_limit_buckets`, `FOR UPDATE SKIP LOCKED`, in batches. Safe on
/// every replica at once. Returns the number of rows deleted.
pub async fn prune_counters(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let mut total = 0;
    loop {
        let n = aurora_db::counters::prune(pool, COUNTER_PRUNE_BATCH).await?;
        total += n;
        // A full batch in either table means more may be waiting.
        if n < u64::try_from(COUNTER_PRUNE_BATCH).unwrap_or(u64::MAX) {
            break;
        }
    }
    if total > 0 {
        metrics::counter!("aurora_counters_pruned_total").increment(total);
    }
    Ok(total)
}

/// Run the `counters_prune` arm on this replica every [`COUNTER_PRUNE_INTERVAL`].
pub fn spawn_counters_prune(pool: PgPool) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(COUNTER_PRUNE_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if let Err(e) = prune_counters(&pool).await {
                tracing::warn!(error = %e, "counters prune failed");
            }
        }
    });
}

/// Start all jobs on the current runtime. Tasks end with the runtime.
///
/// `ops` is the live operational settings cell (SET-5): retention, attachment ceilings and the
/// quota-mail switch are read at every sweep, so a changed setting applies to the next one.
pub fn spawn(
    pool: PgPool,
    ops: std::sync::Arc<arc_swap::ArcSwap<aurora_config::ApiConfig>>,
    quota_mail: crate::domains::attachments::sweep::QuotaMail,
) {
    spawn_friction_ignore_expiry(pool.clone());
    spawn_friction_signals(pool.clone(), ops.clone());
    spawn_home_retention(pool.clone(), ops.clone(), quota_mail.clone());
    let rp = pool.clone();
    let sweep_ops = ops.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(RETENTION_SWEEP_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let cfg = sweep_ops.load_full();
            let conversation_days_max = cfg.retention.conversation_days_max;
            let attachments: AttachmentsSection = cfg.attachments.clone();
            // `approvals.email_notifications = false` switches the quota notices off too.
            let quota_mail = cfg
                .approvals
                .email_notifications
                .then(|| quota_mail.clone());
            match sweep_conversation_retention(&rp, conversation_days_max).await {
                Ok(Some(n)) if n > 0 => tracing::info!(deleted = n, "conversation retention sweep"),
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e.message(), "conversation retention sweep failed")
                }
            }
            // (RFE-011a) Approval e-mail claims are pruned with the daily retention pass.
            if let Err(e) = aurora_db::repo::approval_notify::prune_notifications(
                &rp,
                crate::domains::approvals::notify::CLAIM_RETENTION_DAYS,
            )
            .await
            {
                tracing::warn!(error = %e, "approval notification pruning failed");
            }
            // (P4-011B-3) Web Push claims are pruned with them.
            if let Err(e) = aurora_db::repo::push::prune_claims(
                &rp,
                crate::domains::approvals::notify::CLAIM_RETENTION_DAYS,
            )
            .await
            {
                tracing::warn!(error = %e, "approval push claim pruning failed");
            }
            // The attachment sweep shares this daily tick (docs/05 §Background jobs).
            match sweep_attachment_storage(&rp, &attachments, quota_mail.as_ref()).await {
                Ok(Some(r)) if r != Default::default() => {
                    tracing::info!(report = ?r, "attachment storage sweep")
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e.message(), "attachment storage sweep failed"),
            }
            // (FIX-111) The documented retention-pruning pass shares the daily tick too.
            match sweep_retention_prune(&rp).await {
                Ok(Some(r)) if r != PruneReport::default() => {
                    tracing::info!(report = ?r, "retention pruning")
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "retention pruning failed"),
            }
            // (P6-FRIC-1A, C-1198) And the tool-problem reports and platform tool calls.
            match sweep_tool_problem_retention(
                &rp,
                cfg.tool_problems.report_retention_days,
                cfg.retention.request_log_days,
            )
            .await
            {
                Ok(Some(r)) if r != ToolProblemPrune::default() => {
                    tracing::info!(report = ?r, "tool problem retention")
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "tool problem retention failed"),
            }
            // (P6-PINGS, C-1187) So do the expiry warnings of tracker tokens.
            match sweep_token_expiry(&rp, quota_mail.as_ref()).await {
                Ok(n) if n > 0 => tracing::info!(mails = n, "token expiry notices"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e.message(), "token expiry sweep failed"),
            }
            // (P4-GRP-2) SCIM token expiry notices share the daily tick as well.
            match sweep_scim_token_expiry(&rp, quota_mail.as_ref()).await {
                Ok(Some(n)) if n > 0 => tracing::info!(notices = n, "scim token expiry notices"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e.message(), "scim token expiry sweep failed"),
            }
        }
    });
    let up = pool.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(RUNTIME_ROLLUP_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match rollup_runtime_daily(&up).await {
                Ok(Some(n)) if n > 0 => tracing::info!(rows = n, "runtime daily rollup"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "runtime daily rollup failed"),
            }
        }
    });
    let ap = pool.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(ACTION_SWEEP_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match crate::domains::action_approvals::service::sweep(&ap).await {
                Ok(n) if n > 0 => tracing::info!(expired = n, "action-approval sweep"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e.message(), "action-approval sweep failed"),
            }
            match crate::domains::peer_tasks::service::sweep(&ap).await {
                Ok(n) if n > 0 => tracing::info!(closed = n, "peer-task sweep"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e.message(), "peer-task sweep failed"),
            }
            match crate::domains::access_requests::service::sweep(&ap).await {
                Ok(n) if n > 0 => tracing::info!(expired = n, "access-request expiry"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e.message(), "access-request expiry failed"),
            }
            match expire_reach_grants(&ap).await {
                Ok(n) if n > 0 => tracing::info!(expired = n, "reach-grant expiry"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "reach-grant expiry failed"),
            }
            // (P5-UX-5, C-920) Pending workspace access past `PENDING_ACCESS_TTL`; idempotent on every replica.
            match crate::domains::tenancy::pending_access::sweep_expired(&ap).await {
                Ok(n) if n > 0 => tracing::info!(expired = n, "pending workspace access expiry"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "pending workspace access expiry failed"),
            }
        }
    });
    let cp = pool.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(OP_LEASE_SWEEP_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match crate::domains::connectors::ops::sweep_lapsed(&cp).await {
                Ok(n) if n > 0 => tracing::info!(moved = n, "connector op lease sweep"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e.message(), "connector op lease sweep failed"),
            }
            // (FIX-158, D-319) A chat receipt never sticks: orphans are cleared here.
            match crate::domains::channels::mirror::sweep_orphan_receipts(&cp).await {
                Ok(n) if n > 0 => tracing::info!(cleared = n, "orphan receipt sweep"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e.message(), "orphan receipt sweep failed"),
            }
            // (P6-CHL-2) A chat post held too long is given up, connector or no connector.
            if let Err(e) = crate::domains::channels::space_gate::drop_stale(&cp).await {
                tracing::warn!(error = %e.message(), "stale held post sweep failed");
            }
            // (P4-NARR) Late collapses and trailing card updates.
            if let Err(e) = crate::domains::channels::narration::sweep(&cp).await {
                tracing::warn!(error = %e.message(), "narration sweep failed");
            }
        }
    });
    let p = pool.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(APPROVAL_SWEEP_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match sweep_approvals(&p).await {
                Ok((e, a)) if e + a > 0 => {
                    tracing::info!(expired = e, abandoned = a, "approval sweep")
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "approval sweep failed"),
            }
            match sweep_resume_windows(&p).await {
                Ok(n) if n > 0 => tracing::info!(ended = n, "approval resume-window sweep"),
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e.message(), "approval resume-window sweep failed")
                }
            }
        }
    });
    let p = pool.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(ATTACHMENT_SWEEP_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match sweep_attachments(&p).await {
                Ok(n) if n > 0 => tracing::info!(removed = n, "attachment pending sweep"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "attachment pending sweep failed"),
            }
        }
    });
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(PARTITION_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let retention_days = ops.load().retention.request_log_days;
            if let Err(e) = maintain_request_log(&pool, retention_days).await {
                tracing::warn!(error = %e, "request-log maintenance failed");
            }
        }
    });
}
