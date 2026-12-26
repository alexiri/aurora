//! Runner-plane operations other than the work engine: register, reports, channel, reconcile.

use super::work;
use crate::app::AppState;
use aurora_core::token;
use aurora_core::{ApiError, limits};
use aurora_db::bus::{self, Channel};
use aurora_db::repo::{
    credentials, hosted,
    runners::{self, RunnerRow},
    sandboxes,
};
use aurora_db::{DbError, repo::sandboxes::Applied};
use aurora_protocol::common::Validate;
use aurora_protocol::runner::*;
use http::StatusCode;
use uuid::Uuid;

pub async fn register(
    s: &AppState,
    runner: &RunnerRow,
    req: RegisterRequest,
) -> Result<RegisterResponse, ApiError> {
    req.validate()
        .map_err(|e| ApiError::invalid_request(e.to_string(), vec![]))?;
    // The relay dials this address with a live stream grant (FIX-090): a plain host name or IP
    // literal with an optional port, never a URL fragment.
    if !super::preview_streams::advertised_host_ok(&req.advertised_host) {
        return Err(ApiError::invalid_request(
            "Invalid request.",
            vec![aurora_core::FieldError::new(
                "/advertised_host",
                "must be a host name or an IP literal with an optional port",
            )],
        ));
    }
    let replica = Uuid::now_v7();
    let caps =
        serde_json::to_value(&req.capabilities).map_err(|e| ApiError::internal(e.to_string()))?;
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let advertised = |c: Option<aurora_protocol::runner::RunnerCapabilities>| {
        c.and_then(|c| c.image)
            .unwrap_or_else(super::boot::default_image)
    };
    let (old_image, new_image) = (
        advertised(super::work::caps_of(runner)),
        advertised(Some(req.capabilities.clone())),
    );
    if old_image != new_image {
        aurora_db::repo::hosted::backfill_boot_image(&mut tx, runner.id, &old_image).await?;
    }
    runners::register(
        &mut tx,
        runner.id,
        replica,
        &req.advertised_host,
        &req.version,
        &req.backend,
        &caps,
    )
    .await?;
    if req.backend == "kubernetes"
        && let Some(location) = &req.capabilities.home_location
    {
        sandboxes::backfill_home_location(&mut tx, runner.id, location).await?;
    }
    tx.commit().await.map_err(DbError::from)?;
    let streams = stream_flags(s, &req.capabilities);
    Ok(RegisterResponse {
        runner_id: runner.id,
        replica_id: replica,
        protocol: 1,
        config: RunnerConfig {
            poll_wait_secs: MAX_WAIT_SECS,
            reconcile_interval_secs: limits::RECONCILE_INTERVAL.as_secs() as u32,
            orphan_grace_secs: limits::ORPHAN_GRACE.as_secs() as u32,
            idle_stop_secs: s.ops().hosted.idle_stop_secs as u32,
            previews: streams.previews,
            terminal: streams.terminal,
            ssh_enabled: streams.ssh_enabled,
        },
    })
}

/// (P5-REFINE-4, C-1057) The stream listener's flags for a runner that advertised `caps`, from
/// the configuration in force. Registration (`RunnerConfig`) and every work poll
/// (`WorkResponse.streams`) call this one function, so they can never disagree.
pub(crate) fn stream_flags(s: &AppState, caps: &RunnerCapabilities) -> StreamsConfig {
    let ops = s.ops();
    stream_flags_from(
        StreamSwitches {
            previews: ops.previews.enabled,
            terminal_enabled: ops.terminal.enabled,
            terminal_available: ops.terminal.available,
            ssh: s.config.ssh.enabled,
        },
        caps.terminal,
        caps.ssh,
    )
}

/// The instance settings [`stream_flags`] reads.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct StreamSwitches {
    pub previews: bool,
    pub terminal_enabled: bool,
    pub terminal_available: bool,
    pub ssh: bool,
}

/// The rules of [`stream_flags`], free of the state (unit-tested).
pub(crate) fn stream_flags_from(
    sw: StreamSwitches,
    caps_terminal: bool,
    caps_ssh: bool,
) -> StreamsConfig {
    StreamsConfig {
        previews: sw.previews,
        // (P4-TERM, C-623; SET-5, D-237(d)) The runner opens :4108 for terminal grants and
        // speaks the W19 `pty.*` frames whenever the deployment provides the wiring
        // (`terminal.available`) or the terminal is on — and only if this runner advertised the
        // capability (an older runner binary must not be told to open the port). Whether the
        // terminal is *on* is the live switch, checked at each open and when a boot document is
        // built.
        terminal: (sw.terminal_enabled || sw.terminal_available) && caps_terminal,
        // (P4-SSH-2, D-239) `auz_` legs on :4108: instance `ssh.enabled` and a runner that
        // advertised `ssh`; the grant redemption re-checks `ssh.enabled` live (`409 not_current`).
        ssh_enabled: sw.ssh && caps_ssh,
    }
}

pub async fn retire(s: &AppState, runner: &RunnerRow, replica: Uuid) -> Result<(), ApiError> {
    runners::retire_replica(&s.pool, runner.id, replica).await?;
    // Wake other replicas so ownership takeover happens promptly.
    notify_work(s, "retire").await;
    Ok(())
}

pub async fn notify_work(s: &AppState, reason: &str) {
    if let Err(e) = bus::notify(
        &s.pool,
        Channel::Work,
        &serde_json::json!({"reason": reason}),
    )
    .await
    {
        tracing::warn!(error = %e, "work notify failed");
    }
}

// Report idempotency is by construction in the database (decision I-25): lifecycle reports are
// boot/owner-fenced conditional transitions whose replays are no-ops (`duplicate`/`fenced`), and
// `home.synced`/`ports.state` are monotonic/overwriting updates fenced on the channel holder.

fn result(report_id: Uuid, status: ReportStatus, detail: Option<&str>) -> ReportResult {
    ReportResult {
        report_id,
        status,
        detail: detail.map(str::to_owned),
    }
}

pub async fn reports(
    s: &AppState,
    runner: &RunnerRow,
    replica: Uuid,
    req: ReportsRequest,
) -> Result<ReportsResponse, ApiError> {
    req.validate()
        .map_err(|e| ApiError::invalid_request(e.to_string(), vec![]))?;
    let mut results = Vec::with_capacity(req.reports.len());
    for r in &req.reports {
        let res = match apply(s, runner, replica, r).await {
            Ok(res) => res,
            // (FIX-392, SEC-215) The same report would fail again, and the runner has one queue
            // for all its sandboxes: refuse this one (its transaction is rolled back) and go on.
            Err(e) => {
                let Some(refused_by) = e.unstorable() else {
                    tracing::warn!(error = %e.code(), "report apply failed");
                    return Err(e);
                };
                tracing::error!(
                    report_id = %r.report_id,
                    kind = r.body.kind(),
                    sandbox_id = %r.sandbox_id,
                    refused_by,
                    "a report holds data that cannot be stored; dropped"
                );
                result(r.report_id, ReportStatus::Invalid, Some("unstorable"))
            }
        };
        results.push(res);
    }
    Ok(ReportsResponse { results })
}

fn from_applied(id: Uuid, a: Applied) -> ReportResult {
    let st = match a {
        Applied::Applied => ReportStatus::Applied,
        Applied::Duplicate => ReportStatus::Duplicate,
        Applied::Fenced => ReportStatus::Fenced,
    };
    result(id, st, None)
}

async fn apply(
    s: &AppState,
    runner: &RunnerRow,
    replica: Uuid,
    r: &Report,
) -> Result<ReportResult, ApiError> {
    // (P6-LIM-8, SEC-206) The result of a home removal is fenced on the order's claim (its id and
    // the runner that holds it), not on the sandbox's last runner: any runner that reaches the
    // home may have been given the order.
    if let ReportBody::HomeDeleteResult(res) = &r.body {
        return super::home_delete::apply(s, runner, r, res).await;
    }
    // The sandbox must be placed on the reporting runner.
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    match sandboxes::get(&mut tx, r.sandbox_id).await? {
        Some(row) if row.runner_id == Some(runner.id) => {}
        _ => {
            return Ok(result(
                r.report_id,
                ReportStatus::Fenced,
                Some("unknown_sandbox"),
            ));
        }
    }
    // (C-1286) The turn whose details this report wrote: its readers are told after the commit.
    let mut details_of = None;
    // (C-1288) The start this report ended: its metrics are recorded after the commit.
    let mut started = None;
    let out = match &r.body {
        ReportBody::SandboxStatus(st) => {
            let upd = sandboxes::StatusUpdate {
                state: st.state.as_str(),
                container_ref: st.container_ref.as_deref(),
                reason_code: st.reason_code.as_ref().map(|c| c.as_str()),
                message: st.message.as_deref(),
                events: &st.events,
                lease_secs: super::work::start_lease_secs(
                    s.ops().hosted.sandbox_ready_timeout_secs,
                ),
            };
            let (a, revoked, ended) =
                sandboxes::apply_status(&mut tx, r.sandbox_id, r.boot_id, replica, &upd).await?;
            started = ended;
            for id in revoked {
                credentials::notify_gateway_invalidate(&mut *tx, "credential", id).await?;
            }
            // (C-1289) A held warm-up may have been given up: its stop is due now.
            if a == Applied::Applied && upd.state == "held" {
                bus::notify(
                    &mut *tx,
                    Channel::Work,
                    &serde_json::json!({"reason": "held"}),
                )
                .await
                .map_err(|e| ApiError::internal(e.to_string()))?;
            }
            if a == Applied::Applied && upd.state == "failed" {
                fail_start(&mut tx, r.sandbox_id, upd.reason_code, upd.message).await?;
            }
            if a == Applied::Applied && matches!(upd.state, "stopped" | "failed") {
                bus::notify(
                    &mut *tx,
                    Channel::Work,
                    &serde_json::json!({"reason": "slot_free"}),
                )
                .await
                .map_err(|e| ApiError::internal(e.to_string()))?;
            }
            from_applied(r.report_id, a)
        }
        ReportBody::HomeSynced(h) => {
            let a = sandboxes::apply_home_synced(
                &mut tx,
                r.sandbox_id,
                r.boot_id,
                replica,
                i64::try_from(h.generation).unwrap_or(i64::MAX),
            )
            .await?;
            if a == Applied::Applied {
                // Release the sync lease and wake dispatch (arm 6) now that the home is synced.
                hosted::clear_sync_lease(&mut tx, r.sandbox_id).await?;
                // (FIX-041, D-145) A wake→boot loses the start demand: `begin_boot` cleared
                // `preview_start_requested_at` and a boot outlives `PREVIEW_WAKE_WAIT`, so arm 5
                // found nothing to claim once the home part was applied. A sandbox still carrying
                // the wake demand that caused this boot presents a fresh start demand at the
                // moment it becomes able to start; an ordinary boot (no wake stamp) is untouched.
                // The arm-5 claim still gates on the applied generation, the share state and the
                // exclusions (`claim_start_demands`).
                sqlx::query(
                    "UPDATE sandboxes SET preview_start_requested_at = now(), updated_at = now() \
                     WHERE id = $1 AND boot_id = $2 AND preview_wake_at IS NOT NULL",
                )
                .bind(r.sandbox_id)
                .bind(r.boot_id)
                .execute(&mut *tx)
                .await
                .map_err(DbError::from)?;
                notify_conv_work(&mut tx).await?;
            }
            from_applied(r.report_id, a)
        }
        ReportBody::PortsState(p) => {
            let ports: Vec<i32> = p.ports.iter().map(|p| i32::from(*p)).collect();
            from_applied(
                r.report_id,
                sandboxes::apply_ports(&mut tx, r.sandbox_id, r.boot_id, replica, &ports).await?,
            )
        }
        // (FIX-376, D-597) Display only: stored for the current boot, rate-bound, clamped.
        ReportBody::HomeUsage(u) => {
            let method = match u.method {
                HomeUsageMethod::Filesystem => "filesystem",
                HomeUsageMethod::Walk => "walk",
            };
            let upd = sandboxes::HomeUsageUpdate {
                used_bytes: u.used_bytes,
                capacity_bytes: u.capacity_bytes,
                method,
                complete: u.complete,
            };
            from_applied(
                r.report_id,
                sandboxes::apply_home_usage(&mut tx, r.sandbox_id, r.boot_id, replica, &upd)
                    .await?,
            )
        }
        ReportBody::Other(u) => {
            tracing::warn!(kind = %u.kind.as_str(), "unknown report kind skipped");
            result(r.report_id, ReportStatus::Invalid, Some("unknown_kind"))
        }
        // supervisor.ready, turn.*, steer/send_now, session, process, watch, gate: hosted engine.
        _ => {
            let facts = hosted::sandbox_facts(&mut tx, r.sandbox_id).await?;
            // (FIX-146, D-232 (7)) A report about a turn is handled in a span that is a child of
            // the turn's context, read from the database (never from the sandbox or the report).
            let turn = match &r.body {
                ReportBody::TurnStarted(t) => Some(t.turn_id),
                ReportBody::TurnEvents(e) => Some(e.turn_id),
                ReportBody::TurnIdleEvents(e) => Some(e.turn_id),
                ReportBody::TurnProgress(t) => Some(t.turn_id),
                ReportBody::TurnResult(t) => Some(t.turn_id),
                _ => None,
            };
            let span =
                tracing::info_span!("report", otel.name = "report turn", otel.kind = "internal");
            if let Some(turn) = turn {
                let tp = aurora_db::repo::turns::trace_contexts(&mut *tx, &[turn])
                    .await?
                    .remove(&turn);
                aurora_core::telemetry::adopt_turn_context(&span, tp.as_deref());
            }
            match facts {
                Some(f) => tracing::Instrument::instrument(
                    crate::domains::hosted::reports::apply(
                        s,
                        &mut tx,
                        replica,
                        &f,
                        r,
                        &mut details_of,
                        &mut started,
                    ),
                    span,
                )
                .await?
                .unwrap_or_else(|| result(r.report_id, ReportStatus::Invalid, Some("unsupported"))),
                None => result(r.report_id, ReportStatus::Fenced, Some("unknown_sandbox")),
            }
        }
    };
    tx.commit().await.map_err(DbError::from)?;
    super::start_metrics::record(started);
    if let Some((conversation, turn)) = details_of {
        s.conversation_bus
            .details_changed(&s.pool, conversation, turn);
    }
    Ok(out)
}

pub async fn channel_claim(
    s: &AppState,
    runner: &RunnerRow,
    req: ChannelClaimRequest,
) -> Result<ChannelClaimResponse, ApiError> {
    let hash = token::hash(req.bootstrap_token.expose());
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    match sandboxes::claim_bootstrap(&mut conn, runner.id, &hash).await? {
        Some(Ok((sandbox_id, boot_id))) => Ok(ChannelClaimResponse {
            sandbox_id,
            boot_id,
        }),
        Some(Err(())) => Err(ApiError::conflict(
            "bootstrap_spent",
            "The bootstrap token was already used.",
        )),
        None => Err(ApiError::not_found("Unknown bootstrap token.")),
    }
}

pub async fn channel_hold(
    s: &AppState,
    runner: &RunnerRow,
    replica: Uuid,
    r: ChannelRef,
) -> Result<(), ApiError> {
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    if sandboxes::hold_channel(&mut conn, runner.id, r.sandbox_id, r.boot_id, replica).await? {
        Ok(())
    } else {
        Err(ApiError::conflict("fenced", "Sandbox boot is not current."))
    }
}

pub async fn channel_release(
    s: &AppState,
    runner: &RunnerRow,
    replica: Uuid,
    r: ChannelRef,
) -> Result<(), ApiError> {
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    sandboxes::release_channel(&mut conn, runner.id, r.sandbox_id, r.boot_id, replica).await?;
    Ok(())
}

pub async fn sandboxes_list(
    s: &AppState,
    runner: &RunnerRow,
) -> Result<SandboxesResponse, ApiError> {
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    let rows = sandboxes::assignments(&mut conn, runner.id).await?;
    Ok(SandboxesResponse {
        sandboxes: rows
            .into_iter()
            .map(|a| SandboxAssignment {
                sandbox_id: a.sandbox_id,
                agent_id: a.agent_id,
                boot_id: a.boot_id,
                desired: DesiredState::from_wire(&a.desired).unwrap_or(DesiredState::Stopped),
                home_ref: a.home_ref.unwrap_or_default(),
            })
            .collect(),
    })
}

pub async fn sandboxes_check(
    s: &AppState,
    runner: &RunnerRow,
    req: SandboxesCheckRequest,
) -> Result<SandboxesCheckResponse, ApiError> {
    if req.sandbox_ids.len() > 10_000 {
        return Err(ApiError::invalid_request("Too many sandbox ids.", vec![]));
    }
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    Ok(SandboxesCheckResponse {
        known: sandboxes::known_ids(&mut conn, runner.id, &req.sandbox_ids).await?,
        existing: Some(sandboxes::existing_ids(&mut conn, &req.sandbox_ids).await?),
    })
}

/// Strays are logged for operators (failing/recording them is a follow-up).
pub fn strays(runner: &RunnerRow, req: &StraysRequest) {
    for o in &req.objects {
        tracing::warn!(runner = %runner.id, sandbox = ?o.sandbox_id, boot = ?o.boot_id,
            container = %o.container_ref, "stray container reported");
    }
}

pub fn not_implemented() -> ApiError {
    ApiError::new(
        StatusCode::NOT_IMPLEMENTED,
        "not_implemented",
        "This runner-plane call is not implemented yet.",
    )
}

pub use work::poll;

async fn notify_conv_work(conn: &mut sqlx::PgConnection) -> Result<(), ApiError> {
    crate::domains::conversations::service::notify_work(conn).await
}

/// Start-failure codes a runner or supervisor may report (`10 §Failure semantics`, C-581); any
/// other code becomes `agent_start_failed`.
pub const START_FAILURE_CODES: [&str; 11] = [
    // (FIX-058) the readiness sweep's verdict when no live runner holds the start
    "runner_unavailable",
    "image_unavailable",
    "at_capacity",
    "agent_start_failed",
    // (P4-HAR) the supervisor refused the boot: unknown id or runtime not in the image
    "harness_unsupported",
    // (FIX-025, C-581)
    "sandbox_start_failed",
    "pod_refused",
    "pod_failed",
    "supervisor_unreachable",
    "supervisor_boot_failed",
    "home_volume_unbound",
];

/// Sandbox start failed: the agent's queued turns fail with the start reason (10 §Failure
/// semantics); dispatched/running ones are recovered by the stale arm (agent_restarted).
pub(crate) async fn fail_start(
    conn: &mut sqlx::PgConnection,
    sandbox: Uuid,
    reason: Option<&str>,
    message: Option<&str>,
) -> Result<(), ApiError> {
    let Some(f) = hosted::sandbox_facts(conn, sandbox).await? else {
        return Ok(());
    };
    let code = reason
        .filter(|c| START_FAILURE_CODES.contains(c))
        .unwrap_or("agent_start_failed");
    for (turn, conv) in hosted::queued_turns_of_agent(conn, f.agent_id).await? {
        crate::domains::peer_tasks::service::lock_with_task_origins(conn, conv).await?;
        crate::domains::hosted::lifecycle::fail(
            conn,
            turn,
            conv,
            code,
            message.unwrap_or("The agent's computer could not be started."),
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod stream_flags_tests {
    use super::*;

    #[test]
    fn terminal_and_ssh_need_the_runner_capability() {
        let all_on = StreamSwitches {
            previews: false,
            terminal_enabled: true,
            terminal_available: false,
            ssh: true,
        };
        let f = stream_flags_from(all_on, false, false);
        assert_eq!(f, StreamsConfig::default());
        assert!(!f.listener_on());
        let available = StreamSwitches {
            terminal_enabled: false,
            terminal_available: true,
            ..all_on
        };
        let f = stream_flags_from(available, true, true);
        assert!(f.terminal && f.ssh_enabled && !f.previews && f.listener_on());
        let previews_only = StreamSwitches {
            previews: true,
            ..StreamSwitches::default()
        };
        assert_eq!(
            stream_flags_from(previews_only, true, true),
            StreamsConfig {
                previews: true,
                terminal: false,
                ssh_enabled: false
            }
        );
    }
}
