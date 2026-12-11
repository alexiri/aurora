//! (FIX-375, D-596, C-1278 (3)(4), SEC-207) Where computers' files stand, for the people who
//! run them: `GET /orgs/{org}/computers` (organization owners and admins, one row per agent of
//! their organization) and `GET /admin/computers` (instance administrators, one row per
//! workspace, aggregates only). Both read the one clock in `repo::home_retention`.

use super::dto::computer_word;
use crate::app::AppState;
use crate::domains::tenancy::dto::PersonalOf;
use crate::http::auth::{Caller, InstanceAdmin};
use crate::http::error::ErrorEnvelope;
use crate::http::json::{Json, Path, Query};
use crate::http::pagination::{MAX_LIMIT, Pagination};
use aurora_core::ApiError;
use aurora_db::repo::home_retention as repo;
use axum::extract::State;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_org_computers))
        .routes(routes!(admin_list_computers))
}

/// Position of the last row returned: the text sort key and the row's id.
#[derive(Serialize, Deserialize)]
struct KeyCursor {
    k: String,
    id: Uuid,
    /// The sort and filter the cursor belongs to: another one is refused.
    q: String,
}

fn decode_cursor(cursor: Option<&str>, q: &str) -> Result<Option<KeyCursor>, ApiError> {
    let Some(c) = cursor else { return Ok(None) };
    URL_SAFE_NO_PAD
        .decode(c)
        .ok()
        .and_then(|b| serde_json::from_slice::<KeyCursor>(&b).ok())
        .filter(|c| c.q == q)
        .map(Some)
        .ok_or_else(|| ApiError::invalid_field("Invalid cursor.", "/cursor", "malformed cursor"))
}

fn next_cursor<T>(
    rows: &mut Vec<T>,
    limit: u32,
    q: &str,
    key: impl Fn(&T) -> (String, Uuid),
) -> Option<String> {
    let limit = limit as usize;
    if rows.len() <= limit {
        return None;
    }
    rows.truncate(limit);
    let (k, id) = key(rows.last()?);
    Some(
        URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&KeyCursor {
                k,
                id,
                q: q.to_owned(),
            })
            .unwrap_or_default(),
        ),
    )
}

fn retention_days(s: &AppState) -> i32 {
    i32::try_from(s.ops().hosted.home_idle_retention_days).unwrap_or(i32::MAX)
}

// ── Organization ──────────────────────────────────────────────────────────────────────────

/// The order of the organization's computers list.
#[derive(Deserialize, ToSchema, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OrgComputersSort {
    /// Oldest use first (default); a computer that never ran is last.
    #[default]
    LastUsed,
    /// Soonest removal first; no removal date last.
    Removal,
    /// By agent name.
    Name,
    /// Largest measured size first; a computer without a measurement last.
    Size,
}

#[derive(Deserialize, IntoParams, Debug)]
#[into_params(parameter_in = Query)]
pub struct OrgComputersQuery {
    /// Page size, 1..=200 (default 50).
    pub limit: Option<u32>,
    /// Opaque cursor from a previous response's `next_cursor` (same `sort`).
    pub cursor: Option<String>,
    #[serde(default)]
    #[param(inline)]
    pub sort: OrgComputersSort,
    /// Only computers with (`true`) or without (`false`) saved files.
    pub has_files: Option<bool>,
}

#[derive(Serialize, ToSchema)]
pub struct OrgComputerAgent {
    pub id: Uuid,
    pub name: String,
    pub handle: String,
}

#[derive(Serialize, ToSchema)]
pub struct OrgComputerWorkspace {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    /// Set for a personal workspace: the person it belongs to.
    pub personal_of: Option<PersonalOf>,
}

/// One hosted agent's computer: its clock, nothing of its turns or conversations.
#[derive(Serialize, ToSchema)]
pub struct OrgComputer {
    pub agent: OrgComputerAgent,
    pub workspace: OrgComputerWorkspace,
    /// The computer word: `off` | `starting` | `on` | `stopping` | `failed`.
    pub state: String,
    /// The agent, its workspace or the organization is paused.
    pub paused: bool,
    pub has_files: bool,
    /// When the computer was last used; `null` when it never ran.
    pub last_used_at: Option<DateTime<Utc>>,
    /// When its files go if nothing changes; `null` while in use, without files or with
    /// retention off.
    pub removal_at: Option<DateTime<Utc>>,
    /// The week notice was sent.
    pub removal_notice_sent: bool,
    /// A removal is ordered and not finished.
    pub removal_pending: bool,
    /// When the files were last removed, until the next start.
    pub removed_at: Option<DateTime<Utc>>,
    /// (FIX-376, D-597) What the files take as the computer's supervisor measured it (display
    /// only); `null` before the first measurement and after a removal.
    pub used_bytes: Option<u64>,
    pub capacity_bytes: Option<u64>,
    /// `false`: `used_bytes` is a lower bound.
    pub used_complete: bool,
    pub used_measured_at: Option<DateTime<Utc>>,
}

/// A page of [`OrgComputer`] with the instance's retention (every person already sees it on their
/// agent's computer), for the list's header line.
#[derive(Serialize, ToSchema)]
pub struct OrgComputers {
    pub items: Vec<OrgComputer>,
    pub next_cursor: Option<String>,
    /// The instance's retention in days; `0` = idle files are never removed.
    pub retention_days: u32,
}

/// The hosted agents' computers of an organization, personal workspaces included (organization
/// owners and admins, as the organization's agents list).
#[utoipa::path(
    get,
    path = "/orgs/{org}/computers",
    operation_id = "listOrgComputers",
    tag = "agents",
    params(("org" = Uuid, Path, description = "Organization id"), OrgComputersQuery),
    responses(
        (status = 200, description = "Computers", body = OrgComputers),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn list_org_computers(
    caller: Caller,
    State(s): State<AppState>,
    Path(org): Path<Uuid>,
    Query(q): Query<OrgComputersQuery>,
) -> Result<Json<OrgComputers>, ApiError> {
    // The very gate of `GET /orgs/{org}/agents`, before anything of the query is read.
    caller.org(&s, org).await?.require_admin()?;
    let p = Pagination::new(q.limit, None)?;
    let cq = format!("{:?}/{:?}", q.sort, q.has_files);
    let cursor = decode_cursor(q.cursor.as_deref(), &cq)?;
    let sort = match q.sort {
        OrgComputersSort::LastUsed => repo::OrgComputerSort::LastUsed,
        OrgComputersSort::Removal => repo::OrgComputerSort::Removal,
        OrgComputersSort::Name => repo::OrgComputerSort::Name,
        OrgComputersSort::Size => repo::OrgComputerSort::Size,
    };
    let mut rows = repo::org_computers(
        &s.pool,
        org,
        retention_days(&s),
        sort,
        q.has_files,
        cursor.as_ref().map(|c| (c.k.as_str(), c.id)),
        p.fetch(),
    )
    .await?;
    let next = next_cursor(&mut rows, p.limit, &cq, |r| {
        (r.sort_key.clone(), r.agent_id)
    });
    let items = rows
        .into_iter()
        .map(|r| OrgComputer {
            state: computer_word(&r.state, r.start_phase.as_deref())
                .0
                .to_owned(),
            agent: OrgComputerAgent {
                id: r.agent_id,
                name: r.agent_name,
                handle: r.agent_handle,
            },
            workspace: OrgComputerWorkspace {
                id: r.workspace_id,
                slug: r.workspace_slug,
                name: r.workspace_name,
                personal_of: r
                    .personal_owner_id
                    .zip(r.personal_owner_name)
                    .map(|(id, name)| PersonalOf { id, name }),
            },
            paused: r.paused,
            has_files: r.has_files,
            last_used_at: r.last_used_at,
            removal_at: r.removal_at,
            removal_notice_sent: r.removal_notice_sent,
            removal_pending: r.removal_pending,
            removed_at: r.removed_at,
            used_bytes: r.used_bytes.map(super::home_retention::non_negative),
            capacity_bytes: r.capacity_bytes.map(super::home_retention::non_negative),
            used_complete: r.used_complete.unwrap_or(true),
            used_measured_at: r.used_measured_at,
        })
        .collect();
    Ok(Json(OrgComputers {
        items,
        next_cursor: next,
        retention_days: s.ops().hosted.home_idle_retention_days,
    }))
}

// ── Instance ──────────────────────────────────────────────────────────────────────────────

/// The order of the instance's per-workspace totals.
#[derive(Deserialize, ToSchema, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AdminComputersSort {
    /// The workspace whose oldest computer was used longest ago first (default).
    #[default]
    OldestUnused,
    /// The workspace with the soonest removal first.
    NextRemoval,
    /// The most computers with files first.
    Computers,
    /// The largest measured total first; a workspace without a measurement last.
    Size,
}

#[derive(Deserialize, IntoParams, Debug)]
#[into_params(parameter_in = Query)]
pub struct AdminComputersQuery {
    /// Page size, 1..=200 (default 50).
    pub limit: Option<u32>,
    /// Opaque cursor from a previous response's `next_cursor` (same `sort`).
    pub cursor: Option<String>,
    #[serde(default)]
    #[param(inline)]
    pub sort: AdminComputersSort,
}

#[derive(Serialize, ToSchema)]
pub struct AdminComputersOrg {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub struct AdminComputersWorkspace {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    /// A personal workspace: its person is never named here.
    pub personal: bool,
}

/// One workspace's computers in aggregate. No agent, no person.
#[derive(Serialize, ToSchema)]
pub struct AdminComputersRow {
    pub org: AdminComputersOrg,
    pub workspace: AdminComputersWorkspace,
    /// Computers with saved files.
    pub computers: i64,
    /// Computers in use now.
    pub running: i64,
    pub oldest_last_used_at: Option<DateTime<Utc>>,
    pub next_removal_at: Option<DateTime<Utc>>,
    /// Computers whose files go within 7 days.
    pub removals_this_week: i64,
    /// (FIX-376, D-597) The sum of the sizes of the computers that were measured (display only);
    /// `null` when none was.
    pub used_bytes: Option<u64>,
    /// How many of `computers` have a measured size.
    pub measured: i64,
}

#[derive(Serialize, ToSchema)]
pub struct AdminComputersTotals {
    pub computers: i64,
    pub running: i64,
    pub removals_this_week: i64,
    /// The sum of every measured computer's size; `null` when none was measured.
    pub used_bytes: Option<u64>,
    /// How many of `computers` have a measured size.
    pub measured: i64,
}

#[derive(Serialize, ToSchema)]
pub struct AdminComputers {
    pub items: Vec<AdminComputersRow>,
    pub next_cursor: Option<String>,
    /// Over the whole instance, not just this page.
    pub totals: AdminComputersTotals,
    /// The instance's retention in days; `0` = idle files are never removed.
    pub retention_days: u32,
}

/// Saved files per workspace (instance administrators; aggregates only: no agent names, no
/// person of a personal workspace).
#[utoipa::path(
    get,
    path = "/admin/computers",
    operation_id = "adminListComputers",
    tag = "admin",
    params(AdminComputersQuery),
    responses(
        (status = 200, description = "Per-workspace totals", body = AdminComputers),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
    ),
    security(("session" = []))
)]
async fn admin_list_computers(
    _c: InstanceAdmin,
    State(s): State<AppState>,
    Query(q): Query<AdminComputersQuery>,
) -> Result<Json<AdminComputers>, ApiError> {
    // `InstanceAdmin` above is the gate; the query is read after it.
    let p = Pagination::new(q.limit, None)?;
    debug_assert!(p.limit <= MAX_LIMIT);
    let cq = format!("{:?}", q.sort);
    let cursor = decode_cursor(q.cursor.as_deref(), &cq)?;
    let days = retention_days(&s);
    let sort = match q.sort {
        AdminComputersSort::OldestUnused => repo::WorkspaceComputersSort::OldestUnused,
        AdminComputersSort::NextRemoval => repo::WorkspaceComputersSort::NextRemoval,
        AdminComputersSort::Computers => repo::WorkspaceComputersSort::Computers,
        AdminComputersSort::Size => repo::WorkspaceComputersSort::Size,
    };
    let mut rows = repo::workspace_computers(
        &s.pool,
        days,
        sort,
        cursor.as_ref().map(|c| (c.k.as_str(), c.id)),
        p.fetch(),
    )
    .await?;
    let next = next_cursor(&mut rows, p.limit, &cq, |r| {
        (r.sort_key.clone(), r.workspace_id)
    });
    let totals = repo::computers_totals(&s.pool, days).await?;
    Ok(Json(AdminComputers {
        items: rows
            .into_iter()
            .map(|r| AdminComputersRow {
                org: AdminComputersOrg {
                    id: r.org_id,
                    slug: r.org_slug,
                    name: r.org_name,
                },
                workspace: AdminComputersWorkspace {
                    id: r.workspace_id,
                    slug: r.workspace_slug,
                    name: r.workspace_name,
                    personal: r.personal,
                },
                computers: r.computers,
                running: r.running,
                oldest_last_used_at: r.oldest_last_used_at,
                next_removal_at: r.next_removal_at,
                removals_this_week: r.removals_this_week,
                used_bytes: r.used_bytes.map(super::home_retention::non_negative),
                measured: r.measured,
            })
            .collect(),
        next_cursor: next,
        totals: AdminComputersTotals {
            computers: totals.computers,
            running: totals.running,
            removals_this_week: totals.removals_this_week,
            used_bytes: totals.used_bytes.map(super::home_retention::non_negative),
            measured: totals.measured,
        },
        retention_days: s.ops().hosted.home_idle_retention_days,
    }))
}
