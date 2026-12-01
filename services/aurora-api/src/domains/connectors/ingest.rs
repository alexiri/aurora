//! `POST /v1/connector/events` (docs/13 §4, §6 invariant 3): durable, deduped inbox insert.
//!
//! Each event is validated and checked on its own: its integration must exist, belong to this
//! connector and be owned by the calling replica. Rejections carry a neutral code: `invalid`
//! (bad event), `not_found` (unknown integration, or one of another connector: not
//! distinguished), `forbidden` (owned by another replica). The response is sent after commit.

use super::auth::ConnectorCtx;
use super::ops::{invalid, notify, require_active};
use crate::app::AppState;
use crate::domains::channels::addressed_reasons;
use crate::domains::channels::location::{self, on_server};
use crate::http::json::Json;
use aurora_core::ApiError;
use aurora_db::DbError;
use aurora_db::bus::Channel;
use aurora_db::repo::channel_inbox as inbox;
use aurora_db::repo::channel_integrations as integrations;
use aurora_protocol::common::Validate;
use aurora_protocol::connector::{
    ErrorCode, EventKind, EventsRequest, EventsResponse, ItemAddressed, Location,
    MAX_EVENTS_PER_BATCH, RejectedEvent,
};
use axum::extract::State;
use axum::routing::post;
use serde_json::json;
use std::collections::HashMap;
use utoipa_axum::router::OpenApiRouter;
use uuid::Uuid;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().route("/connector/events", post(events))
}

/// Why an `item.addressed` event is refused: `invalid` (not the shape, or an item that is not on
/// the integration's server) or `unsupported_reason` (a reason the connector does not declare).
fn addressed_problem(
    payload: &serde_json::Value,
    declared: &[String],
    tenant_ref: Option<&str>,
) -> Option<ErrorCode> {
    let Ok(item) = serde_json::from_value::<ItemAddressed>(payload.clone()) else {
        return Some(ErrorCode::Invalid);
    };
    if item.validate().is_err() {
        return Some(ErrorCode::Invalid);
    }
    if !declared.iter().any(|d| d == item.reason.as_str()) {
        return Some(ErrorCode::from_wire("unsupported_reason").unwrap_or(ErrorCode::Invalid));
    }
    if !tenant_ref.is_some_and(|t| on_server(&item.item.url, t)) {
        return Some(ErrorCode::Invalid);
    }
    None
}

/// (C-1235, SEC-186) The payload as it is stored: its `location`, if any, checked and rewritten
/// ([`location::clean`]). A link that is not on the integration's server, and anything else
/// that is not what it says, is left out; the event is never refused for its location.
fn with_clean_location(payload: &mut serde_json::Value, server: Option<&str>) {
    let Some(map) = payload.as_object_mut() else {
        return;
    };
    let Some(raw) = map.remove("location") else {
        return;
    };
    let cleaned = serde_json::from_value::<Location>(raw)
        .ok()
        .and_then(|l| location::clean(l, server))
        .and_then(|l| serde_json::to_value(l).ok());
    if let Some(l) = cleaned {
        map.insert("location".to_owned(), l);
    }
}

async fn events(
    c: ConnectorCtx,
    State(s): State<AppState>,
    Json(req): Json<EventsRequest>,
) -> Result<Json<EventsResponse>, ApiError> {
    require_active(&c)?;
    if req.events.len() > MAX_EVENTS_PER_BATCH {
        return Err(invalid(format!(
            "at most {MAX_EVENTS_PER_BATCH} events per request"
        )));
    }
    let ids: Vec<Uuid> = req.events.iter().map(|e| e.integration_id).collect();
    let owners: HashMap<Uuid, (String, Option<Uuid>)> = inbox::integration_owners(&s.pool, &ids)
        .await?
        .into_iter()
        .map(|(id, conn, owner)| (id, (conn, owner)))
        .collect();

    let mut out = EventsResponse::default();
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    for mut e in req.events {
        let event_id = e.event_id.clone();
        let reject = |code| RejectedEvent {
            event_id: event_id.clone(),
            code,
        };
        if e.validate().is_err() {
            out.rejected.push(reject(ErrorCode::Invalid));
            continue;
        }
        match owners.get(&e.integration_id) {
            Some((conn, _)) if *conn != c.connector.id => {
                out.rejected.push(reject(ErrorCode::NotFound));
                continue;
            }
            None => {
                out.rejected.push(reject(ErrorCode::NotFound));
                continue;
            }
            Some((_, owner)) if *owner != Some(c.replica) => {
                out.rejected.push(reject(ErrorCode::Forbidden));
                continue;
            }
            Some(_) => {}
        }
        // (C-1180) A tag must be one the approved manifest declares, about an item of the
        // integration's own server.
        if e.kind == EventKind::ItemAddressed {
            let reasons = addressed_reasons(
                crate::domains::connectors::effective_manifest(&c.connector).as_ref(),
            );
            let tenant = integrations::get(&mut *tx, e.integration_id)
                .await?
                .map(|i| i.tenant_ref);
            if let Some(code) = addressed_problem(&e.payload, &reasons, tenant.as_deref()) {
                out.rejected.push(reject(code));
                continue;
            }
        }
        // C-326: `api:` is reserved for `Idempotency-Key` values stored in `turns.source_event_id`.
        if e.event_id.starts_with("api:") {
            out.rejected.push(reject(
                ErrorCode::from_wire("reserved_event_id").unwrap_or(ErrorCode::Invalid),
            ));
            continue;
        }
        if matches!(e.kind, EventKind::MessagePosted | EventKind::ItemAddressed)
            && e.payload.get("location").is_some()
        {
            let server = integrations::get(&mut *tx, e.integration_id)
                .await?
                .and_then(|i| location::server_of(&i));
            with_clean_location(&mut e.payload, server.as_deref());
        }
        let fresh = inbox::insert(
            &mut *tx,
            &c.connector.id,
            e.integration_id,
            &e.event_id,
            e.kind.as_str(),
            &e.payload,
        )
        .await?;
        if fresh {
            out.accepted.push(e.event_id);
        } else {
            out.duplicates.push(e.event_id);
        }
    }
    if !out.accepted.is_empty() {
        notify(&mut tx, Channel::Inbox, &json!({})).await?;
    }
    tx.commit().await.map_err(DbError::from)?;
    Ok(Json(out))
}
