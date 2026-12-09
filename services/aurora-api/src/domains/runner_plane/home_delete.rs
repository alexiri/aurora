//! The result of a `home.delete` order (P6-LIM-8, D-593, C-1277, SEC-206).
//!
//! A removal happens only on the API's explicit order (`work.rs` arm 3b); this is where the
//! runner's answer is applied. `deleted` and `absent` end the order in ONE transaction with the
//! critical audit row `agent.home_deleted` (`audit::commit_critical`): if the row cannot be
//! written the bookkeeping does not happen, the report is not acknowledged and the runner sends it
//! again (fail closed).

use super::work;
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use aurora_core::{ApiError, limits};
use aurora_db::DbError;
use aurora_db::repo::{home_retention as repo, runners::RunnerRow};
use aurora_protocol::runner::{
    HomeDeleteOutcome, HomeDeleteResult, Report, ReportResult, ReportStatus,
};
use std::time::Duration;

/// How long after a `container_present` refusal (a Pod may be terminating) or a `pending` answer
/// the order is tried again.
pub const RETRY_AFTER: Duration = Duration::from_secs(60);

fn answer(r: &Report, status: ReportStatus, detail: Option<&str>) -> ReportResult {
    ReportResult {
        report_id: r.report_id,
        status,
        detail: detail.map(str::to_owned),
    }
}

/// Apply `res`, reported by `runner`. A result whose order is not the sandbox's current claim, or
/// not held by this runner, changes nothing (`fenced`).
pub async fn apply(
    s: &AppState,
    runner: &RunnerRow,
    r: &Report,
    res: &HomeDeleteResult,
) -> Result<ReportResult, ApiError> {
    let mut tx = audit::begin(s).await?;
    let Some(order) = repo::lock_order(&mut tx, r.sandbox_id, res.order_id, runner.id).await?
    else {
        return Ok(answer(r, ReportStatus::Fenced, Some("stale_order")));
    };
    match res.outcome {
        HomeDeleteOutcome::Deleted | HomeDeleteOutcome::Absent => {
            let retention = i32::try_from(s.ops().hosted.home_idle_retention_days).ok();
            let idle = order.reason == "idle";
            // Parked approvals end with their notices (the repository's own call then finds none).
            crate::domains::approvals::resume::end_parked(
                &mut tx,
                aurora_db::repo::approvals::Scope::Agent(order.agent_id),
                "home_deleted",
            )
            .await?;
            repo::record_deleted(&mut tx, &order, idle.then_some(retention).flatten()).await?;
            repo::forget_home_state(&mut tx, order.agent_id, order.sandbox_id).await?;
            tracing::info!(
                sandbox_id = %order.sandbox_id, home = %order.home_ref,
                outcome = ?res.outcome, reason = %order.reason, "agent home removed"
            );
            let ev = AuditEvent::new(
                AuditActor::system("home-retention"),
                "agent.home_deleted",
                Outcome::Success,
            )
            .org(order.org_id)
            .workspace(order.workspace_id)
            .target("agent", order.agent_id)
            .metadata(serde_json::json!({
                "reason": order.reason,
                "idle_since": order.idle_since,
                "retention_days": idle.then_some(retention).flatten(),
                "requested_by": order.requested_by,
                "home_ref": order.home_ref,
                "runner_id": runner.id,
                "outcome": match res.outcome {
                    HomeDeleteOutcome::Absent => "absent",
                    _ => "deleted",
                },
            }));
            // The row and the bookkeeping commit together, or neither does.
            audit::commit_critical(tx, &ev).await?;
            super::service::notify_work(s, "home_deleted").await;
            Ok(answer(r, ReportStatus::Applied, None))
        }
        HomeDeleteOutcome::Pending => {
            // The delete may already have been issued (Kubernetes answers `pending` after it
            // issued the delete; a backend error can follow a successful one): the claim stays.
            repo::defer_claim(&mut tx, order.sandbox_id, RETRY_AFTER.as_secs_f64()).await?;
            commit(tx).await?;
            Ok(answer(r, ReportStatus::Applied, None))
        }
        HomeDeleteOutcome::Refused => {
            let code = res.code.as_deref().unwrap_or("refused");
            let retry = code == "container_present"
                && order.refusals + 1 < limits::HOME_DELETE_REFUSAL_RETRIES;
            if retry {
                repo::release_claim(
                    &mut tx,
                    order.sandbox_id,
                    work::STOP_LEASE_SECS.max(RETRY_AFTER.as_secs_f64()),
                    true,
                )
                .await?;
            } else {
                repo::record_failure(&mut tx, order.sandbox_id, code).await?;
                tracing::warn!(
                    sandbox_id = %order.sandbox_id, code, detail = ?res.detail,
                    "agent home removal refused"
                );
            }
            commit(tx).await?;
            Ok(answer(r, ReportStatus::Applied, None))
        }
    }
}

async fn commit(tx: audit::Tx) -> Result<(), ApiError> {
    tx.commit().await.map_err(DbError::from)?;
    Ok(())
}
