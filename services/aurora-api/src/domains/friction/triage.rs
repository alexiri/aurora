//! (P6-FRIC-1B, C-1199, C-1200, D-526, SEC-181 (4)) **Triage, per dashboard.** One function,
//! [`apply`], changes one issue's state in one dashboard, inside a transaction that holds the
//! issue's row, and writes the history event with the state before and after (which is what
//! [`undo`] restores). A dashboard writes only its own state row.
//!
//! The automatic returns: a **regression** and **ignore until N more agents** are decided in the
//! filing's transaction ([`on_report`]); an ignore for a time by [`expire_ignores`].

use super::dto::*;
use super::visibility::{self, Viewer};
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::http::auth::Caller;
use aurora_core::{ApiError, limits};
use aurora_db::DbError;
use aurora_db::repo::friction::IssueRow;
use aurora_db::repo::friction_triage::{self as repo, NewEvent, State};
use aurora_registry::manifest::{SemVer, parse_semver};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// How a resolve was done, as stored (the state's `resolve` column).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resolve {
    /// `now` | `next_version` | `version`.
    pub how: String,
    pub version: Option<String>,
    pub at: DateTime<Utc>,
    /// `next_version`: the newest semver the dashboard had seen when it was resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<String>,
}

/// An ignore's condition, as stored (the state's `ignore` column).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ignore {
    /// `forever` | `date` | `agents`.
    pub until: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents_seen: Option<i64>,
}

/// A dashboard that never changed the issue: unresolved and new.
fn untouched() -> State {
    State {
        status: "unresolved".into(),
        new: true,
        regressed: false,
        back_from_ignore: false,
        resolve: None,
        ignore: None,
        ignore_ends_at: None,
        version: 0,
    }
}

/// A state as an event keeps it.
fn snapshot(s: &State) -> Value {
    json!({
        "status": s.status, "new": s.new, "regressed": s.regressed,
        "back_from_ignore": s.back_from_ignore, "resolve": s.resolve, "ignore": s.ignore,
        "ignore_ends_at": s.ignore_ends_at, "version": s.version,
    })
}

fn restored(v: &Value) -> Option<State> {
    let object = |k: &str| v.get(k).filter(|x| !x.is_null()).cloned();
    Some(State {
        status: v.get("status")?.as_str()?.to_owned(),
        new: v.get("new")?.as_bool()?,
        regressed: v.get("regressed")?.as_bool()?,
        back_from_ignore: v.get("back_from_ignore")?.as_bool()?,
        resolve: object("resolve"),
        ignore: object("ignore"),
        ignore_ends_at: object("ignore_ends_at").and_then(|x| serde_json::from_value(x).ok()),
        version: 0,
    })
}

pub(super) fn badges(new: bool, regressed: bool, back_from_ignore: bool) -> Vec<String> {
    [
        (new, "new"),
        (regressed, "regressed"),
        (back_from_ignore, "back_from_ignore"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, b)| b.to_owned())
    .collect()
}

fn state_view(s: &State) -> ToolProblemState {
    ToolProblemState {
        status: s.status.clone(),
        badges: badges(s.new, s.regressed, s.back_from_ignore),
        ignore: s
            .ignore
            .clone()
            .and_then(|v| serde_json::from_value(v).ok()),
        resolved: s
            .resolve
            .clone()
            .and_then(|v| serde_json::from_value(v).ok()),
    }
}

// ---- the request ----

/// What a triage request asks for, checked.
#[derive(Debug, Clone)]
pub enum Action {
    Resolve {
        how: String,
        version: Option<String>,
    },
    Ignore {
        until: String,
        days: Option<i64>,
        agents: Option<i64>,
    },
    Unresolve,
    Review,
}

impl Action {
    /// The audit action's last word.
    fn name(&self) -> &'static str {
        match self {
            Self::Resolve { .. } => "resolve",
            Self::Ignore { .. } => "ignore",
            Self::Unresolve => "unresolve",
            Self::Review => "review",
        }
    }

    /// The history event's kind.
    fn kind(&self) -> &'static str {
        match self {
            Self::Resolve { .. } => "resolved",
            Self::Ignore { .. } => "ignored",
            Self::Unresolve => "unresolved",
            Self::Review => "reviewed",
        }
    }

    fn how(&self) -> Option<&str> {
        match self {
            Self::Resolve { how, .. } => Some(how),
            Self::Ignore { until, .. } => Some(until),
            _ => None,
        }
    }
}

fn invalid(path: &str, why: &str) -> ApiError {
    ApiError::invalid_field("Invalid request.", path, why)
}

/// The ids of a bulk request, each once, in order.
pub(super) fn bulk_ids(ids: &[Uuid]) -> Result<Vec<Uuid>, ApiError> {
    if ids.is_empty() || ids.len() > limits::FRICTION_BULK_MAX {
        return Err(invalid("/ids", "must hold 1 to 100 issues"));
    }
    let mut out = Vec::with_capacity(ids.len());
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if seen.insert(*id) {
            out.push(*id);
        }
    }
    Ok(out)
}

fn parse_resolve(r: Option<&ToolProblemResolveRequest>) -> Result<Action, ApiError> {
    let how = r.map_or("now", |r| r.how.as_str());
    let version = r.and_then(|r| r.version.clone());
    match (how, &version) {
        ("now" | "next_version", None) => {}
        ("version", Some(v)) if (1..=100).contains(&v.chars().count()) => {}
        ("version", _) => {
            return Err(invalid("/resolve/version", "must be 1 to 100 characters"));
        }
        ("now" | "next_version", Some(_)) => {
            return Err(invalid("/resolve/version", "goes with `version` only"));
        }
        _ => return Err(invalid("/resolve/how", "is not one of the values")),
    }
    Ok(Action::Resolve {
        how: how.to_owned(),
        version,
    })
}

fn parse_ignore(r: Option<&ToolProblemIgnoreRequest>) -> Result<Action, ApiError> {
    let until = r.map_or("forever", |r| r.until.as_str());
    let (days, agents) = r.map_or((None, None), |r| (r.days, r.agents));
    let (days, agents) = match (until, days, agents) {
        ("forever", None, None) => (None, None),
        ("date", Some(d @ (7 | 30 | 90)), None) => (Some(d), None),
        ("date", _, None) => return Err(invalid("/ignore/days", "must be 7, 30 or 90")),
        ("agents", None, n) => {
            let n = n.unwrap_or(limits::FRICTION_IGNORE_AGENTS_DEFAULT);
            if !(1..=1000).contains(&n) {
                return Err(invalid("/ignore/agents", "must be between 1 and 1000"));
            }
            (None, Some(n))
        }
        ("forever" | "date" | "agents", ..) => {
            return Err(invalid("/ignore", "has a field its condition doesn't take"));
        }
        _ => return Err(invalid("/ignore/until", "is not one of the values")),
    };
    Ok(Action::Ignore {
        until: until.to_owned(),
        days,
        agents,
    })
}

/// The action and the cleaned note of a triage request. `Err` is a 400.
pub fn parse(r: &ToolProblemTriageRequest) -> Result<(Action, Option<String>), ApiError> {
    if r.resolve.is_some() && r.action != "resolve" {
        return Err(invalid("/resolve", "goes with `resolve` only"));
    }
    if r.ignore.is_some() && r.action != "ignore" {
        return Err(invalid("/ignore", "goes with `ignore` only"));
    }
    let action = match r.action.as_str() {
        "resolve" => parse_resolve(r.resolve.as_ref())?,
        "ignore" => parse_ignore(r.ignore.as_ref())?,
        "unresolve" => Action::Unresolve,
        "review" => Action::Review,
        _ => return Err(invalid("/action", "is not one of the values")),
    };
    let note = match &r.note {
        None => None,
        Some(_) if !matches!(action, Action::Resolve { .. } | Action::Ignore { .. }) => {
            return Err(invalid("/note", "goes with resolve and ignore only"));
        }
        Some(n) => Some(
            super::text::clean(n, limits::FRICTION_NOTE_MAX)
                .map_err(|why| invalid("/note", why))?,
        ),
    };
    Ok((action, note))
}

// ---- one issue, one dashboard ----

/// Why one issue of a bulk action did not change.
enum Refused {
    NotFound,
    NoChange,
    VersionInvalid,
}

impl Refused {
    fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::NoChange => "no_change",
            Self::VersionInvalid => "version_invalid",
        }
    }
}

/// A version a resolve may name: a commit for a library skill, a semver for anything else.
fn version_fits(row: &IssueRow, version: &str) -> bool {
    if row.target_kind == "library_skill" {
        version.len() == 40 && version.bytes().all(|b| b.is_ascii_hexdigit())
    } else {
        parse_semver(version).is_some()
    }
}

fn newest_semver(versions: &[String]) -> Option<String> {
    versions
        .iter()
        .filter_map(|v| parse_semver(v).map(|s| (s, v)))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, v)| v.clone())
}

/// What `action` makes of `current`, or why it doesn't change anything.
async fn next_state(
    conn: &mut PgConnection,
    viewer: Viewer,
    row: &IssueRow,
    current: &State,
    action: &Action,
) -> Result<Result<State, Refused>, DbError> {
    let view = viewer.org();
    let mut next = State {
        status: current.status.clone(),
        new: false,
        regressed: false,
        back_from_ignore: false,
        resolve: current.resolve.clone(),
        ignore: current.ignore.clone(),
        ignore_ends_at: current.ignore_ends_at,
        version: current.version + 1,
    };
    let badged = current.new || current.regressed || current.back_from_ignore;
    match action {
        Action::Review => {
            if !badged {
                return Ok(Err(Refused::NoChange));
            }
            return Ok(Ok(next));
        }
        Action::Unresolve => {
            if current.status == "unresolved" {
                return Ok(Err(Refused::NoChange));
            }
            next.status = "unresolved".into();
            next.resolve = None;
            next.ignore = None;
            next.ignore_ends_at = None;
        }
        Action::Resolve { how, version } => {
            if let Some(v) = version
                && !version_fits(row, v)
            {
                return Ok(Err(Refused::VersionInvalid));
            }
            let same = current.status == "resolved"
                && current
                    .resolve
                    .clone()
                    .and_then(|v| serde_json::from_value::<Resolve>(v).ok())
                    .is_some_and(|r| r.how == *how && r.version == *version);
            if same {
                return Ok(Err(Refused::NoChange));
            }
            let seen = if how == "next_version" {
                newest_semver(&repo::seen_versions(conn, row.id, view).await?)
            } else {
                None
            };
            next.status = "resolved".into();
            next.resolve = Some(json!(Resolve {
                how: how.clone(),
                version: version.clone(),
                at: repo::now(conn).await?,
                seen,
            }));
            next.ignore = None;
            next.ignore_ends_at = None;
        }
        Action::Ignore {
            until,
            days,
            agents,
        } => {
            let same = current.status == "ignored"
                && current
                    .ignore
                    .clone()
                    .and_then(|v| serde_json::from_value::<Ignore>(v).ok())
                    .is_some_and(|i| i.until == *until && i.days == *days && i.agents == *agents);
            if same {
                return Ok(Err(Refused::NoChange));
            }
            let ends_at = match days {
                Some(d) => Some(repo::now(conn).await? + Duration::days(*d)),
                None => None,
            };
            let agents_seen = match (agents, view) {
                (None, _) => None,
                (Some(_), None) => Some(repo::distinct_agents(conn, row.id).await?),
                (Some(_), Some(org)) => Some(repo::org_reporters(conn, row.id, org).await?),
            };
            next.status = "ignored".into();
            next.resolve = None;
            next.ignore = Some(json!(Ignore {
                until: until.clone(),
                ends_at,
                days: *days,
                agents: *agents,
                agents_seen,
            }));
            next.ignore_ends_at = ends_at;
        }
    }
    Ok(Ok(next))
}

/// Applies `action` to one issue in the viewer's dashboard, in one transaction. `Ok(Err(_))`
/// leaves it as it was. Returns the issue's number with the new state.
async fn apply(
    pool: &PgPool,
    viewer: Viewer,
    id: Uuid,
    action: &Action,
    note: Option<&str>,
    by: Uuid,
    action_id: Uuid,
) -> Result<Result<(i64, State), Refused>, ApiError> {
    let mut tx = pool.begin().await.map_err(DbError::from)?;
    if repo::lock_issues(&mut tx, &[id]).await?.is_empty() {
        return Ok(Err(Refused::NotFound));
    }
    // The dashboard's own rule of what it has, read under the lock.
    let Some(row) = visibility::find_on(&mut tx, viewer, id).await? else {
        return Ok(Err(Refused::NotFound));
    };
    let view = viewer.org();
    let current = repo::state(&mut *tx, id, view)
        .await?
        .unwrap_or_else(untouched);
    let next = match next_state(&mut tx, viewer, &row, &current, action).await? {
        Ok(next) => next,
        Err(r) => return Ok(Err(r)),
    };
    repo::put_state(&mut tx, id, view, &next).await?;
    repo::add_event(
        &mut tx,
        &NewEvent {
            issue: id,
            view,
            kind: action.kind(),
            action: Some(action_id),
            by: Some(by),
            before: Some(snapshot(&current)),
            after: Some(snapshot(&next)),
            note,
            other: None,
        },
    )
    .await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(Ok((row.number, next)))
}

/// The best-effort audit row of one issue of a dashboard's action: never the note.
fn audit_one(
    state: &AppState,
    c: &Caller,
    viewer: Viewer,
    action: &str,
    issue: (Uuid, i64),
    action_id: Uuid,
    how: Option<&str>,
) {
    let scope = match viewer {
        Viewer::Instance => "instance",
        Viewer::Organization(_) => "organization",
    };
    let mut meta = json!({
        "issue": format!("TP-{}", issue.1), "action_id": action_id, "scope": scope,
    });
    if let Some(how) = how {
        meta["how"] = json!(how);
    }
    let actor = match viewer {
        Viewer::Instance => AuditActor::instance_admin(c),
        Viewer::Organization(_) => AuditActor::from_caller(c),
    };
    let mut ev = AuditEvent::new(actor, format!("tool_problem.{action}"), Outcome::Success)
        .target("tool_problem", issue.0)
        .metadata(meta);
    if let Viewer::Organization(org) = viewer {
        ev = ev.org(org);
    }
    audit::record(state, ev);
}

fn failed(id: Uuid, code: &str) -> ToolProblemActionResult {
    ToolProblemActionResult {
        id,
        ok: false,
        state: None,
        code: Some(code.to_owned()),
    }
}

fn changed_to(id: Uuid, s: &State) -> ToolProblemActionResult {
    ToolProblemActionResult {
        id,
        ok: true,
        state: Some(state_view(s)),
        code: None,
    }
}

/// A triage request on the viewer's dashboard: each issue on its own, one `action_id` for all.
pub async fn run(
    state: &AppState,
    c: &Caller,
    viewer: Viewer,
    request: ToolProblemTriageRequest,
) -> Result<ToolProblemTriageResult, ApiError> {
    let ids = bulk_ids(&request.ids)?;
    let (action, note) = parse(&request)?;
    let action_id = Uuid::now_v7();
    let mut results = Vec::with_capacity(ids.len());
    for id in ids {
        match apply(
            &state.pool,
            viewer,
            id,
            &action,
            note.as_deref(),
            c.user_id,
            action_id,
        )
        .await?
        {
            Ok((number, next)) => {
                audit_one(
                    state,
                    c,
                    viewer,
                    action.name(),
                    (id, number),
                    action_id,
                    action.how(),
                );
                results.push(changed_to(id, &next));
            }
            Err(r) => results.push(failed(id, r.code())),
        }
    }
    Ok(ToolProblemTriageResult { action_id, results })
}

/// Restores what the action `action_id` of the viewer's dashboard found, issue by issue, only
/// where the state is still the one the action wrote.
pub async fn undo(
    state: &AppState,
    c: &Caller,
    viewer: Viewer,
    action_id: Uuid,
) -> Result<ToolProblemUndoResult, ApiError> {
    let view = viewer.org();
    let events = repo::action_events(
        &state.pool,
        view,
        action_id,
        limits::FRICTION_UNDO_WINDOW.as_secs_f64(),
    )
    .await?;
    if events.is_empty() {
        return Err(ApiError::not_found("Action not found."));
    }
    if events.iter().any(|e| e.expired) {
        return Err(ApiError::conflict(
            "undo_expired",
            "An action can be undone for 10 minutes.",
        ));
    }
    let mut results = Vec::with_capacity(events.len());
    for e in events {
        let id = e.issue_id;
        let mut tx = state.pool.begin().await.map_err(DbError::from)?;
        let locked = repo::lock_issues(&mut tx, &[id]).await?;
        let live = locked.first().is_some_and(|l| l.merged_into.is_none());
        let row = if live {
            visibility::find_on(&mut tx, viewer, id).await?
        } else {
            None
        };
        let current = repo::state(&mut *tx, id, view).await?;
        let written = e
            .after
            .as_ref()
            .and_then(|a| a.get("version"))
            .and_then(Value::as_i64);
        let (Some(row), Some(current), Some(mut back)) =
            (row, current, e.before.as_ref().and_then(restored))
        else {
            results.push(failed(id, "changed"));
            continue;
        };
        if written != Some(i64::from(current.version)) {
            results.push(failed(id, "changed"));
            continue;
        }
        back.version = current.version + 1;
        repo::put_state(&mut tx, id, view, &back).await?;
        repo::add_event(
            &mut tx,
            &NewEvent {
                issue: id,
                view,
                kind: "undone",
                action: Some(action_id),
                by: Some(c.user_id),
                before: Some(snapshot(&current)),
                after: Some(snapshot(&back)),
                ..NewEvent::default()
            },
        )
        .await?;
        tx.commit().await.map_err(DbError::from)?;
        audit_one(state, c, viewer, "undo", (id, row.number), action_id, None);
        results.push(changed_to(id, &back));
    }
    Ok(ToolProblemUndoResult { results })
}

// ---- automatic returns ----

/// What a filing tells the automatic returns about the report.
pub struct ReportFacts<'a> {
    pub org: Uuid,
    /// A library skill's library; `None` for a package or Aurora.
    pub library: Option<Uuid>,
    pub version: &'a str,
    pub version_at: Option<DateTime<Utc>>,
    pub turn_started_at: DateTime<Utc>,
    /// The agent had not reported the issue before.
    pub new_reporter: bool,
}

/// The orders a regression goes by that need the database: when a library's commits were first
/// recorded, of the resolve's commit and of the report's.
#[derive(Debug, Default, Clone, Copy)]
pub struct FirstRecords {
    pub named: Option<DateTime<Utc>>,
    pub reported: Option<DateTime<Utc>>,
}

fn at_least(version: &str, than: &str) -> bool {
    match (parse_semver(version), parse_semver(than)) {
        (Some(v), Some(t)) => v >= t,
        _ => false,
    }
}

/// (C-1199) Whether a report is the problem coming back after `resolve`. A report on an older
/// version only counts.
#[must_use]
pub fn regresses(resolve: &Resolve, r: &ReportFacts<'_>, records: FirstRecords) -> bool {
    let library = r.library.is_some();
    match resolve.how.as_str() {
        "now" => r.turn_started_at > resolve.at,
        // A library's versions go by when they were pinned.
        "next_version" if library => r.version_at.is_some_and(|at| at > resolve.at),
        "next_version" => {
            let seen: Option<SemVer> = resolve.seen.as_deref().and_then(parse_semver);
            seen.is_some_and(|s| parse_semver(r.version).is_some_and(|v| v > s))
        }
        "version" => {
            let Some(named) = resolve.version.as_deref() else {
                return false;
            };
            if library {
                r.version.eq_ignore_ascii_case(named)
                    || matches!((records.reported, records.named), (Some(a), Some(b)) if a >= b)
            } else {
                at_least(r.version, named)
            }
        }
        _ => false,
    }
}

/// Writes an automatic return to `unresolved`.
async fn come_back(
    conn: &mut PgConnection,
    issue: Uuid,
    view: Option<Uuid>,
    current: &State,
    kind: &str,
) -> Result<(), DbError> {
    let next = State {
        status: "unresolved".into(),
        new: false,
        regressed: kind == "regressed",
        back_from_ignore: kind == "back_from_ignore",
        resolve: None,
        ignore: None,
        ignore_ends_at: None,
        version: current.version + 1,
    };
    repo::put_state(conn, issue, view, &next).await?;
    repo::add_event(
        conn,
        &NewEvent {
            issue,
            view,
            kind,
            before: Some(snapshot(current)),
            after: Some(snapshot(&next)),
            ..NewEvent::default()
        },
    )
    .await
}

/// In the filing's transaction, which holds the issue's row: the returns of the dashboards that
/// count the report, the instance's and the reporting organization's.
pub async fn on_report(
    conn: &mut PgConnection,
    issue: Uuid,
    r: &ReportFacts<'_>,
) -> Result<(), DbError> {
    for view in [None, Some(r.org)] {
        let Some(current) = repo::state(&mut *conn, issue, view).await? else {
            continue;
        };
        if current.status == "resolved" {
            let Some(resolve) = current
                .resolve
                .clone()
                .and_then(|v| serde_json::from_value::<Resolve>(v).ok())
            else {
                continue;
            };
            let mut records = FirstRecords::default();
            if let (Some(library), Some(named)) = (r.library, resolve.version.as_deref()) {
                records.named = repo::commit_first_record(conn, library, named).await?;
                records.reported = repo::commit_first_record(conn, library, r.version).await?;
            }
            if regresses(&resolve, r, records) {
                come_back(conn, issue, view, &current, "regressed").await?;
            }
        } else if current.status == "ignored" && r.new_reporter {
            let Some(ignore) = current
                .ignore
                .clone()
                .and_then(|v| serde_json::from_value::<Ignore>(v).ok())
            else {
                continue;
            };
            let (Some(more), Some(seen)) = (ignore.agents, ignore.agents_seen) else {
                continue;
            };
            let now = match view {
                None => repo::distinct_agents(conn, issue).await?,
                Some(org) => repo::org_reporters(conn, issue, org).await?,
            };
            if now >= seen.saturating_add(more) {
                come_back(conn, issue, view, &current, "back_from_ignore").await?;
            }
        }
    }
    Ok(())
}

/// States one pass of the expiry job returns at most.
const EXPIRY_BATCH: i64 = 500;

/// Returns the ignores whose time has passed to `unresolved`. Returns how many.
pub async fn expire_ignores(pool: &PgPool) -> Result<usize, ApiError> {
    let due = repo::ignores_due(pool, EXPIRY_BATCH).await?;
    let mut returned = 0;
    for (issue, view) in due {
        let mut tx = pool.begin().await.map_err(DbError::from)?;
        repo::lock_issues(&mut tx, &[issue]).await?;
        let Some(current) = repo::state(&mut *tx, issue, view).await? else {
            continue;
        };
        // Read again under the lock: someone may have changed it meanwhile.
        let now = repo::now(&mut tx).await?;
        if current.status != "ignored" || current.ignore_ends_at.is_none_or(|at| at > now) {
            continue;
        }
        come_back(&mut tx, issue, view, &current, "back_from_ignore").await?;
        tx.commit().await.map_err(DbError::from)?;
        returned += 1;
    }
    Ok(returned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap_or_default()
    }

    fn resolve(how: &str, version: Option<&str>, seen: Option<&str>) -> Resolve {
        Resolve {
            how: how.into(),
            version: version.map(str::to_owned),
            at: at("2027-01-10T00:00:00Z"),
            seen: seen.map(str::to_owned),
        }
    }

    fn facts<'a>(library: bool, version: &'a str, started: &str, pinned: &str) -> ReportFacts<'a> {
        ReportFacts {
            org: Uuid::nil(),
            library: library.then(Uuid::nil),
            version,
            version_at: Some(at(pinned)),
            turn_started_at: at(started),
            new_reporter: false,
        }
    }

    #[test]
    fn each_way_of_resolving_regresses_by_its_own_order() {
        let before = "2027-01-09T00:00:00Z";
        let after = "2027-01-11T00:00:00Z";
        let none = FirstRecords::default();
        let now = resolve("now", None, None);
        assert!(!regresses(
            &now,
            &facts(false, "9.0.0", before, after),
            none
        ));
        assert!(regresses(&now, &facts(false, "0.1.0", after, before), none));
        // A package: newer than the newest seen, by semver, not by text.
        let next = resolve("next_version", None, Some("1.9.0"));
        for (version, back) in [
            ("1.9.0", false),
            ("1.10.0", true),
            ("1.2.0", false),
            ("2.0.0-rc.1", true),
        ] {
            assert_eq!(
                regresses(&next, &facts(false, version, after, after), none),
                back,
                "{version}"
            );
        }
        let named = resolve("version", Some("1.3.0"), None);
        for (version, back) in [
            ("1.2.9", false),
            ("1.3.0", true),
            ("1.3.0-rc.1", false),
            ("2.0.0", true),
        ] {
            assert_eq!(
                regresses(&named, &facts(false, version, after, after), none),
                back,
                "{version}"
            );
        }
        // A library: by when the version was pinned, and for a named commit by first record.
        assert!(!regresses(&next, &facts(true, "ffff", after, before), none));
        assert!(regresses(&next, &facts(true, "0000", before, after), none));
        let commit = resolve("version", Some("cccc"), None);
        let records = |named: &str, reported: &str| FirstRecords {
            named: Some(at(named)),
            reported: Some(at(reported)),
        };
        assert!(!regresses(
            &commit,
            &facts(true, "dddd", after, after),
            records(after, before)
        ));
        assert!(regresses(
            &commit,
            &facts(true, "eeee", before, before),
            records(before, after)
        ));
        assert!(regresses(
            &commit,
            &facts(true, "cccc", before, before),
            none
        ));
        assert!(!regresses(
            &commit,
            &facts(true, "eeee", after, after),
            none
        ));
    }
}
