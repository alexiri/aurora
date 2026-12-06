use super::assets;
use super::dto::*;
use crate::app::AppState;
use crate::domains::plugins::registry;
use crate::http::auth::Caller;
use aurora_core::ApiError;
use aurora_db::repo::{connections, gateway};
use aurora_registry::manifest::{self, Connect};
use aurora_registry::snapshot::{AppEntry, ClaimStatus, PackageEntry, Snapshot};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};
use uuid::Uuid;

/// Availability and connection counts for one workspace (open catalogue when `None`).
pub struct Avail {
    restricted: bool,
    allowed: HashSet<String>,
    counts: HashMap<String, i64>,
    /// The workspace level the availability was read for, with what the caller may do (C-1029).
    view: Option<super::setup::SetupView>,
}

impl Avail {
    pub fn view(&self) -> Option<super::setup::SetupView> {
        self.view
    }
    /// The caller may switch apps on and off here (organization owner or admin).
    pub fn can_change_availability(&self) -> bool {
        self.view.is_some_and(|v| v.org_admin)
    }
    pub fn is_available(&self, app_id: &str) -> bool {
        !self.restricted || self.allowed.contains(app_id)
    }
    pub fn count(&self, app_id: &str) -> i64 {
        self.counts.get(app_id).copied().unwrap_or(0)
    }
}

pub async fn avail(
    state: &AppState,
    caller: &Caller,
    workspace: Option<Uuid>,
) -> Result<Avail, ApiError> {
    let Some(ws) = workspace else {
        return Ok(Avail {
            restricted: false,
            allowed: HashSet::new(),
            counts: HashMap::new(),
            view: None,
        });
    };
    let auth = caller.workspace(state, ws).await?;
    let (restricted, ids) = gateway::app_availability(&state.pool, auth.org_id, ws).await?;
    let counts = connections::counts_for_workspace(&state.pool, auth.org_id, ws)
        .await?
        .into_iter()
        .collect();
    Ok(Avail {
        restricted,
        allowed: ids.into_iter().collect(),
        counts,
        view: Some(super::setup::SetupView {
            org: auth.org_id,
            workspace: Some(ws),
            org_admin: auth.org_role.is_admin(),
        }),
    })
}

/// Availability of apps for `workspace` of `org` without a caller (server-side renders).
pub async fn availability_of(
    state: &AppState,
    org: Uuid,
    workspace: Uuid,
) -> Result<Avail, ApiError> {
    let (restricted, ids) = gateway::app_availability(&state.pool, org, workspace).await?;
    Ok(Avail {
        restricted,
        allowed: ids.into_iter().collect(),
        counts: HashMap::new(),
        view: None,
    })
}

/// (C-1029) The workspace's app accounts the caller may give to an agent, by app: the list of
/// `GET …/accounts?kind=app` (one pass for all apps), with the agents that already use each.
pub async fn accounts_by_app(
    state: &AppState,
    caller: &Caller,
    workspace: Uuid,
) -> Result<HashMap<String, Vec<AppAccountRef>>, ApiError> {
    let q = crate::domains::accounts::dto::AccountsQuery {
        agent_id: None,
        kind: Some("app".to_owned()),
        app_id: None,
    };
    let page =
        crate::domains::accounts::service::list_workspace(state, caller, workspace, &q).await?;
    let mut out: HashMap<String, Vec<AppAccountRef>> = HashMap::new();
    for a in page.items {
        let (true, Some(app)) = (a.can.give_access, a.app.as_ref()) else {
            continue;
        };
        out.entry(app.app_id.clone())
            .or_default()
            .push(AppAccountRef {
                id: a.reference.id,
                name: a.name.clone(),
                agent_ids: a.agents.iter().map(|g| g.agent.id).collect(),
            });
    }
    Ok(out)
}

/// The active snapshot, or an empty catalogue.
pub async fn snapshot(state: &AppState) -> Result<Option<Snapshot>, ApiError> {
    registry::active_typed(state).await
}

pub fn find_app<'a>(
    snap: &'a Snapshot,
    app_id: &str,
) -> Result<(&'a AppEntry, &'a PackageEntry), ApiError> {
    let app = snap
        .app(app_id)
        .ok_or_else(|| ApiError::not_found("App not found."))?;
    let pkg = snap
        .packages
        .iter()
        .find(|p| p.package_id == app.package_id)
        .ok_or_else(|| ApiError::not_found("App not found."))?;
    Ok((app, pkg))
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_owned())
}

pub async fn summary(state: &AppState, a: &AppEntry, p: &PackageEntry, av: &Avail) -> AppSummary {
    AppSummary {
        app_id: a.app_id.clone(),
        package_id: p.package_id.clone(),
        package_version: p.version.clone(),
        name: a.about.name.clone(),
        description: a.about.description.clone(),
        category: non_empty(&a.about.category),
        available: av.is_available(&a.app_id),
        connection_count: av.count(&a.app_id),
        has_dark_icon: assets::has_dark_icon(state, &p.digest).await,
        app_restrictions: a.grants.into(),
        serves_library: a.library.is_some(),
        family: a.about.family.as_ref().map(|f| AppFamily {
            id: f.id.clone(),
            name: f.name.clone(),
            variant_label: f.variant_label.clone(),
            instance_bound: a.instances.is_some(),
        }),
        credential_free: aurora_registry::credential_free::entry_is_credential_free(a),
        send_only: crate::domains::grants::levels::send_only(&tools(a)),
        summary: a.about.summary.clone(),
        readiness: None,
        accounts: Vec::new(),
    }
}

fn s<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn field(f: &manifest::FormField) -> FormField {
    FormField {
        name: f.name.clone(),
        label: f.label.clone(),
        kind: s(&f.kind),
        store: s(&f.store),
        required: f.required,
        placeholder: f.placeholder.clone(),
        help_url: f.help_url.clone(),
        options: (!f.options.is_empty()).then(|| {
            f.options
                .iter()
                .map(|o| SelectOption {
                    value: o.value.clone(),
                    label: o.label.clone(),
                    warning: o.warning.clone(),
                })
                .collect()
        }),
        show_when: f.show_when.as_ref().map(|w| ShowWhen {
            field: w.field.clone(),
            equals: w.equals.clone(),
        }),
    }
}

/// An OAuth method's account choices (the connect window's access level). A token method's levels are the
/// journey's `read` and `write` and are not account choices: they only carry `permission_hints`.
fn access_levels(c: &Connect) -> Vec<AccessLevel> {
    match c {
        Connect::Oauth2(o) => o
            .access_levels
            .iter()
            .map(|l| AccessLevel {
                id: l.id.clone(),
                label: l.label.clone(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// (C-1031) The token permissions to tick per access level, for the levels that give some.
pub fn permission_hints(c: &Connect) -> Vec<LevelHints> {
    c.access_levels()
        .iter()
        .filter(|l| !l.permission_hints.is_empty())
        .map(|l| LevelHints {
            level: l.id.clone(),
            label: l.label.clone(),
            hints: l.permission_hints.clone(),
        })
        .collect()
}

fn method(c: &Connect) -> ConnectMethod {
    let empty = |id: &str, kind: &str, fields: Vec<FormField>| ConnectMethod {
        id: id.to_owned(),
        kind: kind.to_owned(),
        label: c.label().map(str::to_owned),
        description: c.description().map(str::to_owned),
        recommended: c.recommended(),
        fields,
        scopes: Vec::new(),
        default_scopes: Vec::new(),
        access_levels: Vec::new(),
        client_key: None,
        callback: None,
        probe_scopes: Vec::new(),
        audience: super::setup::audience_of(c),
        scope_presets: super::setup::presets(c),
        permission_hints: permission_hints(c),
        show_context: c.show_context().to_vec(),
        has_probe: match c {
            Connect::Oauth2(o) => o.probe.is_some(),
            Connect::Fields(f) => f.probe.is_some(),
            Connect::Hook(_) => false,
        },
    };
    match c {
        // (FIX-136) A `fields` method that declares scopes asks the person which the pasted
        // token has; `default_scopes` are the ones a read probe is defined for.
        Connect::Fields(f) => ConnectMethod {
            scopes: f
                .scopes
                .iter()
                .map(|x| ScopeInfo {
                    scope: x.scope.clone(),
                    name: x.name.clone(),
                    access: s(&x.access),
                })
                .collect(),
            probe_scopes: f.probe_scopes.keys().cloned().collect(),
            ..empty(&f.id, "fields", f.fields.iter().map(field).collect())
        },
        Connect::Hook(h) => empty(&h.id, "hook", h.fields.iter().map(field).collect()),
        Connect::Oauth2(o) => ConnectMethod {
            scopes: o
                .scopes
                .iter()
                .map(|x| ScopeInfo {
                    scope: x.scope.clone(),
                    name: x.name.clone(),
                    access: s(&x.access),
                })
                .collect(),
            default_scopes: o.default_scopes.clone(),
            access_levels: access_levels(c),
            client_key: Some(o.client.clone()),
            callback: Some(s(&o.callback)),
            ..empty(&o.id, "oauth2", o.fields.iter().map(field).collect())
        },
    }
}

/// (C-1264) Read a stored `tool_id` (a log row, a decided approval) against the active version of
/// the app: a tool of it, or a route id of one of its tools (every old tool id that still exists
/// is one). Nothing is rewritten in history; an id that is neither resolves to `None`.
#[must_use]
pub fn resolve_stored_tool(a: &AppEntry, stored: &str) -> Option<super::dto::ResolvedTool> {
    use super::dto::{ResolvedRoute, ResolvedTool};
    let catalogue = tools(a);
    if let Some(t) = catalogue.iter().find(|t| t.id == stored) {
        return Some(ResolvedTool {
            id: t.id.clone(),
            name: t.name.clone(),
            route: None,
        });
    }
    catalogue.into_iter().find_map(|t| {
        let r = t.routes.iter().find(|r| r.id == stored)?;
        Some(ResolvedTool {
            id: t.id.clone(),
            name: t.name.clone(),
            route: Some(ResolvedRoute {
                id: r.id.clone(),
                title: r.summary.clone(),
            }),
        })
    })
}

pub fn tools(a: &AppEntry) -> Vec<Tool> {
    let mut out = Vec::new();
    let Some(t) = &a.tools else { return out };
    for (group, g) in [("read", &t.read), ("write", &t.write)] {
        let Some(g) = g else { continue };
        if let Some(w) = &g.wildcard {
            let hosts: BTreeSet<&str> = g.items.iter().map(|i| i.host.as_str()).collect();
            let methods: BTreeSet<&str> = g
                .items
                .iter()
                .flat_map(|i| i.methods.iter().map(String::as_str))
                .collect();
            out.push(Tool {
                id: w.id.clone(),
                name: w.name.clone(),
                description: None,
                group: group.to_owned(),
                wildcard: true,
                host: if hosts.len() == 1 {
                    hosts.iter().next().map_or("*", |h| h).to_owned()
                } else {
                    "*".to_owned()
                },
                path: "/*".to_owned(),
                methods: methods.into_iter().map(str::to_owned).collect(),
                connect_methods: Vec::new(),
                scopes: Vec::new(),
                graphql: None,
                git: None,
                approval: None,
                default: "on".to_owned(),
                fallback: false,
                routes: vec![ToolRouteInfo {
                    id: w.id.clone(),
                    summary: w.name.clone(),
                    methods: Vec::new(),
                    path: "/*".to_owned(),
                }],
            });
        }
        for i in &g.items {
            out.push(Tool {
                id: i.id.clone(),
                name: i.name.clone(),
                description: i.description.clone(),
                group: group.to_owned(),
                wildcard: false,
                host: i.host.clone(),
                path: i.path.clone(),
                methods: i.methods.clone(),
                connect_methods: i.connect_methods.clone(),
                scopes: i.scopes.clone(),
                graphql: i.graphql.as_ref().map(s),
                git: i.git.as_ref().map(s),
                approval: i.approval.as_ref().map(s),
                default: if i.default.is_some() { "off" } else { "on" }.to_owned(),
                fallback: i.fallback,
                routes: i
                    .routes_effective()
                    .map(|r| ToolRouteInfo {
                        id: r.id().to_owned(),
                        // The route's card title, else the tool's name.
                        summary: a
                            .approvals
                            .get(r.id())
                            .map_or_else(|| i.name.clone(), |c| c.title.clone()),
                        methods: r.methods().to_vec(),
                        path: r
                            .route
                            .and_then(|x| x.path.clone().or_else(|| x.tail.clone()))
                            .unwrap_or_else(|| i.path.clone()),
                    })
                    .collect(),
            });
        }
    }
    out
}

/// (FIX-361, 14 §Approvals) The words of a family route's line: the path's own words, without
/// the API prefix, the ids and the `**`. `/api/v4/projects/*/merge_requests/**` is "merge
/// requests of a project"; a family that is the whole API is "the whole API".
#[must_use]
pub fn family_words(path: &str) -> String {
    let mut scope = None;
    let mut words: Vec<String> = Vec::new();
    let mut segs = path.trim_matches('/').split('/').peekable();
    while let Some(seg) = segs.next() {
        match seg {
            "api" | "v3" | "v4" | "*" | "**" | "-" | "" => {}
            "projects" | "groups" | "repos" if scope.is_none() && segs.peek() == Some(&"*") => {
                scope = Some(match seg {
                    "projects" => "a project",
                    "groups" => "a group",
                    _ => "a repository",
                });
            }
            other => words.push(other.replace(['_', '-'], " ")),
        }
    }
    match (words.is_empty(), scope) {
        (true, None) => "the whole API".to_owned(),
        (true, Some(s)) => s.to_owned(),
        (false, None) => words.join(" "),
        (false, Some(s)) => format!("{} of {s}", words.join(" ")),
    }
}

/// (FIX-361) A route without a card of its own says what it does in the words a person reads:
/// the package operation's summary for that route (`operations`: route id to summary), else, for
/// a family (a path that ends in `**`), "Anything else <app> adds under <the family's words>".
/// A route with a card keeps its card title.
pub fn describe_routes(app_name: &str, tools: &mut [Tool], operations: &HashMap<String, String>) {
    for t in tools {
        let tool_name = t.name.clone();
        for r in &mut t.routes {
            if r.summary != tool_name {
                continue;
            }
            if let Some(s) = operations.get(&r.id) {
                r.summary.clone_from(s);
            } else if r.path.ends_with("/**") || r.path == "/**" {
                r.summary = format!(
                    "Anything else {app_name} adds under {}",
                    family_words(&r.path)
                );
            }
        }
    }
}

/// The operation summaries of the app's operations file by route id (an operation names its
/// route in `route`, else its id is the route's id); empty without a file.
async fn operation_summaries(state: &AppState, a: &AppEntry) -> HashMap<String, String> {
    let Some(r) = a.agent.as_ref().and_then(|g| g.operations.as_ref()) else {
        return HashMap::new();
    };
    let Ok(Some(bytes)) = aurora_db::repo::plugins::get_agent_blob(&state.pool, &r.sha256).await
    else {
        return HashMap::new();
    };
    let Ok(file) = aurora_registry::operations::parse(&bytes) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for op in file.operations {
        let key = op.route.unwrap_or(op.id);
        out.entry(key).or_insert(op.summary);
    }
    out
}

/// [`tools`] with each route told in words ([`describe_routes`]).
pub async fn described_tools(state: &AppState, a: &AppEntry) -> Vec<Tool> {
    let mut t = tools(a);
    let ops = operation_summaries(state, a).await;
    describe_routes(&a.about.name, &mut t, &ops);
    t
}

/// Package OAuth clients referenced by the app's oauth2 connect methods.
fn oauth_clients(
    state: &AppState,
    snap: &Snapshot,
    a: &AppEntry,
    p: &PackageEntry,
) -> Vec<AppOauthClient> {
    let keys: BTreeSet<&str> = a
        .connect
        .iter()
        .filter_map(|c| match c {
            Connect::Oauth2(o) => Some(o.client.as_str()),
            _ => None,
        })
        .collect();
    let redirect_uri = format!(
        "{}/v1/oauth/callback",
        state.config.external_url.trim_end_matches('/')
    );
    snap.oauth_clients
        .iter()
        .filter(|c| c.package_id == p.package_id && keys.contains(c.client_key.as_str()))
        .map(|c| AppOauthClient {
            client_key: c.client_key.clone(),
            fields: c
                .fields
                .iter()
                .map(|f| OauthClientField {
                    name: f.name.clone(),
                    label: f.label.clone(),
                    secret: f.secret,
                    default: f.default.clone(),
                })
                .collect(),
            setup_note: c.setup_note.clone(),
            redirect_uri: redirect_uri.clone(),
            used_by_methods: super::setup::used_by_methods(a, &c.client_key),
        })
        .collect()
}

pub async fn detail(
    state: &AppState,
    snap: &Snapshot,
    a: &AppEntry,
    p: &PackageEntry,
    av: &Avail,
) -> AppDetail {
    let sm = summary(state, a, p, av).await;
    AppDetail {
        app_id: sm.app_id,
        package_id: sm.package_id,
        package_version: sm.package_version,
        name: sm.name,
        description: sm.description,
        category: sm.category,
        available: sm.available,
        connection_count: sm.connection_count,
        has_dark_icon: sm.has_dark_icon,
        app_restrictions: sm.app_restrictions,
        serves_library: sm.serves_library,
        family: sm.family,
        credential_free: sm.credential_free,
        send_only: sm.send_only,
        summary: sm.summary,
        first_prompt: a.about.first_prompt.clone(),
        api_docs: a.about.api_docs.clone(),
        connect_note: a.about.connect_note.as_ref().map(|n| ConnectNote {
            text: n.text.clone(),
            url: n.url.clone(),
        }),
        label_hint: a.about.label_hint.clone(),
        connect: a.connect.iter().map(method).collect(),
        tools: described_tools(state, a).await,
        roles: a
            .roles
            .iter()
            .map(|r| AppRole {
                id: r.id.clone(),
                name: r.name.clone(),
                description: r.description.clone(),
                tools: r.tools.clone(),
            })
            .collect(),
        hosts: snap
            .hosts
            .iter()
            .filter(|h| h.app_id == a.app_id)
            .map(|h| HostInfo {
                host: h.host.clone(),
                path_prefix: h.path_prefix.clone(),
                claim_status: match h.claim_status {
                    ClaimStatus::Active => "active",
                    ClaimStatus::Lost => "lost",
                }
                .to_owned(),
            })
            .collect(),
        agent_instructions: a.agent.as_ref().and_then(|g| non_empty(&g.instructions)),
        credentials: a
            .credentials
            .iter()
            .map(|c| CredentialInfo {
                name: c.name.clone(),
                optional: c.optional,
            })
            .collect(),
        metadata: a.metadata.iter().map(|m| m.name.clone()).collect(),
        oauth_clients: oauth_clients(state, snap, a, p),
        instances: a.instances.as_ref().map(|i| AppInstances {
            label: i.label.clone(),
            default_host: i.default_host.clone(),
        }),
    }
}

#[cfg(test)]
mod route_words_tests {
    use super::*;

    fn tool(name: &str, routes: &[(&str, &str, &str)]) -> Tool {
        Tool {
            id: "t".into(),
            name: name.into(),
            description: None,
            group: "read".into(),
            wildcard: false,
            host: "h".into(),
            path: "/**".into(),
            methods: vec!["GET".into()],
            connect_methods: vec![],
            scopes: vec![],
            graphql: None,
            git: None,
            approval: None,
            default: "on".into(),
            fallback: false,
            routes: routes
                .iter()
                .map(|(id, summary, path)| ToolRouteInfo {
                    id: (*id).into(),
                    summary: (*summary).into(),
                    methods: vec!["GET".into()],
                    path: (*path).into(),
                })
                .collect(),
        }
    }

    #[test]
    fn family_words_read_the_path() {
        assert_eq!(
            family_words("/api/v4/projects/*/merge_requests/**"),
            "merge requests of a project"
        );
        assert_eq!(
            family_words("/api/v4/groups/*/-/search/**"),
            "search of a group"
        );
        assert_eq!(
            family_words("/api/v3/repos/*/*/actions/runs/**"),
            "actions runs of a repository"
        );
        assert_eq!(family_words("/api/v4/**"), "the whole API");
        assert_eq!(family_words("/**"), "the whole API");
    }

    #[test]
    fn a_route_without_a_card_says_what_it_does_and_a_card_title_stays() {
        let mut ops = HashMap::new();
        ops.insert("get_project".to_owned(), "One project".to_owned());
        let mut t = vec![tool(
            "Look up people",
            &[
                ("get_project", "Look up people", "/api/v4/projects/*"),
                (
                    "issues_project",
                    "Look up people",
                    "/api/v4/projects/*/issues/**",
                ),
                ("carded", "look up a user", "/api/v4/users/*"),
                ("plain", "Look up people", "/api/v4/users"),
            ],
        )];
        describe_routes("Acme", &mut t, &ops);
        let s: Vec<&str> = t[0].routes.iter().map(|r| r.summary.as_str()).collect();
        assert_eq!(
            s,
            [
                "One project",
                "Anything else Acme adds under issues of a project",
                "look up a user",
                "Look up people"
            ]
        );
    }
}
