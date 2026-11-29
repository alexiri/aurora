//! Thin GitLab REST/GraphQL client (docs/26 §Posting, §Receiving). The address rules, the
//! neutral error mapping, the token type and the per-account request meter are the SDK's
//! (docs/20 §Transport).

use std::time::Duration;

use aurora_connector_sdk::net;
use aurora_connector_sdk::net::retry_after;
pub use aurora_connector_sdk::net::{Meter, NetPolicy, is_public, normalize_server, server_label};
pub use aurora_connector_sdk::secret::{Token, lock};
use aurora_protocol::connector::{ErrorCode, OpError};
use reqwest::{Method, StatusCode};
use serde_json::Value;

pub type R<T> = Result<T, OpError>;

const TIMEOUT: Duration = Duration::from_secs(30);

/// Maps an HTTP status to the neutral error code. What the server answered is never put in the
/// message: the server URL is tenant-supplied.
pub fn map_status(status: u16, retry_after: Option<u32>) -> OpError {
    net::map_status("GitLab", status, retry_after)
}

/// A transport failure (connect, TLS, timeout) is `unavailable`.
pub fn map_transport(e: &reqwest::Error) -> OpError {
    net::map_transport("GitLab", e)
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
        let (http, base) = net::guarded_client(server_url, policy, TIMEOUT)?;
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
