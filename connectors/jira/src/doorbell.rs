//! The optional webhook (docs/27 §Receiving): it only makes the connector poll at once. Data
//! Center's webhook form has no custom header, so the secret is the last part of the path. The
//! body is never read, so nothing a caller sends can become an event.

use std::sync::Arc;

use aurora_connector_sdk::secret::constant_time_eq;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use uuid::Uuid;

use crate::connector::Shared;

async fn ring(
    State(shared): State<Arc<Shared>>,
    Path((integration, secret)): Path<(String, String)>,
) -> StatusCode {
    let integ = integration
        .parse::<Uuid>()
        .ok()
        .and_then(|id| shared.integration(id));
    // An unknown integration, one without a secret and a wrong secret answer alike.
    let accepted = integ.as_ref().is_some_and(|i| {
        i.dynamic()
            .doorbell_secret
            .is_some_and(|s| constant_time_eq(s.expose().as_bytes(), secret.as_bytes()))
    });
    let Some(integ) = integ.filter(|_| accepted) else {
        return StatusCode::UNAUTHORIZED;
    };
    // Each presence polls at once, at most once per gap: rings in between become one poll.
    for account in integ.accounts() {
        account.ring.notify_one();
    }
    StatusCode::OK
}

pub fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/jira/doorbell/{integration}/{secret}", post(ring))
        .with_state(shared)
}
