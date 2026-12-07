//! (P6-GL2-5, `docs/24 §3.6`) The import for an app whose tools are capabilities: only the
//! operations the gateway's matcher (the registry's, the same function) gives to a non-fallback
//! route, merged with the hand-kept overlay by method and path, and checked against the limits.
//! Nothing is cut silently: an oversize result fails with the counts.
use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use aurora_core::limits::{AGENT_OPERATIONS_FILE_MAX, AGENT_OPERATIONS_MAX};
use aurora_registry::app_folder::{OperationScope, operation_scope};
use aurora_registry::operations::{self, Operation as OOperation, OperationsFile};
use aurora_registry::snapshot::AppEntry;

use super::{Model, ops};

/// The part of the manifest's app the matcher reads.
pub(super) fn app_entry(manifest: &Path, app: &str) -> Result<AppEntry> {
    let yaml = std::fs::read_to_string(manifest)
        .with_context(|| format!("reading {}", manifest.display()))?;
    let m =
        aurora_registry::Manifest::parse(&yaml, super::super::cmds::CORE_VERSION).map_err(|v| {
            anyhow!(
                "manifest invalid: {}",
                v.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        })?;
    let a = m
        .apps
        .iter()
        .find(|a| a.about.id == app)
        .ok_or_else(|| anyhow!("the manifest has no app `{app}`"))?;
    Ok(AppEntry::for_matching(&m.package.id, a))
}

pub(super) fn read_overlay(path: &Path) -> Result<Vec<OOperation>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    operations::parse(&bytes)
        .map(|f| f.operations)
        .map_err(|e| anyhow!("overlay {}: {} ({})", path.display(), e.message(), e.code()))
}

/// `{name}` segments of a path template are one: two descriptions of the same endpoint name
/// the parameter differently.
fn key(o: &OOperation) -> (String, String) {
    let path = o
        .path
        .split('/')
        .map(|s| if s.starts_with('{') { "{}" } else { s })
        .collect::<Vec<_>>()
        .join("/");
    (o.method.clone(), path)
}

fn template_names(path: &str) -> Vec<&str> {
    path.split('/')
        .filter_map(|s| s.strip_prefix('{').and_then(|s| s.strip_suffix('}')))
        .collect()
}

/// The overlay's fields win over the generated ones, field by field.
fn overlay_onto(mut op: OOperation, ov: &OOperation) -> OOperation {
    op.id.clone_from(&ov.id);
    op.path.clone_from(&ov.path);
    if ov.host.is_some() {
        op.host.clone_from(&ov.host);
    }
    op.summary.clone_from(&ov.summary);
    if !ov.tags.is_empty() {
        op.tags.clone_from(&ov.tags);
    }
    let names = template_names(&ov.path);
    op.params
        .retain(|p| p.location != operations::ParamIn::Path || names.contains(&p.name.as_str()));
    // A field the overlay moves into the body is no longer a query parameter: a route that takes
    // a JSON body refuses the same member in the address.
    if let Some(b) = &ov.body {
        op.params.retain(|p| {
            p.location != operations::ParamIn::Query || !b.fields.iter().any(|f| f.name == p.name)
        });
    }
    for p in &ov.params {
        match op
            .params
            .iter_mut()
            .find(|q| q.name == p.name && q.location == p.location)
        {
            Some(q) => *q = p.clone(),
            None => op.params.push(p.clone()),
        }
    }
    if ov.body.is_some() {
        op.body.clone_from(&ov.body);
    }
    if ov.pagination.is_some() {
        op.pagination.clone_from(&ov.pagination);
    }
    if ov.items.is_some() {
        op.items.clone_from(&ov.items);
    }
    if ov.project.is_some() {
        op.project.clone_from(&ov.project);
    }
    if ov.route.is_some() {
        op.route.clone_from(&ov.route);
    }
    op
}

/// An operation whose route takes no body (`refuse_body`) documents none: the spec's body of that
/// endpoint would make `aurora-agent` send one, and the route would refuse it.
fn drop_unsent_body(app: &AppEntry, op: &mut OOperation, route: &str) {
    let takes_none = aurora_registry::identify::routes(app)
        .find(|r| r.id() == route)
        .and_then(|r| r.route)
        .and_then(|r| r.body_check.as_ref())
        .is_some_and(|b| b.refuse_body);
    if takes_none {
        op.body = None;
    }
}

/// A query parameter, header or body field the app's `refuse` names is never documented: the
/// gateway refuses every request that carries it, so an operation that listed it would fail.
fn drop_refused(app: &AppEntry, op: &mut OOperation) {
    let Some(r) = &app.refuse else {
        return;
    };
    let named = |list: &[String], n: &str| list.iter().any(|x| x.eq_ignore_ascii_case(n));
    op.params.retain(|p| match p.location {
        operations::ParamIn::Query => !named(&r.request_params, &p.name),
        operations::ParamIn::Header => !named(&r.request_headers, &p.name),
        operations::ParamIn::Path => true,
    });
    if let Some(b) = &mut op.body {
        b.fields.retain(|f| !named(&r.request_params, &f.name));
    }
}

fn sort_key(o: &OOperation) -> (String, String, String) {
    (
        o.tags.first().cloned().unwrap_or_default(),
        o.path.clone(),
        o.method.clone(),
    )
}

pub(super) struct Scoped {
    pub text: String,
    pub notes: Vec<String>,
    pub generated: usize,
    pub total: usize,
}

pub(super) fn generate(m: &Model, app: &AppEntry, overlay: Vec<OOperation>) -> Result<Scoped> {
    let mut notes = Vec::new();
    let mut overlay: Vec<(OOperation, bool)> = overlay.into_iter().map(|o| (o, false)).collect();
    let reserved: BTreeSet<String> = overlay.iter().map(|(o, _)| o.id.clone()).collect();
    let mut used = reserved.clone();
    let mut out: Vec<OOperation> = Vec::new();
    let mut generated = 0usize;
    let mut skipped = [0usize; 3];
    for o in &m.ops {
        let mut own_notes = Vec::new();
        let Some(mut op) = ops::convert(o, &mut own_notes) else {
            // Not a plain path template: never in the index, whatever route would take it.
            continue;
        };
        op.tool = None;
        match operation_scope(app, &op) {
            OperationScope::Named { route, .. } => {
                drop_unsent_body(app, &mut op, &route);
                op.route = Some(route);
                notes.extend(own_notes);
            }
            OperationScope::Fallback => {
                skipped[0] += 1;
                continue;
            }
            OperationScope::Refused => {
                skipped[1] += 1;
                continue;
            }
            OperationScope::Unmatched => {
                skipped[2] += 1;
                continue;
            }
        }
        drop_refused(app, &mut op);
        if let Some((ov, hit)) = overlay.iter_mut().find(|(ov, _)| key(ov) == key(&op)) {
            *hit = true;
            out.push(overlay_onto(op, ov));
            continue;
        }
        let base = op.id.clone();
        let mut n = 2;
        while !used.insert(op.id.clone()) {
            op.id = format!("{base}_{n}");
            n += 1;
        }
        generated += 1;
        out.push(op);
    }
    notes.push(format!(
        "left out: {} reached only by a fallback tool, {} under a refused path, {} no route takes",
        skipped[0], skipped[1], skipped[2]
    ));
    for (ov, hit) in overlay {
        if hit {
            continue;
        }
        // An entry no generated operation matches is added (a typed write, a git route), if the
        // matcher agrees it is a named route and not a fallback or a refused path.
        let mut ov = ov;
        match operation_scope(app, &ov) {
            OperationScope::Named { route, .. } => {
                if ov.route.is_none() {
                    ov.route = Some(route);
                }
                ov.tool = None;
            }
            OperationScope::Fallback => bail!(
                "overlay entry `{}` ({} {}) is a request of a fallback tool (agent_operations_fallback)",
                ov.id,
                ov.method,
                ov.path
            ),
            OperationScope::Refused => bail!(
                "overlay entry `{}` ({} {}) is under a refused path (agent_operations_refused)",
                ov.id,
                ov.method,
                ov.path
            ),
            OperationScope::Unmatched => {
                if ov.route.is_none() {
                    bail!(
                        "overlay entry `{}` ({} {}) matches no route of the manifest and names none",
                        ov.id,
                        ov.method,
                        ov.path
                    );
                }
            }
        }
        out.push(ov);
    }
    out.sort_by_key(sort_key);
    let total = out.len();
    let file = OperationsFile {
        format: operations::FORMAT.to_owned(),
        operations: out,
    };
    let mut text = ops::render(&file, false);
    if text.len() > AGENT_OPERATIONS_FILE_MAX {
        text = ops::render(&file, true);
        notes.push("written compact (one line) to fit the size limit".into());
    }
    if total > AGENT_OPERATIONS_MAX || text.len() > AGENT_OPERATIONS_FILE_MAX {
        bail!(
            "operations.json would hold {total} operations ({generated} generated, {} from the overlay) in {} bytes; \
             the limits are {AGENT_OPERATIONS_MAX} operations and {AGENT_OPERATIONS_FILE_MAX} bytes. \
             Narrow what the families cover or shorten the overlay: nothing was written",
            total - generated,
            text.len()
        );
    }
    Ok(Scoped {
        text,
        notes,
        generated,
        total,
    })
}
