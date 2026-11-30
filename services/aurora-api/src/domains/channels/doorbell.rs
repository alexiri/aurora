//! An integration's doorbell (docs/13 §3, §5.13; C-1190): a public webhook address at the
//! connector, with a secret the core makes. The secret is sealed inside the integration's
//! credentials, so the config feed delivers it like any other of them. People see it once, when
//! the integration is created or the secret is made again; it is never logged or audited.

use super::dto::Doorbell;
use super::integrations;
use crate::app::AppState;
use crate::audit;
use crate::domains::connectors::integration_seal_ctx;
use crate::domains::connectors::manifest::DOORBELL_FIELD;
use crate::http::auth::Caller;
use aurora_core::{ApiError, Secret, token};
use aurora_db::repo::channel_integrations as repo;
use aurora_db::repo::connectors::{self, ConnectorRow};
use aurora_protocol::connector::{DoorbellSecretIn, ManifestDoorbell};
use aurora_secrets::SecretRef;
use serde_json::Value;
use uuid::Uuid;

/// The doorbell of the connector's **approved** manifest, only for a managed connector.
pub fn spec(connector: &ConnectorRow) -> Option<ManifestDoorbell> {
    if !connector.managed {
        return None;
    }
    let m = crate::domains::connectors::effective_manifest_ref(connector)?;
    serde_json::from_value(m.get("doorbell")?.clone()).ok()
}

/// A new secret: 32 random bytes as URL-safe base64 without padding, because one platform
/// carries it as a path segment.
pub fn generate() -> Secret<String> {
    Secret::new(
        token::generate_setting()
            .expose()
            .trim_end_matches('=')
            .replace('+', "-")
            .replace('/', "_"),
    )
}

/// What a person copies into the platform. With `secret_in: "path"` the address holds the
/// secret and is secret itself.
pub fn address(
    s: &AppState,
    connector: &ConnectorRow,
    spec: &ManifestDoorbell,
    integration: Uuid,
    secret: &Secret<String>,
) -> Doorbell {
    let base = connector
        .settings
        .as_ref()
        .and_then(|v| v.get("public_url"))
        .and_then(Value::as_str)
        .map_or_else(
            || {
                let external = s.config.external_url.trim_end_matches('/');
                format!("{external}/connectors/{}", connector.id)
            },
            str::to_owned,
        );
    let path = spec
        .path
        .replace("{integration_id}", &integration.to_string());
    let (path, secret) = match spec.secret_in {
        DoorbellSecretIn::Header => (path, Some(secret.expose().clone())),
        DoorbellSecretIn::Path => (path.replace("{secret}", secret.expose()), None),
    };
    Doorbell {
        url: format!("{}{path}", base.trim_end_matches('/')),
        secret,
    }
}

/// Nobody chooses the secret: not as a credential, and never as a (readable) setting.
pub fn refuse_chosen(object: &Value, pointer: &str) -> Result<(), ApiError> {
    if object.get(DOORBELL_FIELD).is_none() {
        return Ok(());
    }
    Err(ApiError::invalid_field(
        "Invalid request.",
        format!("{pointer}/{DOORBELL_FIELD}"),
        "is made by Aurora and cannot be supplied",
    ))
}

/// The credentials without the secret: what a connector is asked to check.
pub fn without_secret(mut credentials: Value) -> Value {
    if let Some(o) = credentials.as_object_mut() {
        o.remove(DOORBELL_FIELD);
    }
    credentials
}

/// `new` credentials carrying exactly the secret `stored` ones hold (or none).
pub fn keeping_secret(new: &Value, stored: &Value) -> Value {
    let mut out = without_secret(new.clone());
    if let (Some(o), Some(secret)) = (out.as_object_mut(), stored.get(DOORBELL_FIELD)) {
        o.insert(DOORBELL_FIELD.to_owned(), secret.clone());
    }
    out
}

/// `credentials` with a freshly made secret in them.
pub fn with_secret(mut credentials: Value, secret: &Secret<String>) -> Value {
    if let Some(o) = credentials.as_object_mut() {
        o.insert(
            DOORBELL_FIELD.to_owned(),
            Value::String(secret.expose().clone()),
        );
    }
    credentials
}

pub fn changed_meanwhile() -> ApiError {
    ApiError::conflict(
        "conflict",
        "The integration's credentials changed meanwhile. Try again.",
    )
}

/// `POST /channel-integrations/{id}/doorbell-secret`: whoever may change the integration (C-1218) makes a
/// new secret. The old one is no longer served from this commit on.
pub async fn regenerate(s: &AppState, c: &Caller, id: Uuid) -> Result<Doorbell, ApiError> {
    let row = integrations::load_admin(s, c, id).await?;
    if row.status == "validating" {
        return Err(ApiError::conflict(
            "conflict",
            "The integration is still being validated.",
        ));
    }
    let connector = connectors::get(&s.pool, &row.connector_id)
        .await?
        .ok_or_else(|| ApiError::internal("The integration's connector is missing."))?;
    let Some(spec) = spec(&connector) else {
        return Err(ApiError::unprocessable(
            "doorbell_unsupported",
            "This connector has no webhook to make a secret for.",
        ));
    };
    let secret = generate();
    let credentials = with_secret(integrations::open_json(s, &row).await?, &secret);
    let sealed = integrations::seal_json(s, row.id, row.org_id, &credentials)
        .await?
        .to_column();
    let done = async {
        let mut tx = audit::begin(s).await?;
        // Sealing happens outside the transaction: refuse to overwrite anything newer.
        let now = repo::get_for_update(&mut tx, row.id)
            .await?
            .ok_or_else(|| ApiError::not_found("Integration not found."))?;
        if now.credentials_version != row.credentials_version {
            return Err(changed_meanwhile());
        }
        repo::swap_credentials(&mut *tx, row.id, &sealed).await?;
        let event =
            integrations::integration_event(c, row.org_id, "channel_integration.doorbell_rotate")
                .target("channel_integration", row.id);
        audit::commit_critical(tx, &event).await
    }
    .await;
    if let Err(e) = done {
        integrations::discard(s, &integration_seal_ctx(row.id, row.org_id), &sealed).await;
        return Err(e);
    }
    if let Ok(old) = row.credentials_ref.parse::<SecretRef>() {
        integrations::discard(
            s,
            &integration_seal_ctx(row.id, row.org_id),
            &old.to_column(),
        )
        .await;
    }
    Ok(address(s, &connector, &spec, row.id, &secret))
}
