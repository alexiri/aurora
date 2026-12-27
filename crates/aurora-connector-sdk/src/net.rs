//! The rules for a connector that talks to a tenant-supplied server (docs/20 §Transport): where
//! it may connect, how the address is written, the extra trusted CAs, how an HTTP answer maps to
//! the neutral error codes, and the per-account request meter.

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use aurora_protocol::connector::{ErrorCode, OpError};
use base64::Engine;

use crate::secret::lock;

/// The platform requests one account made in the last window (the per-presence budget).
#[derive(Debug)]
pub struct Meter {
    window: Duration,
    sent: Mutex<VecDeque<Instant>>,
}

impl Meter {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            sent: Mutex::new(VecDeque::new()),
        }
    }

    pub fn tick(&self) {
        lock(&self.sent).push_back(Instant::now());
    }

    pub fn used(&self) -> usize {
        let mut q = lock(&self.sent);
        while q.front().is_some_and(|t| t.elapsed() >= self.window) {
            q.pop_front();
        }
        q.len()
    }
}

/// Where a connector may connect: the server URL is tenant-supplied, so by default only public
/// addresses are allowed; an operator whose platform lives on a private network opts in with the
/// connector's `AURORA_…_ALLOW_PRIVATE_NETWORKS=true`.
#[derive(Debug, Clone, Default)]
pub struct NetPolicy {
    pub allow_private: bool,
}

impl NetPolicy {
    /// The policy the operator's environment variable `name` sets.
    pub fn from_env_var(name: &str) -> Self {
        Self {
            allow_private: std::env::var(name)
                .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "True")),
        }
    }

    pub fn allow_all() -> Self {
        Self {
            allow_private: true,
        }
    }
}

/// Not loopback, private, link-local (the cloud metadata address included), shared (CGNAT),
/// unspecified, multicast or broadcast.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            !(v.is_loopback()
                || v.is_private()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_broadcast()
                || v.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64))
        }
        IpAddr::V6(v) => match v.to_ipv4_mapped() {
            Some(m) => is_public(IpAddr::V4(m)),
            None => {
                let s = v.segments()[0];
                !(v.is_loopback()
                    || v.is_unspecified()
                    || v.is_multicast()
                    || (s & 0xfe00) == 0xfc00
                    || (s & 0xffc0) == 0xfe80)
            }
        },
    }
}

struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|a| is_public(a.ip()))
                .collect();
            if addrs.is_empty() {
                let e: Box<dyn std::error::Error + Send + Sync> =
                    "the server address is not a public address".into();
                return Err(e);
            }
            let it: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(it)
        })
    }
}

fn check_host(url: &reqwest::Url) -> Result<(), String> {
    const NOPE: &str = "server_url must point at a public address";
    let host = url.host_str().ok_or("server_url must be an http(s) URL")?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    match bare.parse::<IpAddr>() {
        Ok(ip) if !is_public(ip) => Err(NOPE.into()),
        Ok(_) => Ok(()),
        Err(_) if bare.eq_ignore_ascii_case("localhost") || bare.ends_with(".localhost") => {
            Err(NOPE.into())
        }
        Err(_) => Ok(()),
    }
}

/// The server address as the core compares it: scheme and host lower-case, the default port, a
/// trailing `/`, a query, a fragment and credentials gone; a base path is kept.
pub fn normalize_server(url: &str) -> Result<String, String> {
    const BAD: &str = "server_url must be an http(s) URL";
    let u = reqwest::Url::parse(url.trim()).map_err(|_| BAD)?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err(BAD.into());
    }
    let host = u.host_str().ok_or(BAD)?.to_ascii_lowercase();
    let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
    let base = u.path().trim_end_matches('/');
    Ok(format!("{}://{host}{port}{base}", u.scheme()))
}

/// `<host><base path>` of a normalized server address.
pub fn server_label(server: &str) -> String {
    server
        .split_once("://")
        .map_or(server, |(_, rest)| rest)
        .to_owned()
}

/// Holds `builder` to `policy` for `url`: unless private networks are allowed, a host written
/// as a non-public address is refused and names resolve to public addresses only.
pub fn guard(
    builder: reqwest::ClientBuilder,
    url: &reqwest::Url,
    policy: &NetPolicy,
) -> Result<reqwest::ClientBuilder, String> {
    if policy.allow_private {
        return Ok(builder);
    }
    check_host(url)?;
    Ok(builder.dns_resolver(Arc::new(PublicOnly)))
}

/// The HTTP client of one tenant-supplied server and its normalized address: no redirects, the
/// extra trusted CAs, and under `policy` only public addresses.
pub fn guarded_client(
    server_url: &str,
    policy: &NetPolicy,
    timeout: Duration,
) -> Result<(reqwest::Client, String), String> {
    let base = normalize_server(server_url)?;
    let url = reqwest::Url::parse(&base).map_err(|_| "server_url is not a valid URL")?;
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none());
    for cert in extra_roots() {
        builder = builder.add_root_certificate(cert);
    }
    let http = guard(builder, &url, policy)?
        .build()
        .map_err(|e| e.to_string())?;
    Ok((http, base))
}

/// Maps an HTTP status to the neutral error code. What the server answered is never put in the
/// message: the server URL is tenant-supplied.
pub fn map_status(platform: &str, status: u16, retry_after: Option<u32>) -> OpError {
    let code = match status {
        401 => ErrorCode::CredentialDead,
        403 => ErrorCode::Forbidden,
        404 => ErrorCode::NotFound,
        413 => ErrorCode::TooLarge,
        429 => ErrorCode::RateLimited,
        408 | 500..=599 => ErrorCode::Unavailable,
        _ => ErrorCode::Invalid,
    };
    let mut e = OpError::new(code, format!("{platform} answered {status}"));
    if status == 429 {
        e.retry_after_secs = Some(retry_after.unwrap_or(30).clamp(1, 3600));
    }
    e
}

/// Seconds until a rate limit resets: `Retry-After`, else `RateLimit-Reset` (a Unix time).
pub fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<u32> {
    let num = |n: &str| {
        headers
            .get(n)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<i64>().ok())
    };
    if let Some(s) = num("retry-after") {
        return u32::try_from(s.max(0)).ok();
    }
    let reset = num("ratelimit-reset")?;
    u32::try_from((reset - chrono::Utc::now().timestamp()).max(0)).ok()
}

/// A transport failure (connect, TLS, timeout) is `unavailable`.
pub fn map_transport(platform: &str, e: &reqwest::Error) -> OpError {
    let s = e.to_string();
    let clean = match e.url() {
        Some(u) => s.replace(u.as_str(), "<url>"),
        None => s,
    };
    OpError::new(
        ErrorCode::Unavailable,
        format!("{platform} unreachable: {clean}"),
    )
}

// ------------------------------------------------------------ extra trusted CAs

const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
const END: &str = "-----END CERTIFICATE-----";

/// DER certificates of a PEM bundle (everything that is not a certificate block is skipped).
pub fn parse_pem_bundle(pem: &str) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = pem;
    while let Some(start) = rest.find(BEGIN) {
        let body_start = start + BEGIN.len();
        let Some(end) = rest[body_start..].find(END) else {
            break;
        };
        let b64: String = rest[body_start..body_start + end]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(b64) {
            out.push(der);
        }
        rest = &rest[body_start + end + END.len()..];
    }
    out
}

/// The PEM bundle named by `AURORA_TLS_EXTRA_CA_BUNDLE` (the deployment mounts the same file the
/// other workloads read as `tls.extra_ca_bundle`), read once. An unreadable or empty bundle is
/// logged and ignored: a connector that cannot reach a private-CA server says so with its own TLS
/// error instead of refusing to start. DER, for a TLS client that is not `reqwest`.
pub fn extra_root_ders() -> &'static [Vec<u8>] {
    static DER: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    DER.get_or_init(|| {
        let Ok(path) = std::env::var("AURORA_TLS_EXTRA_CA_BUNDLE") else {
            return Vec::new();
        };
        if path.trim().is_empty() {
            return Vec::new();
        }
        match std::fs::read_to_string(&path) {
            Ok(pem) => {
                let ders = parse_pem_bundle(&pem);
                if ders.is_empty() {
                    tracing::warn!(%path, "tls.extra_ca_bundle holds no certificate");
                }
                ders
            }
            Err(e) => {
                tracing::warn!(%path, error = %e, "tls.extra_ca_bundle cannot be read");
                Vec::new()
            }
        }
    })
}

/// The extra roots for the `reqwest` client.
pub fn extra_roots() -> Vec<reqwest::Certificate> {
    extra_root_ders()
        .iter()
        .filter_map(|d| reqwest::Certificate::from_der(d).ok())
        .collect()
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn pem_bundle_blocks_are_decoded() {
        let pem = format!(
            "junk\n{BEGIN}\nAAEC\nAw==\n{END}\n# comment\n{BEGIN}\nBAUG\n{END}\n{BEGIN}\nnot base64!!\n{END}\n"
        );
        assert_eq!(
            parse_pem_bundle(&pem),
            vec![vec![0, 1, 2, 3], vec![4, 5, 6]]
        );
        assert!(parse_pem_bundle("").is_empty());
    }
}
