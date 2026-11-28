//! The GitLab connector under the `open_spaces` scenarios (13 §7): the real connector,
//! in-process, against the wiremock GitLab of [`crate::gitlab_platform`], with the same
//! `/fake/*` control API the tracker scenarios drive the fake connector with.
//!
//! The scenarios' `NM` / `U1` / `p1` / `p1#1` / `n1` are aliases of GitLab's own ids
//! ([`FakeCore::set_alias`]). A control call that tags rings the connector's doorbell and returns
//! once the to-do is marked done.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, bail};
use async_trait::async_trait;
use aurora_connector_gitlab::api::NetPolicy;
use aurora_connector_gitlab::connector::GitlabConnector;
use aurora_connector_gitlab::integ::Settings;
use aurora_connector_sdk::Connector;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::driver::*;
use crate::fake_core::{CoreProbe, FakeCore, eventually};
use crate::gitlab_platform::FakeGitlab;
use crate::target::{ConnectorUnderTest, Harness, TOKEN};

/// The integration's webhook secret.
pub const SECRET: &str = "doorbell-secret-0123456789abcdef";
/// The agent's account and the person of the scenarios, and their project.
pub const AGENT: u64 = 101;
pub const PERSON: u64 = 102;
pub const PROJECT: u64 = 7001;
const WAIT: Duration = Duration::from_secs(15);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The day the scenarios run in.
pub fn today() -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap_or_default()
}

/// The connector's settings in a test: the wiremock GitLab instead of the server, no waiting.
pub fn settings(gitlab_uri: &str) -> Settings {
    Settings {
        net: NetPolicy::allow_all(),
        server_override: Some(gitlab_uri.to_owned()),
        poll_override: Some(Duration::from_secs(3600)),
        doorbell_gap: Duration::from_millis(10),
        dead_grace: Duration::from_secs(60),
        check_on_start: false,
        writeback_backoff: (Duration::from_millis(20), Duration::from_millis(100)),
        stuck_backoff: (Duration::from_millis(40), Duration::from_millis(100)),
        today: Some(today()),
        ..Settings::default()
    }
}

#[derive(Clone)]
struct Control {
    gitlab: Arc<FakeGitlab>,
    connector: Arc<GitlabConnector>,
    probe: CoreProbe,
    integration: Uuid,
    doorbell: String,
    /// alias → GitLab's reference.
    names: Arc<Mutex<HashMap<String, String>>>,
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

    fn user(&self, alias: &str) -> u64 {
        self.real(alias).parse().unwrap_or(0)
    }

    fn item_id(&self, thread: &str) -> u64 {
        self.real(thread)
            .rsplit(':')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    }

    /// Rings the doorbell and waits until the connector read the list and nothing is pending.
    async fn ring(&self) -> anyhow::Result<()> {
        let polls = self.gitlab.state().polls();
        let r = self
            .http
            .post(&self.doorbell)
            .header("x-gitlab-token", SECRET)
            .body(r#"{"anything": "is ignored"}"#)
            .send()
            .await?;
        anyhow::ensure!(
            r.status().is_success(),
            "the doorbell answered {}",
            r.status()
        );
        eventually(WAIT, || {
            let st = self.gitlab.state();
            (st.polls() > polls && st.pending(AGENT) == 0).then_some(())
        })
        .await
        .context("the doorbell did not lead to a poll that handled every to-do")
    }

    /// After a tag: whether it reached the core.
    async fn tagged(&self, events: usize) -> Reply {
        if let Err(e) = self.ring().await {
            return refused(e);
        }
        let reached = self.probe.events().len() > events;
        answer(json!({"ack": if reached { "accepted" } else { "ignored" }}))
    }
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

async fn account_token(State(c): State<Control>, Json(v): Json<Value>) -> Reply {
    let user = c.user(text(&v, "user_ref"));
    let expires = (today() + chrono::Days::new(200)).to_string();
    let token = c.gitlab.state().new_token(user, &["api"], Some(expires));
    answer(json!({"token": token}))
}

async fn put_item(State(c): State<Control>, Json(v): Json<Value>) -> Reply {
    let alias = text(&v, "ref").to_owned();
    let iid: u64 = alias
        .rsplit('#')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    let id = 500 + iid;
    let reporter = c.user(text(&v, "reporter_ref"));
    c.alias(&alias, &format!("Issue:{id}"));
    c.gitlab.state().add_item(
        "Issue",
        PROJECT,
        id,
        iid,
        text(&v, "title"),
        text(&v, "description"),
        reporter,
    );
    answer(json!({"ok": true}))
}

async fn message(State(c): State<Control>, Json(v): Json<Value>) -> Reply {
    let events = c.probe.events().len();
    let thread = text(&v, "thread_ref");
    let item = c.item_id(thread);
    let author = c.user(text(&v, "author_ref"));
    let said = text(&v, "text").replace("<@bot:NM>", "@nm");
    let (note, discussion) = c.gitlab.state().comment(item, author, &said);
    let reference = text(&v, "message_ref");
    c.alias(
        reference,
        &format!("{}:note:{note}:{discussion}", c.real(thread)),
    );
    c.tagged(events).await
}

async fn assign(State(c): State<Control>, Json(v): Json<Value>) -> Reply {
    let events = c.probe.events().len();
    let item = c.item_id(text(&v, "item_ref"));
    let actor = c.user(text(&v, "actor_ref"));
    let assignee = c.user(text(&v, "assignee_ref"));
    let action = match v.get("reason").and_then(Value::as_str) {
        Some("approval_requested") => "approval_required",
        Some(other) => other,
        None => "assigned",
    };
    c.gitlab
        .state()
        .push_todo(assignee, action, actor, item, None);
    if v.get("quiet").and_then(Value::as_bool) == Some(true) {
        return answer(json!({"ok": true}));
    }
    c.tagged(events).await
}

async fn doorbell(State(c): State<Control>) -> Reply {
    match c.ring().await {
        Ok(()) => answer(json!({"ok": true})),
        Err(e) => refused(e),
    }
}

async fn polls(State(c): State<Control>) -> Reply {
    let st = c.gitlab.state();
    answer(json!({"polls": st.polls(), "pending": st.pending(AGENT)}))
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

/// What GitLab shows: every item's description and notes, each reply naming the first note of
/// its discussion.
async fn posted(State(c): State<Control>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let project = q.get("space_ref").map(|s| c.real(s));
    let mut out = Vec::new();
    let items: Vec<(u64, u64, String, String)> = c
        .gitlab
        .state()
        .items
        .iter()
        .map(|i| (i.id, i.project, i.kind.clone(), i.description.clone()))
        .collect();
    for (id, in_project, kind, description) in items {
        if project
            .as_ref()
            .is_some_and(|p| *p != in_project.to_string())
        {
            continue;
        }
        let thread = format!("{kind}:{id}");
        out.push(
            json!({"message_ref": c.shown(&thread), "thread_ref": c.shown(&thread),
                        "text": description, "reply_to": null, "reactions": []}),
        );
        let (notes, firsts) = {
            let st = c.gitlab.state();
            let notes = st.notes_of(id);
            let firsts: HashMap<String, u64> = st
                .discussions
                .iter()
                .filter(|d| d.item == id)
                .filter_map(|d| d.notes.first().map(|n| (d.id.clone(), n.id)))
                .collect();
            (notes, firsts)
        };
        for (discussion, note) in notes {
            let reference = format!("{thread}:note:{}:{discussion}", note.id);
            // A reply is a later note of a discussion; its first note is what it answers.
            let reply_to = match firsts.get(&discussion) {
                Some(first) if *first != note.id => {
                    json!(c.shown(&format!("{thread}:note:{first}:{discussion}")))
                }
                _ => Value::Null,
            };
            let reactions: Vec<Value> = note
                .awards
                .iter()
                .map(|a| json!([a.1, c.shown(&a.2.to_string())]))
                .collect();
            out.push(
                json!({"message_ref": c.shown(&reference), "thread_ref": c.shown(&thread),
                            "text": note.body, "reply_to": reply_to, "reactions": reactions}),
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
    let working: Vec<String> = c
        .gitlab
        .state()
        .tokens
        .iter()
        .filter(|(_, t)| t.active)
        .map(|(value, _)| value.clone())
        .collect();
    match c.connector.rotate_now(presence, expected).await {
        Ok(version) => answer(json!({"version": version})),
        Err(e) => {
            // The scenario forces a conflict with an old version number. A real one means a
            // person stored a token of their own, which keeps working: the stored token
            // stands in for it here.
            if expected.is_some() {
                let mut st = c.gitlab.state();
                for value in working {
                    if let Some(t) = st.tokens.get_mut(&value) {
                        t.active = true;
                    }
                }
            }
            refused(e)
        }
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
    refused(format!("the GitLab driver has no /fake/{path}"))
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
pub struct GitlabDriver {
    gitlab: Arc<FakeGitlab>,
    connector: Arc<GitlabConnector>,
    probe: CoreProbe,
    integration: Uuid,
}

impl GitlabDriver {
    /// For a test that starts its own harness around `connector`.
    pub fn new(
        gitlab: Arc<FakeGitlab>,
        connector: Arc<GitlabConnector>,
        probe: CoreProbe,
        integration: Uuid,
    ) -> Self {
        Self {
            gitlab,
            connector,
            probe,
            integration,
        }
    }
}

fn chat_only<T>() -> Result<T> {
    bail!("a chat platform's scenario: GitLab runs the open_spaces ones")
}

#[async_trait]
impl PlatformDriver for GitlabDriver {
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
        let id = if u.is_bot { AGENT } else { PERSON };
        self.probe.set_alias(&u.reference, &id.to_string());
        self.gitlab
            .add_user(id, &u.reference.to_ascii_lowercase(), u.is_bot);
        Ok(())
    }

    async fn add_space(&self, s: SpaceSpec) -> Result<()> {
        self.probe.set_alias(&s.reference, &PROJECT.to_string());
        self.gitlab.add_project(PROJECT, &s.label, "private");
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

/// The GitLab connector under a fresh fake core, with the control API's address in
/// [`Harness::control`]. The aliases of the users and the project are set as they are added.
pub async fn start() -> Result<Harness> {
    let core = FakeCore::start(TOKEN).await?;
    let gitlab = Arc::new(FakeGitlab::start().await);
    gitlab.state().today = Some(today());
    let connector = Arc::new(GitlabConnector::new(settings(&gitlab.uri())).managed());
    let integration = core.add_integration(crate::target::BOT_REF);
    core.remove_integration(integration);
    let integration = Uuid::now_v7();
    let probe = core.probe();
    let callbacks = serve(
        connector
            .router()
            .context("the GitLab connector has a doorbell")?,
    )
    .await?;
    let control = Control {
        gitlab: gitlab.clone(),
        connector: connector.clone(),
        probe: probe.clone(),
        integration,
        doorbell: format!("{callbacks}/gl/doorbell/{integration}"),
        names: Arc::default(),
        http: reqwest::Client::new(),
    };
    for (alias, real) in [("NM", AGENT), ("U1", PERSON), ("p1", PROJECT)] {
        control.alias(alias, &real.to_string());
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
    let driver = Arc::new(GitlabDriver {
        gitlab,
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
