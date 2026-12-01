//! Instance integrations (docs/13 §5.14; C-1216, C-1217, C-1219; D-532, D-533, SEC-183): what an
//! instance administrator does with a platform connected for several organizations (list,
//! connect, choose who uses it, promote an organization's integration), the organization's own
//! switch, and the e-mails of those changes. Reading and changing one integration is
//! [`super::integrations`] (the routes by scope, C-1218).
//!
//! "Not served" is computed, never stored: nothing here writes a presence, a binding or a link.

use super::dto::*;
use super::integrations::{self, integration_event};
use super::presences;
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::domains::auth::mail::Mail;
use crate::domains::connectors::{integration_seal_ctx, integration_seal_org};
use crate::domains::user_tokens::custody;
use crate::http::auth::{Caller, InstanceAdmin};
use crate::http::pagination::{Page, Pagination};
use aurora_core::{ApiError, FieldError, sanitize};
use aurora_db::DbError;
use aurora_db::repo::channel_integrations::{self as repo, IntegrationRow};
use aurora_secrets::{SealContext, SecretError, SecretRef};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const NAME_MAX: usize = 80;
const ORG_IDS_MAX: usize = 1000;

fn name(s: &str) -> String {
    sanitize::one_line(s, NAME_MAX)
}

// ------------------------------------------------------------------- requests

/// 422 `invalid_request` naming `org_ids` (C-1216).
fn bad_org_ids(message: &str) -> ApiError {
    ApiError::unprocessable("invalid_request", "Invalid request.")
        .with_details(json!({"fields": [FieldError::new("/org_ids", message)]}))
}

/// `serves` with the selected organizations: `org_ids` only with `selected`, each an existing
/// organization. Sorted, without duplicates.
async fn serving(
    s: &AppState,
    serves: ServesMode,
    org_ids: Option<Vec<Uuid>>,
) -> Result<(ServesMode, Vec<Uuid>), ApiError> {
    if serves == ServesMode::All {
        if org_ids.is_some_and(|o| !o.is_empty()) {
            return Err(bad_org_ids("only with serves: selected"));
        }
        return Ok((serves, Vec::new()));
    }
    let ids: BTreeSet<Uuid> = org_ids.unwrap_or_default().into_iter().collect();
    if ids.len() > ORG_IDS_MAX {
        return Err(bad_org_ids("too many organizations"));
    }
    let ids: Vec<Uuid> = ids.into_iter().collect();
    let found: i64 = sqlx::query_scalar("SELECT count(*) FROM organizations WHERE id = ANY($1)")
        .bind(&ids)
        .fetch_one(&s.pool)
        .await
        .map_err(DbError::from)?;
    if usize::try_from(found).ok() != Some(ids.len()) {
        return Err(bad_org_ids("unknown organization"));
    }
    Ok((serves, ids))
}

fn not_found() -> ApiError {
    ApiError::not_found("Integration not found.")
}

// ---------------------------------------------------------------- admin routes

/// `GET /admin/channel-integrations` (C-1216).
pub async fn list(
    s: &AppState,
    filter: AdminIntegrationFilter,
    p: Pagination,
) -> Result<Page<AdminChannelIntegration>, ApiError> {
    let rows = repo::page_for_admin(
        &s.pool,
        filter.connector_id.as_deref(),
        filter.scope.map(|f| f == AdminScopeFilter::Instance),
        p.after_key(),
        p.fetch(),
    )
    .await?;
    let page = Page::from_rows(rows, p.limit, |r| (r.created_at, r.id));
    let ids: Vec<Uuid> = page.items.iter().map(|r| r.id).collect();
    let mut usage: BTreeMap<Uuid, Vec<IntegrationOrgUsage>> = BTreeMap::new();
    for u in repo::usage(&s.pool, &ids, None).await? {
        usage
            .entry(u.integration_id)
            .or_default()
            .push(IntegrationOrgUsage {
                org_id: u.org_id,
                org_name: u.org_name,
                presences: u.presences,
                bindings: u.bindings,
                dm_defaults: u.dm_defaults,
            });
    }
    let owners: Vec<Uuid> = page.items.iter().filter_map(|r| r.org_id).collect();
    let names: BTreeMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT id, name FROM organizations WHERE id = ANY($1)",
    )
    .bind(owners)
    .fetch_all(&s.pool)
    .await
    .map_err(DbError::from)?
    .into_iter()
    .collect();
    let mut items = Vec::with_capacity(page.items.len());
    for row in &page.items {
        items.push(AdminChannelIntegration {
            integration: integrations::view_of(s, row).await?,
            org: row.org_id.map(|id| IntegrationOrg {
                id,
                name: names.get(&id).cloned().unwrap_or_default(),
            }),
            usage: usage.remove(&row.id).unwrap_or_default(),
        });
    }
    Ok(Page {
        items,
        next_cursor: page.next_cursor,
    })
}

/// `POST /admin/channel-integrations` (C-1216): the organization create's path, for the
/// instance.
pub async fn create(
    s: &AppState,
    c: &InstanceAdmin,
    req: CreateInstanceIntegrationRequest,
) -> Result<CreatedChannelIntegration, ApiError> {
    let serving = serving(s, req.serves.unwrap_or(ServesMode::All), req.org_ids).await?;
    let create = CreateIntegrationRequest {
        connector_id: req.connector_id,
        config: req.config,
        credentials: req.credentials,
    };
    integrations::connect(s, c, None, create, Some(serving)).await
}

/// `POST /admin/channel-integrations:probe` (C-711).
pub async fn probe(
    s: &AppState,
    req: ProbeIntegrationRequest,
) -> Result<ProbeIntegrationResponse, ApiError> {
    integrations::probe_credentials(s, req).await
}

/// One audit event per log of a change of who is offered an instance integration: the instance
/// log with every organization, and each affected organization's log with itself only
/// (SEC-183 (3): no organization reads another's id).
fn offer_events(c: &Caller, action: &str, integration: Uuid, orgs: &[Uuid]) -> Vec<AuditEvent> {
    if orgs.is_empty() {
        return Vec::new();
    }
    let event = |ids: &[Uuid]| {
        integration_event(c, None, action)
            .target("channel_integration", integration)
            .metadata(json!({"org_ids": ids}))
    };
    let mut out = vec![event(orgs)];
    out.extend(
        orgs.iter()
            .map(|org| event(std::slice::from_ref(org)).org(*org)),
    );
    out
}

/// `PUT /admin/channel-integrations/{id}/served-orgs` (C-1217). Deletes nothing.
pub async fn set_served_orgs(
    s: &AppState,
    c: &InstanceAdmin,
    id: Uuid,
    req: ServedOrgsRequest,
) -> Result<ChannelIntegration, ApiError> {
    let not_instance = || {
        ApiError::conflict(
            "not_instance_integration",
            "That connection belongs to an organization.",
        )
    };
    let found = repo::get(&s.pool, id).await?.ok_or_else(not_found)?;
    if found.org_id.is_some() {
        return Err(not_instance());
    }
    let (serves, org_ids) = serving(s, req.serves, req.org_ids).await?;
    let mut tx = audit::begin(s).await?;
    let row = repo::get_for_update(&mut tx, id)
        .await?
        .ok_or_else(not_found)?;
    if row.org_id.is_some() {
        return Err(not_instance());
    }
    let before: BTreeSet<Uuid> = repo::offered_org_ids(&mut *tx, id)
        .await?
        .into_iter()
        .collect();
    let served_before: BTreeSet<Uuid> = repo::served_org_ids(&mut *tx, id)
        .await?
        .into_iter()
        .collect();
    repo::set_serves(&mut tx, id, serves.as_str(), &org_ids).await?;
    let stopped = stopped_being_served(&mut tx, id, &served_before).await?;
    let after: BTreeSet<Uuid> = repo::offered_org_ids(&mut *tx, id)
        .await?
        .into_iter()
        .collect();
    let gained: Vec<Uuid> = after.difference(&before).copied().collect();
    let lost: Vec<Uuid> = before.difference(&after).copied().collect();
    presences::bump_integration_agents(&mut tx, id).await?;
    let mut events = offer_events(c, "channel_integration.serve", id, &gained);
    events.extend(offer_events(c, "channel_integration.unserve", id, &lost));
    for ev in &events {
        audit::insert_tx(&mut tx, ev).await.map_err(|e| {
            tracing::error!(error = %e, "served organizations audit write failed");
            audit::unavailable()
        })?;
    }
    crate::domains::connectors::ops::drop_unserved(&mut tx, Some(id)).await?;
    // Read before the commit, so that a failure here changes nothing.
    let mut notices = lost_offer_notices(s, &mut tx, &row, &lost).await?;
    notices.extend(owner_notices(s, &mut tx, &row, &stopped).await?);
    tx.commit().await.map_err(DbError::from)?;
    notices.dispatch(s);
    let row = repo::get(&s.pool, id).await?.ok_or_else(not_found)?;
    integrations::view_of(s, &row).await
}

/// `PUT /orgs/{org}/channel-integrations/{id}/use` (C-1217): the organization's **Use in
/// <Org>** switch, tighten-only. 404 unless the integration is an instance integration offered
/// to the organization.
pub async fn set_use(
    s: &AppState,
    c: &Caller,
    org: Uuid,
    id: Uuid,
    in_use: bool,
) -> Result<IntegrationUse, ApiError> {
    c.org(s, org).await?.require_admin()?;
    let mut tx = audit::begin(s).await?;
    let row = repo::get_for_update(&mut tx, id)
        .await?
        .filter(|r| r.org_id.is_none() && r.status != "validating")
        .ok_or_else(not_found)?;
    if !repo::offered(&mut *tx, id, org).await? {
        return Err(not_found());
    }
    if repo::set_switched_off(&mut tx, id, org, !in_use, c.user_id).await? {
        // Switched off while it was served: its agents stop being reachable there.
        let mut notices = Notice::default();
        if !in_use {
            crate::domains::connectors::ops::drop_unserved(&mut tx, Some(id)).await?;
            notices = owner_notices(s, &mut tx, &row, &[org]).await?;
        }
        presences::bump_integration_agents(&mut tx, id).await?;
        let action = if in_use {
            "channel_integration.org_use_on"
        } else {
            "channel_integration.org_use_off"
        };
        let ev = AuditEvent::by(c, action)
            .org(org)
            .target("channel_integration", id);
        audit::insert_tx(&mut tx, &ev).await.map_err(|e| {
            tracing::error!(error = %e, "integration switch audit write failed");
            audit::unavailable()
        })?;
        tx.commit().await.map_err(DbError::from)?;
        notices.dispatch(s);
    }
    Ok(IntegrationUse { in_use })
}

/// Of the organizations served `before`, those the integration does not serve any more.
async fn stopped_being_served(
    conn: &mut sqlx::PgConnection,
    id: Uuid,
    before: &BTreeSet<Uuid>,
) -> Result<Vec<Uuid>, ApiError> {
    let now: BTreeSet<Uuid> = repo::served_org_ids(&mut *conn, id)
        .await?
        .into_iter()
        .collect();
    Ok(before.difference(&now).copied().collect())
}

// -------------------------------------------------------------------- promote

/// One sealed value to be moved under the instance.
struct Resealed {
    /// `None`: the integration's credentials; else a person's token.
    token: Option<Uuid>,
    old: String,
    new: SecretRef,
}

/// Every new copy of a promote, and the tokens as they were read before sealing.
#[derive(Default)]
struct Moved {
    values: Vec<Resealed>,
    tokens_read: Vec<(Uuid, String)>,
}

/// Which side of the re-sealed values to drop.
#[derive(Clone, Copy)]
enum Side {
    /// The swap committed: the organization's copies are unused.
    Old,
    /// The swap did not happen: the instance's copies are unused.
    New,
}

/// Best effort; a failed discard is logged.
async fn discard_resealed(s: &AppState, id: Uuid, former: Uuid, moved: &Moved, side: Side) {
    let org = match side {
        Side::Old => Some(former),
        Side::New => None,
    };
    for m in &moved.values {
        let sealed = match side {
            Side::Old => m.old.parse::<SecretRef>().ok(),
            Side::New => Some(m.new.clone()),
        };
        let Some(sealed) = sealed else {
            continue;
        };
        match m.token {
            Some(token) => {
                custody::discard_unused_token(s, token, integration_seal_org(org), &sealed).await;
            }
            None => {
                let ctx = integration_seal_ctx(id, org);
                integrations::discard(s, &ctx, &sealed.to_column()).await;
            }
        }
    }
}

fn store_unavailable() -> ApiError {
    ApiError::unavailable(
        "secret_store_unavailable",
        "The secret store is unavailable; nothing was changed. Try again shortly.",
    )
}

/// Copy the integration's credentials (the doorbell secret is part of them) and every person's
/// token into seals of the instance. Nothing is swapped yet; on any failure the new copies are
/// discarded.
async fn reseal(s: &AppState, row: &IntegrationRow, former: Uuid) -> Result<Moved, ApiError> {
    let mut moved = Moved {
        values: Vec::new(),
        tokens_read: repo::user_token_refs(&s.pool, row.id).await?,
    };
    let credentials = async {
        let sealed: SecretRef = row
            .credentials_ref
            .parse()
            .map_err(|_| ApiError::internal("Stored credentials are unreadable."))?;
        let plain = s
            .vault
            .open(&integration_seal_ctx(row.id, Some(former)), &sealed)
            .await
            .map_err(|e| match e {
                SecretError::StoreUnavailable | SecretError::Internal => store_unavailable(),
                _ => ApiError::internal("Stored credentials are unreadable."),
            })?;
        let to: SealContext = integration_seal_ctx(row.id, None);
        s.vault.seal(&to, plain).await.map_err(|e| {
            tracing::error!(error = %e, "promoted credentials not sealed");
            store_unavailable()
        })
    }
    .await?;
    moved.values.push(Resealed {
        token: None,
        old: row.credentials_ref.clone(),
        new: credentials,
    });
    let to = integration_seal_org(None);
    for (token, old) in moved.tokens_read.clone() {
        match custody::reseal_token(s, token, former, to, &old).await {
            Ok(new) => moved.values.push(Resealed {
                token: Some(token),
                old,
                new,
            }),
            Err(SecretError::StoreUnavailable | SecretError::Internal) => {
                discard_resealed(s, row.id, former, &moved, Side::New).await;
                return Err(store_unavailable());
            }
            // A value that no longer opens cannot be moved: the token cannot be used either
            // way, and it must not keep the integration from being promoted.
            Err(e) => {
                tracing::warn!(error = %e, token_id = %token, "unreadable user token not re-sealed");
            }
        }
    }
    Ok(moved)
}

/// `POST /admin/channel-integrations/{id}/promote` (C-1219): an organization's integration
/// becomes an instance one, in place. New seals are made before the transaction, the
/// references swapped in it, the old values discarded after the commit (the new ones if it
/// aborts). Every row of the integration stays.
pub async fn promote(
    s: &AppState,
    c: &InstanceAdmin,
    id: Uuid,
    req: ServedOrgsRequest,
) -> Result<ChannelIntegration, ApiError> {
    let not_org = || {
        ApiError::conflict(
            "not_org_integration",
            "That connection is not an organization's.",
        )
    };
    let row = repo::get(&s.pool, id).await?.ok_or_else(not_found)?;
    let former = row.org_id.ok_or_else(not_org)?;
    if row.status == "validating" {
        return Err(ApiError::conflict(
            "conflict",
            "The integration is still being validated.",
        ));
    }
    let (serves, mut org_ids) = serving(s, req.serves, req.org_ids).await?;
    if serves == ServesMode::Selected && !org_ids.contains(&former) {
        org_ids.push(former);
        org_ids.sort();
    }
    let notice = promoted_notice(s, &row, former).await?;
    let moved = reseal(s, &row, former).await?;
    let done = async {
        let mut tx = audit::begin(s).await?;
        // First: the account's lock comes before any row's.
        integrations::require_free_shared_bot(
            &mut tx,
            id,
            &row.tenant_ref,
            row.shared_bot.as_ref(),
        )
        .await?;
        let now = repo::get_for_update(&mut tx, id)
            .await?
            .ok_or_else(not_found)?;
        let tokens = repo::user_token_refs_for_update(&mut tx, id).await?;
        // Sealing happened outside the transaction: anything newer is not overwritten, and a
        // token added since would be left under the organization's seal.
        if now.org_id != Some(former)
            || now.credentials_version != row.credentials_version
            || tokens != moved.tokens_read
            // The shared bot that was just checked is the one promoted.
            || now.shared_bot != row.shared_bot
        {
            return Err(ApiError::conflict(
                "conflict",
                "The integration changed meanwhile. Try again.",
            ));
        }
        for m in &moved.values {
            match m.token {
                Some(token) => {
                    repo::swap_user_token_ref(&mut *tx, token, &m.new.to_column()).await?;
                }
                None => repo::make_instance(&mut *tx, id, &m.new.to_column()).await?,
            }
        }
        repo::set_serves(&mut tx, id, serves.as_str(), &org_ids).await?;
        presences::bump_integration_agents(&mut tx, id).await?;
        let event = AuditEvent::new(
            AuditActor::instance_admin(c),
            "channel_integration.promote",
            Outcome::Success,
        )
        .target("channel_integration", id)
        .metadata(json!({"former_org_id": former, "serves": serves.as_str()}));
        let theirs = event.clone().org(former);
        audit::commit_critical_many(tx, &[event, theirs]).await
    }
    .await;
    if let Err(e) = done {
        discard_resealed(s, id, former, &moved, Side::New).await;
        return Err(e);
    }
    discard_resealed(s, id, former, &moved, Side::Old).await;
    notice.dispatch(s);
    let row = repo::get(&s.pool, id).await?.ok_or_else(not_found)?;
    integrations::view_of(s, &row).await
}

// -------------------------------------------------------------------- e-mails

/// E-mails prepared with their recipients, sent off the request path once the change committed.
/// A failed send is logged and never fails or undoes anything.
#[derive(Default)]
pub struct Notice(Vec<Mail>);

impl Notice {
    fn extend(&mut self, other: Notice) {
        self.0.extend(other.0);
    }

    /// Call right after the commit.
    pub fn dispatch(self, state: &AppState) {
        if self.0.is_empty() {
            return;
        }
        let state = state.clone();
        state.notices.clone().spawn(async move {
            for mail in self.0 {
                if let Err(e) = state.mailer.send(mail).await {
                    tracing::error!(error = %e, "integration notice e-mail send failed");
                }
            }
        });
    }
}

/// The organization's active owners and admins (the effective roles).
async fn org_admins<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    org: Uuid,
) -> Result<Vec<String>, ApiError> {
    Ok(sqlx::query_scalar(
        "SELECT u.email::text FROM effective_org_members e
           JOIN users u ON u.id = e.user_id AND u.disabled_at IS NULL
          WHERE e.org_id = $1 AND e.role IN ('owner', 'admin')
          ORDER BY u.id",
    )
    .bind(org)
    .fetch_all(exec)
    .await
    .map_err(DbError::from)?)
}

async fn org_name_and_slug<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    org: Uuid,
) -> Result<(String, String), ApiError> {
    Ok(
        sqlx::query_as("SELECT name, slug FROM organizations WHERE id = $1")
            .bind(org)
            .fetch_one(exec)
            .await
            .map_err(DbError::from)?,
    )
}

fn org_page(s: &AppState, slug: &str) -> String {
    format!(
        "{}/o/{slug}/chat-platforms",
        s.config.external_url.trim_end_matches('/')
    )
}

/// One workspace's part of a notice to one of its owners.
struct Affected {
    workspace: String,
    org_slug: String,
    workspace_slug: String,
    agents: Vec<String>,
}

/// The agents named in one notice; more are counted.
const NOTICE_AGENTS_MAX: usize = 10;

/// (13 §5.14 *Not served*) For the organizations in `stopped`, which are not served any more:
/// one e-mail to each own-right owner of each workspace with an agent on the integration,
/// naming the platform and that workspace's agents there. Nothing about any other workspace or
/// organization (SEC-183 (3)).
async fn owner_notices(
    s: &AppState,
    conn: &mut sqlx::PgConnection,
    row: &IntegrationRow,
    stopped: &[Uuid],
) -> Result<Notice, ApiError> {
    if stopped.is_empty() {
        return Ok(Notice::default());
    }
    type Row = (String, Uuid, String, String, String, String);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT u.email::text, w.id, w.name, o.slug, w.slug, a.name
           FROM channel_presences p
           JOIN agents a ON a.id = p.agent_id
           JOIN workspaces w ON w.id = a.workspace_id
           JOIN organizations o ON o.id = a.org_id
           JOIN own_workspace_access x ON x.workspace_id = w.id AND x.role = 'owner'
           JOIN users u ON u.id = x.user_id AND u.disabled_at IS NULL
          WHERE p.integration_id = $1 AND a.org_id = ANY($2)
          ORDER BY u.email, w.id, lower(a.name), a.id",
    )
    .bind(row.id)
    .bind(stopped)
    .fetch_all(&mut *conn)
    .await
    .map_err(DbError::from)?;
    // One e-mail per (owner, workspace).
    let mut by_owner: BTreeMap<(String, Uuid), Affected> = BTreeMap::new();
    for (email, ws, ws_name, org_slug, ws_slug, agent) in rows {
        by_owner
            .entry((email, ws))
            .or_insert_with(|| Affected {
                workspace: ws_name,
                org_slug,
                workspace_slug: ws_slug,
                agents: Vec::new(),
            })
            .agents
            .push(name(&agent));
    }
    let label = name(&row.tenant_label);
    let base = s.config.external_url.trim_end_matches('/');
    Ok(Notice(
        by_owner
            .into_iter()
            .map(|((email, _), affected)| {
                let Affected {
                    workspace,
                    org_slug,
                    workspace_slug,
                    agents,
                } = affected;
                let mut list = agents
                    .iter()
                    .take(NOTICE_AGENTS_MAX)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                if agents.len() > NOTICE_AGENTS_MAX {
                    list = format!("{list} and {} more", agents.len() - NOTICE_AGENTS_MAX);
                }
                let subject = format!("{list} can't be reached on {label}");
                let body = format!(
                    "{label} can't be used for your organization any more. These agents of the \
                     workspace \"{}\" can't be reached there while this lasts: {list}. Nothing \
                     was deleted: everything comes back when {label} can be used again.",
                    name(&workspace)
                );
                Mail::new(
                    &email,
                    &subject,
                    &body,
                    &format!("{base}/o/{org_slug}/w/{workspace_slug}/agents"),
                )
            })
            .collect(),
    ))
}

/// (13 §5.14 *Not served*) One e-mail to the owners and admins of each organization the
/// instance admin stopped offering the integration to: which one, and how many of their agents
/// it concerns. Nothing about any other organization.
async fn lost_offer_notices(
    s: &AppState,
    conn: &mut sqlx::PgConnection,
    row: &IntegrationRow,
    lost: &[Uuid],
) -> Result<Notice, ApiError> {
    let mut mails = Vec::new();
    let label = name(&row.tenant_label);
    for org in lost {
        let (org_name, slug) = org_name_and_slug(&mut *conn, *org).await?;
        let org_name = name(&org_name);
        let agents: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT p.agent_id) FROM channel_presences p
               JOIN agents a ON a.id = p.agent_id
              WHERE p.integration_id = $1 AND a.org_id = $2",
        )
        .bind(row.id)
        .bind(org)
        .fetch_one(&mut *conn)
        .await
        .map_err(DbError::from)?;
        let noun = if agents == 1 { "agent" } else { "agents" };
        let subject = format!("{label} is no longer offered to {org_name}");
        let body = format!(
            "Your instance admins stopped offering {label} to {org_name}. {agents} {noun} of \
             {org_name} can't be reached there while this lasts. Nothing was deleted: \
             everything comes back if {label} is offered to {org_name} again."
        );
        for email in org_admins(&mut *conn, *org).await? {
            mails.push(Mail::new(&email, &subject, &body, &org_page(s, &slug)));
        }
    }
    Ok(Notice(mails))
}

/// (13 §5.14 *Promote*) One e-mail to the former organization's owners and admins.
async fn promoted_notice(
    s: &AppState,
    row: &IntegrationRow,
    former: Uuid,
) -> Result<Notice, ApiError> {
    let (org_name, slug) = org_name_and_slug(&s.pool, former).await?;
    let (org_name, label) = (name(&org_name), name(&row.tenant_label));
    let subject = format!("Your instance admins now manage {label}");
    let body = format!(
        "{label}, connected by {org_name}, is now connected by your instance admins, for other \
         organizations too. They manage its settings and credentials from now on. {org_name}'s \
         agents, space bindings and linked chat accounts are unchanged, and {org_name} can \
         switch it off under Chat platforms."
    );
    Ok(Notice(
        org_admins(&s.pool, former)
            .await?
            .iter()
            .map(|email| Mail::new(email, &subject, &body, &org_page(s, &slug)))
            .collect(),
    ))
}

/// (13 §5.14 *Deleting*) One e-mail to each owner (in their own right) of a workspace whose
/// agents are on the instance integration. Prepare before the delete takes the rows away.
pub(super) async fn deleted_notice(s: &AppState, row: &IntegrationRow) -> Result<Notice, ApiError> {
    let owners: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT u.email::text
           FROM (SELECT agent_id FROM channel_presences WHERE integration_id = $1
                 UNION
                 SELECT agent_id FROM space_bindings WHERE integration_id = $1 AND active) x
           JOIN agents a ON a.id = x.agent_id
           JOIN own_workspace_access o ON o.workspace_id = a.workspace_id AND o.role = 'owner'
           JOIN users u ON u.id = o.user_id AND u.disabled_at IS NULL",
    )
    .bind(row.id)
    .fetch_all(&s.pool)
    .await
    .map_err(DbError::from)?;
    let label = name(&row.tenant_label);
    let subject = format!("{label} was disconnected");
    let body = format!(
        "Your instance admins disconnected {label}. Agents of your workspaces can no longer be \
         reached there: their bots, space bindings and linked chat accounts on it are gone."
    );
    Ok(Notice(
        owners
            .iter()
            .map(|email| Mail::without_link(email, &subject, &body))
            .collect(),
    ))
}
