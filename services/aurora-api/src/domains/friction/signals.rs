//! (P6-FRIC-2, C-1204, D-472(g)) **Failed calls without a report.** What the request log and the
//! platform tool calls already record, counted per UTC day, target, version and signal: how many
//! calls failed, and how many of those their turn got past. **Counts only**: no text is read or
//! stored, and policy's refusals (the list a report's evidence flags by) are left out.
//!
//! An app's version is the package version in the snapshot that was active at the call; with none
//! known, the one the day's reports name, else empty. Its maintainer, and so the prefix that
//! links a row to an issue, follows from that version. A platform tool's version is this release.

use super::dto::{
    ToolProblemFailedCalls, ToolProblemFailedIssue, ToolProblemFailedOperation,
    ToolProblemFailedOperations,
};
use super::evidence::{POLICY, POLICY_REQUEST_CODES, TOOL_FAILED};
use super::fingerprint;
use super::target::{Kind, maintainer_of};
use aurora_core::{ApiError, limits};
use aurora_db::repo::friction;
use aurora_db::repo::friction_signals::{self as repo, Counted, RequestCountInput, SignalRow};
use aurora_db::{DbError, PgPool};
use chrono::{DateTime, Days, NaiveDate, Utc};
use std::collections::HashMap;
use uuid::Uuid;

/// The days the sweep makes up for when it has not run, and the window of an issue's figures.
const WINDOW_DAYS: u64 = 7;
/// How long after midnight a day is due: the gateway's log writer has caught up by then.
const DUE_AFTER_MIDNIGHT: chrono::Duration = chrono::Duration::minutes(30);
const DAYS_MAX: u32 = 30;

fn days_before(day: NaiveDate, n: u64) -> NaiveDate {
    day.checked_sub_days(Days::new(n)).unwrap_or(NaiveDate::MIN)
}

/// The newest day that is due at `now`: yesterday, once it is 00:30 UTC.
pub fn last_due_day(now: DateTime<Utc>) -> NaiveDate {
    days_before((now - DUE_AFTER_MIDNIGHT).date_naive(), 1)
}

fn row(
    counted: Counted,
    kind: Kind,
    target: String,
    version: String,
    maintainer: &str,
) -> SignalRow {
    SignalRow {
        target_kind: kind.as_str(),
        fingerprint_prefix: fingerprint::prefix(
            kind,
            &target,
            maintainer,
            &version,
            &counted.signal,
        ),
        target,
        version,
        signal: counted.signal,
        failed: counted.failed,
        recovered: counted.recovered,
        unrecovered: counted.unrecovered,
        agents: counted.agents,
        organizations: counted.organizations,
    }
}

/// Counts `day` and replaces its rows. Each count is one statement of its own, and only the
/// replacement is a transaction. Returns how many rows the day has.
pub async fn compute_day(pool: &PgPool, day: NaiveDate) -> Result<usize, DbError> {
    let windows = repo::app_versions(pool, day).await?;
    let reported = repo::reported_versions(pool, day).await?;
    let requests = repo::count_requests(
        pool,
        day,
        &RequestCountInput {
            policy_decisions: &POLICY,
            policy_codes: &POLICY_REQUEST_CODES,
            window_apps: windows.iter().map(|w| w.app_id.as_str()).collect(),
            window_since: windows.iter().map(|w| w.since).collect(),
            window_until: windows.iter().map(|w| w.until).collect(),
            window_versions: windows.iter().map(|w| w.version.as_str()).collect(),
            reported_apps: reported.iter().map(|r| r.app_id.as_str()).collect(),
            reported_versions: reported.iter().map(|r| r.version.as_str()).collect(),
        },
    )
    .await?;
    let calls = repo::count_tool_calls(pool, day, &POLICY, TOOL_FAILED).await?;

    let mut rows = Vec::with_capacity(requests.len() + calls.len());
    let mut maintainers: HashMap<(String, String), String> = HashMap::new();
    for c in requests {
        let key = (c.app_id.clone(), c.version.clone());
        if !maintainers.contains_key(&key) {
            // The last window of the day that had this version, else what a report said.
            let window = windows
                .iter()
                .rev()
                .find(|w| w.app_id == c.app_id && w.version == c.version);
            let maintainer = match window {
                Some(w) => maintainer_of(
                    friction::package_origin(pool, &w.package_id, &w.version, &w.digest).await?,
                    &w.publisher,
                ),
                None => reported
                    .iter()
                    .find(|r| r.app_id == c.app_id && r.version == c.version)
                    .map(|r| r.maintainer.clone())
                    .unwrap_or_default(),
            };
            maintainers.insert(key.clone(), maintainer);
        }
        let target = format!("{}/{}", c.app_id, c.tool);
        let version = c.version.clone();
        let maintainer = maintainers.get(&key).map_or("", String::as_str);
        rows.push(row(c, Kind::AppOperation, target, version, maintainer));
    }
    for c in calls {
        let target = format!("aurora/{}", c.tool);
        let release = env!("CARGO_PKG_VERSION").to_owned();
        rows.push(row(c, Kind::PlatformTool, target, release, "aurora"));
    }

    let mut tx = pool.begin().await?;
    repo::replace_day(&mut tx, day, &rows).await?;
    tx.commit().await?;
    Ok(rows.len())
}

/// What one sweep did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepReport {
    /// Days counted.
    pub days: usize,
    /// Rows written for them.
    pub rows: usize,
    /// Old rows deleted.
    pub pruned: u64,
}

/// Counts every due day of the last [`WINDOW_DAYS`] that has no rows yet (a day nothing failed
/// on has none, and counting it again changes nothing), then deletes the rows older than
/// `retention_days`.
pub async fn sweep(
    pool: &PgPool,
    now: DateTime<Utc>,
    retention_days: u32,
) -> Result<SweepReport, DbError> {
    let last = last_due_day(now);
    let first = days_before(last, WINDOW_DAYS - 1);
    let counted = repo::days_counted(pool, first).await?;
    let mut out = SweepReport::default();
    for day in first.iter_days().take_while(|d| *d <= last) {
        if counted.contains(&day) {
            continue;
        }
        out.rows += compute_day(pool, day).await?;
        out.days += 1;
    }
    let oldest = days_before(now.date_naive(), u64::from(retention_days));
    out.pruned = repo::prune(pool, oldest).await?;
    Ok(out)
}

/// The first day of a window of the last `days` days: the day `days` before today, so that the
/// window holds that many whole days.
fn window_start(days: u64) -> NaiveDate {
    days_before(Utc::now().date_naive(), days)
}

/// "Most failed operations" of the last `days` days (1..=30, default 7), the instance's only.
pub async fn most_failed(
    pool: &PgPool,
    days: Option<u32>,
) -> Result<ToolProblemFailedOperations, ApiError> {
    let days = days.unwrap_or(7);
    if !(1..=DAYS_MAX).contains(&days) {
        return Err(ApiError::invalid_field(
            "Invalid query.",
            "/days",
            "Must be from 1 to 30.",
        ));
    }
    let items = repo::most_failed(
        pool,
        window_start(u64::from(days)),
        limits::FRICTION_FAILED_OPERATIONS_MAX,
    )
    .await?
    .into_iter()
    .map(|o| ToolProblemFailedOperation {
        target_kind: o.target_kind,
        target: o.target,
        version: (!o.version.is_empty()).then_some(o.version),
        signal: o.signal,
        failed: o.failed,
        recovered: o.recovered,
        unrecovered: o.unrecovered,
        agents: o.agents,
        organizations: o.organizations,
        issue: match (o.issue_id, o.issue_number, o.issue_title) {
            (Some(id), Some(number), Some(title)) => Some(ToolProblemFailedIssue {
                id,
                reference: format!("TP-{number}"),
                title,
            }),
            _ => None,
        },
    })
    .collect();
    Ok(ToolProblemFailedOperations { items })
}

/// An issue's failed calls of the last 7 days, over its targets and signals.
pub async fn of_issue(
    pool: &PgPool,
    issue: Uuid,
) -> Result<Option<ToolProblemFailedCalls>, DbError> {
    Ok(repo::of_issue(pool, issue, window_start(WINDOW_DAYS))
        .await?
        .map(|(failed, recovered, unrecovered)| ToolProblemFailedCalls {
            days: i64::try_from(WINDOW_DAYS).unwrap_or(i64::MAX),
            failed,
            recovered,
            unrecovered,
        }))
}

#[cfg(test)]
mod tests {
    use super::last_due_day;
    use chrono::{NaiveDate, TimeZone, Utc};

    #[test]
    fn yesterday_is_due_from_half_past_midnight() {
        let day = |d| NaiveDate::from_ymd_opt(2026, 3, d).unwrap_or_default();
        let at = |h, m| Utc.with_ymd_and_hms(2026, 3, 10, h, m, 0).single();
        assert_eq!(at(0, 29).map(last_due_day), Some(day(8)));
        assert_eq!(at(0, 30).map(last_due_day), Some(day(9)));
        assert_eq!(at(23, 59).map(last_due_day), Some(day(9)));
    }
}
