use super::compile::{compile_connection_grant, compile_secret_grant};
use super::dto::{
    AppRestrictions, BulkConnectionGrantItem, BulkConnectionGrantRequest, BulkSecretGrantItem,
    BulkStatus, ConnectionGrant, ConnectionGrantView, GRANT_BULK_MAX, GrantMode, GrantedApp,
    PutConnectionAccess, PutConnectionGrant, SecretGrant, SecretGrantView,
};
use super::levels;
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::domains::approvals::resume;
use crate::domains::apps::service as apps;
use crate::http::auth::Caller;
use aurora_core::ApiError;
use aurora_db::DbError;
use aurora_db::repo::agents::{self, AgentRow};
use aurora_db::repo::{approvals, connections, credentials, derived_rules, grants, secrets};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Agent visible to the caller (`can_use` on its workspace), else 404.
pub async fn visible_agent(
    caller: &Caller,
    state: &AppState,
    id: Uuid,
) -> Result<(AgentRow, aurora_db::authz::WorkspaceAuth), ApiError> {
    let row = agents::get(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Agent not found."))?;
    let auth = caller.workspace(state, row.workspace_id).await?;
    Ok((row, auth))
}

/// The agent of a connection-grant change (SEC-77). Own access keeps its old errors (404
/// invisible, `workspace_mismatch`, 403 `workspace_access_required`) — except (FIX-234 review,
/// C-1160) an organization-scope connection's grants are administered by its org's owners and
/// admins without own access to the agent's workspace (the incident-response path). Returns the
/// agent, the caller's own access when it has one, and whether the connection is
/// organization-scoped. `administer` says the route may use that exception; a workspace key
/// keeps its own error (`Caller::org` never speaks for it).
pub async fn agent_for_connection_grant(
    caller: &Caller,
    state: &AppState,
    agent_id: Uuid,
    connection_id: Uuid,
    administer: bool,
) -> Result<(AgentRow, Option<aurora_db::authz::WorkspaceAuth>, bool), ApiError> {
    let agent = agents::get(&state.pool, agent_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Agent not found."))?;
    let org_scope = connections::get(&state.pool, connection_id)
        .await?
        .is_some_and(|c| c.workspace_id.is_none() && c.org_id == agent.org_id);
    match caller.workspace(state, agent.workspace_id).await {
        Ok(auth) => Ok((agent, Some(auth), org_scope)),
        Err(e)
            if administer
                && org_scope
                && !matches!(
                    &caller.principal,
                    crate::http::auth::Principal::ApiKey {
                        workspace_id: Some(_),
                        ..
                    }
                ) =>
        {
            if caller.org(state, agent.org_id).await?.role.is_admin() {
                Ok((agent, None, org_scope))
            } else {
                Err(e)
            }
        }
        Err(e) => Err(e),
    }
}

/// Where a grant write comes from (FIX-020, D-137, SEC-77). Both go through the same function
/// and the same checks; they differ only in what happens to a grant that already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// `PUT /agents/{agent}/grants/…`: idempotent / replacing, audited every time.
    Agent,
    /// Credential-side bulk routes: an existing grant is left unmodified and not audited;
    /// created grants are audited with `details.via = "credential"`.
    Credential,
    /// (P5-UX-2, C-957) The connect journey gave the access together with the new account: the
    /// grant is new by construction; audited with `details.via = "connect_journey"`.
    ConnectJourney,
    /// (P5-UX-16, C-982, SEC-131) Always allow on an approval: replaces the agent's grant;
    /// audited with `details.via = "approval"` and the approval id.
    Approval(Uuid),
    /// (P5-UX-11, C-990, SEC-131) The limit of an organization's account was lowered: replaces
    /// the agent's grant with what fits; audited with `details.via = "limit"`.
    Limit,
    /// (P6-TPL-3, C-1111, SEC-146) A template's account entry at creation: the person chose
    /// this account for the new agent; audited with `details.via = "template"`.
    Template,
}

impl Origin {
    fn replaces(self) -> bool {
        matches!(self, Self::Agent | Self::Approval(_) | Self::Limit)
    }
}

/// Result of one grant write inside a caller-owned transaction.
pub struct Written<T> {
    pub grant: T,
    /// `false` = the grant already existed and was left as it was (credential origin only).
    pub created: bool,
    /// The critical audit row to commit with the transaction (none for an untouched grant).
    pub event: Option<AuditEvent>,
}

fn with_via(origin: Origin, mut meta: serde_json::Value) -> serde_json::Value {
    match origin {
        Origin::Credential => meta["via"] = json!("credential"),
        Origin::ConnectJourney => meta["via"] = json!("connect_journey"),
        Origin::Approval(id) => {
            meta["via"] = json!("approval");
            meta["approval_id"] = json!(id);
        }
        Origin::Limit => meta["via"] = json!("limit"),
        Origin::Template => meta["via"] = json!("template"),
        Origin::Agent => {}
    }
    meta
}

/// THE authorization path of a secret grant (SEC-77): the agent must be visible and
/// `can_own` (404 / 403), the secret active and in the agent's workspace or org (404), then
/// the grant, its derived rule and the gateway invalidation are written in `tx`. The caller
/// commits `tx` together with the returned audit event.
pub async fn grant_secret_in_tx(
    tx: &mut audit::Tx,
    state: &AppState,
    caller: &Caller,
    agent_id: Uuid,
    secret_id: Uuid,
    origin: Origin,
) -> Result<Written<SecretGrant>, ApiError> {
    let (agent, auth) = visible_agent(caller, state, agent_id).await?;
    crate::http::auth::require_own(&auth)?;
    write_secret_grant(
        tx,
        &agent,
        secret_id,
        origin,
        AuditActor::from_caller(caller),
        Some(caller.user_id),
    )
    .await
}

/// Starter grants (P4-ONB-1, D-140, SEC-79): the same write path as [`grant_secret_in_tx`]
/// with the system as actor, for the default agent of a personal workspace the sign-in
/// transaction has just created (no user holds `can_own` yet, and the rows are not committed,
/// so the caller's authorization check cannot apply; every other check does).
pub async fn grant_secret_as_system(
    tx: &mut audit::Tx,
    agent: &AgentRow,
    secret_id: Uuid,
    actor: AuditActor,
) -> Result<Written<SecretGrant>, ApiError> {
    write_secret_grant(tx, agent, secret_id, Origin::Credential, actor, None).await
}

/// The secret must be active and in the agent's workspace or org (404), then the grant, its
/// derived rule and the gateway invalidation are written in `tx`.
async fn write_secret_grant(
    tx: &mut audit::Tx,
    agent: &AgentRow,
    secret_id: Uuid,
    origin: Origin,
    actor: AuditActor,
    by: Option<Uuid>,
) -> Result<Written<SecretGrant>, ApiError> {
    // Read on the transaction's own connection: a secret created in this very transaction
    // (P5-UX-2, C-988) is not visible to another one until it commits.
    let secret = secrets::get(&mut **tx, secret_id)
        .await?
        .filter(|s| {
            s.org_id == agent.org_id
                && s.status == "active"
                && s.workspace_id.is_none_or(|w| w == agent.workspace_id)
        })
        .ok_or_else(|| ApiError::not_found("Secret not found."))?;
    let (g, created) = if origin.replaces() {
        let g = grants::upsert_secret_grant(&mut **tx, agent.workspace_id, agent.id, secret.id, by)
            .await?;
        (g, true)
    } else {
        match grants::insert_secret_grant_if_absent(
            &mut **tx,
            agent.workspace_id,
            agent.id,
            secret.id,
            by,
        )
        .await?
        {
            Some(g) => (g, true),
            None => {
                let g = grants::get_secret_grant(&mut **tx, agent.id, secret.id)
                    .await?
                    .ok_or_else(|| ApiError::not_found("Grant not found."))?;
                (g, false)
            }
        }
    };
    if !created {
        return Ok(Written {
            grant: g.into(),
            created,
            event: None,
        });
    }
    compile_secret_grant(
        tx,
        agent.org_id,
        agent.workspace_id,
        g.id,
        agent.id,
        secret.id,
        &secret.name,
    )
    .await?;
    credentials::notify_gateway_invalidate(&mut **tx, "agent", agent.id).await?;
    let ev = event_by(
        actor,
        "grant.create",
        agent,
        with_via(
            origin,
            json!({"secret_id": secret.id, "agent_handle": agent.handle}),
        ),
    );
    Ok(Written {
        grant: g.into(),
        created,
        event: Some(ev),
    })
}

/// Agent-side `PUT`: one grant in its own transaction, audited with it.
pub async fn grant_secret(
    state: &AppState,
    caller: &Caller,
    agent_id: Uuid,
    secret_id: Uuid,
) -> Result<SecretGrant, ApiError> {
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    let w = grant_secret_in_tx(&mut tx, state, caller, agent_id, secret_id, Origin::Agent).await?;
    if let Some(ev) = &w.event {
        audit::commit_critical(tx, ev).await?;
    }
    Ok(w.grant)
}

/// Workspaces among `ids` the caller can own: credential-side lists never reveal agents of
/// any other workspace (SEC-77).
async fn owned_workspaces(
    state: &AppState,
    caller: &Caller,
    ids: Vec<Uuid>,
) -> Result<HashSet<Uuid>, ApiError> {
    let mut out = HashSet::new();
    let mut checked = HashSet::new();
    for ws in ids {
        if checked.insert(ws) && aurora_db::authz::can_own(&state.pool, caller.user_id, ws).await? {
            out.insert(ws);
        }
    }
    Ok(out)
}

/// Grants of a secret on agents of workspaces the caller can own (caller already authorized
/// to read the secret's metadata).
pub async fn list_secret_grants(
    state: &AppState,
    caller: &Caller,
    secret_id: Uuid,
) -> Result<Vec<SecretGrantView>, ApiError> {
    let rows = grants::list_for_secret(&state.pool, secret_id).await?;
    let ids = rows.iter().map(|r| r.workspace_id).collect();
    let own = owned_workspaces(state, caller, ids).await?;
    Ok(rows
        .into_iter()
        .filter(|r| own.contains(&r.workspace_id))
        .map(|r| SecretGrantView {
            grant: SecretGrant {
                id: r.id,
                agent_id: r.agent_id,
                secret_id: r.secret_id,
                created_at: r.created_at,
            },
            agent_name: r.agent_name,
            workspace_id: r.workspace_id,
            workspace_name: r.workspace_name,
        })
        .collect())
}

/// (FIX-084, SEC-67) An app the active snapshot does not hold (its package is deactivated) is
/// treated as `custom_only` with `block_untooled` by every grant writer and evaluator: with no
/// manifest to say otherwise, the restrictive reading is the safe one.
pub const ABSENT_APP: aurora_registry::manifest::Grants = aurora_registry::manifest::Grants {
    custom_only: true,
    block_untooled: aurora_registry::manifest::BlockUntooled::All,
    refuse_format_suffix: true,
    refuse_matrix_params: true,
};

/// (P4-GRANTS, D-123) The manifest restrictions of an app in the active snapshot; both `false`
/// for an app without `grants`, both `true` for one the snapshot does not hold ([`ABSENT_APP`]).
pub async fn app_restrictions(state: &AppState, app_id: &str) -> Result<AppRestrictions, ApiError> {
    Ok(apps::snapshot(state)
        .await?
        .and_then(|s| s.app(app_id).map(|a| a.grants))
        .unwrap_or(ABSENT_APP)
        .into())
}

/// [`app_restrictions`] of each of the given connections.
pub async fn restrictions_by_connection(
    state: &AppState,
    connection_ids: &[Uuid],
) -> Result<HashMap<Uuid, AppRestrictions>, ApiError> {
    if connection_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let snap = apps::snapshot(state).await?;
    let rows = grants::connection_apps(&state.pool, connection_ids).await?;
    Ok(rows
        .into_iter()
        .map(|(id, app)| {
            let r = snap
                .as_ref()
                .and_then(|s| s.app(&app))
                .map_or(ABSENT_APP, |a| a.grants);
            (id, AppRestrictions::from(r))
        })
        .collect())
}

/// (P6-GL2-4A, C-1260) Fill `role` and `compiled` of the role grants among `grants`.
pub async fn resolve_roles(
    state: &AppState,
    grants: Vec<ConnectionGrant>,
) -> Result<Vec<ConnectionGrant>, ApiError> {
    let ids: Vec<Uuid> = grants
        .iter()
        .filter(|g| g.mode == GrantMode::Role)
        .map(|g| g.connection_id)
        .collect();
    if ids.is_empty() {
        return Ok(grants);
    }
    let snap = apps::snapshot(state).await?;
    let app_of: HashMap<Uuid, String> = grants::connection_apps(&state.pool, &ids)
        .await?
        .into_iter()
        .collect();
    Ok(grants
        .into_iter()
        .map(|g| {
            let entry = snap
                .as_ref()
                .zip(app_of.get(&g.connection_id))
                .and_then(|(s, app)| s.app(app));
            g.resolved(entry)
        })
        .collect())
}

/// Grants of a connection on agents of workspaces the caller can own.
pub async fn list_connection_grants(
    state: &AppState,
    caller: &Caller,
    connection_id: Uuid,
) -> Result<Vec<ConnectionGrantView>, ApiError> {
    // (FIX-234, C-1160) An organization's account is administered by its org owners and admins:
    // they see all of its grants. Everyone else sees only the agents of workspaces they can own
    // in their own right (FIX-020).
    let all = match connections::get(&state.pool, connection_id).await? {
        Some(c) if c.workspace_id.is_none() => caller.org(state, c.org_id).await?.role.is_admin(),
        _ => false,
    };
    let rows = grants::list_views_for_connection(&state.pool, connection_id).await?;
    let ids = rows.iter().map(|r| r.workspace_id).collect();
    let own = owned_workspaces(state, caller, ids).await?;
    let restr = restrictions_by_connection(state, &[connection_id])
        .await?
        .remove(&connection_id)
        .unwrap_or_default();
    let visible: Vec<_> = rows
        .into_iter()
        .filter(|r| all || own.contains(&r.workspace_id))
        .collect();
    let resolved = resolve_roles(
        state,
        visible
            .iter()
            .map(|r| {
                ConnectionGrant::from(grants::ConnectionGrantRow {
                    id: r.id,
                    workspace_id: r.workspace_id,
                    agent_id: r.agent_id,
                    connection_id: r.connection_id,
                    mode: r.mode.clone(),
                    allow_tools: r.allow_tools.clone(),
                    ask_tools: r.ask_tools.clone(),
                    ask_timeout_secs: r.ask_timeout_secs,
                    role_id: r.role_id.clone(),
                    ask_changes: r.ask_changes,
                    created_at: r.created_at,
                    lowered_at: r.lowered_at,
                    lowered_by_org_name: r.lowered_by_org_name.clone(),
                })
                .restricted(restr)
            })
            .collect(),
    )
    .await?;
    Ok(visible
        .into_iter()
        .zip(resolved)
        .map(|(r, grant)| ConnectionGrantView {
            grant,
            agent_name: r.agent_name,
            workspace_id: r.workspace_id,
            workspace_name: r.workspace_name,
        })
        .collect())
}

pub(crate) fn bulk_check(agent_ids: &[Uuid]) -> Result<(), ApiError> {
    let bad = |m: &str| ApiError::invalid_field("Invalid request.", "/agent_ids", m);
    if agent_ids.is_empty() || agent_ids.len() > GRANT_BULK_MAX {
        return Err(bad(&format!("must hold 1 to {GRANT_BULK_MAX} agents")));
    }
    let mut seen = HashSet::new();
    if !agent_ids.iter().all(|a| seen.insert(*a)) {
        return Err(bad("must not contain duplicates"));
    }
    Ok(())
}

/// The checks a grant that travels with a **new** account makes before any write or redirect
/// (C-957, C-988, SEC-130), as the bulk routes make them (C-504): 1 to `GRANT_BULK_MAX` distinct
/// agents, each visible to the caller, owned by the caller (`can_own`) and in `workspace`. The
/// first failure is returned with `details.agent_id`.
pub async fn check_agents_for_new_account(
    state: &AppState,
    caller: &Caller,
    workspace: Uuid,
    agent_ids: &[Uuid],
) -> Result<(), ApiError> {
    bulk_check(agent_ids)?;
    for &id in agent_ids {
        let (agent, auth) = visible_agent(caller, state, id)
            .await
            .map_err(|e| at_agent(e, id))?;
        crate::http::auth::require_own(&auth).map_err(|e| at_agent(e, id))?;
        if agent.workspace_id != workspace {
            return Err(at_agent(ApiError::not_found("Agent not found."), id));
        }
    }
    Ok(())
}

pub(crate) fn at_agent(e: ApiError, agent_id: Uuid) -> ApiError {
    let mut d = e.details().cloned().unwrap_or_else(|| json!({}));
    if let Some(o) = d.as_object_mut() {
        o.insert("agent_id".into(), json!(agent_id));
    }
    e.with_details(d)
}

/// Credential-side bulk secret grant: every agent runs [`grant_secret_in_tx`] in ONE
/// transaction; the first failure rolls everything back and is returned with `details.agent_id`.
pub async fn bulk_grant_secret(
    state: &AppState,
    caller: &Caller,
    secret_id: Uuid,
    agent_ids: &[Uuid],
) -> Result<Vec<BulkSecretGrantItem>, ApiError> {
    bulk_check(agent_ids)?;
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    let mut items = Vec::new();
    let mut events = Vec::new();
    for &agent_id in agent_ids {
        let w = grant_secret_in_tx(
            &mut tx,
            state,
            caller,
            agent_id,
            secret_id,
            Origin::Credential,
        )
        .await
        .map_err(|e| at_agent(e, agent_id))?;
        events.extend(w.event);
        items.push(BulkSecretGrantItem {
            agent_id,
            grant: w.grant,
            status: status(w.created),
        });
    }
    audit::commit_critical_many(tx, &events).await?;
    Ok(items)
}

fn status(created: bool) -> BulkStatus {
    if created {
        BulkStatus::Created
    } else {
        BulkStatus::Existing
    }
}

/// Credential-side bulk connection grant (see [`bulk_grant_secret`]).
pub async fn bulk_grant_connection(
    state: &AppState,
    caller: &Caller,
    connection_id: Uuid,
    req: BulkConnectionGrantRequest,
) -> Result<Vec<BulkConnectionGrantItem>, ApiError> {
    bulk_check(&req.agent_ids)?;
    // (FIX-234, C-1160) An organization's account is administered by its org owners and admins:
    // they grant it to agents of workspaces they have no own binding in. A workspace's
    // connection needs own `can_own` on each agent's workspace, as before.
    let conn = connections::get(&state.pool, connection_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Connection not found."))?;
    let administer =
        conn.workspace_id.is_none() && caller.org(state, conn.org_id).await?.role.is_admin();
    let one = PutConnectionGrant {
        mode: req.mode,
        allow_tools: req.allow_tools,
        ask_tools: req.ask_tools,
        ask_timeout_secs: req.ask_timeout_secs,
        role_id: req.role_id,
        ask_changes: req.ask_changes,
    };
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    let mut items = Vec::new();
    let mut events = Vec::new();
    for &agent_id in &req.agent_ids {
        let w = grant_connection_in_tx(
            &mut tx,
            state,
            caller,
            agent_id,
            connection_id,
            one.clone(),
            Origin::Credential,
            administer,
        )
        .await
        .map_err(|e| at_agent(e, agent_id))?;
        events.extend(w.event);
        items.push(BulkConnectionGrantItem {
            agent_id,
            grant: w.grant,
            status: status(w.created),
        });
    }
    audit::commit_critical_many(tx, &events).await?;
    Ok(items)
}

/// Security-critical audit event of a grant change (RFE-008): committed with the change.
fn event(caller: &Caller, action: &str, agent: &AgentRow, meta: serde_json::Value) -> AuditEvent {
    event_by(AuditActor::from_caller(caller), action, agent, meta)
}

fn event_by(
    actor: AuditActor,
    action: &str,
    agent: &AgentRow,
    meta: serde_json::Value,
) -> AuditEvent {
    AuditEvent::new(actor, action, Outcome::Success)
        .org(agent.org_id)
        .workspace(agent.workspace_id)
        .target("agent", agent.id)
        .metadata(meta)
}

/// Remove the grant and its derived rules; returns the grant id (404 when absent).
pub async fn revoke_secret(
    state: &AppState,
    caller: &Caller,
    agent: &AgentRow,
    secret_id: Uuid,
) -> Result<Uuid, ApiError> {
    let mut tx = audit::begin(state).await?;
    let id = grants::delete_secret_grant(&mut *tx, agent.id, secret_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Grant not found."))?;
    derived_rules::delete_for_source(&mut *tx, "grant", id).await?;
    // (FIX-084) Held requests of this agent that would use a secret end with the grant.
    let ended = approvals::abandon_pending_depending_on(
        &mut tx,
        approvals::Dependency::AgentSecrets { agent_id: agent.id },
    )
    .await?;
    resume::notify_ended(&mut tx, &ended, "access_removed").await?;
    credentials::notify_gateway_invalidate(&mut *tx, "agent", agent.id).await?;
    let ev = event(
        caller,
        "grant.delete",
        agent,
        json!({"secret_id": secret_id, "agent_handle": agent.handle}),
    );
    audit::commit_critical(tx, &ev).await?;
    Ok(id)
}

fn invalid(reason: &str, message: &str) -> ApiError {
    ApiError::unprocessable("grant_invalid", message).with_details(json!({"reason": reason}))
}

fn dedupe(v: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    v.into_iter().filter(|t| seen.insert(t.clone())).collect()
}

/// (P5-UX-4, C-980) `PUT /agents/{agent}/grants/connections/{conn}` with a body that is either a
/// `level` or a `mode` with tool lists. A level is expanded here, inside the transaction, from
/// the app's tools in the snapshot; everything after that is the one writer of connection
/// grants, so a level obeys the same rules as a custom grant (limit, `custom_only`, access).
pub async fn grant_connection_access(
    state: &AppState,
    caller: &Caller,
    agent_id: Uuid,
    connection_id: Uuid,
    body: PutConnectionAccess,
) -> Result<ConnectionGrant, ApiError> {
    // Authorization first: nothing about the connection is answered to a caller who may not
    // own the agent's workspace.
    let (_, auth) = visible_agent(caller, state, agent_id).await?;
    crate::http::auth::require_own(&auth)?;
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    let req = match (body.level, body.mode) {
        (Some(level), None) => {
            if !body.allow_tools.is_empty()
                || !body.ask_tools.is_empty()
                || body.ask_timeout_secs.is_some()
                || body.role_id.is_some()
                || body.ask_changes.is_some()
            {
                return Err(invalid(
                    "level_with_tools",
                    "A level carries no tool list: choose a level, or custom with tools.",
                ));
            }
            let conn = connections::get(&mut *tx, connection_id)
                .await?
                .ok_or_else(|| ApiError::not_found("Connection not found."))?;
            let snap = crate::domains::plugins::registry::active_typed_on(&mut tx).await?;
            let entry = snap.as_ref().and_then(|s| s.app(&conn.app_id));
            let tools = entry.map(apps::tools).unwrap_or_default();
            // (C-1067, D-419) `read` on a send-only app is refused before it is expanded.
            levels::require_offered(
                level,
                &tools,
                entry.is_none_or(|a| a.grants.custom_only),
                &conn.app_id,
            )?;
            levels::expand(level, &tools)
        }
        (None, Some(mode)) => PutConnectionGrant {
            mode,
            allow_tools: body.allow_tools,
            ask_tools: body.ask_tools,
            ask_timeout_secs: body.ask_timeout_secs,
            role_id: body.role_id,
            ask_changes: body.ask_changes,
        },
        _ => {
            return Err(invalid(
                "level_or_mode",
                "Send a level, or a mode with its tools.",
            ));
        }
    };
    let w = grant_connection_in_tx(
        &mut tx,
        state,
        caller,
        agent_id,
        connection_id,
        req,
        Origin::Agent,
        false,
    )
    .await?;
    if let Some(ev) = &w.event {
        audit::commit_critical(tx, ev).await?;
    }
    Ok(w.grant)
}

/// (P5-UX-4, C-980) A workspace's account has no access setting of its own: the connection's
/// `access` follows every agent's saved choice (`write` when any grant is `full` or allows or
/// asks a write tool, else `read`). Called in the transaction of every grant change and removal.
async fn sync_connection_access(
    tx: &mut audit::Tx,
    connection_id: Uuid,
    app_id: &str,
    current: &str,
) -> Result<(), ApiError> {
    let snap = crate::domains::plugins::registry::active_typed_on(tx).await?;
    let entry = snap.as_ref().and_then(|s| s.app(app_id));
    let tools = entry.map(apps::tools).unwrap_or_default();
    let roles = entry.map(|a| a.roles.as_slice()).unwrap_or_default();
    let rows = grants::list_for_connection(&mut **tx, connection_id).await?;
    let want = if rows.iter().any(|g| {
        let (allow, ask) = levels::grant_lists(
            GrantMode::parse(&g.mode),
            g.role_id.as_deref(),
            g.ask_changes,
            &g.allow_tools,
            &g.ask_tools,
            &tools,
            roles,
        );
        levels::access_for_saved(g.mode == "full", &allow, &ask, &tools) == "write"
    }) {
        "write"
    } else {
        "read"
    };
    if want != current {
        connections::update(&mut **tx, connection_id, None, None, Some(want), None).await?;
    }
    Ok(())
}

/// (FIX-154, D-306(c), C-896) `PUT /agents/{agent}/grants/apps/{app}`: give an agent a
/// credential-free app in one step. Checks before any write (404 `app_not_found`, 403
/// `app_unavailable`, 422 `app_not_credential_free`), then in ONE transaction, serialized per
/// (workspace, app): reuse the workspace's oldest active connection of the app or create one, and
/// upsert the grant exactly as `PUT …/grants/connections/{conn}` does.
pub async fn grant_app(
    state: &AppState,
    caller: &Caller,
    agent_id: Uuid,
    app_id: &str,
    req: PutConnectionGrant,
) -> Result<GrantedApp, ApiError> {
    let (agent, auth) = visible_agent(caller, state, agent_id).await?;
    crate::http::auth::require_own(&auth)?;
    let snap = crate::domains::plugins::registry::active_typed(state)
        .await?
        .ok_or_else(app_not_found)?;
    let (app, pkg) = apps::find_app(&snap, app_id).map_err(|_| app_not_found())?;
    if !crate::domains::connect::service::available_in_workspace(
        state,
        agent.org_id,
        agent.workspace_id,
        app_id,
    )
    .await?
    {
        return Err(ApiError::new(
            http::StatusCode::FORBIDDEN,
            "app_unavailable",
            "This app is not available here.",
        ));
    }
    if !aurora_registry::credential_free::entry_is_credential_free(app) {
        return Err(ApiError::unprocessable(
            "app_not_credential_free",
            "This app needs a sign-in or settings: connect it, then give the agent access.",
        )
        .with_details(json!({"app_id": app_id})));
    }
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("aurora:grant-app:{}:{app_id}", agent.workspace_id))
        .execute(&mut *tx)
        .await
        .map_err(DbError::from)?;
    let mut events = Vec::new();
    let (row, sealed) = crate::domains::connect::service::ensure_credential_free_in_tx(
        state,
        &mut tx,
        caller,
        &snap,
        app,
        pkg,
        agent.org_id,
        agent.workspace_id,
        agent.id,
        &mut events,
    )
    .await?;
    let created = sealed.is_some();
    let w = match write_connection_grant(
        &mut tx,
        state,
        &agent,
        row.id,
        req,
        Origin::Agent,
        AuditActor::from_caller(caller),
        Some(caller.user_id),
    )
    .await
    {
        Ok(w) => w,
        Err(e) => {
            // Rolled back with the transaction: the sealed (empty) credentials go too.
            drop(tx);
            if let Some(s) = sealed {
                s.discard(state).await;
            }
            return Err(e);
        }
    };
    events.extend(w.event);
    if let Err(e) = audit::commit_critical_many(tx, &events).await {
        if let Some(s) = sealed {
            s.discard(state).await;
        }
        return Err(e);
    }
    Ok(GrantedApp {
        connection: crate::domains::connections::dto::Connection::new(row, Some(&snap)),
        grant: w.grant,
        created,
    })
}

fn app_not_found() -> ApiError {
    ApiError::new(
        http::StatusCode::NOT_FOUND,
        "app_not_found",
        "App not found.",
    )
}

/// THE authorization path of a connection grant (SEC-77; see [`grant_secret_in_tx`]): agent
/// visible and `can_own`, connection live in the agent's workspace or org, the grant body
/// valid (07 §Grants), then write, compile and invalidate in `tx`.
#[allow(clippy::too_many_arguments)]
pub async fn grant_connection_in_tx(
    tx: &mut audit::Tx,
    state: &AppState,
    caller: &Caller,
    agent_id: Uuid,
    connection_id: Uuid,
    req: PutConnectionGrant,
    origin: Origin,
    administer: bool,
) -> Result<Written<ConnectionGrant>, ApiError> {
    let (agent, auth, _) =
        agent_for_connection_grant(caller, state, agent_id, connection_id, administer).await?;
    grant_connection_in_tx_for_agent(
        tx,
        state,
        &agent,
        auth.as_ref(),
        caller,
        connection_id,
        req,
        origin,
        administer,
    )
    .await
}

/// [`grant_connection_in_tx`] for an agent the caller has already loaded and authorized for
/// this transaction (P6-TPL-3's from-template route: the agent is being created inside it, so
/// a pool read could not see it). Same authorization (`require_own`, the C-504 check) and the
/// same one writer underneath; nothing else differs.
#[allow(clippy::too_many_arguments)]
pub async fn grant_connection_in_tx_for_agent(
    tx: &mut audit::Tx,
    state: &AppState,
    agent: &AgentRow,
    auth: Option<&aurora_db::authz::WorkspaceAuth>,
    caller: &Caller,
    connection_id: Uuid,
    req: PutConnectionGrant,
    origin: Origin,
    administer: bool,
) -> Result<Written<ConnectionGrant>, ApiError> {
    // (FIX-234, C-1160) `administer` is passed only for an org-scope connection granted by its
    // org owners/admins (the credential-side bulk route); every other path needs own `can_own`.
    if !administer {
        let auth = auth.ok_or_else(|| ApiError::internal("own access missing"))?;
        crate::http::auth::require_own(auth)?;
    }
    write_connection_grant(
        tx,
        state,
        agent,
        connection_id,
        req,
        origin,
        AuditActor::from_caller(caller),
        Some(caller.user_id),
    )
    .await
}

/// (P5-UX-16, C-982, SEC-131) Always allow: moves `tool_id` from asked to allowed in the agent's
/// grant of `connection_id`, in the caller's transaction, through the one writer of connection
/// grants (so the organization's limit applies here too). The agent's access stays *Ask before
/// changes*: the tool is listed as always allowed. `Ok(None)` when the grant no longer asks for
/// the tool (nothing is written).
pub async fn always_allow_tool_in_tx(
    tx: &mut audit::Tx,
    state: &AppState,
    caller: &Caller,
    agent_id: Uuid,
    connection_id: Uuid,
    tool_id: &str,
    approval_id: Uuid,
) -> Result<Option<Written<ConnectionGrant>>, ApiError> {
    let (agent, auth) = visible_agent(caller, state, agent_id).await?;
    crate::http::auth::require_own(&auth)?;
    // Lock the grant: two answers to different approvals must not overwrite each other.
    let Some(old) = sqlx::query_as::<_, grants::ConnectionGrantRow>(
        "SELECT id, workspace_id, agent_id, connection_id, mode, allow_tools, ask_tools, \
         ask_timeout_secs, role_id, ask_changes, created_at, lowered_at, \
         (SELECT o.name FROM organizations o WHERE o.id = grants.lowered_by_org_id) AS lowered_by_org_name \
         FROM grants WHERE agent_id = $1 AND connection_id = $2 FOR UPDATE",
    )
    .bind(agent_id)
    .bind(connection_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(DbError::from)?
    else {
        return Ok(None);
    };
    if old.mode == "role" {
        // (C-1265) A role grant: the TOOL joins the grant's always-allowed exceptions, never one
        // the app always asks about, and only while the role's compiled rules still ask for it.
        let conn = connections::get(&mut **tx, connection_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Connection not found."))?;
        let (tools, roles) = app_tools_and_roles(tx, &conn.app_id).await?;
        if tools
            .iter()
            .any(|t| t.id == tool_id && t.approval.as_deref() == Some("always"))
        {
            return Err(ApiError::unprocessable(
                "always_not_available",
                "This app asks before every use of this tool, so it cannot be allowed ahead of time.",
            ));
        }
        let (_, asked) = levels::grant_lists(
            GrantMode::Role,
            old.role_id.as_deref(),
            old.ask_changes,
            &old.allow_tools,
            &old.ask_tools,
            &tools,
            &roles,
        );
        if !asked.iter().any(|t| t == tool_id) {
            return Ok(None);
        }
        let mut allow = old.allow_tools.clone();
        allow.push(tool_id.to_owned());
        let w = write_connection_grant(
            tx,
            state,
            &agent,
            connection_id,
            PutConnectionGrant {
                mode: GrantMode::Role,
                allow_tools: allow,
                ask_tools: Vec::new(),
                ask_timeout_secs: None,
                role_id: old.role_id.clone(),
                ask_changes: old.ask_changes,
            },
            Origin::Approval(approval_id),
            AuditActor::from_caller(caller),
            Some(caller.user_id),
        )
        .await?;
        return Ok(Some(w));
    }
    if old.mode != "custom" || !old.ask_tools.iter().any(|t| t == tool_id) {
        return Ok(None);
    }
    let mut allow = old.allow_tools.clone();
    allow.push(tool_id.to_owned());
    let ask: Vec<String> = old
        .ask_tools
        .iter()
        .filter(|t| *t != tool_id)
        .cloned()
        .collect();
    let timeout = if ask.is_empty() {
        None
    } else {
        old.ask_timeout_secs.map(i64::from)
    };
    let w = write_connection_grant(
        tx,
        state,
        &agent,
        connection_id,
        PutConnectionGrant {
            mode: GrantMode::Custom,
            allow_tools: allow,
            ask_tools: ask,
            ask_timeout_secs: timeout,
            role_id: None,
            ask_changes: None,
        },
        Origin::Approval(approval_id),
        AuditActor::from_caller(caller),
        Some(caller.user_id),
    )
    .await?;
    Ok(Some(w))
}

/// Starter grants (P4-ONB-1): a full-access connection grant written as the system; see
/// [`grant_secret_as_system`].
pub async fn grant_connection_as_system(
    tx: &mut audit::Tx,
    state: &AppState,
    agent: &AgentRow,
    connection_id: Uuid,
    actor: AuditActor,
) -> Result<Written<ConnectionGrant>, ApiError> {
    write_connection_grant(
        tx,
        state,
        agent,
        connection_id,
        PutConnectionGrant {
            mode: GrantMode::Full,
            allow_tools: Vec::new(),
            ask_tools: Vec::new(),
            ask_timeout_secs: None,
            role_id: None,
            ask_changes: None,
        },
        Origin::Credential,
        actor,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn write_connection_grant(
    tx: &mut audit::Tx,
    state: &AppState,
    agent: &AgentRow,
    connection_id: Uuid,
    req: PutConnectionGrant,
    origin: Origin,
    actor: AuditActor,
    by: Option<Uuid>,
) -> Result<Written<ConnectionGrant>, ApiError> {
    // Everything below runs on the transaction's own connection: a second pool connection taken
    // while this one is pinned could starve the pool under many concurrent writers.
    let mut conn = connections::get(&mut **tx, connection_id)
        .await?
        .filter(|c| {
            c.org_id == agent.org_id
                && c.status != "orphaned"
                && c.workspace_id.is_none_or(|w| w == agent.workspace_id)
        })
        .ok_or_else(|| ApiError::not_found("Connection not found."))?;
    // (P5-UX-11, SEC-131) A grant on an organization's account and a change of its limit exclude
    // each other: lowering the limit locks the row, this takes it shared and then reads the limit
    // again, so no grant above a limit that just committed is written.
    if conn.workspace_id.is_none() {
        connections::lock_shared(&mut **tx, conn.id).await?;
        conn = connections::get(&mut **tx, connection_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Connection not found."))?;
    }
    // (P4-GRANTS, D-123, SEC-67) An app whose manifest says `custom_only` is never granted in
    // `full` mode, on any path: this function is the only writer of connection grants, so the
    // agent-side PUT and the credential-side bulk route both stop here.
    //
    // The activation of a plugin version (which converts `full` grants of a newly `custom_only`
    // app) holds the exclusive compile lock for its whole transaction. Taking the same lock in
    // shared mode here, *before* reading the restrictions, closes the read-then-write race: either
    // the activation committed first (this read, a fresh statement after the lock, sees the new
    // snapshot and refuses `full`), or it waits for this transaction and then converts the grant
    // written here. The lock is released with the transaction.
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(hashtextextended('aurora:registry:compile', 0))",
    )
    .execute(&mut **tx)
    .await
    .map_err(DbError::from)?;
    let snap = crate::domains::plugins::registry::active_typed_on(tx).await?;
    // (FIX-084, SEC-67) An app absent from the snapshot is `custom_only`, never "no restrictions".
    let restrictions = AppRestrictions::from(
        snap.as_ref()
            .and_then(|s| s.app(&conn.app_id))
            .map_or(ABSENT_APP, |a| a.grants),
    );
    if restrictions.custom_only && req.mode == GrantMode::Full {
        return Err(ApiError::unprocessable(
            "full_grant_forbidden",
            "This app only allows custom access: choose the tools it may use instead of full access.",
        )
        .with_details(json!({"app_id": conn.app_id})));
    }
    let app_entry = snap.as_ref().and_then(|s| s.app(&conn.app_id));
    let app_tools: Vec<crate::domains::apps::dto::Tool> =
        app_entry.map(apps::tools).unwrap_or_default();
    let roles = app_entry.map(|a| a.roles.as_slice()).unwrap_or_default();
    let (allow, ask) = match req.mode {
        GrantMode::Full => (Vec::new(), Vec::new()),
        GrantMode::Custom | GrantMode::Role => (dedupe(req.allow_tools), dedupe(req.ask_tools)),
    };
    // (P6-GL2-4A, C-1260, SEC-203) A role grant: the role must exist in the active version, the
    // stored list holds only the always-allowed exceptions, and what it compiles to is what every
    // later check (limit, access, the derived rules) sees.
    let role_grant = if req.mode == GrantMode::Role {
        Some(validate_role_grant(
            &conn.app_id,
            roles,
            req.role_id.as_deref(),
            req.ask_changes,
            &allow,
            &ask,
            &app_tools,
        )?)
    } else {
        if req.role_id.is_some() || req.ask_changes.is_some() {
            return Err(invalid(
                "role_with_mode",
                "A role and its choice belong to a role grant only.",
            ));
        }
        None
    };
    let (eff_allow, eff_ask) = match &role_grant {
        Some(r) => aurora_policy::convert::compile_role(
            &r.tools,
            r.ask_changes,
            &allow,
            &levels::tool_infos(&app_tools),
        ),
        None => (allow.clone(), ask.clone()),
    };
    // (RFE-011a) The ask timeout belongs to custom grants that have ask tools, within bounds.
    let ask_timeout = match req.ask_timeout_secs {
        None => None,
        Some(t) => {
            if req.mode != GrantMode::Custom || ask.is_empty() {
                return Err(invalid(
                    "ask_timeout_without_ask_tools",
                    "An ask timeout needs a custom grant with ask tools.",
                ));
            }
            let bound = crate::domains::policy::validate::timeout_bound(&state.ops());
            if let Some(m) = crate::domains::policy::validate::timeout_range_error(t, bound) {
                return Err(crate::domains::policy::validate::timeout_out_of_range(
                    vec![aurora_core::FieldError::new("/ask_timeout_secs", m)],
                    bound,
                ));
            }
            // Range-checked above (60..=604800): the conversion cannot fail.
            i32::try_from(t).ok()
        }
    };
    if req.mode == GrantMode::Custom {
        if allow.is_empty() && ask.is_empty() {
            return Err(invalid(
                "empty_custom",
                "A custom grant needs at least one tool; detach the connection instead.",
            ));
        }
        if allow.iter().any(|t| ask.contains(t)) {
            return Err(invalid(
                "tool_in_both",
                "A tool cannot be both allowed and set to ask.",
            ));
        }
        let known: HashSet<String> = snap
            .as_ref()
            .and_then(|s| s.app(&conn.app_id))
            .map(|a| apps::tools(a).into_iter().map(|t| t.id).collect())
            .unwrap_or_default();
        if allow.iter().chain(&ask).any(|t| !known.contains(t)) {
            return Err(invalid(
                "unknown_tool",
                "A tool is not in the app's catalogue.",
            ));
        }
        // (07 §A tool that always asks) Allowed is never saved for it: it asks, or is blocked.
        if let Some(t) = app_tools
            .iter()
            .find(|t| t.approval.as_deref() == Some("always") && allow.contains(&t.id))
        {
            return Err(tool_always_asks(&t.id));
        }
    }
    // (P5-UX-4, C-980, SEC-131) An organization's account has a limit; no grant above it is
    // written, whichever path asked (levels, custom lists, the bulk route, the journey). The
    // starter grants (`by == None`, written as the system) are the platform's own and unchecked.
    if conn.workspace_id.is_none() && by.is_some() {
        let limit = levels::connection_limit(conn.limit_level.as_deref(), &conn.access);
        if let Some(r) = &role_grant
            && aurora_policy::convert::role_above_limit(
                &levels::role_defs(roles),
                &r.id,
                conn.max_role_id.as_deref(),
            )
        {
            return Err(role_above_limit(&conn, &r.id, roles));
        }
        if levels::exceeds_limit(
            limit,
            req.mode == GrantMode::Full,
            &eff_allow,
            &eff_ask,
            &app_tools,
        ) {
            return Err(ApiError::unprocessable(
                "above_account_limit",
                "This account's limit does not allow that choice.",
            )
            .with_details({
                let mut d = crate::http::who_can::stub(
                    crate::http::who_can::WhoCanRole::OrgAdmin,
                    Some(conn.org_id),
                    None,
                );
                d["limit"] = json!(limit.as_str());
                d
            }));
        }
    }
    // (FIX-084) The previous grant, to tell a narrowing replace from a widening one.
    let previous = if origin.replaces() {
        grants::get_connection_grant(&mut **tx, agent.id, conn.id).await?
    } else {
        None
    };
    let (g, created) = if origin.replaces() {
        let g = grants::upsert_connection_grant(
            &mut **tx,
            agent.workspace_id,
            agent.id,
            conn.id,
            req.mode.as_str(),
            &allow,
            &ask,
            ask_timeout,
            role_grant.as_ref().map(|r| (r.id.as_str(), r.ask_changes)),
            by,
        )
        .await?;
        (g, true)
    } else {
        match grants::insert_connection_grant_if_absent(
            &mut **tx,
            agent.workspace_id,
            agent.id,
            conn.id,
            req.mode.as_str(),
            &allow,
            &ask,
            ask_timeout,
            role_grant.as_ref().map(|r| (r.id.as_str(), r.ask_changes)),
            by,
        )
        .await?
        {
            Some(g) => (g, true),
            None => {
                let g = grants::get_connection_grant(&mut **tx, agent.id, conn.id)
                    .await?
                    .ok_or_else(|| ApiError::not_found("Grant not found."))?;
                (g, false)
            }
        }
    };
    if let Some(p) = &previous
        && narrows(
            p.mode == "full",
            levels::grant_lists(
                GrantMode::parse(&p.mode),
                p.role_id.as_deref(),
                p.ask_changes,
                &p.allow_tools,
                &p.ask_tools,
                &app_tools,
                roles,
            ),
            req.mode == GrantMode::Full,
            &eff_allow,
            &eff_ask,
        )
    {
        // Held requests of this agent that would use the connection were approved or are waiting
        // under the wider grant; they do not survive its narrowing.
        let ended = approvals::abandon_pending_depending_on(
            tx,
            approvals::Dependency::Connection {
                connection_id: conn.id,
                agent_id: Some(agent.id),
            },
        )
        .await?;
        resume::notify_ended(tx, &ended, "access_removed").await?;
    }
    let grant = ConnectionGrant::from(g)
        .restricted(restrictions)
        .resolved(app_entry);
    if !created {
        return Ok(Written {
            grant,
            created,
            event: None,
        });
    }
    compile_connection_grant(
        tx,
        agent.org_id,
        agent.workspace_id,
        grant.id,
        agent.id,
        conn.id,
        &conn.label,
        req.mode,
        &eff_allow,
        &eff_ask,
        ask_timeout,
        role_grant.as_ref().map(|r| r.name.as_str()),
    )
    .await?;
    if conn.workspace_id.is_some() {
        sync_connection_access(tx, conn.id, &conn.app_id, &conn.access).await?;
    }
    credentials::notify_gateway_invalidate(&mut **tx, "agent", agent.id).await?;
    // (P5-UX-17, SEC-132) The agent's open request for this app is resolved by this real change of
    // access, in this transaction: the conversation is told and, if the asking turn has ended,
    // one system turn restarts the agent. Fixed platform text only. A lowered limit gives
    // nothing, so it resolves nothing.
    if origin != Origin::Limit {
        crate::domains::access_requests::service::on_access_given(
            tx,
            state,
            agent,
            &crate::domains::access_requests::service::Given {
                app_id: &conn.app_id,
                account: &conn.label,
                send_only: levels::send_only(&app_tools),
                level: crate::domains::access_requests::service::level_of(
                    req.mode == GrantMode::Full,
                    &eff_allow,
                    &eff_ask,
                    &app_tools,
                ),
            },
        )
        .await?;
    }
    let mut grant_meta = json!({"mode": req.mode.as_str(), "allow_tools": allow,
                                "ask_tools": ask, "ask_timeout_secs": ask_timeout});
    if let Some(r) = &role_grant {
        grant_meta["role_id"] = json!(r.id);
        grant_meta["ask_changes"] = json!(r.ask_changes);
    }
    let ev = event_by(
        actor,
        "grant.create",
        agent,
        with_via(
            origin,
            json!({"connection_id": conn.id, "agent_handle": agent.handle, "grant": grant_meta}),
        ),
    );
    Ok(Written {
        grant,
        created,
        event: Some(ev),
    })
}

/// Whether replacing `old` by (`mode`, `allow`, `ask`) removes access: `full` becoming `custom`,
/// or a custom grant losing a tool (moving a tool between allow and ask keeps it granted).
fn narrows(
    old_full: bool,
    old: (Vec<String>, Vec<String>),
    new_full: bool,
    allow: &[String],
    ask: &[String],
) -> bool {
    match (old_full, new_full) {
        (true, false) => true,
        (_, true) => false,
        (false, false) => old
            .0
            .iter()
            .chain(&old.1)
            .any(|t| !allow.contains(t) && !ask.contains(t)),
    }
}

/// A validated role grant.
struct RoleGrant {
    id: String,
    name: String,
    tools: Vec<String>,
    ask_changes: bool,
}

/// (C-1260) 422 `tool_always_asks`: Allowed is never saved for a tool with `approval: always`.
fn tool_always_asks(tool_id: &str) -> ApiError {
    ApiError::unprocessable(
        "tool_always_asks",
        "A person always decides this: choose Asks you or Blocked.",
    )
    .with_details(json!({"tool_id": tool_id}))
}

/// (C-1261, SEC-203) 422 `above_account_limit` for a role above the organization's role limit.
fn role_above_limit(
    conn: &connections::ConnectionRow,
    role_id: &str,
    roles: &[aurora_registry::manifest::Role],
) -> ApiError {
    let defs = levels::role_defs(roles);
    let limit_role = aurora_policy::convert::role_cap(&defs, conn.max_role_id.as_deref())
        .map(|i| defs[i].id.clone());
    ApiError::unprocessable(
        "above_account_limit",
        "This account's limit does not allow that role.",
    )
    .with_details({
        let mut d = crate::http::who_can::stub(
            crate::http::who_can::WhoCanRole::OrgAdmin,
            Some(conn.org_id),
            None,
        );
        d["limit_role_id"] = json!(limit_role);
        d["role_id"] = json!(role_id);
        d
    })
}

/// (07 §A role grant, other validation) A role grant names a role of the active version, stores
/// only exceptions of its write group, and asks nothing else.
fn validate_role_grant(
    app_id: &str,
    roles: &[aurora_registry::manifest::Role],
    role_id: Option<&str>,
    ask_changes: Option<bool>,
    allow: &[String],
    ask: &[String],
    tools: &[crate::domains::apps::dto::Tool],
) -> Result<RoleGrant, ApiError> {
    let bad = |reason: &str, details: serde_json::Value| {
        let mut d = details;
        d["reason"] = json!(reason);
        ApiError::unprocessable(
            "role_grant_invalid",
            "A role grant names a role, and may keep only changes of that role allowed without asking.",
        )
        .with_details(d)
    };
    if roles.is_empty() {
        return Err(ApiError::unprocessable(
            "roles_not_supported",
            "This app has no roles: choose the tools it may use.",
        )
        .with_details(json!({"app_id": app_id})));
    }
    let Some(role_id) = role_id else {
        return Err(bad("role_missing", json!({})));
    };
    let role = roles.iter().find(|r| r.id == role_id).ok_or_else(|| {
        ApiError::unprocessable("role_unknown", "The app has no such role.")
            .with_details(json!({"role_id": role_id}))
    })?;
    if !ask.is_empty() {
        return Err(bad("ask_tools_not_empty", json!({})));
    }
    for id in allow {
        let ok = tools
            .iter()
            .any(|t| &t.id == id && t.group == "write" && t.approval.as_deref() != Some("always"))
            && role.tools.contains(id);
        if !ok {
            return Err(bad("exception_not_allowed", json!({"tool_id": id})));
        }
    }
    Ok(RoleGrant {
        id: role.id.clone(),
        name: role.name.clone(),
        tools: role.tools.clone(),
        // Missing reads as Ask before changes: the safer of the two.
        ask_changes: ask_changes.unwrap_or(true),
    })
}

/// Remove the connection grant and its derived rules (404 when absent).
pub async fn revoke_connection(
    state: &AppState,
    caller: &Caller,
    agent: &AgentRow,
    connection_id: Uuid,
) -> Result<Uuid, ApiError> {
    let mut tx = audit::begin(state).await?;
    let id = grants::delete_connection_grant(&mut *tx, agent.id, connection_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Grant not found."))?;
    derived_rules::delete_for_source(&mut *tx, "grant", id).await?;
    // (P5-UX-4, C-980) Removing an agent's access recomputes the workspace account's `access`.
    if let Some(conn) = connections::get(&mut *tx, connection_id).await?
        && conn.workspace_id.is_some()
    {
        sync_connection_access(&mut tx, conn.id, &conn.app_id, &conn.access).await?;
    }
    // (FIX-084) Held requests of this agent that would use the connection end with the grant.
    let ended = approvals::abandon_pending_depending_on(
        &mut tx,
        approvals::Dependency::Connection {
            connection_id,
            agent_id: Some(agent.id),
        },
    )
    .await?;
    resume::notify_ended(&mut tx, &ended, "access_removed").await?;
    credentials::notify_gateway_invalidate(&mut *tx, "agent", agent.id).await?;
    let ev = event(
        caller,
        "grant.delete",
        agent,
        json!({"connection_id": connection_id, "agent_handle": agent.handle, "grant": null}),
    );
    audit::commit_critical(tx, &ev).await?;
    Ok(id)
}

/// One agent whose access a lowered limit changes (C-990): what it is now and what it becomes
/// (`to` is a level, `custom`, or `none` when nothing of the grant is left).
#[derive(Debug, Clone)]
pub struct LoweredAgent {
    pub agent_id: Uuid,
    pub agent_name: String,
    /// Filled by [`limit_preview`].
    pub agent_handle: String,
    pub workspace_id: Uuid,
    pub workspace_name: String,
    /// A level, `custom`, or a role's name (a role grant).
    pub from: String,
    pub to: String,
    /// `None` = the grant is removed.
    pub grant: Option<PutConnectionGrant>,
}

fn choice_label(
    full: bool,
    allow: &[String],
    ask: &[String],
    tools: &[crate::domains::apps::dto::Tool],
) -> &'static str {
    match levels::classify(full, allow, ask, tools).choice {
        levels::Choice::Level(l) => l.as_str(),
        levels::Choice::Custom { .. } => "custom",
    }
}

/// The agents of `rows` whose saved access exceeds `limit`, with what each becomes (C-990,
/// SEC-131). Raising a limit lowers nobody: callers only ask for the limit being set.
fn plan_lowering(
    rows: Vec<grants::ConnectionGrantViewRow>,
    limit: levels::Level,
    max_role_id: Option<&str>,
    tools: &[crate::domains::apps::dto::Tool],
    roles: &[aurora_registry::manifest::Role],
) -> Vec<LoweredAgent> {
    rows.into_iter()
        .filter_map(|g| {
            let (from, to, grant) = if g.mode == "role" {
                lower_role(&g, limit, max_role_id, tools, roles)?
            } else {
                let full = g.mode == "full";
                let (nf, allow, ask) =
                    levels::lowered_grant(limit, full, &g.allow_tools, &g.ask_tools, tools)?;
                let from = choice_label(full, &g.allow_tools, &g.ask_tools, tools);
                if allow.is_empty() && ask.is_empty() {
                    (from.to_owned(), "none".to_owned(), None)
                } else {
                    (
                        from.to_owned(),
                        choice_label(nf, &allow, &ask, tools).to_owned(),
                        Some(PutConnectionGrant {
                            mode: GrantMode::Custom,
                            allow_tools: allow,
                            ask_tools: ask,
                            ask_timeout_secs: None,
                            role_id: None,
                            ask_changes: None,
                        }),
                    )
                }
            };
            Some(LoweredAgent {
                agent_id: g.agent_id,
                agent_name: g.agent_name,
                agent_handle: String::new(),
                workspace_id: g.workspace_id,
                workspace_name: g.workspace_name,
                from,
                to,
                grant,
            })
        })
        .collect()
}

/// (C-1261, SEC-203) A role grant under a lowered limit: a role above the maximum becomes the
/// widest role not above it (its exceptions cut to what that role lists); a choice above the
/// level limit becomes Ask before changes, and when the role still has a change under `read`,
/// a custom grant of the read tools. `None` when the grant fits. A role the version no longer
/// has compiles to nothing, so there is nothing to lower and it is never replaced by another.
fn lower_role(
    g: &grants::ConnectionGrantViewRow,
    limit: levels::Level,
    max_role_id: Option<&str>,
    tools: &[crate::domains::apps::dto::Tool],
    roles: &[aurora_registry::manifest::Role],
) -> Option<(String, String, Option<PutConnectionGrant>)> {
    let defs = levels::role_defs(roles);
    let infos = levels::tool_infos(tools);
    let role = roles
        .iter()
        .find(|r| Some(r.id.as_str()) == g.role_id.as_deref())?;
    let mut to = role;
    let mut exceptions = g.allow_tools.clone();
    let mut ask_changes = g.ask_changes.unwrap_or(true);
    let mut changed = false;
    if let Some((id, kept)) =
        aurora_policy::convert::lower_role_grant(&defs, &role.id, &exceptions, max_role_id, &infos)
    {
        to = roles.iter().find(|r| r.id == id)?;
        exceptions = kept;
        changed = true;
    }
    let compile = |role: &aurora_registry::manifest::Role, ask_changes: bool, exc: &[String]| {
        aurora_policy::convert::compile_role(&role.tools, ask_changes, exc, &infos)
    };
    let (mut allow, mut ask) = compile(to, ask_changes, &exceptions);
    let mut custom = false;
    if levels::exceeds_limit(limit, false, &allow, &ask, tools) {
        changed = true;
        if ask_changes {
            // Already asking: only `read` can still be exceeded, by a role's change tools.
        } else {
            ask_changes = true;
            (allow, ask) = compile(to, ask_changes, &exceptions);
        }
        if levels::exceeds_limit(limit, false, &allow, &ask, tools) {
            let (_, a, k) = levels::lowered_grant(limit, false, &allow, &ask, tools)?;
            (allow, ask, custom) = (a, k, true);
        }
    }
    if !changed {
        return None;
    }
    if custom {
        let grant = (!(allow.is_empty() && ask.is_empty())).then_some(PutConnectionGrant {
            mode: GrantMode::Custom,
            allow_tools: allow,
            ask_tools: ask,
            ask_timeout_secs: None,
            role_id: None,
            ask_changes: None,
        });
        let to = if grant.is_some() { "custom" } else { "none" };
        return Some((role.name.clone(), to.to_owned(), grant));
    }
    Some((
        role.name.clone(),
        to.name.clone(),
        Some(PutConnectionGrant {
            mode: GrantMode::Role,
            allow_tools: exceptions,
            ask_tools: Vec::new(),
            ask_timeout_secs: None,
            role_id: Some(to.id.clone()),
            ask_changes: Some(ask_changes),
        }),
    ))
}

async fn app_tools_and_roles(
    tx_or_pool: &mut sqlx::PgConnection,
    app_id: &str,
) -> Result<
    (
        Vec<crate::domains::apps::dto::Tool>,
        Vec<aurora_registry::manifest::Role>,
    ),
    ApiError,
> {
    let snap = crate::domains::plugins::registry::active_typed_on(tx_or_pool).await?;
    let entry = snap.as_ref().and_then(|s| s.app(app_id));
    Ok((
        entry.map(apps::tools).unwrap_or_default(),
        entry.map(|a| a.roles.clone()).unwrap_or_default(),
    ))
}

/// (C-1261) The role limit of an organization's account must name a role of the app's active
/// version (`422 roles_not_supported` / `role_unknown`).
pub async fn check_max_role(
    state: &AppState,
    conn: &connections::ConnectionRow,
    role_id: &str,
) -> Result<(), ApiError> {
    let snap = apps::snapshot(state).await?;
    let roles = snap
        .as_ref()
        .and_then(|s| s.app(&conn.app_id))
        .map(|a| a.roles.as_slice())
        .unwrap_or_default();
    if roles.is_empty() {
        return Err(
            ApiError::unprocessable("roles_not_supported", "This app has no roles.")
                .with_details(json!({"app_id": conn.app_id})),
        );
    }
    if !roles.iter().any(|r| r.id == role_id) {
        return Err(
            ApiError::unprocessable("role_unknown", "The app has no such role.")
                .with_details(json!({"role_id": role_id})),
        );
    }
    Ok(())
}

/// `GET /connections/{id}/limit-preview?limit=`: who a lower limit would change (C-990). Reads
/// only; nothing is written.
pub async fn limit_preview(
    state: &AppState,
    conn: &connections::ConnectionRow,
    limit: levels::Level,
    max_role_id: Option<&str>,
) -> Result<Vec<LoweredAgent>, ApiError> {
    let mut c = state.pool.acquire().await.map_err(DbError::from)?;
    let (tools, roles) = app_tools_and_roles(&mut c, &conn.app_id).await?;
    let rows = grants::list_views_for_connection(&mut *c, conn.id).await?;
    let mut plan = plan_lowering(rows, limit, max_role_id, &tools, &roles);
    for l in &mut plan {
        if let Some(a) = agents::get(&mut *c, l.agent_id).await? {
            l.agent_handle = a.handle;
        }
    }
    Ok(plan)
}

/// Sets an organization account's limit and lowers every agent's access above it, in the
/// caller's transaction (C-990, SEC-131). Raising changes no agent. Returns the audit rows of
/// the grants it changed (`via: "limit"`) for the caller to commit with the limit's own row.
pub async fn set_limit_in_tx(
    tx: &mut audit::Tx,
    state: &AppState,
    caller: &Caller,
    conn: &connections::ConnectionRow,
    limit: levels::Level,
    max_role_id: Option<&str>,
) -> Result<Vec<AuditEvent>, ApiError> {
    connections::lock_for_update(&mut **tx, conn.id).await?;
    connections::set_limit(&mut **tx, conn.id, limit.as_str(), max_role_id).await?;
    let (tools, roles) = app_tools_and_roles(tx, &conn.app_id).await?;
    let rows = grants::list_views_for_connection(&mut **tx, conn.id).await?;
    // Each agent lowered below revokes for itself: every conversation first, once.
    approvals::lock_connection_revocations(tx, &[conn.id]).await?;
    let mut events = Vec::new();
    for l in plan_lowering(rows, limit, max_role_id, &tools, &roles) {
        let agent = agents::get(&mut **tx, l.agent_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Agent not found."))?;
        match l.grant {
            Some(g) => {
                let w = write_connection_grant(
                    tx,
                    state,
                    &agent,
                    conn.id,
                    g,
                    Origin::Limit,
                    AuditActor::from_caller(caller),
                    Some(caller.user_id),
                )
                .await?;
                events.extend(w.event);
                grants::mark_lowered_by_limit(&mut **tx, agent.id, conn.id, conn.org_id).await?;
            }
            None => {
                let id = grants::delete_connection_grant(&mut **tx, agent.id, conn.id)
                    .await?
                    .ok_or_else(|| ApiError::not_found("Grant not found."))?;
                derived_rules::delete_for_source(&mut **tx, "grant", id).await?;
                let ended = approvals::abandon_pending_depending_on(
                    tx,
                    approvals::Dependency::Connection {
                        connection_id: conn.id,
                        agent_id: Some(agent.id),
                    },
                )
                .await?;
                resume::notify_ended(tx, &ended, "access_removed").await?;
                credentials::notify_gateway_invalidate(&mut **tx, "agent", agent.id).await?;
                events.push(event(
                    caller,
                    "grant.delete",
                    &agent,
                    json!({"connection_id": conn.id, "agent_handle": agent.handle,
                           "grant": null, "via": "limit"}),
                ));
            }
        }
    }
    Ok(events)
}
