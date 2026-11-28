//! The one place a platform sign-in link is made (docs/13 §5.9, C-1182). The link binds a chat
//! account to whoever opens it first, so it may only be told to its owner: where the platform has
//! no private channel (`dm: false`) there is none, whoever asks for it (the inbox, the `link`
//! command, a click on a card, or the connector's `link-start`).

use super::has_dm;
use aurora_core::ApiError;
use aurora_core::token::{self, TokenPrefix};
use aurora_db::repo::{channel_integrations as integrations, connectors, link_requests};
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

const LINK_TTL_SECS: f64 = 30.0 * 60.0;

pub(crate) enum SignInLink {
    /// The platform has no private channel to tell it in.
    NoPrivateChannel,
    /// The person was given one within the throttle window.
    Throttled,
    Made {
        url: String,
        expires: DateTime<Utc>,
    },
}

/// For whom, and how often.
pub(crate) struct Request<'a> {
    pub integration_id: Uuid,
    pub platform_user_ref: &'a str,
    pub email_hint: Option<&'a str>,
    pub display_name: Option<&'a str>,
    /// At most one link per person in this many seconds; `None` = no limit.
    pub throttle_secs: Option<f64>,
}

pub(crate) async fn make(
    conn: &mut PgConnection,
    external_url: &str,
    r: Request<'_>,
) -> Result<SignInLink, ApiError> {
    let integration = integrations::get(&mut *conn, r.integration_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Integration not found."))?;
    let manifest = connectors::get(&mut *conn, &integration.connector_id)
        .await?
        .and_then(|c| crate::domains::connectors::effective_manifest(&c));
    if !has_dm(manifest.as_ref(), &integration.config) {
        return Ok(SignInLink::NoPrivateChannel);
    }
    let tok = token::generate(TokenPrefix::Invitation);
    let hash = token::hash(tok.expose());
    let made = match r.throttle_secs {
        Some(throttle) => {
            link_requests::insert_throttled(
                conn,
                r.integration_id,
                r.platform_user_ref,
                &hash,
                LINK_TTL_SECS,
                throttle,
                r.email_hint,
                r.display_name,
            )
            .await?
        }
        None => Some(
            link_requests::insert(
                &mut *conn,
                r.integration_id,
                r.platform_user_ref,
                &hash,
                LINK_TTL_SECS,
                r.email_hint,
            )
            .await?,
        ),
    };
    Ok(match made {
        None => SignInLink::Throttled,
        Some((_, expires)) => SignInLink::Made {
            url: format!(
                "{}/link/channel?token={}",
                external_url.trim_end_matches('/'),
                tok.expose()
            ),
            expires,
        },
    })
}
