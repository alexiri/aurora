//! The rules behind "where agents answer" (docs/13 §5.15; C-1224, C-1225; SEC-184 (3), (5)):
//! the allow and deny lists of the four levels, the effective rule of an agent, who reads a
//! private channel's label, and the write-time check of a member limit. The decision itself is
//! [`super::space_rules`].

use super::dto::*;
use super::space_rules::{self, EffectiveLimit, Levels};
use super::{bindings, space_facts};
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::domains::connectors::ops::CorrelatedError;
use crate::domains::conversations::service::load_agent;
use crate::http::auth::{Caller, InstanceAdmin, require_own};
use crate::http::error::ErrorEnvelope;
use crate::http::json::{Json, Path, Query};
use crate::http::pagination::{Page, Pagination};
use aurora_core::{ApiError, limits, sanitize};
use aurora_db::repo::channel_integrations::{self as integrations_repo, IntegrationRow};
use aurora_db::repo::channel_space_rules::{self as repo, RuleRow, Scope};
use aurora_db::repo::user_links;
use aurora_protocol::connector::{Space, SpaceKind, SpaceMembersOp};
use axum::extract::State;
use futures::StreamExt;
use http::StatusCode;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

/// How many of the bot's spaces are read to find the one an entry names.
const SPACES_SCAN: u32 = 1000;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(admin_list_rules, admin_create_rule))
        .routes(routes!(admin_delete_rule))
        .routes(routes!(org_list_rules, org_create_rule))
        .routes(routes!(org_delete_rule))
        .routes(routes!(workspace_list_rules, workspace_create_rule))
        .routes(routes!(workspace_delete_rule))
        .routes(routes!(agent_list_rules, agent_create_rule))
        .routes(routes!(agent_delete_rule))
        .routes(routes!(agent_effective_rules))
}

// ------------------------------------------------------------------------- who may edit

/// The organization's own lists: its owners and admins.
async fn org_scope(s: &AppState, c: &Caller, org: Uuid) -> Result<Scope, ApiError> {
    c.org(s, org).await?.require_admin()?;
    Ok(Scope::Org(org))
}

/// A workspace's lists: `can_own` in its own right.
async fn workspace_scope(s: &AppState, c: &Caller, workspace: Uuid) -> Result<Scope, ApiError> {
    let auth = c.workspace(s, workspace).await?;
    require_own(&auth)?;
    Ok(Scope::Workspace {
        org: auth.org_id,
        workspace,
    })
}

/// An agent's lists: `can_own` in its workspace, in its own right.
async fn agent_scope(s: &AppState, c: &Caller, agent: Uuid) -> Result<Scope, ApiError> {
    let row = load_agent(s, c, agent).await?;
    require_own(&c.workspace(s, row.workspace_id).await?)?;
    Ok(Scope::Agent {
        org: row.org_id,
        workspace: row.workspace_id,
        agent,
    })
}

/// An instance admin acts as one only in their own session, never through an API key.
pub(super) fn is_instance_admin(c: &Caller) -> bool {
    c.is_instance_admin && c.is_session()
}

/// An owner or admin of the organization that owns the integration (never anyone for an
/// instance integration).
async fn owner_org_admin(s: &AppState, c: &Caller, owner_org: Option<Uuid>) -> bool {
    match owner_org {
        Some(org) => c
            .org(s, org)
            .await
            .is_ok_and(|auth| auth.require_admin().is_ok()),
        None => false,
    }
}

/// Whether the caller sees every space of the integration's bot, private ones included: an
/// instance admin, or an admin of the integration's own organization (C-1225).
pub(super) async fn sees_every_space(s: &AppState, c: &Caller, owner_org: Option<Uuid>) -> bool {
    is_instance_admin(c) || owner_org_admin(s, c, owner_org).await
}

// ------------------------------------------------------------------------ private labels

/// The caller's chat accounts on the integration.
async fn chat_accounts(
    s: &AppState,
    c: &Caller,
    integration: Uuid,
) -> Result<Vec<String>, ApiError> {
    Ok(
        user_links::list_for_user_in(&s.pool, c.user_id, integration)
            .await?
            .into_iter()
            .map(|l| l.platform_user_ref)
            .collect(),
    )
}

/// Whether one of `accounts` is in the space; `None` when the platform did not say. Once a
/// question goes unanswered (`silent`), no further one is asked.
async fn ask_membership(
    s: &AppState,
    integration: Uuid,
    space_ref: &str,
    accounts: &[String],
    silent: &AtomicBool,
) -> Option<bool> {
    if silent.load(Ordering::Relaxed) {
        return None;
    }
    let answer = bindings::call(
        s,
        integration,
        "space.members",
        json!(SpaceMembersOp {
            space_ref: space_ref.to_owned()
        }),
    )
    .await;
    if matches!(answer, Err(CorrelatedError::Unavailable)) {
        silent.store(true, Ordering::Relaxed);
    }
    let members = bindings::members_of(answer.ok()?).ok()?;
    Some(members.iter().any(|m| accounts.contains(m)))
}

/// The private spaces among `wanted` that one of the caller's chat accounts is a member of. A
/// space whose members cannot be read is not one of them. A few questions are in flight at a
/// time, a silent platform costs one wait, and an answer is reused for a short while.
async fn member_of(
    s: &AppState,
    c: &Caller,
    wanted: &BTreeSet<(Uuid, String)>,
) -> Result<BTreeSet<(Uuid, String)>, ApiError> {
    let mut accounts: BTreeMap<Uuid, Vec<String>> = BTreeMap::new();
    for (integration, _) in wanted {
        if !accounts.contains_key(integration) {
            let own = chat_accounts(s, c, *integration).await?;
            accounts.insert(*integration, own);
        }
    }
    let mut mine = BTreeSet::new();
    let silent = AtomicBool::new(false);
    let mut questions = Vec::new();
    let now = Instant::now();
    for key in wanted {
        // Someone without a chat account is a member of nothing, whatever was kept.
        let Some(own) = accounts.get(&key.0).filter(|a| !a.is_empty()) else {
            continue;
        };
        match s.channel_labels.get(key.0, &key.1, c.user_id, now) {
            Some(true) => {
                mine.insert(key.clone());
            }
            Some(false) => {}
            None => questions.push(answered(s, key, own, &silent)),
        }
    }
    let answers: Vec<_> = futures::stream::iter(questions)
        .buffer_unordered(limits::CHANNEL_LABEL_CHECKS_IN_FLIGHT)
        .collect()
        .await;
    let now = Instant::now();
    for (key, answer) in answers {
        let Some(member) = answer else { continue };
        s.channel_labels.put(key.0, &key.1, c.user_id, member, now);
        if member {
            mine.insert(key.clone());
        }
    }
    Ok(mine)
}

/// [`ask_membership`] of one wanted space, with its key.
async fn answered<'a>(
    s: &AppState,
    key: &'a (Uuid, String),
    accounts: &[String],
    silent: &AtomicBool,
) -> (&'a (Uuid, String), Option<bool>) {
    (
        key,
        ask_membership(s, key.0, &key.1, accounts, silent).await,
    )
}

fn view(row: RuleRow, shows_label: bool) -> ChannelSpaceRule {
    ChannelSpaceRule {
        id: row.id,
        level: row.level,
        integration_id: row.integration_id,
        integration_label: row.integration_label,
        space_ref: row.space_ref,
        space_label: shows_label.then_some(row.space_label),
        space_kind: row.space_kind,
        effect: ChannelRuleEffect::parse(&row.effect),
        created_by_label: row.created_by_name,
        created_at: row.created_at,
    }
}

/// The entries as this caller may read them: a private channel's label only for its members,
/// instance admins and the integration's own organization's admins (SEC-184 (5)).
async fn views(
    s: &AppState,
    c: &Caller,
    rows: Vec<RuleRow>,
) -> Result<Vec<ChannelSpaceRule>, ApiError> {
    let mut all_of: BTreeMap<Uuid, bool> = BTreeMap::new();
    let mut unsure = BTreeSet::new();
    for row in rows.iter().filter(|r| r.space_kind != "channel") {
        let all = match all_of.get(&row.integration_id) {
            Some(all) => *all,
            None => {
                let all = sees_every_space(s, c, row.integration_org_id).await;
                all_of.insert(row.integration_id, all);
                all
            }
        };
        // An integration that is not active answers no membership question.
        if !all && row.integration_status == "active" {
            unsure.insert((row.integration_id, row.space_ref.clone()));
        }
    }
    let mine = member_of(s, c, &unsure).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let shows = row.space_kind == "channel"
                || all_of.get(&row.integration_id) == Some(&true)
                || mine.contains(&(row.integration_id, row.space_ref.clone()));
            view(row, shows)
        })
        .collect())
}

// ------------------------------------------------------------------------------- lists

fn integration_not_found() -> ApiError {
    bindings::integration_not_found()
}

async fn list(
    s: &AppState,
    c: &Caller,
    scope: Scope,
    q: ChannelSpaceRulesQuery,
) -> Result<Page<ChannelSpaceRule>, ApiError> {
    let p = Pagination::new(q.limit, q.cursor.as_deref())?;
    let rows = repo::page(&s.pool, scope, q.integration_id, p.after_key(), p.fetch()).await?;
    let page = Page::from_rows(rows, p.limit, |r| (r.created_at, r.id));
    Ok(Page {
        items: views(s, c, page.items).await?,
        next_cursor: page.next_cursor,
    })
}

fn already_listed(id: Uuid) -> ApiError {
    ApiError::conflict(
        "already_listed",
        "This channel is already on the list. Remove the entry to change it.",
    )
    .with_details(json!({ "id": id }))
}

fn not_listable() -> ApiError {
    ApiError::unprocessable("space_not_listable", "This channel can't be put on a list.")
}

/// The integration an entry of this scope may name: for an organization's, a workspace's or an
/// agent's list, one that serves the organization. Another organization's own integration is as
/// a missing one.
async fn listable_integration(
    s: &AppState,
    scope: Scope,
    integration: Uuid,
) -> Result<IntegrationRow, ApiError> {
    let integ = integrations_repo::get(&s.pool, integration)
        .await?
        .ok_or_else(integration_not_found)?;
    if let Some(org) = scope.org_id()
        && !integrations_repo::served(&s.pool, integ.id, org).await?
    {
        return Err(
            if integ.is_instance() || integrations_repo::offered(&s.pool, integ.id, org).await? {
                super::not_served()
            } else {
                integration_not_found()
            },
        );
    }
    if integ.status != "active" {
        return Err(integration_not_found());
    }
    Ok(integ)
}

/// The space as the bot sees it, if the caller may choose it: the picker's rule (C-1225). A
/// space the bot is not in and a private one the caller is not a member of answer alike.
async fn choosable(
    s: &AppState,
    c: &Caller,
    integ: &IntegrationRow,
    space_ref: &str,
) -> Result<Space, ApiError> {
    let space = the_space(s, integ, space_ref).await?;
    match space.kind {
        SpaceKind::Channel => {}
        SpaceKind::Private => {
            if !sees_every_space(s, c, integ.owner_org()).await {
                let accounts = chat_accounts(s, c, integ.id).await?;
                if accounts.is_empty() {
                    return Err(bindings::link_required());
                }
                let members = bindings::call(
                    s,
                    integ.id,
                    "space.members",
                    json!(SpaceMembersOp {
                        space_ref: space_ref.to_owned()
                    }),
                )
                .await;
                let members = match members {
                    Ok(v) => bindings::members_of(v)?,
                    Err(CorrelatedError::Unavailable) => return Err(bindings::unavailable()),
                    Err(CorrelatedError::Failed { .. }) => return Err(not_listable()),
                };
                if !members.iter().any(|m| accounts.contains(m)) {
                    return Err(not_listable());
                }
            }
        }
        // Direct and group conversations, and kinds this build does not know.
        _ => return Err(not_listable()),
    }
    Ok(space)
}

/// The one space as the platform has it now: `space.info`, which answers only for the bot's
/// spaces (503 when the connector cannot answer). A tracker has no `space.info`: its project is
/// found in `spaces.list`, among the first [`SPACES_SCAN`] of them. Entries already naming the
/// space take the kind the answer gives.
async fn the_space(
    s: &AppState,
    integ: &IntegrationRow,
    space_ref: &str,
) -> Result<Space, ApiError> {
    let manifest = aurora_db::repo::connectors::get(&s.pool, &integ.connector_id)
        .await?
        .and_then(|r| crate::domains::connectors::effective_manifest(&r));
    if super::capability_enabled(manifest.as_ref(), &integ.config, "open_spaces") {
        return bindings::bot_spaces(s, integ.id, None, SPACES_SCAN)
            .await?
            .into_iter()
            .map(|sp| sp.space)
            .find(|sp| sp.reference == space_ref)
            .ok_or_else(not_listable);
    }
    let space = space_facts::info(s, integ.id, space_ref)
        .await
        .map_err(|e| match e {
            CorrelatedError::Failed { code, .. } if code == "not_found" || code == "forbidden" => {
                not_listable()
            }
            _ => bindings::unavailable(),
        })?;
    space_facts::observe(s, integ.id, &space).await?;
    Ok(space)
}

/// An entry's row in the level's log: the instance's, the organization's, or the workspace's
/// organization's.
fn rule_event(c: &Caller, action: &str, scope: Scope, row: &RuleRow) -> AuditEvent {
    let actor = if scope == Scope::Instance {
        AuditActor::instance_admin(c)
    } else {
        AuditActor::from_caller(c)
    };
    let mut metadata = json!({
        "level": scope.level(),
        "integration_id": row.integration_id,
        "space_ref": row.space_ref,
        "space_kind": row.space_kind,
        "effect": row.effect,
    });
    // A log is read by people who may not see a private channel: only a public one is named.
    if row.space_kind == "channel" {
        metadata["space_label"] = json!(row.space_label);
    }
    if let Some(agent) = scope.agent_id() {
        metadata["agent_id"] = json!(agent);
    }
    let mut event = AuditEvent::new(actor, action, Outcome::Success)
        .org_opt(scope.org_id())
        .target("channel_space_rule", row.id)
        .metadata(metadata);
    if let Some(ws) = scope.workspace_id() {
        event = event.workspace(ws);
    }
    event
}

async fn create(
    s: &AppState,
    c: &Caller,
    scope: Scope,
    req: CreateChannelSpaceRuleRequest,
) -> Result<ChannelSpaceRule, ApiError> {
    let space_ref = req.space_ref.trim().to_owned();
    if space_ref.is_empty() || space_ref.chars().count() > 256 {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/space_ref",
            "invalid",
        ));
    }
    let integ = listable_integration(s, scope, req.integration_id).await?;
    if let Some(id) = repo::find(&s.pool, scope, integ.id, &space_ref).await? {
        return Err(already_listed(id));
    }
    let space = choosable(s, c, &integ, &space_ref).await?;
    let label = sanitize::label(&space.label);
    let id = Uuid::now_v7();

    let mut tx = audit::begin(s).await?;
    repo::lock_list(&mut tx, scope, integ.id).await?;
    if let Some(other) = repo::find(&mut *tx, scope, integ.id, &space_ref).await? {
        return Err(already_listed(other));
    }
    if repo::count(&mut *tx, scope, integ.id).await? >= limits::CHANNEL_SPACE_RULES_MAX {
        return Err(ApiError::unprocessable(
            "too_many_entries",
            format!(
                "A list holds at most {} channels for one platform.",
                limits::CHANNEL_SPACE_RULES_MAX
            ),
        ));
    }
    repo::insert(
        &mut *tx,
        &repo::NewRule {
            id,
            scope,
            integration_id: integ.id,
            space_ref: &space_ref,
            space_label: &label,
            space_kind: space.kind.as_str(),
            effect: req.effect.as_str(),
            created_by: c.user_id,
        },
    )
    .await?;
    tx.commit().await.map_err(aurora_db::DbError::from)?;
    let row = repo::get_in_scope(&s.pool, scope, id)
        .await?
        .ok_or_else(|| ApiError::internal("Entry vanished."))?;
    audit::record(s, rule_event(c, "channel_space_rule.create", scope, &row));
    // Whoever may choose the space may read its label.
    Ok(view(row, true))
}

async fn delete(s: &AppState, c: &Caller, scope: Scope, id: Uuid) -> Result<(), ApiError> {
    let not_found = || ApiError::not_found("Entry not found.");
    let row = repo::get_in_scope(&s.pool, scope, id)
        .await?
        .ok_or_else(not_found)?;
    if !repo::delete(&s.pool, id).await? {
        return Err(not_found());
    }
    audit::record(s, rule_event(c, "channel_space_rule.delete", scope, &row));
    Ok(())
}

// ------------------------------------------------------------------------- effective rule

/// `GET /v1/agents/{agent}/channel-rules` (C-1225).
async fn effective(
    s: &AppState,
    c: &Caller,
    agent: Uuid,
    integration: Option<Uuid>,
) -> Result<EffectiveChannelRules, ApiError> {
    let agent = load_agent(s, c, agent).await?;
    require_own(&c.workspace(s, agent.workspace_id).await?)?;
    let integration = integration.ok_or_else(|| {
        ApiError::invalid_field("Invalid request.", "/integration_id", "is required")
    })?;
    // Only a platform offered to the agent's organization: another's entries are not shown.
    if !integrations_repo::offered(&s.pool, integration, agent.org_id).await? {
        return Err(integration_not_found());
    }
    let levels = Levels::for_agent(&agent);
    let max_members =
        space_rules::member_limit(&s.pool, s.ops().channels.max_members, levels).await?;
    let rows = repo::applying(
        &s.pool,
        integration,
        levels.org,
        levels.workspace,
        levels.agent,
    )
    .await?;
    Ok(EffectiveChannelRules {
        max_members,
        entries: views(s, c, rows).await?,
    })
}

// ------------------------------------------------------------------------- member limits

/// A member limit a level may be set to: at least 2 and at most the one in force above it
/// (C-1225). A later tightening above clamps it.
pub(crate) fn checked_limit(
    path: &str,
    value: i64,
    ceiling: EffectiveLimit,
) -> Result<i32, ApiError> {
    if value < 2 {
        return Err(ApiError::invalid_field(
            "Invalid member limit.",
            path,
            "must be at least 2",
        ));
    }
    let above = || {
        ApiError::unprocessable(
            "channel_limit_above_ceiling",
            format!("The member limit can be at most {} here.", ceiling.value),
        )
        .with_details(json!({ "ceiling": ceiling.value, "level": ceiling.level }))
    };
    if value > i64::from(ceiling.value) {
        return Err(above());
    }
    i32::try_from(value).map_err(|_| above())
}

/// The audit row of a changed organization, workspace or agent limit.
pub(crate) fn limit_event(
    event: AuditEvent,
    level: &str,
    before: Option<i64>,
    after: Option<i32>,
) -> AuditEvent {
    event.metadata(json!({ "level": level, "before": before, "after": after }))
}

// -------------------------------------------------------------------------------- routes

/// The instance's allow and deny entries (instance admins).
#[utoipa::path(get, path = "/admin/channel-space-rules", operation_id = "adminListChannelSpaceRules",
    tag = "channels", params(ChannelSpaceRulesQuery),
    responses((status = 200, body = Page<ChannelSpaceRule>), (status = 403, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn admin_list_rules(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Query(q): Query<ChannelSpaceRulesQuery>,
) -> Result<Json<Page<ChannelSpaceRule>>, ApiError> {
    Ok(Json(list(&s, &c, Scope::Instance, q).await?))
}

/// Add an instance entry. 409 `already_listed`, `link_required`; 422 `space_not_listable`,
/// `too_many_entries`; 503 `connector_unavailable`.
#[utoipa::path(post, path = "/admin/channel-space-rules", operation_id = "adminCreateChannelSpaceRule",
    tag = "channels", request_body = CreateChannelSpaceRuleRequest,
    responses((status = 201, body = ChannelSpaceRule), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope), (status = 502, body = ErrorEnvelope),
        (status = 503, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn admin_create_rule(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Json(req): Json<CreateChannelSpaceRuleRequest>,
) -> Result<(StatusCode, Json<ChannelSpaceRule>), ApiError> {
    Ok((
        StatusCode::CREATED,
        Json(create(&s, &c, Scope::Instance, req).await?),
    ))
}

/// Remove an instance entry.
#[utoipa::path(delete, path = "/admin/channel-space-rules/{id}", operation_id = "adminDeleteChannelSpaceRule",
    tag = "channels", params(("id" = Uuid, Path, description = "Entry id")),
    responses((status = 204), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn admin_delete_rule(
    c: InstanceAdmin,
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    delete(&s, &c, Scope::Instance, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The organization's allow and deny entries (org owner/admin).
#[utoipa::path(get, path = "/orgs/{org}/channel-space-rules", operation_id = "listOrgChannelSpaceRules",
    tag = "channels", params(("org" = Uuid, Path, description = "Organization id"), ChannelSpaceRulesQuery),
    responses((status = 200, body = Page<ChannelSpaceRule>), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn org_list_rules(
    c: Caller,
    State(s): State<AppState>,
    Path(org): Path<Uuid>,
    Query(q): Query<ChannelSpaceRulesQuery>,
) -> Result<Json<Page<ChannelSpaceRule>>, ApiError> {
    let scope = org_scope(&s, &c, org).await?;
    Ok(Json(list(&s, &c, scope, q).await?))
}

/// Add an organization entry (org owner/admin). Refusals as the instance route's, plus 422
/// `integration_not_served`.
#[utoipa::path(post, path = "/orgs/{org}/channel-space-rules", operation_id = "createOrgChannelSpaceRule",
    tag = "channels", params(("org" = Uuid, Path, description = "Organization id")),
    request_body = CreateChannelSpaceRuleRequest,
    responses((status = 201, body = ChannelSpaceRule), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope), (status = 502, body = ErrorEnvelope),
        (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn org_create_rule(
    c: Caller,
    State(s): State<AppState>,
    Path(org): Path<Uuid>,
    Json(req): Json<CreateChannelSpaceRuleRequest>,
) -> Result<(StatusCode, Json<ChannelSpaceRule>), ApiError> {
    let scope = org_scope(&s, &c, org).await?;
    Ok((StatusCode::CREATED, Json(create(&s, &c, scope, req).await?)))
}

/// Remove an organization entry (org owner/admin).
#[utoipa::path(delete, path = "/orgs/{org}/channel-space-rules/{id}", operation_id = "deleteOrgChannelSpaceRule",
    tag = "channels", params(("org" = Uuid, Path, description = "Organization id"),
        ("id" = Uuid, Path, description = "Entry id")),
    responses((status = 204), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn org_delete_rule(
    c: Caller,
    State(s): State<AppState>,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let scope = org_scope(&s, &c, org).await?;
    delete(&s, &c, scope, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The workspace's allow and deny entries (`can_own`).
#[utoipa::path(get, path = "/workspaces/{ws}/channel-space-rules", operation_id = "listWorkspaceChannelSpaceRules",
    tag = "channels", params(("ws" = Uuid, Path, description = "Workspace id"), ChannelSpaceRulesQuery),
    responses((status = 200, body = Page<ChannelSpaceRule>), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn workspace_list_rules(
    c: Caller,
    State(s): State<AppState>,
    Path(ws): Path<Uuid>,
    Query(q): Query<ChannelSpaceRulesQuery>,
) -> Result<Json<Page<ChannelSpaceRule>>, ApiError> {
    let scope = workspace_scope(&s, &c, ws).await?;
    Ok(Json(list(&s, &c, scope, q).await?))
}

/// Add a workspace entry (`can_own`). Refusals as the organization route's.
#[utoipa::path(post, path = "/workspaces/{ws}/channel-space-rules", operation_id = "createWorkspaceChannelSpaceRule",
    tag = "channels", params(("ws" = Uuid, Path, description = "Workspace id")),
    request_body = CreateChannelSpaceRuleRequest,
    responses((status = 201, body = ChannelSpaceRule), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope), (status = 502, body = ErrorEnvelope),
        (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn workspace_create_rule(
    c: Caller,
    State(s): State<AppState>,
    Path(ws): Path<Uuid>,
    Json(req): Json<CreateChannelSpaceRuleRequest>,
) -> Result<(StatusCode, Json<ChannelSpaceRule>), ApiError> {
    let scope = workspace_scope(&s, &c, ws).await?;
    Ok((StatusCode::CREATED, Json(create(&s, &c, scope, req).await?)))
}

/// Remove a workspace entry (`can_own`).
#[utoipa::path(delete, path = "/workspaces/{ws}/channel-space-rules/{id}", operation_id = "deleteWorkspaceChannelSpaceRule",
    tag = "channels", params(("ws" = Uuid, Path, description = "Workspace id"),
        ("id" = Uuid, Path, description = "Entry id")),
    responses((status = 204), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn workspace_delete_rule(
    c: Caller,
    State(s): State<AppState>,
    Path((ws, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let scope = workspace_scope(&s, &c, ws).await?;
    delete(&s, &c, scope, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The agent's own allow and deny entries (`can_own` of its workspace).
#[utoipa::path(get, path = "/agents/{agent}/channel-space-rules", operation_id = "listAgentChannelSpaceRules",
    tag = "channels", params(("agent" = Uuid, Path, description = "Agent id"), ChannelSpaceRulesQuery),
    responses((status = 200, body = Page<ChannelSpaceRule>), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn agent_list_rules(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
    Query(q): Query<ChannelSpaceRulesQuery>,
) -> Result<Json<Page<ChannelSpaceRule>>, ApiError> {
    let scope = agent_scope(&s, &c, agent).await?;
    Ok(Json(list(&s, &c, scope, q).await?))
}

/// Add an agent entry (`can_own`). Refusals as the organization route's.
#[utoipa::path(post, path = "/agents/{agent}/channel-space-rules", operation_id = "createAgentChannelSpaceRule",
    tag = "channels", params(("agent" = Uuid, Path, description = "Agent id")),
    request_body = CreateChannelSpaceRuleRequest,
    responses((status = 201, body = ChannelSpaceRule), (status = 403, body = ErrorEnvelope),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 422, body = ErrorEnvelope), (status = 502, body = ErrorEnvelope),
        (status = 503, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn agent_create_rule(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
    Json(req): Json<CreateChannelSpaceRuleRequest>,
) -> Result<(StatusCode, Json<ChannelSpaceRule>), ApiError> {
    let scope = agent_scope(&s, &c, agent).await?;
    Ok((StatusCode::CREATED, Json(create(&s, &c, scope, req).await?)))
}

/// Remove an agent entry (`can_own`).
#[utoipa::path(delete, path = "/agents/{agent}/channel-space-rules/{id}", operation_id = "deleteAgentChannelSpaceRule",
    tag = "channels", params(("agent" = Uuid, Path, description = "Agent id"),
        ("id" = Uuid, Path, description = "Entry id")),
    responses((status = 204), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn agent_delete_rule(
    c: Caller,
    State(s): State<AppState>,
    Path((agent, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let scope = agent_scope(&s, &c, agent).await?;
    delete(&s, &c, scope, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The effective rule of an agent on one platform: its member limit and the entries of its four
/// levels (`can_own`).
#[utoipa::path(get, path = "/agents/{agent}/channel-rules", operation_id = "getAgentChannelRules",
    tag = "channels", params(("agent" = Uuid, Path, description = "Agent id"), EffectiveChannelRulesQuery),
    responses((status = 200, body = EffectiveChannelRules), (status = 400, body = ErrorEnvelope),
        (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn agent_effective_rules(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
    Query(q): Query<EffectiveChannelRulesQuery>,
) -> Result<Json<EffectiveChannelRules>, ApiError> {
    Ok(Json(effective(&s, &c, agent, q.integration_id).await?))
}
