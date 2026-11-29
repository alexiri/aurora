//! (P6-FRIC-1A, -1B, C-1197..C-1203, `05 §Tool problems`) The routes of the two tool-problem
//! dashboards. Thin: who sees what is `visibility`'s, and the organization's router has triage,
//! Undo and the export only (SEC-181). **No route here is an agent tool.**

use super::dto::*;
use super::visibility::{self, ListQuery, Viewer};
use super::{export, export_load, manage, triage};
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::http::auth::{Caller, InstanceAdmin};
use crate::http::error::ErrorEnvelope;
use crate::http::json::{Json, Path, Query};
use aurora_core::ApiError;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use http::{StatusCode, header};
use serde::Deserialize;
use serde_json::json;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_admin))
        .routes(routes!(get_admin, edit_admin, delete_admin))
        .routes(routes!(list_admin_reports))
        .routes(routes!(export_admin))
        .routes(routes!(triage_admin))
        .routes(routes!(undo_admin))
        .routes(routes!(merge_admin))
        .routes(routes!(split_admin))
        .routes(routes!(delete_many_admin))
        .routes(routes!(failed_operations))
        .routes(routes!(list_org))
        .routes(routes!(get_org))
        .routes(routes!(list_org_reports))
        .routes(routes!(export_org))
        .routes(routes!(triage_org))
        .routes(routes!(undo_org))
}

/// One issue as plain text, with how many reports it holds and leaves out. Audited, best effort.
async fn export_response(
    s: &AppState,
    c: &Caller,
    viewer: Viewer,
    id: Uuid,
) -> Result<Response, ApiError> {
    let input = export_load::load(s, viewer, id).await?;
    let out = export::build(&input);
    let number = visibility::find(&s.pool, viewer, id).await?.number;
    let (actor, scope) = match viewer {
        Viewer::Instance => (AuditActor::instance_admin(c), "instance"),
        Viewer::Organization(_) => (AuditActor::from_caller(c), "organization"),
    };
    let mut ev = AuditEvent::new(actor, "tool_problem.export", Outcome::Success)
        .target("tool_problem", id)
        .metadata(json!({
            "issue": format!("TP-{number}"), "included": out.included,
            "omitted": out.omitted, "scope": scope,
        }));
    if let Viewer::Organization(org) = viewer {
        ev = ev.org(org);
    }
    audit::record(s, ev);
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_owned()),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        [
            ("x-aurora-reports-included", out.included.to_string()),
            ("x-aurora-reports-omitted", out.omitted.to_string()),
        ],
        out.text,
    )
        .into_response())
}

/// Copy feedback: the issue as text a coding agent can fix the tool from (instance admins).
#[utoipa::path(get, path = "/admin/tool-problems/{id}/export",
    operation_id = "adminExportToolProblem", tag = "tool-problems",
    params(("id" = Uuid, Path, description = "Issue id")),
    responses((status = 200, description = "text/plain; X-Aurora-Reports-Included, X-Aurora-Reports-Omitted",
            body = String, content_type = "text/plain"),
        (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope),
        (status = 429, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn export_admin(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    export_response(&s, &c, Viewer::Instance, id).await
}

/// Copy feedback with the organization's own reports (owner/admin).
#[utoipa::path(get, path = "/orgs/{org}/tool-problems/{id}/export",
    operation_id = "exportOrgToolProblem", tag = "tool-problems",
    params(("org" = Uuid, Path, description = "Organization id"),
        ("id" = Uuid, Path, description = "Issue id")),
    responses((status = 200, description = "text/plain; X-Aurora-Reports-Included, X-Aurora-Reports-Omitted",
            body = String, content_type = "text/plain"),
        (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope),
        (status = 429, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn export_org(
    c: Caller,
    State(s): State<AppState>,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    let v = org_viewer(&c, &s, org).await?;
    export_response(&s, &c, v, id).await
}

/// Resolve, ignore, unresolve or mark reviewed, one issue or up to 100, on the instance's
/// dashboard.
#[utoipa::path(post, path = "/admin/tool-problems/triage", operation_id = "adminTriageToolProblems",
    tag = "tool-problems", request_body = ToolProblemTriageRequest,
    responses((status = 200, body = ToolProblemTriageResult), (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn triage_admin(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Json(b): Json<ToolProblemTriageRequest>,
) -> Result<Json<ToolProblemTriageResult>, ApiError> {
    Ok(Json(triage::run(&s, &c, Viewer::Instance, b).await?))
}

/// The same on the organization's own state, which no other dashboard sees (owner/admin).
#[utoipa::path(post, path = "/orgs/{org}/tool-problems/triage",
    operation_id = "triageOrgToolProblems", tag = "tool-problems",
    params(("org" = Uuid, Path, description = "Organization id")),
    request_body = ToolProblemTriageRequest,
    responses((status = 200, body = ToolProblemTriageResult), (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn triage_org(
    c: Caller,
    State(s): State<AppState>,
    Path(org): Path<Uuid>,
    Json(b): Json<ToolProblemTriageRequest>,
) -> Result<Json<ToolProblemTriageResult>, ApiError> {
    let v = org_viewer(&c, &s, org).await?;
    Ok(Json(triage::run(&s, &c, v, b).await?))
}

/// Undoes an instance dashboard action within 10 minutes, issue by issue, where nothing changed.
#[utoipa::path(post, path = "/admin/tool-problems/actions/{action_id}/undo",
    operation_id = "adminUndoToolProblemAction", tag = "tool-problems",
    params(("action_id" = Uuid, Path, description = "The triage's action id")),
    responses((status = 200, body = ToolProblemUndoResult), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope),
        (status = 409, description = "undo_expired", body = ErrorEnvelope)),
    security(("session" = [])))]
async fn undo_admin(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Path(action_id): Path<Uuid>,
) -> Result<Json<ToolProblemUndoResult>, ApiError> {
    Ok(Json(
        triage::undo(&s, &c, Viewer::Instance, action_id).await?,
    ))
}

/// Undoes an action of the organization's dashboard (owner/admin).
#[utoipa::path(post, path = "/orgs/{org}/tool-problems/actions/{action_id}/undo",
    operation_id = "undoOrgToolProblemAction", tag = "tool-problems",
    params(("org" = Uuid, Path, description = "Organization id"),
        ("action_id" = Uuid, Path, description = "The triage's action id")),
    responses((status = 200, body = ToolProblemUndoResult), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope),
        (status = 409, description = "undo_expired", body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn undo_org(
    c: Caller,
    State(s): State<AppState>,
    Path((org, action_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<ToolProblemUndoResult>, ApiError> {
    let v = org_viewer(&c, &s, org).await?;
    Ok(Json(triage::undo(&s, &c, v, action_id).await?))
}

/// Sets an issue's title and description (instance admins).
#[utoipa::path(patch, path = "/admin/tool-problems/{id}", operation_id = "adminEditToolProblem",
    tag = "tool-problems", params(("id" = Uuid, Path, description = "Issue id")),
    request_body = ToolProblemPatch,
    responses((status = 200, body = ToolProblemIssue), (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn edit_admin(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(b): Json<ToolProblemPatch>,
) -> Result<Json<ToolProblemIssue>, ApiError> {
    Ok(Json(manage::edit(&s, &c, id, b).await?))
}

/// Deletes an issue with everything it holds (instance admins). A later report opens it anew.
#[utoipa::path(delete, path = "/admin/tool-problems/{id}", operation_id = "adminDeleteToolProblem",
    tag = "tool-problems", params(("id" = Uuid, Path, description = "Issue id")),
    responses((status = 204), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn delete_admin(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    manage::delete(&s, &c, &[id]).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Merges issues into one (instance admins). No Undo.
#[utoipa::path(post, path = "/admin/tool-problems/merge", operation_id = "adminMergeToolProblems",
    tag = "tool-problems", request_body = ToolProblemMergeRequest,
    responses((status = 200, description = "The destination", body = ToolProblemIssue),
        (status = 400, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope),
        (status = 422, description = "merge_into_self", body = ErrorEnvelope)),
    security(("session" = [])))]
async fn merge_admin(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Json(b): Json<ToolProblemMergeRequest>,
) -> Result<Json<ToolProblemIssue>, ApiError> {
    Ok(Json(manage::merge(&s, &c, b).await?))
}

/// Moves selected reports into a new issue (instance admins). No Undo.
#[utoipa::path(post, path = "/admin/tool-problems/{id}/split",
    operation_id = "adminSplitToolProblem", tag = "tool-problems",
    params(("id" = Uuid, Path, description = "Issue id")),
    request_body = ToolProblemSplitRequest,
    responses((status = 201, description = "The new issue", body = ToolProblemIssue),
        (status = 400, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn split_admin(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(b): Json<ToolProblemSplitRequest>,
) -> Result<(StatusCode, Json<ToolProblemIssue>), ApiError> {
    Ok((
        StatusCode::CREATED,
        Json(manage::split(&s, &c, id, b).await?),
    ))
}

/// Deletes several issues, confirmed by their number (instance admins). No Undo.
#[utoipa::path(post, path = "/admin/tool-problems/delete",
    operation_id = "adminDeleteToolProblems", tag = "tool-problems",
    request_body = ToolProblemDeleteRequest,
    responses((status = 200, body = ToolProblemDeleteResult), (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn delete_many_admin(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Json(b): Json<ToolProblemDeleteRequest>,
) -> Result<Json<ToolProblemDeleteResult>, ApiError> {
    Ok(Json(ToolProblemDeleteResult {
        deleted: manage::delete_many(&s, &c, b).await?,
    }))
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

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ToolProblemFailedParams {
    /// The window in days, 1..=30 (default 7).
    pub days: Option<u32>,
}

/// The operations and platform tools whose calls failed most in the last days, reported or not:
/// counts only, each with the issue about it (instance admins).
#[utoipa::path(get, path = "/admin/tool-problems/failed-operations",
    operation_id = "adminListToolProblemFailedOperations", tag = "tool-problems",
    params(ToolProblemFailedParams),
    responses((status = 200, body = ToolProblemFailedOperations),
        (status = 400, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn failed_operations(
    _c: InstanceAdmin,
    State(s): State<AppState>,
    Query(q): Query<ToolProblemFailedParams>,
) -> Result<Json<ToolProblemFailedOperations>, ApiError> {
    Ok(Json(super::signals::most_failed(&s.pool, q.days).await?))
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
