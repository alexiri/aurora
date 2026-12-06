//! A tool's `routes` (docs/09 §3.4 tools): the several requests one tool is, each told by how
//! its path ends, its method and, where one path serves two tools, a member of its body. A
//! route carries its own refusals, and may declare the shape its answer is reduced to.
//!
//! Everything here fails closed: a body that is not read with certainty picks no route, and an
//! answer that is not of the declared shape is withheld.
use super::{BodyCheck, GitKind, GraphqlKind, ParamCondition, ToolItem};
use aurora_policy::json::{fold, read_unrepeated};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// One request shape a tool with `routes` is. A route is evidence (which request matched) and
/// the home of technical checks; it is never something a rule, grant or limit names (docs/09
/// §3.4): only the tool is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRoute {
    /// The route's id, unique in the app. Absent only on a FIX-343 `tail` route of a package
    /// that uses none of the newer keys (its effective id is its tool's id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// A path pattern inside the tool's outer bound (instead of `tail`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// How the path ends, in segments ([`tail_match`]) (instead of `path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
    /// The host of the route; absent = the tool's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The route's HTTP methods (among the tool's); absent = the tool's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<String>,
    /// A path pattern this route never matches, inside its `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub except_path: Option<String>,
    /// As [`ToolItem::number_segments`], for this route.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub number_segments: Vec<u8>,
    /// As [`ToolItem::git`], for this route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitKind>,
    /// As [`ToolItem::graphql`], for this route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphql: Option<GraphqlKind>,
    /// As [`ToolItem::params`], for this route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Vec<ParamCondition>>,
    /// As [`ToolItem::project`], for this route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Vec<String>>,
    /// As [`ToolItem::scopes`], for this route.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// As [`ToolItem::connect_methods`], for this route.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connect_methods: Vec<String>,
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
    /// With `answer_shape`: entries of the answer that name a next request elsewhere than on
    /// the server asked are answered as errors instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_server_actions: Option<OwnServerActions>,
    /// (P6-GL2-2, SEC-200) With `graphql`: the route takes only a document read for certain as
    /// one operation of one top-level field named here (the alias is ignored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphql_fields: Option<Vec<String>>,
    /// (P6-GL2-2, SEC-204) Member names removed at every depth of a successful JSON answer, for
    /// every caller (after `answer_shape`, when both are declared).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_drop: Option<Vec<String>>,
    /// (P6-GL2-3, SEC-199) With `git: push`: the route takes the pushes whose update list is of
    /// this kind (see [`PushUpdatesKind`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_updates: Option<PushUpdatesKind>,
}

/// (P6-GL2-3, SEC-199) Which pushes a `git: push` route takes, by the list of ref updates the
/// push asks for. Two routes of an app and host, one of each kind, share all pushes between
/// two tools, so no push is without a tool and none has two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushUpdatesKind {
    /// A list read for certain with no delete and no update of a tag, and the discovery request.
    Plain,
    /// A `POST` whose list has a delete or an update of a tag, or is not read for certain.
    DestructiveOrUnreadable,
}

impl PushUpdatesKind {
    /// Whether a request of this kind is the route's. `discovery`: a `GET` of `info/refs`
    /// (carries no update). Every other request, and any doubt, belongs to the stricter kind:
    /// the two kinds exclude each other, so the order the routes are declared in decides nothing.
    #[must_use]
    pub fn takes(self, discovery: bool, updates: &aurora_policy::push::PushUpdates) -> bool {
        let plain = discovery || updates.is_plain();
        match self {
            Self::Plain => plain,
            Self::DestructiveOrUnreadable => !plain,
        }
    }
}

/// Entries of the list `list` of an answer hold named requests to make next, under `actions`,
/// each at an `href`. Only a request to the server asked, where the gateway adds the
/// connection's credential, at an address without a query can be made: elsewhere the caller
/// would need a credential of the answer, whether it is a header or a signed address. An entry
/// with any other action keeps what the shape keeps, loses `actions` and gets
/// `error: {code: 403, message}`, so that it is passed on without that address and a client
/// gives up at once instead of trying, and asking, again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnServerActions {
    pub list: String,
    pub actions: String,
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
                // Digits only: `parse` also takes a sign.
                Ok(number) if port.bytes().all(|b| b.is_ascii_digit()) => (host, number),
                _ => return false,
            },
            _ => (authority, if https { 443 } else { 80 }),
        };
        https == self.https && port == self.port && host.eq_ignore_ascii_case(&self.host)
    }
}

impl OwnServerActions {
    /// An action of `entry` cannot be made: see [`OwnServerActions`].
    fn unusable(&self, entry: &Value, origin: &Origin) -> bool {
        let Some(actions) = entry.get(&self.actions).and_then(Value::as_object) else {
            return false;
        };
        actions.values().any(|a| {
            !a.get("href")
                .and_then(Value::as_str)
                .is_some_and(|href| !href.contains('?') && origin.holds(href))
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
    pub own_server_actions: Option<OwnServerActions>,
    pub origin: Origin,
    /// (P6-GL2-2) With the shape: names removed at every depth after the shape is applied.
    pub drop: Vec<String>,
}

impl Reduction {
    /// The answer as the caller gets it; `None` when it must be withheld.
    #[must_use]
    pub fn apply(&self, body: &[u8]) -> Option<Vec<u8>> {
        let reduced = self.shape.reduce(body)?;
        let shaped = match &self.own_server_actions {
            Some(own) => own.apply(body, &reduced, &self.origin)?,
            None => reduced,
        };
        if self.drop.is_empty() {
            Some(shaped)
        } else {
            drop_members(&shaped, &self.drop).filter(|_| drop_members(body, &self.drop).is_some())
        }
    }
}

/// (P6-GL2-2, SEC-204) `body` with every member named in `names` removed at every depth, top-level
/// arrays included; everything else as the server sent it. An empty (or whitespace-only) body has
/// nothing to drop and passes unchanged. `None` (the answer is withheld) when
/// the body is not one JSON value or an object repeats a dropped name: which of the two a
/// receiver reads is not for the gateway to guess.
#[must_use]
pub fn drop_members(body: &[u8], names: &[String]) -> Option<Vec<u8>> {
    fn repeats(node: &aurora_policy::json::Node, names: &[String]) -> bool {
        use aurora_policy::json::Node;
        match node {
            Node::Scalar(_) => false,
            Node::Array(items) => items.iter().any(|n| repeats(n, names)),
            Node::Object(members) => members.iter().enumerate().any(|(i, (k, v))| {
                (names.contains(k) && members[..i].iter().any(|(o, _)| o == k)) || repeats(v, names)
            }),
        }
    }
    fn strip(v: &mut Value, names: &[String]) {
        match v {
            Value::Array(items) => items.iter_mut().for_each(|i| strip(i, names)),
            Value::Object(map) => {
                map.retain(|k, _| !names.contains(k));
                map.values_mut().for_each(|i| strip(i, names));
            }
            _ => {}
        }
    }
    // An answer with nothing in it (a 204 after a DELETE) has no member to drop: it passes as it
    // is. Every other body that is not one JSON value is still withheld.
    if body.iter().all(u8::is_ascii_whitespace) {
        return Some(body.to_vec());
    }
    let node = aurora_policy::json::parse(body)?;
    if repeats(&node, names) {
        return None;
    }
    let mut v: Value = serde_json::from_slice(body).ok()?;
    strip(&mut v, names);
    serde_json::to_vec(&v).ok()
}

impl ToolRoute {
    /// The route's own tail and methods cover the request (its `path`, `host` and the tool's
    /// outer bound are checked by the identification).
    #[must_use]
    pub fn reaches(&self, path: &str, method: &str) -> bool {
        self.tail
            .as_deref()
            .is_none_or(|t| tail_match(t, path).is_some())
            && (self.methods.is_empty()
                || self.methods.iter().any(|m| m.eq_ignore_ascii_case(method)))
    }
}

/// One route of a tool as a consumer reads it (docs/09 §3.4 Back-compatible): a tool with no
/// `routes` is one route whose id is the tool's id and whose matching keys are the tool's own.
/// Every consumer reads routes through this view, never a tool's matching keys.
#[derive(Debug, Clone, Copy)]
pub struct RouteRef<'a> {
    pub tool: &'a ToolItem,
    /// `None` for the one implicit route of a tool without `routes`.
    pub route: Option<&'a ToolRoute>,
}

impl<'a> RouteRef<'a> {
    /// The route's id (the tool's id for an implicit route and for a grandfathered `tail`
    /// route without one). Evidence for logs and display only: no decision reads it.
    #[must_use]
    pub fn id(&self) -> &'a str {
        self.route
            .and_then(|r| r.id.as_deref())
            .unwrap_or(&self.tool.id)
    }

    /// The host the route serves: its own, else the tool's.
    #[must_use]
    pub fn host(&self) -> &'a str {
        self.route
            .and_then(|r| r.host.as_deref())
            .unwrap_or(&self.tool.host)
    }

    /// The route's own HTTP methods, else the tool's (empty = any).
    #[must_use]
    pub fn methods(&self) -> &'a [String] {
        match self.route {
            Some(r) if !r.methods.is_empty() => &r.methods,
            _ => &self.tool.methods,
        }
    }

    #[must_use]
    pub fn git(&self) -> Option<GitKind> {
        match self.route {
            Some(r) => r.git,
            None => self.tool.git,
        }
    }

    /// (P6-GL2-3) The kind of push the route takes; only a route of `routes` declares one.
    #[must_use]
    pub fn push_updates(&self) -> Option<PushUpdatesKind> {
        self.route.and_then(|r| r.push_updates)
    }

    #[must_use]
    pub fn graphql(&self) -> Option<GraphqlKind> {
        match self.route {
            Some(r) => r.graphql,
            None => self.tool.graphql,
        }
    }

    #[must_use]
    pub fn params(&self) -> Option<&'a [ParamCondition]> {
        match self.route {
            Some(r) => r.params.as_deref(),
            None => self.tool.params.as_deref(),
        }
    }

    #[must_use]
    pub fn when_body(&self) -> Option<&'a WhenBody> {
        self.route.and_then(|r| r.when_body.as_ref())
    }

    #[must_use]
    pub fn body_checked(&self) -> bool {
        self.tool.body_check.is_some() || self.route.is_some_and(|r| r.body_check.is_some())
    }

    /// Whether the route's own `number_segments` (or the tool's, for an implicit route and a
    /// route without a `path`) are declared.
    #[must_use]
    pub fn has_number_segments(&self) -> bool {
        match self.route {
            Some(r) if r.path.is_some() => !r.number_segments.is_empty(),
            _ => !self.tool.number_segments.is_empty(),
        }
    }

    /// (FIX-123) The route works with the connection's method; the tool's own limit holds too.
    #[must_use]
    pub fn applies_to(&self, method: Option<&str>) -> bool {
        self.tool.applies_to(method)
            && self.route.is_none_or(|r| {
                r.connect_methods.is_empty()
                    || method.is_none_or(|m| r.connect_methods.iter().any(|x| x == m))
            })
    }

    /// The path patterns hold: the tool's outer bound, then the route's own `path`; `numbers`
    /// applies each one's `number_segments`. The tail is not read here ([`Self::reaches_apart`]).
    #[must_use]
    pub fn path_holds(&self, path: &str, numbers: bool) -> bool {
        let pat = |p: &str, n: &[u8]| {
            let pat = aurora_policy::PathPattern::lenient(p);
            if numbers { pat.with_numbers(n) } else { pat }.matches(path)
        };
        pat(&self.tool.path, &self.tool.number_segments)
            && self
                .route
                .and_then(|r| r.path.as_deref().map(|p| pat(p, &r.number_segments)))
                .unwrap_or(true)
    }

    /// [`Self::path_holds`] without `number_segments`, with the literal segments compared without
    /// ASCII case: the path is the route's but for how it is spelled (SEC-198, the near-miss
    /// rule).
    #[must_use]
    pub fn path_holds_ignore_case(&self, path: &str) -> bool {
        let pat = |p: &str| aurora_policy::PathPattern::lenient(p).matches_ignore_case(path);
        pat(&self.tool.path)
            && self
                .route
                .and_then(|r| r.path.as_deref().map(pat))
                .unwrap_or(true)
    }

    /// An `except_path` of the tool (the outer bound) or of the route covers the path.
    #[must_use]
    pub fn excepted(&self, path: &str) -> bool {
        let hit = |p: &str| aurora_policy::PathPattern::lenient(p).matches(path);
        self.tool.except_path.as_deref().is_some_and(hit)
            || self
                .route
                .and_then(|r| r.except_path.as_deref())
                .is_some_and(hit)
    }

    /// The route's own tail and methods, and the tool's methods, cover the request.
    #[must_use]
    pub fn reaches_methods_and_tail(&self, path: &str, method: &str) -> bool {
        let any =
            |ms: &[String]| ms.is_empty() || ms.iter().any(|m| m.eq_ignore_ascii_case(method));
        any(&self.tool.methods) && self.route.is_none_or(|r| r.reaches(path, method))
    }
}

impl ToolItem {
    /// The tool's routes as consumers read them: its `routes` in declaration order, or the one
    /// implicit route of a tool without any.
    pub fn routes_effective(&self) -> impl Iterator<Item = RouteRef<'_>> {
        let implicit = self.routes.is_empty().then_some(RouteRef {
            tool: self,
            route: None,
        });
        implicit
            .into_iter()
            .chain(self.routes.iter().map(move |r| RouteRef {
                tool: self,
                route: Some(r),
            }))
    }

    /// The tool promises that some of its answer never reaches a caller (`project`, or a
    /// route's `answer_shape`): a lane that cannot reduce an answer refuses it.
    #[must_use]
    pub fn filters_answer(&self) -> bool {
        self.project.is_some()
            || self.answer_drop.is_some()
            || self
                .routes
                .iter()
                .any(|r| r.answer_shape.is_some() || r.project.is_some() || r.answer_drop.is_some())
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

    fn rule() -> OwnServerActions {
        OwnServerActions {
            list: "objects".into(),
            actions: "actions".into(),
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
