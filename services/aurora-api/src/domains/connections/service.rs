use super::dto::*;
use crate::app::AppState;
use crate::domains::approvals::resume;
use crate::domains::grants::levels;
use crate::domains::plugins::registry;
use crate::http::auth::{Caller, require_own};
use crate::http::pagination::{Page, Pagination};
use aurora_core::ApiError;
use aurora_db::repo::approvals;
use aurora_db::repo::channel_presences::BackingPresence;
use aurora_db::repo::connections::{self as repo, ConnectionRow};
use aurora_db::repo::credentials;
use aurora_secrets::{Purpose, SealContext, SecretRef, ValueSource};
use std::collections::HashMap;
use uuid::Uuid;

const LABEL_MAX: usize = 120;

/// Read access to a connection's scope (404 when invisible).
pub async fn visible(
    caller: &Caller,
    state: &AppState,
    id: Uuid,
) -> Result<(ConnectionRow, Access), ApiError> {
    let row = repo::get(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Connection not found."))?;
    let access = match row.workspace_id {
        Some(ws) => Access::Workspace(caller.workspace(state, ws).await?),
        None => {
            let org = caller.org(state, row.org_id).await?;
            // org-scope metadata is also readable by `can_own` workspace owners (I-27 amendment)
            let can_read = org.role.is_admin()
                || aurora_db::authz::owns_any_workspace(&state.pool, caller.user_id, row.org_id)
                    .await?;
            Access::Org {
                auth: org,
                can_read,
            }
        }
    };
    Ok((row, access))
}

pub enum Access {
    Workspace(aurora_db::authz::WorkspaceAuth),
    Org {
        auth: crate::http::auth::OrgAuth,
        /// Owner/admin, or `can_own` on some workspace of the org.
        can_read: bool,
    },
}

impl Access {
    /// `can_own` (workspace) or owner/admin (organization).
    pub fn require_write(&self) -> Result<(), ApiError> {
        match self {
            Self::Workspace(a) => require_own(a),
            Self::Org { auth, .. } => auth.require_admin(),
        }
    }

    /// Metadata read: `can_own` (workspace); organization scope also admits a `can_own`
    /// workspace owner of the org (so org connections can be granted to their agents).
    pub fn require_read(&self) -> Result<(), ApiError> {
        match self {
            Self::Workspace(a) => require_own(a),
            Self::Org { can_read: true, .. } => Ok(()),
            Self::Org { auth, .. } => auth.require_admin(),
        }
    }
}

pub async fn list(
    state: &AppState,
    caller: &Caller,
    org: Uuid,
    ws: Option<Uuid>,
    q: &ListQuery,
) -> Result<Page<Connection>, ApiError> {
    let p = Pagination::new(q.limit, q.cursor.as_deref())?;
    if let Some(s) = &q.status
        && !matches!(
            s.as_str(),
            "active" | "reauth_required" | "disabled" | "orphaned"
        )
    {
        return Err(ApiError::invalid_field(
            "Invalid status.",
            "/status",
            "unknown status",
        ));
    }
    let rows = repo::list_scope(
        &state.pool,
        org,
        ws,
        q.app_id.as_deref(),
        q.status.as_deref(),
        p.after_key(),
        p.fetch(),
    )
    .await?;
    let snap = registry::active_typed(state).await?;
    let page = Page::from_rows(rows, p.limit, |r| (r.created_at, r.id));
    let mut page = page.map(|r| Connection::new(r, snap.as_ref()));
    fill_backing(state, caller, org, &mut page.items).await?;
    Ok(page)
}

pub async fn view(
    state: &AppState,
    caller: &Caller,
    row: ConnectionRow,
) -> Result<Connection, ApiError> {
    let snap = registry::active_typed(state).await?;
    let org = row.org_id;
    let mut out = [Connection::new(row, snap.as_ref())];
    fill_backing(state, caller, org, &mut out).await?;
    let [out] = out;
    Ok(out)
}

/// (C-1187) The presences each connection backs, as far as the caller may see their agents.
async fn fill_backing(
    state: &AppState,
    caller: &Caller,
    org: Uuid,
    items: &mut [Connection],
) -> Result<(), ApiError> {
    if items.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = items.iter().map(|c| c.id).collect();
    for p in visible_backing(state, caller, org, &ids).await? {
        if let Some(c) = items.iter_mut().find(|c| c.id == p.connection_id) {
            c.backs_presences.push(p.into());
        }
    }
    Ok(())
}

/// The presences backed by `connections` (of `org`) whose agent the caller may see: those of a
/// workspace the caller has access to; all of them for the organization's owners and admins, who
/// administer every agent and its accounts. An organization account's list must not name the
/// agents of other people's workspaces.
pub async fn visible_backing(
    state: &AppState,
    caller: &Caller,
    org: Uuid,
    connections: &[Uuid],
) -> Result<Vec<BackingPresence>, ApiError> {
    let all = aurora_db::repo::channel_presences::backed_by(&state.pool, connections).await?;
    if all.is_empty()
        || caller
            .org(state, org)
            .await
            .is_ok_and(|a| a.role.is_admin())
    {
        return Ok(all);
    }
    let mut seen: HashMap<Uuid, bool> = HashMap::new();
    let mut out = Vec::with_capacity(all.len());
    for p in all {
        let visible = match seen.get(&p.workspace_id) {
            Some(v) => *v,
            None => {
                let v = caller.workspace(state, p.workspace_id).await.is_ok();
                seen.insert(p.workspace_id, v);
                v
            }
        };
        if visible {
            out.push(p);
        }
    }
    Ok(out)
}

/// Security-critical audit event of a connection change (RFE-008), committed with the change.
fn event(
    caller: &Caller,
    action: &str,
    row: &ConnectionRow,
    extra: serde_json::Value,
) -> crate::audit::AuditEvent {
    use crate::audit::AuditEvent;
    let mut ev = AuditEvent::by(caller, action)
        .org(row.org_id)
        .target("connection", row.id)
        .metadata(serde_json::json!({
            "app_id": row.app_id, "package_id": row.package_id, "label": row.label,
            "scope": if row.workspace_id.is_some() { "workspace" } else { "organization" },
            "extra": extra,
        }));
    if let Some(ws) = row.workspace_id {
        ev = ev.workspace(ws);
    }
    ev
}

pub async fn patch(
    state: &AppState,
    caller: &Caller,
    row: &ConnectionRow,
    req: &PatchConnectionRequest,
) -> Result<ConnectionRow, ApiError> {
    if let Some(l) = &req.label
        && let Err(e) = aurora_core::names::clean(l, LABEL_MAX)
    {
        return Err(ApiError::invalid_field(
            "Invalid label.",
            "/label",
            e.to_string(),
        ));
    }
    let status = match req.status.as_deref() {
        None => None,
        Some(s @ ("active" | "disabled")) => {
            // The instance is gone and the binding with it: re-enabling would make this look like
            // a `default_host` connection (D-74). Connect again instead.
            if s == "active" && row.status_reason.as_deref() == Some("instance_deleted") {
                return Err(ApiError::conflict(
                    "instance_deleted",
                    "The app instance of this connection was deleted. Connect again.",
                ));
            }
            if row.status != s && !matches!(row.status.as_str(), "active" | "disabled") {
                return Err(ApiError::conflict(
                    "invalid_state",
                    "Only active and disabled connections can be switched.",
                ));
            }
            (row.status != s).then_some(s)
        }
        Some(_) => {
            return Err(ApiError::invalid_field(
                "Invalid status.",
                "/status",
                "must be active or disabled",
            ));
        }
    };
    let access = match req.access.as_deref() {
        None => None,
        Some(a @ ("read" | "write")) => (row.access != a).then_some(a),
        Some(_) => {
            return Err(ApiError::invalid_field(
                "Invalid access.",
                "/access",
                "must be read or write",
            ));
        }
    };
    // (P5-UX-11, C-990, SEC-131) An organization's account has a limit, not an access of its own:
    // `access` from an API caller maps to a limit, and a limit change lowers the agents above it.
    let current_limit = levels::connection_limit(row.limit_level.as_deref(), &row.access);
    let new_limit: Option<levels::Level> = if row.workspace_id.is_some() {
        if req.limit.is_some() {
            return Err(ApiError::invalid_field(
                "Invalid limit.",
                "/limit",
                "only an organization's account has a limit",
            ));
        }
        None
    } else {
        match (req.limit, req.access.as_deref()) {
            (Some(_), Some(_)) => {
                return Err(ApiError::invalid_field(
                    "Invalid limit.",
                    "/access",
                    "follows the limit; send one of them",
                ));
            }
            (Some(l), None) => Some(l),
            (None, Some(a)) => Some(levels::limit_from_access(a)),
            (None, None) => None,
        }
        .filter(|l| *l != current_limit)
    };
    // (P6-GL2-4A, C-1261, SEC-203) The role limit of an organization's account.
    let new_max_role: Option<Option<String>> = match &req.max_role_id {
        None => None,
        Some(v) => {
            if row.workspace_id.is_some() {
                return Err(ApiError::invalid_field(
                    "Invalid role limit.",
                    "/max_role_id",
                    "only an organization's account has a limit",
                ));
            }
            if let Some(m) = v {
                crate::domains::grants::service::check_max_role(state, row, m).await?;
            }
            (v != &row.max_role_id).then(|| v.clone())
        }
    };
    if new_limit == Some(levels::Level::Act) {
        let snap = registry::active_typed(state).await?;
        if snap
            .as_ref()
            .and_then(|s| s.app(&row.app_id))
            .is_none_or(|a| a.grants.custom_only)
        {
            return Err(ApiError::unprocessable(
                "full_grant_forbidden",
                "This app only allows custom access: choose Read only or Ask before changes.",
            )
            .with_details(serde_json::json!({"app_id": row.app_id})));
        }
    }
    // The limit writes `access` itself; the plain `access` update is for a workspace's account.
    let access = if row.workspace_id.is_none() {
        None
    } else {
        access
    };
    let scopes: Option<&[String]> = match &req.scopes {
        None => None,
        Some(s) => {
            let snap = registry::active_typed(state).await?;
            let declared: Vec<&str> = snap
                .as_ref()
                .and_then(|sn| sn.app(&row.app_id))
                .and_then(|a| {
                    a.connect
                        .iter()
                        .find(|c| Some(c.id()) == row.connect_method.as_deref())
                })
                .filter(|c| matches!(c, aurora_registry::manifest::Connect::Fields(_)))
                .map(|c| {
                    c.declared_scopes()
                        .iter()
                        .map(|d| d.scope.as_str())
                        .collect()
                })
                .unwrap_or_default();
            if declared.is_empty() || s.iter().any(|x| !declared.contains(&x.as_str())) {
                return Err(ApiError::invalid_field(
                    "Invalid scopes.",
                    "/scopes",
                    "only the declared scopes of a token connection can be edited",
                ));
            }
            Some(s.as_slice())
        }
    };
    let label = req.label.as_deref().map(str::trim);
    let action = match req.status.as_deref() {
        Some("disabled") if row.status != "disabled" => "connection.disable",
        Some("active") if row.status != "active" => "connection.enable",
        _ => "connection.update",
    };
    let mut tx = crate::audit::begin(state).await?;
    repo::update(&mut *tx, row.id, label, status, access, scopes).await?;
    let lowered_events = if new_limit.is_some() || new_max_role.is_some() {
        let max_role = new_max_role
            .as_ref()
            .map_or(row.max_role_id.as_deref(), |m| m.as_deref());
        crate::domains::grants::service::set_limit_in_tx(
            &mut tx,
            state,
            caller,
            row,
            new_limit.unwrap_or(current_limit),
            max_role,
        )
        .await?
    } else {
        Vec::new()
    };
    if status == Some("disabled") {
        // (FIX-084) A held request that would use this credential must not be released.
        let ended = approvals::abandon_pending_depending_on(
            &mut tx,
            approvals::Dependency::Connection {
                connection_id: row.id,
                agent_id: None,
            },
        )
        .await?;
        resume::notify_ended(&mut tx, &ended, "access_removed").await?;
    }
    credentials::notify_gateway_invalidate(&mut *tx, "connection", row.id).await?;
    let updated = repo::get(&mut *tx, row.id)
        .await?
        .ok_or_else(|| ApiError::not_found("Connection not found."))?;
    let ev = event(
        caller,
        action,
        &updated,
        serde_json::json!({"from_status": row.status, "from_access": row.access, "to_access": access,
            "scopes_edited": scopes.is_some(),
            "from_limit": new_limit.map(|_| current_limit.as_str()),
            "to_limit": new_limit.map(levels::Level::as_str),
            "from_max_role_id": new_max_role.as_ref().map(|_| row.max_role_id.clone()),
            "to_max_role_id": new_max_role,
            "agents_lowered": lowered_events.len()}),
    );
    let mut events = vec![ev];
    events.extend(lowered_events);
    crate::audit::commit_critical_many(tx, &events).await?;
    Ok(updated)
}

/// Delete the connection (and connections derived from it) with its blocklist and grant
/// derived rules, then invalidate gateways. Returns the number of agents affected.
pub async fn delete(
    state: &AppState,
    caller: &Caller,
    row: &ConnectionRow,
) -> Result<usize, ApiError> {
    let mut tx = crate::audit::begin(state).await?;
    let ids = repo::with_children(&mut tx, row.id).await?;
    // (C-1185) A connection an issue-tracker presence points at stays: detaching it is the way.
    // The row locks serialize with an attach that is about to point at one.
    for id in &ids {
        repo::lock_for_update(&mut *tx, *id).await?;
    }
    if let Some(p) = aurora_db::repo::channel_presences::backed_by(&mut *tx, &ids)
        .await?
        .into_iter()
        .next()
    {
        return Err(ApiError::conflict(
            "connection_in_use",
            format!(
                "{} is connected to {} with this account: disconnect it there first.",
                aurora_core::sanitize::label(&p.agent_name),
                aurora_core::sanitize::label(&p.integration_label)
            ),
        )
        .with_details(serde_json::json!({
            "agent": {"id": p.agent_id, "name": p.agent_name},
            "integration_label": p.integration_label,
        })));
    }
    let agents = repo::granted_agents(&mut tx, &ids).await?;
    repo::delete_derived_rules(&mut tx, &ids).await?;
    let refs = repo::credential_refs(&mut tx, &ids).await?;
    repo::delete_many(&mut tx, &ids).await?;
    approvals::lock_connection_revocations(&mut tx, &ids).await?;
    for id in &ids {
        // (FIX-084) Held requests that would use the deleted credential must not be released.
        let ended = approvals::abandon_pending_depending_on(
            &mut tx,
            approvals::Dependency::Connection {
                connection_id: *id,
                agent_id: None,
            },
        )
        .await?;
        resume::notify_ended(&mut tx, &ended, "access_removed").await?;
    }
    for id in &ids {
        credentials::notify_gateway_invalidate(&mut *tx, "connection", *id).await?;
    }
    for a in &agents {
        credentials::notify_gateway_invalidate(&mut *tx, "agent", *a).await?;
    }
    let ev = event(
        caller,
        "connection.delete",
        row,
        serde_json::json!({"agents_affected": agents.len()}),
    );
    crate::audit::commit_critical(tx, &ev).await?;
    for (id, org, ws, r) in refs {
        if let Ok(sref) = r.parse::<SecretRef>() {
            let ctx = SealContext {
                purpose: Purpose::ConnectionCredentials,
                owner_id: id,
                org_id: org,
                workspace_id: ws,
            };
            if let Err(e) = state.vault.discard(&ctx, &sref, ValueSource::Managed).await {
                tracing::warn!(error = %e, "discarding connection credentials failed");
            }
        }
    }
    Ok(agents.len())
}
