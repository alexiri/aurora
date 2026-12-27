//! What the served-connector rigs of the tracker platforms share: the integration row, the
//! readers of operation results and events, and the local server of a driver.

#![allow(clippy::panic, clippy::expect_used)]

use aurora_protocol::connector::*;
use axum::Router;
use serde_json::Value;
use uuid::Uuid;

/// The integration of a platform at `server`.
pub fn integration_of(server: &str, id: Uuid, config: Value, credentials: Value) -> Integration {
    Integration {
        id,
        org_id: Uuid::nil(),
        scope: None,
        tenant_ref: server.into(),
        tenant_label: "tracker.test".into(),
        config,
        credentials,
        credentials_version: 1,
        shared_bot: None,
        status: "active".into(),
    }
}

/// The data of an operation that succeeded.
pub fn data(r: &OpResult) -> Value {
    assert_eq!(r.outcome, Outcome::Ok, "op failed: {:?}", r.error);
    r.data.clone().unwrap_or(Value::Null)
}

/// The error code of an operation that failed.
pub fn failed(r: &OpResult) -> ErrorCode {
    assert_eq!(r.outcome, Outcome::Error, "op succeeded: {:?}", r.data);
    r.error.clone().expect("error").code
}

pub fn message(e: &InboundEvent) -> MessagePosted {
    match e.parse() {
        Ok(EventPayload::MessagePosted(m)) => m,
        other => panic!("not message.posted: {other:?}"),
    }
}

pub fn addressed(e: &InboundEvent) -> ItemAddressed {
    match e.parse() {
        Ok(EventPayload::ItemAddressed(m)) => m,
        other => panic!("not item.addressed: {other:?}"),
    }
}

/// Serves `app` on a loopback port for as long as the test runs; returns its address.
pub async fn serve(app: Router) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(format!("http://{address}"))
}
