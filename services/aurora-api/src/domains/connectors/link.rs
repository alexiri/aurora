//! `POST /v1/connector/link-start` (docs/13 §4): a 30-minute single-use link request for a
//! platform user of an integration this replica owns. The `aui_` token is returned only inside
//! the URL; only its hash is stored.

use super::auth::ConnectorCtx;
use super::ops::{invalid, require_active};
use crate::app::AppState;
use crate::domains::channels::sign_in_link::{self, SignInLink};
use crate::http::json::Json;
use aurora_core::ApiError;
use aurora_db::DbError;
use aurora_db::repo::channel_integrations as integrations;
use aurora_protocol::connector::{LinkStartRequest, LinkStartResponse};
use axum::extract::State;
use axum::routing::post;
use http::StatusCode;
use utoipa_axum::router::OpenApiRouter;

const USER_REF_MAX_CHARS: usize = 512;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().route("/connector/link-start", post(link_start))
}

async fn link_start(
    c: ConnectorCtx,
    State(s): State<AppState>,
    Json(req): Json<LinkStartRequest>,
) -> Result<Json<LinkStartResponse>, ApiError> {
    require_active(&c)?;
    if req.platform_user_ref.is_empty()
        || req.platform_user_ref.chars().count() > USER_REF_MAX_CHARS
    {
        return Err(invalid("platform_user_ref must be 1-512 characters"));
    }
    integrations::get_owned(&s.pool, &c.connector.id, c.replica, req.integration_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Integration not found."))?;
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    let made = sign_in_link::make(
        &mut conn,
        &s.config.external_url,
        sign_in_link::Request {
            integration_id: req.integration_id,
            platform_user_ref: &req.platform_user_ref,
            email_hint: None,
            display_name: None,
            throttle_secs: None,
        },
    )
    .await?;
    let SignInLink::Made { url, expires } = made else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "sign_in_link_unavailable",
            "This platform has no private channel, so it takes no sign-in links.",
        ));
    };
    Ok(Json(LinkStartResponse {
        url,
        expires_at: expires.to_rfc3339(),
    }))
}
