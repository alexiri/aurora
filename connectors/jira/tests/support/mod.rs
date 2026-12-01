//! A served Jira connector: the real connector under the SDK runtime, a fake core and the
//! wiremock Jira Data Center.

#![allow(dead_code, clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use aurora_conformance_connector::fake_core::{FakeCore, eventually};
use aurora_conformance_connector::jira_driver::{self, JiraDriver, SECRET};
use aurora_conformance_connector::jira_platform::{FakeJira, SERVER};
use aurora_conformance_connector::target::{ConnectorUnderTest, Harness, TOKEN};
use aurora_connector_jira::connector::JiraConnector;
use aurora_connector_jira::integ::{Account, Settings};
use aurora_connector_sdk::Connector;
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

pub const WAIT: Duration = Duration::from_secs(10);

/// The agent's account `nm` and two people.
pub const NM: &str = "nm";
pub const ANN: &str = "ann";
pub const BOB: &str = "bob";
pub const PROJECT: u64 = 10000;
pub const OTHER_PROJECT: u64 = 10001;
pub const ISSUE: u64 = 501;
pub const OTHER: u64 = 502;
/// An issue of a project the agent does not listen in.
pub const ELSEWHERE: u64 = 601;
pub const ROLE: &str = "Developers";
pub const GROUP: &str = "ops team (restricted)";
pub const THREAD: &str = "issue:501";
pub const ROLE_THREAD: &str = "issue:501#visibility:role:Developers";

/// A comment as Jira holds it: author, body, `(type, value)`.
pub type Stored = (String, String, Option<(String, String)>);

pub struct Options {
    pub config: Value,
    pub credentials: Value,
    pub setup: Value,
    /// Days from today until the account's token expires; `None`: never.
    pub expires_in: Option<i64>,
    pub attached_at: Option<String>,
    pub tune: fn(&mut Settings),
}

impl Default for Options {
    fn default() -> Self {
        Self {
            config: json!({"server_url": SERVER}),
            credentials: json!({"doorbell_secret": SECRET}),
            setup: json!({"projects": ["OPS"]}),
            expires_in: Some(200),
            attached_at: None,
            tune: |_| {},
        }
    }
}

pub struct T {
    pub h: Harness,
    pub jira: Arc<FakeJira>,
    pub connector: Arc<JiraConnector>,
    pub integration: Uuid,
    pub presence: Uuid,
    pub connection: Uuid,
    pub token: String,
    /// The id of the account's token on Jira.
    pub token_id: u64,
    setup: Value,
    attached_at: Option<String>,
}

pub async fn start(options: Options, seed: impl FnOnce(&FakeJira)) -> T {
    let core = FakeCore::start(TOKEN).await.expect("core");
    let jira = Arc::new(FakeJira::start().await);
    let today = jira_driver::today();
    jira.state().today = Some(today);
    jira.add_user(NM, "JIRAUSER10100", "Night Manager");
    jira.add_user(ANN, "JIRAUSER10101", "Ann Smith");
    jira.add_user(BOB, "JIRAUSER10102", "Bob Jones");
    jira.add_project(PROJECT, "OPS");
    jira.add_project(OTHER_PROJECT, "NET");
    let (token, token_id) = {
        let mut st = jira.state();
        st.groups_enabled = true;
        st.roles = vec![
            (ROLE.into(), vec![NM.into(), ANN.into()]),
            ("Administrators".into(), vec![NM.into()]),
        ];
        st.groups = vec![(GROUP.into(), vec![NM.into(), ANN.into()])];
        st.add_issue(
            ISSUE,
            "OPS-1",
            PROJECT,
            "Disk full on node 12",
            "plain description",
            ANN,
        );
        st.add_issue(OTHER, "OPS-2", PROJECT, "Another", "other", ANN);
        st.add_issue(ELSEWHERE, "NET-1", OTHER_PROJECT, "A switch", "net", ANN);
        let token = st.new_token(NM, "attach", options.expires_in);
        (token.value, token.id)
    };
    seed(&jira);
    let mut settings = jira_driver::settings(&jira.uri());
    (options.tune)(&mut settings);
    let connector = Arc::new(JiraConnector::new(settings).managed());
    let integration = Uuid::now_v7();
    let (presence, connection) = (Uuid::now_v7(), Uuid::now_v7());
    core.add_integration_with(integration_of(
        integration,
        options.config,
        options.credentials,
    ));
    core.add_connection(connection, 1, json!({"token": token}));
    let mut p = presence_of(presence, integration, connection, &token, 1);
    p.setup = Some(options.setup.clone());
    p.attached_at.clone_from(&options.attached_at);
    core.add_presence(p);
    let driver = Arc::new(JiraDriver::new(
        jira.clone(),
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
        jira,
        connector,
        integration,
        presence,
        connection,
        token,
        token_id,
        setup: options.setup,
        attached_at: options.attached_at,
    };
    t.wait("the presence is served", || t.account().map(|_| ()))
        .await;
    // The first poll has happened.
    t.wait("the first poll", || {
        (t.jira.state().searches() >= 1).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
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
        platform_user_ref: Some(NM.to_owned()),
        handle: Some("@nm".into()),
        credentials: Some(json!({"token": token})),
        credentials_version: Some(version),
        status: "active".into(),
        status_reason: None,
        connection_id: Some(connection),
        setup: Some(json!({"projects": ["OPS"]})),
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

    pub fn account(&self) -> Option<Arc<Account>> {
        self.connector
            .shared
            .integration(self.integration)?
            .account(self.presence)
    }

    /// The doorbell's answer to `secret`.
    pub async fn ring_with(&self, integration: Uuid, secret: &str, body: &str) -> u16 {
        let request = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/jira/doorbell/{integration}/{secret}"));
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
        let before = self.jira.state().searches();
        assert_eq!(self.ring_with(self.integration, SECRET, "{}").await, 200);
        self.wait("a poll", || {
            (self.jira.state().searches() > before).then_some(())
        })
        .await;
        // Its last answers are taken.
        tokio::time::sleep(Duration::from_millis(200)).await;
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
    pub async fn queued(&self, kind: &str, payload: Value) -> OpResult {
        // As the core does for reads: the operation names the presence.
        let id =
            self.h
                .core
                .enqueue_for_presence(kind, Some(self.integration), self.presence, payload);
        self.h
            .core
            .wait_result(id, WAIT)
            .await
            .unwrap_or_else(|| panic!("no result for {kind}"))
    }

    /// A `message.post` into `thread` of the issue.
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

    pub fn update(&self, message: &Value, text: &str) -> Value {
        json!({"space_ref": PROJECT.to_string(), "message_ref": message,
            "sender": {"presence_id": self.presence}, "content": {"text": text}})
    }

    pub fn history(&self, thread: &str, extra: Value) -> Value {
        let mut payload =
            json!({"space_ref": PROJECT.to_string(), "thread_ref": thread, "limit": 20});
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            payload[k] = v;
        }
        payload
    }

    /// The comments of an issue as Jira holds them: `(author, body, visibility)`.
    pub fn comments(&self, issue: u64) -> Vec<Stored> {
        self.jira
            .state()
            .comments_on(issue)
            .into_iter()
            .map(|c| (c.author, c.body, c.visibility))
            .collect()
    }

    /// The bodies of the comment requests the connector sent (`method`).
    pub fn sent_bodies(&self, method: &str) -> Vec<Value> {
        self.jira
            .state()
            .requests
            .iter()
            .filter(|(m, p, _, _)| {
                m == method && p.contains("/comment") && !p.contains("/properties/")
            })
            .map(|(_, _, _, b)| serde_json::from_str(b).unwrap_or(Value::Null))
            .collect()
    }

    pub async fn check(&self) {
        self.connector
            .check_now(self.presence)
            .await
            .expect("check");
    }

    /// The replica loses the integration (its lease lapses elsewhere).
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

    /// It gets it back, the core still serving `token` at `version`.
    pub fn reopen(&self, token: &str, version: u64) {
        self.h.core.add_integration_with(integration_of(
            self.integration,
            json!({"server_url": SERVER}),
            json!({"doorbell_secret": SECRET}),
        ));
        self.serve(token, version);
    }

    /// The core serves the presence with `token` at `version`.
    pub fn serve(&self, token: &str, version: u64) {
        let mut p = presence_of(
            self.presence,
            self.integration,
            self.connection,
            token,
            version,
        );
        p.setup = Some(self.setup.clone());
        p.attached_at.clone_from(&self.attached_at);
        self.h.core.add_presence(p);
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
