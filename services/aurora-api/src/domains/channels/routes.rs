use super::dto::*;
use super::{bindings, doorbell, instance, integrations, links, presences, reach};
use crate::app::AppState;
use crate::http::auth::{Caller, InstanceAdmin, SessionCaller};
use crate::http::error::ErrorEnvelope;
use crate::http::json::{Json, Path, Query};
use crate::http::pagination::{Page, PageParams};
use aurora_core::ApiError;
use axum::body::Bytes;
use axum::extract::State;
use http::{HeaderName, StatusCode, header};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_integrations, create_integration))
        .routes(routes!(probe_integration))
        .routes(routes!(regenerate_doorbell_secret))
        .routes(routes!(
            get_integration,
            patch_integration,
            delete_integration
        ))
        .routes(routes!(admin_list_integrations, admin_create_integration))
        .routes(routes!(admin_probe_integration))
        .routes(routes!(admin_set_served_orgs))
        .routes(routes!(admin_promote_integration))
        .routes(routes!(set_integration_use))
        .routes(routes!(list_user_links, create_user_link))
        .routes(routes!(delete_user_link))
        .routes(routes!(super::agent_chats::list_workspace_agent_chats))
        .routes(routes!(super::agent_chats::list_org_integration_agents))
        .routes(routes!(list_presences, attach_presence))
        .routes(routes!(presence_options))
        .routes(routes!(detach_presence))
        .routes(routes!(reattach_presence))
        .routes(routes!(replace_presence_credentials))
        .routes(routes!(probe_presence))
        .routes(routes!(patch_presence))
        .routes(routes!(list_bindings, create_binding))
        .routes(routes!(my_integration_spaces))
        .routes(routes!(patch_binding, delete_binding))
        .routes(routes!(my_links))
        .routes(routes!(delete_my_link))
        .routes(routes!(preview_link))
        .routes(routes!(confirm_link))
        .routes(routes!(list_dm_defaults, set_dm_default))
        .routes(routes!(dm_default_options))
        .routes(routes!(list_reach))
        .routes(routes!(decide_reach))
        .merge(super::space_rule_routes::router())
}

// ----------------------------------------------------------------- integrations

/// List the organization's channel integrations (org owner/admin).
#[utoipa::path(get, path = "/orgs/{org}/channel-integrations", operation_id = "listChannelIntegrations",
    tag = "channels",
    params(("org" = Uuid, Path, description = "Organization id"), PageParams),
    responses((status = 200, body = Page<ChannelIntegration>), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn list_integrations(
    c: Caller,
    State(s): State<AppState>,
    Path(org): Path<Uuid>,
    Query(p): Query<PageParams>,
) -> Result<Json<Page<ChannelIntegration>>, ApiError> {
    let p = p.resolve()?;
    Ok(Json(integrations::list(&s, &c, org, p).await?))
}

/// Create an integration: credentials are sealed and validated synchronously by the connector
/// (C-33). `doorbell` is the platform webhook to set up (shown only here), or null.
/// 409 `tenant_already_bound`, 422 `credentials_invalid`, 503 `connector_unavailable`.
#[utoipa::path(post, path = "/orgs/{org}/channel-integrations", operation_id = "createChannelIntegration",
    tag = "channels",
    params(("org" = Uuid, Path, description = "Organization id")),
    request_body = CreateIntegrationRequest,
    responses((status = 201, body = CreatedChannelIntegration), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope), (status = 502, body = ErrorEnvelope),
        (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn create_integration(
    c: Caller,
    State(s): State<AppState>,
    Path(org): Path<Uuid>,
    Json(req): Json<CreateIntegrationRequest>,
) -> Result<
    (
        StatusCode,
        [(HeaderName, &'static str); 1],
        Json<CreatedChannelIntegration>,
    ),
    ApiError,
> {
    Ok((
        StatusCode::CREATED,
        NO_STORE,
        Json(integrations::create(&s, &c, org, req).await?),
    ))
}

/// A shown-once secret is never kept by a cache.
const NO_STORE: [(HeaderName, &str); 1] = [(header::CACHE_CONTROL, "no-store")];

/// Make a new doorbell secret (org owner/admin). The old one stops being served at once; the
/// answer is the only read of the new one. 422 `doorbell_unsupported`.
#[utoipa::path(post, path = "/channel-integrations/{id}/doorbell-secret",
    operation_id = "regenerateChannelIntegrationDoorbellSecret", tag = "channels",
    params(("id" = Uuid, Path, description = "Integration id")),
    responses((status = 200, body = Doorbell), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn regenerate_doorbell_secret(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<([(HeaderName, &'static str); 1], Json<Doorbell>), ApiError> {
    Ok((NO_STORE, Json(doorbell::regenerate(&s, &c, id).await?)))
}

/// Probe credentials before creating an integration (C-711): returns the choices a connector
/// offers for fields such as a team. Nothing is stored. 422 `credentials_invalid`,
/// `probe_unsupported`, 503 `connector_unavailable`.
#[utoipa::path(post, path = "/orgs/{org}/channel-integrations:probe", operation_id = "probeChannelIntegration",
    tag = "channels",
    params(("org" = Uuid, Path, description = "Organization id")),
    request_body = ProbeIntegrationRequest,
    responses((status = 200, body = ProbeIntegrationResponse), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 422, body = ErrorEnvelope),
        (status = 502, body = ErrorEnvelope), (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn probe_integration(
    c: Caller,
    State(s): State<AppState>,
    Path(org): Path<Uuid>,
    Json(req): Json<ProbeIntegrationRequest>,
) -> Result<Json<ProbeIntegrationResponse>, ApiError> {
    Ok(Json(integrations::probe(&s, &c, org, req).await?))
}

/// Every integration for the instance administration (C-1216), with each organization's use of
/// it. `scope=org` lists the organizations' own (the ones that can be promoted).
#[utoipa::path(get, path = "/admin/channel-integrations",
    operation_id = "adminListChannelIntegrations", tag = "admin",
    params(AdminIntegrationFilter, PageParams),
    responses((status = 200, body = Page<AdminChannelIntegration>),
        (status = 403, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn admin_list_integrations(
    _c: InstanceAdmin,
    State(s): State<AppState>,
    Query(filter): Query<AdminIntegrationFilter>,
    Query(p): Query<PageParams>,
) -> Result<Json<Page<AdminChannelIntegration>>, ApiError> {
    let p = p.resolve()?;
    Ok(Json(instance::list(&s, filter, p).await?))
}

/// Connect a tenant once for every organization or selected ones (C-1216). Validated and its
/// `doorbell` shown as the organization create's. 409 `tenant_already_bound` (here with the
/// organization that holds it), 422 `credentials_invalid` | `invalid_request`, 503
/// `connector_unavailable` | `secret_store_unavailable`.
#[utoipa::path(post, path = "/admin/channel-integrations",
    operation_id = "adminCreateChannelIntegration", tag = "admin",
    request_body = CreateInstanceIntegrationRequest,
    responses((status = 201, body = CreatedChannelIntegration), (status = 403, body = ErrorEnvelope),
        (status = 409, body = ErrorEnvelope), (status = 422, body = ErrorEnvelope),
        (status = 502, body = ErrorEnvelope), (status = 503, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn admin_create_integration(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Json(req): Json<CreateInstanceIntegrationRequest>,
) -> Result<
    (
        StatusCode,
        [(HeaderName, &'static str); 1],
        Json<CreatedChannelIntegration>,
    ),
    ApiError,
> {
    Ok((
        StatusCode::CREATED,
        NO_STORE,
        Json(instance::create(&s, &c, req).await?),
    ))
}

/// The organization probe (C-711) for the instance administrator.
#[utoipa::path(post, path = "/admin/channel-integrations:probe",
    operation_id = "adminProbeChannelIntegration", tag = "admin",
    request_body = ProbeIntegrationRequest,
    responses((status = 200, body = ProbeIntegrationResponse), (status = 403, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope), (status = 502, body = ErrorEnvelope),
        (status = 503, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn admin_probe_integration(
    _c: InstanceAdmin,
    State(s): State<AppState>,
    Json(req): Json<ProbeIntegrationRequest>,
) -> Result<Json<ProbeIntegrationResponse>, ApiError> {
    Ok(Json(instance::probe(&s, req).await?))
}

/// Choose which organizations an instance integration is offered to (C-1217). Nothing is
/// deleted. 409 `not_instance_integration`.
#[utoipa::path(put, path = "/admin/channel-integrations/{id}/served-orgs",
    operation_id = "adminSetChannelIntegrationServedOrgs", tag = "admin",
    params(("id" = Uuid, Path, description = "Integration id")),
    request_body = ServedOrgsRequest,
    responses((status = 200, body = ChannelIntegration), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn admin_set_served_orgs(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<ServedOrgsRequest>,
) -> Result<Json<ChannelIntegration>, ApiError> {
    Ok(Json(instance::set_served_orgs(&s, &c, id, req).await?))
}

/// Turn an organization's integration into an instance one, keeping everything (C-1219). 409
/// `not_org_integration`, 503 `secret_store_unavailable` (nothing changed).
#[utoipa::path(post, path = "/admin/channel-integrations/{id}/promote",
    operation_id = "adminPromoteChannelIntegration", tag = "admin",
    params(("id" = Uuid, Path, description = "Integration id")),
    request_body = ServedOrgsRequest,
    responses((status = 200, body = ChannelIntegration), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope), (status = 503, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn admin_promote_integration(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<ServedOrgsRequest>,
) -> Result<Json<ChannelIntegration>, ApiError> {
    Ok(Json(instance::promote(&s, &c, id, req).await?))
}

/// The organization's **Use in <Org>** switch of an instance integration offered to it (org
/// owner/admin; C-1217). Tighten-only; nothing is deleted.
#[utoipa::path(put, path = "/orgs/{org}/channel-integrations/{id}/use",
    operation_id = "setChannelIntegrationUse", tag = "channels",
    params(("org" = Uuid, Path, description = "Organization id"),
        ("id" = Uuid, Path, description = "Integration id")),
    request_body = IntegrationUse,
    responses((status = 200, body = IntegrationUse), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn set_integration_use(
    c: Caller,
    State(s): State<AppState>,
    Path((org, id)): Path<(Uuid, Uuid)>,
    Json(req): Json<IntegrationUse>,
) -> Result<Json<IntegrationUse>, ApiError> {
    Ok(Json(instance::set_use(&s, &c, org, id, req.in_use).await?))
}

/// Get one integration: an organization's by its owners and admins; an instance integration by
/// instance administrators, and by an offered organization's owners and admins (their view,
/// C-1220). Credentials are never returned.
#[utoipa::path(get, path = "/channel-integrations/{id}", operation_id = "getChannelIntegration",
    tag = "channels",
    params(("id" = Uuid, Path, description = "Integration id")),
    responses((status = 200, body = ChannelIntegration), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn get_integration(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ChannelIntegration>, ApiError> {
    Ok(Json(integrations::get(&s, &c, id).await?))
}

/// Replace config/credentials (re-validated) or set `status` to `active` | `disabled`. An
/// instance integration is changed by instance administrators only (403 `instance_integration`).
#[utoipa::path(patch, path = "/channel-integrations/{id}", operation_id = "patchChannelIntegration",
    tag = "channels",
    params(("id" = Uuid, Path, description = "Integration id")),
    request_body = PatchIntegrationRequest,
    responses((status = 200, body = ChannelIntegration), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 422, body = ErrorEnvelope),
        (status = 502, body = ErrorEnvelope), (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn patch_integration(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<PatchIntegrationRequest>,
) -> Result<Json<ChannelIntegration>, ApiError> {
    Ok(Json(integrations::patch(&s, &c, id, req).await?))
}

/// Delete an integration; dedicated presences are deprovisioned through connector operations.
#[utoipa::path(delete, path = "/channel-integrations/{id}", operation_id = "deleteChannelIntegration",
    tag = "channels",
    params(("id" = Uuid, Path, description = "Integration id")),
    responses((status = 204), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn delete_integration(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    integrations::delete(&s, &c, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------- user links

/// List the user links of an integration (org owner/admin). On an instance integration an
/// organization's owners and admins see only their own members' links.
#[utoipa::path(get, path = "/channel-integrations/{id}/user-links", operation_id = "listIntegrationUserLinks",
    tag = "channels",
    params(("id" = Uuid, Path, description = "Integration id"), PageParams),
    responses((status = 200, body = Page<UserLink>), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn list_user_links(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Query(p): Query<PageParams>,
) -> Result<Json<Page<UserLink>>, ApiError> {
    let p = p.resolve()?;
    Ok(Json(links::list_for_integration(&s, &c, id, p).await?))
}

/// Link a platform user to an Aurora user (org owner/admin; on an instance integration an
/// instance administrator, else 403 `instance_integration`). 409 `already_linked`.
#[utoipa::path(post, path = "/channel-integrations/{id}/user-links", operation_id = "createIntegrationUserLink",
    tag = "channels",
    params(("id" = Uuid, Path, description = "Integration id")),
    request_body = CreateUserLinkRequest,
    responses((status = 201, body = UserLink), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn create_user_link(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<CreateUserLinkRequest>,
) -> Result<(StatusCode, Json<UserLink>), ApiError> {
    Ok((
        StatusCode::CREATED,
        Json(links::admin_create(&s, &c, id, req).await?),
    ))
}

/// Remove a user link (org owner/admin).
#[utoipa::path(delete, path = "/user-links/{id}", operation_id = "deleteUserLink", tag = "channels",
    params(("id" = Uuid, Path, description = "Link id")),
    responses((status = 204), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn delete_user_link(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    links::admin_delete(&s, &c, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// -------------------------------------------------------------------- presences

/// Presences of an agent (`can_use`). A caller who only administers the workspace reads the
/// summary: `connection`, `setup` and `status_reason` are null and `poll` is `normal`.
#[utoipa::path(get, path = "/agents/{agent}/presences", operation_id = "listAgentPresences", tag = "channels",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = PresenceList), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn list_presences(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<PresenceList>, ApiError> {
    Ok(Json(PresenceList {
        items: presences::list(&s, &c, agent).await?,
    }))
}

/// Integrations the agent can attach a presence to, metadata only (C-39, `can_use`).
#[utoipa::path(get, path = "/agents/{agent}/presence-options", operation_id = "listAgentPresenceOptions", tag = "channels",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = PresenceOptionList), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn presence_options(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<PresenceOptionList>, ApiError> {
    Ok(Json(PresenceOptionList {
        items: presences::options(&s, &c, agent).await?,
    }))
}

/// Attach an agent to an integration as `shared` (immediately active) or `dedicated`
/// (`pending_setup` + provisioning, or validated manual fields) (C-34).
#[utoipa::path(post, path = "/agents/{agent}/presences", operation_id = "attachAgentPresence", tag = "channels",
    params(("agent" = Uuid, Path, description = "Agent id")),
    request_body = AttachPresenceRequest,
    responses((status = 201, body = Presence), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope),
        (status = 409, body = ErrorEnvelope), (status = 422, body = ErrorEnvelope),
        (status = 502, body = ErrorEnvelope), (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn attach_presence(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
    Json(req): Json<AttachPresenceRequest>,
) -> Result<(StatusCode, Json<Presence>), ApiError> {
    Ok((
        StatusCode::CREATED,
        Json(presences::attach(&s, &c, agent, req).await?),
    ))
}

/// Detach a presence (dedicated bots are deprovisioned best-effort).
#[utoipa::path(delete, path = "/presences/{id}", operation_id = "detachPresence", tag = "channels",
    params(("id" = Uuid, Path, description = "Presence id")),
    responses((status = 204), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn detach_presence(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    presences::detach(&s, &c, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Re-run provisioning/validation. The body is optional (`fields` for manual setup).
#[utoipa::path(post, path = "/presences/{id}/reattach", operation_id = "reattachPresence", tag = "channels",
    params(("id" = Uuid, Path, description = "Presence id")),
    request_body(content = ReattachRequest, description = "Optional"),
    responses((status = 200, body = Presence), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope), (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn reattach_presence(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    body: Bytes,
) -> Result<Json<Presence>, ApiError> {
    let req: ReattachRequest = if body.iter().all(u8::is_ascii_whitespace) {
        ReattachRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| {
            ApiError::invalid_field("Invalid request body.", "", "expected {\"fields\"?: {…}}")
        })?
    };
    Ok(Json(presences::reattach(&s, &c, id, req.fields).await?))
}

/// A new token of the account a pasted presence already uses (C-1233; `can_own`). The token is
/// never returned; a refusal leaves the presence as it was.
#[utoipa::path(put, path = "/presences/{id}/credentials", operation_id = "replacePresenceCredentials",
    tag = "channels",
    params(("id" = Uuid, Path, description = "Presence id")),
    request_body = ReplacePresenceCredentialsRequest,
    responses((status = 200, body = Presence), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope), (status = 502, body = ErrorEnvelope),
        (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn replace_presence_credentials(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<ReplacePresenceCredentialsRequest>,
) -> Result<Json<Presence>, ApiError> {
    Ok(Json(
        presences::replace_credentials(&s, &c, id, req.fields).await?,
    ))
}

/// The account a token reads, before the agent's own account is attached (C-1185; `can_own`).
/// Stores nothing and never echoes the token.
#[utoipa::path(post, path = "/agents/{agent}/presences:probe", operation_id = "probeAgentPresence", tag = "channels",
    params(("agent" = Uuid, Path, description = "Agent id")),
    request_body = ProbePresenceRequest,
    responses((status = 200, body = PresenceProbe), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 422, body = ErrorEnvelope),
        (status = 502, body = ErrorEnvelope), (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn probe_presence(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
    Json(req): Json<ProbePresenceRequest>,
) -> Result<Json<PresenceProbe>, ApiError> {
    Ok(Json(presences::probe(&s, &c, agent, req).await?))
}

/// Change a connection-backed presence's settings (the attach rule).
#[utoipa::path(patch, path = "/presences/{id}", operation_id = "patchPresence", tag = "channels",
    params(("id" = Uuid, Path, description = "Presence id")),
    request_body = PatchPresenceRequest,
    responses((status = 200, body = Presence), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 422, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn patch_presence(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<PatchPresenceRequest>,
) -> Result<Json<Presence>, ApiError> {
    Ok(Json(presences::patch(&s, &c, id, req).await?))
}

// --------------------------------------------------------------------- bindings

/// Space bindings of an agent (`can_own`).
#[utoipa::path(get, path = "/agents/{agent}/space-bindings", operation_id = "listAgentSpaceBindings", tag = "channels",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = SpaceBindingList), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn list_bindings(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<SpaceBindingList>, ApiError> {
    Ok(Json(SpaceBindingList {
        items: bindings::list(&s, &c, agent).await?,
    }))
}

/// Bind an agent to a space from the dashboard (C-713, `can_own`): only a space the caller's
/// linked chat account is a member of and the shared bot is already in.
#[utoipa::path(post, path = "/agents/{agent}/space-bindings", operation_id = "createAgentSpaceBinding", tag = "channels",
    params(("agent" = Uuid, Path, description = "Agent id")),
    request_body = CreateBindingRequest,
    responses((status = 201, body = SpaceBinding), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope), (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn create_binding(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
    Json(req): Json<CreateBindingRequest>,
) -> Result<(StatusCode, Json<SpaceBinding>), ApiError> {
    Ok((
        StatusCode::CREATED,
        Json(bindings::create(&s, &c, agent, req).await?),
    ))
}

/// The bot's spaces: with `mine=true` those the caller is in (C-714); with `for=rules` those the
/// caller may put on an allow or deny list (C-1225).
#[utoipa::path(get, path = "/integrations/{id}/spaces", operation_id = "listMyIntegrationSpaces", tag = "channels",
    params(("id" = Uuid, Path, description = "Integration id"), MySpacesQuery),
    responses((status = 200, body = MySpacesList), (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope),
        (status = 409, body = ErrorEnvelope), (status = 422, body = ErrorEnvelope),
        (status = 502, body = ErrorEnvelope), (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn my_integration_spaces(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<MySpacesQuery>,
) -> Result<Json<MySpacesList>, ApiError> {
    Ok(Json(bindings::spaces(&s, &c, id, q).await?))
}

/// Edit a binding (`can_own`).
#[utoipa::path(patch, path = "/space-bindings/{id}", operation_id = "patchSpaceBinding", tag = "channels",
    params(("id" = Uuid, Path, description = "Binding id")),
    request_body = PatchBindingRequest,
    responses((status = 200, body = SpaceBinding), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn patch_binding(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<PatchBindingRequest>,
) -> Result<Json<SpaceBinding>, ApiError> {
    Ok(Json(bindings::patch(&s, &c, id, req).await?))
}

/// Remove a binding (`can_own`).
#[utoipa::path(delete, path = "/space-bindings/{id}", operation_id = "deleteSpaceBinding", tag = "channels",
    params(("id" = Uuid, Path, description = "Binding id")),
    responses((status = 204), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn delete_binding(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    bindings::delete(&s, &c, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ----------------------------------------------------------------------- me

/// The caller's own channel links.
#[utoipa::path(get, path = "/me/channel-links", operation_id = "listMyChannelLinks", tag = "channels",
    responses((status = 200, body = UserLinkList)),
    security(("session" = [])))]
async fn my_links(
    c: SessionCaller,
    State(s): State<AppState>,
) -> Result<Json<UserLinkList>, ApiError> {
    Ok(Json(UserLinkList {
        items: links::mine(&s, &c).await?,
    }))
}

/// Remove one of the caller's own channel links.
#[utoipa::path(delete, path = "/me/channel-links/{id}", operation_id = "deleteMyChannelLink", tag = "channels",
    params(("id" = Uuid, Path, description = "Link id")),
    responses((status = 204), (status = 404, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn delete_my_link(
    c: SessionCaller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    links::delete_mine(&s, &c, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The chat account a sign-in link token would bind (FIX-112). Session only.
#[utoipa::path(get, path = "/channel-links/preview", operation_id = "previewChannelLink", tag = "channels",
    params(LinkPreviewParams),
    responses((status = 200, body = LinkPreview), (status = 403, body = ErrorEnvelope),
        (status = 410, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn preview_link(
    c: SessionCaller,
    State(s): State<AppState>,
    Query(p): Query<LinkPreviewParams>,
) -> Result<Json<LinkPreview>, ApiError> {
    Ok(Json(links::preview(&s, &c, &p.token).await?))
}

/// Confirm a sign-in link token for the signed-in user (C-36). Session only.
#[utoipa::path(post, path = "/channel-links/confirm", operation_id = "confirmChannelLink", tag = "channels",
    request_body = ConfirmLinkRequest,
    responses((status = 200, body = UserLink), (status = 404, body = ErrorEnvelope),
        (status = 409, body = ErrorEnvelope), (status = 410, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn confirm_link(
    c: SessionCaller,
    State(s): State<AppState>,
    Json(req): Json<ConfirmLinkRequest>,
) -> Result<Json<UserLink>, ApiError> {
    Ok(Json(links::confirm(&s, &c, req).await?))
}

/// DM defaults for every platform user linked to the caller.
#[utoipa::path(get, path = "/me/dm-defaults", operation_id = "listDmDefaults", tag = "channels",
    responses((status = 200, body = DmDefaultList)),
    security(("session" = [])))]
async fn list_dm_defaults(
    c: SessionCaller,
    State(s): State<AppState>,
) -> Result<Json<DmDefaultList>, ApiError> {
    Ok(Json(DmDefaultList {
        items: links::dm_defaults_list(&s, &c).await?,
    }))
}

/// Agents the caller may choose to answer their DMs with an integration's shared bot (C-1147).
#[utoipa::path(get, path = "/me/dm-default-options", operation_id = "listDmDefaultOptions", tag = "channels",
    params(DmDefaultOptionsParams),
    responses((status = 200, body = DmDefaultOptions), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn dm_default_options(
    c: SessionCaller,
    State(s): State<AppState>,
    Query(p): Query<DmDefaultOptionsParams>,
) -> Result<Json<DmDefaultOptions>, ApiError> {
    Ok(Json(
        links::dm_default_options(&s, &c, p.integration_id).await?,
    ))
}

/// Set the agent that answers the caller's DMs with an integration's shared bot (C-37). An agent
/// the caller can use that is not on the shared bot yet is attached there (C-1147).
#[utoipa::path(put, path = "/me/dm-defaults", operation_id = "setDmDefault", tag = "channels",
    request_body = SetDmDefaultRequest,
    responses((status = 200, body = DmDefault), (status = 404, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn set_dm_default(
    c: SessionCaller,
    State(s): State<AppState>,
    Json(req): Json<SetDmDefaultRequest>,
) -> Result<Json<DmDefault>, ApiError> {
    Ok(Json(links::dm_default_set(&s, &c, req).await?))
}

// ------------------------------------------------------------------------ reach

/// Reach grants of an agent (`can_use`).
#[utoipa::path(get, path = "/agents/{agent}/reach", operation_id = "listAgentReach", tag = "channels",
    params(("agent" = Uuid, Path, description = "Agent id"), PageParams),
    responses((status = 200, body = Page<ReachGrant>), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn list_reach(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
    Query(p): Query<PageParams>,
) -> Result<Json<Page<ReachGrant>>, ApiError> {
    let p = p.resolve()?;
    Ok(Json(reach::list(&s, &c, agent, p).await?))
}

/// Approve or block a reach grant (`can_own`); 409 `stale_revision`.
#[utoipa::path(post, path = "/reach-grants/{id}/decision", operation_id = "decideReachGrant", tag = "channels",
    params(("id" = Uuid, Path, description = "Grant id")),
    request_body = ReachDecisionRequest,
    responses((status = 200, body = ReachGrant), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn decide_reach(
    c: Caller,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<ReachDecisionRequest>,
) -> Result<Json<ReachGrant>, ApiError> {
    Ok(Json(reach::decide(&s, &c, id, req).await?))
}
