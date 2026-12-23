//! W5 runner plane messages (`runner/1`). Normative: `docs/16-wire-protocols.md` §W5.
//!
//! Work-item and report bodies are shared with the W6 supervisor channel
//! (`crate::supervisor`), which carries the same bodies without the
//! `sandbox_id`/`boot_id` envelope.

use std::collections::BTreeMap;

use aurora_core::limits;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::common::{
    SecretString, Validate, ValidationError, check_bytes, check_chars, check_max, json_len,
};
use crate::open_vocab;
use crate::vocab::{BoundedString, OPEN_VOCAB_MAX};

/// Max reports per `POST /reports`.
pub const MAX_REPORTS_PER_BATCH: usize = 200;
/// Max serialized size of a `POST /reports` body (1 MiB).
pub const MAX_REPORTS_BODY: usize = 1024 * 1024;
/// (C-1286, D-605) The most bytes one `detail` event's `body` takes as a JSON string.
pub const DETAIL_BODY_MAX: usize = 64 * 1024;
/// Max `wait_secs` of `POST /work`.
pub const MAX_WAIT_SECS: u32 = limits::RUNNER_POLL_WAIT.as_secs() as u32;
/// Provisional bound for free-text error/status messages (not in the limits registry).
pub const MAX_MESSAGE_CHARS: usize = 2_000;
/// Gate stdout captured and reported (`12 §Process manager`: ≤ 16 KiB).
pub const MAX_GATE_OUTPUT: usize = 16 * 1024;
/// Provisional bound for `watch.fired.detail` (not in the limits registry).
pub const MAX_WATCH_DETAIL: usize = limits::PROCESS_TAIL;
/// Max bytes of a work-item `home.sync` part.
pub const MAX_HOME_SYNC_PART: usize = limits::HOME_SYNC_PART_MAX;
/// Max turn text (chars).
pub const MAX_TURN_TEXT: usize = limits::TURN_TEXT_MAX;
/// Max attachments per delivered turn.
pub const MAX_TURN_ATTACHMENTS: usize = limits::ATTACH_IN_COUNT as usize;

/// Attachment upload headers (`POST /attachments`).
pub const HDR_SANDBOX: &str = "x-aurora-sandbox";
pub const HDR_BOOT: &str = "x-aurora-boot";
pub const HDR_CONVERSATION: &str = "x-aurora-conversation";
pub const HDR_TURN: &str = "x-aurora-turn";
pub const HDR_FILENAME: &str = "x-aurora-filename";
pub const HDR_CAPTION: &str = "x-aurora-caption";
pub const HDR_REPLICA: &str = "x-aurora-replica";

/// UUIDv5 namespace for reports the runner derives from supervisor frames (spec fix S-07).
pub const NAMESPACE_AURORA_REPORT: Uuid =
    Uuid::from_u128(0x6f1c_2a58_9d3e_5b47_8c10_a7e4_52d9_b3f6);

/// Deterministic `report_id = UUIDv5(NAMESPACE_AURORA_REPORT, "<boot_id>:<seq>")`.
pub fn frame_report_id(boot_id: Uuid, seq: u64) -> Uuid {
    Uuid::new_v5(
        &NAMESPACE_AURORA_REPORT,
        format!("{boot_id}:{seq}").as_bytes(),
    )
}

open_vocab! {
    /// Result of applying one report.
    pub enum ReportStatus {
        Applied = "applied",
        Duplicate = "duplicate",
        Fenced = "fenced",
        Invalid = "invalid",
    }
}
open_vocab! {
    pub enum HomeDurability { Resident = "resident", Snapshot = "snapshot" }
}
open_vocab! {
    // (phase 4, P4-HAR, D-122) `codex` is the pinned OpenAI Codex CLI. (phase 5, P5-HARN, D-361)
    // `pi`, `goose` and `opencode` are the other three.
    pub enum HarnessId {
        ClaudeCode = "claude-code", Codex = "codex", Pi = "pi", Goose = "goose",
        Opencode = "opencode", Fake = "fake",
    }
}
open_vocab! {
    pub enum DesiredState { Running = "running", Stopped = "stopped", Deleted = "deleted" }
}
open_vocab! {
    pub enum StopReason {
        Idle = "idle", Cap = "cap", Evict = "evict",
        Restart = "restart", Delete = "delete", Failure = "failure",
        // (phase 2, RFE-006) the agent is effectively frozen: park, keep the home volume.
        Frozen = "frozen",
    }
}
open_vocab! {
    pub enum HomeSyncKind {
        Skills = "skills", Memory = "memory", RenderInputs = "render_inputs",
        Tools = "tools",
        // (phase 5, P5-GUIDE-2, C-643) The app folders `.aurora/apps/<app_id>/<file>`.
        Apps = "apps",
        // (phase 6, P6-TPL-6, C-1143) The agent's template helper files, projected read-only at
        // `.aurora/helpers/<path>`; a managed root the supervisor prunes at commit.
        Helpers = "helpers",
        // (phase 6, FIX-360, D-582, C-1272) Pieces of a text file of the `apps` or `helpers`
        // kind that is larger than one part; the supervisor joins them. An older supervisor
        // ignores the kind (an unknown one), so it never writes a piece as a file.
        FilePieces = "file_pieces",
        // (phase 4, P4-PRV-1, D-144) The active preview shares; held in supervisor memory only.
        Previews = "previews",
        Manifest = "manifest", Final = "final",
    }
}
open_vocab! {
    pub enum SandboxState {
        Running = "running", Stopped = "stopped", Failed = "failed", Held = "held",
        // (FIX-025, D-158, C-580) start progress: `reason_code` is the phase, `message` the
        // detail; renews the API's start lease while the runner is still working on the boot.
        Starting = "starting",
    }
}
open_vocab! {
    pub enum TurnStatus { Done = "done", Failed = "failed", Aborted = "aborted" }
}
open_vocab! {
    pub enum SteerOutcome {
        Delivered = "delivered", Missed = "missed", Refused = "refused",
    }
}
open_vocab! {
    pub enum SendNowOutcome {
        Moved = "moved", NothingRunning = "nothing_running", Unsupported = "unsupported",
    }
}
open_vocab! {
    pub enum GateOutcome { Quiet = "quiet", Wake = "wake", Failed = "failed" }
}
open_vocab! {
    /// Provisional: the states are not enumerated in `16`; taken from `11`/`12` prose.
    pub enum ProcessStatus {
        Running = "running", Exited = "exited", Parked = "parked", Lost = "lost",
    }
}

/// Short open-vocabulary string (error/reason codes, capability names).
pub type Code = BoundedString<OPEN_VOCAB_MAX>;

// ---------------------------------------------------------------- register

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Range {
    pub min: u32,
    pub max: u32,
}

/// Per-sandbox resource defaults of a runner (FIX-011, D-90).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxDefaults {
    pub cpu_millis: u32,
    pub memory_mib: u32,
    pub pids: u32,
    pub home_gib: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResourceRanges {
    pub cpu: Range,
    pub memory_mib: Range,
    pub pids: Range,
    pub home_gib: Range,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunnerCapabilities {
    pub backend: String,
    pub home_durability: HomeDurability,
    pub resources: ResourceRanges,
    pub max_sandboxes: u32,
    pub harnesses: Vec<HarnessId>,
    pub max_attachment_bytes: u64,
    /// The sandbox image this runner starts (`runner.image`); the single source of truth the
    /// API reports in `SandboxView.image`. Absent from older runners.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// `runner.held_awake_ceiling` (docs/11 §Stop): running-but-idle sandboxes above this make
    /// due-work evict for a waiting start. Absent from older runners: the API derives
    /// `max(1, max_sandboxes − 1)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_awake_ceiling: Option<u32>,
    /// (FIX-011, D-90) The runner's configured sandbox defaults (`runner.sandbox_cpus`,
    /// `sandbox_memory_mib`, `sandbox_pids`, `home_gib`): the API uses them when neither the
    /// agent nor the org overrides a resource axis. Absent from older runners.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defaults: Option<SandboxDefaults>,
    /// (phase 1, RFE-003) Capabilities the sandbox image declares in its
    /// `org.aurora.capabilities` label (docs/11 §The boot document); phase 1 defines
    /// `browser`. Open vocabulary; absent = none (fail closed, also for older runners).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_capabilities: Vec<String>,
    /// (phase 4, P4-PRV-2, D-147) The runner opened the relay-facing stream listener :4108 and
    /// speaks the W18 stream frames; the API places no preview share on a runner without it.
    /// Absent (false) from older runners.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub previews: bool,
    /// (P4-PRV-2, `16 §W18`) The stream listener speaks TLS (`runner.stream_tls`): the API
    /// dials `wss://` instead of `ws://` in the runner endpoint it gives the relay. Absent
    /// (false) from older runners — matches the default off in-cluster.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stream_tls: bool,
    /// (phase 4, P4-TERM, D-161, C-623) The runner opened :4108 for terminals too and speaks
    /// the W19 `pty.*` frames (grant redemption `kind: "terminal"`); the API serves no
    /// terminal route against a runner without it. Absent (false) from older runners.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal: bool,
    /// (phase 5, P5-FILES-1, D-316) The runner redeems `kind: "files"` grants (`auf_`) and speaks
    /// the W20 `exec.*` frames in mode `sftp` (`16 §W21`); the API serves no Files route against a
    /// runner without it (`files_not_supported`, reason `runner`). Absent (false) from older
    /// runners, which refuse the unknown grant kind.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub files: bool,
    /// (phase 5, P4-SSH-2, D-239) The runner redeems `kind: "ssh"` grants (`auz_`) and speaks the
    /// W20 `exec.*` frames in modes `shell`/`exec`/`sftp` with `tty` (`16 §W20`); the API's
    /// registration answer enables them (`RunnerConfig::ssh_enabled`) only for a runner with it.
    /// Absent (false) from older runners, which refuse the unknown grant prefix.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ssh: bool,
    /// (C-1192, D-524) Kubernetes: the sandbox namespace and its uid (`<name>/<uid>`), which says
    /// which home claims this runner can see. A start for a sandbox with a home elsewhere never
    /// goes to it. Absent from older runners, from other backends and from a runner that may not
    /// read its namespace: it then keeps only the homes it already holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_location: Option<String>,
    /// (P6-LIM-8, C-1277, SEC-206) The runner carries out a `home.delete` order. Older runners skip
    /// the unknown item kind and would loop on it, so the API hands the order only to a runner
    /// that says so. Absent (false) from older runners.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub home_delete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterRequest {
    pub version: String,
    pub backend: String,
    pub capabilities: RunnerCapabilities,
    pub advertised_host: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunnerConfig {
    pub poll_wait_secs: u32,
    pub reconcile_interval_secs: u32,
    pub orphan_grace_secs: u32,
    pub idle_stop_secs: u32,
    /// (phase 4, P4-PRV-2, D-147) When true the runner must open the relay-facing
    /// stream listener :4108 and speak the W18 stream frames. Absent (false) for
    /// older runners, so legacy runners never open the port.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub previews: bool,
    /// (phase 4, P4-TERM, D-161) When true the runner must open the stream listener
    /// :4108 for terminal grants too and speak the W19 `pty.*` frames. Absent (false)
    /// for older runners. The listener opens when **either** flag is set (C-623).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal: bool,
    /// (phase 5, P4-SSH-2, D-239) When true (instance `ssh.enabled` and the runner advertised
    /// `ssh`) the runner opens :4108 and redeems `auz_` SSH grants. Absent (false) for older
    /// runners and when SSH is off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ssh_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterResponse {
    pub runner_id: Uuid,
    pub replica_id: Uuid,
    pub protocol: u32,
    pub config: RunnerConfig,
}

impl Validate for RegisterRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        check_chars("version", &self.version, 64)?;
        check_chars("backend", &self.backend, 64)?;
        check_chars("advertised_host", &self.advertised_host, 255)?;
        if let Some(l) = &self.capabilities.home_location {
            check_chars("home_location", l, 255)?;
        }
        check_max("harnesses", self.capabilities.harnesses.len(), 32)
    }
}

// -------------------------------------------------------------------- work

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Capacity {
    pub running: u32,
    pub max: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkRequest {
    pub wait_secs: u32,
    pub capacity: Capacity,
}

impl Validate for WorkRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        check_max("wait_secs", self.wait_secs as usize, MAX_WAIT_SECS as usize)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkResponse {
    pub items: Vec<WorkItem>,
    /// True only for the oldest live replica of the runner, computed at poll time (S-08).
    #[serde(default)]
    pub reconciler: bool,
    /// (phase 5, P5-REFINE-4, C-1057, D-416) The stream listener's flags, re-decided at every
    /// poll from the live configuration with the same rules as `RunnerConfig` at registration.
    /// Absent from an older API: the runner then keeps what its registration said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streams: Option<StreamsConfig>,
}

/// (phase 5, P5-REFINE-4, C-1057) The three flags of `RunnerConfig` that decide the :4108
/// stream listener, answered again at every `POST /work`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamsConfig {
    #[serde(default)]
    pub previews: bool,
    #[serde(default)]
    pub terminal: bool,
    #[serde(default)]
    pub ssh_enabled: bool,
}

impl StreamsConfig {
    /// Whether the :4108 listener must be open (C-623: either feature opens it).
    pub fn listener_on(self) -> bool {
        self.previews || self.terminal || self.ssh_enabled
    }
}

/// `[key, value]` pairs, as on the wire.
pub type Pairs = Vec<(String, String)>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxResources {
    pub cpu_millis: u32,
    pub memory_mib: u32,
    pub pids: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxSpec {
    pub image: String,
    pub env: Pairs,
    /// base64url
    pub boot_secret: SecretString,
    pub home_ref: String,
    pub home_gib: u32,
    pub resources: SandboxResources,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxStart {
    pub spec: SandboxSpec,
    /// (FIX-025, D-158, C-580) Bound on the whole start (provisioning, capacity wait, image
    /// pull, container start) the runner must respect; absent from an older API: the runner's
    /// own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_timeout_secs: Option<u32>,
}

/// (FIX-025, C-580) At most this many pod Warning events ride on a `sandbox.status`.
pub const MAX_STATUS_EVENTS: usize = 5;
/// (FIX-025, C-580) Bound of one event line.
pub const MAX_STATUS_EVENT_CHARS: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxStop {
    pub reason: StopReason,
    pub grace_secs: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HomeSyncPart {
    pub kind: HomeSyncKind,
    /// Entry shape per part kind is defined in `12 §Sync protocol` (not typed here).
    pub entries: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HomeSync {
    pub generation: u64,
    pub part_index: u32,
    pub part_count: u32,
    pub part: HomeSyncPart,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_ref: Option<String>,
    pub epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelChoice {
    pub provider: String,
    pub endpoint_id: String,
    pub base_url: String,
    pub dialect: String,
    pub model: String,
    pub effort: String,
    pub client_env: Pairs,
    /// (P5-MODELS-1, C-877) The **resolved** roles of the endpoint (an unset role is absent). Absent from an
    /// older peer, and for a harness that declares no roles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<ModelRoleIds>,
    /// (C-877) `large` | `medium` | `small`: the role subagents without a model of their own use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_role: Option<String>,
    /// (C-877) Metadata of the default model and of the resolved roles only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_meta: Option<Vec<ModelMeta>>,
    /// (P6-MIX-1, C-1208, C-1212) One per other key a resolved role uses. The supervisor's model router sends a
    /// request whose model starts with a route's `<prefix>:` to that key, as what follows it. Absent (never
    /// empty) when no role uses another key, and from an older peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routes: Option<Vec<ModelRoute>>,
    /// (P6-MIX-1, C-1208, C-1212) The key of the default route. Its presence is what asks the supervisor to run
    /// the model router for this turn; sent only to a boot that reported `model_router`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_secret_id: Option<Uuid>,
    /// (P6-MIX-4, C-1214) The format the default key's endpoint speaks, when it is not `dialect` (the
    /// harness's): the model router translates. `base_url` and `client_env` are then the endpoint's in
    /// this format. Sent only to a boot that reported `model_translation`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_dialect: Option<String>,
}

/// (P6-MIX-1, C-1208) One other key's route. Every field is chosen by the API; the supervisor re-checks them
/// before use (SEC-122).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelRoute {
    /// `^[a-z0-9-]{1,32}$`, unique among the turn's routes. `<prefix>:` is this route's reserved namespace.
    pub prefix: String,
    pub secret_id: Uuid,
    pub endpoint_id: String,
    pub provider: String,
    pub base_url: String,
    pub dialect: String,
    /// Placeholders only.
    pub client_env: Pairs,
    /// The real model ids of this route, the key's roles first, then its allowed listing: what an adapter may
    /// list for its harness. The router does not filter by it.
    pub models: Vec<String>,
}

/// (P6-MIX-1, C-1208) The capability a supervisor reports (`SupervisorReady.harness.capabilities`) when it can
/// run the model router.
pub const MODEL_ROUTER_CAPABILITY: &str = "model_router";

/// (P6-MIX-4, C-1214) The capability a supervisor reports when its model router also translates
/// between API formats. A route in another format than the harness's, the default's included, is sent
/// only to a boot that reported it.
pub const MODEL_TRANSLATION_CAPABILITY: &str = "model_translation";

/// (C-877) Resolved role models; every id matches `MODEL_ID_PATTERN` (the supervisor re-checks, SEC-122).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelRoleIds {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub large: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub medium: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub small: Option<String>,
}

impl ModelRoleIds {
    /// `(role, model)` pairs of the set roles, largest first.
    pub fn set(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("large", self.large.as_deref()),
            ("medium", self.medium.as_deref()),
            ("small", self.small.as_deref()),
        ]
        .into_iter()
        .filter_map(|(r, m)| m.map(|m| (r, m)))
    }

    pub fn is_empty(&self) -> bool {
        self.set().next().is_none()
    }
}

/// (C-877) What the operator told the endpoint about a model the harness may not recognise by id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelMeta {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
}

/// (C-882) The roles each harness maps (`12 §Harness interface`): the supervisor's declaration
/// (`HarnessCapabilities.model_roles`) and the API's `/v1/harnesses` read the same table, and a
/// test keeps the adapters equal to it.
pub fn harness_model_roles(harness: &str) -> &'static [&'static str] {
    match harness {
        // goose: `subagent_role` -> `GOOSE_SUBAGENT_MODEL` (any of the three roles can be the one).
        // opencode: `roles.small` -> `small_model`, `subagent_role` -> `agent.general.model`.
        "claude-code" | "goose" | "opencode" => &["large", "medium", "small"],
        _ => &[],
    }
}

/// (C-1152, FIX-225) What a harness can do with a message that arrives while its turn runs, in the
/// mode its adapter uses. `steer`: hand it to the running turn at the next tool boundary.
/// `background_tool`: move the running tool to the background so the turn goes on ("Send now").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnControls {
    pub steer: bool,
    pub background_tool: bool,
}

/// The one table of [`TurnControls`] per harness id, probed against each pinned CLI
/// (`docs/12 §Turn controls by harness`). The API's `HarnessView` and the chat cards read only this;
/// a supervisor test keeps every adapter's `capabilities()` equal to it. Unknown ids can do neither.
pub fn harness_turn_controls(harness: &str) -> TurnControls {
    match harness {
        // claude-code: a second stream-json user line is taken at the next tool boundary and
        // echoed (`--replay-user-messages`); pi: a `prompt` with `streamingBehavior: "steer"`.
        // Neither CLI has an interface that backgrounds a running tool.
        "claude-code" | "pi" => TurnControls {
            steer: true,
            background_tool: false,
        },
        // The scripted test harness supports both (`[[steer-accept]]`, a tool it can background).
        "fake" => TurnControls {
            steer: true,
            background_tool: true,
        },
        // codex / goose / opencode run one `exec`/`run` child per turn whose stdin is the prompt:
        // nothing can be handed to a run in this mode (other modes are noted in docs/12).
        _ => TurnControls {
            steer: false,
            background_tool: false,
        },
    }
}

#[cfg(test)]
mod turn_controls_tests {
    use super::*;

    #[test]
    fn the_table_and_unknown_ids() {
        let c = |h| {
            let t = harness_turn_controls(h);
            (t.steer, t.background_tool)
        };
        assert_eq!(c("claude-code"), (true, false));
        assert_eq!(c("pi"), (true, false));
        assert_eq!(c("codex"), (false, false));
        assert_eq!(c("goose"), (false, false));
        assert_eq!(c("opencode"), (false, false));
        assert_eq!(c("fake"), (true, true));
        assert_eq!(c("nope"), (false, false));
        assert_eq!(c(""), (false, false));
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Recall {
    pub index: String,
    pub snippets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnInput {
    pub text: String,
    pub speaker_label: String,
    pub door: String,
    pub recall: Recall,
    pub notices: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentRef {
    pub attachment_id: Uuid,
    pub filename: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Gate {
    pub command: String,
    pub timeout_secs: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TurnDeliver {
    pub conversation_id: Uuid,
    pub turn_id: Uuid,
    pub session: SessionInfo,
    pub model: ModelChoice,
    /// `auc_…`
    pub context_credential: SecretString,
    pub input: TurnInput,
    pub attachments: Vec<AttachmentRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<Gate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnMessage {
    pub turn_id: Uuid,
    pub followup_id: Uuid,
    pub text: String,
    pub speaker_label: String,
    /// The files sent with the message. They arrive in the running turn's inbox, ahead of this
    /// frame.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnRef {
    pub turn_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnNotice {
    pub turn_id: Uuid,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionRelease {
    pub conversation_id: Uuid,
}

/// (phase 2, RFE-010) Delete the stored harness session files of one gone conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionPurge {
    pub conversation_id: Uuid,
    pub session_ref: String,
    /// (phase 4, P4-HAR, D-153) The harness that created the session: its adapter deletes the
    /// files. Absent = the sandbox's own harness (older API, and rows queued before a switch
    /// recorded it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
}

/// (phase 2, RFE-010) Outcome of a [`SessionPurge`]; `ok = false` keeps the purge pending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionPurged {
    pub conversation_id: Uuid,
    pub session_ref: String,
    pub ok: bool,
}

/// (FIX-253 review) Outcome of a [`SessionRelease`]: `ok = true` means the conversation's harness
/// session is released (its background work with it); `ok = false` means a turn is still running
/// and the release waits for it — the request is re-sent after its lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionReleased {
    pub conversation_id: Uuid,
    pub ok: bool,
}

/// (phase 4, P4-PRV-1, D-145) On-demand start of a share's app: the work item the API enqueues
/// when the share's port is not listening. The command text never travels on the wire: the
/// supervisor looks the command up in its in-memory share list (home-sync part `previews`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewStart {
    pub share_id: Uuid,
}

/// The frame the runner forwards to the supervisor: only the port, resolved from the share
/// (`16 §W5`); the supervisor refuses an unknown port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewStartFrame {
    pub port: u16,
}

// ------------------------------------------------------- preview byte streams (W18)

/// Max bytes of one binary stream-data frame payload (`PREVIEW_CHUNK`, docs/16 §W18).
pub const PREVIEW_CHUNK_MAX: usize = limits::PREVIEW_CHUNK;

/// The runner asks its supervisor to open a byte stream to a loopback port of the sandbox
/// (`16 §W18` leg 2). Outside the seq/ack lineage (`seq: 0`); stream ids are allocated by the
/// runner, increasing per channel connection. `window` is the sender's credit window
/// (`PREVIEW_STREAM_WINDOW`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamOpen {
    pub stream_id: u32,
    pub port: u16,
    pub window: u32,
}

/// The supervisor accepted a stream; `window` is its own credit window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamOpened {
    pub stream_id: u32,
    pub window: u32,
}

/// The supervisor refused a stream (`16 §W18`): the port is not in its share list
/// (`not_shared`), the loopback connect failed or timed out (`refused`/`timeout`) or a
/// `PREVIEW_STREAMS_PER_SANDBOX` limit hit (`limit`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamRefused {
    pub stream_id: u32,
    pub reason: StreamRefuseReason,
}

open_vocab! {
    /// Why a supervisor refused a stream (`16 §W18`).
    pub enum StreamRefuseReason {
        NotShared = "not_shared",
        Refused = "refused",
        Timeout = "timeout",
        Limit = "limit",
    }
}

/// Credit returned after bytes were written onward; a sender stops at zero unacknowledged
/// bytes. Control frames are never blocked by data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamCredit {
    pub stream_id: u32,
    pub bytes: u32,
}

/// A stream ended. Outside the seq/ack lineage; byte counts are informational (metrics only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamClose {
    pub stream_id: u32,
    pub reason: StreamCloseReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_out: Option<u64>,
}

open_vocab! {
    /// Why a stream ended (`16 §W18`).
    pub enum StreamCloseReason {
        Eof = "eof",
        Reset = "reset",
        Idle = "idle",
        Lifetime = "lifetime",
        ChannelLost = "channel_lost",
        /// A protocol violation (over-window data, unknown id, double open) closed the stream.
        Error = "error",
    }
}

impl Validate for StreamOpen {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.port < 1024 {
            return Err(ValidationError::Invalid {
                field: "port",
                reason: "must be 1024..=65535",
            });
        }
        if self.window == 0 {
            return Err(ValidationError::Invalid {
                field: "window",
                reason: "must be greater than zero",
            });
        }
        Ok(())
    }
}

impl Validate for StreamCredit {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.bytes == 0 {
            return Err(ValidationError::Invalid {
                field: "bytes",
                reason: "must be greater than zero",
            });
        }
        Ok(())
    }
}

// ---------------------------------------------------- terminal PTY frames (W19, P4-TERM, C-619)

/// Max bytes of one binary terminal-data frame payload (`TERMINAL_CHUNK`, docs/16 §W19).
pub const TERMINAL_CHUNK_MAX: usize = limits::TERMINAL_CHUNK;

/// The runner asks its supervisor to spawn the image shell in a PTY (`16 §W19` leg 2, C-619).
/// Outside the seq/ack lineage (`seq: 0`); pty ids are allocated by the runner, increasing per
/// channel connection. `window` is the sender's credit window (`TERMINAL_STREAM_WINDOW`);
/// `cols`/`rows` seed the PTY's `TIOCSWINSZ`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PtyOpen {
    pub pty_id: u32,
    pub window: u32,
    pub cols: u16,
    pub rows: u16,
    /// (FIX-138) The shell the person chose; absent (an older runner) = bash. An enumerated
    /// value, never a path: the supervisor maps it to a fixed binary.
    #[serde(default)]
    pub shell: PtyShell,
    /// (FIX-138 item 1b, D-247 (e), C-750 (4)) The model each terminal harness would run;
    /// absent (an older API or runner) = the CLIs' own defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Box<TerminalModels>>,
}

/// (FIX-138 item 1b, C-750 (4)) One entry per terminal harness enabled on the instance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalModels {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_code: Option<TerminalModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<TerminalModel>,
    /// (phase 5, P5-HARN, C-1015) The three added harnesses; absent from an older API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi: Option<TerminalModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goose: Option<TerminalModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode: Option<TerminalModel>,
}

impl TerminalModels {
    /// The harness ids that can have an entry, in one place (no per-harness branches elsewhere).
    pub const HARNESSES: [&'static str; 5] = ["claude-code", "codex", "pi", "goose", "opencode"];

    fn slot(&mut self, harness: &str) -> Option<&mut Option<TerminalModel>> {
        match harness {
            "claude-code" => Some(&mut self.claude_code),
            "codex" => Some(&mut self.codex),
            "pi" => Some(&mut self.pi),
            "goose" => Some(&mut self.goose),
            "opencode" => Some(&mut self.opencode),
            _ => None,
        }
    }

    /// The entry of `harness` (`None` for an id that is no terminal harness).
    pub fn get(&self, harness: &str) -> Option<&TerminalModel> {
        match harness {
            "claude-code" => self.claude_code.as_ref(),
            "codex" => self.codex.as_ref(),
            "pi" => self.pi.as_ref(),
            "goose" => self.goose.as_ref(),
            "opencode" => self.opencode.as_ref(),
            _ => None,
        }
    }

    /// Sets the entry of `harness`; `false` for an id that is no terminal harness.
    pub fn set(&mut self, harness: &str, entry: Option<TerminalModel>) -> bool {
        match self.slot(harness) {
            Some(s) => {
                *s = entry;
                true
            }
            None => false,
        }
    }

    /// Whether no harness has an entry.
    pub fn is_empty(&self) -> bool {
        Self::HARNESSES.iter().all(|h| self.get(h).is_none())
    }
}

/// Exactly one of `choice` / `unavailable` is present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalModel {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<ModelChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<TerminalModelUnavailable>,
}

/// Why a terminal harness has no model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalModelUnavailable {
    /// The agent has no usable LLM key for the harness.
    NoKey,
    /// No model is chosen for the agent.
    NoModel,
}

/// (FIX-138) The terminal's shell choice (`12 §Terminal`, `16 §W19`, `05` `?shell=`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PtyShell {
    #[default]
    Bash,
    Zsh,
}

impl PtyShell {
    /// Wire/query spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
        }
    }

    /// Parses the API's `?shell=` value: exactly `bash` or `zsh`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            _ => None,
        }
    }
}

/// The supervisor accepted a PTY; `window` is its own credit window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PtyOpened {
    pub pty_id: u32,
    pub window: u32,
}

/// The supervisor refused a PTY (`16 §W19`): the terminal feature is off there (`disabled`),
/// a `TERMINALS_PER_SANDBOX` limit hit (`limit`) or the spawn failed (`error`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PtyRefused {
    pub pty_id: u32,
    pub reason: PtyRefuseReason,
}

open_vocab! {
    /// Why a supervisor refused a PTY (`16 §W19`).
    pub enum PtyRefuseReason {
        Disabled = "disabled",
        Limit = "limit",
        Error = "error",
    }
}

/// The runner re-sizes a PTY: `TIOCSWINSZ` on the supervisor side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PtyResize {
    pub pty_id: u32,
    pub cols: u16,
    pub rows: u16,
}

/// Credit returned after bytes were written onward (the W18 shape, per PTY).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PtyCredit {
    pub pty_id: u32,
    pub bytes: u32,
}

/// A PTY session ended. Outside the seq/ack lineage; byte counts are informational (metrics
/// only, never logged).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PtyClose {
    pub pty_id: u32,
    pub reason: PtyCloseReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_out: Option<u64>,
}

open_vocab! {
    /// Why a PTY session ended (`16 §W19`).
    pub enum PtyCloseReason {
        Eof = "eof",
        /// The shell exited while the leg was open (the child hung up).
        Hangup = "hangup",
        Idle = "idle",
        Lifetime = "lifetime",
        ChannelLost = "channel_lost",
        /// A protocol violation (over-window data, unknown id, double open) closed the PTY.
        Error = "error",
    }
}

// ------------------------------------------------ exec frames (W20 leg 2, P5-FILES-1, D-316)

open_vocab! {
    /// What an exec runs (`16 §W20` leg 2, `12 §SSH channels`). P5-FILES-1 implements `sftp`
    /// only; the others are answered `exec.refused { unsupported }` until P4-SSH-2.
    pub enum ExecMode {
        Shell = "shell",
        Exec = "exec",
        Sftp = "sftp",
    }
}

/// The PTY a `tty` exec runs under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExecTty {
    pub term: String,
    pub cols: u16,
    pub rows: u16,
}

/// The runner asks its supervisor to start an exec (`16 §W20` leg 2). Outside the seq/ack
/// lineage (`seq: 0`); the `pty_id` space is shared with `pty.open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExecOpen {
    pub pty_id: u32,
    pub window: u32,
    pub mode: ExecMode,
    /// `exec` mode only (≤ 8 KiB, no NUL); never logged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tty: Option<ExecTty>,
    /// (FIX-218, D-459) The person's chosen shell for `shell`/`exec` (absent = bash; an older
    /// runner omits it). A closed enum the supervisor maps to a fixed path, never a path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<PtyShell>,
    /// Only `LANG` and `LC_*` names are ever honoured.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// The supervisor accepted an exec; `window` is its own credit window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExecOpened {
    pub pty_id: u32,
    pub window: u32,
}

/// The supervisor refused an exec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExecRefused {
    pub pty_id: u32,
    pub reason: ExecRefuseReason,
}

open_vocab! {
    /// Why a supervisor refused an exec (`16 §W20`).
    pub enum ExecRefuseReason {
        Disabled = "disabled",
        Limit = "limit",
        Unsupported = "unsupported",
        Error = "error",
    }
}

/// The client sent EOF: close the child's stdin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExecEof {
    pub pty_id: u32,
}

/// The child ended (`status` or `signal`, the signal's name without `SIG`); exactly one,
/// before `pty.close { reason: "eof" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExecExit {
    pub pty_id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
}

/// `SSH_EXEC_COMMAND_MAX` (`16 §W20`): the longest `exec` command.
pub const EXEC_COMMAND_MAX: usize = aurora_core::limits::SSH_EXEC_COMMAND_MAX;

impl Validate for ExecOpen {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.window == 0 {
            return Err(ValidationError::Invalid {
                field: "window",
                reason: "must be greater than zero",
            });
        }
        if let Some(c) = &self.command {
            check_bytes("command", c, EXEC_COMMAND_MAX)?;
        }
        if let Some(t) = &self.tty {
            check_chars("tty.term", &t.term, 64)?;
            if t.cols == 0 || t.rows == 0 {
                return Err(ValidationError::Invalid {
                    field: "tty.cols/rows",
                    reason: "must be greater than zero",
                });
            }
        }
        check_max("env", self.env.len(), aurora_core::limits::SSH_ENV_VARS_MAX)?;
        for (k, v) in &self.env {
            check_chars("env name", k, 64)?;
            check_bytes("env value", v, 256)?;
        }
        Ok(())
    }
}

impl Validate for ExecExit {
    fn validate(&self) -> Result<(), ValidationError> {
        if let Some(s) = &self.signal {
            check_chars("signal", s, 32)?;
        }
        Ok(())
    }
}

impl Validate for PtyOpen {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.window == 0 {
            return Err(ValidationError::Invalid {
                field: "window",
                reason: "must be greater than zero",
            });
        }
        if self.cols == 0 || self.rows == 0 {
            return Err(ValidationError::Invalid {
                field: "cols/rows",
                reason: "must be greater than zero",
            });
        }
        Ok(())
    }
}

impl Validate for PtyResize {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.cols == 0 || self.rows == 0 {
            return Err(ValidationError::Invalid {
                field: "cols/rows",
                reason: "must be greater than zero",
            });
        }
        Ok(())
    }
}

impl Validate for PtyCredit {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.bytes == 0 {
            return Err(ValidationError::Invalid {
                field: "bytes",
                reason: "must be greater than zero",
            });
        }
        Ok(())
    }
}

// ------------------------------------------------ runner plane: preview-stream grants (W17)

/// (phase 4, P4-PRV-2, D-147) `POST /v1/runner/preview-streams/open`: the runner redeems one
/// single-use `aux_` grant. `kind` is absent = `"port"`; (P4-TERM, C-617) adds `"terminal"`,
/// which an older runner refuses and this one answers either kind on the same listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewStreamOpenRequest {
    pub grant: SecretString,
    /// Absent = `"port"`. `terminal` is answered by runners that know it (P4-TERM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// The binding the runner uses (and never takes from the relay). `port`/`share_id` are absent
/// for a terminal grant (`16 §W17`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewStreamOpenResponse {
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
    /// Present for a port grant, absent for a terminal grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Present for a port grant, absent for a terminal grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_id: Option<Uuid>,
    /// The credit window of each direction (`PREVIEW_STREAM_WINDOW` / `TERMINAL_STREAM_WINDOW`).
    pub window: u32,
    /// Idle timeout of the leg-1 stream (`PREVIEW_IDLE_TIMEOUT` / the WS one after upgrade).
    pub idle_secs: u32,
    /// Total stream lifetime (`PREVIEW_STREAM_LIFETIME`).
    pub max_lifetime_secs: u32,
    /// (FIX-138) Terminal grant only: the shell the person chose (absent = bash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<PtyShell>,
    /// (FIX-138 item 1b, C-750 (4)) Terminal grant only: the models of the enabled terminal
    /// harnesses (absent = an older API).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<TerminalModels>,
}

impl Validate for PreviewStreamOpenRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        match self.kind.as_deref() {
            None | Some("port") | Some("terminal") | Some("files") | Some("ssh") => Ok(()),
            Some(_) => Err(ValidationError::Invalid {
                field: "kind",
                reason: "must be `port`, `terminal`, `files` or `ssh`",
            }),
        }
    }
}

/// (phase 4, P4-PRV-2, D-147) `POST /v1/runner/preview-streams/closed`: advisory stream
/// accounting; a stream's byte totals never enter the request log or an audit row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewStreamClosedRequest {
    pub share_id: Uuid,
    #[serde(default)]
    pub bytes_to_app: u64,
    #[serde(default)]
    pub bytes_from_app: u64,
    pub reason: String,
}

impl Validate for PreviewStreamClosedRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        check_chars("reason", &self.reason, 64)
    }
}

tagged_open! {
    /// Work-item body, tagged by `kind`.
    pub enum WorkItemBody, mode = Internal, tag = "kind" {
        SandboxStart(SandboxStart) = "sandbox.start",
        SandboxStop(SandboxStop) = "sandbox.stop",
        HomeSync(HomeSync) = "home.sync",
        TurnDeliver(Box<TurnDeliver>) = "turn.deliver",
        TurnMessage(TurnMessage) = "turn.message",
        TurnSendNow(TurnRef) = "turn.send_now",
        TurnAbort(TurnRef) = "turn.abort",
        TurnNotice(TurnNotice) = "turn.notice",
        SessionRelease(SessionRelease) = "session.release",
        SessionPurge(SessionPurge) = "session.purge",
        PreviewStart(PreviewStart) = "preview.start",
        // (P6-LIM-8, C-1277) The API's explicit order to delete one sleeping computer's home.
        HomeDelete(HomeDelete) = "home.delete",
    }
}

/// (P6-LIM-8, C-1277, SEC-206) Delete the home named `home_ref` of `sandbox_id`. The only way a
/// runner deletes a home: reconcile never infers one. The envelope's `boot_id` is the sandbox's
/// last boot, carried only because every item has one: it starts nothing and fences nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HomeDelete {
    // The sandbox is the envelope's `sandbox_id` (the body is flattened beside it).
    pub home_ref: String,
    /// A fresh id per claim; the result names it, and a result for another one is ignored.
    pub order_id: Uuid,
}

/// How a `home.delete` ended (`home.delete_result`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HomeDeleteOutcome {
    /// The home is gone (Kubernetes: its claim no longer exists).
    Deleted,
    /// There was no home to delete.
    Absent,
    /// The substrate is still removing it; the order stays and is sent again.
    Pending,
    /// Nothing was deleted: `code` says why (`container_present`, `label_mismatch`, …).
    Refused,
}

/// (P6-LIM-8, C-1277) Report of a [`HomeDelete`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HomeDeleteResult {
    // The sandbox is the report envelope's `sandbox_id`.
    pub order_id: Uuid,
    pub outcome: HomeDeleteOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkItem {
    pub item_id: Uuid,
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
    /// (FIX-146, C-732 (3)) W3C traceparent `00-<32 hex>-<16 hex>-<2 hex>` of the turn this item
    /// concerns, read from `turns.trace_context`; absent when none. The runner treats an absent
    /// or malformed value as none; its spans for the item are children of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_context: Option<String>,
    #[serde(flatten)]
    pub body: WorkItemBody,
}

fn validate_turn_input(i: &TurnInput) -> Result<(), ValidationError> {
    check_chars("input.text", &i.text, MAX_TURN_TEXT)?;
    check_chars(
        "input.recall.index",
        &i.recall.index,
        limits::MEMORY_INDEX_MAX,
    )?;
    check_max(
        "input.recall.snippets",
        i.recall.snippets.len(),
        limits::MEMORY_SNIPPETS as usize,
    )?;
    for s in &i.recall.snippets {
        check_chars("input.recall.snippets[]", s, limits::MEMORY_SNIPPET_CHARS)?;
    }
    Ok(())
}

fn validate_attachments(list: &[AttachmentRef]) -> Result<(), ValidationError> {
    check_max("attachments", list.len(), MAX_TURN_ATTACHMENTS)?;
    for a in list {
        check_max(
            "attachments[].size",
            a.size as usize,
            limits::ATTACH_IN_FILE_MAX as usize,
        )?;
    }
    Ok(())
}

impl Validate for TurnMessage {
    fn validate(&self) -> Result<(), ValidationError> {
        check_chars("text", &self.text, MAX_TURN_TEXT)?;
        validate_attachments(&self.attachments)
    }
}

impl Validate for TurnDeliver {
    fn validate(&self) -> Result<(), ValidationError> {
        validate_turn_input(&self.input)?;
        validate_attachments(&self.attachments)?;
        if let Some(g) = &self.gate {
            check_max(
                "gate.timeout_secs",
                g.timeout_secs as usize,
                limits::GATE_TIMEOUT.as_secs() as usize,
            )?;
        }
        Ok(())
    }
}

impl Validate for HomeSync {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.part_count == 0 || self.part_index >= self.part_count {
            return Err(ValidationError::Invalid {
                field: "part_index",
                reason: "must be < part_count and part_count > 0",
            });
        }
        check_max("part", json_len(&self.part), MAX_HOME_SYNC_PART)
    }
}

impl Validate for WorkItemBody {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Self::HomeSync(v) => v.validate(),
            Self::TurnDeliver(v) => v.validate(),
            Self::TurnMessage(v) => v.validate(),
            Self::TurnNotice(v) => check_chars("text", &v.text, MAX_TURN_TEXT),
            _ => Ok(()),
        }
    }
}

impl Validate for WorkItem {
    fn validate(&self) -> Result<(), ValidationError> {
        self.body.validate()
    }
}

// ----------------------------------------------------------------- reports

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Observed {
    pub cpu_millis: u32,
    pub memory_mib: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxStatus {
    pub state: SandboxState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<Code>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<Observed>,
    /// (FIX-025, C-580) The substrate's latest warning events for this boot (Kubernetes pod
    /// Warning events), newest first, ≤ `MAX_STATUS_EVENTS` × `MAX_STATUS_EVENT_CHARS`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HarnessInfo {
    pub id: HarnessId,
    pub capabilities: Vec<Code>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SupervisorReady {
    pub version: String,
    pub harness: HarnessInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HomeSynced {
    pub generation: u64,
}

/// How a home's size was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HomeUsageMethod {
    /// `statfs` of the home, which is its own filesystem.
    Filesystem,
    /// A bounded walk of the home.
    Walk,
}

/// (FIX-376, D-597, C-1279) How much the computer's saved files take, measured by the supervisor
/// inside the sandbox. **For display only**: the supervisor runs as the agent's uid, so the
/// agent can change what it reports; nothing may decide on this number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HomeUsage {
    pub used_bytes: u64,
    /// The filesystem's size; only with `method: filesystem`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_bytes: Option<u64>,
    pub method: HomeUsageMethod,
    /// `false`: the walk stopped early (time, entries, an unreadable folder), `used_bytes` is a
    /// lower bound.
    pub complete: bool,
    /// When it was measured (RFC 3339). Informational: the API stores its own receive time.
    pub measured_at: String,
}

/// Harness event as carried on the wire. `12` lists the event kinds (text
/// delta, thinking delta, activity, tool started/finished, correction, message
/// joined, sent-now, session ref, usage, done, error) but not their fields, so
/// the payload is kept open. Kind `detail` (C-1286) carries one full part of a turn
/// (`part`, `body`, `cut?`, …); an API that does not know it ignores it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HarnessEventWire {
    pub kind: Code,
    #[serde(flatten)]
    pub data: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NumberedEvent {
    pub n: u64,
    pub event: HarnessEventWire,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TurnEvents {
    pub turn_id: Uuid,
    pub events: Vec<NumberedEvent>,
}

/// Single event frame (W6 `turn.event`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TurnEvent {
    pub turn_id: Uuid,
    pub n: u64,
    pub event: HarnessEventWire,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TurnResult {
    pub turn_id: Uuid,
    pub status: TurnStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<Code>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// Shape unspecified in `16`/`12`; kept open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SteerResult {
    pub followup_id: Uuid,
    pub outcome: SteerOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SendNowResult {
    pub turn_id: Uuid,
    pub outcome: SendNowOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionReport {
    pub conversation_id: Uuid,
    pub session_ref: String,
    pub epoch: u64,
}

/// Provisional shape: `16` names the type but never defines it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProcessState {
    pub process_id: String,
    pub state: ProcessStatus,
    /// (FIX-334) The name the agent gave the process; absent from an older supervisor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Last output, at most `PROCESS_TAIL` bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProcessStates {
    pub processes: Vec<ProcessState>,
}

open_vocab! {
    /// (FIX-334, C-1257) What a watch waits for.
    pub enum WatchArmKind {
        Exit = "exit", Pattern = "pattern", Silence = "silence",
    }
}

/// (FIX-334, C-1257) `watch.arm`: a `process_watch` the platform must record before the agent is
/// told it is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WatchArm {
    pub watch_id: Uuid,
    /// The watched process as it is now: its `process.state` may not have been sent yet.
    pub process: ProcessState,
    pub kind: WatchArmKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silence_secs: Option<u64>,
    /// The calling turn and its conversation, where the wake will land.
    pub conversation_id: Uuid,
    pub turn_id: Uuid,
}

/// Longest a silence watch waits for output (seconds).
pub const MAX_SILENCE_SECS: u64 = 86_400;

impl Validate for WatchArm {
    fn validate(&self) -> Result<(), ValidationError> {
        let bad = |field, reason| Err(ValidationError::Invalid { field, reason });
        check_chars("process.process_id", &self.process.process_id, 64)?;
        if let Some(n) = &self.process.name {
            check_chars("process.name", n, 64)?;
        }
        if let Some(c) = &self.process.command {
            check_bytes("process.command", c, 4096)?;
        }
        if let Some(t) = &self.process.tail {
            check_bytes("process.tail", t, limits::PROCESS_TAIL)?;
        }
        match self.kind {
            WatchArmKind::Exit => Ok(()),
            WatchArmKind::Pattern => match &self.pattern {
                Some(p) if !p.is_empty() => check_bytes("pattern", p, limits::WATCH_PATTERN_MAX),
                _ => bad("pattern", "required for a pattern watch"),
            },
            WatchArmKind::Silence => match self.silence_secs {
                Some(1..=MAX_SILENCE_SECS) => Ok(()),
                _ => bad("silence_secs", "must be 1..=86400"),
            },
            WatchArmKind::Other(_) => bad("kind", "must be pattern, silence or exit"),
        }
    }
}

/// `POST /watch-arms`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WatchArmRequest {
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
    #[serde(flatten)]
    pub arm: WatchArm,
}

impl Validate for WatchArmRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        self.arm.validate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WatchArmResponse {
    pub watch_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WatchFired {
    pub watch_id: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GateResult {
    pub turn_id: Uuid,
    pub outcome: GateOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PortsState {
    pub ports: Vec<u16>,
}

tagged_open! {
    /// Report body, tagged by `kind`.
    pub enum ReportBody, mode = Internal, tag = "kind" {
        SandboxStatus(SandboxStatus) = "sandbox.status",
        SupervisorReady(SupervisorReady) = "supervisor.ready",
        HomeSynced(HomeSynced) = "home.synced",
        // (FIX-376, D-597) An older API answers this kind `invalid`/`unknown_kind` for that one
        // report; the rest of the batch is applied.
        HomeUsage(HomeUsage) = "home.usage",
        TurnStarted(TurnRef) = "turn.started",
        TurnEvents(TurnEvents) = "turn.events",
        // (FIX-253, part B) `turn.idle.events`: the idle child's work after the anchor turn ended.
        TurnIdleEvents(TurnEvents) = "turn.idle.events",
        TurnProgress(TurnRef) = "turn.progress",
        TurnResult(TurnResult) = "turn.result",
        SteerResult(SteerResult) = "steer.result",
        SendNowResult(SendNowResult) = "send_now.result",
        Session(SessionReport) = "session",
        SessionPurged(SessionPurged) = "session.purged",
        SessionReleased(SessionReleased) = "session.released",
        ProcessState(ProcessStates) = "process.state",
        WatchFired(WatchFired) = "watch.fired",
        GateResult(GateResult) = "gate.result",
        PortsState(PortsState) = "ports.state",
        // (P6-LIM-8, C-1277) The outcome of a `home.delete` order.
        HomeDeleteResult(HomeDeleteResult) = "home.delete_result",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Report {
    /// Sender-generated idempotency id.
    pub report_id: Uuid,
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
    #[serde(flatten)]
    pub body: ReportBody,
}

impl Validate for ProcessStates {
    fn validate(&self) -> Result<(), ValidationError> {
        for p in &self.processes {
            if let Some(t) = &p.tail {
                check_bytes("processes[].tail", t, limits::PROCESS_TAIL)?;
            }
        }
        Ok(())
    }
}

impl Validate for ReportBody {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Self::SandboxStatus(v) => {
                check_max("events", v.events.len(), MAX_STATUS_EVENTS)?;
                for e in &v.events {
                    check_chars("events[]", e, MAX_STATUS_EVENT_CHARS)?;
                }
                v.message
                    .as_deref()
                    .map_or(Ok(()), |m| check_chars("message", m, MAX_MESSAGE_CHARS))
            }
            Self::TurnResult(v) => v.error_message.as_deref().map_or(Ok(()), |m| {
                check_chars("error_message", m, MAX_MESSAGE_CHARS)
            }),
            Self::ProcessState(v) => v.validate(),
            Self::HomeUsage(v) => check_chars("measured_at", &v.measured_at, 64),
            Self::HomeDeleteResult(v) => {
                check_chars("code", v.code.as_deref().unwrap_or(""), 64)?;
                check_chars(
                    "detail",
                    v.detail.as_deref().unwrap_or(""),
                    MAX_MESSAGE_CHARS,
                )
            }
            Self::WatchFired(v) => check_bytes("detail", &v.detail, MAX_WATCH_DETAIL),
            Self::GateResult(v) => v
                .output
                .as_deref()
                .map_or(Ok(()), |m| check_bytes("output", m, MAX_GATE_OUTPUT)),
            Self::TurnEvents(v) if v.events.is_empty() => Err(ValidationError::Invalid {
                field: "events",
                reason: "must not be empty",
            }),
            _ => Ok(()),
        }
    }
}

impl Validate for Report {
    fn validate(&self) -> Result<(), ValidationError> {
        self.body.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReportsRequest {
    pub reports: Vec<Report>,
}

impl Validate for ReportsRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        check_max("reports", self.reports.len(), MAX_REPORTS_PER_BATCH)?;
        for r in &self.reports {
            r.validate()?;
        }
        check_max("reports body", json_len(self), MAX_REPORTS_BODY)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReportResult {
    pub report_id: Uuid,
    pub status: ReportStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReportsResponse {
    pub results: Vec<ReportResult>,
}

// ---------------------------------------------------------------- channel

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelClaimRequest {
    pub bootstrap_token: SecretString,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelClaimResponse {
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
}

/// Body of `/channel/hold` and `/channel/release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelRef {
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OkResponse {
    pub ok: bool,
}

// ----------------------------------------------------------- other calls

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryWriteRequest {
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
    #[serde(flatten)]
    pub write: MemoryWrite,
}

/// Memory write payload (also the W6 `memory.write` body).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryWrite {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub content: String,
}

impl Validate for MemoryWrite {
    fn validate(&self) -> Result<(), ValidationError> {
        check_chars("key", &self.key, 128)?;
        check_chars("content", &self.content, limits::MEMORY_CONTENT_MAX)?;
        if let Some(t) = &self.title {
            check_chars("title", t, 200)?;
        }
        if let Some(d) = &self.description {
            check_chars("description", d, limits::MEMORY_WRITE_DESCRIPTION_MAX)?;
        }
        Ok(())
    }
}

impl Validate for MemoryWriteRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        self.write.validate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryWriteResponse {
    pub revision: u64,
}

/// Attachment upload metadata carried in headers (`HDR_*`); body is the file bytes.
#[derive(Debug, Clone, PartialEq, Eq, JsonSchema, Serialize, Deserialize)]
pub struct AttachmentUploadMeta {
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
    pub conversation_id: Uuid,
    pub turn_id: Uuid,
    pub filename: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

impl Validate for AttachmentUploadMeta {
    fn validate(&self) -> Result<(), ValidationError> {
        check_chars("filename", &self.filename, 255)?;
        if let Some(c) = &self.caption {
            check_chars("caption", c, limits::ATTACH_CAPTION_MAX)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentUploadResponse {
    pub attachment_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxAssignment {
    pub sandbox_id: Uuid,
    pub agent_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<Uuid>,
    pub desired: DesiredState,
    pub home_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxesResponse {
    pub sandboxes: Vec<SandboxAssignment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxesCheckRequest {
    pub sandbox_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxesCheckResponse {
    /// The ids that are sandboxes of the calling runner.
    pub known: Vec<Uuid>,
    /// The ids that have a sandbox at all, whichever runner holds it (or none). A runner removes
    /// a home only for an id missing from this list; absent (an older API), it removes no home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing: Option<Vec<Uuid>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StrayObject {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<Uuid>,
    pub container_ref: String,
    /// Informational (runner clock), RFC 3339.
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StraysRequest {
    pub objects: Vec<StrayObject>,
}

#[cfg(test)]
mod report_id_tests {
    use super::*;

    #[test]
    fn frame_report_id_is_deterministic_v5() {
        let boot = Uuid::from_u128(1);
        assert_eq!(frame_report_id(boot, 5), frame_report_id(boot, 5));
        assert_ne!(frame_report_id(boot, 5), frame_report_id(boot, 6));
        assert_ne!(
            frame_report_id(boot, 5),
            frame_report_id(Uuid::from_u128(2), 5)
        );
        assert_eq!(frame_report_id(boot, 5).get_version_num(), 5);
    }
}

#[cfg(test)]
mod turn_result_usage_tests {
    use super::*;

    /// (P5-MODELS-2, C-879) `usage` is open JSON: a per-model breakdown crosses the wire untouched.
    #[test]
    fn turn_result_usage_carries_by_model_unchanged() {
        let usage = serde_json::json!({
            "input_tokens": 400, "output_tokens": 130,
            "cache_read_tokens": 10, "cache_write_tokens": 5,
            "by_model": [
                {"model": "m-main", "input_tokens": 100, "output_tokens": 40,
                 "cache_read_tokens": 10, "cache_write_tokens": 5},
                {"model": "m-small", "input_tokens": 300, "output_tokens": 90,
                 "cache_read_tokens": 0, "cache_write_tokens": 0},
            ],
        });
        let r = TurnResult {
            turn_id: Uuid::from_u128(1),
            status: TurnStatus::Done,
            error_code: None,
            error_message: None,
            usage: Some(usage.clone()),
        };
        let wire = serde_json::to_string(&r).unwrap();
        let back: TurnResult = serde_json::from_str(&wire).unwrap();
        assert_eq!(back.usage, Some(usage));
    }
}

#[cfg(test)]
mod terminal_models_tests {
    use super::*;

    fn choice() -> ModelChoice {
        ModelChoice {
            provider: "litellm".into(),
            endpoint_id: "e".into(),
            base_url: "http://llm.example/v1".into(),
            dialect: "anthropic_messages".into(),
            model: "m".into(),
            effort: String::new(),
            client_env: vec![],
            roles: None,
            subagent_role: None,
            model_meta: None,
            routes: None,
            default_secret_id: None,
            upstream_dialect: None,
        }
    }

    #[test]
    fn a_model_choice_without_routes_is_what_an_older_supervisor_reads() {
        let c = choice();
        let wire = serde_json::to_string(&c).unwrap();
        assert!(
            !wire.contains("routes") && !wire.contains("default_secret_id"),
            "{wire}"
        );
        let routed = ModelChoice {
            default_secret_id: Some(Uuid::from_u128(1)),
            upstream_dialect: None,
            routes: Some(vec![ModelRoute {
                prefix: "own".into(),
                secret_id: Uuid::from_u128(2),
                endpoint_id: "e2".into(),
                provider: "anthropic".into(),
                base_url: "https://api.anthropic.com".into(),
                dialect: "anthropic_messages".into(),
                client_env: vec![],
                models: vec!["m2".into()],
            }]),
            ..c
        };
        let back: ModelChoice =
            serde_json::from_str(&serde_json::to_string(&routed).unwrap()).unwrap();
        assert_eq!(back, routed);
    }

    #[test]
    fn pty_open_without_models_is_an_older_peer() {
        let o: PtyOpen =
            serde_json::from_str(r#"{"pty_id":1,"window":10,"cols":80,"rows":24}"#).unwrap();
        assert_eq!(o.models, None);
        assert!(!serde_json::to_string(&o).unwrap().contains("models"));
    }

    #[test]
    fn models_round_trip_with_snake_case_unavailable() {
        let m = TerminalModels {
            claude_code: Some(TerminalModel {
                choice: Some(choice()),
                unavailable: None,
            }),
            codex: Some(TerminalModel {
                choice: None,
                unavailable: Some(TerminalModelUnavailable::NoKey),
            }),
            pi: Some(TerminalModel {
                choice: Some(choice()),
                unavailable: None,
            }),
            goose: None,
            opencode: Some(TerminalModel {
                choice: None,
                unavailable: Some(TerminalModelUnavailable::NoModel),
            }),
        };
        assert!(!m.is_empty());
        assert!(m.get("pi").is_some() && m.get("goose").is_none() && m.get("fake").is_none());
        let o = PtyOpen {
            pty_id: 1,
            window: 10,
            cols: 80,
            rows: 24,
            shell: PtyShell::Bash,
            models: Some(Box::new(m)),
        };
        let s = serde_json::to_string(&o).unwrap();
        assert!(s.contains(r#""unavailable":"no_key""#), "{s}");
        assert!(s.contains(r#""claude_code""#), "{s}");
        assert_eq!(serde_json::from_str::<PtyOpen>(&s).unwrap(), o);
        let n: TerminalModelUnavailable = serde_json::from_str(r#""no_model""#).unwrap();
        assert_eq!(n, TerminalModelUnavailable::NoModel);
    }
}
