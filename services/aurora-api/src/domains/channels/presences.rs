//! Presence lifecycle (docs/13 §5.7; C-34): attach, detach, re-attach, provisioning results,
//! deprovision on agent/workspace/org/integration deletion, rename.

use super::agent_chats::{Reading, summaries_only};
use super::deprovision;
use super::dto::*;
use super::inbox::speaker::sso_member;
use super::integrations::discard;
use super::presence_connection::{self as backed, Platform};
use super::{capability_enabled, map_correlated, not_served, provision_enabled};
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::domains::connect::fields;
use crate::domains::connectors::ops::{self, CORRELATED_WAIT, CorrelatedError, NewOp};
use crate::domains::connectors::presence_seal_ctx;
use crate::domains::conversations::service::load_agent;
use crate::http::auth::{Caller, require_own};
use aurora_core::{ApiError, Secret, sanitize};
use aurora_db::repo::channel_integrations as integ_repo;
use aurora_db::repo::channel_ops;
use aurora_db::repo::channel_presences::{self as repo, NewPresence, PresenceRow};
use aurora_db::repo::{agents, connectors, memory};
use aurora_db::{DbError, conflict_code};
use aurora_protocol::connector::{
    CredentialsValidateResult, PresenceIdentity, PresenceProvisionResult,
};
use aurora_registry::manifest::FormField;
use aurora_secrets::ValueSource;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// `channel_presences.origin` of an account whose token a person pasted (C-1233).
const PASTED: &str = "pasted";

pub(super) const AGENT_INTEGRATION_CONSTRAINT: &str =
    "channel_presences_agent_id_integration_id_key";
pub(super) const IDENTITY_CONSTRAINT: &str =
    "channel_presences_integration_id_platform_user_ref_key";

/// The right an attach needs (C-1182, D-519(e)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachRole {
    Use,
    Own,
}

/// **The rule: an attach that widens who can give the agent work needs `can_own`**, the same on
/// every platform. A dedicated presence (the agent's own bot or tracker account) widens it: anyone
/// who can reach it can ask. A shared one does not: through the shared bot an agent reaches only
/// people whose own agent it is, and spaces an owner bound, so it stays `can_use`. Attach,
/// re-attach and a change of a presence's settings all ask this one function; detach is
/// `can_use`.
pub fn attach_role(mode: PresenceMode) -> AttachRole {
    match mode {
        PresenceMode::Dedicated => AttachRole::Own,
        PresenceMode::Shared => AttachRole::Use,
    }
}

/// The platform's display name.
fn platform_label(connector: Option<&connectors::ConnectorRow>, connector_id: &str) -> String {
    connector
        .map(|r| r.display_name.clone())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| connector_id.to_owned())
}

/// [`attach_role`] of `mode` for the caller on the agent's workspace: 403
/// `presence_attach_owner_only` otherwise.
async fn require_attach(
    s: &AppState,
    c: &Caller,
    agent: &agents::AgentRow,
    mode: PresenceMode,
    platform: &str,
) -> Result<(), ApiError> {
    let auth = c.workspace(s, agent.workspace_id).await?;
    if attach_role(mode) == AttachRole::Use || auth.can_own() {
        return Ok(());
    }
    let workspace = aurora_db::repo::workspaces::get(&s.pool, agent.workspace_id)
        .await?
        .map(|w| w.name)
        .unwrap_or_else(|| "this workspace".to_owned());
    Err(ApiError::new(
        http::StatusCode::FORBIDDEN,
        "presence_attach_owner_only",
        format!(
            "Only owners of {} can connect {} to {}.",
            sanitize::label(&workspace),
            sanitize::label(&agent.name),
            sanitize::label(platform)
        ),
    ))
}

pub fn view(r: &PresenceRow) -> Presence {
    Presence {
        id: r.id,
        agent_id: r.agent_id,
        integration_id: r.integration_id,
        connector_id: r.connector_id.clone(),
        tenant_label: r.tenant_label.clone(),
        mode: PresenceMode::parse(&r.mode),
        origin: Some(PresenceOrigin::parse(&r.origin)),
        account_kind: Some(PresenceAccountKind::parse(&r.account_kind)),
        handle: r.handle.clone(),
        status: PresenceStatus::parse(&r.status),
        status_reason: r.status_reason.clone(),
        created_at: r.created_at,
        connection: None,
        setup: r.setup.clone(),
        poll: if r.status_reason.as_deref() == Some(backed::POLL_SLOWED) {
            PresencePoll::Slowed
        } else {
            PresencePoll::Normal
        },
        served: r.served,
        bindings: PresenceBindings {
            count: r.bindings_count,
        },
    }
}

/// One presence as the API shows it.
async fn view_of(s: &AppState, row: PresenceRow) -> Result<Presence, ApiError> {
    backed::views(s, std::slice::from_ref(&row))
        .await?
        .pop()
        .ok_or_else(|| ApiError::internal("Presence vanished."))
}

pub async fn bump_integration_agents(
    conn: &mut PgConnection,
    integration: Uuid,
) -> Result<(), ApiError> {
    Ok(repo::bump_agents_of_integration(conn, integration).await?)
}

// Deprovision on deletion: see `super::deprovision` (self-contained ops, RFE-024).

/// An agent was renamed: dedicated bots follow (`presence.rename`).
pub async fn on_agent_renamed(s: &AppState, agent: Uuid, name: &str) -> Result<(), ApiError> {
    let targets = repo::dedicated_for_agent(&s.pool, agent).await?;
    if targets.is_empty() {
        return Ok(());
    }
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    // (C-1233, SEC-185) A pasted account's profile is not Aurora's to change.
    for t in targets.into_iter().filter(|t| t.origin != PASTED) {
        ops::enqueue(
            &mut tx,
            NewOp {
                kind: "presence.rename".to_owned(),
                connector_id: Some(t.connector_id),
                integration_id: Some(t.integration_id),
                presence_id: Some(t.presence_id),
                payload: json!({"presence_id": t.presence_id, "name": name}),
                dedupe_key: None,
            },
        )
        .await?;
    }
    memory::bump_agent_sync(&mut tx, agent).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(())
}

/// The agent's avatar changed or was removed: dedicated bots follow (`presence.set_icon`).
pub async fn on_avatar_changed(
    s: &AppState,
    agent: Uuid,
    avatar_url: Option<&str>,
) -> Result<(), ApiError> {
    let targets = repo::active_dedicated_for_agent(&s.pool, agent).await?;
    if targets.is_empty() {
        return Ok(());
    }
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    for t in targets.into_iter().filter(|t| t.origin != PASTED) {
        ops::enqueue(
            &mut tx,
            NewOp {
                kind: "presence.set_icon".to_owned(),
                connector_id: Some(t.connector_id),
                integration_id: Some(t.integration_id),
                presence_id: Some(t.presence_id),
                payload: json!({"presence_id": t.presence_id, "avatar_url": avatar_url}),
                dedupe_key: None,
            },
        )
        .await?;
    }
    memory::bump_agent_sync(&mut tx, agent).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(())
}

// ------------------------------------------------------------------------ reads

pub async fn list(s: &AppState, c: &Caller, agent: Uuid) -> Result<Vec<Presence>, ApiError> {
    let reading = super::agent_chats::presence_reader(s, c, agent).await?;
    let rows = repo::list_for_agent(&s.pool, agent).await?;
    let views = backed::views(s, &rows).await?;
    match reading {
        Reading::Whole => Ok(views),
        // (D-538) An administrator who is not one of the workspace's people.
        Reading::Summary => summaries_only(s, &rows, views).await,
    }
}

/// Modes an integration offers, shared by C-34 attach validation and C-39 options.
fn offered_modes(
    manifest: Option<&Value>,
    integ: &integ_repo::IntegrationRow,
    connector_active: bool,
) -> Vec<PresenceMode> {
    let mut out = Vec::new();
    if !connector_active {
        return out;
    }
    if !dedicated_ways(manifest, &integ.config).is_empty() {
        out.push(PresenceMode::Dedicated);
    }
    // (C-1182) A space of an open-spaces platform is not a room someone invites a bot into:
    // no shared presence there.
    if capability_enabled(manifest, &integ.config, "presence_shared")
        && !capability_enabled(manifest, &integ.config, "open_spaces")
        && integ.shared_bot.is_some()
    {
        out.push(PresenceMode::Shared);
    }
    out
}

/// (C-1233) The ways to an account of the agent's own that an integration offers: creating one,
/// where the connector can for it and needs no fields to; pasting one's token, where the manifest
/// names fields for it.
fn dedicated_ways(manifest: Option<&Value>, config: &Value) -> Vec<DedicatedWay> {
    let mut ways = Vec::new();
    if !capability_enabled(manifest, config, "presence_dedicated") {
        return ways;
    }
    let paste = !manual_fields(manifest).is_empty();
    if (!paste || fields_optional(manifest)) && provision_enabled(manifest, config) {
        ways.push(DedicatedWay::Create);
    }
    if paste {
        ways.push(DedicatedWay::Paste);
    }
    ways
}

/// `presence_setup.dedicated.fields_optional`: without fields the connector creates the account.
fn fields_optional(manifest: Option<&Value>) -> bool {
    manifest.and_then(|m| m.pointer("/presence_setup/dedicated/fields_optional"))
        == Some(&Value::Bool(true))
}

fn provision_unavailable() -> ApiError {
    ApiError::unprocessable(
        "provision_unavailable",
        "This connection can't create bots; paste an existing bot's token instead.",
    )
}

/// Integrations an agent can attach to (C-39, `can_use`): metadata only, never config or
/// credentials, so members need no access to the owner/admin integration list (I-27).
pub async fn options(
    s: &AppState,
    c: &Caller,
    agent_id: Uuid,
) -> Result<Vec<PresenceOption>, ApiError> {
    let agent = load_agent(s, c, agent_id).await?;
    let can_own = c.workspace(s, agent.workspace_id).await?.can_own();
    let snap = crate::domains::plugins::registry::active_typed(s).await?;
    let attached: std::collections::BTreeSet<Uuid> = repo::list_for_agent(&s.pool, agent_id)
        .await?
        .iter()
        .map(|p| p.integration_id)
        .collect();
    let mut out = Vec::new();
    let mut after = None;
    loop {
        let rows = integ_repo::page_for_org(&s.pool, agent.org_id, after, 200).await?;
        let n = rows.len();
        after = rows.last().map(|r| (r.created_at, r.id));
        for integ in rows.iter().filter(|i| i.status == "active") {
            // The organization's own, and the instance integrations that serve it (C-1220):
            // an offered one it switched off is listed for the organization, not offered here.
            if !integ_repo::served(&s.pool, integ.id, agent.org_id).await? {
                continue;
            }
            let connector = connectors::get(&s.pool, &integ.connector_id).await?;
            let active = connector.as_ref().is_some_and(|r| r.status == "active");
            let manifest = connector
                .as_ref()
                .and_then(crate::domains::connectors::effective_manifest_ref);
            let modes = offered_modes(manifest, integ, active);
            let fields = manifest
                .and_then(|m| m.pointer("/presence_setup/dedicated/fields"))
                .cloned();
            let presence_setup = match fields {
                Some(f) if modes.contains(&PresenceMode::Dedicated) => {
                    json!({"dedicated": {"fields": f}})
                }
                _ => json!({}),
            };
            let can_attach: Vec<PresenceMode> = modes
                .iter()
                .copied()
                .filter(|m| can_own || attach_role(*m) == AttachRole::Use)
                .collect();
            let connection = match &connector {
                Some(row) if modes.contains(&PresenceMode::Dedicated) => {
                    backed::option_spec(s, c, &agent, integ, row, snap.as_ref()).await?
                }
                _ => None,
            };
            let ways = if modes.contains(&PresenceMode::Dedicated) {
                dedicated_ways(manifest, &integ.config)
            } else {
                Vec::new()
            };
            out.push(PresenceOption {
                can_attach,
                dedicated_ways: ways,
                connection,
                integration_id: integ.id,
                connector_id: integ.connector_id.clone(),
                connector_name: connector
                    .as_ref()
                    .map_or_else(|| integ.connector_id.clone(), |r| r.display_name.clone()),
                tenant_label: integ.tenant_label.clone(),
                modes,
                presence_setup,
                attached: attached.contains(&integ.id),
                scope: if integ.is_instance() {
                    ChannelScope::Instance
                } else {
                    ChannelScope::Org
                },
            });
        }
        if n < 200 {
            break;
        }
    }
    Ok(out)
}

async fn load_presence(
    s: &AppState,
    c: &Caller,
    id: Uuid,
) -> Result<(PresenceRow, agents::AgentRow), ApiError> {
    let row = repo::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Presence not found."))?;
    let agent = load_agent(s, c, row.agent_id).await.map_err(|e| {
        if e.status() == http::StatusCode::NOT_FOUND {
            ApiError::not_found("Presence not found.")
        } else {
            e
        }
    })?;
    Ok((row, agent))
}

// ----------------------------------------------------------------------- attach

fn unprocessable_field(path: &str, m: &str) -> ApiError {
    ApiError::invalid_field("Invalid request.", path, m)
}

/// `presence_setup.dedicated.fields` of the connector's manifest.
fn manual_fields(manifest: Option<&Value>) -> Vec<FormField> {
    manifest
        .and_then(|m| m.pointer("/presence_setup/dedicated/fields"))
        .and_then(|v| serde_json::from_value::<Vec<FormField>>(v.clone()).ok())
        .unwrap_or_default()
}

/// The active integration an attach or probe names, serving the agent's organization, with
/// its connector, after the caller passed [`attach_role`] for `mode` (checked first: someone
/// who may not attach learns nothing about the integration they named). Another
/// organization's own integration is unknown; an instance integration that does not serve the
/// agent's organization is 422 `integration_not_served`.
async fn integration_for_attach(
    s: &AppState,
    c: &Caller,
    agent: &agents::AgentRow,
    integration: Uuid,
    mode: PresenceMode,
) -> Result<(integ_repo::IntegrationRow, Option<connectors::ConnectorRow>), ApiError> {
    let mut served = false;
    let integ = match integ_repo::get(&s.pool, integration).await? {
        Some(i) => {
            served = integ_repo::served(&s.pool, i.id, agent.org_id).await?;
            (served || i.is_instance()).then_some(i)
        }
        None => None,
    };
    let connector = match &integ {
        Some(i) => connectors::get(&s.pool, &i.connector_id).await?,
        None => None,
    };
    let platform = integ.as_ref().map_or_else(
        || "this platform".to_owned(),
        |i| platform_label(connector.as_ref(), &i.connector_id),
    );
    require_attach(s, c, agent, mode, &platform).await?;
    let integ =
        integ.ok_or_else(|| unprocessable_field("/integration_id", "unknown integration"))?;
    if !served {
        return Err(not_served());
    }
    if integ.status != "active" {
        return Err(ApiError::conflict(
            "conflict",
            "The integration is not active.",
        ));
    }
    Ok((integ, connector))
}

pub async fn attach(
    s: &AppState,
    c: &Caller,
    agent_id: Uuid,
    req: AttachPresenceRequest,
) -> Result<Presence, ApiError> {
    let agent = load_agent(s, c, agent_id).await?;
    let (integ, connector) =
        integration_for_attach(s, c, &agent, req.integration_id, req.mode).await?;
    let connector = connector.filter(|r| r.status == "active");
    let manifest = connector
        .as_ref()
        .and_then(crate::domains::connectors::effective_manifest_ref);
    let cap = match req.mode {
        PresenceMode::Dedicated => "presence_dedicated",
        PresenceMode::Shared => "presence_shared",
    };
    if connector.is_none() || !capability_enabled(manifest, &integ.config, cap) {
        return Err(ApiError::unprocessable(
            "mode_unsupported",
            "This connector does not offer that presence mode.",
        ));
    }
    // (C-1185) A presence backed by an app connection has its own flow and its own audit rows.
    let spec = connector.as_ref().and_then(backed::connection_spec);
    if let (Some(spec), Some(connector), PresenceMode::Dedicated) = (spec, &connector, req.mode) {
        let p = Platform {
            integration: &integ,
            connector,
            spec,
        };
        let id = backed::attach(s, c, &agent, &p, manifest, &req).await?;
        let row = repo::get(&s.pool, id)
            .await?
            .ok_or_else(|| ApiError::internal("Presence vanished."))?;
        return view_of(s, row).await;
    }
    if req.connection.is_some() || req.grant.is_some() || req.setup.is_some() {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/connection",
            "this platform does not take an app connection",
        ));
    }
    let id = Uuid::now_v7();
    // (C-1233) The kind of a pasted account, once it is the presence's.
    let mut pasted_account = None;
    match req.mode {
        PresenceMode::Shared => {
            if integ.shared_bot.is_none() {
                return Err(ApiError::unprocessable(
                    "no_shared_bot",
                    "The integration has no shared bot.",
                ));
            }
            let mut tx = s.pool.begin().await.map_err(DbError::from)?;
            attach_shared_tx(&mut tx, &integ, agent_id, id).await?;
            tx.commit().await.map_err(DbError::from)?;
        }
        PresenceMode::Dedicated => {
            let fields_def = manual_fields(manifest);
            let given = req.fields.as_ref().is_some_and(|f| !f.is_empty());
            let parsed = if fields_def.is_empty() {
                if given {
                    return Err(unprocessable_field(
                        "/fields",
                        "this connector takes no setup fields",
                    ));
                }
                None
            } else if !given && fields_optional(manifest) {
                None
            } else {
                Some(fields::parse(
                    &fields_def,
                    &req.fields.clone().unwrap_or_default(),
                )?)
            };
            if parsed.is_none() && !provision_enabled(manifest, &integ.config) {
                return Err(provision_unavailable());
            }
            let mut tx = s.pool.begin().await.map_err(DbError::from)?;
            repo::insert(
                &mut *tx,
                &NewPresence {
                    id,
                    agent_id,
                    integration_id: integ.id,
                    mode: "dedicated",
                    status: "pending_setup",
                    platform_user_ref: None,
                    handle: None,
                },
            )
            .await
            .map_err(map_insert)?;
            if parsed.is_some() {
                // From the start: nothing may ever take a pasted account for a created one.
                repo::set_pasted(&mut *tx, id, PresenceAccountKind::Bot.as_str()).await?;
            }
            if parsed.is_none() {
                enqueue_provision(
                    &mut tx,
                    &s.config.external_url,
                    &integ.connector_id,
                    integ.id,
                    id,
                    &agent,
                )
                .await?;
            }
            memory::bump_agent_sync(&mut tx, agent_id).await?;
            tx.commit().await.map_err(DbError::from)?;
            if let Some(p) = parsed {
                let pasted = Pasted {
                    integ: &integ,
                    presence: id,
                    agent_org: agent.org_id,
                    attested: req.service_account == Some(true),
                    same_account: None,
                };
                match validate_manual(s, &pasted, &p.credentials).await {
                    Ok(kind) => pasted_account = Some(kind),
                    Err(e) => {
                        // Like C-33: the half-created presence does not stay behind.
                        if let Err(d) = delete_row(s, id, agent_id).await {
                            tracing::error!(error = %d, "failed presence not removed");
                        }
                        return Err(e);
                    }
                }
            }
        }
    }
    let mut metadata = json!({"integration_id": integ.id, "mode": req.mode.as_str()});
    if let Some(kind) = pasted_account {
        metadata["origin"] = json!(PASTED);
        metadata["account_kind"] = json!(kind.as_str());
    }
    audit_presence(s, c, &agent, "channel_presence.attach", id, metadata);
    let row = repo::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::internal("Presence vanished."))?;
    view_of(s, row).await
}

/// `POST /v1/agents/{agent}/presences:probe` (C-1185): the account a token reads, for an
/// integration whose presences are backed by an app connection. `can_own`; stores nothing.
pub async fn probe(
    s: &AppState,
    c: &Caller,
    agent_id: Uuid,
    req: ProbePresenceRequest,
) -> Result<PresenceProbe, ApiError> {
    let agent = load_agent(s, c, agent_id).await?;
    // A probe prepares a dedicated attach: the right that rule asks for, refused as any
    // owner-only route.
    if attach_role(PresenceMode::Dedicated) == AttachRole::Own {
        require_own(&c.workspace(s, agent.workspace_id).await?)?;
    }
    let (integ, connector) =
        integration_for_attach(s, c, &agent, req.integration_id, PresenceMode::Dedicated).await?;
    let connector = connector.filter(|r| r.status == "active").ok_or_else(|| {
        ApiError::unavailable("connector_unavailable", "The connector is not active.")
    })?;
    let spec = backed::connection_spec(&connector).ok_or_else(|| {
        ApiError::unprocessable(
            "mode_unsupported",
            "This platform does not take an app connection.",
        )
    })?;
    let p = Platform {
        integration: &integ,
        connector: &connector,
        spec,
    };
    backed::probe(
        s,
        c,
        &agent,
        &p,
        &req.connection,
        &req.choices_query.unwrap_or_default(),
    )
    .await
}

/// `PATCH /v1/presences/{id}` (C-1185): the non-secret settings, under the attach rule.
pub async fn patch(
    s: &AppState,
    c: &Caller,
    id: Uuid,
    req: PatchPresenceRequest,
) -> Result<Presence, ApiError> {
    let (row, agent) = load_presence(s, c, id).await?;
    let connector = connectors::get(&s.pool, &row.connector_id).await?;
    let platform = platform_label(connector.as_ref(), &row.connector_id);
    require_attach(s, c, &agent, PresenceMode::parse(&row.mode), &platform).await?;
    if row.connection_id.is_none() {
        return Err(
            ApiError::unprocessable("setup_invalid", "This presence has no settings.")
                .with_details(json!({"fields": ["setup"]})),
        );
    }
    let manifest = connector
        .as_ref()
        .and_then(crate::domains::connectors::effective_manifest_ref);
    let setup = backed::check_setup(manifest, Some(&req.setup))?;
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    repo::set_setup(&mut *tx, id, setup.as_ref()).await?;
    memory::bump_agent_sync(&mut tx, row.agent_id).await?;
    tx.commit().await.map_err(DbError::from)?;
    audit_presence(
        s,
        c,
        &agent,
        "channel_presence.update",
        id,
        json!({"integration_id": row.integration_id}),
    );
    let row = repo::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Presence not found."))?;
    view_of(s, row).await
}

/// (FIX-220, C-34, C-37, C-36) The shared attach, inside the caller's transaction: checks the
/// integration has a shared bot, inserts the active shared presence `id` and bumps the agent's sync
/// version. The caller has already checked who may attach (`can_use`) and that the agent belongs to
/// the integration's organization; it commits, then writes the `channel_presence.attach` audit row
/// ([`audit_shared_attach`]).
pub(super) async fn attach_shared_tx(
    tx: &mut PgConnection,
    integ: &integ_repo::IntegrationRow,
    agent_id: Uuid,
    id: Uuid,
) -> Result<(), ApiError> {
    let Some(bot) = integ.shared_bot.as_ref() else {
        return Err(ApiError::unprocessable(
            "no_shared_bot",
            "The integration has no shared bot.",
        ));
    };
    let handle = bot.get("handle").and_then(Value::as_str);
    repo::insert(
        &mut *tx,
        &NewPresence {
            id,
            agent_id,
            integration_id: integ.id,
            mode: "shared",
            status: "active",
            platform_user_ref: None,
            handle,
        },
    )
    .await
    .map_err(map_insert)?;
    memory::bump_agent_sync(tx, agent_id).await?;
    Ok(())
}

/// Whether the integration offers the shared mode right now: active, connector active,
/// `presence_shared` on and a shared bot configured (the C-39 rule).
pub(super) async fn offers_shared(
    conn: &mut PgConnection,
    integ: &integ_repo::IntegrationRow,
) -> Result<bool, ApiError> {
    if integ.status != "active" {
        return Ok(false);
    }
    let connector = connectors::get(&mut *conn, &integ.connector_id).await?;
    let active = connector.as_ref().is_some_and(|r| r.status == "active");
    let manifest = connector
        .as_ref()
        .and_then(crate::domains::connectors::effective_manifest_ref);
    Ok(offered_modes(manifest, integ, active).contains(&PresenceMode::Shared))
}

/// The audit row of a shared attach that came through the DM default or the sign-in link.
pub(super) fn audit_shared_attach(
    s: &AppState,
    c: &Caller,
    agent: &agents::AgentRow,
    id: Uuid,
    integration: Uuid,
    via: &str,
) {
    audit_presence(
        s,
        c,
        agent,
        "channel_presence.attach",
        id,
        json!({"integration_id": integration, "mode": "shared", "via": via}),
    );
}

fn map_insert(e: DbError) -> ApiError {
    conflict_code(
        e,
        &[
            (AGENT_INTEGRATION_CONSTRAINT, "conflict"),
            (IDENTITY_CONSTRAINT, "conflict"),
        ],
    )
}

/// `presence.provision` carries the agent's avatar as the absolute public URL, the same shape as
/// `presence.set_icon` and the config feed (`13 §4.2`); `null` when the agent has none.
async fn enqueue_provision(
    tx: &mut PgConnection,
    external_url: &str,
    connector_id: &str,
    integration: Uuid,
    presence: Uuid,
    agent: &agents::AgentRow,
) -> Result<(), ApiError> {
    let avatar_url = agent
        .avatar_public_key
        .as_deref()
        .map(|k| crate::domains::agents::avatar::public_url(external_url, k));
    ops::enqueue(
        tx,
        NewOp {
            kind: "presence.provision".to_owned(),
            connector_id: Some(connector_id.to_owned()),
            integration_id: Some(integration),
            presence_id: Some(presence),
            payload: json!({"agent": {
                "handle": agent.handle, "name": agent.name, "avatar_url": avatar_url,
            }}),
            dedupe_key: None,
        },
    )
    .await?;
    Ok(())
}

/// A pasted account being checked, and what it must be.
struct Pasted<'a> {
    integ: &'a integ_repo::IntegrationRow,
    presence: Uuid,
    agent_org: Uuid,
    /// The person said it is a service account (now, or when the presence was attached).
    attested: bool,
    /// The presence's own account, when only a new token of it will do.
    same_account: Option<&'a str>,
}

/// (D-542) Whether a person has said the presence's account is a service account: when it was
/// attached, or with this request.
fn attested(row: &PresenceRow, now: Option<bool>) -> bool {
    now == Some(true) || row.account_kind == PresenceAccountKind::ServiceAccount.as_str()
}

/// (C-1233) The longest platform user reference taken from a connector.
const ACCOUNT_REF_MAX: usize = 512;

/// (D-541(b), D-542) **Which kind of account may be an agent's own: the one place the core
/// decides it.** An account the connector calls a bot; any other only when the person said it is
/// a service account. What the connector does not say counts as "not a bot". (That a person's
/// linked account is never taken is checked apart, whatever the kind.)
fn account_kind(
    account: &PresenceIdentity,
    attested: bool,
) -> Result<PresenceAccountKind, ApiError> {
    match account.is_bot {
        Some(true) => Ok(PresenceAccountKind::Bot),
        _ if attested => Ok(PresenceAccountKind::ServiceAccount),
        _ => Err(ApiError::unprocessable(
            "attestation_required",
            "This isn't a bot account. Confirm that it is a service account, not a person's \
             account.",
        )),
    }
}

/// (SEC-185 (4)) It never says who uses the account.
fn account_in_use() -> ApiError {
    ApiError::conflict(
        "bot_in_use",
        "This account already answers for another agent.",
    )
}

/// What the connector's refusal of a pasted account means, in the core's own words.
fn paste_refusal(e: CorrelatedError, integ: &integ_repo::IntegrationRow) -> ApiError {
    let CorrelatedError::Failed { code, .. } = &e else {
        return map_correlated(e);
    };
    match code.as_str() {
        "account_too_powerful" => ApiError::unprocessable(
            "account_too_powerful",
            "This account is a system administrator. Use an account without that role.",
        ),
        "account_not_in_team" => {
            // The label is "<team> on <host>" where the platform has teams.
            let team = integ
                .tenant_label
                .rsplit_once(" on ")
                .map_or(integ.tenant_label.as_str(), |(team, _)| team);
            ApiError::unprocessable(
                "account_not_in_team",
                format!("Add the account to {} first.", sanitize::label(team)),
            )
        }
        "bot_in_use" => account_in_use(),
        _ => map_correlated(e),
    }
}

/// The connector's check of pasted fields: a correlated `credentials.validate` naming the
/// presence. The stored op never holds the fields: a sealed copy rides it, which the claim opens
/// into the payload the connector receives (SEC-185 (3)).
async fn check_pasted(
    s: &AppState,
    p: &Pasted<'_>,
    credentials: &[u8],
) -> Result<CredentialsValidateResult, ApiError> {
    let op = Uuid::now_v7();
    let ctx = backed::token_copy_ctx(op, p.agent_org);
    let sealed = s
        .vault
        .seal(&ctx, Secret::from(credentials.to_vec()))
        .await
        .map_err(crate::domains::secrets::service::secret_err)?;
    // Every shared bot in the account scope, for the connector to refuse as well.
    let shared = {
        let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
        let scope = super::account_scope(&mut conn, p.integ.id, None).await?;
        repo::shared_bot_refs(&mut *conn, &scope).await?
    };
    let mut config = p.integ.config.clone();
    if let Some(config) = config.as_object_mut() {
        config.insert("_shared_bot_refs".to_owned(), json!(shared));
    }
    let mut payload = json!({"config": config, "credentials": {}});
    payload[backed::FIELDS_REF] = json!(sealed.to_column());
    payload[backed::TOKEN_ORG] = json!(p.agent_org);
    let out = ops::call_correlated_with_id(
        s,
        op,
        NewOp {
            kind: "credentials.validate".to_owned(),
            connector_id: Some(p.integ.connector_id.clone()),
            integration_id: None,
            presence_id: Some(p.presence),
            payload,
            dedupe_key: None,
        },
        CORRELATED_WAIT,
    )
    .await;
    if let Err(e) = s.vault.discard(&ctx, &sealed, ValueSource::Managed).await {
        tracing::warn!(error = %e, "pasted credentials copy not discarded");
    }
    if let Err(e) = channel_ops::scrub_validate_payloads(&s.pool, &p.integ.connector_id).await {
        tracing::warn!(error = %e, "validate payload not scrubbed");
    }
    serde_json::from_value(out.map_err(|e| paste_refusal(e, p.integ))?).map_err(|_| {
        ApiError::bad_gateway(
            "connector_error",
            "The connector returned an invalid validation result.",
        )
    })
}

/// Manual presence setup (C-1233): the pasted fields are checked by the connector, then the
/// core's own rules; success stores them sealed under the agent's organization and activates.
/// Any refusal leaves the presence as it was.
async fn validate_manual(
    s: &AppState,
    p: &Pasted<'_>,
    credentials: &serde_json::Map<String, Value>,
) -> Result<PresenceAccountKind, ApiError> {
    let bytes = serde_json::to_vec(credentials).map_err(|e| ApiError::internal(e.to_string()))?;
    let res = check_pasted(s, p, &bytes).await?;
    if res.tenant_ref != p.integ.tenant_ref {
        return Err(ApiError::unprocessable(
            "credentials_invalid",
            "These credentials belong to a different workspace.",
        ));
    }
    // A result that does not say whose the credentials are is no check.
    let account = res
        .presence_identity
        .filter(|a| !a.platform_user_ref.is_empty() && a.platform_user_ref.len() <= ACCOUNT_REF_MAX)
        .ok_or_else(|| {
            ApiError::bad_gateway(
                "connector_error",
                "The connector returned an invalid validation result.",
            )
        })?;
    if p.same_account
        .is_some_and(|same| same != account.platform_user_ref)
    {
        return Err(ApiError::unprocessable(
            "different_bot",
            "That token belongs to a different account. Paste a token of the account this agent \
             already uses.",
        ));
    }
    // (D-542) A regular account whose username is, at the platform's sign-in service, one
    // member's own is that person's, whatever anybody says of it.
    // Asked of every integration in the account scope (each only where it links by SSO
    // username): the account is the same one on all of them.
    if account.is_bot != Some(true) && is_a_members(s, p.integ.id, &account.handle).await? {
        return Err(linked_person_account());
    }
    let ctx = presence_seal_ctx(p.presence, p.agent_org);
    let sealed = s
        .vault
        .seal(&ctx, Secret::from(bytes))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .to_column();
    match activate_pasted(s, p, &account, &sealed).await {
        Ok((kind, replaced)) => {
            if let Some(old) = replaced {
                discard(s, &ctx, &old).await;
            }
            Ok(kind)
        }
        Err(e) => {
            discard(s, &ctx, &sealed).await;
            Err(e)
        }
    }
}

async fn is_a_members(s: &AppState, integration: Uuid, handle: &str) -> Result<bool, ApiError> {
    let configs = {
        let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
        let scope = super::account_scope(&mut conn, integration, None).await?;
        repo::scope_configs(&mut *conn, &scope).await?
    };
    for (id, config) in configs {
        if sso_member(s, id, &config, Some(handle)).await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn linked_person_account() -> ApiError {
    ApiError::unprocessable(
        "linked_person_account",
        "This account is linked to a person in Aurora. Use a service account or a bot.",
    )
}

/// One transaction, under the account's lock: no agent identity anywhere on the platform, nobody's
/// linked account, and a kind that may be an agent's. Returns the kind and the copy this one
/// replaced.
async fn activate_pasted(
    s: &AppState,
    p: &Pasted<'_>,
    account: &PresenceIdentity,
    sealed: &str,
) -> Result<(PresenceAccountKind, Option<String>), ApiError> {
    let reference = account.platform_user_ref.as_str();
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    repo::lock_account(&mut tx, p.integ.id, reference).await?;
    let row = repo::get_for_update(&mut tx, p.presence)
        .await?
        // Detached meanwhile, or its account changed under a replacement. (Without one to
        // match, a manual presence from before `origin` was recorded becomes pasted here, and
        // only on success.)
        .filter(|r| {
            p.same_account.is_none_or(|same| {
                r.origin == PASTED && r.platform_user_ref.as_deref() == Some(same)
            })
        })
        .ok_or_else(|| ApiError::not_found("Presence not found."))?;
    let scope = super::account_scope(&mut tx, p.integ.id, None).await?;
    if repo::account_in_use(&mut *tx, &scope, reference, Some(p.presence)).await? {
        return Err(account_in_use());
    }
    if repo::account_is_linked(&mut *tx, &scope, reference).await? {
        return Err(linked_person_account());
    }
    let kind = account_kind(account, p.attested)?;
    let handle = sanitize::one_line(&account.handle, 200);
    repo::activate(&mut *tx, p.presence, Some(reference), Some(&handle), sealed)
        .await
        .map_err(|e| match e {
            DbError::UniqueViolation { ref constraint }
                if constraint.as_deref() == Some(IDENTITY_CONSTRAINT) =>
            {
                account_in_use()
            }
            other => map_insert(other),
        })?;
    repo::set_pasted(&mut *tx, p.presence, kind.as_str()).await?;
    memory::bump_agent_sync(&mut tx, row.agent_id).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok((kind, row.credentials_ref))
}

/// `PUT /v1/presences/{id}/credentials` (C-1233): a new token of the account a pasted presence
/// already uses. The right a dedicated attach needs; a refusal leaves the presence as it was.
pub async fn replace_credentials(
    s: &AppState,
    c: &Caller,
    id: Uuid,
    req: ReplacePresenceCredentialsRequest,
) -> Result<Presence, ApiError> {
    let (row, agent) = load_presence(s, c, id).await?;
    let connector = connectors::get(&s.pool, &row.connector_id).await?;
    let platform = platform_label(connector.as_ref(), &row.connector_id);
    require_attach(s, c, &agent, PresenceMode::Dedicated, &platform).await?;
    if row.mode != "dedicated" || row.origin != PASTED || row.connection_id.is_some() {
        return Err(ApiError::unprocessable(
            "not_pasted",
            "This presence has no pasted token to replace.",
        ));
    }
    if !row.served {
        return Err(not_served());
    }
    let integ = integ_repo::get(&s.pool, row.integration_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Presence not found."))?;
    if integ.status != "active" {
        return Err(ApiError::conflict(
            "conflict",
            "The integration is not active.",
        ));
    }
    let connector = connector.filter(|r| r.status == "active").ok_or_else(|| {
        ApiError::unavailable("connector_unavailable", "The connector is not active.")
    })?;
    let manifest = crate::domains::connectors::effective_manifest_ref(&connector);
    let defs = manual_fields(manifest);
    if defs.is_empty() || !capability_enabled(manifest, &integ.config, "presence_dedicated") {
        return Err(ApiError::unprocessable(
            "mode_unsupported",
            "This connector does not offer that presence mode.",
        ));
    }
    let parsed = fields::parse(&defs, &req.fields)?;
    let account = row
        .platform_user_ref
        .as_deref()
        .ok_or_else(|| ApiError::conflict("conflict", "The presence is not set up yet."))?;
    let pasted = Pasted {
        integ: &integ,
        presence: id,
        agent_org: row.org_id,
        attested: attested(&row, req.service_account),
        same_account: Some(account),
    };
    let kind = validate_manual(s, &pasted, &parsed.credentials).await?;
    if row.status != "active" {
        // (C-1180) Tags from before now are not this attach's.
        repo::set_attached_now(&s.pool, id).await?;
    }
    audit_presence(
        s,
        c,
        &agent,
        "channel_presence.replace_token",
        id,
        json!({"integration_id": row.integration_id, "account_kind": kind.as_str()}),
    );
    let row = repo::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Presence not found."))?;
    view_of(s, row).await
}

async fn delete_row(s: &AppState, id: Uuid, agent: Uuid) -> Result<(), ApiError> {
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    repo::delete(&mut *tx, id).await?;
    memory::bump_agent_sync(&mut tx, agent).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(())
}

fn audit_presence(
    s: &AppState,
    c: &Caller,
    agent: &agents::AgentRow,
    action: &str,
    id: Uuid,
    meta: Value,
) {
    audit::record(
        s,
        AuditEvent::by(c, action)
            .org(agent.org_id)
            .workspace(agent.workspace_id)
            .target("channel_presence", id)
            .metadata(meta),
    );
}

// ----------------------------------------------------------------------- detach

pub async fn detach(s: &AppState, c: &Caller, id: Uuid) -> Result<(), ApiError> {
    let (row, agent) = load_presence(s, c, id).await?;
    // Copies sealed first; a seal failure refuses the detach (503) and removes nothing.
    let mut dep = deprovision::prepare(s, deprovision::Scope::Presence(id)).await?;
    let done = async {
        let mut tx = s.pool.begin().await.map_err(DbError::from)?;
        let Some(cur) = repo::get_for_update(&mut tx, id).await? else {
            return Err(ApiError::not_found("Presence not found."));
        };
        dep.enqueue(&mut tx).await?;
        repo::forget_agent_routing(&mut tx, cur.agent_id, cur.integration_id).await?;
        repo::delete(&mut *tx, id).await?;
        memory::bump_agent_sync(&mut tx, cur.agent_id).await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok::<_, ApiError>(())
    }
    .await;
    if let Err(e) = done {
        dep.rollback(s).await;
        return Err(e);
    }
    dep.committed(s).await;
    if let Some(sealed) = &row.credentials_ref {
        discard(s, &presence_seal_ctx(row.id, row.org_id), sealed).await;
    }
    audit_presence(
        s,
        c,
        &agent,
        "channel_presence.detach",
        id,
        json!({"integration_id": row.integration_id}),
    );
    Ok(())
}

// --------------------------------------------------------------------- reattach

pub async fn reattach(
    s: &AppState,
    c: &Caller,
    id: Uuid,
    req: ReattachRequest,
) -> Result<Presence, ApiError> {
    let fields_in = req.fields;
    let (row, agent) = load_presence(s, c, id).await?;
    let integ = integ_repo::get(&s.pool, row.integration_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Presence not found."))?;
    let platform = platform_label(
        connectors::get(&s.pool, &integ.connector_id)
            .await?
            .as_ref(),
        &integ.connector_id,
    );
    require_attach(s, c, &agent, PresenceMode::parse(&row.mode), &platform).await?;
    if !row.served {
        return Err(not_served());
    }
    if integ.status != "active" {
        return Err(ApiError::conflict(
            "conflict",
            "The integration is not active.",
        ));
    }
    if row.mode == "shared" {
        if integ.shared_bot.is_none() {
            return Err(ApiError::unprocessable(
                "no_shared_bot",
                "The integration has no shared bot.",
            ));
        }
        repo::set_status(&s.pool, id, "active", None).await?;
    } else {
        let connector = connectors::get(&s.pool, &integ.connector_id)
            .await?
            .filter(|r| r.status == "active")
            .ok_or_else(|| {
                ApiError::unavailable("connector_unavailable", "The connector is not active.")
            })?;
        let manifest = crate::domains::connectors::effective_manifest_ref(&connector);
        let defs = manual_fields(manifest);
        // (C-1233) A pasted presence is checked with a pasted token, never provisioned.
        let pasted = row.origin == PASTED;
        // (C-1187) A backed presence is checked again with the connection's current token.
        if row.connection_id.is_some() {
            let spec = backed::connection_spec(&connector).ok_or_else(|| {
                ApiError::unprocessable(
                    backed::CONNECTION_UNAVAILABLE,
                    "This platform no longer takes an app connection.",
                )
            })?;
            let p = Platform {
                integration: &integ,
                connector: &connector,
                spec,
            };
            backed::reattach(s, &row, &p).await?;
        } else if !pasted && (defs.is_empty() || fields_optional(manifest)) {
            if fields_in.as_ref().is_some_and(|f| !f.is_empty()) {
                return Err(unprocessable_field(
                    "/fields",
                    "this presence takes no setup fields",
                ));
            }
            if !provision_enabled(manifest, &integ.config) {
                return Err(provision_unavailable());
            }
            let mut tx = s.pool.begin().await.map_err(DbError::from)?;
            repo::set_status(&mut *tx, id, "pending_setup", None).await?;
            enqueue_provision(
                &mut tx,
                &s.config.external_url,
                &integ.connector_id,
                integ.id,
                id,
                &agent,
            )
            .await?;
            tx.commit().await.map_err(DbError::from)?;
        } else {
            if defs.is_empty() {
                return Err(ApiError::unprocessable(
                    "mode_unsupported",
                    "This connector does not offer that presence mode.",
                ));
            }
            let parsed = fields::parse(&defs, &fields_in.unwrap_or_default())?;
            let check = Pasted {
                integ: &integ,
                presence: id,
                agent_org: row.org_id,
                attested: attested(&row, req.service_account),
                // (SEC-185 (2)) A pasted account is only ever replaced by itself.
                same_account: row.platform_user_ref.as_deref().filter(|_| pasted),
            };
            validate_manual(s, &check, &parsed.credentials).await?;
        }
    }
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    // (C-1180) Tags from before now are not this attach's.
    repo::set_attached_now(&mut *conn, id).await?;
    memory::bump_agent_sync(&mut conn, row.agent_id).await?;
    drop(conn);
    audit_presence(s, c, &agent, "channel_presence.reattach", id, json!({}));
    let row = repo::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Presence not found."))?;
    view_of(s, row).await
}

// ------------------------------------------------- connector-plane result hooks

/// `presence.provision` finished: store the bot identity and sealed credentials and activate
/// (13 §5.7). A malformed result or an identity already in use leaves the presence in
/// `needs_attention`.
pub async fn on_provision_done(
    s: &AppState,
    tx: &mut PgConnection,
    presence_id: Uuid,
    data: &Value,
) -> Result<(), ApiError> {
    let Some(p) = repo::get_for_update(tx, presence_id).await? else {
        return Ok(()); // detached meanwhile
    };
    let Ok(res) = serde_json::from_value::<PresenceProvisionResult>(data.clone()) else {
        repo::set_status(
            &mut *tx,
            p.id,
            "needs_attention",
            Some("invalid_provision_result"),
        )
        .await?;
        return Ok(());
    };
    let bytes =
        serde_json::to_vec(&res.credentials).map_err(|e| ApiError::internal(e.to_string()))?;
    let sealed = s
        .vault
        .seal(&presence_seal_ctx(p.id, p.org_id), Secret::from(bytes))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let col = sealed.to_column();
    // A savepoint keeps the outer transaction (op result) usable after a unique violation.
    let mut sp = sqlx::Connection::begin(&mut *tx)
        .await
        .map_err(DbError::from)?;
    let done = repo::activate(
        &mut *sp,
        p.id,
        Some(&res.platform_user_ref),
        Some(&res.handle),
        &col,
    )
    .await;
    match done {
        Ok(_) => {
            sp.commit().await.map_err(DbError::from)?;
            memory::bump_agent_sync(tx, p.agent_id).await?;
            if let Some(old) = p.credentials_ref {
                discard(s, &presence_seal_ctx(p.id, p.org_id), &old).await;
            }
        }
        Err(_) => {
            sp.rollback().await.map_err(DbError::from)?;
            discard(s, &presence_seal_ctx(p.id, p.org_id), &col).await;
            repo::set_status(&mut *tx, p.id, "needs_attention", Some("identity_in_use")).await?;
        }
    }
    Ok(())
}

/// A provisioning op failed for good.
pub async fn on_provision_failed(
    tx: &mut PgConnection,
    presence_id: Uuid,
    code: &str,
) -> Result<(), ApiError> {
    if let Some(p) = repo::get(&mut *tx, presence_id).await?
        && p.status == "pending_setup"
    {
        repo::set_status(&mut *tx, presence_id, "needs_attention", Some(code)).await?;
    }
    Ok(())
}

/// `credential_dead` (13 §5.7): the connector layer already marked the presence/integration
/// `disabled`. Operators see it on the resource, in the audit log, and the agent's home sync
/// regenerates (tool availability).
pub async fn on_credential_dead(
    tx: &mut PgConnection,
    s: &AppState,
    integration: Option<Uuid>,
    presence: Option<Uuid>,
    connector_id: &str,
) -> Result<(), ApiError> {
    let mut org = None;
    if let Some(p) = presence {
        if let Some(row) = repo::get(&mut *tx, p).await? {
            org = Some(row.org_id);
            memory::bump_agent_sync(tx, row.agent_id).await?;
        }
    } else if let Some(i) = integration {
        if let Some(row) = integ_repo::get(&mut *tx, i).await? {
            org = row.org_id;
        }
        repo::bump_agents_of_integration(tx, i).await?;
    }
    let mut ev = AuditEvent::new(
        AuditActor::system(connector_id.to_owned()).with_source("channel"),
        "channel.credential_dead",
        Outcome::Failure,
    )
    .metadata(json!({"integration_id": integration, "presence_id": presence}));
    if let Some(o) = org {
        ev = ev.org(o);
    }
    if let Some(p) = presence {
        ev = ev.target("channel_presence", p);
    } else if let Some(i) = integration {
        ev = ev.target("channel_integration", i);
    }
    audit::record(s, ev);
    Ok(())
}

/// (FIX-230, D-473(a), C-1157) Whether `agent` is one of the person's **own** agents for chat: the
/// person has access to its workspace in their own right (`authz::own_access`: an active direct or
/// group binding; the implicit owner role of an org admin does not count) or reaches it through an
/// approved person reach grant on the integration. Chat offers and auto-picks only these;
/// authorization (`can_use`) is unchanged.
pub async fn is_own_agent(
    pool: &sqlx::PgPool,
    user: Uuid,
    workspace_id: Uuid,
    agent_id: Uuid,
    integration: Uuid,
    platform_refs: &[String],
) -> Result<bool, DbError> {
    if aurora_db::authz::own_access(pool, user, workspace_id)
        .await?
        .is_some()
    {
        return Ok(true);
    }
    aurora_db::repo::reach_grants::approved_person_reach(pool, agent_id, integration, platform_refs)
        .await
}
