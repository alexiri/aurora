//! Package lifecycle (09 §10): approve / reject / disable / enable / uninstall.

use super::registry::{self, CompileFail};
use super::{service, supersede, upgrade};
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use aurora_core::ApiError;
use aurora_db::DbError;
use aurora_db::repo::plugins::{self, PackageRow};
use aurora_registry::Manifest;
use aurora_registry::claims::ConflictGroup;
use serde_json::json;
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Approve,
    Reject,
    Disable,
    Enable,
}

impl Action {
    const fn name(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Reject => "reject",
            Self::Disable => "disable",
            Self::Enable => "enable",
        }
    }
}

fn clean_reason(r: Option<String>) -> Result<Option<String>, ApiError> {
    let Some(r) = r else { return Ok(None) };
    let r = r.trim().to_owned();
    if r.chars().count() > 64 || r.chars().any(char::is_control) {
        return Err(ApiError::invalid_field(
            "Invalid reason.",
            "/reason",
            "must be at most 64 characters, no control characters",
        ));
    }
    Ok((!r.is_empty()).then_some(r))
}

fn unresolved(groups: &[ConflictGroup]) -> ApiError {
    ApiError::conflict(
        "claim_conflict_unresolved",
        "Host claims conflict with another package; decide a winner first.",
    )
    .with_details(json!({"groups": groups.iter()
        .map(|g| json!({"group_key": g.claim_key, "fingerprint": g.fingerprint}))
        .collect::<Vec<_>>()}))
}

pub async fn act(
    state: &AppState,
    actor: &AuditActor,
    approver: Uuid,
    id: Uuid,
    action: Action,
    reason: Option<String>,
) -> Result<(PackageRow, i64), ApiError> {
    let reason = clean_reason(reason)?;
    let mut tx = audit::begin(state).await?;
    plugins::lock_compile(&mut tx).await?;
    let row = plugins::get_for_update(&mut tx, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Plugin package not found."))?;
    let bad_state = || {
        ApiError::conflict(
            "invalid_state",
            format!("Cannot {} a package that is {}.", action.name(), row.status),
        )
    };
    let mut activated = false;
    let mut flipped = 0_i64;
    let mut flip_meta: Option<serde_json::Value> = None;
    let mut converted_events: Vec<AuditEvent> = Vec::new();
    let mut supersede_event: Option<AuditEvent> = None;
    let mut agent_changed: Vec<String> = Vec::new();
    match action {
        Action::Reject => {
            if row.status != "pending_approval" {
                return Err(bad_state());
            }
            plugins::transition(&mut tx, id, "rejected", reason.as_deref(), None, false).await?;
        }
        Action::Disable => {
            if !matches!(row.status.as_str(), "active" | "pending_approval") {
                return Err(bad_state());
            }
            let was_active = row.status == "active";
            plugins::transition(
                &mut tx,
                id,
                "disabled",
                reason.as_deref().or(Some("disabled_by_admin")),
                None,
                false,
            )
            .await?;
            if was_active {
                registry::activate_snapshot(state, &mut tx, true)
                    .await
                    .map_err(|f| match f {
                        CompileFail::Api(e) => e,
                        CompileFail::Conflict(g) => unresolved(&g),
                    })?;
            }
        }
        Action::Approve | Action::Enable => {
            let from = if action == Action::Approve {
                "pending_approval"
            } else {
                "disabled"
            };
            if row.status != from {
                return Err(bad_state());
            }
            if action == Action::Enable
                && aurora_registry::upgrade::is_superseded_reason(row.status_reason.as_deref())
            {
                // (FIX-123, D-215) A retired package stays retired: its apps are connect methods
                // of another app now.
                return Err(ApiError::conflict(
                    "superseded",
                    "This package was superseded by another and cannot be enabled again.",
                ));
            }
            if action == Action::Enable && row.approved_at.is_none() {
                // A package disabled before its first approval must go through the
                // approval review (09 §10, 14 plugin approval flow), never `enable`.
                return Err(ApiError::conflict(
                    "invalid_state",
                    "This package was never approved; approve it instead.",
                ));
            }
            if action == Action::Enable {
                let signer = aurora_registry::signature::canonicalize_key_id(&row.signer_key_id)
                    .unwrap_or_else(|| row.signer_key_id.clone());
                let revoked = plugins::all_trusted_keys(&mut *tx).await?.iter().any(|k| {
                    k.revoked_at.is_some()
                        && aurora_registry::signature::canonicalize_key_id(&k.public_key)
                            .unwrap_or_else(|| k.public_key.clone())
                            == signer
                });
                if revoked {
                    return Err(ApiError::conflict(
                        "invalid_state",
                        "The signing key of this package is revoked.",
                    ));
                }
            }
            // RFE-022: the impact is recomputed here, against the live connections and the
            // version this one supersedes, and its flips commit (or roll back) with the
            // activation and its audit row.
            let impact = upgrade::compute(&mut tx, &row).await?;
            // (C-1137) Apps whose summary, essentials, operations file or skills differ from the
            // active version this one replaces; read before that version is superseded.
            if action == Action::Approve {
                let new = service::agent_view(&mut tx, &row).await?;
                let old = service::active_agent_view(&mut tx, &row).await?;
                agent_changed = service::agent_changed(old.as_ref(), &new);
            }
            plugins::supersede_active(&mut tx, &row.package_id).await?;
            plugins::transition(&mut tx, id, "active", None, Some(approver), true).await?;
            let done = upgrade::apply(&mut tx, &impact).await?;
            flipped = done.total;
            flip_meta = Some(done.metadata());
            // (FIX-123, D-215) Apps this version took over as connect methods: move their
            // connections and retire their package before the snapshot is compiled.
            let manifest: Manifest = serde_json::from_value(row.manifest.clone())
                .map_err(|e| ApiError::internal(format!("stored manifest unreadable: {e}")))?;
            let sup = supersede::apply(&mut tx, &manifest, &row.version).await?;
            if !sup.is_empty() {
                supersede_event = Some(
                    AuditEvent::new(actor.clone(), "plugin.supersede", Outcome::Success)
                        .target("plugin_package", id)
                        .metadata(json!({
                            "package_id": row.package_id, "version": row.version,
                            "result": sup.metadata(),
                        })),
                );
            }
            // (FIX-084) A request held under the `full` grant that was just converted must not be
            // released on the strength of that approval.
            let converted: Vec<Uuid> = done.converted.iter().map(|c| c.connection_id).collect();
            aurora_db::repo::approvals::lock_connection_revocations(&mut tx, &converted).await?;
            for c in &done.converted {
                let ended = aurora_db::repo::approvals::abandon_pending_depending_on(
                    &mut tx,
                    aurora_db::repo::approvals::Dependency::Connection {
                        connection_id: c.connection_id,
                        agent_id: Some(c.agent_id),
                    },
                )
                .await?;
                crate::domains::approvals::resume::notify_ended(&mut tx, &ended, "access_removed")
                    .await?;
            }
            // (P4-GRANTS, D-123) One security-critical audit row per converted grant, committed
            // with the activation (SEC-67).
            converted_events = done
                .converted
                .iter()
                .map(|c| {
                    AuditEvent::new(actor.clone(), "grant.converted_by_app", Outcome::Success)
                        .org(c.org_id)
                        .workspace(c.workspace_id)
                        .target("agent", c.agent_id)
                        .metadata(json!({
                            "grant_id": c.grant_id, "connection_id": c.connection_id,
                            "app_id": c.app_id, "package_id": row.package_id,
                            "version": row.version,
                            "grant": {"from": "full", "mode": "custom", "tools": c.tools}
                        }))
                })
                .collect();
            // (P6-GL2-4A, C-1266) One row per grant or rule the tool-id conversion wrote, with the
            // same action: `grant: { from, to, tools }`; a rule row says what became of the rule.
            converted_events.extend(done.changed.iter().map(|c| {
                let mut ev =
                    AuditEvent::new(actor.clone(), "grant.converted_by_app", Outcome::Success)
                        .org(c.org_id);
                if let Some(w) = c.workspace_id {
                    ev = ev.workspace(w);
                }
                match (c.agent_id, c.rule_id) {
                    (Some(a), _) => ev = ev.target("agent", a),
                    (None, Some(r)) => ev = ev.target("policy_rule", r),
                    _ => {}
                }
                ev.metadata(json!({
                    "grant_id": c.grant_id, "rule_id": c.rule_id,
                    "connection_id": c.connection_id,
                    "app_id": c.app_id, "package_id": row.package_id, "version": row.version,
                    "kind": c.kind,
                    "grant": {"from": c.from, "to": c.to, "tools": c.tools}
                }))
            }));
            match registry::activate_snapshot(state, &mut tx, false).await {
                Ok(_) => activated = true,
                Err(CompileFail::Conflict(groups)) => {
                    drop(tx);
                    if action == Action::Approve
                        && let Ok(mut c) = state.pool.acquire().await
                    {
                        let _ = plugins::transition(
                            &mut c,
                            id,
                            "pending_approval",
                            Some("claim_conflict"),
                            None,
                            false,
                        )
                        .await;
                    }
                    return Err(unresolved(&groups));
                }
                Err(CompileFail::Api(e)) => return Err(e),
            }
        }
    }
    // RFE-008: the decision commits with its audit row, or does not happen.
    let mut meta = json!({"package_id": row.package_id, "version": row.version,
            "reason": reason});
    if let (Some(extra), Some(m)) = (flip_meta, meta.as_object_mut()) {
        // `connections_reauth` and `by_app` counts (C-341).
        if let Some(e) = extra.as_object() {
            m.extend(e.clone());
        }
    }
    if !agent_changed.is_empty() {
        meta["agent_changed"] = json!(agent_changed);
    }
    let ev = AuditEvent::new(
        actor.clone(),
        format!("plugin.{}", action.name()),
        Outcome::Success,
    )
    .target("plugin_package", id)
    .metadata(meta);
    let mut events = vec![ev];
    events.append(&mut converted_events);
    events.extend(supersede_event);
    audit::commit_critical_many(tx, &events).await?;
    if activated {
        let mut meta = json!({"package_id": row.package_id, "version": row.version,
            "connections_reauth": flipped});
        if !agent_changed.is_empty() {
            meta["agent_changed"] = json!(agent_changed);
        }
        audit::record(
            state,
            AuditEvent::new(actor.clone(), "plugin.activate", Outcome::Success)
                .target("plugin_package", id)
                .metadata(meta),
        );
    }
    if activated {
        // (P5-POLISH-4) A newly active package can make an app ready: re-evaluate every open setup request.
        crate::domains::app_setup_requests::service::reevaluate(state, None).await;
    }
    Ok((service::get_row(state, id).await?, flipped))
}

/// Delete a package. Apps that disappear with it and still have live
/// connections need `force`, which orphans those connections.
pub async fn delete(
    state: &AppState,
    actor: &AuditActor,
    id: Uuid,
    force: bool,
) -> Result<(), ApiError> {
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    plugins::lock_compile(&mut tx).await?;
    let row = plugins::get_for_update(&mut tx, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Plugin package not found."))?;
    let mut vanishing: Vec<String> = Vec::new();
    if matches!(row.status.as_str(), "active" | "disabled")
        && let Ok(m) = serde_json::from_value::<Manifest>(row.manifest.clone())
    {
        let others: HashSet<String> = plugins::list_by_status(&mut *tx, &["active"])
            .await?
            .into_iter()
            .filter(|r| r.id != id)
            .filter_map(|r| serde_json::from_value::<Manifest>(r.manifest).ok())
            .flat_map(|m| m.apps.into_iter().map(|a| a.about.id))
            .collect();
        vanishing = m
            .apps
            .into_iter()
            .map(|a| a.about.id)
            .filter(|a| !others.contains(a))
            .collect();
    }
    let live = plugins::live_connection_ids(&mut *tx, &row.package_id, &vanishing).await?;
    if !live.is_empty() {
        if !force {
            return Err(ApiError::conflict(
                "live_connections",
                "The package's apps still have live connections; use force to orphan them.",
            )
            .with_details(json!({"count": live.len()})));
        }
        plugins::orphan_connections(&mut tx, &live).await?;
        for c in &live {
            aurora_db::repo::credentials::notify_gateway_invalidate(&mut *tx, "connection", *c)
                .await?;
        }
    }
    plugins::delete_package(&mut tx, id).await?;
    if row.status == "active" {
        registry::activate_snapshot(state, &mut tx, true)
            .await
            .map_err(|f| match f {
                CompileFail::Api(e) => e,
                CompileFail::Conflict(g) => unresolved(&g),
            })?;
    }
    let ev = AuditEvent::new(actor.clone(), "plugin.delete", Outcome::Success)
        .target("plugin_package", id)
        .metadata(json!({"package_id": row.package_id, "version": row.version,
            "force": force, "orphaned_connections": live.len()}));
    audit::commit_critical(tx, &ev).await?;
    Ok(())
}
