//! (FIX-339, SEC-195; docs/09 §3.4 `apps[].refuse`) What an app is never sent: a request header
//! or parameter that would make the request act as somebody else, and a pasted token whose
//! scopes allow it. Both are the package's declaration; nothing here names an app.
//!
//! **The request** is refused, never stripped, before anything of it is decided.
//!
//! **The token** is read where it is about to be used, once per stored credential version (a
//! token's scopes never change; a new token is a new version): one `GET` of the token's own
//! record with the connection's credential, through the stages of a normal request, starting
//! from an empty header map, on the gateway's own guarded upstream. Only a list of scope names
//! without a refused one lets the credential be used.

use super::*;
use aurora_core::limits::{REFUSED_PARAMS_BODY_MAX, TOKEN_SCOPES_RESPONSE_MAX};
use aurora_policy::refused::{self, Refused};
use aurora_registry::manifest::{Connect, Refuse, RefusedScopes};
use aurora_registry::snapshot::{AppEntry, HostEntry};
use http::HeaderValue;

/// The most verdicts kept; past it they are all read again.
const VERDICTS_MAX: usize = 10_000;
/// The prefix of the `status_reason` of an account whose token is refused; what follows is the
/// package's sentence for a person.
pub const TOKEN_REFUSED: &str = "token_refused: ";

// ------------------------------------------------------------------ the request

/// Every `Content-Type` the request carries; an unreadable one is read as anything.
fn content_types(headers: &HeaderMap) -> Vec<&str> {
    headers
        .get_all(http::header::CONTENT_TYPE)
        .iter()
        .map(|v| v.to_str().unwrap_or("\u{fffd}"))
        .collect()
}

fn encoded(headers: &HeaderMap) -> bool {
    headers
        .get_all(http::header::CONTENT_ENCODING)
        .iter()
        .any(|v| {
            v.to_str().map_or(true, |v| {
                v.split(',')
                    .map(str::trim)
                    .any(|c| !c.is_empty() && !c.eq_ignore_ascii_case("identity"))
            })
        })
}

fn refusal(rules: &Refuse, found: &Refused<'_>) -> ApiError {
    let what = match found {
        Refused::Header(h) => format!("it may not carry the `{h}` header"),
        Refused::Query(p) => format!("its address may not carry the `{p}` parameter"),
        Refused::Body(p) => format!("its body may not carry the `{p}` parameter"),
        Refused::Unreadable(why) => {
            format!("its body cannot be checked for parameters this app never takes: {why}")
        }
    };
    let why = rules
        .message
        .as_deref()
        .map(|m| format!(" {m}"))
        .unwrap_or_default();
    let fix = match found {
        Refused::Unreadable(_) => {
            "Send the body uncompressed and well formed, or a file as application/octet-stream."
        }
        _ => "Nothing was sent. Repeat the request without it.",
    };
    ApiError::new(
        StatusCode::FORBIDDEN,
        "request_input_refused",
        format!("This request was refused: {what}.{why} {fix}"),
    )
}

/// The headers and the query of a request to an app with `rules`.
pub(crate) fn check_head(
    rules: &Refuse,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Option<ApiError> {
    refused::header(
        &rules.request_headers,
        headers.keys().map(http::HeaderName::as_str),
    )
    .or_else(|| query.and_then(|q| refused::query(&rules.request_params, q)))
    .map(|f| refusal(rules, &f))
}

/// Whether the body has to be read to be checked.
pub(crate) fn needs_body(rules: &Refuse, headers: &HeaderMap) -> bool {
    !rules.request_params.is_empty() && refused::reads_body(&content_types(headers))
}

pub(crate) fn check_body(
    rules: &Refuse,
    headers: &HeaderMap,
    body: &[u8],
    truncated: bool,
) -> Option<ApiError> {
    refused::body(
        &rules.request_params,
        &content_types(headers),
        encoded(headers),
        body,
        truncated,
    )
    .map(|f| refusal(rules, &f))
}

/// Checks a live request; the body, read as far as needed, is given back to be sent.
pub(super) async fn check_request(
    rules: &Refuse,
    headers: &HeaderMap,
    query: Option<&str>,
    body: Body,
) -> (Option<ApiError>, Body) {
    if let Some(e) = check_head(rules, headers, query) {
        return (Some(e), body);
    }
    if !needs_body(rules, headers) {
        return (None, body);
    }
    let (read, truncated, body) = buffer_prefix(body, REFUSED_PARAMS_BODY_MAX).await;
    (check_body(rules, headers, &read, truncated), body)
}

// ------------------------------------------------------------------ the token

/// The refused scopes a connection's token is read for: a pasted token. A sign-in is judged by
/// the scopes it was granted, when it is connected.
fn rule_for<'a>(app: &'a AppEntry, method: Option<&str>) -> Option<&'a RefusedScopes> {
    let signed_in = app
        .connect
        .iter()
        .any(|c| matches!(c, Connect::Oauth2(_)) && Some(c.id()) == method);
    app.refuse
        .as_ref()
        .and_then(|r| r.token_scopes.as_ref())
        .filter(|_| !signed_in)
}

/// Where and how to read the scopes of one connection's token.
#[derive(Clone)]
pub(super) struct ScopeRead {
    rule: RefusedScopes,
    entry: HostEntry,
    scheme: crate::pipeline::Scheme,
    host: String,
    port: u16,
    /// The path as sent: the registration's base path and the rule's path.
    path: String,
    serving: Option<aurora_db::repo::gateway::InstanceHostRow>,
}

/// What the request was served by.
pub(super) struct Served<'a> {
    pub registry: &'a crate::snapshot::Loaded,
    pub instances: &'a [aurora_db::repo::gateway::InstanceHostRow],
    pub scheme: crate::pipeline::Scheme,
    pub host: &'a str,
    pub port: u16,
    /// The registration that serves the request, when one does.
    pub serving: Option<&'a aurora_db::repo::gateway::InstanceHostRow>,
}

/// Why a credential may not be used now.
pub(super) enum ScopeStop {
    /// The token has a refused scope.
    Refused(String),
    /// Its scopes could not be read. `rejected`: the app refused the token.
    Unread { rejected: bool },
}

impl ScopeStop {
    pub(super) fn error(&self) -> ApiError {
        match self {
            Self::Refused(message) => ApiError::new(
                StatusCode::FORBIDDEN,
                "token_scope_refused",
                format!("{message} A person has to connect the account again."),
            ),
            Self::Unread { .. } => ApiError::unavailable(
                "token_unverified",
                "What this account's token may do could not be checked, so the request was not \
                 sent. Retry shortly; if it keeps failing, the account needs a new token.",
            ),
        }
    }
}

/// What is read with a connection's token before it is used, if anything. `Err`: the app asks
/// for a read that cannot be placed, so the token may not be used.
fn scope_read(
    app: &AppEntry,
    method: Option<&str>,
    s: &Served<'_>,
) -> Result<Option<ScopeRead>, ScopeStop> {
    let Some(rule) = rule_for(app, method) else {
        return Ok(None);
    };
    let base = s.serving.and_then(|i| i.base_path.as_deref()).unwrap_or("");
    let path = format!("{base}{}", rule.path);
    let reg_read: aurora_registry::identify::RegRead<aurora_db::repo::gateway::InstanceHostRow> =
        |i| (i.app_id.as_str(), i.base_path.as_deref());
    let found = aurora_registry::identify::identify_request(
        &s.registry.snapshot,
        s.instances,
        reg_read,
        s.host,
        s.port,
        &path,
    )
    .filter(|r| r.matched.app.app_id == app.app_id)
    .ok_or(ScopeStop::Unread { rejected: false })?;
    Ok(Some(ScopeRead {
        rule: rule.clone(),
        entry: found.matched.entry.clone(),
        scheme: s.scheme,
        host: s.host.to_owned(),
        port: s.port,
        path,
        serving: s.serving.filter(|_| found.matched.instance).cloned(),
    }))
}

/// What was found for each connection's credential version: whether it may be used.
#[derive(Default)]
pub(super) struct Verdicts(Mutex<HashMap<(Uuid, i64), bool>>);

impl Verdicts {
    fn get(&self, key: (Uuid, i64)) -> Option<bool> {
        self.0.lock().ok().and_then(|m| m.get(&key).copied())
    }

    fn put(&self, key: (Uuid, i64), allowed: bool) {
        if let Ok(mut m) = self.0.lock() {
            if m.len() >= VERDICTS_MAX {
                m.clear();
            }
            m.insert(key, allowed);
        }
    }
}

/// Reads and judges tokens' scopes.
#[derive(Clone)]
pub(super) struct ScopeGate {
    pub runner: Option<Arc<crate::lookup::Runner>>,
    pub verdicts: Arc<Verdicts>,
    pub pool: Option<aurora_db::PgPool>,
}

impl ScopeGate {
    /// Whether the credential `exec` holds for `conn` may be used where it is about to be, and
    /// what was read to know it (for a later send with a renewed credential).
    pub(super) async fn allow(
        &self,
        app: &AppEntry,
        served: &Served<'_>,
        conn: &apps::ConnCand,
        exec: &Exec<'_>,
    ) -> Result<Option<ScopeRead>, ScopeStop> {
        let read = scope_read(app, conn.connect_method.as_deref(), served)?;
        if let Some(r) = &read {
            self.check(r, conn, exec).await?;
        }
        Ok(read)
    }

    /// Whether the credential `exec` holds for `conn` may be used.
    pub(super) async fn check(
        &self,
        read: &ScopeRead,
        conn: &apps::ConnCand,
        exec: &Exec<'_>,
    ) -> Result<(), ScopeStop> {
        let key = (conn.id, conn.version);
        let allowed = match self.verdicts.get(key) {
            Some(a) => a,
            None => {
                let allowed = self.read(read, conn, exec).await?;
                self.verdicts.put(key, allowed);
                allowed
            }
        };
        if allowed {
            return Ok(());
        }
        self.stop_account(conn, &read.rule.message).await;
        Err(ScopeStop::Refused(read.rule.message.clone()))
    }

    /// Whether the token's record lists none of the refused scopes.
    async fn read(
        &self,
        read: &ScopeRead,
        conn: &apps::ConnCand,
        exec: &Exec<'_>,
    ) -> Result<bool, ScopeStop> {
        let unread = || ScopeStop::Unread { rejected: false };
        let runner = self.runner.as_ref().ok_or_else(unread)?;
        let vars = exec.vars();
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::ACCEPT,
            HeaderValue::from_static("application/json"),
        );
        headers.insert(
            http::header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        let (mut path, mut query) = (read.path.clone(), None);
        let host = inject_and_route(&read.entry, &vars, &mut headers, &mut path, &mut query)
            .map_err(|_| unread())?
            .unwrap_or_else(|| read.host.clone());
        finalize_request(
            &read.entry,
            &vars,
            &http::Method::GET,
            &host,
            read.port,
            read.scheme,
            &path,
            query.as_deref(),
            &mut headers,
        )
        .map_err(|_| unread())?;
        let app_host = mechanisms::route::self_hosted_allowance(
            read.serving.as_ref(),
            conn.instance_id,
            read.scheme,
            &host,
            read.port,
        );
        let request = PreparedRequest {
            scheme: read.scheme,
            host,
            port: read.port,
            method: http::Method::GET,
            path,
            query,
            headers,
            upgrade: None,
            body: crate::empty_body(),
            hook: None,
            response_headers: HeaderMap::new(),
            retry: None,
            ldap: None,
            link: None,
            app_host,
        };
        let (status, body) = tokio::time::timeout(
            crate::refresh::TOKEN_CALL_WALL,
            runner.answer(request, &[], TOKEN_SCOPES_RESPONSE_MAX),
        )
        .await
        .map_err(|_| unread())?
        .map_err(|_| unread())?;
        if status != StatusCode::OK {
            return Err(ScopeStop::Unread {
                rejected: matches!(status.as_u16(), 401 | 403),
            });
        }
        judge(&read.rule, &body).ok_or_else(unread)
    }

    /// The account stops being used until a person connects it again, and says why.
    async fn stop_account(&self, conn: &apps::ConnCand, message: &str) {
        let Some(pool) = &self.pool else {
            return;
        };
        let reason = format!("{TOKEN_REFUSED}{message}");
        match repo::mark_token_refused(pool, conn.id, conn.version, &reason).await {
            Ok(true) => {
                let _ = aurora_db::bus::notify(
                    pool,
                    aurora_db::bus::Channel::GatewayInvalidate,
                    &serde_json::json!({ "scope": "connection", "id": conn.id }),
                )
                .await;
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(connection_id = %conn.id, error = %e, "a refused token was not recorded");
            }
        }
    }
}

/// Whether `body` lists scopes and none of the refused ones; `None` when it is not such a list.
fn judge(rule: &RefusedScopes, body: &[u8]) -> Option<bool> {
    let doc = aurora_policy::json::read_unrepeated(body).ok()?;
    rule.found_in(&doc).map(|found| !found)
}
