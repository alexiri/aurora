#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aurora_protocol::runner::HomeSync;
use aurora_supervisor::home::{HomeConfig, HomeProjector, PartOutcome};
use aurora_supervisor::proxy::GatewayUpstream;
use base64::Engine as _;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

const LO: &str = "127.0.0.1:0";
const FRAME_WAIT: Duration = Duration::from_secs(10);

/// The runner's end of a supervisor channel.
pub struct Conn {
    pub ws: WebSocketStream<TcpStream>,
    pub seq: u64,
    pub last_in: u64,
    pub hello: Value,
}

impl Conn {
    /// Accepts the next connection, reads its `hello` and answers `welcome`.
    pub async fn accept(
        listener: &TcpListener,
        resume_from: u64,
        start_seq: u64,
        last_in: u64,
    ) -> Self {
        let (tcp, _) = timeout(FRAME_WAIT, listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let hello: Value = match timeout(FRAME_WAIT, ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            Message::Text(t) => serde_json::from_str(t.as_str()).unwrap(),
            m => panic!("unexpected {m:?}"),
        };
        let welcome = json!({"welcome": {
            "session": {"sandbox_id": "00000000-0000-0000-0000-000000000001",
                        "boot_id": "00000000-0000-0000-0000-000000000002",
                        "issued_at": 1, "mac": "m"},
            "resume_from": resume_from }});
        ws.send(Message::text(welcome.to_string())).await.unwrap();
        Self {
            ws,
            seq: start_seq,
            last_in,
            hello,
        }
    }

    pub async fn send(&mut self, kind: &str, body: Value) {
        self.seq += 1;
        let f = json!({"seq": self.seq, "ack": self.last_in, "kind": kind, "body": body});
        self.ws.send(Message::text(f.to_string())).await.unwrap();
    }

    /// Next sequenced frame (acks skipped); asserts strictly contiguous seqs.
    pub async fn next(&mut self) -> Value {
        loop {
            let m = timeout(FRAME_WAIT, self.ws.next())
                .await
                .expect("timeout")
                .expect("closed")
                .unwrap();
            let Message::Text(t) = m else { continue };
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if v["kind"] == "ack" {
                continue;
            }
            let seq = v["seq"].as_u64().unwrap();
            assert_eq!(
                seq,
                self.last_in + 1,
                "frame out of order or duplicated: {v}"
            );
            self.last_in = seq;
            return v;
        }
    }

    pub async fn next_of(&mut self, kind: &str) -> Value {
        loop {
            let v = self.next().await;
            if v["kind"] == kind {
                return v["body"].clone();
            }
        }
    }
}

/// A projector into `root` for an `AGENTS.md` harness with skills under `.claude/skills`.
pub fn projector(root: &Path) -> HomeProjector {
    HomeProjector::new(HomeConfig {
        root: root.to_path_buf(),
        skills_dir: Some(".claude/skills".into()),
        instruction_files: vec!["AGENTS.md".into()],
        pg: None,
        agent_cli: false,
    })
}

/// Part `i` of `n` of home-sync generation `generation`.
pub fn part(generation: u64, i: u32, n: u32, kind: &str, entries: Value) -> HomeSync {
    serde_json::from_value(json!({
        "generation": generation, "part_index": i, "part_count": n,
        "part": {"kind": kind, "entries": entries}
    }))
    .unwrap()
}

/// Applies `parts` in order; the outcome of the last.
pub fn apply_all(p: &mut HomeProjector, parts: &[HomeSync]) -> PartOutcome {
    let mut last = PartOutcome::Staged;
    for s in parts {
        last = p.apply_part(s).unwrap();
    }
    last
}

/// A throwaway CA plus a `serverAuth` leaf for `names`; returns `(ca_pem, acceptor)`.
pub fn tls_fixture(names: &[&str]) -> (String, tokio_rustls::TlsAcceptor) {
    use rcgen::{
        BasicConstraints, CertificateParams, DistinguishedName, ExtendedKeyUsagePurpose, IsCa,
        KeyPair, KeyUsagePurpose,
    };
    let ca_key = KeyPair::generate().unwrap();
    let mut p = CertificateParams::default();
    p.distinguished_name = DistinguishedName::new();
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca = p.self_signed(&ca_key).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let mut lp =
        CertificateParams::new(names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>()).unwrap();
    lp.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf = lp
        .signed_by(&leaf_key, &rcgen::Issuer::from_params(&p, &ca_key))
        .unwrap();
    let chain = vec![rustls::pki_types::CertificateDer::from(leaf.der().to_vec())];
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
        leaf_key.serialize_der(),
    ));
    let mut cfg = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(chain, key)
    .unwrap();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    (
        ca.pem(),
        tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(cfg)),
    )
}

/// (FIX-151) A harness registry in which **the test process itself** is the harness of
/// `conversation`: a tools-socket client in the test is then "a descendant of the harness", as the
/// MCP bridge is in production. The registration lasts as long as the process.
pub fn registry_with_this_process_as_harness(
    conversation: &str,
) -> Arc<aurora_supervisor::proc_ancestry::HarnessRegistry> {
    let reg = Arc::new(aurora_supervisor::proc_ancestry::HarnessRegistry::default());
    std::mem::forget(
        reg.register(std::process::id(), conversation.parse().unwrap())
            .unwrap(),
    );
    reg
}

/// An upstream that is never dialled (`127.0.0.1:1`) but is valid to construct.
pub fn dead_upstream() -> GatewayUpstream {
    let (ca, _) = tls_fixture(&["localhost"]);
    GatewayUpstream::new("127.0.0.1:1", &ca, "localhost").unwrap()
}

/// Stub gateway (TLS, name `localhost`): records every `Proxy-Authorization` header per request.
pub async fn stub_gateway() -> (GatewayUpstream, Arc<Mutex<Vec<Vec<String>>>>) {
    let (ca, acceptor) = tls_fixture(&["localhost"]);
    let (addr, seen) = stub_gateway_with(acceptor).await;
    (GatewayUpstream::new(addr, &ca, "localhost").unwrap(), seen)
}

/// Stub gateway behind `acceptor`; returns its address.
pub async fn stub_gateway_with(
    acceptor: tokio_rustls::TlsAcceptor,
) -> (String, Arc<Mutex<Vec<Vec<String>>>>) {
    let l = TcpListener::bind(LO).await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let s2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = l.accept().await.unwrap();
            let seen = s2.clone();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut c) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 2048];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = c.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let auth: Vec<String> = head
                    .lines()
                    .filter_map(|l| l.strip_prefix("Proxy-Authorization: "))
                    .map(|v| v.trim().to_owned())
                    .collect();
                seen.lock().unwrap().push(auth);
                let resp: &[u8] = if head.starts_with("CONNECT") {
                    b"HTTP/1.1 200 Connection established\r\n\r\n"
                } else {
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                };
                let _ = c.write_all(resp).await;
                let _ = c.shutdown().await;
            });
        }
    });
    (addr, seen)
}

pub fn decode_basic(v: &str) -> String {
    let b = base64::engine::general_purpose::STANDARD
        .decode(v.trim_start_matches("Basic "))
        .unwrap();
    String::from_utf8(b).unwrap()
}

/// Minimal temp dir (no `tempfile` in the workspace); removed on drop unless `keep`t.
pub struct TempDir(std::path::PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let p = std::env::temp_dir().join(format!("aurora-sup-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }

    /// Leaks the directory (tests whose supervisor outlives the test body).
    pub fn keep(self) -> std::path::PathBuf {
        let p = self.0.clone();
        std::mem::forget(self);
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Skills dirs are read-only (0555); make them writable before removal.
        let _ = aurora_supervisor::spawn::command("chmod", std::iter::empty::<(&str, &str)>())
            .args(["-R", "u+rwX"])
            .arg(&self.0)
            .status();
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
