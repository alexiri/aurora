//! What an upgrade loosens in the gateway's protections of an app both versions have: its
//! grants restrictions, its tools (compared per tool id; a renamed tool is one removed and one
//! added) and their approval cards. Tightening reports nothing; anything not provably as strict
//! is reported.
use std::collections::BTreeMap;

use aurora_policy::PathPattern;

use super::Widening;
use crate::manifest::{
    App, Approval, BodyCheck, Decoder, Grants, INSTANCE_HOST, Source, SummaryField, ToolItem,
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
    if from.path != to.path
        && !PathPattern::lenient(&from.path).covers(&PathPattern::lenient(&to.path))
    {
        out.push(format!(
            "now reaches paths `{}` (before `{}`)",
            to.path, from.path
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
    out
}

/// Some request may match both tools. Wildcard and placeholder hosts count as meeting any.
fn may_meet(a: &ToolItem, b: &ToolItem) -> bool {
    let excludes = |x: &ToolItem, y: &ToolItem| {
        x.except_path
            .as_deref()
            .is_some_and(|e| PathPattern::lenient(e).covers(&PathPattern::lenient(&y.path)))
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
    hosts
        && methods
        && connect
        && kinds
        && PathPattern::lenient(&a.path).overlaps(&PathPattern::lenient(&b.path))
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
        } = tool;
        // All in `BodyCheck::looser_than`, but `json_only`, which has its own line.
        let BodyCheck {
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
        } = check;
        let Approval {
            // `card`.
            fields: _,
            lookup_required: _,
            // `widens`: lookups, and the hints they read by.
            lookups: _,
            hints: _,
            // Not compared: the card's words, its link, and the hook (its permission is).
            title: _,
            link: _,
            summarize: _,
        } = card;
        let SummaryField {
            // `card`; the label and heading are words.
            source: _,
            whole: _,
            label: _,
            heading: _,
        } = row;
        // `loosened`.
        let Grants {
            custom_only: _,
            block_untooled: _,
        } = grants;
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
    if old.approval.is_some() && new.approval.is_none() {
        out.push(Widening::AskDefault {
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
}

/// No request the new tool lets through can carry what this row reads: it takes no query, or
/// only a JSON body.
fn never_sent(source: &Source, now: Option<&ToolItem>) -> bool {
    let Some(t) = now else { return false };
    match source {
        Source::Query { .. } => t.refuse_query,
        Source::Body { steps } => {
            matches!(steps.first(), Some(Decoder::Form(_)))
                && t.body_check.as_ref().is_some_and(|c| c.json_only)
        }
        _ => false,
    }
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
        // A row is what it reads: a new label over the same value loses nothing.
        let mut same = now
            .fields
            .iter()
            .filter(|f| f.source == row.source)
            .peekable();
        if same.peek().is_none() {
            if never_sent(&row.source, tool_now) {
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
}

/// What `new` loosens of the app both versions call by the same id.
pub(super) fn loosened(old: &App, new: &App, out: &mut Vec<Widening>) {
    let id = &new.about.id;
    if old.grants.block_untooled && !new.grants.block_untooled {
        out.push(Widening::Untooled { app: id.clone() });
    }
    if old.grants.custom_only && !new.grants.custom_only {
        out.push(Widening::FullGrants { app: id.clone() });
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
        if now.is_some_and(|n| {
            grew(&still_serving(new, n.item, was.item), was.item, &connect).is_empty()
        }) {
            continue;
        }
        if !new.grants.block_untooled || caught(t, was.item, now, &after, &connect) {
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
