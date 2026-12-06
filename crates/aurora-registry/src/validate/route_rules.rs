//! (FIX-343) The rules of a tool's `routes` (docs/09 §3.4 tools) and of the card fields that
//! go with them.
use crate::Violation;
use crate::manifest::{AnswerShape, App, Source, ToolItem, ToolRoute, tail_ok};
use aurora_core::limits::TOOL_ROUTES_MAX;
use aurora_policy::PathPattern;
use std::collections::BTreeMap;

/// Longest tool description, and route ids as `[a-z][a-z0-9_]*`.
const DESCRIPTION_MAX: usize = 200;
const ROUTE_ID_MAX: usize = 64;

fn route_id_ok(id: &str) -> bool {
    id.len() <= ROUTE_ID_MAX
        && id.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A route that declares any key newer than FIX-343's `tail`, `methods`, `when_body`,
/// `refuse_query`, `body_check`, `answer_shape` and `own_server_actions`.
fn newer_keys(r: &ToolRoute) -> bool {
    r.id.is_some()
        || r.path.is_some()
        || r.host.is_some()
        || r.except_path.is_some()
        || !r.number_segments.is_empty()
        || r.git.is_some()
        || r.graphql.is_some()
        || r.params.is_some()
        || r.project.is_some()
        || !r.scopes.is_empty()
        || !r.connect_methods.is_empty()
}

fn tools_of(app: &App) -> impl Iterator<Item = (&'static str, usize, &ToolItem)> {
    app.tools.iter().flat_map(|t| {
        [("read", &t.read), ("write", &t.write)]
            .into_iter()
            .flat_map(|(g, grp)| {
                grp.iter()
                    .flat_map(move |g2| g2.items.iter().enumerate().map(move |(j, it)| (g, j, it)))
            })
    })
}

/// (P6-GL2-1) A route without an `id` is grandfathered only when it is a FIX-343 `tail` route
/// and no tool or route of the package uses a newer key: its effective id is its tool's id.
fn newer_in_use(app: &App) -> bool {
    tools_of(app).any(|(_, _, t)| t.routes.iter().any(newer_keys))
}

/// Route ids of the app: how often each is declared.
fn route_ids(app: &App) -> BTreeMap<&str, usize> {
    let mut ids = BTreeMap::new();
    for (_, _, t) in tools_of(app) {
        for r in &t.routes {
            if let Some(id) = r.id.as_deref() {
                *ids.entry(id).or_insert(0) += 1;
            }
        }
    }
    ids
}
/// Deepest nesting of an answer shape, and most members of one of its objects.
const SHAPE_DEPTH_MAX: usize = 8;
const SHAPE_MEMBERS_MAX: usize = 32;
/// Longest text of a `words` card field.
const WORDS_MAX: usize = 200;

fn plain(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn shape_ok(shape: &AnswerShape, depth: usize) -> bool {
    depth <= SHAPE_DEPTH_MAX
        && match shape {
            AnswerShape::Leaf(_) => true,
            AnswerShape::List([of]) => shape_ok(of, depth + 1),
            AnswerShape::Object(members) => {
                !members.is_empty()
                    && members.len() <= SHAPE_MEMBERS_MAX
                    && members
                        .iter()
                        .all(|(k, v)| plain(k) && shape_ok(v, depth + 1))
            }
        }
}

/// What is wrong with the tool's `routes`.
fn tool_rules(app: &App, t: &ToolItem, p: &str, out: &mut Vec<Violation>) {
    if t.routes.is_empty() {
        return;
    }
    let newer = newer_in_use(app);
    let ids = route_ids(app);
    let mut v = |code: &'static str, at: String, what: &str| {
        out.push(Violation::new(code, at, format!("tool `{}`: {what}", t.id)));
    };
    if app.ldap.is_some() || app.secret_link.is_some() || app.database.is_some() {
        v(
            "tool_routes_lane",
            format!("{p}/routes"),
            "`routes` are not applied to an LDAP, secret-link or database app; remove them",
        );
    }
    if t.git.is_some()
        || t.graphql.is_some()
        || t.params.is_some()
        || t.body_check.is_some()
        || t.project.is_some()
    {
        v(
            "tool_routes_mixed",
            format!("{p}/routes"),
            "a tool with `routes` has no `git`, `graphql`, `params`, `body_check` or `project` of its own",
        );
    }
    if t.methods.is_empty() || t.routes.len() > TOOL_ROUTES_MAX {
        v(
            "tool_routes",
            format!("{p}/routes"),
            "a tool with `routes` names its methods and holds at most 64 routes",
        );
    }
    if newer
        && t.routes.len() > 1
        && t.description.as_deref().is_none_or(|d| {
            d.trim().is_empty() || d.chars().count() > DESCRIPTION_MAX || d.contains('\n')
        })
    {
        v(
            "tool_description_required",
            format!("{p}/description"),
            "a tool with more than one route has a one-line `description` of at most 200 characters",
        );
    }
    let other_tool_ids: Vec<&str> = tools_of(app)
        .map(|(_, _, o)| o.id.as_str())
        .filter(|id| *id != t.id)
        .collect();
    for (i, r) in t.routes.iter().enumerate() {
        let rp = format!("{p}/routes/{i}");
        match r.id.as_deref() {
            None if newer || r.tail.is_none() => v(
                "route_id_missing",
                format!("{rp}/id"),
                "a route has an `id` (only a package that uses none of the newer route keys may leave a `tail` route without one)",
            ),
            None => {}
            Some(id) => {
                if !route_id_ok(id) {
                    v(
                        "route_id_invalid",
                        format!("{rp}/id"),
                        "a route id is `[a-z][a-z0-9_]*`, at most 64 characters",
                    );
                }
                if ids.get(id).is_some_and(|n| *n > 1) {
                    v(
                        "route_id_duplicate",
                        format!("{rp}/id"),
                        "a route id is declared once in the app",
                    );
                }
                if other_tool_ids.contains(&id) {
                    v(
                        "route_id_clash",
                        format!("{rp}/id"),
                        "a route id may not equal the id of another tool",
                    );
                }
            }
        }
        if r.id.is_some() && r.path.is_some() == r.tail.is_some() {
            v(
                "route_path_or_tail",
                rp.clone(),
                "a route has a `path` or a `tail`, not both and not neither",
            );
        }
        if r.path.as_deref().is_some_and(|rpath| {
            !PathPattern::lenient(&t.path).covers(&PathPattern::lenient(rpath))
        }) {
            v(
                "route_outside_tool",
                format!("{rp}/path"),
                "a route's `path` lies inside the tool's `path`",
            );
        }
        for m in &r.connect_methods {
            if !app.connect.iter().any(|c| c.id() == m) {
                v(
                    "tool_method_unknown",
                    format!("{rp}/connect_methods"),
                    "a route names connect methods of the app",
                );
            }
        }
        if r.tail
            .as_deref()
            .is_some_and(|t| !tail_ok(t) || t.contains("{}"))
        {
            v(
                "tool_route_tail",
                format!("{rp}/tail"),
                "a tail is 1 to 8 segments, each a name, `*` or `*suffix`",
            );
        }
        if (r.methods.is_empty() && r.id.is_none())
            || !r
                .methods
                .iter()
                .all(|m| t.methods.iter().any(|x| x.eq_ignore_ascii_case(m)))
        {
            v(
                "tool_route_methods",
                format!("{rp}/methods"),
                "a route names methods of its tool",
            );
        }
        if r.when_body.as_ref().is_some_and(|w| {
            !plain(&w.member)
                || !(w.value.is_boolean() || w.value.as_str().is_some_and(plain))
                || r.methods
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case("GET") || m.eq_ignore_ascii_case("HEAD"))
        }) {
            v(
                "tool_route_when_body",
                format!("{rp}/when_body"),
                "`when_body` names a member and a value (a boolean, or letters, digits, `_`, `-`) of a request that carries a body",
            );
        }
        if r.answer_shape
            .as_ref()
            .is_some_and(|s| !matches!(s, AnswerShape::Object(_)) || !shape_ok(s, 1))
        {
            v(
                "tool_answer_shape",
                format!("{rp}/answer_shape"),
                "an answer shape is an object of at most 32 named members, nested at most 8 deep",
            );
        }
        if r.own_server_actions.as_ref().is_some_and(|n| {
            r.answer_shape.is_none()
                || !plain(&n.list)
                || !plain(&n.actions)
                || n.message.trim().is_empty()
                || n.message.chars().count() > WORDS_MAX * 2
        }) {
            v(
                "tool_own_server_actions",
                format!("{rp}/own_server_actions"),
                "`own_server_actions` goes with an `answer_shape`, names a list and its actions, and says what a caller is told (at most 400 characters)",
            );
        }
    }
}

/// (P6-GL2-3, SEC-199) The rules of `push_updates` and of the card source of that name: only a
/// `git: push` route declares one; the push routes of one host, if any declares it, are exactly
/// two (one of each kind) so no push is without a tool and none has two; each such route's card
/// shows the update list; the source is only for a push route.
fn push_rules(app: &App, base: &str, out: &mut Vec<Violation>) {
    use crate::manifest::{GitKind, PushUpdatesKind};
    let mut hosts: BTreeMap<String, Vec<Option<PushUpdatesKind>>> = BTreeMap::new();
    for (g, j, t) in tools_of(app) {
        for (i, r) in t.routes_effective().enumerate() {
            let at = format!("{base}/tools/{g}/items/{j}/routes/{i}");
            let push = r.git() == Some(GitKind::Push);
            if let Some(kind) = r.push_updates() {
                if !push {
                    out.push(Violation::new(
                        "push_updates_without_push",
                        format!("{at}/push_updates"),
                        format!("route `{}`: `push_updates` goes with `git: push`", r.id()),
                    ));
                    continue;
                }
                let shows = app.approvals.get(r.id()).is_some_and(|a| {
                    a.fields
                        .iter()
                        .any(|f| matches!(f.source, Source::PushUpdates))
                });
                if !shows {
                    out.push(Violation::new(
                        "push_updates_card_missing",
                        format!("{base}/approvals/{}", r.id()),
                        format!(
                            "route `{}`: its card needs a field with `source: push_updates`",
                            r.id()
                        ),
                    ));
                }
                let _ = kind;
            }
            if push {
                hosts
                    .entry(r.host().to_ascii_lowercase())
                    .or_default()
                    .push(r.push_updates());
            }
        }
    }
    for (host, kinds) in &hosts {
        if kinds.iter().all(Option::is_none) {
            continue;
        }
        let plain = kinds
            .iter()
            .filter(|k| **k == Some(PushUpdatesKind::Plain))
            .count();
        let strict = kinds
            .iter()
            .filter(|k| **k == Some(PushUpdatesKind::DestructiveOrUnreadable))
            .count();
        if plain + strict < kinds.len() || plain > 1 || strict > 1 {
            out.push(Violation::new(
                "push_updates_overlap",
                base.to_owned(),
                format!("host `{host}`: its `git: push` routes are exactly two with `push_updates`, one of each kind"),
            ));
        } else if plain == 0 || strict == 0 {
            out.push(Violation::new(
                "push_updates_gap",
                base.to_owned(),
                format!("host `{host}`: a `push_updates` route needs the other kind too, or some pushes have no tool"),
            ));
        }
    }
    for (k, a) in &app.approvals {
        if !a
            .fields
            .iter()
            .any(|f| matches!(f.source, Source::PushUpdates))
        {
            continue;
        }
        let is_push = tools_of(app).any(|(_, _, t)| {
            t.routes_effective()
                .any(|r| r.id() == k && r.git() == Some(GitKind::Push))
        });
        if !is_push {
            out.push(Violation::new(
                "card_source_route",
                format!("{base}/approvals/{k}"),
                "`source: push_updates` is for the card of a `git: push` route",
            ));
        }
    }
}

/// The app's tools with `routes`, and its card fields that name a path's end.
pub fn app_rules(app: &App, base: &str, out: &mut Vec<Violation>) {
    if let Some(t) = &app.tools {
        for (gname, g) in [("read", &t.read), ("write", &t.write)] {
            for (j, it) in g.iter().flat_map(|g| g.items.iter().enumerate()) {
                tool_rules(app, it, &format!("{base}/tools/{gname}/items/{j}"), out);
            }
        }
    }
    // (P6-GL2-1) A card is a route's: its key is a route id, and an old-style tool's id is its
    // route id. Checked for packages that use route ids (older ones never had the check).
    if newer_in_use(app) {
        for k in app.approvals.keys() {
            let known = tools_of(app).any(|(_, _, t)| {
                t.routes_effective().any(|r| r.id() == k)
                    || (t.routes.iter().all(|r| r.id.is_none()) && t.id == *k)
            });
            if !known {
                out.push(Violation::new(
                    "approval_route_unknown",
                    format!("{base}/approvals/{k}"),
                    "an approval card is named by a route id (or the id of a tool without routes)",
                ));
            }
        }
    }
    push_rules(app, base, out);
    for (k, a) in &app.approvals {
        for (j, f) in a.fields.iter().enumerate() {
            let p = format!("{base}/approvals/{k}/fields/{j}");
            if f.at
                .as_deref()
                .is_some_and(|at| !tail_ok(at) || at.contains("{}"))
            {
                out.push(Violation::new(
                    "card_at_invalid",
                    format!("{p}/at"),
                    "`at` is the end of a path: 1 to 8 segments, each a name, `*` or `*suffix`",
                ));
            }
            match &f.source {
                Source::TailSegment { tail, .. } if !tail_ok(tail) || !tail.contains("{}") => {
                    out.push(Violation::new(
                        "card_tail_invalid",
                        format!("{p}/tail"),
                        "`tail` is the end of a path with one `{}` at the segment to show",
                    ));
                }
                Source::Words { text }
                    if text.trim().is_empty() || text.chars().count() > WORDS_MAX =>
                {
                    out.push(Violation::new(
                        "card_words_invalid",
                        format!("{p}/text"),
                        "`text` is 1 to 200 characters",
                    ));
                }
                _ => {}
            }
        }
    }
}
