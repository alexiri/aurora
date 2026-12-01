//! Instance administration and the public catalogue of connectors (C-31, C-32).

use super::dto::*;
use super::managed::CatalogType;
use super::{managed, manifest, readiness, setup};
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use aurora_core::token::{self, TokenPrefix};
use aurora_core::{ApiError, FieldError, limits, sanitize};
use aurora_db::repo::channel_integrations as integrations;
use aurora_db::repo::connectors::{self, ConnectorRow};
use aurora_db::{DbError, conflict_code};
use serde_json::{Value, json};
use uuid::Uuid;

/// (C-1068) The facts besides the row that [`readiness::connector_readiness`] reads, from the
/// view's own host reports and replicas.
fn facts_from(
    r: &ConnectorRow,
    types: &[CatalogType],
    host_status: &[HostStatusInfo],
    live_replicas: usize,
) -> readiness::Facts {
    readiness::Facts {
        announced: readiness::announced(r, types),
        host_reports_running: host_status.iter().any(|h| h.state == HostState::Running),
        live_replica: live_replicas > 0,
    }
}

/// The same facts, read for one row (the availability list).
async fn facts(
    s: &AppState,
    r: &ConnectorRow,
    types: &[CatalogType],
) -> Result<readiness::Facts, ApiError> {
    let online = limits::REPLICA_ONLINE_THRESHOLD.as_secs_f64();
    let replicas = connectors::list_live_replicas(&s.pool, &r.id, online)
        .await?
        .len();
    let host_status = managed::managed_view(s, r).await?.host_status;
    Ok(facts_from(r, types, &host_status, replicas))
}

async fn view(
    s: &AppState,
    r: ConnectorRow,
    count: i64,
    types: &[CatalogType],
) -> Result<ConnectorAdmin, ApiError> {
    let online = limits::REPLICA_ONLINE_THRESHOLD.as_secs_f64();
    let replicas: Vec<ReplicaInfo> = connectors::list_live_replicas(&s.pool, &r.id, online)
        .await?
        .into_iter()
        .map(|p| ReplicaInfo {
            id: p.id,
            version: p.version,
            last_seen_at: p.last_seen_at,
        })
        .collect();
    let status = ConnectorStatus::parse(&r.status);
    let update_pending = r.manifest.as_ref().is_some_and(manifest::update_pending);
    let widening = match (&r.manifest, status) {
        (Some(m), ConnectorStatus::PendingApproval) => manifest::stored_widening(m),
        (Some(m), _) if update_pending => manifest::stored_widening(m),
        _ => Vec::new(),
    };
    let pending_version = if update_pending {
        r.version.clone()
    } else {
        None
    };
    let approved = r.manifest.as_ref().and_then(manifest::approved_value);
    let mv = managed::managed_view(s, &r).await?;
    let has_icon = served_icon(&r).is_some();
    let ready = readiness::connector_readiness(
        Some(&r),
        facts_from(&r, types, &mv.host_status, replicas.len()),
    );
    Ok(ConnectorAdmin {
        setup_state: ready.setup_state,
        host_running: ready.host_running,
        next_step: readiness::next_step(ready.setup_state, readiness::Viewer::Administration),
        has_icon,
        managed: r.managed,
        type_id: r.type_id.clone(),
        settings: mv.settings,
        secrets: mv.secrets,
        host_status: mv.host_status,
        id: r.id,
        display_name: r.display_name,
        status,
        version: r.version,
        contract: r.contract.and_then(|c| u32::try_from(c).ok()),
        manifest: r.manifest.as_ref().map(manifest::public),
        manifest_digest: r.manifest_digest,
        approved_manifest_digest: r.approved_manifest_digest,
        approved_manifest: approved,
        widening,
        update_pending,
        pending_version,
        replicas,
        integration_count: count,
        approved_at: r.approved_at,
        created_at: r.created_at,
    })
}

pub(super) async fn view_one(s: &AppState, r: ConnectorRow) -> Result<ConnectorAdmin, ApiError> {
    let n = integrations::count_for_connector(&s.pool, &r.id).await?;
    let (_, types) = managed::live_catalogue(s).await?;
    view(s, r, n, &types).await
}

pub async fn list(s: &AppState) -> Result<ConnectorAdminList, ApiError> {
    let counts = integrations::counts_by_connector(&s.pool).await?;
    let (_, types) = managed::live_catalogue(s).await?;
    let mut items = Vec::new();
    for r in connectors::list(&s.pool).await? {
        let n = counts
            .iter()
            .find(|(id, _)| *id == r.id)
            .map_or(0, |(_, n)| *n);
        items.push(view(s, r, n, &types).await?);
    }
    Ok(ConnectorAdminList { items })
}

fn valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    (2..=32).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Security-critical audit event of a connector change (RFE-008): committed with the change.
pub(super) fn event(actor: &AuditActor, action: &str, id: &str) -> AuditEvent {
    AuditEvent::new(actor.clone(), action, Outcome::Success).target("connector", id)
}

pub async fn create(
    s: &AppState,
    req: CreateConnectorRequest,
    actor: &AuditActor,
) -> Result<ConnectorWithToken, ApiError> {
    if req.managed {
        return managed::create(s, req, actor).await;
    }
    let mut errs = Vec::new();
    if !valid_id(&req.id) {
        errs.push(FieldError::new("/id", "must match [a-z][a-z0-9-]{1,31}"));
    }
    let name = sanitize::label(req.display_name.as_deref().unwrap_or("").trim());
    if name.is_empty() {
        errs.push(FieldError::new("/display_name", "must not be empty"));
    }
    if !errs.is_empty() {
        return Err(ApiError::invalid_request("Invalid connector.", errs));
    }
    let tok = token::generate(TokenPrefix::Connector);
    let mut tx = audit::begin(s).await?;
    let row = connectors::insert(&mut *tx, &req.id, &token::hash(tok.expose()), &name)
        .await
        .map_err(|e| conflict_code(e, &[("connectors_pkey", "conflict")]))?;
    audit::commit_critical(tx, &event(actor, "admin.connector_create", &req.id)).await?;
    Ok(ConnectorWithToken {
        connector: view_one(s, row).await?,
        token: Some(tok.expose().clone()),
    })
}

/// Applies `AURORA_BOOTSTRAP_CONNECTOR_TOKENS` (docs/15): each `id:aun_…` entry is upserted
/// with the hashed token, `awaiting_registration` when new. Manifest approval is unchanged.
pub async fn bootstrap_tokens(s: &AppState) -> Result<(), DbError> {
    for (id, tok) in &s.config.bootstrap_connector_tokens {
        connectors::upsert_bootstrap(&s.pool, id, &token::hash(tok.expose()), id).await?;
        tracing::info!(connector = %id, "bootstrap connector token applied");
    }
    Ok(())
}

pub async fn rotate(
    s: &AppState,
    id: &str,
    actor: &AuditActor,
) -> Result<ConnectorToken, ApiError> {
    // C-454: a managed connector has no `aun_` token.
    let row = connectors::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Connector not found."))?;
    if row.managed {
        return Err(ApiError::conflict(
            "connector_managed",
            "A managed connector has no token.",
        ));
    }
    let tok = token::generate(TokenPrefix::Connector);
    let mut tx = audit::begin(s).await?;
    if !connectors::set_token(&mut *tx, id, &token::hash(tok.expose())).await? {
        return Err(ApiError::not_found("Connector not found."));
    }
    audit::commit_critical(tx, &event(actor, "admin.connector_rotate", id)).await?;
    Ok(ConnectorToken {
        token: tok.expose().clone(),
    })
}

/// Approves exactly the announced manifest (C-31).
pub async fn approve(
    s: &AppState,
    id: &str,
    digest: &str,
    by: Uuid,
    actor: &AuditActor,
) -> Result<ConnectorAdmin, ApiError> {
    let mut tx = audit::begin(s).await?;
    let row = connectors::get_for_update(&mut *tx, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Connector not found."))?;
    let stale = || {
        ApiError::conflict(
            "stale_manifest",
            "The announced manifest changed; review it again.",
        )
    };
    let (Some(stored), Some(current)) = (&row.manifest, &row.manifest_digest) else {
        return Err(stale());
    };
    if current != digest {
        return Err(stale());
    }
    match row.status.as_str() {
        // (D-369) `active` with an update waiting is approved the same way.
        "pending_approval" | "active"
            if row.status == "pending_approval" || manifest::update_pending(stored) =>
        {
            connectors::set_approved(&mut *tx, id, current, &manifest::to_approved(stored), by)
                .await?;
            if row.managed {
                // The status is part of the host's assignments (C-456).
                connectors::bump_revision(&mut *tx).await?;
            }
        }
        // Already approved: idempotent.
        "active" => {}
        _ => {
            return Err(ApiError::conflict(
                "conflict",
                "The connector cannot be approved in its current state.",
            ));
        }
    }
    let ev =
        event(actor, "admin.connector_approve", id).metadata(json!({"manifest_digest": digest}));
    audit::commit_critical(tx, &ev).await?;
    let row = connectors::get(&s.pool, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Connector not found."))?;
    view_one(s, row).await
}

pub async fn delete(s: &AppState, id: &str, actor: &AuditActor) -> Result<(), ApiError> {
    let in_use = || ApiError::conflict("connector_in_use", "The connector still has integrations.");
    if integrations::count_for_connector(&s.pool, id).await? > 0 {
        return Err(in_use());
    }
    let existing = connectors::get(&s.pool, id).await?;
    let mut tx = audit::begin(s).await?;
    match connectors::delete(&mut *tx, id).await {
        Ok(true) => {
            if existing.as_ref().is_some_and(|r| r.managed) {
                connectors::bump_revision(&mut *tx).await?;
            }
            audit::commit_critical(tx, &event(actor, "admin.connector_delete", id)).await?;
            // C-454: a managed connector's sealed settings are discarded after the commit
            // (best effort: a failed discard is logged and never blocks).
            if let Some(r) = existing.filter(|r| r.managed) {
                managed::discard_refs(
                    s,
                    r.secret_owner,
                    setup::refs_of(&r.secret_refs).into_values(),
                )
                .await;
            }
            Ok(())
        }
        Ok(false) => Err(ApiError::not_found("Connector not found.")),
        Err(DbError::ForeignKeyViolation { .. }) => Err(in_use()),
        Err(e) => Err(e.into()),
    }
}

// ------------------------------------------------------------------ catalogue

fn info(r: &ConnectorRow) -> Option<ConnectorInfo> {
    // (D-369) The catalogue offers what the approved manifest declares.
    let m = r.manifest.as_ref().map(manifest::effective)?;
    let fields_of = |v: Option<&Value>| json!({"fields": v.and_then(|v| v.get("fields")).cloned().unwrap_or_else(|| json!([]))});
    let presence = m.get("presence_setup");
    let presence_setup = match presence.and_then(|p| p.get("dedicated")) {
        Some(d) => {
            let mut dedicated = fields_of(Some(d));
            // (C-1233) Without the fields, the connector creates the account.
            if d.get("fields_optional") == Some(&json!(true)) {
                dedicated["fields_optional"] = json!(true);
            }
            json!({ "dedicated": dedicated })
        }
        None => json!({}),
    };
    Some(ConnectorInfo {
        id: r.id.clone(),
        display_name: r.display_name.clone(),
        icon_url: format!("/v1/connectors/{}/icon", r.id),
        setup_guide_md: m
            .get("about")
            .and_then(|a| a.get("setup_guide_md"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        capabilities: m.get("capabilities").cloned().unwrap_or_else(|| json!({})),
        integration_setup: fields_of(m.get("integration_setup")),
        presence_setup,
    })
}

pub async fn catalogue(s: &AppState) -> Result<ConnectorInfoList, ApiError> {
    Ok(ConnectorInfoList {
        items: connectors::list_active(&s.pool)
            .await?
            .iter()
            .filter_map(info)
            .collect(),
    })
}

/// `GET /v1/connector-availability` (C-712, D-218): per connector type announced by a live host
/// plus per unannounced connector row, how far it is from usable, and the instance admins' names.
/// (C-1068) The state comes from [`readiness::connector_readiness`], as on the admin list.
pub async fn availability(
    s: &AppState,
    viewer: readiness::Viewer,
    caller_orgs: &[Uuid],
) -> Result<ConnectorAvailabilityList, ApiError> {
    let offered = integrations::instance_offered_to(&s.pool, caller_orgs).await?;
    let instance_of = |connector: Option<&str>| {
        offered
            .iter()
            .filter(|(id, ..)| connector == Some(id.as_str()))
            .map(
                |(_, integration_id, tenant_label, in_use)| AvailableInstanceIntegration {
                    integration_id: *integration_id,
                    tenant_label: tenant_label.clone(),
                    in_use: *in_use,
                    // Filled by the route, which knows whose organizations these are.
                    org_ids: None,
                },
            )
            .collect()
    };
    let (_, types) = managed::live_catalogue(s).await?;
    let rows = connectors::list(&s.pool).await?;
    let icon =
        |r: &ConnectorRow| (r.status == "active").then(|| format!("/v1/connectors/{}/icon", r.id));
    let item = |type_id: String, name: String, row: Option<&ConnectorRow>, f: readiness::Facts| {
        let ready = readiness::connector_readiness(row, f);
        ConnectorAvailability {
            type_id,
            name,
            icon_url: row.and_then(icon),
            setup_state: ready.setup_state,
            connector_id: row.map(|r| r.id.clone()),
            host_running: ready.host_running,
            can_connect: ready.can_connect,
            next_step: readiness::next_step(ready.setup_state, viewer),
            instance_integrations: instance_of(row.map(|r| r.id.as_str())),
        }
    };
    let mut items: Vec<ConnectorAvailability> = Vec::new();
    for t in &types {
        let row = rows
            .iter()
            .find(|r| r.id == t.type_id || r.type_id.as_deref() == Some(&t.type_id));
        let f = match row {
            Some(r) => facts(s, r, &types).await?,
            None => readiness::Facts {
                announced: true,
                ..readiness::Facts::default()
            },
        };
        items.push(item(
            t.type_id.clone(),
            t.manifest.about.name.clone(),
            row,
            f,
        ));
    }
    for r in &rows {
        if readiness::announced(r, &types) {
            continue;
        }
        let f = facts(s, r, &types).await?;
        items.push(item(
            r.type_id.clone().unwrap_or_else(|| r.id.clone()),
            r.display_name.clone(),
            Some(r),
            f,
        ));
    }
    items.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.type_id.cmp(&b.type_id)));
    let instance_admins = aurora_db::repo::users::instance_admin_names(&s.pool, 10)
        .await?
        .into_iter()
        .map(|name| InstanceAdminName { name })
        .collect();
    Ok(ConnectorAvailabilityList {
        items,
        instance_admins,
    })
}

/// Sanitized PNG icon of an `active` connector (validated at registration).
pub async fn icon(s: &AppState, id: &str) -> Result<Vec<u8>, ApiError> {
    let not_found = || ApiError::not_found("Connector icon not found.");
    let row = connectors::get(&s.pool, id).await?.ok_or_else(not_found)?;
    if row.status != "active" {
        return Err(not_found());
    }
    served_icon(&row).ok_or_else(not_found)
}

/// The icon the route serves for this row; `has_icon` (C-1044) is exactly `is_some()`.
fn served_icon(r: &ConnectorRow) -> Option<Vec<u8>> {
    if r.status != "active" {
        return None;
    }
    r.manifest.as_ref().and_then(manifest::icon_bytes)
}
