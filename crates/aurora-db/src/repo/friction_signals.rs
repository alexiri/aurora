//! (P6-FRIC-2, C-1204, D-472(g)) `friction_signals`: the daily counts of failed calls. The counts
//! are made by the database (`GROUP BY`), one statement per source, over one day's rows only
//! (`request_log` is partitioned by month on `ts`, so a day reads its own partition). Counts only:
//! nothing of a request or a call but its app, tool and error code is read out.

use crate::DbError;
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use sqlx::{PgConnection, PgExecutor, PgPool};
use uuid::Uuid;

/// The first instant of `day` (UTC) and of the day after.
fn bounds(day: NaiveDate) -> (DateTime<Utc>, DateTime<Utc>) {
    let from = day.and_time(NaiveTime::MIN).and_utc();
    (from, from + chrono::Duration::days(1))
}

/// An app of a stored snapshot, for as long as that snapshot was the active one.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AppVersionWindow {
    pub since: DateTime<Utc>,
    /// Null: still active.
    pub until: Option<DateTime<Utc>>,
    pub app_id: String,
    pub package_id: String,
    pub version: String,
    pub digest: String,
    pub publisher: String,
}

/// The package behind each app in the snapshots that were active at some time of `day`: a
/// snapshot is active from its `activated_at` to the next one's. (Activating a stored snapshot
/// again moves its `activated_at`, so what was active before then is known only from the
/// snapshots that were not reactivated.)
pub async fn app_versions<'e, E: PgExecutor<'e>>(
    exec: E,
    day: NaiveDate,
) -> Result<Vec<AppVersionWindow>, DbError> {
    let (from, to) = bounds(day);
    Ok(sqlx::query_as(
        "WITH w AS (
           SELECT id, activated_at AS since,
                  lead(activated_at) OVER (ORDER BY activated_at, contract, id) AS until
             FROM registry_snapshots)
         SELECT w.since, w.until, a->>'app_id' AS app_id, p->>'package_id' AS package_id,
                p->>'version' AS version, p->>'digest' AS digest, p->>'publisher' AS publisher
           FROM w
           JOIN registry_snapshots s ON s.id = w.id
          CROSS JOIN LATERAL jsonb_array_elements(s.snapshot->'apps') a
           JOIN LATERAL jsonb_array_elements(s.snapshot->'packages') p
             ON p->>'package_id' = a->>'package_id'
          WHERE w.since < $2 AND (w.until IS NULL OR w.until > $1)
          ORDER BY w.since",
    )
    .bind(from)
    .bind(to)
    .fetch_all(exec)
    .await?)
}

/// The version and maintainer the day's reports name for an app.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ReportedVersion {
    pub app_id: String,
    pub version: String,
    pub maintainer: String,
}

/// Per app, the version most of the day's reports on it name.
pub async fn reported_versions<'e, E: PgExecutor<'e>>(
    exec: E,
    day: NaiveDate,
) -> Result<Vec<ReportedVersion>, DbError> {
    Ok(sqlx::query_as(
        "SELECT DISTINCT ON (app_id) app_id, version, maintainer FROM (
           SELECT split_part(target, '/', 1) AS app_id, version, maintainer, count(*) AS n
             FROM friction_reports
            WHERE day = $1 AND target_kind IN ('app', 'app_operation')
            GROUP BY 1, 2, 3) r
          ORDER BY app_id, n DESC, version DESC, maintainer",
    )
    .bind(day)
    .fetch_all(exec)
    .await?)
}

/// What the request log's count leaves out and which versions it knows. The three window lists
/// and the two fallback lists are each of one length.
#[derive(Debug, Default)]
pub struct RequestCountInput<'a> {
    pub policy_decisions: &'a [&'a str],
    pub policy_codes: &'a [&'a str],
    pub window_apps: Vec<&'a str>,
    pub window_since: Vec<DateTime<Utc>>,
    pub window_until: Vec<Option<DateTime<Utc>>>,
    pub window_versions: Vec<&'a str>,
    pub reported_apps: Vec<&'a str>,
    pub reported_versions: Vec<&'a str>,
}

/// The failed calls of one target, version and signal on one day.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Counted {
    /// The app; empty for a platform tool.
    pub app_id: String,
    /// The catalogue tool, or the platform tool.
    pub tool: String,
    /// Empty when unknown, and for a platform tool.
    pub version: String,
    pub signal: String,
    pub failed: i64,
    pub recovered: i64,
    pub unrecovered: i64,
    pub agents: i64,
    pub organizations: i64,
}

/// A failed call is recovered when its turn called the same operation successfully later, and
/// unrecovered otherwise. A call outside a turn is neither. The calls policy refused are in
/// neither list, so they are no failure and recover none.
const REQUESTS: &str = "WITH failed AS (
    SELECT turn_id, agent_id, org_id, app_id, tool_id, ts,
           coalesce(error_code, 'http_' || status) AS signal
      FROM request_log
     WHERE ts >= $1 AND ts < $2 AND app_id IS NOT NULL AND tool_id IS NOT NULL AND status >= 400
       AND decision <> ALL($3) AND (error_code IS NULL OR error_code <> ALL($4))
  ), won AS (
    SELECT turn_id, app_id, tool_id, max(ts) AS last_ok
      FROM request_log
     WHERE ts >= $1 AND ts < $2 AND status < 400
       AND turn_id IN (SELECT turn_id FROM failed WHERE turn_id IS NOT NULL)
     GROUP BY 1, 2, 3
  )
  SELECT f.app_id, f.tool_id AS tool, coalesce(w.version, r.version, '') AS version, f.signal,
         count(*) AS failed,
         count(*) FILTER (WHERE won.last_ok > f.ts) AS recovered,
         count(*) FILTER (WHERE f.turn_id IS NOT NULL
                            AND (won.last_ok IS NULL OR won.last_ok <= f.ts)) AS unrecovered,
         count(DISTINCT f.agent_id) AS agents,
         count(DISTINCT f.org_id) AS organizations
    FROM failed f
    LEFT JOIN won ON won.turn_id = f.turn_id AND won.app_id = f.app_id
                 AND won.tool_id = f.tool_id
    LEFT JOIN unnest($5::text[], $6::timestamptz[], $7::timestamptz[], $8::text[])
              AS w(app_id, since, until, version)
           ON w.app_id = f.app_id AND f.ts >= w.since AND (w.until IS NULL OR f.ts < w.until)
    LEFT JOIN unnest($9::text[], $10::text[]) AS r(app_id, version) ON r.app_id = f.app_id
   GROUP BY 1, 2, 3, 4
   ORDER BY 1, 2, 3, 4";

/// The failed requests of `day` to an app's catalogue tools, counted.
pub async fn count_requests<'e, E: PgExecutor<'e>>(
    exec: E,
    day: NaiveDate,
    input: &RequestCountInput<'_>,
) -> Result<Vec<Counted>, DbError> {
    let (from, to) = bounds(day);
    Ok(sqlx::query_as(REQUESTS)
        .bind(from)
        .bind(to)
        .bind(input.policy_decisions)
        .bind(input.policy_codes)
        .bind(&input.window_apps)
        .bind(&input.window_since)
        .bind(&input.window_until)
        .bind(&input.window_versions)
        .bind(&input.reported_apps)
        .bind(&input.reported_versions)
        .fetch_all(exec)
        .await?)
}

/// The plan of [`count_requests`]' statement for `day`, one line each (the partition test).
pub async fn explain_requests(pool: &PgPool, day: NaiveDate) -> Result<Vec<String>, DbError> {
    let (from, to) = bounds(day);
    let none: &[&str] = &[];
    let times: &[DateTime<Utc>] = &[];
    // The statement is the constant above behind `EXPLAIN`.
    Ok(
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN {REQUESTS}")))
            .bind(from)
            .bind(to)
            .bind(none)
            .bind(none)
            .bind(none)
            .bind(times)
            .bind(times)
            .bind(none)
            .bind(none)
            .bind(none)
            .fetch_all(pool)
            .await?,
    )
}

/// The failed platform tool calls of `day`, counted, without those whose error code is one of
/// `policy_codes`. A call without an error code has the signal `no_code`.
pub async fn count_tool_calls<'e, E: PgExecutor<'e>>(
    exec: E,
    day: NaiveDate,
    policy_codes: &[&str],
    no_code: &str,
) -> Result<Vec<Counted>, DbError> {
    let (from, to) = bounds(day);
    Ok(sqlx::query_as(
        "WITH failed AS (
           SELECT turn_id, agent_id, org_id, tool, ts, coalesce(error_code, $4) AS signal
             FROM platform_tool_calls
            WHERE ts >= $1 AND ts < $2 AND NOT ok
              AND (error_code IS NULL OR error_code <> ALL($3))
         ), won AS (
           SELECT turn_id, tool, max(ts) AS last_ok
             FROM platform_tool_calls
            WHERE ts >= $1 AND ts < $2 AND ok
              AND turn_id IN (SELECT turn_id FROM failed WHERE turn_id IS NOT NULL)
            GROUP BY 1, 2
         )
         SELECT '' AS app_id, f.tool, '' AS version, f.signal, count(*) AS failed,
                count(*) FILTER (WHERE won.last_ok > f.ts) AS recovered,
                count(*) FILTER (WHERE f.turn_id IS NOT NULL
                                   AND (won.last_ok IS NULL OR won.last_ok <= f.ts))
                  AS unrecovered,
                count(DISTINCT f.agent_id) AS agents,
                count(DISTINCT f.org_id) AS organizations
           FROM failed f
           LEFT JOIN won ON won.turn_id = f.turn_id AND won.tool = f.tool
          GROUP BY f.tool, f.signal
          ORDER BY f.tool, f.signal",
    )
    .bind(from)
    .bind(to)
    .bind(policy_codes)
    .bind(no_code)
    .fetch_all(exec)
    .await?)
}

/// One row to store.
#[derive(Debug, Clone)]
pub struct SignalRow {
    pub target_kind: &'static str,
    pub target: String,
    pub version: String,
    pub signal: String,
    pub failed: i64,
    pub recovered: i64,
    pub unrecovered: i64,
    pub agents: i64,
    pub organizations: i64,
    pub fingerprint_prefix: String,
}

/// Replaces `day` with `rows` (the caller's transaction): a row of an earlier run that is not
/// among them goes.
pub async fn replace_day(
    conn: &mut PgConnection,
    day: NaiveDate,
    rows: &[SignalRow],
) -> Result<(), DbError> {
    sqlx::query("DELETE FROM friction_signals WHERE day = $1")
        .bind(day)
        .execute(&mut *conn)
        .await?;
    let texts = |f: fn(&SignalRow) -> &str| rows.iter().map(f).collect::<Vec<_>>();
    let counts = |f: fn(&SignalRow) -> i64| rows.iter().map(f).collect::<Vec<_>>();
    sqlx::query(
        "INSERT INTO friction_signals (day, target_kind, target, version, signal, failed,
            recovered, unrecovered, agents, organizations, fingerprint_prefix)
         SELECT $1, t.* FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::int8[],
            $7::int8[], $8::int8[], $9::int8[], $10::int8[], $11::text[]) AS t
         ON CONFLICT (day, target_kind, target, version, signal) DO UPDATE SET
            failed = EXCLUDED.failed, recovered = EXCLUDED.recovered,
            unrecovered = EXCLUDED.unrecovered, agents = EXCLUDED.agents,
            organizations = EXCLUDED.organizations,
            fingerprint_prefix = EXCLUDED.fingerprint_prefix",
    )
    .bind(day)
    .bind(texts(|r| r.target_kind))
    .bind(texts(|r| &r.target))
    .bind(texts(|r| &r.version))
    .bind(texts(|r| &r.signal))
    .bind(counts(|r| r.failed))
    .bind(counts(|r| r.recovered))
    .bind(counts(|r| r.unrecovered))
    .bind(counts(|r| r.agents))
    .bind(counts(|r| r.organizations))
    .bind(texts(|r| &r.fingerprint_prefix))
    .execute(conn)
    .await?;
    Ok(())
}

/// The days from `from` on that have rows.
pub async fn days_counted<'e, E: PgExecutor<'e>>(
    exec: E,
    from: NaiveDate,
) -> Result<Vec<NaiveDate>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT DISTINCT day FROM friction_signals WHERE day >= $1")
            .bind(from)
            .fetch_all(exec)
            .await?,
    )
}

/// Deletes the rows of the days before `oldest`. A day is a few rows per target and signal, so
/// one statement is bounded.
pub async fn prune<'e, E: PgExecutor<'e>>(exec: E, oldest: NaiveDate) -> Result<u64, DbError> {
    Ok(sqlx::query("DELETE FROM friction_signals WHERE day < $1")
        .bind(oldest)
        .execute(exec)
        .await?
        .rows_affected())
}

/// `fingerprint_prefix` of a `friction_fingerprints` row `f`: the SQL twin of the API's
/// `fingerprint::prefix`.
macro_rules! route_prefix {
    () => {
        "encode(sha256(convert_to(f.target_kind || E'\\n' || f.target || E'\\n' || f.maintainer
           || E'\\n' || f.major || E'\\n' || f.signal, 'UTF8')), 'hex')"
    };
}

/// One line of "Most failed operations".
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FailedOperation {
    pub target_kind: String,
    pub target: String,
    pub version: String,
    pub signal: String,
    pub failed: i64,
    pub recovered: i64,
    pub unrecovered: i64,
    /// The largest single day's distinct count.
    pub agents: i64,
    /// The largest single day's distinct count.
    pub organizations: i64,
    pub issue_id: Option<Uuid>,
    pub issue_number: Option<i64>,
    /// The instance's title of the issue.
    pub issue_title: Option<String>,
}

/// The targets with the most failed calls from `from` on, each with the issue most agents
/// reported among those routed by its target and signal.
pub async fn most_failed<'e, E: PgExecutor<'e>>(
    exec: E,
    from: NaiveDate,
    limit: i64,
) -> Result<Vec<FailedOperation>, DbError> {
    Ok(sqlx::query_as(concat!(
        "WITH s AS (
           SELECT target_kind, target, version, signal, sum(failed)::int8 AS failed,
                  sum(recovered)::int8 AS recovered, sum(unrecovered)::int8 AS unrecovered,
                  max(agents)::int8 AS agents, max(organizations)::int8 AS organizations,
                  array_agg(DISTINCT fingerprint_prefix) AS prefixes
             FROM friction_signals WHERE day >= $1
            GROUP BY 1, 2, 3, 4
            ORDER BY failed DESC, target_kind, target, version, signal
            LIMIT $2)
         SELECT s.target_kind, s.target, s.version, s.signal, s.failed, s.recovered,
                s.unrecovered, s.agents, s.organizations, i.id AS issue_id,
                i.number AS issue_number, i.title AS issue_title
           FROM s
           LEFT JOIN LATERAL (
             SELECT i.id, i.number, coalesce(i.title, i.automatic_title) AS title
               FROM friction_fingerprints f
               JOIN friction_issues i ON i.id = f.issue_id AND i.merged_into IS NULL
              WHERE f.target_kind = s.target_kind AND f.target = s.target
                AND f.signal = s.signal AND ",
        route_prefix!(),
        " = ANY(s.prefixes)
              ORDER BY i.distinct_agents DESC, i.last_seen_at DESC, i.number
              LIMIT 1) i ON true
          ORDER BY s.failed DESC, s.target_kind, s.target, s.version, s.signal"
    ))
    .bind(from)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// `(failed, recovered, unrecovered)` from `from` on, of the rows an issue's routes match, each
/// row once; `None` when nothing was counted.
pub async fn of_issue<'e, E: PgExecutor<'e>>(
    exec: E,
    issue: Uuid,
    from: NaiveDate,
) -> Result<Option<(i64, i64, i64)>, DbError> {
    let sums: (Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(concat!(
        "SELECT sum(s.failed)::int8, sum(s.recovered)::int8, sum(s.unrecovered)::int8
           FROM friction_signals s
          WHERE s.day >= $2 AND EXISTS (
            SELECT 1 FROM friction_fingerprints f
             WHERE f.issue_id = $1 AND f.target_kind = s.target_kind AND f.target = s.target
               AND f.signal = s.signal AND ",
        route_prefix!(),
        " = s.fingerprint_prefix)"
    ))
    .bind(issue)
    .bind(from)
    .fetch_one(exec)
    .await?;
    Ok(match sums {
        (Some(failed), Some(recovered), Some(unrecovered)) => {
            Some((failed, recovered, unrecovered))
        }
        _ => None,
    })
}
