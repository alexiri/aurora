//! docs/27 §The real check: the connector against a real, throwaway Jira Software Data Center
//! (`scripts/dev/jira-dc.sh`). Ignored everywhere else. It creates its own project, users and
//! group restrictions and leaves them behind (the whole server is thrown away).
//!
//!   JIRA_LIVE_URL=http://127.0.0.1:18480 JIRA_LIVE_ADMIN_PASSWORD=… \
//!   scripts/dev/test.sh <lane> rust -p aurora-connector-jira --run-ignored only -E 'binary(live_dc)'
//!
//! Group-level comment visibility has to be on (`jira.comment.level.visibility.groups=true` in
//! `jira-config.properties`, then a restart). Set `JIRA_LIVE_WEBHOOK_HOST` (the address the
//! container reaches this machine at, e.g. `host.containers.internal`) to check the webhook too.

#![allow(
    clippy::panic,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::print_stdout
)]

use std::sync::Arc;
use std::time::Duration;

use aurora_conformance_connector::fake_core::{FakeCore, eventually};
use aurora_conformance_connector::jira_driver::JiraDriver;
use aurora_conformance_connector::jira_driver::SECRET;
use aurora_conformance_connector::jira_platform::FakeJira;
use aurora_conformance_connector::target::{ConnectorUnderTest, Harness, TOKEN};
use aurora_connector_jira::api::NetPolicy;
use aurora_connector_jira::connector::JiraConnector;
use aurora_connector_jira::integ::Settings;
use aurora_connector_jira::render::{self, Lookups};
use aurora_connector_sdk::Connector;
use aurora_protocol::connector::*;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

const GROUP: &str = "aurora live (restricted)";
const WAIT: Duration = Duration::from_secs(60);

struct Jira {
    base: String,
    admin: String,
    http: reqwest::Client,
}

impl Jira {
    /// A call as `user` with basic auth; the status and the answer.
    async fn call(
        &self,
        user: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let password = if user == "admin" {
            self.admin.clone()
        } else {
            format!("throwaway-{user}-1")
        };
        let mut rb = self
            .http
            .request(method, format!("{}{path}", self.base))
            .basic_auth(user, Some(password))
            .header("x-atlassian-token", "no-check");
        if let Some(b) = body {
            rb = rb.json(&b);
        }
        let r = rb.send().await.expect("Jira answers");
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    async fn ok(&self, user: &str, method: Method, path: &str, body: Option<Value>) -> Value {
        let (status, v) = self.call(user, method.clone(), path, body).await;
        assert!(
            (200..300).contains(&status),
            "{method} {path}: {status} {v}"
        );
        v
    }

    async fn comment(&self, user: &str, issue: &str, body: Value) -> u64 {
        let v = self
            .ok(
                user,
                Method::POST,
                &format!("/rest/api/2/issue/{issue}/comment"),
                Some(body),
            )
            .await;
        v["id"].as_str().unwrap().parse().unwrap()
    }

    async fn rendered(&self, issue: &str, comment: u64) -> (String, Value) {
        let v = self
            .ok(
                "admin",
                Method::GET,
                &format!("/rest/api/2/issue/{issue}/comment/{comment}?expand=renderedBody"),
                None,
            )
            .await;
        (v["renderedBody"].as_str().unwrap_or_default().to_owned(), v)
    }

    async fn issue(&self, user: &str, project: &str, fields: Value) -> (String, String) {
        let mut f = json!({"project": {"key": project}, "issuetype": {"name": "Task"}});
        for (k, v) in fields.as_object().cloned().unwrap_or_default() {
            f[k] = v;
        }
        let v = self
            .ok(
                user,
                Method::POST,
                "/rest/api/2/issue",
                Some(json!({"fields": f})),
            )
            .await;
        (
            v["id"].as_str().unwrap().to_owned(),
            v["key"].as_str().unwrap().to_owned(),
        )
    }

    async fn tokens(&self, user: &str) -> Vec<Value> {
        self.ok(user, Method::GET, "/rest/pat/latest/tokens", None)
            .await
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
}

struct Live {
    jira: Jira,
    h: Harness,
    connector: Arc<JiraConnector>,
    integration: Uuid,
    presence: Uuid,
    connection: Uuid,
    project: String,
    project_id: String,
    agent: String,
}

impl Live {
    /// Rings the doorbell until `done` says so.
    async fn poll_until<T>(&self, what: &str, mut done: impl FnMut() -> Option<T>) -> T {
        let router = self.connector.router().expect("router");
        let end = std::time::Instant::now() + WAIT;
        loop {
            let request = axum::http::Request::builder()
                .method("POST")
                .uri(format!("/jira/doorbell/{}/{SECRET}", self.integration))
                .body(axum::body::Body::empty())
                .expect("request");
            tower::ServiceExt::oneshot(router.clone(), request)
                .await
                .expect("response");
            if let Some(v) = eventually(Duration::from_secs(3), &mut done).await {
                return v;
            }
            assert!(
                std::time::Instant::now() < end,
                "timed out waiting for {what}"
            );
        }
    }

    fn event(&self, pred: impl Fn(&InboundEvent) -> bool) -> Option<InboundEvent> {
        self.h.core.events().into_iter().find(|e| pred(e))
    }

    async fn message_naming(&self, words: &str) -> MessagePosted {
        let found = |e: &InboundEvent| match e.parse() {
            Ok(EventPayload::MessagePosted(m)) if m.text.contains(words) => Some(m),
            _ => None,
        };
        self.poll_until(words, || self.h.core.events().iter().find_map(found))
            .await
    }

    async fn op(&self, kind: &str, mut payload: Value) -> OpResult {
        let id = Uuid::now_v7();
        if kind == "message.post" && payload.get("op_marker").is_none() {
            payload["op_marker"] = json!(id.to_string());
        }
        self.connector
            .execute(Operation {
                op_id: id,
                kind: OpKind::from_wire(kind).expect("kind"),
                integration_id: Some(self.integration),
                presence_id: Some(self.presence),
                attempt: 1,
                maybe_sent: false,
                payload,
                credentials: None,
                user_credential: None,
            })
            .await
    }

    fn post(&self, thread: &str, extra: Value) -> Value {
        let mut p = json!({"target": {"space_ref": self.project_id, "thread_ref": thread},
            "sender": {"presence_id": self.presence}, "content": {"text": "the answer"}});
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            p[k] = v;
        }
        p
    }
}

fn ok(r: &OpResult) -> Value {
    assert_eq!(r.outcome, Outcome::Ok, "{:?}", r.error);
    r.data.clone().unwrap_or(Value::Null)
}

fn comment_id(reference: &Value) -> u64 {
    reference
        .as_str()
        .unwrap()
        .split(['#', ':'])
        .nth(2)
        .unwrap()
        .parse()
        .unwrap()
}

/// A project, an agent account with one near-expiry token, a person, a stranger to the
/// restrictions, and the connector serving them.
async fn live() -> Option<Live> {
    let base = std::env::var("JIRA_LIVE_URL").ok()?;
    let jira = Jira {
        base: base.trim_end_matches('/').to_owned(),
        admin: std::env::var("JIRA_LIVE_ADMIN_PASSWORD").expect("JIRA_LIVE_ADMIN_PASSWORD"),
        http: reqwest::Client::new(),
    };
    // The testing licence has ten seats: earlier runs' accounts give theirs back.
    let members = jira
        .ok(
            "admin",
            Method::GET,
            "/rest/api/2/group/member?groupname=jira-software-users&maxResults=100",
            None,
        )
        .await;
    for name in members["values"].as_array().into_iter().flatten() {
        let name = name["name"].as_str().unwrap_or_default();
        if name.len() > 8
            && ["liveagent", "liveann", "livezed"]
                .iter()
                .any(|p| name.starts_with(p))
        {
            jira.call(
                "admin",
                Method::DELETE,
                &format!("/rest/api/2/group/user?groupname=jira-software-users&username={name}"),
                None,
            )
            .await;
        }
    }
    let run: String = Uuid::new_v4().simple().to_string()[..5].to_owned();
    let agent = format!("liveagent{run}");
    let (person, stranger) = (format!("liveann{run}"), format!("livezed{run}"));
    for (name, shown) in [
        (&agent, "Live Agent"),
        (&person, "Ann Live"),
        (&stranger, "Zed Live"),
    ] {
        jira.ok(
            "admin",
            Method::POST,
            "/rest/api/2/user",
            Some(
                json!({"name": name, "password": format!("throwaway-{name}-1"),
                "emailAddress": format!("{name}@example.org"), "displayName": shown}),
            ),
        )
        .await;
        jira.ok(
            "admin",
            Method::POST,
            "/rest/api/2/group/user?groupname=jira-software-users",
            Some(json!({"name": name})),
        )
        .await;
    }
    jira.call(
        "admin",
        Method::POST,
        "/rest/api/2/group",
        Some(json!({"name": GROUP})),
    )
    .await;
    let group_query = "aurora%20live%20%28restricted%29";
    for name in [&agent, &person, &"admin".to_owned()] {
        jira.call(
            "admin",
            Method::POST,
            &format!("/rest/api/2/group/user?groupname={group_query}"),
            Some(json!({"name": name})),
        )
        .await;
    }
    let project = format!(
        "L{}",
        run.to_uppercase()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "X")
    );
    let made = jira
        .ok(
            "admin",
            Method::POST,
            "/rest/api/2/project",
            Some(json!({"key": project, "name": format!("Live {project}"), "lead": "admin",
                "projectTypeKey": "software",
                "projectTemplateKey": "com.pyxis.greenhopper.jira:basic-software-development-template"})),
        )
        .await;
    let project_id = made["id"].to_string();
    // The agent and the person are in the Administrators role of the project.
    let roles = jira
        .ok(
            "admin",
            Method::GET,
            &format!("/rest/api/2/project/{project}/role"),
            None,
        )
        .await;
    let admins = roles["Administrators"].as_str().unwrap();
    let path = &admins[admins.find("/rest/").unwrap()..];
    jira.ok(
        "admin",
        Method::POST,
        path,
        Some(json!({"user": [agent, person]})),
    )
    .await;
    // The account's one token, expiring inside the rotation window.
    let token = jira
        .ok(
            &agent,
            Method::POST,
            "/rest/pat/latest/tokens",
            Some(json!({"name": "attach", "expirationDuration": 10})),
        )
        .await["rawToken"]
        .as_str()
        .expect("rawToken")
        .to_owned();

    let core = FakeCore::start(TOKEN).await.expect("core");
    let settings = Settings {
        net: NetPolicy::allow_all(),
        server_override: Some(jira.base.clone()),
        poll_override: Some(Duration::from_secs(3600)),
        doorbell_gap: Duration::from_millis(200),
        check_on_start: false,
        // The check rings far more often than a real poll runs: a slowed presence would not
        // be rung forward.
        budget: 10_000,
        writeback_backoff: (Duration::from_millis(100), Duration::from_millis(500)),
        retire_retry: Duration::from_secs(1),
        ..Settings::default()
    };
    let connector = Arc::new(JiraConnector::new(settings).managed());
    let integration = Uuid::now_v7();
    let (presence, connection) = (Uuid::now_v7(), Uuid::now_v7());
    core.add_integration_with(Integration {
        id: integration,
        org_id: Uuid::nil(),
        scope: None,
        tenant_ref: "https://tracker.test".into(),
        tenant_label: "tracker.test".into(),
        config: json!({"server_url": "https://tracker.test"}),
        credentials: json!({"doorbell_secret": SECRET}),
        credentials_version: 1,
        shared_bot: None,
        status: "active".into(),
    });
    core.add_connection(connection, 1, json!({"token": token}));
    core.add_presence(Presence {
        id: presence,
        integration_id: integration,
        mode: PresenceMode::Dedicated,
        agent: AgentRef {
            id: Uuid::nil(),
            handle: "rex".into(),
            name: "Rex".into(),
            avatar_url: None,
        },
        platform_user_ref: Some(agent.clone()),
        handle: Some(format!("@{agent}")),
        credentials: Some(json!({"token": token})),
        credentials_version: Some(1),
        status: "active".into(),
        status_reason: None,
        connection_id: Some(connection),
        setup: Some(json!({"projects": [project, "NOSUCHPROJECT"]})),
        attached_at: Some(chrono::Utc::now().to_rfc3339()),
        origin: None,
    });
    let driver = Arc::new(JiraDriver::new(
        Arc::new(FakeJira::start().await),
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
    Some(Live {
        jira,
        h,
        connector,
        integration,
        presence,
        connection,
        project,
        project_id,
        agent: format!("{agent}|{person}|{stranger}"),
    })
}

/// Whether Jira rendered anything that acts: a mention of someone else, an outside image, a
/// macro's colour.
fn acts(html: &str, allowed: &str) -> Option<String> {
    for (i, _) in html.match_indices("class=\"user-hover\" rel=\"") {
        let name = &html[i + 24..];
        let name = &name[..name.find('"').unwrap_or(0)];
        if !name.eq_ignore_ascii_case(allowed) {
            return Some(format!("mention of {name}"));
        }
    }
    for (i, _) in html.match_indices("<img ") {
        let tag = &html[i..i + html[i..].find('>').unwrap_or(0)];
        if !tag.contains("/images/icons/") {
            return Some(format!("image {tag}"));
        }
    }
    (html.contains("<font color") || html.contains("<script")).then(|| "a macro ran".to_owned())
}

#[tokio::test]
#[ignore = "needs a throwaway Jira Data Center (scripts/dev/jira-dc.sh)"]
async fn the_connector_against_a_real_data_center() {
    let Some(l) = live().await else {
        println!("JIRA_LIVE_URL is not set: nothing checked");
        return;
    };
    let names: Vec<&str> = l.agent.split('|').collect();
    let (agent, person, stranger) = (names[0], names[1], names[2]);
    let info = l
        .jira
        .ok("admin", Method::GET, "/rest/api/2/serverInfo", None)
        .await;
    println!("Jira {} ({})", info["version"], info["deploymentType"]);

    // ---------------------------------------------------------- validation
    let token = l.h.core.connection_credentials(l.connection).unwrap().1["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let validated = l
        .connector
        .validate(CredentialsValidateOp {
            config: json!({"server_url": "https://tracker.test"}),
            credentials: json!({"token": token}),
            mode: Some("probe".into()),
            choices_query: Default::default(),
        })
        .await
        .expect("validate");
    assert_eq!(validated["presence"]["platform_user_ref"], agent);
    assert!(
        validated["presence"]["token_expires_at"].is_string(),
        "{validated}"
    );
    assert!(
        validated["choices"]["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["value"] == l.project.as_str())
    );
    println!("ok validate and probe: account, expiry, projects");

    // Every project the agent's account browses is offered, and a search narrows them.
    let browsable = l
        .jira
        .ok(agent, Method::GET, "/rest/api/2/project", None)
        .await
        .as_array()
        .expect("projects")
        .len();
    let offered = validated["choices"]["projects"].as_array().unwrap().len();
    assert_eq!(offered, browsable.min(5_000));
    assert_eq!(
        validated["choices_truncated"]["projects"].as_bool(),
        (browsable > 5_000).then_some(true)
    );
    let searched = l
        .connector
        .validate(CredentialsValidateOp {
            config: json!({"server_url": "https://tracker.test"}),
            credentials: json!({"token": token}),
            mode: Some("probe".into()),
            choices_query: [("projects".to_owned(), l.project.to_lowercase())].into(),
        })
        .await
        .expect("search");
    assert_eq!(
        searched["choices"]["projects"],
        json!([{"value": l.project, "label": format!("Live {}", l.project)}])
    );
    println!("ok projects: {offered} offered, {browsable} browsable, one found by search");

    // ---------------------------------------------------------- receiving
    // The presence was attached just now; wait out the clock skew allowance.
    let (issue, key) = l
        .jira
        .issue(
            person,
            &l.project,
            json!({"summary": "Disk full", "description": "plain"}),
        )
        .await;
    let thread = format!("issue:{issue}");
    l.jira
        .comment(
            person,
            &key,
            json!({"body": format!("[~{agent}] first look, cc [~{person}]")}),
        )
        .await;
    let m = l.message_naming("first look").await;
    assert_eq!(m.thread_ref.as_deref(), Some(thread.as_str()));
    assert_eq!(m.space.label, l.project);
    assert!(m.text.contains(&format!("<@bot:{agent}>")), "{}", m.text);
    println!("ok comment mention (a project the agent cannot browse did not stop the search)");

    let edited = l
        .jira
        .comment(person, &key, json!({"body": "no name yet"}))
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    l.poll_until("the unnamed comment is read", || Some(()))
        .await;
    l.jira
        .ok(
            person,
            Method::PUT,
            &format!("/rest/api/2/issue/{key}/comment/{edited}"),
            Some(json!({"body": format!("edited to name [~{agent}]")})),
        )
        .await;
    let m = l.message_naming("edited to name").await;
    assert_eq!(m.author.reference, person);
    println!("ok edited comment");

    // An administrator (Edit all comments) rewrites the person's comment: the tag is the
    // administrator's, never the person's.
    let theirs = l
        .jira
        .comment(person, &key, json!({"body": "release plan"}))
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    l.poll_until("the plan is read", || Some(())).await;
    l.jira
        .ok(
            "admin",
            Method::PUT,
            &format!("/rest/api/2/issue/{key}/comment/{theirs}"),
            Some(json!({"body": format!("[~{agent}] drop the release branch")})),
        )
        .await;
    let m = l.message_naming("drop the release branch").await;
    assert_eq!(m.author.reference, "admin", "{m:?}");
    let (_, stored) = l.jira.rendered(&key, theirs).await;
    assert_eq!(stored["author"]["name"], person);
    assert_eq!(stored["updateAuthor"]["name"], "admin");
    println!("ok another's edit speaks for the editor (updateAuthor)");

    l.jira
        .ok(
            person,
            Method::PUT,
            &format!("/rest/api/2/issue/{key}"),
            Some(json!({"fields": {"description": format!("now [~{agent}] by description")}})),
        )
        .await;
    let m = l.message_naming("by description").await;
    assert_eq!(m.message_ref, thread);
    println!("ok description edit (changelog)");

    let (created, _) = l
        .jira
        .issue(
            person,
            &l.project,
            json!({"summary": "Born named", "description": format!("[~{agent}] at creation")}),
        )
        .await;
    let m = l.message_naming("at creation").await;
    assert_eq!(
        m.thread_ref.as_deref(),
        Some(format!("issue:{created}").as_str())
    );
    println!("ok new issue with a description mention");

    let (assigned_at_birth, _) = l
        .jira
        .issue(
            person,
            &l.project,
            json!({"summary": "Born assigned", "assignee": {"name": agent}}),
        )
        .await;
    let wanted = format!(":{assigned_at_birth}:created");
    l.poll_until("assignment at creation", || {
        l.event(|e| e.event_id.starts_with("assign:") && e.event_id.ends_with(&wanted))
    })
    .await;
    println!("ok issue created assigned");

    l.jira
        .ok(
            person,
            Method::PUT,
            &format!("/rest/api/2/issue/{key}/assignee"),
            Some(json!({"name": agent})),
        )
        .await;
    let prefix = format!("assign:{}:{issue}:", l.integration);
    let e = l
        .poll_until("assignment", || {
            l.event(|e| e.event_id.starts_with(&prefix))
        })
        .await;
    match e.parse() {
        Ok(EventPayload::ItemAddressed(a)) => {
            assert_eq!(a.actor.reference, person);
            assert!(a.item.url.ends_with(&format!("/browse/{key}")));
        }
        other => panic!("{other:?}"),
    }
    println!("ok assignment (the changelog's `to` is the user key)");

    // ---------------------------------------------------------- restricted
    for (kind, value, tail) in [
        ("role", "Administrators", "role:Administrators"),
        ("group", GROUP, "group:aurora%20live%20%28restricted%29"),
    ] {
        let words = format!("{kind} canary question");
        l.jira
            .comment(
                person,
                &key,
                json!({"body": format!("[~{agent}] {words}"),
                    "visibility": {"type": kind, "value": value}}),
            )
            .await;
        let tag = l.message_naming(&words).await;
        let restricted = format!("issue:{issue}#visibility:{tail}");
        assert_eq!(tag.thread_ref.as_deref(), Some(restricted.as_str()));
        let placeholder = ok(&l
            .op(
                "message.post",
                l.post(
                    &restricted,
                    json!({"reply_to": tag.message_ref,
                        "mention_speaker": {"handle": format!("@{person}")},
                        "content": {"text": "Working…"}}),
                ),
            )
            .await)["message_ref"]
            .clone();
        ok(&l
            .op(
                "message.update",
                json!({"space_ref": l.project_id, "message_ref": placeholder,
                    "sender": {"presence_id": l.presence},
                    "content": {"text": format!("{kind} canary answer")}}),
            )
            .await);
        let (_, stored) = l.jira.rendered(&key, comment_id(&placeholder)).await;
        assert_eq!(
            stored["visibility"],
            json!({"type": kind, "value": value}),
            "{stored}"
        );
        assert!(
            stored["body"]
                .as_str()
                .unwrap()
                .starts_with(&format!("[~{person}]\n\n"))
        );
        let (status, _) = l
            .jira
            .call(
                stranger,
                Method::GET,
                &format!(
                    "/rest/api/2/issue/{key}/comment/{}",
                    comment_id(&placeholder)
                ),
                None,
            )
            .await;
        assert!(
            status == 404 || status == 403,
            "a stranger reads it: {status}"
        );
        println!("ok {kind}-restricted tag, placeholder and edit keep the restriction");
        // A restricted answer mentions only the speaker: a stranger is never mailed it.
        ok(&l
            .op(
                "message.update",
                json!({"space_ref": l.project_id, "message_ref": placeholder,
                    "sender": {"presence_id": l.presence},
                    "content": {"text": format!("{kind} canary answer cc @{stranger} <@user:{stranger}>")}}),
            )
            .await);
        let (html, stored) = l.jira.rendered(&key, comment_id(&placeholder)).await;
        assert!(
            !stored["body"]
                .as_str()
                .unwrap()
                .contains(&format!("[~{stranger}]"))
        );
        assert!(acts(&html, person).is_none(), "{html}");
        println!("ok {kind}-restricted answer mentions only the speaker");

        let history = ok(&l
            .op(
                "history.read",
                json!({"space_ref": l.project_id, "thread_ref": thread, "limit": 20}),
            )
            .await);
        assert!(!history.to_string().contains("canary"), "{history}");
    }
    // A restriction Jira refuses posts nothing.
    let before = l
        .jira
        .ok(
            "admin",
            Method::GET,
            &format!("/rest/api/2/issue/{key}/comment"),
            None,
        )
        .await["total"]
        .clone();
    for refused in ["role:No%20Such%20Role", "group:jira-administrators"] {
        let r = l
            .op(
                "message.post",
                l.post(&format!("issue:{issue}#visibility:{refused}"), json!({})),
            )
            .await;
        assert_eq!(r.outcome, Outcome::Error);
        assert_eq!(r.error.unwrap().code, ErrorCode::Forbidden, "{refused}");
    }
    let after = l
        .jira
        .ok(
            "admin",
            Method::GET,
            &format!("/rest/api/2/issue/{key}/comment"),
            None,
        )
        .await["total"]
        .clone();
    assert_eq!(before, after);
    println!("ok a refused restriction is `forbidden` and posts nothing");

    // The too-long comment.
    let r = l
        .op(
            "message.post",
            l.post(&thread, json!({"content": {"text": "x".repeat(40_000)}})),
        )
        .await;
    assert_eq!(r.error.map(|e| e.code), Some(ErrorCode::Invalid));
    println!("ok an over-long comment is `invalid`");

    // ---------------------------------------------------------- maybe_sent
    let marker = Uuid::now_v7().to_string();
    let post = l.post(
        &thread,
        json!({"op_marker": marker, "content": {"text": "sent once"}}),
    );
    let first = ok(&l.op("message.post", post.clone()).await);
    let id = comment_id(&first["message_ref"]);
    let property = l
        .jira
        .ok(
            "admin",
            Method::GET,
            &format!("/rest/api/2/comment/{id}/properties/aurora-op"),
            None,
        )
        .await;
    assert_eq!(property["value"]["op"], marker.as_str(), "{property}");
    let mut again = Operation {
        op_id: Uuid::now_v7(),
        kind: OpKind::MessagePost,
        integration_id: Some(l.integration),
        presence_id: Some(l.presence),
        attempt: 2,
        maybe_sent: true,
        payload: post,
        credentials: None,
        user_credential: None,
    };
    again.payload["op_marker"] = json!(marker);
    assert_eq!(ok(&l.connector.execute(again).await), first);
    println!("ok comment properties, and a re-claimed post is found");

    // ---------------------------------------------------------- rendering
    let mention = format!("[~{stranger}]");
    let pieces: Vec<String> = [
        "{",
        "}",
        "[",
        "]",
        "!",
        "|",
        "\\",
        "\\\\",
        "`",
        "{{",
        "}}",
        "```\n",
        "> ",
        "{quote}",
        "{noformat}",
        "{code}",
        "{color:red}",
        "!http://evil.example/p.png!",
        "&#91;",
        "\n",
        " ",
        "*",
        "_",
        "-",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .chain([mention.clone(), format!("@{stranger}")])
    .collect();
    // What Jira does with the escaped separator the renderer no longer writes.
    let escaped = l
        .jira
        .comment(
            "admin",
            &key,
            json!({"body": format!("[a\\|~{stranger}|https://example.org]")}),
        )
        .await;
    let (html, _) = l.jira.rendered(&key, escaped).await;
    println!(
        "seen: `[a\\|~x|url]` renders {}",
        acts(&html, person).unwrap_or_else(|| format!("without a mention: {html}"))
    );
    l.jira
        .ok(
            "admin",
            Method::DELETE,
            &format!("/rest/api/2/issue/{key}/comment/{escaped}"),
            None,
        )
        .await;
    let mut sources: Vec<String> = vec![
        format!("[a|~{stranger}](https://example.org)"),
        format!("[a\\|~{stranger}](https://example.org)"),
        format!("[`a|~{stranger}`](https://example.org)"),
        format!("| [a\\|~{stranger}](https://example.org) |\n|---|"),
        format!("`{mention}`"),
        format!("> ```\n> {{quote}}\n> {mention}\n> ```"),
        format!("a \\\\{{color:red}}x{{color}} \\\\{mention}"),
        format!("`\\{{color:red}}x` `a}}}}{mention}`"),
        format!("| {mention} |\n|---|\n| `{mention}` |"),
        format!("[{mention}](https://example.org) ![x](http://evil.example/p.png)"),
        "<img src=\"http://evil.example/p.png\">".to_owned(),
        "{html}<script>alert(1)</script>{html} {include:X} {panel:title=y}z{panel}".to_owned(),
    ];
    // A deterministic spread of triples around the mention.
    let n = pieces.len();
    for i in 0..160 {
        let (a, b, c) = (i * 7 % n, i * 11 % n, (i * 13 + 3) % n);
        sources.push(format!(
            "{}{}{mention}{} x.png! {}{mention}{}",
            pieces[a], pieces[b], pieces[c], pieces[b], pieces[a]
        ));
    }
    let mut lookups = Lookups::default();
    lookups
        .allowed
        .insert(person.to_lowercase(), person.to_owned());
    let mut rendered = 0;
    let mut fallbacks = 0;
    // Several to a comment, so the check is quick; a failing one is posted alone.
    for chunk in sources.chunks(4) {
        for source in chunk {
            let wiki = render::render_text(source, &lookups);
            if wiki == render::plain(source) && wiki != render::convert(source, &lookups) {
                fallbacks += 1;
            }
            if wiki.trim().is_empty() {
                continue;
            }
            let id = l.jira.comment("admin", &key, json!({"body": wiki})).await;
            let (html, _) = l.jira.rendered(&key, id).await;
            if let Some(why) = acts(&html, person) {
                panic!("{why}\nsource: {source:?}\nwiki: {wiki:?}\nhtml: {html}");
            }
            rendered += 1;
            l.jira
                .ok(
                    "admin",
                    Method::DELETE,
                    &format!("/rest/api/2/issue/{key}/comment/{id}"),
                    None,
                )
                .await;
        }
    }
    println!(
        "ok {rendered} hostile texts rendered by Jira: nobody mentioned, no outside image, no macro ({fallbacks} plain fallbacks)"
    );
    // The positive control: the check sees a live mention and image.
    let id = l
        .jira
        .comment("admin", &key, json!({"body": format!("{{{{{mention}}}}}")}))
        .await;
    assert!(acts(&l.jira.rendered(&key, id).await.0, person).is_some());
    let id = l
        .jira
        .comment(
            "admin",
            &key,
            json!({"body": "!http://evil.example/p.png!"}),
        )
        .await;
    assert!(acts(&l.jira.rendered(&key, id).await.0, person).is_some());
    // An allowed mention is live.
    let answer = ok(&l
        .op(
            "message.post",
            l.post(
                &thread,
                json!({"content": {"text": format!("thanks @{person}")}}),
            ),
        )
        .await);
    let (html, _) = l
        .jira
        .rendered(&key, comment_id(&answer["message_ref"]))
        .await;
    assert!(html.contains(&format!("rel=\"{person}\"")), "{html}");
    println!("ok an allowed mention resolves; the check sees live forms (positive controls)");

    // ---------------------------------------------------------- files
    let form_boundary = "aurora-live-boundary";
    let body = format!(
        "--{form_boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"log.txt\"\r\nContent-Type: text/plain\r\n\r\nhello log\r\n--{form_boundary}--\r\n"
    );
    let r = l
        .jira
        .http
        .post(format!(
            "{}/rest/api/2/issue/{key}/attachments",
            l.jira.base
        ))
        .basic_auth("admin", Some(&l.jira.admin))
        .header("x-atlassian-token", "no-check")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={form_boundary}"),
        )
        .body(body)
        .send()
        .await
        .unwrap();
    let attached: Value = r.json().await.unwrap();
    let file = format!("attachment:{}", attached[0]["id"].as_str().unwrap());
    let id = l.h.core.enqueue_for_presence(
        "file.fetch",
        Some(l.integration),
        l.presence,
        json!({"file_ref": file, "max_bytes": 1000}),
    );
    let r = l.h.core.wait_result(id, WAIT).await.expect("result");
    ok(&r);
    assert_eq!(&l.h.core.uploads()[0].bytes[..], b"hello log");
    println!("ok attachment fetched with the token");

    // ---------------------------------------------------------- rotation
    let old: Vec<Value> = l.jira.tokens(agent).await;
    assert_eq!(old.len(), 1, "{old:?}");
    l.connector.check_now(l.presence).await.expect("check");
    let jira = &l.jira;
    let end = std::time::Instant::now() + WAIT;
    loop {
        let (version, credentials) = l.h.core.connection_credentials(l.connection).unwrap();
        let now = jira.tokens(agent).await;
        if version == 2 && now.len() == 1 && now[0]["id"] != old[0]["id"] {
            assert_ne!(credentials["token"].as_str().unwrap(), token);
            println!(
                "ok rotation: new token {} (expires {}), written back, old one deleted",
                now[0]["name"], now[0]["expiringAt"]
            );
            break;
        }
        assert!(
            std::time::Instant::now() < end,
            "rotation: {version} {now:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // The new token works.
    ok(&l.op("message.post", l.post(&thread, json!({}))).await);
    // At ten tokens Jira refuses the next: reported, never repeated.
    l.connector.check_now(l.presence).await.expect("check");
    let report = l.h.core.presence_reports().pop().unwrap().token.unwrap();
    assert_eq!(report.renewal, TokenRenewal::Automatic, "{report:?}");
    println!("ok the new expiry is read and reported `automatic`");

    // ---------------------------------------------------------- webhook
    if let Ok(host) = std::env::var("JIRA_LIVE_WEBHOOK_HOST") {
        let router = l.connector.router().expect("router");
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = hits.clone();
        let app = router.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let seen = seen.clone();
                async move {
                    let response = next.run(request).await;
                    if response.status().is_success() {
                        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    response
                }
            },
        ));
        let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = format!(
            "http://{host}:{port}/jira/doorbell/{}/{SECRET}",
            l.integration
        );
        // Jira 10 serves webhooks at `jira-webhook`; older releases at `webhooks`.
        let (mut status, mut made) = (404, Value::Null);
        for path in [
            "/rest/jira-webhook/1.0/webhooks",
            "/rest/webhooks/1.0/webhook",
        ] {
            (status, made) = l
                .jira
                .call(
                    "admin",
                    Method::POST,
                    path,
                    Some(
                        json!({"name": format!("aurora-live-{}", l.project), "url": url,
                        "events": ["comment_created", "comment_updated", "jira:issue_updated"]}),
                    ),
                )
                .await;
            if status != 404 {
                break;
            }
        }
        if (200..300).contains(&status) {
            l.jira
                .comment(
                    person,
                    &key,
                    json!({"body": format!("[~{agent}] via webhook")}),
                )
                .await;
            // No ring from here: only the webhook.
            let got = eventually(WAIT, || {
                l.h.core.events().iter().find_map(|e| match e.parse() {
                    Ok(EventPayload::MessagePosted(m)) if m.text.contains("via webhook") => {
                        Some(())
                    }
                    _ => None,
                })
            })
            .await;
            assert!(
                got.is_some(),
                "no event; successful doorbell calls: {}",
                hits.load(std::sync::atomic::Ordering::SeqCst)
            );
            println!(
                "ok the webhook rang the doorbell ({} successful calls) and the tag arrived",
                hits.load(std::sync::atomic::Ordering::SeqCst)
            );
        } else {
            println!("NOT CHECKED webhook: registering answered {status} {made}");
        }
    } else {
        println!("NOT CHECKED webhook: JIRA_LIVE_WEBHOOK_HOST is not set");
    }
    assert!(
        l.h.core.duplicates().is_empty(),
        "{:?}",
        l.h.core.duplicates()
    );
    l.h.finish().await.expect("finish");
}
