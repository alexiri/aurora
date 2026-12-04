use super::dto::{
    AgentLink, CreateLinkBody, CrossOrgAgent, CrossOrgLink, LinkCreator, LinkCreatorKind,
    LinkDirection, LinkPaused, LinkPeer, LinkPolicy, LinkSelf, LinkableAgent, PartnerOrganization,
    PartnerOrganizationList, PartnerOrganizationsQuery, SetDirectionBody, SetPolicyBody,
};
use super::settle::pause_line;
use crate::app::AppState;
use crate::audit::{self, AuditEvent};
use crate::domains::action_approvals::service as approvals;
use crate::domains::conversations::service::load_agent;
use crate::domains::freeze::service::ensure_agent_active;
use crate::domains::peer_tasks::service::{self as peers, Close};
use crate::http::auth::{Caller, Principal, approver_required};
use crate::http::pagination::Pagination;
use aurora_core::ApiError;
use aurora_db::DbError;
use aurora_db::authz::WorkspaceAuth;
use aurora_db::repo::agent_links::{self as repo, AgentLinkRow, NewPersonLink};
use aurora_db::repo::agents::{self, AgentRow};
use aurora_db::repo::cross_org;
use aurora_db::repo::orgs;
use aurora_db::repo::peer_tasks;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

/// The reason a removed link gives the tasks and approvals it ends (C-1085).
const UNLINKED: &str = "the link between these agents was removed";

fn link_404() -> ApiError {
    ApiError::not_found("Link not found.")
}

fn agent_404() -> ApiError {
    ApiError::not_found("Agent not found.")
}

fn stale() -> ApiError {
    ApiError::conflict("stale_revision", "The link changed since you loaded it.")
}

/// The link as seen from `me` (one of its two agents).
pub async fn view(
    conn: &mut PgConnection,
    link: &AgentLinkRow,
    me: Uuid,
) -> Result<AgentLink, ApiError> {
    let other = link.other(me).ok_or_else(link_404)?;
    let peer = agents::get(&mut *conn, other).await?.ok_or_else(link_404)?;
    let mine = agents::get(&mut *conn, me).await?.ok_or_else(link_404)?;
    let (workspace_name, creator_name) =
        repo::view_context(&mut *conn, peer.workspace_id, link.created_by_user_id).await?;
    // (P6-XORG-1) The organization of the peer, and whether the link is paused right now.
    let cross_org = mine.org_id != peer.org_id;
    let organization_name = orgs::name_of(&mut *conn, peer.org_id)
        .await?
        .unwrap_or_default();
    let paused = if cross_org {
        let (org_a, org_b) = if me == link.agent_a_id {
            (mine.org_id, peer.org_id)
        } else {
            (peer.org_id, mine.org_id)
        };
        pause_view(conn, link, org_a, org_b).await?
    } else {
        None
    };
    let created_by = if link.created_by_kind == "person" {
        LinkCreator {
            kind: LinkCreatorKind::Person,
            display_name: creator_name,
        }
    } else {
        LinkCreator {
            kind: LinkCreatorKind::Agent,
            display_name: None,
        }
    };
    Ok(AgentLink {
        id: link.id,
        revision: link.revision,
        self_side: LinkSelf {
            agent_id: me,
            policy: LinkPolicy::parse(link.policy_of(me).unwrap_or("ask")),
        },
        peer: LinkPeer {
            agent_id: peer.id,
            handle: peer.handle,
            name: peer.name,
            workspace_id: peer.workspace_id,
            workspace_name,
            organization_id: peer.org_id,
            organization_name,
            policy: LinkPolicy::parse(link.policy_of(other).unwrap_or("ask")),
        },
        direction: LinkDirection::parse(link.direction_of(me)),
        created_by,
        created_at: link.created_at,
        updated_at: link.updated_at,
        cross_org,
        paused,
    })
}

/// (P6-XORG-1) Why a link between an agent of `org_a` (the lower id) and one of `org_b` is
/// paused now, read live by the one decision (`cross_org::pause_of`).
async fn pause_view(
    conn: &mut PgConnection,
    link: &AgentLinkRow,
    org_a: Uuid,
    org_b: Uuid,
) -> Result<Option<LinkPaused>, ApiError> {
    let facts = cross_org::load(conn, &[org_a, org_b], false).await?;
    let (Some(fa), Some(fb)) = (facts.get(&org_a), facts.get(&org_b)) else {
        return Ok(None);
    };
    let (ab, ba) = repo::flows(&link.direction);
    Ok(cross_org::pause_of(fa, fb, ab, ba).map(|p| {
        let (by, other) = if p.org == fa.id {
            (&fa.name, &fb.name)
        } else {
            (&fb.name, &fa.name)
        };
        LinkPaused {
            reason: p.reason.to_owned(),
            organization_name: by.clone(),
            line: pause_line(p.reason, by, other),
        }
    }))
}

pub async fn list(s: &AppState, c: &Caller, agent: Uuid) -> Result<Vec<AgentLink>, ApiError> {
    load_agent(s, c, agent).await?;
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    let rows = repo::list_for_agent(&mut *conn, agent).await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(redact(s, c, view(&mut conn, r, agent).await?).await);
    }
    Ok(out)
}

/// Longest `q` of the partner search: no name is longer.
const PARTNER_QUERY_MAX: usize = 80;

/// Where a page of the partner search ended. It holds only what the page itself showed (the
/// list is in name order for that reason: a creation time would say more than the answer does).
#[derive(Serialize, Deserialize)]
struct NameCursor {
    n: String,
    id: Uuid,
}

impl NameCursor {
    fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).unwrap_or_default())
    }
    fn decode(s: &str) -> Option<Self> {
        let c: Self = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(s).ok()?).ok()?;
        (!c.n.contains('\0')).then_some(c)
    }
}

/// `GET /orgs/{org}/partner-organizations` (P6-XORG-3, D-552, C-1255): for the owners and admins
/// of `org` (only), every other organization's id and name, searchable, to choose partners for
/// agent links, and the names of those already chosen. Nothing else about another organization:
/// not even whether it allows links. This discloses names; it allows no link and no task.
pub async fn partner_organizations(
    s: &AppState,
    c: &Caller,
    org: Uuid,
    query: PartnerOrganizationsQuery,
) -> Result<PartnerOrganizationList, ApiError> {
    c.org(s, org).await?.require_admin()?;
    let p = Pagination::new(query.limit, None)?;
    let q = query.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
    if q.is_some_and(|q| q.chars().count() > PARTNER_QUERY_MAX || q.contains('\0')) {
        return Err(ApiError::invalid_field(
            "Invalid search.",
            "/q",
            "at most 80 characters",
        ));
    }
    let after = match query.cursor.as_deref() {
        None => None,
        Some(raw) => Some(NameCursor::decode(raw).ok_or_else(|| {
            ApiError::invalid_field("Invalid cursor.", "/cursor", "malformed cursor")
        })?),
    };
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    let mut rows = cross_org::other_org_names(
        &mut *conn,
        org,
        q,
        after.as_ref().map(|a| (a.n.as_str(), a.id)),
        p.fetch(),
    )
    .await?;
    let limit = p.limit as usize;
    let next_cursor = if rows.len() > limit {
        rows.truncate(limit);
        rows.last().map(|r| {
            NameCursor {
                n: r.name.clone(),
                id: r.id,
            }
            .encode()
        })
    } else {
        None
    };
    let partners = cross_org::partner_names(&mut conn, org).await?;
    let shown = |r: cross_org::OrgName| PartnerOrganization {
        id: r.id,
        name: r.name,
    };
    Ok(PartnerOrganizationList {
        items: rows.into_iter().map(shown).collect(),
        next_cursor,
        partners: partners.into_iter().map(shown).collect(),
    })
}

/// Most links `GET /v1/orgs/{org}/agent-links` returns.
const ORG_LINKS_MAX: i64 = 500;

/// `GET /orgs/{org}/agent-links` (P6-XORG-1, C-1251): the links between this organization's agents
/// and agents of other organizations, for the organization's owners and admins (only). Agents,
/// the other organization, direction, state and who linked; no conversation and no task text
/// (an administrator who is no workspace member reads neither side's conversations, D-538).
pub async fn org_links(s: &AppState, c: &Caller, org: Uuid) -> Result<Vec<CrossOrgLink>, ApiError> {
    c.org(s, org).await?.require_admin()?;
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    let rows = cross_org::links_of_org(&mut *conn, org, ORG_LINKS_MAX).await?;
    let mut ids: Vec<Uuid> = rows.iter().flat_map(|r| [r.a_org_id, r.b_org_id]).collect();
    ids.sort();
    ids.dedup();
    let facts = cross_org::load(&mut conn, &ids, false).await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let mine_is_a = r.a_org_id == org;
        let (me_id, me_name, me_handle, other_org, other_id, other_name, other_handle) =
            if mine_is_a {
                (
                    r.agent_a_id,
                    r.a_name,
                    r.a_handle,
                    r.b_org_id,
                    r.agent_b_id,
                    r.b_name,
                    r.b_handle,
                )
            } else {
                (
                    r.agent_b_id,
                    r.b_name,
                    r.b_handle,
                    r.a_org_id,
                    r.agent_a_id,
                    r.a_name,
                    r.a_handle,
                )
            };
        let direction = match (r.direction.as_str(), mine_is_a) {
            ("a_to_b", true) | ("b_to_a", false) => LinkDirection::Outgoing,
            ("a_to_b", false) | ("b_to_a", true) => LinkDirection::Incoming,
            _ => LinkDirection::Both,
        };
        let paused = match (facts.get(&r.a_org_id), facts.get(&r.b_org_id)) {
            (Some(fa), Some(fb)) => {
                let (ab, ba) = repo::flows(&r.direction);
                cross_org::pause_of(fa, fb, ab, ba).map(|p| {
                    let (by, other) = if p.org == fa.id {
                        (&fa.name, &fb.name)
                    } else {
                        (&fb.name, &fa.name)
                    };
                    LinkPaused {
                        reason: p.reason.to_owned(),
                        organization_name: by.clone(),
                        line: pause_line(p.reason, by, other),
                    }
                })
            }
            _ => None,
        };
        let created_by = if r.created_by_kind == "person" {
            LinkCreator {
                kind: LinkCreatorKind::Person,
                display_name: r.created_by_name,
            }
        } else {
            LinkCreator {
                kind: LinkCreatorKind::Agent,
                display_name: None,
            }
        };
        out.push(CrossOrgLink {
            id: r.link_id,
            agent: CrossOrgAgent {
                agent_id: me_id,
                name: me_name,
                handle: me_handle,
            },
            other_organization_id: other_org,
            other_organization_name: facts
                .get(&other_org)
                .map(|f| f.name.clone())
                .unwrap_or_default(),
            other_agent: CrossOrgAgent {
                agent_id: other_id,
                name: other_name,
                handle: other_handle,
            },
            direction,
            state: if paused.is_some() { "paused" } else { "active" }.to_owned(),
            paused,
            created_by,
            created_at: r.created_at,
        });
    }
    Ok(out)
}

/// (P6-XORG-1) The audit event(s) of a change to a link: one row in the log of `mine`'s
/// organization, and for a link across organizations one in **each** organization's log, with
/// the other organization's name and both agents' names (never any task text).
async fn link_events(
    conn: &mut PgConnection,
    c: &Caller,
    action: &str,
    link_id: Uuid,
    (mine, peer): (&AgentRow, &AgentRow),
    meta: serde_json::Value,
) -> Result<Vec<AuditEvent>, ApiError> {
    let event = |a: &AgentRow, m: serde_json::Value| {
        AuditEvent::by(c, action)
            .org(a.org_id)
            .workspace(a.workspace_id)
            .target("agent_link", link_id)
            .metadata(m)
    };
    if mine.org_id == peer.org_id {
        return Ok(vec![event(mine, meta)]);
    }
    let names = [
        orgs::name_of(&mut *conn, mine.org_id)
            .await?
            .unwrap_or_default(),
        orgs::name_of(&mut *conn, peer.org_id)
            .await?
            .unwrap_or_default(),
    ];
    let with = |me: &AgentRow, other: &AgentRow, other_org: &str| {
        let mut m = meta.clone();
        m["cross_organization"] = json!(true);
        m["other_organization"] = json!(other_org);
        m["agent"] = json!(peers::agent_label(me));
        m["other_agent"] = json!(peers::agent_label(other));
        event(me, m)
    };
    Ok(vec![
        with(mine, peer, &names[1]),
        with(peer, mine, &names[0]),
    ])
}

/// (P6-XORG-1) A reader who cannot use the peer's workspace of a link across organizations does
/// not read its name: the other organization's workspaces stay theirs (name, handle and
/// organization of the peer agent are what the link shows).
async fn redact(s: &AppState, c: &Caller, mut l: AgentLink) -> AgentLink {
    if l.cross_org && access(s, c, l.peer.workspace_id).await.is_none() {
        l.peer.workspace_name = String::new();
    }
    l
}

/// `PUT /agent-links/{id}/policy` (C-29): sets the named agent's side; the caller needs
/// `can_use` on that agent's workspace and cannot touch the other side.
pub async fn set_policy(
    s: &AppState,
    c: &Caller,
    id: Uuid,
    b: SetPolicyBody,
) -> Result<AgentLink, ApiError> {
    let link = repo::get(&s.pool, id).await?.ok_or_else(link_404)?;
    if link.policy_of(b.agent_id).is_none() {
        return Err(link_404());
    }
    let agent = load_agent(s, c, b.agent_id).await.map_err(|e| {
        if e.status() == http::StatusCode::NOT_FOUND {
            link_404()
        } else {
            e
        }
    })?;
    // (FIX-110, docs/07 §Agent links, RFE-012) Consenting to cross-workspace messaging (`allow`)
    // is an approver's decision; `ask` and `blocked` only restrict and stay with `can_use`.
    if b.policy == LinkPolicy::Allow {
        let auth = c.workspace(s, agent.workspace_id).await?;
        crate::http::auth::require_approve(&auth)?;
    }
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let cur = repo::get_for_update(&mut tx, id)
        .await?
        .ok_or_else(link_404)?;
    if cur.revision != b.revision {
        return Err(stale());
    }
    let row = repo::set_policy(&mut tx, id, b.agent_id, b.policy.as_str(), Some(b.revision))
        .await?
        .ok_or_else(stale)?;
    let out = view(&mut tx, &row, b.agent_id).await?;
    let peer = agents::get(&mut *tx, row.other(b.agent_id).ok_or_else(link_404)?)
        .await?
        .ok_or_else(link_404)?;
    let evs = link_events(
        &mut tx,
        c,
        "agent_link.policy",
        id,
        (&agent, &peer),
        json!({"agent_id": b.agent_id, "from": cur.policy_of(b.agent_id),
            "to": b.policy.as_str()}),
    )
    .await?;
    audit::commit_critical_many(tx, &evs).await?;
    Ok(redact(s, c, out).await)
}

// ---------------------------------------------------------------- people link agents (C-1085)

/// The caller's access to a workspace, any refusal collapsed to `None` (SEC-142: nothing about
/// an agent the caller cannot use is revealed, not even a key's `workspace_mismatch`).
async fn access(s: &AppState, c: &Caller, ws: Uuid) -> Option<WorkspaceAuth> {
    c.workspace(s, ws).await.ok()
}

/// `GET /agents/{agent}/linkable` (C-1085): same-organization agents of the workspaces the
/// caller can use; name, handle and workspace only.
pub async fn linkable(
    s: &AppState,
    c: &Caller,
    agent: Uuid,
) -> Result<Vec<LinkableAgent>, ApiError> {
    let me = load_agent(s, c, agent).await?;
    let only_workspace = match &c.principal {
        Principal::ApiKey {
            workspace_id: Some(w),
            ..
        } => Some(*w),
        _ => None,
    };
    // (P6-XORG-1) Other organizations only where the one predicate holds with the agent's own;
    // the workspaces among them are the caller's own-right ones (the query joins them).
    // (P6-XORG-1 security review) An API key is confined to its organization (an org key reads
    // another organization's workspace as unknown, and could never create such a link): it
    // lists no other organization's agents, whatever its owner may use elsewhere.
    let mut orgs = vec![me.org_id];
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    let mine = if matches!(c.principal, Principal::ApiKey { .. }) {
        Vec::new()
    } else {
        repo::user_orgs(&mut *conn, c.user_id).await?
    };
    let candidates: Vec<Uuid> = mine.into_iter().filter(|o| *o != me.org_id).collect();
    if !candidates.is_empty() {
        let mut ids = candidates.clone();
        ids.push(me.org_id);
        let facts = cross_org::load(&mut conn, &ids, false).await?;
        if let Some(own) = facts.get(&me.org_id) {
            orgs.extend(candidates.iter().filter(|o| {
                facts
                    .get(o)
                    .is_some_and(|other| cross_org::allowed_between(own, other))
            }));
        }
    }
    drop(conn);
    let rows = repo::linkable(&s.pool, c.user_id, &orgs, me.id, only_workspace).await?;
    Ok(rows
        .into_iter()
        .map(|r| LinkableAgent {
            agent_id: r.agent_id,
            name: r.name,
            handle: r.handle,
            workspace_id: r.workspace_id,
            workspace_name: r.workspace_name,
            linked: r.linked,
            hosted: r.hosted,
            frozen: r.frozen,
            cross_org: r.org_id != me.org_id,
            organization_id: r.org_id,
            organization_name: r.org_name,
        })
        .collect())
}

/// Starting policy of a side the creator links (SEC-142, FIX-110): `allow` is an approver's
/// consent; anyone else leaves the side at `ask`. The creator never sets `blocked`.
fn starting_policy(auth: &WorkspaceAuth) -> &'static str {
    if auth.can_approve() { "allow" } else { "ask" }
}

/// `POST /agents/{agent}/links` (C-1085). `(created, link)`: `false` with the existing link when
/// the pair is linked already with the same direction.
pub async fn create(
    s: &AppState,
    c: &Caller,
    agent: Uuid,
    b: CreateLinkBody,
) -> Result<(bool, AgentLink), ApiError> {
    let me = load_agent(s, c, agent).await?;
    if b.peer_agent_id == me.id {
        return Err(ApiError::conflict(
            "link_self",
            "An agent cannot be linked to itself.",
        ));
    }
    let me_auth = c.workspace(s, me.workspace_id).await?;
    let peer = agents::get(&s.pool, b.peer_agent_id)
        .await?
        .ok_or_else(agent_404)?;
    let cross = peer.org_id != me.org_id;
    if cross {
        // (P6-XORG-1) An agent of another organization is an unknown agent unless the one
        // predicate holds for the two organizations, and the caller has access to both
        // workspaces in their own right (an organization role never counts, on either side).
        // An API key is confined to its organization: never a link out of it (review).
        if matches!(c.principal, Principal::ApiKey { .. }) {
            return Err(agent_404());
        }
        let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
        if !cross_org::cross_org_allowed(&mut conn, me.org_id, peer.org_id, false).await? {
            return Err(agent_404());
        }
        for ws in [me.workspace_id, peer.workspace_id] {
            if aurora_db::authz::own_access(&mut *conn, c.user_id, ws)
                .await?
                .is_none()
            {
                return Err(agent_404());
            }
        }
    }
    let peer_auth = access(s, c, peer.workspace_id)
        .await
        .ok_or_else(agent_404)?;
    if me.kind != "hosted" || peer.kind != "hosted" {
        return Err(ApiError::conflict(
            "not_hosted",
            "Only agents that run on Aurora can be linked.",
        ));
    }
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    ensure_agent_active(&mut tx, me.id).await?;
    ensure_agent_active(&mut tx, peer.id).await?;
    let direction = repo::stored_direction(me.id, peer.id, b.direction.into());
    if cross {
        // (P6-XORG-1) The organizations' rows are locked while the decision is made and the
        // link written, so a switch-off cannot slip between them; each organization's reach is
        // brought up to date first, so the governance gate compares what holds now.
        let mut ids = [me.org_id, peer.org_id];
        ids.sort();
        for org in ids {
            crate::domains::governance::service::refresh_reach(s, &mut tx, org).await?;
        }
        let facts = cross_org::load(&mut tx, &ids, true).await?;
        let (Some(fm), Some(fp)) = (facts.get(&me.org_id), facts.get(&peer.org_id)) else {
            return Err(agent_404());
        };
        let (ab, ba) = repo::flows(direction);
        // The gate is read for each flow the link would allow, receiver by receiver.
        let (flow_me_to_peer, flow_peer_to_me) = if me.id < peer.id { (ab, ba) } else { (ba, ab) };
        if !cross_org::allowed_between(fm, fp) {
            return Err(agent_404());
        }
        if let Some(p) = cross_org::pause_of(fm, fp, flow_me_to_peer, flow_peer_to_me) {
            // Only the governance gate is left once the predicate holds.
            debug_assert_eq!(p.reason, "governance_gate");
            return Err(ApiError::unprocessable(
                "governance_gate",
                "A rule for links between organizations requires an organization that hands \
                 tasks to another to have model governance at least as strict as that \
                 organization's. This link would break it.",
            ));
        }
    }
    let (policy_me, policy_peer) = (starting_policy(&me_auth), starting_policy(&peer_auth));
    let Some(row) = repo::create_by_person(
        &mut tx,
        &NewPersonLink {
            x: me.id,
            policy_x: policy_me,
            y: peer.id,
            policy_y: policy_peer,
            direction,
            user_id: c.user_id,
        },
    )
    .await?
    else {
        let cur = repo::get_pair(&mut *tx, me.id, peer.id)
            .await?
            .ok_or_else(|| ApiError::internal("Link vanished."))?;
        if cur.direction != direction {
            return Err(ApiError::conflict(
                "link_exists",
                "These agents are linked already with another direction; change it instead.",
            )
            .with_details(json!({ "link_id": cur.id })));
        }
        let out = view(&mut tx, &cur, me.id).await?;
        tx.commit().await.map_err(DbError::from)?;
        return Ok((false, out));
    };
    let out = view(&mut tx, &row, me.id).await?;
    let evs = link_events(
        &mut tx,
        c,
        "agent_link.create",
        row.id,
        (&me, &peer),
        json!({
            "agent_a_id": row.agent_a_id, "agent_b_id": row.agent_b_id,
            "direction": row.direction, "policy_a": row.policy_a, "policy_b": row.policy_b,
            "via": "person",
        }),
    )
    .await?;
    audit::commit_critical_many(tx, &evs).await?;
    Ok((true, out))
}

/// Both agents of a link, for a caller who can use at least one side; `None` (404) otherwise.
struct Sides {
    a: AgentRow,
    b: AgentRow,
    a_auth: Option<WorkspaceAuth>,
    b_auth: Option<WorkspaceAuth>,
}

async fn sides(s: &AppState, c: &Caller, link: &AgentLinkRow) -> Result<Sides, ApiError> {
    let a = agents::get(&s.pool, link.agent_a_id)
        .await?
        .ok_or_else(link_404)?;
    let b = agents::get(&s.pool, link.agent_b_id)
        .await?
        .ok_or_else(link_404)?;
    let a_auth = access(s, c, a.workspace_id).await;
    let b_auth = access(s, c, b.workspace_id).await;
    if a_auth.is_none() && b_auth.is_none() {
        return Err(link_404());
    }
    Ok(Sides {
        a,
        b,
        a_auth,
        b_auth,
    })
}

/// `PUT /agent-links/{id}/direction` (C-1085). Narrowing needs `can_use` of `agent_id`'s side;
/// widening (any new flow) needs `can_approve` on both sides.
pub async fn set_direction(
    s: &AppState,
    c: &Caller,
    id: Uuid,
    b: SetDirectionBody,
) -> Result<AgentLink, ApiError> {
    let link = repo::get(&s.pool, id).await?.ok_or_else(link_404)?;
    let Some(peer_id) = link.other(b.agent_id) else {
        return Err(link_404());
    };
    let sd = sides(s, c, &link).await?;
    let (me, me_auth, peer, peer_auth) = if b.agent_id == link.agent_a_id {
        (&sd.a, sd.a_auth, &sd.b, sd.b_auth)
    } else {
        (&sd.b, sd.b_auth, &sd.a, sd.a_auth)
    };
    let me_auth = me_auth.ok_or_else(link_404)?;
    let direction = repo::stored_direction(me.id, peer_id, b.direction.into());
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let cur = repo::get_for_update(&mut tx, id)
        .await?
        .ok_or_else(link_404)?;
    if cur.revision != b.revision {
        return Err(stale());
    }
    if cur.direction == direction {
        let out = view(&mut tx, &cur, me.id).await?;
        tx.commit().await.map_err(DbError::from)?;
        // (P6-XORG-1 review) The unchanged answer is redacted like every other.
        return Ok(redact(s, c, out).await);
    }
    if repo::direction_widens(&cur.direction, direction) {
        // It gives an agent more reach: an approver of each side consents (SEC-142).
        if !me_auth.can_approve() {
            return Err(approver_required(Some(me.org_id), Some(me.workspace_id)));
        }
        if !peer_auth.is_some_and(|a| a.can_approve()) {
            return Err(approver_required(
                Some(peer.org_id),
                Some(peer.workspace_id),
            ));
        }
        // (P6-XORG-1) A new flow across organizations must pass the receiving side's governance
        // gate too, as at creation (the organizations' rows locked for the decision).
        if me.org_id != peer.org_id {
            let mut ids = [me.org_id, peer.org_id];
            ids.sort();
            for org in ids {
                crate::domains::governance::service::refresh_reach(s, &mut tx, org).await?;
            }
            let facts = cross_org::load(&mut tx, &ids, true).await?;
            if let (Some(fm), Some(fp)) = (facts.get(&me.org_id), facts.get(&peer.org_id)) {
                let (ab, ba) = repo::flows(direction);
                let (to_peer, from_peer) = if me.id < peer.id { (ab, ba) } else { (ba, ab) };
                if cross_org::allowed_between(fm, fp)
                    && cross_org::pause_of(fm, fp, to_peer, from_peer).is_some()
                {
                    return Err(ApiError::unprocessable(
                        "governance_gate",
                        "A rule for links between organizations requires an organization that \
                         hands tasks to another to have model governance at least as strict as \
                         that organization's. This direction would break it.",
                    ));
                }
            }
        }
    }
    let row = repo::set_direction(&mut tx, id, direction, b.revision)
        .await?
        .ok_or_else(stale)?;
    let out = view(&mut tx, &row, me.id).await?;
    let evs = link_events(
        &mut tx,
        c,
        "agent_link.direction",
        id,
        (me, peer),
        json!({
            "agent_a_id": row.agent_a_id, "agent_b_id": row.agent_b_id,
            "from": cur.direction, "to": row.direction,
        }),
    )
    .await?;
    audit::commit_critical_many(tx, &evs).await?;
    // (P6-XORG-1 review) A narrower direction can end a pause (a flow the gate refused is gone):
    // the stored state, the home peers and the audit rows follow at once, not at the next sweep.
    if me.org_id != peer.org_id {
        super::settle::settle_state(s, &[me.org_id]).await;
    }
    Ok(redact(s, c, out).await)
}

/// `DELETE /agent-links/{id}` (C-1085): `can_use` on either side. Cancels the pair's queued,
/// then open, tasks with the platform's line, expires its pending `message_agent` approvals and
/// deletes the row, in one transaction under the link's row lock.
pub async fn delete(s: &AppState, c: &Caller, id: Uuid) -> Result<(), ApiError> {
    let link = repo::get(&s.pool, id).await?.ok_or_else(link_404)?;
    let sd = sides(s, c, &link).await?;
    let audit_side = if sd.a_auth.is_some() { &sd.a } else { &sd.b };
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    // (FIX-257) The task conversations the closes below write into come before the link.
    peers::lock_link_origins(&mut tx, id).await?;
    let cur = repo::get_for_update(&mut tx, id)
        .await?
        .ok_or_else(link_404)?;
    let mut cancelled = 0u32;
    for task_id in repo::active_task_ids(&mut tx, id).await? {
        let Some(task) = peer_tasks::get(&mut *tx, task_id).await? else {
            continue;
        };
        if peers::close_with_promotion(&mut tx, &task, &Close::Cancelled(Some(UNLINKED)))
            .await?
            .is_some()
        {
            cancelled += 1;
        }
    }
    let mut expired = 0u32;
    for approval in repo::lock_pending_approval_ids(&mut tx, id).await? {
        if approvals::expire_with_reason(&mut tx, approval, Some(UNLINKED)).await? {
            expired += 1;
        }
    }
    if !repo::delete(&mut tx, id).await? {
        return Err(link_404());
    }
    let other_side = if std::ptr::eq(audit_side, &sd.a) {
        &sd.b
    } else {
        &sd.a
    };
    let evs = link_events(
        &mut tx,
        c,
        "agent_link.delete",
        id,
        (audit_side, other_side),
        json!({
            "agent_a_id": cur.agent_a_id, "agent_b_id": cur.agent_b_id,
            "cancelled_tasks": cancelled, "expired_approvals": expired,
        }),
    )
    .await?;
    audit::commit_critical_many(tx, &evs).await?;
    Ok(())
}
