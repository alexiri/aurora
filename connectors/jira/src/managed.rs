//! Library entry point for the connector host (13 §3.1): the connector built from a managed
//! connector's assignment.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use aurora_connector_sdk::Connector;
use aurora_protocol::connector::ConnectorManifest;
use serde_json::Value;

use crate::api::NetPolicy;
use crate::connector::JiraConnector;
use crate::integ::{Host, Settings};

/// The type id of this connector (`package.id`).
pub const TYPE_ID: &str = "jira";

/// The manifest this type announces to the core (with `instance_setup`).
pub fn manifest() -> ConnectorManifest {
    JiraConnector::new(Settings::default())
        .managed()
        .manifest()
}

/// Builds the [`Settings`] from an assignment. Errors name the setting, never a value.
pub fn settings_from_assignment(settings: &Value) -> Result<Settings, String> {
    let public_url = match settings.get("public_url") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            Some(s.trim_end_matches('/').to_owned()).filter(|u| !u.is_empty())
        }
        Some(_) => return Err("setting `public_url` must be a string".into()),
    };
    let catchup = match settings.get("catchup_window_secs") {
        None | Some(Value::Null) => 600,
        Some(v) => v
            .as_u64()
            .filter(|s| (1..=86_400).contains(s))
            .ok_or("setting `catchup_window_secs` must be a number from 1 to 86400")?,
    };
    // One for the host process: a connector the host restarts goes on with what the last one
    // knew about each account's token.
    static HOST: LazyLock<Arc<Host>> = LazyLock::new(Arc::default);
    Ok(Settings {
        public_url,
        catchup: Duration::from_secs(catchup),
        net: NetPolicy::from_env_var("AURORA_JIRA_ALLOW_PRIVATE_NETWORKS"),
        host: HOST.clone(),
        ..Settings::default()
    })
}

/// The connector instance for one assignment: run it with the SDK runtime and mount its
/// [`Connector::router`] under `/connectors/<id>/`.
pub fn from_assignment(
    settings: &Value,
    _secrets: &BTreeMap<String, String>,
    _api_url: &str,
) -> Result<JiraConnector, String> {
    Ok(JiraConnector::new(settings_from_assignment(settings)?).managed())
}
