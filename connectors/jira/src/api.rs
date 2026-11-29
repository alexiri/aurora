//! Thin Jira Data Center REST client (docs/27). Every address is `<server_url>/rest/…`, the
//! base path kept (a Jira may be served below one). The address rules, the neutral error mapping,
//! the token type and the per-account request meter are the SDK's (docs/20 §Transport).

use std::time::Duration;

use aurora_connector_sdk::net::{self, retry_after};
pub use aurora_connector_sdk::net::{Meter, NetPolicy, normalize_server, server_label};
pub use aurora_connector_sdk::secret::{Token, lock};
use aurora_protocol::connector::{ErrorCode, OpError};
use reqwest::{Method, StatusCode};
use serde_json::Value;

pub type R<T> = Result<T, OpError>;

const TIMEOUT: Duration = Duration::from_secs(30);
const FILE_TIMEOUT: Duration = Duration::from_secs(120);

/// Maps an HTTP status to the neutral error code (docs/27 §Posting: a `503` that says when to
/// come back is a rate limit too). What Jira answered is never put in the message.
pub fn map_status(status: u16, retry_after: Option<u32>) -> OpError {
    if status == 503 && retry_after.is_some() {
        let mut e = net::map_status("Jira", 429, retry_after);
        "Jira answered 503".clone_into(&mut e.message);
        return e;
    }
    net::map_status("Jira", status, retry_after)
}

/// A transport failure (connect, TLS, timeout) is `unavailable`.
pub fn map_transport(e: &reqwest::Error) -> OpError {
    net::map_transport("Jira", e)
}

pub fn unreadable() -> OpError {
    OpError::new(ErrorCode::Unavailable, "Jira answered something unreadable")
}

/// Jira's answer read into `T`; anything unreadable is `unavailable` (never echoed).
pub fn parse<T: serde::de::DeserializeOwned>(v: Value) -> R<T> {
    serde_json::from_value(v).map_err(|_| unreadable())
}

/// Any answer, whatever its status.
pub struct Reply {
    pub status: u16,
    pub retry_after: Option<u32>,
    /// Jira's clock when it answered (`Date`).
    pub date: Option<chrono::DateTime<chrono::Utc>>,
    pub body: Value,
}

impl Reply {
    pub fn ok(&self) -> bool {
        StatusCode::from_u16(self.status).is_ok_and(|s| s.is_success())
    }

    pub fn error(&self) -> OpError {
        map_status(self.status, self.retry_after)
    }
}

/// The HTTP client of one Jira server (`base` has no trailing slash).
#[derive(Clone)]
pub struct Jira {
    http: reqwest::Client,
    base: String,
}

impl Jira {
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
            jira: self,
            token: Some(token.clone()),
            meter,
        }
    }

    /// Requests without a token.
    pub fn anonymous(&self) -> Session<'_> {
        Session {
            jira: self,
            token: None,
            meter: None,
        }
    }
}

/// One account's calls to one server.
pub struct Session<'a> {
    jira: &'a Jira,
    token: Option<Token>,
    meter: Option<&'a Meter>,
}

impl Session<'_> {
    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        if let Some(m) = self.meter {
            m.tick();
        }
        let rb = self
            .jira
            .http
            .request(method, format!("{}{path}", self.jira.base))
            .header("accept", "application/json");
        match &self.token {
            Some(t) => rb.bearer_auth(t.expose()),
            None => rb,
        }
    }

    async fn finish(rb: reqwest::RequestBuilder) -> R<Reply> {
        let r = rb.send().await.map_err(|e| map_transport(&e))?;
        let status = r.status().as_u16();
        let retry_after = retry_after(r.headers());
        let date = r
            .headers()
            .get("date")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| chrono::DateTime::parse_from_rfc2822(v).ok())
            .map(|d| d.with_timezone(&chrono::Utc));
        let bytes = r.bytes().await.map_err(|e| map_transport(&e))?;
        // A success that is no JSON (and not empty) reads as `null`; its caller finds nothing.
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Ok(Reply {
            status,
            retry_after,
            date,
            body,
        })
    }

    fn check(reply: Reply) -> R<Value> {
        if reply.ok() {
            return Ok(reply.body);
        }
        tracing::debug!(status = reply.status, "Jira refused a request");
        Err(reply.error())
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
        Self::check(self.raw(Method::GET, path, None).await?)
    }

    pub async fn get_q(&self, path: &str, query: &[(&str, &str)]) -> R<Reply> {
        let rb = self.request(Method::GET, path).query(query);
        Self::finish(rb).await
    }

    pub async fn put(&self, path: &str, body: &Value) -> R<Value> {
        Self::check(self.raw(Method::PUT, path, Some(body)).await?)
    }

    pub async fn delete(&self, path: &str) -> R<()> {
        Self::check(self.raw(Method::DELETE, path, None).await?).map(|_| ())
    }

    /// The bytes of a download, refused with `too_large` past `max`; with its content type.
    pub async fn download(&self, path: &str, max: u64) -> R<(Vec<u8>, String)> {
        let mut r = self
            .request(Method::GET, path)
            .header("accept", "*/*")
            .timeout(FILE_TIMEOUT)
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
            (400, ErrorCode::Invalid),
            (500, ErrorCode::Unavailable),
            (503, ErrorCode::Unavailable),
        ] {
            assert_eq!(map_status(status, None).code, code, "{status}");
        }
        let limited = map_status(503, Some(9));
        assert_eq!(limited.code, ErrorCode::RateLimited);
        assert_eq!(limited.retry_after_secs, Some(9));
    }
}
