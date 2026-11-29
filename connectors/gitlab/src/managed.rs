//! Library entry point for the connector host (13 §3.1): the connector built from a managed
//! connector's assignment.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use aurora_connector_sdk::Connector;
use aurora_protocol::connector::ConnectorManifest;
use serde_json::Value;

use crate::api::NetPolicy;
use crate::connector::GitlabConnector;
use crate::integ::Settings;
use crate::unsaved::UnsavedTokens;

/// The type id of this connector (`package.id`).
pub const TYPE_ID: &str = "gitlab";

/// The manifest this type announces to the core (with `instance_setup`).
pub fn manifest() -> ConnectorManifest {
    GitlabConnector::new(Settings::default())
        .managed()
        .manifest()
}

/// Builds the [`Settings`] from an assignment. Errors name the setting, never a value. GitLab
/// keeps every tag until it is handled, so `catchup_window_secs` changes nothing here.
pub fn settings_from_assignment(settings: &Value) -> Result<Settings, String> {
    let public_url = match settings.get("public_url") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            Some(s.trim_end_matches('/').to_owned()).filter(|u| !u.is_empty())
        }
        Some(_) => return Err("setting `public_url` must be a string".into()),
    };
    // One for the host process: a connector the host restarts goes on storing what the last
    // one rotated.
    static UNSAVED: LazyLock<Arc<UnsavedTokens>> = LazyLock::new(Arc::default);
    Ok(Settings {
        public_url,
        net: NetPolicy::from_env_var("AURORA_GITLAB_ALLOW_PRIVATE_NETWORKS"),
        unsaved: UNSAVED.clone(),
        ..Settings::default()
    })
}

/// The connector instance for one assignment: run it with the SDK runtime and mount its
/// [`Connector::router`] under `/connectors/<id>/`.
pub fn from_assignment(
    settings: &Value,
    _secrets: &BTreeMap<String, String>,
    _api_url: &str,
) -> Result<GitlabConnector, String> {
    Ok(GitlabConnector::new(settings_from_assignment(settings)?).managed())
}
