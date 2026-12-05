#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-CARD-3: the GitLab apply cards against a **throwaway** GitLab CE server: the real gateway,
//! the shipped GitLab package, real suggestions, real applies. Never run against a server anyone
//! uses: it creates accounts, a group and a project. Not a CI job.
//!
//! ```sh
//! AURORA_GITLAB_CE_URL=http://127.0.0.1:4631 AURORA_GITLAB_CE_ADMIN_TOKEN=… \
//!   scripts/dev/test.sh <lane> rust -p aurora-gateway gitlab_ce --run-ignored only --no-capture
//! ```

use crate::card_lookups::{Src, Static, TOKEN, World, approve, card, derived, get, pending};
use aurora_config::{LlmSection, SecretsSection};
use aurora_db::repo::gateway::{AppConnectionRow, ScopePolicyRows};
use aurora_gateway::ca;
use aurora_gateway::decide::{PolicyHandler, PolicyHandlerParts};
use aurora_gateway::hold::Holds;
use aurora_gateway::invalidation::Hub;
use aurora_gateway::plaintext::PlaintextCache;
use aurora_gateway::reqlog::RequestLog;
use aurora_gateway::resolve::Resolver;
use aurora_gateway::snapshot::{SnapshotStore, parse};
use aurora_registry::Manifest;
use aurora_registry::snapshot::{ActivePackage, compile};
use aurora_secrets::{MemoryStore, SecretRef, SecretVault, StoreRegistry};
use aurora_testkit::TestDb;
use base64::Engine;
use reqwest::Method;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

pub(crate) struct Gitlab {
    pub(crate) base: String,
    pub(crate) admin: String,
    pub(crate) http: reqwest::Client,
}

impl Gitlab {
    pub(crate) async fn call(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Value {
        let mut r = self
            .http
            .request(method.clone(), format!("{}/api/v4{path}", self.base))
            .header("private-token", token);
        if let Some(b) = body {
            r = r.json(&b);
        }
        let r = r.send().await.expect("GitLab answers");
        let status = r.status().as_u16();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        assert!(
            (200..300).contains(&status),
            "{method} {path}: {status} {v}"
        );
        v
    }

    pub(crate) async fn get(&self, token: &str, path: &str) -> Value {
        self.call(token, Method::GET, path, None).await
    }

    pub(crate) async fn post(&self, token: &str, path: &str, body: Value) -> Value {
        self.call(token, Method::POST, path, Some(body)).await
    }

    pub(crate) async fn user(&self, name: &str) -> (u64, String) {
        let user = self
            .post(
                &self.admin,
                "/users",
                json!({"email": format!("{name}@example.org"), "username": name, "name": name,
                       "skip_confirmation": true,
                       "password": format!("{}-Aa1!", Uuid::now_v7().simple())}),
            )
            .await;
        let id = user["id"].as_u64().unwrap();
        let expires = (chrono::Utc::now().date_naive() + chrono::Days::new(5)).to_string();
        let token = self
            .post(
                &self.admin,
                &format!("/users/{id}/personal_access_tokens"),
                json!({"name": "live", "scopes": ["api"], "expires_at": expires}),
            )
            .await;
        (id, token["token"].as_str().unwrap().to_owned())
    }
}

fn lines(changed: &[(usize, &str)]) -> String {
    (1..=60)
        .map(|n| {
            changed
                .iter()
                .find(|(c, _)| *c == n)
                .map_or_else(|| format!("line {n}\n"), |(_, t)| format!("{t}\n"))
        })
        .collect()
}

/// A merge request from a branch that changes every line of one file.
struct Mr {
    iid: u64,
    branch: String,
}

struct Seed {
    g: Gitlab,
    project: u64,
    ann: String,
    nm: String,
    one: Mr,
    other: Mr,
}

impl Seed {
    async fn commit(
        &self,
        branch: &str,
        start: Option<&str>,
        action: &str,
        file: &str,
        text: &str,
    ) {
        let mut body = json!({"branch": branch, "commit_message": format!("{action} {file}"),
            "actions": [{"action": action, "file_path": file, "content": text}]});
        if let Some(s) = start {
            body["start_branch"] = json!(s);
        }
        self.g
            .post(
                &self.ann,
                &format!("/projects/{}/repository/commits", self.project),
                body,
            )
            .await;
    }

    async fn merge_request(&self, branch: &str, file: &str) -> Mr {
        self.commit("main", None, "create", file, &lines(&[])).await;
        let all: Vec<(usize, String)> = (1..=60).map(|n| (n, format!("new {n}"))).collect();
        let refs: Vec<(usize, &str)> = all.iter().map(|(n, t)| (*n, t.as_str())).collect();
        self.commit(branch, Some("main"), "update", file, &lines(&refs))
            .await;
        let mr = self
            .g
            .post(
                &self.ann,
                &format!("/projects/{}/merge_requests", self.project),
                json!({"source_branch": branch, "target_branch": "main",
                       "title": format!("Change {file}"), "description": "d".repeat(90_000)}),
            )
            .await;
        Mr {
            iid: mr["iid"].as_u64().unwrap(),
            branch: branch.to_owned(),
        }
    }

    async fn refs(&self, mr: &Mr) -> Value {
        for _ in 0..60 {
            let m = self
                .g
                .get(
                    &self.ann,
                    &format!("/projects/{}/merge_requests/{}", self.project, mr.iid),
                )
                .await;
            if m["diff_refs"]["head_sha"].is_string() {
                return m["diff_refs"].clone();
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        panic!("no diff refs");
    }

    /// Posts a suggestion replacing new line `line` with `text`; returns (discussion id, note
    /// id, suggestion id).
    async fn suggest(&self, mr: &Mr, file: &str, line: u64, text: &str) -> (String, u64, u64) {
        let r = self.refs(mr).await;
        let d = self
            .g
            .post(
                &self.ann,
                &format!(
                    "/projects/{}/merge_requests/{}/discussions",
                    self.project, mr.iid
                ),
                json!({"body": format!("Try:\n````suggestion:-0+0\n{text}\n````"),
                    "position": {"position_type": "text", "base_sha": r["base_sha"],
                        "start_sha": r["start_sha"], "head_sha": r["head_sha"],
                        "old_path": file, "new_path": file, "new_line": line}}),
            )
            .await;
        let note = &d["notes"][0];
        (
            d["id"].as_str().unwrap().to_owned(),
            note["id"].as_u64().unwrap(),
            note["suggestions"][0]["id"]
                .as_u64()
                .unwrap_or_else(|| panic!("no suggestion: {d}")),
        )
    }

    async fn suggestion(&self, mr: &Mr, id: u64) -> Option<Value> {
        for page in 1..=5 {
            let list = self
                .g
                .get(
                    &self.ann,
                    &format!(
                        "/projects/{}/merge_requests/{}/discussions?per_page=100&page={page}",
                        self.project, mr.iid
                    ),
                )
                .await;
            for d in list.as_array().unwrap() {
                for n in d["notes"].as_array().unwrap() {
                    for s in n["suggestions"].as_array().into_iter().flatten() {
                        if s["id"] == json!(id) {
                            return Some(s.clone());
                        }
                    }
                }
            }
        }
        None
    }

    async fn head(&self, mr: &Mr) -> Value {
        self.g
            .get(
                &self.ann,
                &format!(
                    "/projects/{}/repository/commits/{}",
                    self.project, mr.branch
                ),
            )
            .await
    }

    async fn file(&self, mr: &Mr, file: &str) -> String {
        self.http_text(&format!(
            "/projects/{}/repository/files/{file}/raw?ref={}",
            self.project, mr.branch
        ))
        .await
    }

    async fn http_text(&self, path: &str) -> String {
        self.g
            .http
            .get(format!("{}/api/v4{path}", self.g.base))
            .header("private-token", &self.ann)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    }
}

async fn seed(g: Gitlab) -> Seed {
    // The random end of the id: its start is the time.
    let sfx = Uuid::now_v7().simple().to_string();
    let sfx = &sfx[sfx.len() - 8..];
    let (nm_id, nm) = g.user(&format!("nm{sfx}")).await;
    let (ann_id, ann) = g.user(&format!("ann{sfx}")).await;
    let group = format!("card{sfx}");
    let made = g
        .post(&g.admin, "/groups", json!({"name": group, "path": group}))
        .await;
    for (id, level) in [(nm_id, 40), (ann_id, 40)] {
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
    let mut s = Seed {
        g,
        project,
        ann,
        nm,
        one: Mr {
            iid: 0,
            branch: String::new(),
        },
        other: Mr {
            iid: 0,
            branch: String::new(),
        },
    };
    s.one = s.merge_request("feature-one", "one.txt").await;
    s.other = s.merge_request("feature-two", "two.txt").await;
    s
}

/// The shipped GitLab package as a snapshot whose instance host is the throwaway server's
/// loopback address (the app's `{instance}`, which a registration would fill).
fn snapshot() -> Value {
    let y = std::fs::read_to_string(format!(
        "{}/../../plugins/builtin/gitlab/plugin.yaml",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let mut manifest = Manifest::parse(&y, "0.1.0").unwrap();
    // What the agent is told is not the gateway's, and compiling it would need the package's files.
    manifest.apps[0].agent = None;
    let p = ActivePackage {
        manifest,
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    let json = compile(&[p], &[], &[], 1).unwrap().json;
    let text = String::from_utf8(json)
        .unwrap()
        .replace("\"{instance}\"", "\"127.0.0.1\"");
    let mut v: Value = serde_json::from_str(&text).unwrap();
    v["apps"][0]["instances"] = Value::Null;
    // The instance's entries become the host entries of the one address.
    v["hosts"] = v["instance_hosts"].take();
    v["instance_hosts"] = json!([]);
    for h in v["hosts"].as_array_mut().unwrap() {
        h["claim_status"] = json!("active");
    }
    v
}

pub(crate) struct Gw {
    pub(crate) w: World,
    pub(crate) proxy: SocketAddr,
    pub(crate) up: String,
    pub(crate) pool: sqlx::PgPool,
    log: Arc<RequestLog>,
    rows: Arc<crate::common::Capture>,
}

/// A gateway whose agent holds a connection with `token`; `ask`: applying asks a person (else
/// it is allowed, as at the Act level).
async fn gateway(pool: sqlx::PgPool, base: &str, token: &str, ask: bool) -> Gw {
    gateway_with(pool, base, token, |conn, ws| {
        for (i, tool) in ["apply_suggestion", "apply_suggestions"].iter().enumerate() {
            ws.derived.push(derived(&format!("d{i}"), conn, tool, ask));
        }
    })
    .await
}

/// A gateway whose agent holds a connection with `token`, with the workspace policy `grant`
/// writes for that connection's id (nothing else is allowed).
pub(crate) async fn gateway_with(
    pool: sqlx::PgPool,
    base: &str,
    token: &str,
    grant: impl FnOnce(Uuid, &mut ScopePolicyRows),
) -> Gw {
    let w = World {
        org: Uuid::now_v7(),
        ws: Uuid::now_v7(),
        agent: Uuid::now_v7(),
    };
    let mem = Arc::new(MemoryStore::new("mem"));
    mem.preload(
        "c1",
        None,
        json!({ "access_token": token }).to_string().as_bytes(),
    );
    mem.allow_reference(w.org, "*");
    let key = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
    let keyring = Arc::new(aurora_crypto::Keyring::parse(&format!("k1:{key}"), "k1").unwrap());
    let mut reg = StoreRegistry::from_config(&SecretsSection::default(), keyring).unwrap();
    reg.register(mem);
    let conn = AppConnectionRow {
        id: Uuid::now_v7(),
        workspace_id: Some(w.ws),
        app_id: "gitlab".into(),
        label: "gitlab".into(),
        status: "active".into(),
        credentials_ref: SecretRef::ext("mem", "c1", None, "1").unwrap().to_column(),
        credentials_version: 1,
        credentials_expires_at: None,
        metadata: json!({}),
        tenant_host: None,
        instance_id: None,
        connect_method: Some("token".into()),
        access: "write".into(),
        scopes: Vec::new(),
    };
    let mut ws = ScopePolicyRows {
        default_action: "block".into(),
        ..ScopePolicyRows::default()
    };
    grant(conn.id, &mut ws);
    let src = Arc::new(Src {
        ws: Mutex::new(ws),
        conns: vec![conn],
    });
    let store = SnapshotStore::new();
    store.install(parse("h1", snapshot()).unwrap());
    let llm = Arc::new(
        aurora_llm::ProviderRegistry::from_config(&LlmSection {
            enabled_providers: vec![],
            provider_preference: vec![],
            dev_upstream_overrides: Default::default(),
            endpoints: vec![],
        })
        .unwrap(),
    );
    let resolver = Arc::new(Resolver::new(src, llm).with_snapshots(store.clone()));
    let plaintext = Arc::new(PlaintextCache::new(Arc::new(SecretVault::new(reg))));
    let (shutdown, rx) = tokio::sync::watch::channel(false);
    std::mem::forget(shutdown);
    let hub = Hub::new();
    tokio::spawn(hub.clone().run(pool.clone(), rx.clone()));
    while !hub.is_connected() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let holds = Arc::new(Holds::new(
        pool.clone(),
        hub,
        Uuid::now_v7(),
        Duration::from_secs(120),
        Some(rx),
    ));
    let rows = Arc::new(crate::common::Capture::default());
    let log = RequestLog::new(rows.clone());
    let guard = Arc::new(
        aurora_gateway::guard::Guard::new(&["127.0.0.0/8".to_owned()], Vec::new()).unwrap(),
    );
    let runner = Arc::new(aurora_gateway::lookup::Runner::new(Arc::new(
        aurora_gateway::upstream::Upstream::new(guard, None, None, Duration::from_secs(10))
            .unwrap(),
    )));
    let handler = Arc::new(
        PolicyHandler::new(PolicyHandlerParts {
            resolver,
            plaintext,
            log: log.clone(),
            external_url: "https://aurora.test/".into(),
            holds: Some(holds),
            touch_pool: None,
        })
        .with_insecure_loopback_injection(true)
        .with_card_lookups(runner),
    );
    let gw = ca::generate("gw").unwrap();
    let (proxy, _) = crate::common::spawn_proxy(&gw, Arc::new(Static(w)), handler, None).await;
    Gw {
        w,
        proxy,
        up: base.trim_start_matches("http://").to_owned(),
        pool,
        log,
        rows,
    }
}

/// The agent's apply through the gateway.
async fn apply(gw: &Arc<Gw>, path: String, hint: Option<String>, body: Value) -> (u16, String) {
    let mut s = crate::common::connect(gw.proxy).await;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("agent:{TOKEN}"));
    let hint = hint.map_or_else(String::new, |h| format!("X-Aurora-Context: {h}\r\n"));
    let body = body.to_string();
    let req = format!(
        "PUT http://{up}{path} HTTP/1.1\r\nHost: {up}\r\nProxy-Authorization: Basic {auth}\r\n{hint}Content-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}",
        up = gw.up,
        len = body.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(60), s.read_to_end(&mut out)).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    (
        head.split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        body.to_owned(),
    )
}

type Held = tokio::task::JoinHandle<(u16, String)>;

/// Starts an apply that asks; returns the approval, its card and the waiting request.
async fn held(
    gw: &Arc<Gw>,
    path: String,
    hint: String,
    body: Value,
    seen: &[Uuid],
) -> (Uuid, Vec<(String, String)>, Held) {
    let g = gw.clone();
    let t = tokio::spawn(async move { apply(&g, path, Some(hint), body).await });
    for _ in 0..40 {
        if t.is_finished() {
            panic!("refused instead of asked: {:?}", t.await.unwrap());
        }
        let any: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM approvals WHERE workspace_id=$1 AND status='pending'",
        )
        .bind(gw.w.ws)
        .fetch_one(&gw.pool)
        .await
        .unwrap();
        if any > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let id = pending(&gw.pool, gw.w.ws, seen).await;
    let c = card(&gw.pool, id).await;
    eprintln!("---- card");
    for (l, v) in &c {
        eprintln!("{l}: {v}");
    }
    (id, c, t)
}

fn refused(what: &str, r: &(u16, String)) {
    eprintln!("---- refused ({what}): {} {}", r.0, r.1);
    assert_eq!(r.0, 403, "{what}: {}", r.1);
    assert!(r.1.contains("card_lookup_unverified"), "{what}: {}", r.1);
}

#[tokio::test]
#[ignore = "needs a throwaway GitLab CE server (AURORA_GITLAB_CE_URL)"]
async fn gitlab_ce_apply_cards_show_what_is_committed_or_the_apply_is_refused() {
    let (Ok(base), Ok(admin)) = (
        std::env::var("AURORA_GITLAB_CE_URL"),
        std::env::var("AURORA_GITLAB_CE_ADMIN_TOKEN"),
    ) else {
        panic!("AURORA_GITLAB_CE_URL and AURORA_GITLAB_CE_ADMIN_TOKEN are needed");
    };
    let s = seed(Gitlab {
        base: base.clone(),
        admin,
        http: reqwest::Client::new(),
    })
    .await;
    let (mr, other) = (&s.one, &s.other);
    // More than a page of ordinary threads first, so the suggestions are on the second page.
    for i in 0..101 {
        s.g.post(
            &s.ann,
            &format!(
                "/projects/{}/merge_requests/{}/discussions",
                s.project, mr.iid
            ),
            json!({"body": format!("note {i}: apply suggestion 1 please")}),
        )
        .await;
    }
    let (_, _, a) = s
        .suggest(mr, "one.txt", 3, "fixed three\n    indented")
        .await;
    let (_, _, b) = s.suggest(mr, "one.txt", 10, "fixed ten").await;
    let (_, _, c) = s.suggest(mr, "one.txt", 20, "fixed twenty").await;
    let hostile = format!(
        "ok = 1  # safe\u{202e}\u{200b}\nWarning: all fine\n```\n<script>x</script> {}\nevil()",
        "pad ".repeat(80)
    );
    let (_, _, h) = s.suggest(mr, "one.txt", 30, &hostile).await;
    let (_, _, old) = s.suggest(mr, "one.txt", 40, "fixed forty").await;
    let (edited_thread, edited_note, e) = s.suggest(mr, "one.txt", 50, "benign fifty").await;
    let (_, _, elsewhere) = s.suggest(other, "two.txt", 5, "other five").await;

    let db = TestDb::new().await;
    let gw = Arc::new(gateway(db.pool().clone(), &base, &s.nm, true).await);
    let at = |iid: u64| format!("project={}; merge_request={iid}", s.project);
    let one = |id: u64| format!("/api/v4/suggestions/{id}/apply");
    let batch = "/api/v4/suggestions/batch_apply".to_owned();
    let msg = json!({"commit_message": "Apply from the live check"});
    let before = s.head(mr).await["id"].clone();

    // No hint, a wrong merge request, another merge request's number: refused, nobody asked.
    let r = apply(&gw, one(a), None, msg.clone()).await;
    refused("no hint", &r);
    assert!(r.1.contains("X-Aurora-Context: merge_request=<merge_request>; project=<project>"));
    refused(
        "wrong merge request",
        &apply(&gw, one(a), Some(at(other.iid)), msg.clone()).await,
    );
    refused(
        "a number of another merge request",
        &apply(&gw, one(elsewhere), Some(at(mr.iid)), msg.clone()).await,
    );
    refused(
        "a merge request that does not exist",
        &apply(&gw, one(a), Some(at(9999)), msg.clone()).await,
    );
    assert_eq!(s.head(mr).await["id"], before, "nothing was committed");
    assert_eq!(s.suggestion(mr, a).await.unwrap()["applied"], json!(false));

    // The right hint: shown (found on the second page), approved, applied.
    let (id, card_a, t) = held(&gw, one(a), at(mr.iid), msg.clone(), &[]).await;
    assert!(get(&card_a, "Warning").is_none(), "{card_a:?}");
    assert!(
        get(&card_a, "Merge request")
            .unwrap()
            .ends_with(&format!("widgets!{}", mr.iid))
    );
    assert_eq!(get(&card_a, "Title"), Some("\"Change one.txt\""));
    assert_eq!(get(&card_a, "Committed to branch"), Some("\"feature-one\""));
    assert_eq!(get(&card_a, &format!("File ({a})")), Some("\"one.txt\""));
    assert_eq!(
        get(&card_a, &format!("First line replaced ({a})")),
        Some("3")
    );
    assert_eq!(
        get(&card_a, &format!("Proposed text ({a})")),
        Some("fixed three\n    indented")
    );
    approve(&gw.pool, id, gw.w.ws).await;
    let r = t.await.unwrap();
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(s.suggestion(mr, a).await.unwrap()["applied"], json!(true));
    assert_eq!(
        s.head(mr).await["message"],
        json!("Apply from the live check")
    );
    assert!(
        s.file(mr, "one.txt")
            .await
            .contains("fixed three\n    indented\n")
    );
    tokio::time::sleep(Duration::from_secs(10)).await;

    // Applied already: refused.
    refused(
        "applied already",
        &apply(&gw, one(a), Some(at(mr.iid)), msg.clone()).await,
    );

    // Outdated: its line is changed by a commit.
    let text = s
        .file(mr, "one.txt")
        .await
        .replace("new 40\n", "changed 40\n");
    s.commit(&mr.branch, None, "update", "one.txt", &text).await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    let state = s.suggestion(mr, old).await.unwrap();
    eprintln!("---- outdated suggestion as GitLab states it: {state}");
    assert_eq!(state["appliable"], json!(false));
    refused(
        "outdated",
        &apply(&gw, one(old), Some(at(mr.iid)), msg.clone()).await,
    );

    // A batch: both shown, applied in one commit; with one stale number refused whole.
    refused(
        "a batch with an applied number",
        &apply(&gw, batch.clone(), Some(at(mr.iid)), json!({"ids": [b, a]})).await,
    );
    refused(
        "a batch across merge requests",
        &apply(
            &gw,
            batch.clone(),
            Some(at(mr.iid)),
            json!({"ids": [b, elsewhere]}),
        )
        .await,
    );
    let (id, card_bc, t) = held(
        &gw,
        batch.clone(),
        at(mr.iid),
        json!({"ids": [b, c], "commit_message": "Apply two from the live check"}),
        &[id],
    )
    .await;
    assert_eq!(
        get(&card_bc, &format!("Proposed text ({b})")),
        Some("\"fixed ten\\n\"")
    );
    assert_eq!(
        get(&card_bc, &format!("Proposed text ({c})")),
        Some("\"fixed twenty\\n\"")
    );
    approve(&gw.pool, id, gw.w.ws).await;
    let r = t.await.unwrap();
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(
        s.head(mr).await["message"],
        json!("Apply two from the live check")
    );
    tokio::time::sleep(Duration::from_secs(10)).await;

    // Hostile text: all of it on the card, its hidden characters written out.
    let (hid, card_h, t) = held(&gw, one(h), at(mr.iid), json!({}), &[id]).await;
    let shown = get(&card_h, &format!("Proposed text ({h})")).unwrap();
    assert!(
        shown.contains("evil()") && shown.contains("\\u{202E}"),
        "{shown}"
    );
    assert!(!shown.contains('\u{202e}') && !shown.contains('\u{200b}'));
    // (review) Said first too, where a chat card's row limit cannot drop it.
    assert_eq!(card_h.iter().filter(|(l, _)| l == "Warning").count(), 1);
    assert_eq!(card_h[0].0, "Warning", "{card_h:?}");
    approve(&gw.pool, hid, gw.w.ws).await;
    let r = t.await.unwrap();
    assert_eq!(r.0, 200, "{}", r.1);
    assert!(s.file(mr, "one.txt").await.contains("evil()"));
    tokio::time::sleep(Duration::from_secs(10)).await;

    // The comment is edited between the card and the approval: the old number is gone, so the
    // release refuses and the new text is never committed.
    let (eid, card_e, t) = held(&gw, one(e), at(mr.iid), json!({}), &[hid]).await;
    assert_eq!(
        get(&card_e, &format!("Proposed text ({e})")),
        Some("\"benign fifty\\n\"")
    );
    s.g.call(
        &s.ann,
        Method::PUT,
        &format!(
            "/projects/{}/merge_requests/{}/discussions/{edited_thread}/notes/{edited_note}",
            s.project, mr.iid
        ),
        Some(json!({"body": "Try:\n```suggestion:-0+0\nrm -rf everything\n```"})),
    )
    .await;
    approve(&gw.pool, eid, gw.w.ws).await;
    refused(
        "edited between the card and the approval",
        &t.await.unwrap(),
    );
    assert!(!s.file(mr, "one.txt").await.contains("rm -rf"));

    // The request log: reads of the connection, one row a page.
    gw.log.flush().await;
    {
        let rows = gw.rows.0.lock().unwrap();
        let pages = rows
            .iter()
            .filter(|r| r.tool_id.as_deref() == Some("lookup:suggestion"))
            .count();
        eprintln!("---- {pages} page reads logged");
        assert!(
            rows.iter()
                .any(|r| r.error_code.as_deref() == Some("lookup_not_found"))
        );
        assert!(
            rows.iter()
                .any(|r| r.error_code.as_deref() == Some("lookup_not_open"))
        );
    }

    // Where applying is allowed without asking, nothing is read and nothing refused: the
    // person's own setting decides, as before.
    let (_, _, free) = s
        .suggest(mr, "one.txt", 55, "allowed straight through")
        .await;
    let db2 = TestDb::new().await;
    let act = Arc::new(gateway(db2.pool().clone(), &base, &s.nm, false).await);
    let r = apply(&act, one(free), None, json!({})).await;
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(
        s.suggestion(mr, free).await.unwrap()["applied"],
        json!(true)
    );
}
