//! (P5-GUIDE-6, `docs/24 §5.4`, C-652) `api.json`: the machine-readable view of one app for one
//! agent, read by `aurora-agent`. Deterministic (structs with a fixed key order), bounded by
//! `AGENT_API_JSON_MAX` with the drop order of §5.4. Advisory exactly as `tools.md` is (SEC-91):
//! the gateway decides every request.
use std::collections::BTreeMap;

use aurora_core::limits::AGENT_API_JSON_MAX;
use aurora_core::sanitize::inline;
use serde::Serialize;
use serde_json::Value;

use super::{
    Access, AppAccount, GrantAccess, NAME_MAX, catalogue, letter, lost, tool_access,
    untooled_access,
};
use crate::identify::{Identified, identify_route_in, refused_path, routes};
use crate::manifest::{INSTANCE_HOST, ToolDefaultApproval, ToolItem};
use crate::operations::{Body, Field, Operation, OperationsFile, Pagination, Param, ParamType};
use crate::snapshot::{AppEntry, HostEntry};

pub const FORMAT: &str = "aurora.app-api/1";
const SUMMARY_MAX: usize = 200;

#[derive(Serialize)]
struct Doc {
    format: &'static str,
    app: AppOut,
    accounts: Vec<AccountOut>,
    operations: Vec<OpOut>,
    /// (C-1135) The projected, winning app skills of this app; `path` is home-relative.
    skills: Vec<SkillOut>,
    /// Kept one release so an older `aurora-agent` parses the file; always `[]` (C-1135).
    recipes: Vec<()>,
    /// What a request that matches no operation meets, per account; for an app with
    /// `block_untooled: writes` this is the answer for a change (`POST` and the like).
    untooled: BTreeMap<String, &'static str>,
    /// (FIX-382) Only for an app that blocks untooled changes but not reads: the answer for a
    /// `GET`, `HEAD` or `OPTIONS`.
    #[serde(skip_serializing_if = "Option::is_none")]
    untooled_reads: Option<BTreeMap<String, &'static str>>,
    /// (P6-GL2-5, `24 §3.5`) For an app whose tools have route ids: what a request that no named
    /// route describes would meet, per fallback tool and account (`blocked` = switched off,
    /// `approval` = held every time). Absent for any other app.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    fallbacks: BTreeMap<String, BTreeMap<String, &'static str>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
}

#[derive(Serialize)]
struct AppOut {
    id: String,
    name: String,
    version: String,
}

#[derive(Serialize)]
struct AccountOut {
    letter: String,
    connection_id: String,
    label: String,
    base_url: Option<String>,
    /// (D-467) The instance base path (`/sub`) the agent's command puts before every path; `null` if none.
    base_path: Option<String>,
    grant: &'static str,
}

#[derive(Serialize)]
struct SkillOut {
    name: String,
    description: String,
    path: String,
}

#[derive(Serialize, Clone)]
struct OpOut {
    id: String,
    method: String,
    /// (FIX-336) Every method of a catalogue entry that has more than one; absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    methods: Option<Vec<String>>,
    path: String,
    host: Option<String>,
    summary: String,
    tags: Vec<String>,
    params: Vec<ParamOut>,
    body: Option<BodyOut>,
    pagination: Option<Pagination>,
    items: Option<String>,
    project: Option<Vec<String>>,
    tool: Option<String>,
    /// (P6-GL2-5) The route id (or `null`) of an app whose tools have route ids; absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    route: Option<Option<String>>,
    access: BTreeMap<String, &'static str>,
    /// (C-911) The account letter an operation is bound to (a webhook), else `null`.
    account: Option<String>,
    /// (C-911) The person's note for the agent (a webhook), else `null`.
    notes: Option<String>,
    source: &'static str,
}

#[derive(Serialize, Clone)]
struct ParamOut {
    name: String,
    #[serde(rename = "in", skip_serializing_if = "Option::is_none")]
    location: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    required: Option<bool>,
    #[serde(rename = "type")]
    ty: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(rename = "enum", skip_serializing_if = "Option::is_none")]
    values: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default: Option<Value>,
}

#[derive(Serialize, Clone)]
struct BodyOut {
    content_type: String,
    fields: Vec<ParamOut>,
}

fn ty_word(t: crate::operations::ParamType) -> &'static str {
    use crate::operations::ParamType as T;
    match t {
        T::String => "string",
        T::Integer => "integer",
        T::Number => "number",
        T::Boolean => "boolean",
        T::Array => "array",
    }
}

fn clean_value(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(inline(s, SUMMARY_MAX)),
        other => other.clone(),
    }
}

fn param_out(p: &Param) -> ParamOut {
    use crate::operations::ParamIn as I;
    ParamOut {
        name: inline(&p.name, 64),
        location: Some(match p.location {
            I::Path => "path",
            I::Query => "query",
            I::Header => "header",
        }),
        required: p.required,
        ty: ty_word(p.ty),
        description: p.description.as_deref().map(|d| inline(d, SUMMARY_MAX)),
        values: p
            .values
            .as_ref()
            .map(|v| v.iter().map(clean_value).collect()),
        default: p.default.as_ref().map(clean_value),
    }
}

fn field_out(f: &Field) -> ParamOut {
    ParamOut {
        name: inline(&f.name, 64),
        location: None,
        required: f.required,
        ty: ty_word(f.ty),
        description: f.description.as_deref().map(|d| inline(d, SUMMARY_MAX)),
        values: f
            .values
            .as_ref()
            .map(|v| v.iter().map(clean_value).collect()),
        default: f.default.as_ref().map(clean_value),
    }
}

fn body_out(b: &Body) -> BodyOut {
    BodyOut {
        content_type: inline(&b.content_type, 64),
        fields: b.fields.iter().map(field_out).collect(),
    }
}

fn pagination_out(p: &Pagination) -> Pagination {
    match p {
        Pagination::LinkHeader => Pagination::LinkHeader,
        Pagination::PageParam {
            param,
            start,
            size_param,
        } => Pagination::PageParam {
            param: inline(param, 64),
            start: *start,
            size_param: size_param.as_deref().map(|s| inline(s, 64)),
        },
        Pagination::Cursor { param, next } => Pagination::Cursor {
            param: inline(param, 64),
            next: inline(next, 200),
        },
    }
}

/// `{param}` → a placeholder segment, as the gateway sees a concrete request path: `1` for a
/// whole number (a tool may take nothing else there), `x` otherwise.
fn placeholder_path(op: &Operation) -> String {
    op.path
        .split('/')
        .map(
            |s| match s.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                Some(name)
                    if op
                        .params
                        .iter()
                        .any(|p| p.name == name && p.ty == ParamType::Integer) =>
                {
                    "1"
                }
                Some(_) => "x",
                None => s,
            },
        )
        .collect::<Vec<_>>()
        .join("/")
}

/// The one host of a static (not instance-bound) app: every catalogue tool names the same plain
/// host. An account of such an app has no stored host, yet its requests can only go there.
fn sole_static_host(app: &AppEntry) -> Option<String> {
    if app.instances.is_some() {
        return None;
    }
    let (read, write) = catalogue(app);
    let mut hosts = read.iter().chain(&write).map(|t| t.host.as_str());
    let first = hosts.next()?;
    let plain = !first.contains(['*', '{', ':', '/']);
    (plain && hosts.all(|h| h == first)).then(|| first.to_owned())
}

/// The catalogue tool the gateway's own matcher selects for the operation (C-652). The host is
/// the operation's, else the first account's, else the app's default host, else its only host.
fn op_host(app: &AppEntry, op: &Operation, account_host: Option<String>) -> String {
    match op.host.as_deref() {
        Some(h) if h != INSTANCE_HOST => h.to_owned(),
        _ => account_host
            .or_else(|| app.instances.as_ref().and_then(|i| i.default_host.clone()))
            .or_else(|| sole_static_host(app))
            .unwrap_or_default(),
    }
}

/// (P6-GL2-5) The route (and so the tool) the gateway's own matcher selects for the operation:
/// the same function the gateway calls, on the operation's placeholder path. A fallback tool's
/// route is a result like any other here; the callers decide what that means.
pub(crate) fn computed_route<'a>(
    app: &'a AppEntry,
    op: &Operation,
    account_host: Option<String>,
) -> Option<Identified<'a>> {
    let host = op_host(app, op, account_host);
    identify_route_in(
        app,
        app.instances.is_some(),
        &host,
        443,
        &placeholder_path(op),
        None,
        &op.method,
        &[],
        false,
        &[],
        None,
    )
}

/// (P6-GL2-5) Whether an entry of the app's `refuse.paths` covers the operation (the gateway's
/// own matcher): such an operation is never advertised.
pub(crate) fn operation_refused(
    app: &AppEntry,
    op: &Operation,
    account_host: Option<String>,
) -> bool {
    let host = op_host(app, op, account_host);
    refused_path(
        app,
        app.instances.is_some(),
        &host,
        443,
        &placeholder_path(op),
        &op.method,
    )
    .is_some()
}

/// (P6-GL2-5, `24 §3.6`) Where the gateway's matcher puts an operation: the import keeps only
/// [`OperationScope::Named`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationScope {
    /// A non-fallback route: its tool and route ids.
    Named { tool: String, route: String },
    /// Only a fallback tool would take it.
    Fallback,
    /// A `refuse.paths` entry covers it.
    Refused,
    /// No tool takes it.
    Unmatched,
}

/// The scope of an operation on the app's first host (the gateway's own matcher).
#[must_use]
pub fn operation_scope(app: &AppEntry, op: &Operation) -> OperationScope {
    if operation_refused(app, op, None) {
        return OperationScope::Refused;
    }
    match computed_route(app, op, None) {
        Some(i) if i.tool.fallback => OperationScope::Fallback,
        Some(i) => OperationScope::Named {
            tool: i.tool.id.clone(),
            route: i.route_id.to_owned(),
        },
        None => OperationScope::Unmatched,
    }
}

/// Whether the app's tools carry route ids (an app of the capability kind, `24 §3.5`): only
/// then does `api.json` name routes.
fn uses_route_ids(app: &AppEntry) -> bool {
    routes(app).any(|r| r.route.is_some_and(|x| x.id.is_some()))
}

/// The catalogue tool a package operation maps to, and its route: its own `route` (whose tool it
/// is), else its own `tool`, else the matcher's choice.
fn operation_route_of(
    app: &AppEntry,
    op: &Operation,
    account_host: Option<String>,
) -> (Option<String>, Option<String>) {
    if let Some(r) = &op.route {
        let tool = routes(app).find(|x| x.id() == r).map(|x| x.tool.id.clone());
        return (tool.or_else(|| op.tool.clone()), Some(r.clone()));
    }
    let computed = computed_route(app, op, account_host);
    let route = computed.map(|i| i.route_id.to_owned());
    (
        op.tool
            .clone()
            .or_else(|| computed.map(|i| i.tool.id.clone())),
        route,
    )
}

fn operation_tool_of(
    app: &AppEntry,
    op: &Operation,
    account_host: Option<String>,
) -> Option<String> {
    operation_route_of(app, op, account_host).0
}

/// (P6-FRIC-1A, C-1193) Whether `name` is an operation of this app: an operation id of the
/// package's operations file, or a catalogue tool id. `Some(tool)` is the catalogue tool its
/// requests are logged under (`None` for an operation no tool covers); `None` for an unknown
/// name. `account_host` is the host of the agent's first account, as `api.json` takes it.
pub(super) fn operation_tool(
    app: &AppEntry,
    operations: Option<&OperationsFile>,
    account_host: Option<String>,
    name: &str,
) -> Option<Option<String>> {
    if let Some(op) = operations
        .iter()
        .flat_map(|o| &o.operations)
        .find(|o| o.id == name)
    {
        return Some(operation_tool_of(app, op, account_host));
    }
    let (read, write) = catalogue(app);
    read.iter()
        .chain(&write)
        .any(|t| t.id == name)
        .then(|| Some(name.to_owned()))
}

/// What a request on a fallback tool would meet: a tool that is `default: off` is covered by no
/// whole-connection allow, one that is `approval: always` is held every time (`09 §3.4`).
fn fallback_access(grant: &GrantAccess, t: &ToolItem, lost: bool) -> Access {
    if lost {
        return Access::Unavailable;
    }
    let named = |set: &std::collections::BTreeSet<String>| set.contains(&t.id);
    let always = t.approval == Some(ToolDefaultApproval::Always);
    match grant {
        GrantAccess::Full if t.default.is_some() => Access::Blocked,
        GrantAccess::Full if always => Access::Approval,
        GrantAccess::Full => Access::Allowed,
        GrantAccess::Custom { allow, ask } => {
            if named(ask) || (always && named(allow)) {
                Access::Approval
            } else if named(allow) {
                Access::Allowed
            } else {
                Access::Blocked
            }
        }
    }
}

fn access_map(
    states: impl Iterator<Item = (String, super::Access)>,
) -> BTreeMap<String, &'static str> {
    states.map(|(l, s)| (l, s.word())).collect()
}

fn size_of(doc: &Doc) -> usize {
    serde_json::to_vec(doc).map_or(usize::MAX, |v| v.len() + 1)
}

fn drop_descriptions(ops: &mut [OpOut]) {
    for o in ops {
        for p in &mut o.params {
            p.description = None;
        }
        if let Some(b) = &mut o.body {
            for f in &mut b.fields {
                f.description = None;
            }
        }
    }
}

/// The catalogue tool every webhook operation maps to (C-909: a send-mode app has exactly one).
const WEBHOOK_TOOL: &str = "send";
const NOTES_MAX: usize = 1000;
const SLUG_MAX: usize = 40;

/// The host of a webhook connection (C-909, C-911).
pub(super) fn webhook_host(connection_id: &str) -> String {
    format!("{}.link.aurora.internal", inline(connection_id, 64))
}

/// `[a-z0-9_]`, at most [`SLUG_MAX`] characters; runs of anything else become one `_`.
pub(super) fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let out: String = out.trim_matches('_').chars().take(SLUG_MAX).collect();
    let out = out.trim_end_matches('_');
    if out.is_empty() {
        "webhook".to_owned()
    } else {
        out.to_owned()
    }
}

/// The operation ids of the webhook accounts, `send_<slug>` with `_2`, `_3`… for duplicates, in
/// account order (`None` for an account that is not a webhook).
pub(super) fn webhook_ids(accounts: &[AppAccount]) -> Vec<Option<String>> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    accounts
        .iter()
        .map(|a| {
            let w = a.webhook.as_ref()?;
            let base = format!("send_{}", slug(&w.name));
            let n = seen.entry(base.clone()).or_default();
            *n += 1;
            Some(if *n == 1 { base } else { format!("{base}_{n}") })
        })
        .collect()
}

/// A slot's limits, as the sentence appended to its description.
pub(super) fn slot_description(s: &aurora_webhook::Slot) -> String {
    let mut parts: Vec<String> = Vec::new();
    let d = inline(&s.description, SUMMARY_MAX);
    if !d.is_empty() {
        parts.push(d);
    }
    if let Some(n) = s.max_length {
        parts.push(format!("at most {n} characters"));
    }
    if let Some(n) = s.max_items {
        parts.push(format!("at most {n} items"));
    }
    parts.join("; ")
}

fn slot_type_word(t: aurora_webhook::SlotType) -> &'static str {
    use aurora_webhook::SlotType as S;
    match t {
        S::String | S::Enum => "string",
        S::Integer => "integer",
        S::Number => "number",
        S::Boolean => "boolean",
        S::StringList => "array",
        S::Json => "json",
    }
}

fn webhook_operations(
    accounts: &[AppAccount],
    letters: &[String],
    access_of: &dyn Fn(&str) -> BTreeMap<String, &'static str>,
) -> Vec<OpOut> {
    let ids = webhook_ids(accounts);
    let mut out = Vec::new();
    for ((a, letter), id) in accounts.iter().zip(letters).zip(ids) {
        let (Some(w), Some(id)) = (&a.webhook, id) else {
            continue;
        };
        let first = w.description.lines().find(|l| !l.trim().is_empty());
        let summary = match first {
            Some(l) => inline(
                &format!("{} — {}", inline(&w.name, 80), inline(l, SUMMARY_MAX)),
                SUMMARY_MAX,
            ),
            None => inline(&w.name, SUMMARY_MAX),
        };
        let fields = w
            .slots
            .iter()
            .map(|s| {
                let d = slot_description(s);
                ParamOut {
                    name: inline(&s.name, 64),
                    location: None,
                    required: s.required.then_some(true),
                    ty: slot_type_word(s.ty),
                    description: (!d.is_empty()).then_some(d),
                    values: s.r#enum.as_ref().map(|v| {
                        v.iter()
                            .map(|x| Value::String(inline(x, SUMMARY_MAX)))
                            .collect()
                    }),
                    default: None,
                }
            })
            .collect();
        let mut access = access_of(WEBHOOK_TOOL);
        access.retain(|k, _| k == letter);
        out.push(OpOut {
            id,
            method: inline(&w.method, 16),
            methods: None,
            path: "/".to_owned(),
            host: Some(webhook_host(&a.id)),
            summary,
            tags: vec!["webhook".to_owned()],
            params: vec![ParamOut {
                name: "X-Aurora-Dry-Run".to_owned(),
                location: Some("header"),
                required: None,
                ty: "string",
                description: Some("Check and show the body without sending".to_owned()),
                values: Some(vec![Value::String("1".to_owned())]),
                default: None,
            }],
            body: Some(BodyOut {
                content_type: "application/json".to_owned(),
                fields,
            }),
            pagination: None,
            items: None,
            project: None,
            tool: Some(WEBHOOK_TOOL.to_owned()),
            route: None,
            access,
            account: Some(letter.clone()),
            notes: Some(inline(&w.description, NOTES_MAX)).filter(|n| !n.is_empty()),
            source: "connection",
        });
    }
    out
}

/// Render `api.json`; `None` for a database app or an app with neither operations nor catalogue.
pub(super) fn render(
    app: &AppEntry,
    lost_hosts: &[&HostEntry],
    accounts: &[AppAccount],
    package_version: &str,
    skills: &super::AppSkills,
    operations: Option<&OperationsFile>,
) -> Option<String> {
    if app.database.is_some() {
        return None;
    }
    let (read, write) = catalogue(app);
    let tools: Vec<_> = read.iter().chain(&write).copied().collect();
    if tools.is_empty() && operations.is_none_or(|o| o.operations.is_empty()) {
        return None;
    }
    let letters: Vec<String> = (0..accounts.len()).map(letter).collect();
    let access_of = |tool: &str| {
        let l = tools
            .iter()
            .find(|t| t.id == tool)
            .is_some_and(|t| lost(t, lost_hosts));
        access_map(
            accounts
                .iter()
                .zip(&letters)
                .map(|(a, l_)| (l_.clone(), tool_access(&a.access, tool, l))),
        )
    };
    let untooled = access_map(
        accounts
            .iter()
            .zip(&letters)
            .map(|(a, l)| (l.clone(), untooled_access(app, &a.access, "POST"))),
    );
    // (FIX-382) Only for `block_untooled: writes`: what a read that matches no operation meets.
    let untooled_reads = (app.grants.block_untooled == crate::manifest::BlockUntooled::Writes)
        .then(|| {
            access_map(
                accounts
                    .iter()
                    .zip(&letters)
                    .map(|(a, l)| (l.clone(), untooled_access(app, &a.access, "GET"))),
            )
        });
    let routed = uses_route_ids(app);
    let mut ops: Vec<OpOut> = Vec::new();
    let mut mapped: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for op in operations.iter().flat_map(|o| &o.operations) {
        let (tool, route) =
            operation_route_of(app, op, accounts.iter().find_map(|a| a.host.clone()));
        // An app with route ids is listed by routes: a route no operation names gets an entry.
        match (&route, routed) {
            (Some(r), true) => {
                mapped.insert(r.clone());
            }
            (_, false) => {
                if let Some(t) = &tool {
                    mapped.insert(t.clone());
                }
            }
            _ => {}
        }
        let access = match &tool {
            Some(t) => access_of(t),
            // An operation no tool covers: the answer for its own method.
            None => access_map(
                accounts
                    .iter()
                    .zip(&letters)
                    .map(|(a, l)| (l.clone(), untooled_access(app, &a.access, &op.method))),
            ),
        };
        ops.push(OpOut {
            id: inline(&op.id, 64),
            method: inline(&op.method, 16),
            methods: None,
            path: inline(&op.path, 400),
            host: op
                .host
                .as_deref()
                .filter(|h| *h != INSTANCE_HOST)
                .map(|h| inline(h, 253)),
            summary: inline(&op.summary, SUMMARY_MAX),
            tags: op.tags.iter().map(|t| inline(t, 64)).collect(),
            params: op.params.iter().map(param_out).collect(),
            body: op.body.as_ref().map(body_out),
            pagination: op.pagination.as_ref().map(pagination_out),
            items: op.items.as_deref().map(|i| inline(i, 200)),
            project: op.project.as_ref().map(|v| {
                v.iter()
                    .map(|p| inline(p, 200))
                    .filter(|p| !p.is_empty())
                    .collect()
            }),
            tool: tool.map(|t| inline(&t, 64)),
            route: routed.then(|| route.map(|r| inline(&r, 64))),
            access,
            account: None,
            notes: None,
            source: "package",
        });
    }
    // (C-911) One operation per webhook account, in account-letter order.
    let webhook_ops = webhook_operations(accounts, &letters, &access_of);
    if !webhook_ops.is_empty() {
        mapped.insert(WEBHOOK_TOOL.to_owned());
    }
    ops.extend(webhook_ops);
    if routed {
        // One entry per route of a non-fallback tool that no operation names (a git route or a
        // family: called with `--path`); a fallback tool has none (`24 §3.6`).
        for r in routes(app).filter(|r| !r.tool.fallback && !mapped.contains(r.id())) {
            let tail = r.route.and_then(|x| x.tail.as_deref());
            let path = match (r.route.and_then(|x| x.path.as_deref()), tail) {
                (Some(p), _) => p.to_owned(),
                (None, Some(t)) => format!("/**/{t}"),
                (None, None) => r.tool.path.clone(),
            };
            let methods = r.methods();
            let host = r.host();
            ops.push(OpOut {
                id: inline(r.id(), 64),
                method: methods
                    .first()
                    .map_or_else(|| "ANY".to_owned(), |m| inline(m, 16)),
                methods: (methods.len() > 1)
                    .then(|| methods.iter().map(|m| inline(m, 16)).collect()),
                path: inline(&path, 400),
                host: Some(host)
                    .filter(|h| *h != INSTANCE_HOST && !h.contains('*'))
                    .map(|h| inline(h, 253)),
                summary: inline(&r.tool.name, SUMMARY_MAX),
                tags: Vec::new(),
                params: Vec::new(),
                body: None,
                pagination: None,
                items: None,
                project: None,
                tool: Some(inline(&r.tool.id, 64)),
                route: Some(Some(inline(r.id(), 64))),
                access: access_of(&r.tool.id),
                account: None,
                notes: None,
                source: "catalogue",
            });
        }
    }
    for t in tools.iter().filter(|_| !routed) {
        if mapped.contains(&t.id) {
            continue;
        }
        ops.push(OpOut {
            id: inline(&t.id, 64),
            method: t
                .methods
                .first()
                .map_or_else(|| "ANY".to_owned(), |m| inline(m, 16)),
            methods: (t.methods.len() > 1)
                .then(|| t.methods.iter().map(|m| inline(m, 16)).collect()),
            path: inline(&t.path, 400),
            host: Some(t.host.as_str())
                .filter(|h| *h != INSTANCE_HOST && !h.contains('*'))
                .map(|h| inline(h, 253)),
            summary: inline(&t.name, SUMMARY_MAX),
            tags: Vec::new(),
            params: Vec::new(),
            body: None,
            pagination: None,
            items: None,
            project: None,
            tool: Some(inline(&t.id, 64)),
            route: None,
            access: access_of(&t.id),
            account: None,
            notes: None,
            source: "catalogue",
        });
    }
    let fallbacks: BTreeMap<String, BTreeMap<String, &'static str>> = tools
        .iter()
        .filter(|t| routed && t.fallback)
        .map(|t| {
            let lost_t = lost(t, lost_hosts);
            let states = accounts
                .iter()
                .zip(&letters)
                .map(|(a, l)| (l.clone(), fallback_access(&a.access, t, lost_t).word()));
            (inline(&t.id, 64), states.collect())
        })
        .collect();
    // (C-1135) `recipes` stays in the file, always empty, for an `aurora-agent` one release older.
    let recipes: Vec<()> = Vec::new();
    let mut doc = Doc {
        format: FORMAT,
        app: AppOut {
            id: inline(&app.app_id, 64),
            name: inline(&app.about.name, NAME_MAX),
            version: inline(package_version, 40),
        },
        accounts: accounts
            .iter()
            .zip(&letters)
            .map(|(a, l)| AccountOut {
                letter: l.clone(),
                connection_id: inline(&a.id, 64),
                label: inline(&a.label, 120),
                base_url: if a.webhook.is_some() {
                    Some(format!("https://{}", webhook_host(&a.id)))
                } else {
                    a.host
                        .clone()
                        .or_else(|| sole_static_host(app))
                        .map(|h| format!("https://{}", inline(&h, 253)))
                },
                base_path: if a.webhook.is_some() || a.host.is_none() {
                    None
                } else {
                    a.base_path
                        .as_deref()
                        .map(|p| inline(p, 253))
                        .filter(|p| !p.is_empty())
                },
                grant: match a.access {
                    GrantAccess::Full => "full",
                    GrantAccess::Custom { .. } => "custom",
                },
            })
            .collect(),
        operations: ops,
        skills: if skills.left_out {
            Vec::new()
        } else {
            skills
                .lines
                .iter()
                .filter(|l| l.shadowed_by.is_none())
                .map(|l| SkillOut {
                    name: inline(&l.name, 64),
                    description: inline(&l.description, 200),
                    path: format!(
                        "{}/{}/SKILL.md",
                        inline(skills.skills_dir.trim_end_matches('/'), 64),
                        inline(&l.name, 64)
                    ),
                })
                .collect()
        },
        recipes,
        untooled,
        untooled_reads,
        fallbacks,
        truncated: false,
    };
    // Drop order of 24 §5.4: parameter descriptions, then whole `params` of the largest tags,
    // then (never reached by a sane file) body fields and catalogue entries.
    if size_of(&doc) > AGENT_API_JSON_MAX {
        doc.truncated = true;
        drop_descriptions(&mut doc.operations);
    }
    if size_of(&doc) > AGENT_API_JSON_MAX {
        let mut weight: BTreeMap<String, usize> = BTreeMap::new();
        for o in &doc.operations {
            let w = serde_json::to_vec(&o.params).map_or(0, |v| v.len());
            *weight
                .entry(o.tags.first().cloned().unwrap_or_default())
                .or_default() += w;
        }
        let mut order: Vec<(String, usize)> = weight.into_iter().collect();
        order.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (tag, _) in order {
            if size_of(&doc) <= AGENT_API_JSON_MAX {
                break;
            }
            for o in &mut doc.operations {
                if o.tags.first().cloned().unwrap_or_default() == tag {
                    o.params.clear();
                }
            }
        }
    }
    if size_of(&doc) > AGENT_API_JSON_MAX {
        for o in &mut doc.operations {
            o.body = None;
        }
    }
    while size_of(&doc) > AGENT_API_JSON_MAX
        && doc
            .operations
            .last()
            .is_some_and(|o| o.source == "catalogue")
    {
        doc.operations.pop();
    }
    let mut out = serde_json::to_string(&doc).ok()?;
    out.push('\n');
    Some(out)
}
