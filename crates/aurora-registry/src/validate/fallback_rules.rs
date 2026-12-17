//! (P6-GL2-2, docs/09 §3.4 Tools as capabilities) The rules of fallback tools, `default: off`,
//! `approval: always`, `replaces`, `answer_drop`, `graphql_fields`, raw cards, `refuse.paths` and
//! roles. A fallback is the escape hatch of a family of named routes: the linter proves it can
//! neither shadow a route nor be reached without being opted into (read) or always held (write).
use crate::Violation;
use crate::manifest::{App, RouteRef, ToolDefaultApproval, ToolItem};
use aurora_core::limits::REFUSE_PATHS_MAX;
use aurora_policy::PathPattern;
use std::collections::BTreeSet;

const HTTP_METHODS: [&str; 9] = [
    "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "CONNECT",
];
const REPLACES_MAX: usize = 32;
const ANSWER_DROP_MAX: usize = 32;
const GRAPHQL_FIELDS_MAX: usize = 16;
const ROLES_MAX: usize = 8;
const ROLE_TOOLS_MAX: usize = 64;

type Placed<'a> = (&'static str, usize, &'a ToolItem);

/// Tools of the app with their group name and index in the group.
fn tools(app: &App) -> Vec<Placed<'_>> {
    let mut out = Vec::new();
    if let Some(t) = &app.tools {
        for (g, grp) in [("read", &t.read), ("write", &t.write)] {
            for (j, it) in grp.iter().flat_map(|g| g.items.iter().enumerate()) {
                out.push((g, j, it));
            }
        }
    }
    out
}

fn name_ok(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn field_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

fn drop_ok(names: &[String]) -> bool {
    let set: BTreeSet<&String> = names.iter().collect();
    !names.is_empty()
        && names.len() <= ANSWER_DROP_MAX
        && set.len() == names.len()
        && names.iter().all(|n| name_ok(n))
}

/// A path the pattern takes: `*` and `**` filled in with a name.
fn example_path(pattern: &str) -> String {
    let segs: Vec<String> = pattern
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| match s {
            "*" | "**" => "x".to_owned(),
            s => s.replace('*', "x"),
        })
        .collect();
    format!("/{}", segs.join("/"))
}

pub fn app_rules(app: &App, base: &str, out: &mut Vec<Violation>) {
    let all = tools(app);
    let tool_ids: BTreeSet<&str> = all.iter().map(|(_, _, t)| t.id.as_str()).collect();
    let mut v = |code: &'static str, at: String, what: String| {
        out.push(Violation::new(code, at, what));
    };
    for &(g, j, t) in &all {
        let p = format!("{base}/tools/{g}/items/{j}");
        let distinct: BTreeSet<&String> = t.replaces.iter().collect();
        if distinct.len() != t.replaces.len() || t.replaces.len() > REPLACES_MAX {
            v(
                "replaces_repeated",
                format!("{p}/replaces"),
                format!(
                    "tool `{}`: `replaces` lists each old id once, at most {REPLACES_MAX}",
                    t.id
                ),
            );
        }
        if t.replaces.iter().any(|r| tool_ids.contains(r.as_str())) {
            v(
                "replaces_current_tool",
                format!("{p}/replaces"),
                format!(
                    "tool `{}`: `replaces` names an id that is a tool of this version",
                    t.id
                ),
            );
        }
        let drops = t
            .answer_drop
            .iter()
            .map(|d| (format!("{p}/answer_drop"), d))
            .chain(t.routes.iter().enumerate().filter_map(|(i, r)| {
                r.answer_drop
                    .as_ref()
                    .map(|d| (format!("{p}/routes/{i}/answer_drop"), d))
            }));
        for (at, d) in drops {
            if !drop_ok(d) {
                v(
                    "answer_drop_invalid",
                    at,
                    format!(
                        "tool `{}`: `answer_drop` is 1 to {ANSWER_DROP_MAX} different names of `[A-Za-z0-9_]`, at most 64 characters",
                        t.id
                    ),
                );
            }
        }
        for (i, r) in t.routes.iter().enumerate() {
            let Some(fields) = &r.graphql_fields else {
                continue;
            };
            let at = format!("{p}/routes/{i}/graphql_fields");
            if r.graphql.is_none() {
                v(
                    "graphql_fields_without_graphql",
                    at.clone(),
                    format!("tool `{}`: `graphql_fields` goes with `graphql`", t.id),
                );
            }
            let set: BTreeSet<&String> = fields.iter().collect();
            if fields.is_empty()
                || fields.len() > GRAPHQL_FIELDS_MAX
                || set.len() != fields.len()
                || !fields.iter().all(|f| field_ok(f))
            {
                v(
                    "graphql_fields_invalid",
                    at,
                    format!(
                        "tool `{}`: `graphql_fields` is 1 to {GRAPHQL_FIELDS_MAX} different field names",
                        t.id
                    ),
                );
            }
        }
        if !t.fallback {
            continue;
        }
        if all
            .iter()
            .any(|&(g2, j2, o)| g2 == g && j2 > j && !o.fallback)
        {
            v(
                "fallback_not_last",
                format!("{p}/fallback"),
                format!(
                    "fallback tool `{}` is declared after every other tool of its group",
                    t.id
                ),
            );
        }
        for r in t.routes_effective() {
            let rp = p.clone();
            let path = r.route.and_then(|x| x.path.as_deref()).unwrap_or(&t.path);
            if r.graphql().is_none() && !path.ends_with("**") {
                v(
                    "fallback_path_not_family",
                    rp.clone(),
                    format!(
                        "fallback tool `{}`: a route is a family path ending in `**`",
                        t.id
                    ),
                );
            }
            if r.has_number_segments() {
                v(
                    "fallback_number_segments",
                    rp.clone(),
                    format!("fallback tool `{}`: a route has no `number_segments`", t.id),
                );
            }
            if r.git().is_some() || r.route.is_some_and(|x| x.tail.is_some()) {
                v(
                    "fallback_route_kind",
                    rp.clone(),
                    format!(
                        "fallback tool `{}`: a route is neither `git` nor `tail`",
                        t.id
                    ),
                );
            }
            if g == "write" && !app.approvals.get(r.id()).is_some_and(|a| a.raw) {
                v(
                    "fallback_write_needs_raw_card",
                    rp,
                    format!("fallback tool `{}`: every route has a raw card", t.id),
                );
            }
        }
        if g == "write" && t.approval != Some(ToolDefaultApproval::Always) {
            v(
                "fallback_write_not_always",
                format!("{p}/approval"),
                format!(
                    "fallback tool `{}` of the write group has `approval: always`",
                    t.id
                ),
            );
        }
        if g == "read" && t.default.is_none() {
            v(
                "fallback_read_not_off",
                format!("{p}/default"),
                format!(
                    "fallback tool `{}` of the read group has `default: off`",
                    t.id
                ),
            );
        }
        if !app.grants.block_untooled.blocks_all() {
            v(
                "fallback_needs_block_untooled",
                format!("{base}/grants/block_untooled"),
                format!(
                    "an app with a fallback tool (`{}`) sets `grants.block_untooled`",
                    t.id
                ),
            );
        }
        // The fallback's own first example is taken by no named route of its group.
        for r in t.routes_effective() {
            let Some(method) = r.methods().first() else {
                continue;
            };
            let path = example_path(r.route.and_then(|x| x.path.as_deref()).unwrap_or(&t.path));
            let shadow = all
                .iter()
                .filter(|&&(g2, _, o)| g2 == g && !o.fallback)
                .flat_map(|(_, _, o)| o.routes_effective())
                .find(|n| shadows(n, r.host(), &path, method));
            if let Some(n) = shadow {
                v(
                    "fallback_shadows_route",
                    p.clone(),
                    format!(
                        "fallback tool `{}`: its first example `{method} {path}` is taken by the route `{}`, so the fallback would be a second spelling of it",
                        t.id,
                        n.id()
                    ),
                );
            }
        }
    }
    for (k, a) in &app.approvals {
        if !a.raw {
            continue;
        }
        let at = format!("{base}/approvals/{k}");
        if !a.fields.is_empty()
            || !a.lookups.is_empty()
            || a.link.is_some()
            || a.summarize.is_some()
        {
            v(
                "raw_card_with_fields",
                at.clone(),
                format!("the raw card `{k}` has no `fields`, `lookups`, `link` or `summarize`"),
            );
        }
        let on_read = all
            .iter()
            .any(|&(g, _, t)| g == "read" && t.routes_effective().any(|r| r.id() == k));
        if on_read {
            v(
                "raw_card_on_read",
                at,
                format!("the raw card `{k}` belongs to a route of a write tool"),
            );
        }
    }
    refuse_paths(app, base, out);
    roles(app, base, &all, out);
}

fn shadows(n: &RouteRef<'_>, host: &str, path: &str, method: &str) -> bool {
    n.host().eq_ignore_ascii_case(host)
        && n.path_holds(path, true)
        && !n.excepted(path)
        && n.reaches_methods_and_tail(path, method)
        && n.graphql().is_none()
        && n.git().is_none()
        && n.when_body().is_none()
        && n.params().is_none()
}

fn refuse_paths(app: &App, base: &str, out: &mut Vec<Violation>) {
    let Some(r) = &app.refuse else { return };
    if r.paths.len() > REFUSE_PATHS_MAX {
        out.push(Violation::new(
            "refuse_path_invalid",
            format!("{base}/refuse/paths"),
            format!("at most {REFUSE_PATHS_MAX} refused paths"),
        ));
    }
    for (i, e) in r.paths.iter().enumerate() {
        let methods_ok = (1..=9).contains(&e.methods.len())
            && e.methods
                .iter()
                .all(|m| HTTP_METHODS.iter().any(|k| k.eq_ignore_ascii_case(m)));
        let path_ok = e.path.starts_with('/')
            && !e.path.contains(char::is_control)
            && PathPattern::parse(&e.path).is_ok();
        let host_ok = e.host.as_deref().is_none_or(|h| {
            app.hosts
                .iter()
                .any(|r| r.matcher.host.eq_ignore_ascii_case(h))
        });
        if !(methods_ok && path_ok && host_ok) {
            out.push(Violation::new(
                "refuse_path_invalid",
                format!("{base}/refuse/paths/{i}"),
                "a refused path has 1 to 9 HTTP `methods`, an absolute `path` pattern (`**` only at the end) and, if it names a `host`, one the app claims".to_owned(),
            ));
        }
    }
}

fn plain_line(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
}

fn roles(app: &App, base: &str, all: &[Placed<'_>], out: &mut Vec<Violation>) {
    if app.roles.is_empty() {
        return;
    }
    let mut v = |code: &'static str, at: String, what: String| {
        out.push(Violation::new(code, at, what));
    };
    if app.roles.len() > ROLES_MAX {
        v(
            "roles_too_many",
            format!("{base}/roles"),
            format!("at most {ROLES_MAX} roles"),
        );
    }
    let tool_ids: BTreeSet<&str> = all.iter().map(|(_, _, t)| t.id.as_str()).collect();
    let mut seen_ids = BTreeSet::new();
    for (i, r) in app.roles.iter().enumerate() {
        let at = format!("{base}/roles/{i}");
        if !seen_ids.insert(r.id.as_str()) {
            v(
                "role_duplicate_id",
                format!("{at}/id"),
                format!("role id `{}` is declared once", r.id),
            );
        }
        let id_ok = r.id.len() <= 32
            && r.id.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
            && r.id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !(id_ok && plain_line(&r.name, 40) && plain_line(&r.description, 200)) {
            v(
                "role_text_invalid",
                at.clone(),
                "a role has an id (`[a-z][a-z0-9_]*`, at most 32), a name (at most 40) and a one-line description (at most 200 characters)".to_owned(),
            );
        }
        if r.tools.is_empty() || r.tools.len() > ROLE_TOOLS_MAX {
            v(
                "role_empty",
                format!("{at}/tools"),
                format!("a role lists 1 to {ROLE_TOOLS_MAX} tools"),
            );
        }
        let distinct: BTreeSet<&String> = r.tools.iter().collect();
        if distinct.len() != r.tools.len() {
            v(
                "role_tool_repeated",
                format!("{at}/tools"),
                "a role lists each tool once".to_owned(),
            );
        }
        for t in &r.tools {
            if !tool_ids.contains(t.as_str()) {
                v(
                    "role_unknown_tool",
                    format!("{at}/tools"),
                    format!(
                        "role `{}` names `{t}`, which is not a tool of the app (a role names tools, never routes)",
                        r.id
                    ),
                );
            }
        }
        if i > 0 && !app.roles[i - 1].tools.iter().all(|t| r.tools.contains(t)) {
            v(
                "role_not_nested",
                format!("{at}/tools"),
                format!(
                    "role `{}` lists every tool of the role before it (roles go from the narrowest to the widest)",
                    r.id
                ),
            );
        }
    }
    for &(g, j, t) in all {
        if !t.fallback && !app.roles.iter().any(|r| r.tools.contains(&t.id)) {
            v(
                "role_misses_tool",
                format!("{base}/tools/{g}/items/{j}"),
                format!(
                    "tool `{}` is in no role: the widest role lists every tool that is not a fallback",
                    t.id
                ),
            );
        }
    }
}
