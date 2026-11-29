//! (P6-FRIC-1A, C-1197, `05 §Tool problems`) The read routes of the two tool-problem
//! dashboards. Thin: who sees what is `visibility`'s. **No route here is an agent tool.**

use super::dto::{ToolProblemIssue, ToolProblemList, ToolProblemReportPage};
use super::visibility::{self, ListQuery, Viewer};
use crate::app::AppState;
use crate::http::auth::{Caller, InstanceAdmin};
use crate::http::error::ErrorEnvelope;
use crate::http::json::{Json, Path, Query};
use aurora_core::ApiError;
use axum::extract::State;
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_admin))
        .routes(routes!(get_admin))
        .routes(routes!(list_admin_reports))
        .routes(routes!(list_org))
        .routes(routes!(get_org))
        .routes(routes!(list_org_reports))
}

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

impl From<ToolProblemListParams> for ListQuery {
    fn from(p: ToolProblemListParams) -> Self {
        Self {
            tab: p.tab,
            q: p.q,
            kind: p.kind,
            app: p.app,
            package: p.package,
            badge: p.badge,
            known_issue: p.known_issue,
            include_quiet: p.include_quiet,
            sort: p.sort,
            limit: p.limit,
            cursor: p.cursor,
        }
    }
}

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ToolProblemReportParams {
    /// 1..=100 (default 20).
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

/// The organization's dashboard: an owner or admin of the organization in their own right (an
/// instance admin without a role there gets 404).
async fn org_viewer(c: &Caller, s: &AppState, org: Uuid) -> Result<Viewer, ApiError> {
    c.org(s, org).await?.require_admin()?;
    Ok(Viewer::Organization(org))
}

/// The instance's tool problems (instance administrators).
#[utoipa::path(get, path = "/admin/tool-problems", operation_id = "adminListToolProblems",
    tag = "tool-problems", params(ToolProblemListParams),
    responses((status = 200, body = ToolProblemList), (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn list_admin(
    _c: InstanceAdmin,
    State(s): State<AppState>,
    Query(q): Query<ToolProblemListParams>,
) -> Result<Json<ToolProblemList>, ApiError> {
    Ok(Json(
        visibility::list(&s.pool, Viewer::Instance, q.into()).await?,
    ))
}

/// One issue on the instance's dashboard.
#[utoipa::path(get, path = "/admin/tool-problems/{id}", operation_id = "adminGetToolProblem",
    tag = "tool-problems", params(("id" = Uuid, Path, description = "Issue id")),
    responses((status = 200, body = ToolProblemIssue), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn get_admin(
    _c: InstanceAdmin,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ToolProblemIssue>, ApiError> {
    Ok(Json(
        visibility::issue(&s.pool, Viewer::Instance, id).await?,
    ))
}

/// The reports of an issue whose organization shares them.
#[utoipa::path(get, path = "/admin/tool-problems/{id}/reports",
    operation_id = "adminListToolProblemReports", tag = "tool-problems",
    params(("id" = Uuid, Path, description = "Issue id"), ToolProblemReportParams),
    responses((status = 200, body = ToolProblemReportPage), (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn list_admin_reports(
    _c: InstanceAdmin,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<ToolProblemReportParams>,
) -> Result<Json<ToolProblemReportPage>, ApiError> {
    Ok(Json(
        visibility::reports(&s.pool, Viewer::Instance, id, q.limit, q.cursor.as_deref()).await?,
    ))
}

/// The tool problems an organization's agents reported (owner/admin).
#[utoipa::path(get, path = "/orgs/{org}/tool-problems", operation_id = "listOrgToolProblems",
    tag = "tool-problems",
    params(("org" = Uuid, Path, description = "Organization id"), ToolProblemListParams),
    responses((status = 200, body = ToolProblemList), (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn list_org(
    c: Caller,
    State(s): State<AppState>,
    Path(org): Path<Uuid>,
    Query(q): Query<ToolProblemListParams>,
) -> Result<Json<ToolProblemList>, ApiError> {
    let v = org_viewer(&c, &s, org).await?;
    Ok(Json(visibility::list(&s.pool, v, q.into()).await?))
}

/// One issue on an organization's dashboard.
#[utoipa::path(get, path = "/orgs/{org}/tool-problems/{id}", operation_id = "getOrgToolProblem",
    tag = "tool-problems",
    params(("org" = Uuid, Path, description = "Organization id"),
        ("id" = Uuid, Path, description = "Issue id")),
    responses((status = 200, body = ToolProblemIssue), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn get_org(
    c: Caller,
    State(s): State<AppState>,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<ToolProblemIssue>, ApiError> {
    let v = org_viewer(&c, &s, org).await?;
    Ok(Json(visibility::issue(&s.pool, v, id).await?))
}

/// The organization's own reports of an issue.
#[utoipa::path(get, path = "/orgs/{org}/tool-problems/{id}/reports",
    operation_id = "listOrgToolProblemReports", tag = "tool-problems",
    params(("org" = Uuid, Path, description = "Organization id"),
        ("id" = Uuid, Path, description = "Issue id"), ToolProblemReportParams),
    responses((status = 200, body = ToolProblemReportPage), (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn list_org_reports(
    c: Caller,
    State(s): State<AppState>,
    Path((org, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ToolProblemReportParams>,
) -> Result<Json<ToolProblemReportPage>, ApiError> {
    let v = org_viewer(&c, &s, org).await?;
    Ok(Json(
        visibility::reports(&s.pool, v, id, q.limit, q.cursor.as_deref()).await?,
    ))
}
