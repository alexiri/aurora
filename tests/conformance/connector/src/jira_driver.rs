//! The Jira connector under the `open_spaces` scenarios (13 §7): the real connector,
//! in-process, against the wiremock Jira of [`crate::jira_platform`], with the same `/fake/*`
//! control API the tracker scenarios drive the other trackers with.
//!
//! The scenarios' `NM` / `U1` / `p1` / `p1#1` / `n1` are aliases of Jira's own names and
//! references ([`FakeCore::set_alias`]). A control call that tags rings the connector's
//! doorbell and returns once the poll it caused is over and every tag reached the core.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, bail};
use async_trait::async_trait;
use aurora_connector_jira::api::NetPolicy;
use aurora_connector_jira::connector::JiraConnector;
use aurora_connector_jira::integ::Settings;
use aurora_connector_sdk::Connector;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::driver::*;
use crate::fake_core::{CoreProbe, FakeCore, eventually};
use crate::jira_platform::FakeJira;
use crate::target::{ConnectorUnderTest, Harness, TOKEN};

/// The integration's webhook secret.
pub const SECRET: &str = "doorbell-secret-0123456789abcdef";
/// The agent's account and the person of the scenarios, and their project.
pub const AGENT: &str = "nm";
pub const PERSON: &str = "u1";
pub const PROJECT: u64 = 10000;
pub const PROJECT_KEY: &str = "OPS";
const WAIT: Duration = Duration::from_secs(15);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The day the scenarios run in.
pub fn today() -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap_or_default()
}

/// The connector's settings in a test: the wiremock Jira instead of the server, no waiting.
pub fn settings(jira_uri: &str) -> Settings {
    Settings {
        net: NetPolicy::allow_all(),
        server_override: Some(jira_uri.to_owned()),
        poll_override: Some(Duration::from_secs(3600)),
        doorbell_gap: Duration::from_millis(10),
        dead_grace: Duration::from_secs(60),
        check_on_start: false,
        writeback_backoff: (Duration::from_millis(20), Duration::from_millis(100)),
        retire_retry: Duration::from_millis(50),
        today: Some(today()),
        ..Settings::default()
    }
}

#[derive(Clone)]
struct Control {
    jira: Arc<FakeJira>,
    connector: Arc<JiraConnector>,
    probe: CoreProbe,
    integration: Uuid,
    doorbell: String,
    /// alias → Jira's reference.
    names: Arc<Mutex<HashMap<String, String>>>,
    /// Tags made that must reach the core.
    expected: Arc<Mutex<usize>>,
    http: reqwest::Client,
}

type Reply = (StatusCode, Json<Value>);

fn answer(v: Value) -> Reply {
    (StatusCode::OK, Json(v))
}

fn refused(why: impl ToString) -> Reply {
    (
        StatusCode::CONFLICT,
        Json(json!({"error": why.to_string()})),
    )
}

impl Control {
    fn alias(&self, alias: &str, real: &str) {
        lock(&self.names).insert(alias.to_owned(), real.to_owned());
        self.probe.set_alias(alias, real);
    }

    fn real(&self, alias: &str) -> String {
        lock(&self.names)
            .get(alias)
            .cloned()
            .unwrap_or_else(|| alias.to_owned())
    }

    fn shown(&self, real: &str) -> String {
        lock(&self.names)
            .iter()
            .find(|(_, r)| *r == real)
            .map_or_else(|| real.to_owned(), |(a, _)| a.clone())
    }

    fn issue_id(&self, thread: &str) -> u64 {
        self.real(thread)
            .trim_start_matches("issue:")
            .parse()
            .unwrap_or(0)
    }

    fn pending(&self) -> usize {
        lock(&self.expected).saturating_sub(self.probe.events().len())
    }

    /// Rings the doorbell and waits until the connector polled and nothing is left to send.
    async fn ring(&self) -> anyhow::Result<()> {
        let polls = self.jira.state().searches();
        let r = self
            .http
            .post(&self.doorbell)
            .body(r#"{"anything": "is ignored"}"#)
            .send()
            .await?;
        anyhow::ensure!(
            r.status().is_success(),
            "the doorbell answered {}",
            r.status()
        );
        eventually(WAIT, || {
            (self.jira.state().searches() > polls && self.pending() == 0).then_some(())
        })
        .await
        .context("the doorbell did not lead to a poll that sent every tag")?;
        // The poll's last answers are taken.
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(())
    }
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

async fn account_token(State(c): State<Control>, Json(v): Json<Value>) -> Reply {
    let user = c.real(text(&v, "user_ref"));
    let token = c.jira.state().new_token(&user, "attach", Some(200));
    answer(json!({"token": token.value}))
}

async fn put_item(State(c): State<Control>, Json(v): Json<Value>) -> Reply {
    let alias = text(&v, "ref").to_owned();
    let n: u64 = alias
        .rsplit('#')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    let id = 500 + n;
    let reporter = c.real(text(&v, "reporter_ref"));
    c.alias(&alias, &format!("issue:{id}"));
    c.jira.state().add_issue(
        id,
        &format!("{PROJECT_KEY}-{n}"),
        PROJECT,
        text(&v, "title"),
        text(&v, "description"),
        &reporter,
    );
    answer(json!({"ok": true}))
}

async fn message(State(c): State<Control>, Json(v): Json<Value>) -> Reply {
    let events = c.probe.events().len();
    let issue = c.issue_id(text(&v, "thread_ref"));
    let author = c.real(text(&v, "author_ref"));
    let said = text(&v, "text").replace("<@bot:NM>", "[~nm]");
    let tags = said.contains("[~nm]") && author != AGENT;
    if tags {
        *lock(&c.expected) = events + 1;
    }
    let id = c.jira.state().comment(issue, &author, &said);
    c.alias(text(&v, "message_ref"), &format!("comment:{issue}:{id}"));
    if let Err(e) = c.ring().await {
        return refused(e);
    }
    let reached = c.probe.events().len() > events;
    answer(json!({"ack": if reached { "accepted" } else { "ignored" }}))
}

async fn assign(State(c): State<Control>, Json(v): Json<Value>) -> Reply {
    let events = c.probe.events().len();
    let issue = c.issue_id(text(&v, "item_ref"));
    let actor = c.real(text(&v, "actor_ref"));
    let assignee = c.real(text(&v, "assignee_ref"));
    if let Some(reason) = v.get("reason").and_then(Value::as_str)
        && reason != "assigned"
    {
        return refused(format!("Jira has no {reason}"));
    }
    let tags = assignee == AGENT && actor != AGENT;
    if tags {
        *lock(&c.expected) = events + 1;
    }
    c.jira.state().assign(issue, &actor, &assignee);
    if v.get("quiet").and_then(Value::as_bool) == Some(true) {
        return answer(json!({"ok": true}));
    }
    if let Err(e) = c.ring().await {
        return refused(e);
    }
    let reached = c.probe.events().len() > events;
    answer(json!({"ack": if reached { "accepted" } else { "ignored" }}))
}

async fn doorbell(State(c): State<Control>) -> Reply {
    match c.ring().await {
        Ok(()) => answer(json!({"ok": true})),
        Err(e) => refused(e),
    }
}

async fn polls(State(c): State<Control>) -> Reply {
    let polls = c.jira.state().searches();
    answer(json!({"polls": polls, "pending": c.pending()}))
}

async fn presences(State(c): State<Control>) -> Reply {
    let list: Vec<Value> = c
        .connector
        .shared
        .integration(c.integration)
        .map(|i| i.accounts())
        .unwrap_or_default()
        .iter()
        .map(|a| json!({"id": a.presence_id}))
        .collect();
    answer(json!({"presences": list}))
}

/// What Jira shows: every issue's description and comments. Jira's comments are flat, so
/// nothing is a reply and nothing has a reaction.
async fn posted(State(c): State<Control>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let project = q.get("space_ref").map(|s| c.real(s));
    let mut out = Vec::new();
    let issues: Vec<(u64, u64, String)> = c
        .jira
        .state()
        .issues
        .iter()
        .map(|i| (i.id, i.project, i.description.clone().unwrap_or_default()))
        .collect();
    for (id, in_project, description) in issues {
        if project
            .as_ref()
            .is_some_and(|p| *p != in_project.to_string())
        {
            continue;
        }
        let thread = format!("issue:{id}");
        out.push(
            json!({"message_ref": c.shown(&thread), "thread_ref": c.shown(&thread),
                "text": description, "reply_to": null, "reactions": []}),
        );
        let comments = c.jira.state().comments_on(id);
        for comment in comments {
            let reference = format!("comment:{id}:{}", comment.id);
            out.push(
                json!({"message_ref": c.shown(&reference), "thread_ref": c.shown(&thread),
                    "text": comment.body, "reply_to": null, "reactions": []}),
            );
        }
    }
    answer(json!({"messages": out}))
}

async fn rotate(State(c): State<Control>, Json(v): Json<Value>) -> Reply {
    let Ok(presence) = text(&v, "presence_id").parse::<Uuid>() else {
        return refused("no presence_id");
    };
    let expected = v.get("expected_version").and_then(Value::as_u64);
    match c.connector.rotate_now(presence, expected).await {
        Ok(version) => answer(json!({"version": version})),
        Err(e) => refused(e),
    }
}

async fn report(State(c): State<Control>, Json(v): Json<Value>) -> Reply {
    let Ok(presence) = text(&v, "presence_id").parse::<Uuid>() else {
        return refused("no presence_id");
    };
    let slowed = v.get("slowed").and_then(Value::as_bool) == Some(true);
    match c.connector.report_now(presence, slowed).await {
        Ok(()) => answer(json!({"ok": true})),
        Err(e) => refused(e),
    }
}

async fn unknown(Path(path): Path<String>) -> Reply {
    refused(format!("the Jira driver has no /fake/{path}"))
}

async fn serve(app: Router) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(format!("http://{address}"))
}

/// The platform side the shared scenarios talk to: the people, the project and readiness.
/// Everything else of [`PlatformDriver`] belongs to chat platforms.
pub struct JiraDriver {
    jira: Arc<FakeJira>,
    connector: Arc<JiraConnector>,
    probe: CoreProbe,
    integration: Uuid,
}

impl JiraDriver {
    /// For a test that starts its own harness around `connector`.
    pub fn new(
        jira: Arc<FakeJira>,
        connector: Arc<JiraConnector>,
        probe: CoreProbe,
        integration: Uuid,
    ) -> Self {
        Self {
            jira,
            connector,
            probe,
            integration,
        }
    }
}

fn chat_only<T>() -> Result<T> {
    bail!("a chat platform's scenario: Jira runs the open_spaces ones")
}

#[async_trait]
impl PlatformDriver for JiraDriver {
    async fn wait_ready(&self, timeout: Duration) -> Result<()> {
        eventually(timeout, || {
            self.connector
                .shared
                .integration(self.integration)
                .map(|_| ())
        })
        .await
        .context("the connector never opened the integration")
    }

    async fn capabilities(&self) -> Result<Vec<String>> {
        Ok(self
            .connector
            .manifest()
            .enabled_capabilities()
            .into_iter()
            .map(str::to_owned)
            .collect())
    }

    async fn add_user(&self, u: UserSpec) -> Result<()> {
        let (name, key) = if u.is_bot {
            (AGENT, "JIRAUSER10100")
        } else {
            (PERSON, "JIRAUSER10101")
        };
        self.probe.set_alias(&u.reference, name);
        self.jira
            .add_user(name, key, &format!("{} Tester", u.reference));
        Ok(())
    }

    async fn add_space(&self, s: SpaceSpec) -> Result<()> {
        self.probe.set_alias(&s.reference, &PROJECT.to_string());
        self.jira.add_project(PROJECT, PROJECT_KEY);
        Ok(())
    }

    async fn host_file(&self, _f: FileSpec) -> Result<()> {
        chat_only()
    }
    async fn post_message(&self, _m: MessageSpec) -> Result<Delivered> {
        chat_only()
    }
    async fn click(&self, _c: Click) -> Result<Ack> {
        chat_only()
    }
    async fn bot_added(&self, _s: &str, _b: &str, _a: &str) -> Result<Ack> {
        chat_only()
    }
    async fn presence_removed(&self, _b: &str, _p: Option<Uuid>, _r: &str) -> Result<Ack> {
        chat_only()
    }
    async fn inject(&self, _f: Failure) -> Result<()> {
        chat_only()
    }
    async fn request_link(&self, _u: &str) -> Result<String> {
        chat_only()
    }
    async fn posts(&self, _s: Option<&str>) -> Result<Vec<Post>> {
        chat_only()
    }
    async fn attachment(&self, _m: &str, _n: &str) -> Result<Option<Vec<u8>>> {
        chat_only()
    }
    fn buttons(&self, _post: &Post) -> Vec<Button> {
        Vec::new()
    }
    fn select(&self, _post: &Post) -> Option<Select> {
        None
    }
    fn live_broadcasts(&self, _post: &Post) -> Vec<String> {
        Vec::new()
    }
}

/// The Jira connector under a fresh fake core, with the control API's address in
/// [`Harness::control`]. The aliases of the users and the project are set as they are added.
pub async fn start() -> Result<Harness> {
    let core = FakeCore::start(TOKEN).await?;
    let jira = Arc::new(FakeJira::start().await);
    jira.state().today = Some(today());
    let connector = Arc::new(JiraConnector::new(settings(&jira.uri())).managed());
    let integration = core.add_integration(crate::target::BOT_REF);
    core.remove_integration(integration);
    let integration = Uuid::now_v7();
    let probe = core.probe();
    let callbacks = serve(
        connector
            .router()
            .context("the Jira connector has a doorbell")?,
    )
    .await?;
    let control = Control {
        jira: jira.clone(),
        connector: connector.clone(),
        probe: probe.clone(),
        integration,
        doorbell: format!("{callbacks}/jira/doorbell/{integration}/{SECRET}"),
        names: Arc::default(),
        expected: Arc::default(),
        http: reqwest::Client::new(),
    };
    for (alias, real) in [("NM", AGENT), ("U1", PERSON), ("p1", &PROJECT.to_string())] {
        control.alias(alias, real);
    }
    let app = Router::new()
        .route("/fake/account-tokens", post(account_token))
        .route("/fake/items", post(put_item))
        .route("/fake/messages", post(message))
        .route("/fake/assign", post(assign))
        .route("/fake/doorbell", post(doorbell))
        .route("/fake/polls", get(polls))
        .route("/fake/presences", get(presences))
        .route("/fake/posted", get(posted))
        .route("/fake/rotate", post(rotate))
        .route("/fake/presence-report", post(report))
        .route("/fake/{*path}", get(unknown).post(unknown))
        .with_state(control);
    let address = serve(app).await?;
    let driver = Arc::new(JiraDriver {
        jira,
        connector: connector.clone(),
        probe,
        integration,
    });
    let mut harness = Harness::start(
        core,
        integration,
        ConnectorUnderTest::InProcess(connector),
        driver,
    )
    .await?;
    harness.control = Some(address);
    Ok(harness)
}
