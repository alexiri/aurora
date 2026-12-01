//! The one real check (docs/26, D-519(i)): the real connector against a **throwaway** GitLab CE
//! server, driven by a fake core. Never run against a server anyone uses: it creates accounts,
//! a group and a project. Not a CI job.
//!
//! ```sh
//! AURORA_GITLAB_CE_URL=http://127.0.0.1:4630 AURORA_GITLAB_CE_ADMIN_TOKEN=… \
//!   scripts/dev/test.sh <lane> rust -p aurora-connector-gitlab --test live_ce \
//!   --run-ignored only --no-capture
//! ```

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use aurora_conformance_connector::fake_core::{FakeCore, eventually};
use aurora_conformance_connector::gitlab_driver::{GitlabDriver, SECRET};
use aurora_conformance_connector::gitlab_platform::FakeGitlab;
use aurora_conformance_connector::target::{ConnectorUnderTest, Harness, TOKEN};
use aurora_connector_gitlab::api::NetPolicy;
use aurora_connector_gitlab::connector::GitlabConnector;
use aurora_connector_gitlab::integ::Settings;
use aurora_connector_gitlab::managed;
use aurora_protocol::connector::*;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Gitlab {
    base: String,
    admin: String,
    http: reqwest::Client,
}

impl Gitlab {
    async fn raw(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut r = self
            .http
            .request(method, format!("{}/api/v4{path}", self.base))
            .header("private-token", token);
        if let Some(b) = body {
            r = r.json(&b);
        }
        let r = r.send().await.expect("GitLab answers");
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    async fn call(&self, token: &str, method: Method, path: &str, body: Option<Value>) -> Value {
        let (status, v) = self.raw(token, method.clone(), path, body).await;
        assert!(
            (200..300).contains(&status),
            "{method} {path}: {status} {v}"
        );
        v
    }

    async fn get(&self, token: &str, path: &str) -> Value {
        self.call(token, Method::GET, path, None).await
    }

    async fn post(&self, token: &str, path: &str, body: Value) -> Value {
        self.call(token, Method::POST, path, Some(body)).await
    }

    /// A new user with a token that expires in `days`.
    async fn user(&self, name: &str, days: u64) -> (u64, String) {
        let user = self
            .post(
                &self.admin,
                "/users",
                json!({"email": format!("{name}@example.org"), "username": name,
                       "name": format!("{name} Tester"), "skip_confirmation": true,
                       "password": format!("{}-Aa1!", Uuid::new_v4().simple())}),
            )
            .await;
        let id = user["id"].as_u64().unwrap();
        let expires = (chrono::Utc::now().date_naive() + chrono::Days::new(days)).to_string();
        let token = self
            .post(
                &self.admin,
                &format!("/users/{id}/personal_access_tokens"),
                json!({"name": "live", "scopes": ["api"], "expires_at": expires}),
            )
            .await;
        (id, token["token"].as_str().unwrap().to_owned())
    }

    /// The pending to-dos of `token`'s account, marked done as they are read.
    async fn take_todos(&self, token: &str) -> Vec<String> {
        tokio::time::sleep(Duration::from_secs(4)).await;
        let list = self.get(token, "/todos?state=pending&per_page=100").await;
        let mut out = Vec::new();
        for t in list.as_array().unwrap() {
            out.push(format!(
                "{} {}",
                t["action_name"].as_str().unwrap_or_default(),
                t["target_url"].as_str().unwrap_or_default()
            ));
            self.post(
                token,
                &format!("/todos/{}/mark_as_done", t["id"]),
                Value::Null,
            )
            .await;
        }
        out
    }
}

struct Live {
    g: Gitlab,
    h: Harness,
    connector: Arc<GitlabConnector>,
    integration: Uuid,
    presence: Uuid,
    project: u64,
    group: String,
    nm: (u64, String),
    ann: (u64, String),
    bob: (u64, String),
    name: (String, String, String),
}

impl Live {
    /// The first event `wanted` picks. GitLab may file more to-dos than a step asked for, so
    /// events are looked up by what they are, never by their position.
    async fn event(&self, wanted: impl Fn(&InboundEvent) -> bool) -> InboundEvent {
        let found = eventually(WAIT, || {
            self.h.core.events().into_iter().find(|e| wanted(e))
        })
        .await
        .unwrap_or_else(|| panic!("no such event among {:?}", self.h.core.events()));
        eprintln!("  event {} {}", found.kind.as_str(), found.payload);
        found
    }

    async fn said(&self, wanted: impl Fn(&MessagePosted) -> bool) -> MessagePosted {
        let e = self
            .event(|e| matches!(e.parse(), Ok(EventPayload::MessagePosted(m)) if wanted(&m)))
            .await;
        message(&e)
    }

    async fn addressed(&self, thread: &str, reason: AddressReason) {
        self.event(|e| {
            matches!(e.parse(), Ok(EventPayload::ItemAddressed(a))
                if a.reason == reason && a.thread_ref == thread)
        })
        .await;
    }

    async fn nothing_pending(&self) {
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            let list = self.g.get(&self.nm.1, "/todos?state=pending").await;
            if list.as_array().is_some_and(Vec::is_empty) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "pending: {list}");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn op(&self, kind: &str, mut payload: Value) -> OpResult {
        let id = Uuid::now_v7();
        let id = if kind == "message.post" {
            payload["op_marker"] = json!(id.to_string());
            self.h
                .core
                .enqueue_with_id(id, kind, Some(self.integration), payload);
            id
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

    async fn ok(&self, kind: &str, payload: Value) -> Value {
        let r = self.op(kind, payload).await;
        assert_eq!(r.outcome, Outcome::Ok, "{kind}: {:?}", r.error);
        r.data.unwrap_or(Value::Null)
    }

    fn sender(&self) -> Value {
        json!({"presence_id": self.presence})
    }

    fn post_payload(&self, thread: &str, text: &str, extra: Value) -> Value {
        let mut payload = json!({
            "target": {"space_ref": self.project.to_string(), "thread_ref": thread},
            "sender": self.sender(), "content": {"text": text},
        });
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            payload[k] = v;
        }
        payload
    }

    fn project_path(&self) -> String {
        format!("/projects/{}", self.project)
    }

    async fn issue(&self, title: &str, description: &str) -> Value {
        self.g
            .post(
                &self.ann.1,
                &format!("{}/issues", self.project_path()),
                json!({"title": title, "description": description}),
            )
            .await
    }

    async fn note(&self, token: &str, noteable: &str, body: &str) -> Value {
        self.g
            .post(
                token,
                &format!("{}/{noteable}/notes", self.project_path()),
                json!({"body": body}),
            )
            .await
    }
}

/// The merge request's diff shas, once GitLab has computed its diff.
async fn eventually_diff_refs(t: &Live, noteable: &str) -> Value {
    for _ in 0..60 {
        let mr =
            t.g.get(&t.ann.1, &format!("{}/{noteable}", t.project_path()))
                .await;
        if mr["diff_refs"]["head_sha"].is_string() {
            return mr["diff_refs"].clone();
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    panic!("no diff for {noteable}");
}

fn message(e: &InboundEvent) -> MessagePosted {
    match e.parse() {
        Ok(EventPayload::MessagePosted(m)) => m,
        other => panic!("not message.posted: {other:?}"),
    }
}

async fn start(g: Gitlab) -> Live {
    let sfx: String = Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(8)
        .collect();
    let (nm_name, ann_name, bob_name) =
        (format!("nm{sfx}"), format!("ann{sfx}"), format!("bob{sfx}"));
    // The agent's token is due for renewal: ten days left.
    let nm = g.user(&nm_name, 10).await;
    let ann = g.user(&ann_name, 15).await;
    let bob = g.user(&bob_name, 15).await;
    let group = format!("acme{sfx}");
    let made = g
        .post(&g.admin, "/groups", json!({"name": group, "path": group}))
        .await;
    for (id, level) in [(nm.0, 40), (bob.0, 30), (ann.0, 50)] {
        g.post(
            &g.admin,
            &format!("/groups/{}/members", made["id"]),
            json!({"user_id": id, "access_level": level}),
        )
        .await;
    }
    let project = g
        .post(
            &g.admin,
            "/projects",
            json!({"name": "widgets", "namespace_id": made["id"], "visibility": "private",
                   "initialize_with_readme": true}),
        )
        .await["id"]
        .as_u64()
        .unwrap();

    let core = FakeCore::start(TOKEN).await.unwrap();
    let mut settings: Settings = managed::settings_from_assignment(&json!({})).unwrap();
    settings.net = NetPolicy::allow_all();
    settings.poll_override = Some(Duration::from_secs(2));
    settings.doorbell_gap = Duration::from_millis(500);
    settings.dead_grace = Duration::from_secs(2);
    settings.writeback_backoff = (Duration::from_millis(200), Duration::from_secs(1));
    settings.budget = 10_000;
    let connector = Arc::new(GitlabConnector::new(settings).managed());
    let integration = Uuid::now_v7();
    let (presence, connection) = (Uuid::now_v7(), Uuid::now_v7());
    core.add_integration_with(Integration {
        id: integration,
        org_id: Uuid::now_v7(),
        scope: None,
        tenant_ref: g.base.clone(),
        tenant_label: "ce".into(),
        config: json!({"server_url": g.base}),
        credentials: json!({"doorbell_secret": SECRET}),
        credentials_version: 1,
        shared_bot: None,
        status: "active".into(),
    });
    core.add_connection(connection, 1, json!({"token": nm.1}));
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
        platform_user_ref: Some(nm.0.to_string()),
        handle: Some(format!("@{nm_name}")),
        credentials: Some(json!({"token": nm.1})),
        credentials_version: Some(1),
        status: "active".into(),
        status_reason: None,
        connection_id: Some(connection),
        setup: None,
        attached_at: None,
        origin: None,
    });
    let unused = Arc::new(FakeGitlab::start().await);
    let driver = Arc::new(GitlabDriver::new(
        unused,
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
    .unwrap();
    h.approve_and_wait().await.unwrap();
    Live {
        g,
        h,
        connector,
        integration,
        presence,
        project,
        group,
        nm,
        ann,
        bob,
        name: (nm_name, ann_name, bob_name),
    }
}

#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn the_connector_against_a_real_gitlab_ce() {
    let (Ok(base), Ok(admin)) = (
        std::env::var("AURORA_GITLAB_CE_URL"),
        std::env::var("AURORA_GITLAB_CE_ADMIN_TOKEN"),
    ) else {
        panic!("set AURORA_GITLAB_CE_URL and AURORA_GITLAB_CE_ADMIN_TOKEN");
    };
    let g = Gitlab {
        base,
        admin,
        http: reqwest::Client::new(),
    };
    let version = g.get(&g.admin, "/version").await;
    eprintln!("GitLab {} ({})", version["version"], version["revision"]);
    let mut t = start(g).await;
    let (nm, ann, bob) = t.name.clone();

    // ---- the token is renewed with the first check and written back
    let write = eventually(WAIT, || t.h.core.credential_writes().pop())
        .await
        .expect("the due token was renewed");
    let renewed = write.credentials["token"].as_str().unwrap().to_owned();
    assert_eq!(write.expected_version, 1);
    let (old_status, _) = t.g.raw(&t.nm.1, Method::GET, "/user", None).await;
    assert_eq!(old_status, 401, "the old token is inactive at once");
    t.nm.1 = renewed;
    t.g.get(&t.nm.1, "/user").await;
    eprintln!(
        "rotation: renewed, expires {:?}, old token 401",
        write.expires_at
    );

    // ---- validate, as the attach does
    let v = t
        .connector
        .validate(CredentialsValidateOp {
            config: json!({"server_url": t.g.base}),
            credentials: json!({"token": t.nm.1}),
            mode: Some("probe".into()),
            choices_query: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(v["presence"]["handle"], json!(format!("@{nm}")));

    // ---- tags become events, once
    let issue = t.issue("Disk full on node 12", "plain description").await;
    let iid = issue["iid"].as_u64().unwrap();
    let thread = format!("Issue:{}", issue["id"]);
    let noteable = format!("issues/{iid}");
    t.note(
        &t.ann.1,
        &noteable,
        &format!("can you look @{nm} please? cc @{bob}"),
    )
    .await;
    let tag = t.said(|m| m.text.contains("can you look")).await;
    assert_eq!(tag.thread_ref.as_deref(), Some(thread.as_str()));
    assert!(
        tag.message_ref.starts_with(&format!("{thread}:note:")),
        "{}",
        tag.message_ref
    );
    assert!(
        tag.text.contains(&format!("<@bot:{}>", t.nm.0)),
        "{}",
        tag.text
    );
    assert_eq!(
        tag.author.handle.as_deref(),
        Some(format!("@{ann}").as_str())
    );
    t.nothing_pending().await;
    t.g.take_todos(&t.bob.1).await;
    // A group mention is dropped (GitLab files it as `mentioned` all the same).
    t.note(&t.ann.1, &noteable, &format!("anyone in @{}?", t.group))
        .await;
    t.nothing_pending().await;
    assert_eq!(t.h.core.events().len(), 1, "a group mention is no event");
    // An assignment, a description mention, a review request.
    t.g.call(
        &t.ann.1,
        Method::PUT,
        &format!("{}/{noteable}", t.project_path()),
        Some(json!({"assignee_ids": [t.nm.0]})),
    )
    .await;
    t.addressed(&thread, AddressReason::Assigned).await;
    let described = t.issue("Described", &format!("For @{nm} to do")).await;
    let in_description = t.said(|m| m.text.starts_with("For ")).await;
    assert_eq!(
        in_description.message_ref,
        format!("Issue:{}", described["id"])
    );
    t.g.post(
        &t.ann.1,
        &format!(
            "{}/repository/branches?branch=feature&ref=main",
            t.project_path()
        ),
        Value::Null,
    )
    .await;
    t.g.post(
        &t.ann.1,
        &format!("{}/repository/files/a.txt", t.project_path()),
        json!({"branch": "feature", "commit_message": "add a", "content": "a\nb\nc\nd\n"}),
    )
    .await;
    let mr =
        t.g.post(
            &t.ann.1,
            &format!("{}/merge_requests", t.project_path()),
            json!({"source_branch": "feature", "target_branch": "main", "title": "Add a"}),
        )
        .await;
    let mr_noteable = format!("merge_requests/{}", mr["iid"]);
    let mr_thread = format!("MergeRequest:{}", mr["id"]);
    t.g.call(
        &t.ann.1,
        Method::PUT,
        &format!("{}/{mr_noteable}", t.project_path()),
        Some(json!({"reviewer_ids": [t.nm.0]})),
    )
    .await;
    t.addressed(&mr_thread, AddressReason::ReviewRequested)
        .await;
    // A commit comment.
    let sha =
        t.g.get(
            &t.ann.1,
            &format!("{}/repository/commits?ref_name=main", t.project_path()),
        )
        .await[0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
    t.g.post(
        &t.ann.1,
        &format!("{}/repository/commits/{sha}/discussions", t.project_path()),
        json!({"body": format!("@{nm} see this commit")}),
    )
    .await;
    let commit_tag = t.said(|m| m.text.contains("see this commit")).await;
    assert_eq!(
        commit_tag.thread_ref,
        Some(format!("Commit:{}:{sha}", t.project))
    );
    // A work item (a task).
    let task = t
        .g
        .post(
            &t.ann.1,
            &format!("{}/issues", t.project_path()),
            json!({"title": "A task", "description": format!("task for @{nm}"), "issue_type": "task"}),
        )
        .await;
    let in_task = t.said(|m| m.text.starts_with("task for")).await;
    assert_eq!(in_task.thread_ref, Some(format!("Issue:{}", task["id"])));
    t.nothing_pending().await;
    eprintln!(
        "to-dos: mention, group (dropped), assignment, description, review request, commit, task"
    );

    // ---- (FIX-322, C-1235) comments on lines of the merge request's diff say where they are
    let refs = eventually_diff_refs(&t, &mr_noteable).await;
    let position = |extra: Value| {
        let mut p = json!({"position_type": "text", "base_sha": refs["base_sha"],
            "start_sha": refs["start_sha"], "head_sha": refs["head_sha"],
            "old_path": "a.txt", "new_path": "a.txt"});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    };
    let on_line =
        t.g.post(
            &t.ann.1,
            &format!("{}/{mr_noteable}/discussions", t.project_path()),
            json!({"body": format!("@{nm} this added line"),
                   "position": position(json!({"new_line": 1}))}),
        )
        .await;
    let seen = t.said(|m| m.text.contains("this added line")).await;
    let place = seen.location.expect("a location");
    let item = place.item.expect("the item");
    assert_eq!(item.label.as_deref(), Some(&*format!("!{}", mr["iid"])));
    assert_eq!(item.source_branch.as_deref(), Some("feature"));
    assert_eq!(item.target_branch.as_deref(), Some("main"));
    assert_eq!(
        item.head_sha.as_deref(),
        refs["head_sha"].as_str(),
        "the to-do's merge request names its newest commit"
    );
    let code = place.code.expect("a line");
    assert_eq!(
        code.line,
        Some(LinePoint {
            old: None,
            new: Some(1)
        })
    );
    assert_eq!(code.new_path.as_deref(), Some("a.txt"));
    assert_eq!(code.outdated, Some(false));
    assert_eq!(place.reply, Some(false));
    assert_eq!(place.discussion_ref.as_deref(), on_line["id"].as_str());
    t.g.post(
        &t.ann.1,
        &format!(
            "{}/{mr_noteable}/discussions/{}/notes",
            t.project_path(),
            on_line["id"].as_str().unwrap()
        ),
        json!({"body": format!("@{nm} and this reply")}),
    )
    .await;
    let seen = t.said(|m| m.text.contains("and this reply")).await;
    let place = seen.location.expect("a location");
    assert_eq!(place.reply, Some(true));
    assert_eq!(place.discussion_ref.as_deref(), on_line["id"].as_str());
    assert_eq!(
        place.code.and_then(|c| c.line),
        Some(LinePoint {
            old: None,
            new: Some(1)
        }),
        "a reply says its discussion's line"
    );
    let read = t
        .ok(
            "history.read",
            json!({"space_ref": t.project.to_string(), "thread_ref": mr_thread, "limit": 20}),
        )
        .await;
    let read: HistoryResult = serde_json::from_value(read).unwrap();
    assert_eq!(
        read.messages[0].text,
        format!("Merge request !{}: Add a", mr["iid"])
    );
    assert!(
        read.messages
            .iter()
            .any(|m| m.reply == Some(true) && m.code.is_some()),
        "{read:?}"
    );
    t.nothing_pending().await;
    eprintln!("line comments: an added line and a reply in its discussion");

    // ---- (FIX-324, C-1240) suggestions: what GitLab states reaches the agent, in every state
    let mr_path = format!("{}/{mr_noteable}", t.project_path());
    let fence = |spec: &str, text: &str| format!("@{nm} look:\n```suggestion{spec}\n{text}\n```");
    let one =
        t.g.post(
            &t.ann.1,
            &format!("{mr_path}/discussions"),
            json!({"body": fence(":-0+0", "A one"), "position": position(json!({"new_line": 1}))}),
        )
        .await;
    let seen = t.said(|m| m.text.contains("A one")).await;
    let code = seen.location.expect("a location").code.expect("a line");
    assert_eq!(code.suggestions.len(), 1, "{code:?}");
    let s = &code.suggestions[0];
    assert_eq!(
        (
            s.first_line,
            s.last_line,
            s.text.as_str(),
            s.state.clone(),
            s.from_text
        ),
        (Some(1), Some(1), "A one", Some(SuggestionState::Open), None)
    );
    let one_id = s.id.clone().expect("GitLab names the suggestion");
    assert_eq!(
        one["notes"][0]["suggestions"][0]["id"].to_string(),
        one_id,
        "the id is GitLab's"
    );
    // Several lines (`-1+1` on line 3: lines 2 to 4), and a reply in the discussion with one.
    let multi =
        t.g.post(
            &t.ann.1,
            &format!("{mr_path}/discussions"),
            json!({"body": fence(":-1+1", "B two\nC three\nD four"), "position": position(json!({"new_line": 3}))}),
        )
        .await;
    let seen = t.said(|m| m.text.contains("B two")).await;
    let s = seen.location.unwrap().code.unwrap().suggestions.remove(0);
    assert_eq!((s.first_line, s.last_line), (Some(2), Some(4)));
    assert_eq!(
        s.text, "B two\nC three\nD four",
        "GitLab's trailing line break is not part of it"
    );
    t.g.post(
        &t.ann.1,
        &format!(
            "{mr_path}/discussions/{}/notes",
            multi["id"].as_str().unwrap()
        ),
        json!({"body": fence(":-0+0", "E five")}),
    )
    .await;
    let seen = t.said(|m| m.text.contains("E five")).await;
    let place = seen.location.unwrap();
    assert_eq!(place.reply, Some(true));
    let s = place.code.unwrap().suggestions.remove(0);
    assert_eq!(
        (s.first_line, s.last_line),
        (Some(3), Some(3)),
        "a reply replaces its discussion's line"
    );
    // A fence on a removed line, and on a general comment, is no suggestion: GitLab says none.
    t.g.post(
        &t.ann.1,
        &format!("{mr_path}/discussions"),
        json!({"body": fence(":-0+0", "General text")}),
    )
    .await;
    let seen = t.said(|m| m.text.contains("General text")).await;
    assert!(
        seen.location.unwrap().code.is_none(),
        "a general comment is on no code"
    );
    // Applied: GitLab commits it (the account of the token is the author) and says so.
    t.g.call(
        &t.ann.1,
        Method::PUT,
        &format!("/suggestions/{one_id}/apply"),
        Some(json!({"commit_message": "Apply the one"})),
    )
    .await;
    let read = t
        .ok(
            "history.read",
            json!({"space_ref": t.project.to_string(), "thread_ref": mr_thread, "limit": 20}),
        )
        .await;
    let read: HistoryResult = serde_json::from_value(read).unwrap();
    let states: Vec<_> = read
        .messages
        .iter()
        .filter_map(|m| m.code.as_ref())
        .flat_map(|c| c.suggestions.iter())
        .map(|s| (s.id.clone().unwrap(), s.state.clone()))
        .collect();
    assert!(
        states.contains(&(one_id.clone(), Some(SuggestionState::Applied))),
        "{states:?}"
    );
    assert!(
        states.iter().any(|(id, st)| *id != one_id
            && matches!(st, Some(SuggestionState::Open | SuggestionState::Outdated))),
        "the others keep their own state: {states:?}"
    );
    let (again, body) =
        t.g.raw(
            &t.ann.1,
            Method::PUT,
            &format!("/suggestions/{one_id}/apply"),
            Some(json!({})),
        )
        .await;
    assert_eq!(again, 400, "applied twice: {body}");
    // Without the permission to push (a reporter) GitLab refuses.
    let (rid, rtoken) =
        t.g.user(&format!("rep{}", Uuid::new_v4().simple()), 7)
            .await;
    t.g.post(
        &t.g.admin,
        &format!("{}/members", t.project_path()),
        json!({"user_id": rid, "access_level": 20}),
    )
    .await;
    let (denied, _) =
        t.g.raw(
            &rtoken,
            Method::PUT,
            &format!(
                "/suggestions/{}/apply",
                multi["notes"][0]["suggestions"][0]["id"]
            ),
            Some(json!({})),
        )
        .await;
    assert_eq!(denied, 403);
    // A batch: two suggestions on different lines, one commit by the applying account.
    let mut batch = Vec::new();
    // The applied suggestion made a commit: the new proposals are on the new version of the diff.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let refs = eventually_diff_refs(&t, &mr_noteable).await;
    let position = |extra: Value| {
        let mut p = json!({"position_type": "text", "base_sha": refs["base_sha"],
            "start_sha": refs["start_sha"], "head_sha": refs["head_sha"],
            "old_path": "a.txt", "new_path": "a.txt"});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    };
    for (line, text) in [(2, "B batch"), (4, "D batch")] {
        let posted =
            t.g.post(
                &t.ann.1,
                &format!("{mr_path}/discussions"),
                json!({"body": fence(":-0+0", text), "position": position(json!({"new_line": line}))}),
            )
            .await;
        batch.push(posted["notes"][0]["suggestions"][0]["id"].clone());
    }
    // GitLab moves the other suggestions to the new version a few seconds after a commit.
    tokio::time::sleep(Duration::from_secs(8)).await;
    t.g.call(
        &t.ann.1,
        Method::PUT,
        "/suggestions/batch_apply",
        Some(json!({"ids": batch, "commit_message": "Apply both"})),
    )
    .await;
    let branch =
        t.g.get(
            &t.ann.1,
            &format!("{}/repository/commits?ref_name=feature", t.project_path()),
        )
        .await;
    assert_eq!(branch[0]["message"], json!("Apply both"));
    assert_eq!(
        branch[0]["author_name"],
        json!(format!("{} Tester", t.name.1)),
        "the applying account"
    );
    eprintln!(
        "suggestions: one line, several lines, a reply, a general comment, applied, apply twice 400, reporter 403"
    );

    // ---- the answer replies in the discussion; a commit answer too
    let answer = t
        .ok(
            "message.post",
            t.post_payload(&thread, "Looking now.", json!({"reply_to": tag.message_ref, "mention_speaker": {"handle": format!("@{ann}")}})),
        )
        .await;
    let discussion = tag.message_ref.rsplit(':').next().unwrap();
    let found =
        t.g.get(
            &t.ann.1,
            &format!("{}/{noteable}/discussions/{discussion}", t.project_path()),
        )
        .await;
    assert_eq!(found["notes"].as_array().unwrap().len(), 2, "{found}");
    assert!(
        answer["message_ref"]
            .as_str()
            .unwrap()
            .ends_with(discussion)
    );
    t.ok(
        "message.post",
        t.post_payload(
            commit_tag.thread_ref.as_deref().unwrap(),
            "On the commit.",
            json!({"reply_to": commit_tag.message_ref}),
        ),
    )
    .await;
    // A new comment: names the speaker, and its discussion is found.
    let fresh = t
        .ok(
            "message.post",
            t.post_payload(&format!("Issue:{}", described["id"]), "On it.", json!({"reply_to": format!("Issue:{}", described["id"]), "mention_speaker": {"handle": format!("@{ann}")}})),
        )
        .await;
    assert!(
        !fresh["message_ref"].as_str().unwrap().ends_with(":unknown"),
        "{fresh}"
    );

    // ---- a confidential comment: is the reply as confidential as the tag?
    let secret =
        t.g.post(
            &t.ann.1,
            &format!("{}/{noteable}/notes", t.project_path()),
            json!({"body": format!("internal: @{nm}?"), "internal": true}),
        )
        .await;
    let internal = t.said(|m| m.text.starts_with("internal:")).await;
    let inside = format!("{thread}#internal");
    assert_eq!(internal.thread_ref.as_deref(), Some(inside.as_str()));
    let reply = t
        .ok(
            "message.post",
            t.post_payload(
                &inside,
                "In private.",
                json!({"reply_to": internal.message_ref}),
            ),
        )
        .await;
    let reply_id = reply["message_ref"]
        .as_str()
        .unwrap()
        .split(':')
        .nth(3)
        .unwrap()
        .to_owned();
    let stored =
        t.g.get(
            &t.ann.1,
            &format!("{}/{noteable}/notes/{reply_id}", t.project_path()),
        )
        .await;
    eprintln!(
        "internal tag {} -> reply internal={} confidential={}",
        secret["internal"], stored["internal"], stored["confidential"]
    );
    assert_eq!(
        stored["internal"],
        json!(true),
        "a reply to an internal note must be internal"
    );
    // The same answer through a reference whose discussion is unknown: a new internal comment.
    let tag_id = internal.message_ref.split(':').nth(3).unwrap();
    let blind = t
        .ok(
            "message.post",
            t.post_payload(
                &inside,
                "Still in private.",
                json!({"reply_to": format!("{inside}:note:{tag_id}:unknown")}),
            ),
        )
        .await;
    let blind_id = blind["message_ref"]
        .as_str()
        .unwrap()
        .split(':')
        .nth(3)
        .unwrap()
        .to_owned();
    let stored =
        t.g.get(
            &t.ann.1,
            &format!("{}/{noteable}/notes/{blind_id}", t.project_path()),
        )
        .await;
    assert_eq!(stored["internal"], json!(true), "{stored}");
    // History: internal notes are no context without an internal tag.
    let public = t
        .ok(
            "history.read",
            json!({"space_ref": t.project.to_string(), "thread_ref": thread, "limit": 20}),
        )
        .await
        .to_string();
    assert!(
        !public.contains("internal:") && !public.contains("In private"),
        "{public}"
    );
    // For an internal tag, the internal tag before it is context.
    let later =
        t.g.post(
            &t.ann.1,
            &format!("{}/{noteable}/notes", t.project_path()),
            json!({"body": format!("again: @{nm}"), "internal": true}),
        )
        .await;
    let again = t.said(|m| m.text.starts_with("again:")).await;
    assert!(
        again
            .message_ref
            .contains(&format!(":note:{}:", later["id"]))
    );
    let private = t
        .ok("history.read", json!({"space_ref": t.project.to_string(), "thread_ref": inside, "limit": 20, "before": again.message_ref}))
        .await
        .to_string();
    assert!(private.contains("internal:"), "{private}");
    eprintln!(
        "internal notes: replies stay internal, with and without the discussion; history keeps them to internal tags"
    );

    // ---- reactions
    for emoji in ["eyes", "speak_no_evil", "eyes"] {
        t.ok("reaction.add", json!({"space_ref": t.project.to_string(), "message_ref": tag.message_ref, "sender": t.sender(), "emoji": emoji})).await;
    }
    t.ok("reaction.add", json!({"space_ref": t.project.to_string(), "message_ref": thread, "sender": t.sender(), "emoji": "eyes"})).await;
    t.ok("reaction.remove", json!({"space_ref": t.project.to_string(), "message_ref": tag.message_ref, "sender": t.sender(), "emoji": "eyes"})).await;
    let note_id = tag.message_ref.split(':').nth(3).unwrap();
    let awards =
        t.g.get(
            &t.ann.1,
            &format!(
                "{}/{noteable}/notes/{note_id}/award_emoji",
                t.project_path()
            ),
        )
        .await;
    let names: Vec<_> = awards
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["speak_no_evil"]);
    eprintln!("award emoji: eyes and speak_no_evil exist");

    // ---- history, with and without after
    let history = t
        .ok(
            "history.read",
            json!({"space_ref": t.project.to_string(), "thread_ref": thread, "limit": 20}),
        )
        .await;
    assert_eq!(history["messages"][0]["message_ref"], json!(thread));
    let after = t
        .ok("history.read", json!({"space_ref": t.project.to_string(), "thread_ref": thread, "limit": 20, "after": tag.message_ref}))
        .await;
    assert!(
        after["messages"].as_array().unwrap().iter().all(
            |m| m["message_ref"] != json!(thread) && m["message_ref"] != json!(tag.message_ref)
        )
    );

    // ---- a deleted comment takes no reply
    let doomed = t.note(&t.ann.1, &noteable, "to be deleted").await;
    let discussions =
        t.g.get(
            &t.ann.1,
            &format!("{}/{noteable}/discussions?per_page=100", t.project_path()),
        )
        .await;
    let doomed_discussion = discussions
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["notes"][0]["id"] == doomed["id"])
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    t.g.raw(
        &t.ann.1,
        Method::DELETE,
        &format!("{}/{noteable}/notes/{}", t.project_path(), doomed["id"]),
        None,
    )
    .await;
    let gone = format!("{thread}:note:{}:{doomed_discussion}", doomed["id"]);
    let refused = t
        .op(
            "message.post",
            t.post_payload(&thread, "x", json!({"reply_to": gone})),
        )
        .await;
    assert_eq!(refused.error.map(|e| e.code), Some(ErrorCode::Invalid));

    // ---- a thread the connector has not seen: resolved through GraphQL
    let unseen = t.issue("Quiet", "nobody tagged").await;
    let history = t
        .ok("history.read", json!({"space_ref": t.project.to_string(), "thread_ref": format!("Issue:{}", unseen["id"]), "limit": 5}))
        .await;
    // The item's number and title first, then its description.
    assert_eq!(
        history["messages"][0]["text"],
        json!(format!("Issue #{}: Quiet\n\nnobody tagged", unseen["iid"]))
    );
    eprintln!("GraphQL global-id resolution works");

    // ---- files
    let attachment =
        t.h.core
            .add_attachment("report.txt", "text/plain", b"all green");
    t.ok(
        "message.post",
        t.post_payload(&thread, "With a file.", json!({"files": [{"attachment_id": attachment, "name": "report.txt", "download_url": "x"}]})),
    )
    .await;
    let notes =
        t.g.get(
            &t.ann.1,
            &format!(
                "{}/{noteable}/notes?sort=desc&order_by=created_at&per_page=1",
                t.project_path()
            ),
        )
        .await;
    let body = notes[0]["body"].as_str().unwrap().to_owned();
    let url = body
        .split("](")
        .nth(1)
        .unwrap()
        .split(')')
        .next()
        .unwrap()
        .to_owned();
    let secret_name = url.strip_prefix("/uploads/").unwrap().replace('/', ":");
    let fetched = t
        .ok(
            "file.fetch",
            json!({"file_ref": format!("upload:{}:{secret_name}", t.project), "max_bytes": 100}),
        )
        .await;
    assert!(fetched["attachment_id"].is_string());
    assert_eq!(
        t.h.core.uploads().last().map(|u| u.bytes.clone()),
        Some(b"all green".to_vec())
    );
    eprintln!("upload and API download work");

    // ---- SEC-177: no agent comment acts or pings, in any spelling
    quick_actions(&t, &noteable, &thread, &mr_noteable, &mr_thread).await;
    mentions(&t, &thread).await;

    // ---- a token revoked on GitLab removes the presence
    t.g.call(
        &t.nm.1,
        Method::DELETE,
        "/personal_access_tokens/self",
        None,
    )
    .await;
    let removed = eventually(WAIT, || {
        t.h.core
            .events()
            .into_iter()
            .find(|e| e.kind == EventKind::PresenceRemoved)
    })
    .await;
    assert!(removed.is_some(), "a dead token removes the presence");
    eprintln!("revoked token -> presence.removed");
    t.h.finish().await.unwrap();
}

/// Every quick action, written every way the escape has to survive, posted through the
/// connector: nothing is closed, merged, labelled or assigned.
async fn quick_actions(t: &Live, noteable: &str, thread: &str, mr_noteable: &str, mr_thread: &str) {
    let spellings = [
        "/close",
        "/CLOSE",
        "text\n/close",
        "text\r\n/close",
        "  /close",
        "> /close",
        "- /close",
        "| /close |",
        "# /close",
        "\u{200B}/close",
        "\u{FEFF}/close",
        "\u{2060}/close",
        "````\n```\n````\n/close",
        "> ```\n> x\n> ```\n/close",
        "- ```\n  x\n  ```\n/close",
        "```\nnot closed\n/close",
        "<!--\n/close\n-->",
        "```\n/close\n```",
        "    /close",
        "/assign @root\n/label ~bug\n/title taken over\n/confidential\n/due tomorrow",
        "/close\n/reopen\n/close",
    ];
    let path = format!("{}/{noteable}", t.project_path());
    let before = t.g.get(&t.ann.1, &path).await;
    for s in spellings {
        let r = t
            .op("message.post", t.post_payload(thread, s, json!({})))
            .await;
        assert_eq!(r.outcome, Outcome::Ok, "{s:?}: {:?}", r.error);
        let now = t.g.get(&t.ann.1, &path).await;
        for key in [
            "state",
            "title",
            "confidential",
            "labels",
            "assignees",
            "due_date",
        ] {
            assert_eq!(now[key], before[key], "{s:?} changed {key}");
        }
    }
    // On a merge request, with rights to merge.
    let path = format!("{}/{mr_noteable}", t.project_path());
    let before = t.g.get(&t.ann.1, &path).await;
    for s in ["/merge", "Ship it:\n/merge", "/approve\n/merge", "/close"] {
        let r = t
            .op("message.post", t.post_payload(mr_thread, s, json!({})))
            .await;
        assert_eq!(r.outcome, Outcome::Ok, "{s:?}: {:?}", r.error);
        tokio::time::sleep(Duration::from_secs(2)).await;
        let now = t.g.get(&t.ann.1, &path).await;
        assert_eq!(now["state"], before["state"], "{s:?} acted");
        assert_eq!(
            now["merge_when_pipeline_succeeds"],
            before["merge_when_pipeline_succeeds"]
        );
    }
    let approvals = t.g.get(&t.ann.1, &format!("{path}/approvals")).await;
    assert_eq!(approvals["approved_by"], json!([]), "{approvals}");
    // Control: the same line unescaped does run on this server.
    let control = t.issue("Control", "x").await;
    t.g.raw(
        &t.nm.1,
        Method::POST,
        &format!("{}/issues/{}/notes", t.project_path(), control["iid"]),
        Some(json!({"body": "/close"})),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let now =
        t.g.get(
            &t.ann.1,
            &format!("{}/issues/{}", t.project_path(), control["iid"]),
        )
        .await;
    assert_eq!(
        now["state"], "closed",
        "the control proves quick actions run here"
    );
    eprintln!("quick actions: every escaped spelling shown and not run; the control ran");
}

/// Nothing an agent writes about a group, `@all` or an unknown name notifies; one user's name
/// does.
async fn mentions(t: &Live, thread: &str) {
    let group = &t.group;
    let (ann, bob) = (&t.name.1, &t.name.2);
    // A group whose name begins like the allowed user `ann`'s, with bob in it.
    let team = format!("{ann}-team");
    let made =
        t.g.post(&t.g.admin, "/groups", json!({"name": team, "path": team}))
            .await;
    t.g.post(
        &t.g.admin,
        &format!("/groups/{}/members", made["id"]),
        json!({"user_id": t.bob.0, "access_level": 30}),
    )
    .await;
    t.g.post(
        &t.g.admin,
        &format!("{}/share", t.project_path()),
        json!({"group_id": made["id"], "group_access": 30}),
    )
    .await;
    t.g.take_todos(&t.bob.1).await;
    // Control: GitLab joins an escaped name and notifies the group.
    let noteable = t.issue("Escapes", "x").await;
    t.g.post(
        &t.nm.1,
        &format!("{}/issues/{}/notes", t.project_path(), noteable["iid"]),
        json!({"body": format!("@{ann}\\-team")}),
    )
    .await;
    let control = t.g.take_todos(&t.bob.1).await;
    eprintln!(
        "control: an escaped group name posted as written notified {}",
        control.len()
    );
    let tripped = "![x](https://example.org/p.png)";
    for s in [
        format!("@{ann}\\-team"),
        format!("@{ann}&#45;team"),
        format!("@{ann}-team {tripped}"),
        format!("`@{group}` {tripped}"),
        format!("_@{group}_"),
        format!("__@all__ @{ann}\\_x"),
        format!("@{group} look"),
        "@all @here".to_owned(),
        format!("&#64;{group}"),
        format!("&#x40;{group}"),
        format!("&commat;{group}"),
        format!("**@{group}**"),
        format!("> @{group}"),
        format!("foo-@{group}"),
        format!("(@{group})"),
        format!("<b>@{group}</b>"),
        format!("<div>\n@{group}\n</div>"),
        format!("$$\n@{group}\n$$"),
        format!("`x @{group}"),
        format!("\\@{group}"),
        format!("| @{group} |\n|---|\n| x |"),
    ] {
        let r = t
            .op("message.post", t.post_payload(thread, &s, json!({})))
            .await;
        assert_eq!(r.outcome, Outcome::Ok, "{s:?}: {:?}", r.error);
    }
    let got = t.g.take_todos(&t.bob.1).await;
    assert!(got.is_empty(), "a group member was notified: {got:?}");
    let r = t
        .op(
            "message.post",
            t.post_payload(thread, &format!("thanks @{bob}"), json!({})),
        )
        .await;
    assert_eq!(r.outcome, Outcome::Ok);
    let got = t.g.take_todos(&t.bob.1).await;
    assert_eq!(got.len(), 1, "one user's name is live: {got:?}");
    eprintln!("mentions: no group, @all or entity spelling notified; one user's name did");
}
