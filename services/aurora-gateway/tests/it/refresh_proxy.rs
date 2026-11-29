#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! GW-011: proxy-level token freshness: refresh before use, stale retry, reauth, context.
#![allow(dead_code)]

use async_trait::async_trait;
use aurora_config::SecretsSection;
use aurora_db::repo::gateway::{AppConnectionRow, PolicyRuleRow, ScopePolicyRows, SecretMetaRow};
use aurora_gateway::auth::{CredentialKind, CredentialResolver, RequestIdentity, ResolveError};
use aurora_gateway::ca;
use aurora_gateway::decide::{PolicyHandler, PolicyHandlerParts};
use aurora_gateway::plaintext::PlaintextCache;

use aurora_gateway::refresh::TokenManager;
use aurora_gateway::reqlog::{LogWriter, RequestLog};
use aurora_gateway::resolve::{PolicySource, Resolver};
use aurora_gateway::snapshot::{SnapshotStore, parse};
use aurora_secrets::{Purpose, SealContext};
use aurora_secrets::{SecretRef, SecretVault, StoreRegistry};
use aurora_testkit::TestDb;
use axum::Router;
use axum::extract::State;
use axum::routing::post;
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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

const TOKEN: &str = "aug_good";

#[derive(Clone, Copy)]
struct World {
    org: Uuid,
    ws: Uuid,
    agent: Uuid,
}

struct Static(World);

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

#[derive(Default)]
struct Rows {
    ws: ScopePolicyRows,
    secrets: Vec<SecretMetaRow>,
    conns: Vec<AppConnectionRow>,
    /// `(restricted, available)`
    availability: (bool, Vec<String>),
}

struct Src(Mutex<Rows>);

#[async_trait]
impl PolicySource for Src {
    async fn scope_policy(&self, _o: Uuid, ws: Option<Uuid>) -> Result<ScopePolicyRows, String> {
        Ok(if ws.is_some() {
            self.0.lock().unwrap().ws.clone()
        } else {
            ScopePolicyRows::default()
        })
    }
    async fn secrets(&self, _o: Uuid, _w: Uuid) -> Result<Vec<SecretMetaRow>, String> {
        Ok(self.0.lock().unwrap().secrets.clone())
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
            .0
            .lock()
            .unwrap()
            .conns
            .iter()
            .filter(|c| app_ids.contains(&c.app_id))
            .cloned()
            .collect())
    }
    async fn app_availability(&self, _o: Uuid, _w: Uuid) -> Result<(bool, Vec<String>), String> {
        Ok(self.0.lock().unwrap().availability.clone())
    }
}

struct Null;

#[async_trait]
impl LogWriter for Null {
    async fn write(
        &self,
        _rows: &[aurora_db::repo::gateway::RequestLogRow],
    ) -> Result<(), aurora_gateway::reqlog::WriteError> {
        Ok(())
    }
}

struct Env {
    proxy: SocketAddr,
    up: SocketAddr,
}

async fn upstream(
    hits: Arc<AtomicUsize>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    hits.fetch_add(1, Ordering::SeqCst);
    let auth = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let ext = req
        .headers()
        .get("x-ext")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let path = req.uri().path().to_owned();
    let sent = req.into_body().collect().await.map(|b| b.to_bytes());
    let ok = auth == "Bearer a1";
    let mut r = Response::new(Full::new(Bytes::from(if ok && path == "/echo" {
        format!(
            "auth={auth} body={}",
            String::from_utf8_lossy(&sent.unwrap_or_default())
        )
    } else if ok && path == "/cps" {
        r#"[{"name":"hook","type":"hook","settings":{"url":"https://hooks.example.org/x"}}]"#
            .to_owned()
    } else if ok {
        format!("auth={auth} ext={ext}")
    } else {
        format!("INVALID_SESSION_ID auth={auth}")
    })));
    if !ok {
        *r.status_mut() = http::StatusCode::UNAUTHORIZED;
    }
    Ok(r)
}
fn app_json(id: &str, tools: Value, optional_tok: bool) -> Value {
    json!({
        "app_id": id, "package_id": "pkg", "about": {"id": id, "name": id},
        "credentials": [{"name": "tok", "secret": true, "optional": optional_tok},
                        {"name": "access_token", "secret": true, "optional": true}],
        "metadata": [{"name": "sub"}], "connect": [], "token": null,
        "tools": tools, "approvals": {}, "agent": null, "database": null
    })
}

fn host_json(app: &str, prefix: Option<&str>, extra: Value) -> Value {
    let mut h = json!({
        "host": "127.0.0.1", "path_prefix": prefix, "app_id": app, "claim_status": "active",
        "tenant": null, "rewrite_host": null, "inject": [], "finalize": null,
        "transform": null, "intercept": null, "passthrough": []
    });
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        h[k] = v;
    }
    h
}

fn snapshot(apps: Vec<Value>, hosts: Vec<Value>) -> Value {
    json!({
        "format": 1, "contract": 1,
        "packages": [{"package_id": "pkg", "version": "1.0.0", "digest": "d", "publisher": "p",
                      "hooks_digest": null, "egress": {}, "context": ["org_id"]}],
        "oauth_clients": [], "apps": apps, "hosts": hosts, "reserved_hosts": []
    })
}

fn conn(w: &World, app: &str, path: &str, tenant: Option<&str>) -> AppConnectionRow {
    AppConnectionRow {
        id: Uuid::now_v7(),
        workspace_id: Some(w.ws),
        app_id: app.into(),
        label: format!("{app}-{path}"),
        status: "active".into(),
        credentials_ref: SecretRef::ext("mem", path, None, "1").unwrap().to_column(),
        credentials_version: 1,
        credentials_expires_at: None,
        metadata: json!({"sub": "tenant1", "region": "eu-west-1"}),
        tenant_host: tenant.map(str::to_owned),
        instance_id: None,
        connect_method: None,
        access: "write".into(),
        scopes: Vec::new(),
    }
}

fn rule(name: &str, action: &str, targets: Value, approval: bool) -> PolicyRuleRow {
    PolicyRuleRow {
        logical_id: Uuid::now_v7(),
        name: name.into(),
        enabled: true,
        identities: json!([]),
        targets,
        action: action.into(),
        require_approval: approval,
        approval_timeout_secs: None,
        rate_limit: None,
        conditions: json!([]),
    }
}

#[derive(Default)]
struct Provider {
    calls: usize,
    current: String,
}

async fn token_endpoint(
    State(p): State<Arc<Mutex<Provider>>>,
    body: String,
) -> (http::StatusCode, String) {
    let mut p = p.lock().unwrap();
    p.calls += 1;
    if !body.contains(&format!("refresh_token={}", p.current)) {
        return (
            http::StatusCode::BAD_REQUEST,
            json!({"error": "invalid_grant"}).to_string(),
        );
    }
    p.current = format!("r{}", p.calls);
    (
        http::StatusCode::OK,
        json!({"access_token": format!("a{}", p.calls), "refresh_token": p.current, "expires_in": 3600}).to_string(),
    )
}

struct Rig {
    env: Env,
    db: TestDb,
    prov: Arc<Mutex<Provider>>,
    hits: Arc<AtomicUsize>,
    vault: Arc<SecretVault>,
    world: World,
    connection: Uuid,
}

/// `status`, `expires_in_secs` (negative = already expired).
async fn start(status: &str, expires_in_secs: i64) -> Rig {
    start_with(status, expires_in_secs, None).await
}

/// [`start`] with the outage state of RFE-014 attached to the token manager, the plaintext
/// cache and the handler.
async fn start_with(
    status: &str,
    expires_in_secs: i64,
    health: Option<Arc<aurora_gateway::health::Health>>,
) -> Rig {
    start_app(status, expires_in_secs, health, Value::Null).await
}

/// [`start_with`] with the app's `tools` block.
async fn start_app(
    status: &str,
    expires_in_secs: i64,
    health: Option<Arc<aurora_gateway::health::Health>>,
    tools: Value,
) -> Rig {
    let token_calls = crate::common::loopback_token_upstream();
    start_calling(status, expires_in_secs, health, tools, token_calls).await
}

/// [`start_app`] with the upstream the token endpoint is called through.
async fn start_calling(
    status: &str,
    expires_in_secs: i64,
    health: Option<Arc<aurora_gateway::health::Health>>,
    tools: Value,
    token_calls: Arc<aurora_gateway::upstream::Upstream>,
) -> Rig {
    start_inner(status, expires_in_secs, health, tools, token_calls, false).await
}

/// A connection made with a `fields` method (a pasted token, no refresh): the stored and cached
/// access token is `a0`, which the upstream refuses.
async fn start_fields() -> Rig {
    let token_calls = crate::common::loopback_token_upstream();
    start_inner("active", 3600, None, Value::Null, token_calls, true).await
}

async fn start_inner(
    status: &str,
    expires_in_secs: i64,
    health: Option<Arc<aurora_gateway::health::Health>>,
    tools: Value,
    token_calls: Arc<aurora_gateway::upstream::Upstream>,
    fields: bool,
) -> Rig {
    let db = TestDb::new().await;
    let p = db.pool();
    let w = World {
        org: Uuid::now_v7(),
        ws: Uuid::now_v7(),
        agent: Uuid::now_v7(),
    };
    let (client, cid) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO organizations (id, slug, name, external_id) VALUES ($1,'o','O','ext-42')",
    )
    .bind(w.org)
    .execute(p)
    .await
    .unwrap();
    sqlx::query("INSERT INTO workspaces (id, org_id, slug, name) VALUES ($1,$2,'w','W')")
        .bind(w.ws)
        .bind(w.org)
        .execute(p)
        .await
        .unwrap();
    sqlx::query("INSERT INTO agents (id, org_id, workspace_id, handle, name, kind) VALUES ($1,$2,$3,'a','A','byo')").bind(w.agent).bind(w.org).bind(w.ws).execute(p).await.unwrap();
    let key = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
    let keyring = Arc::new(aurora_crypto::Keyring::parse(&format!("k1:{key}"), "k1").unwrap());
    let reg = StoreRegistry::from_config(&SecretsSection::default(), keyring).unwrap();
    let vault = Arc::new(SecretVault::new(reg));
    let cref = vault
        .seal(
            &SealContext {
                purpose: Purpose::OauthClientSecret,
                owner_id: client,
                org_id: w.org,
                workspace_id: None,
            },
            aurora_core::Secret::from(json!({"client_secret": "shh"}).to_string().into_bytes()),
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO app_oauth_clients (id, org_id, package_id, client_key, fields, secret_ref) VALUES ($1,$2,'pkg','g',$3,$4)")
        .bind(client).bind(w.org).bind(json!({"client_id": "cid"})).bind(cref.to_column()).execute(p).await.unwrap();
    let r = vault
        .seal(
            &SealContext {
                purpose: Purpose::ConnectionCredentials,
                owner_id: cid,
                org_id: w.org,
                workspace_id: Some(w.ws),
            },
            aurora_core::Secret::from(
                json!({"access_token": "a0", "refresh_token": "r0"})
                    .to_string()
                    .into_bytes(),
            ),
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref, credentials_expires_at, oauth_client_id) VALUES ($1,$2,$3,'demo','pkg','1','L',$4,$5, now() + make_interval(secs => $6), $7)")
        .bind(cid).bind(w.org).bind(w.ws).bind(status).bind(r.to_column()).bind(expires_in_secs as f64).bind(client).execute(p).await.unwrap();
    let row = AppConnectionRow {
        id: cid,
        workspace_id: Some(w.ws),
        app_id: "demo".into(),
        label: "L".into(),
        status: status.into(),
        credentials_ref: r.to_column(),
        credentials_version: 1,
        credentials_expires_at: Some(
            chrono::Utc::now() + chrono::Duration::seconds(expires_in_secs),
        ),
        metadata: json!({}),
        tenant_host: None,
        instance_id: None,
        connect_method: fields.then(|| "pat".to_owned()),
        access: "write".into(),
        scopes: Vec::new(),
    };
    let prov = Arc::new(Mutex::new(Provider {
        calls: 0,
        current: "r0".into(),
    }));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let paddr = l.local_addr().unwrap();
    let app = Router::new()
        .route("/token", post(token_endpoint))
        .with_state(prov.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let mut snap = json!({
        "format": 1, "contract": 1,
        "packages": [{"package_id": "pkg", "version": "1", "digest": "dg", "publisher": "p",
                      "hooks_digest": null, "egress": {}, "context": ["org_external_id"]}],
        "oauth_clients": [{"package_id": "pkg", "client_key": "g", "authorize_url": "https://x/a",
            "token_url": format!("http://{paddr}/token"), "pkce": false, "client_auth": "body",
            "body_format": "form", "fields": []}],
        "apps": [{"app_id": "demo", "package_id": "pkg", "about": {"id": "demo", "name": "demo"},
            "credentials": [], "metadata": [], "connect": [],
            "token": {"kind": "oauth2_refresh", "client": "g", "refresh_field": "refresh_token",
                      "rotate_refresh_token": true,
                      "stale_codes": [{"status": 401, "body_contains": "INVALID_SESSION_ID"}]},
            "tools": tools, "approvals": {}, "agent": null, "database": null}],
        "hosts": [host_json("demo", None, json!({"inject": [
            {"bearer": "{credentials.access_token}"},
            {"header": {"name": "x-ext", "value": "{context.org_external_id}"}}]}))],
        "reserved_hosts": []
    });
    if fields {
        snap["apps"][0]["connect"] =
            json!([{"kind": "fields", "id": "pat", "fields": [], "probe": null}]);
        snap["apps"][0]["token"] = Value::Null;
    }
    let hits = Arc::new(AtomicUsize::new(0));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = l.local_addr().unwrap();
    let h2 = hits.clone();
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            let h = h2.clone();
            tokio::spawn(async move {
                let _ = auto::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(s), service_fn(move |r| upstream(h.clone(), r)))
                    .await;
            });
        }
    });
    let store = SnapshotStore::new();
    store.install(parse("h1", snap).unwrap());
    let llm = Arc::new(
        aurora_llm::ProviderRegistry::from_config(&aurora_config::LlmSection {
            enabled_providers: vec![],
            provider_preference: vec![],
            dev_upstream_overrides: Default::default(),
            endpoints: vec![],
        })
        .unwrap(),
    );
    let mut rows = Rows::default();
    rows.ws.rules.push(allow_conn(&row, None));
    rows.conns.push(row);
    let src = Arc::new(Src(Mutex::new(rows)));
    let resolver = Arc::new(Resolver::new(src, llm).with_snapshots(store));
    let mut tokens = TokenManager::new(p.clone(), vault.clone(), None, token_calls);
    let mut plaintext = PlaintextCache::new(vault.clone());
    if let Some(h) = &health {
        tokens = tokens.with_health(h.clone());
        plaintext = plaintext.with_health(h.clone());
    }
    let mut handler = PolicyHandler::new(PolicyHandlerParts {
        resolver,
        plaintext: Arc::new(plaintext),
        log: RequestLog::new(Arc::new(Null)),
        external_url: "https://aurora.test/".into(),
        holds: None,
        touch_pool: Some(p.clone()),
    })
    .with_tokens(Arc::new(tokens))
    .with_insecure_loopback_injection(true);
    if let Some(h) = health {
        handler = handler.with_health(h);
    }
    let handler = Arc::new(handler);
    let gw = ca::generate("gw").unwrap();
    let (proxy, _) = crate::common::spawn_proxy(&gw, Arc::new(Static(w)), handler, None).await;
    Rig {
        env: Env { proxy, up },
        db,
        prov,
        hits,
        vault,
        world: w,
        connection: cid,
    }
}

impl Rig {
    /// Another replica (or a person) writes a new token: the row moves to the next version
    /// while the gateway's cached candidate still names the old one.
    async fn rotate(&self, access_token: &str) {
        let r = self
            .vault
            .seal(
                &SealContext {
                    purpose: Purpose::ConnectionCredentials,
                    owner_id: self.connection,
                    org_id: self.world.org,
                    workspace_id: Some(self.world.ws),
                },
                aurora_core::Secret::from(
                    json!({"access_token": access_token})
                        .to_string()
                        .into_bytes(),
                ),
            )
            .await
            .unwrap();
        sqlx::query(
            "UPDATE app_connections SET credentials_ref = $1, \
             credentials_version = credentials_version + 1 WHERE id = $2",
        )
        .bind(r.to_column())
        .bind(self.connection)
        .execute(self.db.pool())
        .await
        .unwrap();
    }

    async fn health_line(&self) -> Option<String> {
        let mut line = None;
        for _ in 0..100 {
            line = sqlx::query_scalar("SELECT last_error FROM app_connections")
                .fetch_one(self.db.pool())
                .await
                .unwrap();
            if line.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        line
    }
}

/// A `fields` token that was replaced after the gateway cached it: the upstream's 401 means it
/// did not act on the request, so the gateway re-reads the connection and sends it once more.
#[tokio::test]
async fn a_replaced_fields_token_is_reread_and_the_request_sent_once_more() {
    let r = start_fields().await;
    r.rotate("a1").await;
    let a = get(&r.env, "/x", "").await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert!(a.body.contains("auth=Bearer a1"), "{}", a.body);
    assert_eq!(r.hits.load(Ordering::SeqCst), 2);
}

/// A body of a declared size within the buffered limit is held in full and sent again whole.
#[tokio::test]
async fn a_replaced_fields_token_resends_a_held_body_whole() {
    let r = start_fields().await;
    r.rotate("a1").await;
    let a = send(&r.env, "POST", "/echo", "", "a comment").await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert!(a.body.contains("body=a comment"), "{}", a.body);
    assert_eq!(r.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_unmoved_fields_token_is_not_retried() {
    let r = start_fields().await;
    let a = get(&r.env, "/x", "").await;
    assert_eq!(a.status, 401, "{}", a.body);
    assert_eq!(r.hits.load(Ordering::SeqCst), 1);
    assert_eq!(r.health_line().await.as_deref(), Some("rejected"));
}

/// A body of undeclared size streams: it is not held, so the 401 is returned.
#[tokio::test]
async fn a_streamed_body_is_not_retried() {
    let r = start_fields().await;
    r.rotate("a1").await;
    let mut s = crate::common::connect(r.env.proxy).await;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("agent:{TOKEN}"));
    let req = format!(
        "POST http://{up}/echo HTTP/1.1\r\nHost: {up}\r\nProxy-Authorization: Basic {auth}\r\n\
         Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
        up = r.env.up
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    let text = String::from_utf8_lossy(&out);
    assert!(text.starts_with("HTTP/1.1 401"), "{text}");
    assert_eq!(r.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_second_401_stands() {
    let r = start_fields().await;
    r.rotate("a2").await;
    let a = get(&r.env, "/x", "").await;
    assert_eq!(a.status, 401, "{}", a.body);
    assert!(a.body.contains("auth=Bearer a2"), "{}", a.body);
    assert_eq!(r.hits.load(Ordering::SeqCst), 2);
    assert_eq!(r.health_line().await.as_deref(), Some("rejected"));
}
struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    fn code(&self) -> String {
        serde_json::from_str::<Value>(&self.body).map_or(String::new(), |v| {
            v["error"]["code"].as_str().unwrap_or("").to_owned()
        })
    }
}

async fn send(env: &Env, method: &str, path: &str, extra: &str, body: &str) -> Reply {
    let mut s = crate::common::connect(env.proxy).await;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("agent:{TOKEN}"));
    let req = format!(
        "{method} http://{up}{path} HTTP/1.1\r\nHost: {up}\r\nProxy-Authorization: Basic {auth}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
        up = env.up
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Reply {
        status,
        head: head.to_owned(),
        body: dechunk(body),
    }
}

fn dechunk(b: &str) -> String {
    let mut out = String::new();
    let mut rest = b;
    while let Some((len, tail)) = rest.split_once("\r\n") {
        let Ok(n) = usize::from_str_radix(len.trim(), 16) else {
            return b.to_owned();
        };
        if n == 0 || tail.len() < n {
            break;
        }
        out.push_str(&tail[..n]);
        rest = tail[n..].trim_start_matches("\r\n");
    }
    if out.is_empty() { b.to_owned() } else { out }
}

async fn get(env: &Env, path: &str, extra: &str) -> Reply {
    send(env, "GET", path, extra, "").await
}

fn allow_conn(c: &AppConnectionRow, tools: Option<Vec<&str>>) -> PolicyRuleRow {
    rule(
        "grant",
        "allow",
        json!([{"type": "connection", "id": c.id, "tools": tools}]),
        false,
    )
}

fn one_app(inject: Value) -> Value {
    snapshot(
        vec![app_json("demo", json!(null), false)],
        vec![host_json("demo", None, json!({"inject": inject}))],
    )
}

fn granted(app_conn: AppConnectionRow) -> impl FnOnce(&World) -> Rows {
    move |_| {
        let mut r = Rows::default();
        r.ws.rules.push(allow_conn(&app_conn, None));
        r.conns.push(app_conn);
        r
    }
}

#[tokio::test]
async fn refreshes_before_use_and_substitutes_context() {
    let r = start("active", -5).await;
    let a = get(&r.env, "/x", "").await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert!(a.body.contains("auth=Bearer a1 ext=ext-42"), "{}", a.body);
    assert_eq!(r.prov.lock().unwrap().calls, 1);
    assert_eq!(r.hits.load(Ordering::SeqCst), 1);
    let _keep = &r.db;
}

#[tokio::test]
async fn stale_code_refreshes_and_resends_bodyless_once() {
    let r = start("active", 3600).await;
    let a = get(&r.env, "/x", "").await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert!(a.body.contains("auth=Bearer a1"), "{}", a.body);
    assert_eq!(r.prov.lock().unwrap().calls, 1);
    assert_eq!(r.hits.load(Ordering::SeqCst), 2);
}

/// The answer to the resent request goes through the same response path: a projected
/// tool's is reduced like a first answer.
#[tokio::test]
async fn the_answer_to_a_stale_resend_is_projected() {
    let tools = json!({"read": {"items": [
        {"id": "cps", "name": "c", "host": "127.0.0.1", "path": "/cps", "methods": ["GET"],
         "project": ["$.name", "$.type"]}
    ]}});
    let r = start_app("active", 3600, None, tools).await;
    let a = get(&r.env, "/cps", "").await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert_eq!(
        r.hits.load(Ordering::SeqCst),
        2,
        "this is the resent answer"
    );
    assert_eq!(
        a.json(),
        json!([{"name": "hook", "type": "hook"}]),
        "{}",
        a.body
    );
    assert!(!a.body.contains("hooks.example.org"), "{}", a.body);
}

#[tokio::test]
async fn stale_code_with_body_is_not_resent() {
    let r = start("active", 3600).await;
    let a = send(&r.env, "POST", "/x", "", "payload").await;
    assert_eq!(a.status, 401);
    assert!(a.body.contains("INVALID_SESSION_ID"), "{}", a.body);
    assert_eq!(r.prov.lock().unwrap().calls, 0);
    assert_eq!(r.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reauth_required_connection_is_refused_with_guidance() {
    let r = start("reauth_required", 3600).await;
    let a = get(&r.env, "/x", "").await;
    assert_eq!(a.status, 403);
    assert_eq!(a.code(), "connection_reauth_required");
    assert!(a.body.contains("connect_url"), "{}", a.body);
    // (FIX-153, C-891) The reconnect link is a real dashboard route, not `apps/<app>`.
    let url = a.json()["error"]["details"]["connect_url"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(url.contains("/apps?tab=accounts&reconnect="), "{url}");
    assert!(!url.contains("/apps/"), "{url}");
    assert_eq!(r.hits.load(Ordering::SeqCst), 0);
}

/// (RFE-014) An OAuth refresh needs Postgres: while it is unreachable the request is refused as
/// `gateway_degraded` / `credential_store_unavailable`, the provider is not called and nothing
/// reaches the upstream.
#[tokio::test]
async fn refresh_is_refused_while_the_database_is_unreachable() {
    let h = aurora_gateway::health::Health::new(|| true);
    h.set_listener(true);
    // Expired: a refresh is due.
    let r = start_with("active", -5, Some(h.clone())).await;
    h.report_db_error();
    let a = get(&r.env, "/x", "").await;
    assert_eq!(a.status, 503, "{}", a.body);
    assert_eq!(a.code(), "gateway_degraded");
    assert_eq!(
        a.json()["error"]["details"]["reason"],
        "credential_store_unavailable"
    );
    assert!(
        a.head.to_ascii_lowercase().contains("retry-after: 5"),
        "{}",
        a.head
    );
    assert_eq!(r.prov.lock().unwrap().calls, 0, "no refresh was attempted");
    assert_eq!(
        r.hits.load(Ordering::SeqCst),
        0,
        "nothing reached the upstream"
    );
    // Recovered: the refresh happens.
    h.probe_ok();
    let a = get(&r.env, "/x", "").await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert_eq!(r.prov.lock().unwrap().calls, 1);
}

#[tokio::test]
async fn invalid_grant_during_refresh_answers_403_reauth() {
    let r = start("active", -5).await;
    r.prov.lock().unwrap().current = "zzz".into();
    let a = get(&r.env, "/x", "").await;
    assert_eq!(a.status, 403);
    assert_eq!(a.code(), "connection_reauth_required");
    assert_eq!(r.hits.load(Ordering::SeqCst), 0);
}

/// (FIX-295) The app answers its stale code and the forced refresh is refused: the app's answer
/// stands, and the account's health says the token endpoint cannot be reached, not that the app
/// refused the sign-in (reconnecting would not help).
#[tokio::test]
async fn a_stale_retry_with_a_refused_token_endpoint_records_unreachable() {
    let guard = aurora_gateway::guard::Guard::new(&[], Vec::new()).unwrap();
    let token_calls = crate::common::token_upstream(Arc::new(guard), None);
    // Unexpired: only the app's stale code asks for a refresh.
    let r = start_calling("active", 3600, None, Value::Null, token_calls).await;
    let a = get(&r.env, "/x", "").await;
    assert_eq!(a.status, 401, "{}", a.body);
    assert!(a.body.contains("INVALID_SESSION_ID"), "{}", a.body);
    assert_eq!(r.prov.lock().unwrap().calls, 0, "the endpoint was called");
    assert_eq!(r.hits.load(Ordering::SeqCst), 1);
    // The health writes are off the request path: give a second one time to arrive too.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let line: Option<String> = sqlx::query_scalar("SELECT last_error FROM app_connections")
        .fetch_one(r.db.pool())
        .await
        .unwrap();
    assert_eq!(line.as_deref(), Some("unreachable"));
}

/// (FIX-295, SEC-172) A token endpoint the destination guard refuses: the agent is told the
/// destination is refused (not a broken credential), nothing is sent anywhere, and the account's
/// health line says it cannot be reached.
#[tokio::test]
async fn a_refused_token_endpoint_is_said_to_be_refused() {
    let guard = aurora_gateway::guard::Guard::new(&[], Vec::new()).unwrap();
    let token_calls = crate::common::token_upstream(Arc::new(guard), None);
    let r = start_calling("active", -5, None, Value::Null, token_calls).await;
    let a = get(&r.env, "/x", "").await;
    assert_eq!(r.prov.lock().unwrap().calls, 0, "the endpoint was called");
    assert_eq!(
        (a.status, a.code().as_str()),
        (403, "destination_refused"),
        "{}",
        a.body
    );
    assert_eq!(
        a.json()["error"]["details"]["host"],
        "127.0.0.1",
        "{}",
        a.body
    );
    assert_eq!(r.hits.load(Ordering::SeqCst), 0);
    // The health write is off the request path.
    let mut line: Option<String> = None;
    for _ in 0..100 {
        line = sqlx::query_scalar("SELECT last_error FROM app_connections")
            .fetch_one(r.db.pool())
            .await
            .unwrap();
        if line.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(line.as_deref(), Some("unreachable"));
}
