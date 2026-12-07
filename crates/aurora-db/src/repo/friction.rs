//! (P6-FRIC-1A, C-1193..C-1198, SEC-181) Tool-problem reports and the issues they are grouped
//! into.
//!
//! **Who sees what** is decided by two SQL fragments only, [`IN_VIEW`] and [`READABLE`] (C-1196,
//! D-527(f)): a view is `$1` = `NULL` (the instance's dashboard) or an organization's id. Every
//! read below binds it as `$1`; the domain's `visibility` module is their one caller.
//! Triage, the instance's actions and Copy feedback are in `friction_triage`.

use crate::DbError;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

/// A report `r` that counts in the view `$1`: any for the instance, its own for an organization.
pub const IN_VIEW: &str = "($1::uuid IS NULL OR r.org_id = $1)";

/// A report `r` whose **text** (and evidence links) the view `$1` may read: an organization its
/// own; the instance only while the report's organization shares **now** (D-527(f)). It shares
/// when `settings` has no `tool_problems` key, or that key is an object whose `share` is absent
/// or the boolean `true`; anything else, malformed values included, is not shared.
pub const READABLE: &str = "(CASE WHEN $1::uuid IS NULL THEN EXISTS (SELECT 1 FROM organizations so \
 WHERE so.id = r.org_id AND jsonb_typeof(so.settings) = 'object' \
 AND (NOT so.settings ? 'tool_problems' \
 OR (jsonb_typeof(so.settings -> 'tool_problems') = 'object' \
 AND coalesce(so.settings -> 'tool_problems' -> 'share', 'true'::jsonb) = 'true'::jsonb))) \
 ELSE r.org_id = $1 END)";

/// Whether every reporter of the issue `iid` named the same target: its routes name one, and
/// nothing was ever merged into it. (A split issue has no route, so it is never one.)
fn one_target(iid: &str) -> String {
    format!(
        "((SELECT count(DISTINCT (g.target_kind, g.target, g.maintainer))
              FROM friction_fingerprints g WHERE g.issue_id = {iid}) = 1
          AND NOT EXISTS (SELECT 1 FROM friction_issue_events me
              WHERE me.issue_id = {iid} AND me.kind = 'merged_from'))"
    )
}

/// The targets of the issue `iid` that the view `$1` may be shown, as rows of `(target_kind,
/// target, maintainer, at)`: the targets of its own reports (every report for the instance, which
/// also sees every route), and for an organization the target of an issue all of whose reporters
/// named one. A merged, split or edited issue never shows an organization a target only another
/// organization reported.
fn view_targets(iid: &str) -> String {
    let one = one_target(iid);
    format!(
        "(SELECT f.target_kind, f.target, f.maintainer, f.created_at AS at
            FROM friction_fingerprints f
           WHERE f.issue_id = {iid} AND ($1::uuid IS NULL OR {one})
          UNION ALL
          SELECT r.target_kind, r.target, r.maintainer, r.created_at
            FROM friction_reports r WHERE r.issue_id = {iid} AND {IN_VIEW})"
    )
}

// ---- what a filing reads ----

/// When the turn started, and the model its answer is made with.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TurnFacts {
    pub started_at: DateTime<Utc>,
    pub model: Option<String>,
}

pub async fn turn_facts<'e, E: PgExecutor<'e>>(
    exec: E,
    turn: Uuid,
) -> Result<Option<TurnFacts>, DbError> {
    Ok(sqlx::query_as(
        "SELECT coalesce(started_at, dispatched_at, created_at) AS started_at,
                nullif(model_basis ->> 'model', '') AS model
           FROM turns WHERE id = $1",
    )
    .bind(turn)
    .fetch_optional(exec)
    .await?)
}

/// A failed request of one turn (the evidence of a report).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FailedRequest {
    pub id: Uuid,
    pub tool_id: Option<String>,
    pub decision: String,
    pub status: i32,
    pub error_code: Option<String>,
}

/// The newest `limit` requests of `agent` in `turn` to `app` that ended in a status of 400 or
/// more, to the catalogue tool `tool` only when given. `since` is the turn's start: `request_log`
/// is partitioned by month on `ts`, so the bound prunes every older partition (with five
/// minutes of margin for the gateway's clock).
pub async fn failed_requests<'e, E: PgExecutor<'e>>(
    exec: E,
    agent: Uuid,
    turn: Uuid,
    since: DateTime<Utc>,
    app: &str,
    tool: Option<&str>,
    limit: i64,
) -> Result<Vec<FailedRequest>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, tool_id, decision, status, error_code FROM request_log
          WHERE ts >= $1 - interval '5 minutes' AND turn_id = $2 AND agent_id = $3
            AND app_id = $4 AND status >= 400 AND ($5::text IS NULL OR tool_id = $5)
          ORDER BY ts DESC, id DESC LIMIT $6",
    )
    .bind(since)
    .bind(turn)
    .bind(agent)
    .bind(app)
    .bind(tool)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// Where an installed package came from.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PackageOrigin {
    pub source: String,
    pub source_id: Option<Uuid>,
    pub publisher: String,
}

pub async fn package_origin<'e, E: PgExecutor<'e>>(
    exec: E,
    package_id: &str,
    version: &str,
    digest: &str,
) -> Result<Option<PackageOrigin>, DbError> {
    Ok(sqlx::query_as(
        "SELECT source, source_id, publisher FROM plugin_packages
          WHERE package_id = $1 AND version = $2 AND digest = $3",
    )
    .bind(package_id)
    .bind(version)
    .bind(digest)
    .fetch_optional(exec)
    .await?)
}

pub async fn library_url<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
) -> Result<Option<String>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT url FROM skill_libraries WHERE id = $1")
            .bind(id)
            .fetch_optional(exec)
            .await?,
    )
}

/// `(id, name, homepage)` of addon sources.
pub async fn addon_sources_named<'e, E: PgExecutor<'e>>(
    exec: E,
    ids: &[Uuid],
) -> Result<Vec<(Uuid, String, Option<String>)>, DbError> {
    Ok(
        sqlx::query_as("SELECT id, name, homepage FROM addon_sources WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(exec)
            .await?,
    )
}

// ---- filing (all inside one transaction) ----

/// One lock per reporting agent for the whole filing: the daily rule and the daily cap are read
/// and written under it.
pub async fn lock_agent(conn: &mut PgConnection, agent: Uuid) -> Result<(), DbError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('friction-agent:' || $1::text, 0))")
        .bind(agent)
        .execute(conn)
        .await?;
    Ok(())
}

/// Today's report of `(agent, target, category)`, if there is one: `(report, issue)`.
pub async fn report_today(
    conn: &mut PgConnection,
    agent: Uuid,
    target_kind: &str,
    target: &str,
    category: &str,
) -> Result<Option<(Uuid, Uuid)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, issue_id FROM friction_reports
          WHERE agent_id = $1 AND target_kind = $2 AND target = $3 AND category = $4
            AND day = (now() AT TIME ZONE 'UTC')::date",
    )
    .bind(agent)
    .bind(target_kind)
    .bind(target)
    .bind(category)
    .fetch_optional(conn)
    .await?)
}

/// A repeat of today's report: counted on the report, the issue and the reporter, up to `max`
/// repeats of the report. Past that nothing changes, `last_seen_at` included. Returns the
/// issue's `(number, distinct_agents)` and whether the repeat was counted.
pub async fn add_repeat(
    conn: &mut PgConnection,
    report: Uuid,
    issue: Uuid,
    agent: Uuid,
    max: i32,
) -> Result<(i64, i32, bool), DbError> {
    let counted = sqlx::query(
        "UPDATE friction_reports SET repeats = repeats + 1 WHERE id = $1 AND repeats < $2",
    )
    .bind(report)
    .bind(max)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        == 1;
    if !counted {
        let (number, agents): (i64, i32) =
            sqlx::query_as("SELECT number, distinct_agents FROM friction_issues WHERE id = $1")
                .bind(issue)
                .fetch_one(conn)
                .await?;
        return Ok((number, agents, false));
    }
    let out: (i64, i32) = sqlx::query_as(
        "UPDATE friction_issues SET repeats = repeats + 1, last_seen_at = now()
          WHERE id = $1 RETURNING number, distinct_agents",
    )
    .bind(issue)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE friction_issue_reporters SET repeats = repeats + 1, last_report_at = now()
          WHERE issue_id = $1 AND agent_id = $2",
    )
    .bind(issue)
    .bind(agent)
    .execute(conn)
    .await?;
    Ok((out.0, out.1, true))
}

pub async fn new_reports_today(conn: &mut PgConnection, agent: Uuid) -> Result<i64, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM friction_reports
          WHERE agent_id = $1 AND day = (now() AT TIME ZONE 'UTC')::date",
    )
    .bind(agent)
    .fetch_one(conn)
    .await?)
}

/// The parts of a fingerprint (C-1195).
pub struct Fingerprint<'a> {
    pub hash: &'a str,
    pub target_kind: &'a str,
    pub target: &'a str,
    pub maintainer: &'a str,
    pub major: &'a str,
    pub category: &'a str,
    pub signal: &'a str,
}

async fn routed(conn: &mut PgConnection, hash: &str) -> Result<Option<Uuid>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT issue_id FROM friction_fingerprints WHERE fingerprint = $1")
            .bind(hash)
            .fetch_optional(conn)
            .await?,
    )
}

/// The issue the fingerprint routes to, opening one (and the route) when none does. A concurrent
/// filing of the same fingerprint that wins is joined: `ON CONFLICT` waits for it to commit, the
/// issue opened here is dropped and the winner's is re-read.
pub async fn route_or_open(
    conn: &mut PgConnection,
    fp: &Fingerprint<'_>,
    automatic_title: &str,
) -> Result<Uuid, DbError> {
    if let Some(id) = routed(conn, fp.hash).await? {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO friction_issues (id, automatic_title, target_kind, category, signal,
            first_seen_at, last_seen_at)
         VALUES ($1, $2, $3, $4, $5, now(), now())",
    )
    .bind(id)
    .bind(automatic_title)
    .bind(fp.target_kind)
    .bind(fp.category)
    .bind(fp.signal)
    .execute(&mut *conn)
    .await?;
    let added = sqlx::query(
        "INSERT INTO friction_fingerprints (fingerprint, issue_id, target_kind, target,
            maintainer, major, category, signal)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (fingerprint) DO NOTHING",
    )
    .bind(fp.hash)
    .bind(id)
    .bind(fp.target_kind)
    .bind(fp.target)
    .bind(fp.maintainer)
    .bind(fp.major)
    .bind(fp.category)
    .bind(fp.signal)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if added == 1 {
        return Ok(id);
    }
    sqlx::query("DELETE FROM friction_issues WHERE id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    routed(conn, fp.hash)
        .await?
        .ok_or_else(|| DbError::from(sqlx::Error::RowNotFound))
}

/// Locks the issue row and returns its `versions` map and the issue it was merged into. `None`:
/// the issue was deleted. A filing that sees either change after routing must route again.
pub async fn lock_issue_versions(
    conn: &mut PgConnection,
    issue: Uuid,
) -> Result<Option<(Value, Option<Uuid>)>, DbError> {
    Ok(
        sqlx::query_as(
            "SELECT versions, merged_into FROM friction_issues WHERE id = $1 FOR UPDATE",
        )
        .bind(issue)
        .fetch_optional(conn)
        .await?,
    )
}

/// The versions of the issue's stored reports, the one first seen longest ago first. A version
/// with no report left (retention) is older than any listed.
pub async fn versions_by_first_seen(
    conn: &mut PgConnection,
    issue: Uuid,
) -> Result<Vec<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT version FROM friction_reports WHERE issue_id = $1
          GROUP BY version ORDER BY min(created_at), version",
    )
    .bind(issue)
    .fetch_all(conn)
    .await?)
}

/// A new report row.
pub struct NewReport<'a> {
    pub issue_id: Uuid,
    pub org_id: Uuid,
    pub workspace_id: Uuid,
    pub agent_id: Uuid,
    pub conversation_id: Uuid,
    pub turn_id: Uuid,
    pub turn_started_at: DateTime<Utc>,
    pub target_kind: &'a str,
    pub target: &'a str,
    pub maintainer: &'a str,
    pub package_id: Option<&'a str>,
    pub library_id: Option<Uuid>,
    pub version: &'a str,
    pub version_at: Option<DateTime<Utc>>,
    pub category: &'a str,
    pub outcome: &'a str,
    pub tried: &'a str,
    pub happened: &'a str,
    pub workaround: Option<&'a str>,
    pub harness: Option<&'a str>,
    pub model: Option<&'a str>,
    pub signal: &'a str,
    pub flagged: bool,
    pub evidence: Value,
    pub evidence_summary: Value,
}

pub async fn insert_report(conn: &mut PgConnection, r: &NewReport<'_>) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO friction_reports (id, issue_id, org_id, workspace_id, agent_id,
            conversation_id, turn_id, turn_started_at, target_kind, target, maintainer,
            package_id, library_id, version, version_at, category, outcome, tried, happened,
            workaround, harness, model, signal, flagged, evidence, evidence_summary, day)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,
            $23,$24,$25,$26,(now() AT TIME ZONE 'UTC')::date)",
    )
    .bind(Uuid::now_v7())
    .bind(r.issue_id)
    .bind(r.org_id)
    .bind(r.workspace_id)
    .bind(r.agent_id)
    .bind(r.conversation_id)
    .bind(r.turn_id)
    .bind(r.turn_started_at)
    .bind(r.target_kind)
    .bind(r.target)
    .bind(r.maintainer)
    .bind(r.package_id)
    .bind(r.library_id)
    .bind(r.version)
    .bind(r.version_at)
    .bind(r.category)
    .bind(r.outcome)
    .bind(r.tried)
    .bind(r.happened)
    .bind(r.workaround)
    .bind(r.harness)
    .bind(r.model)
    .bind(r.signal)
    .bind(r.flagged)
    .bind(&r.evidence)
    .bind(&r.evidence_summary)
    .execute(conn)
    .await?;
    Ok(())
}

/// Counts a new report on the reporter row and the issue (which the caller holds locked), with
/// the issue's new `versions`. Returns the issue's `(number, distinct_agents)` and whether the
/// agent had not reported it before.
pub async fn count_report(
    conn: &mut PgConnection,
    issue: Uuid,
    agent: Uuid,
    org: Uuid,
    workspace: Uuid,
    versions: &Value,
) -> Result<(i64, i32, bool), DbError> {
    let new_reporter: bool = sqlx::query_scalar(
        "INSERT INTO friction_issue_reporters (issue_id, agent_id, org_id, workspace_id,
            reports, repeats, first_report_at, last_report_at)
         VALUES ($1, $2, $3, $4, 1, 0, now(), now())
         ON CONFLICT (issue_id, agent_id) DO UPDATE
            SET reports = friction_issue_reporters.reports + 1, last_report_at = now()
         RETURNING (xmax = 0)",
    )
    .bind(issue)
    .bind(agent)
    .bind(org)
    .bind(workspace)
    .fetch_one(&mut *conn)
    .await?;
    // A distinct count only ever goes up, whatever has been deleted since (D-472(j)).
    let (number, agents): (i64, i32) = sqlx::query_as(
        "UPDATE friction_issues i SET reports = reports + 1, last_seen_at = now(),
            versions = $5,
            distinct_agents = distinct_agents + $4::int,
            distinct_workspaces = distinct_workspaces + (CASE WHEN $4 AND NOT EXISTS (
                SELECT 1 FROM friction_issue_reporters o WHERE o.issue_id = i.id
                   AND o.agent_id <> $2 AND o.workspace_id = $3) THEN 1 ELSE 0 END),
            distinct_orgs = distinct_orgs + (CASE WHEN $4 AND NOT EXISTS (
                SELECT 1 FROM friction_issue_reporters o WHERE o.issue_id = i.id
                   AND o.agent_id <> $2 AND o.org_id = $6) THEN 1 ELSE 0 END)
          WHERE i.id = $1 RETURNING number, distinct_agents",
    )
    .bind(issue)
    .bind(agent)
    .bind(workspace)
    .bind(new_reporter)
    .bind(versions)
    .bind(org)
    .fetch_one(conn)
    .await?;
    Ok((number, agents, new_reporter))
}

// ---- reading ----

/// An issue as one view sees it: the view's own figures (an organization's from its reporter
/// rows) and the view's own triage state (none yet = unresolved and new).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct IssueRow {
    pub id: Uuid,
    pub number: i64,
    pub title: String,
    pub automatic_title: String,
    pub description: Option<String>,
    pub target_kind: String,
    pub category: String,
    pub signal: String,
    pub versions: Value,
    pub reports: i64,
    pub repeats: i64,
    pub agents: i64,
    pub workspaces: i64,
    pub organizations: i64,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub global_reports: i64,
    pub global_agents: i64,
    pub global_organizations: i64,
    pub status: String,
    pub badge_new: bool,
    pub badge_regressed: bool,
    pub badge_back_from_ignore: bool,
    pub resolve: Option<Value>,
    pub ignore_condition: Option<Value>,
    pub trend: i64,
}

/// The search and filters of a list (C-1197); `Default` selects every issue of the view.
#[derive(Debug, Default, Clone)]
pub struct IssueFilter {
    /// Text to find in titles and targets (never in report text).
    pub q: Option<String>,
    pub kind: Option<String>,
    pub app: Option<String>,
    pub package: Option<String>,
    pub badge: Option<String>,
    /// `known_issue=true`: no issue has one before P6-FRIC-4.
    pub known_issue: bool,
    /// Leave out issues without a report (in the view) for this many days.
    pub quiet_after_days: Option<i32>,
    /// One issue only.
    pub id: Option<Uuid>,
}

/// What a list is ordered by, descending; ties by the last report, then the newest number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueSort {
    Agents,
    Reports,
    LastSeen,
    FirstSeen,
    /// Reports in the last 7 days.
    Trend,
}

impl IssueSort {
    fn column(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Reports => "reports",
            Self::LastSeen => "last_seen_at",
            Self::FirstSeen => "first_seen_at",
            Self::Trend => "trend",
        }
    }
}

/// The text of `q` as an `ILIKE` pattern that matches it literally.
fn like_pattern(q: &str) -> String {
    let escaped = q
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

/// Binds `$1..$9` of [`matching_sql`].
macro_rules! bind_filter {
    ($query:expr, $view:expr, $f:expr) => {
        $query
            .bind($view)
            .bind($f.q.as_deref().map(like_pattern))
            .bind($f.kind.as_deref())
            .bind($f.app.as_deref())
            .bind($f.package.as_deref())
            .bind($f.badge.as_deref())
            .bind($f.known_issue)
            .bind($f.quiet_after_days)
            .bind($f.id)
    };
}

/// Every issue the view `view` may see that matches the filter. An organization sees an issue
/// only through a reporter row of its own.
pub async fn issues<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    f: &IssueFilter,
) -> Result<Vec<IssueRow>, DbError> {
    let sql = sqlx::AssertSqlSafe(matching_sql());
    Ok(bind_filter!(sqlx::query_as(sql), view, f)
        .fetch_all(exec)
        .await?)
}

/// `(status, issues)` over every match, whatever page or tab is shown.
pub async fn status_counts<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    f: &IssueFilter,
) -> Result<Vec<(String, i64)>, DbError> {
    let sql = format!(
        "SELECT y.status, count(*) FROM ({}) y GROUP BY y.status",
        matching_sql()
    );
    Ok(
        bind_filter!(sqlx::query_as(sqlx::AssertSqlSafe(sql)), view, f)
            .fetch_all(exec)
            .await?,
    )
}

/// One page of the matches of one status (`None`: all), in `sort` order.
pub async fn issue_page<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    f: &IssueFilter,
    status: Option<&str>,
    sort: IssueSort,
    limit: i64,
    offset: i64,
) -> Result<Vec<IssueRow>, DbError> {
    // `column()` is one of five constants: nothing of the caller's enters the text.
    let sql = format!(
        "SELECT * FROM ({}) y WHERE ($10::text IS NULL OR y.status = $10)
          ORDER BY y.{} DESC, y.last_seen_at DESC, y.number DESC LIMIT $11 OFFSET $12",
        matching_sql(),
        sort.column()
    );
    Ok(
        bind_filter!(sqlx::query_as(sqlx::AssertSqlSafe(sql)), view, f)
            .bind(status)
            .bind(limit)
            .bind(offset)
            .fetch_all(exec)
            .await?,
    )
}

/// The issues of the view `$1` that match `$2..$9`, each with the view's figures and the
/// instance's status, whatever the view (C-1274).
///
/// **What an organization is shown of the issue itself** (SEC-181 (2)): never what an
/// administrator wrote, and never an issue-wide title, target kind, category or signal that
/// another organization's report may have given it (a merged or split issue's are another
/// route's). They come from the oldest report of its own; with none left, from the issue only
/// when all its reporters named the same target.
fn matching_sql() -> String {
    let one = one_target("i.id");
    let targets = view_targets("x.id");
    format!(
        "SELECT * FROM (
          SELECT i.id, i.number,
            CASE WHEN $1::uuid IS NULL THEN coalesce(i.title, i.automatic_title)
                 ELSE v.org_title END AS title,
            CASE WHEN $1::uuid IS NULL THEN i.automatic_title ELSE v.org_title END
              AS automatic_title,
            CASE WHEN $1::uuid IS NULL THEN i.description END AS description,
            CASE WHEN $1::uuid IS NULL THEN i.target_kind
                 ELSE coalesce(own.target_kind, i.target_kind) END AS target_kind,
            CASE WHEN $1::uuid IS NULL THEN i.category
                 ELSE coalesce(own.category, i.category) END AS category,
            CASE WHEN $1::uuid IS NULL THEN i.signal
                 ELSE coalesce(own.signal, CASE WHEN {one} THEN i.signal ELSE 'none' END) END
              AS signal,
            i.versions,
            (CASE WHEN $1::uuid IS NULL THEN i.reports ELSE m.reports END)::bigint AS reports,
            (CASE WHEN $1::uuid IS NULL THEN i.repeats ELSE m.repeats END)::bigint AS repeats,
            (CASE WHEN $1::uuid IS NULL THEN i.distinct_agents ELSE m.agents END)::bigint AS agents,
            (CASE WHEN $1::uuid IS NULL THEN i.distinct_workspaces ELSE m.workspaces END)::bigint AS workspaces,
            (CASE WHEN $1::uuid IS NULL THEN i.distinct_orgs ELSE 1 END)::bigint AS organizations,
            CASE WHEN $1::uuid IS NULL THEN i.first_seen_at ELSE m.first_at END AS first_seen_at,
            CASE WHEN $1::uuid IS NULL THEN i.last_seen_at ELSE m.last_at END AS last_seen_at,
            i.reports::bigint AS global_reports, i.distinct_agents::bigint AS global_agents,
            i.distinct_orgs::bigint AS global_organizations,
            coalesce(s.status, 'unresolved') AS status,
            coalesce(s.new, true) AS badge_new,
            coalesce(s.regressed, false) AS badge_regressed,
            coalesce(s.back_from_ignore, false) AS badge_back_from_ignore,
            s.resolve, s.ignore AS ignore_condition,
            (SELECT count(*) FROM friction_reports r WHERE r.issue_id = i.id AND {IN_VIEW}
               AND r.day > (now() AT TIME ZONE 'UTC')::date - 7) AS trend
          FROM friction_issues i
          LEFT JOIN LATERAL (
            SELECT sum(rp.reports) AS reports, sum(rp.repeats) AS repeats, count(*) AS agents,
                   count(DISTINCT rp.workspace_id) AS workspaces,
                   min(rp.first_report_at) AS first_at, max(rp.last_report_at) AS last_at
              FROM friction_issue_reporters rp
             WHERE rp.issue_id = i.id AND rp.org_id = $1
          ) m ON true
          LEFT JOIN friction_issue_states s
            ON s.issue_id = i.id AND s.org_id IS NULL
          LEFT JOIN LATERAL (
            SELECT r.target_kind, r.target, r.category, r.signal FROM friction_reports r
             WHERE r.issue_id = i.id AND r.org_id = $1
             ORDER BY r.created_at, r.id LIMIT 1
          ) own ON true
          CROSS JOIN LATERAL (
            SELECT left(coalesce(
                own.target || ' \u{2014} ' || replace(own.category, '_', ' ')
                  || CASE WHEN own.signal = 'none' THEN '' ELSE ' (' || own.signal || ')' END,
                CASE WHEN {one} THEN i.automatic_title END,
                'A problem your agents reported (TP-' || i.number || ')'), 200) AS org_title
          ) v
          WHERE i.merged_into IS NULL AND ($1::uuid IS NULL OR m.agents > 0)
            AND ($9::uuid IS NULL OR i.id = $9)
            AND ($5::text IS NULL OR EXISTS (SELECT 1 FROM friction_reports r
                  WHERE r.issue_id = i.id AND r.package_id = $5 AND {IN_VIEW}))
        ) x
        WHERE ($2::text IS NULL OR x.title ILIKE $2
               OR EXISTS (SELECT 1 FROM {targets} t WHERE t.target ILIKE $2))
          AND ($3::text IS NULL OR EXISTS (SELECT 1 FROM {targets} t WHERE t.target_kind = $3))
          AND ($4::text IS NULL OR EXISTS (SELECT 1 FROM {targets} t WHERE
                (t.target_kind IN ('app', 'app_operation')
                   AND (t.target = $4 OR starts_with(t.target, $4 || '/')))
                OR (t.target_kind = 'app_skill'
                   AND (t.target = 'skill/' || $4 OR starts_with(t.target, 'skill/' || $4 || '-')))))
          AND ($6::text IS NULL
               OR ($6 = 'new' AND x.badge_new)
               OR ($6 = 'regressed' AND x.badge_regressed)
               OR ($6 = 'back_from_ignore' AND x.badge_back_from_ignore))
          AND NOT $7::bool
          AND ($8::int IS NULL OR x.last_seen_at >= now() - make_interval(days => $8))"
    )
}

/// A target of an issue.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TargetRow {
    pub issue_id: Uuid,
    pub target_kind: String,
    pub target: String,
    pub maintainer: String,
}

/// The targets of `issues` the view may be shown ([`view_targets`]), the first reported first.
/// A target may appear more than once.
pub async fn targets<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    issues: &[Uuid],
) -> Result<Vec<TargetRow>, DbError> {
    let targets = view_targets("u.id");
    let sql = format!(
        "SELECT u.id AS issue_id, t.target_kind, t.target, t.maintainer
           FROM unnest($2::uuid[]) AS u(id) CROSS JOIN LATERAL {targets} t
          ORDER BY t.at, t.target, t.maintainer"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(view)
        .bind(issues)
        .fetch_all(exec)
        .await?)
}

/// `(issue, day, reports)` of the last 30 UTC days, in the view.
pub async fn daily<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    issues: &[Uuid],
) -> Result<Vec<(Uuid, i32, i64)>, DbError> {
    // The middle column is the age in days: 0 is today.
    let sql = format!(
        "SELECT r.issue_id, ((now() AT TIME ZONE 'UTC')::date - r.day) AS age, count(*)
           FROM friction_reports r
          WHERE r.issue_id = ANY($2) AND {IN_VIEW}
            AND r.day > (now() AT TIME ZONE 'UTC')::date - 30
          GROUP BY r.issue_id, r.day"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(view)
        .bind(issues)
        .fetch_all(exec)
        .await?)
}

/// `(issue, version, reports)` of the view's stored reports (an organization's versions; the
/// instance uses the issue's own kept counts).
pub async fn report_versions<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    issues: &[Uuid],
) -> Result<Vec<(Uuid, String, i64)>, DbError> {
    let sql = format!(
        "SELECT r.issue_id, r.version, count(*) FROM friction_reports r
          WHERE r.issue_id = ANY($2) AND {IN_VIEW} GROUP BY r.issue_id, r.version"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(view)
        .bind(issues)
        .fetch_all(exec)
        .await?)
}

/// `(outcome, harness, model, version, target_kind, target, maintainer, reports)`: the stored
/// reports of one issue in the view, grouped. Structured fields only, never text.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Breakdown {
    pub outcome: String,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub version: String,
    pub target_kind: String,
    pub target: String,
    pub maintainer: String,
    pub reports: i64,
}

pub async fn breakdown<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    issue: Uuid,
) -> Result<Vec<Breakdown>, DbError> {
    let sql = format!(
        "SELECT r.outcome, r.harness, r.model, r.version, r.target_kind, r.target, r.maintainer,
                count(*) AS reports
           FROM friction_reports r WHERE r.issue_id = $2 AND {IN_VIEW}
          GROUP BY 1, 2, 3, 4, 5, 6, 7"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(view)
        .bind(issue)
        .fetch_all(exec)
        .await?)
}

/// `(signal, policy, count)` summed from the stored evidence summaries of one issue in the view.
pub async fn signals<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    issue: Uuid,
) -> Result<Vec<(String, bool, i64)>, DbError> {
    let sql = format!(
        "SELECT e ->> 'signal', coalesce((e ->> 'policy')::bool, false),
                sum((e ->> 'count')::bigint)::bigint
           FROM friction_reports r, jsonb_array_elements(r.evidence_summary) e
          WHERE r.issue_id = $2 AND {IN_VIEW}
          GROUP BY 1, 2 ORDER BY 3 DESC, 1, 2"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(view)
        .bind(issue)
        .fetch_all(exec)
        .await?)
}

/// `(stored, unreadable)`: the view's stored reports of the issue, and how many of them it may
/// not read.
pub async fn report_counts<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    issue: Uuid,
) -> Result<(i64, i64), DbError> {
    let sql = format!(
        "SELECT count(*), count(*) FILTER (WHERE NOT {READABLE}) FROM friction_reports r
          WHERE r.issue_id = $2 AND {IN_VIEW}"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(view)
        .bind(issue)
        .fetch_one(exec)
        .await?)
}

/// A report with its text.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ReportRow {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub category: String,
    pub outcome: String,
    pub tried: String,
    pub happened: String,
    pub workaround: Option<String>,
    pub repeats: i32,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub version: String,
    pub organization_name: String,
    pub conversation_id: Uuid,
    pub turn_id: Uuid,
    pub flagged: bool,
    pub evidence: Value,
    pub evidence_summary: Value,
}

/// The reports of one issue whose text the view may read, newest first, after `(created_at, id)`.
pub async fn readable_reports<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    issue: Uuid,
    after: Option<(DateTime<Utc>, Uuid)>,
    fetch: i64,
) -> Result<Vec<ReportRow>, DbError> {
    let (t, id) = after.map_or((None, None), |(t, id)| (Some(t), Some(id)));
    let sql = format!(
        "SELECT r.id, r.created_at, r.category, r.outcome, r.tried, r.happened, r.workaround,
                r.repeats, r.harness, r.model, r.version, o.name AS organization_name,
                r.conversation_id, r.turn_id, r.flagged, r.evidence, r.evidence_summary
           FROM friction_reports r JOIN organizations o ON o.id = r.org_id
          WHERE r.issue_id = $2 AND {IN_VIEW} AND {READABLE}
            AND ($3::timestamptz IS NULL OR (r.created_at, r.id) < ($3, $4))
          ORDER BY r.created_at DESC, r.id DESC LIMIT $5"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(view)
        .bind(issue)
        .bind(t)
        .bind(id)
        .bind(fetch)
        .fetch_all(exec)
        .await?)
}

/// `(ref numbers)` of the issues merged into `issue` (P6-FRIC-1B makes them).
pub async fn merged_from<'e, E: PgExecutor<'e>>(exec: E, issue: Uuid) -> Result<Vec<i64>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT number FROM friction_issues WHERE merged_into = $1 ORDER BY number",
    )
    .bind(issue)
    .fetch_all(exec)
    .await?)
}

// ---- retention ----

/// Deletes up to `limit` reports older than `days`. Counters and reporter rows stay.
pub async fn prune_reports<'e, E: PgExecutor<'e>>(
    exec: E,
    days: i32,
    limit: i64,
) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "DELETE FROM friction_reports WHERE id IN (
           SELECT id FROM friction_reports WHERE created_at < now() - make_interval(days => $1)
            ORDER BY created_at LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .bind(days)
    .bind(limit)
    .execute(exec)
    .await?
    .rows_affected())
}

/// Deletes up to `limit` platform tool calls older than `days`.
pub async fn prune_tool_calls<'e, E: PgExecutor<'e>>(
    exec: E,
    days: i32,
    limit: i64,
) -> Result<u64, DbError> {
    Ok(sqlx::query(
        "DELETE FROM platform_tool_calls WHERE id IN (
           SELECT id FROM platform_tool_calls WHERE ts < now() - make_interval(days => $1)
            ORDER BY ts LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .bind(days)
    .bind(limit)
    .execute(exec)
    .await?
    .rows_affected())
}
