//! The optional webhook (docs/26 §Receiving): it only makes the connector poll at once. Its
//! body is never read, so nothing a caller sends can become an event.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use uuid::Uuid;

use crate::connector::Shared;

/// GitLab sends the webhook's secret token in this header, as it is.
const HEADER: &str = "x-gitlab-token";

/// Equality that does not say where two secrets differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    let mut differs = u8::from(a.len() != b.len());
    for (i, x) in a.iter().enumerate() {
        differs |= x ^ b.get(i).copied().unwrap_or(0);
    }
    differs == 0
}

async fn ring(
    State(shared): State<Arc<Shared>>,
    Path(integration): Path<String>,
    headers: HeaderMap,
) -> StatusCode {
    let given = headers.get(HEADER).map(|v| v.as_bytes());
    let integ = integration
        .parse::<Uuid>()
        .ok()
        .and_then(|id| shared.integration(id));
    // An unknown integration, one without a secret and a wrong token answer alike.
    let accepted = integ
        .as_ref()
        .is_some_and(|i| match (i.dynamic().doorbell_secret, given) {
            (Some(secret), Some(given)) => same(secret.expose().as_bytes(), given),
            _ => false,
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
        .route("/gl/doorbell/{integration}", post(ring))
        .with_state(shared)
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn secrets_compare_whole() {
        assert!(same(b"abc", b"abc"));
        for other in [&b"abd"[..], b"ab", b"abcd", b""] {
            assert!(!same(b"abc", other));
        }
    }
}
