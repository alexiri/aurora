//! Where an agent is in chat (FIX-314, D-537; C-1229..C-1231): who may read an agent's presences
//! and its channels' names, a workspace's chats in one list, and the agents of one organization on
//! a connection. Reads only.

use super::dto::{PresenceMode, PresenceStatus};
use super::presence_connection as backed;
use crate::app::AppState;
use crate::http::auth::{Caller, require_own};
use crate::http::error::ErrorEnvelope;
use crate::http::json::{Json, Path};
use aurora_core::ApiError;
use aurora_db::repo::agents::{self, AgentRow};
use aurora_db::repo::channel_integrations as integ_repo;
use aurora_db::repo::channel_presences::{self as repo, PresenceRow};
use axum::extract::State;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use utoipa::ToSchema;
use uuid::Uuid;

// ------------------------------------------------------------------ who reads

async fn agent_row(s: &AppState, id: Uuid) -> Result<AgentRow, ApiError> {
    agents::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Agent not found."))
}

/// `can_use` on the workspace, or else `can_administer` of it (FIX-234), which reads where an
/// agent is and changes nothing. A caller with neither gets the `can_use` refusal.
async fn use_or_administer(s: &AppState, c: &Caller, ws: Uuid) -> Result<(), ApiError> {
    let Err(refused) = c.workspace(s, ws).await else {
        return Ok(());
    };
    match c.administer(s, ws).await {
        Ok(_) => Ok(()),
        Err(_) => Err(refused),
    }
}

/// The agent, for a read of its presences (C-1229).
pub(super) async fn presence_reader(
    s: &AppState,
    c: &Caller,
    id: Uuid,
) -> Result<AgentRow, ApiError> {
    let agent = agent_row(s, id).await?;
    use_or_administer(s, c, agent.workspace_id).await?;
    Ok(agent)
}

/// The agent, for a read of the **names** of the channels it is bound in: `can_own`, or
/// `can_administer` (C-1229). A name can be a private channel its reader is not in, so `can_use`
/// is not enough.
pub(super) async fn names_reader(s: &AppState, c: &Caller, id: Uuid) -> Result<AgentRow, ApiError> {
    let agent = agent_row(s, id).await?;
    let refused = match c.workspace(s, agent.workspace_id).await {
        Ok(auth) => match require_own(&auth) {
            Ok(()) => return Ok(agent),
            Err(e) => e,
        },
        Err(e) => e,
    };
    match c.administer(s, agent.workspace_id).await {
        Ok(_) => Ok(agent),
        Err(_) => Err(refused),
    }
}

// ------------------------------------------------------------------ DTOs

/// One chat an agent is in, as a list shows it: no channel names.
#[derive(Debug, Serialize, ToSchema)]
pub struct PresenceSummary {
    pub integration_id: Uuid,
    pub connector_id: String,
    /// The platform's display name.
    pub platform_label: String,
    pub tenant_label: String,
    pub mode: PresenceMode,
    pub handle: Option<String>,
    pub status: PresenceStatus,
    /// False while the integration does not serve the agent's organization.
    pub served: bool,
    /// The agent's active space bindings on this integration.
    pub bindings_count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AgentChats {
    pub agent_id: Uuid,
    pub presences: Vec<PresenceSummary>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceAgentChats {
    pub items: Vec<AgentChats>,
}

/// One of an organization's agents on a connection.
#[derive(Debug, Serialize, ToSchema)]
pub struct IntegrationAgent {
    pub agent_id: Uuid,
    pub agent_name: String,
    pub agent_handle: String,
    pub workspace_id: Uuid,
    pub workspace_name: String,
    pub mode: PresenceMode,
    pub handle: Option<String>,
    pub status: PresenceStatus,
    pub served: bool,
    pub bindings_count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IntegrationAgentList {
    pub items: Vec<IntegrationAgent>,
}

fn summary(row: &PresenceRow, status: PresenceStatus) -> PresenceSummary {
    PresenceSummary {
        integration_id: row.integration_id,
        connector_id: row.connector_id.clone(),
        platform_label: row.platform_label.clone(),
        tenant_label: row.tenant_label.clone(),
        mode: PresenceMode::parse(&row.mode),
        handle: row.handle.clone(),
        status,
        served: row.served,
        bindings_count: row.bindings_count,
    }
}

// ------------------------------------------------------------------ reads

async fn workspace_chats(s: &AppState, c: &Caller, ws: Uuid) -> Result<Vec<AgentChats>, ApiError> {
    use_or_administer(s, c, ws).await?;
    // Every agent of the workspace, as in the Agents list.
    let rows = repo::list_for_workspace(&s.pool, ws).await?;
    // The same status a presence shows on its agent.
    let views = backed::views(s, &rows).await?;
    let mut by_agent: BTreeMap<Uuid, Vec<PresenceSummary>> = BTreeMap::new();
    for (row, view) in rows.iter().zip(views) {
        by_agent
            .entry(row.agent_id)
            .or_default()
            .push(summary(row, view.status));
    }
    Ok(by_agent
        .into_iter()
        .map(|(agent_id, presences)| AgentChats {
            agent_id,
            presences,
        })
        .collect())
}

async fn integration_agents(
    s: &AppState,
    c: &Caller,
    org: Uuid,
    integration: Uuid,
) -> Result<Vec<IntegrationAgent>, ApiError> {
    c.org(s, org).await?.require_admin()?;
    if !integ_repo::offered(&s.pool, integration, org).await? {
        return Err(ApiError::not_found("Integration not found."));
    }
    // SEC-183 (3): only this organization's agents, filtered in the query.
    let rows = repo::list_for_integration_in_org(&s.pool, integration, org).await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.agent_id).collect();
    let places: HashMap<Uuid, repo::AgentPlace> = repo::agent_places(&s.pool, &ids)
        .await?
        .into_iter()
        .map(|p| (p.agent_id, p))
        .collect();
    let views = backed::views(s, &rows).await?;
    let mut items: Vec<IntegrationAgent> = rows
        .iter()
        .zip(views)
        .filter_map(|(row, view)| {
            let place = places.get(&row.agent_id)?;
            Some(IntegrationAgent {
                agent_id: row.agent_id,
                agent_name: place.agent_name.clone(),
                agent_handle: place.agent_handle.clone(),
                workspace_id: place.workspace_id,
                workspace_name: place.workspace_name.clone(),
                mode: PresenceMode::parse(&row.mode),
                handle: row.handle.clone(),
                status: view.status,
                served: row.served,
                bindings_count: row.bindings_count,
            })
        })
        .collect();
    items.sort_by(|a, b| {
        (&a.agent_name, &a.workspace_name, a.agent_id).cmp(&(
            &b.agent_name,
            &b.workspace_name,
            b.agent_id,
        ))
    });
    Ok(items)
}

// ------------------------------------------------------------------ routes

/// Where the agents of a workspace are in chat (C-1230; `can_use` or `can_administer`).
#[utoipa::path(get, path = "/workspaces/{ws}/agent-chats", operation_id = "listWorkspaceAgentChats",
    tag = "channels",
    params(("ws" = Uuid, Path, description = "Workspace id")),
    responses((status = 200, body = WorkspaceAgentChats), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
pub(super) async fn list_workspace_agent_chats(
    c: Caller,
    State(s): State<AppState>,
    Path(ws): Path<Uuid>,
) -> Result<Json<WorkspaceAgentChats>, ApiError> {
    Ok(Json(WorkspaceAgentChats {
        items: workspace_chats(&s, &c, ws).await?,
    }))
}

/// The organization's agents on a connection (C-1231; organization owner or admin). The
/// connection is the organization's own or one offered to it; another organization's agents are
/// never listed.
#[utoipa::path(get, path = "/orgs/{org}/channel-integrations/{id}/agents",
    operation_id = "listOrgChannelIntegrationAgents", tag = "channels",
    params(("org" = Uuid, Path, description = "Organization id"),
        ("id" = Uuid, Path, description = "Integration id")),
    responses((status = 200, body = IntegrationAgentList), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
pub(super) async fn list_org_integration_agents(
    c: Caller,
    State(s): State<AppState>,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<IntegrationAgentList>, ApiError> {
    Ok(Json(IntegrationAgentList {
        items: integration_agents(&s, &c, org, id).await?,
    }))
}
