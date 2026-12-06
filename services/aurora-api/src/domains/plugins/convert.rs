//! The conversion of grants and rules when a version changes an app's tool ids, and the
//! recompilation of role grants, at activation (07 §Conversion when a version changes tool ids,
//! §A role grant; P6-GL2-4A, C-1266, C-1267, SEC-202, SEC-203).
//!
//! `plan` reads (it is the advisory impact and the activation's input); `apply` writes inside the
//! activation transaction. The law itself is `aurora_policy::convert`; nothing here decides what
//! a tool is allowed, it only feeds the law and writes its answer.

use crate::domains::grants::compile::compile_connection_grant;
use crate::domains::grants::dto::GrantMode;
use aurora_core::ApiError;
use aurora_db::repo::grants::{self, AppGrantRow};
use aurora_db::repo::policy::{self, ToolRuleRow};
use aurora_db::repo::{approvals, connections, credentials, plugins};
use aurora_policy::convert::{
    Approval, Mapping, ToolInfo, compile_role, convert_custom, rewrite_block_rule_tools,
    valid_exceptions,
};
use aurora_registry::Manifest;
use aurora_registry::manifest::{App, ToolDefaultApproval, ToolItem};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantKind {
    /// A custom grant converted from old tool ids.
    Converted,
    /// A role grant recompiled; the role and its tools are the new version's.
    RoleRecompiled,
    /// A role grant whose role the version dropped: now custom, with the tools that still exist.
    RoleDropped,
}

#[derive(Debug, Clone)]
pub struct GrantPlan {
    pub row: AppGrantRow,
    pub kind: GrantKind,
    /// The mode written: `custom`, or `role`.
    pub mode: &'static str,
    pub role: Option<(String, String, bool)>,
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    /// What the derived rules say: `(allow, ask)` (a role's lists are compiled, others are the
    /// stored ones).
    pub eff: (Vec<String>, Vec<String>),
    /// New tools that ask where an old tool of theirs was Allowed.
    pub asking_more: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleKind {
    /// A block rule whose `tools` were rewritten to the new tools.
    BlockRewritten,
    /// An allow or ask rule that names old ids: matches nothing; listed.
    Inert,
    /// The same, and it also names an id that is a tool of the new version: switched off, because
    /// it would otherwise match that tool's whole new reach.
    InertDisabled,
}

#[derive(Debug, Clone)]
pub struct RulePlan {
    pub rule: ToolRuleRow,
    pub targets: Value,
    pub enabled: bool,
    pub kind: RuleKind,
    pub app_id: String,
}

/// The conversion of one app of the activated version.
#[derive(Debug, Clone, Default)]
pub struct AppPlan {
    pub app_id: String,
    /// The version's tool ids differ from the active version's.
    pub ids_changed: bool,
    /// The new version's tool ids and names, for the review's sentence.
    pub tool_names: BTreeMap<String, String>,
    pub grants: Vec<GrantPlan>,
    pub rules: Vec<RulePlan>,
    pub routes_added: i64,
    pub connection_ids: Vec<Uuid>,
    pub approvals_waiting: i64,
    /// Full grants that stay full but ask first under the new version: `(grant id, the new tools
    /// that ask where an old tool of theirs did not)`. Nothing is written for them; the review
    /// counts them with `grants_asking_more`.
    pub full_asking_more: Vec<(Uuid, Vec<String>)>,
}

impl AppPlan {
    #[must_use]
    pub fn grants_converted(&self) -> i64 {
        count(
            self.grants
                .iter()
                .filter(|g| g.kind != GrantKind::RoleRecompiled),
        )
    }
    #[must_use]
    pub fn rules_block_rewritten(&self) -> i64 {
        self.rules_counted(|k| k == RuleKind::BlockRewritten)
    }
    #[must_use]
    pub fn rules_inert(&self) -> i64 {
        self.rules_counted(|k| k != RuleKind::BlockRewritten)
    }
    /// Rules, not rows: a rule in the draft and the published generation is one rule.
    fn rules_counted(&self, kind: impl Fn(RuleKind) -> bool) -> i64 {
        let ids: BTreeSet<Uuid> = self
            .rules
            .iter()
            .filter(|r| kind(r.kind))
            .map(|r| r.rule.logical_id)
            .collect();
        count(ids.into_iter())
    }
    #[must_use]
    pub fn grants_asking_more(&self) -> i64 {
        count(self.grants.iter().filter(|g| !g.asking_more.is_empty()))
            + count(self.full_asking_more.iter().filter(|(_, t)| !t.is_empty()))
    }
    #[must_use]
    pub fn tools_converted(&self) -> i64 {
        self.grants
            .iter()
            .filter(|g| g.kind == GrantKind::Converted)
            .map(|g| i64::try_from(g.allow.len() + g.ask.len()).unwrap_or(i64::MAX))
            .sum()
    }
    #[must_use]
    pub fn asking_more_tools(&self) -> Vec<(String, String)> {
        let s: BTreeSet<&String> = self
            .grants
            .iter()
            .flat_map(|g| &g.asking_more)
            .chain(self.full_asking_more.iter().flat_map(|(_, t)| t))
            .collect();
        s.into_iter()
            .map(|id| {
                let name = self.tool_names.get(id).unwrap_or(id);
                (id.clone(), name.clone())
            })
            .collect()
    }
    /// Whether activating this version has something to convert or expire that an admin must see.
    #[must_use]
    pub fn needs_review(&self) -> bool {
        self.ids_changed
            && (self.grants_converted() > 0 || !self.rules.is_empty() || self.approvals_waiting > 0)
    }
}

fn count<T>(it: impl Iterator<Item = T>) -> i64 {
    i64::try_from(it.count()).unwrap_or(i64::MAX)
}

fn items(app: &App) -> Vec<(&ToolItem, bool)> {
    let mut out = Vec::new();
    if let Some(t) = &app.tools {
        for (write, g) in [(false, &t.read), (true, &t.write)] {
            if let Some(g) = g {
                out.extend(g.items.iter().map(|i| (i, write)));
            }
        }
    }
    out
}

fn infos(app: &App) -> Vec<ToolInfo> {
    items(app)
        .into_iter()
        .map(|(i, write)| ToolInfo {
            id: i.id.clone(),
            write,
            approval: match i.approval {
                Some(ToolDefaultApproval::Always) => Approval::Always,
                Some(ToolDefaultApproval::Ask) => Approval::Ask,
                None => Approval::None,
            },
        })
        .collect()
}

/// The tools a full grant of the new version asks about where an old tool that maps to them did
/// not ask: the full grant covers every tool but those `default: off`, and a tool with
/// `approval: ask` or `always` asks (09 §3.4). A tool no old tool maps to is new, not asking
/// more.
fn full_asking_more(new: &App, old: &App, mapping: &Mapping) -> Vec<String> {
    let old_asks: BTreeMap<&str, bool> = items(old)
        .into_iter()
        .map(|(i, _)| (i.id.as_str(), i.approval.is_some()))
        .collect();
    let mut out: Vec<String> = items(new)
        .into_iter()
        .filter(|(t, _)| t.default.is_none() && t.approval.is_some())
        .filter(|(t, _)| {
            mapping.get(&t.id).is_some_and(|olds| {
                olds.iter()
                    .any(|o| old_asks.get(o.as_str()).is_some_and(|asks| !asks))
            })
        })
        .map(|(t, _)| t.id.clone())
        .collect();
    out.sort_unstable();
    out
}

fn one_app(m: &Manifest, id: &str) -> Manifest {
    let mut m = m.clone();
    m.apps.retain(|a| a.about.id == id);
    m
}

/// The plan of one activation: for each app of `new`, what its version changes in the grants and
/// rules of the app's connections. `from` is the manifest of the active version it replaces
/// (`None` for a first activation: nothing to convert, role grants cannot exist yet).
pub async fn plan(
    conn: &mut PgConnection,
    package_id: &str,
    from_version: Option<&str>,
    new: &Manifest,
) -> Result<Vec<AppPlan>, ApiError> {
    let Some(from_version) = from_version else {
        return Ok(Vec::new());
    };
    let old: Option<Manifest> = plugins::manifest_of_version(&mut *conn, package_id, from_version)
        .await?
        .and_then(|v| serde_json::from_value(v).ok());
    let Some(old) = old else {
        return Ok(Vec::new());
    };
    let app_ids: Vec<String> = new.apps.iter().map(|a| a.about.id.clone()).collect();
    if app_ids.is_empty() {
        return Ok(Vec::new());
    }
    let all_grants = grants::for_apps(&mut *conn, &app_ids).await?;
    let conns = connections::ids_of_apps(&mut *conn, &app_ids).await?;
    let mut rules: Option<Vec<ToolRuleRow>> = None;
    let mut plans = Vec::new();
    for a in &new.apps {
        let Some(oa) = old.apps.iter().find(|o| o.about.id == a.about.id) else {
            continue;
        };
        let new_infos = infos(a);
        let new_ids: BTreeSet<&str> = new_infos.iter().map(|t| t.id.as_str()).collect();
        let old_ids: BTreeSet<String> = items(oa).iter().map(|(i, _)| i.id.clone()).collect();
        let ids_changed =
            new_ids.len() != old_ids.len() || new_ids.iter().any(|i| !old_ids.contains(*i));
        let mut plan = AppPlan {
            app_id: a.about.id.clone(),
            ids_changed,
            tool_names: items(a)
                .into_iter()
                .map(|(i, _)| (i.id.clone(), i.name.clone()))
                .collect(),
            connection_ids: conns
                .iter()
                .filter(|(_, app)| app == &a.about.id)
                .map(|(id, _)| *id)
                .collect(),
            ..AppPlan::default()
        };
        let mapping: Mapping = if ids_changed {
            aurora_registry::diff::old_tools_of(
                &one_app(new, &a.about.id),
                &one_app(&old, &a.about.id),
            )
        } else {
            Mapping::new()
        };
        for g in all_grants.iter().filter(|g| g.app_id == a.about.id) {
            match g.mode.as_str() {
                "custom" if ids_changed => {
                    let (allow, ask) =
                        convert_custom(&g.allow_tools, &g.ask_tools, &mapping, &new_infos);
                    if allow == g.allow_tools && ask == g.ask_tools {
                        continue;
                    }
                    let asking_more = ask
                        .iter()
                        .filter(|t| {
                            mapping.get(*t).is_some_and(|olds| {
                                olds.iter()
                                    .any(|o| g.allow_tools.contains(o) && !g.ask_tools.contains(o))
                            })
                        })
                        .cloned()
                        .collect();
                    plan.grants.push(GrantPlan {
                        row: g.clone(),
                        kind: GrantKind::Converted,
                        mode: "custom",
                        role: None,
                        eff: (allow.clone(), ask.clone()),
                        allow,
                        ask,
                        asking_more,
                    });
                }
                "full" if ids_changed => {
                    let more = full_asking_more(a, oa, &mapping);
                    if !more.is_empty() {
                        plan.full_asking_more.push((g.id, more));
                    }
                }
                "role" => {
                    let ask_changes = g.ask_changes.unwrap_or(true);
                    let current = g
                        .role_id
                        .as_deref()
                        .and_then(|id| a.roles.iter().find(|r| r.id == id));
                    if let Some(r) = current {
                        let exceptions = valid_exceptions(&r.tools, &g.allow_tools, &new_infos);
                        plan.grants.push(GrantPlan {
                            row: g.clone(),
                            kind: GrantKind::RoleRecompiled,
                            mode: "role",
                            role: Some((r.id.clone(), r.name.clone(), ask_changes)),
                            eff: compile_role(&r.tools, ask_changes, &exceptions, &new_infos),
                            allow: exceptions,
                            ask: Vec::new(),
                            asking_more: Vec::new(),
                        });
                    } else {
                        // The role is gone: a custom grant of the old role's tools that still
                        // exist, as it compiled (never more).
                        let old_tools = g
                            .role_id
                            .as_deref()
                            .and_then(|id| oa.roles.iter().find(|r| r.id == id))
                            .map(|r| r.tools.clone())
                            .unwrap_or_default();
                        let exc = valid_exceptions(&old_tools, &g.allow_tools, &new_infos);
                        let (allow, ask) = compile_role(&old_tools, ask_changes, &exc, &new_infos);
                        plan.grants.push(GrantPlan {
                            row: g.clone(),
                            kind: GrantKind::RoleDropped,
                            mode: "custom",
                            role: None,
                            eff: (allow.clone(), ask.clone()),
                            allow,
                            ask,
                            asking_more: Vec::new(),
                        });
                    }
                }
                _ => {}
            }
        }
        if ids_changed {
            if rules.is_none() {
                rules = Some(policy::rules_with_tools(&mut *conn).await?);
            }
            plan.rules = rule_plans(
                rules.as_deref().unwrap_or_default(),
                &a.about.id,
                &plan.connection_ids,
                &mapping,
            );
            // Routes of a new tool that no old tool had: they come with the tool.
            let old_set: BTreeSet<&str> = old_ids.iter().map(String::as_str).collect();
            plan.routes_added = items(a)
                .iter()
                .filter(|(t, _)| mapping.get(&t.id).is_some_and(|o| !o.is_empty()))
                .flat_map(|(t, _)| t.routes_effective())
                .filter(|r| !old_set.contains(r.id()))
                .count()
                .try_into()
                .unwrap_or(i64::MAX);
            plan.approvals_waiting =
                approvals::count_waiting(&mut *conn, &plan.connection_ids).await?;
        }
        plans.push(plan);
    }
    Ok(plans)
}

/// The tools a target of one of the app's rules names, when the target is about the app.
fn target_tools<'a>(t: &'a Value, app_id: &str, conns: &[Uuid]) -> Option<Vec<&'a str>> {
    let about = match t.get("type").and_then(Value::as_str)? {
        "app" | "app_connections" => t.get("app_id").and_then(Value::as_str) == Some(app_id),
        "connection" => t
            .get("id")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .is_some_and(|id| conns.contains(&id)),
        _ => false,
    };
    if !about {
        return None;
    }
    let tools = t.get("tools")?.as_array()?;
    (!tools.is_empty()).then(|| tools.iter().filter_map(Value::as_str).collect())
}

fn rule_plans(
    rules: &[ToolRuleRow],
    app_id: &str,
    conns: &[Uuid],
    mapping: &Mapping,
) -> Vec<RulePlan> {
    let old_named = |tools: &[&str]| {
        tools
            .iter()
            .any(|t| mapping.values().any(|o| o.contains(*t)))
    };
    let mut out = Vec::new();
    for r in rules {
        let Some(list) = r.targets.as_array() else {
            continue;
        };
        let mut targets = list.clone();
        let (mut touched, mut enabled, mut kind) = (false, r.enabled, None);
        for t in &mut targets {
            let Some(names) = target_tools(t, app_id, conns) else {
                continue;
            };
            if !old_named(&names) {
                continue;
            }
            let names: Vec<String> = names.into_iter().map(str::to_owned).collect();
            if r.action == "block" {
                let rewritten = rewrite_block_rule_tools(&names, mapping);
                // An empty list would mean every tool: the rule keeps the ids it had, which match
                // nothing, rather than turn into a block of everything.
                if !rewritten.is_empty() && rewritten != names {
                    t["tools"] = json!(rewritten);
                    touched = true;
                    kind = Some(RuleKind::BlockRewritten);
                }
            } else {
                // Not converted. An id that is also a tool of the new version would match that
                // tool's whole reach, so the rule is switched off; anything else matches nothing.
                let covers_new = names.iter().any(|n| {
                    mapping
                        .get(n)
                        .is_some_and(|olds| !olds.iter().all(|o| names.contains(o)))
                        || mapping.get(n).is_some_and(|olds| olds.is_empty())
                });
                touched = true;
                if covers_new {
                    enabled = false;
                    kind = Some(RuleKind::InertDisabled);
                } else if kind != Some(RuleKind::InertDisabled) {
                    kind = Some(RuleKind::Inert);
                }
            }
        }
        if let (true, Some(kind)) = (touched, kind) {
            out.push(RulePlan {
                rule: r.clone(),
                targets: Value::Array(targets),
                enabled,
                kind,
                app_id: app_id.to_owned(),
            });
        }
    }
    out
}

/// A grant or rule written by the conversion, for its audit row.
pub struct Changed {
    pub org_id: Uuid,
    pub workspace_id: Option<Uuid>,
    pub agent_id: Option<Uuid>,
    pub grant_id: Option<Uuid>,
    pub rule_id: Option<Uuid>,
    pub connection_id: Option<Uuid>,
    pub app_id: String,
    pub from: String,
    pub to: String,
    pub tools: usize,
    pub kind: &'static str,
}

/// Write the plans inside the activation transaction: grants rewritten and recompiled, rules
/// rewritten, waiting approvals expired. Every write is the activation's: a failure rolls all of
/// it back.
pub async fn apply(conn: &mut PgConnection, plans: &[AppPlan]) -> Result<Vec<Changed>, ApiError> {
    let mut out = Vec::new();
    let mut by_scope: BTreeMap<(&str, Uuid), ()> = BTreeMap::new();
    for p in plans {
        for g in &p.grants {
            let row = &g.row;
            let role = g.role.as_ref().map(|(id, _, ask)| (id.as_str(), *ask));
            if !grants::rewrite_connection_grant(&mut *conn, row.id, g.mode, role, &g.allow, &g.ask)
                .await?
            {
                continue;
            }
            let (cmode, role_name) = match &g.role {
                Some((_, name, _)) => (GrantMode::Role, Some(name.as_str())),
                None => (GrantMode::Custom, None),
            };
            let (eff_allow, eff_ask) = (g.eff.0.clone(), g.eff.1.clone());
            let timeout = if eff_ask.is_empty() {
                None
            } else {
                row.ask_timeout_secs
            };
            compile_connection_grant(
                &mut *conn,
                row.org_id,
                row.workspace_id,
                row.id,
                row.agent_id,
                row.connection_id,
                &row.label,
                cmode,
                &eff_allow,
                &eff_ask,
                timeout,
                role_name,
            )
            .await?;
            credentials::notify_gateway_invalidate(&mut *conn, "agent", row.agent_id).await?;
            if g.kind != GrantKind::RoleRecompiled {
                out.push(Changed {
                    org_id: row.org_id,
                    workspace_id: Some(row.workspace_id),
                    agent_id: Some(row.agent_id),
                    grant_id: Some(row.id),
                    rule_id: None,
                    connection_id: Some(row.connection_id),
                    app_id: row.app_id.clone(),
                    from: row.mode.clone(),
                    to: "custom".to_owned(),
                    tools: g.allow.len() + g.ask.len(),
                    kind: "grant",
                });
            }
        }
        for r in &p.rules {
            policy::rewrite_rule(&mut *conn, &r.rule, &r.targets, r.enabled).await?;
            match r.rule.workspace_id {
                Some(w) => by_scope.insert(("workspace", w), ()),
                None => by_scope.insert(("org", r.rule.org_id), ()),
            };
            out.push(Changed {
                org_id: r.rule.org_id,
                workspace_id: r.rule.workspace_id,
                agent_id: None,
                grant_id: None,
                rule_id: Some(r.rule.id),
                connection_id: None,
                app_id: r.app_id.clone(),
                from: r.rule.action.clone(),
                to: match r.kind {
                    RuleKind::BlockRewritten => "block_rewritten",
                    RuleKind::Inert => "inert",
                    RuleKind::InertDisabled => "inert_disabled",
                }
                .to_owned(),
                tools: 0,
                kind: "rule",
            });
        }
        if p.ids_changed && !p.connection_ids.is_empty() {
            let ended = approvals::expire_for_app_update(&mut *conn, &p.connection_ids).await?;
            crate::domains::approvals::resume::notify_ended(&mut *conn, &ended, "app_updated")
                .await?;
        }
    }
    for (scope, id) in by_scope.keys() {
        credentials::notify_gateway_invalidate(&mut *conn, scope, *id).await?;
    }
    Ok(out)
}
