//! Request headers the machine planes read the same way. Each plane keeps its own token kind,
//! error texts and replica lookup.

use aurora_core::ApiError;
use aurora_protocol::runner::HDR_REPLICA;
use http::{HeaderMap, StatusCode, header};
use uuid::Uuid;

/// 426 `protocol_unsupported` for a `X-Aurora-Protocol` that is not `<prefix><n>` with `n <= max`.
/// A request without the header passes.
pub fn check_protocol(
    headers: &HeaderMap,
    prefix: &str,
    max: u32,
    message: &str,
    supported: &[&str],
) -> Result<(), ApiError> {
    let Some(v) = headers
        .get(aurora_protocol::version::HEADER)
        .and_then(|v| v.to_str().ok())
    else {
        return Ok(());
    };
    let n = v.strip_prefix(prefix).and_then(|n| n.parse::<u32>().ok());
    if n.is_none_or(|n| n > max) {
        return Err(ApiError::new(
            StatusCode::UPGRADE_REQUIRED,
            "protocol_unsupported",
            message,
        )
        .with_details(serde_json::json!({ "supported": supported })));
    }
    Ok(())
}

/// The replica named by `X-Aurora-Replica`, when it is a UUID.
pub fn replica_header(headers: &HeaderMap) -> Option<Uuid> {
    headers
        .get(HDR_REPLICA)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Uuid::parse_str(v).ok())
}

/// [`replica_header`] for a call that needs a replica: 403 `replica_unknown` without one.
pub fn required_replica(headers: &HeaderMap) -> Result<Uuid, ApiError> {
    replica_header(headers).ok_or_else(|| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "replica_unknown",
            "X-Aurora-Replica missing or invalid; register again.",
        )
    })
}

/// The `Authorization` value after the exact prefix `Bearer `.
pub fn strict_bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn protocol_header_is_absent_or_a_known_version() {
        let check = |value: Option<&str>| {
            let mut h = HeaderMap::new();
            if let Some(v) = value {
                h.insert(aurora_protocol::version::HEADER, v.parse().unwrap());
            }
            check_protocol(&h, "plane/", 1, "Unsupported.", &["plane/1"])
        };
        for ok in [None, Some("plane/0"), Some("plane/1")] {
            assert!(check(ok).is_ok(), "{ok:?}");
        }
        for refused in ["plane/2", "other/1", "plane/x", "1"] {
            let e = check(Some(refused)).unwrap_err();
            assert_eq!(e.code(), "protocol_unsupported", "{refused}");
            assert_eq!(
                e.details(),
                Some(&serde_json::json!({ "supported": ["plane/1"] }))
            );
        }
    }
}
