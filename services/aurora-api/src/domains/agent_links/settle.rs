//! (P6-XORG-1, D-543, D-549) Settling the links across organizations after something they
//! depend on moved: an organization's switch or partner list, its governance gate, its
//! governance document (and so its reach), the instance's ceiling. For each link with an agent
//! in a changed organization it
//!
//! * recomputes whether the link is paused (`cross_org::pause_of`, the same pure decision the
//!   task checks and the views use) and records it in `agent_links.paused_reason`, with one
//!   `agent_link.pause` or `agent_link.resume` audit row in **each** organization's log per
//!   transition;
//! * while it is paused, ends the link's live tasks (queued, open, waiting) with the platform's
//!   close line, which is their one report. New tasks need no sweep: every open and every wake
//!   checks live and refuses.
//!
//! Idempotent: a link that is in the state it should be in, with no live task, writes nothing.
//! Runs after the change commits (a failure is logged and the 60 s sweep repeats it), one link
//! per transaction, in the order the rest of the platform locks in: the link's task
//! conversations, the link, its tasks.

use crate::app::AppState;
use crate::audit::AuditActor;
use crate::domains::peer_tasks::cross_org::{self as xorg, Stop};
use crate::domains::peer_tasks::service::{self as peers, Close};
use aurora_core::ApiError;
use aurora_db::repo::agent_links::{self as links, flows};
use aurora_db::repo::cross_org as repo;
use aurora_db::repo::{agents, peer_tasks};
use aurora_db::{DbError, PgPool};
use serde_json::json;
use uuid::Uuid;

/// The text of a pause for people: "Paused: <Org> no longer allows links with other
/// organizations" and its two siblings. `org` is the organization whose setting or rule it is.
pub fn pause_line(reason: &str, org: &str, other: &str) -> String {
    match reason {
        "not_partner" => format!("Paused: {org} no longer allows links with {other}"),
        "governance_gate" => format!(
            "Paused: {org} requires the model governance of a sending organization to be at \
             least as strict as its own, and it is not"
        ),
        _ => format!("Paused: {org} no longer allows links with other organizations"),
    }
}

/// Settle the cross-organization links of `orgs` (all of them with `None`). Returns how many
/// tasks it ended.
pub async fn settle(pool: &PgPool, orgs: Option<&[Uuid]>) -> Result<usize, ApiError> {
    let mut conn = pool.acquire().await.map_err(DbError::from)?;
    let rows = repo::links_touching(&mut conn, orgs).await?;
    drop(conn);
    let mut ended = 0;
    for r in rows {
        ended += settle_link(pool, r.link_id).await?;
    }
    Ok(ended)
}

/// [`settle`] that never fails its caller: the change that triggered it is committed already,
/// and the sweep repeats whatever this could not do.
pub async fn settle_logged(pool: &PgPool, orgs: Option<&[Uuid]>) {
    if let Err(e) = settle(pool, orgs).await {
        tracing::warn!(error = %e.message(), "settling cross-organization links failed; the sweep retries");
    }
}

/// [`settle_logged`] for an application state.
pub async fn settle_state(s: &AppState, orgs: &[Uuid]) {
    settle_logged(&s.pool, Some(orgs)).await;
}

async fn settle_link(pool: &PgPool, link_id: Uuid) -> Result<usize, ApiError> {
    let mut tx = pool.begin().await.map_err(DbError::from)?;
    // The task conversations the closes below write into come before the link.
    peers::lock_link_origins(&mut tx, link_id).await?;
    let Some(link) = links::get_for_update(&mut tx, link_id).await? else {
        return Ok(0);
    };
    let (Some(a), Some(b)) = (
        agents::get(&mut *tx, link.agent_a_id).await?,
        agents::get(&mut *tx, link.agent_b_id).await?,
    ) else {
        return Ok(0);
    };
    if !xorg::is_cross(&a, &b) {
        return Ok(0);
    }
    let facts = repo::load(&mut tx, &[a.org_id, b.org_id], true).await?;
    let (Some(fa), Some(fb)) = (facts.get(&a.org_id), facts.get(&b.org_id)) else {
        return Ok(0);
    };
    let (ab, ba) = flows(&link.direction);
    let pause = repo::pause_of(fa, fb, ab, ba);
    let reason = pause.map(|p| p.reason);
    if repo::set_paused(&mut tx, link.id, reason).await? {
        let (action, extra) = match pause {
            Some(p) => {
                let name = facts
                    .get(&p.org)
                    .map(|f| f.name.clone())
                    .unwrap_or_default();
                (
                    "agent_link.pause",
                    json!({"link_id": link.id, "reason": p.reason, "paused_by": name}),
                )
            }
            None => ("agent_link.resume", json!({"link_id": link.id})),
        };
        xorg::audit_both(
            &mut tx,
            action,
            AuditActor::system("cross-org-links"),
            ("agent_link", link.id),
            (&a, &b),
            extra,
        )
        .await?;
    }
    let mut ended = 0;
    if let Some(p) = pause {
        let stop = if p.reason == "governance_gate" {
            Stop::Governance
        } else {
            Stop::Organizations
        };
        for id in repo::live_task_ids(&mut tx, link.id).await? {
            let Some(task) = peer_tasks::get(&mut *tx, id).await? else {
                continue;
            };
            let how = Close::Cancelled(Some(stop.close_reason()));
            if peers::close_with_promotion(&mut tx, &task, &how)
                .await?
                .is_some()
            {
                ended += 1;
            }
        }
    }
    tx.commit().await.map_err(DbError::from)?;
    Ok(ended)
}
