//! Space bindings of shared bots (docs/13 §5.3): dashboard listing, edit and removal by
//! workspace owners (`can_own`).

use super::dto::*;
use super::inbox::send::{self, Ctx};
use super::space_rules::{self, Closed, Levels, SpaceFacts};
use super::{space_facts, space_rule_routes};
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::domains::connectors::ops::{self, CORRELATED_WAIT, CorrelatedError, NewOp};
use crate::domains::conversations::service::load_agent;
use crate::http::auth::{Caller, require_own};
use aurora_core::limits::CHANNEL_SPACE_COUNTS_IN_FLIGHT;
use aurora_core::{ApiError, sanitize};
use aurora_db::repo::agents::AgentRow;
use aurora_db::repo::channel_integrations::{self as integrations_repo, IntegrationRow};
use aurora_db::repo::space_bindings::{self as repo, BindingRow};
use aurora_db::repo::{channel_presences as presences, connectors, user_links};
use aurora_protocol::connector::{
    Sender, Space, SpaceKind, SpaceMembersOp, SpacesListOp, UsersResult,
};
use serde_json::json;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;
use uuid::Uuid;

fn view(r: &BindingRow, closed: Option<Closed>) -> SpaceBinding {
    SpaceBinding {
        closed,
        id: r.id,
        integration_id: r.integration_id,
        space_ref: r.space_ref.clone(),
        space_label: r.space_label.clone(),
        agent_id: r.agent_id,
        listen: Listen::parse(&r.listen),
        followups_need_mention: r.followups_need_mention,
        active: r.active,
        bound_by: r.bound_by_user_id.map(|id| UserRef {
            id,
            display_name: r.bound_by_name.clone().unwrap_or_default(),
        }),
        created_at: r.created_at,
    }
}

async fn owned_agent(s: &AppState, c: &Caller, agent: Uuid) -> Result<AgentRow, ApiError> {
    let a = load_agent(s, c, agent).await?;
    require_own(&c.workspace(s, a.workspace_id).await?)?;
    Ok(a)
}

pub async fn list(s: &AppState, c: &Caller, agent: Uuid) -> Result<Vec<SpaceBinding>, ApiError> {
    let agent = owned_agent(s, c, agent).await?;
    views(s, &agent, &repo::list_for_agent(&s.pool, agent.id).await?).await
}

/// Bindings as the dashboard reads them: an active one in a space that is closed for the agent
/// says why (C-1225). An inactive one, or one of an integration that is not active, says
/// nothing.
async fn views(
    s: &AppState,
    agent: &AgentRow,
    rows: &[BindingRow],
) -> Result<Vec<SpaceBinding>, ApiError> {
    let asked = rows
        .iter()
        .filter(|r| r.active)
        .map(|r| Asked {
            integration: r.integration_id,
            space_ref: r.space_ref.clone(),
            listed: None,
        })
        .collect();
    // A binding is read by the agent's owners, who need not be in the channel: a private
    // one's size is not theirs to see.
    let mut closed = closed_each(s, agent, asked, PrivateCounts::Hidden)
        .await?
        .into_iter();
    Ok(rows
        .iter()
        .map(|r| {
            let c = if r.active {
                closed.next().flatten()
            } else {
                None
            };
            view(r, c)
        })
        .collect())
}

/// A space to decide on, with the platform's own description when one was just read.
struct Asked {
    integration: Uuid,
    space_ref: String,
    listed: Option<Space>,
}

/// An active integration and whether its spaces are open ones (a tracker's).
async fn active_integration(
    s: &AppState,
    integration: Uuid,
) -> Result<Option<(IntegrationRow, bool)>, ApiError> {
    let Some(integ) = integrations_repo::get(&s.pool, integration)
        .await?
        .filter(|i| i.status == "active")
    else {
        return Ok(None);
    };
    let manifest = connectors::get(&s.pool, &integ.connector_id)
        .await?
        .and_then(|r| crate::domains::connectors::effective_manifest(&r));
    let open = super::capability_enabled(manifest.as_ref(), &integ.config, "open_spaces");
    Ok(Some((integ, open)))
}

/// What the rules need of one space: the count just listed, else the one the core holds, else
/// `space.info` (not asked of a connector that has already not answered: unknown, closed).
async fn facts_of(
    s: &AppState,
    asked: &Asked,
    open_spaces: bool,
    silent: &Mutex<BTreeSet<Uuid>>,
) -> Result<SpaceFacts, ApiError> {
    let mut facts = match &asked.listed {
        Some(listed) if listed.member_count.is_some() => {
            return Ok(SpaceFacts::of(listed, open_spaces));
        }
        _ => {
            let held = space_facts::cached(s, asked.integration, &asked.space_ref, open_spaces);
            let quiet = silent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&asked.integration);
            match held {
                Some(facts) => facts,
                None if quiet => space_facts::unknown(&asked.space_ref, open_spaces),
                None => {
                    let (facts, answered) = space_facts::known(
                        s,
                        asked.integration,
                        &asked.space_ref,
                        open_spaces,
                        None,
                    )
                    .await?;
                    if !answered {
                        silent
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .insert(asked.integration);
                    }
                    facts
                }
            }
        }
    };
    // The listing's own word on the kind is the newest there is.
    if let Some(listed) = &asked.listed {
        facts.kind = listed.kind.clone();
    }
    Ok(facts)
}

/// Whether the readers of a [`Closed`] may see the member count of a space that is not a
/// public channel: only where each was just found to be a member of it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PrivateCounts {
    Shown,
    Hidden,
}

/// Whether each space is closed for the agent, in order; at most
/// `CHANNEL_SPACE_COUNTS_IN_FLIGHT` are asked about at once.
async fn closed_each(
    s: &AppState,
    agent: &AgentRow,
    asked: Vec<Asked>,
    counts: PrivateCounts,
) -> Result<Vec<Option<Closed>>, ApiError> {
    let mut integrations = BTreeMap::new();
    for a in &asked {
        if let Entry::Vacant(slot) = integrations.entry(a.integration) {
            slot.insert(active_integration(s, a.integration).await?);
        }
    }
    let silent = Mutex::new(BTreeSet::new());
    let mut out = Vec::with_capacity(asked.len());
    for chunk in asked.chunks(CHANNEL_SPACE_COUNTS_IN_FLIGHT) {
        let answers = futures::future::join_all(chunk.iter().map(|a| {
            let integration = integrations.get(&a.integration).and_then(Option::as_ref);
            let silent = &silent;
            async move {
                let Some((integ, open_spaces)) = integration else {
                    return Ok(None);
                };
                let facts = facts_of(s, a, *open_spaces, silent).await?;
                let mut closed = closed_for(s, agent, integ, &facts).await?;
                if counts == PrivateCounts::Hidden
                    && facts.kind != SpaceKind::Channel
                    && let Some(closed) = closed.as_mut()
                {
                    closed.member_count = None;
                }
                Ok(closed)
            }
        }))
        .await;
        for answer in answers {
            let closed: Result<Option<Closed>, ApiError> = answer;
            out.push(closed?);
        }
    }
    Ok(out)
}

/// `space_open` for the agent, with the instance's limit in force now.
async fn closed_for(
    s: &AppState,
    agent: &AgentRow,
    integ: &IntegrationRow,
    facts: &SpaceFacts,
) -> Result<Option<Closed>, ApiError> {
    Ok(space_rules::space_open(
        &s.pool,
        s.ops().channels.max_members,
        Levels::for_agent(agent),
        integ,
        facts,
    )
    .await?)
}

/// 422 `space_closed` with the [`Closed`] details (C-1225).
fn space_closed(closed: Closed) -> ApiError {
    ApiError::unprocessable(
        "space_closed",
        format!(
            "This agent can't answer in that channel: {}.",
            closed.words()
        ),
    )
    .with_details(json!(closed))
}

async fn load(s: &AppState, c: &Caller, id: Uuid) -> Result<(BindingRow, AgentRow), ApiError> {
    let not_found = || ApiError::not_found("Binding not found.");
    let row = repo::get(&s.pool, id).await?.ok_or_else(not_found)?;
    if !row.active {
        return Err(not_found());
    }
    // Bindings the caller cannot see are indistinguishable from missing ones.
    let agent = load_agent(s, c, row.agent_id).await.map_err(|e| {
        if e.status() == http::StatusCode::NOT_FOUND {
            not_found()
        } else {
            e
        }
    })?;
    require_own(&c.workspace(s, agent.workspace_id).await?)?;
    Ok((row, agent))
}

pub async fn patch(
    s: &AppState,
    c: &Caller,
    id: Uuid,
    req: PatchBindingRequest,
) -> Result<SpaceBinding, ApiError> {
    let (_, agent) = load(s, c, id).await?;
    repo::update(
        &s.pool,
        id,
        req.listen.map(Listen::as_str),
        req.followups_need_mention,
    )
    .await?;
    audit::record(
        s,
        AuditEvent::by(c, "space_binding.update")
            .org(agent.org_id)
            .workspace(agent.workspace_id)
            .target("space_binding", id)
            .metadata(json!({
                "listen": req.listen.map(Listen::as_str),
                "followups_need_mention": req.followups_need_mention,
            })),
    );
    let row = repo::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Binding not found."))?;
    views(s, &agent, std::slice::from_ref(&row))
        .await?
        .pop()
        .ok_or_else(|| ApiError::internal("Binding vanished."))
}

pub async fn delete(s: &AppState, c: &Caller, id: Uuid) -> Result<(), ApiError> {
    let (row, agent) = load(s, c, id).await?;
    repo::delete(&s.pool, id).await?;
    audit::record(
        s,
        AuditEvent::by(c, "space_binding.delete")
            .org(agent.org_id)
            .workspace(agent.workspace_id)
            .target("space_binding", id)
            .metadata(json!({"integration_id": row.integration_id, "space_ref": row.space_ref})),
    );
    Ok(())
}

/// Binds an agent to a space, the one way for the dashboard, the `bind` command and the
/// `binding.choose` card: in one transaction it removes a binding whose agent's organization is
/// not served (13 §5.14 *Not served*), inserts the new one and writes `event` and the removal's
/// audit row. The removal's row goes to the removed agent's organization's log under a platform
/// actor: it names nobody of the organization that took the space (SEC-183 (3)).
/// `Ok(false)`: the space already has a binding; nothing changed.
pub(super) async fn bind_space(
    s: &AppState,
    new: &repo::NewBinding<'_>,
    event: &AuditEvent,
) -> Result<bool, ApiError> {
    let failed = |e: aurora_db::DbError| {
        tracing::error!(error = %e, "space binding audit write failed");
        audit::unavailable()
    };
    let mut tx = audit::begin(s).await?;
    if let Some(old) = repo::take_unserved(&mut tx, new.integration_id, new.space_ref).await? {
        let removed = AuditEvent::new(
            AuditActor::system("space-binding").with_source("channel"),
            "space_binding.delete",
            Outcome::Success,
        )
        .org(old.org_id)
        .workspace(old.workspace_id)
        .target("space_binding", old.id)
        .metadata(json!({
            "integration_id": new.integration_id,
            "space_ref": new.space_ref,
            "agent_id": old.agent_id,
            "reason": "replaced_not_served",
        }));
        audit::insert_tx(&mut tx, &removed).await.map_err(failed)?;
    }
    match repo::insert(&mut *tx, new).await {
        Ok(()) => {}
        Err(aurora_db::DbError::UniqueViolation { .. }) => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    audit::insert_tx(&mut tx, event).await.map_err(failed)?;
    tx.commit().await.map_err(aurora_db::DbError::from)?;
    Ok(true)
}

// ----------------------------------------------------- dashboard creation (FIX-127, C-713/C-714)

const SPACES_SCAN: u32 = 200;

/// One correlated op against the integration (no presence: the shared bot's own view).
pub(super) async fn call(
    s: &AppState,
    integration: Uuid,
    kind: &str,
    payload: serde_json::Value,
) -> Result<serde_json::Value, CorrelatedError> {
    ops::call_correlated(
        s,
        NewOp {
            kind: kind.to_owned(),
            connector_id: None,
            integration_id: Some(integration),
            presence_id: None,
            payload,
            dedupe_key: None,
        },
        CORRELATED_WAIT,
    )
    .await
}

pub(super) fn unavailable() -> ApiError {
    ApiError::unavailable(
        "connector_unavailable",
        "The connector did not answer in time.",
    )
}

/// An active integration offered to an organization the caller belongs to, with the ones of
/// those it **serves** (13 §5.14). Anything else is a 404, indistinguishable from a missing
/// one; one that serves none of the caller's organizations is 422 `integration_not_served`.
async fn visible_integration(
    s: &AppState,
    c: &Caller,
    integration: Uuid,
) -> Result<(IntegrationRow, Vec<Uuid>), ApiError> {
    let not_found = integration_not_found;
    let integ = integrations_repo::get(&s.pool, integration)
        .await?
        .filter(|i| i.status == "active")
        .ok_or_else(not_found)?;
    let mut offered = false;
    let mut served = Vec::new();
    for (org, _) in integrations_repo::offered_orgs_of_user(&s.pool, integration, c.user_id).await?
    {
        // An API key acts in its own organization only.
        if c.org(s, org).await.is_err() {
            continue;
        }
        offered = true;
        if integrations_repo::served(&s.pool, integration, org).await? {
            served.push(org);
        }
    }
    if !offered {
        return Err(not_found());
    }
    if served.is_empty() {
        return Err(super::not_served());
    }
    Ok((integ, served))
}

async fn linked_account(
    s: &AppState,
    c: &Caller,
    integ: &IntegrationRow,
) -> Result<String, ApiError> {
    let link = user_links::list_for_user_in(&s.pool, c.user_id, integ.id)
        .await?
        .into_iter()
        .next()
        .ok_or_else(link_required)?;
    Ok(link.platform_user_ref)
}

pub(super) fn link_required() -> ApiError {
    ApiError::conflict(
        "link_required",
        "Link your chat account first (Account › Channels).",
    )
}

pub(super) fn members_of(v: serde_json::Value) -> Result<Vec<String>, ApiError> {
    let r: UsersResult = serde_json::from_value(v).map_err(|_| {
        ApiError::bad_gateway(
            "connector_error",
            "The connector returned an invalid result.",
        )
    })?;
    Ok(r.users.into_iter().map(|u| u.reference).collect())
}

/// One item of a `spaces.list` answer.
#[derive(serde::Deserialize)]
pub(super) struct ListedSpace {
    #[serde(flatten)]
    pub(super) space: Space,
}

#[derive(serde::Deserialize)]
struct ListedSpaces {
    spaces: Vec<ListedSpace>,
}

/// The bot's spaces (the platform lists only spaces the bot is in), optionally filtered. The
/// counts they carry are kept (13 §5.15 *Member counts*).
pub(super) async fn bot_spaces(
    s: &AppState,
    integration: Uuid,
    query: Option<String>,
    limit: u32,
) -> Result<Vec<ListedSpace>, ApiError> {
    let v = call(
        s,
        integration,
        "spaces.list",
        json!(SpacesListOp { query, limit }),
    )
    .await
    .map_err(|e| match e {
        CorrelatedError::Unavailable => unavailable(),
        CorrelatedError::Failed { .. } => {
            ApiError::bad_gateway("connector_error", "The platform could not list its spaces.")
        }
    })?;
    let spaces = serde_json::from_value::<ListedSpaces>(v)
        .map_err(|_| {
            ApiError::bad_gateway(
                "connector_error",
                "The connector returned an invalid result.",
            )
        })?
        .spaces;
    let now = Instant::now();
    for sp in &spaces {
        s.channel_space_counts.put(integration, &sp.space, now);
    }
    Ok(spaces)
}

fn bindable(kind: &SpaceKind) -> bool {
    !matches!(kind, SpaceKind::Dm | SpaceKind::GroupDm)
}

/// `GET /v1/integrations/{id}/spaces`: `mine=true` (C-714) or `for=rules` (C-1225).
pub async fn spaces(
    s: &AppState,
    c: &Caller,
    integration: Uuid,
    q: MySpacesQuery,
) -> Result<MySpacesList, ApiError> {
    match (q.mine, q.purpose.as_deref()) {
        (Some(true), None) => my_spaces(s, c, integration, q).await,
        // `agent_id` asks which are closed for an agent: a question of the bind picker only.
        (None, Some("rules")) if q.agent_id.is_none() => rule_spaces(s, c, integration, q).await,
        _ => Err(ApiError::invalid_field(
            "Invalid request.",
            "/mine",
            "give mine=true or for=rules",
        )),
    }
}

/// The query as sent to the platform, and how many spaces to ask for.
fn search(q: MySpacesQuery) -> (Option<String>, u32) {
    let limit = q.limit.unwrap_or(25).clamp(1, 50);
    let query = q
        .query
        .map(|t| sanitize::one_line(&t, 100))
        .filter(|t| !t.is_empty());
    (query, limit)
}

fn picker_item(sp: ListedSpace) -> MySpace {
    MySpace {
        kind: if matches!(sp.space.kind, SpaceKind::Private) {
            "private"
        } else {
            "channel"
        }
        .to_owned(),
        label: sanitize::label(&sp.space.label),
        space_ref: sp.space.reference,
        bot_present: true,
        member_count: sp.space.member_count,
        closed: None,
    }
}

/// `space.members` of each of these spaces, asked at once, in their order.
async fn members_of_each(
    s: &AppState,
    integration: Uuid,
    spaces: &[&ListedSpace],
) -> Vec<Result<serde_json::Value, CorrelatedError>> {
    futures::future::join_all(spaces.iter().map(|sp| {
        call(
            s,
            integration,
            "space.members",
            json!(SpaceMembersOp {
                space_ref: sp.space.reference.clone()
            }),
        )
    }))
    .await
}

/// An integration and whether the caller may edit an allow or deny list that can name its
/// spaces: instance admins; owners and admins of an organization it serves; owners, in their
/// own right, of a workspace of one (the agent level's editors are among them).
async fn rule_integration(
    s: &AppState,
    c: &Caller,
    integration: Uuid,
) -> Result<IntegrationRow, ApiError> {
    if space_rule_routes::is_instance_admin(c) {
        return integrations_repo::get(&s.pool, integration)
            .await?
            .filter(|i| i.status == "active")
            .ok_or_else(integration_not_found);
    }
    let (integ, served) = visible_integration(s, c, integration).await?;
    for org in served {
        if c.org(s, org).await?.require_admin().is_ok()
            || aurora_db::authz::owns_any_workspace(&s.pool, c.user_id, org).await?
        {
            return Ok(integ);
        }
    }
    Err(ApiError::forbidden(
        "You can't edit a channel list for this platform.",
    ))
}

/// The picker of the lists (C-1225): the bot's public channels plus the private ones the
/// caller's own chat account is a member of, whatever their role.
async fn rule_spaces(
    s: &AppState,
    c: &Caller,
    integration: Uuid,
    q: MySpacesQuery,
) -> Result<MySpacesList, ApiError> {
    let integ = rule_integration(s, c, integration).await?;
    let (query, limit) = search(q);
    let spaces: Vec<ListedSpace> = bot_spaces(s, integ.id, query, limit)
        .await?
        .into_iter()
        .filter(|sp| matches!(sp.space.kind, SpaceKind::Channel | SpaceKind::Private))
        .collect();
    // The private spaces the caller is in, asked only of someone with a chat account.
    let mut mine = BTreeSet::new();
    let accounts: Vec<String> = user_links::list_for_user_in(&s.pool, c.user_id, integ.id)
        .await?
        .into_iter()
        .map(|l| l.platform_user_ref)
        .collect();
    if !accounts.is_empty() {
        let private: Vec<&ListedSpace> = spaces
            .iter()
            .filter(|sp| sp.space.kind == SpaceKind::Private)
            .collect();
        let results = members_of_each(s, integ.id, &private).await;
        for (sp, r) in private.into_iter().zip(results) {
            let Ok(v) = r else { continue };
            if members_of(v)?.iter().any(|m| accounts.contains(m)) {
                mine.insert(sp.space.reference.clone());
            }
        }
    }
    Ok(MySpacesList {
        items: spaces
            .into_iter()
            .filter(|sp| sp.space.kind == SpaceKind::Channel || mine.contains(&sp.space.reference))
            .map(picker_item)
            .collect(),
    })
}

/// `GET /v1/integrations/{id}/spaces?mine=true` (C-714).
async fn my_spaces(
    s: &AppState,
    c: &Caller,
    integration: Uuid,
    q: MySpacesQuery,
) -> Result<MySpacesList, ApiError> {
    // The role first: someone who cannot bind is told so, not asked to link an account.
    let (integ, orgs) = visible_integration(s, c, integration).await?;
    let mut owns = false;
    for org in orgs {
        owns = owns || aurora_db::authz::owns_any_workspace(&s.pool, c.user_id, org).await?;
    }
    if !owns {
        return Err(ApiError::forbidden("Workspace owner role required."));
    }
    // The agent the spaces are for, held to what binding it would be.
    let agent = match q.agent_id {
        Some(agent) => {
            let agent = owned_agent(s, c, agent).await?;
            require_served(s, &integ, &agent).await?;
            Some(agent)
        }
        None => None,
    };
    let me = linked_account(s, c, &integ).await?;
    let (query, limit) = search(q);
    let spaces: Vec<ListedSpace> = bot_spaces(s, integration, query, limit)
        .await?
        .into_iter()
        .filter(|sp| bindable(&sp.space.kind))
        .collect();
    let results = members_of_each(s, integration, &spaces.iter().collect::<Vec<_>>()).await;
    if results
        .iter()
        .all(|r| matches!(r, Err(CorrelatedError::Unavailable)))
        && !results.is_empty()
    {
        return Err(unavailable());
    }
    let mut mine = Vec::new();
    for (sp, r) in spaces.into_iter().zip(results) {
        let Ok(v) = r else { continue };
        if members_of(v)?.iter().any(|m| m == &me) {
            mine.push(sp);
        }
    }
    let mut closed = match &agent {
        Some(agent) => {
            let asked = mine
                .iter()
                .map(|sp| Asked {
                    integration,
                    space_ref: sp.space.reference.clone(),
                    listed: Some(sp.space.clone()),
                })
                .collect();
            // Only spaces the caller is in are listed here.
            Some(
                closed_each(s, agent, asked, PrivateCounts::Shown)
                    .await?
                    .into_iter(),
            )
        }
        None => None,
    };
    let items = mine
        .into_iter()
        .map(|sp| MySpace {
            // Present (and `null` when open) only when an agent was named.
            closed: closed.as_mut().map(|c| c.next().flatten()),
            ..picker_item(sp)
        })
        .collect();
    Ok(MySpacesList { items })
}

/// The integration serves the **agent's** organization. Another organization's own integration
/// is as a missing one.
async fn require_served(
    s: &AppState,
    integ: &IntegrationRow,
    agent: &AgentRow,
) -> Result<(), ApiError> {
    if !integrations_repo::served(&s.pool, integ.id, agent.org_id).await? {
        return Err(if integ.is_instance() {
            super::not_served()
        } else {
            integration_not_found()
        });
    }
    Ok(())
}

/// `POST /v1/agents/{agent}/space-bindings` (C-713).
pub async fn create(
    s: &AppState,
    c: &Caller,
    agent: Uuid,
    req: CreateBindingRequest,
) -> Result<SpaceBinding, ApiError> {
    let agent = owned_agent(s, c, agent).await?;
    let (integ, _) = visible_integration(s, c, req.integration_id).await?;
    require_served(s, &integ, &agent).await?;
    // (C-1182) A space of an open-spaces platform is not a room an agent's bot is invited into.
    let manifest = aurora_db::repo::connectors::get(&s.pool, &integ.connector_id)
        .await?
        .and_then(|r| crate::domains::connectors::effective_manifest(&r));
    if super::capability_enabled(manifest.as_ref(), &integ.config, "open_spaces") {
        return Err(ApiError::unprocessable(
            "space_not_bindable",
            "Spaces on this platform can't be bound to an agent.",
        ));
    }
    let me = linked_account(s, c, &integ).await?;
    let shared = presences::list_for_agent(&s.pool, agent.id)
        .await?
        .into_iter()
        .any(|p| p.integration_id == integ.id && p.mode == "shared" && p.status == "active");
    if !shared {
        return Err(ApiError::unprocessable(
            "no_shared_presence",
            "Attach this agent to the integration's shared bot first.",
        ));
    }
    let bot_ref = integ
        .shared_bot
        .as_ref()
        .and_then(|b| b.get("platform_user_ref"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let handle = integ
        .shared_bot
        .as_ref()
        .and_then(|b| b.get("handle"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("the bot")
        .to_owned();
    let invite = || {
        let hint = format!("Invite @{handle} to the channel, then try again.");
        ApiError::conflict("bot_not_in_space", hint.clone()).with_details(json!({"hint": hint}))
    };

    // Live checks through the connector, no cached ledger.
    let space_ref = req.space_ref.trim().to_owned();
    if space_ref.is_empty() || space_ref.len() > 256 {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/space_ref",
            "invalid",
        ));
    }
    let listed = bot_spaces(s, integ.id, None, SPACES_SCAN)
        .await?
        .into_iter()
        .map(|sp| sp.space)
        .find(|sp| sp.reference == space_ref);
    if let Some(sp) = &listed
        && !bindable(&sp.kind)
    {
        return Err(not_bindable());
    }
    let members = call(
        s,
        integ.id,
        "space.members",
        json!(SpaceMembersOp {
            space_ref: space_ref.clone()
        }),
    )
    .await;
    let members = match members {
        Ok(v) => members_of(v)?,
        Err(CorrelatedError::Unavailable) => return Err(unavailable()),
        Err(CorrelatedError::Failed { code, .. }) if code == "forbidden" || code == "not_found" => {
            return Err(invite());
        }
        Err(CorrelatedError::Failed { .. }) => {
            return Err(ApiError::bad_gateway(
                "connector_error",
                "The platform could not list the space's members.",
            ));
        }
    };
    let Some(sp) = listed else {
        // Not among the bot's channels: a direct conversation the bot is in, or not the bot's.
        return Err(if members.iter().any(|m| m == &bot_ref) {
            not_bindable()
        } else {
            invite()
        });
    };
    if !members.iter().any(|m| m == &me) {
        return Err(ApiError::new(
            http::StatusCode::FORBIDDEN,
            "not_a_member",
            "You are not a member of that space.",
        ));
    }
    // (13 §5.15) After the membership check: only a member learns why a space is closed.
    let asked = Asked {
        integration: integ.id,
        space_ref: space_ref.clone(),
        listed: Some(sp.clone()),
    };
    // Open-spaces platforms were refused above.
    let facts = facts_of(s, &asked, false, &Mutex::new(BTreeSet::new())).await?;
    if let Some(closed) = closed_for(s, &agent, &integ, &facts).await? {
        return Err(space_closed(closed));
    }
    let id = Uuid::now_v7();
    let label = sanitize::label(&sp.label);
    let listen = req.listen.unwrap_or(Listen::Mentions);
    let new = repo::NewBinding {
        id,
        integration_id: integ.id,
        space_ref: &space_ref,
        space_label: &label,
        agent_id: agent.id,
        listen: listen.as_str(),
        bound_by_user_id: Some(c.user_id),
    };
    let event = AuditEvent::by(c, "space_binding.create")
        .org(agent.org_id)
        .workspace(agent.workspace_id)
        .target("space_binding", agent.id)
        .metadata(json!({"integration_id": integ.id, "space_ref": space_ref, "user_id": c.user_id, "via": "dashboard"}));
    if !bind_space(s, &new, &event).await? {
        let same = repo::active_binding(&s.pool, integ.id, &space_ref)
            .await?
            .is_some_and(|b| b.agent_id == agent.id);
        return Err(if same {
            ApiError::conflict(
                "already_bound",
                "This agent is already bound to that space.",
            )
        } else {
            ApiError::conflict(
                "space_already_bound",
                "That space already has an agent. Unbind it first.",
            )
        });
    }
    let manifest = connectors::get(&s.pool, &integ.connector_id)
        .await?
        .and_then(|r| crate::domains::connectors::effective_manifest(&r));
    let ctx = Ctx::new(integ, manifest);
    let mut conn = s
        .pool
        .acquire()
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    if let Err(e) = send::say(
        &mut conn,
        &ctx,
        &Sender::shared(),
        &space_ref,
        "",
        send::Line::Info(&format!(
            "{} is now answering in this space. Mention me to talk.",
            sanitize::label(&agent.name)
        )),
        format!("bound:{id}"),
    )
    .await
    {
        tracing::warn!(error = %e, "binding announcement not queued");
    }
    let row = repo::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::internal("Binding vanished."))?;
    // Just decided to be open.
    Ok(view(&row, None))
}

pub(super) fn integration_not_found() -> ApiError {
    ApiError::new(
        http::StatusCode::NOT_FOUND,
        "integration_not_found",
        "Integration not found.",
    )
}

fn not_bindable() -> ApiError {
    ApiError::unprocessable(
        "space_not_bindable",
        "Direct conversations cannot be bound to an agent.",
    )
}
