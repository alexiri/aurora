use super::byo::PutByoRequest;
use super::dto::*;
use super::service;
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::domains::channels::space_rules::{self, Levels};
use crate::domains::emergency_access::service::{ReadKind, ReadOf, record_read};
use crate::http::auth::{AgentCaller, Caller, SessionCaller, require_own};
use crate::http::error::ErrorEnvelope;
use crate::http::json::{Json, Path, Query};
use crate::http::pagination::{Page, PageParams};
use aurora_core::ApiError;
use aurora_db::repo::agents;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(super::avatar::router())
        .routes(routes!(list_agents, create_agent))
        .routes(routes!(get_agent, patch_agent, delete_agent))
        .routes(routes!(regenerate_token))
        .routes(routes!(put_agent_byo))
        .routes(routes!(list_workspace_agent_tokens))
        .routes(routes!(list_org_agent_tokens))
        .routes(routes!(agent_container_config))
        .routes(routes!(self_container_config))
        .routes(routes!(create_context_credential))
        .routes(routes!(gateway_ca))
        .routes(routes!(list_org_agents))
}

/// (P5-REFINE-6, C-1090) An organization's agent, with its workspace.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct OrgAgent {
    pub id: Uuid,
    pub name: String,
    pub handle: String,
    pub workspace: OrgAgentWorkspace,
    /// `hosted` | `byo`.
    pub kind: String,
    /// (D-425) The state the agent's header shows, most urgent first: `paused` (it, its workspace
    /// or the organization is paused) · `needs_key` (a hosted agent cannot answer: no usable AI
    /// key or model, C-1062) · `failed` (its computer failed to start) · `working` (a turn or a
    /// busy process runs) · `starting` · `asleep` (its computer is off) · `ready`. A BYO agent is
    /// `paused`, `working` or `ready`.
    pub state: OrgAgentState,
    /// Its newest turn's creation time; `null` when it never ran.
    pub last_active_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// (C-1090, D-425) The words "Paused", "Needs a key", "Can't start", "Working", "Starting its
/// computer…", "Asleep", "Ready" are the dashboard's.
#[derive(serde::Serialize, utoipa::ToSchema, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OrgAgentState {
    Paused,
    NeedsKey,
    Failed,
    Working,
    Starting,
    Asleep,
    Ready,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct OrgAgentWorkspace {
    pub id: Uuid,
    pub slug: String,
    /// A personal workspace is named after its person (C-923).
    pub name: String,
    /// The person whose personal workspace it is; `null` for a team workspace.
    pub personal_of: Option<crate::domains::tenancy::dto::PersonalOf>,
}

/// The facts [`org_agent_state`] reads.
pub struct StateFacts<'a> {
    pub hosted: bool,
    pub paused: bool,
    pub cannot_answer: bool,
    pub active_turn: bool,
    pub busy_process: bool,
    /// The sandbox row's `state`, `start_phase` and `failure_code` (a hosted agent).
    pub sandbox: Option<(&'a str, Option<&'a str>, Option<&'a str>)>,
}

/// (D-425) The agent header's precedence (P5-REFINE-11 `agentStateOf`) over the computer's words
/// (C-1059 `computer_word`).
#[must_use]
pub fn org_agent_state(f: &StateFacts<'_>) -> OrgAgentState {
    if f.paused {
        return OrgAgentState::Paused;
    }
    if f.hosted && f.cannot_answer {
        return OrgAgentState::NeedsKey;
    }
    let word = f
        .sandbox
        .filter(|_| f.hosted)
        .map(|(state, phase, _)| crate::domains::hosted::dto::computer_word(state, phase).0);
    if word == Some("failed") {
        return OrgAgentState::Failed;
    }
    if f.active_turn || (f.hosted && f.busy_process) {
        return OrgAgentState::Working;
    }
    // `asleep` of C-1059: off with no failure; `stopping` reads asleep too (as the header).
    let asleep = f.sandbox.is_some_and(|(state, _, code)| {
        matches!(state, "stopped" | "unprovisioned") && code.is_none()
    });
    match word {
        Some("starting") => OrgAgentState::Starting,
        Some("stopping") => OrgAgentState::Asleep,
        Some(_) if asleep => OrgAgentState::Asleep,
        // A hosted agent that never had a computer sleeps until its first message.
        None if f.hosted => OrgAgentState::Asleep,
        _ => OrgAgentState::Ready,
    }
}

/// Every agent of an organization, personal workspaces included (organization owners and admins;
/// C-1090).
#[utoipa::path(
    get,
    path = "/orgs/{org}/agents",
    operation_id = "listOrgAgents",
    tag = "agents",
    params(("org" = Uuid, Path, description = "Organization id"), PageParams),
    responses(
        (status = 200, description = "Agents", body = Page<OrgAgent>),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn list_org_agents(
    caller: Caller,
    State(state): State<AppState>,
    Path(org): Path<Uuid>,
    Query(params): Query<PageParams>,
) -> Result<Json<Page<OrgAgent>>, ApiError> {
    let p = params.resolve()?;
    caller.org(&state, org).await?.require_admin()?;
    let rows = agents::list_for_org(&state.pool, org, p.after_key(), p.fetch()).await?;
    let page = Page::from_rows(rows, p.limit, |r| (r.created_at, r.id));
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(aurora_db::DbError::from)?;
    let mut items = Vec::with_capacity(page.items.len());
    for r in page.items {
        let hosted = r.kind == "hosted";
        // (D-425) "Needs a key" from the dispatcher's own readiness (C-1062); a paused agent is
        // shown paused whatever its keys.
        let cannot_answer = hosted
            && !r.paused
            && crate::domains::hosted::answer::reason_of(
                &state,
                &mut conn,
                r.id,
                org,
                r.workspace_id,
                r.harness.as_deref(),
            )
            .await?
            .is_some();
        let st = org_agent_state(&StateFacts {
            hosted,
            paused: r.paused,
            cannot_answer,
            active_turn: r.active_turn,
            busy_process: r.busy_process,
            sandbox: r
                .sandbox_state
                .as_deref()
                .map(|s| (s, r.start_phase.as_deref(), r.failure_code.as_deref())),
        });
        items.push(OrgAgent {
            id: r.id,
            name: r.name,
            handle: r.handle,
            workspace: OrgAgentWorkspace {
                id: r.workspace_id,
                slug: r.workspace_slug,
                name: r.workspace_name,
                personal_of: r
                    .personal_owner_id
                    .zip(r.personal_owner_name)
                    .map(|(id, name)| crate::domains::tenancy::dto::PersonalOf { id, name }),
            },
            kind: r.kind,
            state: st,
            last_active_at: r.last_active_at,
        });
    }
    Ok(Json(Page {
        items,
        next_cursor: page.next_cursor,
    }))
}

#[cfg(test)]
mod org_agent_state_tests {
    use super::*;

    fn f<'a>(sandbox: Option<(&'a str, Option<&'a str>, Option<&'a str>)>) -> StateFacts<'a> {
        StateFacts {
            hosted: true,
            paused: false,
            cannot_answer: false,
            active_turn: false,
            busy_process: false,
            sandbox,
        }
    }

    #[test]
    fn the_headers_precedence_over_the_computers_words() {
        use OrgAgentState as S;
        let on = Some(("running", Some("ready"), None));
        assert_eq!(org_agent_state(&f(on)), S::Ready);
        assert_eq!(
            org_agent_state(&StateFacts {
                paused: true,
                cannot_answer: true,
                ..f(on)
            }),
            S::Paused
        );
        assert_eq!(
            org_agent_state(&StateFacts {
                cannot_answer: true,
                active_turn: true,
                ..f(on)
            }),
            S::NeedsKey
        );
        assert_eq!(
            org_agent_state(&StateFacts {
                active_turn: true,
                ..f(on)
            }),
            S::Working
        );
        assert_eq!(
            org_agent_state(&StateFacts {
                busy_process: true,
                ..f(on)
            }),
            S::Working
        );
        assert_eq!(
            org_agent_state(&f(Some(("failed", None, Some("sandbox_start_failed"))))),
            S::Failed
        );
        assert_eq!(
            org_agent_state(&f(Some(("starting", None, None)))),
            S::Starting
        );
        assert_eq!(
            org_agent_state(&f(Some(("running", Some("booting"), None)))),
            S::Starting
        );
        assert_eq!(
            org_agent_state(&f(Some(("stopped", None, None)))),
            S::Asleep
        );
        assert_eq!(
            org_agent_state(&f(Some(("unprovisioned", None, None)))),
            S::Asleep
        );
        assert_eq!(org_agent_state(&f(None)), S::Asleep);
        // A BYO agent has no computer: ready unless paused or working.
        let byo = StateFacts {
            hosted: false,
            cannot_answer: true,
            ..f(None)
        };
        assert_eq!(org_agent_state(&byo), S::Ready);
        assert_eq!(
            org_agent_state(&StateFacts {
                active_turn: true,
                ..byo
            }),
            S::Working
        );
    }
}

/// List the agents of a workspace (`can_use`).
#[utoipa::path(
    get,
    path = "/workspaces/{ws}/agents",
    operation_id = "listAgents",
    tag = "agents",
    params(("ws" = Uuid, Path, description = "Workspace id"), PageParams),
    responses(
        (status = 200, description = "Agents", body = Page<Agent>),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 503, description = "audit_unavailable", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn list_agents(
    caller: Caller,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
    Query(params): Query<PageParams>,
) -> Result<Json<Page<Agent>>, ApiError> {
    let p = params.resolve()?;
    // (FIX-236, C-1165) A read route: own access, or an active emergency grant.
    let read = match caller.workspace_read(&state, ws).await {
        Ok(r) => Some(r),
        // (FIX-246, D-477) An administrator without own access gets the rows without anything
        // a person wrote or governs (no brief, no BYO view): the manage page pauses agents.
        Err(e) => {
            if caller.administer(&state, ws).await.is_err() {
                return Err(e);
            }
            None
        }
    };
    let rows = agents::list_for_workspace(&state.pool, ws, p.after_key(), p.fetch()).await?;
    let page = Page::from_rows(rows, p.limit, |r| (r.created_at, r.id));
    let views = match &read {
        Some(read) => {
            let refs: Vec<&agents::AgentRow> = page.items.iter().collect();
            super::byo::views(&state, read.org_id(), ws, &refs).await?
        }
        None => vec![None; page.items.len()],
    };
    let administer_only = read.is_none();
    let actor = AuditActor::from_caller(&caller);
    // (FIX-251, D-488(a)) The Update available mark, before the rows are consumed: which
    // agents' templates offer a semver-newer version than the agent's stored one.
    let behind =
        crate::domains::agent_templates::updates::behind_map(&state.pool, &page.items).await?;
    let mut items: Vec<Agent> = page
        .items
        .into_iter()
        .zip(views)
        .map(|(r, v)| {
            let mut a = Agent::from(r);
            a.byo = v;
            a.needs_update = behind.get(&a.id).copied().unwrap_or(false);
            if administer_only {
                a.brief.clear();
            }
            a
        })
        .collect();
    crate::domains::freeze::service::decorate_agents(&state, &mut items).await?;
    if administer_only {
        // The freezer's e-mail stays out: the name in `by` is the label here.
        for f in items.iter_mut().filter_map(|a| a.frozen.as_mut()) {
            f.by_label =
                f.by.as_ref()
                    .map(|p| p.display_name.clone())
                    .unwrap_or_default();
        }
    }
    // (FIX-262) The rows carry each agent's brief: an emergency reader's read is recorded.
    if let Some(read) = &read {
        record_read(&state, &actor, read, ReadKind::Agent, ReadOf::List(ws)).await?;
    }
    Ok(Json(Page {
        items,
        next_cursor: page.next_cursor,
    }))
}

/// Get one agent (`can_use` on its workspace).
#[utoipa::path(
    get,
    path = "/agents/{agent}",
    operation_id = "getAgent",
    tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses(
        (status = 200, description = "Agent", body = Agent),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 503, description = "audit_unavailable", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn get_agent(
    caller: Caller,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Agent>, ApiError> {
    let row = agents::get(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Agent not found."))?;
    // (FIX-236, C-1165) A read route: own access, or an active emergency grant.
    let read = caller.workspace_read(&state, row.workspace_id).await?;
    let out = with_byo(&state, row).await?;
    let actor = AuditActor::from_caller(&caller);
    record_read(&state, &actor, &read, ReadKind::Agent, ReadOf::Object(id)).await?;
    Ok(Json(out))
}

/// The agent DTO with its `byo` view loaded (BYO agents).
async fn with_byo(state: &AppState, row: agents::AgentRow) -> Result<Agent, ApiError> {
    let byo = if row.kind == "byo" {
        let token = aurora_db::repo::credentials::agent_tokens_of(&state.pool, &[row.id])
            .await?
            .first()
            .map(super::byo::TokenView::from);
        Some(super::byo::view(
            &super::byo::effective_for_agent(state, &row).await?,
            &row,
            token,
        ))
    } else {
        None
    };
    // (FIX-251, D-488(a)) The Update available mark, the same rule the workspace list applies.
    let behind = crate::domains::agent_templates::updates::behind_map(
        &state.pool,
        std::slice::from_ref(&row),
    )
    .await?
    .get(&row.id)
    .copied()
    .unwrap_or(false);
    // (P6-CHL-1, C-1225) The channel member limit in force for the agent.
    let limit = space_rules::member_limit(
        &state.pool,
        state.ops().channels.max_members,
        Levels::for_agent(&row),
    )
    .await?;
    let mut a = Agent::from(row);
    a.effective_channel_max_members = Some(limit);
    a.byo = byo;
    a.needs_update = behind;
    crate::domains::freeze::service::decorate_agents(state, std::slice::from_mut(&mut a)).await?;
    Ok(a)
}

/// Create an agent (`can_use`). BYO agents return their `aug_` token once.
#[utoipa::path(
    post,
    path = "/workspaces/{ws}/agents",
    operation_id = "createAgent",
    tag = "agents",
    params(("ws" = Uuid, Path, description = "Workspace id")),
    request_body = CreateAgentRequest,
    responses(
        (status = 201, description = "Created", body = CreatedAgent),
        (status = 400, description = "Invalid", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 403, description = "byo_not_permitted | byo_disabled", body = ErrorEnvelope),
        (status = 409, description = "handle_taken", body = ErrorEnvelope),
        (status = 422, description = "hosted_disabled | agent_limit_reached", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn create_agent(
    caller: Caller,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
    Json(req): Json<CreateAgentRequest>,
) -> Result<(StatusCode, Json<CreatedAgent>), ApiError> {
    let a = caller.workspace(&state, ws).await?;
    let created = service::create(&state, &caller, &a, a.org_id, ws, req).await?;
    audit::record(
        &state,
        AuditEvent::by(&caller, "agent.create")
            .org(a.org_id)
            .workspace(ws)
            .target("agent", created.agent.id)
            .metadata(json!({"handle": created.agent.handle, "kind": created.agent.kind})),
    );
    let (container_config, agent) = match &created.token {
        Some(t) => {
            let eff = super::byo::effective_for_agent(&state, &created.agent).await?;
            (
                Some(service::container_config(&state, Some(t), Some(&eff)).await?),
                with_byo(&state, created.agent).await?,
            )
        }
        None => (None, created.agent.into()),
    };
    Ok((
        StatusCode::CREATED,
        Json(CreatedAgent {
            agent,
            token: created.token,
            container_config,
            expires_at: created.expires_at,
        }),
    ))
}

async fn visible_agent(
    caller: &Caller,
    state: &AppState,
    id: Uuid,
) -> Result<agents::AgentRow, ApiError> {
    Ok(visible_agent_auth(caller, state, id).await?.0)
}

async fn visible_agent_auth(
    caller: &Caller,
    state: &AppState,
    id: Uuid,
) -> Result<(agents::AgentRow, aurora_db::authz::WorkspaceAuth), ApiError> {
    let row = agents::get(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Agent not found."))?;
    let auth = caller.workspace(state, row.workspace_id).await?;
    Ok((row, auth))
}

/// Update an agent (`can_use`); `handle` and `kind` are immutable.
#[utoipa::path(
    patch,
    path = "/agents/{agent}",
    operation_id = "updateAgent",
    tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    request_body = PatchAgentRequest,
    responses(
        (status = 200, description = "Agent", body = Agent),
        (status = 400, description = "Invalid", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn patch_agent(
    caller: Caller,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<PatchAgentRequest>,
) -> Result<Json<Agent>, ApiError> {
    let (before, auth) = visible_agent_auth(&caller, &state, id).await?;
    // (P6-CHL-1, D-536) Where the agent answers is the workspace owners' to decide.
    if req.channel_max_members.is_some() {
        require_own(&auth)?;
    }
    let row = service::patch(&state, &caller, id, &req).await?;
    audit::record(
        &state,
        AuditEvent::by(&caller, "agent.update")
            .org(row.org_id)
            .workspace(before.workspace_id)
            .target("agent", id),
    );
    Ok(Json(with_byo(&state, row).await?))
}

/// Delete an agent and revoke all its gateway credentials (`can_use`).
#[utoipa::path(
    delete,
    path = "/agents/{agent}",
    operation_id = "deleteAgent",
    tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, description = "Not found", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn delete_agent(
    caller: Caller,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let row = visible_agent(&caller, &state, id).await?;
    service::delete(&state, id).await?;
    audit::record(
        &state,
        AuditEvent::by(&caller, "agent.delete")
            .org(row.org_id)
            .workspace(row.workspace_id)
            .target("agent", id)
            .metadata(json!({"handle": row.handle})),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Regenerate the BYO agent token (revokes the previous token and context credentials).
#[utoipa::path(
    post,
    path = "/agents/{agent}/token",
    operation_id = "regenerateAgentToken",
    tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses(
        (status = 200, description = "New token", body = AgentToken),
        (status = 403, description = "hosted_agent_token_hidden | byo_not_permitted | byo_disabled", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
    ),
    security(("session" = []))
)]
async fn regenerate_token(
    caller: SessionCaller,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<AgentToken>, ApiError> {
    let (row, auth) = visible_agent_auth(&caller, &state, id).await?;
    refuse_hosted(&row)?;
    // (phase 2, RFE-025) same posture check as creation.
    let eff = super::byo::effective_for_agent(&state, &row).await?;
    super::byo::require_creation(&state, &auth, row.workspace_id, &eff).await?;
    let (token, expires_at) = service::regenerate(&state, &caller, &row).await?;
    let container_config = service::container_config(&state, Some(&token), Some(&eff)).await?;
    Ok(Json(AgentToken {
        token,
        container_config,
        expires_at,
    }))
}

fn refuse_hosted(row: &agents::AgentRow) -> Result<(), ApiError> {
    if row.kind == "hosted" {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "hosted_agent_token_hidden",
            "Hosted agents do not expose a gateway token.",
        ));
    }
    Ok(())
}

/// BYO container config with an `<AGENT_TOKEN>` placeholder.
#[utoipa::path(
    get,
    path = "/agents/{agent}/container-config",
    operation_id = "getAgentContainerConfig",
    tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses(
        (status = 200, description = "Container config", body = ContainerConfig),
        (status = 403, description = "hosted_agent_token_hidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 503, description = "gateway_ca_unavailable", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn agent_container_config(
    caller: Caller,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ContainerConfig>, ApiError> {
    let row = visible_agent(&caller, &state, id).await?;
    refuse_hosted(&row)?;
    // Viewing the placeholder document stays `can_use` even when BYO is disabled (08 §11.9).
    let eff = super::byo::effective_for_agent(&state, &row).await?;
    Ok(Json(
        service::container_config(&state, None, Some(&eff)).await?,
    ))
}

/// Container config for the calling agent, token embedded (agent token).
#[utoipa::path(
    get,
    path = "/agent/container-config",
    operation_id = "getSelfContainerConfig",
    tag = "agents",
    responses(
        (status = 200, description = "Container config", body = ContainerConfig),
        (status = 401, description = "Unauthenticated", body = ErrorEnvelope),
        (status = 403, description = "byo_disabled", body = ErrorEnvelope),
        (status = 503, description = "gateway_ca_unavailable", body = ErrorEnvelope),
    ),
    security(("agent_token" = []))
)]
async fn self_container_config(
    agent: AgentCaller,
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<Json<ContainerConfig>, ApiError> {
    // The extractor already validated the bearer token; embed it verbatim.
    let tok = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .map(|(_, t)| t.trim())
        .unwrap_or_default();
    // (phase 2, RFE-025) refused while the effective BYO posture is `disabled`.
    let row = agents::get(&state.pool, agent.agent_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Agent not found."))?;
    crate::domains::freeze::service::ensure_agent_active_pool(&state, row.id).await?;
    let eff = super::byo::require_not_disabled(&state, &row).await?;
    Ok(Json(
        service::container_config(&state, Some(tok), Some(&eff)).await?,
    ))
}

/// Mint a context credential (`auc_`) for attribution (agent token).
#[utoipa::path(
    post,
    path = "/agent/context-credentials",
    operation_id = "createContextCredential",
    tag = "agents",
    request_body = ContextCredentialRequest,
    responses(
        (status = 201, description = "Created", body = ContextCredential),
        (status = 400, description = "Invalid", body = ErrorEnvelope),
        (status = 401, description = "Unauthenticated", body = ErrorEnvelope),
        (status = 403, description = "byo_disabled", body = ErrorEnvelope),
        (status = 404, description = "Conversation not found", body = ErrorEnvelope),
    ),
    security(("agent_token" = []))
)]
async fn create_context_credential(
    agent: AgentCaller,
    State(state): State<AppState>,
    Json(req): Json<ContextCredentialRequest>,
) -> Result<(StatusCode, Json<ContextCredential>), ApiError> {
    // (phase 2, RFE-025) refused while the effective BYO posture is `disabled`.
    let row = agents::get(&state.pool, agent.agent_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Agent not found."))?;
    crate::domains::freeze::service::ensure_agent_active_pool(&state, row.id).await?;
    super::byo::require_not_disabled(&state, &row).await?;
    let out = service::mint_context(&state, agent.agent_id, req).await?;
    audit::record(
        &state,
        AuditEvent::new(
            AuditActor {
                kind: "agent",
                id: Some(agent.agent_id),
                label: "agent".into(),
                source: "api",
                ip: None,
            },
            "agent.context_credential_create",
            Outcome::Success,
        )
        .org(agent.org_id)
        .workspace(agent.workspace_id)
        .target("agent", agent.agent_id),
    );
    Ok((StatusCode::CREATED, Json(out)))
}

/// Set a BYO agent's own source CIDR list and require-context flag (`can_own`; RFE-025).
#[utoipa::path(
    put,
    path = "/agents/{agent}/byo",
    operation_id = "putAgentByo",
    tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    request_body = PutByoRequest,
    responses(
        (status = 200, description = "Agent", body = Agent),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 422, description = "not_byo | byo_cidr_invalid | byo_cidr_outside_default", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn put_agent_byo(
    caller: Caller,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<PutByoRequest>,
) -> Result<Json<Agent>, ApiError> {
    let (row, auth) = visible_agent_auth(&caller, &state, id).await?;
    crate::http::auth::require_own(&auth)?;
    let updated = service::put_byo(&state, &caller, &row, &req).await?;
    Ok(Json(with_byo(&state, updated).await?))
}

/// The paged agent-token list shared by the workspace and org routes (C-313).
async fn agent_token_page(
    state: &AppState,
    workspace: Option<Uuid>,
    org: Option<Uuid>,
    q: AgentTokenQuery,
) -> Result<Json<Page<AgentTokenEntry>>, ApiError> {
    let p = crate::http::pagination::Pagination::new(q.limit, q.cursor.as_deref())?;
    if let Some(d) = q.expiring_within_days
        && !(1..=3650).contains(&d)
    {
        return Err(ApiError::invalid_request(
            "Invalid expiring_within_days.",
            vec![aurora_core::FieldError::new(
                "/expiring_within_days",
                "must be between 1 and 3650",
            )],
        ));
    }
    let rows = aurora_db::repo::credentials::list_agent_tokens(
        &state.pool,
        workspace,
        org,
        q.stale,
        q.expiring_within_days,
        p.after_key(),
        p.fetch(),
    )
    .await?;
    let page = Page::from_rows(rows, p.limit, |r| (r.created_at, r.credential_id));
    Ok(Json(page.map(AgentTokenEntry::from)))
}

/// Live BYO agent tokens of a workspace with expiry and use (`can_administer`, FIX-234 C-1160:
/// metadata, not content).
#[utoipa::path(
    get,
    path = "/workspaces/{ws}/agent-tokens",
    operation_id = "listWorkspaceAgentTokens",
    tag = "agents",
    params(("ws" = Uuid, Path, description = "Workspace id"), AgentTokenQuery),
    responses(
        (status = 200, description = "Agent tokens", body = Page<AgentTokenEntry>),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn list_workspace_agent_tokens(
    caller: Caller,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
    Query(q): Query<AgentTokenQuery>,
) -> Result<Json<Page<AgentTokenEntry>>, ApiError> {
    caller.administer(&state, ws).await?;
    agent_token_page(&state, Some(ws), None, q).await
}

/// Live BYO agent tokens of an organization with expiry and use (org owner/admin).
#[utoipa::path(
    get,
    path = "/orgs/{org}/agent-tokens",
    operation_id = "listOrgAgentTokens",
    tag = "agents",
    params(("org" = Uuid, Path, description = "Organization id"), AgentTokenQuery),
    responses(
        (status = 200, description = "Agent tokens", body = Page<AgentTokenEntry>),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn list_org_agent_tokens(
    caller: Caller,
    State(state): State<AppState>,
    Path(org): Path<Uuid>,
    Query(q): Query<AgentTokenQuery>,
) -> Result<Json<Page<AgentTokenEntry>>, ApiError> {
    caller.org(&state, org).await?.require_admin()?;
    agent_token_page(&state, None, Some(org), q).await
}

/// The gateway CA certificate (PEM).
#[utoipa::path(
    get,
    path = "/gateway/ca.pem",
    operation_id = "getGatewayCa",
    tag = "agents",
    responses(
        (status = 200, description = "PEM", body = String, content_type = "application/x-pem-file"),
        (status = 503, description = "gateway_ca_unavailable", body = ErrorEnvelope),
    ),
    security(("session" = []), ("api_key" = []))
)]
async fn gateway_ca(
    _caller: Caller,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ApiError> {
    let pem = service::read_ca(&state).await?;
    Ok(([(header::CONTENT_TYPE, "application/x-pem-file")], pem))
}
