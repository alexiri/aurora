//! (FIX-343) The rules of a tool's `routes` (docs/09 §3.4 tools) and of the card fields that
//! go with them.
use crate::Violation;
use crate::manifest::{AnswerShape, App, Source, ToolItem, tail_ok};

/// Most routes of one tool.
const ROUTES_MAX: usize = 16;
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
    if t.methods.is_empty() || t.routes.len() > ROUTES_MAX {
        v(
            "tool_routes",
            format!("{p}/routes"),
            "a tool with `routes` names its methods and holds at most 16 routes",
        );
    }
    for (i, r) in t.routes.iter().enumerate() {
        let rp = format!("{p}/routes/{i}");
        if r
            .tail
            .as_deref()
            .is_some_and(|t| !tail_ok(t) || t.contains("{}"))
        {
            v(
                "tool_route_tail",
                format!("{rp}/tail"),
                "a tail is 1 to 8 segments, each a name, `*` or `*suffix`",
            );
        }
        if r.methods.is_empty()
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

/// The app's tools with `routes`, and its card fields that name a path's end.
pub fn app_rules(app: &App, base: &str, out: &mut Vec<Violation>) {
    if let Some(t) = &app.tools {
        for (gname, g) in [("read", &t.read), ("write", &t.write)] {
            for (j, it) in g.iter().flat_map(|g| g.items.iter().enumerate()) {
                tool_rules(app, it, &format!("{base}/tools/{gname}/items/{j}"), out);
            }
        }
    }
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
