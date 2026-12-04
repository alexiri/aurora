#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! P6-CARD-1: the reads behind an approval card, against a real database and a scripted app.
//! What the card shows for a verified read and for each way a read fails, the request the
//! gateway makes (the connection's credential, nothing of the agent's), `lookup_required`, the
//! re-read at release, and the requests that must make no read at all.

use async_trait::async_trait;
use aurora_config::{LlmSection, SecretsSection};
use aurora_db::repo::gateway::{AppConnectionRow, ScopePolicyRows, SecretMetaRow};
use aurora_gateway::auth::{CredentialKind, CredentialResolver, RequestIdentity, ResolveError};
use aurora_gateway::ca;
use aurora_gateway::decide::{PolicyHandler, PolicyHandlerParts};
use aurora_gateway::hold::Holds;
use aurora_gateway::invalidation::Hub;
use aurora_gateway::park::ParkConfig;
use aurora_gateway::plaintext::PlaintextCache;
use aurora_gateway::reqlog::RequestLog;
use aurora_gateway::resolve::{PolicySource, Resolver};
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

pub(crate) const TOKEN: &str = "aug_good";

#[derive(Clone, Copy)]
pub(crate) struct World {
    pub(crate) org: Uuid,
    pub(crate) ws: Uuid,
    pub(crate) agent: Uuid,
}

pub(crate) struct Static(pub(crate) World);

#[async_trait]
impl CredentialResolver for Static {
    async fn resolve(&self, token: &str) -> Result<Option<RequestIdentity>, ResolveError> {
        if token != TOKEN {
            return Ok(None);
        }
        let w = self.0;
        Ok(Some(crate::common::identity(
            CredentialKind::Agent,
            w.agent,
            w.ws,
            w.org,
        )))
    }
}

pub(crate) struct Src {
    pub(crate) ws: Mutex<ScopePolicyRows>,
    pub(crate) conns: Vec<AppConnectionRow>,
}

#[async_trait]
impl PolicySource for Src {
    async fn scope_policy(&self, _o: Uuid, ws: Option<Uuid>) -> Result<ScopePolicyRows, String> {
        Ok(if ws.is_some() {
            self.ws.lock().unwrap().clone()
        } else {
            ScopePolicyRows::default()
        })
    }
    async fn secrets(&self, _o: Uuid, _w: Uuid) -> Result<Vec<SecretMetaRow>, String> {
        Ok(vec![])
    }
    async fn slugs(&self, _w: Uuid) -> Result<Option<(String, String)>, String> {
        Ok(Some(("acme".into(), "main".into())))
    }
    async fn connections(
        &self,
        _o: Uuid,
        _w: Uuid,
        app_ids: &[String],
    ) -> Result<Vec<AppConnectionRow>, String> {
        Ok(self
            .conns
            .iter()
            .filter(|c| app_ids.contains(&c.app_id))
            .cloned()
            .collect())
    }
    async fn app_availability(&self, _o: Uuid, _w: Uuid) -> Result<(bool, Vec<String>), String> {
        Ok((false, vec![]))
    }
}

/// How the app answers a `GET` of a booking.
#[derive(Clone)]
struct Script {
    status: u16,
    body: String,
    delay: Duration,
    location: Option<String>,
    content_encoding: Option<String>,
    /// (P6-CARD-3) The answer to `page=N`; a page past the last is an empty list. Empty: every
    /// request gets `body`.
    pages: Vec<String>,
}

impl Script {
    fn body_for(&self, uri: &http::Uri) -> String {
        if self.pages.is_empty() {
            return self.body.clone();
        }
        let n: usize = uri
            .query()
            .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("page=")))
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        self.pages
            .get(n - 1)
            .cloned()
            .unwrap_or_else(|| "[]".to_owned())
    }
}

fn booking(room: &str) -> Script {
    Script {
        status: 200,
        body: json!({ "room": { "full_name": room }, "start_dt": "2026-12-03T10:00" }).to_string(),
        delay: Duration::ZERO,
        location: None,
        content_encoding: None,
        pages: Vec::new(),
    }
}

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}

impl Seen {
    fn header(&self, n: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.as_str())
    }
}

fn snapshot(lookup_required: bool) -> Value {
    json!({
        "format": 1, "contract": 1,
        "packages": [{"package_id": "pkg", "version": "1.0.0", "digest": "d", "publisher": "p",
                      "hooks_digest": null, "egress": {}, "context": ["org_id"]}],
        "oauth_clients": [],
        "apps": [{
            "app_id": "rooms", "package_id": "pkg", "about": {"id": "rooms", "name": "rooms"},
            "credentials": [{"name": "tok", "secret": true, "optional": false}],
            "metadata": [], "connect": [], "token": null,
            "tools": {
                "read": {"items": [
                    {"id": "get_booking", "name": "Get a booking", "host": "127.0.0.1",
                     "path": "/rooms/api/bookings/*", "methods": ["GET"]}
                ]},
                "write": {"items": [
                    {"id": "cancel_booking", "name": "Cancel a booking", "host": "127.0.0.1",
                     "path": "/rooms/api/bookings/*/cancel", "methods": ["POST"]}
                ]}
            },
            "grants": {"custom_only": false, "block_untooled": false},
            "approvals": {"cancel_booking": {
                "title": "Cancel a booking",
                "fields": [
                    {"label": "Room", "source": "lookup", "lookup": "booking", "take": "room"},
                    {"label": "Starts", "source": "lookup", "lookup": "booking", "take": "start"},
                    {"label": "Booking", "source": "path", "segment": 4}
                ],
                "lookups": {"booking": {
                    "vars": {"id": {"source": "path", "segment": 4, "pattern": "^[0-9]{1,12}$"}},
                    "get": "/rooms/api/bookings/{id}",
                    "take": {"room": "/room/full_name", "start": "/start_dt"}
                }},
                "lookup_required": lookup_required
            }},
            "agent": null, "database": null
        }],
        "hosts": [{
            "host": "127.0.0.1", "path_prefix": null, "app_id": "rooms", "claim_status": "active",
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
    script: Arc<Mutex<Script>>,
    seen: Arc<Mutex<Vec<Seen>>>,
    log: Arc<RequestLog>,
    rows: Arc<crate::common::Capture>,
    ws_policy: Arc<Src>,
}

impl Env {
    fn lookups(&self) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.method == "GET")
            .cloned()
            .collect()
    }
    fn executed(&self) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.method == "POST")
            .cloned()
            .collect()
    }
    fn answer(&self, s: Script) {
        *self.script.lock().unwrap() = s;
    }
}

pub(crate) fn derived(name: &str, conn: Uuid, tool: &str, ask: bool) -> (Uuid, Value) {
    let mut r = json!({"name": name, "enabled": true, "identities": [], "action": "allow",
                       "targets": [{"type": "connection", "id": conn, "tools": [tool]}]});
    if ask {
        r["require_approval"] = json!(true);
    }
    (Uuid::now_v7(), r)
}

async fn start(pool: sqlx::PgPool, lookup_required: bool, grant_cancel: bool) -> Env {
    start_with(pool, snapshot(lookup_required), grant_cancel).await
}

async fn start_with(pool: sqlx::PgPool, snap: Value, grant_cancel: bool) -> Env {
    start_as(pool, snap, grant_cancel, false).await
}

/// A hosted agent's turn in a conversation, with parking on: a long approval is parked.
async fn start_parking(pool: sqlx::PgPool, snap: Value) -> Env {
    start_as(pool, snap, true, true).await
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

async fn start_as(pool: sqlx::PgPool, snap: Value, grant_cancel: bool, parking: bool) -> Env {
    let w = World {
        org: Uuid::now_v7(),
        ws: Uuid::now_v7(),
        agent: Uuid::now_v7(),
    };
    let mem = Arc::new(MemoryStore::new("mem"));
    mem.preload("c1", None, br#"{"tok":"T0K-secret"}"#);
    mem.allow_reference(w.org, "*");
    let key = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
    let keyring = Arc::new(aurora_crypto::Keyring::parse(&format!("k1:{key}"), "k1").unwrap());
    let mut reg = StoreRegistry::from_config(&SecretsSection::default(), keyring).unwrap();
    reg.register(mem);
    let conn = AppConnectionRow {
        id: Uuid::now_v7(),
        workspace_id: Some(w.ws),
        app_id: "rooms".into(),
        label: "rooms".into(),
        status: "active".into(),
        credentials_ref: SecretRef::ext("mem", "c1", None, "1").unwrap().to_column(),
        credentials_version: 1,
        credentials_expires_at: None,
        metadata: json!({}),
        tenant_host: None,
        instance_id: None,
        connect_method: None,
        access: "write".into(),
        scopes: Vec::new(),
    };
    let mut ws = ScopePolicyRows {
        default_action: "block".into(),
        ..ScopePolicyRows::default()
    };
    // The agent may read bookings itself; cancelling asks (when the grant exists at all).
    ws.derived
        .push(derived("d1", conn.id, "get_booking", false));
    if grant_cancel {
        ws.derived
            .push(derived("d2", conn.id, "cancel_booking", true));
    }
    let src = Arc::new(Src {
        ws: Mutex::new(ws),
        conns: vec![conn],
    });
    let script = Arc::new(Mutex::new(booking("Room 31/3-004")));
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = l.local_addr().unwrap();
    {
        let (script, seen) = (script.clone(), seen.clone());
        tokio::spawn(async move {
            loop {
                let (s, _) = l.accept().await.unwrap();
                let (script, seen) = (script.clone(), seen.clone());
                tokio::spawn(async move {
                    let svc = service_fn(move |req: Request<Incoming>| {
                        let (script, seen) = (script.clone(), seen.clone());
                        async move {
                            let (parts, body) = req.into_parts();
                            let _ = body.collect().await;
                            seen.lock().unwrap().push(Seen {
                                method: parts.method.to_string(),
                                path: parts.uri.to_string(),
                                headers: parts
                                    .headers
                                    .iter()
                                    .map(|(k, v)| {
                                        (k.to_string(), v.to_str().unwrap_or("?").to_owned())
                                    })
                                    .collect(),
                            });
                            if parts.method != "GET" {
                                return Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(
                                    "done",
                                ))));
                            }
                            let sc = script.lock().unwrap().clone();
                            tokio::time::sleep(sc.delay).await;
                            let mut r =
                                Response::new(Full::new(Bytes::from(sc.body_for(&parts.uri))));
                            *r.status_mut() = http::StatusCode::from_u16(sc.status).unwrap();
                            if let Some(loc) = &sc.location {
                                r.headers_mut().insert("location", loc.parse().unwrap());
                            }
                            if let Some(enc) = &sc.content_encoding {
                                r.headers_mut()
                                    .insert("content-encoding", enc.parse().unwrap());
                            }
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
    store.install(parse("h1", snap).unwrap());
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
            touch_pool: None,
        })
        .with_insecure_loopback_injection(true)
        .with_card_lookups(runner),
    );
    let gw = ca::generate("gw").unwrap();
    let resolver: Arc<dyn CredentialResolver> = if parking {
        Arc::new(Hosted {
            w,
            conversation: Uuid::now_v7(),
        })
    } else {
        Arc::new(Static(w))
    };
    let (proxy, _) = crate::common::spawn_proxy(&gw, resolver, handler, None).await;
    Env {
        w,
        proxy,
        up,
        pool,
        script,
        seen,
        log,
        rows,
        ws_policy: src,
    }
}

struct Reply {
    status: u16,
    body: String,
}

async fn send(env: &Env, method: &str, path: &str, extra: &str) -> Reply {
    let mut s = crate::common::connect(env.proxy).await;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("agent:{TOKEN}"));
    let req = format!(
        "{method} http://{up}{path} HTTP/1.1\r\nHost: {up}\r\nProxy-Authorization: Basic {auth}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n",
        up = env.up
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut out)).await;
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

/// The id of a pending approval of `ws`, polled with a deadline; `not` is skipped.
pub(crate) async fn pending(pool: &sqlx::PgPool, ws: Uuid, not: &[Uuid]) -> Uuid {
    for _ in 0..300 {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM approvals WHERE workspace_id=$1 AND status='pending'",
        )
        .bind(ws)
        .fetch_all(pool)
        .await
        .unwrap();
        if let Some(id) = ids.into_iter().find(|i| !not.contains(i)) {
            return id;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no pending approval");
}

pub(crate) async fn approve(pool: &sqlx::PgPool, id: Uuid, ws: Uuid) {
    sqlx::query(
        "UPDATE approvals SET status='approved', decided_at=now() WHERE id=$1 AND status='pending'",
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("SELECT pg_notify('aurora_approval', $1)")
        .bind(json!({"id": id, "workspace_id": ws, "event": "decided"}).to_string())
        .execute(pool)
        .await
        .unwrap();
}

pub(crate) async fn card(pool: &sqlx::PgPool, id: Uuid) -> Vec<(String, String)> {
    let v: Value = sqlx::query_scalar("SELECT summary FROM approvals WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    v["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["label"].as_str().unwrap().to_owned(),
                f["value"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

pub(crate) fn get<'a>(c: &'a [(String, String)], l: &str) -> Option<&'a str> {
    c.iter().find(|(k, _)| k == l).map(|(_, v)| v.as_str())
}

const CANCEL: &str = "/rooms/api/bookings/42/cancel";

/// Holds a cancel, returns (approval id, card, the pending request's task).
async fn hold(env: &Arc<Env>) -> (Uuid, Vec<(String, String)>, tokio::task::JoinHandle<Reply>) {
    let e2 = env.clone();
    let t = tokio::spawn(async move {
        send(
            &e2,
            "POST",
            CANCEL,
            "X-Agent-Note: hello-from-the-agent\r\n",
        )
        .await
    });
    let id = pending(&env.pool, env.w.ws, &[]).await;
    let c = card(&env.pool, id).await;
    (id, c, t)
}

#[tokio::test]
async fn the_card_names_what_the_request_points_at_and_the_read_is_the_connections_own() {
    let db = TestDb::new().await;
    let env = Arc::new(start(db.pool().clone(), false, true).await);
    let (id, c, t) = hold(&env).await;
    assert_eq!(get(&c, "Room"), Some("Room 31/3-004"), "{c:?}");
    assert_eq!(get(&c, "Starts"), Some("2026-12-03T10:00"));
    assert_eq!(get(&c, "Booking"), Some("42"));
    assert!(get(&c, "Warning").is_none());
    // One read, on the same host, a GET, with the connection's credential, and nothing of the
    // agent's request (not its headers, not its proxy credential).
    let l = env.lookups();
    assert_eq!(l.len(), 1, "{l:?}");
    assert_eq!(l[0].path, "/rooms/api/bookings/42");
    assert_eq!(l[0].header("authorization"), Some("Bearer T0K-secret"));
    assert_eq!(l[0].header("x-agent-note"), None, "{:?}", l[0].headers);
    assert_eq!(l[0].header("proxy-authorization"), None);
    assert_eq!(l[0].header("accept"), Some("application/json"));
    assert!(
        env.executed().is_empty(),
        "nothing executed before approval"
    );
    // The credential is nowhere in what was stored.
    let stored: String = sqlx::query_scalar("SELECT summary::text FROM approvals WHERE id=$1")
        .bind(id)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert!(!stored.contains("T0K-secret"));
    // Unchanged at release: read again, executed once, no second approval.
    approve(&env.pool, id, env.w.ws).await;
    let r = t.await.unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(env.executed().len(), 1);
    assert_eq!(
        env.lookups().len(),
        2,
        "read at the hold and again at release"
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM approvals WHERE workspace_id=$1")
        .bind(env.w.ws)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn each_failure_is_stated_and_the_request_can_still_be_approved() {
    let db = TestDb::new().await;
    let env = Arc::new(start(db.pool().clone(), false, true).await);
    let big = Script {
        body: format!("{{\"pad\":\"{}\"}}", "x".repeat(70_000)),
        ..booking("x")
    };
    let cases: Vec<(&str, Script, &str)> = vec![
        (
            "an error status",
            Script {
                status: 500,
                ..booking("x")
            },
            "not verified: the app answered with an error",
        ),
        (
            "a redirect is not followed",
            Script {
                status: 302,
                location: Some("/elsewhere".into()),
                ..booking("x")
            },
            "not verified: the app answered with an error",
        ),
        (
            "not JSON",
            Script {
                body: "<html>nope</html>".into(),
                ..booking("x")
            },
            "not verified: could not be read",
        ),
        (
            "the value is missing",
            Script {
                body: json!({"start_dt": "2026-12-03"}).to_string(),
                ..booking("x")
            },
            "not verified: the answer did not contain the value",
        ),
        ("too large", big, "not verified: the answer was too large"),
        (
            "compressed",
            Script {
                content_encoding: Some("gzip".into()),
                ..booking("x")
            },
            "not verified: could not be read",
        ),
        (
            "too slow",
            Script {
                delay: Duration::from_secs(6),
                ..booking("x")
            },
            "not verified: timed out",
        ),
    ];
    for (name, script, want) in cases {
        env.answer(script);
        let before = env.lookups().len();
        let (id, c, t) = hold(&env).await;
        assert_eq!(get(&c, "Room"), Some(want), "{name}: {c:?}");
        assert_eq!(c[0].0, "Warning", "{name}: the warning comes first");
        // the id stays on its own row and is not put in the name's place
        assert_eq!(get(&c, "Booking"), Some("42"));
        let after = env.lookups();
        assert_eq!(after.len() - before, 1, "{name}: exactly one read");
        if name.starts_with("a redirect") {
            assert!(
                after.iter().all(|s| s.path != "/elsewhere"),
                "the redirect was followed"
            );
        }
        // Not verified is still approvable; at release the same state is not a change.
        env.answer(Script {
            status: 500,
            ..booking("x")
        });
        approve(&env.pool, id, env.w.ws).await;
        let r = t.await.unwrap();
        assert_eq!(r.status, 200, "{name}: {}", r.body);
    }
    assert_eq!(env.executed().len(), 7);
}

#[tokio::test]
async fn lookup_required_refuses_instead_of_asking() {
    let db = TestDb::new().await;
    let env = Arc::new(start(db.pool().clone(), true, true).await);
    env.answer(Script {
        status: 500,
        ..booking("x")
    });
    let r = send(&env, "POST", CANCEL, "").await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(r.body.contains("card_lookup_unverified"), "{}", r.body);
    assert!(!r.body.contains("T0K-secret"));
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM approvals WHERE workspace_id=$1")
        .bind(env.w.ws)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(n, 0, "no approval is created");
    assert!(env.executed().is_empty());
    // With the app answering it asks as usual.
    env.answer(booking("Room A"));
    let (id, c, t) = hold(&env).await;
    assert_eq!(get(&c, "Room"), Some("Room A"));
    approve(&env.pool, id, env.w.ws).await;
    assert_eq!(t.await.unwrap().status, 200);
}

#[tokio::test]
async fn a_changed_answer_at_release_asks_again_and_executes_nothing() {
    let db = TestDb::new().await;
    let env = Arc::new(start(db.pool().clone(), false, true).await);
    env.answer(booking("Room A"));
    let (first, c, t) = hold(&env).await;
    assert_eq!(get(&c, "Room"), Some("Room A"));
    // The booking now belongs to another room; the person approves what they were shown.
    env.answer(booking("Room B"));
    approve(&env.pool, first, env.w.ws).await;
    let second = pending(&env.pool, env.w.ws, &[first]).await;
    let c2 = card(&env.pool, second).await;
    assert_eq!(get(&c2, "Room"), Some("Room B"), "{c2:?}");
    assert!(
        env.executed().is_empty(),
        "the approved request must not run against another room"
    );
    // The new card is approved: now it runs, once, and the second approval is the one it logs.
    approve(&env.pool, second, env.w.ws).await;
    let r = t.await.unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(env.executed().len(), 1);
    // The audit says why the first approval did not run the request.
    env.log.flush().await;
    let rows = env.rows.0.lock().unwrap().clone();
    assert!(
        rows.iter()
            .any(|r| r.error_code.as_deref() == Some("approval_card_changed")
                && r.approval_id == Some(first)),
        "{:?}",
        rows.iter()
            .map(|r| (&r.tool_id, &r.error_code))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_verified_card_that_stops_verifying_at_release_asks_again() {
    let db = TestDb::new().await;
    let env = Arc::new(start(db.pool().clone(), false, true).await);
    let (first, c, t) = hold(&env).await;
    assert_eq!(get(&c, "Room"), Some("Room 31/3-004"));
    env.answer(Script {
        status: 500,
        ..booking("x")
    });
    approve(&env.pool, first, env.w.ws).await;
    let second = pending(&env.pool, env.w.ws, &[first]).await;
    let c2 = card(&env.pool, second).await;
    assert_eq!(
        get(&c2, "Room"),
        Some("not verified: the app answered with an error")
    );
    assert!(env.executed().is_empty());
    approve(&env.pool, second, env.w.ws).await;
    assert_eq!(t.await.unwrap().status, 200);
}

#[tokio::test]
async fn lookup_required_also_refuses_at_release() {
    let db = TestDb::new().await;
    let env = Arc::new(start(db.pool().clone(), true, true).await);
    let (first, _, t) = hold(&env).await;
    env.answer(Script {
        status: 500,
        ..booking("x")
    });
    approve(&env.pool, first, env.w.ws).await;
    let r = t.await.unwrap();
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(r.body.contains("card_lookup_unverified"), "{}", r.body);
    assert!(env.executed().is_empty());
}

#[tokio::test]
async fn a_value_outside_its_pattern_makes_no_read_and_the_card_says_so() {
    let db = TestDb::new().await;
    let env = Arc::new(start(db.pool().clone(), false, true).await);
    let e2 = env.clone();
    let t = tokio::spawn(async move {
        send(&e2, "POST", "/rooms/api/bookings/not-a-number/cancel", "").await
    });
    let id = pending(&env.pool, env.w.ws, &[]).await;
    let c = card(&env.pool, id).await;
    assert_eq!(
        get(&c, "Room"),
        Some("not verified: could not be read"),
        "{c:?}"
    );
    assert!(env.lookups().is_empty(), "{:?}", env.lookups());
    approve(&env.pool, id, env.w.ws).await;
    assert_eq!(t.await.unwrap().status, 200);
}

#[tokio::test]
async fn a_request_policy_denies_makes_no_read() {
    let db = TestDb::new().await;
    // No grant for the cancel tool: the default rule blocks it.
    let env = Arc::new(start(db.pool().clone(), false, false).await);
    let r = send(&env, "POST", CANCEL, "").await;
    assert!(
        r.status == 403 || r.status == 502,
        "{} {}",
        r.status,
        r.body
    );
    assert!(
        env.lookups().is_empty(),
        "a denied request looked something up"
    );
    assert!(env.executed().is_empty());
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM approvals WHERE workspace_id=$1")
        .bind(env.w.ws)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
    let _ = &env.ws_policy;
}

#[tokio::test]
async fn the_read_is_logged_as_a_gateway_made_read_not_an_agent_request() {
    let db = TestDb::new().await;
    let env = Arc::new(start(db.pool().clone(), false, true).await);
    let (id, _, t) = hold(&env).await;
    approve(&env.pool, id, env.w.ws).await;
    assert_eq!(t.await.unwrap().status, 200);
    env.log.flush().await;
    let rows = env.rows.0.lock().unwrap().clone();
    let reads: Vec<_> = rows
        .iter()
        .filter(|r| r.tool_id.as_deref() == Some("lookup:booking"))
        .collect();
    assert_eq!(reads.len(), 2, "one at the hold, one at release");
    for r in &reads {
        assert_eq!(r.injected, 1, "sent with the credential");
        assert_eq!(r.method, "GET");
        assert_eq!(r.path, "/rooms/api/bookings/42");
        assert_eq!(r.app_id.as_deref(), Some("rooms"));
        assert!(r.connection_id.is_some());
    }
    // The one at release carries the approval it belongs to.
    assert!(reads.iter().any(|r| r.approval_id == Some(id)));
    // The agent's own requests are not marked as lookups.
    assert!(
        rows.iter()
            .any(|r| r.method == "POST" && r.tool_id.as_deref() == Some("cancel_booking"))
    );
}

// ---- Context hints and `find` over a paged list (P6-CARD-3) ----

/// Cancelling booking 42 is shown by finding item 42 in the list the caller names in its
/// context header, two items to a page; the card is required.
fn find_snapshot() -> Value {
    let mut s = snapshot(false);
    s["apps"][0]["approvals"]["cancel_booking"] = json!({
        "title": "Cancel a booking",
        "hints": {"list": {"pattern": "^[0-9]{1,12}$", "description": "the number of the list it is in"}},
        "lookups": {"item": {
            "get": "/rooms/api/bookings/{hint.list}",
            "find": {
                "each": "/*", "by": "/id",
                "wanted": {"source": "path", "segment": 4, "pattern": "^[0-9]{1,12}$"},
                "require_true": ["/open"],
                "pages": {"param": "page", "size_param": "per_page", "size": 2}
            },
            "take": {"note": "/*/note"},
            "quoted": ["note"]
        }},
        "lookup_required": true,
        "fields": [
            {"label": "Booking", "source": "path", "segment": 4},
            {"label": "Note", "source": "lookup", "lookup": "item", "take": "note"}
        ]
    });
    s
}

fn listed(pages: &[Value]) -> Script {
    Script {
        pages: pages.iter().map(Value::to_string).collect(),
        ..booking("x")
    }
}

fn two_pages(note: &str) -> Script {
    listed(&[
        json!([{"id": 1, "open": true, "note": "a"}, {"id": 2, "open": true, "note": "b"}]),
        json!([{"id": 42, "open": true, "note": note}]),
    ])
}

const WHERE: &str = "X-Aurora-Context: list=7\r\n";

async fn approvals(env: &Env) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM approvals WHERE workspace_id=$1")
        .bind(env.w.ws)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

async fn read_errors(env: &Env) -> Vec<Option<String>> {
    env.log.flush().await;
    env.rows
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.tool_id.as_deref() == Some("lookup:item"))
        .map(|r| r.error_code.clone())
        .collect()
}

#[tokio::test]
async fn a_hint_finds_the_element_on_a_later_page_and_no_spelling_of_it_is_forwarded() {
    let db = TestDb::new().await;
    let env = Arc::new(start_with(db.pool().clone(), find_snapshot(), true).await);
    env.answer(two_pages("move  it\n"));
    let (id, c, t) = hold_at(
        &env,
        CANCEL,
        "x-AURORA-context: list=7\r\nx_aurora_context: list=9\r\nX-Aurora_Context: list=9\r\n",
    )
    .await;
    assert_eq!(
        get(&c, "Note (42)"),
        Some("(· = space) \"move··it\\n\""),
        "{c:?}"
    );
    assert_eq!(get(&c, "Booking"), Some("42"));
    let paths: Vec<String> = env.lookups().iter().map(|s| s.path.clone()).collect();
    assert_eq!(
        paths,
        [
            "/rooms/api/bookings/7?per_page=2&page=1",
            "/rooms/api/bookings/7?per_page=2&page=2"
        ]
    );
    approve(&env.pool, id, env.w.ws).await;
    let r = t.await.unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(env.lookups().len(), 4, "both pages again at release");
    assert_eq!(env.executed().len(), 1);
    assert_eq!(approvals(&env).await, 1);
    for s in env.seen.lock().unwrap().iter() {
        assert!(
            !s.headers
                .iter()
                .any(|(k, _)| k.replace('_', "-").starts_with("x-aurora")),
            "an Aurora header reached the app: {:?}",
            s.headers
        );
    }
    // Every page is a logged read with the credential.
    assert_eq!(read_errors(&env).await, [None, None, None, None]);
    assert!(
        env.rows
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.tool_id.as_deref() == Some("lookup:item"))
            .all(|r| r.injected == 1 && r.path == "/rooms/api/bookings/7")
    );
}

#[tokio::test]
async fn without_a_usable_hint_the_request_is_refused_and_nothing_is_read() {
    let db = TestDb::new().await;
    let env = Arc::new(start_with(db.pool().clone(), find_snapshot(), true).await);
    env.answer(two_pages("n"));
    for extra in [
        "",
        "X-Aurora-Context: list=7\r\nX-Aurora-Context: list=7\r\n",
        "X-Aurora-Context: list=7\r\nx-aurora-context: list=8\r\n",
        "x_aurora_context: list=7\r\n",
        "X-Aurora-Context: other=7\r\n",
        "X-Aurora-Context: list=7/../8\r\n",
        "X-Aurora-Context: list=7%2F8\r\n",
        "X-Aurora-Context: list=abc\r\n",
        "X-Aurora-Context: list=7, list=8\r\n",
    ] {
        let r = send(&env, "POST", CANCEL, extra).await;
        assert_eq!(r.status, 403, "{extra:?}: {}", r.body);
        assert!(r.body.contains("card_lookup_unverified"), "{}", r.body);
        assert!(
            r.body.contains("X-Aurora-Context: list=<list>")
                && r.body.contains("the number of the list it is in")
                && r.body.contains("it does not say"),
            "{}",
            r.body
        );
    }
    assert!(env.lookups().is_empty(), "{:?}", env.lookups());
    assert!(env.executed().is_empty());
    assert_eq!(approvals(&env).await, 0);
}

#[tokio::test]
async fn what_the_list_named_does_not_show_open_is_refused() {
    let db = TestDb::new().await;
    let env = Arc::new(start_with(db.pool().clone(), find_snapshot(), true).await);
    let endless: Vec<Value> = (0..12).map(|i| json!([{"id": 1000 + i}])).collect();
    // (the list, the reads it takes, what the request log says of the last)
    let cases = [
        (
            listed(&[json!([{"id": 41, "open": true, "note": "suggestion 42"}])]),
            2,
            "lookup_not_found",
        ),
        (
            listed(&[json!([{"id": 42, "open": false, "note": "n"}])]),
            1,
            "lookup_not_open",
        ),
        (
            listed(&[json!([{"id": 42, "open": true}])]),
            1,
            "lookup_value_missing",
        ),
        (
            listed(&[json!([
                {"id": 42, "open": true, "note": "one"},
                {"id": 42, "open": true, "note": "two"}
            ])]),
            1,
            "lookup_unreadable",
        ),
        (listed(&endless), 10, "lookup_list_too_long"),
        (
            listed(&[json!({"id": 42, "open": true, "note": "n"})]),
            1,
            "lookup_unreadable",
        ),
        (
            Script {
                status: 404,
                ..two_pages("n")
            },
            1,
            "lookup_error_status",
        ),
    ];
    let mut seen_reads = 0;
    for (script, reads, code) in cases {
        env.answer(script);
        let r = send(&env, "POST", CANCEL, WHERE).await;
        assert_eq!(r.status, 403, "{code}: {}", r.body);
        assert!(r.body.contains("could not be confirmed"), "{}", r.body);
        // The refusal does not say what the app answered.
        assert!(!r.body.contains("suggestion 42"), "{}", r.body);
        assert_eq!(env.lookups().len() - seen_reads, reads, "{code}");
        seen_reads += reads;
        let errors = read_errors(&env).await;
        assert_eq!(errors.last().unwrap().as_deref(), Some(code), "{errors:?}");
    }
    assert!(env.executed().is_empty());
    assert_eq!(approvals(&env).await, 0);
}

#[tokio::test]
async fn a_change_beyond_what_the_card_shows_asks_again_and_a_vanished_element_refuses() {
    let db = TestDb::new().await;
    let env = Arc::new(start_with(db.pool().clone(), find_snapshot(), true).await);
    let long = "x".repeat(400);
    env.answer(two_pages(&format!("{long}a")));
    let (first, c, t) = hold_at(&env, CANCEL, WHERE).await;
    // (P6-CARD-4) A long text is on the card whole.
    assert_eq!(get(&c, "Note (42)"), Some(&*format!("{long}a")), "{c:?}");
    // Only its last character differs.
    env.answer(two_pages(&format!("{long}b")));
    approve(&env.pool, first, env.w.ws).await;
    let second = pending(&env.pool, env.w.ws, &[first]).await;
    assert_eq!(
        get(&card(&env.pool, second).await, "Note (42)"),
        Some(&*format!("{long}b"))
    );
    assert!(env.executed().is_empty());
    // Gone at the next release: refused.
    env.answer(listed(&[]));
    approve(&env.pool, second, env.w.ws).await;
    let r = t.await.unwrap();
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(r.body.contains("card_lookup_unverified"), "{}", r.body);
    assert!(env.executed().is_empty());
}

// ---- Security review (SEC-188) ----

/// Holds `path` with `extra` header lines; returns (approval id, card, the pending request).
async fn hold_at(
    env: &Arc<Env>,
    path: &'static str,
    extra: &'static str,
) -> (Uuid, Vec<(String, String)>, tokio::task::JoinHandle<Reply>) {
    let e2 = env.clone();
    let t = tokio::spawn(async move { send(&e2, "POST", path, extra).await });
    let id = pending(&env.pool, env.w.ws, &[]).await;
    let c = card(&env.pool, id).await;
    (id, c, t)
}

/// The app's host entry claims `/rooms` only, and the lookup reads `/other/...`, which a read
/// tool of the app serves but no host entry of the app claims: a request to that path would
/// carry no credential (or another app's), so the lookup sends nothing.
#[tokio::test]
async fn a_lookup_outside_the_host_entry_that_serves_the_request_sends_nothing() {
    let db = TestDb::new().await;
    let mut s = snapshot(false);
    s["hosts"][0]["path_prefix"] = json!("/rooms");
    s["apps"][0]["tools"]["read"]["items"]
        .as_array_mut()
        .unwrap()
        .push(
            json!({"id": "get_other", "name": "Get other", "host": "127.0.0.1",
                     "path": "/other/*", "methods": ["GET"]}),
        );
    s["apps"][0]["approvals"]["cancel_booking"]["lookups"]["booking"]["get"] = json!("/other/{id}");
    let env = Arc::new(start_with(db.pool().clone(), s, true).await);
    let (id, c, t) = hold(&env).await;
    assert_eq!(
        get(&c, "Room"),
        Some("not verified: could not be read"),
        "{c:?}"
    );
    assert!(env.lookups().is_empty(), "{:?}", env.lookups());
    approve(&env.pool, id, env.w.ws).await;
    assert_eq!(t.await.unwrap().status, 200);
    // The rows say nothing was injected for a lookup that was not sent.
    env.log.flush().await;
    let rows = env.rows.0.lock().unwrap().clone();
    let reads: Vec<_> = rows
        .iter()
        .filter(|r| r.tool_id.as_deref() == Some("lookup:booking"))
        .collect();
    assert_eq!(reads.len(), 2, "one at the hold, one at release");
    assert!(
        reads
            .iter()
            .all(|r| r.injected == 0 && r.error_code.as_deref() == Some("lookup_unreadable"))
    );
}

/// An answer that carries the connection's secret, in any form, never reaches the card: the
/// card is shown to approvers, not to the connection's own agent.
#[tokio::test]
async fn an_answer_that_echoes_the_credential_is_not_shown() {
    let db = TestDb::new().await;
    let env = Arc::new(start(db.pool().clone(), false, true).await);
    let b64 = base64::engine::general_purpose::STANDARD.encode("T0K-secret");
    for echoed in ["T0K-secret".to_owned(), format!("Bearer {b64}")] {
        env.answer(booking(&echoed));
        let (id, c, t) = hold(&env).await;
        assert_eq!(
            get(&c, "Room"),
            Some("not verified: could not be read"),
            "{echoed}: {c:?}"
        );
        let stored: String = sqlx::query_scalar("SELECT summary::text FROM approvals WHERE id=$1")
            .bind(id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
        assert!(
            !stored.contains("T0K-secret") && !stored.contains(&b64),
            "{stored}"
        );
        env.answer(booking("Room A"));
        approve(&env.pool, id, env.w.ws).await;
        // Unverified at the hold, verified at release: asked again, not executed.
        let second = pending(&env.pool, env.w.ws, &[id]).await;
        approve(&env.pool, second, env.w.ws).await;
        assert_eq!(t.await.unwrap().status, 200);
    }
}

fn header_var_snapshot() -> Value {
    let mut s = snapshot(false);
    s["apps"][0]["approvals"]["cancel_booking"]["lookups"]["booking"]["vars"] = json!({
        "id": {"source": "header", "name": "x-booking", "pattern": "^[0-9]{1,12}$"}
    });
    s
}

/// A header given twice has two readings: no lookup variable reads it, nothing is sent.
#[tokio::test]
async fn a_header_given_twice_is_no_lookup_variable() {
    let db = TestDb::new().await;
    let env = Arc::new(start_with(db.pool().clone(), header_var_snapshot(), true).await);
    let (id, c, t) = hold_at(&env, CANCEL, "X-Booking: 42\r\nX-Booking: 43\r\n").await;
    assert_eq!(
        get(&c, "Room"),
        Some("not verified: could not be read"),
        "{c:?}"
    );
    assert!(env.lookups().is_empty(), "{:?}", env.lookups());
    approve(&env.pool, id, env.w.ws).await;
    assert_eq!(t.await.unwrap().status, 200);
    // Given once, it is read.
    let (id, c, t) = hold_at(&env, CANCEL, "X-Booking: 42\r\n").await;
    assert_eq!(get(&c, "Room"), Some("Room 31/3-004"), "{c:?}");
    assert_eq!(env.lookups().last().unwrap().path, "/rooms/api/bookings/42");
    approve(&env.pool, id, env.w.ws).await;
    assert_eq!(t.await.unwrap().status, 200);
}

// ---- Parking and grants (P6-CARD-4, D-551, SEC-192) ----

/// A parked repeat: the answer's code and the approval id it names.
fn parked(r: &Reply) -> (String, Uuid) {
    let v: Value = serde_json::from_str(&r.body).unwrap();
    (
        v["error"]["code"].as_str().unwrap_or_default().to_owned(),
        v["error"]["details"]["approval_id"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or_default(),
    )
}

async fn digest(env: &Env, id: Uuid) -> Option<Vec<u8>> {
    sqlx::query_scalar("SELECT card_lookups FROM approvals WHERE id=$1")
        .bind(id)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

async fn deny(env: &Env, id: Uuid) {
    sqlx::query(
        "UPDATE approvals SET status='denied', decided_at=now(), resolved_at=now() WHERE id=$1",
    )
    .bind(id)
    .execute(&env.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_parked_request_is_looked_up_once_and_released_without_a_read() {
    let db = TestDb::new().await;
    let env = start_parking(db.pool().clone(), snapshot(true)).await;
    env.answer(booking("Room A"));
    let r = send(&env, "POST", CANCEL, "").await;
    let (code, id) = parked(&r);
    assert_eq!(code, "approval_parked", "{}", r.body);
    assert_eq!(env.lookups().len(), 1, "read when received");
    // The approver reads the card stored with the park.
    assert_eq!(get(&card(&env.pool, id).await, "Room"), Some("Room A"));
    assert!(digest(&env, id).await.is_some());
    // An identical repeat while it waits: the same answer, nothing read again, even though the
    // app could no longer confirm the card.
    env.answer(Script {
        status: 500,
        ..booking("x")
    });
    let again = send(&env, "POST", CANCEL, "").await;
    assert_eq!(parked(&again), ("approval_parked".to_owned(), id));
    assert_eq!(env.lookups().len(), 1);
    crate::approval_park::approve_ready(&env.pool, id, 600).await;
    // Another request is not the approved one: it is looked up as new, and refused.
    let other = send(&env, "POST", "/rooms/api/bookings/43/cancel", "").await;
    assert!(
        other.body.contains("card_lookup_unverified"),
        "{}",
        other.body
    );
    assert_eq!(env.lookups().len(), 2);
    assert!(env.executed().is_empty());
    // The identical request goes through once: no read, no comparison.
    let r = send(&env, "POST", CANCEL, "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(env.lookups().len(), 2, "nothing is read after parking");
    assert_eq!(env.executed().len(), 1);
    env.log.flush().await;
    assert!(
        env.rows
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.resumed && r.approval_id == Some(id) && r.injected == 1)
    );
    // The grant is single use: the next one is new, and lookup_required refuses it unread.
    let r = send(&env, "POST", CANCEL, "").await;
    assert!(r.body.contains("card_lookup_unverified"), "{}", r.body);
    assert_eq!(env.executed().len(), 1);
}

#[tokio::test]
async fn a_required_lookup_that_fails_at_receipt_parks_nothing() {
    let db = TestDb::new().await;
    let env = start_parking(db.pool().clone(), snapshot(true)).await;
    env.answer(Script {
        status: 500,
        ..booking("x")
    });
    let r = send(&env, "POST", CANCEL, "").await;
    assert!(r.body.contains("card_lookup_unverified"), "{}", r.body);
    assert_eq!(approvals(&env).await, 0);
}

#[tokio::test]
async fn a_denied_parked_repeat_is_answered_without_a_read() {
    let db = TestDb::new().await;
    let env = start_parking(db.pool().clone(), snapshot(false)).await;
    let (_, id) = parked(&send(&env, "POST", CANCEL, "").await);
    deny(&env, id).await;
    let r = send(&env, "POST", CANCEL, "").await;
    assert_eq!(
        parked(&r),
        ("manual_approval_denied".to_owned(), id),
        "{}",
        r.body
    );
    assert_eq!(env.lookups().len(), 1);
    assert_eq!(approvals(&env).await, 1);
}

/// A grant whose card was not built under the declaration that is now required (parked before a
/// package update made the lookup required) lets nothing through; without `lookup_required` a
/// grant counts whatever its card was built under, as the person accepted that card.
#[tokio::test]
async fn a_required_lookup_is_not_bypassed_by_a_grant_given_on_an_older_card() {
    for required in [true, false] {
        let db = TestDb::new().await;
        let env = start_parking(db.pool().clone(), snapshot(required)).await;
        let (_, id) = parked(&send(&env, "POST", CANCEL, "").await);
        sqlx::query("UPDATE approvals SET card_lookups = NULL WHERE id = $1")
            .bind(id)
            .execute(&env.pool)
            .await
            .unwrap();
        crate::approval_park::approve_ready(&env.pool, id, 600).await;
        let r = send(&env, "POST", CANCEL, "").await;
        if required {
            let (code, new) = parked(&r);
            assert_eq!(code, "approval_parked", "{}", r.body);
            assert_ne!(new, id);
            assert_eq!(env.lookups().len(), 2, "looked up for the new card");
            assert!(env.executed().is_empty());
        } else {
            assert_eq!(r.status, 200, "{}", r.body);
            assert_eq!(env.lookups().len(), 1);
        }
    }
}

/// A text too long for a card is not approvable where the lookup is required: refused when the
/// request is received, with what to do, and nothing parked or held.
#[tokio::test]
async fn a_proposal_too_long_for_a_card_is_refused() {
    for parking in [true, false] {
        let db = TestDb::new().await;
        let env = start_as(db.pool().clone(), find_snapshot(), true, parking).await;
        env.answer(two_pages(&"x\n".repeat(201)));
        let r = send(&env, "POST", CANCEL, WHERE).await;
        assert_eq!(r.status, 403, "{}", r.body);
        assert!(r.body.contains("card_lookup_unverified"), "{}", r.body);
        assert!(
            r.body.contains("too long to show") && r.body.contains("apply fewer at once"),
            "{}",
            r.body
        );
        assert_eq!(approvals(&env).await, 0);
        assert!(env.executed().is_empty());
    }
}

/// (FIX-331, D-555) A value the entry declares `whole` (a commit message) is stored on the
/// parked card whole; one that does not fit a card, or whose request cannot be read for
/// certain, is refused, so nobody is asked about a change whose message they cannot read. And a
/// grant given on a card that did not declare it whole lets nothing through.
#[tokio::test]
async fn a_value_declared_whole_is_shown_whole_or_nobody_is_asked() {
    let with_message = |whole: bool| {
        let mut s = snapshot(true);
        let mut field =
            json!({"label": "Message", "source": "body", "steps": [{"json": "/message"}]});
        if whole {
            field["whole"] = json!(true);
        }
        s["apps"][0]["approvals"]["cancel_booking"]["fields"]
            .as_array_mut()
            .unwrap()
            .push(field);
        s
    };
    let long = format!("Why\n\n{}", "a line of the reason\n".repeat(30));
    {
        let db = TestDb::new().await;
        let env = start_parking(db.pool().clone(), with_message(true)).await;
        let r = send_json(&env, CANCEL, &json!({"message": long})).await;
        let (code, id) = parked(&r);
        assert_eq!(code, "approval_parked", "{}", r.body);
        let v: Value = sqlx::query_scalar("SELECT summary FROM approvals WHERE id=$1")
            .bind(id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
        let f = v["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["label"] == "Message")
            .unwrap();
        assert_eq!(f["value"], long.strip_suffix('\n').unwrap(), "{v}");
        assert_eq!(f["block"]["lines"], 32, "{v}");
    }
    for body in [
        // More lines than a card shows.
        json!({"message": "x\n".repeat(201)}),
        // Longer than a card's blocks hold.
        json!({"message": "y".repeat(aurora_core::limits::CARD_BLOCK_BYTES_MAX + 1)}),
        // Longer than the gateway reads for a card that shows a body value whole.
        json!({"message": "y".repeat(aurora_core::limits::APPROVAL_WHOLE_BODY_PEEK)}),
    ] {
        let db = TestDb::new().await;
        let env = start_parking(db.pool().clone(), with_message(true)).await;
        let r = send_json(&env, CANCEL, &body).await;
        assert_eq!(r.status, 403, "{}", r.body);
        assert!(r.body.contains("card_text_not_whole"), "{}", r.body);
        assert!(r.body.contains("Message"), "{}", r.body);
        assert_eq!(approvals(&env).await, 0);
        assert!(env.executed().is_empty());
    }
    // Parked on a card that could cut the message, then the package declares it whole.
    let db = TestDb::new().await;
    let env = start_parking(db.pool().clone(), with_message(false)).await;
    let (_, id) = parked(&send_json(&env, CANCEL, &json!({"message": long})).await);
    let old = aurora_gateway::park::card_digest(&card_entry(with_message(false)));
    let new = aurora_gateway::park::card_digest(&card_entry(with_message(true)));
    let stored: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT card_lookups FROM approvals WHERE id=$1")
            .bind(id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(stored, old);
    assert_ne!(old, new);
}

/// (FIX-331 review, D-555) Where the card's lookups are not required too: a message next to a
/// file's content longer than the usual 16 KiB prefix is read and shown on the card, and a
/// body longer than the gateway reads for such a card is refused, never asked about with the
/// message unshown.
#[tokio::test]
async fn a_whole_value_next_to_a_long_body_is_read_or_refused() {
    let snap = || {
        let mut s = snapshot(false);
        s["apps"][0]["approvals"]["cancel_booking"]["fields"]
            .as_array_mut()
            .unwrap()
            .push(json!({"label": "Message", "source": "body",
                         "steps": [{"json": "/message"}], "whole": true}));
        s
    };
    let content = "z".repeat(40 * 1024);
    {
        let db = TestDb::new().await;
        let env = start_parking(db.pool().clone(), snap()).await;
        let r = send_json(
            &env,
            CANCEL,
            &json!({"message": "Add notes\n\nwhy", "content": content}),
        )
        .await;
        let (code, id) = parked(&r);
        assert_eq!(code, "approval_parked", "{}", r.body);
        let v: Value = sqlx::query_scalar("SELECT summary FROM approvals WHERE id=$1")
            .bind(id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
        let f = v["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["label"] == "Message")
            .unwrap_or_else(|| panic!("no message on the card: {v}"));
        assert_eq!(f["value"], "Add notes\n\nwhy", "{v}");
    }
    let db = TestDb::new().await;
    let env = start_parking(db.pool().clone(), snap()).await;
    let r = send_json(
        &env,
        CANCEL,
        &json!({"message": "Add notes",
                "content": "z".repeat(aurora_core::limits::APPROVAL_WHOLE_BODY_PEEK)}),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(r.body.contains("card_text_not_whole"), "{}", r.body);
    assert_eq!(approvals(&env).await, 0);
    assert!(env.executed().is_empty());
}

/// The approval entry of the cancel tool of a snapshot.
fn card_entry(s: Value) -> aurora_registry::manifest::Approval {
    serde_json::from_value(s["apps"][0]["approvals"]["cancel_booking"].clone()).unwrap()
}

async fn send_json(env: &Env, path: &str, body: &Value) -> Reply {
    let mut s = crate::common::connect(env.proxy).await;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("agent:{TOKEN}"));
    let body = body.to_string();
    let req = format!(
        "POST http://{up}{path} HTTP/1.1\r\nHost: {up}\r\nProxy-Authorization: Basic {auth}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
        up = env.up
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut out)).await;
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

/// A read tool that sends no query string refuses one from an agent; it refuses the lookup's too.
#[tokio::test]
async fn a_read_tool_that_refuses_a_query_refuses_the_lookups() {
    let db = TestDb::new().await;
    let mut s = snapshot(false);
    s["apps"][0]["tools"]["read"]["items"][0]["refuse_query"] = json!(true);
    s["apps"][0]["approvals"]["cancel_booking"]["lookups"]["booking"]["get"] =
        json!("/rooms/api/bookings/{id}?expand=room");
    let env = Arc::new(start_with(db.pool().clone(), s, true).await);
    let (id, c, t) = hold(&env).await;
    assert_eq!(
        get(&c, "Room"),
        Some("not verified: could not be read"),
        "{c:?}"
    );
    assert!(env.lookups().is_empty(), "{:?}", env.lookups());
    approve(&env.pool, id, env.w.ws).await;
    assert_eq!(t.await.unwrap().status, 200);
}
