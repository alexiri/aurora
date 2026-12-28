//! Directory groups service (P4-GRP-1, D-130, D-131, D-156, SEC-71). Every write is one
//! transaction with its security-critical audit row and its invalidation notifications.
//! Nothing here decides access: roles come from `aurora_db::authz`.
use super::dto::*;
use crate::app::AppState;
use crate::audit::{self, AuditEvent};
use crate::http::auth::Caller;
use aurora_core::ApiError;
use aurora_db::DbError;
use aurora_db::authz;
use aurora_db::repo::groups::{
    self as repo, GROUP_BINDINGS_PER_GROUP, GROUP_DESCRIPTION_MAX, GROUP_MEMBERS_MAX,
    GROUP_NAME_MAX, GROUPS_PER_ORG, GROUPS_PER_USER, GroupRow,
};
use serde_json::json;
use std::collections::BTreeSet;
use uuid::Uuid;

pub fn event(c: &Caller, action: &str) -> AuditEvent {
    AuditEvent::by(c, action)
}

fn bad(path: &str, msg: &str) -> ApiError {
    ApiError::invalid_field("Invalid request.", path, msg)
}

pub fn managed_by_idp() -> ApiError {
    ApiError::conflict(
        "managed_by_idp",
        "Members of this group come from your sign-in provider and cannot be edited here.",
    )
}

pub fn managed_by_scim() -> ApiError {
    ApiError::conflict(
        "group_managed_by_scim",
        "This group is managed by your directory (SCIM).",
    )
}

pub fn stale() -> ApiError {
    ApiError::conflict("stale_revision", "The group changed since you loaded it.")
}

pub fn group_not_found() -> ApiError {
    ApiError::not_found("Group not found.")
}

/// Trimmed name, 1-80 chars, no control or invisible formatting characters
/// (`aurora_core::names`, FIX-181 F6).
pub fn validate_name(path: &str, s: &str) -> Result<String, ApiError> {
    aurora_core::names::clean(s, GROUP_NAME_MAX).map_err(|e| bad(path, &e.to_string()))
}

fn validate_description(s: &str) -> Result<Option<String>, ApiError> {
    let t = s.trim();
    if t.chars().count() > GROUP_DESCRIPTION_MAX {
        return Err(bad("/description", "must be at most 280 characters"));
    }
    if t.chars().any(|c| c.is_control() && c != '\n') {
        return Err(bad("/description", "must not contain control characters"));
    }
    Ok((!t.is_empty()).then(|| t.to_owned()))
}

/// `admin` | `member`; `owner` and anything else is 422 `group_org_role_invalid` (SEC-71).
pub fn validate_org_role(s: &str) -> Result<&'static str, ApiError> {
    match s {
        "admin" => Ok("admin"),
        "member" => Ok("member"),
        _ => Err(ApiError::unprocessable(
            "group_org_role_invalid",
            "A group can map to the organization role `admin` or `member`, never `owner`.",
        )),
    }
}

fn limit(code: &str, msg: &str) -> ApiError {
    ApiError::unprocessable(code, msg)
}

/// The group, readable by the caller's org: 404 for a group of another org or an org the caller
/// is not an active member of (the existence of a group is not disclosed).
pub async fn load(
    s: &AppState,
    c: &Caller,
    id: Uuid,
) -> Result<(GroupRow, crate::http::auth::OrgAuth), ApiError> {
    let g = repo::get(&s.pool, id).await?.ok_or_else(group_not_found)?;
    // A workspace key is 403 on organization routes; an outsider gets 404 (no disclosure).
    let auth = c.org(s, g.org_id).await.map_err(|e| {
        if e.status() == axum::http::StatusCode::FORBIDDEN {
            e
        } else {
            group_not_found()
        }
    })?;
    Ok((g, auth))
}

/// Org `owner`/`admin`, 404 otherwise for outsiders and 403 for plain members.
pub async fn load_admin(s: &AppState, c: &Caller, id: Uuid) -> Result<GroupRow, ApiError> {
    let (g, auth) = load(s, c, id).await?;
    auth.require_admin()?;
    Ok(g)
}

fn scim_delete_blocked(settings: &serde_json::Value) -> bool {
    settings
        .pointer("/scim/enabled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

// ---- groups ----

pub async fn create(
    s: &AppState,
    c: &Caller,
    org: Uuid,
    req: CreateGroupRequest,
) -> Result<Group, ApiError> {
    c.org(s, org).await?.require_admin()?;
    let name = validate_name("/name", &req.name)?;
    let description = match req.description.as_deref() {
        Some(d) => validate_description(d)?,
        None => None,
    };
    let org_role = req.org_role.as_deref().map(validate_org_role).transpose()?;
    let source = req.source.as_deref().unwrap_or("manual");
    let link: Option<(String, String)> = match source {
        "manual" => {
            if req.idp_provider.is_some() || req.idp_value.is_some() {
                return Err(bad(
                    "/source",
                    "idp_provider and idp_value need source `idp`",
                ));
            }
            None
        }
        "idp" => {
            let provider = req
                .idp_provider
                .as_deref()
                .ok_or_else(|| bad("/idp_provider", "required for an IdP-linked group"))?;
            let value = req
                .idp_value
                .as_deref()
                .ok_or_else(|| bad("/idp_value", "required for an IdP-linked group"))?;
            if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
                return Err(bad("/idp_value", "must be 1 to 256 characters"));
            }
            let configured = s
                .auth()
                .auth
                .oidc_providers
                .iter()
                .any(|p| p.id == provider && p.group_claim.is_some());
            if !configured {
                return Err(ApiError::unprocessable(
                    "idp_provider_not_configured",
                    "That sign-in provider has no group_claim configured.",
                ));
            }
            Some((provider.to_owned(), value.to_owned()))
        }
        _ => return Err(bad("/source", "must be `manual` or `idp`")),
    };

    let id = Uuid::now_v7();
    let mut tx = audit::begin(s).await?;
    repo::lock_org(&mut tx, org).await?;
    if repo::count_in_org(&mut *tx, org).await? >= GROUPS_PER_ORG {
        return Err(limit(
            "group_limit_reached",
            "This organization has reached its group limit.",
        ));
    }
    repo::insert(
        &mut tx,
        id,
        org,
        &name,
        description.as_deref(),
        source,
        link.as_ref().map(|(p, v)| (p.as_str(), v.as_str())),
        None,
        org_role,
        Some(c.user_id),
    )
    .await
    .map_err(name_or_link_taken)?;
    let ev = event(c, "group.create")
        .org(org)
        .target("group", id)
        .metadata(json!({
            "name": name, "source": source, "org_role": org_role,
            "idp_provider": link.as_ref().map(|l| &l.0),
            "idp_value": link.as_ref().map(|l| &l.1),
        }));
    // Read before the commit: a committed change is not answered with an error.
    let row = repo::get(&mut *tx, id).await?.ok_or_else(group_not_found)?;
    audit::commit_critical(tx, &ev).await?;
    Ok(row.into())
}

fn name_or_link_taken(e: DbError) -> ApiError {
    match e.constraint() {
        Some("groups_idp_link_uq") => ApiError::conflict(
            "group_idp_link_taken",
            "Another group already mirrors that claim value.",
        ),
        _ if matches!(e, DbError::UniqueViolation { .. }) => {
            ApiError::conflict("group_name_taken", "A group with that name already exists.")
        }
        _ => e.into(),
    }
}

pub async fn patch(
    s: &AppState,
    c: &Caller,
    id: Uuid,
    if_match: Option<i64>,
    req: PatchGroupRequest,
) -> Result<Group, ApiError> {
    let g = load_admin(s, c, id).await?;
    let name = req
        .name
        .as_deref()
        .map(|n| validate_name("/name", n))
        .transpose()?;
    if name.is_some() && g.source == "scim" {
        return Err(managed_by_scim());
    }
    let description = match &req.description {
        Some(Some(d)) => Some(validate_description(d)?),
        Some(None) => Some(None),
        None => None,
    };
    let org_role: Option<Option<&'static str>> = match &req.org_role {
        Some(Some(r)) => Some(Some(validate_org_role(r)?)),
        Some(None) => Some(None),
        None => None,
    };
    let seen = req.revision.or(if_match);
    let mut tx = audit::begin(s).await?;
    // (FIX-083) The org lock first, always before the group row lock — the order the sign-in
    // sync and every SCIM writer use — so a sign-in inserting this group's membership cannot
    // race a mapping change into a foreign-key failure.
    repo::lock_org(&mut tx, g.org_id).await?;
    let cur = repo::lock(&mut tx, id).await?.ok_or_else(group_not_found)?;
    if seen.is_some_and(|r| r != cur.revision) {
        return Err(stale());
    }
    let revision = cur.revision;
    repo::update(
        &mut tx,
        id,
        revision,
        name.as_deref(),
        description.as_ref().map(|d| d.as_deref()),
        org_role,
    )
    .await
    .map_err(name_or_link_taken)?
    .ok_or_else(stale)?;
    let mut change = serde_json::Map::new();
    if let Some(n) = &name
        && *n != cur.name
    {
        change.insert("name".into(), json!(format!("{} → {n}", cur.name)));
    }
    let mapping_changed = org_role.is_some_and(|r| r.map(str::to_owned) != cur.org_role);
    if mapping_changed {
        change.insert(
            "org_role".into(),
            json!(format!(
                "{} → {}",
                cur.org_role.as_deref().unwrap_or("none"),
                org_role.flatten().unwrap_or("none")
            )),
        );
    }
    if description.is_some() {
        change.insert("description".into(), json!(true));
    }
    if mapping_changed {
        repo::notify_org_changed(&mut tx, g.org_id).await?;
    }
    let ev = event(c, "group.update")
        .org(g.org_id)
        .target("group", id)
        .metadata(json!({ "change": change }));
    let row = repo::get(&mut *tx, id).await?.ok_or_else(group_not_found)?;
    audit::commit_critical(tx, &ev).await?;
    Ok(row.into())
}

/// The gateway invalidation set of a deleted group (SEC-71: a removal is effective for the
/// next request, not after `IDENTITY_TTL`), shared by the dashboard delete and SCIM's
/// `DELETE /Groups/{id}` (FIX-062). Call inside the deleting transaction (the NOTIFYs are
/// delivered on commit) with what the group had before the delete: its bound `workspaces`,
/// its `members` (scope `user` each, or one `org` scope above 200) and whether it carried
/// an `org_role` mapping (scope `org`). Rules naming the group are never rewritten: its dead
/// id is simply in no principal set once every cached identity that carried it is dropped.
pub async fn notify_group_deleted(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    workspaces: &[Uuid],
    members: &[Uuid],
    had_org_role: bool,
) -> Result<(), DbError> {
    repo::notify_workspaces_changed(&mut *conn, org, workspaces).await?;
    if had_org_role {
        repo::notify_org_changed(&mut *conn, org).await?;
    }
    if members.len() > 200 {
        aurora_db::repo::credentials::notify_gateway_invalidate(&mut *conn, "org", org).await?;
    } else {
        for m in members {
            repo::notify_member_changed(&mut *conn, org, *m).await?;
        }
    }
    Ok(())
}

pub async fn delete(s: &AppState, c: &Caller, id: Uuid) -> Result<(), ApiError> {
    let g = load_admin(s, c, id).await?;
    if g.source == "scim" {
        let settings: serde_json::Value =
            sqlx::query_scalar("SELECT settings FROM organizations WHERE id = $1")
                .bind(g.org_id)
                .fetch_one(&s.pool)
                .await
                .map_err(DbError::from)?;
        if scim_delete_blocked(&settings) {
            return Err(managed_by_scim());
        }
    }
    let mut tx = audit::begin(s).await?;
    // (FIX-083) Org lock before the group lock, like every other group writer.
    repo::lock_org(&mut tx, g.org_id).await?;
    repo::lock(&mut tx, id).await?.ok_or_else(group_not_found)?;
    let workspaces = repo::bound_workspaces(&mut *tx, id).await?;
    let members = repo::member_ids(&mut *tx, id).await?;
    repo::delete(&mut tx, id).await?;
    notify_group_deleted(
        &mut tx,
        g.org_id,
        &workspaces,
        &members,
        g.org_role.is_some(),
    )
    .await?;
    let ev = event(c, "group.delete")
        .org(g.org_id)
        .target("group", id)
        .metadata(json!({
            "name": g.name, "source": g.source,
            "members": members.len(), "workspaces": workspaces.len(),
        }));
    audit::commit_critical(tx, &ev).await?;
    Ok(())
}

// ---- membership ----

fn member_edit_allowed(g: &GroupRow) -> Result<(), ApiError> {
    match g.source.as_str() {
        "manual" => Ok(()),
        "idp" => Err(managed_by_idp()),
        _ => Err(managed_by_scim()),
    }
}

/// Add `users` and remove `remove` in one transaction, one audit row per change. Returns what
/// actually changed. A user who is not a member of the group's org is 422 `not_an_org_member`
/// (a group never creates a membership).
pub async fn change_members(
    s: &AppState,
    c: &Caller,
    id: Uuid,
    add: &[Uuid],
    remove: &[Uuid],
) -> Result<MembersBatchResult, ApiError> {
    let g = load_admin(s, c, id).await?;
    member_edit_allowed(&g)?;
    let mut tx = audit::begin(s).await?;
    // The per-user cap spans groups: serialize on the org (the lock SCIM and the IdP sync use),
    // always before the group row lock.
    repo::lock_org(&mut tx, g.org_id).await?;
    let g = repo::lock(&mut tx, id).await?.ok_or_else(group_not_found)?;
    let mut evs = Vec::new();
    let mut result = MembersBatchResult {
        added: vec![],
        removed: vec![],
    };
    let mut count = repo::member_count(&mut *tx, id).await?;
    let add: BTreeSet<Uuid> = add.iter().copied().collect();
    let remove: BTreeSet<Uuid> = remove.iter().copied().collect();
    // (FIX-234 review, C-1160/C-1161) A group ALREADY bound to workspaces hands its bindings to
    // everyone added here, so the same rules as binding a workspace apply before any change:
    // a group bound to a personal workspace only takes people from its person, and an
    // administrator adding *themselves* to a workspace role they do not already hold in their
    // own right is a self-grant (session, critical row, notice) — the same law as
    // `put_binding` and the workspace's People routes.
    let mut self_grants: Vec<(Uuid, String)> = Vec::new();
    if !add.is_empty() {
        let bindings: Vec<(Uuid, String, Option<Uuid>)> = sqlx::query_as(
            "SELECT b.workspace_id, b.role, w.personal_owner_user_id \
             FROM group_workspace_access b JOIN workspaces w ON w.id = b.workspace_id \
             WHERE b.group_id = $1",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(DbError::from)?;
        let rank = |r: Option<&str>| match r {
            Some("member") => Some(1u8),
            Some("approver") => Some(2),
            Some("owner") => Some(3),
            _ => None,
        };
        for (ws, role, person) in &bindings {
            if let Some(person) = person
                && c.user_id != *person
            {
                return Err(
                    crate::domains::tenancy::service::personal_workspace_owner_only(
                        &crate::domains::tenancy::service::person_first_name(s, *person).await?,
                    ),
                );
            }
            let own_rank = aurora_db::repo::workspaces::get_access(&mut *tx, *ws, c.user_id)
                .await?
                .and_then(|r| rank(Some(r.role.as_str())));
            if add.contains(&c.user_id)
                && !repo::is_member(&mut *tx, id, c.user_id).await?
                && rank(Some(role.as_str())).unwrap_or(0) > own_rank.unwrap_or(0)
            {
                if !c.is_session() {
                    return Err(ApiError::new(
                        http::StatusCode::FORBIDDEN,
                        "session_required",
                        "Adding yourself to a workspace needs a signed-in session, not an API key.",
                    ));
                }
                self_grants.push((*ws, role.clone()));
            }
        }
        for (ws, role) in &self_grants {
            // The critical set covers the membership change; the self-grant row rides the same
            // transaction as its own insert (as the People routes write it).
            let ev = event(c, "workspace_access.self_grant")
                .org(g.org_id)
                .workspace(*ws)
                .target("group", id)
                .metadata(json!({"role": role, "via": "group"}));
            audit::insert_tx(&mut tx, &ev).await?;
        }
    }
    for u in &remove {
        if repo::remove_member(&mut tx, id, *u).await? {
            count -= 1;
            repo::notify_member_changed(&mut tx, g.org_id, *u).await?;
            evs.push(
                event(c, "group_member.remove")
                    .org(g.org_id)
                    .target("group", id)
                    .metadata(json!({"user_id": u, "group": g.name})),
            );
            result.removed.push(*u);
        }
    }
    for u in &add {
        if authz::org_membership(&mut *tx, *u, g.org_id)
            .await?
            .is_none()
        {
            return Err(ApiError::unprocessable(
                "not_an_org_member",
                "The user is not a member of this organization.",
            )
            .with_details(json!({"user_id": u})));
        }
        if repo::is_member(&mut *tx, id, *u).await? {
            continue;
        }
        if count >= GROUP_MEMBERS_MAX {
            return Err(limit(
                "group_member_limit_reached",
                "This group has reached its member limit.",
            ));
        }
        if repo::groups_of_user_count(&mut *tx, g.org_id, *u).await? >= GROUPS_PER_USER {
            return Err(limit(
                "group_user_limit_reached",
                "That user is in the maximum number of groups.",
            ));
        }
        repo::add_member(&mut tx, id, g.org_id, *u, "manual", Some(c.user_id)).await?;
        count += 1;
        repo::notify_member_changed(&mut tx, g.org_id, *u).await?;
        evs.push(
            event(c, "group_member.add")
                .org(g.org_id)
                .target("group", id)
                .metadata(json!({"user_id": u, "group": g.name})),
        );
        result.added.push(*u);
    }
    if evs.is_empty() {
        // Nothing changed: idempotent, nothing to audit.
        return Ok(result);
    }
    let mut notices = Vec::new();
    for (ws, role) in &self_grants {
        let people =
            crate::domains::tenancy::self_grant::recipients(&mut tx, g.org_id, *ws, c).await?;
        notices.push((*ws, role, people));
    }
    audit::commit_critical_many(tx, &evs).await?;
    // The self-grant notices, after the change committed (C-1161).
    for (ws, role, people) in notices {
        crate::domains::tenancy::self_grant::notify_committed(s, g.org_id, ws, c, role, people);
    }
    Ok(result)
}

// ---- workspace bindings ----

pub async fn put_binding(
    s: &AppState,
    c: &Caller,
    ws: Uuid,
    group: Uuid,
    role: WorkspaceRoleStr,
) -> Result<repo::WorkspaceGroupBinding, ApiError> {
    let a = c.administer(s, ws).await?;
    let g = repo::get(&s.pool, group)
        .await?
        .ok_or_else(group_not_found)?;
    if g.org_id != a.org_id {
        return Err(group_not_found());
    }
    let mut tx = audit::begin(s).await?;
    repo::lock(&mut tx, group)
        .await?
        .ok_or_else(group_not_found)?;
    let prev = repo::binding_role(&mut *tx, group, ws).await?;
    if prev.is_none() && repo::binding_count(&mut *tx, group).await? >= GROUP_BINDINGS_PER_GROUP {
        return Err(limit(
            "group_binding_limit_reached",
            "This group is bound to the maximum number of workspaces.",
        ));
    }
    // (FIX-234, C-1161) In a personal workspace an add or a raise of a group binding is only
    // its person's, while they hold own `can_own`; a lower or an unbind stays with
    // `can_administer`.
    let rank = |r: Option<&str>| match r {
        Some("member") => Some(1u8),
        Some("approver") => Some(2),
        Some("owner") => Some(3),
        _ => None,
    };
    let raising = match rank(prev.as_deref()) {
        None => true,
        Some(p) => rank(Some(role.0)).unwrap_or(0) > p,
    };
    if raising && let Some(person) = a.personal_of {
        let own_can_own = a.own.as_ref().is_some_and(|o| o.can_own());
        if c.user_id != person || !own_can_own {
            return Err(
                crate::domains::tenancy::service::personal_workspace_owner_only(
                    &crate::domains::tenancy::service::person_first_name(s, person).await?,
                ),
            );
        }
    }
    // (FIX-234, C-1161) An administrator without own `can_own` who binds a group they belong to
    // (or raises such a binding) gives themselves access: a self-grant.
    let self_grant = raising
        && !a.own.as_ref().is_some_and(|o| o.can_own())
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM group_members \
             WHERE group_id = $1 AND org_id = $2 AND user_id = $3)",
        )
        .bind(group)
        .bind(a.org_id)
        .bind(c.user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(DbError::from)?;
    if self_grant && !c.is_session() {
        return Err(ApiError::new(
            http::StatusCode::FORBIDDEN,
            "session_required",
            "Adding yourself to a workspace needs a signed-in session, not an API key.",
        ));
    }
    repo::bind(&mut tx, group, ws, a.org_id, role.0, Some(c.user_id)).await?;
    repo::notify_workspaces_changed(&mut tx, a.org_id, &[ws]).await?;
    let ev = event(c, "group_access.set")
        .org(a.org_id)
        .workspace(ws)
        .target("group", group)
        .metadata(json!({"role": role.0, "previous": prev, "group": g.name}));
    if self_grant {
        let ev2 = event(c, "workspace_access.self_grant")
            .org(a.org_id)
            .workspace(ws)
            .target("group", group)
            .metadata(json!({"role": role.0, "via": "group"}));
        audit::insert_tx(&mut tx, &ev2).await?;
    }
    // Read before the commit: a committed change is not answered with an error.
    let binding = repo::workspace_bindings(&mut *tx, ws)
        .await?
        .into_iter()
        .find(|b| b.group_id == group)
        .ok_or_else(|| ApiError::internal("Internal error."))?;
    let people = if self_grant {
        Some(crate::domains::tenancy::self_grant::recipients(&mut tx, a.org_id, ws, c).await?)
    } else {
        None
    };
    audit::commit_critical(tx, &ev).await?;
    if let Some(people) = people {
        crate::domains::tenancy::self_grant::notify_committed(s, a.org_id, ws, c, role.0, people);
    }
    Ok(binding)
}

pub struct WorkspaceRoleStr(pub &'static str);

pub async fn delete_binding(
    s: &AppState,
    c: &Caller,
    ws: Uuid,
    group: Uuid,
) -> Result<(), ApiError> {
    // (FIX-234 review, C-1160/C-1161) Removing a group binding is `can_administer` — also in a
    // personal workspace (only an add or a raise there is its person's) — so an org owner or
    // admin without a binding unbinds.
    let a = c.administer(s, ws).await?;
    let g = repo::get(&s.pool, group).await?;
    if g.as_ref().is_some_and(|g| g.org_id != a.org_id) {
        return Err(group_not_found());
    }
    let mut tx = audit::begin(s).await?;
    if !repo::unbind(&mut tx, group, ws).await? {
        // Idempotent.
        return Ok(());
    }
    repo::notify_workspaces_changed(&mut tx, a.org_id, &[ws]).await?;
    let ev = event(c, "group_access.remove")
        .org(a.org_id)
        .workspace(ws)
        .target("group", group)
        .metadata(json!({"group": g.map(|g| g.name)}));
    audit::commit_critical(tx, &ev).await?;
    Ok(())
}
