//! (P6-FRIC-1B, C-1199..C-1203) What writes an issue: its state in each dashboard and the events
//! of its history, the instance's merge, split, edit and delete, and the loads of Copy feedback.
//!
//! **Lock order**: whoever changes an issue (a filing, triage, Undo, the expiry job, merge,
//! split, delete) first locks its `friction_issues` row, and several rows in id order; state and
//! report rows are touched only after that.

use super::friction::{IN_VIEW, READABLE};
use crate::DbError;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

/// A locked issue row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Locked {
    pub id: Uuid,
    pub number: i64,
    pub merged_into: Option<Uuid>,
}

/// Locks the issues of `ids`, in id order; one that is gone is not in the result.
pub async fn lock_issues(conn: &mut PgConnection, ids: &[Uuid]) -> Result<Vec<Locked>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, number, merged_into FROM friction_issues WHERE id = ANY($1)
          ORDER BY id FOR UPDATE",
    )
    .bind(ids)
    .fetch_all(conn)
    .await?)
}

/// The stored triage state of one issue in one dashboard.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct State {
    pub status: String,
    pub new: bool,
    pub regressed: bool,
    pub back_from_ignore: bool,
    pub resolve: Option<Value>,
    pub ignore: Option<Value>,
    pub ignore_ends_at: Option<DateTime<Utc>>,
    pub version: i32,
}

pub async fn state<'e, E: PgExecutor<'e>>(
    exec: E,
    issue: Uuid,
    view: Option<Uuid>,
) -> Result<Option<State>, DbError> {
    Ok(sqlx::query_as(
        "SELECT status, new, regressed, back_from_ignore, resolve, ignore, ignore_ends_at, version
           FROM friction_issue_states WHERE issue_id = $1 AND org_id IS NOT DISTINCT FROM $2",
    )
    .bind(issue)
    .bind(view)
    .fetch_optional(exec)
    .await?)
}

/// Writes `s` (its `version` included) as the dashboard's state.
pub async fn put_state(
    conn: &mut PgConnection,
    issue: Uuid,
    view: Option<Uuid>,
    s: &State,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO friction_issue_states (id, issue_id, org_id, status, new, regressed,
            back_from_ignore, resolve, ignore, ignore_ends_at, version)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         ON CONFLICT (issue_id, coalesce(org_id, '00000000-0000-0000-0000-000000000000'::uuid))
         DO UPDATE SET status = $4, new = $5, regressed = $6, back_from_ignore = $7,
            resolve = $8, ignore = $9, ignore_ends_at = $10, version = $11, updated_at = now()",
    )
    .bind(Uuid::now_v7())
    .bind(issue)
    .bind(view)
    .bind(&s.status)
    .bind(s.new)
    .bind(s.regressed)
    .bind(s.back_from_ignore)
    .bind(&s.resolve)
    .bind(&s.ignore)
    .bind(s.ignore_ends_at)
    .bind(s.version)
    .execute(conn)
    .await?;
    Ok(())
}

/// A history event.
#[derive(Debug, Clone, Default)]
pub struct NewEvent<'a> {
    pub issue: Uuid,
    pub view: Option<Uuid>,
    pub kind: &'a str,
    pub action: Option<Uuid>,
    pub by: Option<Uuid>,
    pub before: Option<Value>,
    pub after: Option<Value>,
    pub note: Option<&'a str>,
    pub other: Option<Uuid>,
}

pub async fn add_event(conn: &mut PgConnection, e: &NewEvent<'_>) -> Result<(), DbError> {
    // `clock_timestamp()`: the events of one transaction keep the order they were written in.
    sqlx::query(
        "INSERT INTO friction_issue_events (id, issue_id, org_id, kind, action_id, by_user_id,
            before, after, note, other_issue_id, at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, clock_timestamp())",
    )
    .bind(Uuid::now_v7())
    .bind(e.issue)
    .bind(e.view)
    .bind(e.kind)
    .bind(e.action)
    .bind(e.by)
    .bind(&e.before)
    .bind(&e.after)
    .bind(e.note)
    .bind(e.other)
    .execute(conn)
    .await?;
    Ok(())
}

/// The kinds that are the instance's own changes of the issue itself: every dashboard sees them,
/// without a note. As an SQL list.
macro_rules! instance_kinds {
    () => {
        "('merged_from', 'merged_into', 'split', 'known_issue_published', 'known_issue_removed')"
    };
}

/// An event `e` the view `$1` sees: its own dashboard's, and the instance's changes of the issue.
const EVENT_IN_VIEW: &str = concat!(
    "(e.org_id IS NOT DISTINCT FROM $1 OR (e.org_id IS NULL AND e.kind IN ",
    instance_kinds!(),
    "))"
);

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct EventRow {
    pub at: DateTime<Utc>,
    pub kind: String,
    pub by_user_id: Option<Uuid>,
    pub by_name: Option<String>,
    pub after: Option<Value>,
    pub note: Option<String>,
    pub other_number: Option<i64>,
}

/// The newest `limit` events of the issue the view sees. A note comes only with the view's own
/// dashboard's status events, and an organization is given another issue's number only when its
/// dashboard has that issue (live, with a reporter row of its own): a merged source or the other
/// side of a split may hold only other organizations' reports.
pub async fn events<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    issue: Uuid,
    limit: i64,
) -> Result<Vec<EventRow>, DbError> {
    let kinds = instance_kinds!();
    let sql = format!(
        "SELECT e.at, e.kind, e.by_user_id, u.display_name AS by_name, e.after,
                CASE WHEN e.org_id IS NOT DISTINCT FROM $1 AND e.kind NOT IN {kinds}
                     THEN e.note END AS note,
                CASE WHEN $1::uuid IS NULL
                       OR (o.merged_into IS NULL AND EXISTS (SELECT 1
                             FROM friction_issue_reporters orp
                            WHERE orp.issue_id = o.id AND orp.org_id = $1))
                     THEN o.number END AS other_number
           FROM friction_issue_events e
           LEFT JOIN users u ON u.id = e.by_user_id
           LEFT JOIN friction_issues o ON o.id = e.other_issue_id
          WHERE e.issue_id = $2 AND {EVENT_IN_VIEW}
          ORDER BY e.at DESC, e.id DESC LIMIT $3"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(view)
        .bind(issue)
        .bind(limit)
        .fetch_all(exec)
        .await?)
}

/// What an action did to one issue of one dashboard.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ActionEvent {
    pub issue_id: Uuid,
    pub before: Option<Value>,
    pub after: Option<Value>,
    pub expired: bool,
}

/// The changes of the action `action` on the dashboard `view`, `expired` once older than
/// `window_secs`.
pub async fn action_events<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    action: Uuid,
    window_secs: f64,
) -> Result<Vec<ActionEvent>, DbError> {
    Ok(sqlx::query_as(
        "SELECT issue_id, before, after, at < now() - make_interval(secs => $3) AS expired
           FROM friction_issue_events
          WHERE action_id = $2 AND org_id IS NOT DISTINCT FROM $1 AND kind <> 'undone'
          ORDER BY at, id",
    )
    .bind(view)
    .bind(action)
    .bind(window_secs)
    .fetch_all(exec)
    .await?)
}

// ---- what the automatic returns read ----

/// How many of the organization's agents have reported the issue.
pub async fn org_reporters(
    conn: &mut PgConnection,
    issue: Uuid,
    org: Uuid,
) -> Result<i64, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM friction_issue_reporters WHERE issue_id = $1 AND org_id = $2",
    )
    .bind(issue)
    .bind(org)
    .fetch_one(conn)
    .await?)
}

pub async fn distinct_agents(conn: &mut PgConnection, issue: Uuid) -> Result<i64, DbError> {
    Ok(
        sqlx::query_scalar("SELECT distinct_agents::bigint FROM friction_issues WHERE id = $1")
            .bind(issue)
            .fetch_one(conn)
            .await?,
    )
}

/// The versions reported on the issue in the dashboard: the instance's are those it keeps on the
/// issue (they outlive the reports), an organization's those of its stored reports.
pub async fn seen_versions(
    conn: &mut PgConnection,
    issue: Uuid,
    view: Option<Uuid>,
) -> Result<Vec<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT jsonb_object_keys(versions) FROM friction_issues WHERE id = $1 AND $2::uuid IS NULL
         UNION SELECT version FROM friction_reports WHERE issue_id = $1 AND org_id = $2",
    )
    .bind(issue)
    .bind(view)
    .fetch_all(conn)
    .await?)
}

/// When the instance first recorded a library's commit: as a head, or on a report.
pub async fn commit_first_record(
    conn: &mut PgConnection,
    library: Uuid,
    commit: &str,
) -> Result<Option<DateTime<Utc>>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT min(t) FROM (
           SELECT created_at AS t FROM skill_library_heads
             WHERE library_id = $1 AND commit_sha = $2
           UNION ALL
           SELECT created_at FROM friction_reports WHERE library_id = $1 AND version = $2
         ) x",
    )
    .bind(library)
    .bind(commit)
    .fetch_one(conn)
    .await?)
}

/// `(issue, org)` of ignores whose time has passed, oldest first.
pub async fn ignores_due<'e, E: PgExecutor<'e>>(
    exec: E,
    limit: i64,
) -> Result<Vec<(Uuid, Option<Uuid>)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT issue_id, org_id FROM friction_issue_states
          WHERE ignore_ends_at <= now() AND status = 'ignored'
          ORDER BY ignore_ends_at LIMIT $1",
    )
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// The database's time.
pub async fn now(conn: &mut PgConnection) -> Result<DateTime<Utc>, DbError> {
    Ok(sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(conn)
        .await?)
}

// ---- the instance's actions ----

/// Sets what an administrator wrote. `Some(None)` clears a field; `None` leaves it.
pub async fn edit(
    conn: &mut PgConnection,
    issue: Uuid,
    title: Option<Option<&str>>,
    description: Option<Option<&str>>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE friction_issues SET
            title = CASE WHEN $2 THEN $3 ELSE title END,
            description = CASE WHEN $4 THEN $5 ELSE description END
          WHERE id = $1",
    )
    .bind(issue)
    .bind(title.is_some())
    .bind(title.flatten())
    .bind(description.is_some())
    .bind(description.flatten())
    .execute(conn)
    .await?;
    Ok(())
}

/// How many agents, in all and of each organization, are on the issue's reporter rows.
pub async fn reporter_counts(
    conn: &mut PgConnection,
    issue: Uuid,
) -> Result<Vec<(Uuid, i64)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT org_id, count(*) FROM friction_issue_reporters WHERE issue_id = $1 GROUP BY org_id",
    )
    .bind(issue)
    .fetch_all(conn)
    .await?)
}

/// `(agents, workspaces, organizations)` of the issue's reporter rows.
pub async fn reporter_distinct(
    conn: &mut PgConnection,
    issue: Uuid,
) -> Result<(i64, i64, i64), DbError> {
    Ok(sqlx::query_as(
        "SELECT count(*), count(DISTINCT workspace_id), count(DISTINCT org_id)
           FROM friction_issue_reporters WHERE issue_id = $1",
    )
    .bind(issue)
    .fetch_one(conn)
    .await?)
}

/// Moves an issue's reports, reporter figures (added up), routes and aliases into `into`, and
/// makes it an alias with nothing left of its own.
pub async fn move_into(conn: &mut PgConnection, source: Uuid, into: Uuid) -> Result<(), DbError> {
    for sql in [
        "UPDATE friction_reports SET issue_id = $2 WHERE issue_id = $1",
        "INSERT INTO friction_issue_reporters AS t (issue_id, agent_id, org_id, workspace_id,
            reports, repeats, first_report_at, last_report_at)
         SELECT $2, agent_id, org_id, workspace_id, reports, repeats, first_report_at,
            last_report_at FROM friction_issue_reporters WHERE issue_id = $1
         ON CONFLICT (issue_id, agent_id) DO UPDATE SET
            reports = t.reports + excluded.reports, repeats = t.repeats + excluded.repeats,
            first_report_at = least(t.first_report_at, excluded.first_report_at),
            last_report_at = greatest(t.last_report_at, excluded.last_report_at)",
        "DELETE FROM friction_issue_reporters WHERE issue_id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE friction_fingerprints SET issue_id = $2 WHERE issue_id = $1",
        "UPDATE friction_issues SET merged_into = $2 WHERE merged_into = $1",
    ] {
        sqlx::query(sql)
            .bind(source)
            .bind(into)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// The counters an issue keeps.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Counters {
    pub reports: i32,
    pub repeats: i32,
    pub distinct_agents: i32,
    pub distinct_workspaces: i32,
    pub distinct_orgs: i32,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub versions: Value,
}

pub async fn counters(conn: &mut PgConnection, issue: Uuid) -> Result<Counters, DbError> {
    Ok(sqlx::query_as(
        "SELECT reports, repeats, distinct_agents, distinct_workspaces, distinct_orgs,
                first_seen_at, last_seen_at, versions
           FROM friction_issues WHERE id = $1",
    )
    .bind(issue)
    .fetch_one(conn)
    .await?)
}

pub async fn put_counters(
    conn: &mut PgConnection,
    issue: Uuid,
    c: &Counters,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE friction_issues SET reports = $2, repeats = $3, distinct_agents = $4,
            distinct_workspaces = $5, distinct_orgs = $6, first_seen_at = $7,
            last_seen_at = $8, versions = $9
          WHERE id = $1",
    )
    .bind(issue)
    .bind(c.reports)
    .bind(c.repeats)
    .bind(c.distinct_agents)
    .bind(c.distinct_workspaces)
    .bind(c.distinct_orgs)
    .bind(c.first_seen_at)
    .bind(c.last_seen_at)
    .bind(&c.versions)
    .execute(conn)
    .await?;
    Ok(())
}

/// Marks `source` as an alias of `into` and empties its counters.
pub async fn make_alias(conn: &mut PgConnection, source: Uuid, into: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE friction_issues SET merged_into = $2, reports = 0, repeats = 0,
            distinct_agents = 0, distinct_workspaces = 0, distinct_orgs = 0, versions = '{}'
          WHERE id = $1",
    )
    .bind(source)
    .bind(into)
    .execute(conn)
    .await?;
    Ok(())
}

/// For each organization with a state on one of `sources` and none on `into`: copies the one it
/// changed last. Returns the organizations given one.
pub async fn copy_org_states(
    conn: &mut PgConnection,
    sources: &[Uuid],
    into: Uuid,
) -> Result<Vec<(Uuid, Uuid)>, DbError> {
    Ok(sqlx::query_as(
        "WITH picked AS (
           SELECT DISTINCT ON (s.org_id) s.* FROM friction_issue_states s
            WHERE s.issue_id = ANY($1) AND s.org_id IS NOT NULL
              AND NOT EXISTS (SELECT 1 FROM friction_issue_states t
                               WHERE t.issue_id = $2 AND t.org_id = s.org_id)
            ORDER BY s.org_id, s.updated_at DESC, s.issue_id
         ), copied AS (
           INSERT INTO friction_issue_states (id, issue_id, org_id, status, new, regressed,
              back_from_ignore, resolve, ignore, ignore_ends_at, version)
           SELECT gen_random_uuid(), $2, org_id, status, new, regressed, back_from_ignore,
              resolve, ignore, ignore_ends_at, 1 FROM picked
         )
         SELECT org_id, issue_id FROM picked",
    )
    .bind(sources)
    .bind(into)
    .fetch_all(conn)
    .await?)
}

/// `(dashboard, state)` of every state of the issue that ignores until more agents report it.
pub async fn agent_ignores(
    conn: &mut PgConnection,
    issue: Uuid,
) -> Result<Vec<(Option<Uuid>, Value)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT org_id, ignore FROM friction_issue_states
          WHERE issue_id = $1 AND status = 'ignored' AND ignore ->> 'until' = 'agents'",
    )
    .bind(issue)
    .fetch_all(conn)
    .await?)
}

/// Replaces the ignore condition of a state, without a new state version: it is the same state.
pub async fn put_ignore(
    conn: &mut PgConnection,
    issue: Uuid,
    view: Option<Uuid>,
    ignore: &Value,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE friction_issue_states SET ignore = $3
          WHERE issue_id = $1 AND org_id IS NOT DISTINCT FROM $2",
    )
    .bind(issue)
    .bind(view)
    .bind(ignore)
    .execute(conn)
    .await?;
    Ok(())
}

/// A report as split needs it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Movable {
    pub id: Uuid,
    pub org_id: Uuid,
    pub workspace_id: Uuid,
    pub agent_id: Uuid,
    pub target_kind: String,
    pub target: String,
    pub category: String,
    pub signal: String,
    pub version: String,
    pub repeats: i32,
    pub created_at: DateTime<Utc>,
}

/// The reports of `ids` that are on the issue, oldest first.
pub async fn movable_reports(
    conn: &mut PgConnection,
    issue: Uuid,
    ids: &[Uuid],
) -> Result<Vec<Movable>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, org_id, workspace_id, agent_id, target_kind, target, category, signal,
                version, repeats, created_at
           FROM friction_reports WHERE issue_id = $1 AND id = ANY($2)
          ORDER BY created_at, id FOR UPDATE",
    )
    .bind(issue)
    .bind(ids)
    .fetch_all(conn)
    .await?)
}

/// An issue with no route and no figures yet: only reports an administrator moves arrive on it.
pub async fn insert_split_issue(
    conn: &mut PgConnection,
    id: Uuid,
    automatic_title: &str,
    from: &Movable,
) -> Result<i64, DbError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO friction_issues (id, automatic_title, target_kind, category, signal,
            first_seen_at, last_seen_at)
         VALUES ($1, $2, $3, $4, $5, $6, $6) RETURNING number",
    )
    .bind(id)
    .bind(automatic_title)
    .bind(&from.target_kind)
    .bind(&from.category)
    .bind(&from.signal)
    .bind(from.created_at)
    .fetch_one(conn)
    .await?)
}

pub async fn move_reports(conn: &mut PgConnection, ids: &[Uuid], to: Uuid) -> Result<(), DbError> {
    sqlx::query("UPDATE friction_reports SET issue_id = $2 WHERE id = ANY($1)")
        .bind(ids)
        .bind(to)
        .execute(conn)
        .await?;
    Ok(())
}

/// One agent's figures among the moved reports.
pub struct ReporterMove {
    pub agent: Uuid,
    pub org: Uuid,
    pub workspace: Uuid,
    pub reports: i32,
    pub repeats: i32,
    pub first: DateTime<Utc>,
    pub last: DateTime<Utc>,
}

/// Gives the new issue the agent's moved figures and takes them off the source; an agent with
/// nothing left on the source leaves it.
pub async fn move_reporter(
    conn: &mut PgConnection,
    from: Uuid,
    to: Uuid,
    m: &ReporterMove,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO friction_issue_reporters (issue_id, agent_id, org_id, workspace_id,
            reports, repeats, first_report_at, last_report_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(to)
    .bind(m.agent)
    .bind(m.org)
    .bind(m.workspace)
    .bind(m.reports)
    .bind(m.repeats)
    .bind(m.first)
    .bind(m.last)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE friction_issue_reporters
            SET reports = greatest(reports - $3, 0), repeats = greatest(repeats - $4, 0)
          WHERE issue_id = $1 AND agent_id = $2",
    )
    .bind(from)
    .bind(m.agent)
    .bind(m.reports)
    .bind(m.repeats)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "DELETE FROM friction_issue_reporters
          WHERE issue_id = $1 AND agent_id = $2 AND reports = 0 AND repeats = 0",
    )
    .bind(from)
    .bind(m.agent)
    .execute(conn)
    .await?;
    Ok(())
}

/// Deletes issues; their reports, routes, reporter rows, states, events and aliases go with them.
pub async fn delete_issues(conn: &mut PgConnection, ids: &[Uuid]) -> Result<(), DbError> {
    sqlx::query("DELETE FROM friction_issues WHERE id = ANY($1)")
        .bind(ids)
        .execute(conn)
        .await?;
    Ok(())
}

/// The stored reports of an issue and its aliases (what a deletion removes), by issue.
pub async fn stored_reports(conn: &mut PgConnection, issue: Uuid) -> Result<i64, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM friction_reports r JOIN friction_issues i ON i.id = r.issue_id
          WHERE i.id = $1 OR i.merged_into = $1",
    )
    .bind(issue)
    .fetch_one(conn)
    .await?)
}

// ---- Copy feedback ----

/// A report's text and what the server added, for the copy.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ExportReport {
    pub category: String,
    pub outcome: String,
    pub tried: String,
    pub happened: String,
    pub workaround: Option<String>,
    pub version: String,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub flagged: bool,
}

/// The newest `limit` reports of the issue whose text the view may read.
pub async fn export_reports<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    issue: Uuid,
    limit: i64,
) -> Result<Vec<ExportReport>, DbError> {
    let sql = format!(
        "SELECT r.category, r.outcome, r.tried, r.happened, r.workaround, r.version, r.harness,
                r.model, r.flagged
           FROM friction_reports r WHERE r.issue_id = $2 AND {IN_VIEW} AND {READABLE}
          ORDER BY r.created_at DESC, r.id DESC LIMIT $3"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(view)
        .bind(issue)
        .bind(limit)
        .fetch_all(exec)
        .await?)
}

/// What the view's stored reports say about their targets: structured fields only.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TargetFact {
    pub target_kind: String,
    pub target: String,
    pub maintainer: String,
    pub package_id: Option<String>,
    pub library_id: Option<Uuid>,
    pub version: String,
}

/// One row per `(target, maintainer)`: the package, library and version of its newest report.
pub async fn target_facts<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    issue: Uuid,
) -> Result<Vec<TargetFact>, DbError> {
    let sql = format!(
        "SELECT DISTINCT ON (r.target_kind, r.target, r.maintainer) r.target_kind, r.target,
                r.maintainer, r.package_id, r.library_id, r.version
           FROM friction_reports r WHERE r.issue_id = $2 AND {IN_VIEW}
          ORDER BY r.target_kind, r.target, r.maintainer, r.created_at DESC, r.id DESC"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(view)
        .bind(issue)
        .fetch_all(exec)
        .await?)
}

/// `(target, operation)` of the catalogue operations the view's stored evidence summaries name.
pub async fn evidence_operations<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    issue: Uuid,
) -> Result<Vec<(String, String)>, DbError> {
    let sql = format!(
        "SELECT DISTINCT r.target, e ->> 'operation'
           FROM friction_reports r, jsonb_array_elements(r.evidence_summary) e
          WHERE r.issue_id = $2 AND {IN_VIEW} AND e ->> 'operation' IS NOT NULL
            AND r.target_kind IN ('app', 'app_operation')
          ORDER BY 1, 2"
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(view)
        .bind(issue)
        .fetch_all(exec)
        .await?)
}

/// The directory of a library's skill in its repository, as the view's organization (any, for
/// the instance) pinned it.
pub async fn library_directory<'e, E: PgExecutor<'e>>(
    exec: E,
    view: Option<Uuid>,
    library: Uuid,
    name: &str,
) -> Result<Option<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT library_path FROM skills
          WHERE library_id = $2 AND name = $3 AND ($1::uuid IS NULL OR org_id = $1)
          ORDER BY library_pinned_at DESC NULLS LAST, id LIMIT 1",
    )
    .bind(view)
    .bind(library)
    .bind(name)
    .fetch_optional(exec)
    .await?
    .flatten())
}

/// `(homepage, manifest url)` of an addon source.
pub async fn addon_location<'e, E: PgExecutor<'e>>(
    exec: E,
    id: Uuid,
) -> Result<Option<(Option<String>, String)>, DbError> {
    Ok(
        sqlx::query_as("SELECT homepage, url FROM addon_sources WHERE id = $1")
            .bind(id)
            .fetch_optional(exec)
            .await?,
    )
}
