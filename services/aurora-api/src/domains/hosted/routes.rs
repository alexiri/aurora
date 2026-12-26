//! `GET /agents/{agent}/sandbox`, `POST /agents/{agent}/restart`, `GET /agents/{agent}/models`
//! (contract M4).

use super::dto::{
    AgentStartFailure, AgentStartFailures, ComputerFacts, ComputerView, DefaultModel,
    DroppedRoleKey, HarnessList, HarnessView, KeyReadiness, ModelKeyGroup, ModelKeyGroups,
    ModelKeyItem, ModelOption, ModelOptions, ModelReadiness, RoleView, SandboxFiles, SandboxPort,
    SandboxProcess, SandboxStartAttempt, SandboxView, StartLogEntry,
};
use super::{lifecycle, model, readiness};
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent};
use crate::domains::conversations::service::{self as conv, load_agent};
use crate::domains::runner_plane::boot;

/// Body of `POST …/sandbox/delete-files`: the agent's handle. A missing `confirm` is an empty one,
/// so the rights are checked first and the answer is 422 `confirmation_mismatch`.
#[derive(serde::Deserialize, utoipa::ToSchema)]
pub struct DeleteFilesRequest {
    #[serde(default)]
    pub confirm: String,
}
use crate::http::auth::Caller;
use crate::http::auth::SessionCaller;
use crate::http::auth::require_own;
use crate::http::error::ErrorEnvelope;
use crate::http::json::{Json, Path};
use aurora_core::ApiError;
use aurora_db::DbError;
use aurora_db::repo::agents::AgentRow;
use aurora_db::repo::{hosted, secrets};
use axum::extract::State;
use axum::http::StatusCode;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(super::computers::router())
        .routes(routes!(get_sandbox))
        .routes(routes!(restart))
        .routes(routes!(retry_sandbox))
        .routes(routes!(wake_sandbox))
        .routes(routes!(warm_sandbox))
        .routes(routes!(sleep_sandbox))
        .routes(routes!(keep_files))
        .routes(routes!(delete_files, withdraw_file_deletion))
        .routes(routes!(start_failures))
        .routes(routes!(list_models))
        .routes(routes!(list_models_by_key))
        .routes(routes!(model_readiness))
        .routes(routes!(super::answer::answer_readiness))
        .routes(routes!(super::answer::agent_ai_keys))
        .routes(routes!(list_harnesses))
}

/// The harnesses agents may use on this instance (`hosted.enabled_harnesses`) and whether a
/// live runner replica offers each one (C-420).
#[utoipa::path(get, path = "/harnesses", operation_id = "listHarnesses", tag = "agents",
    responses((status = 200, body = HarnessList)),
    security(("session" = []), ("api_key" = [])))]
async fn list_harnesses(
    _c: Caller,
    State(s): State<AppState>,
) -> Result<Json<HarnessList>, ApiError> {
    let live = aurora_db::repo::runners::live_harnesses(
        &s.pool,
        aurora_core::limits::REPLICA_ONLINE_THRESHOLD.as_secs_f64(),
    )
    .await?;
    let items = s
        .ops()
        .hosted
        .enabled_harnesses
        .iter()
        .filter_map(|id| {
            let (_, name) = model::HARNESSES.iter().find(|(h, _)| h == id)?;
            Some(HarnessView {
                id: id.clone(),
                display_name: (*name).to_owned(),
                dialects: model::harness_dialects(id)
                    .iter()
                    .map(|d| d.as_str().to_owned())
                    .collect(),
                model_roles: aurora_protocol::runner::harness_model_roles(id)
                    .iter()
                    .map(|r| (*r).to_owned())
                    .collect(),
                steer: aurora_protocol::runner::harness_turn_controls(id).steer,
                background_tool: aurora_protocol::runner::harness_turn_controls(id).background_tool,
                available: live.iter().any(|l| l == id),
            })
        })
        .collect();
    Ok(Json(HarnessList {
        items,
        default: s.ops().hosted.default_harness.clone(),
    }))
}

async fn hosted_agent(
    s: &AppState,
    c: &Caller,
    id: Uuid,
) -> Result<aurora_db::repo::agents::AgentRow, ApiError> {
    let a = load_agent(s, c, id).await?;
    if a.kind != "hosted" {
        return Err(ApiError::not_found("Agent has no sandbox."));
    }
    Ok(a)
}

/// (P5-REFINE-4, D-412, SEC-141; amends D-178 Q-R5-5) Where the computer runs — the image
/// reference, the runner, the pod/volume warning events and the start detail of
/// `GET …/sandbox` — is for instance admins only. Workspace owners and members get the
/// computer in words (`computer`), the phases and times, and a failure's member hint.
fn can_see_engine(c: &Caller) -> bool {
    c.is_instance_admin
}

/// The reduced shape of a sandbox view (everyone but instance admins, SEC-141): class + hint, no
/// events, detail, image or runner. `computer`, `boot_id`, the phases and the times stay.
fn reduce_view(v: &mut SandboxView) {
    v.image = None;
    v.runner_id = None;
    if let Some(code) = v.failure_code.as_deref() {
        v.failure_message = Some(readiness::member_hint(code).to_owned());
    }
    if let Some(at) = v.start_attempt.as_mut() {
        at.detail = None;
        at.events.clear();
    }
    for e in &mut v.start_log {
        e.detail = None;
    }
}

/// (C-1046) The idle timeout the runner plane applies (`hosted.idle_stop_secs`); 0 is off.
fn idle_stop_after_secs(s: &AppState) -> Option<u64> {
    Some(s.ops().hosted.idle_stop_secs).filter(|n| *n > 0)
}

/// The caller's view of the agent's computer: every sandbox route answers through this.
async fn view(s: &AppState, c: &Caller, a: &AgentRow) -> Result<SandboxView, ApiError> {
    let mut v = view_full(s, a).await?;
    if !can_see_engine(c) {
        reduce_view(&mut v);
    }
    // (P6-LIM-8, C-1277 (10)) The files: a refused removal's code is for people who administer
    // the agent only.
    let administers = aurora_db::authz::can_administer(&s.pool, c.user_id, a.workspace_id).await?;
    v.files = super::home_retention::files_view(s, a.id, administers).await?;
    Ok(v)
}

async fn view_full(s: &AppState, a: &AgentRow) -> Result<SandboxView, ApiError> {
    let agent = a.id;
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    let default_harness = s.ops().hosted.default_harness.clone();
    let idle_secs = s.ops().hosted.idle_stop_secs as f64;
    let Some(r) = hosted::sandbox_view(&mut conn, agent, &default_harness, idle_secs).await? else {
        let idle = idle_stop_after_secs(s);
        return Ok(SandboxView {
            computer: ComputerView::build(&ComputerFacts {
                state: "unprovisioned",
                start_phase: None,
                failure_code: None,
                reasons: &[],
                quiet_secs: 0,
                idle_stop_after_secs: idle,
                started_at: None,
                waiting_for_runner: false,
                warm_stops_in: None,
            }),
            agent_id: agent,
            state: "unprovisioned".into(),
            boot_id: None,
            runner_id: None,
            image: None,
            started_at: None,
            keep_awake_reasons: vec![],
            failure_code: None,
            failure_message: None,
            start_attempt: None,
            retryable: false,
            start_log: vec![],
            processes: vec![],
            ports: vec![],
            preview_in_use: false,
            terminal_in_use: false,
            restart_to_update: false,
            idle_stop_after_secs: idle,
            files: SandboxFiles::none(s.ops().hosted.home_idle_retention_days),
        });
    };
    let running = matches!(r.state.as_str(), "starting" | "running");
    let processes = match (r.boot_id, running) {
        (Some(b), true) => hosted::processes_of_boot(&mut conn, r.id, b).await?,
        _ => vec![],
    };
    let mut reasons = Vec::new();
    if r.active_turn {
        reasons.push("turn".to_owned());
    }
    if r.busy_process {
        reasons.push("process".to_owned());
    }
    if r.armed_watch {
        reasons.push("watch".to_owned());
    }
    // (P4-TERM, C-621) Keep-awake reason `terminal`: a session's bytes within the grace.
    if r.terminal_in_use {
        reasons.push("terminal".to_owned());
    }
    // (P5-FILES-1, C-900) Keep-awake reason `files`: a Files request within the grace.
    if r.files_in_use {
        reasons.push("files".to_owned());
    }
    // (P4-SSH-2, C-796) Keep-awake reason `ssh`: a channel's bytes within the grace.
    if r.ssh_in_use {
        reasons.push("ssh".to_owned());
    }
    // (C-1289) Keep-awake reason `warm`: someone is typing.
    if r.warm_in_use {
        reasons.push("warm".to_owned());
    }
    // The image is whatever the owning runner advertised (`runner.image`).
    let runner_caps = if running {
        match r.runner_id {
            Some(rid) => aurora_db::repo::runners::get(&s.pool, rid)
                .await?
                .and_then(|row| crate::domains::runner_plane::work::caps_of(&row)),
            None => None,
        }
    } else {
        None
    };
    let image = if running {
        Some(
            runner_caps
                .as_ref()
                .and_then(|c| c.image.clone())
                .unwrap_or_else(boot::default_image),
        )
    } else {
        None
    };
    // Env/stub changes and a new runner image apply at the next boot: compare what a boot would
    // get now with what was recorded when the running boot started. Boots recorded before the
    // image was stored flag only on the env/stub hash.
    let restart_to_update = if running {
        let booted_hash = hosted::boot_app_inputs_hash(&mut conn, agent).await?;
        let booted_image = hosted::boot_image(&mut conn, agent).await?;
        let booted_caps = hosted::boot_capabilities(&mut conn, agent).await?;
        drop(conn);
        // (RFE-003) A boot started without the capability a boot would get now (older boots,
        // or the posture was loosened since) needs a restart to gain it.
        let caps_changed = boot::capabilities_for(s, a, runner_caps.as_ref()).await? != booted_caps;
        let image_changed = matches!((&booted_image, &image), (Some(b), Some(now)) if b != now);
        let hash_changed = match booted_hash {
            Some(h) => boot::app_boot_for(s, a).await?.hash != h,
            None => false,
        };
        image_changed || hash_changed || caps_changed
    } else {
        false
    };
    let idle = idle_stop_after_secs(s);
    // (C-1059) The idle countdown stops for every live reason, an active preview included.
    let mut live_reasons = reasons.clone();
    if r.preview_in_use {
        live_reasons.push("preview".to_owned());
    }
    let computer = ComputerView::build(&ComputerFacts {
        state: &r.state,
        start_phase: r.start_phase.as_deref(),
        failure_code: r.failure_code.as_deref(),
        reasons: &live_reasons,
        quiet_secs: r.quiet_secs,
        idle_stop_after_secs: idle,
        started_at: r.started_at,
        waiting_for_runner: r.waiting_for_runner,
        warm_stops_in: r.warm_stops_in,
    });
    Ok(SandboxView {
        computer,
        agent_id: agent,
        state: r.state.clone(),
        boot_id: r.boot_id,
        runner_id: r.runner_id,
        image,
        started_at: r.started_at,
        keep_awake_reasons: reasons,
        failure_code: r.failure_code,
        failure_message: r.failure_message,
        start_attempt: r.start_attempt_at.map(|started_at| SandboxStartAttempt {
            started_at,
            phase: r.start_phase,
            detail: r.start_detail,
            events: r
                .start_events
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|e| e.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            progress_at: r.start_progress_at,
        }),
        // (FIX-029, C-611) `retryable = state == "failed"`.
        retryable: r.state == "failed",
        start_log: start_log_entries(&r.start_log),
        processes: processes
            .into_iter()
            .map(|p| SandboxProcess {
                id: p.id.to_string(),
                name: p.name,
                state: p.status,
                busy: p.busy,
                started_at: Some(p.started_at),
            })
            .collect(),
        ports: r
            .listening_ports
            .into_iter()
            .map(|port| {
                // (P4-PRV-1) Which ports of the boot carry an active share (parallel arrays,
                // same order).
                let idx = r.shared_ports.iter().position(|p| *p == port);
                SandboxPort {
                    port,
                    protocol: "tcp".into(),
                    shared: idx.and_then(|i| r.shared_share_ids.get(i).copied()),
                }
            })
            .collect(),
        preview_in_use: r.preview_in_use,
        terminal_in_use: r.terminal_in_use,
        restart_to_update,
        idle_stop_after_secs: idle,
        files: SandboxFiles::none(s.ops().hosted.home_idle_retention_days),
    })
}

/// The agent's sandbox (computer) state.
#[utoipa::path(get, path = "/agents/{agent}/sandbox", operation_id = "getAgentSandbox", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = SandboxView), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn get_sandbox(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<SandboxView>, ApiError> {
    let a = hosted_agent(&s, &c, agent).await?;
    Ok(Json(view(&s, &c, &a).await?))
}

/// (FIX-029, C-611) Parse the `start_log` jsonb into `StartLogEntry`s (already newest first).
fn start_log_entries(v: &serde_json::Value) -> Vec<StartLogEntry> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|e| {
                    let ts = e.get("ts")?.as_str()?.parse().ok()?;
                    Some(StartLogEntry {
                        ts,
                        kind: e
                            .get("kind")
                            .and_then(|k| k.as_str())
                            .unwrap_or("phase")
                            .to_owned(),
                        phase: e.get("phase").and_then(|p| p.as_str()).map(str::to_owned),
                        detail: e.get("detail").and_then(|d| d.as_str()).map(str::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Map the stored start-failure rows to the C-586 shape (with or without `runner_id`).
fn failure_items(
    rows: Vec<aurora_db::repo::sandboxes::AgentStartFailureRow>,
    with_runner: bool,
) -> Vec<AgentStartFailure> {
    rows.into_iter()
        .map(|r| {
            let events = r
                .events
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|e| e.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            AgentStartFailure {
                id: r.id,
                sandbox_id: r.sandbox_id,
                runner_id: with_runner.then_some(r.runner_id).flatten(),
                agent_id: r.agent_id,
                code: r.code,
                message: r.message,
                phase: r.phase,
                events,
                elapsed_secs: r.elapsed_secs,
                created_at: r.created_at,
            }
        })
        .collect()
}

/// (FIX-029, C-613) The agent's recent start failures, newest first, ≤ 20 (C-586 shape).
#[utoipa::path(get, path = "/agents/{agent}/start-failures", operation_id = "agentStartFailures", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = AgentStartFailures), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn start_failures(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<AgentStartFailures>, ApiError> {
    let a = hosted_agent(&s, &c, agent).await?;
    // (FIX-196, D-424; extends SEC-141) The runner's wording and the events are the engine: instance admins only.
    let detailed = can_see_engine(&c);
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    let rows = aurora_db::repo::sandboxes::agent_start_failures(&mut conn, a.id, 20).await?;
    drop(conn);
    let mut items = failure_items(rows, false);
    if !detailed {
        // (D-178 Q-R5-5, D-424) Owners and members see the class and a hint; events, pod/volume
        // detail and the runner's wording stay with instance admins.
        for i in &mut items {
            i.message = readiness::member_hint(&i.code).to_owned();
            i.events.clear();
        }
    }
    Ok(Json(AgentStartFailures { items }))
}

/// (FIX-029, C-610) Retry a failed sandbox start from `failed`: clears the failure, resets the
/// automatic-retry bound, claims the ordinary lifecycle lease, appends a retry note to the start
/// log and notifies due work — the next start is the ordinary due-work start arm.
#[utoipa::path(post, path = "/agents/{agent}/sandbox/retry", operation_id = "retryAgentSandbox", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 202, body = SandboxView), (status = 404, body = ErrorEnvelope),
        (status = 409, body = ErrorEnvelope), (status = 423, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn retry_sandbox(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<(StatusCode, Json<SandboxView>), ApiError> {
    let a = hosted_agent(&s, &c, agent).await?;
    retry_failed(&s, &c, &a, "retry").await
}

/// (P5-APIGAP-1, D-399, C-1045) Wake a sleeping computer: the same wake demand a terminal open
/// sets (`terminal_wake_at`; the due-work start arm starts it), no message needed. 200 when it is
/// already starting or running, 202 when a start was requested, 409 `sandbox_failed` (retry is
/// the way out), 423 `frozen`, 409 `not_hosted`, 429 past the shared wake budget.
#[utoipa::path(post, path = "/agents/{agent}/sandbox/wake", operation_id = "wakeAgentSandbox", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = SandboxView), (status = 202, body = SandboxView),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 423, body = ErrorEnvelope), (status = 429, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn wake_sandbox(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<(StatusCode, Json<SandboxView>), ApiError> {
    let a = load_agent(&s, &c, agent).await?;
    if a.kind != "hosted" {
        return Err(ApiError::conflict(
            "not_hosted",
            "This agent runs elsewhere; it has no computer to wake.",
        ));
    }
    crate::domains::freeze::service::ensure_agent_active_pool(&s, agent).await?;
    // A hosted agent that has no sandbox row yet (they are healed lazily) is asleep, `unprovisioned`.
    sqlx::query(
        "INSERT INTO sandboxes (id, agent_id, state) VALUES (gen_random_uuid(), $1, 'unprovisioned') \
         ON CONFLICT (agent_id) DO NOTHING",
    )
    .bind(agent)
    .execute(&s.pool)
    .await
    .map_err(DbError::from)?;
    let (sandbox, state): (Uuid, String) =
        sqlx::query_as("SELECT id, state FROM sandboxes WHERE agent_id = $1")
            .bind(agent)
            .fetch_one(&s.pool)
            .await
            .map_err(DbError::from)?;
    match state.as_str() {
        "starting" | "running" => {
            // (C-1289) Asked for by name: no longer a warm-up.
            aurora_db::repo::sandboxes::keep_warm_boot(&s.pool, agent).await?;
            return Ok((StatusCode::OK, Json(view(&s, &c, &a).await?)));
        }
        "failed" => {
            return Err(ApiError::conflict(
                "sandbox_failed",
                "The computer's last start failed; use retry.",
            ));
        }
        _ => {}
    }
    if !crate::domains::terminal::service::wake_demand(&s, &a, sandbox).await? {
        return Err(ApiError::rate_limited(
            60,
            "The computer was woken too often; try again later.",
        ));
    }
    crate::audit::record(
        &s,
        AuditEvent::by(&c, "agent.sandbox_wake")
            .org(a.org_id)
            .workspace(a.workspace_id)
            .target("agent", a.id)
            .metadata(serde_json::json!({ "previous_state": state })),
    );
    Ok((StatusCode::ACCEPTED, Json(view(&s, &c, &a).await?)))
}

/// (C-1289) Someone who can use the agent is typing to it: start its computer ahead of the
/// message. Always 204, whether or not anything was done.
#[utoipa::path(post, path = "/agents/{agent}/sandbox/warm", operation_id = "warmAgentSandbox", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 204), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)),
    security(("session" = [])))]
async fn warm_sandbox(
    SessionCaller(c): SessionCaller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let a = load_agent(&s, &c, agent).await?;
    super::warm::keystroke(&s, c.user_id, &a).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// (P5-REFINE-4, C-1060, D-408) Sleep now: ask a computer that no work holds awake to stop (the
/// due-work stop arm stops it, reason `idle`). 202 when requested; 200 when it is already
/// stopping, stopped, unprovisioned or a stop is already ordered (nothing written); 409
/// `sandbox_busy` with `details.reasons` while a turn, a busy process or an armed watch holds it;
/// 409 `sandbox_failed`; 409 `not_hosted`; 429 past the shared wake budget. Open terminal, SSH,
/// Files and preview sessions do not block it (they end: the person chose Sleep now). A message
/// that arrives after the request makes the start arm bring the computer back.
#[utoipa::path(post, path = "/agents/{agent}/sandbox/sleep", operation_id = "sleepAgentSandbox", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = SandboxView), (status = 202, body = SandboxView),
        (status = 404, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope),
        (status = 429, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn sleep_sandbox(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<(StatusCode, Json<SandboxView>), ApiError> {
    let a = load_agent(&s, &c, agent).await?;
    if a.kind != "hosted" {
        return Err(ApiError::conflict(
            "not_hosted",
            "This agent runs elsewhere; it has no computer to put to sleep.",
        ));
    }
    let state: Option<String> =
        sqlx::query_scalar("SELECT state FROM sandboxes WHERE agent_id = $1")
            .bind(agent)
            .fetch_optional(&s.pool)
            .await
            .map_err(DbError::from)?;
    // The wake budget is shared (C-1060): only a computer that is awake spends it.
    if matches!(state.as_deref(), Some("starting" | "running"))
        && s.rate_limiter
            .check_quota(
                "terminal_wake",
                &agent.to_string(),
                crate::http::ratelimit::Quota {
                    capacity: aurora_core::limits::TERMINAL_WAKES_PER_AGENT_HOUR,
                    per: std::time::Duration::from_secs(3600),
                },
            )
            .is_err()
    {
        return Err(ApiError::rate_limited(
            60,
            "The computer was woken or put to sleep too often; try again later.",
        ));
    }
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let outcome = hosted::request_sleep(&mut tx, agent).await?;
    tx.commit().await.map_err(DbError::from)?;
    match outcome {
        hosted::SleepOutcome::Requested => {
            crate::domains::runner_plane::service::notify_work(&s, "sandbox_sleep").await;
            let v = view(&s, &c, &a).await?;
            crate::audit::record(
                &s,
                AuditEvent::by(&c, "agent.sandbox_sleep")
                    .org(a.org_id)
                    .workspace(a.workspace_id)
                    .target("agent", a.id)
                    .metadata(serde_json::json!({
                        "previous_state": state,
                        "reasons": v.keep_awake_reasons,
                    })),
            );
            Ok((StatusCode::ACCEPTED, Json(v)))
        }
        hosted::SleepOutcome::AlreadyStopped => Ok((StatusCode::OK, Json(view(&s, &c, &a).await?))),
        hosted::SleepOutcome::Busy(reasons) => Err(ApiError::conflict(
            "sandbox_busy",
            "The agent is working on its computer; stop the work first.",
        )
        .with_details(serde_json::json!({ "reasons": reasons }))),
        hosted::SleepOutcome::Failed => Err(ApiError::conflict(
            "sandbox_failed",
            "The computer's last start failed; use retry.",
        )),
    }
}

/// (P6-LIM-8, C-1277 (8), SEC-206) Keep an idle computer's files: counts as use for the idle clock
/// and clears the due date, both notices and an idle removal order no runner has claimed yet.
/// `can_use` (the wake rule); allowed on a frozen agent (it starts nothing). 200 with the view
/// (unchanged when nothing was due); 409 `not_hosted`; 409 `files_removal_in_progress` once a
/// runner holds the order. Best-effort audit `agent.home_keep`.
#[utoipa::path(post, path = "/agents/{agent}/sandbox/keep-files", operation_id = "keepAgentFiles", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = SandboxView), (status = 404, body = ErrorEnvelope),
        (status = 409, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn keep_files(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<SandboxView>, ApiError> {
    let a = load_agent(&s, &c, agent).await?;
    if a.kind != "hosted" {
        return Err(ApiError::conflict(
            "not_hosted",
            "This agent runs elsewhere; it has no computer files to keep.",
        ));
    }
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let sandbox: Option<Uuid> = sqlx::query_scalar("SELECT id FROM sandboxes WHERE agent_id = $1")
        .bind(agent)
        .fetch_optional(&mut *tx)
        .await
        .map_err(DbError::from)?;
    let kept = match sandbox {
        Some(id) => aurora_db::repo::home_retention::keep(&mut tx, id).await?,
        None => Some(false),
    };
    match kept {
        None => {
            // A runner holds the order, or a person ordered the removal (an administrator
            // withdraws that one: `DELETE …/delete-files`).
            return Err(removal_in_progress());
        }
        Some(changed) => {
            tx.commit().await.map_err(DbError::from)?;
            if changed {
                crate::audit::record(
                    &s,
                    AuditEvent::by(&c, "agent.home_keep")
                        .org(a.org_id)
                        .workspace(a.workspace_id)
                        .target("agent", a.id),
                );
            }
        }
    }
    Ok(Json(view(&s, &c, &a).await?))
}

/// (P6-LIM-8, C-1277 (9), SEC-206) Delete an agent's computer files now. `can_administer` on the
/// workspace, and the agent's handle typed as `confirm`. An awake computer is first put to sleep
/// exactly as Sleep now; the removal itself is carried out by a runner on the order, once the
/// computer is down, and writes the critical audit row. 202 with the view; 422
/// `confirmation_mismatch`; 409 `sandbox_busy` (`details.reasons`, nothing written), `not_hosted`,
/// `no_files`; 423 `frozen` (a frozen agent's files are evidence: only the retention removes
/// them); 429 past the shared wake budget. Best-effort audit `agent.home_delete_requested`.
#[utoipa::path(post, path = "/agents/{agent}/sandbox/delete-files", operation_id = "deleteAgentFiles", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    request_body = DeleteFilesRequest,
    responses((status = 202, body = SandboxView), (status = 404, body = ErrorEnvelope),
        (status = 409, body = ErrorEnvelope), (status = 422, body = ErrorEnvelope),
        (status = 423, body = ErrorEnvelope), (status = 429, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn delete_files(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
    Json(req): Json<DeleteFilesRequest>,
) -> Result<(StatusCode, Json<SandboxView>), ApiError> {
    let a = aurora_db::repo::agents::get(&s.pool, agent)
        .await?
        .ok_or_else(|| ApiError::not_found("Agent not found."))?;
    // `can_administer` on the agent's workspace: an own-right owner, or an organization owner/admin.
    c.administer(&s, a.workspace_id).await?;
    if a.kind != "hosted" {
        return Err(ApiError::conflict(
            "not_hosted",
            "This agent runs elsewhere; it has no computer files to delete.",
        ));
    }
    if req.confirm.trim() != a.handle {
        return Err(ApiError::unprocessable(
            "confirmation_mismatch",
            "Type the agent's handle to confirm.",
        ));
    }
    // 423 `frozen`: a frozen agent's files are evidence. Also checked inside the transaction below.
    crate::domains::freeze::service::ensure_agent_active_pool(&s, agent).await?;
    let state: Option<String> =
        sqlx::query_scalar("SELECT state FROM sandboxes WHERE agent_id = $1")
            .bind(agent)
            .fetch_optional(&s.pool)
            .await
            .map_err(DbError::from)?;
    // The wake budget is shared (C-1060): only a computer that is awake spends it.
    if matches!(state.as_deref(), Some("starting" | "running"))
        && s.rate_limiter
            .check_quota(
                "terminal_wake",
                &agent.to_string(),
                crate::http::ratelimit::Quota {
                    capacity: aurora_core::limits::TERMINAL_WAKES_PER_AGENT_HOUR,
                    per: std::time::Duration::from_secs(3600),
                },
            )
            .is_err()
    {
        return Err(ApiError::rate_limited(
            60,
            "The computer was woken or put to sleep too often; try again later.",
        ));
    }
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    // Lock the agent's sandbox first, then re-check the freeze under it.
    let sandbox: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM sandboxes WHERE agent_id = $1 FOR UPDATE")
            .bind(agent)
            .fetch_optional(&mut *tx)
            .await
            .map_err(DbError::from)?;
    crate::domains::freeze::service::ensure_agent_active(&mut tx, agent).await?;
    let Some(sandbox) = sandbox else {
        return Err(no_files());
    };
    // An awake computer is put to sleep exactly as Sleep now; busy work refuses and writes nothing.
    match hosted::request_sleep(&mut tx, agent).await? {
        hosted::SleepOutcome::Busy(reasons) => {
            return Err(ApiError::conflict(
                "sandbox_busy",
                "The agent is working on its computer; stop the work first.",
            )
            .with_details(serde_json::json!({ "reasons": reasons })));
        }
        hosted::SleepOutcome::Requested
        | hosted::SleepOutcome::AlreadyStopped
        | hosted::SleepOutcome::Failed => {}
    }
    let placed =
        aurora_db::repo::home_retention::order_requested_removal(&mut tx, sandbox, c.user_id)
            .await?;
    if !placed {
        // No home on record, or an order that a runner holds, or a person's order already standing.
        let standing: bool = sqlx::query_scalar(
            "SELECT home_delete_requested_at IS NOT NULL AND home_delete_reason = 'requested'
             FROM sandboxes WHERE id = $1",
        )
        .bind(sandbox)
        .fetch_one(&mut *tx)
        .await
        .map_err(DbError::from)?;
        if !standing {
            if aurora_db::repo::home_retention::order_claimed(&mut tx, sandbox).await? {
                return Err(removal_in_progress());
            }
            return Err(no_files());
        }
    }
    conv::notify_work(&mut tx).await?;
    tx.commit().await.map_err(DbError::from)?;
    crate::domains::runner_plane::service::notify_work(&s, "home_delete_requested").await;
    if placed {
        crate::audit::record(
            &s,
            AuditEvent::by(&c, "agent.home_delete_requested")
                .org(a.org_id)
                .workspace(a.workspace_id)
                .target("agent", a.id)
                .metadata(serde_json::json!({ "previous_state": state })),
        );
        super::home_retention::notify_personal_delete(&s, &c, &a).await;
    }
    Ok((StatusCode::ACCEPTED, Json(admin_view(&s, &c, &a).await?)))
}

/// (P6-LIM-8, C-1277 (9)) What the removal routes answer an administrator with: the whole view for
/// a person who can use the agent, state and files only for one who only administers it (D-477).
async fn admin_view(s: &AppState, c: &Caller, a: &AgentRow) -> Result<SandboxView, ApiError> {
    let mut v = view(s, c, a).await?;
    if c.workspace(s, a.workspace_id).await.is_err() {
        super::home_retention::state_and_files_only(&mut v);
    }
    Ok(v)
}

/// (P6-LIM-8, C-1277 (9)) Withdraw a person's order to delete the files, until a runner holds it.
/// `can_administer`. 200 with the view (state and files only for one who cannot use the agent);
/// unchanged when there is no such order; 409 `files_removal_in_progress` once a runner holds it;
/// 409 `not_hosted`. Best-effort audit `agent.home_delete_withdrawn`.
#[utoipa::path(delete, path = "/agents/{agent}/sandbox/delete-files", operation_id = "withdrawAgentFilesDeletion", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = SandboxView), (status = 404, body = ErrorEnvelope),
        (status = 409, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn withdraw_file_deletion(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<SandboxView>, ApiError> {
    let a = aurora_db::repo::agents::get(&s.pool, agent)
        .await?
        .ok_or_else(|| ApiError::not_found("Agent not found."))?;
    c.administer(&s, a.workspace_id).await?;
    if a.kind != "hosted" {
        return Err(ApiError::conflict(
            "not_hosted",
            "This agent runs elsewhere; it has no computer files.",
        ));
    }
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let sandbox: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM sandboxes WHERE agent_id = $1 FOR UPDATE")
            .bind(agent)
            .fetch_optional(&mut *tx)
            .await
            .map_err(DbError::from)?;
    let withdrawn = match sandbox {
        Some(id) => aurora_db::repo::home_retention::withdraw_requested(&mut tx, id).await?,
        None => Some(false),
    };
    match withdrawn {
        None => return Err(removal_in_progress()),
        Some(done) => {
            tx.commit().await.map_err(DbError::from)?;
            if done {
                crate::domains::runner_plane::service::notify_work(&s, "home_delete_withdrawn")
                    .await;
                crate::audit::record(
                    &s,
                    AuditEvent::by(&c, "agent.home_delete_withdrawn")
                        .org(a.org_id)
                        .workspace(a.workspace_id)
                        .target("agent", a.id),
                );
            }
        }
    }
    Ok(Json(admin_view(&s, &c, &a).await?))
}

fn removal_in_progress() -> ApiError {
    ApiError::conflict(
        "files_removal_in_progress",
        "The files are being removed: a removal was ordered and cannot be undone here any more.",
    )
}

fn no_files() -> ApiError {
    ApiError::conflict(
        "no_files",
        "This agent's computer has no files to delete yet.",
    )
}

/// (FIX-029, C-610, FIX-049, C-626) The one recovery path from `failed`, shared by
/// `POST …/sandbox/retry` and `POST …/restart` on a failed sandbox (`via` is the audit's route
/// name). An explicit action overrides the failure-backoff lease; 409 `sandbox_not_failed` only
/// for a state that is not `failed`.
async fn retry_failed(
    s: &AppState,
    c: &Caller,
    a: &AgentRow,
    via: &str,
) -> Result<(StatusCode, Json<SandboxView>), ApiError> {
    let agent = a.id;
    // 423 `frozen` on an effectively frozen agent (a retry would start work).
    crate::domains::freeze::service::ensure_agent_active_pool(s, agent).await?;
    let label = AuditActor::from_caller(c).label;
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    let (retried, previous_code) = {
        // The note names the failure code being retried; the row is fenced by the conditional
        // UPDATE inside `retry_failed_start`, so a concurrent retry cannot double-claim.
        let current: Option<String> = sqlx::query_scalar(
            "SELECT coalesce(failure_code, 'unknown') FROM sandboxes WHERE agent_id = $1",
        )
        .bind(agent)
        .fetch_optional(&mut *tx)
        .await
        .map_err(DbError::from)?
        .flatten();
        let note = format!(
            "Start retried by {label} after {}.",
            current.clone().unwrap_or_else(|| "unknown".into())
        );
        let ok = aurora_db::repo::sandboxes::retry_failed_start(&mut tx, agent, &note).await?;
        (ok, current.filter(|c| c != "unknown"))
    };
    if !retried {
        return Err(ApiError::conflict(
            "sandbox_not_failed",
            "The sandbox start is not failed (it may already be in flight).",
        ));
    }
    conv::notify_work(&mut tx).await?;
    tx.commit().await.map_err(DbError::from)?;
    // Best-effort audit (docs/04 §Audit): previous failure code and the route taken.
    audit_event(s, c, a, previous_code, via);
    Ok((StatusCode::ACCEPTED, Json(view(s, c, a).await?)))
}

/// Best-effort `agent.sandbox_retry` audit row.
fn audit_event(s: &AppState, c: &Caller, a: &AgentRow, previous_code: Option<String>, via: &str) {
    crate::audit::record(
        s,
        AuditEvent::by(c, "agent.sandbox_retry")
            .org(a.org_id)
            .workspace(a.workspace_id)
            .target("agent", a.id)
            .metadata(serde_json::json!({ "previous_failure_code": previous_code, "via": via })),
    );
}

/// Restart the agent's computer; its active turns fail with `agent_restarted`.
// (FIX-049, C-626) From `failed` it performs the C-610 recovery (no second start path); from
// `stopped`, `unprovisioned` or `stopping` there is nothing to restart: 409
// `restart_not_applicable`. No OpenAPI change (the contract names the codes).
#[utoipa::path(post, path = "/agents/{agent}/restart", operation_id = "restartAgent", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 202, body = SandboxView), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn restart(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<(StatusCode, Json<SandboxView>), ApiError> {
    let a = hosted_agent(&s, &c, agent).await?;
    let mut tx = s.pool.begin().await.map_err(DbError::from)?;
    if !hosted::request_restart(&mut tx, agent).await? {
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM sandboxes WHERE agent_id = $1")
                .bind(agent)
                .fetch_optional(&mut *tx)
                .await
                .map_err(DbError::from)?;
        drop(tx);
        return match state.as_deref() {
            // The conditional UPDATE inside the retry fences a concurrent state change.
            Some("failed") => retry_failed(&s, &c, &a, "restart").await,
            other => Err(ApiError::conflict(
                "restart_not_applicable",
                format!(
                    "The agent's computer is {} — there is nothing to restart.",
                    other.unwrap_or("unprovisioned")
                ),
            )),
        };
    }
    let mut flush = Vec::new();
    let turns = hosted::active_turns_of_agent(&mut tx, agent).await?;
    // Every turn's locks before the first one ends: ending one takes links.
    let conversations: Vec<Uuid> = turns.iter().map(|(_, c)| *c).collect();
    crate::domains::peer_tasks::service::lock_for_writes_in(&mut tx, &conversations).await?;
    for (turn, cid) in turns {
        if lifecycle::fail(
            &mut tx,
            turn,
            cid,
            "agent_restarted",
            "The agent's computer was restarted.",
        )
        .await?
        .is_some()
        {
            flush.push((cid, turn));
        }
    }
    conv::notify_work(&mut tx).await?;
    tx.commit().await.map_err(DbError::from)?;
    for (cid, turn) in flush {
        lifecycle::flush_deltas(&s, cid, turn).await;
    }
    Ok((StatusCode::ACCEPTED, Json(view(&s, &c, &a).await?)))
}

/// Per-key readiness and the default model of a hosted agent (`can_own`; D-136, C-500). The
/// dispatcher decides `no_model_key` / `no_default_model` from the same function.
#[utoipa::path(get, path = "/agents/{agent}/model-readiness", operation_id = "getAgentModelReadiness", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = ModelReadiness), (status = 403, body = ErrorEnvelope),
              (status = 404, description = "Not found, not hosted, or not visible", body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn model_readiness(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<ModelReadiness>, ApiError> {
    let a = hosted_agent(&s, &c, agent).await?;
    let auth = c.workspace(&s, a.workspace_id).await?;
    require_own(&auth)?;
    let harness = a
        .harness
        .clone()
        .unwrap_or_else(|| s.ops().hosted.default_harness.clone());
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    let llm = s.llm();
    let r = model::readiness(
        &s,
        &llm,
        &mut conn,
        a.id,
        a.org_id,
        a.workspace_id,
        &harness,
    )
    .await?;
    // A dropped size names its key even after the grant went. This route is `can_own`, whose callers
    // see every key of the agent's organization and workspace; a key of anywhere else has no name.
    let mut dropped_keys = std::collections::BTreeMap::new();
    for x in r.roles.iter().flat_map(|rr| &rr.dropped) {
        let key_name = hosted::llm_key_name(&mut conn, x.secret_id, a.org_id, a.workspace_id)
            .await
            .map_err(ApiError::from)?;
        dropped_keys.insert(x.size.to_owned(), (x.secret_id, key_name));
    }
    drop(conn);
    let default = r.default.as_ref().and_then(|d| {
        let key = r.keys.get(d.key)?;
        let ep = key.ep?;
        let rr = r.roles.as_ref()?;
        Some(DefaultModel {
            endpoint_id: ep.id.clone(),
            provider: ep.provider.clone(),
            model_id: d.model.clone(),
            source: d.source.as_str().to_owned(),
            secret_id: key.secret.id,
            key_name: key.secret.name.clone(),
            translated: key.upstream.is_some(),
            roles: super::dto::RolesView {
                large: RoleView::of(&rr.roles[0], &r),
                medium: RoleView::of(&rr.roles[1], &r),
                small: RoleView::of(&rr.roles[2], &r),
            },
            roles_dropped: rr.dropped.iter().map(|x| x.size.to_owned()).collect(),
            roles_dropped_reasons: rr
                .dropped
                .iter()
                .map(|x| (x.size.to_owned(), x.reason.to_owned()))
                .collect(),
            roles_dropped_keys: dropped_keys
                .iter()
                .map(|(size, (secret_id, key_name))| {
                    let key = DroppedRoleKey {
                        secret_id: *secret_id,
                        key_name: key_name.clone(),
                    };
                    (size.clone(), key)
                })
                .collect(),
            subagent_model: rr.subagent_model.clone(),
            subagent_warning: rr.subagent_warning.map(str::to_owned),
        })
    });
    Ok(Json(ModelReadiness {
        harness,
        keys: r
            .keys
            .iter()
            .map(|k| KeyReadiness {
                secret_id: k.secret.id,
                name: k.secret.name.clone(),
                scope: if k.secret.workspace_id.is_some() {
                    "workspace"
                } else {
                    "organization"
                }
                .to_owned(),
                endpoint_id: k.secret.llm_endpoint_id.clone(),
                provider: k.secret.llm_provider.clone(),
                usable: k.reason.is_none(),
                reason: k.reason.map(|r| r.as_str().to_owned()),
                translated: k.upstream.is_some(),
            })
            .collect(),
        // (C-1214) Said when the model the next turn uses is reached through translation.
        warnings: [
            (r.default_not_served, "default_model_not_served"),
            (r.override_not_served, "override_not_served"),
            (default.as_ref().is_some_and(|d| d.translated), "translated"),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, w)| w.to_owned())
        .collect(),
        default,
        override_dropped: r.override_dropped.is_some(),
    }))
}

/// (P6-MIX-1, C-1210) The models of every usable granted key that works with the default model's
/// API format, grouped by key: the default model's key first. `can_own`.
#[utoipa::path(get, path = "/agents/{agent}/models/by-key", operation_id = "listAgentModelsByKey", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = ModelKeyGroups), (status = 403, body = ErrorEnvelope),
              (status = 404, body = ErrorEnvelope), (status = 422, description = "not_hosted", body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn list_models_by_key(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<ModelKeyGroups>, ApiError> {
    let a = load_agent(&s, &c, agent).await?;
    let auth = c.workspace(&s, a.workspace_id).await?;
    require_own(&auth)?;
    if a.kind != "hosted" {
        return Err(ApiError::unprocessable(
            "not_hosted",
            "Models apply to hosted agents.",
        ));
    }
    let harness = a
        .harness
        .clone()
        .unwrap_or_else(|| s.ops().hosted.default_harness.clone());
    let llm = s.llm();
    let eff = crate::domains::secrets::gov::effective_for(&s, a.org_id).await?;
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    let mut r = model::readiness(
        &s,
        &llm,
        &mut conn,
        a.id,
        a.org_id,
        a.workspace_id,
        &harness,
    )
    .await?;
    // No connection is held across the network reads.
    drop(conn);
    model::read_default_listing(&s, &mut r).await;
    let Some(dialect) = r.default.as_ref().and_then(|d| r.keys.get(d.key)?.dialect) else {
        return Ok(Json(ModelKeyGroups {
            dialect: None,
            groups: Vec::new(),
        }));
    };
    let groups = model::key_groups(&llm, &r);
    // At most one read per key, at once; each has the LLM client's own timeout, and a failure is that
    // group's alone. Both a read that worked and one that failed are cached (`group_listing`).
    let listed = futures::future::join_all(
        groups
            .iter()
            .map(|g| model::group_listing(&s, &r.keys[g.key].secret)),
    )
    .await;
    let groups = groups
        .into_iter()
        .zip(listed)
        .filter_map(|(g, listed)| {
            let key = &r.keys[g.key];
            let ep = key.ep?;
            let mut items = Vec::new();
            let mut error = None;
            match listed {
                Ok(models) => {
                    for m in models.items {
                        if items.len() == aurora_core::limits::MODEL_ROUTE_MODELS_MAX {
                            break;
                        }
                        let harness_model_id = match &g.prefix {
                            Some(p) => format!("{p}:{}", m.id),
                            None => m.id.clone(),
                        };
                        if model::offerable(&eff, ep, &m.id)
                            && aurora_core::model_id::validate_model_id(&harness_model_id)
                        {
                            items.push(ModelKeyItem {
                                model_id: m.id,
                                harness_model_id,
                                display_name: m.display_name,
                            });
                        }
                    }
                }
                Err(code) => error = Some(code.to_owned()),
            }
            Some(ModelKeyGroup {
                secret_id: key.secret.id,
                key_name: key.secret.name.clone(),
                scope: if key.secret.workspace_id.is_some() {
                    "workspace"
                } else {
                    "organization"
                }
                .to_owned(),
                endpoint_id: ep.id.clone(),
                provider: ep.provider.clone(),
                default_key: g.default_key,
                prefix: g.prefix,
                translated: g.translated,
                items,
                error,
            })
        })
        .collect();
    Ok(Json(ModelKeyGroups {
        dialect: Some(dialect.as_str().to_owned()),
        groups,
    }))
}

/// Models selectable for the agent: usable granted keys only, allowed models only.
#[utoipa::path(get, path = "/agents/{agent}/models", operation_id = "listAgentModels", tag = "agents",
    params(("agent" = Uuid, Path, description = "Agent id")),
    responses((status = 200, body = ModelOptions), (status = 404, body = ErrorEnvelope)),
    security(("session" = []), ("api_key" = [])))]
async fn list_models(
    c: Caller,
    State(s): State<AppState>,
    Path(agent): Path<Uuid>,
) -> Result<Json<ModelOptions>, ApiError> {
    let a = load_agent(&s, &c, agent).await?;
    let harness = a
        .harness
        .clone()
        .unwrap_or_else(|| s.ops().hosted.default_harness.clone());
    let eff = crate::domains::secrets::gov::effective_for(&s, a.org_id).await?;
    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
    let cands = hosted::granted_llm_secrets(&mut conn, a.id, a.org_id, a.workspace_id).await?;
    let llm = s.llm();
    let usable = model::usable(&s, &llm, &eff, &harness, cands);
    drop(conn);
    let mut items: Vec<ModelOption> = Vec::new();
    for u in usable {
        // One entry set per endpoint (the first usable key in preference order serves it).
        if items.iter().any(|i| i.endpoint_id == u.ep.id) {
            continue;
        }
        let Some(row) = secrets::get(&s.pool, u.secret.id).await? else {
            continue;
        };
        let list = match crate::domains::secrets::service::models(&s, &row).await {
            Ok(m) => m
                .items
                .into_iter()
                .map(|m| (m.id, m.display_name))
                .collect(),
            Err(e) => {
                tracing::warn!(error = %e.code(), "model listing failed; using static list");
                let allowed = eff
                    .endpoints
                    .get(&u.ep.id)
                    .map(|e| e.allowed_models.clone())
                    .unwrap_or_default();
                u.ep.models
                    .iter()
                    .chain(u.ep.default_model.iter())
                    .filter(|m| allowed.is_empty() || allowed.contains(m))
                    .map(|m| (m.clone(), None))
                    .collect::<Vec<_>>()
            }
        };
        let dialects: Vec<String> = llm
            .provider_for(u.ep)
            .map(|p| {
                p.dialects(u.ep)
                    .iter()
                    .map(|d| d.as_str().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        for (id, display_name) in list {
            if !items
                .iter()
                .any(|i| i.endpoint_id == u.ep.id && i.model_id == id)
            {
                items.push(ModelOption {
                    endpoint_id: u.ep.id.clone(),
                    provider: u.ep.provider.clone(),
                    model_id: id,
                    display_name,
                    dialects: dialects.clone(),
                });
            }
        }
    }
    Ok(Json(ModelOptions { items }))
}
