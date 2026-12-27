//! Relay anchor-token authentication (phase 4, P4-PRV-2, D-146; `16 §W17`).
//!
//! Every relay-plane request carries `Authorization: Bearer aul_…` and, after registration,
//! `X-Aurora-Replica: <replica_id>` and `X-Aurora-Protocol: relay/1`. An unknown, expired or
//! malformed `aul_` is 401 with the same body for every cause (SEC-85: no oracle).

use crate::app::AppState;
use crate::http::machine::{check_protocol, replica_header, required_replica, strict_bearer};
use aurora_core::{
    ApiError,
    token::{self, TokenPrefix},
};
use aurora_db::repo::preview_relay as repo;
use axum::extract::FromRequestParts;
use http::{StatusCode, request::Parts};
use uuid::Uuid;

/// Highest relay protocol version understood.
const PROTOCOL: u32 = 1;

fn unauthenticated() -> ApiError {
    // One identical body for every 401 cause (`16 §W17`).
    ApiError::unauthenticated("Relay token required.")
}

/// What the management rate limiter learns from an `aul_` bearer on a relay-plane request
/// (FIX-090).
pub enum LimiterIdentity {
    /// A live relay token: the key its preview-class bucket lives under — the registered
    /// replica when `X-Aurora-Replica` names one of this token's replicas, else the token.
    Live(String),
    /// An unknown, rotated-away or malformed token: the ordinary rejected-bearer path.
    Dead,
    /// The lookup itself failed (database trouble): not the caller's fault, not charged.
    Unknown,
}

/// Authenticates a relay-plane request for the limiter only: no protocol check (a relay
/// speaking a newer protocol must still be counted as the relay it is, and get its 426), no
/// side effect. The handler's own extractor decides the request.
pub async fn limiter_identity(st: &AppState, headers: &http::HeaderMap) -> LimiterIdentity {
    let Some(tok) =
        strict_bearer(headers).filter(|t| token::parse_prefix(t) == Some(TokenPrefix::Relay))
    else {
        return LimiterIdentity::Dead;
    };
    let token_id = match repo::find_relay_token(&st.pool, &token::hash(tok)).await {
        Ok(Some(id)) => id,
        Ok(None) => return LimiterIdentity::Dead,
        Err(_) => return LimiterIdentity::Unknown,
    };
    if let Some(r) = replica_header(headers) {
        match repo::relay_replica_owned(&st.pool, r, token_id).await {
            Ok(true) => return LimiterIdentity::Live(format!("relay-replica:{r}")),
            Ok(false) => {}
            Err(_) => return LimiterIdentity::Unknown,
        }
    }
    // `register` (no replica yet) or a pruned replica: the token's own bucket.
    LimiterIdentity::Live(format!("relay-token:{token_id}"))
}

/// `Authorization: Bearer aul_…` only (used by `register`).
pub struct RelayToken(pub Uuid);

impl FromRequestParts<AppState> for RelayToken {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, ApiError> {
        check_protocol(
            &parts.headers,
            "relay/",
            PROTOCOL,
            "Unsupported relay protocol version.",
            &["relay/1"],
        )?;
        let tok = strict_bearer(&parts.headers)
            .filter(|t| token::parse_prefix(t) == Some(TokenPrefix::Relay))
            .ok_or_else(unauthenticated)?;
        let id = repo::find_relay_token(&st.pool, &token::hash(tok))
            .await?
            .ok_or_else(unauthenticated)?;
        Ok(Self(id))
    }
}

/// Token plus a registered replica (`X-Aurora-Replica`).
pub struct RelayCtx {
    pub token_id: Uuid,
    pub replica: Uuid,
}

impl FromRequestParts<AppState> for RelayCtx {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, ApiError> {
        let RelayToken(token_id) = RelayToken::from_request_parts(parts, st).await?;
        let replica = required_replica(&parts.headers)?;
        if !repo::relay_replica_owned(&st.pool, replica, token_id).await? {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "replica_unknown",
                "Replica unknown or pruned; register again.",
            ));
        }
        Ok(Self { token_id, replica })
    }
}
