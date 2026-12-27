#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! A WebSocket (and a streamed answer) keeps its place in the tunnel registry and under the
//! tunnel caps for as long as it carries traffic, so a freeze, a revoked credential or a token's
//! end closes it.

use async_trait::async_trait;
use aurora_gateway::auth::{CredentialKind, CredentialResolver, RequestIdentity, ResolveError};
use aurora_gateway::byo::TunnelRegistry;
use aurora_gateway::ca::{self, Ca};
use aurora_gateway::guard::Guard;
use aurora_gateway::invalidation::{Invalidatable, Invalidate, Scope};
use aurora_gateway::pipeline::{Outcome, PipelineRequest, PushHeld, RequestHandler, TunnelReport};
use aurora_gateway::proxy::{ByoParts, Proxy, ProxyParts, TunnelLimits};
use base64::Engine;
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use uuid::Uuid;

/// `aub_boot` (no deadline, browser capability) and `aug_agent` (an agent token with a deadline).
struct Creds {
    frozen: Mutex<bool>,
    revoked: Mutex<HashSet<Uuid>>,
    deadline: Mutex<Instant>,
    /// Set: the next resolution freezes right after it has read the credential.
    freeze_after_resolve: Mutex<Option<Arc<TunnelRegistry>>>,
    /// Re-reads by the registry.
    reread: AtomicUsize,
}

impl Creds {
    fn identity(n: u128) -> RequestIdentity {
        let id = Uuid::from_u128(n);
        RequestIdentity {
            credential_id: id,
            kind: if n == 2 {
                CredentialKind::Agent
            } else {
                CredentialKind::Boot
            },
            agent_id: id,
            workspace_id: id,
            org_id: id,
            conversation_id: None,
            turn_id: None,
            trace_context: None,
            context_label: None,
            speaker_user_id: None,
            speaker_group_ids: Vec::new(),
            capabilities: vec!["browser".to_owned()],
            byo: None,
        }
    }

    fn check(&self, i: RequestIdentity) -> Result<Option<RequestIdentity>, ResolveError> {
        if *self.frozen.lock().unwrap() {
            return Err(ResolveError::Frozen { level: "agent" });
        }
        if self.revoked.lock().unwrap().contains(&i.credential_id) {
            return Ok(None);
        }
        Ok(Some(i))
    }
}

const TOKENS: [&str; 2] = ["aub_boot", "aug_agent"];

#[async_trait]
impl CredentialResolver for Creds {
    async fn resolve(&self, token: &str) -> Result<Option<RequestIdentity>, ResolveError> {
        match TOKENS.iter().position(|t| *t == token) {
            Some(i) => {
                let found = self.check(Self::identity(i as u128 + 1));
                if let Some(tunnels) = self.freeze_after_resolve.lock().unwrap().take() {
                    *self.frozen.lock().unwrap() = true;
                    tunnels.invalidate(&Invalidate { scope: Scope::All });
                }
                found
            }
            None => Ok(None),
        }
    }
    async fn resolve_credential(&self, id: Uuid) -> Result<Option<RequestIdentity>, ResolveError> {
        self.reread.fetch_add(1, Ordering::SeqCst);
        self.check(Self::identity(id.as_u128()))
    }
    fn token_deadline(&self, credential: Uuid) -> Option<Instant> {
        (credential.as_u128() == 2).then(|| *self.deadline.lock().unwrap())
    }
}

#[derive(Default)]
struct Closed(Mutex<Vec<(u64, u64)>>);

/// What a held request did: `/held` and `git-receive-pack` wait here for an approval.
#[derive(Default)]
struct Hold {
    approve: Notify,
    waiting: AtomicBool,
    /// The decision was dropped before it was made (the real handler abandons its approval).
    abandoned: AtomicBool,
}

struct Waiting<'a>(&'a Hold, bool);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if !self.1 {
            self.0.abandoned.store(true, Ordering::SeqCst);
        }
    }
}

struct Handler(Arc<Closed>, Arc<Hold>);

#[async_trait]
impl RequestHandler for Handler {
    async fn handle(&self, req: PipelineRequest) -> Outcome {
        let push = req.path.ends_with("/git-receive-pack");
        if push || req.path == "/held" {
            if let Some(signal) = &req.push {
                signal.set_sideband();
                signal.held(PushHeld {
                    timeout: Duration::from_secs(60),
                    app: "git".to_owned(),
                });
            }
            let mut waiting = Waiting(&self.1, false);
            self.1.waiting.store(true, Ordering::SeqCst);
            self.1.approve.notified().await;
            waiting.1 = true;
        }
        Outcome::Forward(req.into_prepared())
    }

    fn tunnel_closed(&self, r: TunnelReport) {
        self.0.0.lock().unwrap().push((r.bytes_up, r.bytes_down));
    }
}

/// What reached the upstreams.
#[derive(Default)]
struct Seen {
    requests: AtomicUsize,
    /// Body bytes of `/early` and `/late`, and whether that stream has ended.
    bytes: AtomicUsize,
    ended: AtomicBool,
}

async fn count<S: AsyncRead + Unpin>(mut s: S, seen: &Seen) {
    let mut buf = [0u8; 256];
    while let Ok(n @ 1..) = s.read(&mut buf).await {
        seen.bytes.fetch_add(n, Ordering::SeqCst);
    }
    seen.ended.store(true, Ordering::SeqCst);
}

const SWITCHING: &str = "HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\n\
                         Upgrade: websocket\r\n\r\n";

/// Answers a WebSocket request with `101` and echoes; `/stream` sends one chunk of an answer that
/// never ends; `/early` answers at once, empty, and reads on; `/late` does so with a `101`;
/// `git-receive-pack` breaks off an answer of a stated length; anything else is a short `200`.
async fn upstream<S: AsyncRead + AsyncWrite + Unpin>(mut s: S, seen: Arc<Seen>) {
    let Some(head) = read_head(&mut s).await else {
        return;
    };
    seen.requests.fetch_add(1, Ordering::SeqCst);
    let early = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
    if head.contains("/early") || head.contains("/late") {
        let answer = if head.contains("/late") {
            SWITCHING
        } else {
            early
        };
        if s.write_all(answer.as_bytes()).await.is_ok() && s.flush().await.is_ok() {
            count(s, &seen).await;
        }
    } else if head.contains("/flood") {
        let start = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        let chunk = format!("10000\r\n{}\r\n", "x".repeat(0x10000));
        let mut ok = s.write_all(start.as_bytes()).await.is_ok();
        while ok {
            ok = s.write_all(chunk.as_bytes()).await.is_ok();
        }
        seen.ended.store(true, Ordering::SeqCst);
    } else if head.contains("/git-receive-pack") {
        let short = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n0008NAK\n";
        let _ = s.write_all(short.as_bytes()).await;
        let _ = s.shutdown().await;
    } else if head.to_ascii_lowercase().contains("upgrade: websocket") {
        if s.write_all(SWITCHING.as_bytes()).await.is_ok() {
            echo(s).await;
        }
    } else if head.contains("/stream") {
        let start = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nfirst\r\n";
        if s.write_all(start.as_bytes()).await.is_ok() && s.flush().await.is_ok() {
            std::future::pending::<()>().await;
        }
    } else {
        let _ = s
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await;
        let _ = s.shutdown().await;
    }
}

async fn echo<S: AsyncRead + AsyncWrite + Unpin>(mut s: S) {
    let mut buf = [0u8; 256];
    while let Ok(n) = s.read(&mut buf).await {
        if n == 0 || s.write_all(&buf[..n]).await.is_err() || s.flush().await.is_err() {
            break;
        }
    }
}

async fn read_head<S: AsyncRead + Unpin>(s: &mut S) -> Option<String> {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if !matches!(s.read(&mut b).await, Ok(1)) {
            return None;
        }
        head.push(b[0]);
    }
    Some(String::from_utf8_lossy(&head).into_owned())
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

struct Env {
    proxy: SocketAddr,
    https: SocketAddr,
    http: SocketAddr,
    /// A raw echo, for the open lane.
    raw: SocketAddr,
    gw_pem: String,
    creds: Arc<Creds>,
    tunnels: Arc<TunnelRegistry>,
    closed: Arc<Closed>,
    hold: Arc<Hold>,
    seen: Arc<Seen>,
}

async fn listen() -> (TcpListener, SocketAddr) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    (l, a)
}

/// The proxy with a tunnel registry, as the service wires it.
async fn start(per_credential: usize) -> Env {
    let up_ca = ca::generate("up").unwrap();
    let cfg = Ca::from_pem(&up_ca.cert_pem, &up_ca.key_pem)
        .unwrap()
        .server_config("127.0.0.1")
        .unwrap();
    let seen = Arc::new(Seen::default());
    let (l, https) = listen().await;
    let tls_seen = seen.clone();
    tokio::spawn(async move {
        let acc = TlsAcceptor::from(cfg);
        while let Ok((s, _)) = l.accept().await {
            let acc = acc.clone();
            let seen = tls_seen.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acc.accept(s).await {
                    upstream(tls, seen).await;
                }
            });
        }
    });
    let (l, http) = listen().await;
    let plain_seen = seen.clone();
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            tokio::spawn(upstream(s, plain_seen.clone()));
        }
    });
    let (l, raw) = listen().await;
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            tokio::spawn(echo(s));
        }
    });
    let creds = Arc::new(Creds {
        frozen: Mutex::new(false),
        revoked: Mutex::default(),
        deadline: Mutex::new(Instant::now() + Duration::from_secs(3600)),
        freeze_after_resolve: Mutex::default(),
        reread: AtomicUsize::new(0),
    });
    let hold = Arc::new(Hold::default());
    let gw = ca::generate("gw").unwrap();
    let (l, proxy) = listen().await;
    let guard = Arc::new(Guard::new(&["127.0.0.0/8".to_owned()], vec![proxy]).unwrap());
    let (gw_ca, tls) = crate::common::gateway_tls(&gw, proxy);
    let tunnels = TunnelRegistry::new(creds.clone(), "https://aurora.test");
    let closed = Arc::new(Closed::default());
    let p = Proxy::with_byo(
        ProxyParts {
            ca: gw_ca,
            tls,
            resolver: creds.clone(),
            handler: Arc::new(Handler(closed.clone(), hold.clone())),
            guard,
            header_timeout: Duration::from_secs(5),
            extra_ca_pem: Some(up_ca.cert_pem.into_bytes()),
            egress_proxy: None,
        },
        ByoParts {
            external_url: "https://aurora.test".into(),
            tunnels: Some(tunnels.clone()),
            tunnel_limits: TunnelLimits {
                per_credential,
                ..TunnelLimits::default()
            },
            ..ByoParts::default()
        },
    )
    .unwrap();
    tokio::spawn(p.run(l, std::future::pending()));
    Env {
        proxy,
        https,
        http,
        raw,
        gw_pem: gw.cert_pem,
        creds,
        tunnels,
        closed,
        hold,
        seen,
    }
}

fn auth(user: &str, token: &str) -> String {
    let v = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{token}"));
    format!("Proxy-Authorization: Basic {v}\r\n")
}

/// Sends a head and reads the answer's head.
async fn send(s: &mut dyn Io, head: &str) -> (u16, String) {
    s.write_all(head.as_bytes()).await.unwrap();
    s.flush().await.unwrap();
    let mut s = s;
    let got = read_head(&mut s).await.expect("an answer");
    let status = got.split(' ').nth(1).unwrap().parse().unwrap();
    (status, got)
}

async fn connect(env: &Env, user: &str, token: &str, target: SocketAddr) -> (u16, Box<dyn Io>) {
    let mut s: Box<dyn Io> = Box::new(crate::common::connect(env.proxy).await);
    let a = auth(user, token);
    let head = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{a}\r\n");
    let (status, _) = send(&mut *s, &head).await;
    (status, s)
}

const UPGRADE: &str = "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
                       Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";

/// How a WebSocket (or any request) goes through the proxy.
#[derive(Debug, Clone, Copy)]
enum Via {
    Tls,
    Plain,
}

/// One request through `via`; returns the answer's status and head, and the stream.
async fn request(
    env: &Env,
    via: Via,
    token: &str,
    path: &str,
    extra: &str,
) -> (u16, String, Box<dyn Io>) {
    let (mut s, head): (Box<dyn Io>, String) = match via {
        Via::Tls => {
            let t = env.https;
            let (status, s) = connect(env, "agent", token, t).await;
            assert_eq!(status, 200, "CONNECT");
            let tls = TlsConnector::from(crate::common::client_config(&env.gw_pem, &[b"http/1.1"]))
                .connect(rustls::pki_types::ServerName::IpAddress(t.ip().into()), s)
                .await
                .unwrap();
            (
                Box::new(tls),
                format!("GET {path} HTTP/1.1\r\nHost: {t}\r\n{extra}\r\n"),
            )
        }
        Via::Plain => {
            let t = env.http;
            let a = auth("agent", token);
            (
                Box::new(crate::common::connect(env.proxy).await),
                format!("GET http://{t}{path} HTTP/1.1\r\nHost: {t}\r\n{a}{extra}\r\n"),
            )
        }
    };
    let (status, got) = send(&mut *s, &head).await;
    (status, got, s)
}

async fn websocket(env: &Env, via: Via, token: &str) -> Box<dyn Io> {
    let (status, got, s) = request(env, via, token, "/ws", UPGRADE).await;
    assert_eq!(status, 101, "{via:?} {token}: {got}");
    s
}

async fn echoes(s: &mut dyn Io, what: &str) {
    let mut b = [0u8; 4];
    let io = async {
        s.write_all(b"ping").await?;
        s.flush().await?;
        s.read_exact(&mut b).await
    };
    let r = tokio::time::timeout(Duration::from_secs(5), io).await;
    assert!(matches!(r, Ok(Ok(_))) && &b == b"ping", "{what}: {r:?}");
}

async fn closes(s: &mut dyn Io, what: &str) {
    let mut b = [0u8; 64];
    match tokio::time::timeout(Duration::from_secs(8), s.read(&mut b)).await {
        Err(_) => panic!("{what}: still open after 8 s"),
        Ok(Ok(n)) => assert_eq!(n, 0, "{what}: unexpected data"),
        Ok(Err(_)) => {}
    }
}

async fn eventually(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

const SHAPES: [(Via, &str); 3] = [
    (Via::Tls, "aub_boot"),
    (Via::Tls, "aug_agent"),
    (Via::Plain, "aub_boot"),
];

#[tokio::test]
async fn a_websocket_nobody_froze_stays_open_and_registered() {
    for (via, token) in SHAPES {
        let env = start(64).await;
        let what = format!("{via:?} {token}");
        let mut ws = websocket(&env, via, token).await;
        echoes(&mut *ws, &what).await;
        // Long enough for the task that served the upgrade to be over.
        tokio::time::sleep(Duration::from_millis(300)).await;
        echoes(&mut *ws, &what).await;
        assert_eq!(env.tunnels.len(), 1, "{what}: registered");
    }
}

#[tokio::test]
async fn a_freeze_or_a_revoked_credential_closes_a_websocket() {
    for revoke in [false, true] {
        for (via, token) in SHAPES {
            let env = start(64).await;
            let what = format!("{via:?} {token} revoke={revoke}");
            let mut ws = websocket(&env, via, token).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            echoes(&mut *ws, &what).await;
            if revoke {
                let mut r = env.creds.revoked.lock().unwrap();
                r.insert(Uuid::from_u128(1));
                r.insert(Uuid::from_u128(2));
            } else {
                *env.creds.frozen.lock().unwrap() = true;
            }
            env.tunnels.invalidate(&Invalidate { scope: Scope::All });
            closes(&mut *ws, &what).await;
            eventually(&format!("{what}: deregistered"), || env.tunnels.is_empty()).await;
        }
    }
}

#[tokio::test]
async fn a_token_deadline_closes_a_websocket() {
    for via in [Via::Tls, Via::Plain] {
        let env = start(64).await;
        // Far enough off for the set-up on a loaded machine.
        *env.creds.deadline.lock().unwrap() = Instant::now() + Duration::from_secs(3);
        let what = format!("{via:?}");
        let mut ws = websocket(&env, via, "aug_agent").await;
        echoes(&mut *ws, &what).await;
        closes(&mut *ws, &what).await;
    }
}

#[tokio::test]
async fn a_websocket_holds_its_tunnel_slot_until_it_ends() {
    for via in [Via::Tls, Via::Plain] {
        let env = start(1).await;
        let what = format!("{via:?}");
        let mut ws = websocket(&env, via, "aub_boot").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        echoes(&mut *ws, &what).await;
        // No slot is left: neither a second plain WebSocket nor a CONNECT gets one.
        let (status, got, mut refused) =
            request(&env, Via::Plain, "aub_boot", "/ws", UPGRADE).await;
        assert_eq!(status, 429, "{what}: {got}");
        let mut body = [0u8; 2048];
        let n = refused.read(&mut body).await.unwrap();
        let body = String::from_utf8_lossy(&body[..n]);
        assert!(body.contains("concurrent tunnels"), "{what}: {body}");
        let (status, _s) = connect(&env, "agent", "aub_boot", env.https).await;
        assert_eq!(status, 429, "{what}: CONNECT");
        // A plain request that opens nothing takes no slot.
        let (status, got, _s) = request(&env, Via::Plain, "aub_boot", "/x", "").await;
        assert_eq!(status, 200, "{what}: {got}");
        // The WebSocket ends by itself: nothing stays registered and the slot is free.
        drop(ws);
        eventually(&format!("{what}: registry empty"), || {
            env.tunnels.is_empty()
        })
        .await;
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let (status, _, _s) = request(&env, Via::Plain, "aub_boot", "/ws", UPGRADE).await;
            if status == 101 {
                break;
            }
            assert!(Instant::now() < end, "{what}: slot never released");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[tokio::test]
async fn a_freeze_cuts_a_plain_answer_that_is_still_streaming() {
    for revoke in [false, true] {
        let env = start(64).await;
        let (status, got, mut s) = request(&env, Via::Plain, "aub_boot", "/stream", "").await;
        assert_eq!(status, 200, "{got}");
        let mut first = [0u8; 10];
        s.read_exact(&mut first).await.unwrap();
        assert_eq!(env.tunnels.len(), 1, "registered while it streams");
        close_all(&env, revoke);
        broken_off(&mut *s, &format!("revoke={revoke}")).await;
        eventually("deregistered", || env.tunnels.is_empty()).await;
    }
}

/// Freezes the agent, or revokes every credential, and tells the registry.
fn close_all(env: &Env, revoke: bool) {
    if revoke {
        let mut r = env.creds.revoked.lock().unwrap();
        r.insert(Uuid::from_u128(1));
        r.insert(Uuid::from_u128(2));
    } else {
        *env.creds.frozen.lock().unwrap() = true;
    }
    env.tunnels.invalidate(&Invalidate { scope: Scope::All });
}

/// The connection is closed without the last chunk: the client can tell the answer is not whole.
/// Returns what still came.
async fn broken_off(s: &mut dyn Io, what: &str) -> String {
    let mut rest = Vec::new();
    let r = tokio::time::timeout(Duration::from_secs(8), s.read_to_end(&mut rest)).await;
    assert!(r.is_ok(), "{what}: still open");
    let rest = String::from_utf8_lossy(&rest).into_owned();
    assert!(
        !rest.ends_with("0\r\n\r\n"),
        "{what}: ended as if whole: {rest}"
    );
    rest
}

/// Sends a plain request's head (and the start of its body) and leaves the answer to be read.
async fn open(env: &Env, method: &str, path: &str, extra: &str, start: &str) -> Box<dyn Io> {
    let t = env.http;
    let a = auth("agent", "aub_boot");
    let mut s: Box<dyn Io> = Box::new(crate::common::connect(env.proxy).await);
    let req = format!("{method} http://{t}{path} HTTP/1.1\r\nHost: {t}\r\n{a}{extra}\r\n{start}");
    s.write_all(req.as_bytes()).await.unwrap();
    s.flush().await.unwrap();
    s
}

async fn answer(s: &mut dyn Io) -> String {
    let mut s = s;
    tokio::time::timeout(Duration::from_secs(8), read_head(&mut s))
        .await
        .expect("an answer in time")
        .expect("an answer")
}

#[tokio::test]
async fn a_freeze_cuts_an_upload_that_outlives_its_answer() {
    for (path, extra, status) in [("/early", "", " 200 "), ("/late", UPGRADE, " 101 ")] {
        let env = start(64).await;
        let extra = format!("{extra}Content-Length: 1000000\r\n");
        let mut s = open(&env, "POST", path, &extra, "0123456789").await;
        let got = answer(&mut *s).await;
        assert!(got.contains(status), "{path}: {got}");
        eventually(&format!("{path}: the start reaches the upstream"), || {
            env.seen.bytes.load(Ordering::SeqCst) >= 10
        })
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(env.tunnels.len(), 1, "{path}: registered while it uploads");
        close_all(&env, false);
        eventually(&format!("{path}: deregistered"), || env.tunnels.is_empty()).await;
        eventually(&format!("{path}: the upstream's stream ends"), || {
            env.seen.ended.load(Ordering::SeqCst)
        })
        .await;
        let sent = env.seen.bytes.load(Ordering::SeqCst);
        let _ = s.write_all(b"more").await;
        let _ = s.flush().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(env.seen.bytes.load(Ordering::SeqCst), sent, "{path}");
    }
}

#[tokio::test]
async fn a_freeze_cuts_an_answer_the_client_does_not_read() {
    let env = start(64).await;
    let mut s = open(&env, "GET", "/flood", "", "").await;
    let got = answer(&mut *s).await;
    assert!(got.contains(" 200 "), "{got}");
    // Every buffer on the way fills up.
    tokio::time::sleep(Duration::from_millis(500)).await;
    close_all(&env, false);
    eventually("deregistered", || env.tunnels.is_empty()).await;
    eventually("the upstream's stream ends", || {
        env.seen.ended.load(Ordering::SeqCst)
    })
    .await;
}

#[tokio::test]
async fn a_revoked_credential_ends_a_held_plain_request() {
    let env = start(64).await;
    let mut s = open(&env, "GET", "/held", "", "").await;
    eventually("held", || env.hold.waiting.load(Ordering::SeqCst)).await;
    close_all(&env, true);
    let got = answer(&mut *s).await;
    assert!(got.contains(" 407 "), "{got}");
    eventually("abandoned", || env.hold.abandoned.load(Ordering::SeqCst)).await;
    // A later approval sends nothing.
    env.hold.approve.notify_one();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(env.seen.requests.load(Ordering::SeqCst), 0);
    eventually("deregistered", || env.tunnels.is_empty()).await;
}

const PUSH: &str = "Content-Length: 4\r\n";

#[tokio::test]
async fn a_revoked_credential_breaks_off_a_held_push() {
    let env = start(64).await;
    let mut s = open(&env, "POST", "/r/git-receive-pack", PUSH, "0000").await;
    let got = answer(&mut *s).await;
    assert!(got.contains(" 200 "), "{got}");
    close_all(&env, true);
    broken_off(&mut *s, "held push").await;
    eventually("abandoned", || env.hold.abandoned.load(Ordering::SeqCst)).await;
    env.hold.approve.notify_one();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(env.seen.requests.load(Ordering::SeqCst), 0);
}

/// The upstream states 100 bytes, sends 8 and closes.
#[tokio::test]
async fn a_push_answer_the_upstream_breaks_off_does_not_look_whole() {
    let env = start(64).await;
    let mut s = open(&env, "POST", "/r/git-receive-pack", PUSH, "0000").await;
    let got = answer(&mut *s).await;
    assert!(got.contains(" 200 "), "{got}");
    eventually("held", || env.hold.waiting.load(Ordering::SeqCst)).await;
    env.hold.approve.notify_one();
    let rest = broken_off(&mut *s, "cut push answer").await;
    assert!(rest.contains("NAK"), "{rest}");
}

#[tokio::test]
async fn a_freeze_between_resolution_and_registration_refuses_the_connection() {
    for via in [Via::Tls, Via::Plain] {
        let env = start(64).await;
        *env.creds.freeze_after_resolve.lock().unwrap() = Some(env.tunnels.clone());
        let (status, got) = match via {
            Via::Tls => {
                let (status, _s) = connect(&env, "agent", "aub_boot", env.https).await;
                (status, String::new())
            }
            Via::Plain => {
                let (status, got, _s) = request(&env, Via::Plain, "aub_boot", "/x", "").await;
                (status, got)
            }
        };
        assert_eq!(status, 403, "{via:?}: {got}");
        assert_eq!(env.seen.requests.load(Ordering::SeqCst), 0, "{via:?}");
        eventually("deregistered", || env.tunnels.is_empty()).await;
    }
}

/// With no invalidation in between, admitting a connection reads nothing again.
#[tokio::test]
async fn a_connection_nothing_happened_to_is_not_checked_again() {
    let env = start(64).await;
    let (status, got, _s) = request(&env, Via::Plain, "aub_boot", "/x", "").await;
    assert_eq!(status, 200, "{got}");
    let _ws = websocket(&env, Via::Tls, "aug_agent").await;
    assert_eq!(env.creds.reread.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_open_lane_tunnel_is_logged_with_its_bytes_however_it_ends() {
    for freeze in [false, true] {
        let env = start(64).await;
        let (status, mut s) = connect(&env, "open", "aub_boot", env.raw).await;
        assert_eq!(status, 200);
        echoes(&mut *s, "open lane").await;
        if freeze {
            *env.creds.frozen.lock().unwrap() = true;
            env.tunnels.invalidate(&Invalidate { scope: Scope::All });
            closes(&mut *s, "frozen open lane").await;
        } else {
            drop(s);
        }
        eventually("logged", || !env.closed.0.lock().unwrap().is_empty()).await;
        assert_eq!(*env.closed.0.lock().unwrap(), [(4, 4)], "freeze={freeze}");
    }
}
