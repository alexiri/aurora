//! A tool's `routes` (docs/09 §3.4 tools): the several requests one tool is, each told by how
//! its path ends, its method and, where one path serves two tools, a member of its body. A
//! route carries its own refusals, and may declare the shape its answer is reduced to.
//!
//! Everything here fails closed: a body that is not read with certainty picks no route, and an
//! answer that is not of the declared shape is withheld.
use super::{BodyCheck, ToolItem};
use aurora_policy::json::{fold, read_unrepeated};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// One request a tool with `routes` is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRoute {
    /// How the path ends, in segments ([`tail_match`]).
    pub tail: String,
    /// The route's HTTP methods (among the tool's).
    pub methods: Vec<String>,
    /// The member of the JSON body that picks this route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_body: Option<WhenBody>,
    /// As [`ToolItem::refuse_query`], for this route.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refuse_query: bool,
    /// As [`ToolItem::body_check`], for this route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_check: Option<BodyCheck>,
    /// The only parts of a successful answer the caller gets, applied by the gateway for every
    /// caller. Any other answer is withheld.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_shape: Option<AnswerShape>,
    /// With `answer_shape`: entries of the answer whose next request needs a header the shape
    /// drops are answered as errors instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_header: Option<NeedsHeader>,
}

/// Entries of the list `list` of an answer hold named requests to make next, under `actions`:
/// `{href, header}`. One whose `header` carries `header` (a credential the caller is not given)
/// and whose `href` is not on the server the request went to, where the gateway adds the
/// connection's own, cannot be made. Its entry keeps what the shape keeps, loses `actions` and
/// gets `error: {code: 403, message}`, so that a client gives up at once instead of trying,
/// and asking, again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NeedsHeader {
    pub list: String,
    pub actions: String,
    pub header: String,
    /// What the caller is told; agent- and person-facing words.
    pub message: String,
}

/// The server a request went to, as an answer's addresses are compared with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub https: bool,
    pub host: String,
    pub port: u16,
}

impl Origin {
    /// `href` is an address on this server: its scheme, host and port. Anything not read as
    /// plainly that is not.
    fn holds(&self, href: &str) -> bool {
        let (https, rest) = match (href.strip_prefix("https://"), href.strip_prefix("http://")) {
            (Some(rest), _) => (true, rest),
            (_, Some(rest)) => (false, rest),
            _ => return false,
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => match port.parse() {
                Ok(port) => (host, port),
                Err(_) => return false,
            },
            _ => (authority, if https { 443 } else { 80 }),
        };
        https == self.https && port == self.port && host.eq_ignore_ascii_case(&self.host)
    }
}

impl NeedsHeader {
    /// The action of `entry` cannot be made: see [`NeedsHeader`].
    fn unusable(&self, entry: &Value, origin: &Origin) -> bool {
        let Some(actions) = entry.get(&self.actions).and_then(Value::as_object) else {
            return false;
        };
        actions.values().any(|a| {
            let carries = a.get("header").and_then(Value::as_object).is_some_and(|h| {
                h.iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case(&self.header) && !v.is_null())
            });
            carries
                && !a
                    .get("href")
                    .and_then(Value::as_str)
                    .is_some_and(|href| origin.holds(href))
        })
    }

    /// `reduced`, the shape's reduction of `body`, with every entry that cannot be acted on
    /// answered as an error. `None` when the two cannot be read side by side: withheld.
    fn apply(&self, body: &[u8], reduced: &[u8], origin: &Origin) -> Option<Vec<u8>> {
        let sent = read_unrepeated(body).ok()?;
        let mut kept: Value = serde_json::from_slice(reduced).ok()?;
        let Some(entries) = sent.get(&self.list).and_then(Value::as_array) else {
            return Some(reduced.to_vec());
        };
        let out = kept.get_mut(&self.list)?.as_array_mut()?;
        if out.len() != entries.len() {
            return None;
        }
        for (sent, kept) in entries.iter().zip(out) {
            if self.unusable(sent, origin) {
                let kept = kept.as_object_mut()?;
                kept.remove(&self.actions);
                kept.insert(
                    "error".to_owned(),
                    serde_json::json!({"code": 403, "message": self.message}),
                );
            }
        }
        serde_json::to_vec(&kept).ok()
    }
}

/// What a route lets of its answer reach a caller: its shape, and what it answers as errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reduction {
    pub shape: AnswerShape,
    pub needs_header: Option<NeedsHeader>,
    pub origin: Origin,
}

impl Reduction {
    /// The answer as the caller gets it; `None` when it must be withheld.
    #[must_use]
    pub fn apply(&self, body: &[u8]) -> Option<Vec<u8>> {
        let reduced = self.shape.reduce(body)?;
        match &self.needs_header {
            Some(n) => n.apply(body, &reduced, &self.origin),
            None => Some(reduced),
        }
    }
}

impl ToolRoute {
    /// The route's tail and method cover the request.
    #[must_use]
    pub fn reaches(&self, path: &str, method: &str) -> bool {
        tail_match(&self.tail, path).is_some()
            && self.methods.iter().any(|m| m.eq_ignore_ascii_case(method))
    }
}

impl ToolItem {
    /// The tool promises that some of its answer never reaches a caller (`project`, or a
    /// route's `answer_shape`): a lane that cannot reduce an answer refuses it.
    #[must_use]
    pub fn filters_answer(&self) -> bool {
        self.project.is_some() || self.routes.iter().any(|r| r.answer_shape.is_some())
    }

    /// The route of the tool the request takes: its tail, method and body.
    #[must_use]
    pub fn route(
        &self,
        path: &str,
        method: &str,
        body: &[u8],
        truncated: bool,
    ) -> Option<&ToolRoute> {
        self.routes.iter().find(|r| {
            r.reaches(path, method)
                && r.when_body
                    .as_ref()
                    .is_none_or(|w| w.holds(body, truncated))
        })
    }
}

fn segments(path: &str) -> Vec<&str> {
    let rest = path.strip_prefix('/').unwrap_or(path);
    // One trailing `/` is not significant, as in path patterns.
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    rest.split('/').collect()
}

/// Whether `path` ends with the segments of `tail`, and the segment its `{}` stands at. A tail
/// segment is a name, `*` (any one segment), `{}` (the same, and returned) or `*suffix` (a
/// segment that ends in the suffix and has something before it). No segment matches an empty
/// one. A path with a `-` segment before the tail does not match: it starts a server's own
/// routes (`<project>/-/…`), where the rest is the name of something, not a repository.
#[must_use]
pub fn tail_match<'p>(tail: &str, path: &'p str) -> Option<Option<&'p str>> {
    let want: Vec<&str> = tail.split('/').collect();
    let have = segments(path);
    let from = have.len().checked_sub(want.len())?;
    if have[..from].contains(&"-") {
        return None;
    }
    let mut captured = None;
    for (w, h) in want.iter().zip(&have[from..]) {
        let ok = !h.is_empty()
            && match *w {
                "*" => true,
                "{}" => {
                    captured = Some(*h);
                    true
                }
                _ => match w.strip_prefix('*') {
                    Some(suffix) => h.len() > suffix.len() && h.ends_with(suffix),
                    None => h == w,
                },
            };
        if !ok {
            return None;
        }
    }
    Some(captured)
}

/// Whether every path `narrow` matches, `wide` matches too. False where it cannot be shown.
#[must_use]
pub fn tail_covers(wide: &str, narrow: &str) -> bool {
    let w: Vec<&str> = wide.split('/').collect();
    let n: Vec<&str> = narrow.split('/').collect();
    let Some(extra) = n.len().checked_sub(w.len()) else {
        return false;
    };
    // What `narrow` names before `wide` begins must never be a `-`, which `wide` refuses there.
    n[..extra].iter().all(|s| !matches!(*s, "-" | "*" | "{}"))
        && w.iter().zip(&n[extra..]).all(|(w, n)| match *w {
            "*" | "{}" => true,
            _ => match w.strip_prefix('*') {
                Some(suffix) => match n.strip_prefix('*') {
                    Some(longer) => longer.ends_with(suffix),
                    None => *n != "{}" && n.len() > suffix.len() && n.ends_with(suffix),
                },
                None => w == n,
            },
        })
}

/// Whether some path may match both tails.
#[must_use]
pub fn tails_may_meet(a: &str, b: &str) -> bool {
    a.rsplit('/').zip(b.rsplit('/')).all(|(a, b)| {
        if matches!(a, "*" | "{}") || matches!(b, "*" | "{}") {
            return true;
        }
        match (a.strip_prefix('*'), b.strip_prefix('*')) {
            (Some(a), Some(b)) => a.ends_with(b) || b.ends_with(a),
            (Some(suffix), None) => b.len() > suffix.len() && b.ends_with(suffix),
            (None, Some(suffix)) => a.len() > suffix.len() && a.ends_with(suffix),
            (None, None) => a == b,
        }
    })
}

/// Most segments of a tail.
pub const TAIL_SEGMENTS_MAX: usize = 8;

/// Whether `tail` is one [`tail_match`] reads: 1 to 8 segments, at most one `{}`.
#[must_use]
pub fn tail_ok(tail: &str) -> bool {
    let parts: Vec<&str> = tail.split('/').collect();
    let name = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    parts.len() <= TAIL_SEGMENTS_MAX
        && parts.iter().filter(|s| **s == "{}").count() <= 1
        && parts
            .iter()
            .all(|s| matches!(*s, "*" | "{}") || name(s.strip_prefix('*').unwrap_or(s)))
}

/// The repository a path addresses: everything up to its last segment named `<name>.git`.
#[must_use]
pub fn repository(path: &str) -> Option<String> {
    let have = segments(path);
    let last = have
        .iter()
        .rposition(|s| tail_match("*.git", s).is_some())?;
    Some(have[..=last].join("/"))
}

/// The member of a JSON body that picks a route: the body is one JSON object that repeats no
/// name at any depth, and holds `member`, in no other spelling beside it, as exactly `value`
/// (a string or a boolean; no other kind of value equals it). With `or_absent`, a body that
/// holds the member in no spelling picks the route too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhenBody {
    pub member: String,
    pub value: Value,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub or_absent: bool,
}

impl WhenBody {
    #[must_use]
    pub fn holds(&self, body: &[u8], truncated: bool) -> bool {
        if truncated {
            return false;
        }
        let Ok(Value::Object(o)) = read_unrepeated(body) else {
            return false;
        };
        let other_spelling = o
            .keys()
            .any(|k| *k != self.member && fold(k).eq(fold(&self.member)));
        !other_spelling
            && o.get(&self.member)
                .map_or(self.or_absent, |found| *found == self.value)
    }
}

/// A value of an answer shape that holds nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnswerLeaf {
    String,
    Number,
    Boolean,
    /// An `http` or `https` address that names no user or password.
    Url,
}

/// What a caller gets of an answer: a leaf, a list of one shape (written `[shape]`) or an
/// object of the named members only (written as a mapping). A member the shape does not name
/// is dropped, at any depth; a named member that is `null` or absent is left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AnswerShape {
    Leaf(AnswerLeaf),
    List([Box<AnswerShape>; 1]),
    Object(BTreeMap<String, AnswerShape>),
}

impl AnswerShape {
    /// The answer reduced to this shape; `None` when it must be withheld: it is not one JSON
    /// value, an object in it repeats a name, or a named part of it is of another kind.
    #[must_use]
    pub fn reduce(&self, body: &[u8]) -> Option<Vec<u8>> {
        let read = read_unrepeated(body).ok()?;
        serde_json::to_vec(&self.keep(&read)?).ok()
    }

    fn keep(&self, v: &Value) -> Option<Value> {
        match self {
            Self::Leaf(leaf) => leaf.holds(v).then(|| v.clone()),
            Self::List([of]) => v
                .as_array()?
                .iter()
                .map(|e| of.keep(e))
                .collect::<Option<Vec<_>>>()
                .map(Value::Array),
            Self::Object(members) => {
                let o = v.as_object()?;
                let mut out = serde_json::Map::new();
                for (name, shape) in members {
                    match o.get(name) {
                        None | Some(Value::Null) => {}
                        Some(v) => {
                            out.insert(name.clone(), shape.keep(v)?);
                        }
                    }
                }
                Some(Value::Object(out))
            }
        }
    }
}

impl AnswerLeaf {
    fn holds(self, v: &Value) -> bool {
        match self {
            Self::String => v.is_string(),
            Self::Number => v.is_number(),
            Self::Boolean => v.is_boolean(),
            Self::Url => v.as_str().is_some_and(web_address),
        }
    }
}

/// An `http` or `https` address whose authority names no user or password. Checked on the text
/// itself, so that no two address parsers can differ about where the authority ends: no `@` or
/// backslash in it, and no space or control character anywhere.
fn web_address(s: &str) -> bool {
    let Some(rest) = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty()
        && !authority.contains(['@', '\\'])
        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn origin(https: bool, host: &str, port: u16) -> Origin {
        Origin {
            https,
            host: host.to_owned(),
            port,
        }
    }

    #[test]
    fn an_origin_holds_only_addresses_plainly_on_its_scheme_host_and_port() {
        let o = origin(true, "git.example.com", 443);
        for href in [
            "https://git.example.com",
            "https://git.example.com/a/b",
            "https://git.example.com:443/a",
            "https://GIT.Example.COM/a",
            "https://git.example.com#a",
        ] {
            assert!(o.holds(href), "{href}");
        }
        for href in [
            "http://git.example.com/a",
            "http://git.example.com:443/a",
            // A scheme written otherwise is not read: not held.
            "HTTPS://git.example.com/a",
            "//git.example.com/a",
            "git.example.com/a",
            "https://git.example.com:444/a",
            "https://git.example.com:/a",
            "https://git.example.com:+443/a",
            "https://git.example.com:99999/a",
            "https://user@git.example.com/a",
            "https://user:pw@git.example.com/a",
            "https://git.example.com@other.example/a",
            "https://other.example\\@git.example.com/a",
            "https://git.example.com.other.example/a",
            "https://other.example/https://git.example.com/a",
            "",
        ] {
            assert!(!o.holds(href), "{href}");
        }
        let o = origin(false, "localhost", 8080);
        assert!(o.holds("http://localhost:8080/a"));
        assert!(!o.holds("http://localhost/a"));
        assert!(!o.holds("https://localhost:8080/a"));
        assert!(origin(false, "localhost", 80).holds("http://localhost/a"));
        let o = origin(true, "[::1]", 443);
        assert!(o.holds("https://[::1]/a") && o.holds("https://[::1]:443/a"));
        assert!(!o.holds("https://[::1]:444/a"));
    }

    fn rule() -> NeedsHeader {
        NeedsHeader {
            list: "objects".into(),
            actions: "actions".into(),
            header: "Authorization".into(),
            message: "no".into(),
        }
    }

    /// The entry `entry` as the caller gets it from a request on `https://git.example.com`,
    /// whose answer's shape keeps all of it but headers.
    fn answered(entry: &Value) -> Value {
        let mut reduced = entry.clone();
        for a in reduced
            .get_mut("actions")
            .and_then(Value::as_object_mut)
            .into_iter()
            .flat_map(|a| a.values_mut())
        {
            a.as_object_mut().unwrap().remove("header");
        }
        let sent = json!({"objects": [entry]}).to_string();
        let reduced = json!({"objects": [reduced]}).to_string();
        let out = rule()
            .apply(
                sent.as_bytes(),
                reduced.as_bytes(),
                &origin(true, "git.example.com", 443),
            )
            .unwrap();
        serde_json::from_slice::<Value>(&out).unwrap()["objects"][0].clone()
    }

    /// An upload or confirmation on another server cannot be made with anything the caller may
    /// be given: neither with a header nor with an address that is itself signed. On the
    /// request's own server the gateway adds the credential, unless the address carries a query.
    #[test]
    fn an_action_on_another_server_or_with_a_query_makes_its_entry_an_error() {
        let own = "https://git.example.com/storage/a";
        let far = "https://storage.example.net/a";
        let error = json!({"oid": "a", "error": {"code": 403, "message": "no"}});
        for actions in [
            json!({"upload": {"href": far, "header": {"Authorization": "x"}}}),
            json!({"upload": {"href": format!("{far}?X-Amz-Signature=x")}}),
            json!({"upload": {"href": far}}),
            json!({"upload": {"href": far, "header": {"Authorization": null}}}),
            json!({"upload": {"href": own}, "verify": {"href": far}}),
            json!({"upload": {"href": format!("{own}?token=x")}}),
            json!({"upload": {"href": own}, "verify": {"href": format!("{own}?t=x")}}),
            json!({"upload": {"header": {}}}),
            json!({"upload": "https://git.example.com/a"}),
        ] {
            let entry = json!({"oid": "a", "actions": actions});
            assert_eq!(answered_loosely(&entry), error, "{entry}");
        }
        for entry in [
            json!({"oid": "a"}),
            json!({"oid": "a", "actions": {}}),
            json!({"oid": "a", "actions": {"upload": {"href": own}}}),
            json!({"oid": "a", "actions": {"upload": {"href": own, "header": {"Authorization": "x"}}}}),
        ] {
            let got = answered(&entry);
            assert!(got.get("error").is_none(), "{entry}: {got}");
            assert_eq!(got.get("actions").is_some(), entry.get("actions").is_some());
        }
    }

    /// [`answered`] also for an action that is no object.
    fn answered_loosely(entry: &Value) -> Value {
        if entry["actions"]
            .as_object()
            .is_some_and(|a| a.values().all(Value::is_object))
        {
            return answered(entry);
        }
        let body = json!({"objects": [entry]}).to_string();
        let out = rule()
            .apply(
                body.as_bytes(),
                body.as_bytes(),
                &origin(true, "git.example.com", 443),
            )
            .unwrap();
        serde_json::from_slice::<Value>(&out).unwrap()["objects"][0].clone()
    }

    #[test]
    fn lists_that_cannot_be_read_side_by_side_withhold_the_answer() {
        let o = origin(true, "git.example.com", 443);
        let two = br#"{"objects":[{"oid":"a"},{"oid":"b"}]}"#;
        let one = br#"{"objects":[{"oid":"a"}]}"#;
        assert_eq!(rule().apply(two, one, &o), None);
        assert_eq!(rule().apply(one, two, &o), None);
        assert_eq!(rule().apply(one, br#"{}"#, &o), None);
        assert_eq!(rule().apply(one, br#"{"objects":{}}"#, &o), None);
        assert_eq!(rule().apply(b"not json", one, &o), None);
        // An answer with no such list holds no entry to act on.
        assert_eq!(rule().apply(b"{}", b"{}", &o), Some(b"{}".to_vec()));
    }
}
