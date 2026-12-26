//! How long an agent's computer takes to start (C-1288): one `sandbox_starts` row per boot.
//!
//! The row is inserted with the boot, collects the first time each start phase is seen, and gets
//! one outcome. Every writer is fenced on the boot id and only touches a row without an outcome, so
//! a repeated or late report changes nothing. [`finish`] returns the finished start to the one
//! caller whose statement set the outcome: that caller records the metrics after its commit.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

use crate::DbError;

/// The window the start times of a runner are computed over.
pub const WINDOW_HOURS: i32 = 24;

/// How a start ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome<'a> {
    Ready,
    /// With the failure code.
    Failed(&'a str),
    /// The boot ended before it was ready, for a reason that is not a start failure.
    Stopped,
}

impl Outcome<'_> {
    pub fn as_str(&self) -> &'static str {
        match self {
            Outcome::Ready => "ready",
            Outcome::Failed(_) => "failed",
            Outcome::Stopped => "stopped",
        }
    }
}

/// A start whose outcome was just set, with what the metrics need.
#[derive(Debug, Clone)]
pub struct FinishedStart {
    pub backend: String,
    pub first_boot: bool,
    pub outcome: &'static str,
    /// Claim to the end of the start.
    pub total_secs: f64,
    /// `(phase, seconds)` for each phase that was followed by another one, in start order.
    pub phases: Vec<(String, f64)>,
}

/// Records the new boot of a claimed sandbox (call in the claim's transaction, after the sandbox
/// row carries the boot). `first_boot` = no home was on record before this boot.
pub(crate) async fn insert(
    conn: &mut PgConnection,
    sandbox: Uuid,
    boot: Uuid,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO sandbox_starts
             (boot_id, runner_id, sandbox_id, agent_id, backend, first_boot, claimed_at, phases, warm)
         SELECT $2, s.runner_id, s.id, s.agent_id, coalesce(r.backend, 'unknown'),
                s.home_backend IS NULL, now(), jsonb_build_object('claimed', now()), s.warm_boot
         FROM sandboxes s JOIN runners r ON r.id = s.runner_id WHERE s.id = $1",
    )
    .bind(sandbox)
    .bind(boot)
    .execute(conn)
    .await?;
    Ok(())
}

/// (C-1289) These warm-ups were stopped without having been used.
pub(crate) async fn mark_warm_unused(
    conn: &mut PgConnection,
    boots: &[Uuid],
) -> Result<(), DbError> {
    sqlx::query("UPDATE sandbox_starts SET warm_unused = true WHERE boot_id = ANY($1) AND warm")
        .bind(boots)
        .execute(conn)
        .await?;
    Ok(())
}

/// The first time `phase` is seen for the boot; a repeated phase changes nothing.
pub(crate) async fn mark_phase(
    conn: &mut PgConnection,
    boot: Uuid,
    phase: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE sandbox_starts
         SET phases = phases || jsonb_build_object($2::text, clock_timestamp())
         WHERE boot_id = $1 AND outcome IS NULL AND NOT phases ? $2",
    )
    .bind(boot)
    .bind(phase)
    .execute(conn)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct FinishedRow {
    backend: String,
    first_boot: bool,
    total_secs: f64,
    phases: serde_json::Value,
}

/// Sets the outcome of the boot's start, once. `None` when there is no open row for the boot.
pub(crate) async fn finish(
    conn: &mut PgConnection,
    boot: Uuid,
    outcome: Outcome<'_>,
) -> Result<Option<FinishedStart>, DbError> {
    let code = match outcome {
        Outcome::Failed(code) => Some(code),
        Outcome::Ready | Outcome::Stopped => None,
    };
    let row: Option<FinishedRow> = sqlx::query_as(
        "UPDATE sandbox_starts s SET outcome = $2, failure_code = $3, finished_at = c.at,
             phases = CASE WHEN $2 = 'ready'
                 THEN s.phases || jsonb_build_object('ready', c.at) ELSE s.phases END
         FROM (SELECT clock_timestamp() AS at) c
         WHERE s.boot_id = $1 AND s.outcome IS NULL
         RETURNING s.backend, s.first_boot,
             extract(epoch FROM s.finished_at - s.claimed_at)::float8 AS total_secs, s.phases",
    )
    .bind(boot)
    .bind(outcome.as_str())
    .bind(code)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|r| FinishedStart {
        backend: r.backend,
        first_boot: r.first_boot,
        outcome: outcome.as_str(),
        total_secs: r.total_secs,
        phases: durations(&r.phases),
    }))
}

/// How long each phase lasted: until the next one seen.
fn durations(phases: &serde_json::Value) -> Vec<(String, f64)> {
    let mut seen: Vec<(DateTime<Utc>, &str)> = phases
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(phase, at)| {
            let at = DateTime::parse_from_rfc3339(at.as_str()?).ok()?;
            Some((at.with_timezone(&Utc), phase.as_str()))
        })
        .collect();
    seen.sort();
    seen.windows(2)
        .map(|w| {
            let secs = (w[1].0 - w[0].0).to_std().map_or(0.0, |d| d.as_secs_f64());
            (w[0].1.to_owned(), secs)
        })
        .collect()
}

/// How long a start is kept.
const RETENTION_DAYS: i32 = 30;

/// Removes up to `limit` rows older than 30 days (the daily retention pass).
pub async fn prune<'e, E: PgExecutor<'e>>(exec: E, limit: i64) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "DELETE FROM sandbox_starts WHERE boot_id IN (
           SELECT boot_id FROM sandbox_starts
            WHERE claimed_at < now() - make_interval(days => $1)
            LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .bind(RETENTION_DAYS)
    .bind(limit)
    .execute(exec)
    .await?
    .rows_affected())
}

/// Count, median and 95th percentile (seconds) of the starts that became ready.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stat {
    pub count: i64,
    pub median_secs: Option<f64>,
    pub p95_secs: Option<f64>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PhaseStat {
    pub phase: String,
    pub count: i64,
    pub median_secs: f64,
    pub p95_secs: f64,
}

/// The start times of one runner over the last [`WINDOW_HOURS`].
#[derive(Debug, Clone)]
pub struct StartTimes {
    pub starts: i64,
    pub ready: i64,
    pub failed: i64,
    pub stopped: i64,
    pub total: Stat,
    pub first_starts: Stat,
    pub later_starts: Stat,
    /// In start order.
    pub phases: Vec<PhaseStat>,
    /// (C-1289) Of `starts`, those typing asked for, and those of them nobody used.
    pub warm_starts: i64,
    pub warm_unused: i64,
}

#[derive(sqlx::FromRow)]
struct TotalsRow {
    starts: i64,
    ready: i64,
    failed: i64,
    stopped: i64,
    median: Option<f64>,
    p95: Option<f64>,
    first_count: i64,
    first_median: Option<f64>,
    first_p95: Option<f64>,
    later_count: i64,
    later_median: Option<f64>,
    later_p95: Option<f64>,
    warm_starts: i64,
    warm_unused: i64,
}

pub async fn start_times(conn: &mut PgConnection, runner: Uuid) -> Result<StartTimes, DbError> {
    let t: TotalsRow = sqlx::query_as(
        "WITH w AS (
             SELECT outcome, first_boot, warm, warm_unused,
                    extract(epoch FROM finished_at - claimed_at)::float8 AS secs
             FROM sandbox_starts
             WHERE runner_id = $1 AND claimed_at > now() - make_interval(hours => $2))
         SELECT count(*) AS starts,
             count(*) FILTER (WHERE outcome = 'ready') AS ready,
             count(*) FILTER (WHERE outcome = 'failed') AS failed,
             count(*) FILTER (WHERE outcome = 'stopped') AS stopped,
             percentile_cont(0.5) WITHIN GROUP (ORDER BY secs)
                 FILTER (WHERE outcome = 'ready') AS median,
             percentile_cont(0.95) WITHIN GROUP (ORDER BY secs)
                 FILTER (WHERE outcome = 'ready') AS p95,
             count(*) FILTER (WHERE outcome = 'ready' AND first_boot) AS first_count,
             percentile_cont(0.5) WITHIN GROUP (ORDER BY secs)
                 FILTER (WHERE outcome = 'ready' AND first_boot) AS first_median,
             percentile_cont(0.95) WITHIN GROUP (ORDER BY secs)
                 FILTER (WHERE outcome = 'ready' AND first_boot) AS first_p95,
             count(*) FILTER (WHERE outcome = 'ready' AND NOT first_boot) AS later_count,
             percentile_cont(0.5) WITHIN GROUP (ORDER BY secs)
                 FILTER (WHERE outcome = 'ready' AND NOT first_boot) AS later_median,
             percentile_cont(0.95) WITHIN GROUP (ORDER BY secs)
                 FILTER (WHERE outcome = 'ready' AND NOT first_boot) AS later_p95,
             count(*) FILTER (WHERE warm) AS warm_starts,
             count(*) FILTER (WHERE warm_unused) AS warm_unused
         FROM w",
    )
    .bind(runner)
    .bind(WINDOW_HOURS)
    .fetch_one(&mut *conn)
    .await?;
    let phases: Vec<PhaseStat> = sqlx::query_as(
        "WITH seen AS (
             SELECT s.boot_id, s.claimed_at, p.key AS phase, (p.value #>> '{}')::timestamptz AS at
             FROM sandbox_starts s, jsonb_each(s.phases) p
             WHERE s.runner_id = $1 AND s.claimed_at > now() - make_interval(hours => $2)
               AND s.outcome = 'ready'),
         lasted AS (
             SELECT phase,
                    extract(epoch FROM at - claimed_at)::float8 AS offset_secs,
                    extract(epoch FROM
                        lead(at) OVER (PARTITION BY boot_id ORDER BY at, phase) - at)::float8 AS secs
             FROM seen)
         SELECT phase, count(*) AS count,
             percentile_cont(0.5) WITHIN GROUP (ORDER BY secs) AS median_secs,
             percentile_cont(0.95) WITHIN GROUP (ORDER BY secs) AS p95_secs
         FROM lasted WHERE secs IS NOT NULL
         GROUP BY phase
         ORDER BY percentile_cont(0.5) WITHIN GROUP (ORDER BY offset_secs), phase",
    )
    .bind(runner)
    .bind(WINDOW_HOURS)
    .fetch_all(conn)
    .await?;
    Ok(StartTimes {
        starts: t.starts,
        ready: t.ready,
        failed: t.failed,
        stopped: t.stopped,
        total: Stat {
            count: t.ready,
            median_secs: t.median,
            p95_secs: t.p95,
        },
        first_starts: Stat {
            count: t.first_count,
            median_secs: t.first_median,
            p95_secs: t.first_p95,
        },
        later_starts: Stat {
            count: t.later_count,
            median_secs: t.later_median,
            p95_secs: t.later_p95,
        },
        phases,
        warm_starts: t.warm_starts,
        warm_unused: t.warm_unused,
    })
}
