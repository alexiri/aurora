//! Identification of the serving app and tool for a request, and the pure steps of the gateway's
//! credential resolution that depend on it (docs/06 pipeline steps 5–6, FIX-159, D-329, C-930).
//!
//! This is the **one** copy: the gateway's decision path, the policy simulator (`Check what would
//! happen`) and the effective view all call it, so what a person is told and what the gateway does
//! cannot diverge in identification, in the connection candidates of an app, in the winner rule or
//! in the tool tags. Nothing here touches a database or the network.
use aurora_policy::HostPattern;
use aurora_policy::facts::ToolTags;
use aurora_policy::graphql::{self, GraphqlKind as PolicyGql};

use crate::index::{HostIndex, Snapshot, host_serves, path_prefix_matches};
use crate::manifest::{
    GitKind, GraphqlKind, RefusedPath, RouteRef, ToolDefaultApproval, ToolItem, ToolRoute,
};
use crate::snapshot::{AppEntry, HostEntry};

/// The app serving the request (host entry of the snapshot, longest path prefix).
pub struct AppMatch<'a> {
    pub entry: &'a HostEntry,
    pub app: &'a AppEntry,
    /// The match comes from a registered app instance (the `{instance}` host entries), not from
    /// the static host index (D-74).
    pub instance: bool,
}

/// The winning (non-lost) static host entry of an **Active** claim for the request, and its app.
pub fn identify_app<'a>(
    snap: &'a Snapshot,
    host: &str,
    port: u16,
    path: &str,
) -> Option<AppMatch<'a>> {
    let entry = HostIndex::new(snap).lookup_port(host, port, path)?;
    let app = snap.app(&entry.app_id)?;
    Some(AppMatch {
        entry,
        app,
        instance: false,
    })
}

/// The app serving a request whose host exactly equals a registered instance's host: the app's
/// `{instance}` host entry with the longest matching path prefix (D-74).
pub fn identify_instance_app<'a>(
    snap: &'a Snapshot,
    app_id: &str,
    path: &str,
) -> Option<AppMatch<'a>> {
    let app = snap.app(app_id)?;
    app.instances.as_ref()?;
    let entry = snap
        .instance_entries(app_id)
        .filter(|e| path_prefix_matches(e.path_prefix.as_deref(), path))
        .max_by_key(|e| e.path_prefix.as_deref().map_or(0, str::len))?;
    Some(AppMatch {
        entry,
        app,
        instance: true,
    })
}

/// (D-275, SEC-109) The app of an `own_server` connection that pinned the request's origin (the
/// caller decided that; no host claim is involved): the section's synthetic entry.
pub fn identify_own_server_app<'a>(snap: &'a Snapshot, app_id: &str) -> Option<AppMatch<'a>> {
    let app = snap.app(app_id)?;
    app.own_server.as_ref()?;
    let entry = snap.own_server_entry(app_id)?;
    Some(AppMatch {
        entry,
        app,
        instance: false,
    })
}

/// The origin (`host:port`) the request's connection must have pinned: lowercase host, explicit
/// port.
pub fn origin_of(host: &str, port: u16) -> String {
    format!("{}:{port}", host.to_ascii_lowercase())
}

/// How to read a registered app instance (whose host equals the request host, already filtered
/// by the caller): its app id and base path.
pub type RegRead<R> = fn(&R) -> (&str, Option<&str>);

/// The result of [`identify_request`].
pub struct RequestApp<'a> {
    pub matched: AppMatch<'a>,
    /// Index (into the `instances` slice given) of the registration that serves the request
    /// (only when the app match came from it).
    pub instance: Option<usize>,
    /// The registration whose base path covers the request path, whether or not the app match came
    /// from it.
    pub selected: Option<usize>,
    /// The path the manifest decisions use (D-231, SEC-59): the path below the registration's
    /// base path when an instance serves the request, the request path otherwise.
    pub app_path: String,
}

/// (D-74, D-231, SEC-59) A host that is exactly a registered app instance serves that app's
/// `{instance}` host entries; otherwise the static host index decides. Registrations may share the
/// host under disjoint base paths: the one whose base path covers the (already normalized) path
/// serves the request. A path outside every base path matches no instance.
///
/// Returns the registration the request fell under even when no app resulted (`instance`), so the
/// caller can tell "an instance host used outside its base paths" apart.
pub fn instance_for<'a, R>(
    instances: &'a [R],
    path: &str,
    read: RegRead<R>,
) -> Option<(usize, &'a R)> {
    let sel = crate::instance::select(instances, path, |i| read(i).1)?;
    let ix = instances
        .iter()
        .position(|i| std::ptr::eq(i, sel))
        .unwrap_or(0);
    Some((ix, sel))
}

/// See [`instance_for`]; the app (if any) that serves `host:port path`.
pub fn identify_request<'a, R>(
    snap: &'a Snapshot,
    instances: &[R],
    read: RegRead<R>,
    host: &str,
    port: u16,
    path: &str,
) -> Option<RequestApp<'a>> {
    let inst = instance_for(instances, path, read);
    let inst_app_path = inst.map(|(_, i)| crate::instance::app_path(read(i).1, path).to_owned());
    let matched = inst
        .zip(inst_app_path.as_deref())
        .and_then(|((_, i), ap)| identify_instance_app(snap, read(i).0, ap))
        .or_else(|| identify_app(snap, host, port, path))?;
    let selected = inst.map(|(ix, _)| ix);
    let app_path = match inst_app_path {
        Some(ap) if matched.instance => ap,
        _ => path.to_owned(),
    };
    // An instance match carries its registration; a static match on a host that is also an
    // instance host has `instance: None` but keeps `selected`.
    Some(RequestApp {
        instance: selected.filter(|_| matched.instance),
        selected,
        matched,
        app_path,
    })
}

/// The registrations visible for a request host: those whose host equals it exactly, belonging to
/// an app that declares `instances`, and not shadowed by a static claim of **another** app on the
/// same host (fail closed: nothing is injected for it). `entries` are the Active host entries
/// whose host pattern matches the request host.
pub fn host_instances<R>(
    snap: &Snapshot,
    visible: impl IntoIterator<Item = R>,
    host: &str,
    entries: &[&HostEntry],
    host_of: impl Fn(&R) -> &str,
    app_of: impl Fn(&R) -> &str,
) -> Vec<R> {
    visible
        .into_iter()
        .filter(|i| host_of(i).eq_ignore_ascii_case(host))
        .filter(|i| snap.app(app_of(i)).is_some_and(|a| a.instances.is_some()))
        .filter(|i| !entries.iter().any(|e| e.app_id != app_of(i)))
        .collect()
}

/// Active host entries whose host pattern matches, whatever the path.
pub fn entries_for_host<'a>(snap: &'a Snapshot, host: &str, port: u16) -> Vec<&'a HostEntry> {
    snap.hosts
        .iter()
        .filter(|h| h.claim_status == crate::snapshot::ClaimStatus::Active)
        .filter(|h| HostPattern::lenient(&h.host).matches(host, port))
        .collect()
}

/// A connection as far as binding it to a request is concerned: the registration it is bound to
/// and the tenant host it was stored for.
pub type BindingRead<C, Id> = fn(&C) -> (Option<Id>, Option<&str>);

/// The connections of the serving app that are candidates for the request (`same` = every
/// connection of that app in scope). `on_instance` is the registration serving the request, when
/// the match came from an instance.
///
/// Tenant-bound entries only offer connections stored for this host; when none does, the
/// mismatching ones stay so that the guard answers 421. Instance host: only connections bound to
/// this very instance; connections of other instances stay so the guard answers 421, default-host
/// ones never ride here. Static (default) host of an instance-bound app: connections without an
/// instance; instance-bound ones stay only so the guard answers 421.
pub fn bind_connections<C: Clone, Id: PartialEq + Copy>(
    m: &AppMatch<'_>,
    on_instance: Option<Id>,
    host: &str,
    same: Vec<C>,
    read: BindingRead<C, Id>,
) -> Vec<C> {
    if let Some(iid) = on_instance {
        let ok: Vec<_> = same
            .iter()
            .filter(|c| read(c).0 == Some(iid))
            .cloned()
            .collect();
        if ok.is_empty() {
            same.into_iter().filter(|c| read(c).0.is_some()).collect()
        } else {
            ok
        }
    } else if m.app.instances.is_some() {
        let ok: Vec<_> = same
            .iter()
            .filter(|c| read(c).0.is_none())
            .cloned()
            .collect();
        if ok.is_empty() { same } else { ok }
    } else if m.entry.tenant.is_some() {
        let ok: Vec<_> = same
            .iter()
            .filter(|c| read(c).1.is_some_and(|t| t.eq_ignore_ascii_case(host)))
            .cloned()
            .collect();
        if ok.is_empty() { same } else { ok }
    } else {
        same
    }
}

/// (FIX-104, D-180, SEC-04) A credential claimed by a package's host entry or a generic secret's
/// host pattern is injected only into a request that leaves over TLS to the claimed port (443
/// when the claim names none). Plain HTTP or another port: an uncredentialed request.
pub fn claim_transport_ok(claim_port: Option<u16>, https: bool, port: u16) -> bool {
    https && port == claim_port.unwrap_or(443)
}

/// The port a host-entry claim names (`host:port`), if any.
pub fn claim_port(claim: &str) -> Option<u16> {
    HostPattern::lenient(claim).port()
}

/// What the winner rule (06 step 6) looks at in one granted candidate.
#[derive(Debug, Clone, Copy)]
pub struct Rank {
    pub is_app: bool,
    /// A generic secret limited to a path.
    pub path_limited: bool,
    pub workspace: bool,
}

/// Step 6: the indices that survive the precedence before ambiguity is declared: app connection
/// over generic secret; path-limited over whole-host secret; workspace over organization. One
/// survivor wins; several are refused as ambiguous (`multiple_connections` /
/// `multiple_providers`); none is "no credential".
pub fn narrow(c: &[Rank]) -> Vec<usize> {
    let mut sel: Vec<usize> = (0..c.len()).collect();
    if sel.iter().any(|&i| c[i].is_app) {
        sel.retain(|&i| c[i].is_app);
    }
    if sel.iter().any(|&i| c[i].path_limited) {
        sel.retain(|&i| c[i].path_limited);
    }
    if sel.iter().any(|&i| c[i].workspace) {
        sel.retain(|&i| c[i].workspace);
    }
    sel
}

/// Every tool the app's catalogue lists, read group first.
pub fn tools(app: &AppEntry) -> impl Iterator<Item = &ToolItem> {
    app.tools
        .iter()
        .flat_map(|t| [&t.read, &t.write])
        .flatten()
        .flat_map(|g| &g.items)
}

/// Every route of every tool of the app's catalogue, in declaration order (a tool without
/// `routes` is one route). Identification reads these, never a tool's matching keys.
pub fn routes(app: &AppEntry) -> impl Iterator<Item = RouteRef<'_>> {
    tools(app).flat_map(ToolItem::routes_effective)
}

/// The tool (and the route of it) a request was identified as. The tool is what a rule, a
/// grant or a limit names; the route is evidence for the log, the trace and the approval, and
/// the home of the technical checks. No decision reads `route_id`.
#[derive(Debug, Clone, Copy)]
pub struct Identified<'a> {
    pub tool: &'a ToolItem,
    /// `None` for a tool without `routes`.
    pub route: Option<&'a ToolRoute>,
    /// The route's id; the tool's id for a tool without `routes`.
    pub route_id: &'a str,
}

impl<'a> Identified<'a> {
    fn of(r: RouteRef<'a>) -> Self {
        Self {
            tool: r.tool,
            route: r.route,
            route_id: r.id(),
        }
    }

    /// The scopes (any of) the request needs: the route's own, else the tool's.
    #[must_use]
    pub fn scopes(&self) -> &'a [String] {
        match self.route {
            Some(r) if !r.scopes.is_empty() => &r.scopes,
            _ => &self.tool.scopes,
        }
    }
}

/// Some route of the tool's host, path and HTTP method covers the request.
pub fn serves(
    app: &AppEntry,
    instance: bool,
    t: &ToolItem,
    host: &str,
    port: u16,
    path: &str,
    method: &str,
) -> bool {
    t.routes_effective()
        .any(|r| serves_route(app, instance, &r, host, port, path, method))
}

/// The route's host, path and HTTP method cover the request.
pub fn serves_route(
    app: &AppEntry,
    instance: bool,
    r: &RouteRef<'_>,
    host: &str,
    port: u16,
    path: &str,
    method: &str,
) -> bool {
    reaches(app, instance, r, host, port, path, method) && !r.excepted(path)
}

/// [`serves_route`] without the `except_path`s.
fn reaches(
    app: &AppEntry,
    instance: bool,
    r: &RouteRef<'_>,
    host: &str,
    port: u16,
    path: &str,
    method: &str,
) -> bool {
    r.path_holds(path, true) && reaches_apart_from_path(app, instance, r, host, port, path, method)
}

/// [`reaches`] without the `path`s.
fn reaches_apart_from_path(
    app: &AppEntry,
    instance: bool,
    r: &RouteRef<'_>,
    host: &str,
    port: u16,
    path: &str,
    method: &str,
) -> bool {
    host_serves(app, r.host(), host, port, instance) && r.reaches_methods_and_tail(path, method)
}

/// The route would take the request but for what stands where it takes only a number
/// (`issues/1.json`, `issues/007`): the server may read the number and drop the rest, so it is
/// refused rather than left untooled, which would step around the rules that name the tool.
fn number_with_more(
    app: &AppEntry,
    instance: bool,
    r: &RouteRef<'_>,
    host: &str,
    port: u16,
    path: &str,
    method: &str,
) -> bool {
    r.has_number_segments()
        && r.path_holds(path, false)
        && !r.path_holds(path, true)
        && reaches_apart_from_path(app, instance, r, host, port, path, method)
}

/// (SEC-198) The route would take the request but for the case of its literal segments
/// (`…/PULLS/1/MERGE`), alone or with a format suffix taken off: a server that routes without
/// regard to case serves it as the named route, so it is refused rather than left to a fallback.
#[allow(clippy::too_many_arguments)]
fn another_case(
    app: &AppEntry,
    instance: bool,
    r: &RouteRef<'_>,
    host: &str,
    port: u16,
    path: &str,
    method: &str,
) -> bool {
    let bare = app
        .grants
        .refuse_format_suffix
        .then(|| without_suffix(path))
        .into_iter()
        .flatten();
    std::iter::once(path).chain(bare).any(|p| {
        r.path_holds_ignore_case(p)
            && !r.path_holds(p, false)
            && reaches_apart_from_path(app, instance, r, host, port, p, method)
    })
}

/// `path` without a format suffix of its last segment: every shorter reading of it, one per
/// dot (also written `%2E`).
fn without_suffix(path: &str) -> impl Iterator<Item = &str> {
    let path = path.strip_suffix('/').unwrap_or(path);
    let last = path.rfind('/').map_or(0, |i| i + 1);
    path.char_indices().filter_map(move |(i, c)| {
        let dot = c == '.'
            || path
                .get(i..i + 3)
                .is_some_and(|s| s.eq_ignore_ascii_case("%2e"));
        (dot && i > last).then(|| &path[..i])
    })
}

/// The route would take the request without a format suffix, on a server that drops one
/// (`grants.refuse_format_suffix`): refused rather than left untooled. An address a route takes
/// as it is (a branch named `main.json`) is that route's and does not count for it.
#[allow(clippy::too_many_arguments)]
fn suffixed(
    app: &AppEntry,
    instance: bool,
    r: &RouteRef<'_>,
    host: &str,
    port: u16,
    path: &str,
    query: Option<&str>,
    method: &str,
) -> bool {
    app.grants.refuse_format_suffix
        && without_suffix(path).any(|bare| {
            let git = aurora_policy::git::classify(bare, query);
            number_with_more(app, instance, r, host, port, bare, method)
                || (serves_route(app, instance, r, host, port, bare, method)
                    && (!serves_route(app, instance, r, host, port, path, method)
                        || r.git().is_some_and(|k| git_is(k, git))))
        })
}

/// (P6-GL2-2, SEC-198) The entry of the app's `refuse.paths` that refuses the request, if any:
/// its host (default: every host of the app), a method it lists, and its path pattern on the
/// path as every tool sees it. With `grants.refuse_format_suffix` the address with a format
/// suffix taken off also counts; `*` takes any segment, so a number with a leading zero does
/// not escape a pattern that names one. The literal segments compare without ASCII case, so an
/// upper-case spelling does not escape on a server that routes without regard to case.
#[must_use]
pub fn refused_path<'a>(
    app: &'a AppEntry,
    instance: bool,
    host: &str,
    port: u16,
    path: &str,
    method: &str,
) -> Option<std::borrow::Cow<'a, RefusedPath>> {
    // (FIX-380) A `;` parameter on a segment: a server that reads it as part of the address
    // serves `…/issue;x=1/K` as `…/issue/K`, which no tool takes. Writes only; reads stay.
    if app.grants.refuse_matrix_params
        && !["GET", "HEAD", "OPTIONS"]
            .iter()
            .any(|m| m.eq_ignore_ascii_case(method))
        && (path.contains(';') || path.to_ascii_lowercase().contains("%3b"))
    {
        return Some(std::borrow::Cow::Owned(RefusedPath {
            methods: vec![method.to_ascii_uppercase()],
            path: "a path with a `;` parameter".to_owned(),
            host: None,
        }));
    }
    let found = app.refuse.as_ref()?.paths.iter().find(|e| {
        e.methods.iter().any(|m| m.eq_ignore_ascii_case(method))
            && e.host
                .as_deref()
                .is_none_or(|h| host_serves(app, h, host, port, instance))
            && {
                let pat = aurora_policy::PathPattern::lenient(&e.path);
                // (SEC-198) The literal segments compare without case: some services route
                // `…/HOOKS` as they do `…/hooks`, so a spelling in capitals must not escape.
                pat.matches_ignore_case(path)
                    || (app.grants.refuse_format_suffix
                        && without_suffix(path).any(|bare| pat.matches_ignore_case(bare)))
            }
    });
    found.map(std::borrow::Cow::Borrowed)
}

/// A path a tool with `routes` covers (whatever its `except_path`) that a tool found by its
/// path pattern covers too: it could be either, so it is neither.
fn route_or_another(
    app: &AppEntry,
    instance: bool,
    host: &str,
    port: u16,
    path: &str,
    method: &str,
) -> bool {
    let reached = |r: &RouteRef<'_>| reaches(app, instance, r, host, port, path, method);
    routes(app)
        .filter(|a| a.route.is_some_and(|x| x.tail.is_some()) && reached(a))
        .any(|a| {
            routes(app).any(|b| {
                b.route.is_none_or(|x| x.tail.is_none())
                    && b.git().is_none()
                    && b.tool.id != a.tool.id
                    && reached(&b)
            })
        })
}

/// A request whose path ends like a git operation, reached by a git tool of that operation and
/// by another tool too (a repository file named `git-upload-pack`): it could be either, so it is
/// neither. Git tools are found by how a path ends, which a name in a REST path can copy.
fn git_or_another(
    app: &AppEntry,
    instance: bool,
    host: &str,
    port: u16,
    path: &str,
    method: &str,
    op: Option<aurora_policy::GitOp>,
) -> bool {
    let reached = |r: &RouteRef<'_>| reaches(app, instance, r, host, port, path, method);
    op.is_some()
        && routes(app).any(|r| r.git().is_some_and(|k| git_is(k, op)) && reached(&r))
        && routes(app).any(|r| r.git().is_none() && reached(&r))
}

/// A path that ends like a git operation and has a `-` segment before that ending, covered by
/// a git tool of the operation: under `-` are a server's own routes (`<project>/-/…`), so it
/// is no git tool. It is refused rather than left untooled, which a grant without the app's
/// `block_untooled` would send without that tool's rules, asking or checks.
fn git_under_dash(
    app: &AppEntry,
    instance: bool,
    host: &str,
    port: u16,
    path: &str,
    method: &str,
    op: Option<aurora_policy::GitOp>,
) -> bool {
    let mut before: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    // The service is the last segment, `info/refs` the last two.
    let ending = if path.trim_end_matches('/').ends_with("/info/refs") {
        2
    } else {
        1
    };
    before.truncate(before.len().saturating_sub(ending));
    op.is_some()
        && before.contains(&"-")
        && routes(app).any(|r| {
            r.git().is_some_and(|k| git_is(k, op))
                && reaches(app, instance, &r, host, port, path, method)
        })
}

fn git_is(kind: GitKind, op: Option<aurora_policy::GitOp>) -> bool {
    matches!(
        (kind, op),
        (GitKind::Fetch, Some(aurora_policy::GitOp::Fetch))
            | (GitKind::Push, Some(aurora_policy::GitOp::Push))
    )
}

/// (P6-GL2-3, SEC-199) The request is the discovery of a push: a `GET` of `info/refs`. It carries
/// no update and changes no ref.
#[must_use]
pub fn is_push_discovery(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("GET") && path.ends_with("/info/refs")
}

/// (P6-GL2-3, SEC-199) The update list of a push request as the gateway reads it, from the
/// buffered start of the body. Only a `POST` has one; every other request, one with several
/// `Content-Type` headers and one whose `Content-Encoding` is several is not read for certain.
/// This is the one reading: the matching, the card and the simulator all call it.
#[must_use]
pub fn read_push(
    method: &str,
    headers: &[(&str, &str)],
    body_prefix: &[u8],
    truncated: bool,
) -> aurora_policy::push::PushUpdates {
    if !method.eq_ignore_ascii_case("POST") {
        return aurora_policy::push::PushUpdates::Unreadable;
    }
    let mut types = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    let content_type = match (types.next(), types.next()) {
        (Some((_, v)), None) => Some(*v),
        _ => None,
    };
    let encodings: Vec<&str> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, v)| *v)
        .collect();
    let joined = (!encodings.is_empty()).then(|| encodings.join(","));
    aurora_policy::push::read_push_updates(content_type, joined.as_deref(), body_prefix, truncated)
}

/// (P6-GL2-3) The update list a push's card shows: the list [`read_push`] gives, and for the
/// discovery of a push (which carries none and changes nothing) the empty list read for certain.
#[must_use]
pub fn push_list_for_card(
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body_prefix: &[u8],
    truncated: bool,
) -> aurora_policy::push::PushUpdates {
    if is_push_discovery(method, path) {
        return aurora_policy::push::PushUpdates::Read { commands: vec![] };
    }
    read_push(method, headers, body_prefix, truncated)
}

/// (P6-GL2-3) Some route of the app with `push_updates` may take the request: a push (a `POST`
/// to a path git calls receive-pack, or its discovery) the app serves. The gateway then buffers
/// the start of the body, enough to read the update list.
pub fn needs_push_body(
    m: &AppMatch<'_>,
    host: &str,
    port: u16,
    path: &str,
    query: Option<&str>,
    method: &str,
) -> bool {
    aurora_policy::git::classify(path, query) == Some(aurora_policy::GitOp::Push)
        && method.eq_ignore_ascii_case("POST")
        && routes(m.app).any(|r| {
            r.push_updates().is_some()
                && serves_route(m.app, m.instance, &r, host, port, path, method)
        })
}

/// A GraphQL-tagged tool, a tool with a `form` parameter condition (Q8, D-124), or a tool with
/// a declared body shape (the gateway checks the whole body) may match: the body prefix is
/// needed to classify or to check. Other requests are unaffected.
pub fn needs_body(m: &AppMatch<'_>, host: &str, port: u16, path: &str, method: &str) -> bool {
    routes(m.app).any(|r| {
        (r.graphql().is_some()
            || r.params().is_some_and(aurora_policy::params::needs_body)
            || r.body_checked()
            || r.when_body().is_some())
            && serves_route(m.app, m.instance, &r, host, port, path, method)
    })
}

/// The catalogue tool for the request; GraphQL tools match on the fail-closed operation
/// kind, git tools on the smart-HTTP operation. Unmatched requests have `tool = None`.
#[allow(clippy::too_many_arguments)]
pub fn identify_tool<'a>(
    m: &AppMatch<'a>,
    host: &str,
    port: u16,
    path: &str,
    query: Option<&str>,
    method: &str,
    body_prefix: &[u8],
    truncated: bool,
    headers: &[(&str, &str)],
    connect_method: Option<&str>,
) -> Option<&'a ToolItem> {
    identify_route(
        m,
        host,
        port,
        path,
        query,
        method,
        body_prefix,
        truncated,
        headers,
        connect_method,
    )
    .map(|i| i.tool)
}

/// [`identify_tool`] with the route the request took (docs/09 §3.4 Matching order: tools in
/// declaration order, routes in declaration order inside each tool, first match wins).
#[allow(clippy::too_many_arguments)]
pub fn identify_route<'a>(
    m: &AppMatch<'a>,
    host: &str,
    port: u16,
    path: &str,
    query: Option<&str>,
    method: &str,
    body_prefix: &[u8],
    truncated: bool,
    headers: &[(&str, &str)],
    connect_method: Option<&str>,
) -> Option<Identified<'a>> {
    identify_route_in(
        m.app,
        m.instance,
        host,
        port,
        path,
        query,
        method,
        body_prefix,
        truncated,
        headers,
        connect_method,
    )
}

/// [`identify_tool`] for a known app without a host entry: the database lane resolves the app
/// from the connection and matches its tools on the synthetic `<id>.db.aurora.internal` host
/// (`instance` is `false` there: database apps are never instance-bound).
#[allow(clippy::too_many_arguments)]
pub fn identify_tool_in<'a>(
    app: &'a AppEntry,
    instance: bool,
    host: &str,
    port: u16,
    path: &str,
    query: Option<&str>,
    method: &str,
    body_prefix: &[u8],
    truncated: bool,
    headers: &[(&str, &str)],
    connect_method: Option<&str>,
) -> Option<&'a ToolItem> {
    identify_route_in(
        app,
        instance,
        host,
        port,
        path,
        query,
        method,
        body_prefix,
        truncated,
        headers,
        connect_method,
    )
    .map(|i| i.tool)
}

/// [`identify_route`] for a known app without a host entry.
#[allow(clippy::too_many_arguments)]
pub fn identify_route_in<'a>(
    app: &'a AppEntry,
    instance: bool,
    host: &str,
    port: u16,
    path: &str,
    query: Option<&str>,
    method: &str,
    body_prefix: &[u8],
    truncated: bool,
    headers: &[(&str, &str)],
    connect_method: Option<&str>,
) -> Option<Identified<'a>> {
    let git = aurora_policy::git::classify(path, query);
    // (P6-GL2-2, SEC-198) What the app refuses by name is no tool's, whatever else it is.
    if refused_path(app, instance, host, port, path, method).is_some()
        || git_or_another(app, instance, host, port, path, method, git)
        || git_under_dash(app, instance, host, port, path, method, git)
        || route_or_another(app, instance, host, port, path, method)
    {
        return None;
    }
    let input = RequestInput {
        host,
        port,
        path,
        query,
        method,
        body_prefix,
        truncated,
        headers,
        connect_method,
    };
    // (P6-GL2-2) Matching order: the named tools, then (no) the near-miss rule, then the
    // fallback tools. A request a named route nearly takes never reaches a fallback.
    let pick = |fallback: bool| {
        routes(app)
            .filter(|r| r.tool.fallback == fallback)
            .find(|r| route_takes(app, instance, r, &input))
    };
    if let Some(r) = pick(false) {
        return Some(Identified::of(r));
    }
    if near_miss(app, instance, &input).is_some() {
        return None;
    }
    pick(true).map(Identified::of)
}

/// What a request is, as the matching of routes reads it.
struct RequestInput<'r> {
    host: &'r str,
    port: u16,
    path: &'r str,
    query: Option<&'r str>,
    method: &'r str,
    body_prefix: &'r [u8],
    truncated: bool,
    headers: &'r [(&'r str, &'r str)],
    connect_method: Option<&'r str>,
}

/// The route takes the request: everything it says holds.
fn route_takes(app: &AppEntry, instance: bool, r: &RouteRef<'_>, q: &RequestInput<'_>) -> bool {
    // (FIX-123, D-214) A tool restricted to other connect methods is not this connection's.
    r.applies_to(q.connect_method)
        && serves_route(app, instance, r, q.host, q.port, q.path, q.method)
        && route_conditions_hold(r, q)
}

/// The route's own conditions on the request hold (not its host, path, methods and tail).
fn route_conditions_hold(r: &RouteRef<'_>, q: &RequestInput<'_>) -> bool {
    let git = aurora_policy::git::classify(q.path, q.query);
    route_conditions_hold_but_body(r, q)
        && r.git().is_none_or(|k| git_is(k, git))
        && r.push_updates().is_none_or(|k| {
            k.takes(
                is_push_discovery(q.method, q.path),
                &read_push(q.method, q.headers, q.body_prefix, q.truncated),
            )
        })
        && r.when_body()
            .is_none_or(|w| w.holds(q.body_prefix, q.truncated))
}

/// (P6-GL2-2, SEC-198) The near-miss rule: the first route of a non-fallback tool that the
/// request would take if its hardening were ignored, and that did not take it. Hardening is a
/// format suffix on the last segment (for an app that drops one), a `number_segments` segment
/// that is not plain digits, a `when_body` that picks no route, and the case of the literal
/// segments of the path (a server that routes without it serves the named route). Not a near miss: another
/// host, method or path shape, a `params` condition or kind that does not hold, an
/// `except_path` hit.
fn near_miss<'a>(app: &'a AppEntry, instance: bool, q: &RequestInput<'_>) -> Option<RouteRef<'a>> {
    routes(app).filter(|r| !r.tool.fallback).find(|r| {
        r.applies_to(q.connect_method)
            && !r.excepted(q.path)
            && route_conditions_hold_but_body(r, q)
            && (another_case(app, instance, r, q.host, q.port, q.path, q.method)
                || number_with_more(app, instance, r, q.host, q.port, q.path, q.method)
                || suffixed(app, instance, r, q.host, q.port, q.path, q.query, q.method)
                || (r.when_body().is_some()
                    && serves_route(app, instance, r, q.host, q.port, q.path, q.method)))
    })
}

/// [`route_conditions_hold`] without the `git` kind and the `when_body`, which a near miss is
/// about (P4-GRANTS, Q8, D-124, SEC-68: fail closed, any doubt means "not this tool").
fn route_conditions_hold_but_body(r: &RouteRef<'_>, q: &RequestInput<'_>) -> bool {
    let gql = graphql::classify(q.body_prefix, q.truncated, q.query);
    let params = aurora_policy::ParamInput {
        query: q.query,
        headers: q.headers,
        body: q.body_prefix,
        truncated: q.truncated,
    };
    let header = |name: &str| {
        q.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| *v)
            .collect::<Vec<_>>()
    };
    // (P6-GL2-2, SEC-200) A route with `graphql_fields` takes only a document read for
    // certain, sent as JSON and not compressed, whose one field it names.
    let fields_ok = r
        .route
        .and_then(|x| x.graphql_fields.as_ref())
        .is_none_or(|names| {
            let json_type = matches!(header("content-type").as_slice(), [ct]
                if ct.split(';').next().is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json")));
            let plain = header("content-encoding")
                .iter()
                .all(|e| e.trim().is_empty() || e.trim().eq_ignore_ascii_case("identity"));
            json_type
                && plain
                && aurora_policy::graphql::top_level_field(q.body_prefix, q.truncated, q.query)
                    .is_some_and(|f| names.contains(&f))
        });
    fields_ok
        && r.params()
            .is_none_or(|p| aurora_policy::params::matches(p, &params))
        && r.graphql().is_none_or(|k| {
            matches!(
                (k, gql),
                (GraphqlKind::Query, PolicyGql::Query)
                    | (GraphqlKind::Mutation, PolicyGql::Mutation)
            )
        })
}

/// (FIX-136, D-241) The tool needs scopes (any of) and the connection's known scopes hold none of
/// them. Unknown scopes (empty) never refuse: they are trusted only to refuse, never to widen, and
/// an undeclared token may well have them.
pub fn scope_missing(tool_scopes: &[String], known: &[String]) -> bool {
    !tool_scopes.is_empty() && !known.is_empty() && !tool_scopes.iter().any(|s| known.contains(s))
}

/// The tags the policy evaluator looks at, from the parts of a tool. `write`: the catalogue lists
/// the tool in the write group (FIX-133).
pub fn tags(
    write: bool,
    graphql: bool,
    git: bool,
    scope_missing: bool,
    approval: Option<ToolDefaultApproval>,
    default_off: bool,
) -> ToolTags {
    ToolTags {
        scope_missing,
        graphql,
        git,
        write,
        // (P5-TOOLASK, C-1042) Only a write tool can default to Ask or always ask (the linter
        // refuses the rest).
        ask_default: write && approval == Some(ToolDefaultApproval::Ask),
        ask_always: write && approval == Some(ToolDefaultApproval::Always),
        default_off,
        ..ToolTags::default()
    }
}

/// The tags of a request of the app that selected no tool: whether that is because two tools
/// could be it, which the evaluator refuses under every grant. So is a request on a route that
/// a body member picks, when the body picked none, and one a tool would take but for what
/// follows the digits of a number or for a format suffix the app's server drops: a server may
/// still read it as that tool's, and a rule that names it would be stepped around.
#[allow(clippy::too_many_arguments)]
pub fn unmatched_tags<'a>(
    m: &AppMatch<'a>,
    host: &str,
    port: u16,
    path: &str,
    query: Option<&str>,
    method: &str,
    body_prefix: &[u8],
    truncated: bool,
    headers: &[(&str, &str)],
    connect_method: Option<&str>,
) -> Unmatched<'a> {
    let git = aurora_policy::git::classify(path, query);
    let q = RequestInput {
        host,
        port,
        path,
        query,
        method,
        body_prefix,
        truncated,
        headers,
        connect_method,
    };
    let near = near_miss(m.app, m.instance, &q);
    let path_refused = refused_path(m.app, m.instance, host, port, path, method).is_some();
    Unmatched {
        tags: ToolTags {
            ambiguous: near.is_some()
                || git_or_another(m.app, m.instance, host, port, path, method, git)
                || git_under_dash(m.app, m.instance, host, port, path, method, git)
                || route_or_another(m.app, m.instance, host, port, path, method),
            path_refused,
            ..ToolTags::default()
        },
        near,
    }
}

/// [`unmatched_tags`]: the tags, and the named route a near miss nearly took.
pub struct Unmatched<'a> {
    pub tags: ToolTags,
    pub near: Option<RouteRef<'a>>,
}

impl Unmatched<'_> {
    /// The near route in words for a person or an agent: its card's title, else its tool's name.
    /// Never an id.
    #[must_use]
    pub fn near_title(&self, app: &AppEntry) -> Option<String> {
        self.near.as_ref().map(|r| {
            app.approvals
                .get(r.id())
                .map_or_else(|| r.tool.name.clone(), |a| a.title.clone())
        })
    }
}

/// [`tags`] of a catalogue tool of `app`; `known_scopes` are the winning connection's scopes
/// (`None`: no connection won).
pub fn tool_tags(app: &AppEntry, t: &ToolItem, known_scopes: Option<&[String]>) -> ToolTags {
    // A tool with routes is tagged as any of its routes would be (the effective view has no
    // request to tell which one).
    tags(
        app.tools
            .as_ref()
            .and_then(|g| g.write.as_ref())
            .is_some_and(|g| g.items.iter().any(|i| i.id == t.id)),
        t.routes_effective().any(|r| r.graphql().is_some()),
        t.routes_effective().any(|r| r.git().is_some()),
        known_scopes.is_some_and(|k| {
            scope_missing(&t.scopes, k)
                || t.routes
                    .iter()
                    .any(|r| !r.scopes.is_empty() && scope_missing(&r.scopes, k))
        }),
        t.approval,
        t.default.is_some(),
    )
}

/// [`tool_tags`] of the route a request took: its `graphql`, `git` and `scopes`.
pub fn route_tags(app: &AppEntry, i: &Identified<'_>, known_scopes: Option<&[String]>) -> ToolTags {
    let r = RouteRef {
        tool: i.tool,
        route: i.route,
    };
    tags(
        app.tools
            .as_ref()
            .and_then(|g| g.write.as_ref())
            .is_some_and(|g| g.items.iter().any(|t| t.id == i.tool.id)),
        r.graphql().is_some(),
        r.git().is_some(),
        known_scopes.is_some_and(|k| scope_missing(i.scopes(), k)),
        i.tool.approval,
        i.tool.default.is_some(),
    )
}
