//! The due-work engine for runners: arms 1-3 (docs/05 §The due-work engine).
//! No scheduler loop: the `POST /work` long-poll computes and claims work.

use super::boot::{self, BootInput};
use crate::app::AppState;
use crate::domains::hosted::dispatch;
use aurora_core::token::{self, TokenPrefix};
use aurora_core::{ApiError, limits};
use aurora_db::DbError;
use aurora_db::bus::{Channel, Listener};
use aurora_db::repo::sandbox_starts::FinishedStart;
use aurora_db::repo::{credentials, home_retention, runners::RunnerRow, sandboxes};
use aurora_protocol::runner::{
    Capacity, HomeDelete, RunnerCapabilities, SandboxStart, SandboxStop, StopReason, WorkItem,
    WorkItemBody, WorkResponse,
};
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

/// (FIX-025, D-158) The deadlines nest strictly: the runner gives up a start
/// `RUNNER_START_MARGIN_SECS` before the turn readiness deadline (so its specific reason arrives
/// first), and the API's start lease outlives the runner's bound by `START_LEASE_MARGIN_SECS`, so a
/// start the runner is still working on is never re-claimed (a re-claim mints a new boot and fences
/// the old boot's reports). `starting`/`held` progress reports renew the lease
/// (`sandboxes::renew_start_lease`).
pub const RUNNER_START_MARGIN_SECS: u64 = 30;
pub const START_LEASE_MARGIN_SECS: u64 = 60;

/// The runner's whole-start bound (`SandboxStart.start_timeout_secs`, C-580).
pub fn runner_start_bound_secs(ready_timeout_secs: u64) -> u32 {
    u32::try_from(
        ready_timeout_secs
            .saturating_sub(RUNNER_START_MARGIN_SECS)
            .max(30),
    )
    .unwrap_or(u32::MAX)
}

/// Lease on a claimed start (provision + boot) before it is re-driven: strictly longer than the
/// runner's own bound.
pub fn start_lease_secs(ready_timeout_secs: u64) -> f64 {
    f64::from(runner_start_bound_secs(ready_timeout_secs)) + START_LEASE_MARGIN_SECS as f64
}
/// Lease on a claimed stop before it is re-driven.
pub const STOP_LEASE_SECS: f64 = 120.0;
/// (P6-LIM-8) Lease on a claimed home removal before it is claimed again: longer than the
/// runner's bound on a Kubernetes claim to disappear.
pub const HOME_DELETE_LEASE_SECS: f64 = 180.0;
/// Grace given to the supervisor to flush before the container is stopped.
pub const STOP_GRACE_SECS: u32 = 10;
/// Max items per arm per poll (bounded arms).
const ARM_LIMIT: i64 = 16;

fn online_secs() -> f64 {
    limits::REPLICA_ONLINE_THRESHOLD.as_secs_f64()
}

/// Long-poll: compute, and if nothing is due wait for `aurora_work` / `wait_secs`, recompute once.
pub async fn poll(
    s: &AppState,
    runner: &RunnerRow,
    replica: Uuid,
    wait_secs: u32,
    capacity: Capacity,
) -> Result<WorkResponse, ApiError> {
    // Listen before the first computation so no notification between compute and wait is lost.
    let mut listener = if wait_secs > 0 {
        let mut l = Listener::connect(&s.pool, &[Channel::Work])
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let _ = l.next().await; // initial Resync
        Some(l)
    } else {
        None
    };
    let mut items = compute(s, runner, replica, capacity).await?;
    if items.is_empty()
        && let Some(l) = listener.as_mut()
    {
        let wait = Duration::from_secs(u64::from(wait_secs));
        // Any notification (or listener resync) wakes the poll; the timeout ends it.
        let _ = tokio::time::timeout(wait, l.next()).await;
        // Recompute once, whether woken or timed out (timestamps are the truth).
        items = compute(s, runner, replica, capacity).await?;
    }
    let reconciler =
        aurora_db::repo::runners::is_oldest_live(&s.pool, runner.id, replica, online_secs())
            .await?;
    // (P5-REFINE-4, C-1057) Re-decide the stream listener at every poll, with registration's rule.
    // A runner whose stored capabilities do not parse gets no answer (it keeps its registration's).
    let streams = caps_of(runner).map(|c| super::service::stream_flags(s, &c));
    Ok(WorkResponse {
        items,
        reconciler,
        streams,
    })
}

pub(crate) fn caps_of(runner: &RunnerRow) -> Option<RunnerCapabilities> {
    runner
        .capabilities
        .as_ref()
        .and_then(|c| serde_json::from_value(c.clone()).ok())
}

fn stop_item(c: sandboxes::StopClaim) -> Option<WorkItem> {
    let boot_id = c.boot_id?;
    let reason = StopReason::from_wire(&c.reason).ok()?;
    Some(WorkItem {
        item_id: Uuid::now_v7(),
        sandbox_id: c.sandbox_id,
        boot_id,
        trace_context: None,
        body: WorkItemBody::SandboxStop(SandboxStop {
            reason,
            grace_secs: STOP_GRACE_SECS,
        }),
    })
}

/// Held-awake ceiling for eviction (docs/11 §Stop).
fn held_awake_ceiling(configured: Option<u32>, max_slots: i64) -> i64 {
    configured.map_or_else(|| (max_slots - 1).max(1), i64::from)
}

/// One evaluation of arms 1-3 in a single transaction.
async fn compute(
    s: &AppState,
    runner: &RunnerRow,
    replica: Uuid,
    capacity: Capacity,
) -> Result<Vec<WorkItem>, ApiError> {
    let caps = caps_of(runner);
    let max_slots = i64::from(if capacity.max > 0 {
        capacity.max
    } else {
        caps.as_ref().map_or(1, |c| c.max_sandboxes)
    });
    // The runner's registered `runner.held_awake_ceiling`, else `max(1, max_sandboxes − 1)`.
    let ceiling = held_awake_ceiling(caps.as_ref().and_then(|c| c.held_awake_ceiling), max_slots);
    let hosted = &s.ops().hosted;
    let default_harness = hosted.default_harness.as_str();

    // (D-372) What each queued agent's key serves is read before the transaction opens: no transaction
    // spans a network call. The dispatcher's model selection inside the transaction reads the cache.
    dispatch::prewarm_listings(s).await;
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let mut after = dispatch::After::default();
    // Arm 1: ownership takeover (the heartbeat itself was stamped by the extractor).
    sandboxes::take_over(&mut tx, runner.id, replica, online_secs()).await?;

    // Arm 2: stop.
    let mut stops = sandboxes::claim_stops(
        &mut tx,
        runner.id,
        replica,
        hosted.idle_stop_secs as f64,
        hosted.background_cap_secs as f64,
        STOP_LEASE_SECS,
        s.ops().previews.awake_cap_secs as f64,
        s.ops().terminal.awake_cap_secs as f64,
        limits::FILES_AWAKE_CAP.as_secs_f64(),
        s.ops().ssh.awake_cap_secs as f64,
        ARM_LIMIT,
    )
    .await?;
    sandboxes::ensure_rows(&mut tx).await?;
    if let Some(ev) = sandboxes::claim_evict(
        &mut tx,
        runner.id,
        replica,
        ceiling,
        default_harness,
        STOP_LEASE_SECS,
        limits::PREVIEW_WAKE_WINDOW.as_secs_f64(),
    )
    .await?
    {
        stops.push(ev);
    }
    let mut items: Vec<WorkItem> = stops.into_iter().filter_map(stop_item).collect();
    // (C-1288) Starts a new claim ended: their metrics are recorded after the commit.
    let mut superseded = Vec::new();

    // `no_model_key` fails queued turns before any sandbox start is claimed for them.
    dispatch::sweep_no_model_key(s, &mut tx, &mut after).await?;

    // Arm 3: start (capacity decisions serialised per runner).
    sandboxes::lock_runner(&mut tx, runner.id).await?;
    let occupied = sandboxes::occupied(&mut tx, runner.id).await?;
    let free = (max_slots - occupied.max(i64::from(capacity.running))).max(0);
    // (C-1289, SEC-217) A warm-up nobody has used gives way to a start somebody wants.
    let gave_way = sandboxes::claim_evict_warm(
        &mut tx,
        runner.id,
        replica,
        free == 0,
        default_harness,
        STOP_LEASE_SECS,
        limits::PREVIEW_WAKE_WINDOW.as_secs_f64(),
    )
    .await?;
    items.extend(gave_way.into_iter().filter_map(stop_item));
    if free > 0 {
        let lease_secs = start_lease_secs(hosted.sandbox_ready_timeout_secs);
        // (P4-TERM, C-621) The terminal wake demand shares the preview demand's window
        // clock (both are 60 s; the API's `terminal_wake_at` is the newer stamp).
        let wake_window_secs = s.ops().terminal.wake_window_secs as f64;
        let mut claims = sandboxes::claim_starts(
            &mut tx,
            runner.id,
            replica,
            default_harness,
            free.min(ARM_LIMIT),
            lease_secs,
            wake_window_secs,
        )
        .await?;
        // (C-1289, SEC-217) Warm-ups get what the real starts left, minus one: a runner's last
        // free slot stays for someone who sends a message. A full batch of real starts may have
        // more waiting behind it, so it leaves nothing.
        let real = i64::try_from(claims.len()).unwrap_or(ARM_LIMIT);
        let spare = (free - real - 1).min(ARM_LIMIT - real);
        if hosted.warm_on_intent && spare > 0 {
            claims.extend(
                sandboxes::claim_warm_starts(
                    &mut tx,
                    runner.id,
                    replica,
                    default_harness,
                    spare,
                    lease_secs,
                    wake_window_secs,
                )
                .await?,
            );
        }
        if !claims.is_empty() {
            let ca_pem = boot::read_ca(s).await?;
            let host = aurora_db::repo::runners::replica_host(&mut *tx, replica)
                .await?
                .unwrap_or_default();
            let mut revoked = Vec::new();
            for c in claims {
                let (item, r, ended) =
                    mint_start(s, &mut tx, runner, caps.as_ref(), &host, &ca_pem, &c).await?;
                superseded.extend(ended);
                revoked.extend(r);
                items.push(item);
            }
            for id in revoked {
                credentials::notify_gateway_invalidate(&mut *tx, "credential", id).await?;
            }
        }
    }
    // Arm 3b (P6-LIM-8, C-1277, SEC-206): explicit orders to delete a sleeping computer's home.
    // After arm 3, so a start that is waiting wins over an idle order (it cancels it). Only a
    // runner that reports `home_delete` is handed one (older runners skip unknown kinds and
    // would loop).
    if caps.as_ref().is_some_and(|c| c.home_delete) {
        let claims = home_retention::claim_deletes(
            &mut tx,
            runner.id,
            HOME_DELETE_LEASE_SECS,
            hosted.home_idle_retention_days != 0,
            s.ops().terminal.wake_window_secs as f64,
            ARM_LIMIT,
        )
        .await?;
        for c in claims {
            items.push(WorkItem {
                item_id: Uuid::now_v7(),
                sandbox_id: c.sandbox_id,
                // Only an envelope value (every item has one): the sandbox's last boot. Nothing
                // in the runner starts or fences a boot with it.
                boot_id: c.boot_id.unwrap_or_default(),
                trace_context: None,
                body: WorkItemBody::HomeDelete(HomeDelete {
                    home_ref: c.home_ref,
                    order_id: c.order_id,
                }),
            });
        }
    }
    // Arms 4-8 (hosted engine): abort/send-now, home sync, dispatch, steer, stale recovery.
    dispatch::arms(s, &mut tx, runner.id, replica, &mut items, &mut after).await?;
    // Arm 9 (schedules): claim due schedules and create their turns.
    crate::domains::schedules::fire::arm9(s, &mut tx).await?;
    // (FIX-334) Arm 10 (watches): end the armed watches past their expiry.
    crate::domains::hosted::watches::expire(&mut tx).await?;
    // Arm 10 (evals, P4-EVAL-2): eval schedule fires, then the eval run engine.
    crate::domains::evals::schedules::arm(s, &mut tx).await?;
    let judge_jobs = crate::domains::evals::engine::arm(s, &mut tx).await?;
    tx.commit().await.map_err(DbError::from)?;
    for start in superseded {
        super::start_metrics::record(Some(start));
    }
    // Judge calls (P4-EVAL-3) run after the commit, outside the transaction.
    for job in judge_jobs {
        crate::domains::evals::judge::spawn(s.clone(), job);
    }
    // (P5-MEMORY-1, C-1169) After the commit: the recording takes no lock the delivery holds,
    // and a delivery that rolled back records nothing.
    for (memories, conv) in after.memory_uses {
        crate::domains::memory::mark_used(&s.pool, &memories, conv).await;
    }
    for (conv, turn) in after.flush {
        crate::domains::hosted::lifecycle::flush_deltas(s, conv, turn).await;
    }
    Ok(items)
}

async fn mint_start(
    s: &AppState,
    tx: &mut sqlx::PgConnection,
    runner: &RunnerRow,
    caps: Option<&RunnerCapabilities>,
    host: &str,
    ca_pem: &str,
    c: &sandboxes::StartClaim,
) -> Result<(WorkItem, Vec<Uuid>, Option<FinishedStart>), ApiError> {
    let agent = sandboxes::start_agent(tx, c.sandbox_id)
        .await?
        .ok_or_else(|| ApiError::internal("sandbox agent vanished"))?;
    let boot_id = Uuid::now_v7();
    let boot_tok = token::generate(TokenPrefix::Boot);
    let bootstrap = token::generate(TokenPrefix::Supervisor);
    let (resources, home_gib) = boot::profile(caps, agent.resource_overrides.as_ref());
    let home_ref = agent
        .home_ref
        .clone()
        .unwrap_or_else(|| format!("home-{}", c.sandbox_id));
    let harness = agent
        .harness
        .clone()
        .unwrap_or_else(|| s.ops().hosted.default_harness.clone());
    let agent_row = aurora_db::repo::agents::get(&mut *tx, c.agent_id)
        .await?
        .ok_or_else(|| ApiError::internal("sandbox agent vanished"))?;
    let app_boot = boot::app_boot_for(s, &agent_row).await?;
    let image = caps
        .and_then(|c| c.image.clone())
        .unwrap_or_else(boot::default_image);
    let capabilities = boot::capabilities_for(s, &agent_row, caps).await?;
    let profile = serde_json::json!({
        "boot_image": image,
        "capabilities": capabilities,
        "cpu_millis": resources.cpu_millis, "memory_mib": resources.memory_mib,
        "pids": resources.pids, "home_gib": home_gib,
        "app_inputs_hash": app_boot.hash,
    });
    let (revoked, superseded) = sandboxes::begin_boot(
        tx,
        c.sandbox_id,
        c.agent_id,
        boot_id,
        &token::hash(bootstrap.expose()),
        &home_ref,
        &profile,
        &token::hash(boot_tok.expose()),
        &token::display_prefix(boot_tok.expose()),
        &capabilities,
        c.warm,
    )
    .await?;
    let secret = boot::boot_secret(
        s,
        &BootInput {
            sandbox_id: c.sandbox_id,
            boot_id,
            agent_id: c.agent_id,
            handle: &agent.handle,
            name: &agent.name,
            harness: &harness,
            replica_host: host,
            bootstrap_token: bootstrap.expose(),
            boot_token: boot_tok.expose(),
            ca_pem,
            files: &app_boot.files,
            capabilities: &capabilities,
        },
    )?;
    let labels = BTreeMap::from([
        (
            "aurora.installation".to_owned(),
            runner.installation_fingerprint.clone(),
        ),
        ("aurora.runner".to_owned(), runner.id.to_string()),
        ("aurora.sandbox".to_owned(), c.sandbox_id.to_string()),
        ("aurora.boot".to_owned(), boot_id.to_string()),
    ]);
    let spec = boot::spec(
        image,
        app_boot.env,
        secret,
        home_ref,
        home_gib,
        resources,
        labels,
    );
    // (FIX-146, D-232 (7)) A start triggered by a queued turn carries that turn's trace context.
    let trace_context = aurora_db::repo::turns::queued_trace_context(&mut *tx, c.agent_id).await?;
    Ok((
        WorkItem {
            item_id: Uuid::now_v7(),
            sandbox_id: c.sandbox_id,
            boot_id,
            trace_context,
            body: WorkItemBody::SandboxStart(SandboxStart {
                spec,
                start_timeout_secs: Some(runner_start_bound_secs(
                    s.ops().hosted.sandbox_ready_timeout_secs,
                )),
            }),
        },
        revoked,
        superseded,
    ))
}

#[cfg(test)]
mod tests {
    use super::held_awake_ceiling;

    #[test]
    fn start_deadlines_nest_strictly() {
        use super::{runner_start_bound_secs, start_lease_secs};
        for ready in [60_u64, 300, 1800] {
            let runner = u64::from(runner_start_bound_secs(ready));
            assert!(runner < ready, "runner bound {runner} < readiness {ready}");
            assert!(
                (runner as f64) < start_lease_secs(ready),
                "lease outlives the runner's bound"
            );
        }
        assert_eq!(runner_start_bound_secs(300), 270);
        assert!((start_lease_secs(300) - 330.0).abs() < f64::EPSILON);
    }

    #[test]
    fn ceiling_is_derived_unless_configured() {
        assert_eq!(held_awake_ceiling(None, 4), 3);
        assert_eq!(held_awake_ceiling(None, 1), 1);
        assert_eq!(held_awake_ceiling(Some(2), 4), 2);
        assert_eq!(held_awake_ceiling(Some(7), 1), 7);
    }
}
