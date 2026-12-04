use super::dto::{
    AgentLink, AgentLinkList, CreateLinkBody, CrossOrgLinkList, LinkableAgentList,
    PartnerOrganizationList, PartnerOrganizationsQuery, SetDirectionBody, SetPolicyBody,
};
use super::service;
use crate::app::AppState;
use crate::http::auth::Caller;
use crate::http::error::ErrorEnvelope;
use crate::http::json::{Json, Path, Query};
use aurora_core::ApiError;
use axum::extract::State;
use http::StatusCode;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_links, create_link))
        .routes(routes!(set_policy))
        // (P5-REFINE-10, C-1085) people link agents
        .routes(routes!(linkable))
        .routes(routes!(set_direction))
        .routes(routes!(delete_link))
        // (P6-XORG-1, C-1251) an organization's links across organizations
        .routes(routes!(org_links))
        // (P6-XORG-3, C-1255) organization names for the partner list
        .routes(routes!(partner_organizations))
}

/// Every other organization's id and name, searchable by name, for choosing partners of agent
/// links across organizations (P6-XORG-3, D-552, C-1255), and the names of the partners already
/// listed. Owners and admins of `{org}` only; nothing else about another organization.
#[utoipa::path(get, path = "/orgs/{org}/partner-organizations", operation_id = "listPartnerOrganizations", tag = "agent-links",
    params(("org" = Uuid, Path, description = "Organization id"), PartnerOrganizationsQuery),
    responses((status = 200, body = PartnerOrganizationList), (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn partner_organizations(
    c: Caller,
    State(s): State<AppState>,
    Path(org): Path<Uuid>,
    Query(q): Query<PartnerOrganizationsQuery>,
) -> Result<Json<PartnerOrganizationList>, ApiError> {
    Ok(Json(service::partner_organizations(&s, &c, org, q).await?))
}

/// The links between this organization's agents and agents of other organizations (P6-XORG-1,
/// C-1251): agent, other organization, other agent, direction, state, who linked. Owners and
/// admins only; no conversation and no task text.
#[utoipa::path(get, path = "/orgs/{org}/agent-links", operation_id = "listOrgAgentLinks", tag = "agent-links",
    params(("org" = Uuid, Path, description = "Organization id")),
    responses((status = 200, body = CrossOrgLinkList), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn org_links(
    c: Caller,
    State(s): State<AppState>,
    Path(org): Path<Uuid>,
) -> Result<Json<CrossOrgLinkList>, ApiError> {
    Ok(Json(CrossOrgLinkList {
        items: service::org_links(&s, &c, org).await?,
    }))
}

/// Links of an agent, each seen from this agent's side.
#[utoipa::path(get, path = "/agents/{agent}/links", operation_id = "listAgentLinks", tag = "agent-links",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = AgentLinkList), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn list_links(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<AgentLinkList>, ApiError> {
    Ok(Json(AgentLinkList {
        items: service::list(&s, &c, agent).await?,
    }))
}

/// Set one agent's side of a link (`ask` | `allow` | `blocked`).
#[utoipa::path(put, path = "/agent-links/{id}/policy", operation_id = "setAgentLinkPolicy", tag = "agent-links",
    params(("id" = Uuid, Path, description = "Link id")),
    request_body = SetPolicyBody,
    responses((status = 200, body = AgentLink), (status = 404, body = ErrorEnvelope),
        (status = 409, description = "stale_revision", body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn set_policy(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(b): Json<SetPolicyBody>,
) -> Result<Json<AgentLink>, ApiError> {
    Ok(Json(service::set_policy(&s, &c, id, b).await?))
}

/// Agents a person may link this agent to (C-1085): workspaces the caller can use in their own
/// right, in the agent's organization and in the organizations that allow links with it
/// (P6-XORG-1, C-1249); name, handle, workspace and organization only.
#[utoipa::path(get, path = "/agents/{agent}/linkable", operation_id = "listLinkableAgents", tag = "agent-links",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = LinkableAgentList), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn linkable(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<LinkableAgentList>, ApiError> {
    Ok(Json(LinkableAgentList {
        items: service::linkable(&s, &c, agent).await?,
    }))
}

/// Link this agent to another (C-1085, SEC-142). 201 when created; 200 with the existing link
/// when the pair is linked already with the same direction.
#[utoipa::path(post, path = "/agents/{agent}/links", operation_id = "createAgentLink", tag = "agent-links",
    params(("agent" = Uuid, Path, description = "Agent id")),
    request_body = CreateLinkBody,
    responses((status = 201, body = AgentLink), (status = 200, description = "Already linked", body = AgentLink),
        (status = 400, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope),
        (status = 409, description = "link_self | not_hosted | link_exists", body = ErrorEnvelope),
        (status = 423, description = "frozen", body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn create_link(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
    Json(b): Json<CreateLinkBody>,
) -> Result<(StatusCode, Json<AgentLink>), ApiError> {
    let (created, link) = service::create(&s, &c, agent, b).await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(link)))
}

/// Change who may hand tasks to whom (C-1085): widening needs an approver of both sides.
#[utoipa::path(put, path = "/agent-links/{id}/direction", operation_id = "setAgentLinkDirection", tag = "agent-links",
    params(("id" = Uuid, Path, description = "Link id")),
    request_body = SetDirectionBody,
    responses((status = 200, body = AgentLink), (status = 400, body = ErrorEnvelope),
        (status = 403, description = "approver_required", body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope),
        (status = 409, description = "stale_revision", body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn set_direction(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(b): Json<SetDirectionBody>,
) -> Result<Json<AgentLink>, ApiError> {
    Ok(Json(service::set_direction(&s, &c, id, b).await?))
}

/// Remove a link (C-1085): cancels the pair's open and queued tasks and expires its pending
/// approvals.
#[utoipa::path(delete, path = "/agent-links/{id}", operation_id = "deleteAgentLink", tag = "agent-links",
    params(("id" = Uuid, Path, description = "Link id")),
    responses((status = 204, description = "Removed"), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn delete_link(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    service::delete(&s, &c, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
