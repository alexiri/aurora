//! `apps[].refuse` (docs/09 §3.4): what an app is never sent. A request header or parameter, or
//! a pasted token's scope, that turns an account into somebody else. Every part is a refusal,
//! never an allowance.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::manifest::App;

/// The most entries of a list.
pub const REFUSE_MAX: usize = 8;
/// The longest sentence for a person.
pub const REFUSE_MESSAGE_MAX: usize = 200;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refuse {
    /// Headers a request to the app may never carry, in any case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_headers: Vec<String>,
    /// Parameters a request may never carry, in its query or as a top-level member of its body.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_params: Vec<String>,
    /// Why, in a sentence the refusal of a request carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Scopes a pasted token must not carry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_scopes: Option<RefusedScopes>,
    /// (P6-GL2-2, SEC-198) Addresses the app is never sent, whatever tool, grant or credential:
    /// in declaration order. Absent = none (and no change to the package's snapshot hash).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<RefusedPath>,
}

/// One refused address: the methods and a path pattern (`*` one segment, `**` at the end),
/// on one host of the app or on every one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefusedPath {
    pub methods: Vec<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefusedScopes {
    pub scopes: Vec<String>,
    /// The `GET` of the token's own record, on the host its credential is used on.
    pub path: String,
    /// JSON pointer of the record's list of scope names.
    pub at: String,
    /// What the person is told: why the token is refused and what to do.
    pub message: String,
}

impl RefusedScopes {
    /// Whether `granted` holds a refused scope.
    pub fn any<'a>(&self, granted: impl IntoIterator<Item = &'a str>) -> bool {
        granted
            .into_iter()
            .any(|g| self.scopes.iter().any(|s| s.eq_ignore_ascii_case(g.trim())))
    }

    /// Whether a token's record lists a refused scope; `None` when `at` holds no list of names,
    /// which says nothing about the token.
    pub fn found_in(&self, record: &Value) -> Option<bool> {
        let list = record.pointer(&self.at)?.as_array()?;
        let names: Option<Vec<&str>> = list.iter().map(Value::as_str).collect();
        names.map(|n| self.any(n))
    }
}

impl RefusedPath {
    /// This entry refuses every request `old` refuses: its methods hold all of `old`'s, its host
    /// is the same or every host, and its path covers `old`'s.
    #[must_use]
    pub fn refuses_all_of(&self, old: &RefusedPath) -> bool {
        old.methods
            .iter()
            .all(|m| self.methods.iter().any(|n| n.eq_ignore_ascii_case(m)))
            && match (&self.host, &old.host) {
                (None, _) => true,
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                (Some(_), None) => false,
            }
            && aurora_policy::PathPattern::lenient(&self.path)
                .covers(&aurora_policy::PathPattern::lenient(&old.path))
    }
}

fn sentence(s: &str) -> bool {
    !s.trim().is_empty()
        && s.chars().count() <= REFUSE_MESSAGE_MAX
        && !s.chars().any(char::is_control)
}

fn name(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// What is wrong with an app's `refuse` block, as `(path below the app, message)`.
#[must_use]
pub fn problems(app: &App) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let Some(r) = &app.refuse else { return out };
    if r.request_headers.is_empty()
        && r.request_params.is_empty()
        && r.token_scopes.is_none()
        && r.paths.is_empty()
    {
        out.push(("/refuse", "`refuse` refuses nothing".to_owned()));
    }
    for (at, list) in [
        ("/refuse/request_headers", &r.request_headers),
        ("/refuse/request_params", &r.request_params),
    ] {
        if list.len() > REFUSE_MAX || !list.iter().all(|n| name(n)) {
            out.push((at, format!("at most {REFUSE_MAX} plain names")));
        }
    }
    if r.message.as_deref().is_some_and(|m| !sentence(m)) {
        out.push((
            "/refuse/message",
            format!("one line of at most {REFUSE_MESSAGE_MAX} characters"),
        ));
    }
    if let Some(t) = &r.token_scopes {
        if t.scopes.is_empty() || t.scopes.len() > REFUSE_MAX || !t.scopes.iter().all(|s| name(s)) {
            out.push((
                "/refuse/token_scopes/scopes",
                format!("1 to {REFUSE_MAX} scope names"),
            ));
        }
        let plain = t.path.starts_with('/')
            && !t.path.starts_with("//")
            && t.path.len() <= 200
            && !t.path.contains("..")
            && t.path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'));
        if !plain {
            out.push((
                "/refuse/token_scopes/path",
                "a plain absolute path without a query".to_owned(),
            ));
        }
        if !t.at.starts_with('/') || t.at.len() > 100 {
            out.push((
                "/refuse/token_scopes/at",
                "a JSON pointer of the list of scope names".to_owned(),
            ));
        }
        if !sentence(&t.message) {
            out.push((
                "/refuse/token_scopes/message",
                format!("one line of at most {REFUSE_MESSAGE_MAX} characters"),
            ));
        }
        if app.hosts.is_empty() {
            out.push((
                "/refuse/token_scopes",
                "the token's record is read on a host of the app, and it has none".to_owned(),
            ));
        }
    }
    out
}

/// What `new` no longer refuses that `old` did, each in words: dropping a refusal widens what
/// the app may be sent. A token check that reads elsewhere is dropped whole.
#[must_use]
pub fn dropped(old: &App, new: &App) -> Vec<String> {
    let Some(was) = &old.refuse else {
        return Vec::new();
    };
    let empty = Refuse::default();
    let now = new.refuse.as_ref().unwrap_or(&empty);
    let gone = |was: &[String], now: &[String]| -> Vec<String> {
        was.iter()
            .filter(|w| !now.iter().any(|n| n.eq_ignore_ascii_case(w)))
            .cloned()
            .collect()
    };
    let mut out: Vec<String> = gone(&was.request_headers, &now.request_headers)
        .into_iter()
        .map(|h| format!("the `{h}` request header"))
        .collect();
    out.extend(
        gone(&was.request_params, &now.request_params)
            .into_iter()
            .map(|p| format!("the `{p}` request parameter")),
    );
    for old_entry in &was.paths {
        if !now.paths.iter().any(|n| n.refuses_all_of(old_entry)) {
            out.push(format!(
                "requests for `{}` {}",
                old_entry.methods.join("/"),
                old_entry.path
            ));
        }
    }
    if let Some(t) = &was.token_scopes {
        let kept: &[String] = match &now.token_scopes {
            Some(n) if n.path == t.path && n.at == t.at => &n.scopes,
            _ => &[],
        };
        out.extend(
            gone(&t.scopes, kept)
                .into_iter()
                .map(|s| format!("tokens with the `{s}` scope")),
        );
    }
    out
}
