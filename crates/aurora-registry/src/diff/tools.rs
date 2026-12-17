//! What an upgrade loosens in the gateway's protections of an app both versions have: its
//! grants restrictions, its tools (compared per tool id; a renamed tool is one removed and one
//! added) and their approval cards. Tightening reports nothing; anything not provably as strict
//! is reported.
use std::collections::BTreeMap;

use aurora_policy::PathPattern;

use super::Widening;
use crate::manifest::{
    AnswerLeaf, AnswerShape, App, Approval, BodyCheck, Decoder, FileWarnings, Grants,
    INSTANCE_HOST, MarkedFiles, RouteRef, Source, SummaryField, ToolDefaultApproval, ToolItem,
    ToolRoute, WhenBody, file_pattern_covers, tail_covers, tails_may_meet,
};

/// A tool of one version, with its group and its place in the order requests are matched in
/// (read group first, each group as listed).
struct Placed<'a> {
    item: &'a ToolItem,
    write: bool,
    at: usize,
}

fn placed(app: &App) -> BTreeMap<&str, Placed<'_>> {
    app.tools
        .iter()
        .flat_map(|t| [(&t.read, false), (&t.write, true)])
        .flat_map(|(g, write)| {
            g.iter()
                .flat_map(move |g| g.items.iter().map(move |i| (i, write)))
        })
        .enumerate()
        .map(|(at, (item, write))| (item.id.as_str(), Placed { item, write, at }))
        .collect()
}

fn names(list: &[&String]) -> String {
    list.iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The connect methods both versions declare: the ones existing connections were made with. A
/// method only one version has changes nothing for them.
fn shared_methods<'a>(old: &'a App, new: &App) -> Vec<&'a str> {
    old.connect
        .iter()
        .map(|c| c.id())
        .filter(|id| new.connect.iter().any(|c| c.id() == *id))
        .collect()
}

fn works_with(t: &ToolItem, method: &str) -> bool {
    t.connect_methods.is_empty() || t.connect_methods.iter().any(|m| m == method)
}

/// How `to` matches requests that `from` does not, in words; empty when it provably does not.
fn grew(from: &ToolItem, to: &ToolItem, connect: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    if !from.host.eq_ignore_ascii_case(&to.host) {
        out.push(if to.host == "{instance}" {
            "now serves whichever servers are registered for the app".to_owned()
        } else {
            format!("now serves the host `{}`", to.host)
        });
    }
    let (was, now) = (from.path_pattern(), to.path_pattern());
    if was != now && !was.covers(&now) {
        out.push(format!(
            "now reaches paths `{}` (before `{}`)",
            now.as_str(),
            was.as_str()
        ));
    }
    if !from.methods.is_empty() {
        let added: Vec<&String> = to
            .methods
            .iter()
            .filter(|m| !from.methods.iter().any(|f| f.eq_ignore_ascii_case(m)))
            .collect();
        if to.methods.is_empty() {
            out.push("now accepts every method".to_owned());
        } else if !added.is_empty() {
            let s = if added.len() == 1 { "" } else { "s" };
            out.push(format!("now accepts the method{s} {}", names(&added)));
        }
    }
    if let Some(was) = &from.except_path {
        match &to.except_path {
            None => out.push(format!("now reaches paths under `{was}`")),
            Some(now)
                if now != was && !PathPattern::lenient(now).covers(&PathPattern::lenient(was)) =>
            {
                out.push(format!("now excludes only `{now}`, not all of `{was}`"));
            }
            Some(_) => {}
        }
    }
    let needed = from.params.iter().flatten();
    if needed
        .into_iter()
        .any(|c| !to.params.iter().flatten().any(|n| n == c))
    {
        out.push("no longer requires all of its request parameters".to_owned());
    }
    if from.graphql.is_some() && from.graphql != to.graphql {
        out.push("no longer matches only GraphQL operations of one kind".to_owned());
    }
    if from.git.is_some() && from.git != to.git {
        out.push("no longer matches only git requests of one kind".to_owned());
    }
    if connect
        .iter()
        .any(|m| works_with(to, m) && !works_with(from, m))
    {
        out.push("now works with other ways of connecting".to_owned());
    }
    // A tool with routes takes only their requests. Routes with ids are compared by id; a route
    // with a new id is `RouteAdded`, not a widening of a route.
    if !legacy(from) || !legacy(to) {
        for n in to.routes_effective() {
            if let Some(o) = from.routes_effective().find(|o| o.id() == n.id())
                && !reach_covers(&o, &n)
            {
                out.push(format!("its route `{}` now takes more requests", n.id()));
            }
        }
    } else if !from.routes.is_empty() {
        if to.routes.is_empty() {
            out.push("no longer matches only the requests of its routes".to_owned());
        }
        for r in &to.routes {
            if from.routes.iter().any(|w| route_covers(w, r)) {
                continue;
            }
            let (tail, methods) = (r.tail.as_deref().unwrap_or_default(), r.methods.join(", "));
            out.push(
                if from.routes.iter().any(|w| same_requests_but_body(w, r)) {
                    format!(
                        "now takes {methods} requests whose path ends `{tail}` with other bodies"
                    )
                } else {
                    format!("now takes {methods} requests whose path ends `{tail}`")
                },
            );
        }
    }
    out
}

/// Every route of the tool is a FIX-343 route: a `tail`, methods, no id and no newer key.
fn legacy(t: &ToolItem) -> bool {
    t.routes.iter().all(|r| r.id.is_none() && r.tail.is_some())
}

/// `wide` takes every request `narrow` does, as far as the route's own keys and the tool's
/// matching keys they read say (hosts equal, paths covered, methods, exclusions, kinds,
/// parameters, body member, tail).
fn reach_covers(wide: &RouteRef<'_>, narrow: &RouteRef<'_>) -> bool {
    let path = |r: &RouteRef<'_>| match r
        .route
        .and_then(|x| x.path.as_deref().map(|p| (p, &x.number_segments)))
    {
        Some((p, n)) => PathPattern::lenient(p).with_numbers(n),
        None => r.tool.path_pattern(),
    };
    let except = |r: &RouteRef<'_>| match r.route {
        Some(x) => x.except_path.clone().or_else(|| r.tool.except_path.clone()),
        None => r.tool.except_path.clone(),
    };
    let (we, ne) = (except(wide), except(narrow));
    let tail = match (
        wide.route.and_then(|r| r.tail.as_deref()),
        narrow.route.and_then(|r| r.tail.as_deref()),
    ) {
        (None, _) => true,
        (Some(w), Some(n)) => tail_covers(w, n),
        (Some(_), None) => false,
    };
    let when = match (wide.when_body(), narrow.when_body()) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(w), Some(n)) => {
            w.member == n.member && w.value == n.value && (w.or_absent || !n.or_absent)
        }
    };
    // (P6-GL2-2) A route with no field list takes every document; one with a list, only those
    // whose one field it names.
    let fields = match (
        wide.route.and_then(|r| r.graphql_fields.as_ref()),
        narrow.route.and_then(|r| r.graphql_fields.as_ref()),
    ) {
        (None, _) => true,
        (Some(w), Some(n)) => n.iter().all(|f| w.contains(f)),
        (Some(_), None) => false,
    };
    // (P6-GL2-3, SEC-199) A route with no `push_updates` takes every push; one with it, the
    // pushes of that kind only. Dropped, or from the stricter to the milder kind, is wider.
    let pushes = match (
        wide.route.and_then(|r| r.push_updates),
        narrow.route.and_then(|r| r.push_updates),
    ) {
        (None, _) => true,
        (Some(w), Some(n)) => w == n,
        (Some(_), None) => false,
    };
    let (wm, nm) = (wide.methods(), narrow.methods());
    fields
        && pushes
        && wide.host().eq_ignore_ascii_case(narrow.host())
        && path(wide).covers(&path(narrow))
        && we.as_deref().is_none_or(|w| {
            ne.as_deref()
                .is_some_and(|n| PathPattern::lenient(n).covers(&PathPattern::lenient(w)))
        })
        && (wm.is_empty()
            || (!nm.is_empty()
                && nm
                    .iter()
                    .all(|m| wm.iter().any(|w| w.eq_ignore_ascii_case(m)))))
        && (wide.git().is_none() || wide.git() == narrow.git())
        && (wide.graphql().is_none() || wide.graphql() == narrow.graphql())
        && wide.params().iter().flat_map(|p| p.iter()).all(|c| {
            narrow
                .params()
                .iter()
                .flat_map(|p| p.iter())
                .any(|n| n == c)
        })
        && tail
        && when
}

/// `wide` takes every path and method `narrow` does, whatever the body.
fn same_requests_but_body(wide: &ToolRoute, narrow: &ToolRoute) -> bool {
    let tail = match (&wide.tail, &narrow.tail) {
        (Some(w), Some(n)) => tail_covers(w, n),
        (None, _) => true,
        (Some(_), None) => false,
    };
    tail && narrow
        .methods
        .iter()
        .all(|m| wide.methods.iter().any(|w| w.eq_ignore_ascii_case(m)))
}

/// `wide` takes every request `narrow` does.
fn route_covers(wide: &ToolRoute, narrow: &ToolRoute) -> bool {
    same_requests_but_body(wide, narrow)
        && match (&wide.when_body, &narrow.when_body) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(w), Some(n)) => {
                w.member == n.member && w.value == n.value && (w.or_absent || !n.or_absent)
            }
        }
}

/// Some request may take either route.
fn routes_may_meet(a: &ToolRoute, b: &ToolRoute) -> bool {
    let apart = matches!((&a.when_body, &b.when_body), (Some(a), Some(b))
        if a.member == b.member && a.value != b.value && !(a.or_absent && b.or_absent));
    !apart
        && match (&a.tail, &b.tail) {
            (Some(a), Some(b)) => tails_may_meet(a, b),
            _ => true,
        }
        && a.methods
            .iter()
            .any(|m| b.methods.iter().any(|n| n.eq_ignore_ascii_case(m)))
}

/// Every part `now` keeps is one `was` kept, held at least as narrowly.
fn keeps_no_more_shape(was: &AnswerShape, now: &AnswerShape) -> bool {
    match (was, now) {
        (AnswerShape::Leaf(was), AnswerShape::Leaf(now)) => {
            was == now || (*was == AnswerLeaf::String && *now == AnswerLeaf::Url)
        }
        (AnswerShape::List([was]), AnswerShape::List([now])) => keeps_no_more_shape(was, now),
        (AnswerShape::Object(was), AnswerShape::Object(now)) => now
            .iter()
            .all(|(k, n)| was.get(k).is_some_and(|w| keeps_no_more_shape(w, n))),
        _ => false,
    }
}

/// What a route of `old` held its requests and answers to that a route of `new` taking them (or
/// the new tool, when it has no routes) no longer does. Every route that may take them counts:
/// which one a request takes depends on their order.
fn routes_loosened(app: &str, id: &str, old: &ToolItem, new: &ToolItem, out: &mut Vec<Widening>) {
    if old.routes == new.routes
        && old.body_check == new.body_check
        && old.refuse_query == new.refuse_query
    {
        return;
    }
    let (app, tool) = (|| app.to_owned(), || id.to_owned());
    let mut found = Vec::new();
    for was in &old.routes {
        let takers: Vec<Option<&ToolRoute>> = if new.routes.is_empty() {
            vec![None]
        } else {
            new.routes
                .iter()
                .filter(|n| routes_may_meet(was, n))
                .map(Some)
                .collect()
        };
        for now in takers {
            if was.refuse_query && !(new.refuse_query || now.is_some_and(|r| r.refuse_query)) {
                found.push(Widening::QueryCheck {
                    app: app(),
                    tool: tool(),
                });
            }
            if let Some(check) = &was.body_check {
                let held: Vec<&BodyCheck> = new
                    .body_check
                    .iter()
                    .chain(now.and_then(|r| r.body_check.as_ref()))
                    .collect();
                if held.is_empty() {
                    found.push(Widening::BodyCheck {
                        app: app(),
                        tool: tool(),
                        dropped: true,
                    });
                } else {
                    if held.iter().all(|n| n.looser_than(check)) {
                        found.push(Widening::BodyCheck {
                            app: app(),
                            tool: tool(),
                            dropped: false,
                        });
                    }
                    if check.json_only && !held.iter().any(|n| n.json_only) {
                        found.push(Widening::JsonOnly {
                            app: app(),
                            tool: tool(),
                        });
                    }
                }
            }
            let shape_grew = was.answer_shape.as_ref().is_some_and(|kept| {
                !now.and_then(|r| r.answer_shape.as_ref())
                    .is_some_and(|n| keeps_no_more_shape(kept, n))
            });
            // The addresses of other servers it kept from the caller: the same list and
            // actions are still read (the message is words).
            let addresses_pass = was.own_server_actions.as_ref().is_some_and(|kept| {
                !now.and_then(|r| r.own_server_actions.as_ref())
                    .is_some_and(|n| (&n.list, &n.actions) == (&kept.list, &kept.actions))
            });
            // (P6-GL2-2) A dropped name that is no longer dropped by the tool or the route
            // reaches the caller.
            let drop_shrank = was.answer_drop.as_ref().is_some_and(|names| {
                let still = |n: &String| {
                    new.answer_drop.iter().flatten().any(|k| k == n)
                        || now.is_some_and(|r| r.answer_drop.iter().flatten().any(|k| k == n))
                };
                !names.iter().all(still)
            });
            if shape_grew || addresses_pass || drop_shrank {
                found.push(Widening::Projection {
                    app: app(),
                    tool: tool(),
                });
            }
        }
    }
    found.sort();
    found.dedup();
    out.extend(found);
}

/// Some request may match both tools. Wildcard and placeholder hosts count as meeting any.
fn may_meet(a: &ToolItem, b: &ToolItem) -> bool {
    let excludes = |x: &ToolItem, y: &ToolItem| {
        x.except_path
            .as_deref()
            .is_some_and(|e| PathPattern::lenient(e).covers(&y.path_pattern()))
    };
    if excludes(a, b) || excludes(b, a) {
        return false;
    }
    let open = |h: &str| h.contains(['*', '{']);
    let hosts = a.host.eq_ignore_ascii_case(&b.host) || open(&a.host) || open(&b.host);
    let methods = a.methods.is_empty()
        || b.methods.is_empty()
        || a.methods
            .iter()
            .any(|m| b.methods.iter().any(|n| n.eq_ignore_ascii_case(m)));
    let connect = a.connect_methods.is_empty()
        || b.connect_methods.is_empty()
        || a.connect_methods
            .iter()
            .any(|m| b.connect_methods.contains(m));
    let kinds = (a.graphql.is_none() || b.graphql.is_none() || a.graphql == b.graphql)
        && (a.git.is_none() || b.git.is_none() || a.git == b.git);
    hosts && methods && connect && kinds && a.path_pattern().overlaps(&b.path_pattern())
}

/// `now` as far as the requests of `was` go: an `{instance}` tool still serves a host the app
/// claims as its default server or a preset.
fn still_serving(app: &App, now: &ToolItem, was: &ToolItem) -> ToolItem {
    let claimed = now.host == INSTANCE_HOST
        && app.instances.as_ref().is_some_and(|i| {
            i.default_host
                .iter()
                .chain(i.presets.iter().map(|p| &p.host))
                .any(|h| h.eq_ignore_ascii_case(&was.host))
        });
    let mut t = now.clone();
    if claimed {
        t.host.clone_from(&was.host);
    }
    t
}

/// Another tool of the new version may take requests `was` no longer does. A git tool that
/// only gained an exclusion hands nothing to a tool of another kind: a request both reach, the
/// exclusion aside, is refused as ambiguous.
fn caught(
    id: &str,
    was: &ToolItem,
    now: Option<&Placed<'_>>,
    after: &BTreeMap<&str, Placed<'_>>,
    connect: &[&str],
) -> bool {
    let only_excluded = was.git.is_some()
        && now.is_some_and(|n| {
            let mut same = n.item.clone();
            same.except_path.clone_from(&was.except_path);
            grew(&same, was, connect).is_empty()
        });
    after.iter().any(|(other, o)| {
        *other != id && !(only_excluded && o.item.git.is_none()) && may_meet(was, o.item)
    })
}

/// A new field of a compared type does not compile until someone has decided here whether an
/// upgrade can loosen something with it.
const _: fn(&ToolItem, &BodyCheck, &Approval, &SummaryField, &Grants) =
    |tool, check, card, row, grants| {
        let ToolItem {
            // Compared by id; name and description are words.
            id: _,
            name: _,
            description: _,
            // What the tool matches: `grew`.
            host: _,
            path: _,
            number_segments: _,
            except_path: _,
            methods: _,
            connect_methods: _,
            graphql: _,
            git: _,
            params: _,
            // What it holds a request to: `tool`.
            scopes: _,
            approval: _,
            body_check: _,
            refuse_query: _,
            project: _,
            routes: _,
            // `tool`: `DefaultWidened`, the matching order (`fallback`) and `routes_loosened`.
            default: _,
            fallback: _,
            answer_drop: _,
            // Mapping of old ids for the conversion of grants, not compared.
            replaces: _,
        } = tool;
        // All in `BodyCheck::looser_than`, but `json_only`, which has its own line.
        let BodyCheck {
            media_type: _,
            refuse_keys: _,
            allow_keys: _,
            only_keys: _,
            exact_len: _,
            entry_keys: _,
            entry_value: _,
            entry_member: _,
            entry_at: _,
            value: _,
            kinds: _,
            entry_len: _,
            entry_max_len: _,
            entry_greater: _,
            one_of: _,
            json_only: _,
            empty_ok: _,
            refuse_body: _,
            nested_keys: _,
        } = check;
        let Approval {
            // `card`.
            fields: _,
            lookup_required: _,
            file_warnings: _,
            // `widens`: lookups, and the hints they read by.
            lookups: _,
            hints: _,
            // Not compared: the card's words, its link, and the hook (its permission is).
            title: _,
            link: _,
            summarize: _,
            // `card`: a raw card dropped from a write tool is a card row.
            raw: _,
        } = card;
        let SummaryField {
            // `card`; the label and heading are words.
            source: _,
            whole: _,
            at: _,
            label: _,
            heading: _,
        } = row;
        // `loosened`.
        let Grants {
            custom_only: _,
            block_untooled: _,
            refuse_format_suffix: _,
            refuse_matrix_params: _,
        } = grants;
    };

/// The same for a card's file warnings (`card`).
const _: fn(&FileWarnings, &MarkedFiles) = |warnings, mark| {
    let FileWarnings {
        files: _,
        marked: _,
    } = warnings;
    // `say` is words.
    let MarkedFiles {
        kind: _,
        paths: _,
        say: _,
    } = mark;
};

/// The same for a tool's routes.
const _: fn(&ToolRoute, &WhenBody, &AnswerShape) = |route, when, shape| {
    let ToolRoute {
        // The id: `RouteAdded`, and the pairing of routes in `grew`.
        id: _,
        // What the route matches: `route_covers` and `reach_covers`, in `grew`.
        tail: _,
        path: _,
        host: _,
        methods: _,
        except_path: _,
        number_segments: _,
        git: _,
        graphql: _,
        params: _,
        when_body: _,
        // What it holds a request to, as the tool's: `routes_loosened`.
        scopes: _,
        connect_methods: _,
        // What it holds a request and its answer to: `routes_loosened`.
        refuse_query: _,
        body_check: _,
        project: _,
        answer_shape: _,
        // `routes_loosened`.
        own_server_actions: _,
        answer_drop: _,
        // What it takes of a GraphQL document: `reach_covers`.
        graphql_fields: _,
        // What it takes of a push: `reach_covers`.
        push_updates: _,
    } = route;
    let WhenBody {
        member: _,
        value: _,
        or_absent: _,
    } = when;
    // `keeps_no_more_shape`.
    match shape {
        AnswerShape::Leaf(
            AnswerLeaf::String | AnswerLeaf::Number | AnswerLeaf::Boolean | AnswerLeaf::Url,
        )
        | AnswerShape::List(_)
        | AnswerShape::Object(_) => {}
    }
};

/// Every `$`-path `now` keeps is one `was` kept, or lies below one.
fn keeps_no_more(was: &[String], now: &[String]) -> bool {
    now.iter().all(|n| {
        was.iter().any(|w| {
            n.strip_prefix(w.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))
        })
    })
}

fn tool(
    app: &str,
    id: &str,
    was: &Placed<'_>,
    now: &Placed<'_>,
    connect: &[&str],
    out: &mut Vec<Widening>,
) {
    let (old, new) = (was.item, now.item);
    let (app, t) = (|| app.to_owned(), || id.to_owned());
    if was.write && !now.write {
        out.push(Widening::ReadGroup {
            app: app(),
            tool: t(),
        });
    }
    if old.approval == Some(ToolDefaultApproval::Ask) && new.approval.is_none() {
        out.push(Widening::AskDefault {
            app: app(),
            tool: t(),
        });
    }
    // (P6-GL2-2) `default: off` dropped: every whole-connection allow now covers the tool.
    // `approval: always` dropped or weakened: a rule that names the tool now allows it.
    if old.default.is_some() && new.default.is_none() {
        out.push(Widening::DefaultWidened {
            app: app(),
            tool: t(),
            what: "is no longer off unless turned on".to_owned(),
        });
    }
    if old.approval == Some(ToolDefaultApproval::Always)
        && new.approval != Some(ToolDefaultApproval::Always)
    {
        out.push(Widening::DefaultWidened {
            app: app(),
            tool: t(),
            what: "no longer always asks".to_owned(),
        });
    }
    if let Some(names) = &old.answer_drop
        && !names.iter().all(|n| {
            new.answer_drop.iter().flatten().any(|k| k == n)
                || (!new.routes.is_empty()
                    && new
                        .routes
                        .iter()
                        .all(|r| r.answer_drop.iter().flatten().any(|k| k == n)))
        })
    {
        out.push(Widening::Projection {
            app: app(),
            tool: t(),
        });
    }
    if let Some(check) = &old.body_check {
        match &new.body_check {
            None => out.push(Widening::BodyCheck {
                app: app(),
                tool: t(),
                dropped: true,
            }),
            Some(n) => {
                if n.looser_than(check) {
                    out.push(Widening::BodyCheck {
                        app: app(),
                        tool: t(),
                        dropped: false,
                    });
                }
                if check.json_only && !n.json_only {
                    out.push(Widening::JsonOnly {
                        app: app(),
                        tool: t(),
                    });
                }
            }
        }
    }
    if old.refuse_query && !new.refuse_query {
        out.push(Widening::QueryCheck {
            app: app(),
            tool: t(),
        });
    }
    // Any listed scope is enough: none listed, or one more, refuses fewer connections.
    if !old.scopes.is_empty()
        && (new.scopes.is_empty() || new.scopes.iter().any(|s| !old.scopes.contains(s)))
    {
        out.push(Widening::Scopes {
            app: app(),
            tool: t(),
        });
    }
    if let Some(kept) = &old.project
        && !new.project.as_ref().is_some_and(|n| keeps_no_more(kept, n))
    {
        out.push(Widening::Projection {
            app: app(),
            tool: t(),
        });
    }
    out.extend(
        grew(old, new, connect)
            .into_iter()
            .map(|what| Widening::ToolReach {
                app: app(),
                tool: t(),
                what,
            }),
    );
    routes_loosened(&app(), id, old, new, out);
}

/// No request the new tool lets through can carry what this row reads: it takes no query, or
/// only a JSON body. For a tool with routes, every route the row's requests may take (`at`;
/// all of them without it) saying so is the tool saying so.
fn never_sent(source: &Source, at: Option<&str>, now: Option<&ToolItem>) -> bool {
    let Some(t) = now else { return false };
    let routes: Vec<&ToolRoute> = t
        .routes
        .iter()
        .filter(|r| at.is_none_or(|at| r.tail.as_deref().is_none_or(|t| tails_may_meet(at, t))))
        .collect();
    let every =
        |holds: fn(&ToolRoute) -> bool| !routes.is_empty() && routes.iter().all(|r| holds(r));
    match source {
        Source::Query { .. } => t.refuse_query || every(|r| r.refuse_query),
        Source::Body { steps } => {
            matches!(steps.first(), Some(Decoder::Form(_)))
                && (t.body_check.as_ref().is_some_and(|c| c.json_only)
                    || every(|r| r.body_check.as_ref().is_some_and(|c| c.json_only)))
        }
        _ => false,
    }
}

/// A row reading `now` shows everything one reading `was` did: the same value, or the path
/// read on from the very segment to its end.
fn shows_all_of(now: &Source, was: &Source) -> bool {
    now == was
        || matches!((now, was), (Source::PathFrom { segment: now }, Source::Path { segment: was })
            if now == was)
}

fn card(
    app: &str,
    id: &str,
    was: &Approval,
    now: Option<&Approval>,
    tool_now: Option<&ToolItem>,
    out: &mut Vec<Widening>,
) {
    let (app, tool) = (|| app.to_owned(), || id.to_owned());
    let Some(now) = now else {
        out.push(Widening::CardRow {
            app: app(),
            tool: tool(),
            row: None,
        });
        return;
    };
    for row in &was.fields {
        // A row is what it reads, on the requests it is shown for (`at`): a new label over the
        // same value loses nothing.
        let mut same = now
            .fields
            .iter()
            .filter(|f| {
                shows_all_of(&f.source, &row.source)
                    && f.at.as_deref().is_none_or(|new| {
                        row.at.as_deref().is_some_and(|was| tail_covers(new, was))
                    })
            })
            .peekable();
        if same.peek().is_none() {
            if never_sent(&row.source, row.at.as_deref(), tool_now) {
                continue;
            }
            out.push(Widening::CardRow {
                app: app(),
                tool: tool(),
                row: Some(row.label.clone()),
            });
        } else if row.whole && !same.any(|f| f.whole) {
            out.push(Widening::CardCut {
                app: app(),
                tool: tool(),
                row: row.label.clone(),
            });
        }
    }
    if was.lookup_required && !now.lookup_required {
        out.push(Widening::CardRequired {
            app: app(),
            tool: tool(),
        });
    }
    let Some(warned) = &was.file_warnings else {
        return;
    };
    for mark in &warned.marked {
        for path in &mark.paths {
            // Still warned about: every place the request named files is read, and a warning of
            // the same kind takes every file the pattern did.
            let kept = now.file_warnings.as_ref().is_some_and(|n| {
                warned.files.iter().all(|at| n.files.contains(at))
                    && n.marked
                        .iter()
                        .filter(|m| m.kind == mark.kind)
                        .any(|m| m.paths.iter().any(|p| file_pattern_covers(p, path)))
            });
            if !kept {
                out.push(Widening::CardWarning {
                    app: app(),
                    tool: tool(),
                    kind: mark.kind.clone(),
                    path: path.clone(),
                });
            }
        }
    }
}

/// What `new` loosens of the app both versions call by the same id.
pub(super) fn loosened(old: &App, new: &App, out: &mut Vec<Widening>) {
    let id = &new.about.id;
    if old.grants.block_untooled > new.grants.block_untooled {
        out.push(Widening::Untooled { app: id.clone() });
    }
    if old.grants.custom_only && !new.grants.custom_only {
        out.push(Widening::FullGrants { app: id.clone() });
    }
    if old.grants.refuse_format_suffix && !new.grants.refuse_format_suffix {
        out.push(Widening::Refusal {
            app: id.clone(),
            what: "addresses of its tools with a format suffix".to_owned(),
        });
    }
    if old.grants.refuse_matrix_params && !new.grants.refuse_matrix_params {
        out.push(Widening::Refusal {
            app: id.clone(),
            what: "write requests with a `;` parameter in a path segment".to_owned(),
        });
    }
    if let (Some(was), Some(now)) = (
        old.instances.as_ref().and_then(|i| i.default_host.as_ref()),
        new.instances.as_ref().and_then(|i| i.default_host.as_ref()),
    ) && !was.eq_ignore_ascii_case(now)
    {
        out.push(Widening::DefaultHost {
            app: id.clone(),
            was: was.clone(),
            now: now.clone(),
        });
    }
    let blocked = |a: &App| -> Vec<String> {
        a.agent
            .iter()
            .flat_map(|g| g.default_blocklist.iter().cloned())
            .collect()
    };
    let still = blocked(new);
    out.extend(
        blocked(old)
            .into_iter()
            .filter(|h| !still.iter().any(|s| s.eq_ignore_ascii_case(h)))
            .map(|host| Widening::Blocklist {
                app: id.clone(),
                host,
            }),
    );
    let (before, after) = (placed(old), placed(new));
    let connect = shared_methods(old, new);
    for (t, now) in &after {
        match before.get(t) {
            Some(was) => tool(id, t, was, now, &connect, out),
            None => out.push(Widening::NewTool {
                app: id.clone(),
                tool: (*t).to_owned(),
                write: now.write,
            }),
        }
        // A route with an id the tool's old version had none of; `from` is the old tool whose
        // id the route took (by equality: `replaces` is P6-GL2-2).
        for r in now.item.routes_effective() {
            let known = before
                .get(t)
                .is_some_and(|w| w.item.routes_effective().any(|o| o.id() == r.id()));
            // A grandfathered route without an id is its tool: nothing of its own.
            if known
                || (r.route.is_none() && before.contains_key(t))
                || r.route.is_some_and(|x| x.id.is_none())
            {
                continue;
            }
            let from = before.get(r.id()).map(|_| r.id().to_owned());
            // A brand-new tool is `NewTool`; only a route that took an old tool's id is more.
            if !before.contains_key(t) && from.is_none() {
                continue;
            }
            // A tool's own implicit route is the tool: nothing new unless it took an old id.
            if r.route.is_none() && from.is_none() {
                continue;
            }
            out.push(Widening::RouteAdded {
                app: id.clone(),
                tool: (*t).to_owned(),
                route: r.id().to_owned(),
                from: from.filter(|f| f != t),
            });
        }
    }
    // A tool listed ahead of one it used to follow takes the requests both match.
    for (a, a_now) in &after {
        let Some(a_was) = before.get(a) else { continue };
        for (b, b_now) in &after {
            let Some(b_was) = before.get(b) else { continue };
            if a_was.at > b_was.at && a_now.at < b_now.at && may_meet(a_now.item, b_now.item) {
                out.push(Widening::ToolReach {
                    app: id.clone(),
                    tool: (*a).to_owned(),
                    what: format!("is now matched before `{b}`, and takes requests `{b}` handled"),
                });
            }
        }
    }
    // A tool that lets requests go while they can still be sent: they match no tool, or another
    // one, and what named this tool no longer meets them.
    for (t, was) in &before {
        let now = after.get(t);
        let with_ids = !legacy(was.item) || now.is_none_or(|n| !legacy(n.item));
        if !with_ids
            && now.is_some_and(|n| {
                grew(&still_serving(new, n.item, was.item), was.item, &connect).is_empty()
            })
        {
            continue;
        }
        // With route ids: every request a route of the old tool took is taken by a route of the
        // new tool (or, when the tool is gone, by a route that took its id).
        if with_ids {
            let takers: Vec<RouteRef<'_>> = match now {
                Some(n) => n.item.routes_effective().collect(),
                None => after
                    .values()
                    .flat_map(|p| p.item.routes_effective())
                    .filter(|r| r.id() == *t)
                    .collect(),
            };
            if was
                .item
                .routes_effective()
                .all(|o| takers.iter().any(|n| reach_covers(n, &o)))
            {
                continue;
            }
        }
        if !new.grants.block_untooled.blocks_all() || caught(t, was.item, now, &after, &connect) {
            out.push(Widening::ToolEscape {
                app: id.clone(),
                tool: (*t).to_owned(),
                removed: now.is_none(),
            });
        }
    }
    for (t, was) in &old.approvals {
        // A tool that is gone has no card to lose; its removal is judged above.
        if before.contains_key(t.as_str()) && !after.contains_key(t.as_str()) {
            continue;
        }
        let tool_now = after.get(t.as_str()).map(|p| p.item);
        card(id, t, was, new.approvals.get(t), tool_now, out);
    }
}

/// How many read and write tools a new app brings.
pub(super) fn counts(app: &App) -> (usize, usize) {
    let tools = placed(app);
    let write = tools.values().filter(|t| t.write).count();
    (tools.len() - write, write)
}
