#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! FIX-380 (C-1281, SEC-208): a tool's condition, against a real database and a scripted app.
//! Jira Data Center's edit and delete of a comment: the comment's author and the connected
//! account are read with the connection's own credential on every request the tool takes, under
//! every grant (asked about or not), before anything else of the request is decided; the request
//! is refused, and nothing sent, unless they are the same account. A held approval and a parked
//! one are checked again when they are used.

use async_trait::async_trait;
use aurora_config::{LlmSection, SecretsSection};
use aurora_db::repo::gateway::{AppConnectionRow, ScopePolicyRows};
use aurora_gateway::auth::{CredentialKind, CredentialResolver, RequestIdentity, ResolveError};
use aurora_gateway::ca;
use aurora_gateway::decide::{PolicyHandler, PolicyHandlerParts};
use aurora_gateway::hold::Holds;
use aurora_gateway::invalidation::Hub;
use aurora_gateway::park::ParkConfig;
use aurora_gateway::plaintext::PlaintextCache;
use aurora_gateway::reqlog::RequestLog;
use aurora_gateway::resolve::Resolver;
use aurora_gateway::snapshot::{SnapshotStore, parse};
use aurora_secrets::{MemoryStore, SecretRef, SecretVault, StoreRegistry};
use aurora_testkit::TestDb;
use base64::Engine;
use bytes::Bytes;
use http::{Request, Response};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::card_lookups::{Src, Static, TOKEN, World, approve, pending};

const ME: &str = "JIRAUSER10100";
const OTHER: &str = "JIRAUSER10101";
const REFUSAL: &str = "only the connected account's own comments can be changed";
/// Text of the app that must never reach the agent in a refusal.
const SECRET_TEXT: &str = "the-comment-text-nobody-may-echo";

/// How the app answers a read of the comment (the account's `me` read is always as `me_key`).
#[derive(Clone)]
enum Answer {
    /// The comment exists on its own issue and `author` wrote it.
    Normal,
    Status(u16),
    Redirect,
    Slow,
    Big,
    NoAuthor,
    NotJson,
    Gzip,
}

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    authorization: Option<String>,
}

struct Upstream {
    me_key: Mutex<String>,
    author: Mutex<String>,
    answer: Mutex<Answer>,
    /// The issue the comment really belongs to.
    issue: Mutex<String>,
    seen: Mutex<Vec<Seen>>,
    /// A write that carries the first credential is answered 401 (the token was replaced).
    reject_old_token: Mutex<bool>,
}

#[derive(Clone, Copy, Debug)]
enum Grant {
    /// A write grant that asks.
    WriteAsk,
    /// "Change without asking".
    WriteAllow,
    /// A custom grant naming the two tools.
    Custom,
    /// A full grant of the connection.
    Full,
    /// No rule names the tools: the workspace blocks by default.
    Blocked,
}

const ALL: [Grant; 4] = [
    Grant::WriteAsk,
    Grant::WriteAllow,
    Grant::Custom,
    Grant::Full,
];

fn snapshot(reread: bool, block_untooled: Value) -> Value {
    let comment_condition = json!({
        "lookups": {
            "comment": {
                "vars": {
                    "issue": {"source": "path", "segment": 5, "pattern": "^[A-Za-z0-9_-]{1,64}$"},
                    "id": {"source": "path", "segment": 7, "pattern": "^[0-9]{1,20}$"}
                },
                "get": "/rest/api/2/issue/{issue}/comment/{id}",
                "take": {"author": "/author/key"}
            },
            "me": {"get": "/rest/api/2/myself", "take": {"key": "/key"}}
        },
        "require": [{"equal": ["comment.author", "me.key"], "refusal": REFUSAL}]
    });
    json!({
        "format": 1, "contract": 1,
        "packages": [{"package_id": "pkg", "version": "1.0.0", "digest": "d", "publisher": "p",
                      "hooks_digest": null, "egress": {}, "context": ["org_id"]}],
        "oauth_clients": [],
        "apps": [{
            "app_id": "jira", "package_id": "pkg", "about": {"id": "jira", "name": "jira"},
            "credentials": [{"name": "tok", "secret": true, "optional": false}],
            "metadata": [],
            "connect": if reread { json!([{"kind": "fields", "id": "pat", "fields": [], "probe": null}]) } else { json!([]) },
            "token": null,
            "tools": {
                "read": {"items": [
                    {"id": "get_myself", "name": "Get the connected user", "host": "127.0.0.1",
                     "path": "/rest/api/2/myself", "methods": ["GET"]},
                    {"id": "get_issue_comment", "name": "Get a comment", "host": "127.0.0.1",
                     "path": "/rest/api/2/issue/*/comment/*", "methods": ["GET"]}
                ]},
                "write": {"items": [
                    {"id": "edit_issue_comment", "name": "Edit your comment", "host": "127.0.0.1",
                     "path": "/rest/api/2/issue/*/comment/*", "number_segments": [7],
                     "methods": ["PUT"], "refuse_query": true,
                     "body_check": {"allow_keys": ["body", "visibility", "properties"]}},
                    {"id": "delete_issue_comment", "name": "Delete your comment", "host": "127.0.0.1",
                     "path": "/rest/api/2/issue/*/comment/*", "number_segments": [7],
                     "methods": ["DELETE"], "refuse_query": true,
                     "body_check": {"refuse_body": true}}
                ]}
            },
            "grants": {"custom_only": false, "block_untooled": block_untooled},
            "approvals": {
                "edit_issue_comment": {"title": "edit your Jira comment", "fields": [
                    {"label": "Issue", "source": "path", "segment": 5},
                    {"label": "Comment", "source": "path", "segment": 7}]},
                "delete_issue_comment": {"title": "delete your Jira comment", "fields": [
                    {"label": "Issue", "source": "path", "segment": 5},
                    {"label": "Comment", "source": "path", "segment": 7}]}
            },
            "conditions": {
                "edit_issue_comment": comment_condition,
                "delete_issue_comment": comment_condition
            },
            "agent": null, "database": null
        }],
        "hosts": [{
            "host": "127.0.0.1", "path_prefix": null, "app_id": "jira", "claim_status": "active",
            "tenant": null, "rewrite_host": null, "inject": [{"bearer": "{credentials.tok}"}],
            "finalize": null, "transform": null, "intercept": null, "passthrough": []
        }],
        "reserved_hosts": []
    })
}

struct Env {
    w: World,
    proxy: SocketAddr,
    up: SocketAddr,
    pool: sqlx::PgPool,
    app: Arc<Upstream>,
    log: Arc<RequestLog>,
    rows: Arc<crate::common::Capture>,
    conn_id: Uuid,
}

impl Env {
    /// The reads the gateway made for a condition: `GET`s of the comment and of `myself`.
    fn reads(&self) -> Vec<Seen> {
        self.app
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.method == "GET")
            .cloned()
            .collect()
    }
    /// What was sent upstream by the agent's request itself.
    fn writes(&self) -> Vec<Seen> {
        self.app
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.method != "GET")
            .cloned()
            .collect()
    }
    /// The connection's token is replaced (the row moves to the next version, another credential).
    async fn replace_token(&self) {
        let r = SecretRef::ext("mem", "c2", None, "1").unwrap().to_column();
        sqlx::query(
            "UPDATE app_connections SET credentials_ref = $1, credentials_version = credentials_version + 1 WHERE id = $2",
        )
        .bind(r)
        .bind(self.conn_id)
        .execute(&self.pool)
        .await
        .unwrap();
    }
    fn clear(&self) {
        self.app.seen.lock().unwrap().clear();
    }
    fn answer(&self, a: Answer) {
        *self.app.answer.lock().unwrap() = a;
    }
    async fn approvals(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM approvals WHERE workspace_id=$1")
            .bind(self.w.ws)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

/// The credential of a turn of a hosted agent: parkable.
struct Hosted {
    w: World,
    conversation: Uuid,
}

#[async_trait]
impl CredentialResolver for Hosted {
    async fn resolve(&self, token: &str) -> Result<Option<RequestIdentity>, ResolveError> {
        Ok((token == TOKEN).then(|| {
            let mut i = crate::common::identity(
                CredentialKind::Context,
                self.w.agent,
                self.w.ws,
                self.w.org,
            );
            i.conversation_id = Some(self.conversation);
            i.turn_id = Some(Uuid::now_v7());
            i
        }))
    }
}

async fn start(pool: sqlx::PgPool, grant: Grant, parking: bool) -> Env {
    start_with(pool, grant, parking, false).await
}

/// `reread`: a pasted token (`fields` method) with its row in the database, as the gateway
/// re-reads it when the app answers 401.
async fn start_with(pool: sqlx::PgPool, grant: Grant, parking: bool, reread: bool) -> Env {
    start_blocking(pool, grant, parking, reread, json!(false)).await
}

/// The same, with the app's `grants.block_untooled` as the manifest writes it (`false`, `true` or
/// `"writes"`).
async fn start_blocking(
    pool: sqlx::PgPool,
    grant: Grant,
    parking: bool,
    reread: bool,
    block_untooled: Value,
) -> Env {
    let w = World {
        org: Uuid::now_v7(),
        ws: Uuid::now_v7(),
        agent: Uuid::now_v7(),
    };
    let mem = Arc::new(MemoryStore::new("mem"));
    mem.preload("c1", None, br#"{"tok":"T0K-secret"}"#);
    // The credential that replaces it (another account's token) for the re-read.
    mem.preload("c2", None, br#"{"tok":"T0K-replaced"}"#);
    mem.allow_reference(w.org, "*");
    let key = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
    let keyring = Arc::new(aurora_crypto::Keyring::parse(&format!("k1:{key}"), "k1").unwrap());
    let mut reg = StoreRegistry::from_config(&SecretsSection::default(), keyring).unwrap();
    reg.register(mem);
    let conn = AppConnectionRow {
        id: Uuid::now_v7(),
        workspace_id: Some(w.ws),
        app_id: "jira".into(),
        label: "jira".into(),
        status: "active".into(),
        credentials_ref: SecretRef::ext("mem", "c1", None, "1").unwrap().to_column(),
        credentials_version: 1,
        credentials_expires_at: None,
        metadata: json!({}),
        tenant_host: None,
        instance_id: None,
        connect_method: reread.then(|| "pat".to_owned()),
        access: "write".into(),
        scopes: Vec::new(),
    };
    if reread {
        sqlx::query(
            "INSERT INTO organizations (id, slug, name, external_id) VALUES ($1,'o','O','ext-42')",
        )
        .bind(w.org)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO workspaces (id, org_id, slug, name) VALUES ($1,$2,'w','W')")
            .bind(w.ws)
            .bind(w.org)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref) VALUES ($1,$2,$3,'jira','pkg','1','L','active',$4)")
            .bind(conn.id)
            .bind(w.org)
            .bind(w.ws)
            .bind(&conn.credentials_ref)
            .execute(&pool)
            .await
            .unwrap();
    }
    let conn_id = conn.id;
    let mut ws = ScopePolicyRows {
        default_action: "block".into(),
        ..ScopePolicyRows::default()
    };
    let tools = json!(["edit_issue_comment", "delete_issue_comment"]);
    let rule = |name: &str, tools: Value, ask: bool| {
        let mut r = json!({"name": name, "enabled": true, "identities": [], "action": "allow",
                           "targets": [{"type": "connection", "id": conn.id, "tools": tools}]});
        if ask {
            r["require_approval"] = json!(true);
        }
        (Uuid::now_v7(), r)
    };
    ws.derived.push(match grant {
        Grant::WriteAsk => rule("w", tools, true),
        Grant::WriteAllow | Grant::Custom => rule("w", tools, false),
        Grant::Full => rule("w", Value::Null, false),
        Grant::Blocked => rule("other", json!(["get_issue_comment"]), false),
    });
    let src = Arc::new(Src {
        ws: Mutex::new(ws),
        conns: vec![conn],
    });
    let app = Arc::new(Upstream {
        me_key: Mutex::new(ME.into()),
        author: Mutex::new(ME.into()),
        answer: Mutex::new(Answer::Normal),
        issue: Mutex::new("TST-1".into()),
        seen: Mutex::default(),
        reject_old_token: Mutex::new(false),
    });
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = l.local_addr().unwrap();
    {
        let app = app.clone();
        tokio::spawn(async move {
            loop {
                let (s, _) = l.accept().await.unwrap();
                let app = app.clone();
                tokio::spawn(async move {
                    let svc = service_fn(move |req: Request<Incoming>| {
                        let app = app.clone();
                        async move {
                            let (parts, body) = req.into_parts();
                            let _ = body.collect().await;
                            app.seen.lock().unwrap().push(Seen {
                                method: parts.method.to_string(),
                                path: parts.uri.path().to_owned(),
                                authorization: parts
                                    .headers
                                    .get("authorization")
                                    .and_then(|v| v.to_str().ok())
                                    .map(str::to_owned),
                            });
                            let path = parts.uri.path().to_owned();
                            let mut r = Response::new(Full::new(Bytes::from("{}")));
                            if parts.method != "GET" {
                                let old = parts
                                    .headers
                                    .get("authorization")
                                    .is_some_and(|v| v == "Bearer T0K-secret");
                                if old && *app.reject_old_token.lock().unwrap() {
                                    *r.status_mut() = http::StatusCode::UNAUTHORIZED;
                                    return Ok(r);
                                }
                                *r.body_mut() = Full::new(Bytes::from("done"));
                                return Ok::<_, Infallible>(r);
                            }
                            if path == "/rest/api/2/myself" {
                                let me = app.me_key.lock().unwrap().clone();
                                *r.body_mut() = Full::new(Bytes::from(
                                    json!({"key": me, "name": "alice"}).to_string(),
                                ));
                                return Ok(r);
                            }
                            let segs: Vec<&str> = path.split('/').collect();
                            let (issue, id) = (segs.get(5).copied(), segs.get(7).copied());
                            let a = app.answer.lock().unwrap().clone();
                            let real = app.issue.lock().unwrap().clone();
                            let author = app.author.lock().unwrap().clone();
                            let ok = issue == Some(real.as_str()) && id == Some("10000");
                            let body = match a {
                                Answer::Normal if ok => json!({
                                    "id": "10000", "body": SECRET_TEXT,
                                    "author": {"name": "someone", "key": author}
                                })
                                .to_string(),
                                Answer::Normal => {
                                    *r.status_mut() = http::StatusCode::NOT_FOUND;
                                    json!({"errorMessages": [SECRET_TEXT]}).to_string()
                                }
                                Answer::Status(c) => {
                                    *r.status_mut() = http::StatusCode::from_u16(c).unwrap();
                                    json!({"errorMessages": [SECRET_TEXT]}).to_string()
                                }
                                Answer::Redirect => {
                                    *r.status_mut() = http::StatusCode::FOUND;
                                    r.headers_mut()
                                        .insert("location", "/elsewhere".parse().unwrap());
                                    String::new()
                                }
                                Answer::Slow => {
                                    tokio::time::sleep(Duration::from_secs(6)).await;
                                    json!({"author": {"key": author}}).to_string()
                                }
                                Answer::Big => format!(
                                    "{{\"author\":{{\"key\":\"{author}\"}},\"pad\":\"{}\"}}",
                                    "x".repeat(70_000)
                                ),
                                Answer::NoAuthor => {
                                    json!({"author": {"name": "someone"}}).to_string()
                                }
                                Answer::NotJson => "<html>nope</html>".into(),
                                Answer::Gzip => {
                                    r.headers_mut()
                                        .insert("content-encoding", "gzip".parse().unwrap());
                                    json!({"author": {"key": author}}).to_string()
                                }
                            };
                            *r.body_mut() = Full::new(Bytes::from(body));
                            Ok(r)
                        }
                    });
                    let _ = auto::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(s), svc)
                        .await;
                });
            }
        });
    }
    let store = SnapshotStore::new();
    store.install(parse("h1", snapshot(reread, block_untooled)).unwrap());
    let llm = Arc::new(
        aurora_llm::ProviderRegistry::from_config(&LlmSection {
            enabled_providers: vec![],
            provider_preference: vec![],
            dev_upstream_overrides: Default::default(),
            endpoints: vec![],
        })
        .unwrap(),
    );
    let resolver = Arc::new(Resolver::new(src.clone(), llm).with_snapshots(store.clone()));
    let plaintext = Arc::new(PlaintextCache::new(Arc::new(SecretVault::new(reg))));
    let (shutdown, rx) = tokio::sync::watch::channel(false);
    std::mem::forget(shutdown);
    let hub = Hub::new();
    tokio::spawn(hub.clone().run(pool.clone(), rx.clone()));
    while !hub.is_connected() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let holds = Arc::new(
        Holds::new(
            pool.clone(),
            hub,
            Uuid::now_v7(),
            Duration::from_secs(60),
            Some(rx),
        )
        .with_park(ParkConfig {
            enabled: parking,
            threshold_secs: 30,
            ..ParkConfig::default()
        }),
    );
    let rows = Arc::new(crate::common::Capture::default());
    let log = RequestLog::new(rows.clone());
    let guard = Arc::new(
        aurora_gateway::guard::Guard::new(&["127.0.0.0/8".to_owned()], Vec::new()).unwrap(),
    );
    let runner = Arc::new(aurora_gateway::lookup::Runner::new(Arc::new(
        aurora_gateway::upstream::Upstream::new(guard, None, None, Duration::from_secs(3)).unwrap(),
    )));
    let handler = Arc::new(
        PolicyHandler::new(PolicyHandlerParts {
            resolver,
            plaintext,
            log: log.clone(),
            external_url: "https://aurora.test/".into(),
            holds: Some(holds),
            touch_pool: reread.then(|| pool.clone()),
        })
        .with_insecure_loopback_injection(true)
        .with_card_lookups(runner),
    );
    let gw = ca::generate("gw").unwrap();
    let creds: Arc<dyn CredentialResolver> = if parking {
        Arc::new(Hosted {
            w,
            conversation: Uuid::now_v7(),
        })
    } else {
        Arc::new(Static(w))
    };
    let (proxy, _) = crate::common::spawn_proxy(&gw, creds, handler, None).await;
    Env {
        w,
        proxy,
        up,
        pool,
        app,
        log,
        rows,
        conn_id,
    }
}

struct Reply {
    status: u16,
    body: String,
}

async fn send(env: &Env, method: &str, path: &str, body: Option<&str>) -> Reply {
    let mut s = crate::common::connect(env.proxy).await;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("agent:{TOKEN}"));
    let (ctype, len) = match body {
        Some(b) => ("Content-Type: application/json\r\n", b.len()),
        None => ("", 0),
    };
    let req = format!(
        "{method} http://{up}{path} HTTP/1.1\r\nHost: {up}\r\nProxy-Authorization: Basic {auth}\r\n{ctype}Content-Length: {len}\r\nConnection: close\r\n\r\n{b}",
        up = env.up,
        b = body.unwrap_or("")
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut out)).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    Reply {
        status: head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        body: body.to_owned(),
    }
}

const COMMENT: &str = "/rest/api/2/issue/TST-1/comment/10000";
const EDIT: &str = r#"{"body":"the corrected text"}"#;

/// The call a tool is: `(method, body)`.
const CALLS: [(&str, Option<&str>); 2] = [("PUT", Some(EDIT)), ("DELETE", None)];

fn refused_by_condition(r: &Reply) {
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(r.body.contains("tool_condition_failed"), "{}", r.body);
    assert!(r.body.contains(REFUSAL), "the package's words: {}", r.body);
    // Nothing the app answered, nor the comment's author, is in what the agent reads.
    assert!(!r.body.contains(SECRET_TEXT), "{}", r.body);
    assert!(!r.body.contains(OTHER), "{}", r.body);
    assert!(!r.body.contains(ME), "{}", r.body);
}

/// Sends the call; for a grant that asks, approves the one approval it holds.
async fn run(env: &Arc<Env>, grant: Grant, method: &str, body: Option<&str>) -> Reply {
    if !matches!(grant, Grant::WriteAsk) {
        return send(env, method, COMMENT, body).await;
    }
    let (e2, m, b) = (env.clone(), method.to_owned(), body.map(str::to_owned));
    let t = tokio::spawn(async move { send(&e2, &m, COMMENT, b.as_deref()).await });
    let id = pending(&env.pool, env.w.ws, &[]).await;
    approve(&env.pool, id, env.w.ws).await;
    t.await.unwrap()
}

#[tokio::test]
async fn an_own_comment_is_passed_under_every_grant() {
    let db = TestDb::new().await;
    for grant in ALL {
        for (method, body) in CALLS {
            let env = Arc::new(start(db.pool().clone(), grant, false).await);
            let r = run(&env, grant, method, body).await;
            assert_eq!(r.status, 200, "{grant:?} {method}: {}", r.body);
            let w = env.writes();
            assert_eq!(w.len(), 1, "{grant:?} {method}: sent once: {w:?}");
            assert_eq!(w[0].method, method);
            assert_eq!(w[0].path, COMMENT);
            assert_eq!(w[0].authorization.as_deref(), Some("Bearer T0K-secret"));
            // The reads: the comment through the issue the request names, and the account, each
            // with the connection's own credential; again at release when somebody was asked.
            let reads = env.reads();
            let per_pass = 2;
            let passes = if matches!(grant, Grant::WriteAsk) {
                2
            } else {
                1
            };
            assert_eq!(
                reads.len(),
                per_pass * passes,
                "{grant:?} {method}: {reads:?}"
            );
            for p in [
                "/rest/api/2/issue/TST-1/comment/10000",
                "/rest/api/2/myself",
            ] {
                assert_eq!(
                    reads.iter().filter(|s| s.path == p).count(),
                    passes,
                    "{grant:?} {method} {p}"
                );
            }
            assert!(
                reads
                    .iter()
                    .all(|s| s.authorization.as_deref() == Some("Bearer T0K-secret"))
            );
        }
    }
}

#[tokio::test]
async fn another_authors_comment_is_refused_under_every_grant_and_nothing_is_sent() {
    let db = TestDb::new().await;
    for grant in ALL {
        for (method, body) in CALLS {
            let env = Arc::new(start(db.pool().clone(), grant, false).await);
            *env.app.author.lock().unwrap() = OTHER.into();
            let r = send(&env, method, COMMENT, body).await;
            refused_by_condition(&r);
            assert!(
                env.writes().is_empty(),
                "{grant:?} {method}: {:?}",
                env.writes()
            );
            assert_eq!(env.reads().len(), 2, "{grant:?} {method}");
            // Nobody was asked.
            assert_eq!(env.approvals().await, 0, "{grant:?} {method}");
        }
    }
}

#[tokio::test]
async fn the_refusal_is_in_the_request_log_with_the_reads_behind_it() {
    let db = TestDb::new().await;
    let env = start(db.pool().clone(), Grant::Full, false).await;
    *env.app.author.lock().unwrap() = OTHER.into();
    let r = send(&env, "PUT", COMMENT, Some(EDIT)).await;
    refused_by_condition(&r);
    env.log.flush().await;
    let rows = env.rows.0.lock().unwrap().clone();
    let refused: Vec<_> = rows
        .iter()
        .filter(|r| r.error_code.as_deref() == Some("tool_condition_failed"))
        .collect();
    assert_eq!(refused.len(), 1, "{rows:#?}");
    assert_eq!(refused[0].decision, "blocked");
    assert_eq!(refused[0].status, 403);
    assert_eq!(refused[0].tool_id.as_deref(), Some("edit_issue_comment"));
    let reads: Vec<_> = rows
        .iter()
        .filter_map(|r| r.tool_id.as_deref())
        .filter(|t| t.starts_with("condition:"))
        .collect();
    assert_eq!(reads.len(), 2, "{rows:#?}");
    assert!(reads.contains(&"condition:comment") && reads.contains(&"condition:me"));
    // A condition's read is not a card's.
    assert!(rows.iter().all(|r| {
        !r.tool_id
            .as_deref()
            .is_some_and(|t| t.starts_with("lookup:"))
    }));
}

#[tokio::test]
async fn each_read_that_fails_refuses_the_request_and_nothing_is_sent() {
    let db = TestDb::new().await;
    for (name, answer) in [
        ("a 404", Answer::Status(404)),
        ("a 500", Answer::Status(500)),
        ("a redirect", Answer::Redirect),
        ("too large", Answer::Big),
        ("no author key", Answer::NoAuthor),
        ("not JSON", Answer::NotJson),
        ("compressed", Answer::Gzip),
        ("too slow", Answer::Slow),
    ] {
        // The most open grant: if anything could let a request through, this one would.
        let env = start(db.pool().clone(), Grant::Full, false).await;
        env.answer(answer);
        let r = send(&env, "PUT", COMMENT, Some(EDIT)).await;
        refused_by_condition(&r);
        assert!(r.body.contains("not verified"), "{name}: {}", r.body);
        assert!(env.writes().is_empty(), "{name}: {:?}", env.writes());
        assert!(
            env.reads().iter().all(|s| s.path != "/elsewhere"),
            "{name}: a redirect was followed"
        );
    }
}

#[tokio::test]
async fn the_account_that_cannot_be_read_refuses_the_request() {
    let db = TestDb::new().await;
    let env = start(db.pool().clone(), Grant::Full, false).await;
    // The account's key is no text: the reading is not verified, never equal to an absent author.
    *env.app.me_key.lock().unwrap() = String::new();
    *env.app.author.lock().unwrap() = String::new();
    env.answer(Answer::NoAuthor);
    let r = send(&env, "DELETE", COMMENT, None).await;
    refused_by_condition(&r);
    assert!(env.writes().is_empty());
}

#[tokio::test]
async fn a_value_outside_its_pattern_reads_nothing_and_sends_nothing() {
    let db = TestDb::new().await;
    let env = start(db.pool().clone(), Grant::Full, false).await;
    for path in [
        "/rest/api/2/issue/TST-1;x=1/comment/10000",
        "/rest/api/2/issue/TST%2D1;x=1/comment/10000",
        "/rest/api/2/issue/TST-1,2/comment/10000",
    ] {
        let r = send(&env, "PUT", path, Some(EDIT)).await;
        refused_by_condition(&r);
        assert!(r.body.contains("not verified"), "{path}: {}", r.body);
    }
    // Neither the comment nor even the account was read, and nothing was sent.
    assert!(env.writes().is_empty(), "{:?}", env.writes());
    assert!(
        env.reads().iter().all(|s| s.path == "/rest/api/2/myself"),
        "{:?}",
        env.reads()
    );
}

#[tokio::test]
async fn a_comment_of_another_issue_is_read_through_the_issue_the_request_names() {
    let db = TestDb::new().await;
    let env = start(db.pool().clone(), Grant::Full, false).await;
    // The comment is mine, but on OTH-1; the request names TST-1, where Jira answers 404.
    *env.app.issue.lock().unwrap() = "OTH-1".into();
    let r = send(&env, "PUT", COMMENT, Some(EDIT)).await;
    refused_by_condition(&r);
    assert!(
        env.reads()
            .iter()
            .any(|s| s.path == "/rest/api/2/issue/TST-1/comment/10000")
    );
    assert!(env.writes().is_empty());
    // Named through its own issue it passes.
    let r = send(
        &env,
        "PUT",
        "/rest/api/2/issue/OTH-1/comment/10000",
        Some(EDIT),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn the_condition_runs_after_the_request_checks_and_asks_nothing_when_they_fail() {
    let db = TestDb::new().await;
    let env = start(db.pool().clone(), Grant::Full, false).await;
    // A query string and a body key the tool does not send: refused by their own checks first,
    // before anything is read.
    let r = send(
        &env,
        "PUT",
        &format!("{COMMENT}?notifyUsers=false"),
        Some(EDIT),
    )
    .await;
    assert!(r.body.contains("tool_query_refused"), "{}", r.body);
    let r = send(
        &env,
        "PUT",
        COMMENT,
        Some(r#"{"body":"x","author":{"name":"bob"}}"#),
    )
    .await;
    assert!(r.body.contains("tool_body_refused"), "{}", r.body);
    assert!(env.reads().is_empty(), "{:?}", env.reads());
    assert!(env.writes().is_empty());
}

#[tokio::test]
async fn a_held_approval_is_checked_again_at_release_against_the_account_it_has_now() {
    let db = TestDb::new().await;
    let env = Arc::new(start(db.pool().clone(), Grant::WriteAsk, false).await);
    let e2 = env.clone();
    let t = tokio::spawn(async move { send(&e2, "PUT", COMMENT, Some(EDIT)).await });
    let id = pending(&env.pool, env.w.ws, &[]).await;
    assert_eq!(env.reads().len(), 2, "checked before anybody was asked");
    // The credential is replaced while the approval waits: the connection is now another account.
    *env.app.me_key.lock().unwrap() = OTHER.into();
    approve(&env.pool, id, env.w.ws).await;
    let r = t.await.unwrap();
    refused_by_condition(&r);
    assert!(env.writes().is_empty(), "{:?}", env.writes());
    assert_eq!(env.reads().len(), 4, "read again at release");
}

#[tokio::test]
async fn a_parked_approval_is_checked_again_when_it_is_used_and_a_refusal_keeps_it() {
    let db = TestDb::new().await;
    let env = start(db.pool().clone(), Grant::WriteAsk, true).await;
    let r = send(&env, "PUT", COMMENT, Some(EDIT)).await;
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["error"]["code"], "approval_parked", "{}", r.body);
    let id: Uuid = v["error"]["details"]["approval_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(env.reads().len(), 2, "checked when received");
    crate::approval_park::approve_ready(&env.pool, id, 600).await;
    // Approved, but the connection is another account by now: the repeat is refused, nothing sent.
    *env.app.me_key.lock().unwrap() = OTHER.into();
    let r = send(&env, "PUT", COMMENT, Some(EDIT)).await;
    refused_by_condition(&r);
    assert!(env.writes().is_empty());
    // The refusal did not use up the approval: with the account right again it goes through once.
    *env.app.me_key.lock().unwrap() = ME.into();
    let r = send(&env, "PUT", COMMENT, Some(EDIT)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(env.writes().len(), 1);
}

#[tokio::test]
async fn a_tool_without_a_condition_makes_no_condition_read() {
    let db = TestDb::new().await;
    let env = start(db.pool().clone(), Grant::Full, false).await;
    // The read tool of the same address has none: nothing but the request itself reaches the app.
    let r = send(&env, "GET", COMMENT, None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(env.reads().len(), 1, "only the agent's own read");
    env.clear();
}

#[tokio::test]
async fn a_blocked_agent_reads_nothing_and_learns_nothing() {
    let db = TestDb::new().await;
    let env = start(db.pool().clone(), Grant::Blocked, false).await;
    // The comment exists and is another account's: the answer must not say so.
    *env.app.author.lock().unwrap() = OTHER.into();
    for (method, body) in CALLS {
        let r = send(&env, method, COMMENT, body).await;
        assert_eq!(r.status, 403, "{}", r.body);
        assert!(!r.body.contains("tool_condition_failed"), "{}", r.body);
        assert!(!r.body.contains(REFUSAL), "{}", r.body);
    }
    // And the same for a comment that does not exist: the same answer, no read at all.
    let r = send(
        &env,
        "PUT",
        "/rest/api/2/issue/NOPE-1/comment/99",
        Some(EDIT),
    )
    .await;
    assert!(!r.body.contains("tool_condition_failed"), "{}", r.body);
    assert!(env.reads().is_empty(), "{:?}", env.reads());
    assert!(env.writes().is_empty());
    assert_eq!(env.approvals().await, 0);
}

#[tokio::test]
async fn a_condition_still_runs_for_every_grant_that_allows_or_asks() {
    // The same request under the grants that allow or ask is read (and refused for another's comment).
    let db = TestDb::new().await;
    for grant in ALL {
        let env = start(db.pool().clone(), grant, false).await;
        *env.app.author.lock().unwrap() = OTHER.into();
        let r = send(&env, "PUT", COMMENT, Some(EDIT)).await;
        refused_by_condition(&r);
        assert_eq!(env.reads().len(), 2, "{grant:?}");
    }
}

#[tokio::test]
async fn a_write_refused_with_a_replaced_token_is_not_sent_again_without_a_condition_for_the_new_account()
 {
    let db = TestDb::new().await;
    let env = start_with(db.pool().clone(), Grant::Full, false, true).await;
    *env.app.reject_old_token.lock().unwrap() = true;
    // Account A wrote the comment and passes; the app answers 401 to the write; by then the
    // token is another account's.
    env.replace_token().await;
    let r = send(&env, "PUT", COMMENT, Some(EDIT)).await;
    assert_eq!(r.status, 401, "{}", r.body);
    let w = env.writes();
    assert_eq!(
        w.len(),
        1,
        "sent once, never again with the new token: {w:?}"
    );
    assert_eq!(w[0].authorization.as_deref(), Some("Bearer T0K-secret"));
    assert_eq!(
        env.reads().len(),
        2,
        "the condition was judged once, for the first account"
    );
}

#[tokio::test]
async fn a_tool_without_a_condition_is_still_sent_again_with_the_replaced_token() {
    // The control: the stale-token retry exists and works for a request with no condition.
    let db = TestDb::new().await;
    let env = start_with(db.pool().clone(), Grant::Full, false, true).await;
    *env.app.reject_old_token.lock().unwrap() = true;
    env.replace_token().await;
    // A write of a tool of the same app that has no condition: the issue's own comment add.
    let r = send(
        &env,
        "POST",
        "/rest/api/2/issue/TST-1/comment",
        Some(r#"{"body":"x"}"#),
    )
    .await;
    let _ = r;
    let w = env.writes();
    assert_eq!(w.len(), 2, "{w:?}");
    assert_eq!(w[1].authorization.as_deref(), Some("Bearer T0K-replaced"));
}

// ---- FIX-382 (D-602, C-1283, SEC-210): `grants.block_untooled: writes` ----

/// Requests of the app's host that no tool of the snapshot takes, one per method that changes
/// something (and a read made with `POST`).
const UNTOOLED_WRITES: [(&str, &str, Option<&str>); 5] = [
    (
        "PUT",
        "/rest/api/2/issue/TST-1/assignee",
        Some(r#"{"name":"x"}"#),
    ),
    ("DELETE", "/rest/api/2/issue/TST-1/watchers", None),
    (
        "POST",
        "/rest/api/2/search",
        Some(r#"{"jql":"project = TST"}"#),
    ),
    ("PATCH", "/rest/api/2/issue/TST-1", Some(r#"{"x":1}"#)),
    ("PUT", "/rest/api/2/comment/10000/properties/x", Some("{}")),
];

fn refused_untooled(r: &Reply) {
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(r.body.contains("app_untooled_blocked"), "{}", r.body);
}

#[tokio::test]
async fn writes_refuses_an_untooled_change_under_every_grant_and_sends_nothing() {
    let db = TestDb::new().await;
    for grant in ALL {
        let env = start_blocking(db.pool().clone(), grant, false, false, json!("writes")).await;
        for (method, path, body) in UNTOOLED_WRITES {
            let r = send(&env, method, path, body).await;
            refused_untooled(&r);
            assert!(
                r.body.to_lowercase().contains(&method.to_lowercase()),
                "the refusal names the method: {}",
                r.body
            );
        }
        assert!(
            env.app.seen.lock().unwrap().is_empty(),
            "{grant:?}: nothing reached the app: {:?}",
            env.app.seen.lock().unwrap()
        );
        assert_eq!(env.approvals().await, 0, "{grant:?}: nobody was asked");
    }
}

#[tokio::test]
async fn writes_sends_an_untooled_read_under_full_only() {
    let db = TestDb::new().await;
    let env = start_blocking(
        db.pool().clone(),
        Grant::Full,
        false,
        false,
        json!("writes"),
    )
    .await;
    for method in ["GET", "HEAD", "OPTIONS"] {
        let r = send(&env, method, "/rest/api/2/serverInfo", None).await;
        // (The scripted app answers an address it does not know with 404: it was sent.)
        assert_ne!(r.status, 403, "{method}: {}", r.body);
        assert!(!r.body.contains("app_untooled_blocked"), "{}", r.body);
    }
    assert_eq!(env.app.seen.lock().unwrap().len(), 3);
    // Under a grant that is not `full` the untooled read keeps today's rule: no rule allows it.
    let env = start_blocking(
        db.pool().clone(),
        Grant::Custom,
        false,
        false,
        json!("writes"),
    )
    .await;
    let r = send(&env, "GET", "/rest/api/2/serverInfo", None).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(env.app.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn writes_leaves_a_tooled_write_alone() {
    let db = TestDb::new().await;
    for grant in ALL {
        let env = start_blocking(db.pool().clone(), grant, false, false, json!("writes")).await;
        let env = Arc::new(env);
        let r = run(&env, grant, "PUT", Some(EDIT)).await;
        assert_eq!(r.status, 200, "{grant:?}: {}", r.body);
        assert_eq!(env.writes().len(), 1, "{grant:?}");
    }
}

#[tokio::test]
async fn writes_ignores_a_method_override_header_the_request_line_decides() {
    // The gateway refuses a method override header on every request, and the method it decides
    // on is the request line's, so a `POST` that says "GET" is neither sent nor read as a read.
    let db = TestDb::new().await;
    let env = start_blocking(
        db.pool().clone(),
        Grant::Full,
        false,
        false,
        json!("writes"),
    )
    .await;
    let mut s = crate::common::connect(env.proxy).await;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("agent:{TOKEN}"));
    let req = format!(
        "POST http://{up}/rest/api/2/issue/TST-1/assignee HTTP/1.1\r\nHost: {up}\r\nProxy-Authorization: Basic {auth}\r\nX-HTTP-Method-Override: GET\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        up = env.up
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut out)).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(text.contains("method_override_refused"), "{text}");
    assert!(env.app.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn true_still_refuses_an_untooled_read_and_false_still_sends_an_untooled_change() {
    let db = TestDb::new().await;
    let env = start_blocking(db.pool().clone(), Grant::Full, false, false, json!(true)).await;
    refused_untooled(&send(&env, "GET", "/rest/api/2/serverInfo", None).await);
    refused_untooled(&send(&env, "PUT", "/rest/api/2/issue/TST-1/assignee", Some("{}")).await);
    assert!(env.app.seen.lock().unwrap().is_empty());
    let env = start_blocking(db.pool().clone(), Grant::Full, false, false, json!(false)).await;
    let r = send(&env, "PUT", "/rest/api/2/issue/TST-1/assignee", Some("{}")).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(env.writes().len(), 1);
}
