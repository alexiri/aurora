//! (FIX-334, D-556, C-1257) Process watches: the API's half of `process_watch`
//! (`docs/10-agents-conversations.md` §Processes and watches). A watch exists once the API has
//! recorded it `armed`: that row is what keeps the computer awake, what a `watch.fired` report
//! turns into a wake, and what a boot end or the expiry cancels with a notice. So arming is
//! synchronous and the supervisor tells the agent the watch is set only after this said yes.

use std::time::{Duration, Instant};

use aurora_core::{ApiError, limits};
use aurora_db::DbError;
use aurora_db::repo::conversations as convs;
use aurora_db::repo::hosted::{self, NewWatch, ProcessUpsert};
use aurora_db::repo::runners::RunnerRow;
use aurora_db::repo::{sandboxes, turns};
use aurora_protocol::common::Validate;
use aurora_protocol::runner::{WatchArmKind, WatchArmRequest, WatchArmResponse};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::app::AppState;

/// Armed watches one process may have (the supervisor holds the same bound).
const WATCHES_PER_PROCESS: i64 = 8;
/// Expired watches ended per pass.
const EXPIRY_BATCH: i64 = 100;
/// Longest an arm may take, and wait for any one lock: less than the runner's 30 s for the call.
const ARM_DEADLINE: Duration = Duration::from_secs(20);

/// `POST /v1/runner/watch-arms`. Everything that identifies the watch's owner comes from the
/// runner's own sandbox and the live turn of its current boot, never from the frame alone.
pub async fn arm(
    s: &AppState,
    runner: &RunnerRow,
    req: WatchArmRequest,
) -> Result<WatchArmResponse, ApiError> {
    req.validate()
        .map_err(|e| ApiError::invalid_request(e.to_string(), vec![]))?;
    let a = &req.arm;
    let invalid = |m: &str| ApiError::invalid_request(m, vec![]);
    let process_id =
        Uuid::parse_str(&a.process.process_id).map_err(|_| invalid("Invalid process id."))?;
    let (kind, pattern, silence) = match a.kind {
        WatchArmKind::Exit => ("exit", None, None),
        WatchArmKind::Pattern => ("output", a.pattern.as_deref(), None),
        WatchArmKind::Silence => (
            "silence",
            None,
            a.silence_secs.and_then(|n| i32::try_from(n).ok()),
        ),
        _ => return Err(invalid("Unknown watch kind.")),
    };

    let started = Instant::now();
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    // The runner stops waiting after 30 s and the supervisor then forgets the watch: nothing
    // is recorded after that.
    hosted::bound_waits(&mut tx, ARM_DEADLINE.as_millis() as u32).await?;
    // The sandbox is held until the watch is recorded: a boot cannot end in between and leave
    // an armed watch on a boot that is over, and the bounds below are counted by one arm at a
    // time. Lock order: sandbox, conversation, process.
    sandboxes::lock_for_arm(&mut tx, req.sandbox_id).await?;
    let sb = match sandboxes::get(&mut tx, req.sandbox_id).await? {
        Some(sb) if sb.runner_id == Some(runner.id) => sb,
        _ => return Err(ApiError::not_found("Unknown sandbox.")),
    };
    if sb.boot_id != Some(req.boot_id) || !matches!(sb.state.as_str(), "starting" | "running") {
        return Err(ApiError::conflict("fenced", "Sandbox boot is not current."));
    }
    let not_active = || {
        ApiError::conflict(
            "turn_not_active",
            "A watch can only be set by a running turn of this conversation.",
        )
    };
    let Some(turn) = turns::get(&mut *tx, a.turn_id).await? else {
        return Err(not_active());
    };
    if turn.agent_id != sb.agent_id || turn.conversation_id != a.conversation_id {
        return Err(not_active());
    }
    // The turn is read again under its conversation's lock, which a turn end also takes: a
    // turn that ends now does so after this watch is there to be seen.
    convs::lock(&mut tx, turn.conversation_id).await?;
    if !turns::get(&mut *tx, a.turn_id)
        .await?
        .is_some_and(|t| t.role == "turn" && matches!(t.status.as_str(), "dispatched" | "running"))
        || hosted::turn_boot(&mut tx, a.turn_id).await? != Some(req.boot_id)
    {
        return Err(not_active());
    }
    if aurora_db::repo::freeze::is_agent_frozen(&mut tx, sb.agent_id).await? {
        return Err(ApiError::conflict(
            "agent_frozen",
            "The agent is paused by an administrator.",
        ));
    }
    // (D-560) Process ids come from the sandbox: only so many rows are created for watching.
    let (new_row, watched) =
        hosted::watched_processes(&mut tx, req.sandbox_id, req.boot_id, process_id).await?;
    if new_row && watched >= limits::WATCHED_PROCESSES_PER_BOOT_MAX {
        return Err(ApiError::conflict(
            "watched_processes_limit",
            "Too many processes have been watched since this computer started. Watch one you \
             already watch.",
        ));
    }
    let command = a.process.command.as_deref().unwrap_or("");
    let name = a.process.name.as_deref().unwrap_or(command);
    let name = &name[..name.floor_char_boundary(120)];
    let mine = hosted::claim_watched_process(
        &mut tx,
        &ProcessUpsert {
            id: process_id,
            agent_id: sb.agent_id,
            sandbox_id: req.sandbox_id,
            boot_id: req.boot_id,
            name,
            command,
            status: a.process.state.as_str(),
            busy: a.process.busy.unwrap_or(false),
            exit_code: a.process.exit_code,
            tail: a.process.tail.as_deref(),
        },
    )
    .await?;
    if !mine {
        return Err(ApiError::conflict(
            "unknown_process",
            "This is not a process of this computer.",
        ));
    }
    let watch = NewWatch {
        id: a.watch_id,
        process_id,
        agent_id: sb.agent_id,
        conversation_id: turn.conversation_id,
        kind,
        pattern,
        silence_secs: silence,
    };
    match hosted::existing_watch(&mut tx, &watch).await? {
        // A repeated arm (a replayed frame) answers as the first did.
        Some(true) => {}
        Some(false) => {
            return Err(ApiError::conflict(
                "watch_exists",
                "This watch id is already used.",
            ));
        }
        None => {
            if hosted::armed_watches_of_process(&mut tx, process_id).await? >= WATCHES_PER_PROCESS {
                return Err(ApiError::conflict(
                    "watch_limit",
                    format!("A process may have at most {WATCHES_PER_PROCESS} watches."),
                ));
            }
            // (D-560) And so many per agent, however many processes they are spread over.
            if hosted::armed_watches_of_agent(&mut tx, sb.agent_id).await?
                >= limits::WATCHES_PER_AGENT_MAX
            {
                return Err(ApiError::conflict(
                    "watch_limit",
                    format!(
                        "You already have {} watches waiting, the most allowed. Wait for one to \
                         fire or stop a watched process.",
                        limits::WATCHES_PER_AGENT_MAX
                    ),
                ));
            }
            let ttl = s.ops().hosted.background_cap_secs.max(1) as f64;
            hosted::insert_watch(&mut tx, &watch, ttl).await?;
        }
    }
    if started.elapsed() >= ARM_DEADLINE {
        return Err(ApiError::conflict(
            "arm_timeout",
            "The platform was too slow to record the watch.",
        ));
    }
    tx.commit().await.map_err(DbError::from)?;
    Ok(WatchArmResponse {
        watch_id: a.watch_id,
    })
}

/// Due-work arm: armed watches past their expiry (`BACKGROUND_CAP`) end with a notice in the
/// arming conversation, as at a boot end.
pub async fn expire(conn: &mut PgConnection) -> Result<(), ApiError> {
    for (conversation, name) in hosted::expire_watches(conn, EXPIRY_BATCH).await? {
        let name = aurora_core::sanitize::one_line(&name, 120);
        aurora_db::repo::transcript::append_durable_event(
            conn,
            conversation,
            None,
            "notice",
            &json!({
                "code": "watch_expired",
                "text": format!("The watch on the process \"{name}\" expired; its watch was cancelled."),
            }),
        )
        .await?;
    }
    Ok(())
}
