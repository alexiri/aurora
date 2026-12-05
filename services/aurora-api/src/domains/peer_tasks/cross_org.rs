//! (P6-XORG-1, D-543, D-549, SEC-190) The checks of a task between agents of **two
//! organizations**, in one place. A task whose sender and receiver are in the same organization
//! never reaches this code (nothing here is read for it). Every path that opens or continues a
//! cross-organization task calls [`check`]: `message_agent` (before any approval is created),
//! the approval handler, `open_task`, a promoted queued task, every wake, and a message inside
//! a task.
//!
//! What must hold, all of it, at every one of those points:
//!
//! 1. the link exists, neither side blocks it, and its direction lets the sender hand tasks;
//! 2. `cross_org_allowed(sender's organization, receiver's organization)`: both organizations
//!    allow links with other organizations and each lists the other (or lists nobody);
//! 3. the link is not paused (`cross_org::pause_of`: the governance gate of every flow the link
//!    allows, so a link shown paused carries no task in either direction);
//! 4. the requester (the person speaking in the sending turn) has access **in their own right**
//!    to both workspaces. An organization role administers a workspace and never counts here.
//!
//! The organizations' rows are read `FOR SHARE`, so a setting change (which takes the row
//! `FOR NO KEY UPDATE` and then ends the open tasks) is ordered against this decision: the task
//! either sees the new setting or is among those the change ends. Lock order: these rows come
//! after every conversation, link, task and approval row the path holds.
//!
//! The texts name no setting of the other organization and carry no internal id (D-483).

use aurora_core::ApiError;
use aurora_db::authz;
use aurora_db::repo::agent_links::AgentLinkRow;
use aurora_db::repo::agents::AgentRow;
use aurora_db::repo::cross_org as repo;
use sqlx::PgConnection;
use uuid::Uuid;

/// Why a cross-organization task may not open or continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The link is gone, blocked on a side, or one-way against this sender.
    Link,
    /// The two organizations do not both allow it (any reason).
    Organizations,
    /// The receiving side's governance rule is not met.
    Governance,
    /// The requester cannot use both workspaces in their own right.
    Requester,
}

impl Stop {
    /// The refusal the sending agent reads when the task does not open.
    pub fn refusal(self) -> &'static str {
        match self {
            Self::Link => {
                "This link between agents of two organizations does not allow a task from you \
                 right now."
            }
            Self::Organizations => {
                "Links between agents of different organizations are not available between \
                 these two agents right now."
            }
            Self::Governance => {
                "A rule for links between organizations about model governance is not met, so \
                 this task cannot run."
            }
            Self::Requester => {
                "The person you are working for needs access to both agents' workspaces for a \
                 task across organizations, and no longer has it."
            }
        }
    }

    /// The fragment the close line of a running task carries ("Task to X was cancelled: ...").
    pub fn close_reason(self) -> &'static str {
        match self {
            Self::Link => "the link no longer allows this task",
            Self::Organizations => {
                "links between agents of different organizations are not available right now"
            }
            Self::Governance => {
                "a rule for links between organizations about model governance is not met"
            }
            Self::Requester => {
                "the person who asked no longer has access to both agents' workspaces"
            }
        }
    }
}

/// Is this pair a cross-organization one?
pub fn is_cross(from: &AgentRow, to: &AgentRow) -> bool {
    from.org_id != to.org_id
}

/// The one check. `None` = the task may open or continue (always so for two agents of one
/// organization). `requester` is the person the work is for; without one a cross-organization
/// task never runs.
pub async fn check(
    conn: &mut PgConnection,
    link: &AgentLinkRow,
    from: &AgentRow,
    to: &AgentRow,
    requester: Option<Uuid>,
) -> Result<Option<Stop>, ApiError> {
    if !is_cross(from, to) {
        return Ok(None);
    }
    if let Some(stop) = standing_stop(conn, link, from, to, true).await? {
        return Ok(Some(stop));
    }
    // 4. The person, in their own right, on both workspaces.
    let Some(user) = requester else {
        return Ok(Some(Stop::Requester));
    };
    for ws in [from.workspace_id, to.workspace_id] {
        if authz::own_access(&mut *conn, user, ws).await?.is_none() {
            return Ok(Some(Stop::Requester));
        }
    }
    Ok(None)
}

/// Conditions 1 to 3 for two agents of two organizations: everything that does not depend on a
/// person. `lock` reads the organizations `FOR SHARE`, as a decision that writes must; a listing
/// passes `false`.
pub async fn standing_stop(
    conn: &mut PgConnection,
    link: &AgentLinkRow,
    from: &AgentRow,
    to: &AgentRow,
    lock: bool,
) -> Result<Option<Stop>, ApiError> {
    // 1. The link and its consent state, on both sides.
    if link.policy_of(from.id).is_none_or(|p| p == "blocked")
        || link.policy_of(to.id).is_none_or(|p| p == "blocked")
        || link.other(from.id) != Some(to.id)
        || !link.allows(from.id)
    {
        return Ok(Some(Stop::Link));
    }
    // 2. + 3. The organizations (row-locked against a concurrent setting change), decided by the
    // one decision the link's views and the settle use (`pause_of`, over every flow the link
    // allows): a link shown paused carries no task in either direction, so a task the settle
    // would end at its next pass never opens (P6-XORG-1 security review).
    let facts = repo::load(conn, &[from.org_id, to.org_id], lock).await?;
    let (Some(f), Some(t)) = (facts.get(&from.org_id), facts.get(&to.org_id)) else {
        return Ok(Some(Stop::Organizations));
    };
    if !repo::allowed_between(f, t) {
        return Ok(Some(Stop::Organizations));
    }
    Ok(match repo::pause_of(f, t, true, link.allows(to.id)) {
        None => None,
        Some(p) if p.reason == "governance_gate" => Some(Stop::Governance),
        Some(_) => Some(Stop::Organizations),
    })
}

/// (P6-XORG-1) The audit rows of one step of a cross-organization task or link, one in **each**
/// organization's log (and in the workspace of that side): the other organization's **name** and
/// both agents' names, the ids of the task or link, never any text of the task. Nothing is
/// written for two agents of one organization. A failed write fails the step (no audit, no
/// change).
pub async fn audit_both(
    conn: &mut PgConnection,
    action: &str,
    actor: crate::audit::AuditActor,
    target: (&str, Uuid),
    sides: (&AgentRow, &AgentRow),
    extra: serde_json::Value,
) -> Result<(), ApiError> {
    let (from, to) = sides;
    if !is_cross(from, to) {
        return Ok(());
    }
    let names = [
        aurora_db::repo::orgs::name_of(&mut *conn, from.org_id)
            .await?
            .unwrap_or_default(),
        aurora_db::repo::orgs::name_of(&mut *conn, to.org_id)
            .await?
            .unwrap_or_default(),
    ];
    let label = |a: &AgentRow| super::service::agent_label(a);
    for (me, other, other_org) in [(from, to, &names[1]), (to, from, &names[0])] {
        let mut meta = serde_json::json!({
            "cross_organization": true,
            "other_organization": other_org,
            "agent": label(me), "other_agent": label(other),
            "agent_id": me.id, "other_agent_id": other.id,
            "from_agent_id": from.id, "to_agent_id": to.id,
        });
        if target.0 == "peer_task" {
            meta["side"] = serde_json::json!(if me.id == from.id {
                "sender"
            } else {
                "receiver"
            });
        }
        if let (Some(m), Some(e)) = (meta.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                m.insert(k.clone(), v.clone());
            }
        }
        let ev =
            crate::audit::AuditEvent::new(actor.clone(), action, crate::audit::Outcome::Success)
                .org(me.org_id)
                .workspace(me.workspace_id)
                .target(target.0, target.1)
                .metadata(meta);
        crate::audit::insert_tx(&mut *conn, &ev)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, %action, "cross-organization audit write failed");
                crate::audit::unavailable()
            })?;
    }
    Ok(())
}

/// The actor of a task step: the sending agent, working for a person.
pub fn agent_actor(from: &AgentRow) -> crate::audit::AuditActor {
    crate::audit::AuditActor {
        kind: "agent",
        id: Some(from.id),
        label: super::service::agent_label(from),
        source: "system",
        ip: None,
    }
}
