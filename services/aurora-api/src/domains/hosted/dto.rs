use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

/// (phase 4, P4-HAR, C-420) One harness an agent may use.
#[derive(Serialize, ToSchema)]
pub struct HarnessView {
    /// `claude-code` | `codex` (| `fake` when enabled).
    pub id: String,
    pub display_name: String,
    /// Declared dialects, in preference order.
    pub dialects: Vec<String>,
    /// (P5-MODELS-1, C-882) The model roles the adapter maps (`large`, `medium`, `small`); empty = none.
    pub model_roles: Vec<String>,
    /// (FIX-225, C-1152) A message sent while a turn runs can be steered into it at the next step.
    pub steer: bool,
    /// (FIX-225, C-1152) A running tool can be moved to the background ("Send now").
    pub background_tool: bool,
    /// At least one live runner replica lists the harness (its image contains the runtime).
    pub available: bool,
}

#[derive(Serialize, ToSchema)]
pub struct HarnessList {
    pub items: Vec<HarnessView>,
    /// The harness a new hosted agent gets (`hosted.default_harness`).
    pub default: String,
}

#[derive(Serialize, ToSchema)]
pub struct SandboxProcess {
    pub id: String,
    pub name: String,
    pub state: String,
    pub busy: bool,
    pub started_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct SandboxPort {
    pub port: i32,
    pub protocol: String,
    /// (P4-PRV-1) The active preview share for this port, when one exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct SandboxView {
    pub agent_id: Uuid,
    /// unprovisioned | starting | running | stopping | stopped | failed
    pub state: String,
    pub boot_id: Option<Uuid>,
    pub runner_id: Option<Uuid>,
    pub image: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub keep_awake_reasons: Vec<String>,
    pub failure_code: Option<String>,
    pub failure_message: Option<String>,
    /// (FIX-025, C-584) The last start attempt, when there was one: when it was claimed, its last
    /// reported phase and detail, the pod's Warning events (bounded) and the runner's last
    /// progress report. Reset by every new boot.
    pub start_attempt: Option<SandboxStartAttempt>,
    /// (FIX-029, C-611) The boot's start log, newest first; true when the state is `failed` and
    /// the failed start may be retried (C-610).
    pub retryable: bool,
    /// (FIX-029, C-611) The boot's start log (phases, the failure verdict, retry notes), newest
    /// first. Reset by every new boot.
    pub start_log: Vec<StartLogEntry>,
    pub processes: Vec<SandboxProcess>,
    pub ports: Vec<SandboxPort>,
    /// (P4-PRV-1, D-145) `preview` is among `keep_awake_reasons` while this is true
    /// ("Preview in use").
    pub preview_in_use: bool,
    /// (P4-TERM, C-621) `terminal` is among `keep_awake_reasons` while this is true
    /// ("Terminal in use"); the Terminal tab's badge.
    pub terminal_in_use: bool,
    pub restart_to_update: bool,
    /// (P5-APIGAP-1, C-1046) The idle timeout after which this computer is stopped
    /// (`hosted.idle_stop_secs`); `null` when idle stop is off (0).
    pub idle_stop_after_secs: Option<u64>,
    /// (P5-REFINE-4, C-1059, D-408, D-412) The computer in words, for everyone who can use the
    /// agent: a state, flags, a fixed-vocabulary phase and times; never an address or an image.
    pub computer: ComputerView,
    /// (P6-LIM-8, C-1277 (10)) The computer's files: when an idle computer's files are due to be
    /// removed, a removal in progress or failed, the last removal.
    pub files: SandboxFiles,
}

/// (P6-LIM-8, C-1277 (10)) `SandboxView.files`.
#[derive(Serialize, ToSchema, Debug, Clone, PartialEq, Eq)]
pub struct SandboxFiles {
    /// When the files will be removed; set from the week notice until a wake, Keep or the removal.
    pub removal_due_at: Option<DateTime<Utc>>,
    /// Why they will be removed: `idle` (the retention) or `requested` (a person asked).
    pub removal_reason: Option<String>,
    /// A removal is ordered and not finished (it may wait for a runner that reaches the files).
    pub removal_pending: bool,
    /// The code of a removal that was refused; for people who administer the agent only, else null.
    pub removal_failed: Option<String>,
    /// When the files were last removed; kept until the next start reports running.
    pub removed_at: Option<DateTime<Utc>>,
    /// `idle` or `requested`.
    pub removed_reason: Option<String>,
    /// After an `idle` removal: how many days the computer had not been used.
    pub removed_idle_days: Option<i32>,
    /// After a `requested` removal: the display name of the person who asked.
    pub removed_by: Option<String>,
    /// The instance's retention in days; `0` = idle files are never removed.
    pub retention_days: u32,
    /// (FIX-375, D-596, C-1278 (2)) The computer has files saved (a removal clears this).
    pub has_files: bool,
    /// (FIX-375) When the computer was last used: it ran, was engaged, stopped or was kept.
    /// `null` when it never ran.
    pub last_used_at: Option<DateTime<Utc>>,
    /// (FIX-375) When the files go if nothing changes; `null` while the computer is in use,
    /// without files or with retention off.
    pub removal_at: Option<DateTime<Utc>>,
    /// (FIX-376, D-597) What the files take, as the computer's own supervisor measured it; `null`
    /// before the first measurement and after a removal. For display only: never a limit.
    pub used_bytes: Option<u64>,
    /// The size of the filesystem when it could be read (a volume or a CephFS share), else `null`.
    pub capacity_bytes: Option<u64>,
    /// `false`: the measurement stopped early, `used_bytes` is a lower bound.
    pub used_complete: bool,
    /// When the size was measured; `null` when it was not.
    pub used_measured_at: Option<DateTime<Utc>>,
}

impl SandboxFiles {
    /// Nothing due, ordered or removed.
    pub fn none(retention_days: u32) -> Self {
        Self {
            removal_due_at: None,
            removal_reason: None,
            removal_pending: false,
            removal_failed: None,
            removed_at: None,
            removed_reason: None,
            removed_idle_days: None,
            removed_by: None,
            retention_days,
            has_files: false,
            last_used_at: None,
            removal_at: None,
            used_bytes: None,
            capacity_bytes: None,
            used_complete: true,
            used_measured_at: None,
        }
    }
}

/// (P5-REFINE-4, C-1059) What a person sees of the computer (the header and the Computer page).
#[derive(Serialize, ToSchema, Debug, Clone, PartialEq, Eq)]
pub struct ComputerView {
    /// `off` | `starting` | `on` | `stopping` | `failed` (D-412).
    pub word: String,
    /// The computer answers: running, the supervisor connected and the harness reported ready
    /// (D-408: the header says Ready only then).
    pub ready: bool,
    /// `keep_awake_reasons` contains `turn` or `process`.
    pub working: bool,
    /// `stopped` or `unprovisioned` with no failure (the header's "Asleep").
    pub asleep: bool,
    /// The raw start phase (`claimed`, `provisioning`, `waiting_capacity`, `creating`,
    /// `booting`, `waiting_supervisor`, `ready`, …; a fixed vocabulary), shown at Expert.
    pub phase: Option<String>,
    /// Seconds until the idle stop while the computer is `on` with no keep-awake reason and idle
    /// stop is on; otherwise null. A hint: the stop arm decides.
    pub sleeps_in_secs: Option<u64>,
    /// `SandboxView.started_at` ("Started 23:55 · on").
    pub started_at: Option<DateTime<Utc>>,
    /// (C-1192, D-524) The computer is down and only a runner that is not connected can start it
    /// with the agent's files: "Waiting for its computer to come back".
    pub waiting_for_runner: bool,
}

/// The inputs of [`ComputerView::build`] (the sandbox row's facts).
pub struct ComputerFacts<'a> {
    pub state: &'a str,
    pub start_phase: Option<&'a str>,
    pub failure_code: Option<&'a str>,
    /// Every live keep-awake reason (`preview` included).
    pub reasons: &'a [String],
    pub quiet_secs: i64,
    pub idle_stop_after_secs: Option<u64>,
    pub started_at: Option<DateTime<Utc>>,
    pub waiting_for_runner: bool,
    /// (C-1289) For a warm-up nobody has used: seconds until it stops. It has no idle window.
    pub warm_stops_in: Option<i64>,
}

/// `(word, ready)` of a state and start phase (D-408, D-412).
pub fn computer_word(state: &str, start_phase: Option<&str>) -> (&'static str, bool) {
    match state {
        "starting" => ("starting", false),
        "running" if start_phase == Some("ready") => ("on", true),
        "running" => ("starting", false),
        "stopping" => ("stopping", false),
        "failed" => ("failed", false),
        // `unprovisioned`, `stopped` (and anything unknown) read as off.
        _ => ("off", false),
    }
}

impl ComputerView {
    pub fn build(f: &ComputerFacts<'_>) -> Self {
        let (word, ready) = computer_word(f.state, f.start_phase);
        let has = |r: &str| f.reasons.iter().any(|x| x == r);
        let seconds = |n: i64| u64::try_from(n.max(0)).unwrap_or(0);
        let sleeps_in_secs = match (f.warm_stops_in, f.idle_stop_after_secs) {
            // (C-1289) The countdown of an unused warm-up is its own; `warm` does not stop it.
            (Some(left), _) if word == "on" && f.reasons.iter().all(|r| r == "warm") => {
                Some(seconds(left))
            }
            (None, Some(idle)) if word == "on" && f.reasons.is_empty() => {
                Some(idle.saturating_sub(seconds(f.quiet_secs)))
            }
            _ => None,
        };
        Self {
            word: word.to_owned(),
            ready,
            working: has("turn") || has("process"),
            asleep: matches!(f.state, "stopped" | "unprovisioned") && f.failure_code.is_none(),
            phase: f.start_phase.map(str::to_owned),
            sleeps_in_secs,
            started_at: f.started_at,
            waiting_for_runner: f.waiting_for_runner,
        }
    }
}

/// (FIX-029, C-611) One entry of the boot's start log (`sandboxes.start_log`, C-612).
#[derive(Serialize, ToSchema)]
pub struct StartLogEntry {
    pub ts: DateTime<Utc>,
    /// `phase` (a runner phase report or the failure verdict) or `note` (a retry).
    pub kind: String,
    /// The phase the entry records (`starting`, `booting`, `failed`, `retry`…).
    pub phase: Option<String>,
    /// The entry's detail, sanitised at write (≤ 300 chars).
    pub detail: Option<String>,
}

/// (FIX-025, C-584) One start attempt of the agent's computer (Computer tab).
#[derive(Serialize, ToSchema)]
pub struct SandboxStartAttempt {
    /// When the API claimed the start (the attempt's clock origin).
    pub started_at: DateTime<Utc>,
    /// Last phase the runner reported (`claimed`, `waiting_capacity`, `provisioning`,
    /// `scheduling`, `creating`, `booting`, `ready`…).
    pub phase: Option<String>,
    /// The phase's detail as the runner reported it (sanitised; e.g. the scheduler's message).
    pub detail: Option<String>,
    /// Warning events of the pod and the home claim, newest first.
    pub events: Vec<String>,
    /// When the runner last reported progress.
    pub progress_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct ModelOption {
    pub endpoint_id: String,
    pub provider: String,
    pub model_id: String,
    pub display_name: Option<String>,
    pub dialects: Vec<String>,
}

/// One granted LLM key and whether the dispatcher can use it (C-500).
#[derive(Serialize, ToSchema)]
pub struct KeyReadiness {
    pub secret_id: Uuid,
    /// The key's name; shown to workspace owners only (this route is `can_own`).
    pub name: String,
    /// `organization` | `workspace`.
    pub scope: String,
    pub endpoint_id: String,
    pub provider: String,
    pub usable: bool,
    /// First failing check when not usable: `not_active` | `endpoint_unknown` |
    /// `provider_disabled` | `scope_not_permitted` | `origin_unverified` |
    /// `origin_not_compliant` | `no_shared_dialect`; null when usable.
    pub reason: Option<String>,
    /// (P6-MIX-4, C-1214) Usable only because the key's other API format is converted to the one the
    /// agent's program uses; such keys come after all the others.
    pub translated: bool,
}

/// The model the next turn would use without further input (C-500).
#[derive(Serialize, ToSchema)]
pub struct DefaultModel {
    pub endpoint_id: String,
    pub provider: String,
    pub model_id: String,
    /// `override` | `endpoint_default` | `provider_default` | `allow_list` | `static_list`.
    pub source: String,
    /// (P6-MIX-1, C-1209) The default model's key.
    pub secret_id: Uuid,
    pub key_name: String,
    /// (P6-MIX-4, C-1214) The default model's key uses another API format than the agent's program.
    pub translated: bool,
    /// (P5-MODELS-1, C-878) The role resolution of this selection, from the dispatcher's function.
    pub roles: RolesView,
    /// Agent roles dropped for the next turn (`large` | `medium` | `small`).
    pub roles_dropped: Vec<String>,
    /// (P6-MIX-1, C-1209) Why each dropped size went: `not_granted`, `dialect`, `not_allowed` or
    /// the key's readiness reason.
    pub roles_dropped_reasons: std::collections::BTreeMap<String, String>,
    /// The key each dropped size used.
    pub roles_dropped_keys: std::collections::BTreeMap<String, DroppedRoleKey>,
    /// The agent's subagent default: `inherit` or a role.
    pub subagent_model: String,
    /// `subagent_role_unset` when the named role resolves to nothing on a non-`anthropic` endpoint.
    pub subagent_warning: Option<String>,
}

/// The key a size that is left out of the next turn used.
#[derive(Serialize, ToSchema)]
pub struct DroppedRoleKey {
    pub secret_id: Uuid,
    /// Null when the key is gone, or is not one of the agent's organization or workspace.
    pub key_name: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct RolesView {
    pub large: RoleView,
    pub medium: RoleView,
    pub small: RoleView,
}

#[derive(Serialize, ToSchema)]
pub struct RoleView {
    /// The real model id.
    pub model_id: Option<String>,
    /// `agent` | `endpoint` | `none`.
    pub source: String,
    /// `role_unset` | `role_not_allowed` | `role_not_served` (C-1026) | `translated` (C-1214: the
    /// size's key uses another API format; only when there is nothing else to say); null when none.
    pub warning: Option<String>,
    /// (P6-MIX-1, C-1209) The id the agent's computer asks for this model by. This and the key's fields
    /// are null (`default_key` false) when the size has no model.
    pub harness_model_id: Option<String>,
    pub secret_id: Option<Uuid>,
    pub key_name: Option<String>,
    pub endpoint_id: Option<String>,
    pub provider: Option<String>,
    /// The size uses the default model's key.
    pub default_key: bool,
}

impl RoleView {
    /// One resolved size with its key, from the readiness the dispatcher reads.
    pub fn of(v: &super::model::RoleView, r: &super::model::Readiness<'_>) -> Self {
        let key = v
            .key
            .filter(|_| v.model_id.is_some())
            .and_then(|k| r.keys.get(k).map(|state| (k, state)));
        Self {
            model_id: v.model_id.clone(),
            source: v.source.to_owned(),
            warning: v.warning.map(str::to_owned),
            harness_model_id: v.harness_model_id.clone(),
            secret_id: key.map(|(_, k)| k.secret.id),
            key_name: key.map(|(_, k)| k.secret.name.clone()),
            endpoint_id: key.map(|(_, k)| k.secret.llm_endpoint_id.clone()),
            provider: key.map(|(_, k)| k.secret.llm_provider.clone()),
            default_key: key.is_some_and(|(i, _)| r.default.as_ref().is_some_and(|d| d.key == i)),
        }
    }
}

/// (P6-MIX-1, C-1210) One model of a key.
#[derive(Serialize, ToSchema)]
pub struct ModelKeyItem {
    /// The real model id.
    pub model_id: String,
    /// The id the agent's computer would ask for it by.
    pub harness_model_id: String,
    pub display_name: Option<String>,
}

/// (P6-MIX-1, C-1210) The models of one usable key that serves the default model's format.
#[derive(Serialize, ToSchema)]
pub struct ModelKeyGroup {
    pub secret_id: Uuid,
    pub key_name: String,
    /// `organization` | `workspace`.
    pub scope: String,
    pub endpoint_id: String,
    pub provider: String,
    /// The default model's key.
    pub default_key: bool,
    /// What the key's model ids are written with on the agent's computer; null for the default key.
    pub prefix: Option<String>,
    /// Reached through another API format than the default model's; listed after the others.
    pub translated: bool,
    /// Allowed models only.
    pub items: Vec<ModelKeyItem>,
    /// `llm_key_invalid` | `llm_endpoint_unreachable`; the group then has no items.
    pub error: Option<String>,
}

/// (P6-MIX-1, C-1210) The models of an agent's keys, for its model sizes.
#[derive(Serialize, ToSchema)]
pub struct ModelKeyGroups {
    /// The API format of the default model; null (with no groups) when no default model resolves.
    pub dialect: Option<String>,
    /// The default model's key first.
    pub groups: Vec<ModelKeyGroup>,
}

#[derive(Serialize, ToSchema)]
pub struct ModelReadiness {
    pub harness: String,
    /// In the order the dispatcher considers them.
    pub keys: Vec<KeyReadiness>,
    /// Null when no model resolves (`no_default_model`) or no key is usable.
    pub default: Option<DefaultModel>,
    /// An agent model override exists but is not usable (the next turn drops it with a notice).
    pub override_dropped: bool,
    /// (C-1026, D-372) Readiness warnings, empty when none: `default_model_not_served` (the endpoint's
    /// default is not served by the key and was skipped), `override_not_served` (the agent's model is not
    /// in the key's list; it is still used), `translated` (C-1214: the default model's key uses another
    /// API format than the agent's program). Additive: clients ignore unknown values.
    pub warnings: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ModelOptions {
    pub items: Vec<ModelOption>,
}

/// (FIX-029, C-613/C-614) One start failure of an agent's sandbox — the C-586 shape; the admin
/// route adds `runner_id`.
#[derive(Serialize, ToSchema)]
pub struct AgentStartFailure {
    pub id: Uuid,
    pub sandbox_id: Uuid,
    /// The runner that hosted the failed attempt (C-614 admin route only; `null` for a legacy
    /// row whose runner was deleted).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner_id: Option<Uuid>,
    pub agent_id: Uuid,
    /// The failure code (`10 §Failure semantics`; e.g. `supervisor_unreachable`).
    pub code: String,
    /// Human reason, sanitised (never a secret).
    pub message: String,
    /// The start attempt's last phase.
    pub phase: Option<String>,
    /// Warning events of the pod / home claim, newest first.
    pub events: Vec<String>,
    /// Seconds the attempt ran before it failed.
    pub elapsed_secs: Option<i32>,
    pub created_at: DateTime<Utc>,
}

#[derive(Serialize, ToSchema)]
pub struct AgentStartFailures {
    pub items: Vec<AgentStartFailure>,
}

#[cfg(test)]
mod computer_tests {
    use super::*;

    const STATES: [&str; 6] = [
        "unprovisioned",
        "starting",
        "running",
        "stopping",
        "stopped",
        "failed",
    ];
    const PHASES: [Option<&str>; 6] = [
        None,
        Some("claimed"),
        Some("creating"),
        Some("waiting_supervisor"),
        Some("booting"),
        Some("ready"),
    ];

    fn facts<'a>(
        state: &'a str,
        phase: Option<&'a str>,
        failure: Option<&'a str>,
        reasons: &'a [String],
    ) -> ComputerFacts<'a> {
        ComputerFacts {
            state,
            start_phase: phase,
            failure_code: failure,
            reasons,
            quiet_secs: 10,
            idle_stop_after_secs: Some(900),
            started_at: None,
            waiting_for_runner: false,
            warm_stops_in: None,
        }
    }

    /// Every state × start phase × failure: the word, `ready` and `asleep`.
    #[test]
    fn word_ready_asleep_table() {
        for state in STATES {
            for phase in PHASES {
                for failure in [None, Some("sandbox_start_failed")] {
                    let v = ComputerView::build(&facts(state, phase, failure, &[]));
                    let want_word = match (state, phase) {
                        ("unprovisioned" | "stopped", _) => "off",
                        ("starting", _) => "starting",
                        ("running", Some("ready")) => "on",
                        ("running", _) => "starting",
                        ("stopping", _) => "stopping",
                        ("failed", _) => "failed",
                        _ => unreachable!(),
                    };
                    let ctx = format!("{state} {phase:?} {failure:?}");
                    assert_eq!(v.word, want_word, "{ctx}");
                    assert_eq!(
                        v.ready,
                        state == "running" && phase == Some("ready"),
                        "{ctx}"
                    );
                    assert_eq!(
                        v.asleep,
                        matches!(state, "stopped" | "unprovisioned") && failure.is_none(),
                        "{ctx}"
                    );
                    assert_eq!(v.phase.as_deref(), phase, "{ctx}");
                }
            }
        }
    }

    #[test]
    fn working_is_a_turn_or_a_process() {
        for (reasons, working) in [
            (vec!["turn"], true),
            (vec!["process"], true),
            (vec!["watch", "terminal"], false),
            (vec![], false),
        ] {
            let reasons: Vec<String> = reasons.into_iter().map(str::to_owned).collect();
            let v = ComputerView::build(&facts("running", Some("ready"), None, &reasons));
            assert_eq!(v.working, working, "{reasons:?}");
        }
    }

    #[test]
    fn sleeps_in_counts_down_only_when_on_and_idle() {
        let on = |quiet: i64, idle: Option<u64>, reasons: &[String]| {
            ComputerView::build(&ComputerFacts {
                quiet_secs: quiet,
                idle_stop_after_secs: idle,
                ..facts("running", Some("ready"), None, reasons)
            })
            .sleeps_in_secs
        };
        assert_eq!(on(10, Some(900), &[]), Some(890));
        assert_eq!(on(1000, Some(900), &[]), Some(0), "never below 0");
        assert_eq!(on(-5, Some(900), &[]), Some(900), "clock skew reads as 0");
        assert_eq!(on(10, None, &[]), None, "idle stop off");
        assert_eq!(on(10, Some(900), &["terminal".to_owned()]), None);
        assert_eq!(on(10, Some(900), &["preview".to_owned()]), None);
        // Not on: no countdown.
        let starting = ComputerView::build(&facts("running", Some("booting"), None, &[]));
        assert_eq!(starting.sleeps_in_secs, None);
        let off = ComputerView::build(&facts("stopped", None, None, &[]));
        assert_eq!(off.sleeps_in_secs, None);
    }
}
