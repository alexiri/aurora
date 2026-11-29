//! (P6-MIX-2) The model path of a sandbox in front of a mock upstream, for the conformance suite:
//! the harness asks the model router, the router sends through a real session proxy (which adds a
//! credential), and a gateway stand-in forwards to the upstream the request names, recording which
//! key the router asked for. The stand-in drops what the gateway drops.
// Shared by two test binaries, each using its part.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use aurora_supervisor::harness::{HarnessAdapter, SessionOptions};
use aurora_supervisor::proxy::{Credential, GatewayUpstream, ProxyHandle, ProxyMode, spawn_proxy};
use aurora_supervisor::router::{ModelRouter, RouterSettings, Table};
use futures::StreamExt as _;
use http_body_util::{BodyExt as _, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use uuid::Uuid;

pub const DEFAULT_KEY: Uuid = Uuid::from_u128(0xd);
pub const OTHER_KEY: Uuid = Uuid::from_u128(0x7);

/// One request as it reached the gateway.
#[derive(Debug, Clone)]
pub struct Routed {
    pub url: String,
    pub key: String,
    pub proxy_authorization: String,
}

type Log = Arc<Mutex<Vec<Routed>>>;

/// Real API keys by connection id (the live run only): the stand-in injects them as the gateway
/// would.
pub type Keys = Arc<Vec<(Uuid, String)>>;

async fn forward(
    request: Request<Incoming>,
    log: Log,
    keys: Keys,
) -> Result<
    Response<http_body_util::combinators::UnsyncBoxBody<Bytes, std::io::Error>>,
    std::convert::Infallible,
> {
    let (parts, body) = request.into_parts();
    let header = |n: &str| {
        parts
            .headers
            .get(n)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    log.lock().unwrap().push(Routed {
        url: parts.uri.to_string(),
        key: header("x-aurora-connection-id"),
        proxy_authorization: header("proxy-authorization"),
    });
    let mut headers = parts.headers.clone();
    for gone in [
        "proxy-authorization",
        "x-aurora-connection-id",
        "host",
        "connection",
    ] {
        headers.remove(gone);
    }
    let named = header("x-aurora-connection-id");
    if let Some((_, key)) = keys.iter().find(|(id, _)| id.to_string() == named) {
        // In whichever header the harness put its placeholder.
        if headers.contains_key("authorization") {
            let bearer = format!("Bearer {key}").parse().unwrap();
            headers.insert("authorization", bearer);
        }
        if headers.contains_key("x-api-key") {
            headers.insert("x-api-key", key.parse().unwrap());
        }
    }
    let body = body.collect().await.unwrap().to_bytes();
    let answer = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .request(parts.method, parts.uri.to_string())
        .headers(headers)
        .body(body)
        .send()
        .await;
    let empty = || {
        StreamBody::new(futures::stream::empty::<std::io::Result<Frame<Bytes>>>()).boxed_unsync()
    };
    let Ok(answer) = answer else {
        let mut r = Response::new(empty());
        *r.status_mut() = hyper::StatusCode::BAD_GATEWAY;
        return Ok(r);
    };
    let mut out = Response::builder().status(answer.status());
    for (k, v) in answer.headers() {
        if k != "connection" && k != "transfer-encoding" {
            out = out.header(k, v);
        }
    }
    let stream = Box::pin(
        answer
            .bytes_stream()
            .map(|c| c.map(Frame::data).map_err(std::io::Error::other)),
    );
    Ok(out
        .header("connection", "close")
        .body(StreamBody::new(stream).boxed_unsync())
        .unwrap())
}

/// A TLS gateway stand-in and the CA it is trusted under.
pub async fn gateway(keys: Keys) -> (GatewayUpstream, Log) {
    use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
    let ca_key = KeyPair::generate().unwrap();
    let mut p = CertificateParams::default();
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign];
    let ca = p.self_signed(&ca_key).unwrap();
    let key = KeyPair::generate().unwrap();
    let mut lp = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    lp.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf = lp
        .signed_by(&key, &rcgen::Issuer::from_params(&p, &ca_key))
        .unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![rustls::pki_types::CertificateDer::from(leaf.der().to_vec())],
        rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
            key.serialize_der(),
        )),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let log: Log = Arc::default();
    let record = log.clone();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let (acceptor, record, keys) = (acceptor.clone(), record.clone(), keys.clone());
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let service =
                    hyper::service::service_fn(move |r| forward(r, record.clone(), keys.clone()));
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), service)
                    .await;
            });
        }
    });
    let upstream = GatewayUpstream::new(address, &ca.pem(), "localhost").unwrap();
    (upstream, log)
}

pub struct SandboxPath {
    router: ModelRouter,
    _proxy: ProxyHandle,
    log: Log,
}

impl SandboxPath {
    /// The path for sessions of `adapter` whose choice is `options`' (its endpoint, and its routes
    /// if it has any), built as the supervisor builds it.
    pub async fn start(adapter: &dyn HarnessAdapter, options: &SessionOptions) -> Self {
        Self::start_with_keys(adapter, options, Keys::default()).await
    }

    pub async fn start_with_keys(
        adapter: &dyn HarnessAdapter,
        options: &SessionOptions,
        keys: Keys,
    ) -> Self {
        let (upstream, log) = gateway(keys).await;
        let ca = upstream.ca_pem().to_owned();
        let proxy = spawn_proxy(
            "127.0.0.1:0".parse().unwrap(),
            upstream,
            Credential::new("x", "auc_turn"),
            ProxyMode::Mitm,
        )
        .await
        .unwrap();
        let mut choice = options.model.clone();
        choice.default_secret_id = Some(DEFAULT_KEY);
        let table = Table::build(&choice, &|p, d, b, e| adapter.rendered_base(p, d, b, e)).unwrap();
        let settings = RouterSettings {
            ca_pem: ca,
            ..Default::default()
        };
        let router = ModelRouter::start(&settings, &proxy.url(), table)
            .await
            .unwrap();
        Self {
            router,
            _proxy: proxy,
            log,
        }
    }

    /// `options` as the supervisor hands them to the adapter of a turn that goes this way.
    pub fn apply(&self, mut options: SessionOptions) -> SessionOptions {
        options.model.default_secret_id = Some(DEFAULT_KEY);
        options.router_url = Some(self.router.url());
        options
    }

    pub fn requests(&self) -> Vec<Routed> {
        self.log.lock().unwrap().clone()
    }

    /// Every request named the default key, under the proxy's credential.
    pub fn assert_default_only(&self) {
        for r in self.requests() {
            assert_eq!(r.key, DEFAULT_KEY.to_string(), "{r:?}");
            assert!(r.proxy_authorization.starts_with("Basic "), "{r:?}");
        }
    }
}
