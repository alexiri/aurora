//! A served GitLab connector: the real connector under the SDK runtime, a fake core and the
//! wiremock GitLab.

#![allow(dead_code, clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use aurora_conformance_connector::fake_core::{FakeCore, eventually};
use aurora_conformance_connector::gitlab_driver::{self, GitlabDriver, SECRET};
use aurora_conformance_connector::gitlab_platform::{FakeGitlab, SERVER};
use aurora_conformance_connector::target::{ConnectorUnderTest, Harness, TOKEN};
use aurora_connector_gitlab::connector::GitlabConnector;
use aurora_connector_gitlab::integ::Settings;
use aurora_connector_sdk::Connector;
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

pub const WAIT: Duration = Duration::from_secs(10);

/// The agent's account `nm`, two people and a bot.
pub const NM: u64 = 101;
pub const ANN: u64 = 102;
pub const BOB: u64 = 103;
pub const CI: u64 = 104;
pub const PROJECT: u64 = 7001;
pub const ISSUE: u64 = 501;
pub const OTHER: u64 = 502;
pub const MR: u64 = 601;

pub struct Options {
    pub config: Value,
    pub credentials: Value,
    pub scopes: Vec<&'static str>,
    /// Days from today until the account's token expires; `None`: never.
    pub expires_in: Option<u64>,
    pub tune: fn(&mut Settings),
}

impl Default for Options {
    fn default() -> Self {
        Self {
            config: json!({"server_url": SERVER}),
            credentials: json!({"doorbell_secret": SECRET}),
            scopes: vec!["api"],
            expires_in: Some(200),
            tune: |_| {},
        }
    }
}

pub struct T {
    pub h: Harness,
    pub gl: Arc<FakeGitlab>,
    pub connector: Arc<GitlabConnector>,
    pub integration: Uuid,
    pub presence: Uuid,
    pub connection: Uuid,
    pub token: String,
}

pub async fn start(options: Options, seed: impl FnOnce(&FakeGitlab)) -> T {
    let core = FakeCore::start(TOKEN).await.expect("core");
    let gl = Arc::new(FakeGitlab::start().await);
    let today = gitlab_driver::today();
    gl.state().today = Some(today);
    gl.add_user(NM, "nm", false);
    gl.add_user(ANN, "ann", false);
    gl.add_user(BOB, "bob", false);
    gl.add_user(CI, "ci", true);
    gl.add_project(PROJECT, "acme/widgets", "private");
    let token = {
        let mut st = gl.state();
        st.groups.push(("acme".into(), vec![NM, BOB]));
        st.add_item(
            "Issue",
            PROJECT,
            ISSUE,
            1,
            "Disk full on node 12",
            "plain description",
            ANN,
        );
        st.add_item("Issue", PROJECT, OTHER, 2, "Another", "other", ANN);
        st.add_item("MergeRequest", PROJECT, MR, 1, "Add a", "an mr", ANN);
        let expires = options
            .expires_in
            .map(|d| (today + chrono::Days::new(d)).to_string());
        st.new_token(NM, &options.scopes, expires)
    };
    seed(&gl);
    let mut settings = gitlab_driver::settings(&gl.uri());
    (options.tune)(&mut settings);
    let connector = Arc::new(GitlabConnector::new(settings).managed());
    let integration = Uuid::now_v7();
    let (presence, connection) = (Uuid::now_v7(), Uuid::now_v7());
    core.add_integration_with(integration_of(
        integration,
        options.config,
        options.credentials,
    ));
    core.add_connection(connection, 1, json!({"token": token}));
    core.add_presence(presence_of(presence, integration, connection, &token, 1));
    let driver = Arc::new(GitlabDriver::new(
        gl.clone(),
        connector.clone(),
        core.probe(),
        integration,
    ));
    let h = Harness::start(
        core,
        integration,
        ConnectorUnderTest::InProcess(connector.clone()),
        driver,
    )
    .await
    .expect("harness");
    h.approve_and_wait().await.expect("ready");
    let t = T {
        h,
        gl,
        connector,
        integration,
        presence,
        connection,
        token,
    };
    t.wait("the presence is served", || t.account().map(|_| ()))
        .await;
    // The first poll has happened.
    t.wait("the first poll", || {
        (t.gl.state().polls() >= 1).then_some(())
    })
    .await;
    t
}

pub fn integration_of(id: Uuid, config: Value, credentials: Value) -> Integration {
    Integration {
        id,
        org_id: Uuid::nil(),
        scope: None,
        tenant_ref: SERVER.into(),
        tenant_label: "tracker.test".into(),
        config,
        credentials,
        credentials_version: 1,
        shared_bot: None,
        status: "active".into(),
    }
}

pub fn presence_of(
    id: Uuid,
    integration: Uuid,
    connection: Uuid,
    token: &str,
    version: u64,
) -> Presence {
    Presence {
        id,
        integration_id: integration,
        mode: PresenceMode::Dedicated,
        agent: AgentRef {
            id: Uuid::nil(),
            handle: "rex".into(),
            name: "Rex".into(),
            avatar_url: None,
        },
        platform_user_ref: Some(NM.to_string()),
        handle: Some("@nm".into()),
        credentials: Some(json!({"token": token})),
        credentials_version: Some(version),
        status: "active".into(),
        status_reason: None,
        connection_id: Some(connection),
        setup: None,
        attached_at: None,
        origin: None,
    }
}

impl T {
    pub async fn wait<V>(&self, what: &str, f: impl FnMut() -> Option<V>) -> V {
        eventually(WAIT, f)
            .await
            .unwrap_or_else(|| panic!("timed out waiting for {what}"))
    }

    pub fn account(&self) -> Option<Arc<aurora_connector_gitlab::integ::Account>> {
        self.connector
            .shared
            .integration(self.integration)?
            .account(self.presence)
    }

    /// The doorbell's answer to `secret`.
    pub async fn ring_with(&self, integration: Uuid, secret: Option<&str>, body: &str) -> u16 {
        let mut request = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/gl/doorbell/{integration}"));
        if let Some(s) = secret {
            request = request.header("X-Gitlab-Token", s);
        }
        let router = self.connector.router().expect("router");
        router
            .oneshot(
                request
                    .body(axum::body::Body::from(body.to_owned()))
                    .expect("request"),
            )
            .await
            .expect("response")
            .status()
            .as_u16()
    }

    /// Rings the doorbell and waits for the poll it causes to be over.
    pub async fn poll(&self) {
        let before = self.gl.state().polls();
        assert_eq!(
            self.ring_with(self.integration, Some(SECRET), "{}").await,
            200
        );
        self.wait("a poll", || {
            (self.gl.state().polls() > before).then_some(())
        })
        .await;
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    /// Polls until the agent has no pending to-do.
    pub async fn settle(&self) {
        let before = self.gl.state().polls();
        assert_eq!(
            self.ring_with(self.integration, Some(SECRET), "{}").await,
            200
        );
        self.wait("every to-do handled", || {
            let st = self.gl.state();
            (st.polls() > before && st.pending(NM) == 0).then_some(())
        })
        .await;
    }

    pub fn events(&self) -> Vec<InboundEvent> {
        self.h.core.events()
    }

    /// Runs one operation through the connector.
    pub async fn op(&self, kind: &str, payload: Value) -> OpResult {
        self.op_with(kind, payload, |_| {}).await
    }

    pub async fn op_with(
        &self,
        kind: &str,
        mut payload: Value,
        change: impl FnOnce(&mut Operation),
    ) -> OpResult {
        let id = Uuid::now_v7();
        if kind == "message.post" && payload.get("op_marker").is_none() {
            payload["op_marker"] = json!(id.to_string());
        }
        let mut op = Operation {
            op_id: id,
            kind: OpKind::from_wire(kind).expect("kind"),
            integration_id: Some(self.integration),
            presence_id: Some(self.presence),
            attempt: 1,
            maybe_sent: false,
            payload,
            credentials: None,
            user_credential: None,
        };
        change(&mut op);
        self.connector.execute(op).await
    }

    /// An operation the core queues and the runtime claims (what the file routes demand).
    pub async fn queued(&self, kind: &str, mut payload: Value) -> OpResult {
        let id = Uuid::now_v7();
        let id = if kind == "message.post" {
            payload["op_marker"] = json!(id.to_string());
            self.h
                .core
                .enqueue_with_id(id, kind, Some(self.integration), payload)
        } else {
            // As the core does for reads: the operation names the presence.
            self.h
                .core
                .enqueue_for_presence(kind, Some(self.integration), self.presence, payload)
        };
        self.h
            .core
            .wait_result(id, WAIT)
            .await
            .unwrap_or_else(|| panic!("no result for {kind}"))
    }

    /// A `message.post` into the issue.
    pub fn post(&self, thread: &str, extra: Value) -> Value {
        let mut payload = json!({
            "target": {"space_ref": PROJECT.to_string(), "thread_ref": thread},
            "sender": {"presence_id": self.presence},
            "content": {"text": "the answer"},
        });
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            payload[k] = v;
        }
        payload
    }

    /// The notes of an item as GitLab holds them: `(discussion, author, body)`.
    pub fn notes(&self, item: u64) -> Vec<(String, u64, String)> {
        self.gl
            .state()
            .notes_of(item)
            .into_iter()
            .map(|(d, n)| (d, n.author, n.body))
            .collect()
    }

    /// The replica loses the integration (its lease lapses elsewhere) and gets it back, the
    /// core still serving `token` at `version`.
    pub async fn lose_lease(&self) {
        self.h.core.remove_integration(self.integration);
        self.wait("the integration closed", || {
            self.connector
                .shared
                .integration(self.integration)
                .is_none()
                .then_some(())
        })
        .await;
    }

    pub fn reopen(&self, token: &str, version: u64) {
        self.h.core.add_integration_with(integration_of(
            self.integration,
            json!({"server_url": SERVER}),
            json!({"doorbell_secret": SECRET}),
        ));
        self.h.core.add_presence(presence_of(
            self.presence,
            self.integration,
            self.connection,
            token,
            version,
        ));
    }

    pub async fn finish(self) {
        self.h.finish().await.expect("finish");
    }
}

pub fn data(r: &OpResult) -> Value {
    assert_eq!(r.outcome, Outcome::Ok, "op failed: {:?}", r.error);
    r.data.clone().unwrap_or(Value::Null)
}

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
