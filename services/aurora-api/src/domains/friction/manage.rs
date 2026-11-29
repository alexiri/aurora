//! (P6-FRIC-1B, C-1201, SEC-181 (4)) **The instance administrators' actions** on an issue: edit,
//! merge, split and delete. No organization route reaches any of them. Merge, split and delete
//! lock their issue rows first, in id order, so two of them cannot deadlock; a filing that waits
//! for one re-reads the route (see `issue::file`).

use super::dto::*;
use super::visibility::{self, Viewer};
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::http::auth::Caller;
use aurora_core::{ApiError, limits};
use aurora_db::DbError;
use aurora_db::repo::friction_triage::{self as repo, Counters, Movable, NewEvent, ReporterMove};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

fn not_found() -> ApiError {
    ApiError::not_found("Issue not found.")
}

/// Locks `ids` in order; every one must be an issue of its own (not gone, not an alias).
async fn lock_all(conn: &mut PgConnection, ids: &[Uuid]) -> Result<Vec<repo::Locked>, ApiError> {
    let locked = repo::lock_issues(conn, ids).await?;
    if locked.len() != ids.len() || locked.iter().any(|l| l.merged_into.is_some()) {
        return Err(not_found());
    }
    Ok(locked)
}

fn number_of(locked: &[repo::Locked], id: Uuid) -> i64 {
    locked.iter().find(|l| l.id == id).map_or(0, |l| l.number)
}

fn audit_best_effort(state: &AppState, c: &Caller, action: &str, issue: Uuid, meta: Value) {
    audit::record(
        state,
        AuditEvent::new(AuditActor::instance_admin(c), action, Outcome::Success)
            .target("tool_problem", issue)
            .metadata(meta),
    );
}

// ---- edit ----

fn text(path: &str, raw: &str, max: usize) -> Result<String, ApiError> {
    super::text::clean(raw, max)
        .map_err(|why| ApiError::invalid_field("Invalid request.", path, why))
}

/// Sets the title and description administrators wrote; a null one restores the automatic title,
/// or clears the description.
pub async fn edit(
    state: &AppState,
    c: &Caller,
    id: Uuid,
    request: ToolProblemPatch,
) -> Result<ToolProblemIssue, ApiError> {
    let title = match &request.title {
        Some(Some(t)) => Some(Some(text("/title", t, limits::FRICTION_TITLE_MAX)?)),
        Some(None) => Some(None),
        None => None,
    };
    let description = match &request.description {
        Some(Some(d)) => Some(Some(text(
            "/description",
            d,
            limits::FRICTION_DESCRIPTION_MAX,
        )?)),
        Some(None) => Some(None),
        None => None,
    };
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    let locked = lock_all(&mut tx, &[id]).await?;
    repo::edit(
        &mut tx,
        id,
        title.as_ref().map(Option::as_deref),
        description.as_ref().map(Option::as_deref),
    )
    .await?;
    tx.commit().await.map_err(DbError::from)?;
    audit_best_effort(
        state,
        c,
        "tool_problem.update",
        id,
        json!({ "issue": format!("TP-{}", number_of(&locked, id)) }),
    );
    visibility::issue(&state.pool, Viewer::Instance, id).await
}

// ---- merge ----

/// Per version, the reports counted; at most the kept number, those no stored report has going
/// first, then the ones seen first longest ago.
fn capped(mut versions: BTreeMap<String, i64>, oldest_first: &[String]) -> Value {
    while versions.len() > limits::FRICTION_VERSIONS_MAX {
        let drop = versions
            .keys()
            .find(|k| !oldest_first.contains(k))
            .cloned()
            .or_else(|| {
                oldest_first
                    .iter()
                    .find(|k| versions.contains_key(*k))
                    .cloned()
            });
        let Some(drop) = drop else { break };
        versions.remove(&drop);
    }
    Value::Object(
        versions
            .into_iter()
            .map(|(k, v)| (k, json!(v)))
            .collect::<Map<_, _>>(),
    )
}

fn version_counts(v: &Value) -> impl Iterator<Item = (String, i64)> + '_ {
    v.as_object()
        .into_iter()
        .flatten()
        .map(|(k, n)| (k.clone(), n.as_i64().unwrap_or(0)))
}

fn clamp_i32(n: i64) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// The agent counts a dashboard's "until N more agents" is measured against.
async fn agents_by_view(
    conn: &mut PgConnection,
    issue: Uuid,
) -> Result<HashMap<Option<Uuid>, i64>, DbError> {
    let mut out: HashMap<Option<Uuid>, i64> = repo::reporter_counts(conn, issue)
        .await?
        .into_iter()
        .map(|(org, n)| (Some(org), n))
        .collect();
    out.insert(None, repo::distinct_agents(conn, issue).await?);
    Ok(out)
}

/// Moves each "until N more agents" mark of `issue` by the agents its dashboard gained (or lost)
/// without a report, so that only agents that report afterwards count.
async fn shift_ignores(
    conn: &mut PgConnection,
    issue: Uuid,
    views: &[(Option<Uuid>, Value)],
    before: &HashMap<Option<Uuid>, i64>,
) -> Result<(), DbError> {
    let after = agents_by_view(conn, issue).await?;
    for (view, ignore) in views {
        let delta = after.get(view).copied().unwrap_or(0) - before.get(view).copied().unwrap_or(0);
        let Some(seen) = ignore.get("agents_seen").and_then(Value::as_i64) else {
            continue;
        };
        if delta == 0 {
            continue;
        }
        let mut ignore = ignore.clone();
        ignore["agents_seen"] = json!((seen + delta).max(0));
        repo::put_ignore(conn, issue, *view, &ignore).await?;
    }
    Ok(())
}

/// Moves every report, reporter figure, route and counter of `ids` into `into`; the sources
/// become its aliases. `into` keeps its own state everywhere, and an organization with none for
/// it takes a source's.
pub async fn merge(
    state: &AppState,
    c: &Caller,
    request: ToolProblemMergeRequest,
) -> Result<ToolProblemIssue, ApiError> {
    let sources = super::triage::bulk_ids(&request.ids)?;
    let into = request.into;
    if sources.contains(&into) {
        return Err(ApiError::unprocessable(
            "merge_into_self",
            "An issue can't be merged into itself.",
        ));
    }
    let mut all = sources.clone();
    all.push(into);
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    let locked = lock_all(&mut tx, &all).await?;
    let mut total = repo::counters(&mut tx, into).await?;
    let mut versions: BTreeMap<String, i64> = version_counts(&total.versions).collect();
    // Ignores of `into` that already count agents, with the counts they were measured against.
    let into_ignores = repo::agent_ignores(&mut tx, into).await?;
    let into_before = agents_by_view(&mut tx, into).await?;
    // Each source's own counts, to give a copied state its mark on `into`.
    let mut source_agents: HashMap<Uuid, HashMap<Option<Uuid>, i64>> = HashMap::new();
    let (mut agents_floor, mut workspaces_floor, mut orgs_floor) = (
        total.distinct_agents,
        total.distinct_workspaces,
        total.distinct_orgs,
    );
    for &source in &sources {
        let s: Counters = repo::counters(&mut tx, source).await?;
        total.reports = total.reports.saturating_add(s.reports);
        total.repeats = total.repeats.saturating_add(s.repeats);
        total.first_seen_at = total.first_seen_at.min(s.first_seen_at);
        total.last_seen_at = total.last_seen_at.max(s.last_seen_at);
        agents_floor = agents_floor.max(s.distinct_agents);
        workspaces_floor = workspaces_floor.max(s.distinct_workspaces);
        orgs_floor = orgs_floor.max(s.distinct_orgs);
        for (v, n) in version_counts(&s.versions) {
            *versions.entry(v).or_default() += n;
        }
        source_agents.insert(source, agents_by_view(&mut tx, source).await?);
    }
    // The states are copied before the sources lose anything.
    let copied = repo::copy_org_states(&mut tx, &sources, into).await?;
    for &source in &sources {
        repo::move_into(&mut tx, source, into).await?;
        repo::make_alias(&mut tx, source, into).await?;
    }
    // Distinct counts come from the reporter rows, and never go down (an organization that was
    // deleted took its rows, not its share of the counts).
    let (agents, workspaces, orgs) = repo::reporter_distinct(&mut tx, into).await?;
    total.distinct_agents = clamp_i32(agents).max(agents_floor);
    total.distinct_workspaces = clamp_i32(workspaces).max(workspaces_floor);
    total.distinct_orgs = clamp_i32(orgs).max(orgs_floor);
    let order = aurora_db::repo::friction::versions_by_first_seen(&mut tx, into).await?;
    total.versions = capped(versions, &order);
    repo::put_counters(&mut tx, into, &total).await?;
    shift_ignores(&mut tx, into, &into_ignores, &into_before).await?;
    // A copied "until N more agents" counts from what its organization has on `into` now, less
    // what was already ahead of its mark on the source.
    let after = agents_by_view(&mut tx, into).await?;
    for (org, from) in copied {
        let Some((_, ignore)) = repo::agent_ignores(&mut tx, into)
            .await?
            .into_iter()
            .find(|(v, _)| *v == Some(org))
        else {
            continue;
        };
        let view = Some(org);
        let gained = after.get(&view).copied().unwrap_or(0)
            - source_agents
                .get(&from)
                .and_then(|m| m.get(&view))
                .copied()
                .unwrap_or(0);
        if let Some(seen) = ignore.get("agents_seen").and_then(Value::as_i64) {
            let mut ignore = ignore.clone();
            ignore["agents_seen"] = json!(seen + gained.max(0));
            repo::put_ignore(&mut tx, into, view, &ignore).await?;
        }
    }
    for &source in &sources {
        for (issue, kind, other) in [(into, "merged_from", source), (source, "merged_into", into)] {
            repo::add_event(
                &mut tx,
                &NewEvent {
                    issue,
                    kind,
                    by: Some(c.user_id),
                    other: Some(other),
                    ..NewEvent::default()
                },
            )
            .await?;
        }
    }
    tx.commit().await.map_err(DbError::from)?;
    for &source in &sources {
        audit_best_effort(
            state,
            c,
            "tool_problem.merge",
            source,
            json!({
                "issue": format!("TP-{}", number_of(&locked, source)),
                "into": format!("TP-{}", number_of(&locked, into)),
            }),
        );
    }
    visibility::issue(&state.pool, Viewer::Instance, into).await
}

// ---- split ----

/// The moved reports' figures per agent, in the order the agents first appear.
fn by_agent(moved: &[Movable]) -> Vec<ReporterMove> {
    let mut out: Vec<ReporterMove> = Vec::new();
    for r in moved {
        match out.iter_mut().find(|m| m.agent == r.agent_id) {
            Some(m) => {
                m.reports += 1;
                m.repeats = m.repeats.saturating_add(r.repeats);
                m.first = m.first.min(r.created_at);
                m.last = m.last.max(r.created_at);
            }
            None => out.push(ReporterMove {
                agent: r.agent_id,
                org: r.org_id,
                workspace: r.workspace_id,
                reports: 1,
                repeats: r.repeats,
                first: r.created_at,
                last: r.created_at,
            }),
        }
    }
    out
}

/// Moves the selected reports of `id` into a new issue with no route: only reports an
/// administrator moves arrive on it. It is unresolved and new in every dashboard.
pub async fn split(
    state: &AppState,
    c: &Caller,
    id: Uuid,
    request: ToolProblemSplitRequest,
) -> Result<ToolProblemIssue, ApiError> {
    if request.report_ids.is_empty() || request.report_ids.len() > limits::FRICTION_BULK_MAX {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/report_ids",
            "must hold 1 to 100 reports",
        ));
    }
    let wanted: HashSet<Uuid> = request.report_ids.iter().copied().collect();
    let ids: Vec<Uuid> = wanted.into_iter().collect();
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    let locked = lock_all(&mut tx, &[id]).await?;
    let moved = repo::movable_reports(&mut tx, id, &ids).await?;
    if moved.len() != ids.len() {
        return Err(ApiError::not_found("Report not found."));
    }
    let Some(first) = moved.first() else {
        return Err(ApiError::not_found("Report not found."));
    };
    let new = Uuid::now_v7();
    let title = super::fingerprint::title(&first.target, &first.category, &first.signal);
    let number = repo::insert_split_issue(&mut tx, new, &title, first).await?;
    let ignores = repo::agent_ignores(&mut tx, id).await?;
    let before_views = agents_by_view(&mut tx, id).await?;
    let mut source = repo::counters(&mut tx, id).await?;
    let (a0, w0, o0) = repo::reporter_distinct(&mut tx, id).await?;
    let moved_ids: Vec<Uuid> = moved.iter().map(|m| m.id).collect();
    repo::move_reports(&mut tx, &moved_ids, new).await?;
    let reporters = by_agent(&moved);
    for m in &reporters {
        repo::move_reporter(&mut tx, id, new, m).await?;
    }
    let reports = clamp_i32(i64::try_from(moved.len()).unwrap_or(i64::MAX));
    let repeats = moved
        .iter()
        .map(|m| m.repeats)
        .fold(0i32, i32::saturating_add);
    let mut of_new: BTreeMap<String, i64> = BTreeMap::new();
    for m in &moved {
        *of_new.entry(m.version.clone()).or_default() += 1;
    }
    let (agents, workspaces, orgs) = repo::reporter_distinct(&mut tx, new).await?;
    let order: Vec<String> = moved.iter().map(|m| m.version.clone()).collect();
    repo::put_counters(
        &mut tx,
        new,
        &Counters {
            reports,
            repeats,
            distinct_agents: clamp_i32(agents),
            distinct_workspaces: clamp_i32(workspaces),
            distinct_orgs: clamp_i32(orgs),
            first_seen_at: first.created_at,
            last_seen_at: moved
                .iter()
                .map(|m| m.created_at)
                .fold(first.created_at, Ord::max),
            versions: capped(of_new.clone(), &order),
        },
    )
    .await?;
    // What moved comes off the source's counters; a distinct count falls only by the reporters,
    // workspaces and organizations that left its rows.
    let (a1, w1, o1) = repo::reporter_distinct(&mut tx, id).await?;
    let less =
        |kept: i32, before: i64, after: i64| clamp_i32((i64::from(kept) - (before - after)).max(0));
    source.reports = (source.reports - reports).max(0);
    source.repeats = (source.repeats - repeats).max(0);
    source.distinct_agents = less(source.distinct_agents, a0, a1);
    source.distinct_workspaces = less(source.distinct_workspaces, w0, w1);
    source.distinct_orgs = less(source.distinct_orgs, o0, o1);
    let mut left: BTreeMap<String, i64> = version_counts(&source.versions).collect();
    for (v, n) in &of_new {
        if let Some(kept) = left.get_mut(v) {
            *kept -= n;
        }
    }
    left.retain(|_, n| *n > 0);
    source.versions = capped(left, &[]);
    repo::put_counters(&mut tx, id, &source).await?;
    shift_ignores(&mut tx, id, &ignores, &before_views).await?;
    for (issue, other) in [(id, new), (new, id)] {
        repo::add_event(
            &mut tx,
            &NewEvent {
                issue,
                kind: "split",
                by: Some(c.user_id),
                other: Some(other),
                ..NewEvent::default()
            },
        )
        .await?;
    }
    tx.commit().await.map_err(DbError::from)?;
    audit_best_effort(
        state,
        c,
        "tool_problem.split",
        id,
        json!({
            "issue": format!("TP-{}", number_of(&locked, id)),
            "into": format!("TP-{number}"),
            "reports": reports,
        }),
    );
    visibility::issue(&state.pool, Viewer::Instance, new).await
}

// ---- delete ----

/// Deletes issues with all they hold, aliases included. Critical: each is audited in the
/// transaction that deletes it. Returns how many issues were named and deleted.
pub async fn delete(state: &AppState, c: &Caller, ids: &[Uuid]) -> Result<usize, ApiError> {
    let mut tx = audit::begin(state).await?;
    let locked = lock_all(&mut tx, ids).await?;
    let mut events = Vec::with_capacity(ids.len());
    for l in &locked {
        let reports = repo::stored_reports(&mut tx, l.id).await?;
        events.push(
            AuditEvent::new(
                AuditActor::instance_admin(c),
                "tool_problem.delete",
                Outcome::Success,
            )
            .target("tool_problem", l.id)
            .metadata(json!({ "issue": format!("TP-{}", l.number), "reports": reports })),
        );
    }
    repo::delete_issues(&mut tx, ids).await?;
    audit::commit_critical_many(tx, &events).await?;
    Ok(locked.len())
}

/// `POST …/delete`: `confirm_count` says how many issues the person was shown.
pub async fn delete_many(
    state: &AppState,
    c: &Caller,
    request: ToolProblemDeleteRequest,
) -> Result<usize, ApiError> {
    if u64::try_from(request.ids.len()).ok() != Some(request.confirm_count) {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/confirm_count",
            "must equal the number of ids",
        ));
    }
    let ids = super::triage::bulk_ids(&request.ids)?;
    delete(state, c, &ids).await
}
