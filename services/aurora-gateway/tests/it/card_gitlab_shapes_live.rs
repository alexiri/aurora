#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The request shapes the GitLab package relies on, against a **throwaway** GitLab CE server:
//! the real gateway, the shipped GitLab package, a real account. Each check records what GitLab
//! answered and did. Never run against a server anyone uses: it creates accounts, groups and
//! projects. Not a CI job.
//!
//! ```sh
//! AURORA_GITLAB_CE_URL=http://127.0.0.1:4635 AURORA_GITLAB_CE_ADMIN_TOKEN=… \
//!   scripts/dev/test.sh <lane> rust -p aurora-gateway gitlab_shape --run-ignored only --no-capture
//! ```

use crate::card_gitlab_live::{Gitlab, Gw, gateway_with};
use crate::card_lookups::{TOKEN, approve, card, derived, get, pending};
use aurora_db::repo::gateway::PolicyRuleRow;
use aurora_testkit::TestDb;
use base64::Engine;
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

/// A group with one private project, a person (`ann`, owner) and the agent's account (`nm`,
/// maintainer).
pub(crate) struct Shop {
    pub(crate) g: Gitlab,
    pub(crate) project: u64,
    pub(crate) ann: String,
    pub(crate) ann_name: String,
    pub(crate) nm: String,
    pub(crate) nm_name: String,
    pub(crate) db: TestDb,
}

pub(crate) async fn shop() -> Shop {
    let (Ok(base), Ok(admin)) = (
        std::env::var("AURORA_GITLAB_CE_URL"),
        std::env::var("AURORA_GITLAB_CE_ADMIN_TOKEN"),
    ) else {
        panic!("AURORA_GITLAB_CE_URL and AURORA_GITLAB_CE_ADMIN_TOKEN are needed");
    };
    let g = Gitlab {
        base,
        admin,
        http: reqwest::Client::new(),
    };
    let version = g.get(&g.admin, "/version").await;
    eprintln!("GitLab {} ({})", version["version"], version["revision"]);
    let sfx = Uuid::now_v7().simple().to_string();
    let sfx = sfx[sfx.len() - 8..].to_owned();
    let (nm_name, ann_name) = (format!("nm{sfx}"), format!("ann{sfx}"));
    let (nm_id, nm) = g.user(&nm_name).await;
    let (ann_id, ann) = g.user(&ann_name).await;
    let group = format!("shape{sfx}");
    let made = g
        .post(&g.admin, "/groups", json!({"name": group, "path": group}))
        .await;
    for (id, level) in [(nm_id, 40), (ann_id, 50)] {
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
    Shop {
        g,
        project,
        ann,
        ann_name,
        nm,
        nm_name,
        db: TestDb::new().await,
    }
}

impl Shop {
    pub(crate) fn p(&self, rest: &str) -> String {
        format!("/projects/{}{rest}", self.project)
    }

    /// The same path as the agent sends it through the gateway.
    pub(crate) fn api(&self, rest: &str) -> String {
        format!("/api/v4{}", self.p(rest))
    }

    /// GitLab's own answer to a request, without the gateway.
    pub(crate) async fn direct(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (u16, String) {
        let mut r = self
            .g
            .http
            .request(method, format!("{}/api/v4{path}", self.g.base))
            .header("private-token", token);
        if let Some(b) = body {
            r = r.json(&b);
        }
        let r = r.send().await.expect("GitLab answers");
        (r.status().as_u16(), r.text().await.unwrap_or_default())
    }

    async fn read(&self, rest: &str) -> Value {
        self.g.get(&self.ann, &self.p(rest)).await
    }

    async fn exists(&self, rest: &str) -> bool {
        let (status, body) = self
            .direct(&self.ann, Method::GET, &self.p(rest), None)
            .await;
        assert!(status == 200 || status == 404, "{rest}: {status} {body}");
        status == 200
    }

    /// A file's content on `branch`; `None` when there is no such file.
    async fn content(&self, file: &str, branch: &str) -> Option<String> {
        let path = self.p(&format!("/repository/files/{file}/raw?ref={branch}"));
        let (status, body) = self.direct(&self.ann, Method::GET, &path, None).await;
        assert!(status == 200 || status == 404, "{file}: {status} {body}");
        (status == 200).then_some(body)
    }

    async fn head(&self, branch: &str) -> Value {
        self.read(&format!("/repository/commits/{branch}")).await
    }

    async fn branch(&self, name: &str, from: &str) {
        self.g
            .post(
                &self.ann,
                &self.p("/repository/branches"),
                json!({"branch": name, "ref": from}),
            )
            .await;
    }

    async fn file(&self, branch: &str, file: &str, content: &str) {
        self.g
            .post(
                &self.ann,
                &self.p(&format!("/repository/files/{file}")),
                json!({"branch": branch, "commit_message": format!("add {file}"), "content": content}),
            )
            .await;
    }

    async fn issue(&self, title: &str) -> u64 {
        self.g
            .post(&self.ann, &self.p("/issues"), json!({"title": title}))
            .await["iid"]
            .as_u64()
            .unwrap()
    }

    /// A merge request by `ann` from a new branch with one new file into `main`, ready to be
    /// merged.
    async fn merge_request(&self, branch: &str) -> u64 {
        self.branch(branch, "main").await;
        self.file(branch, &format!("{branch}.txt"), "x\n").await;
        let iid = self
            .g
            .post(
                &self.ann,
                &self.p("/merge_requests"),
                json!({"source_branch": branch, "target_branch": "main", "title": branch}),
            )
            .await["iid"]
            .as_u64()
            .unwrap();
        self.until(&format!("/merge_requests/{iid}"), |m| {
            m["detailed_merge_status"] == json!("mergeable")
        })
        .await
        .unwrap_or_else(|m| panic!("not mergeable: {m}"));
        iid
    }

    /// Reads until `wanted` is true (20 s); the last answer otherwise.
    async fn until(&self, rest: &str, wanted: impl Fn(&Value) -> bool) -> Result<Value, Value> {
        let mut last = Value::Null;
        for _ in 0..40 {
            last = self.read(rest).await;
            if wanted(&last) {
                return Ok(last);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(last)
    }

    /// A gateway under a grant of the whole GitLab connection (the Act level).
    pub(crate) async fn full(&self) -> Arc<Gw> {
        Arc::new(
            gateway_with(
                self.db.pool().clone(),
                &self.g.base,
                &self.nm,
                |conn, ws| {
                    ws.rules.push(PolicyRuleRow {
                        logical_id: Uuid::now_v7(),
                        name: "grant".into(),
                        enabled: true,
                        identities: json!([]),
                        targets: json!([{"type": "connection", "id": conn, "tools": null}]),
                        action: "allow".into(),
                        require_approval: false,
                        approval_timeout_secs: None,
                        rate_limit: None,
                        conditions: json!([]),
                    });
                },
            )
            .await,
        )
    }

    /// A gateway under which every one of `tools` asks a person.
    pub(crate) async fn asking(&self, tools: &[&str]) -> Arc<Gw> {
        Arc::new(
            gateway_with(
                self.db.pool().clone(),
                &self.g.base,
                &self.nm,
                |conn, ws| {
                    for (i, tool) in tools.iter().enumerate() {
                        ws.derived.push(derived(&format!("a{i}"), conn, tool, true));
                    }
                },
            )
            .await,
        )
    }
}

/// The agent's request through the gateway; a body is sent as JSON.
pub(crate) async fn send(gw: &Gw, method: &str, path: &str, body: Option<Value>) -> (u16, String) {
    let mut s = crate::common::connect(gw.proxy).await;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("agent:{TOKEN}"));
    let (kind, body) = match body {
        Some(b) => ("Content-Type: application/json\r\n", b.to_string()),
        None => ("", String::new()),
    };
    let req = format!(
        "{method} http://{up}{path} HTTP/1.1\r\nHost: {up}\r\nProxy-Authorization: Basic {auth}\r\n{kind}Content-Length: {len}\r\nConnection: close\r\n\r\n{body}",
        up = gw.up,
        len = body.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(60), s.read_to_end(&mut out)).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    eprintln!(
        "---- through the gateway: {method} {path} -> {status} {}",
        short(body)
    );
    (status, body.to_owned())
}

fn short(s: &str) -> String {
    s.chars().take(300).collect()
}

/// Sends a request that asks a person, shows its card, approves it and returns the card with
/// GitLab's answer. `seen` collects the approvals already decided.
pub(crate) async fn approved(
    gw: &Arc<Gw>,
    method: &'static str,
    path: String,
    body: Value,
    seen: &mut Vec<Uuid>,
) -> (Vec<(String, String)>, (u16, String)) {
    let g = gw.clone();
    let t = tokio::spawn(async move { send(&g, method, &path, Some(body)).await });
    let mut waited = 0;
    loop {
        let waiting: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM approvals WHERE workspace_id=$1 AND status='pending'",
        )
        .bind(gw.w.ws)
        .fetch_all(&gw.pool)
        .await
        .unwrap();
        if waiting.iter().any(|id| !seen.contains(id)) {
            break;
        }
        assert!(!t.is_finished(), "answered without asking");
        waited += 1;
        assert!(waited < 200, "no approval");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let id = pending(&gw.pool, gw.w.ws, seen).await;
    seen.push(id);
    let c = card(&gw.pool, id).await;
    eprintln!("---- card");
    for (l, v) in &c {
        eprintln!("{l}: {v}");
    }
    approve(&gw.pool, id, gw.w.ws).await;
    (c, t.await.unwrap())
}

// ---- 1. deleting a file with a JSON body

#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab_shape_1_a_json_body_deletes_a_file_as_its_card_says() {
    let s = shop().await;
    s.file("main", "gone.txt", "soon\n").await;
    s.file("main", "stays.txt", "here\n").await;
    let gw = s.asking(&["write_repository_file"]).await;
    let (card, r) = approved(
        &gw,
        "DELETE",
        s.api("/repository/files/gone.txt"),
        json!({"branch": "main", "commit_message": "Remove gone.txt",
               "author_name": "Card Author", "author_email": "card.author@example.org"}),
        &mut Vec::new(),
    )
    .await;
    assert_eq!(get(&card, "Request"), Some("deletes the file"), "{card:?}");
    assert_eq!(get(&card, "File"), Some("gone.txt"), "{card:?}");
    assert_eq!(get(&card, "Branch"), Some("main"), "{card:?}");
    assert_eq!(get(&card, "Author name"), Some("Card Author"), "{card:?}");
    assert_eq!(r.0, 204, "{}", r.1);
    assert_eq!(s.content("gone.txt", "main").await, None, "deleted");
    assert_eq!(
        s.content("stays.txt", "main").await.as_deref(),
        Some("here\n")
    );
    let head = s.head("main").await;
    eprintln!(
        "---- GitLab's commit: message {} author {} <{}> committer {}",
        head["message"], head["author_name"], head["author_email"], head["committer_name"]
    );
    assert_eq!(head["message"], json!("Remove gone.txt"));
    assert_eq!(head["author_name"], json!("Card Author"));
    assert_eq!(head["author_email"], json!("card.author@example.org"));
    assert_eq!(head["committer_name"], json!(s.nm_name));
}

// ---- 2. creating a branch with a JSON body

#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab_shape_2_a_json_body_creates_a_branch_from_its_ref() {
    let s = shop().await;
    s.branch("side", "main").await;
    s.file("side", "side.txt", "side\n").await;
    let side = s.head("side").await["id"].clone();
    assert_ne!(side, s.head("main").await["id"]);
    let gw = s.asking(&["create_branch"]).await;
    let (card, r) = approved(
        &gw,
        "POST",
        s.api("/repository/branches"),
        json!({"branch": "made-by-json", "ref": "side"}),
        &mut Vec::new(),
    )
    .await;
    let shown = format!("{card:?}");
    assert!(
        shown.contains("made-by-json") && shown.contains("side"),
        "{shown}"
    );
    assert_eq!(r.0, 201, "{}", r.1);
    let made = s.read("/repository/branches/made-by-json").await;
    eprintln!("---- GitLab's branch: at {}", made["commit"]["id"]);
    assert_eq!(made["commit"]["id"], side, "from the body's ref");
}

// ---- 3. `.json` after the last segment of a write whose tool path ends in `*`

#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab_shape_3_a_json_suffix_on_a_wildcard_write() {
    let s = shop().await;
    let gw = s
        .asking(&["delete_branch", "update_issue", "update_merge_request"])
        .await;
    let mut seen = Vec::new();

    // A branch, deleted by a name with the suffix.
    s.branch("victim", "main").await;
    let (card, r) = approved(
        &gw,
        "DELETE",
        s.api("/repository/branches/victim.json"),
        json!({}),
        &mut seen,
    )
    .await;
    let victim = s.exists("/repository/branches/victim").await;
    eprintln!(
        "RESULT branch victim.json (only `victim` exists): card {card:?}; GitLab {}; `victim` still there: {victim}",
        r.0
    );
    assert!(victim, "GitLab acted on the stripped name: {}", r.1);

    // Both names exist: only the one named goes.
    s.branch("twin", "main").await;
    s.branch("twin.json", "main").await;
    let (_, r) = approved(
        &gw,
        "DELETE",
        s.api("/repository/branches/twin.json"),
        json!({}),
        &mut seen,
    )
    .await;
    let (plain, suffixed) = (
        s.exists("/repository/branches/twin").await,
        s.exists("/repository/branches/twin.json").await,
    );
    eprintln!(
        "RESULT branch twin.json (both exist): GitLab {}; `twin` there: {plain}; `twin.json` there: {suffixed}",
        r.0
    );
    assert!(plain && !suffixed, "{plain} {suffixed}");

    // An issue and a merge request, whose last segment is a number. GitLab drops a suffix
    // from it (3b below), so the gateway takes such an address for no tool, even under a
    // whole grant.
    let iid = s.issue("Original title").await;
    let mr = s.merge_request("suffix-mr").await;
    let full = s.full().await;
    for path in [format!("/issues/{iid}"), format!("/merge_requests/{mr}")] {
        let before = s.read(&path).await["title"].clone();
        let r = send(
            &full,
            "PUT",
            &s.api(&format!("{path}.json")),
            Some(json!({"title": "Changed through .json"})),
        )
        .await;
        let after = s.read(&path).await["title"].clone();
        eprintln!("RESULT {path}.json: gateway {}; title is {after}", r.0);
        assert_eq!(r.0, 403, "{}", r.1);
        assert!(r.1.contains("app_untooled_blocked"), "{}", r.1);
        assert_eq!(after, before);
        let (_, r) = approved(
            &gw,
            "PUT",
            s.api(&path),
            json!({"title": "Changed by number"}),
            &mut seen,
        )
        .await;
        assert_eq!(r.0, 200, "{}", r.1);
    }

    // A file: `.json` is part of a file's name.
    s.file("main", "a.txt", "keep\n").await;
    let full = s.full().await;
    let r = send(
        &full,
        "DELETE",
        &s.api("/repository/files/a.txt.json"),
        Some(json!({"branch": "main", "commit_message": "delete a.txt.json"})),
    )
    .await;
    let kept = s.content("a.txt", "main").await;
    eprintln!(
        "RESULT file a.txt.json (only `a.txt` exists): GitLab {} {}; `a.txt` is {kept:?}",
        r.0,
        short(&r.1)
    );
    assert_eq!(kept.as_deref(), Some("keep\n"));
    let r = send(
        &full,
        "POST",
        &s.api("/repository/files/data.json"),
        Some(json!({"branch": "main", "commit_message": "add data.json", "content": "{}\n"})),
    )
    .await;
    let (with, without) = (
        s.content("data.json", "main").await,
        s.content("data", "main").await,
    );
    eprintln!(
        "RESULT file POST data.json: GitLab {}; `data.json` {with:?}; `data` {without:?}",
        r.0
    );
    assert_eq!((with.as_deref(), without), (Some("{}\n"), None));
}

/// Other spellings of the same suffix, asked of GitLab directly (what the gateway would send).
#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab_shape_3b_other_suffix_spellings_asked_directly() {
    let s = shop().await;
    let iid = s.issue("Original title").await;
    let mr = s.merge_request("spell-mr").await;
    for (n, suffix) in [
        ".json", ".txt", ".xml", ".atom", ".html", "%2Ejson", ".JSON", ".zzz",
    ]
    .iter()
    .enumerate()
    {
        for (what, path) in [
            ("issue", format!("/issues/{iid}")),
            ("merge request", format!("/merge_requests/{mr}")),
        ] {
            let title = format!("t{n}{what}");
            let (status, _) = s
                .direct(
                    &s.nm,
                    Method::PUT,
                    &s.p(&format!("{path}{suffix}")),
                    Some(json!({"title": title})),
                )
                .await;
            let acted = s.read(&path).await["title"] == json!(title);
            eprintln!("RESULT direct PUT {what}{suffix}: {status}, acted: {acted}");
            assert!(
                acted,
                "{what}{suffix}: any format suffix is dropped from a number"
            );
        }
        let branch = format!("spell{n}");
        s.branch(&branch, "main").await;
        let (status, _) = s
            .direct(
                &s.nm,
                Method::DELETE,
                &s.p(&format!("/repository/branches/{branch}{suffix}")),
                None,
            )
            .await;
        let gone = !s.exists(&format!("/repository/branches/{branch}")).await;
        eprintln!("RESULT direct DELETE branch{suffix}: {status}, deleted `{branch}`: {gone}");
        assert!(!gone, "{suffix}: a suffix is part of a branch's name");
    }
}

// ---- 4. `"content": null`

#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab_shape_4_a_null_content() {
    let s = shop().await;
    for f in ["u1.txt", "u2.txt", "u3.txt", "u4.txt"] {
        s.file("main", f, "had content\n").await;
    }
    let gw = s.asking(&["write_repository_file", "create_commit"]).await;
    let mut seen = Vec::new();
    // A file write with `"content": null` never reaches GitLab: the gateway takes a string only.
    let full = s.full().await;
    for (method, file) in [("POST", "n1.txt"), ("PUT", "u1.txt")] {
        let r = send(
            &full,
            method,
            &s.api(&format!("/repository/files/{file}")),
            Some(json!({"branch": "main", "commit_message": "null", "content": null})),
        )
        .await;
        assert_eq!(r.0, 403, "{}", r.1);
        assert!(r.1.contains("tool_body_refused"), "{}", r.1);
    }
    assert_eq!(s.content("n1.txt", "main").await, None);
    // What GitLab itself does with it (an empty file), and with no `content` at all (refused).
    for (what, method, file, null) in [
        ("direct file POST, null", Method::POST, "n3.txt", true),
        ("direct file POST, absent", Method::POST, "n4.txt", false),
        ("direct file PUT, null", Method::PUT, "u1.txt", true),
        ("direct file PUT, absent", Method::PUT, "u2.txt", false),
    ] {
        let mut body = json!({"branch": "main", "commit_message": what});
        if null {
            body["content"] = Value::Null;
        }
        let path = s.p(&format!("/repository/files/{file}"));
        let r = s.direct(&s.nm, method, &path, Some(body)).await;
        let now = s.content(file, "main").await;
        eprintln!(
            "RESULT {what}: GitLab {} {}; the file is {now:?}",
            r.0,
            short(&r.1)
        );
        if null {
            assert!((200..300).contains(&r.0), "{what}: {}", r.1);
            assert_eq!(now.as_deref(), Some(""), "{what}");
        } else {
            assert_eq!(r.0, 400, "{what}: {}", r.1);
            assert!(r.1.contains("content is required"), "{what}: {}", r.1);
        }
    }
    // Through the gateway, with no `content`: the card, and what GitLab then does.
    for (what, method, file) in [
        ("file POST, absent", "POST", "n2.txt"),
        ("file PUT, absent", "PUT", "u5.txt"),
    ] {
        if method == "PUT" {
            s.file("main", file, "had content\n").await;
        }
        let (card, r) = approved(
            &gw,
            method,
            s.api(&format!("/repository/files/{file}")),
            json!({"branch": "main", "commit_message": what}),
            &mut seen,
        )
        .await;
        let now = s.content(file, "main").await;
        eprintln!(
            "RESULT {what}: card says {:?}; GitLab {} {}; the file is {now:?}",
            get(&card, "New content"),
            r.0,
            short(&r.1)
        );
        assert_eq!(get(&card, "New content"), None, "{card:?}");
        assert_eq!(r.0, 400, "{what}: {}", r.1);
    }
    for (what, action, file, content) in [
        ("commit create, null", "create", "c1.txt", Some(Value::Null)),
        ("commit create, absent", "create", "c2.txt", None),
        ("commit update, null", "update", "u3.txt", Some(Value::Null)),
        ("commit update, absent", "update", "u4.txt", None),
    ] {
        // GitLab writes an empty file for each, except an update that names no `content`:
        // it refuses that one, so the gateway asks nobody about it.
        let refused = action == "update" && content.is_none();
        let mut entry = json!({"action": action, "file_path": file});
        if let Some(c) = content {
            entry["content"] = c;
        }
        let body = json!({"branch": "main", "commit_message": what, "actions": [entry]});
        if refused {
            let r = send(&gw, "POST", &s.api("/repository/commits"), Some(body)).await;
            let now = s.content(file, "main").await;
            eprintln!("RESULT {what}: gateway {}; the file is {now:?}", r.0);
            assert_eq!(r.0, 403, "{what}: {}", r.1);
            assert!(r.1.contains("card_text_not_whole"), "{what}: {}", r.1);
            assert_eq!(now.as_deref(), Some("had content\n"), "{what}");
            continue;
        }
        let (card, r) = approved(&gw, "POST", s.api("/repository/commits"), body, &mut seen).await;
        let now = s.content(file, "main").await;
        let shown = get(&card, "Files").unwrap_or_default().to_owned();
        eprintln!(
            "RESULT {what}: card says {shown:?}; GitLab {} {}; the file is {now:?}",
            r.0,
            short(&r.1)
        );
        assert!(shown.contains("empty file (no content sent)"), "{shown}");
        assert_eq!(r.0, 201, "{what}: {}", r.1);
        assert_eq!(now.as_deref(), Some(""), "{what}");
    }
}

// ---- 5. quick actions

/// Whether the merge request or issue at `rest` shows `wanted` within the wait.
async fn ran(s: &Shop, rest: &str, wanted: impl Fn(&Value) -> bool) -> bool {
    s.until(rest, wanted).await.is_ok()
}

fn assigned(v: &Value, name: &str) -> bool {
    v["assignees"]
        .as_array()
        .is_some_and(|a| a.iter().any(|u| u["username"] == json!(name)))
}

fn labelled(v: &Value, label: &str) -> bool {
    v["labels"]
        .as_array()
        .is_some_and(|l| l.contains(&json!(label)))
}

#[derive(Clone, Copy)]
enum Place {
    Comment,
    Reply,
    Discussion,
}

/// Sends `text` as the agent to the merge request `mr`, through the gateway.
async fn say(s: &Shop, gw: &Gw, place: Place, mr: u64, text: &str) -> u16 {
    let path = match place {
        Place::Comment => format!("/merge_requests/{mr}/notes"),
        Place::Discussion => format!("/merge_requests/{mr}/discussions"),
        Place::Reply => {
            let d =
                s.g.post(
                    &s.ann,
                    &s.p(&format!("/merge_requests/{mr}/discussions")),
                    json!({"body": "a thread"}),
                )
                .await;
            format!(
                "/merge_requests/{mr}/discussions/{}/notes",
                d["id"].as_str().unwrap()
            )
        }
    };
    send(gw, "POST", &s.api(&path), Some(json!({"body": text})))
        .await
        .0
}

#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab_shape_5_quick_actions_run_where_the_cards_expect() {
    let s = shop().await;
    s.g.post(
        &s.ann,
        &s.p("/labels"),
        json!({"name": "bug", "color": "#ff0000"}),
    )
    .await;
    s.branch("other", "main").await;
    let gw = s.full().await;
    let mut failed = Vec::new();
    let mut record = |what: String, ok: bool| {
        eprintln!("RESULT {what}: ran: {ok}");
        if !ok {
            failed.push(what);
        }
    };

    for (place, name, tag) in [
        (Place::Comment, "merge request comment", "note"),
        (Place::Reply, "merge request discussion reply", "reply"),
        (Place::Discussion, "new merge request discussion", "disc"),
    ] {
        let mr = s.merge_request(&format!("edit-{tag}")).await;
        let at = format!("/merge_requests/{mr}");
        let status = say(
            &s,
            &gw,
            place,
            mr,
            &format!("/assign @{}\n/label ~bug\n/target_branch other", s.ann_name),
        )
        .await;
        eprintln!("---- {name}: {status}");
        record(
            format!("{name} /assign"),
            ran(&s, &at, |v| assigned(v, &s.ann_name)).await,
        );
        record(
            format!("{name} /label"),
            ran(&s, &at, |v| labelled(v, "bug")).await,
        );
        record(
            format!("{name} /target_branch"),
            ran(&s, &at, |v| v["target_branch"] == json!("other")).await,
        );

        let mr = s.merge_request(&format!("approve-{tag}")).await;
        say(&s, &gw, place, mr, "/approve").await;
        record(
            format!("{name} /approve"),
            ran(&s, &format!("/merge_requests/{mr}/approvals"), |v| {
                v["approved_by"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|u| u["user"]["username"] == json!(s.nm_name)))
            })
            .await,
        );

        let mr = s.merge_request(&format!("merge-{tag}")).await;
        say(&s, &gw, place, mr, "/merge").await;
        record(
            format!("{name} /merge"),
            ran(&s, &format!("/merge_requests/{mr}"), |v| {
                v["state"] == json!("merged")
            })
            .await,
        );
    }

    // Issues: a comment and a discussion reply.
    for reply in [false, true] {
        let iid = s.issue("quick").await;
        let path = if reply {
            let d =
                s.g.post(
                    &s.ann,
                    &s.p(&format!("/issues/{iid}/discussions")),
                    json!({"body": "a thread"}),
                )
                .await;
            format!(
                "/issues/{iid}/discussions/{}/notes",
                d["id"].as_str().unwrap()
            )
        } else {
            format!("/issues/{iid}/notes")
        };
        let name = if reply {
            "issue discussion reply"
        } else {
            "issue comment"
        };
        let (status, _) = send(
            &gw,
            "POST",
            &s.api(&path),
            Some(json!({"body": format!("/assign @{}\n/label ~bug", s.ann_name)})),
        )
        .await;
        eprintln!("---- {name}: {status}");
        let at = format!("/issues/{iid}");
        record(
            format!("{name} /assign"),
            ran(&s, &at, |v| assigned(v, &s.ann_name)).await,
        );
        record(
            format!("{name} /label"),
            ran(&s, &at, |v| labelled(v, "bug")).await,
        );
    }

    // Descriptions: a new and a changed merge request.
    s.branch("described", "main").await;
    s.file("described", "described.txt", "x\n").await;
    let (status, body) = send(
        &gw,
        "POST",
        &s.api("/merge_requests"),
        Some(
            json!({"source_branch": "described", "target_branch": "main", "title": "d",
                    "description": "Text.\n/label ~bug\n/target_branch other"}),
        ),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    let mr = serde_json::from_str::<Value>(&body).unwrap()["iid"]
        .as_u64()
        .unwrap();
    let at = format!("/merge_requests/{mr}");
    record(
        "new merge request description /label".into(),
        ran(&s, &at, |v| labelled(v, "bug")).await,
    );
    record(
        "new merge request description /target_branch".into(),
        ran(&s, &at, |v| v["target_branch"] == json!("other")).await,
    );
    let iid = s.issue("described").await;
    send(
        &gw,
        "PUT",
        &s.api(&format!("/issues/{iid}")),
        Some(json!({"description": "Text.\n/label ~bug"})),
    )
    .await;
    record(
        "changed issue description /label".into(),
        ran(&s, &format!("/issues/{iid}"), |v| labelled(v, "bug")).await,
    );

    // A commit comment.
    let sha = s.head("main").await["id"].as_str().unwrap().to_owned();
    let (status, body) = send(
        &gw,
        "POST",
        &s.api(&format!("/repository/commits/{sha}/comments")),
        Some(json!({"note": "/tag v-shape tagged by a comment"})),
    )
    .await;
    eprintln!("---- commit comment: {status} {}", short(&body));
    tokio::time::sleep(Duration::from_secs(5)).await;
    let tagged = s.exists("/repository/tags/v-shape").await;
    record("commit comment /tag".into(), tagged);
    let comments = s.read(&format!("/repository/commits/{sha}/comments")).await;
    eprintln!("---- the commit's comments as stored: {comments}");

    // `/merge` needs the head commit's id beside the comment, a member the gateway refuses: it
    // never runs from a comment sent through Aurora.
    assert_eq!(
        failed,
        [
            "merge request comment /merge",
            "merge request discussion reply /merge",
            "new merge request discussion /merge",
        ],
        "what did not run"
    );
    for (place, tag) in [
        (Place::Comment, "note"),
        (Place::Reply, "reply"),
        (Place::Discussion, "disc"),
    ] {
        let mr = s.merge_request(&format!("sha-{tag}")).await;
        let at = format!("/merge_requests/{mr}");
        let head = s.read(&at).await["sha"].clone();
        let path = match place {
            Place::Reply => {
                let d =
                    s.g.post(
                        &s.ann,
                        &s.p(&format!("{at}/discussions")),
                        json!({"body": "a thread"}),
                    )
                    .await;
                format!("{at}/discussions/{}/notes", d["id"].as_str().unwrap())
            }
            Place::Comment => format!("{at}/notes"),
            Place::Discussion => format!("{at}/discussions"),
        };
        let body = json!({"body": "/merge", "merge_request_diff_head_sha": head});
        let r = send(&gw, "POST", &s.api(&path), Some(body.clone())).await;
        assert_eq!(r.0, 403, "{}", r.1);
        assert!(r.1.contains("tool_body_refused"), "{}", r.1);
        let r = s.direct(&s.nm, Method::POST, &s.p(&path), Some(body)).await;
        let merged = ran(&s, &at, |v| v["state"] == json!("merged")).await;
        eprintln!(
            "RESULT direct {tag} /merge with merge_request_diff_head_sha: {} {}; merged: {merged}",
            r.0,
            short(&r.1)
        );
        match place {
            // The control: GitLab merges from a comment that names the head.
            Place::Comment => assert!(merged, "{}", r.1),
            // A reply's address takes no head id: `/merge` never runs there.
            Place::Reply => assert!(!merged, "{}", r.1),
            Place::Discussion => {}
        }
    }
}

// ---- 6. `.json` on routes no tool names

#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab_shape_6_a_json_suffix_on_an_untooled_route_would_have_acted() {
    let s = shop().await;
    let iid = s.issue("suffix").await;
    let mr = s.merge_request("untooled").await;
    let gw = s.full().await;
    let notes = |kind: &str, n: u64| format!("/{kind}/{n}/notes?per_page=100");
    // So that a pipeline can be run at all.
    s.file("main", ".gitlab-ci.yml", "job:\n  script: [\"true\"]\n")
        .await;
    let pipelines = s.read("/pipelines").await.as_array().unwrap().len();
    let cases: [(Method, String, Value); 6] = [
        (
            Method::POST,
            "/pipeline.json".into(),
            json!({"ref": "main"}),
        ),
        (
            Method::POST,
            format!("/issues/{iid}/notes.json"),
            json!({"body": "through .json"}),
        ),
        (
            Method::POST,
            format!("/merge_requests/{mr}/notes.json"),
            json!({"body": "through .json"}),
        ),
        (
            Method::POST,
            "/repository/commits.json".into(),
            json!({"branch": "main", "commit_message": "through .json",
                   "actions": [{"action": "create", "file_path": "suffix.txt", "content": "x"}]}),
        ),
        (
            Method::POST,
            "/repository/branches.json".into(),
            json!({"branch": "through-json", "ref": "main"}),
        ),
        (
            Method::PUT,
            format!("/merge_requests/{mr}/merge.json"),
            json!({}),
        ),
    ];
    // The gateway refuses each under a grant of the whole connection; GitLab sees nothing.
    for (method, path, body) in &cases {
        let (status, answer) = send(&gw, method.as_str(), &s.api(path), Some(body.clone())).await;
        assert_eq!(status, 403, "{path}: {answer}");
        assert!(answer.contains("app_untooled_blocked"), "{path}: {answer}");
    }
    let said = |v: Value| v.to_string().contains("through .json");
    assert!(!said(s.read(&notes("issues", iid)).await));
    assert!(!said(s.read(&notes("merge_requests", mr)).await));
    assert_eq!(s.content("suffix.txt", "main").await, None);
    assert!(!s.exists("/repository/branches/through-json").await);
    assert_eq!(
        s.read(&format!("/merge_requests/{mr}")).await["state"],
        json!("opened")
    );
    assert_eq!(
        s.read("/pipelines").await.as_array().unwrap().len(),
        pipelines
    );

    // Asked directly, GitLab acts on each.
    for (method, path, body) in cases {
        let (status, answer) = s
            .direct(&s.nm, method.clone(), &s.p(&path), Some(body))
            .await;
        eprintln!("RESULT direct {method} {path}: {status} {}", short(&answer));
    }
    let (issue_note, mr_note) = (
        said(s.read(&notes("issues", iid)).await),
        said(s.read(&notes("merge_requests", mr)).await),
    );
    let commit = s.content("suffix.txt", "main").await.is_some();
    let branch = s.exists("/repository/branches/through-json").await;
    let merged = s
        .until(&format!("/merge_requests/{mr}"), |v| {
            v["state"] == json!("merged")
        })
        .await
        .is_ok();
    let pipeline = s.read("/pipelines").await.as_array().unwrap().len() > pipelines;
    eprintln!(
        "RESULT untooled .json acted: pipeline {pipeline}, issue note {issue_note}, merge request note {mr_note}, commit {commit}, branch {branch}, merge {merged}"
    );
    assert!(pipeline && issue_note && mr_note && branch && merged);
    // The commits API takes its body through GitLab's upload proxy, which the suffix misses:
    // GitLab answers `400 file is missing` and commits nothing.
    assert!(!commit);
}
