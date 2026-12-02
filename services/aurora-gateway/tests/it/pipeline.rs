#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! GW-003 pipeline tests: policy view, selection, decision, injection, guidance, log.
//! The policy source is in memory; DB-backed loading is covered in `policy_db.rs`.

use async_trait::async_trait;
use aurora_config::{LlmEndpoint, LlmSection, SecretsSection};
use aurora_core::Secret;
use aurora_db::repo::gateway::{PolicyRuleRow, RequestLogRow, ScopePolicyRows, SecretMetaRow};
use aurora_gateway::auth::{CredentialKind, CredentialResolver, RequestIdentity, ResolveError};
use aurora_gateway::ca;
use aurora_gateway::decide::{PolicyHandler, PolicyHandlerParts};
use aurora_gateway::invalidation::{Invalidatable, Invalidate, Scope};
use aurora_gateway::plaintext::PlaintextCache;
use aurora_gateway::reqlog::{LogWriter, RequestLog};
use aurora_gateway::resolve::{PolicySource, Resolver};
use aurora_secrets::{
    MemoryStore, Purpose, SealContext, SecretRef, SecretStore, SecretVault, StoreCapabilities,
    StoreHealth, StoreRegistry,
};
use base64::Engine;
use bytes::Bytes;
use http::{Request, Response};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

const TOKEN: &str = "aug_good";
const BOOT: &str = "aub_browser";

struct World {
    org: Uuid,
    ws: Uuid,
    agent: Uuid,
}

struct Static(Arc<World>);

#[async_trait]
impl CredentialResolver for Static {
    async fn resolve(&self, token: &str) -> Result<Option<RequestIdentity>, ResolveError> {
        // `BOOT` is a boot credential minted with the `browser` capability (RFE-003).
        if ![
            TOKEN,
            BOOT,
            BYO_CTX_REQ,
            BYO_CONTEXT,
            SPK_ALICE,
            SPK_BOB,
            EVAL_CTX,
        ]
        .contains(&token)
        {
            return Ok(None);
        }
        // (RFE-005) hosted context credentials of a turn spoken by Alice / by Bob.
        let speaker = match token {
            SPK_ALICE => Some(ALICE),
            SPK_BOB => Some(BOB),
            _ => None,
        };
        let boot = token == BOOT;
        let w = &self.0;
        // (RFE-025) BYO credentials of an agent that requires context credentials.
        let byo = [BYO_CTX_REQ, BYO_CONTEXT].contains(&token).then(|| {
            aurora_gateway::auth::ByoAdmission {
                effective: aurora_llm::governance::effective_byo(
                    &aurora_llm::governance::ByoInstance::default(),
                    &aurora_llm::governance::ByoInputs {
                        agent_require_context: true,
                        ..Default::default()
                    },
                ),
                org_slug: "o".into(),
                ws_slug: "w".into(),
            }
        });
        Ok(Some(RequestIdentity {
            credential_id: Uuid::nil(),
            kind: if boot {
                CredentialKind::Boot
            } else if token == BYO_CONTEXT || token == EVAL_CTX || speaker.is_some() {
                CredentialKind::Context
            } else {
                CredentialKind::Agent
            },
            agent_id: w.agent,
            workspace_id: w.ws,
            org_id: w.org,
            conversation_id: None,
            turn_id: None,
            trace_context: None,
            context_label: (token == BYO_CONTEXT).then(|| "aurora run: make test".to_owned()),
            speaker_user_id: speaker,
            speaker_group_ids: Vec::new(),
            capabilities: if boot {
                vec!["browser".into()]
            } else if token == EVAL_CTX {
                // (P4-EVAL-2) minted for a turn of an `eval` conversation.
                vec![aurora_gateway::auth::CAP_EVAL_READ_ONLY.into()]
            } else {
                vec![]
            },
            byo,
        }))
    }
}

/// (P4-EVAL-2) the `auc_` credential of a turn in an eval conversation.
const EVAL_CTX: &str = "auc_eval";

/// `aug_` of a BYO agent with `byo_require_context`, and one of its `auc_` credentials.
const BYO_CTX_REQ: &str = "aug_ctxreq";
const BYO_CONTEXT: &str = "auc_ctxreq";
/// (RFE-005) hosted context credentials of turns spoken by two different people.
const SPK_ALICE: &str = "auc_alice";
const SPK_BOB: &str = "auc_bob";
const ALICE: Uuid = Uuid::from_u128(0xa11ce);
const BOB: Uuid = Uuid::from_u128(0xb0b);

#[derive(Default)]
struct Rows {
    org: ScopePolicyRows,
    ws: ScopePolicyRows,
    secrets: Vec<SecretMetaRow>,
}

struct Src(Mutex<Rows>);

#[async_trait]
impl PolicySource for Src {
    async fn scope_policy(&self, _o: Uuid, ws: Option<Uuid>) -> Result<ScopePolicyRows, String> {
        let r = self.0.lock().unwrap();
        Ok(if ws.is_some() {
            r.ws.clone()
        } else {
            r.org.clone()
        })
    }
    async fn secrets(&self, _o: Uuid, _w: Uuid) -> Result<Vec<SecretMetaRow>, String> {
        Ok(self.0.lock().unwrap().secrets.clone())
    }
    async fn slugs(&self, _w: Uuid) -> Result<Option<(String, String)>, String> {
        Ok(Some(("acme".into(), "main".into())))
    }
}

/// Counts reads, delegates to a memory store.
struct Counting {
    inner: Arc<MemoryStore>,
    gets: Arc<AtomicUsize>,
}

#[async_trait]
impl SecretStore for Counting {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn kind(&self) -> &'static str {
        self.inner.kind()
    }
    fn capabilities(&self) -> StoreCapabilities {
        self.inner.capabilities()
    }
    async fn put(&self, c: &SealContext, p: &Secret<Vec<u8>>) -> aurora_secrets::Result<SecretRef> {
        self.inner.put(c, p).await
    }
    async fn get(&self, c: &SealContext, r: &SecretRef) -> aurora_secrets::Result<Secret<Vec<u8>>> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get(c, r).await
    }
    async fn delete(&self, c: &SealContext, r: &SecretRef) -> aurora_secrets::Result<()> {
        self.inner.delete(c, r).await
    }
    async fn resolve_reference(
        &self,
        c: &SealContext,
        p: &str,
        f: Option<&str>,
    ) -> aurora_secrets::Result<SecretRef> {
        self.inner.resolve_reference(c, p, f).await
    }
    async fn health(&self) -> StoreHealth {
        self.inner.health().await
    }
}

#[derive(Default)]
struct Capture(Mutex<Vec<RequestLogRow>>);

#[async_trait]
impl LogWriter for Capture {
    async fn write(
        &self,
        rows: &[RequestLogRow],
    ) -> Result<(), aurora_gateway::reqlog::WriteError> {
        self.0.lock().unwrap().extend_from_slice(rows);
        Ok(())
    }
}

struct Env {
    w: Arc<World>,
    proxy: SocketAddr,
    up: SocketAddr,
    /// TLS upstream the gateway trusts (`UP_TLS`).
    tls_up: Option<SocketAddr>,
    plaintext: Arc<PlaintextCache>,
    src: Arc<Src>,
    resolver: Arc<Resolver>,
    log: Arc<RequestLog>,
    captured: Arc<Capture>,
    gets: Arc<AtomicUsize>,
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

async fn upstream(req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    // (FIX-104) The gateway withholds a response that echoes an injected URL value, so a test
    // that wants to see the URL asks for it hex-encoded (`x-echo-url: hex`).
    let mut out = if req.headers().get("x-echo-url").is_some_and(|v| v == "hex") {
        format!(
            "path_hex={}\nquery_hex={}\n",
            hex(req.uri().path()),
            hex(req.uri().query().unwrap_or(""))
        )
    } else {
        format!(
            "path={}\nquery={}\n",
            req.uri().path(),
            req.uri().query().unwrap_or("")
        )
    };
    for (k, v) in req.headers() {
        out.push_str(&format!("{}: {}\n", k, v.to_str().unwrap_or("?")));
    }
    let mut r = Response::new(Full::new(Bytes::from(out)));
    if req.uri().path() == "/401" {
        *r.status_mut() = http::StatusCode::UNAUTHORIZED;
    }
    if req.uri().path() == "/redir" {
        // (FIX-104) an upstream that echoes the request URL in a redirect.
        *r.status_mut() = http::StatusCode::FOUND;
        r.headers_mut().insert(
            "location",
            format!(
                "https://elsewhere.test/cb?{}",
                req.uri().query().unwrap_or("")
            )
            .parse()
            .unwrap(),
        );
    }
    Ok(r)
}

fn key_b64() -> String {
    base64::engine::general_purpose::STANDARD.encode([7u8; 32])
}

fn rule(name: &str, action: &str, targets: Value, extra: Value) -> PolicyRuleRow {
    let mut r = PolicyRuleRow {
        logical_id: Uuid::now_v7(),
        name: name.into(),
        enabled: true,
        identities: json!([]),
        targets,
        action: action.into(),
        require_approval: false,
        approval_timeout_secs: None,
        rate_limit: None,
        conditions: json!([]),
    };
    if let Some(v) = extra.get("rate_limit") {
        r.rate_limit = Some(v.clone());
    }
    if let Some(v) = extra.get("conditions") {
        r.conditions = v.clone();
    }
    r
}

fn secret(w: &World, name: &str, injection: Value, vref: &SecretRef) -> SecretMetaRow {
    SecretMetaRow {
        id: Uuid::now_v7(),
        workspace_id: Some(w.ws),
        name: name.into(),
        kind: "generic".into(),
        llm_provider: None,
        llm_auth_mode: None,
        llm_endpoint_id: None,
        host_pattern: "127.0.0.1".into(),
        path_pattern: None,
        injection,
        value_ref: vref.to_column(),
        value_version: 1,
        origin: None,
    }
}

thread_local! {
    /// (P4-CNT) shared rule counters for the next `start*` on this thread.
    static RATE: std::cell::RefCell<Option<aurora_gateway::ratelimit::RuleCounters>> =
        const { std::cell::RefCell::new(None) };
    /// (P4-CNT) reuse this world (same agent) for the next `start*`: a second gateway replica.
    static WORLD: std::cell::RefCell<Option<Arc<World>>> = const { std::cell::RefCell::new(None) };
    /// (FIX-104) run the next `start*` WITHOUT `gateway.insecure_loopback_injection`.
    static NO_INSECURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// (FIX-104) also serve a TLS upstream (`Env::tls_up`) that the gateway trusts.
    static UP_TLS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn world() -> Arc<World> {
    if let Some(w) = WORLD.with(|w| w.borrow_mut().take()) {
        return w;
    }
    Arc::new(World {
        org: Uuid::now_v7(),
        ws: Uuid::now_v7(),
        agent: Uuid::now_v7(),
    })
}

/// `mk` builds the rows from the world and a secret ref pointing at a stored value.
async fn start(mk: impl FnOnce(&World, &SecretRef) -> Rows, llm: LlmSection) -> Env {
    start_with(mk, llm, None).await
}

async fn start_with(
    mk: impl FnOnce(&World, &SecretRef) -> Rows,
    llm: LlmSection,
    body_limit: Option<usize>,
) -> Env {
    start_backed(mk, llm, body_limit, |w| {
        let mem = Arc::new(MemoryStore::new("mem"));
        mem.preload("k1", None, b"s3cr3t");
        mem.allow_reference(w.org, "*");
        let gets = Arc::new(AtomicUsize::new(0));
        let keyring =
            Arc::new(aurora_crypto::Keyring::parse(&format!("k1:{}", key_b64()), "k1").unwrap());
        let mut reg = StoreRegistry::from_config(&SecretsSection::default(), keyring).unwrap();
        reg.register(Arc::new(Counting {
            inner: mem,
            gets: gets.clone(),
        }));
        let _ = (Purpose::SecretValue,);
        let vref = SecretRef::ext("mem", "k1", None, "1").unwrap();
        (reg, vref, gets)
    })
    .await
}

/// `backing` builds the store registry, the ref the secret row points at, and a read counter.
async fn start_backed(
    mk: impl FnOnce(&World, &SecretRef) -> Rows,
    llm: LlmSection,
    body_limit: Option<usize>,
    backing: impl FnOnce(&World) -> (StoreRegistry, SecretRef, Arc<AtomicUsize>),
) -> Env {
    let w = world();
    let (reg, vref, gets) = backing(&w);
    let src = Arc::new(Src(Mutex::new(mk(&w, &vref))));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let _ = auto::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(s), service_fn(upstream))
                    .await;
            });
        }
    });
    let (tls_up, up_ca_pem) = if UP_TLS.with(std::cell::Cell::get) {
        let up_ca = ca::generate("up").unwrap();
        let cfg = ca::Ca::from_pem(&up_ca.cert_pem, &up_ca.key_pem)
            .unwrap()
            .server_config("127.0.0.1")
            .unwrap();
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            let acc = tokio_rustls::TlsAcceptor::from(cfg);
            loop {
                let (s, _) = l.accept().await.unwrap();
                let acc = acc.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acc.accept(s).await else { return };
                    let _ = auto::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(tls), service_fn(upstream))
                        .await;
                });
            }
        });
        (Some(addr), Some(up_ca.cert_pem.into_bytes()))
    } else {
        (None, None)
    };
    let llm = Arc::new(aurora_llm::ProviderRegistry::from_config(&llm).unwrap());
    let resolver = Arc::new(Resolver::new(src.clone(), llm));
    let plaintext = Arc::new(PlaintextCache::new(Arc::new(SecretVault::new(reg))));
    let captured = Arc::new(Capture::default());
    let log = RequestLog::new(captured.clone());
    let mut handler = PolicyHandler::new(PolicyHandlerParts {
        resolver: resolver.clone(),
        plaintext: plaintext.clone(),
        log: log.clone(),
        external_url: "https://aurora.test/".into(),
        holds: None,
        touch_pool: None,
    });
    // `without_insecure` runs prove the rule itself (FIX-104).
    handler = handler.with_insecure_loopback_injection(!NO_INSECURE.with(std::cell::Cell::get));
    if let Some(n) = body_limit {
        handler = handler.with_condition_body_limit(n);
    }
    if let Some(r) = RATE.with(|r| r.borrow_mut().take()) {
        handler = handler.with_rule_counters(r);
    }
    let handler = Arc::new(handler);
    let gw = ca::generate("gw").unwrap();
    let (proxy, _) =
        crate::common::spawn_proxy(&gw, Arc::new(Static(w.clone())), handler, up_ca_pem).await;
    Env {
        w,
        proxy,
        up,
        tls_up,
        plaintext,
        src,
        resolver,
        log,
        captured,
        gets,
    }
}

/// Registry with a real Vault store whose `reference_scopes` grant `scoped_org` the whole
/// `<unique>/` area; the secret row references `<unique>/api-key` (SEC-61).
fn vault_backing(
    addr: String,
    unique: String,
    scope_for_world_org: bool,
) -> impl FnOnce(&World) -> (StoreRegistry, SecretRef, Arc<AtomicUsize>) {
    move |w| {
        let scoped = if scope_for_world_org {
            w.org
        } else {
            Uuid::now_v7()
        };
        let cfg: aurora_config::SecretStoreConfig = serde_json::from_value(json!({
            "id": "vault", "kind": "hashicorp-vault", "address": addr,
            "managed_prefix": format!("{unique}-managed"),
            "auth": {"method": "token", "token_env": "AURORA_TEST_VAULT_TOKEN"},
            "reference_scopes": [{"org_id": scoped.to_string(), "paths": [format!("{unique}/*")]}],
        }))
        .unwrap();
        let keyring =
            Arc::new(aurora_crypto::Keyring::parse(&format!("k1:{}", key_b64()), "k1").unwrap());
        let reg = StoreRegistry::from_config(
            &SecretsSection {
                stores: vec![cfg],
                ..SecretsSection::default()
            },
            keyring,
        )
        .unwrap();
        let vref = SecretRef::ext(
            "vault",
            &format!("{unique}/api-key"),
            Some("value"),
            "latest",
        )
        .unwrap();
        (reg, vref, Arc::new(AtomicUsize::new(0)))
    }
}

/// SEC-61: a reference outside the org's `reference_scopes` (here: scoped to another org id)
/// injects nothing. The in-scope control shows the same row does inject when the scope covers
/// the org. Runs against a Vault dev server when `AURORA_TEST_VAULT=1`.
#[tokio::test]
async fn refused_vault_reference_injects_nothing() {
    // (FIX-101/FIX-140, D-198) A skip is visible, and fails under CI=true: the CI `vault` job
    // sets the gate; the nextest `ci` profile keeps this test out of the shards.
    if !aurora_testkit::require_or_skip("AURORA_TEST_VAULT") {
        return;
    }
    let addr =
        std::env::var("AURORA_TEST_VAULT_ADDR").unwrap_or_else(|_| "http://127.0.0.1:18200".into());
    let root = std::env::var("AURORA_TEST_VAULT_TOKEN").expect("AURORA_TEST_VAULT_TOKEN");
    let unique = format!("gw-{}", Uuid::now_v7().simple());
    let w = reqwest::Client::new()
        .post(format!("{addr}/v1/secret/data/{unique}/api-key"))
        .header("X-Vault-Token", root)
        .json(&json!({"data": {"value": "VAULT-SECRET-VALUE"}}))
        .send()
        .await
        .unwrap();
    assert!(w.status().is_success());

    // Control: in scope → injected.
    let env = start_backed(
        grant_env(json!({"kind":"bearer"})),
        no_llm(),
        None,
        vault_backing(addr.clone(), unique.clone(), true),
    )
    .await;
    let r = get(&env, "/x", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.body.contains("authorization: Bearer VAULT-SECRET-VALUE"),
        "{}",
        r.body
    );

    // Out of scope (the scope belongs to another org id) → nothing injected, nothing leaked.
    let env = start_backed(
        grant_env(json!({"kind":"bearer"})),
        no_llm(),
        None,
        vault_backing(addr, unique, false),
    )
    .await;
    let r = get(&env, "/x", "Authorization: Bearer agent-supplied\r\n").await;
    assert_eq!(r.status, 502, "{}", r.body);
    assert_eq!(
        r.json()["error"]["code"],
        "credential_unavailable",
        "{}",
        r.body
    );
    assert_eq!(r.json()["error"]["details"]["kind"], "secret", "{}", r.body);
    assert!(!r.body.contains("VAULT-SECRET-VALUE"), "{}", r.body);
    // The request never reached the upstream (its echo would list the headers).
    assert!(!r.body.contains("path="), "{}", r.body);
}

fn no_llm() -> LlmSection {
    LlmSection {
        enabled_providers: vec![],
        provider_preference: vec![],
        dev_upstream_overrides: Default::default(),
        endpoints: vec![],
    }
}

fn auth() -> String {
    format!(
        "Proxy-Authorization: Basic {}\r\n",
        base64::engine::general_purpose::STANDARD.encode(format!("agent:{TOKEN}"))
    )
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
}

/// Absolute-form GET through the proxy.
async fn get(env: &Env, path_and_query: &str, extra: &str) -> Reply {
    get_as(env, TOKEN, path_and_query, extra).await
}

async fn get_as(env: &Env, token: &str, path_and_query: &str, extra: &str) -> Reply {
    let mut s = crate::common::connect(env.proxy).await;
    let auth = format!(
        "Proxy-Authorization: Basic {}\r\n",
        base64::engine::general_purpose::STANDARD.encode(format!("agent:{token}"))
    );
    let req = format!(
        "GET http://{}{path_and_query} HTTP/1.1\r\nHost: {}\r\n{auth}{extra}Connection: close\r\n\r\n",
        env.up, env.up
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
    // Chunked bodies: keep only JSON/lines (tests search substrings).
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

fn allow_secret(r: &SecretMetaRow) -> PolicyRuleRow {
    rule(
        "grant",
        "allow",
        json!([{"type":"secret","id":r.id}]),
        json!({}),
    )
}

fn grant_env(recipe: Value) -> impl FnOnce(&World, &SecretRef) -> Rows {
    move |w, v| {
        let s = secret(w, "s", recipe, v);
        let mut rows = Rows::default();
        rows.ws.rules.push(allow_secret(&s));
        rows.secrets.push(s);
        rows
    }
}

#[tokio::test]
async fn injects_each_recipe_and_overwrites_agent_values() {
    let cases = [
        (json!({"kind":"bearer"}), "authorization: Bearer s3cr3t"),
        (
            json!({"kind":"header","name":"X-Api-Key","format":"k-{value}"}),
            "x-api-key: k-s3cr3t",
        ),
        (
            json!({"kind":"basic","username":"u"}),
            &format!(
                "authorization: Basic {}",
                base64::engine::general_purpose::STANDARD.encode("u:s3cr3t")
            ),
        ),
    ];
    for (recipe, expect) in cases {
        let env = start(grant_env(recipe), no_llm()).await;
        let r = get(
            &env,
            "/x",
            "Authorization: Bearer agent-supplied\r\nX-Api-Key: agent\r\n",
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.body);
        assert!(r.body.contains(expect), "{expect} not in {}", r.body);
        assert!(!r.body.contains("agent-supplied") || expect.contains("x-api-key"));
        assert!(r.body.matches("authorization:").count() <= 1);
        if expect.starts_with("x-api-key") {
            assert_eq!(r.body.matches("x-api-key:").count(), 1, "{}", r.body);
        }
    }
    let env = start(
        grant_env(json!({"kind":"query","name":"api_key","format":"{value}"})),
        no_llm(),
    )
    .await;
    let r = get(&env, "/x?api_key=agent&z=1", "X-Echo-Url: hex\r\n").await;
    assert!(
        r.body
            .contains(&format!("query_hex={}", hex("z=1&api_key=s3cr3t"))),
        "{}",
        r.body
    );
    let env = start(
        grant_env(json!({"kind":"path_template","prefix":"/bot"})),
        no_llm(),
    )
    .await;
    let r = get(&env, "/botPLACEHOLDER/send", "X-Echo-Url: hex\r\n").await;
    assert!(
        r.body
            .contains(&format!("path_hex={}", hex("/bots3cr3t/send"))),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn ungranted_not_injected_and_guidance() {
    let env = start(
        |w, v| {
            let mut rows = Rows::default();
            rows.secrets
                .push(secret(w, "s", json!({"kind":"bearer"}), v));
            rows
        },
        no_llm(),
    )
    .await;
    let r = get(&env, "/401", "").await;
    assert_eq!(r.status, 401);
    assert_eq!(r.json()["error"]["code"], "access_restricted", "{}", r.body);
    assert_eq!(env.gets.load(Ordering::SeqCst), 0);
    // Unknown host: nothing stored at all.
    let env = start(|_, _| Rows::default(), no_llm()).await;
    let r = get(&env, "/401", "").await;
    assert_eq!(r.status, 401);
    assert_eq!(
        r.json()["error"]["code"],
        "credential_not_found",
        "{}",
        r.body
    );
}

#[tokio::test]
async fn blocks_and_never_decrypts() {
    // block rule
    let env = start(
        |w, v| {
            let s = secret(w, "s", json!({"kind":"bearer"}), v);
            let mut rows = Rows::default();
            rows.ws
                .rules
                .push(rule("no-way", "block", json!([]), json!({})));
            rows.ws.rules.push(allow_secret(&s));
            rows.secrets.push(s);
            rows
        },
        no_llm(),
    )
    .await;
    let r = get(&env, "/x", "").await;
    assert_eq!(r.status, 403);
    let j = r.json();
    assert_eq!(j["error"]["code"], "blocked_by_policy", "{}", r.body);
    assert_eq!(j["error"]["details"]["rule_name"], "no-way");
    assert_eq!(
        env.gets.load(Ordering::SeqCst),
        0,
        "policy before decryption"
    );
    // default block with an injected credential (allow rule does not match: condition fails)
    let env = start(
        |w, v| {
            let s = secret(w, "s", json!({"kind":"bearer"}), v);
            let mut rows = Rows::default();
            rows.ws.default_action = "block".into();
            rows.ws.rules.push(rule(
                "grant",
                "allow",
                json!([{"type":"secret","id":s.id}]),
                json!({"conditions":[{"on":"body","op":"contains","value":"zzz"}]}),
            ));
            rows.secrets.push(s);
            rows
        },
        no_llm(),
    )
    .await;
    let r = get(&env, "/x", "").await;
    assert_eq!(
        r.json()["error"]["code"],
        "blocked_by_default_policy",
        "{}",
        r.body
    );
    assert_eq!(env.gets.load(Ordering::SeqCst), 0);
    // egress posture
    let env = start(
        |_, _| {
            let mut rows = Rows::default();
            rows.ws.uncredentialed_default = "block".into();
            rows
        },
        no_llm(),
    )
    .await;
    let r = get(&env, "/x", "").await;
    assert_eq!(
        r.json()["error"]["code"],
        "blocked_by_egress_policy",
        "{}",
        r.body
    );
    assert!(
        r.json()["error"]["details"]["manage_url"]
            .as_str()
            .unwrap()
            .starts_with("https://aurora.test/o/acme/")
    );
}

#[tokio::test]
async fn rate_limit_two_per_minute() {
    let env = start(
        |_, _| {
            let mut rows = Rows::default();
            rows.ws.rules.push(rule(
                "slow",
                "allow",
                json!([{"type":"network","host":"127.0.0.1"}]),
                json!({"rate_limit":{"count":2,"per":"minute"}}),
            ));
            rows
        },
        no_llm(),
    )
    .await;
    assert_eq!(get(&env, "/x", "").await.status, 200);
    assert_eq!(get(&env, "/x", "").await.status, 200);
    let r = get(&env, "/x", "").await;
    assert_eq!(r.status, 429, "{}", r.body);
    assert!(r.head.to_lowercase().contains("retry-after:"), "{}", r.head);
    assert_eq!(r.json()["error"]["code"], "rate_limited");
}

#[tokio::test]
async fn multiple_providers_and_choice() {
    let ids = Arc::new(Mutex::new(Vec::new()));
    let ids2 = ids.clone();
    let env = start(
        move |w, v| {
            let a = secret(w, "a", json!({"kind":"bearer"}), v);
            let b = secret(
                w,
                "b",
                json!({"kind":"header","name":"x-b","format":"{value}"}),
                v,
            );
            ids2.lock().unwrap().extend([a.id, b.id]);
            let mut rows = Rows::default();
            rows.ws.rules.push(rule(
                "all",
                "allow",
                json!([{"type":"secrets","scope":"any"}]),
                json!({}),
            ));
            rows.secrets.extend([a, b]);
            rows
        },
        no_llm(),
    )
    .await;
    let r = get(&env, "/x", "").await;
    assert_eq!(r.status, 409, "{}", r.body);
    let j = r.json();
    assert_eq!(j["error"]["code"], "multiple_providers");
    assert_eq!(
        j["error"]["details"]["choices"].as_array().unwrap().len(),
        2
    );
    let id = ids.lock().unwrap()[1];
    let r = get(&env, "/x", &format!("x-aurora-connection-id: {id}\r\n")).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.contains("x-b: s3cr3t"));
    let r = get(
        &env,
        "/x",
        &format!("x-aurora-connection-id: {}\r\n", Uuid::now_v7()),
    )
    .await;
    assert_eq!(r.status, 404);
    assert_eq!(r.json()["error"]["code"], "connection_not_found");
}

/// (P6-MIX-2, SEC-182 (2)) Two LLM keys of one agent on one endpoint host: the header the sandbox's
/// model router sets picks each, it never reaches the upstream, and an id the agent was not granted
/// is refused. (The allow-list on such a pair needs governance:
/// `governance::the_allow_list_judges_the_bodys_model_whichever_llm_key_is_named`.)
#[tokio::test]
async fn two_llm_keys_on_one_host_are_picked_by_the_connection_header() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = l.local_addr().unwrap();
    let section = LlmSection {
        enabled_providers: vec!["litellm".into()],
        provider_preference: vec![],
        dev_upstream_overrides: Default::default(),
        endpoints: vec![LlmEndpoint {
            id: "central".into(),
            provider: "litellm".into(),
            base_url: Some(format!("http://{up}")),
            ..Default::default()
        }],
    };
    let ids = Arc::new(Mutex::new(Vec::new()));
    let granted = ids.clone();
    let env = start(
        move |w, v| {
            let key = |name: &str| {
                let mut s = secret(w, name, json!({}), v);
                s.kind = "llm".into();
                s.llm_provider = Some("litellm".into());
                s.llm_auth_mode = Some("api_key".into());
                s.llm_endpoint_id = Some("central".into());
                s.host_pattern = up.to_string();
                s
            };
            let (team, own) = (key("team"), key("own"));
            granted.lock().unwrap().extend([team.id, own.id]);
            let mut rows = Rows::default();
            rows.ws.rules.push(rule(
                "llm",
                "allow",
                json!([{"type":"secrets","scope":"any","kind":"llm"}]),
                json!({}),
            ));
            rows.secrets.extend([team, own]);
            rows
        },
        section,
    )
    .await;
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let _ = auto::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(s), service_fn(upstream))
                    .await;
            });
        }
    });
    let env = Env { up, ..env };
    let ids = ids.lock().unwrap().clone();
    let ask = |key: Uuid, model: &str| {
        let body = format!("{{\"model\":\"{model}\"}}");
        let req = format!(
            "POST http://{up}/v1/messages HTTP/1.1\r\nHost: {up}\r\n{}x-aurora-connection-id: {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            auth(),
            body.len()
        );
        let proxy = env.proxy;
        async move {
            let mut s = crate::common::connect(proxy).await;
            crate::common::write_flushed(&mut s, req.as_bytes()).await;
            let mut out = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
            String::from_utf8_lossy(&out).into_owned()
        }
    };
    for key in [ids[1], ids[0], ids[1]] {
        let r = ask(key, "claude-opus-4-5").await;
        assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        // The mock echoes in its body every header that reached it.
        let reached = r.split("\r\n\r\n").nth(1).unwrap_or_default();
        assert!(reached.contains("authorization: Bearer s3cr3t"), "{r}");
        assert!(
            !reached.to_lowercase().contains("x-aurora-"),
            "the header is not forwarded: {r}"
        );
    }
    let r = ask(Uuid::now_v7(), "claude-opus-4-5").await;
    assert!(r.starts_with("HTTP/1.1 404"), "{r}");
    assert!(r.contains("connection_not_found"), "{r}");
    env.log.flush().await;
    let rows = env.captured.0.lock().unwrap().clone();
    let injected: Vec<Option<Uuid>> = rows
        .iter()
        .filter(|r| r.status == 200)
        .map(|r| r.secret_id)
        .collect();
    assert_eq!(injected, [Some(ids[1]), Some(ids[0]), Some(ids[1])]);
}

#[tokio::test]
async fn llm_key_bearer_and_strips_x_api_key() {
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    // The LLM endpoint is the mock upstream's port, so start the upstream first.
    let llm = |p: u16| LlmSection {
        enabled_providers: vec!["litellm".into()],
        provider_preference: vec![],
        dev_upstream_overrides: Default::default(),
        endpoints: vec![LlmEndpoint {
            id: "central".into(),
            provider: "litellm".into(),
            base_url: Some(format!("http://127.0.0.1:{p}")),
            ..Default::default()
        }],
    };
    let _ = port;
    // Two-phase: bind the upstream via a throwaway env to learn its port is not
    // possible, so reserve a port and serve the mock on it.
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = l.local_addr().unwrap();
    let env = start(
        |w, v| {
            let mut s = secret(w, "llm", json!({}), v);
            s.kind = "llm".into();
            s.llm_provider = Some("litellm".into());
            s.llm_auth_mode = Some("api_key".into());
            s.llm_endpoint_id = Some("central".into());
            s.host_pattern = format!("127.0.0.1:{}", up.port());
            let mut rows = Rows::default();
            rows.ws.rules.push(rule(
                "llm",
                "allow",
                json!([{"type":"secrets","scope":"any","kind":"llm"}]),
                json!({}),
            ));
            rows.secrets.push(s);
            rows
        },
        llm(up.port()),
    )
    .await;
    // Serve the mock on the reserved port.
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let _ = auto::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(s), service_fn(upstream))
                    .await;
            });
        }
    });
    let env = Env { up, ..env };
    let r = get(
        &env,
        "/v1/models",
        "x-api-key: agent\r\nAuthorization: Bearer agent\r\n",
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.body.contains("authorization: Bearer s3cr3t"),
        "{}",
        r.body
    );
    assert!(!r.body.contains("x-api-key"), "{}", r.body);
    assert!(!r.body.contains("agent"), "{}", r.body);
}

#[tokio::test]
async fn invalidation_applies_new_rule_and_log_rows() {
    let env = start(grant_env(json!({"kind":"bearer"})), no_llm()).await;
    assert_eq!(get(&env, "/x", "").await.status, 200);
    // Publish a block rule: cached view still allows until invalidated.
    env.src
        .0
        .lock()
        .unwrap()
        .ws
        .rules
        .insert(0, rule("stop", "block", json!([]), json!({})));
    assert_eq!(get(&env, "/x", "").await.status, 200);
    env.resolver.cache().invalidate(&Invalidate {
        scope: Scope::Workspace(env.w.ws),
    });
    let r = get(&env, "/x", "").await;
    assert_eq!(r.status, 403);
    env.log.flush().await;
    let rows = env.captured.0.lock().unwrap().clone();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].decision, "allow");
    assert_eq!(rows[0].injected, 1);
    assert_eq!(rows[0].status, 200);
    assert!(rows[0].secret_id.is_some());
    assert_eq!(rows[2].decision, "blocked");
    assert_eq!(rows[2].rule_name.as_deref(), Some("stop"));
    assert_eq!(rows[2].status, 403);
}

#[tokio::test]
async fn open_lane_policy_and_tunnel_row() {
    let env = start(
        |_, _| {
            let mut rows = Rows::default();
            rows.ws.rules.push(rule(
                "nope",
                "block",
                json!([{"type":"network","host":"blocked.example"}]),
                json!({}),
            ));
            rows
        },
        no_llm(),
    )
    .await;
    let connect = |target: String| {
        let auth = format!(
            "Proxy-Authorization: Basic {}\r\n",
            base64::engine::general_purpose::STANDARD.encode(format!("open:{BOOT}"))
        );
        format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{auth}\r\n")
    };
    let mut s = crate::common::connect(env.proxy).await;
    s.write_all(connect("blocked.example:443".into()).as_bytes())
        .await
        .unwrap();
    let mut buf = vec![0u8; 2048];
    let n = s.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 403"));
    let mut s = crate::common::connect(env.proxy).await;
    s.write_all(connect(env.up.to_string()).as_bytes())
        .await
        .unwrap();
    let n = s.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200"));
    s.write_all(b"GET /x HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), s.read_to_end(&mut out)).await;
    drop(s);
    tokio::time::sleep(Duration::from_millis(300)).await;
    env.log.flush().await;
    let rows = env.captured.0.lock().unwrap().clone();
    let denied = rows.iter().find(|r| r.decision == "blocked").unwrap();
    assert_eq!(denied.lane, "open");
    let tunnel = rows.iter().find(|r| r.decision == "allow").unwrap();
    assert_eq!(tunnel.lane, "open");
    assert!(tunnel.bytes_up > 0 && tunnel.bytes_down > 0, "{tunnel:?}");
}

/// Absolute-form POST with `payload` through the proxy; returns the status code.
async fn post_status(env: &Env, payload: &str) -> u16 {
    let mut s = crate::common::connect(env.proxy).await;
    let req = format!(
        "POST http://{}/x HTTP/1.1\r\nHost: {}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        env.up,
        env.up,
        auth(),
        payload.len()
    );
    crate::common::write_flushed(&mut s, req.as_bytes()).await;
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out)
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// Absolute-form request with `method` and `payload` as `token`; returns (status, body).
async fn send_as(env: &Env, token: &str, method: &str, path: &str, payload: &str) -> Reply {
    let mut s = crate::common::connect(env.proxy).await;
    let auth = format!(
        "Proxy-Authorization: Basic {}\r\n",
        base64::engine::general_purpose::STANDARD.encode(format!("agent:{token}"))
    );
    let req = format!(
        "{method} http://{}{path} HTTP/1.1\r\nHost: {}\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        env.up,
        env.up,
        payload.len()
    );
    crate::common::write_flushed(&mut s, req.as_bytes()).await;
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

/// (P4-EVAL-2, C-868, SEC-114) A turn of an eval conversation (its `auc_` credential carries
/// `eval_read_only`): every non-GET/HEAD request to a host that is not a model endpoint is refused
/// 403 `eval_read_only` before it leaves, is logged with that decision, and reaches no upstream;
/// reads pass; the same write with an ordinary context credential or the agent credential is
/// unchanged.
#[tokio::test]
async fn eval_turn_writes_are_refused_at_the_gateway() {
    let env = start(|_, _| Rows::default(), no_llm()).await;
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        let r = send_as(&env, EVAL_CTX, method, "/canary", "x").await;
        assert_eq!(r.status, 403, "{method}: {}", r.body);
        assert_eq!(
            r.json()["error"]["code"],
            "eval_read_only",
            "{method}: {}",
            r.body
        );
        // Never reached the upstream (its echo would list the path).
        assert!(!r.body.contains("path="), "{method}: {}", r.body);
    }
    // Reads pass.
    for method in ["GET", "HEAD"] {
        let r = send_as(&env, EVAL_CTX, method, "/canary", "").await;
        assert_eq!(r.status, 200, "{method}: {}", r.body);
    }
    // Unchanged for everything else, including the same write.
    for token in [TOKEN, BYO_CONTEXT, SPK_ALICE] {
        let r = send_as(&env, token, "POST", "/canary", "x").await;
        assert_eq!(r.status, 200, "{token}: {}", r.body);
        assert!(r.body.contains("path=/canary"), "{token}: {}", r.body);
    }
    env.log.flush().await;
    let rows = env.captured.0.lock().unwrap().clone();
    let refused = rows
        .iter()
        .filter(|x| x.decision == "eval_read_only")
        .collect::<Vec<_>>();
    assert_eq!(refused.len(), 4, "one logged refusal per write: {rows:?}");
    assert!(
        refused
            .iter()
            .all(|x| x.status == 403 && x.error_code.as_deref() == Some("eval_read_only")),
        "{refused:?}"
    );
}

/// The model provider's own calls are the turn itself: a POST to an LLM host passes with the eval
/// credential (the key is injected as for any turn).
#[tokio::test]
async fn eval_turn_model_calls_pass() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = l.local_addr().unwrap();
    let port = up.port();
    let env = start(
        |w, v| {
            let mut s = secret(w, "llm", json!({}), v);
            s.kind = "llm".into();
            s.llm_provider = Some("litellm".into());
            s.llm_auth_mode = Some("api_key".into());
            s.llm_endpoint_id = Some("central".into());
            s.host_pattern = format!("127.0.0.1:{port}");
            let mut rows = Rows::default();
            rows.ws.rules.push(rule(
                "llm",
                "allow",
                json!([{"type":"secrets","scope":"any","kind":"llm"}]),
                json!({}),
            ));
            rows.secrets.push(s);
            rows
        },
        LlmSection {
            enabled_providers: vec!["litellm".into()],
            provider_preference: vec![],
            dev_upstream_overrides: Default::default(),
            endpoints: vec![LlmEndpoint {
                id: "central".into(),
                provider: "litellm".into(),
                base_url: Some(format!("http://127.0.0.1:{port}")),
                ..Default::default()
            }],
        },
    )
    .await;
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let _ = auto::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(s), service_fn(upstream))
                    .await;
            });
        }
    });
    let env = Env { up, ..env };
    let r = send_as(&env, EVAL_CTX, "POST", "/v1/chat/completions", "{}").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.body.contains("authorization: Bearer s3cr3t"),
        "{}",
        r.body
    );
}

/// `gateway.condition_body_bytes`: a body condition beyond the buffered prefix does not
/// match; raising the limit makes it match.
#[tokio::test]
async fn condition_body_limit_is_configurable() {
    let mk = |w: &World, v: &SecretRef| {
        let s = secret(w, "s", json!({"kind":"bearer"}), v);
        let mut rows = Rows::default();
        rows.ws.default_action = "block".into();
        rows.ws.rules.push(rule(
            "grant",
            "allow",
            json!([{"type":"secret","id":s.id}]),
            json!({"conditions":[{"on":"body","op":"contains","value":"needle"}]}),
        ));
        rows.secrets.push(s);
        rows
    };
    let payload = format!("{}needle", "a".repeat(20_000));
    let small = start_with(mk, no_llm(), Some(4096)).await; // clamped up to APPROVAL_BODY_PEEK (16 KiB)
    assert_eq!(post_status(&small, &payload).await, 403, "limit 16 KiB");
    let big = start_with(mk, no_llm(), Some(32_768)).await;
    assert_eq!(post_status(&big, &payload).await, 200, "limit 32 KiB");
}

/// A block rule on an object holds whatever case the body writes a member name in: a receiver
/// that matches names without case acts on `Force` as `force`.
#[tokio::test]
async fn a_member_name_in_another_case_does_not_dodge_a_block_rule() {
    let env = start(
        |_, _| {
            let mut rows = Rows::default();
            rows.ws.rules.push(rule(
                "no-force",
                "block",
                json!([{"type":"network","host":"127.0.0.1"}]),
                json!({"conditions":[{"on":"body","op":"contains","value":"\"force\":true","json_pointer":"/target"}]}),
            ));
            rows
        },
        no_llm(),
    )
    .await;
    for body in [
        r#"{"target":{"force":true}}"#,
        r#"{"target":{"Force":true}}"#,
        r#"{"target":{"force":false,"Force":true}}"#,
    ] {
        assert_eq!(post_status(&env, body).await, 403, "{body}");
    }
    assert_eq!(
        post_status(&env, r#"{"target":{"force":false}}"#).await,
        200
    );
}

/// A block rule that names two members holds when the sender puts another member between them
/// in the object's sorted text.
#[tokio::test]
async fn a_member_put_between_the_named_ones_does_not_dodge_a_block_rule() {
    let env = start(
        |_, _| {
            let mut rows = Rows::default();
            rows.ws.rules.push(rule(
                "no-force-main",
                "block",
                json!([{"type":"network","host":"127.0.0.1"}]),
                json!({"conditions":[{"on":"body","op":"contains","value":"\"Force\":true,\"branch\":\"main\"","json_pointer":"/target"}]}),
            ));
            rows
        },
        no_llm(),
    )
    .await;
    for body in [
        r#"{"target":{"Force":true,"branch":"main"}}"#,
        r#"{"target":{"Force":true,"G":0,"branch":"main"}}"#,
    ] {
        assert_eq!(post_status(&env, body).await, 403, "{body}");
    }
    assert_eq!(
        post_status(&env, r#"{"target":{"Force":false,"G":0,"branch":"main"}}"#).await,
        200
    );
}

/// A receiver that coerces types acts on `"true"` or `1` as on `true`.
#[tokio::test]
async fn a_boolean_written_another_way_does_not_dodge_a_block_rule() {
    let env = start(
        |_, _| {
            let mut rows = Rows::default();
            rows.ws.rules.push(rule(
                "no-force",
                "block",
                json!([{"type":"network","host":"127.0.0.1"}]),
                json!({"conditions":[{"on":"body","op":"contains","value":"\"force\":true","json_pointer":"/target"}]}),
            ));
            rows
        },
        no_llm(),
    )
    .await;
    for body in [
        r#"{"target":{"force":true}}"#,
        r#"{"target":{"force":"true"}}"#,
        r#"{"target":{"force":1}}"#,
        r#"{"target":{"force":"1"}}"#,
    ] {
        assert_eq!(post_status(&env, body).await, 403, "{body}");
    }
    assert_eq!(
        post_status(&env, r#"{"target":{"force":"false"}}"#).await,
        200
    );
}

/// SEC-03: a rate-limited request never opens the secret (only the admitted ones do).
#[tokio::test]
async fn sec03_rate_limited_request_never_opens_the_secret() {
    let env = start(
        |w, v| {
            let s = secret(w, "s", json!({"kind":"bearer"}), v);
            let mut rows = Rows::default();
            rows.ws.rules.push(rule(
                "slow",
                "allow",
                json!([{"type":"secret","id":s.id}]),
                json!({"rate_limit":{"count":1,"per":"minute"}}),
            ));
            rows.secrets.push(s);
            rows
        },
        no_llm(),
    )
    .await;
    assert_eq!(get(&env, "/x", "").await.status, 200);
    assert_eq!(env.gets.load(Ordering::SeqCst), 1);
    let r = get(&env, "/x", "").await;
    assert_eq!(r.status, 429, "{}", r.body);
    assert_eq!(
        env.gets.load(Ordering::SeqCst),
        1,
        "a rate-limited request must not open the credential"
    );
}

/// SEC-04(a): a granted credential is injected only on the host/path its pattern serves.
#[tokio::test]
async fn sec04_injection_only_where_the_secret_pattern_serves() {
    // Host pattern names a different host: never opened, never injected.
    let env = start(
        |w, v| {
            let mut s = secret(w, "s", json!({"kind":"bearer"}), v);
            s.host_pattern = "other.example.invalid".into();
            let mut rows = Rows::default();
            rows.ws.rules.push(allow_secret(&s));
            rows.secrets.push(s);
            rows
        },
        no_llm(),
    )
    .await;
    let r = get(&env, "/x", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        !r.body.to_lowercase().contains("authorization:"),
        "{}",
        r.body
    );
    assert_eq!(env.gets.load(Ordering::SeqCst), 0);
    // Path pattern: served path injects, other path does not.
    let env = start(
        |w, v| {
            let mut s = secret(w, "s", json!({"kind":"bearer"}), v);
            s.path_pattern = Some("/api/**".into());
            let mut rows = Rows::default();
            rows.ws.rules.push(allow_secret(&s));
            rows.secrets.push(s);
            rows
        },
        no_llm(),
    )
    .await;
    let r = get(&env, "/other", "").await;
    assert!(
        !r.body.to_lowercase().contains("authorization:"),
        "{}",
        r.body
    );
    assert_eq!(env.gets.load(Ordering::SeqCst), 0);
    let r = get(&env, "/api/x", "").await;
    assert!(
        r.body.contains("authorization: Bearer s3cr3t"),
        "{}",
        r.body
    );
}

// ---- (phase 2, RFE-025, SEC-52) require context credentials ----------------

#[tokio::test]
async fn byo_require_context_refuses_aug_only_when_a_credential_would_be_injected() {
    let env = start(grant_env(json!({"kind":"bearer"})), no_llm()).await;
    // Plain agent credential: injected as before.
    assert_eq!(get(&env, "/x", "").await.status, 200);
    let fetched = env.gets.load(Ordering::SeqCst);
    // aug_ of an agent that requires context credentials: refused before any value is fetched.
    let r = get_as(&env, BYO_CTX_REQ, "/x", "").await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "context_credential_required");
    assert_eq!(
        r.json()["error"]["details"]["mint"],
        "POST /v1/agent/context-credentials"
    );
    assert_eq!(env.gets.load(Ordering::SeqCst), fetched, "no value fetched");
    // auc_ credentials pass and receive the credential.
    let r = get_as(&env, BYO_CONTEXT, "/x", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.body.contains("authorization: Bearer s3cr3t"),
        "{}",
        r.body
    );
    env.log.flush().await;
    let rows = env.captured.0.lock().unwrap().clone();
    // The labelled run is on the request-log row of the injected request.
    assert!(
        rows.iter().any(|x| x.status == 200
            && x.credential_kind == "context"
            && x.context_label.as_deref() == Some("aurora run: make test")),
        "context label in the request log: {rows:?}"
    );
    assert!(
        rows.iter().any(|x| x.status == 403
            && x.decision == "blocked"
            && x.error_code.as_deref() == Some("context_credential_required")),
        "refusal is in the request log"
    );
}

#[tokio::test]
async fn byo_require_context_leaves_uncredentialed_traffic_alone() {
    // A secret exists but no allow rule selects it: nothing would be injected.
    let env = start(
        |w, v| {
            let s = secret(w, "s", json!({"kind":"bearer"}), v);
            Rows {
                secrets: vec![s],
                ..Rows::default()
            }
        },
        no_llm(),
    )
    .await;
    let r = get_as(&env, BYO_CTX_REQ, "/x", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!r.body.contains("s3cr3t"));
}

// ---- (phase 2, RFE-005, SEC-44) policy `user` identities bind to the speaker -----------

/// An allow rule naming Alice injects the credential only on turns Alice spoke: same agent,
/// another speaker, an agent credential, boot-like and BYO-context traffic get nothing.
#[tokio::test]
async fn sec44_user_allow_rule_injects_only_for_its_speaker() {
    let env = start(
        |w, v| {
            let s = secret(w, "s", json!({"kind":"bearer"}), v);
            let mut grant = allow_secret(&s);
            grant.identities = json!([{"kind":"user","id":ALICE}]);
            let mut rows = Rows::default();
            rows.ws.rules.push(grant);
            rows.secrets.push(s);
            rows
        },
        no_llm(),
    )
    .await;
    let r = get_as(&env, SPK_ALICE, "/x", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.body.contains("authorization: Bearer s3cr3t"),
        "alice's turn gets the credential: {}",
        r.body
    );
    let fetched = env.gets.load(Ordering::SeqCst);
    for (who, token) in [
        ("another speaker", SPK_BOB),
        ("agent credential", TOKEN),
        ("BYO context", BYO_CONTEXT),
    ] {
        let r = get_as(&env, token, "/x", "").await;
        assert!(
            !r.body.contains("s3cr3t"),
            "{who} must not receive alice's credential: {}",
            r.body
        );
    }
    assert_eq!(
        env.gets.load(Ordering::SeqCst),
        fetched,
        "the value is never even fetched for non-matching traffic"
    );
    env.log.flush().await;
    let rows = env.captured.0.lock().unwrap().clone();
    // The speaker is recorded on the request-log row (03 `request_log.speaker_user_id`).
    assert!(
        rows.iter()
            .any(|x| x.credential_kind == "context" && x.speaker_user_id == Some(ALICE)),
        "speaker in the request log: {rows:?}"
    );
    // Each row is attributed to its own turn's speaker; speakerless traffic carries none.
    assert!(
        rows.iter().all(|x| match x.credential_kind {
            "agent" => x.speaker_user_id.is_none(),
            _ => matches!(x.speaker_user_id, Some(ALICE | BOB) | None),
        }),
        "attribution: {rows:?}"
    );
    assert!(
        rows.iter().any(|x| x.speaker_user_id == Some(BOB)),
        "bob's request is attributed to bob, not alice"
    );
}

/// A block rule naming Alice hits only Alice's turns; speakerless traffic is not hers
/// (07 §Rule anatomy: to restrict it, write an agent or empty identity).
#[tokio::test]
async fn sec44_user_block_rule_does_not_match_speakerless_traffic() {
    let env = start(
        |w, v| {
            let s = secret(w, "s", json!({"kind":"bearer"}), v);
            let mut block = rule(
                "no-alice",
                "block",
                json!([{"type":"network","host":"127.0.0.1"}]),
                json!({}),
            );
            block.identities = json!([{"kind":"user","id":ALICE}]);
            let mut rows = Rows::default();
            rows.ws.rules.push(block);
            rows.ws.rules.push(allow_secret(&s));
            rows.secrets.push(s);
            rows
        },
        no_llm(),
    )
    .await;
    assert_eq!(get_as(&env, SPK_ALICE, "/x", "").await.status, 403);
    for token in [SPK_BOB, TOKEN, BYO_CONTEXT] {
        let r = get_as(&env, token, "/x", "").await;
        assert_eq!(r.status, 200, "{token}: {}", r.body);
    }
}

// ---- P4-CNT / SEC-62: shared rule quotas ----------------------------------------------------

/// A shared store that can be switched off (a stopped Redis / a broken pool).
struct SwitchStore {
    down: std::sync::atomic::AtomicBool,
    inner: aurora_counters::MemoryStore,
}

impl SwitchStore {
    fn new() -> Arc<Self> {
        // (FIX-325) A fixed clock: the quota is a minute window aligned to the wall clock, so with the real
        // one a test whose requests straddled a minute boundary saw a fresh window and let one more through
        // ("two gateways share one count": left 4, right 3, run 46291189939).
        Arc::new(Self {
            down: std::sync::atomic::AtomicBool::new(false),
            inner: aurora_counters::MemoryStore::with_clock(Arc::new(|| 1_700_000_000_000)),
        })
    }
    fn gate(&self) -> Result<(), aurora_counters::CounterError> {
        if self.down.load(Ordering::Relaxed) {
            Err(aurora_counters::CounterError::Unavailable("stopped".into()))
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl aurora_counters::CounterStore for SwitchStore {
    fn backend(&self) -> &'static str {
        "switch"
    }
    async fn fixed_window_peek(
        &self,
        p: &[aurora_counters::WindowProbe],
    ) -> Result<Vec<u64>, aurora_counters::CounterError> {
        self.gate()?;
        self.inner.fixed_window_peek(p).await
    }
    async fn fixed_window_consume(
        &self,
        u: &[aurora_counters::WindowUnit],
    ) -> Result<aurora_counters::Verdict, aurora_counters::CounterError> {
        self.gate()?;
        self.inner.fixed_window_consume(u).await
    }
    async fn bucket_take(
        &self,
        t: &[aurora_counters::BucketTake],
    ) -> Result<aurora_counters::Verdict, aurora_counters::CounterError> {
        self.gate()?;
        self.inner.bucket_take(t).await
    }
    async fn health(&self) -> Result<(), aurora_counters::CounterError> {
        self.gate()
    }
}

fn shared_rate(
    store: &Arc<SwitchStore>,
    policy: aurora_counters::ClassPolicy,
) -> aurora_gateway::ratelimit::RuleCounters {
    let g: Arc<dyn aurora_counters::CounterStore> = Arc::new(aurora_counters::Guarded::new(
        store.clone(),
        aurora_counters::BreakerConfig {
            failures: 3,
            cooldown: Duration::from_millis(300),
            timeout: Duration::from_millis(200),
        },
    ));
    aurora_gateway::ratelimit::RuleCounters::shared(aurora_counters::ClassCounters::new(
        g, "gateway", policy,
    ))
}

/// Two gateway replicas (same agent and rule, own handler state) over one store, `count`
/// requests per minute.
async fn two_gateways(
    store: Option<&Arc<SwitchStore>>,
    policy: aurora_counters::ClassPolicy,
    count: u32,
) -> (Env, Env) {
    let r = rule(
        "quota",
        "allow",
        json!([{"type":"network","host":"127.0.0.1"}]),
        json!({"rate_limit":{"count":count,"per":"minute"}}),
    );
    let rows = |r: &PolicyRuleRow| {
        let r = r.clone();
        move |_: &World, _: &SecretRef| {
            let mut rows = Rows::default();
            rows.ws.rules.push(r);
            rows
        }
    };
    if let Some(s) = store {
        RATE.with(|c| *c.borrow_mut() = Some(shared_rate(s, policy)));
    }
    let a = start(rows(&r), no_llm()).await;
    WORLD.with(|w| *w.borrow_mut() = Some(a.w.clone()));
    if let Some(s) = store {
        RATE.with(|c| *c.borrow_mut() = Some(shared_rate(s, policy)));
    }
    let b = start(rows(&r), no_llm()).await;
    (a, b)
}

#[tokio::test]
async fn shared_rule_quota_equals_the_limit_not_n_times() {
    let store = SwitchStore::new();
    let (a, b) = two_gateways(Some(&store), aurora_counters::ClassPolicy::Local, 3).await;
    let mut ok = 0;
    for i in 0..8 {
        let env = if i % 2 == 0 { &a } else { &b };
        let r = get(env, "/x", "").await;
        match r.status {
            200 => ok += 1,
            429 => assert_eq!(r.json()["error"]["code"], "rate_limited"),
            s => panic!("{s}: {}", r.body),
        }
    }
    assert_eq!(ok, 3, "two gateways share one count");
    // Refused requests still get a request-log row and no counter_fallback.
    a.log.flush().await;
    b.log.flush().await;
    let rows: Vec<_> = a
        .captured
        .0
        .lock()
        .unwrap()
        .iter()
        .chain(b.captured.0.lock().unwrap().iter())
        .cloned()
        .collect();
    assert_eq!(rows.iter().filter(|r| r.status == 429).count(), 5);
    assert!(
        rows.iter()
            .all(|r| r.error_code.as_deref() != Some("counter_fallback"))
    );
}

#[tokio::test]
async fn memory_default_two_gateways_allow_n_times() {
    // No shared store: today's per-replica counting (proves the default is unchanged).
    let (a, b) = two_gateways(None, aurora_counters::ClassPolicy::Local, 2).await;
    let mut ok = 0;
    for i in 0..8 {
        let env = if i % 2 == 0 { &a } else { &b };
        if get(env, "/x", "").await.status == 200 {
            ok += 1;
        }
    }
    assert_eq!(ok, 4);
}

#[tokio::test]
async fn store_down_local_keeps_the_per_replica_quota_and_logs_the_fallback() {
    let store = SwitchStore::new();
    store.down.store(true, Ordering::Relaxed);
    let (a, _b) = two_gateways(Some(&store), aurora_counters::ClassPolicy::Local, 2).await;
    let statuses = [
        get(&a, "/x", "").await.status,
        get(&a, "/x", "").await.status,
        get(&a, "/x", "").await.status,
    ];
    assert_eq!(statuses, [200, 200, 429], "never unlimited, never a 503");
    a.log.flush().await;
    let rows = a.captured.0.lock().unwrap().clone();
    let allowed: Vec<_> = rows.iter().filter(|r| r.status == 200).collect();
    assert_eq!(allowed.len(), 2);
    assert!(
        allowed
            .iter()
            .all(|r| r.error_code.as_deref() == Some("counter_fallback")),
        "{rows:?}"
    );
}

#[tokio::test]
async fn store_down_closed_refuses_503_counter_unavailable_only_for_rate_limited_rules() {
    let store = SwitchStore::new();
    store.down.store(true, Ordering::Relaxed);
    let (a, _b) = two_gateways(Some(&store), aurora_counters::ClassPolicy::Closed, 2).await;
    for _ in 0..3 {
        let r = get(&a, "/x", "").await;
        assert_eq!(r.status, 503, "{}", r.body);
        assert_eq!(r.json()["error"]["code"], "counter_unavailable");
        assert_eq!(r.json()["error"]["details"]["limiter"], "gateway_rule");
        assert!(
            r.head.to_lowercase().contains("retry-after: 5"),
            "{}",
            r.head
        );
    }
    // The same gateway with a rule that has no rate limit is unaffected.
    RATE.with(|c| {
        *c.borrow_mut() = Some(shared_rate(&store, aurora_counters::ClassPolicy::Closed))
    });
    let plain = start(
        |_, _| {
            let mut rows = Rows::default();
            rows.ws.rules.push(rule(
                "plain",
                "allow",
                json!([{"type":"network","host":"127.0.0.1"}]),
                json!({}),
            ));
            rows
        },
        no_llm(),
    )
    .await;
    assert_eq!(get(&plain, "/x", "").await.status, 200);
    // Recovery: the store comes back and the shared limit applies again.
    store.down.store(false, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(get(&a, "/x", "").await.status, 200);
}

#[tokio::test]
async fn blocked_request_consumes_nothing_from_the_shared_store() {
    let store = SwitchStore::new();
    RATE.with(|c| *c.borrow_mut() = Some(shared_rate(&store, aurora_counters::ClassPolicy::Local)));
    let env = start(
        |_, _| {
            let mut rows = Rows::default();
            // Org block beats the workspace rate-limited allow (stricter wins).
            rows.org.rules.push(rule(
                "deny",
                "block",
                json!([{"type":"network","host":"127.0.0.1"}]),
                json!({}),
            ));
            rows.ws.rules.push(rule(
                "quota",
                "allow",
                json!([{"type":"network","host":"127.0.0.1"}]),
                json!({"rate_limit":{"count":1,"per":"minute"}}),
            ));
            rows
        },
        no_llm(),
    )
    .await;
    for _ in 0..3 {
        assert_eq!(get(&env, "/x", "").await.status, 403);
    }
    assert!(
        store.inner.keys().is_empty(),
        "a blocked request consumes nothing"
    );
}

/// CONNECT to `target` through the proxy, MITM TLS inside, one GET (FIX-104: the TLS lane).
async fn get_tunnel(env: &Env, target: SocketAddr, path_and_query: &str, extra: &str) -> Reply {
    use rustls::pki_types::ServerName;
    let mut s = crate::common::connect(env.proxy).await;
    let a = auth();
    s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{a}\r\n").as_bytes())
        .await
        .unwrap();
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert!(s.read(&mut b).await.unwrap() > 0, "eof in CONNECT head");
        head.push(b[0]);
    }
    assert!(String::from_utf8_lossy(&head).contains(" 200"), "{head:?}");
    let cfg = crate::common::client_config(&crate::common::trust_pem(env.proxy), &[b"http/1.1"]);
    let mut t = tokio_rustls::TlsConnector::from(cfg)
        .connect(ServerName::try_from("127.0.0.1".to_owned()).unwrap(), s)
        .await
        .unwrap();
    let req = format!(
        "GET {path_and_query} HTTP/1.1\r\nHost: {target}\r\n{extra}Connection: close\r\n\r\n"
    );
    t.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), t.read_to_end(&mut out)).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    Reply {
        status: head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        head: head.to_owned(),
        body: dechunk(body),
    }
}

/// (FIX-104, D-180, SEC-04) Without `gateway.insecure_loopback_injection` a claimed host's
/// credential leaves only over TLS to the claimed port (443 when the claim names none): plain
/// HTTP and any other port are uncredentialed requests.
#[tokio::test]
async fn sec04_injection_only_over_tls_to_the_claimed_port() {
    NO_INSECURE.with(|c| c.set(true));
    UP_TLS.with(|c| c.set(true));
    let env = start(grant_env(json!({"kind":"bearer"})), no_llm()).await;
    let tls = env.tls_up.unwrap();
    let injected = |r: &Reply| r.body.contains("authorization: Bearer s3cr3t");
    // A claim naming no port means 443: neither plain HTTP nor the TLS server's port gets it.
    let r = get(&env, "/x", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!r.body.contains("s3cr3t"), "plain http: {}", r.body);
    let r = get_tunnel(&env, tls, "/x", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!r.body.contains("s3cr3t"), "tls, other port: {}", r.body);
    assert_eq!(env.gets.load(Ordering::SeqCst), 0, "nothing was decrypted");
    // A claim naming the port: TLS to it is injected, plain HTTP to the other port is not.
    env.src.0.lock().unwrap().secrets[0].host_pattern = format!("127.0.0.1:{}", tls.port());
    env.resolver.cache().invalidate(&Invalidate {
        scope: Scope::Workspace(env.w.ws),
    });
    let r = get_tunnel(&env, tls, "/x", "").await;
    assert!(injected(&r), "claimed port over TLS: {}", r.body);
    let r = get(&env, "/x", "").await;
    assert!(!r.body.contains("s3cr3t"), "unclaimed port: {}", r.body);
}

/// (FIX-104, D-180) A governed LLM key goes only to the exact scheme, host and port the operator
/// configured as the endpoint's base URL.
#[tokio::test]
async fn sec04_llm_key_only_to_the_configured_origin() {
    for (scheme, expect_key) in [("http", true), ("https", false)] {
        NO_INSECURE.with(|c| c.set(true));
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = l.local_addr().unwrap();
        let llm = LlmSection {
            enabled_providers: vec!["litellm".into()],
            provider_preference: vec![],
            dev_upstream_overrides: Default::default(),
            endpoints: vec![LlmEndpoint {
                id: "central".into(),
                provider: "litellm".into(),
                base_url: Some(format!("{scheme}://127.0.0.1:{}", up.port())),
                ..Default::default()
            }],
        };
        let env = start(
            |w, v| {
                let mut s = secret(w, "llm", json!({}), v);
                s.kind = "llm".into();
                s.llm_provider = Some("litellm".into());
                s.llm_auth_mode = Some("api_key".into());
                s.llm_endpoint_id = Some("central".into());
                s.host_pattern = format!("127.0.0.1:{}", up.port());
                let mut rows = Rows::default();
                rows.ws.rules.push(rule(
                    "llm",
                    "allow",
                    json!([{"type":"secrets","scope":"any","kind":"llm"}]),
                    json!({}),
                ));
                rows.secrets.push(s);
                rows
            },
            llm,
        )
        .await;
        tokio::spawn(async move {
            loop {
                let (s, _) = l.accept().await.unwrap();
                tokio::spawn(async move {
                    let _ = auto::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(s), service_fn(upstream))
                        .await;
                });
            }
        });
        let env = Env { up, ..env };
        let r = get(&env, "/v1/models", "").await;
        assert_eq!(
            r.body.contains("authorization: Bearer s3cr3t"),
            expect_key,
            "configured {scheme}, requested http: {}",
            r.body
        );
        if !expect_key {
            assert_eq!(env.gets.load(Ordering::SeqCst), 0, "no key was decrypted");
        }
    }
}

/// (FIX-104, SEC-01) A response that carries a credential the gateway put in the URL (path,
/// query, raw or percent-encoded; headers or the first 64 KiB of the body) never reaches the
/// agent: 502 `upstream_echoed_credential`.
#[tokio::test]
async fn sec01_an_upstream_echoing_a_url_credential_is_withheld() {
    let env = start(
        grant_env(json!({"kind":"path_template","prefix":"/bot"})),
        no_llm(),
    )
    .await;
    let r = get(&env, "/botPLACEHOLDER/send", "").await;
    assert_eq!(r.status, 502, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "upstream_echoed_credential");
    assert!(!r.body.contains("s3cr3t") && !r.head.contains("s3cr3t"));
    let env = start(
        grant_env(json!({"kind":"query","name":"api_key","format":"{value}"})),
        no_llm(),
    )
    .await;
    // The query echoed in a body ...
    let r = get(&env, "/x", "").await;
    assert_eq!(r.status, 502, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "upstream_echoed_credential");
    // ... and in a `Location` header.
    let r = get(&env, "/redir", "").await;
    assert_eq!(r.status, 502, "{}", r.head);
    assert!(
        !r.head.to_ascii_lowercase().contains("s3cr3t"),
        "{}",
        r.head
    );
    assert_eq!(r.json()["error"]["code"], "upstream_echoed_credential");
    // A credential in a header is not searched for (the check is for URL-placed ones).
    let env = start(grant_env(json!({"kind":"bearer"})), no_llm()).await;
    let r = get(&env, "/x", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
}

/// (D-178, Q-R5-14) A block names the rule and the workspace policy URL for a workspace rule; an
/// organization rule is answered generically.
#[tokio::test]
async fn a_blocking_org_rule_is_not_named_to_the_agent() {
    let env = start(
        |_, _| {
            let mut rows = Rows::default();
            rows.org.rules.push(rule(
                "org-secret-rule-name",
                "block",
                json!([{"type":"network","host":"127.0.0.1"}]),
                json!({}),
            ));
            rows
        },
        no_llm(),
    )
    .await;
    let r = get(&env, "/x", "").await;
    assert_eq!(r.status, 403, "{}", r.body);
    let j = r.json();
    assert_eq!(j["error"]["code"], "blocked_by_policy", "{}", r.body);
    assert!(!r.body.contains("org-secret-rule-name"), "{}", r.body);
    assert!(
        j["error"]["details"].get("rule_name").is_none(),
        "{}",
        r.body
    );
    assert!(
        j["error"]["details"].get("manage_url").is_none(),
        "{}",
        r.body
    );
    assert!(!r.body.contains("/policy"), "no policy URL: {}", r.body);
    // The workspace rule keeps naming itself (`blocks_and_never_decrypts`).
    let env = start(
        |_, _| {
            let mut rows = Rows::default();
            rows.ws
                .rules
                .push(rule("ws-rule", "block", json!([]), json!({})));
            rows
        },
        no_llm(),
    )
    .await;
    let j = get(&env, "/x", "").await.json();
    assert_eq!(j["error"]["details"]["rule_name"], "ws-rule");
    assert!(j["error"]["details"]["manage_url"].is_string());
}

/// (FIX-104) A cached plaintext does not outlive the invalidation the API publishes when a secret
/// is revoked: the next decision opens the vault again.
#[tokio::test]
async fn invalidation_drops_the_cached_plaintext() {
    let env = start(grant_env(json!({"kind":"bearer"})), no_llm()).await;
    assert_eq!(get(&env, "/x", "").await.status, 200);
    assert_eq!(get(&env, "/x", "").await.status, 200);
    assert_eq!(
        env.gets.load(Ordering::SeqCst),
        1,
        "second request served from the cache"
    );
    // The API's secret-revoke notification names the secret's scope (workspace or organization).
    let ev = Invalidate {
        scope: Scope::Workspace(env.w.ws),
    };
    env.plaintext.invalidate(&ev);
    env.resolver.cache().invalidate(&ev);
    assert_eq!(get(&env, "/x", "").await.status, 200);
    assert_eq!(
        env.gets.load(Ordering::SeqCst),
        2,
        "the cached plaintext was dropped"
    );
}
