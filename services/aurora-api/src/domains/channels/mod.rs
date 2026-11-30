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
pub mod agent_text;
mod bindings;
pub mod card_requests;
pub mod cards;
pub mod commands;
pub mod deprovision;
pub mod doorbell;
mod dto;
pub mod inbox;
mod instance;
mod integrations;
mod links;
pub mod messaging;
pub mod mirror;
pub mod narration;
pub mod presence_connection;
pub mod presences;
mod reach;
mod reach_notify;
mod routes;
pub(crate) mod sign_in_link;

use aurora_core::{ApiError, sanitize};
use serde_json::Value;
use uuid::Uuid;

use crate::domains::connectors::ops::CorrelatedError;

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

/// The organization of an org integration, for the rules about people and agents that still read
/// it (linking, the shared bot, bindings, card clicks, attach, a person's chat token). An
/// **instance integration** has none and is refused until those rules move onto `served()`
/// (P6-ICH-2 replaces every caller): never a fallback to some organization (SEC-183 (1)).
pub(crate) fn require_org_integration(org_id: Option<Uuid>) -> Result<Uuid, ApiError> {
    org_id.ok_or_else(not_served)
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
    on(manifest.and_then(|m| m.pointer(&format!("/capabilities/{name}"))))
        && !matches!(
            config.pointer(&format!("/_capabilities/{name}")),
            Some(Value::Bool(false))
        )
}
