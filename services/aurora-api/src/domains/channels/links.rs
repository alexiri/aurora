//! User links and DM defaults (docs/13 §5.9; C-36, C-37).

use super::dto::*;
use crate::app::AppState;
use crate::audit::{self, AuditEvent};
use crate::http::auth::{Caller, SessionCaller};
use crate::http::pagination::{Page, Pagination};
use aurora_core::ApiError;
use aurora_core::token;
use aurora_db::repo::user_links::{self as repo, UserLinkRow};
use aurora_db::repo::{agents, channel_integrations as integ_repo, channel_presences, dm_defaults};
use aurora_db::repo::{link_requests, reach_grants};
use aurora_db::{DbError, authz, conflict_code};
use serde_json::json;
use uuid::Uuid;

use super::integrations::{
    Rights, integration_event, load_admin, load_by_scope, only_instance_admins,
};

const LINK_CONSTRAINT: &str = "user_links_integration_id_platform_user_ref_key";
const REF_MAX: usize = 512;

fn view(r: &UserLinkRow) -> UserLink {
    UserLink {
        id: r.id,
        integration_id: r.integration_id,
        connector_id: r.connector_id.clone(),
        tenant_label: r.tenant_label.clone(),
        platform_user_ref: r.platform_user_ref.clone(),
        user: UserRef {
            id: r.user_id,
            display_name: r.user_display_name.clone(),
        },
        method: LinkMethod::parse(&r.method),
        created_at: r.created_at,
        orgs: None,
    }
}

fn already_linked() -> ApiError {
    ApiError::conflict(
        "already_linked",
        "That platform user is already linked to an Aurora user.",
    )
}

// ------------------------------------------------------------------ admin links

/// (C-1218) Every link for whoever may change the integration; an owner or admin of an offered
/// organization sees only the links of their own organization's members (SEC-183 (3)).
pub async fn list_for_integration(
    s: &AppState,
    c: &Caller,
    integration: Uuid,
    p: Pagination,
) -> Result<Page<UserLink>, ApiError> {
    // Managing an instance integration is the instance administrator's alone: only that list
    // says which organizations each person is there through.
    let mut name_orgs = false;
    let rows = match load_by_scope(s, c, integration).await? {
        (integ, Rights::Manage) => {
            name_orgs = integ.is_instance();
            repo::page_for_integration(&s.pool, integration, p.after_key(), p.fetch()).await?
        }
        (_, Rights::Offered(orgs)) => {
            repo::page_for_integration_members(
                &s.pool,
                integration,
                &orgs,
                p.after_key(),
                p.fetch(),
            )
            .await?
        }
    };
    let page = Page::from_rows(rows, p.limit, |r| (r.created_at, r.id));
    let mut items: Vec<UserLink> = page.items.iter().map(view).collect();
    if name_orgs {
        let users: Vec<Uuid> = items.iter().map(|l| l.user.id).collect();
        let mut served = served_orgs_of(s, integration, &users).await?;
        for l in &mut items {
            // A person may have two links; each carries the list.
            l.orgs = Some(
                served
                    .iter_mut()
                    .filter(|(user, _)| *user == l.user.id)
                    .map(|(_, org)| org.clone())
                    .collect(),
            );
        }
    }
    Ok(Page {
        items,
        next_cursor: page.next_cursor,
    })
}

/// For each of `users`, the organizations the integration serves ([`integ_repo::served_sql`])
/// that they are an active member of, by name.
async fn served_orgs_of(
    s: &AppState,
    integration: Uuid,
    users: &[Uuid],
) -> Result<Vec<(Uuid, IntegrationOrg)>, ApiError> {
    let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT m.user_id, o.id, o.name
           FROM org_members m
           JOIN organizations o ON o.id = m.org_id
           JOIN channel_integrations i ON i.id = $1
          WHERE m.user_id = ANY($2) AND m.status = 'active' AND {}
          ORDER BY o.name, o.id",
        integ_repo::served_sql("i", "o.id")
    )))
    .bind(integration)
    .bind(users)
    .fetch_all(&s.pool)
    .await
    .map_err(DbError::from)?;
    Ok(rows
        .into_iter()
        .map(|(user, id, name)| (user, IntegrationOrg { id, name }))
        .collect())
}

/// (FIX-193, C-1053) Queues one `user.lookup { user_ref }` for a new link so its handle gets
/// cached (the result handler in `connectors/ops.rs` writes it). Queued work only, never waited
/// for; best-effort: any problem is logged at debug and the link is unaffected. The dedupe key
/// is per link, so a link created again later looks up again.
pub async fn queue_handle_lookup(
    conn: &mut sqlx::PgConnection,
    integration: Uuid,
    link_id: Uuid,
    platform_user_ref: &str,
) {
    let op = crate::domains::connectors::ops::NewOp {
        kind: "user.lookup".to_owned(),
        connector_id: None,
        integration_id: Some(integration),
        presence_id: None,
        payload: json!(aurora_protocol::connector::UserLookupOp {
            user_ref: Some(platform_user_ref.to_owned()),
            query: None,
            limit: Some(1),
        }),
        dedupe_key: Some(format!("link-handle:{link_id}")),
    };
    let mut sp = match sqlx::Connection::begin(&mut *conn).await {
        Ok(sp) => sp,
        Err(e) => {
            tracing::debug!(error = %e, "link handle lookup not queued");
            return;
        }
    };
    match crate::domains::connectors::ops::enqueue(&mut sp, op).await {
        Ok(_) => {
            if let Err(e) = sp.commit().await {
                tracing::debug!(error = %e, "link handle lookup not queued");
            }
        }
        Err(e) => {
            tracing::debug!(error = %e.message(), "link handle lookup not queued");
            let _ = sp.rollback().await;
        }
    }
}

pub async fn admin_create(
    s: &AppState,
    c: &Caller,
    integration: Uuid,
    req: CreateUserLinkRequest,
) -> Result<UserLink, ApiError> {
    let integ = load_admin(s, c, integration).await?;
    let refl = req.platform_user_ref.trim();
    if refl.is_empty() || refl.chars().count() > REF_MAX {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/platform_user_ref",
            "must be 1-512 characters",
        ));
    }
    // (13 §5.14 *Linking*) An active member of a served organization.
    if !integ_repo::is_member_of_served_org(&s.pool, integration, req.user_id).await? {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/user_id",
            if integ.is_instance() {
                "not an active member of an organization that uses this platform"
            } else {
                "not an active member of the organization"
            },
        ));
    }
    let mut tx = audit::begin(s).await?;
    if backs_an_agent(&mut tx, integration, refl).await? {
        return Err(account_belongs_to_agent());
    }
    let id = repo::insert(&mut *tx, integration, refl, req.user_id, "admin")
        .await
        .map_err(|e| conflict_code(e, &[(LINK_CONSTRAINT, "already_linked")]))?;
    queue_handle_lookup(&mut tx, integration, id, refl).await;
    let ev = integration_event(c, integ.owner_org(), "user_link.create")
        .target("user_link", id)
        .metadata(
            json!({"integration_id": integration, "user_id": req.user_id, "method": "admin"}),
        );
    audit::commit_critical(tx, &ev).await?;
    let row = repo::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::internal("Link vanished."))?;
    Ok(view(&row))
}

pub async fn admin_delete(s: &AppState, c: &Caller, id: Uuid) -> Result<(), ApiError> {
    let not_found = || ApiError::not_found("Link not found.");
    let row = repo::get(&s.pool, id).await?.ok_or_else(not_found)?;
    match row.org_id {
        Some(org) => c.org(s, org).await?.require_admin()?,
        // (C-1218) An instance integration's links are the instance administrator's. An
        // organization sees its own members' links, so only for those is it told why not;
        // anything else is not there for the caller.
        None => match load_by_scope(s, c, row.integration_id).await {
            Ok((_, Rights::Manage)) => {}
            Ok((_, Rights::Offered(orgs))) => {
                for org in orgs {
                    if authz::org_membership(&s.pool, row.user_id, org)
                        .await?
                        .is_some()
                    {
                        return Err(only_instance_admins());
                    }
                }
                return Err(not_found());
            }
            Err(_) => return Err(not_found()),
        },
    }
    let ev = integration_event(c, row.org_id, "user_link.delete")
        .target("user_link", id)
        .metadata(json!({"integration_id": row.integration_id, "user_id": row.user_id}));
    remove(s, &row, &ev).await?;
    Ok(())
}

/// Delete a link with its DM default and its (security-critical) audit row, atomically.
async fn remove(s: &AppState, row: &UserLinkRow, ev: &AuditEvent) -> Result<(), ApiError> {
    let mut tx = audit::begin(s).await?;
    repo::delete(&mut *tx, row.id).await?;
    dm_defaults::delete(&mut *tx, row.integration_id, &row.platform_user_ref).await?;
    // (P4-UTOK, D-284(a)) A token of that account ends with the link, in the same transaction.
    let discards = crate::domains::user_tokens::end::for_link(
        &mut tx,
        row.user_id,
        row.integration_id,
        &ev.actor,
    )
    .await?;
    audit::commit_critical(tx, ev).await?;
    discards.run(s).await;
    Ok(())
}

// --------------------------------------------------------------------- my links

pub async fn mine(s: &AppState, c: &SessionCaller) -> Result<Vec<UserLink>, ApiError> {
    Ok(repo::list_for_user(&s.pool, c.user_id)
        .await?
        .iter()
        .map(view)
        .collect())
}

pub async fn delete_mine(s: &AppState, c: &SessionCaller, id: Uuid) -> Result<(), ApiError> {
    let row = repo::get(&s.pool, id)
        .await?
        .filter(|r| r.user_id == c.user_id)
        .ok_or_else(|| ApiError::not_found("Link not found."))?;
    // On an instance integration the link belongs to no organization: the instance log.
    let ev = AuditEvent::by(c, "user_link.delete")
        .org_opt(row.org_id)
        .target("user_link", id)
        .metadata(json!({"integration_id": row.integration_id, "self": true}));
    remove(s, &row, &ev).await?;
    Ok(())
}

/// (D-542, SEC-185 (1)) While an account is an agent identity in the integration's account
/// scope (a dedicated presence's, or a shared bot), nobody links it as their own. Takes the
/// account's lock, so call it in the transaction that inserts the link.
pub(super) async fn backs_an_agent(
    conn: &mut sqlx::PgConnection,
    integration: Uuid,
    platform_user_ref: &str,
) -> Result<bool, aurora_db::DbError> {
    channel_presences::lock_account(conn, integration, platform_user_ref).await?;
    let scope = super::account_scope(conn, integration, None).await?;
    channel_presences::account_in_use(conn, &scope, platform_user_ref, None).await
}

/// It names no agent, workspace or organization.
fn account_belongs_to_agent() -> ApiError {
    ApiError::unprocessable(
        "account_belongs_to_agent",
        "This chat account belongs to an agent, so nobody can link it.",
    )
}

fn link_expired() -> ApiError {
    ApiError::gone("link_expired", "This link has expired or was already used.")
}

/// Who may link their chat account on an integration, and choose who answers them there: an
/// active member of an organization it serves (13 §5.14 *Linking*). Anyone else is 403
/// `not_org_member` on an instance integration; on an organization's own, that organization is
/// not there for them.
async fn require_linker(
    s: &AppState,
    c: &SessionCaller,
    integ: &integ_repo::IntegrationRow,
) -> Result<(), ApiError> {
    if integ_repo::is_member_of_served_org(&s.pool, integ.id, c.user_id).await? {
        return Ok(());
    }
    Err(if integ.is_instance() {
        ApiError::new(
            http::StatusCode::FORBIDDEN,
            "not_org_member",
            "You are not a member of an organization that uses this platform.",
        )
    } else {
        ApiError::not_found("Organization not found.")
    })
}

/// `GET /channel-links/preview?token=` (FIX-112): which chat account the link binds, so the person
/// confirms knowingly. Same 410 for unknown/used/expired tokens; the caller must be someone who
/// could confirm it ([`require_linker`]), so the page never describes a chat account to
/// someone who could not link it.
pub async fn preview(
    s: &AppState,
    c: &SessionCaller,
    token_text: &str,
) -> Result<LinkPreview, ApiError> {
    if !token_text.starts_with("aui_") || token_text.len() > 256 {
        return Err(link_expired());
    }
    let lr = link_requests::get_by_hash(&s.pool, &token::hash(token_text))
        .await?
        .filter(|lr| !lr.used && !lr.expired)
        .ok_or_else(link_expired)?;
    let integ = integ_repo::get(&s.pool, lr.integration_id)
        .await?
        .ok_or_else(link_expired)?;
    require_linker(s, c, &integ).await?;
    Ok(LinkPreview {
        integration_id: integ.id,
        connector_id: integ.connector_id,
        tenant_label: integ.tenant_label,
        platform_user_ref: lr.platform_user_ref,
        platform_display_name: lr.platform_display_name,
        platform_email_hint: lr.platform_email_hint,
        expires_at: lr.expires_at,
    })
}

/// `POST /channel-links/confirm` (C-36): unknown, used and expired tokens all answer 410. The
/// request repeats the platform user the page showed and is refused if it is not the token's.
pub async fn confirm(
    s: &AppState,
    c: &SessionCaller,
    req: ConfirmLinkRequest,
) -> Result<UserLink, ApiError> {
    let expired = link_expired;
    if !req.token.starts_with("aui_") || req.token.len() > 256 {
        return Err(expired());
    }
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let lr = link_requests::get_for_update_by_hash(&mut tx, &token::hash(&req.token))
        .await?
        .ok_or_else(expired)?;
    if lr.used || lr.expired {
        return Err(expired());
    }
    let integ = integ_repo::get(&mut *tx, lr.integration_id)
        .await?
        .ok_or_else(expired)?;
    require_linker(s, c, &integ).await?;
    if req.platform_user_ref != lr.platform_user_ref {
        return Err(ApiError::unprocessable(
            "link_reference_mismatch",
            "That is not the chat account this link was made for.",
        ));
    }
    let existing = repo::user_link_for(&mut *tx, lr.integration_id, &lr.platform_user_ref).await?;
    let link_id = match existing {
        Some(l) if l.user_id == c.user_id => l.id,
        Some(_) => return Err(already_linked()),
        None => {
            if backs_an_agent(&mut tx, lr.integration_id, &lr.platform_user_ref).await? {
                return Err(account_belongs_to_agent());
            }
            let id = repo::insert(
                &mut *tx,
                lr.integration_id,
                &lr.platform_user_ref,
                c.user_id,
                "sign_in_link",
            )
            .await
            .map_err(|e| conflict_code(e, &[(LINK_CONSTRAINT, "already_linked")]))?;
            queue_handle_lookup(&mut tx, lr.integration_id, id, &lr.platform_user_ref).await;
            id
        }
    };
    // (FIX-220, C-36) The agent the person chose answers their DMs: the same rule and the same
    // transaction as the link. A refusal here ends the whole confirm; nothing is kept, the token
    // stays usable.
    let chosen = match req.agent_id {
        Some(agent_id) => {
            let refs = [lr.platform_user_ref.clone()];
            let (agent, attached) =
                agent_choice(&mut tx, c.user_id, &integ, agent_id, &refs).await?;
            dm_defaults::upsert(&mut *tx, integ.id, &lr.platform_user_ref, agent.id).await?;
            Some((agent, attached))
        }
        None => None,
    };
    link_requests::mark_used(&mut *tx, lr.id, c.user_id).await?;
    // On an instance integration the link belongs to no organization: the instance log.
    let ev = AuditEvent::by(c, "user_link.create")
        .org_opt(integ.owner_org())
        .target("user_link", link_id)
        .metadata(json!({"integration_id": integ.id, "method": "sign_in_link"}));
    audit::commit_critical(tx, &ev).await?;
    if let Some((agent, Some(p))) = &chosen {
        super::presences::audit_shared_attach(s, c, agent, *p, integ.id, "link");
    }
    let row = repo::get(&s.pool, link_id)
        .await?
        .ok_or_else(|| ApiError::internal("Link vanished."))?;
    Ok(view(&row))
}

// ------------------------------------------------------------------ DM defaults

pub async fn dm_defaults_list(s: &AppState, c: &SessionCaller) -> Result<Vec<DmDefault>, ApiError> {
    let mut out = Vec::new();
    for l in repo::list_for_user(&s.pool, c.user_id).await? {
        let d = dm_defaults::get(&s.pool, l.integration_id, &l.platform_user_ref).await?;
        out.push(DmDefault {
            integration_id: l.integration_id,
            platform_user_ref: l.platform_user_ref,
            agent_id: d.map(|d| d.agent_id),
        });
    }
    Ok(out)
}

fn agent_not_reachable() -> ApiError {
    ApiError::unprocessable(
        "agent_not_reachable",
        "That agent cannot be reached through this integration.",
    )
}

/// (FIX-220, D-461(b), C-37, C-36) The one rule for "this agent answers the person's DMs with the
/// shared bot", enforced on the server inside the caller's transaction. The agent must exist and
/// be of an organization the integration serves (never trusted from the UI). An own agent of
/// an organization an instance integration does not serve is 422 `integration_not_served`
/// (C-1222). A person who has access to
/// the agent's workspace in their own right (`own_access`, FIX-230/D-473: not an org admin's
/// implicit owner role) may have it attached to the shared bot when it is not yet and the integration
/// offers the shared mode: exactly the right C-34 attach already gives. A person who reaches it only
/// through an approved person grant can choose it only when it is already attached. Anything else is
/// 422 `agent_not_reachable`. Returns the agent and the id of the presence created, if any; the
/// caller commits and then audits the attach.
async fn agent_choice(
    conn: &mut sqlx::PgConnection,
    user: Uuid,
    integ: &integ_repo::IntegrationRow,
    agent_id: Uuid,
    refs: &[String],
) -> Result<(agents::AgentRow, Option<Uuid>), ApiError> {
    let agent = agents::get(&mut *conn, agent_id)
        .await?
        .ok_or_else(agent_not_reachable)?;
    // D-473(a): "own" access (a direct or group binding), not the implicit owner role of an admin.
    let can_use = authz::own_access(&mut *conn, user, agent.workspace_id)
        .await?
        .is_some();
    let reachable = can_use
        || reach_grants::approved_person_reach(&mut *conn, agent.id, integ.id, refs).await?;
    if !integ_repo::served(&mut *conn, integ.id, agent.org_id).await? {
        return Err(if reachable && integ.is_instance() {
            super::not_served()
        } else {
            agent_not_reachable()
        });
    }
    let attached = channel_presences::active_shared(&mut *conn, agent.id, integ.id)
        .await?
        .is_some();
    if attached {
        return if reachable {
            Ok((agent, None))
        } else {
            Err(agent_not_reachable())
        };
    }
    if !can_use || !super::presences::offers_shared(conn, integ).await? {
        return Err(agent_not_reachable());
    }
    let presence = Uuid::now_v7();
    super::presences::attach_shared_tx(conn, integ, agent.id, presence).await?;
    Ok((agent, Some(presence)))
}

/// `GET /me/dm-defaults/options?integration_id=` (FIX-220, C-1147): which agents the caller may
/// choose to answer their DMs with the integration's shared bot, for the sign-in link page and the
/// account page: their own agents of every organization it serves (13 §5.14), each naming its
/// organization. The caller must be someone who could link there (the C-36 preview's rule).
/// Empty with `shared_bot: null` when the integration is not active, has no shared bot or the
/// shared mode is off.
pub async fn dm_default_options(
    s: &AppState,
    c: &SessionCaller,
    integration: Uuid,
) -> Result<DmDefaultOptions, ApiError> {
    let integ = integ_repo::get(&s.pool, integration)
        .await?
        .ok_or_else(|| ApiError::not_found("Integration not found."))?;
    require_linker(s, c, &integ).await?;
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    if !super::presences::offers_shared(&mut conn, &integ).await? {
        return Ok(DmDefaultOptions {
            org_id: integ.owner_org(),
            shared_bot: None,
            items: Vec::new(),
        });
    }
    let bot = integ.shared_bot.as_ref();
    let text = |k: &str| {
        bot.and_then(|b| b.get(k))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let handle = text("handle").unwrap_or_default();
    let display_name = text("display_name").unwrap_or_else(|| handle.clone());
    let items = agents::list_own_served(&mut *conn, integ.id, c.user_id)
        .await?
        .into_iter()
        .map(|r| DmDefaultOption {
            agent_id: r.agent_id,
            name: r.name,
            handle: r.handle,
            workspace_id: r.workspace_id,
            workspace_name: r.workspace_name,
            attached: r.attached,
            org_id: r.org_id,
            org_name: r.org_name,
        })
        .collect();
    Ok(DmDefaultOptions {
        org_id: integ.owner_org(),
        shared_bot: Some(SharedBotRef {
            handle,
            display_name,
        }),
        items,
    })
}

/// `PUT /me/dm-defaults` (C-37, amended by FIX-220/C-1147). Applies to every platform user the
/// caller has linked on the integration; answers with the first. Choosing a usable agent that is not
/// on the shared bot yet attaches it there, in the same transaction as the default.
pub async fn dm_default_set(
    s: &AppState,
    c: &SessionCaller,
    req: SetDmDefaultRequest,
) -> Result<DmDefault, ApiError> {
    let links = repo::list_for_user_in(&s.pool, c.user_id, req.integration_id).await?;
    if links.is_empty() {
        return Err(ApiError::not_found("No link on that integration."));
    }
    let integ = integ_repo::get(&s.pool, req.integration_id)
        .await?
        .ok_or_else(agent_not_reachable)?;
    let refs: Vec<String> = links.iter().map(|l| l.platform_user_ref.clone()).collect();
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let (agent, attached) = agent_choice(&mut tx, c.user_id, &integ, req.agent_id, &refs).await?;
    for l in &links {
        dm_defaults::upsert(&mut *tx, l.integration_id, &l.platform_user_ref, agent.id).await?;
    }
    tx.commit().await.map_err(DbError::from)?;
    if let Some(p) = attached {
        super::presences::audit_shared_attach(s, c, &agent, p, integ.id, "dm_default");
    }
    Ok(DmDefault {
        integration_id: req.integration_id,
        platform_user_ref: links[0].platform_user_ref.clone(),
        agent_id: Some(agent.id),
    })
}
