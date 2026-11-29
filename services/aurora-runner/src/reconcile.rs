//! Reconcile and orphan reaping (`11 §Reconcile and orphan reaping`).
//!
//! All API calls happen before anything is destroyed, so any API error aborts the
//! pass with zero destruction.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use aurora_config::OrphanReap;
use aurora_protocol::runner::{DesiredState, SandboxAssignment, StrayObject, StraysRequest};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::api::{ApiClient, ApiError};
use crate::backend::{Backend, BackendError, ManagedObject, ObjectKind};
use crate::executor::Executor;

#[derive(Debug, thiserror::Error)]
pub enum ReconcileError {
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Backend(#[from] BackendError),
}

pub struct ReconcileCtx<'a> {
    pub runner_id: Uuid,
    /// First 16 hex of `sha256(token)`.
    pub installation: &'a str,
    pub mode: OrphanReap,
    pub grace: Duration,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReconcileOutcome {
    pub destroyed: Vec<String>,
    /// Objects that `log_only` mode left alone.
    pub would_destroy: Vec<String>,
    /// This runner's objects whose installation label was updated to the current token's.
    pub adopted: Vec<String>,
    pub strays: usize,
}

/// Whether an object labelled by another installation is provably this runner's own: its
/// sandbox is one the API assigns to this runner, and a home carries the assignment's
/// `home_ref` as its name, a container this runner's id as its label. Anything else (secrets
/// included) is never relabelled.
fn is_own(o: &ManagedObject, runner: &str, a: &SandboxAssignment) -> bool {
    match o.kind {
        ObjectKind::Home => o.reference == a.home_ref,
        ObjectKind::Container => o.runner.as_deref() == Some(runner),
        ObjectKind::Secret => false,
    }
}

/// After a token change this runner's objects still carry the old token's hash, which would hide
/// them from the cleanup below. `runner_id` survives a rotation, so the API's expected set is
/// enough to recognise them: relabel those, and update `objects` to match. A failure leaves that
/// object as it was and never aborts the pass. Relabelling destroys nothing, so `log_only` does
/// it too.
async fn adopt(
    backend: &dyn Backend,
    exec: &Executor,
    ctx: &ReconcileCtx<'_>,
    expected: &HashMap<Uuid, SandboxAssignment>,
    objects: &mut [ManagedObject],
) -> Vec<String> {
    let runner = ctx.runner_id.to_string();
    let mut adopted = Vec::new();
    for o in objects {
        let Some(old) = o.installation.clone().filter(|i| i != ctx.installation) else {
            continue;
        };
        let Some(a) = o.sandbox_id.and_then(|s| expected.get(&s)) else {
            continue;
        };
        if !is_own(o, &runner, a) {
            continue;
        }
        match backend.set_installation(o, ctx.installation).await {
            Ok(true) => {
                tracing::info!(
                    object = %o.reference,
                    sandbox_id = %a.sandbox_id,
                    from = %old,
                    to = %ctx.installation,
                    "adopted this runner's object: installation label updated to the current token's"
                );
                o.installation = Some(ctx.installation.to_owned());
                adopted.push(o.reference.clone());
                // Start-up counted only containers with the current label. A superseded boot is
                // about to be destroyed and a busy sandbox is the executor's to count.
                let current_boot =
                    a.boot_id.is_none() || o.boot_id.is_none_or(|b| a.boot_id == Some(b));
                if o.kind == ObjectKind::Container
                    && o.running
                    && a.desired == DesiredState::Running
                    && current_boot
                    && !exec.is_busy(a.sandbox_id)
                {
                    exec.seed_running([a.sandbox_id]);
                }
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(
                object = %o.reference,
                sandbox_id = %a.sandbox_id,
                error = %e,
                "cannot update this runner's installation label; the object stays untouched"
            ),
        }
    }
    adopted
}

pub async fn reconcile_once(
    api: &ApiClient,
    backend: &dyn Backend,
    exec: &Executor,
    ctx: &ReconcileCtx<'_>,
) -> Result<ReconcileOutcome, ReconcileError> {
    let runner = ctx.runner_id.to_string();
    let mut listed = backend.list_managed().await?;
    let expected: HashMap<Uuid, _> = api
        .list_sandboxes()
        .await?
        .into_iter()
        .map(|a| (a.sandbox_id, a))
        .collect();
    let adopted = adopt(backend, exec, ctx, &expected, &mut listed).await;
    let objects: Vec<ManagedObject> = listed
        .into_iter()
        // Objects of other installations are never touched.
        .filter(|o| o.installation.as_deref() == Some(ctx.installation))
        .collect();

    let start_timeout =
        chrono::Duration::from_std(exec.start_timeout()).unwrap_or(chrono::Duration::MAX);
    let mut doomed: Vec<(ManagedObject, &'static str)> = Vec::new();
    let mut strays: Vec<StrayObject> = Vec::new();
    let mut foreign: Vec<ManagedObject> = Vec::new();
    let mut homes: Vec<ManagedObject> = Vec::new();

    for o in objects {
        // A home holds the agent's files and outlives its assignment (a lost runner leaves the
        // sandbox with no runner), so neither its labels nor the assignments decide about it.
        if o.kind == ObjectKind::Home {
            homes.push(o);
            continue;
        }
        if o.runner.as_deref() != Some(runner.as_str()) {
            foreign.push(o);
            continue;
        }
        if o.sandbox_id.is_some_and(|s| exec.is_busy(s)) {
            continue;
        }
        match o.sandbox_id.and_then(|s| expected.get(&s)) {
            None => doomed.push((o, "sandbox unknown to control plane")),
            Some(a) if a.desired == DesiredState::Deleted => doomed.push((o, "sandbox deleted")),
            Some(a) if o.kind == ObjectKind::Container => match (a.boot_id, o.boot_id) {
                (Some(want), Some(have)) if want != have => doomed.push((o, "stale boot")),
                // A start that stopped between creating the container and opening its gate
                // leaves one that never runs and still takes a slot. Older than a start may
                // take, it is nobody's work (this replica's own is skipped above as busy).
                _ if o.gated && ctx.now.signed_duration_since(o.created_at) >= start_timeout => {
                    doomed.push((o, "left behind its scheduling gate"))
                }
                (None, _) if o.running => strays.push(StrayObject {
                    sandbox_id: o.sandbox_id,
                    boot_id: o.boot_id,
                    container_ref: o.reference.clone(),
                    created_at: o.created_at.to_rfc3339(),
                }),
                _ => {}
            },
            Some(_) => {}
        }
    }

    // Installation sweep: other runner labels (or none), and every home.
    let ids: Vec<Uuid> = foreign
        .iter()
        .chain(&homes)
        .filter_map(|o| o.sandbox_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let (known, existing) = if ids.is_empty() {
        (HashSet::new(), None)
    } else {
        let r = api.check_sandboxes(ids).await?;
        (
            r.known.into_iter().collect::<HashSet<_>>(),
            r.existing.map(|e| e.into_iter().collect::<HashSet<_>>()),
        )
    };
    for o in foreign {
        if !o.sandbox_id.is_some_and(|s| known.contains(&s)) {
            doomed.push((o, "orphan of this installation"));
        }
    }
    // A home goes only when no sandbox has its id, which is so once its agent is deleted. An
    // answer that does not say (an older API), or a home that names no sandbox, proves nothing.
    match &existing {
        Some(existing) => doomed.extend(
            homes
                .into_iter()
                .filter(|o| o.sandbox_id.is_some_and(|s| !existing.contains(&s)))
                .map(|o| (o, "agent deleted")),
        ),
        None if homes.iter().any(|o| o.sandbox_id.is_some()) => tracing::warn!(
            "the control plane did not say which sandboxes exist; no home volume is removed \
             (upgrade the API)"
        ),
        None => {}
    }

    let grace = chrono::Duration::from_std(ctx.grace).unwrap_or(chrono::Duration::MAX);
    let mut out = ReconcileOutcome {
        strays: strays.len(),
        adopted,
        ..Default::default()
    };
    for (o, why) in doomed {
        if ctx.now.signed_duration_since(o.created_at) < grace {
            continue;
        }
        match ctx.mode {
            OrphanReap::LogOnly => {
                tracing::warn!(object = %o.reference, why, "orphan found (log_only; not destroyed)");
                out.would_destroy.push(o.reference);
            }
            OrphanReap::Reap => match backend.destroy(&o).await {
                Ok(()) => {
                    tracing::info!(object = %o.reference, why, "orphan destroyed");
                    out.destroyed.push(o.reference);
                }
                Err(e) => {
                    tracing::error!(object = %o.reference, error = %e, "orphan destroy failed")
                }
            },
        }
    }
    if !strays.is_empty()
        && let Err(e) = api.strays(&StraysRequest { objects: strays }).await
    {
        tracing::warn!(error = %e, "stray report failed");
    }
    Ok(out)
}
