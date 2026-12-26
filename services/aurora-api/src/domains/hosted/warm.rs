//! `POST /agents/{agent}/sandbox/warm` (C-1289, D-608, SEC-217): a person is typing to an agent,
//! so its computer is started ahead of the message. Every limit answers like success: the caller
//! learns the computer's state from `GET …/sandbox` and nothing else from this call.

use crate::app::AppState;
use crate::http::ratelimit::Quota;
use aurora_core::{ApiError, limits};
use aurora_db::DbError;
use aurora_db::repo::agents::AgentRow;
use aurora_db::repo::{freeze, sandboxes};
use std::time::Duration;
use uuid::Uuid;

/// Records one keystroke of `user`, who can use `agent`. No audit row and no engagement stamp,
/// and never a computer for an agent that has none.
pub async fn keystroke(s: &AppState, user: Uuid, agent: &AgentRow) -> Result<(), ApiError> {
    let ops = s.ops();
    if !ops.hosted.warm_on_intent || agent.kind != "hosted" {
        return Ok(());
    }
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    if freeze::effective_of_agent(&mut tx, agent.id)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let calls = Quota {
        capacity: limits::WARM_CALLS_PER_PERSON_MINUTE,
        per: Duration::from_secs(60),
    };
    if s.rate_limiter
        .check_quota("warm_call", &user.to_string(), calls)
        .is_err()
    {
        return Ok(());
    }
    // The row is held: two people typing are served one after the other, so they make one start.
    let Some(computer) = sandboxes::warm_target(&mut tx, agent.id).await? else {
        return Ok(());
    };
    if computer.start_failures > 0 || computer.removal_ordered {
        return Ok(());
    }
    let mut asks_for_a_start = false;
    match computer.state.as_str() {
        "stopped" | "unprovisioned" | "stopping" => {
            if !computer.asked {
                let starts = Quota {
                    capacity: limits::WARM_STARTS_PER_AGENT_HOUR,
                    per: Duration::from_secs(3600),
                };
                if s.rate_limiter
                    .check_quota("warm_start", &agent.id.to_string(), starts)
                    .is_err()
                {
                    return Ok(());
                }
                asks_for_a_start = true;
            }
            sandboxes::set_warm_wake(&mut tx, computer.sandbox_id).await?;
        }
        "starting" | "running" => {
            sandboxes::refresh_warm_wake(
                &mut tx,
                computer.sandbox_id,
                ops.hosted.idle_stop_secs as f64,
            )
            .await?;
        }
        // `failed`: only a message or Retry tries again.
        _ => {}
    }
    tx.commit().await.map_err(DbError::from)?;
    if asks_for_a_start {
        crate::domains::runner_plane::service::notify_work(s, "warm_wake").await;
    }
    Ok(())
}
