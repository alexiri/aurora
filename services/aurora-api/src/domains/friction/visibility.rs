//! (P6-FRIC-1A, C-1196, C-1197, D-527(f), SEC-181 (2)) **Who sees what.** Every read of an issue
//! or of its reports goes through this module and takes a [`Viewer`]; the two SQL rules it binds
//! are `repo::friction::{IN_VIEW, READABLE}`. The instance reads every issue, its counters and
//! structured fields, and the text only of reports whose organization shares **now**. An
//! organization reads the issues its own agents reported, with its own figures and its own
//! reports. Nothing of another organization's name, label or text is in an organization's view,
//! nor a target only another organization reported, nor an administrator's title or
//! description: its title is built from its own reports (`repo::friction::matching_sql`). The
//! history (`history`) and Copy feedback (`export_load`) read through this module too. The one
//! thing an organization reads of the instance's is an issue's status, with its badges, resolve
//! choice, ignore condition and status events (C-1274).

use super::dto::*;
use super::public_url;
use aurora_core::{ApiError, limits};
use aurora_db::DbError;
use aurora_db::repo::friction::{self as repo, IssueFilter, IssueRow, IssueSort};
use aurora_db::repo::friction_triage::{self as triage_repo, ExportReport};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeMap, HashMap};
use utoipa::IntoParams;
use uuid::Uuid;

use crate::http::pagination::{Cursor, Pagination};

/// Whose dashboard is asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Viewer {
    /// The instance's (instance administrators).
    Instance,
    /// One organization's (its owners and admins).
    Organization(Uuid),
}

impl Viewer {
    /// The view the read rules bind: `None` for the instance.
    pub(super) fn org(self) -> Option<Uuid> {
        match self {
            Self::Instance => None,
            Self::Organization(o) => Some(o),
        }
    }
}

fn not_found() -> ApiError {
    ApiError::not_found("Issue not found.")
}

fn bad(path: &str, why: &str) -> ApiError {
    ApiError::invalid_field("Invalid query.", path, why)
}

const LIST_DEFAULT: u32 = 25;
const REPORTS_DEFAULT: u32 = 20;
const PAGE_MAX: u32 = 100;
const SEARCH_MAX: usize = 100;
const TARGETS_SHOWN: usize = 5;
const VERSIONS_SHOWN: usize = 5;
const DAYS: usize = 30;

/// The list's query (C-1197). An unknown value is 400.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ToolProblemListParams {
    /// `unresolved` (default), `resolved`, `ignored` or `all`.
    pub tab: Option<String>,
    /// Text in titles and targets, at most 100 characters (never report text).
    pub q: Option<String>,
    /// A target kind.
    pub kind: Option<String>,
    /// An app id.
    pub app: Option<String>,
    /// A package id.
    pub package: Option<String>,
    /// `new`, `regressed` or `back_from_ignore`.
    pub badge: Option<String>,
    /// `true`: only issues with a published known issue.
    pub known_issue: Option<String>,
    /// `true`: also issues without a report for 60 days.
    pub include_quiet: Option<String>,
    /// `agents` (default), `reports`, `last_seen`, `first_seen` or `trend`; descending.
    pub sort: Option<String>,
    /// 1..=100 (default 25).
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

fn flag(path: &str, v: Option<&str>) -> Result<bool, ApiError> {
    match v {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(bad(path, "must be true or false")),
    }
}

fn one_of<'a>(
    path: &str,
    v: Option<&'a str>,
    allowed: &[&str],
) -> Result<Option<&'a str>, ApiError> {
    match v {
        None | Some("") => Ok(None),
        Some(v) if allowed.contains(&v) => Ok(Some(v)),
        Some(_) => Err(bad(path, "is not one of the values")),
    }
}

fn page_limit(v: Option<u32>, default: u32) -> Result<usize, ApiError> {
    let n = v.unwrap_or(default);
    if !(1..=PAGE_MAX).contains(&n) {
        return Err(bad("/limit", "must be between 1 and 100"));
    }
    Ok(n as usize)
}

/// The list's cursor is an offset into the sorted result, opaque to the caller.
fn offset_of(cursor: Option<&str>) -> Result<usize, ApiError> {
    let Some(c) = cursor.filter(|c| !c.is_empty()) else {
        return Ok(0);
    };
    URL_SAFE_NO_PAD
        .decode(c)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| s.strip_prefix("o:").and_then(|n| n.parse().ok()))
        .ok_or_else(|| bad("/cursor", "malformed cursor"))
}

/// The most reported first, ties by version.
fn top_versions(counts: impl IntoIterator<Item = (String, i64)>) -> Vec<ToolProblemVersionCount> {
    let mut v: Vec<ToolProblemVersionCount> = counts
        .into_iter()
        .map(|(version, reports)| ToolProblemVersionCount { version, reports })
        .collect();
    v.sort_by(|a, b| {
        b.reports
            .cmp(&a.reports)
            .then_with(|| a.version.cmp(&b.version))
    });
    v
}

/// The list rows of `rows`, with what each needs from the other tables.
async fn rows_of(
    pool: &PgPool,
    viewer: Viewer,
    rows: Vec<IssueRow>,
) -> Result<Vec<ToolProblemIssueRow>, ApiError> {
    let view = viewer.org();
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let mut targets: HashMap<Uuid, Vec<String>> = HashMap::new();
    for t in repo::targets(pool, view, &ids).await? {
        let list = targets.entry(t.issue_id).or_default();
        if !list.contains(&t.target) {
            list.push(t.target);
        }
    }
    let mut daily: HashMap<Uuid, Vec<i64>> = HashMap::new();
    for (issue, age, n) in repo::daily(pool, view, &ids).await? {
        let days = daily.entry(issue).or_insert_with(|| vec![0; DAYS]);
        if let Some(slot) = usize::try_from(age)
            .ok()
            .filter(|a| *a < DAYS)
            .and_then(|a| days.get_mut(DAYS - 1 - a))
        {
            *slot += n;
        }
    }
    // The instance keeps its version counts on the issue (they outlive the reports); an
    // organization's are those of its stored reports.
    let mut versions: HashMap<Uuid, Vec<(String, i64)>> = HashMap::new();
    if view.is_some() {
        for (issue, version, n) in repo::report_versions(pool, view, &ids).await? {
            versions.entry(issue).or_default().push((version, n));
        }
    }
    Ok(rows
        .into_iter()
        .map(|r| {
            let mut shown = targets.remove(&r.id).unwrap_or_default();
            shown.truncate(TARGETS_SHOWN);
            let mut v = match view {
                None => top_versions(
                    r.versions
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(k, n)| (k.clone(), n.as_i64().unwrap_or(0))),
                ),
                Some(_) => top_versions(versions.remove(&r.id).unwrap_or_default()),
            };
            v.truncate(VERSIONS_SHOWN);
            ToolProblemIssueRow {
                id: r.id,
                reference: format!("TP-{}", r.number),
                badges: super::triage::badges(
                    r.badge_new,
                    r.badge_regressed,
                    r.badge_back_from_ignore,
                ),
                title: r.title,
                target_kind: r.target_kind,
                targets: shown,
                category: r.category,
                signal: r.signal,
                status: r.status,
                ignore: r
                    .ignore_condition
                    .and_then(|v| serde_json::from_value(v).ok()),
                resolved: r.resolve.and_then(|v| serde_json::from_value(v).ok()),
                known_issue: false,
                counts: ToolProblemCounts {
                    reports: r.reports,
                    repeats: r.repeats,
                    agents: r.agents,
                    workspaces: r.workspaces,
                    organizations: r.organizations,
                },
                global: view.map(|_| ToolProblemGlobalCounts {
                    reports: r.global_reports,
                    agents: r.global_agents,
                    organizations: r.global_organizations,
                }),
                daily: daily.remove(&r.id).unwrap_or_else(|| vec![0; DAYS]),
                trend: r.trend,
                first_seen_at: r.first_seen_at,
                last_seen_at: r.last_seen_at,
                versions: v,
            }
        })
        .collect())
}

/// The filter of a dashboard as it opens: no search, no filter, quiet issues left out. The list
/// starts from it, and so do the attention counts and items (C-1271): one definition.
fn default_filter() -> IssueFilter {
    IssueFilter {
        quiet_after_days: Some(limits::FRICTION_QUIET_DAYS),
        ..IssueFilter::default()
    }
}

/// The number of issues in the Unresolved tab of the dashboard as it opens (the list's
/// `counts.unresolved`), without reading any text.
pub async fn unresolved_count(pool: &PgPool, viewer: Viewer) -> Result<i64, ApiError> {
    let by_status = repo::status_counts(pool, viewer.org(), &default_filter()).await?;
    Ok(by_status
        .iter()
        .filter(|(s, _)| s == "unresolved")
        .map(|(_, n)| n)
        .sum())
}

/// The first `limit` issues of that same Unresolved tab, most agents first (the list's default
/// sort). Their figures are the viewer's own.
pub async fn unresolved_issues(
    pool: &PgPool,
    viewer: Viewer,
    limit: i64,
) -> Result<Vec<IssueRow>, ApiError> {
    Ok(repo::issue_page(
        pool,
        viewer.org(),
        &default_filter(),
        Some("unresolved"),
        IssueSort::Agents,
        limit,
        0,
    )
    .await?)
}

/// The list of a dashboard: search, filters, tabs, sorting and counts.
pub async fn list(
    pool: &PgPool,
    viewer: Viewer,
    q: ToolProblemListParams,
) -> Result<ToolProblemList, ApiError> {
    let tab = one_of(
        "/tab",
        q.tab.as_deref(),
        &["unresolved", "resolved", "ignored", "all"],
    )?
    .unwrap_or("unresolved")
    .to_owned();
    let kinds: Vec<&str> = super::target::Kind::ALL
        .iter()
        .map(|k| k.as_str())
        .collect();
    let kind = one_of("/kind", q.kind.as_deref(), &kinds)?.map(str::to_owned);
    let badge = one_of(
        "/badge",
        q.badge.as_deref(),
        &["new", "regressed", "back_from_ignore"],
    )?
    .map(str::to_owned);
    let sort = match one_of(
        "/sort",
        q.sort.as_deref(),
        &["agents", "reports", "last_seen", "first_seen", "trend"],
    )? {
        Some("reports") => IssueSort::Reports,
        Some("last_seen") => IssueSort::LastSeen,
        Some("first_seen") => IssueSort::FirstSeen,
        Some("trend") => IssueSort::Trend,
        _ => IssueSort::Agents,
    };
    if q.q
        .as_deref()
        .is_some_and(|s| s.chars().count() > SEARCH_MAX)
    {
        return Err(bad("/q", "at most 100 characters"));
    }
    let known_issue = flag("/known_issue", q.known_issue.as_deref())?;
    let include_quiet = flag("/include_quiet", q.include_quiet.as_deref())?;
    let limit = page_limit(q.limit, LIST_DEFAULT)?;
    let offset = offset_of(q.cursor.as_deref())?;
    let text = |v: Option<String>| v.filter(|s| !s.is_empty());
    let filter = IssueFilter {
        q: text(q.q),
        kind,
        app: text(q.app),
        package: text(q.package),
        badge,
        known_issue,
        quiet_after_days: if include_quiet {
            None
        } else {
            default_filter().quiet_after_days
        },
        id: None,
    };
    let by_status = repo::status_counts(pool, viewer.org(), &filter).await?;
    let count = |status: &str| {
        by_status
            .iter()
            .filter(|(s, _)| s == status)
            .map(|(_, n)| n)
            .sum()
    };
    let counts = ToolProblemTabCounts {
        unresolved: count("unresolved"),
        resolved: count("resolved"),
        ignored: count("ignored"),
        all: by_status.iter().map(|(_, n)| n).sum(),
    };
    // One row more than the page tells whether another page follows.
    let mut page = repo::issue_page(
        pool,
        viewer.org(),
        &filter,
        (tab != "all").then_some(tab.as_str()),
        sort,
        i64::try_from(limit).unwrap_or(i64::MAX).saturating_add(1),
        i64::try_from(offset).unwrap_or(i64::MAX),
    )
    .await?;
    let more = page.len() > limit;
    page.truncate(limit);
    let end = offset.saturating_add(page.len());
    let next_cursor = more.then(|| URL_SAFE_NO_PAD.encode(format!("o:{end}")));
    Ok(ToolProblemList {
        items: rows_of(pool, viewer, page).await?,
        counts,
        next_cursor,
    })
}

/// The one access rule of a single issue: 404 unless the viewer's dashboard has it.
pub async fn find(pool: &PgPool, viewer: Viewer, id: Uuid) -> Result<IssueRow, ApiError> {
    let mut conn = pool.acquire().await.map_err(DbError::from)?;
    find_on(&mut conn, viewer, id).await?.ok_or_else(not_found)
}

/// [`find`] on a connection the caller holds (triage asks under the issue's lock).
pub async fn find_on(
    conn: &mut PgConnection,
    viewer: Viewer,
    id: Uuid,
) -> Result<Option<IssueRow>, DbError> {
    let filter = IssueFilter {
        id: Some(id),
        ..IssueFilter::default()
    };
    Ok(repo::issues(conn, viewer.org(), &filter)
        .await?
        .into_iter()
        .next())
}

/// The newest `limit` reports of an issue whose text the viewer may read (the caller has asked
/// [`find`]), and how many older readable ones were left out.
pub async fn export_reports(
    pool: &PgPool,
    viewer: Viewer,
    id: Uuid,
    limit: i64,
) -> Result<(Vec<ExportReport>, i64), ApiError> {
    let reports = triage_repo::export_reports(pool, viewer.org(), id, limit).await?;
    let (stored, unreadable) = repo::report_counts(pool, viewer.org(), id).await?;
    let loaded = i64::try_from(reports.len()).unwrap_or(i64::MAX);
    Ok((reports, (stored - unreadable - loaded).max(0)))
}

async fn hidden(
    pool: &PgPool,
    viewer: Viewer,
    row: &IssueRow,
) -> Result<ToolProblemHidden, ApiError> {
    let (stored, unreadable) = repo::report_counts(pool, viewer.org(), row.id).await?;
    Ok(ToolProblemHidden {
        not_shared: unreadable,
        deleted: (row.reports - stored).max(0),
    })
}

async fn maintainers(
    pool: &PgPool,
    names: &[String],
) -> Result<HashMap<String, ToolProblemMaintainer>, DbError> {
    let ids: Vec<Uuid> = names
        .iter()
        .filter_map(|m| m.strip_prefix("addon:"))
        .filter_map(|id| id.parse().ok())
        .collect();
    let addons = repo::addon_sources_named(pool, &ids).await?;
    Ok(names
        .iter()
        .map(|m| {
            let (kind, rest) = m.split_once(':').unwrap_or((m.as_str(), ""));
            let (label, url) = match kind {
                "addon" => addons
                    .iter()
                    .find(|(id, ..)| id.to_string() == rest)
                    .map_or_else(
                        || ("Addon".to_owned(), None),
                        |(_, name, home)| (name.clone(), home.as_deref().and_then(public_url)),
                    ),
                "library" => {
                    let url = public_url(rest);
                    (url.clone().unwrap_or_else(|| "Library".to_owned()), url)
                }
                "publisher" => (rest.to_owned(), None),
                _ => ("Aurora".to_owned(), None),
            };
            (
                m.clone(),
                ToolProblemMaintainer {
                    kind: kind.to_owned(),
                    label,
                    url,
                },
            )
        })
        .collect())
}

fn summed<K: Ord>(items: impl IntoIterator<Item = (K, i64)>) -> BTreeMap<K, i64> {
    let mut m = BTreeMap::new();
    for (k, n) in items {
        *m.entry(k).or_default() += n;
    }
    m
}

/// One issue's page.
pub async fn issue(pool: &PgPool, viewer: Viewer, id: Uuid) -> Result<ToolProblemIssue, ApiError> {
    let row = find(pool, viewer, id).await?;
    let view = viewer.org();
    let reports_hidden = hidden(pool, viewer, &row).await?;
    let description = row.description.clone();
    let automatic_title = row.automatic_title.clone();
    let parts = repo::breakdown(pool, view, id).await?;
    let signals = repo::signals(pool, view, id)
        .await?
        .into_iter()
        .map(|(signal, policy, count)| ToolProblemSignal {
            signal,
            count,
            policy,
        })
        .collect();
    let mut outcome = ToolProblemOutcomes::default();
    for p in &parts {
        match p.outcome.as_str() {
            "worked_around" => outcome.worked_around += p.reports,
            "retried_ok" => outcome.retried_ok += p.reports,
            _ => outcome.gave_up += p.reports,
        }
    }
    let versions = top_versions(summed(parts.iter().map(|p| (p.version.clone(), p.reports))));
    let mut models: Vec<ToolProblemModelCount> = summed(
        parts
            .iter()
            .map(|p| ((p.harness.clone(), p.model.clone()), p.reports)),
    )
    .into_iter()
    .map(|((harness, model), reports)| ToolProblemModelCount {
        harness,
        model,
        reports,
    })
    .collect();
    models.sort_by_key(|m| std::cmp::Reverse(m.reports));
    // The targets the viewer may be shown, each with the versions of the reports it counts.
    let mut shown: Vec<(String, String, String)> = Vec::new();
    for t in repo::targets(pool, view, &[id]).await? {
        let key = (t.target_kind, t.target, t.maintainer);
        if !shown.contains(&key) {
            shown.push(key);
        }
    }
    let names: Vec<String> = shown.iter().map(|k| k.2.clone()).collect();
    let by_name = maintainers(pool, &names).await?;
    let targets_detail = shown
        .into_iter()
        .filter_map(|(kind, target, maintainer)| {
            let versions = top_versions(summed(
                parts
                    .iter()
                    .filter(|p| {
                        p.target_kind == kind && p.target == target && p.maintainer == maintainer
                    })
                    .map(|p| (p.version.clone(), p.reports)),
            ));
            Some(ToolProblemTarget {
                maintainer: by_name.get(&maintainer)?.clone(),
                kind,
                target,
                versions,
            })
        })
        .collect();
    let merged_from = repo::merged_from(pool, id)
        .await?
        .into_iter()
        .map(|n| format!("TP-{n}"))
        .collect();
    // Merged aliases are the instance's own; an organization is shown none.
    let merged_from = if view.is_none() {
        merged_from
    } else {
        Vec::new()
    };
    let row = rows_of(pool, viewer, vec![row])
        .await?
        .pop()
        .ok_or_else(not_found)?;
    let (history, history_more) = super::history::of(pool, viewer, id, row.first_seen_at).await?;
    let instance = view.is_none();
    // Counts over every organization's calls: the instance's only.
    let failed_calls = match instance {
        true => super::signals::of_issue(pool, id).await?,
        false => None,
    };
    Ok(ToolProblemIssue {
        failed_calls,
        row,
        description,
        automatic_title,
        merged_from,
        targets_detail,
        breakdown: ToolProblemBreakdown {
            outcome,
            versions,
            models,
        },
        signals,
        reports_hidden,
        history,
        history_more,
        // Each dashboard copies; the rest, triage included, is the instance's.
        can: ToolProblemCan {
            triage: instance,
            edit: instance,
            merge: instance,
            split: instance,
            delete: instance,
            publish: false,
            export: true,
        },
    })
}

/// A stored summary as a report shows it: signals added up whatever their operation.
fn report_signals(summary: &Value) -> Vec<ToolProblemSignal> {
    summed(summary.as_array().into_iter().flatten().filter_map(|l| {
        Some((
            (
                l.get("signal")?.as_str()?.to_owned(),
                l.get("policy")?.as_bool()?,
            ),
            l.get("count")?.as_i64()?,
        ))
    }))
    .into_iter()
    .map(|((signal, policy), count)| ToolProblemSignal {
        signal,
        count,
        policy,
    })
    .collect()
}

fn uuids(v: &Value, key: &str) -> Vec<Uuid> {
    v.get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().and_then(|s| s.parse().ok()))
        .collect()
}

/// The issue's reports the viewer may read, newest first.
pub async fn reports(
    pool: &PgPool,
    viewer: Viewer,
    id: Uuid,
    limit: Option<u32>,
    cursor: Option<&str>,
) -> Result<ToolProblemReportPage, ApiError> {
    let row = find(pool, viewer, id).await?;
    let limit = page_limit(limit, REPORTS_DEFAULT)? as u32;
    let page = Pagination::new(Some(limit), cursor.filter(|c| !c.is_empty()))?;
    let mut rows =
        repo::readable_reports(pool, viewer.org(), id, page.after_key(), page.fetch()).await?;
    let next_cursor = (rows.len() > limit as usize).then(|| {
        rows.truncate(limit as usize);
        rows.last().map(|r| {
            Cursor {
                t: r.created_at,
                id: r.id,
            }
            .encode()
        })
    });
    let items = rows
        .into_iter()
        .map(|r| {
            // A report is listed only when its text is readable, so its links come with it.
            ToolProblemReport {
                id: r.id,
                created_at: r.created_at,
                category: r.category,
                outcome: r.outcome,
                tried: r.tried,
                happened: r.happened,
                workaround: r.workaround,
                repeats: r.repeats,
                harness: r.harness,
                model: r.model,
                version: r.version,
                organization_label: (viewer == Viewer::Instance).then_some(r.organization_name),
                signals: report_signals(&r.evidence_summary),
                flagged: r.flagged,
                evidence: Some(ToolProblemEvidence {
                    conversation_id: r.conversation_id,
                    turn_id: r.turn_id,
                    request_log_ids: uuids(&r.evidence, "request_log_ids"),
                    tool_call_ids: uuids(&r.evidence, "tool_call_ids"),
                }),
            }
        })
        .collect();
    Ok(ToolProblemReportPage {
        items,
        next_cursor: next_cursor.flatten(),
        hidden: hidden(pool, viewer, &row).await?,
    })
}
