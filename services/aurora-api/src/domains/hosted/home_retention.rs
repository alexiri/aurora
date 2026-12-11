//! An idle computer's files are removed, the agent kept (P6-LIM-8, D-593, C-1277, SEC-206): the
//! hourly sweep with its notices, and what the two routes and `SandboxView.files` share.
//!
//! The sweep never deletes anything. It stamps notices and, once both are out and the due date has
//! passed, *orders* a removal (`repo::order_idle_removal`); the runner plane carries the order out
//! (`runner_plane::work` arm 3b, `runner_plane::home_delete`).

use super::dto::SandboxFiles;
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent, Outcome};
use crate::domains::attachments::sweep::QuotaMail;
use crate::domains::attention::text;
use aurora_core::limits::{HOME_NOTICE_DAY_DAYS, HOME_NOTICE_WEEK_DAYS};
use aurora_core::{ApiError, dash_paths};
use aurora_db::PgPool;
use aurora_db::repo::home_retention as repo;
use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

/// What one pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepReport {
    pub week_notices: usize,
    pub day_notices: usize,
    pub orders: usize,
    pub resets: usize,
}

/// Sandboxes read per page of the sweep.
const PAGE: i64 = 500;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Notice {
    Week,
    Day,
}

/// One pass of the idle-retention sweep at time `now` (the clock the pass is driven by: the job
/// passes the wall clock, tests a later one) with the instance's `retention_days` (`0` = never
/// remove). `mail = None`: e-mail is off; the attention item is the notice.
pub async fn sweep(
    pool: &PgPool,
    mail: Option<&QuotaMail>,
    retention_days: u32,
    now: DateTime<Utc>,
) -> Result<SweepReport, ApiError> {
    let mut report = SweepReport::default();
    let retention = Duration::days(i64::from(retention_days));
    let mut after = None;
    loop {
        let page = repo::candidates(pool, after, PAGE).await?;
        let Some(last) = page.last() else { break };
        after = Some(last.sandbox_id);
        for c in &page {
            one(pool, mail, retention_days, retention, now, c, &mut report).await?;
        }
        if (page.len() as i64) < PAGE {
            break;
        }
    }
    Ok(report)
}

async fn one(
    pool: &PgPool,
    mail: Option<&QuotaMail>,
    retention_days: u32,
    retention: Duration,
    now: DateTime<Utc>,
    c: &repo::Candidate,
    report: &mut SweepReport,
) -> Result<(), ApiError> {
    // A person's order waits for its runner; nothing here touches it.
    if c.order_reason.as_deref() == Some("requested") {
        return Ok(());
    }
    let started =
        c.due_at.is_some() || c.week_at.is_some() || c.day_at.is_some() || c.order_reason.is_some();
    if retention_days == 0 {
        // Never: the due date and stamps go, and so does an idle order nobody has claimed.
        if started && repo::reset_cycle(pool, c.sandbox_id).await? {
            report.resets += 1;
        }
        return Ok(());
    }
    let target = c.idle_since + retention;
    let (mut due, mut week, mut day) = (c.due_at, c.week_at, c.day_at);
    // Retention lengthened: a later target restarts the cycle.
    if due.is_some_and(|d| target > d) {
        if repo::reset_cycle(pool, c.sandbox_id).await? {
            report.resets += 1;
        }
        (due, week, day) = (None, None, None);
    } else if c.order_reason.is_some() {
        // An idle order stands (its runner has not claimed it yet): nothing more to do.
        return Ok(());
    }
    // The week notice: within 7 days of the target, and always a full 7 days before the removal,
    // however long the agent has been idle (turning the setting on, an upgrade, shortening it).
    if week.is_none() {
        if target - now <= Duration::days(HOME_NOTICE_WEEK_DAYS) {
            let due = target.max(now + Duration::days(HOME_NOTICE_WEEK_DAYS));
            if repo::claim_week_notice(pool, c.sandbox_id, now, due).await? {
                report.week_notices += 1;
                announce(pool, mail, c, Notice::Week, due, now).await;
            }
        }
        return Ok(());
    }
    // The day notice: within a day of the due date, and the last day stays whole.
    if day.is_none() {
        if due.is_some_and(|d| d - now <= Duration::days(HOME_NOTICE_DAY_DAYS))
            && let Some(due) = repo::claim_day_notice(
                pool,
                c.sandbox_id,
                now,
                now + Duration::days(HOME_NOTICE_DAY_DAYS),
            )
            .await?
        {
            report.day_notices += 1;
            announce(pool, mail, c, Notice::Day, due, now).await;
        }
        return Ok(());
    }
    // Both notices are out and the due date has passed: order the removal.
    if due.is_some_and(|d| d <= now) && repo::order_idle_removal(pool, c.sandbox_id, now).await? {
        report.orders += 1;
    }
    Ok(())
}

/// The e-mail and the best-effort audit row of one notice; failures are logged, never raised (the
/// stamp is already claimed, the attention item is the in-app notice).
async fn announce(
    pool: &PgPool,
    mail: Option<&QuotaMail>,
    c: &repo::Candidate,
    notice: Notice,
    due: DateTime<Utc>,
    now: DateTime<Utc>,
) {
    let ev = AuditEvent::new(
        AuditActor::system("home-retention"),
        "agent.home_removal_notice",
        Outcome::Success,
    )
    .org(c.org_id)
    .workspace(c.workspace_id)
    .target("agent", c.agent_id)
    .metadata(serde_json::json!({
        "threshold": match notice { Notice::Week => "week", Notice::Day => "day" },
        "due_at": due,
    }));
    match pool.acquire().await {
        Ok(mut conn) => {
            if let Err(e) = crate::audit::insert_tx(&mut conn, &ev).await {
                tracing::warn!(error = %e, "home removal notice audit failed");
            }
        }
        Err(e) => tracing::warn!(error = %e, "home removal notice audit failed"),
    }
    if let Some(m) = mail
        && let Err(e) = mail_notice(pool, m, c, notice, due, now).await
    {
        tracing::warn!(error = %e.message(), "home removal notice e-mail failed");
    }
}

async fn mail_notice(
    pool: &PgPool,
    m: &QuotaMail,
    c: &repo::Candidate,
    notice: Notice,
    due: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<(), ApiError> {
    use crate::domains::auth::mail::Mail;
    let Some((org_slug, Some(ws_slug))) =
        aurora_db::repo::contacts::slugs(pool, c.org_id, Some(c.workspace_id)).await?
    else {
        return Ok(());
    };
    let idle_days = (now - c.idle_since).num_days().max(0);
    let (subject, detail) =
        text::computer_files_text(&c.agent_name, idle_days, due, notice == Notice::Day);
    let path = dash_paths::ws_agent_computer(&org_slug, &ws_slug, &c.agent_id.to_string());
    let link = format!("{}{path}", m.external_url.trim_end_matches('/'));
    for r in repo::recipients(pool, c.agent_id).await? {
        if let Err(e) = m
            .mailer
            .send(Mail::new(&r.email, &subject, &detail, &link))
            .await
        {
            tracing::error!(error = %e, "home removal notice e-mail failed");
        }
    }
    Ok(())
}

/// A stored size as the unsigned number the API shows (the column is a `bigint` clamped at 0).
pub(super) fn non_negative(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// `SandboxView.files` for `agent` (C-1277 (10)): what is due, ordered, failed or done. The
/// failure is for people who administer the agent only; `administers` says whether the caller does.
pub async fn files_view(
    s: &AppState,
    agent: Uuid,
    administers: bool,
) -> Result<SandboxFiles, ApiError> {
    let retention_days = s.ops().hosted.home_idle_retention_days;
    let row = repo::files_of(
        &s.pool,
        agent,
        i32::try_from(retention_days).unwrap_or(i32::MAX),
    )
    .await?;
    let Some(r) = row else {
        return Ok(SandboxFiles::none(retention_days));
    };
    Ok(SandboxFiles {
        // The due date is shown from the week notice until a wake, Keep or the removal.
        removal_due_at: r.due_at.filter(|_| r.week_at.is_some()),
        removal_reason: r.order_reason.clone().or_else(|| {
            r.due_at
                .filter(|_| r.week_at.is_some())
                .map(|_| "idle".to_owned())
        }),
        removal_pending: r.order_reason.is_some(),
        removal_failed: r.failure.filter(|_| administers),
        removed_at: r.deleted_at,
        removed_reason: r.deleted_at.and(r.deleted_reason),
        removed_idle_days: r.deleted_at.and(r.deleted_idle_days),
        removed_by: r.deleted_at.and(r.deleted_by_name),
        retention_days,
        has_files: r.has_files,
        last_used_at: r.last_used_at,
        removal_at: r.removal_at,
        used_bytes: r.used_bytes.map(non_negative),
        capacity_bytes: r.capacity_bytes.map(non_negative),
        used_complete: r.used_complete.unwrap_or(true),
        used_measured_at: r.used_measured_at,
    })
}

/// What an administrator who cannot use the agent gets back from the routes that change its files
/// (D-477: an administrator administers, they do not use): the state and the files, nothing of
/// the machinery (processes, ports, preview shares, why it is awake, the start log).
pub fn state_and_files_only(v: &mut super::dto::SandboxView) {
    v.boot_id = None;
    v.runner_id = None;
    v.image = None;
    v.started_at = None;
    v.keep_awake_reasons.clear();
    v.failure_code = None;
    v.failure_message = None;
    v.start_attempt = None;
    v.retryable = false;
    v.start_log.clear();
    v.processes.clear();
    v.ports.clear();
    v.preview_in_use = false;
    v.terminal_in_use = false;
    v.restart_to_update = false;
    v.computer.phase = None;
    v.computer.started_at = None;
    v.computer.sleeps_in_secs = None;
}

/// (D-593, owner 2026-12-09) In a personal workspace the person is told, by e-mail and push, when
/// someone else orders the removal of their agent's files (as D-477(e) tells them of a
/// self-grant). Fire-and-forget after the order committed: a failing notice is logged.
pub async fn notify_personal_delete(
    s: &AppState,
    actor: &crate::http::auth::Caller,
    agent: &aurora_db::repo::agents::AgentRow,
) {
    if let Err(e) = try_notify_personal_delete(s, actor, agent).await {
        tracing::warn!(error = %e.message(), "personal-workspace files notice failed");
    }
}

async fn try_notify_personal_delete(
    s: &AppState,
    actor: &crate::http::auth::Caller,
    agent: &aurora_db::repo::agents::AgentRow,
) -> Result<(), ApiError> {
    use crate::domains::auth::mail::Mail;
    let people: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT o.user_id, u.email::text FROM own_workspace_access o
           JOIN users u ON u.id = o.user_id AND u.disabled_at IS NULL
          WHERE o.workspace_id = $1 AND o.role = 'owner' AND o.user_id <> $2
            AND EXISTS (SELECT 1 FROM workspaces w WHERE w.id = $1 AND w.personal)
          ORDER BY o.user_id LIMIT 10",
    )
    .bind(agent.workspace_id)
    .bind(actor.user_id)
    .fetch_all(&s.pool)
    .await
    .map_err(aurora_db::DbError::from)?;
    if people.is_empty() {
        return Ok(());
    }
    let Some((org_slug, Some(ws_slug))) =
        aurora_db::repo::contacts::slugs(&s.pool, agent.org_id, Some(agent.workspace_id)).await?
    else {
        return Ok(());
    };
    let who: String = sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
        .bind(actor.user_id)
        .fetch_one(&s.pool)
        .await
        .map_err(aurora_db::DbError::from)?;
    let (who, name) = (text::name(&who), text::name(&agent.name));
    let title = format!("{who} asked to delete the files on {name}'s computer");
    let detail = format!(
        "{who} ordered the removal of the files on {name}'s computer in your personal workspace: \
         repositories, installed tools and anything else saved on it. Its memories, skills, \
         instructions and conversations stay."
    );
    let path = dash_paths::ws_agent_computer(&org_slug, &ws_slug, &agent.id.to_string());
    let link = format!("{}{path}", s.config.external_url.trim_end_matches('/'));
    // `approvals.email_notifications = false` switches the e-mail off, as for the sweep's notices.
    let mail_on = s.ops().approvals.email_notifications;
    for (user, email) in &people {
        if mail_on
            && let Err(e) = s
                .mailer
                .send(Mail::new(email, &title, &detail, &link))
                .await
        {
            tracing::error!(error = %e, "personal-workspace files e-mail failed");
        }
        crate::domains::push::deliver::notify_self_grant(s, *user, &title, &path).await;
    }
    Ok(())
}
