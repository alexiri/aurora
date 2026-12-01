//! Where an agent is in chat (FIX-314, D-537, D-538; C-1229..C-1231): who may read an agent's
//! presences and how much of them, a workspace's chats in one list, and the agents of one
//! organization on a connection. Reads only.

use super::dto::{Presence, PresenceMode, PresencePoll, PresenceStatus};
use super::presence_connection as backed;
use crate::app::AppState;
use crate::domains::connectors::effective_manifest_ref;
use crate::http::auth::Caller;
use crate::http::error::ErrorEnvelope;
use crate::http::json::{Json, Path};
use aurora_core::ApiError;
use aurora_db::authz;
use aurora_db::repo::agents::{self, AgentRow};
use aurora_db::repo::channel_integrations as integ_repo;
use aurora_db::repo::channel_presences::{self as repo, PresenceRow};
use aurora_db::repo::connectors;
use axum::extract::State;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use utoipa::ToSchema;
use uuid::Uuid;

// ------------------------------------------------------------------ who reads

async fn agent_row(s: &AppState, id: Uuid) -> Result<AgentRow, ApiError> {
    agents::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Agent not found."))
}

/// How much of a presence its reader gets (C-1229, D-538).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    /// One of the workspace's people (`can_use` in their own right).
    Whole,
    /// Someone who only administers the workspace: [`summaries_only`].
    Summary,
}

/// `can_use` on the workspace, or else `can_administer` of it (FIX-234), which reads the summary
/// of where an agent is and changes nothing. A caller with neither gets the `can_use` refusal.
async fn use_or_administer(s: &AppState, c: &Caller, ws: Uuid) -> Result<Reading, ApiError> {
    let Err(refused) = c.workspace(s, ws).await else {
        return Ok(Reading::Whole);
    };
    match c.administer(s, ws).await {
        Ok(_) => Ok(Reading::Summary),
        Err(_) => Err(refused),
    }
}

/// How much of the agent's presences the caller reads (C-1229).
pub(super) async fn presence_reader(
    s: &AppState,
    c: &Caller,
    agent: Uuid,
) -> Result<Reading, ApiError> {
    let agent = agent_row(s, agent).await?;
    use_or_administer(s, c, agent.workspace_id).await
}

/// (D-538) The presences, by id, whose handle is **a person's account** and not a bot: an issue
/// tracker's (`open_spaces`), any backed by an app connection, and a pasted regular account (a
/// service account, which the platform cannot tell from a person's). Someone who only administers
/// the workspace does not read it. A handle counts as a bot's only when the connector's manifest
/// can be read and says the platform is no tracker; otherwise it counts as an account's.
async fn account_handles(s: &AppState, rows: &[PresenceRow]) -> Result<HashSet<Uuid>, ApiError> {
    // Each connector is read once.
    let mut chat_platforms: HashMap<&str, bool> = HashMap::new();
    let mut out = HashSet::new();
    for row in rows {
        let chat = match chat_platforms.get(row.connector_id.as_str()) {
            Some(chat) => *chat,
            None => {
                let chat = connectors::get(&s.pool, &row.connector_id)
                    .await?
                    .as_ref()
                    .and_then(effective_manifest_ref)
                    .and_then(|m| m.get("capabilities"))
                    .and_then(Value::as_object)
                    .is_some_and(|c| {
                        matches!(c.get("open_spaces"), None | Some(Value::Bool(false)))
                    });
                chat_platforms.insert(&row.connector_id, chat);
                chat
            }
        };
        if !chat || row.connection_id.is_some() || row.account_kind == "service_account" {
            out.insert(row.id);
        }
    }
    Ok(out)
}

/// What someone who only administers the workspace reads of its presences (`views` of `rows`).
pub(super) async fn summaries_only(
    s: &AppState,
    rows: &[PresenceRow],
    views: Vec<Presence>,
) -> Result<Vec<Presence>, ApiError> {
    let accounts = account_handles(s, rows).await?;
    Ok(views
        .into_iter()
        .map(|p| {
            let account = accounts.contains(&p.id);
            summary_only(p, account)
        })
        .collect())
}

/// What an administrator who is not one of the workspace's people reads of a presence (D-538):
/// the platform, the bot, its state and how many channels. Why it needs attention (the slowed
/// poll is such a reason), its settings and the account behind it are the workspace's, and so is
/// the handle when it is an account's (`account_handle`).
/// Every field is named, so a new one cannot reach this reader without a decision here.
fn summary_only(p: Presence, account_handle: bool) -> Presence {
    let Presence {
        id,
        agent_id,
        integration_id,
        connector_id,
        tenant_label,
        mode,
        // (D-538, SEC-185) How the account was got, and what it is, are the workspace's.
        origin: _,
        account_kind: _,
        handle,
        status,
        status_reason: _,
        created_at,
        connection: _,
        setup: _,
        poll: _,
        served,
        bindings,
    } = p;
    Presence {
        id,
        agent_id,
        integration_id,
        connector_id,
        tenant_label,
        mode,
        origin: None,
        account_kind: None,
        handle: handle.filter(|_| !account_handle),
        status,
        status_reason: None,
        created_at,
        connection: None,
        setup: None,
        poll: PresencePoll::Normal,
        served,
        bindings,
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
    /// The bot's handle. Null for a caller who only administers the workspace when it is a
    /// person's account (an issue tracker).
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
    /// The bot's handle. Null when it is a person's account (an issue tracker) and the caller
    /// has no own access to the agent's workspace.
    pub handle: Option<String>,
    pub status: PresenceStatus,
    pub served: bool,
    pub bindings_count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IntegrationAgentList {
    pub items: Vec<IntegrationAgent>,
}

fn summary(row: &PresenceRow, status: PresenceStatus, account_handle: bool) -> PresenceSummary {
    PresenceSummary {
        integration_id: row.integration_id,
        connector_id: row.connector_id.clone(),
        platform_label: row.platform_label.clone(),
        tenant_label: row.tenant_label.clone(),
        mode: PresenceMode::parse(&row.mode),
        handle: row.handle.clone().filter(|_| !account_handle),
        status,
        served: row.served,
        bindings_count: row.bindings_count,
    }
}

// ------------------------------------------------------------------ reads

async fn workspace_chats(s: &AppState, c: &Caller, ws: Uuid) -> Result<Vec<AgentChats>, ApiError> {
    let reading = use_or_administer(s, c, ws).await?;
    // Every agent of the workspace, as in the Agents list.
    let rows = repo::list_for_workspace(&s.pool, ws).await?;
    // (D-538) An administrator who is not one of its people reads no account's handle.
    let accounts = match reading {
        Reading::Whole => HashSet::new(),
        Reading::Summary => account_handles(s, &rows).await?,
    };
    // The same status a presence shows on its agent.
    let views = backed::views(s, &rows).await?;
    let mut by_agent: BTreeMap<Uuid, Vec<PresenceSummary>> = BTreeMap::new();
    for (row, view) in rows.iter().zip(views) {
        by_agent.entry(row.agent_id).or_default().push(summary(
            row,
            view.status,
            accounts.contains(&row.id),
        ));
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
    // (D-538) This list reaches into every workspace of the organization: an account's handle
    // is read only where the caller is one of the workspace's own people.
    let workspaces: Vec<Uuid> = places.values().map(|p| p.workspace_id).collect();
    let own: HashSet<Uuid> = authz::own_access_among(&s.pool, c.user_id, &workspaces)
        .await?
        .into_iter()
        .collect();
    let accounts = account_handles(s, &rows).await?;
    let views = backed::views(s, &rows).await?;
    let mut items: Vec<IntegrationAgent> =
        rows.iter()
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
                    handle: row.handle.clone().filter(|_| {
                        own.contains(&place.workspace_id) || !accounts.contains(&row.id)
                    }),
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
