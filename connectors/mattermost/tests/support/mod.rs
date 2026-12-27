//! The rig setup the mock-platform tests share: one integration of the connector, posting its
//! events to a core, and the platform's channel lookup.

#![allow(dead_code, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use aurora_connector_mattermost::api::NetPolicy;
use aurora_connector_mattermost::integ::{Integ, Settings};
use aurora_connector_sdk::{CoreClient, IntegrationHandle, RetryPolicy, spawn_event_poster};
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Integration `1` of `team` on the platform at `server`, with the shared bot `bot`.
pub fn integ(
    core: &str,
    server: &str,
    team: &str,
    bot: &str,
    credentials: Value,
    capabilities: &[&str],
) -> Arc<Integ> {
    let client = Arc::new(CoreClient::new(core, "aun_test", RetryPolicy::default()).unwrap());
    let (tx, rx) = tokio::sync::watch::channel(false);
    let sink = spawn_event_poster(client, rx);
    std::mem::forget(tx);
    let settings = Settings {
        public_url: Some("https://connector.test".into()),
        hmac_key: b"k".to_vec(),
        catchup_window: Duration::from_secs(60),
        api_url: None,
        token_check: Duration::from_secs(3600),
        capabilities: None,
        test_control: false,
        net: NetPolicy::allow_all(),
    };
    let id = Uuid::from_u128(1);
    let integration = Integration {
        id,
        org_id: Uuid::nil(),
        scope: None,
        tenant_ref: format!("mm.test/{team}"),
        tenant_label: "T".into(),
        config: json!({"server_url": server}),
        credentials,
        credentials_version: 1,
        shared_bot: Some(SharedBot {
            platform_user_ref: bot.into(),
            handle: "aurora".into(),
            display_name: "Aurora".into(),
        }),
        status: "active".into(),
    };
    let declared: BTreeSet<String> = capabilities.iter().map(|s| (*s).to_owned()).collect();
    Arc::new(
        Integ::from_config(
            &integration,
            &[],
            &declared,
            sink,
            IntegrationHandle::new(id),
            settings,
        )
        .unwrap(),
    )
}

/// The open channel `channel` of `team`.
pub async fn mock_channel(mm: &MockServer, channel: &str, team: &str) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v4/channels/{channel}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": channel, "team_id": team, "type": "O", "name": "general", "display_name": "General"
        })))
        .mount(mm)
        .await;
}
