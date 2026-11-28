//! Thin GitLab REST/GraphQL client: the address rules, the neutral error mapping and the
//! per-account request meter (docs/26 §Posting, §Receiving; docs/20 §Transport).

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aurora_core::Secret;
use aurora_protocol::connector::{ErrorCode, OpError};
use reqwest::{Method, StatusCode};
use serde_json::Value;

pub type R<T> = Result<T, OpError>;

const TIMEOUT: Duration = Duration::from_secs(30);

pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// An account's personal access token: never shown, never logged.
#[derive(Clone)]
pub struct Token(Arc<Secret<String>>);

impl Token {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Arc::new(Secret::new(value.into())))
    }

    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl PartialEq for Token {
    fn eq(&self, other: &Self) -> bool {
        self.expose() == other.expose()
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token([redacted])")
    }
}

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

/// Where the connector may connect: the server URL is tenant-supplied, so by default only public
/// addresses are allowed; an operator whose GitLab lives on a private network opts in with
/// `AURORA_GITLAB_ALLOW_PRIVATE_NETWORKS=true`.
#[derive(Debug, Clone, Default)]
pub struct NetPolicy {
    pub allow_private: bool,
}

impl NetPolicy {
    pub fn from_env() -> Self {
        Self {
            allow_private: std::env::var("AURORA_GITLAB_ALLOW_PRIVATE_NETWORKS")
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

/// Maps an HTTP status to the neutral error code. What the server answered is never put in the
/// message: the server URL is tenant-supplied.
pub fn map_status(status: u16, retry_after: Option<u32>) -> OpError {
    let code = match status {
        401 => ErrorCode::CredentialDead,
        403 => ErrorCode::Forbidden,
        404 => ErrorCode::NotFound,
        413 => ErrorCode::TooLarge,
        429 => ErrorCode::RateLimited,
        408 | 500..=599 => ErrorCode::Unavailable,
        _ => ErrorCode::Invalid,
    };
    let mut e = OpError::new(code, format!("GitLab answered {status}"));
    if status == 429 {
        e.retry_after_secs = Some(retry_after.unwrap_or(30).clamp(1, 3600));
    }
    e
}

/// Seconds until a rate limit resets: `Retry-After`, else `RateLimit-Reset` (a Unix time).
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<u32> {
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
pub fn map_transport(e: &reqwest::Error) -> OpError {
    let s = e.to_string();
    let clean = match e.url() {
        Some(u) => s.replace(u.as_str(), "<url>"),
        None => s,
    };
    OpError::new(
        ErrorCode::Unavailable,
        format!("GitLab unreachable: {clean}"),
    )
}

/// A successful (or, for [`Session::raw`], any) answer.
pub struct Reply {
    pub status: u16,
    /// `X-Total-Pages` of a list.
    pub total_pages: Option<u32>,
    pub retry_after: Option<u32>,
    pub body: Value,
}

/// The HTTP client of one GitLab server (`base` has no trailing slash).
#[derive(Clone)]
pub struct Gl {
    http: reqwest::Client,
    base: String,
}

impl Gl {
    pub fn new(server_url: &str, policy: &NetPolicy) -> Result<Self, String> {
        let base = normalize_server(server_url)?;
        let url = reqwest::Url::parse(&base).map_err(|_| "server_url is not a valid URL")?;
        let mut builder = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());
        for cert in crate::tls::extra_roots() {
            builder = builder.add_root_certificate(cert);
        }
        if !policy.allow_private {
            check_host(&url)?;
            builder = builder.dns_resolver(Arc::new(PublicOnly));
        }
        let http = builder.build().map_err(|e| e.to_string())?;
        Ok(Self { http, base })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// Requests of one account, counted against its meter.
    pub fn session<'a>(&'a self, token: &Token, meter: Option<&'a Meter>) -> Session<'a> {
        Session {
            gl: self,
            token: token.clone(),
            meter,
        }
    }

    /// `GET /api/v4/version` without a token: `200` and `401` both mean GitLab answered.
    pub async fn reachable(&self) -> R<()> {
        let r = self
            .http
            .get(format!("{}/api/v4/version", self.base))
            .send()
            .await
            .map_err(|e| map_transport(&e))?;
        match r.status().as_u16() {
            200 | 401 => Ok(()),
            s => Err(map_status(s, None)),
        }
    }
}

/// One account's calls to one server.
pub struct Session<'a> {
    gl: &'a Gl,
    token: Token,
    meter: Option<&'a Meter>,
}

impl Session<'_> {
    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        if let Some(m) = self.meter {
            m.tick();
        }
        self.gl
            .http
            .request(method, format!("{}{path}", self.gl.base))
            .header("private-token", self.token.expose())
    }

    async fn finish(rb: reqwest::RequestBuilder) -> R<Reply> {
        let r = rb.send().await.map_err(|e| map_transport(&e))?;
        let status = r.status().as_u16();
        let total_pages = r
            .headers()
            .get("x-total-pages")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        let retry_after = retry_after(r.headers());
        let bytes = r.bytes().await.map_err(|e| map_transport(&e))?;
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Ok(Reply {
            status,
            total_pages,
            retry_after,
            body,
        })
    }

    fn check(reply: Reply) -> R<Reply> {
        if StatusCode::from_u16(reply.status).is_ok_and(|s| s.is_success()) {
            return Ok(reply);
        }
        // The detail stays in the connector's debug log; error answers never name a token.
        tracing::debug!(status = reply.status, "GitLab refused a request");
        Err(map_status(reply.status, reply.retry_after))
    }

    /// Any answer, whatever its status (for calls whose refusal has to be read).
    pub async fn raw(&self, method: Method, path: &str, body: Option<&Value>) -> R<Reply> {
        let mut rb = self.request(method, path);
        if let Some(b) = body {
            rb = rb.json(b);
        }
        Self::finish(rb).await
    }

    pub async fn get(&self, path: &str) -> R<Value> {
        Ok(Self::check(self.raw(Method::GET, path, None).await?)?.body)
    }

    pub async fn get_q(&self, path: &str, query: &[(&str, &str)]) -> R<Reply> {
        let rb = self.request(Method::GET, path).query(query);
        Self::check(Self::finish(rb).await?)
    }

    pub async fn post(&self, path: &str, body: &Value) -> R<Value> {
        Ok(Self::check(self.raw(Method::POST, path, Some(body)).await?)?.body)
    }

    pub async fn put(&self, path: &str, body: &Value) -> R<Value> {
        Ok(Self::check(self.raw(Method::PUT, path, Some(body)).await?)?.body)
    }

    pub async fn delete(&self, path: &str) -> R<()> {
        Self::check(self.raw(Method::DELETE, path, None).await?).map(|_| ())
    }

    /// GraphQL: `data`, or `unavailable` / the mapped status.
    pub async fn graphql(&self, query: &str, variables: Value) -> R<Value> {
        let v = self
            .post(
                "/api/graphql",
                &serde_json::json!({"query": query, "variables": variables}),
            )
            .await?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// `POST …/uploads`: one file as `multipart/form-data`.
    pub async fn upload(&self, path: &str, filename: &str, bytes: &[u8]) -> R<Value> {
        let boundary = format!("aurora-{}", uuid::Uuid::new_v4().simple());
        let name: String = filename
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '"' | '\\' | '/'))
            .take(200)
            .collect();
        let name = if name.is_empty() {
            "file".to_owned()
        } else {
            name
        };
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let rb = self
            .request(Method::POST, path)
            .timeout(Duration::from_secs(120))
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body);
        Ok(Self::check(Self::finish(rb).await?)?.body)
    }

    /// The bytes of a download, refused with `too_large` past `max`; with its content type.
    pub async fn download(&self, path: &str, max: u64) -> R<(Vec<u8>, String)> {
        let mut r = self
            .request(Method::GET, path)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|e| map_transport(&e))?;
        let status = r.status().as_u16();
        if !r.status().is_success() {
            return Err(map_status(status, retry_after(r.headers())));
        }
        let content_type = r
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let too_large = || OpError::new(ErrorCode::TooLarge, "the file is too large");
        if r.content_length().is_some_and(|n| n > max) {
            return Err(too_large());
        }
        let mut out = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(|e| map_transport(&e))? {
            if (out.len() + chunk.len()) as u64 > max {
                return Err(too_large());
            }
            out.extend_from_slice(&chunk);
        }
        Ok((out, content_type))
    }
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_the_neutral_codes() {
        for (status, code) in [
            (401, ErrorCode::CredentialDead),
            (403, ErrorCode::Forbidden),
            (404, ErrorCode::NotFound),
            (413, ErrorCode::TooLarge),
            (429, ErrorCode::RateLimited),
            (408, ErrorCode::Unavailable),
            (502, ErrorCode::Unavailable),
            (400, ErrorCode::Invalid),
            (422, ErrorCode::Invalid),
        ] {
            assert_eq!(map_status(status, None).code, code, "{status}");
        }
        assert_eq!(map_status(429, Some(12)).retry_after_secs, Some(12));
        assert_eq!(map_status(429, None).retry_after_secs, Some(30));
    }

    #[test]
    fn server_addresses_are_normalized_with_their_base_path() {
        for (raw, want) in [
            ("HTTPS://GitLab.Example.org/", "https://gitlab.example.org"),
            ("https://h.example:443/gitlab/", "https://h.example/gitlab"),
            ("https://u:p@h.example/gl?x=1#f", "https://h.example/gl"),
            ("http://127.0.0.1:4630", "http://127.0.0.1:4630"),
        ] {
            assert_eq!(normalize_server(raw).unwrap(), want);
        }
        assert!(normalize_server("ftp://h").is_err());
        assert!(normalize_server("nope").is_err());
        assert_eq!(server_label("https://h.example/gl"), "h.example/gl");
    }

    #[test]
    fn private_addresses_are_refused_unless_the_operator_allows_them() {
        for url in [
            "http://127.0.0.1:1",
            "https://10.0.0.1",
            "https://169.254.169.254",
            "https://localhost",
            "https://[::1]",
        ] {
            assert!(Gl::new(url, &NetPolicy::default()).is_err(), "{url}");
            assert!(Gl::new(url, &NetPolicy::allow_all()).is_ok(), "{url}");
        }
        assert!(Gl::new("https://gitlab.example.org", &NetPolicy::default()).is_ok());
    }

    #[test]
    fn a_token_is_redacted() {
        let t = Token::new("glpat-canary");
        assert!(!format!("{t:?}").contains("canary"));
    }
}
