//! Agent-facing refusal envelopes (06 §Guidance responses).

use crate::{Body, full_body};
use aurora_core::ApiError;
use http::{HeaderValue, Response, StatusCode, header};
use serde_json::json;

pub fn proxy_auth_required() -> ApiError {
    ApiError::new(
        StatusCode::PROXY_AUTHENTICATION_REQUIRED,
        "proxy_auth_required",
        "This proxy requires a valid Aurora gateway credential in Proxy-Authorization (Basic, password = the credential token).",
    )
}

/// (phase 3, RFE-013, C-312) 407 for an expired BYO agent token: the same envelope as
/// `proxy_auth_required` with `details.reason = "agent_token_expired"`.
pub fn agent_token_expired() -> ApiError {
    ApiError::new(
        StatusCode::PROXY_AUTHENTICATION_REQUIRED,
        "proxy_auth_required",
        "This agent token has expired. Regenerate it in the Aurora dashboard (agent > Connect) and configure the new token.",
    )
    .with_details(json!({ "reason": "agent_token_expired" }))
}

/// (phase 2, RFE-006) 403 `frozen`: the credential is fine, the agent (or its workspace or
/// organization) is paused by an administrator. Not 407: the client must not re-authenticate.
pub fn frozen(level: &str) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "frozen",
        "This agent is paused by an administrator. Its credentials are intact and work again as soon as it is unfrozen.",
    )
    .with_details(json!({ "level": level }))
}

pub fn not_a_proxy_request() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "not_a_proxy_request",
        "This port is a forward proxy. Send CONNECT host:port or an absolute-form http:// request.",
    )
}

pub fn destination_refused(host: &str) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "destination_refused",
        "The destination is a private or internal address and is not permitted.",
    )
    .with_details(json!({ "host": host }))
}

/// (FIX-295) The guard refused the token endpoint of the account's sign-in, so its access
/// could not be renewed. The same code as any refused destination; `host` is that endpoint's.
pub fn token_endpoint_refused(host: &str) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "destination_refused",
        "The account's access could not be renewed: its sign-in server is at a private or internal address that is not permitted. Ask an administrator to check the app's server address.",
    )
    .with_details(json!({ "host": host }))
}

/// (RFE-003) The credential does not hold the `browser` capability.
pub fn open_lane_not_permitted() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "open_lane_not_permitted",
        "This credential may not use the open (tunnel) lane. Browser tunnels are available only to sandboxes started with the browser capability; use the default proxy lane.",
    )
}

/// (RFE-003) The effective open-lane posture is `disabled`.
pub fn open_lane_disabled(manage_url: &str) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "open_lane_disabled",
        format!(
            "Browser tunnels are disabled by policy. Review the open-lane setting at {manage_url}"
        ),
    )
    .with_details(json!({ "manage_url": manage_url }))
}

pub fn method_override_refused() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "method_override_refused",
        "Method override headers and the _method query parameter are not allowed; send the real HTTP method.",
    )
}

/// 421 `host_mismatch`: a tenant- or instance-bound connection used on the wrong host, or (D-231)
/// on its instance's host but outside the registration's base path (`expected_base_url` then names
/// where to send the request).
pub fn host_mismatch(expected_host: &str, base_path: Option<&str>) -> ApiError {
    let (message, details) = match base_path {
        Some(b) => {
            let url = format!("https://{expected_host}{b}");
            (
                format!("This connection is bound to {url}; send the request there."),
                json!({ "expected_host": expected_host, "expected_base_url": url }),
            )
        }
        None => (
            format!("This connection is bound to {expected_host}; send the request to that host."),
            json!({ "expected_host": expected_host }),
        ),
    };
    ApiError::new(StatusCode::MISDIRECTED_REQUEST, "host_mismatch", message).with_details(details)
}

pub fn ambiguous_path() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "ambiguous_path",
        "The request path contains dot segments, encoded slashes, backslashes or NUL and cannot be interpreted unambiguously.",
    )
}

/// (FIX-106) 429: the credential (or the gateway) holds as many tunnels as it may.
pub fn tunnel_limit(scope: &str) -> ApiError {
    ApiError::rate_limited(
        5,
        if scope == "total" {
            "The gateway holds as many tunnels as it allows. Retry shortly."
        } else {
            "This credential already holds as many concurrent tunnels as it may. Close one or retry shortly."
        },
    )
    .with_details(json!({ "limit": "concurrent_tunnels", "scope": scope }))
}

pub fn upstream_timeout() -> ApiError {
    ApiError::gateway_timeout("upstream_timeout", "The upstream did not respond in time.")
}

pub fn bad_gateway() -> ApiError {
    ApiError::bad_gateway("bad_gateway", "Could not connect to the upstream.")
}

pub fn resolution_failed() -> ApiError {
    ApiError::bad_gateway("resolution_failed", "Could not resolve the upstream host.")
}

pub fn credential_store_unavailable() -> ApiError {
    ApiError::unavailable(
        "credential_store_unavailable",
        "Credentials cannot be verified right now. Retry shortly.",
    )
}

/// (phase 3, RFE-014, C-382) 503 `gateway_degraded`: the database is unreachable and the request
/// needs state the caches do not hold. `reason` is `database_unavailable`,
/// `credential_store_unavailable` or `snapshot_not_loaded`. Never a 407: the client must not
/// conclude that its token is bad. Counted in `aurora_gateway_degraded_requests_total`.
pub fn gateway_degraded(reason: &'static str) -> ApiError {
    crate::health::count_refused(reason);
    ApiError::unavailable(
        "gateway_degraded",
        "The gateway cannot reach its database and this request needs information it does not hold. Retry shortly.",
    )
    .with_details(json!({ "reason": reason }))
}

/// Codes answered with `retry-after: 5` and `x-should-retry: true` (C-382).
fn is_degraded_refusal(err: &ApiError) -> bool {
    err.status() == StatusCode::SERVICE_UNAVAILABLE
        && matches!(
            err.code(),
            "gateway_degraded" | "approval_store_unavailable"
        )
}

/// Renders an envelope. Definite (4xx) verdicts carry `x-should-retry: false`.
pub fn response(err: &ApiError) -> Response<Body> {
    let mut res = Response::new(full_body(err.to_json_vec()));
    *res.status_mut() = err.status();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if err.status().is_client_error() {
        h.insert("x-should-retry", HeaderValue::from_static("false"));
    }
    if is_degraded_refusal(err) {
        h.insert("x-should-retry", HeaderValue::from_static("true"));
        h.insert(
            header::RETRY_AFTER,
            HeaderValue::from(crate::health::RETRY_AFTER_SECS),
        );
    }
    if let Some(s) = err.retry_after_secs() {
        h.insert(header::RETRY_AFTER, HeaderValue::from(s));
    }
    if err.status() == StatusCode::PROXY_AUTHENTICATION_REQUIRED {
        h.insert(
            header::PROXY_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"aurora\""),
        );
    }
    res
}

/// (FIX-361) Whether the path is one of the git smart-HTTP requests (the discovery and the two
/// service calls): a `git` client shows a refusal's text and nothing of a JSON body.
#[must_use]
pub fn is_git_smart_path(path: &str) -> bool {
    let p = path.trim_end_matches('/');
    p.ends_with("/info/refs") || p.ends_with("/git-upload-pack") || p.ends_with("/git-receive-pack")
}

/// (FIX-361) [`response`] for a git smart-HTTP request: the same status and headers, and the
/// envelope's message as `text/plain`, which `git` prints after "remote:" where a JSON body
/// would only read "HTTP 403".
pub fn git_response(err: &ApiError) -> Response<Body> {
    let mut res = response(err);
    *res.body_mut() = full_body(format!("{}\n", err.message()).into_bytes());
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    res
}

/// 503 `gateway_restarting` for a new `CONNECT` while the gateway drains (C-382).
pub fn restarting_error() -> ApiError {
    ApiError::unavailable(
        "gateway_restarting",
        "The gateway is restarting. Retry shortly.",
    )
}

/// 503 `gateway_restarting` with `retry-after: 1` (held request at SIGTERM).
pub fn restarting() -> Response<Body> {
    let err = ApiError::unavailable(
        "gateway_restarting",
        "The gateway is restarting while this request awaited approval. Retry shortly.",
    );
    let mut res = response(&err);
    res.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(1u64));
    res
}
