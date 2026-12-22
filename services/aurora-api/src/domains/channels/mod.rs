//! Channel management API (API-006, docs/13 §5.3, §5.7–§5.9): integrations, presences, space
//! bindings, user links, DM defaults and reach. Connector plumbing (ops, config feed, ownership)
//! lives in [`crate::domains::connectors`].
//!
//! Decisions (BE-074):
//! * the config feed ETag is derived from the rows it serves, so row changes invalidate it
//!   without an extra counter;
//! * agent-side presence changes bump the agent's `home_sync_generation`;
//! * deprovision ops are self-contained and committed with the delete (see [`deprovision`],
//!   RFE-024): `integration_id` NULL (claimable by any live replica of the connector), the
//!   payload carries what the connector needs and the credentials ride a sealed copy;
//! * plaintext credentials sent in a `credentials.validate` op payload are blanked once the op
//!   finished.
pub mod actions;
mod agent_chats;
pub mod agent_text;
mod bindings;
pub mod card_requests;
pub mod cards;
pub mod commands;
pub mod deprovision;
pub mod doorbell;
mod dto;
mod failure_line;
pub mod inbox;
mod instance;
mod integrations;
pub mod label_membership;
mod links;
pub(crate) mod location;
pub mod messaging;
pub mod mirror;
pub mod narration;
pub mod presence_connection;
pub mod presences;
mod reach;
mod reach_notify;
mod routes;
pub(crate) mod sign_in_link;
pub mod space_facts;
pub mod space_gate;
pub(crate) mod space_rule_routes;
pub mod space_rules;

use aurora_core::{ApiError, sanitize};
use serde_json::Value;

use crate::domains::connectors::ops::CorrelatedError;
use aurora_db::repo::channel_presences::AccountScope;

pub use dto::*;
pub use links::queue_handle_lookup;
pub use routes::router;

const MESSAGE_MAX: usize = 200;

/// C-38: how a management route reports a correlated op that did not succeed.
pub(crate) fn map_correlated(e: CorrelatedError) -> ApiError {
    match e {
        CorrelatedError::Unavailable => ApiError::unavailable(
            "connector_unavailable",
            "The connector did not answer in time.",
        ),
        CorrelatedError::Failed { code, message } => {
            let message = sanitize::one_line(&message, MESSAGE_MAX);
            let message = if message.is_empty() {
                "The connector rejected the request.".to_owned()
            } else {
                message
            };
            match code.as_str() {
                "invalid" | "forbidden" | "credential_dead" => {
                    ApiError::unprocessable("credentials_invalid", message)
                }
                _ => ApiError::bad_gateway("connector_error", message),
            }
        }
    }
}

/// 422 `integration_not_served`: an integration that does not serve the organization in
/// question.
pub(crate) fn not_served() -> ApiError {
    ApiError::unprocessable(
        "integration_not_served",
        "This platform can't be used for that here.",
    )
}

/// A JSON object (or `null`, read as `{}`) of at most `max` serialized bytes.
pub(crate) fn object_field(
    v: &Value,
    path: &str,
    max: usize,
    allow_empty: bool,
) -> Result<Value, ApiError> {
    let bad = |m: &str| ApiError::invalid_field("Invalid request.", path, m);
    let v = if v.is_null() {
        Value::Object(Default::default())
    } else {
        v.clone()
    };
    let Some(o) = v.as_object() else {
        return Err(bad("must be an object"));
    };
    if o.is_empty() && !allow_empty {
        return Err(bad("must not be empty"));
    }
    if serde_json::to_vec(&v).map_or(usize::MAX, |b| b.len()) > max {
        return Err(bad("too large"));
    }
    Ok(v)
}

/// (C-1182, D-519(e)) Whether the platform has a private channel to a person: `dm`, absent =
/// `true`. Every policy that differs between platforms reads a capability like this one, never a
/// connector's name.
pub(crate) fn has_dm(manifest: Option<&Value>, config: &Value) -> bool {
    let off = |v: Option<&Value>| matches!(v, Some(Value::Bool(false)));
    !off(manifest.and_then(|m| m.pointer("/capabilities/dm")))
        && !off(config.pointer("/_capabilities/dm"))
}

/// (C-1180) The `item.addressed` reasons the connector declares (`addressed`).
pub(crate) fn addressed_reasons(manifest: Option<&Value>) -> Vec<String> {
    manifest
        .and_then(|m| m.pointer("/capabilities/addressed"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the connector offers `name` for this integration: the manifest enables it and the
/// integration's `_capabilities` (reported by `credentials.validate`) do not switch it off.
pub(crate) fn capability_enabled(manifest: Option<&Value>, config: &Value, name: &str) -> bool {
    let on = |v: Option<&Value>| match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Object(_)) => true,
        _ => false,
    };
    let narrowed = |name: &str| {
        matches!(
            config.pointer(&format!("/_capabilities/{name}")),
            Some(Value::Bool(false))
        )
    };
    // (C-1233) A narrowing stored before `presence_provision` existed said "no admin token"
    // with `presence_dedicated: false`. Under a manifest that declares it narrowed with that
    // meaning (`legacy_dedicated_narrowing`) and names `presence_provision`, and while nothing
    // stored does, it is read as narrowing that instead. Without the declaration
    // `presence_dedicated: false` keeps saying no dedicated presence at all.
    let before_provision = manifest.is_some_and(|m| {
        on(m.pointer("/capabilities/legacy_dedicated_narrowing"))
            && m.pointer(PROVISION_IN_MANIFEST).is_some()
    }) && config
        .pointer("/_capabilities/presence_provision")
        .is_none()
        && narrowed("presence_dedicated");
    let off = match name {
        "presence_dedicated" if before_provision => false,
        "presence_provision" if before_provision => true,
        _ => narrowed(name),
    };
    on(manifest.and_then(|m| m.pointer(&format!("/capabilities/{name}")))) && !off
}

const PROVISION_IN_MANIFEST: &str = "/capabilities/presence_provision";

/// (SEC-185) The scope every question "whose account is this?" is asked over, for an
/// integration on `tenant_ref` (its stored one unless it is being validated): the integration
/// alone, unless its connector's **approved** manifest says `account_scope: "host"`, which
/// makes it every integration of the connector on the same host (the part of `tenant_ref`
/// before the first `/`). Never read from the connector's name.
pub(crate) async fn account_scope(
    conn: &mut sqlx::PgConnection,
    integration: uuid::Uuid,
    tenant_ref: Option<&str>,
) -> Result<AccountScope, aurora_db::DbError> {
    let integ = aurora_db::repo::channel_integrations::get(&mut *conn, integration)
        .await?
        .ok_or(aurora_db::DbError::NotFound)?;
    let connector = aurora_db::repo::connectors::get(&mut *conn, &integ.connector_id).await?;
    let host_wide = connector
        .as_ref()
        .and_then(crate::domains::connectors::effective_manifest_ref)
        .and_then(|m| m.pointer("/capabilities/account_scope"))
        .and_then(Value::as_str)
        == Some("host");
    let host = host_wide.then(|| {
        let tenant = tenant_ref.unwrap_or(&integ.tenant_ref);
        tenant.split('/').next().unwrap_or(tenant).to_owned()
    });
    Ok(AccountScope {
        integration,
        connector_id: integ.connector_id,
        host,
    })
}

/// (C-1233) Whether the connector can create an account of an agent's own for this integration.
/// A manifest without `presence_provision` means what `presence_dedicated` says.
pub(crate) fn provision_enabled(manifest: Option<&Value>, config: &Value) -> bool {
    if !capability_enabled(manifest, config, "presence_dedicated") {
        return false;
    }
    if manifest.is_some_and(|m| m.pointer(PROVISION_IN_MANIFEST).is_some()) {
        return capability_enabled(manifest, config, "presence_provision");
    }
    config.pointer("/_capabilities/presence_provision") != Some(&Value::Bool(false))
}
