//! Per-service validation. Every check appends to one list so a single run
//! reports all problems, each naming its key.

use crate::error::{ConfigError, ConfigErrors, Result};
use crate::raw::*;
use crate::redacted::Redacted;
use crate::urlcheck::{host_of, is_bind_addr, is_cidr, parse_url};
use aurora_crypto::{RingKind, SecretRing};
use base64::Engine;
use base64::alphabet::STANDARD as B64_ALPHABET;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use std::collections::{BTreeMap, BTreeSet};

/// Port of the gateway's proxy listener, used to derive `advertised_proxy_url`.
const GATEWAY_PROXY_PORT: u16 = 4102;
/// Host alias the Kubernetes runner backend writes into every sandbox Pod for the gateway Service.
const KUBERNETES_GATEWAY_HOST: &str = "aurora-gateway";

pub const BUILTIN_KNOWN_LLM_HOSTS: &[&str] = &[
    "api.openai.com",
    "chatgpt.com",
    "generativelanguage.googleapis.com",
    "*-aiplatform.googleapis.com",
    "*.openai.azure.com",
    "*.services.ai.azure.com",
    "bedrock-runtime.*.amazonaws.com",
    "api.mistral.ai",
    "api.cohere.com",
    "api.cohere.ai",
    "api.groq.com",
    "api.together.xyz",
    "api.fireworks.ai",
    "api.deepseek.com",
    "api.x.ai",
    "api.perplexity.ai",
    "openrouter.ai",
    "api.anthropic.com",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Api,
    Gateway,
    Hookhost,
    Runner,
    Connector,
    Relay,
    Terminator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignupMode {
    Open,
    InviteOnly,
    SsoJit,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrgCreation {
    InstanceAdmins,
    Anyone,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmPosture {
    Open,
    SanctionedOnly,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressPosture {
    Open,
    CredentialedOnly,
}
/// Open-lane posture, ordered by strictness (RFE-003).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OpenLanePosture {
    Enabled,
    AllowlistOnly,
    Disabled,
}
/// BYO posture, ordered by strictness (RFE-025): `enabled` < `owners_only` < `disabled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ByoPosture {
    Enabled,
    OwnersOnly,
    Disabled,
}

/// Resolved `[byo]` (RFE-025).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Byo {
    pub enabled: bool,
    pub minimum_posture: ByoPosture,
    pub default_source_cidrs: Vec<String>,
    pub require_context_credentials: bool,
}

impl Default for Byo {
    fn default() -> Self {
        Self {
            enabled: true,
            minimum_posture: ByoPosture::OwnersOnly,
            default_source_cidrs: vec![],
            require_context_credentials: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerBackend {
    Podman,
    Kubernetes,
    Fake,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrphanReap {
    Reap,
    LogOnly,
}

#[derive(Debug, Clone)]
pub struct KeyringEntry {
    pub id: String,
    pub key: Redacted<[u8; 32]>,
}

#[derive(Debug, Clone)]
pub struct Keyring {
    pub keys: Vec<KeyringEntry>,
    pub active: String,
}

/// Governance with enums parsed and `known_llm_hosts` resolved.
#[derive(Debug, Clone)]
pub struct Governance {
    pub allowed_key_scopes: Vec<String>,
    pub llm_minimum_posture: LlmPosture,
    pub require_key_origin: bool,
    pub known_llm_hosts: Vec<String>,
    pub origin_recheck_secs: u64,
    pub egress_minimum_posture: EgressPosture,
    pub baseline_allowlist: Vec<EgressEntry>,
    pub open_lane_minimum: OpenLanePosture,
    /// (RFE-025) resolved `[byo]`.
    pub byo: Byo,
    /// (RFE-013) `governance.agent_tokens.max_age_days`; `None` = no instance limit.
    pub agent_token_max_age_days: Option<u32>,
}

/// (phase 4, P4-GSL) validated `[skills.library]`.
pub use crate::raw::SkillsLibrarySection;
/// (phase 4, P4-GRP-2, D-132) `[scim]` after validation: domains normalised to lower-case.
#[derive(Debug, Clone)]
pub struct ScimConfig {
    /// Serve `/scim/v2` (404 everywhere while `false`).
    pub enabled: bool,
    /// The deployment routes `/scim/v2` to the API (SET-5); `enabled` cannot be set without it.
    pub available: bool,
    /// Instance allow-list of provisionable e-mail domains (lower-case; empty = unrestricted).
    pub allowed_email_domains: Vec<String>,
    /// `SCIM_RATE` per token per minute.
    pub rate_per_minute: u32,
    /// Longest `aud_` token lifetime in days.
    pub token_max_days: u32,
}

/// (P4-SSH-1, D-239) the validated `[ssh]` section.
#[derive(Debug, Clone)]
pub struct SshConfig {
    pub enabled: bool,
    /// `ssh.public_host`, defaulting to the host of `server.external_url`.
    pub public_host: String,
    pub public_port: u16,
    pub cert_ttl_secs: u64,
    /// (P4-SSH-2) validated against `aurora_core::limits` (only lower).
    pub sessions_per_user: u32,
    pub sessions_per_agent: u32,
    pub idle_timeout_secs: u64,
    pub awake_cap_secs: u64,
    pub wake_wait_secs: u64,
    /// OpenSSH public-key lines of retired CA keys (each parsed as ed25519 at startup).
    pub previous_public_keys: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ApiConfig {
    pub server: ServerSection,
    pub external_url: String,
    pub database_url: Redacted<String>,
    pub max_connections: u32,
    pub gateway_role: Option<String>,
    pub keyring: Keyring,
    /// Signing-key ring (RFE-007): producers use the active entry, receivers accept any.
    pub signing_ring: SecretRing,
    pub internal_ring: SecretRing,
    pub runner_session_key: Redacted<[u8; 32]>,
    pub bootstrap_runner_token: Option<Redacted<String>>,
    /// `(connector id, token)` pairs.
    pub bootstrap_connector_tokens: Vec<(String, Redacted<String>)>,
    /// (P4-MCON) `auh_…`: the connector host anchor token, upserted at start.
    pub bootstrap_connector_host_token: Option<Redacted<String>>,
    /// (FIX-120) `(name, auh_… token, bound connector types)`.
    pub bootstrap_connector_host_tokens: Vec<(String, Redacted<String>, Vec<String>)>,
    /// (P4-PRV-2, D-146) `aul_…`: the relay's anchor token, upserted at start.
    pub bootstrap_relay_token: Option<Redacted<String>>,
    /// (P4-SSH-1, D-239) validated `[ssh]`; `public_host` resolved.
    pub ssh: SshConfig,
    /// (P4-SSH-1) `AURORA_SSH_CA_KEY` (api only); checked parsable when `ssh.enabled`.
    pub ssh_ca_key: Option<Redacted<String>>,
    /// (P4-SSH-2, C-794) `aut_…` terminator anchor token (its hash is held in memory).
    pub bootstrap_terminator_token: Option<Redacted<String>>,
    pub auth: AuthSection,
    pub signup_mode: SignupMode,
    pub org_creation: OrgCreation,
    pub oidc_client_secrets: BTreeMap<String, Redacted<String>>,
    pub email: EmailSection,
    pub secrets: SecretsSection,
    pub llm: LlmSection,
    pub governance: Governance,
    pub agents: AgentsSection,
    pub hosted: HostedSection,
    /// (RFE-011a) approval deadlines and the e-mail notifier switch.
    pub approvals: ApprovalsSection,
    /// (phase 1, RFE-016) delta bus id and coalescing window.
    pub events: EventsSection,
    pub advertised_proxy_url: String,
    /// (FIX-010, D-87) Resolved `gateway.sandbox_proxy_url`: the proxy address in the boot document.
    pub sandbox_proxy_url: String,
    /// `gateway.ca_dir`: directory holding the gateway's `ca.pem`.
    pub gateway_ca_dir: String,
    /// `gateway.allowed_private`: private destinations the operator opened. The API honours it
    /// for connect/probe requests to a registered app instance only (D-74).
    pub gateway_allowed_private: Vec<String>,
    /// (FIX-290, SEC-170) `gateway.self_hosted_refused_ranges`: no self-hosted app's allowance
    /// reaches these CIDRs.
    pub gateway_self_hosted_refused_ranges: Vec<String>,
    /// (phase 1, RFE-002) `true` when `gateway.proxy_tls.cert_file` is set: the proxy listener
    /// presents an operator certificate, so BYO clients verify the outer leg with system roots.
    pub gateway_proxy_operator_cert: bool,
    pub hookhost_url: String,
    /// (phase 4, P4-GSL, D-154) `api.gateway_internal_url`.
    pub gateway_internal_url: String,
    /// (phase 4, P4-GSL) validated `[skills.library]`.
    pub skills_library: SkillsLibrarySection,
    /// (phase 4, P4-GRP-2, D-132) validated `[scim]`.
    pub scim: ScimConfig,
    /// (phase 4, P4-PRV-1) validated `[previews]` (off means inert; on requires a domain).
    pub previews: PreviewsSection,
    /// (phase 5, P4-011B-3, D-134) validated `[push]` (off means every push route 404s).
    pub push: PushSection,
    /// (phase 4, P4-TERM, D-161) validated `[terminal]` (off means every route 404s).
    pub terminal: TerminalSection,
    /// (P5-WEBHOOK-2, C-912) validated `[outgoing_webhooks]`.
    pub outgoing_webhooks: OutgoingWebhooksSection,
    /// (P6-FRIC-1A, C-1198) validated `[tool_problems]`.
    pub tool_problems: ToolProblemsSection,
    /// (P6-CHL-1, C-1223) validated `[channels]`.
    pub channels: ChannelsSection,
    pub plugins: PluginsSection,
    pub retention: RetentionSection,
    pub attachments: AttachmentsSection,
    pub ratelimit: RatelimitSection,
    /// (phase 4, P4-CNT) validated shared-counter configuration.
    pub counters: CountersConfig,
    pub tls: TlsSection,
    pub telemetry: TelemetrySection,
}

/// (FIX-290, D-511) The hosts of the other services a process's configuration names (`urls`,
/// the configured secret stores and the counters Redis): a self-hosted app's host that resolves
/// to one of their addresses is never opened by the app's own allowance.
pub fn own_service_hosts<'a>(
    urls: impl IntoIterator<Item = &'a str>,
    secrets: &'a SecretsSection,
    counters: &'a CountersConfig,
) -> Vec<String> {
    let stores = secrets
        .stores
        .iter()
        .filter_map(|s| s.settings.expose().get("address")?.as_str());
    let redis = counters.redis.iter().map(|r| r.address.as_str());
    let mut hosts: Vec<String> = urls
        .into_iter()
        .chain(stores)
        .chain(redis)
        .filter_map(aurora_core::ranges::service_host)
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

/// Counter backend (`ratelimit.counters.backend`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterBackend {
    Memory,
    Postgres,
    Redis,
}

impl CounterBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Postgres => "postgres",
            Self::Redis => "redis",
        }
    }
}

/// Validated Redis settings; the credentials are the values of the named environment variables.
#[derive(Debug, Clone)]
pub struct CountersRedisConfig {
    pub address: String,
    pub allow_plaintext: bool,
    pub username: Option<Redacted<String>>,
    pub password: Option<Redacted<String>>,
    pub ca_file: Option<String>,
    pub db: i64,
    pub key_prefix: String,
    /// `redis://` to a non-loopback host was opted into: warn at startup.
    pub plaintext_remote: bool,
}

/// `ratelimit.counters.*` after validation (phase 4, P4-CNT, D-119, SEC-62).
#[derive(Debug, Clone)]
pub struct CountersConfig {
    pub backend: CounterBackend,
    /// The API limiter / the gateway rule quotas use the backend (always `false` for `memory`).
    pub api_shared: bool,
    pub gateway_shared: bool,
    pub security: aurora_counters::ClassPolicy,
    pub management: aurora_counters::ClassPolicy,
    pub gateway: aurora_counters::ClassPolicy,
    pub timeout: std::time::Duration,
    pub pg_pool_size: u32,
    pub redis: Option<CountersRedisConfig>,
}

impl Default for CountersConfig {
    fn default() -> Self {
        Self {
            backend: CounterBackend::Memory,
            api_shared: false,
            gateway_shared: false,
            security: aurora_counters::ClassPolicy::Local,
            management: aurora_counters::ClassPolicy::Local,
            gateway: aurora_counters::ClassPolicy::Local,
            timeout: aurora_counters::DEFAULT_TIMEOUT,
            pg_pool_size: 4,
            redis: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GatewayConfig {
    pub counters: CountersConfig,
    pub server: ServerSection,
    pub external_url: String,
    pub database_url: Redacted<String>,
    pub max_connections: u32,
    pub keyring: Keyring,
    pub internal_ring: SecretRing,
    pub secrets: SecretsSection,
    pub llm: LlmSection,
    pub governance: Governance,
    pub gateway: GatewaySection,
    /// Resolved `gateway.internal_bind` (defaults to `server.bind`).
    pub internal_bind: String,
    pub advertised_proxy_url: String,
    /// (FIX-010, D-87) Resolved `gateway.sandbox_proxy_url`; its host joins the proxy certificate SANs.
    pub sandbox_proxy_url: String,
    pub approvals: ApprovalsSection,
    pub tls: TlsSection,
    pub telemetry: TelemetrySection,
}

#[derive(Debug, Clone)]
pub struct HookhostConfig {
    pub server: ServerSection,
    pub internal_ring: SecretRing,
    pub hookhost: HookhostSection,
    pub tls: TlsSection,
    pub telemetry: TelemetrySection,
}

#[derive(Debug, Clone)]
pub struct RunnerConfig {
    pub server: ServerSection,
    /// Resolved `runner.ops_bind` (defaults to `server.bind`).
    pub ops_bind: String,
    pub api_url: String,
    pub backend: RunnerBackend,
    pub token: Redacted<String>,
    pub session_key: Redacted<[u8; 32]>,
    pub orphan_reap: OrphanReap,
    pub held_awake_ceiling: u32,
    pub runner: RunnerSection,
    /// (P4-TERM, C-623) validated `[terminal]`: the master switch decides whether this
    /// runner advertises the `terminal` capability at registration.
    pub terminal: TerminalSection,
    pub tls: TlsSection,
    pub telemetry: TelemetrySection,
}

#[derive(Debug, Clone)]
pub struct ConnectorConfig {
    pub token: Redacted<String>,
    pub tls: TlsSection,
    pub telemetry: TelemetrySection,
}

/// The connector host (`aurora-connector-host`, P4-MCON).
#[derive(Debug, Clone)]
pub struct ConnectorHostConfig {
    pub token: Redacted<String>,
    pub api_url: String,
    pub listen: String,
    pub ops_port: u16,
    /// The built-in types to announce; `None`: every one.
    pub types: Option<Vec<String>>,
    pub test_types: bool,
    pub tls: TlsSection,
    pub telemetry: TelemetrySection,
}

/// The preview relay (`aurora-relay`, P4-PRV-2, D-146).
#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// `aul_…` anchor token (also upserted API-side via `AURORA_BOOTSTRAP_RELAY_TOKEN`).
    pub token: Redacted<String>,
    pub api_url: String,
    pub listen: String,
    pub ops_port: u16,
    /// The preview DNS suffix; must equal the API's `previews.domain` (the relay refuses to
    /// serve on mismatch after registering).
    pub previews_domain: String,
    pub max_streams: u32,
    pub max_streams_per_user: u32,
    pub request_body_max_bytes: usize,
    /// `relay.trusted_proxies`: validated CIDRs (`/0` refused), see `RelaySection`.
    pub trusted_proxies: Vec<String>,
    pub tls: TlsSection,
    pub telemetry: TelemetrySection,
}

/// The SSH terminator (`aurora-terminator`, P4-SSH-2, D-239).
#[derive(Debug, Clone)]
pub struct TerminatorConfig {
    /// `aut_…`: the terminator's credential (the API anchors the same value).
    pub token: Redacted<String>,
    /// `AURORA_SSH_HOST_KEY` as given (validated: parsable ed25519, either format).
    pub host_key: Redacted<String>,
    pub api_url: String,
    pub listen: String,
    pub ops_port: u16,
    pub max_preauth: u32,
    pub max_preauth_per_ip: u32,
    pub connect_rate_per_min: u32,
    pub connect_burst: u32,
    pub telemetry: TelemetrySection,
}

#[derive(Debug, Clone)]
pub enum ServiceConfig {
    Api(Box<ApiConfig>),
    Gateway(Box<GatewayConfig>),
    Hookhost(Box<HookhostConfig>),
    Runner(Box<RunnerConfig>),
    Connector(Box<ConnectorConfig>),
    Relay(Box<RelayConfig>),
    Terminator(Box<TerminatorConfig>),
}

impl RawConfig {
    /// Validate exactly what `service` needs; all errors are collected.
    pub fn validate_for(&self, service: Service) -> Result<ServiceConfig> {
        Ok(match service {
            Service::Api => ServiceConfig::Api(Box::new(self.api_config()?)),
            Service::Gateway => ServiceConfig::Gateway(Box::new(self.gateway_config()?)),
            Service::Hookhost => ServiceConfig::Hookhost(Box::new(self.hookhost_config()?)),
            Service::Runner => ServiceConfig::Runner(Box::new(self.runner_config()?)),
            Service::Connector => ServiceConfig::Connector(Box::new(self.connector_config()?)),
            Service::Relay => ServiceConfig::Relay(Box::new(self.relay_config()?)),
            Service::Terminator => ServiceConfig::Terminator(Box::new(self.terminator_config()?)),
        })
    }

    /// Resolve only the `governance` and `[byo]` sections (SET-2: the live readers rebuild the
    /// instance ceiling from the settings snapshot on a swap without validating the rest).
    pub fn governance_config(&self) -> Result<Governance> {
        let mut c = Ctx::default();
        let g = check_governance(&mut c, self);
        c.finish()?;
        g.ok_or_else(|| ConfigErrors(Vec::new()))
    }

    /// Validate only the signing-key and internal-secret rings (`aurora-api keys status`).
    pub fn rings(&self) -> Result<(SecretRing, SecretRing)> {
        let mut c = Ctx::default();
        let s = &self.env_secrets;
        let signing = ring(
            &mut c,
            "AURORA_SIGNING_KEY",
            "AURORA_SIGNING_ACTIVE_KEY",
            &s.signing_key,
            &s.signing_active_key,
            RingKind::Signing,
        );
        let internal = ring(
            &mut c,
            "AURORA_INTERNAL_SECRET",
            "AURORA_INTERNAL_ACTIVE_KEY",
            &s.internal_secret,
            &s.internal_active_key,
            RingKind::Internal,
        );
        c.finish()?;
        Ok((signing.unwrap_or_default(), internal.unwrap_or_default()))
    }

    pub fn api_config(&self) -> Result<ApiConfig> {
        let mut c = Ctx::default();
        let s = &self.env_secrets;
        let external_url = check_server(&mut c, &self.server, true);
        let database_url = check_database_url(&mut c, &s.database_url);
        let keyring = check_keyring(&mut c, s);
        let signing_ring = ring(
            &mut c,
            "AURORA_SIGNING_KEY",
            "AURORA_SIGNING_ACTIVE_KEY",
            &s.signing_key,
            &s.signing_active_key,
            RingKind::Signing,
        );
        let internal_ring = ring(
            &mut c,
            "AURORA_INTERNAL_SECRET",
            "AURORA_INTERNAL_ACTIVE_KEY",
            &s.internal_secret,
            &s.internal_active_key,
            RingKind::Internal,
        );
        let runner_session_key = key32(&mut c, "AURORA_RUNNER_SESSION_KEY", &s.runner_session_key);
        if let Some(t) = &s.bootstrap_runner_token {
            token_prefix(&mut c, "AURORA_BOOTSTRAP_RUNNER_TOKEN", t, "aur_");
        }
        if let Some(t) = &s.bootstrap_connector_host_token {
            token_prefix(&mut c, "AURORA_BOOTSTRAP_CONNECTOR_HOST_TOKEN", t, "auh_");
        }
        if let Some(t) = &s.bootstrap_relay_token {
            token_prefix(&mut c, "AURORA_BOOTSTRAP_RELAY_TOKEN", t, "aul_");
        }
        if let Some(t) = &s.bootstrap_terminator_token {
            token_prefix(&mut c, "AURORA_BOOTSTRAP_TERMINATOR_TOKEN", t, "aut_");
        }
        let bootstrap_connector_tokens =
            bootstrap_connectors(&mut c, &s.bootstrap_connector_tokens);
        let bootstrap_connector_host_tokens =
            bootstrap_host_tokens(&mut c, &s.bootstrap_connector_host_tokens);
        let (signup_mode, org_creation) =
            check_auth(&mut c, &self.auth, s, external_url.as_deref());
        check_email(
            &mut c,
            &self.email,
            s.smtp_password.is_some() || self.email.smtp_password_sealed.is_some(),
        );
        check_secret_stores(&mut c, &self.secrets);
        check_llm(
            &mut c,
            &self.llm,
            &self.governance,
            self.gateway.insecure_loopback_injection,
        );
        let governance = check_governance(&mut c, self);
        check_hosted(&mut c, &self.hosted);
        let agents = check_agents(&mut c, &self.agents);
        check_approvals(&mut c, &self.approvals, &self.hosted);
        check_events(&mut c, &self.events);
        check_pos(
            &mut c,
            "database.max_connections",
            self.database.max_connections,
        );
        check_proxy_url(
            &mut c,
            "gateway.advertised_proxy_url",
            self.gateway.advertised_proxy_url.as_deref(),
        );
        check_sandbox_proxy_url(&mut c, self.gateway.sandbox_proxy_url.as_deref());
        check_refused_ranges(&mut c, &self.gateway.self_hosted_refused_ranges);
        check_url(&mut c, "api.hookhost_url", Some(&self.api.hookhost_url));
        check_url(
            &mut c,
            "api.gateway_internal_url",
            Some(&self.api.gateway_internal_url),
        );
        if self.skills.library.refresh_interval_secs < 300 {
            c.err(
                "skills.library.refresh_interval_secs",
                "must be at least 300 (LIBRARY_REFRESH_INTERVAL has a 5 minute floor)",
            );
        }
        if self.skills.library.bytes_per_agent == 0
            || self.skills.library.bytes_per_agent > 4 * 1024 * 1024
        {
            c.err(
                "skills.library.bytes_per_agent",
                "must be between 1 and 4194304 (an operator may only lower LIBRARY_BYTES_PER_AGENT)",
            );
        }
        // (P4-GRP-2, D-132) SCIM limits; domains are validated for every service that reads
        // them (only the API serves SCIM, but a typo should fail startup everywhere).
        check_scim_domains(
            &mut c,
            "scim.allowed_email_domains",
            &self.scim.allowed_email_domains,
        );
        if !(30..=6000).contains(&self.scim.rate_per_minute) {
            c.err(
                "scim.rate_per_minute",
                "must be between 30 and 6000 requests per minute",
            );
        }
        // One ceiling for SCIM tokens: `SCIM_TOKEN_MAX_DAYS` (docs/02, docs/03).
        let scim_max = i64::from(aurora_core::limits::SCIM_TOKEN_MAX_DAYS);
        if !(1..=scim_max).contains(&i64::from(self.scim.token_max_days)) {
            c.err(
                "scim.token_max_days",
                format!("must be between 1 and {scim_max} days"),
            );
        }
        check_dev_switches(&mut c, self);

        let ssh = check_ssh(
            &mut c,
            &self.ssh,
            s,
            external_url.as_deref(),
            self.hosted.background_cap_secs,
            // (SET-5) `available` is the chart's rendering of the top-level `terminal.enabled`;
            // the live switch is an instance setting that defaults to it.
            self.terminal.enabled || self.terminal.available,
        );
        let previews = check_previews(&mut c, &self.previews, self, &external_url);
        check_push(&mut c, &self.push, &external_url);
        // (P4-TERM, C-623) the terminal's operator-tunable clocks; the limits live in
        // `aurora_core::limits`.
        if self.terminal.awake_cap_secs == 0
            || self.terminal.awake_cap_secs > self.hosted.background_cap_secs
        {
            c.err(
                "terminal.awake_cap_secs",
                "must be greater than 0 and at most hosted.background_cap_secs",
            );
        }
        if self.terminal.wake_window_secs == 0 {
            c.err("terminal.wake_window_secs", "must be greater than 0");
        }
        // (P5-WEBHOOK-2, C-912) the instance ceilings of the outgoing-webhook send limits.
        if !(1..=600).contains(&self.outgoing_webhooks.per_minute_max) {
            c.err("outgoing_webhooks.per_minute_max", "must be 1–600");
        }
        if !(1..=100_000).contains(&self.outgoing_webhooks.per_day_max) {
            c.err("outgoing_webhooks.per_day_max", "must be 1–100000");
        }
        // (P6-FRIC-1A, C-1198) how long a tool-problem report is kept.
        if !(7..=365).contains(&self.tool_problems.report_retention_days) {
            c.err("tool_problems.report_retention_days", "must be 7–365");
        }
        // (P6-CHL-1, C-1223) the instance's channel member limit.
        if !(CHANNEL_MAX_MEMBERS_MIN..=CHANNEL_MAX_MEMBERS_MAX).contains(&self.channels.max_members)
        {
            c.err("channels.max_members", "must be 2–1000000");
        }
        if self.terminal.wake_wait_secs == 0 {
            c.err("terminal.wake_wait_secs", "must be greater than 0");
        }
        if self.plugins.dir.is_empty() {
            c.err("plugins.dir", "must not be empty");
        }
        if self.plugins.builtin_dir.is_empty() {
            c.err("plugins.builtin_dir", "must not be empty");
        }
        // (P5-ASRC, D-250) the addon poll interval must be one of the owner's enum values.
        if !matches!(
            self.plugins.addon_sources.update_interval.as_str(),
            "6h" | "12h" | "1d" | "1w" | "2w" | "1mo" | "never"
        ) {
            c.err(
                "plugins.addon_sources.update_interval",
                "must be one of 6h, 12h, 1d, 1w, 2w, 1mo, never",
            );
        }
        // (P6-TPL-2, C-1113) the template source poll interval: the same enum.
        if !matches!(
            self.agents.templates.update_interval.as_str(),
            "6h" | "12h" | "1d" | "1w" | "2w" | "1mo" | "never"
        ) {
            c.err(
                "agents.templates.update_interval",
                "must be one of 6h, 12h, 1d, 1w, 2w, 1mo, never",
            );
        }
        check_pos(
            &mut c,
            "retention.request_log_days",
            Some(self.retention.request_log_days),
        );
        if let Some(d) = self.retention.conversation_days_max
            && !(7..=3650).contains(&d)
        {
            c.err(
                "retention.conversation_days_max",
                "must be between 7 and 3650 days",
            );
        }
        if let Some(d) = self.attachments.days_max
            && !(7..=3650).contains(&d)
        {
            c.err("attachments.days_max", "must be between 7 and 3650 days");
        }
        // Quotas are handled as bytes in an i64.
        for (key, v) in [
            (
                "attachments.default_org_quota_mib",
                self.attachments.default_org_quota_mib,
            ),
            (
                "attachments.org_quota_mib_max",
                self.attachments.org_quota_mib_max,
            ),
        ] {
            if v > 1 << 30 {
                c.err(key, "must be at most 1073741824 MiB");
            }
        }
        check_ratelimit(&mut c, &self.ratelimit.api);
        let counters = check_counters(&mut c, &self.ratelimit.counters, &self.env_secrets);
        check_common(&mut c, &self.tls, &self.telemetry);
        let advertised_proxy_url = advertised_proxy_url(&self.gateway, external_url.as_deref());
        let sandbox_proxy_url = sandbox_proxy_url(
            &self.gateway,
            self.runner.backend.as_deref(),
            &advertised_proxy_url,
        );
        c.finish()?;
        // (phase 1, RFE-004) `auth.dev_idp.enabled` registers the extra provider `dev`.
        let mut auth = self.auth.clone();
        let mut oidc_client_secrets = s.oidc_client_secrets.clone();
        if auth.dev_idp.enabled {
            auth.oidc_providers.push(OidcProvider {
                id: DEV_IDP_PROVIDER_ID.into(),
                display_name: Some("Development sign-in".into()),
                issuer: auth.dev_idp.issuer.clone().unwrap_or_default(),
                client_id: DEV_IDP_CLIENT_ID.into(),
                client_secret_env: "(built-in development client)".into(),
                role_claim: auth.dev_idp.role_claim.clone(),
                role_claim_source: auth.dev_idp.role_claim_source.clone(),
                require_role: auth.dev_idp.require_role,
                role_mappings: auth.dev_idp.role_mappings.clone(),
                group_claim: auth.dev_idp.group_claim.clone(),
                group_claim_source: auth.dev_idp.group_claim_source.clone(),
                ..OidcProvider::default()
            });
            oidc_client_secrets.insert(
                DEV_IDP_PROVIDER_ID.into(),
                Redacted::new(DEV_IDP_CLIENT_SECRET.to_owned()),
            );
        }
        Ok(ApiConfig {
            server: self.server.clone(),
            external_url: external_url.unwrap_or_default(),
            database_url: database_url.unwrap_or_default(),
            max_connections: self.database.max_connections.unwrap_or(20),
            gateway_role: self.database.gateway_role.clone(),
            keyring: keyring.unwrap_or_else(empty_keyring),
            signing_ring: signing_ring.unwrap_or_default(),
            internal_ring: internal_ring.unwrap_or_default(),
            runner_session_key: runner_session_key.unwrap_or_default(),
            bootstrap_runner_token: s.bootstrap_runner_token.clone(),
            bootstrap_connector_tokens,
            bootstrap_connector_host_token: s.bootstrap_connector_host_token.clone(),
            bootstrap_connector_host_tokens,
            bootstrap_relay_token: s.bootstrap_relay_token.clone(),
            ssh,
            ssh_ca_key: s.ssh_ca_key.clone(),
            bootstrap_terminator_token: s.bootstrap_terminator_token.clone(),
            auth,
            signup_mode: signup_mode.unwrap_or(SignupMode::InviteOnly),
            org_creation: org_creation.unwrap_or(OrgCreation::InstanceAdmins),
            oidc_client_secrets,
            email: EmailSection {
                smtp_password: s.smtp_password.clone(),
                ..self.email.clone()
            },
            secrets: self.secrets.clone(),
            llm: self.llm.clone(),
            governance: governance.unwrap_or_else(|| resolve_governance_lossy(self)),
            agents,
            hosted: self.hosted.clone(),
            approvals: self.approvals.clone(),
            events: self.events.clone(),
            advertised_proxy_url,
            sandbox_proxy_url,
            gateway_ca_dir: self.gateway.ca_dir.clone(),
            gateway_allowed_private: self.gateway.allowed_private.clone(),
            gateway_self_hosted_refused_ranges: self.gateway.self_hosted_refused_ranges.clone(),
            gateway_proxy_operator_cert: self.gateway.proxy_tls.cert_file.is_some(),
            hookhost_url: self.api.hookhost_url.clone(),
            gateway_internal_url: self.api.gateway_internal_url.clone(),
            skills_library: self.skills.library.clone(),
            scim: ScimConfig {
                enabled: self.scim.enabled,
                available: self.scim.available,
                allowed_email_domains: self
                    .scim
                    .allowed_email_domains
                    .iter()
                    .map(|d| d.trim().to_ascii_lowercase())
                    .collect(),
                rate_per_minute: self.scim.rate_per_minute,
                token_max_days: self.scim.token_max_days,
            },
            previews,
            push: self.push.clone(),
            terminal: self.terminal.clone(),
            outgoing_webhooks: self.outgoing_webhooks.clone(),
            tool_problems: self.tool_problems.clone(),
            channels: self.channels.clone(),
            plugins: self.plugins.clone(),
            retention: self.retention.clone(),
            attachments: self.attachments.clone(),
            ratelimit: self.ratelimit.clone(),
            counters,
            tls: self.tls.clone(),
            telemetry: self.telemetry.clone(),
        })
    }

    pub fn gateway_config(&self) -> Result<GatewayConfig> {
        let mut c = Ctx::default();
        let s = &self.env_secrets;
        let external_url = check_server(&mut c, &self.server, true);
        let database_url = check_database_url(&mut c, &s.database_url);
        let keyring = check_keyring(&mut c, s);
        let internal_ring = ring(
            &mut c,
            "AURORA_INTERNAL_SECRET",
            "AURORA_INTERNAL_ACTIVE_KEY",
            &s.internal_secret,
            &s.internal_active_key,
            RingKind::Internal,
        );
        check_pos(
            &mut c,
            "database.max_connections",
            self.database.max_connections,
        );
        check_secret_stores(&mut c, &self.secrets);
        check_llm(
            &mut c,
            &self.llm,
            &self.governance,
            self.gateway.insecure_loopback_injection,
        );
        let governance = check_governance(&mut c, self);
        let g = &self.gateway;
        let internal_bind = resolve_bind(
            &mut c,
            "gateway.internal_bind",
            g.internal_bind.as_deref(),
            &self.server.bind,
        );
        if !(aurora_core::limits::CONDITION_BODY_BUFFER_MIN as u64
            ..=aurora_core::limits::CONDITION_BODY_BUFFER_MAX as u64)
            .contains(&g.condition_body_bytes)
        {
            c.err(
                "gateway.condition_body_bytes",
                "must be between 4096 (4 KiB) and 8388608 (8 MiB)",
            );
        }
        check_pos(
            &mut c,
            "gateway.upstream_header_timeout_secs",
            Some(g.upstream_header_timeout_secs),
        );
        check_pos(
            &mut c,
            "gateway.resolve_cache_ttl_secs",
            Some(g.resolve_cache_ttl_secs),
        );
        check_proxy_url(
            &mut c,
            "gateway.advertised_proxy_url",
            g.advertised_proxy_url.as_deref(),
        );
        check_sandbox_proxy_url(&mut c, g.sandbox_proxy_url.as_deref());
        check_refused_ranges(&mut c, &g.self_hosted_refused_ranges);
        check_proxy_tls(&mut c, &g.proxy_tls);
        check_url(&mut c, "gateway.hookhost_url", Some(&g.hookhost_url));
        if let Some(p) = &g.egress_proxy {
            check_url(&mut c, "gateway.egress_proxy", Some(p));
            check_no_userinfo(
                &mut c,
                "gateway.egress_proxy",
                p,
                "an authenticated egress proxy is not supported through the configuration file",
            );
        }
        if g.ca_dir.is_empty() {
            c.err("gateway.ca_dir", "must not be empty");
        }
        check_approvals(&mut c, &self.approvals, &self.hosted);
        let counters = check_counters(&mut c, &self.ratelimit.counters, &self.env_secrets);
        check_common(&mut c, &self.tls, &self.telemetry);
        let advertised_proxy_url = advertised_proxy_url(g, external_url.as_deref());
        let sandbox_proxy_url =
            sandbox_proxy_url(g, self.runner.backend.as_deref(), &advertised_proxy_url);
        c.finish()?;
        Ok(GatewayConfig {
            counters,
            server: self.server.clone(),
            external_url: external_url.unwrap_or_default(),
            database_url: database_url.unwrap_or_default(),
            max_connections: self.database.max_connections.unwrap_or(10),
            keyring: keyring.unwrap_or_else(empty_keyring),
            internal_ring: internal_ring.unwrap_or_default(),
            secrets: self.secrets.clone(),
            llm: self.llm.clone(),
            governance: governance.unwrap_or_else(|| resolve_governance_lossy(self)),
            gateway: g.clone(),
            internal_bind,
            advertised_proxy_url,
            sandbox_proxy_url,
            approvals: self.approvals.clone(),
            tls: self.tls.clone(),
            telemetry: self.telemetry.clone(),
        })
    }

    pub fn hookhost_config(&self) -> Result<HookhostConfig> {
        let mut c = Ctx::default();
        check_server(&mut c, &self.server, false);
        let internal = ring(
            &mut c,
            "AURORA_INTERNAL_SECRET",
            "AURORA_INTERNAL_ACTIVE_KEY",
            &self.env_secrets.internal_secret,
            &self.env_secrets.internal_active_key,
            RingKind::Internal,
        );
        check_url(
            &mut c,
            "hookhost.api_internal_url",
            Some(&self.hookhost.api_internal_url),
        );
        check_common(&mut c, &self.tls, &self.telemetry);
        c.finish()?;
        Ok(HookhostConfig {
            server: self.server.clone(),
            internal_ring: internal.unwrap_or_default(),
            hookhost: self.hookhost.clone(),
            tls: self.tls.clone(),
            telemetry: self.telemetry.clone(),
        })
    }

    pub fn runner_config(&self) -> Result<RunnerConfig> {
        let mut c = Ctx::default();
        let s = &self.env_secrets;
        let r = &self.runner;
        check_server(&mut c, &self.server, false);
        let token = match &s.runner_token {
            Some(t) => {
                token_prefix(&mut c, "AURORA_RUNNER_TOKEN", t, "aur_");
                Some(t.clone())
            }
            None => {
                c.err("AURORA_RUNNER_TOKEN", "required");
                None
            }
        };
        let session_key = key32(&mut c, "AURORA_RUNNER_SESSION_KEY", &s.runner_session_key);
        let backend = match r.backend.as_deref() {
            None => {
                c.err("runner.backend", "required (podman, kubernetes or fake)");
                None
            }
            Some("podman") => Some(RunnerBackend::Podman),
            Some("kubernetes") => Some(RunnerBackend::Kubernetes),
            Some("fake") => Some(RunnerBackend::Fake),
            Some(other) => {
                c.err(
                    "runner.backend",
                    format!("invalid value `{other}`; expected podman, kubernetes or fake"),
                );
                None
            }
        };
        let api_url = match &r.api_url {
            Some(u) => {
                check_url(&mut c, "runner.api_url", Some(u));
                Some(u.clone())
            }
            None => {
                c.err("runner.api_url", "required");
                None
            }
        };
        let orphan_reap = match r.orphan_reap.as_str() {
            "reap" => Some(OrphanReap::Reap),
            "log_only" => Some(OrphanReap::LogOnly),
            other => {
                c.err(
                    "runner.orphan_reap",
                    format!("invalid value `{other}`; expected reap or log_only"),
                );
                None
            }
        };
        for (k, v) in [
            ("runner.max_sandboxes", r.max_sandboxes),
            ("runner.sandbox_memory_mib", r.sandbox_memory_mib),
            ("runner.sandbox_cpus", r.sandbox_cpus),
            ("runner.sandbox_pids", r.sandbox_pids),
            ("runner.home_gib", r.home_gib),
        ] {
            check_pos(&mut c, k, Some(v));
        }
        check_pos(&mut c, "runner.held_awake_ceiling", r.held_awake_ceiling);
        check_pos(
            &mut c,
            "runner.reconcile_interval_secs",
            Some(r.reconcile_interval_secs),
        );
        if r.image.is_empty() {
            c.err("runner.image", "must not be empty");
        }
        for id in &r.image_harnesses {
            if !KNOWN_HARNESSES.contains(&id.as_str()) {
                c.err("runner.image_harnesses", unknown_harness(id));
            }
        }
        for (i, n) in r.k8s.image_pull_secrets.iter().enumerate() {
            if !is_dns_subdomain(n) {
                c.err(
                    format!("runner.k8s.image_pull_secrets[{i}]"),
                    format!("`{n}` is not a valid Secret name (DNS-1123 subdomain: lowercase alphanumerics, `-` and `.`, at most 253 characters, starting and ending with an alphanumeric)"),
                );
            }
        }
        if backend == Some(RunnerBackend::Podman) && r.sandbox_network.is_empty() {
            c.err("runner.sandbox_network", "must not be empty");
        }
        if let Some(bin) = r.dev_supervisor_binary.as_deref() {
            check_dev_supervisor_binary(&mut c, bin, backend, &self.server, &r.api_url);
        }
        check_dev_switches(&mut c, self);
        // (FIX-116) zero would make every orphan sweep or capacity wait immediate.
        check_pos(
            &mut c,
            "runner.orphan_grace_secs",
            Some(r.orphan_grace_secs),
        );
        check_pos(
            &mut c,
            "runner.capacity_wait_secs",
            Some(r.capacity_wait_secs),
        );
        check_common(&mut c, &self.tls, &self.telemetry);
        // (FIX-094, SEC-09) On podman the ops listener (health, metrics) defaults to loopback:
        // the host's bridge address is sandbox-reachable, so falling back to the
        // sandbox-facing `server.bind` (documented `0.0.0.0`) exposed it. Other backends keep
        // the fallback — in a cluster the ops port is isolated by NetworkPolicy and probes need
        // the pod address (the chart sets `runner.ops_bind` itself).
        let ops_default = if backend == Some(RunnerBackend::Podman) {
            "127.0.0.1"
        } else {
            self.server.bind.as_str()
        };
        let ops_bind = resolve_bind(
            &mut c,
            "runner.ops_bind",
            r.ops_bind.as_deref(),
            ops_default,
        );
        // A podman ops listener that shares an address with (or covers) the sandbox-facing one
        // is a configuration error, not a warning. A loopback ops address is never reachable
        // from a sandbox's own network namespace, even when `server.bind` is loopback too
        // (the dev layout).
        if backend == Some(RunnerBackend::Podman)
            && !is_loopback_host(&ops_bind)
            && let Some(why) = bind_overlap_warning(&self.server.bind, &ops_bind)
        {
            c.err("runner.ops_bind", why);
        }
        c.finish()?;
        Ok(RunnerConfig {
            ops_bind,
            server: self.server.clone(),
            api_url: api_url.unwrap_or_default(),
            backend: backend.unwrap_or(RunnerBackend::Fake),
            token: token.unwrap_or_default(),
            session_key: session_key.unwrap_or_default(),
            orphan_reap: orphan_reap.unwrap_or(OrphanReap::Reap),
            held_awake_ceiling: r
                .held_awake_ceiling
                .unwrap_or_else(|| r.max_sandboxes.saturating_sub(1).max(1)),
            runner: r.clone(),
            terminal: self.terminal.clone(),
            tls: self.tls.clone(),
            telemetry: self.telemetry.clone(),
        })
    }

    pub fn connector_config(&self) -> Result<ConnectorConfig> {
        let mut c = Ctx::default();
        let token = match &self.env_secrets.connector_token {
            Some(t) => {
                token_prefix(&mut c, "AURORA_CONNECTOR_TOKEN", t, "aun_");
                Some(t.clone())
            }
            None => {
                c.err("AURORA_CONNECTOR_TOKEN", "required");
                None
            }
        };
        check_dev_switches(&mut c, self);
        check_common(&mut c, &self.tls, &self.telemetry);
        c.finish()?;
        Ok(ConnectorConfig {
            token: token.unwrap_or_default(),
            tls: self.tls.clone(),
            telemetry: self.telemetry.clone(),
        })
    }

    pub fn connector_host_config(&self) -> Result<ConnectorHostConfig> {
        let mut c = Ctx::default();
        let token = match &self.env_secrets.connector_host_token {
            Some(t) => {
                token_prefix(&mut c, "AURORA_CONNECTOR_HOST_TOKEN", t, "auh_");
                Some(t.clone())
            }
            None => {
                c.err("AURORA_CONNECTOR_HOST_TOKEN", "required");
                None
            }
        };
        check_dev_switches(&mut c, self);
        let h = &self.connector_host;
        check_url(&mut c, "connector_host.api_url", Some(&h.api_url));
        if h.listen
            .rsplit_once(':')
            .is_none_or(|(_, p)| p.parse::<u16>().is_err())
        {
            c.err("connector_host.listen", "must be host:port");
        }
        if let Some(types) = &h.types {
            let id = |t: &String| {
                (1..=64).contains(&t.len())
                    && t.starts_with(|c: char| c.is_ascii_lowercase())
                    && t.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')
                    })
            };
            let distinct: std::collections::BTreeSet<&String> = types.iter().collect();
            if types.is_empty() || !types.iter().all(id) || distinct.len() != types.len() {
                c.err(
                    "connector_host.types",
                    "must be a list of distinct connector type ids",
                );
            }
        }
        check_common(&mut c, &self.tls, &self.telemetry);
        c.finish()?;
        Ok(ConnectorHostConfig {
            token: token.unwrap_or_default(),
            api_url: h.api_url.trim_end_matches('/').to_owned(),
            listen: h.listen.clone(),
            ops_port: h.ops_port,
            types: h.types.clone(),
            test_types: h.test_types,
            tls: self.tls.clone(),
            telemetry: self.telemetry.clone(),
        })
    }

    /// (P4-PRV-2) The relay validates its own slice; the domain check mirrors the API's
    /// `check_previews` (non-empty, lower case, no wildcard), the rest is shape only.
    pub fn relay_config(&self) -> Result<RelayConfig> {
        let mut c = Ctx::default();
        let token = match &self.env_secrets.relay_token {
            Some(t) => {
                token_prefix(&mut c, "AURORA_RELAY_TOKEN", t, "aul_");
                Some(t.clone())
            }
            None => {
                c.err("AURORA_RELAY_TOKEN", "required");
                None
            }
        };
        check_dev_switches(&mut c, self);
        let r = &self.relay;
        check_url(&mut c, "relay.api_url", Some(&r.api_url));
        if r.listen
            .rsplit_once(':')
            .is_none_or(|(_, p)| p.parse::<u16>().is_err())
        {
            c.err("relay.listen", "must be host:port");
        }
        let domain = match r.previews_domain.as_deref() {
            Some(d) if !d.is_empty() => {
                let d = d.to_ascii_lowercase();
                if d.starts_with('*') || d.starts_with('.') || d.contains("..") {
                    c.err(
                        "relay.previews_domain",
                        "must be a bare domain, not a wildcard",
                    );
                }
                if d.split('.').any(|l| l.is_empty()) {
                    c.err("relay.previews_domain", "invalid domain");
                }
                d
            }
            _ => {
                c.err(
                    "relay.previews_domain",
                    "required (the API's previews.domain)",
                );
                String::new()
            }
        };
        // Same rules as `server.trusted_proxies`'s sibling lists: strict CIDRs, `/0` refused
        // (trusting every peer would let any visitor forge their address).
        check_cidr_list(&mut c, "relay.trusted_proxies", &r.trusted_proxies, false);
        // (FIX-116) an operator may only lower the ceilings (PREVIEW_REQUEST_BODY_MAX, docs/02).
        let body_max = aurora_core::limits::PREVIEW_REQUEST_BODY_MAX;
        if r.request_body_max_bytes == 0 || r.request_body_max_bytes > body_max {
            c.err(
                "relay.request_body_max_bytes",
                format!("must be between 1 and {body_max} (an operator may only lower it)"),
            );
        }
        check_pos(&mut c, "relay.max_streams", Some(r.max_streams));
        check_pos(
            &mut c,
            "relay.max_streams_per_user",
            Some(r.max_streams_per_user),
        );
        if r.max_streams_per_user > r.max_streams {
            c.err(
                "relay.max_streams_per_user",
                "must not exceed relay.max_streams",
            );
        }
        check_common(&mut c, &self.tls, &self.telemetry);
        c.finish()?;
        Ok(RelayConfig {
            token: token.unwrap_or_default(),
            api_url: r.api_url.trim_end_matches('/').to_owned(),
            listen: r.listen.clone(),
            ops_port: r.ops_port,
            previews_domain: domain,
            max_streams: r.max_streams,
            max_streams_per_user: r.max_streams_per_user,
            request_body_max_bytes: r.request_body_max_bytes,
            trusted_proxies: r.trusted_proxies.clone(),
            tls: self.tls.clone(),
            telemetry: self.telemetry.clone(),
        })
    }

    /// (P4-SSH-2, D-239) The terminator validates its own slice: its `aut_` credential, a
    /// parsable ed25519 host key (either format; the error never quotes the key), the API URL
    /// and the listen addresses. The pre-auth ceilings are operator-tunable (a balancer that
    /// hides client addresses needs them raised, `15 §SSH access`), only required positive.
    pub fn terminator_config(&self) -> Result<TerminatorConfig> {
        let mut c = Ctx::default();
        let token = match &self.env_secrets.terminator_token {
            Some(t) => {
                token_prefix(&mut c, "AURORA_TERMINATOR_TOKEN", t, "aut_");
                Some(t.clone())
            }
            None => {
                c.err("AURORA_TERMINATOR_TOKEN", "required");
                None
            }
        };
        let host_key = match &self.env_secrets.ssh_host_key {
            Some(k) => {
                if let Err(e) = crate::ssh::parse_ssh_ed25519_private_key(k.expose()) {
                    c.err("AURORA_SSH_HOST_KEY", e);
                }
                Some(k.clone())
            }
            None => {
                c.err("AURORA_SSH_HOST_KEY", "required");
                None
            }
        };
        check_dev_switches(&mut c, self);
        let t = &self.terminator;
        check_url(&mut c, "terminator.api_url", Some(&t.api_url));
        if t.listen
            .rsplit_once(':')
            .is_none_or(|(_, p)| p.parse::<u16>().is_err())
        {
            c.err("terminator.listen", "must be host:port");
        }
        check_pos(&mut c, "terminator.max_preauth", Some(t.max_preauth));
        check_pos(
            &mut c,
            "terminator.max_preauth_per_ip",
            Some(t.max_preauth_per_ip),
        );
        check_pos(
            &mut c,
            "terminator.connect_rate_per_min",
            Some(t.connect_rate_per_min),
        );
        check_pos(&mut c, "terminator.connect_burst", Some(t.connect_burst));
        check_common(&mut c, &self.tls, &self.telemetry);
        c.finish()?;
        Ok(TerminatorConfig {
            token: token.unwrap_or_default(),
            host_key: host_key.unwrap_or_default(),
            api_url: t.api_url.trim_end_matches('/').to_owned(),
            listen: t.listen.clone(),
            ops_port: t.ops_port,
            max_preauth: t.max_preauth,
            max_preauth_per_ip: t.max_preauth_per_ip,
            connect_rate_per_min: t.connect_rate_per_min,
            connect_burst: t.connect_burst,
            telemetry: self.telemetry.clone(),
        })
    }

    /// Effective `known_llm_hosts`: configured list (or built-in), plus
    /// `known_llm_hosts_extra`, minus hosts of configured endpoints.
    pub fn known_llm_hosts(&self) -> Vec<String> {
        let g = &self.governance.llm;
        let mut hosts: Vec<String> = match &g.known_llm_hosts {
            Some(list) => list.clone(),
            None => {
                let has_anthropic = self.llm.endpoints.iter().any(|e| e.provider == "anthropic");
                BUILTIN_KNOWN_LLM_HOSTS
                    .iter()
                    .filter(|h| !(has_anthropic && **h == "api.anthropic.com"))
                    .map(|h| (*h).to_string())
                    .collect()
            }
        };
        hosts.extend(g.known_llm_hosts_extra.iter().cloned());
        let endpoint_hosts: BTreeSet<String> = self
            .llm
            .endpoints
            .iter()
            .filter_map(|e| e.base_url.as_deref().and_then(host_of))
            .collect();
        let mut seen = BTreeSet::new();
        hosts.retain(|h| {
            let l = h.to_ascii_lowercase();
            !endpoint_hosts.contains(&l) && seen.insert(l)
        });
        hosts
    }
}

// ---------------------------------------------------------------- helpers

#[derive(Default)]
struct Ctx {
    errors: Vec<ConfigError>,
}

/// Harness ids of the compile-time supervisor registry (`12 §Harness selection`).
/// (phase 5, P5-HARN, C-1011) `pi`, `goose` and `opencode` join `claude-code` and `codex`.
pub const KNOWN_HARNESSES: [&str; 6] = ["claude-code", "codex", "pi", "goose", "opencode", "fake"];

/// The "unknown harness" message, listing every known id.
fn unknown_harness(id: &str) -> String {
    format!(
        "unknown harness {id:?}; known: {}",
        KNOWN_HARNESSES.join(", ")
    )
}

/// Longest brief an agent may carry (`10 §Default agent`).
const MAX_BRIEF_CHARS: usize = 20_000;

/// `agents.default_brief`: at most 20 000 characters; empty (or blank) means the built-in neutral default.
fn check_agents(c: &mut Ctx, a: &AgentsSection) -> AgentsSection {
    let mut out = a.clone();
    if a.default_brief.trim().is_empty() {
        out.default_brief = crate::raw::DEFAULT_AGENT_BRIEF.to_string();
    } else if a.default_brief.chars().count() > MAX_BRIEF_CHARS {
        c.err(
            "agents.default_brief",
            format!("must be at most {MAX_BRIEF_CHARS} characters"),
        );
    }
    out
}

impl Ctx {
    fn err(&mut self, key: impl Into<String>, msg: impl Into<String>) {
        self.errors.push(ConfigError::new(key, msg));
    }
    fn finish(self) -> std::result::Result<(), ConfigErrors> {
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(ConfigErrors(self.errors))
        }
    }
}

fn empty_keyring() -> Keyring {
    Keyring {
        keys: vec![],
        active: String::new(),
    }
}

fn b64() -> GeneralPurpose {
    GeneralPurpose::new(
        &B64_ALPHABET,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    )
}

fn decode32(s: &str) -> std::result::Result<[u8; 32], String> {
    let bytes = b64()
        .decode(s.trim())
        .map_err(|_| "not valid base64".to_string())?;
    <[u8; 32]>::try_from(bytes.as_slice())
        .map_err(|_| format!("must decode to exactly 32 bytes (got {})", bytes.len()))
}

fn key32(c: &mut Ctx, name: &str, v: &Option<Redacted<String>>) -> Option<Redacted<[u8; 32]>> {
    let Some(v) = v else {
        c.err(name, "required");
        return None;
    };
    match decode32(v.expose()) {
        Ok(k) => Some(Redacted::new(k)),
        Err(m) => {
            c.err(name, m);
            None
        }
    }
}

/// Parse a signing-key / internal-secret ring (`08 §4`, RFE-007). A bare value is ring `v0`;
/// errors name the variable and never include values.
fn ring(
    c: &mut Ctx,
    name: &str,
    active_name: &str,
    v: &Option<Redacted<String>>,
    active: &Option<Redacted<String>>,
    kind: RingKind,
) -> Option<SecretRing> {
    let Some(v) = v else {
        c.err(name, "required");
        return None;
    };
    match SecretRing::parse(
        v.expose(),
        active.as_ref().map(|a| a.expose().as_str()),
        kind,
    ) {
        Ok(r) => Some(r),
        Err(e) => {
            let msg = e.to_string();
            let key = if msg.contains("active key id") {
                active_name
            } else {
                name
            };
            c.err(key, msg.trim_start_matches("invalid keyring: "));
            None
        }
    }
}

fn token_prefix(c: &mut Ctx, name: &str, v: &Redacted<String>, prefix: &str) {
    let t = v.expose();
    if !t.starts_with(prefix) || t.len() <= prefix.len() || t.chars().any(char::is_whitespace) {
        c.err(
            name,
            format!("must start with `{prefix}` and contain no whitespace"),
        );
    }
}

fn bootstrap_connectors(
    c: &mut Ctx,
    v: &Option<Redacted<String>>,
) -> Vec<(String, Redacted<String>)> {
    const NAME: &str = "AURORA_BOOTSTRAP_CONNECTOR_TOKENS";
    let mut out = Vec::new();
    let Some(v) = v else {
        return out;
    };
    for item in v
        .expose()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match item.split_once(':') {
            Some((id, tok))
                if valid_connector_id(id) && tok.starts_with("aun_") && tok.len() > 4 =>
            {
                out.push((id.to_string(), Redacted::new(tok.to_string())));
            }
            _ => c.err(
                NAME,
                "entries must be `id:aun_…` (id: [a-z][a-z0-9-]{1,31})",
            ),
        }
    }
    out
}

/// `AURORA_BOOTSTRAP_CONNECTOR_HOST_TOKENS` (FIX-120): a JSON array of
/// `{"name": 1-80 chars, "token": "auh_…", "types": [connector type ids]}`; names and tokens
/// are unique and every type list is non-empty.
fn bootstrap_host_tokens(
    c: &mut Ctx,
    v: &Option<Redacted<String>>,
) -> Vec<(String, Redacted<String>, Vec<String>)> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Item {
        name: String,
        token: String,
        types: Vec<String>,
    }
    const NAME: &str = "AURORA_BOOTSTRAP_CONNECTOR_HOST_TOKENS";
    let mut out: Vec<(String, Redacted<String>, Vec<String>)> = Vec::new();
    let Some(v) = v else {
        return out;
    };
    let Ok(items) = serde_json::from_str::<Vec<Item>>(v.expose()) else {
        c.err(NAME, "must be a JSON array of {name, token, types}");
        return out;
    };
    for it in items {
        let name = it.name.trim().to_owned();
        let mut types: Vec<String> = it.types.iter().map(|t| t.trim().to_owned()).collect();
        types.sort();
        types.dedup();
        let ok = !name.is_empty()
            && name.chars().count() <= 80
            && !name.chars().any(char::is_control)
            && it.token.starts_with("auh_")
            && it.token.len() > 4
            && !types.is_empty()
            && types.len() <= 64
            && types.iter().all(|t| valid_id(t));
        if !ok {
            c.err(
                NAME,
                "each entry needs a name (1-80 chars), an `auh_…` token and a non-empty list of connector type ids",
            );
        } else if out
            .iter()
            .any(|(n, t, _)| *n == name || t.expose() == &it.token)
        {
            c.err(NAME, "names and tokens must be unique");
        } else {
            out.push((name, Redacted::new(it.token), types));
        }
    }
    out
}

/// Connector ids as stored (`connectors.id` check): `[a-z][a-z0-9-]{1,31}`.
fn valid_connector_id(s: &str) -> bool {
    let b = s.as_bytes();
    (2..=32).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn check_database_url(c: &mut Ctx, v: &Option<Redacted<String>>) -> Option<Redacted<String>> {
    const NAME: &str = "AURORA_DATABASE_URL";
    let Some(v) = v else {
        c.err(NAME, "required");
        return None;
    };
    let u = v.expose();
    if !(u.starts_with("postgres://") || u.starts_with("postgresql://")) {
        c.err(NAME, "must be a postgres:// or postgresql:// URL");
        return None;
    }
    Some(v.clone())
}

fn check_keyring(c: &mut Ctx, s: &EnvSecrets) -> Option<Keyring> {
    const KEYS: &str = "AURORA_ENCRYPTION_KEYS";
    const ACTIVE: &str = "AURORA_ENCRYPTION_ACTIVE_KEY";
    let mut keys: Vec<KeyringEntry> = Vec::new();
    let mut ok = true;
    match &s.encryption_keys {
        None => {
            c.err(KEYS, "required");
            ok = false;
        }
        Some(v) => {
            for item in v
                .expose()
                .split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
            {
                let Some((id, b)) = item.split_once(':') else {
                    c.err(KEYS, "entries must be `<key_id>:<base64 32 bytes>`");
                    ok = false;
                    continue;
                };
                if !(1..=16).contains(&id.len())
                    || !id
                        .chars()
                        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
                {
                    c.err(KEYS, "key ids must match [a-z0-9]{1,16}");
                    ok = false;
                    continue;
                }
                if keys.iter().any(|k| k.id == id) {
                    c.err(KEYS, format!("duplicate key id `{id}`"));
                    ok = false;
                    continue;
                }
                match decode32(b) {
                    Ok(k) => keys.push(KeyringEntry {
                        id: id.to_string(),
                        key: Redacted::new(k),
                    }),
                    Err(m) => {
                        c.err(KEYS, format!("key `{id}`: {m}"));
                        ok = false;
                    }
                }
            }
            if ok && keys.is_empty() {
                c.err(KEYS, "must contain at least one key");
                ok = false;
            }
        }
    }
    let active = match &s.encryption_active_key {
        None => {
            c.err(ACTIVE, "required");
            return None;
        }
        Some(a) => a.expose().trim().to_string(),
    };
    if ok && !keys.iter().any(|k| k.id == active) {
        c.err(
            ACTIVE,
            format!("key id `{active}` is not present in {KEYS}"),
        );
        ok = false;
    }
    ok.then_some(Keyring { keys, active })
}

/// Class names accepted under `ratelimit.api.classes` (docs/05 §Conventions).
pub const API_RATE_CLASSES: [&str; 11] = [
    "general",
    "write",
    "message",
    "upload",
    "simulate",
    "search",
    "export",
    "telemetry",
    "files",
    "check",
    "invite",
];

fn check_ratelimit(c: &mut Ctx, r: &ApiRateSection) {
    if !(0.1..=100.0).contains(&r.multiplier) {
        c.err("ratelimit.api.multiplier", "must be between 0.1 and 100");
    }
    if r.org_per_minute == 0 {
        c.err("ratelimit.api.org_per_minute", "must be at least 1");
    }
    for (name, o) in &r.classes {
        let key = format!("ratelimit.api.classes.{name}");
        if !API_RATE_CLASSES.contains(&name.as_str()) {
            c.err(
                &key,
                format!(
                    "unknown class (expected one of {})",
                    API_RATE_CLASSES.join(", ")
                ),
            );
            continue;
        }
        if o.per_minute.is_some() && o.per_hour.is_some() {
            c.err(&key, "set either per_minute or per_hour, not both");
        }
        for (field, v) in [
            ("per_minute", o.per_minute),
            ("per_hour", o.per_hour),
            ("burst", o.burst),
        ] {
            if v == Some(0) {
                c.err(format!("{key}.{field}"), "must be at least 1");
            }
        }
    }
}

/// `ratelimit.counters.*` (phase 4, P4-CNT, D-119, SEC-62): an unknown backend, an `open` (or
/// any unknown) `on_unavailable` value, a password in the address and a plaintext remote Redis
/// without `allow_plaintext` each refuse startup, naming the key.
fn check_counters(c: &mut Ctx, r: &CountersSection, s: &EnvSecrets) -> CountersConfig {
    const K: &str = "ratelimit.counters";
    let backend = match r.backend.as_str() {
        "memory" => CounterBackend::Memory,
        "postgres" => CounterBackend::Postgres,
        "redis" => CounterBackend::Redis,
        other => {
            c.err(
                format!("{K}.backend"),
                format!("unknown backend `{other}` (expected memory, postgres or redis)"),
            );
            CounterBackend::Memory
        }
    };
    let shared = |c: &mut Ctx, key: &str, v: &str| match v {
        "shared" => true,
        "memory" => false,
        other => {
            c.err(
                format!("{K}.{key}"),
                format!("`{other}` is not valid (expected shared or memory)"),
            );
            false
        }
    };
    let api_shared = shared(c, "api", &r.api) && backend != CounterBackend::Memory;
    let gateway_shared = shared(c, "gateway", &r.gateway) && backend != CounterBackend::Memory;
    let policy = |c: &mut Ctx, class: &str, v: &str| {
        aurora_counters::ClassPolicy::parse(v).unwrap_or_else(|e| {
            c.err(format!("{K}.on_unavailable.{class}"), e);
            aurora_counters::ClassPolicy::Local
        })
    };
    let security = policy(c, "security", &r.on_unavailable.security);
    let management = policy(c, "management", &r.on_unavailable.management);
    let gateway = policy(c, "gateway", &r.on_unavailable.gateway);
    if !(10..=2000).contains(&r.timeout_ms) {
        c.err(format!("{K}.timeout_ms"), "must be between 10 and 2000");
    }
    if !(1..=32).contains(&r.postgres.pool_size) {
        c.err(
            format!("{K}.postgres.pool_size"),
            "must be between 1 and 32",
        );
    }
    let rd = &r.redis;
    if !(0..=65_535).contains(&rd.db) {
        c.err(format!("{K}.redis.db"), "must be a database index");
    }
    if let Err(e) = aurora_counters::address::check_key_prefix(&rd.key_prefix) {
        c.err(format!("{K}.redis.key_prefix"), e);
    }
    let mut redis = None;
    match (&rd.address, backend) {
        (None, CounterBackend::Redis) => c.err(
            format!("{K}.redis.address"),
            "required when backend = \"redis\"",
        ),
        (Some(a), _) => match aurora_counters::address::parse_address(a, rd.allow_plaintext) {
            Ok(p) => {
                redis = Some(CountersRedisConfig {
                    address: a.clone(),
                    allow_plaintext: rd.allow_plaintext,
                    username: s.redis_username.clone(),
                    password: s.redis_password.clone(),
                    ca_file: rd.ca_file.clone(),
                    db: rd.db,
                    key_prefix: rd.key_prefix.clone(),
                    plaintext_remote: p.plaintext_remote,
                });
            }
            Err(e) => c.err(format!("{K}.redis.address"), e),
        },
        (None, _) => {}
    }
    CountersConfig {
        backend,
        api_shared,
        gateway_shared,
        security,
        management,
        gateway,
        timeout: std::time::Duration::from_millis(r.timeout_ms),
        pg_pool_size: r.postgres.pool_size,
        redis,
    }
}

/// Kubernetes DNS-1123 subdomain: what a Secret name must be.
fn is_dns_subdomain(s: &str) -> bool {
    let alnum = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    !s.is_empty() && s.len() <= 253 && s.split('.').all(|label| {
        let mut ch = label.chars();
        matches!((ch.next(), label.chars().next_back()), (Some(a), Some(b)) if alnum(a) && alnum(b))
            && label.chars().all(|c| alnum(c) || c == '-')
    })
}

fn check_pos<T: Into<u64> + Copy>(c: &mut Ctx, key: &str, v: Option<T>) {
    if v.is_some_and(|v| v.into() == 0) {
        c.err(key, "must be greater than 0");
    }
}

/// (P4-GRP-2) `scim.allowed_email_domains`: exact domains (no `@`, no wildcard, at least one
/// dot), matched case-insensitively against the domain of provisioned e-mails.
fn check_scim_domains(c: &mut Ctx, key: &str, domains: &[String]) {
    for d in domains {
        let d = d.trim();
        let bad = d.is_empty()
            || d.contains('@')
            || d.contains('*')
            || !d.contains('.')
            || d.starts_with('.')
            || d.ends_with('.')
            || !d
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '-');
        if bad {
            c.err(key, format!("`{d}` is not a domain (like `example.com`)"));
        }
    }
}

fn check_url(c: &mut Ctx, key: &str, v: Option<&str>) {
    if let Some(v) = v
        && let Err(m) = parse_url(v, &["http", "https"])
    {
        c.err(key, m);
    }
}

/// (phase 1, RFE-002) The proxy listener is TLS-only, so the advertised URL must be `https://`.
fn check_proxy_url(c: &mut Ctx, key: &str, v: Option<&str>) {
    let Some(v) = v else { return };
    match parse_url(v, &["http", "https"]) {
        Err(m) => c.err(key, m),
        Ok(_) if !v.trim_start().to_ascii_lowercase().starts_with("https://") => c.err(
            key,
            "must be an https:// URL: the gateway proxy listener is TLS-only (docs/06 §Proxy listener TLS)",
        ),
        Ok(_) => {}
    }
}

/// (FIX-010, D-87) `gateway.sandbox_proxy_url`: `https://host[:port]` only (no path, query,
/// fragment or credentials); sandboxes dial it and verify the proxy certificate against its host.
fn check_sandbox_proxy_url(c: &mut Ctx, v: Option<&str>) {
    const KEY: &str = "gateway.sandbox_proxy_url";
    let Some(v) = v else { return };
    check_proxy_url(c, KEY, Some(v));
    if let Ok(p) = parse_url(v, &["https"])
        && (p.has_userinfo || p.has_query_or_fragment || !(p.path.is_empty() || p.path == "/"))
    {
        c.err(
            KEY,
            "must be https://host[:port] only (no path, query, fragment or credentials)",
        );
    }
}

/// Where hosted sandboxes dial the gateway proxy (FIX-010, D-87): the explicit key; else on the
/// Kubernetes backend the host alias the runner writes into every sandbox Pod
/// (`https://aurora-gateway:4102`); else the advertised proxy URL (podman: its sandbox network
/// resolves the external host, unchanged behaviour; fake: unused).
fn sandbox_proxy_url(g: &GatewaySection, backend: Option<&str>, advertised: &str) -> String {
    if let Some(u) = &g.sandbox_proxy_url {
        return u.clone();
    }
    match backend {
        Some("kubernetes") => format!("https://{KUBERNETES_GATEWAY_HOST}:{GATEWAY_PROXY_PORT}"),
        _ => advertised.to_owned(),
    }
}

/// `gateway.proxy_tls.*`: certificate and key come as a pair; names must be DNS names or IPs.
fn check_proxy_tls(c: &mut Ctx, t: &crate::raw::ProxyTlsSection) {
    match (&t.cert_file, &t.key_file) {
        (Some(a), Some(b)) => {
            if a.is_empty() {
                c.err("gateway.proxy_tls.cert_file", "must not be empty");
            }
            if b.is_empty() {
                c.err("gateway.proxy_tls.key_file", "must not be empty");
            }
        }
        (Some(_), None) => c.err(
            "gateway.proxy_tls.key_file",
            "required when gateway.proxy_tls.cert_file is set (both or neither)",
        ),
        (None, Some(_)) => c.err(
            "gateway.proxy_tls.cert_file",
            "required when gateway.proxy_tls.key_file is set (both or neither)",
        ),
        (None, None) => {}
    }
    for n in &t.names {
        let ok = !n.is_empty()
            && n.len() <= 253
            && n.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | ':' | '*'));
        if !ok {
            c.err(
                "gateway.proxy_tls.names",
                format!("`{n}` is not a DNS name or IP address"),
            );
        }
    }
}

/// Resolve an optional secondary bind address, validating it when present.
fn resolve_bind(c: &mut Ctx, key: &str, v: Option<&str>, fallback: &str) -> String {
    match v {
        None => fallback.to_string(),
        Some(b) => {
            if !is_bind_addr(b) {
                c.err(key, format!("`{b}` is not an IP address"));
            }
            b.trim_start_matches('[').trim_end_matches(']').to_string()
        }
    }
}

/// SEC-09 defence in depth: a message when the internal/ops listener can be
/// reached through the same address as the sandbox-facing listener.
pub fn bind_overlap_warning(sandbox_facing: &str, internal: &str) -> Option<&'static str> {
    let strip = |s: &str| s.trim_start_matches('[').trim_end_matches(']').to_string();
    let (a, b) = (
        strip(sandbox_facing).parse::<std::net::IpAddr>().ok()?,
        strip(internal).parse::<std::net::IpAddr>().ok()?,
    );
    // An unspecified internal bind covers every address, including the sandbox-facing one.
    if a == b || b.is_unspecified() {
        Some(
            "SEC-09: internal listener shares an address with the sandbox-facing listener; \
             bind it to a core-network-only address or isolate it with NetworkPolicy",
        )
    } else {
        None
    }
}

/// Returns the normalized external URL (no trailing slash) when valid/required.
/// True for `localhost` and loopback IP literals.
fn is_loopback_host(h: &str) -> bool {
    let h = h
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .unwrap_or(h);
    h == "localhost"
        || h.parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// OPS-018: the dev-only supervisor bind-mount is a host-path mount into a sandbox, so it is
/// refused unless the whole instance is visibly a developer's: podman backend, loopback
/// `server.bind`, loopback `server.external_url` and `runner.api_url`. Never for production.
fn check_dev_supervisor_binary(
    c: &mut Ctx,
    bin: &str,
    backend: Option<RunnerBackend>,
    server: &ServerSection,
    api_url: &Option<String>,
) {
    const KEY: &str = "runner.dev_supervisor_binary";
    if !bin.starts_with('/')
        || bin.contains(':')
        || bin.split('/').any(|p| p == "..")
        || bin.chars().any(|ch| ch.is_control() || ch == ',')
    {
        c.err(KEY, "must be an absolute path without `:`, `,` or `..`");
    }
    if backend != Some(RunnerBackend::Podman) {
        c.err(KEY, "only supported with runner.backend = \"podman\"");
    }
    let bind = server
        .bind
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .unwrap_or(&server.bind);
    if !bind
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
    {
        c.err(
            KEY,
            "refused outside dev mode: server.bind must be a loopback address",
        );
    }
    let loopback_url = |u: &str| host_of(u).is_some_and(|h| is_loopback_host(&h));
    match server.external_url.as_deref() {
        Some(u) if loopback_url(u) => {}
        _ => c.err(
            KEY,
            "refused outside dev mode: server.external_url must be a localhost/loopback URL",
        ),
    }
    if !api_url.as_deref().is_some_and(loopback_url) {
        c.err(
            KEY,
            "refused outside dev mode: runner.api_url must be a localhost/loopback URL",
        );
    }
}

/// (FIX-116, SEC-02) Development-only switches are refused unless `server.external_url` is a
/// loopback origin: each one removes a production protection (sandbox network isolation,
/// package signatures, the fake harness, the connector-host test types, the whole `/v1` limiter).
fn check_dev_switches(c: &mut Ctx, raw: &RawConfig) {
    let loopback = raw
        .server
        .external_url
        .as_deref()
        .and_then(host_of)
        .is_some_and(|h| is_dev_idp_host(&h));
    if loopback {
        return;
    }
    for (key, on) in [
        (
            "runner.dev_allow_external_network",
            raw.runner.dev_allow_external_network,
        ),
        ("plugins.allow_unsigned", raw.plugins.allow_unsigned),
        ("hosted.allow_fake_harness", raw.hosted.allow_fake_harness),
        ("connector_host.test_types", raw.connector_host.test_types),
        ("ratelimit.api.enabled", !raw.ratelimit.api.enabled),
    ] {
        if on {
            let shown = if key == "ratelimit.api.enabled" {
                "false"
            } else {
                "true"
            };
            c.err(
                key,
                format!(
                    "refused outside dev mode: {key} = {shown} needs server.external_url on localhost, *.localhost, 127.0.0.1 or [::1]"
                ),
            );
        }
    }
}

/// (FIX-116) A URL that carries credentials is refused: the configuration file is rendered into
/// a ConfigMap and read by every replica, secrets come from the environment.
fn check_no_userinfo(c: &mut Ctx, key: &str, v: &str, hint: &str) {
    if parse_url(v, &["http", "https", "smtp", "smtps"]).is_ok_and(|p| p.has_userinfo) {
        c.err(
            key,
            format!("must not embed credentials (userinfo); {hint}"),
        );
    }
}

/// (P4-SSH-1, D-239, C-797) `[ssh]`: the public address, the certificate lifetime, the retired CA
/// keys, and — only when enabled — a parsable `AURORA_SSH_CA_KEY`, named in the refusal. The key
/// itself never appears in an error.
fn check_ssh(
    c: &mut Ctx,
    ssh: &SshSection,
    s: &EnvSecrets,
    external_url: Option<&str>,
    background_cap_secs: u64,
    terminal_enabled: bool,
) -> SshConfig {
    let default_host = external_url
        .and_then(|u| parse_url(u, &["http", "https"]).ok())
        .map(|p| p.host)
        .unwrap_or_default();
    let public_host = match ssh.public_host.as_deref().map(str::trim) {
        None | Some("") => default_host,
        Some(h) => {
            let ok = !h.is_empty()
                && h.len() <= 253
                && h.chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | ':' | '_'));
            if !ok {
                c.err(
                    "ssh.public_host",
                    "must be a host name or IP address (no scheme, port, path or spaces)",
                );
            }
            h.to_owned()
        }
    };
    if ssh.public_port == 0 {
        c.err("ssh.public_port", "must be between 1 and 65535");
    }
    if !(60..=86_400).contains(&ssh.cert_ttl_secs) {
        c.err("ssh.cert_ttl_secs", "must be between 60 and 86400 seconds");
    }
    // (P4-SSH-2) the caps and clocks only tighten the limits of `aurora_core::limits`.
    use aurora_core::limits as lim;
    if ssh.sessions_per_user == 0 || ssh.sessions_per_user > lim::SSH_SESSIONS_PER_USER {
        c.err(
            "ssh.sessions_per_user",
            format!("must be between 1 and {}", lim::SSH_SESSIONS_PER_USER),
        );
    }
    if ssh.sessions_per_agent == 0 || ssh.sessions_per_agent > lim::SSH_SESSIONS_PER_AGENT {
        c.err(
            "ssh.sessions_per_agent",
            format!("must be between 1 and {}", lim::SSH_SESSIONS_PER_AGENT),
        );
    }
    if ssh.idle_timeout_secs == 0 || ssh.idle_timeout_secs > lim::SSH_IDLE_TIMEOUT.as_secs() {
        c.err(
            "ssh.idle_timeout_secs",
            format!("must be between 1 and {}", lim::SSH_IDLE_TIMEOUT.as_secs()),
        );
    }
    if ssh.awake_cap_secs == 0 || ssh.awake_cap_secs > background_cap_secs {
        c.err(
            "ssh.awake_cap_secs",
            "must be greater than 0 and at most hosted.background_cap_secs",
        );
    }
    if ssh.wake_wait_secs == 0 || ssh.wake_wait_secs > lim::SSH_WAKE_WAIT.as_secs() {
        c.err(
            "ssh.wake_wait_secs",
            format!("must be between 1 and {}", lim::SSH_WAKE_WAIT.as_secs()),
        );
    }
    for (i, line) in ssh.ca.previous_public_keys.iter().enumerate() {
        if let Err(m) = crate::ssh::parse_ssh_ed25519_public_key(line) {
            c.err(format!("ssh.ca.previous_public_keys[{i}]"), m);
        }
    }
    if ssh.enabled {
        // (FIX-162, D-358) SSH runs on the web terminal's exec path; without it every exec is refused.
        if !terminal_enabled {
            c.err(
                "ssh.enabled",
                "requires terminal.enabled (or terminal.available) (SSH runs on the web terminal's exec path, D-358)",
            );
        }
        match &s.ssh_ca_key {
            None => c.err(
                "AURORA_SSH_CA_KEY",
                "required when ssh.enabled is true (ed25519:<base64 32-byte seed> or an unencrypted OpenSSH ed25519 private key)",
            ),
            Some(k) => {
                if let Err(m) = crate::ssh::parse_ssh_ed25519_private_key(k.expose()) {
                    c.err("AURORA_SSH_CA_KEY", m);
                }
            }
        }
    }
    SshConfig {
        enabled: ssh.enabled,
        public_host,
        public_port: ssh.public_port,
        cert_ttl_secs: ssh.cert_ttl_secs,
        sessions_per_user: ssh.sessions_per_user,
        sessions_per_agent: ssh.sessions_per_agent,
        idle_timeout_secs: ssh.idle_timeout_secs,
        awake_cap_secs: ssh.awake_cap_secs,
        wake_wait_secs: ssh.wake_wait_secs,
        previous_public_keys: ssh
            .ca
            .previous_public_keys
            .iter()
            .map(|l| l.trim().to_owned())
            .collect(),
    }
}

/// (FIX-290, SEC-170) A typo must never leave a range open: every entry is a CIDR.
fn check_refused_ranges(c: &mut Ctx, entries: &[String]) {
    for (i, e) in entries.iter().enumerate() {
        if aurora_core::ranges::RefusedRanges::parse(std::slice::from_ref(e)).is_err() {
            c.err(
                format!("gateway.self_hosted_refused_ranges[{i}]"),
                format!("`{e}` is not a CIDR"),
            );
        }
    }
}

fn check_server(c: &mut Ctx, s: &ServerSection, need_external: bool) -> Option<String> {
    if !is_bind_addr(&s.bind) {
        c.err("server.bind", format!("`{}` is not an IP address", s.bind));
    }
    for (i, p) in s.trusted_proxies.iter().enumerate() {
        if !is_cidr(p) {
            c.err(
                format!("server.trusted_proxies[{i}]"),
                format!("`{p}` is not a CIDR"),
            );
        }
    }
    match s.external_url.as_deref() {
        None | Some("") => {
            if need_external {
                c.err("server.external_url", "required");
            }
            None
        }
        Some(u) => match parse_url(u, &["http", "https"]) {
            Ok(p)
                if (p.path.is_empty() || p.path == "/")
                    && !p.has_query_or_fragment
                    && !p.has_userinfo =>
            {
                Some(u.trim_end_matches('/').to_string())
            }
            Ok(_) => {
                c.err("server.external_url", "must be an origin (scheme://host[:port]) without credentials, path, query or fragment");
                None
            }
            Err(m) => {
                c.err("server.external_url", m);
                None
            }
        },
    }
}

fn advertised_proxy_url(g: &GatewaySection, external: Option<&str>) -> String {
    if let Some(u) = &g.advertised_proxy_url {
        return u.clone();
    }
    match external.and_then(host_of) {
        Some(h) if h.contains(':') => format!("https://[{h}]:{GATEWAY_PROXY_PORT}"),
        Some(h) => format!("https://{h}:{GATEWAY_PROXY_PORT}"),
        None => String::new(),
    }
}

fn check_common(c: &mut Ctx, tls: &TlsSection, t: &TelemetrySection) {
    if tls.extra_ca_bundle.as_deref() == Some("") {
        c.err("tls.extra_ca_bundle", "must not be empty when set");
    }
    if t.log_level.trim().is_empty() {
        c.err("telemetry.log_level", "must not be empty");
    }
    check_url(c, "telemetry.otlp_endpoint", t.otlp_endpoint.as_deref());
    if !(t.sample_ratio.is_finite() && (0.0..=1.0).contains(&t.sample_ratio)) {
        c.err("telemetry.sample_ratio", "must be a number from 0.0 to 1.0");
    }
}

fn check_auth(
    c: &mut Ctx,
    a: &AuthSection,
    s: &EnvSecrets,
    external_url: Option<&str>,
) -> (Option<SignupMode>, Option<OrgCreation>) {
    let signup = match a.signup_mode.as_str() {
        "open" => Some(SignupMode::Open),
        "invite_only" => Some(SignupMode::InviteOnly),
        "sso_jit" => Some(SignupMode::SsoJit),
        o => {
            c.err(
                "auth.signup_mode",
                format!("invalid value `{o}`; expected open, invite_only or sso_jit"),
            );
            None
        }
    };
    let org = match a.org_creation.as_str() {
        "instance_admins" => Some(OrgCreation::InstanceAdmins),
        "anyone" => Some(OrgCreation::Anyone),
        o => {
            c.err(
                "auth.org_creation",
                format!("invalid value `{o}`; expected instance_admins or anyone"),
            );
            None
        }
    };
    for (i, e) in a.instance_admins.iter().enumerate() {
        if !e.contains('@') {
            c.err(
                format!("auth.instance_admins[{i}]"),
                "must be an email address",
            );
        }
    }
    for (i, o) in a.trusted_origins.iter().enumerate() {
        check_url(c, &format!("auth.trusted_origins[{i}]"), Some(o));
    }
    check_pos(c, "auth.session_idle_secs", Some(a.session_idle_secs));
    check_pos(
        c,
        "auth.session_absolute_secs",
        Some(a.session_absolute_secs),
    );
    if a.cli_key_ttl_days > 3650 {
        c.err(
            "auth.cli_key_ttl_days",
            "must be at most 3650 (0 = never expires)",
        );
    }
    if a.session_idle_secs > a.session_absolute_secs {
        c.err(
            "auth.session_idle_secs",
            "must not exceed auth.session_absolute_secs",
        );
    }
    let mut ids = BTreeSet::new();
    for (i, p) in a.oidc_providers.iter().enumerate() {
        let k = |f: &str| format!("auth.oidc_providers[{i}].{f}");
        if !valid_id(&p.id) {
            c.err(k("id"), "required; lowercase letters, digits, `_` or `-`");
        } else if !ids.insert(p.id.as_str()) {
            c.err(k("id"), format!("duplicate provider id `{}`", p.id));
        }
        if p.issuer.is_empty() {
            c.err(k("issuer"), "required");
        } else {
            check_url(c, &k("issuer"), Some(&p.issuer));
        }
        if p.require_email_verified == Some(false) {
            c.err(
                k("require_email_verified"),
                "removed in phase 1 (RFE-004): an ID token without email_verified = true is always refused; delete the key",
            );
        }
        if p.client_id.is_empty() {
            c.err(k("client_id"), "required");
        }
        if p.client_secret.is_some() && !p.client_secret_env.is_empty() {
            c.err(
                k("client_secret"),
                "client_secret and client_secret_env are exclusive: set one",
            );
        } else if p.client_secret.is_some() {
            // A secret the dashboard sealed (SET-4): opened by the API when the provider is used.
        } else if p.client_secret_env.is_empty() {
            c.err(
                k("client_secret_env"),
                "required (or a sealed client_secret)",
            );
        } else if !s.oidc_client_secrets.contains_key(&p.id) {
            c.err(
                k("client_secret_env"),
                format!(
                    "environment variable {} (or {0}_FILE) is not set",
                    p.client_secret_env
                ),
            );
        }
        if p.allowed_email_domains
            .iter()
            .any(|d| d.trim().trim_start_matches('@').is_empty() || d.contains(char::is_whitespace))
        {
            c.err(
                k("allowed_email_domains"),
                "entries must be non-empty domains such as `example.com`",
            );
        }
        // D-118: an exact domain (no `@`, wildcard, whitespace or empty label); trusting a
        // malformed entry would either never match or trust more than the operator meant.
        if p.trusted_email_domains.iter().any(|d| {
            d.is_empty()
                || d.contains(['@', '*'])
                || d.contains(char::is_whitespace)
                || d.split('.').any(str::is_empty)
                || !d.contains('.')
        }) {
            c.err(
                k("trusted_email_domains"),
                "entries must be exact domains such as `example.com` (no `@`, wildcard or subdomain pattern)",
            );
        }
        if let Some(j) = &p.jit {
            if j.org_slug.is_empty() {
                c.err(k("jit.org_slug"), "required");
            }
            if j.role != "member" && j.role != "admin" {
                c.err(k("jit.role"), "must be member or admin");
            }
            if !matches!(j.workspace_role.as_str(), "" | "member" | "approver") {
                c.err(k("jit.workspace_role"), "must be member or approver");
            }
        }
        check_role_mappings(c, &format!("auth.oidc_providers[{i}]"), p);
    }
    if a.dev_idp.enabled {
        check_dev_idp(c, &a.dev_idp, &a.oidc_providers, external_url);
    } else if a.oidc_providers.is_empty() {
        // Phase 1, RFE-004: there is no other way to sign in.
        c.err(
            "auth.oidc_providers",
            "no_oidc_provider: at least one OIDC provider is required (or auth.dev_idp.enabled for development)",
        );
    }
    (signup, org)
}

/// (P4-IDP-1, D-139) Startup validation of `role_claim` / `role_mappings`: every error names its key.
fn check_role_mappings(c: &mut Ctx, prefix: &str, p: &OidcProvider) {
    let k = |f: &str| format!("{prefix}.{f}");
    if let Some(rc) = &p.role_claim
        && (rc.is_empty()
            || rc.len() > 200
            || rc.split('.').any(str::is_empty)
            || rc.contains(char::is_whitespace))
    {
        c.err(
            k("role_claim"),
            "must be a dot path such as `roles` or `resource_access.aurora.roles`",
        );
    }
    if !matches!(p.role_claim_source.as_str(), "" | "id_token" | "userinfo") {
        c.err(k("role_claim_source"), "must be id_token or userinfo");
    }
    // (P4-GRP-1, D-156) `group_claim` follows the same path and source rules.
    if let Some(gc) = &p.group_claim
        && (gc.is_empty()
            || gc.len() > 200
            || gc.split('.').any(str::is_empty)
            || gc.contains(char::is_whitespace))
    {
        c.err(
            k("group_claim"),
            "must be a dot path such as `cern_roles` or `groups`",
        );
    }
    if !matches!(p.group_claim_source.as_str(), "" | "id_token" | "userinfo") {
        c.err(k("group_claim_source"), "must be id_token or userinfo");
    }
    // (P6-PINGS, D-519(g)) The SSO username's claim follows the same path rule.
    if let Some(uc) = &p.username_claim
        && (uc.is_empty()
            || uc.len() > 200
            || uc.split('.').any(str::is_empty)
            || uc.contains(char::is_whitespace))
    {
        c.err(
            k("username_claim"),
            "must be a claim name such as `preferred_username` or `cern_upn`",
        );
    }
    if !p.role_mappings.is_empty() && p.role_claim.is_none() {
        c.err(k("role_claim"), "required when role_mappings is set");
    }
    if p.require_role && p.role_mappings.is_empty() {
        c.err(k("require_role"), "true requires a non-empty role_mappings");
    }
    let mut seen = BTreeSet::new();
    for (j, m) in p.role_mappings.iter().enumerate() {
        let mk = |f: &str| k(&format!("role_mappings[{j}].{f}"));
        if m.value.is_empty() || m.value.len() > 200 || m.value.chars().any(char::is_control) {
            c.err(
                mk("value"),
                "required (1 to 200 characters, no control characters)",
            );
        } else if !seen.insert(m.value.as_str()) {
            c.err(mk("value"), format!("duplicate value `{}`", m.value));
        }
        if !m.instance_admin && m.org.is_none() {
            c.err(
                mk("org"),
                "a mapping must grant instance_admin or an org role",
            );
        }
        if let Some(o) = &m.org {
            if !aurora_core::ids::is_valid_slug(&o.slug) {
                c.err(mk("org.slug"), "must match [a-z0-9][a-z0-9-]{1,47}");
            }
            if !matches!(o.role.as_str(), "owner" | "admin" | "member") {
                c.err(mk("org.role"), "must be owner, admin or member");
            }
        } else if !m.workspaces.is_empty() {
            c.err(
                mk("workspaces"),
                "requires org (workspaces belong to that org)",
            );
        }
        let mut wseen = BTreeSet::new();
        for (n, w) in m.workspaces.iter().enumerate() {
            let wk = |f: &str| mk(&format!("workspaces[{n}].{f}"));
            if !aurora_core::ids::is_valid_slug(&w.slug) {
                c.err(wk("slug"), "must match [a-z0-9][a-z0-9-]{1,47}");
            } else if !wseen.insert(w.slug.as_str()) {
                c.err(wk("slug"), format!("duplicate workspace `{}`", w.slug));
            }
            if !matches!(w.role.as_str(), "owner" | "approver" | "member") {
                c.err(wk("role"), "must be owner, approver or member");
            }
        }
    }
}

/// `localhost`, `*.localhost`, `127.0.0.1` / any IPv4 loopback, `[::1]`.
fn is_dev_idp_host(h: &str) -> bool {
    let h = h
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .unwrap_or(h)
        .to_ascii_lowercase();
    h == "localhost"
        || h.ends_with(".localhost")
        || h.parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// `auth.dev_idp` (docs/04 §Development and end-to-end sign-in): the development IdP can never be
/// exposed by accident, so it is refused unless `server.external_url` is a loopback origin.
fn check_dev_idp(c: &mut Ctx, d: &DevIdp, providers: &[OidcProvider], external_url: Option<&str>) {
    match d.issuer.as_deref() {
        None | Some("") => c.err("auth.dev_idp.issuer", "required when auth.dev_idp.enabled"),
        Some(u) => check_url(c, "auth.dev_idp.issuer", Some(u)),
    }
    if let Some(u) = d.internal_url.as_deref() {
        check_url(c, "auth.dev_idp.internal_url", Some(u));
    }
    let as_provider = OidcProvider {
        role_claim: d.role_claim.clone(),
        role_claim_source: d.role_claim_source.clone(),
        require_role: d.require_role,
        role_mappings: d.role_mappings.clone(),
        group_claim: d.group_claim.clone(),
        group_claim_source: d.group_claim_source.clone(),
        ..OidcProvider::default()
    };
    check_role_mappings(c, "auth.dev_idp", &as_provider);
    if providers.iter().any(|p| p.id == DEV_IDP_PROVIDER_ID) {
        c.err(
            "auth.oidc_providers",
            "the provider id `dev` is reserved for auth.dev_idp",
        );
    }
    let loopback = external_url
        .and_then(host_of)
        .is_some_and(|h| is_dev_idp_host(&h));
    if !loopback {
        c.err(
            "auth.dev_idp.enabled",
            "refused: the development IdP requires server.external_url on localhost, *.localhost, 127.0.0.1 or [::1] (never https on a non-loopback host)",
        );
    }
}

fn check_email(c: &mut Ctx, e: &EmailSection, has_password: bool) {
    if let Some(u) = &e.smtp_url {
        if let Err(m) = parse_url(u.expose(), &["smtp", "smtps"]) {
            c.err("email.smtp_url", m);
        }
        check_no_userinfo(
            c,
            "email.smtp_url",
            u.expose(),
            "set email.smtp_username and AURORA_SMTP_PASSWORD (or AURORA_SMTP_PASSWORD_FILE)",
        );
        if e.smtp_username.is_some() != has_password {
            c.err(
                "email.smtp_username",
                "email.smtp_username and AURORA_SMTP_PASSWORD go together: set both or neither",
            );
        }
        if e.from.as_deref().is_none_or(|f| !f.contains('@')) {
            c.err(
                "email.from",
                "required (an email address) when email.smtp_url is set",
            );
        }
    }
}

fn check_secret_stores(c: &mut Ctx, s: &SecretsSection) {
    let mut ids = BTreeSet::new();
    for (i, st) in s.stores.iter().enumerate() {
        if !valid_id(&st.id) {
            c.err(
                format!("secrets.stores[{i}].id"),
                "required; lowercase letters, digits, `_` or `-`",
            );
        } else if !ids.insert(st.id.as_str()) {
            c.err(
                format!("secrets.stores[{i}].id"),
                format!("duplicate store id `{}`", st.id),
            );
        }
        if st.kind.is_empty() {
            c.err(format!("secrets.stores[{i}].kind"), "required");
        }
        if st.kind == crate::vault_store::VAULT_KIND
            && let Err(errs) = crate::vault_store::VaultSettings::parse(st)
        {
            for (k, m) in errs {
                let key = if k.is_empty() {
                    format!("secrets.stores[{i}]")
                } else {
                    format!("secrets.stores[{i}].{k}")
                };
                c.err(key, m);
            }
        }
    }
    if s.default_store != "inline" && !ids.contains(s.default_store.as_str()) {
        c.err(
            "secrets.default_store",
            format!(
                "`{}` is neither `inline` nor a configured store id",
                s.default_store
            ),
        );
    }
}

const ORIGIN_METHODS: [&str; 3] = ["endpoint", "litellm_team", "provider_account"];

/// The valid `key_origin.method` closest to `given` (`litellm-team` → `litellm_team`), if any
/// is within a small edit distance (FIX-019).
pub fn nearest_origin_method(given: &str) -> Option<&'static str> {
    let norm: String = given
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c == '-' || c == ' ' { '_' } else { c })
        .collect();
    let dist = |a: &str, b: &str| {
        let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        for (i, ca) in a.iter().enumerate() {
            let mut cur = vec![i + 1];
            for (j, cb) in b.iter().enumerate() {
                let sub = prev[j] + usize::from(ca != cb);
                cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
            }
            prev = cur;
        }
        prev[b.len()]
    };
    ORIGIN_METHODS
        .iter()
        .map(|m| (dist(&norm, m), *m))
        .filter(|(d, _)| *d <= 3)
        .min_by_key(|(d, _)| *d)
        .map(|(_, m)| m)
}

/// Start-up warnings about LLM endpoints that start but will not work as the operator may
/// expect (FIX-019, D-136). The caller logs each at `warn`.
///
/// (FIX-170, D-372) A `litellm` endpoint without `default_model` is not one: its agents use the first allowed
/// chat model their key serves. The other providers that list models live do not pick one automatically.
pub fn llm_endpoint_warnings(l: &LlmSection) -> Vec<String> {
    l.endpoints
        .iter()
        .filter(|e| {
            matches!(
                e.provider.as_str(),
                "openai" | "bedrock" | "openai_compatible"
            ) && e.default_model.is_none()
        })
        .map(|e| {
            format!(
                "llm endpoint `{}` has no `default_model`: hosted agents using it need a model \
                 chosen per agent, otherwise their turns fail with `no_default_model`; set \
                 `default_model` to a model id the endpoint serves",
                e.id
            )
        })
        .collect()
}

/// Most `allowed_paths` entries of one endpoint (D-177).
const ALLOWED_PATHS_MAX: usize = 32;

/// (D-177, FIX-105) `allowed_paths` of a `litellm` / `openai_compatible` endpoint: absolute paths,
/// no query, no `..` or empty segment, no wildcard except one trailing `/*`, a bounded count.
fn check_allowed_paths(c: &mut Ctx, key: &str, provider: &str, paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    // the five P4-LLM providers are checked by `endpoint_field_errors` (C-800)
    if matches!(
        provider,
        "bedrock" | "vertex" | "openai" | "azure_openai" | "openai_compatible"
    ) {
        return;
    }
    if !matches!(provider, "litellm" | "anthropic") {
        c.err(
            key,
            "only endpoints of a provider with an inference-path set have `allowed_paths`",
        );
        return;
    }
    if paths.len() > ALLOWED_PATHS_MAX {
        c.err(key, format!("at most {ALLOWED_PATHS_MAX} entries"));
    }
    for (i, p) in paths.iter().enumerate() {
        let body = p.strip_suffix("/*").unwrap_or(p);
        let bad = !p.starts_with('/')
            || p.len() > 200
            || body.contains(['*', '?', '#', ' ', '\\'])
            || body
                .trim_end_matches('/')
                .split('/')
                .skip(1)
                .any(|s| s.is_empty() || s == "..");
        if bad {
            c.err(
                format!("{key}[{i}]"),
                "an absolute path without query, `..` or empty segments; the only wildcard is a trailing `/*`",
            );
        }
    }
}

/// (C-812) The origins `llm.dev_upstream_overrides` may replace (P4-LLM-2: Google's token endpoint and the Vertex
/// hosts; P4-LLM-3: the Entra authority; P4-LLM-4: the AWS origins `sts.`, `bedrock-runtime.` and `bedrock.<region>.amazonaws.com`).
fn dev_override_origin_ok(origin: &str) -> bool {
    match origin.strip_prefix("https://") {
        Some(
            "api.openai.com"
            | "api.anthropic.com"
            | "oauth2.googleapis.com"
            | "login.microsoftonline.com"
            | "aiplatform.googleapis.com",
        ) => true,
        Some(h) => {
            let label = |l: &str| {
                !l.is_empty()
                    && l.chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            };
            // (P4-LLM-4) the AWS origins: STS, the Bedrock runtime and the Bedrock control plane of one region.
            h.strip_suffix("-aiplatform.googleapis.com")
                .is_some_and(label)
                || ["sts.", "bedrock-runtime.", "bedrock."].iter().any(|p| {
                    h.strip_prefix(p)
                        .and_then(|r| r.strip_suffix(".amazonaws.com"))
                        .is_some_and(label)
                })
        }
        None => false,
    }
}

/// (C-812) `llm.dev_upstream_overrides`: a key is a provider's fixed origin, a target a loopback `http(s)://host[:port]`;
/// only with `gateway.insecure_loopback_injection`, never inside Kubernetes.
fn check_dev_upstream_overrides(c: &mut Ctx, l: &LlmSection, insecure_loopback: bool) {
    if l.dev_upstream_overrides.is_empty() {
        return;
    }
    let key = "llm.dev_upstream_overrides";
    if !insecure_loopback {
        c.err(
            key,
            "tests and development only: needs gateway.insecure_loopback_injection = true",
        );
    }
    if std::env::var_os("KUBERNETES_SERVICE_HOST").is_some() {
        c.err(key, "refused inside a Kubernetes cluster");
    }
    for (origin, target) in &l.dev_upstream_overrides {
        if !dev_override_origin_ok(origin) {
            c.err(
                format!("{key}.{origin}"),
                "must be a fixed provider or mint origin: https://api.openai.com, https://api.anthropic.com, \
                 https://oauth2.googleapis.com, https://login.microsoftonline.com, https://aiplatform.googleapis.com, https://<location>-aiplatform.googleapis.com, https://sts.<region>.amazonaws.com, https://bedrock-runtime.<region>.amazonaws.com or https://bedrock.<region>.amazonaws.com",
            );
        }
        let loopback = target
            .split_once("://")
            .filter(|(s, _)| matches!(*s, "http" | "https"))
            .map(|(_, r)| r.split('/').next().unwrap_or(""))
            .is_some_and(|authority| {
                let host = authority
                    .strip_prefix('[')
                    .and_then(|v| v.split_once(']'))
                    .map_or_else(|| authority.split(':').next().unwrap_or(""), |(h, _)| h);
                host.eq_ignore_ascii_case("localhost")
                    || host
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            })
            && !target.contains(['@', '?', '#']);
        if !loopback {
            c.err(
                format!("{key}.{origin}"),
                "the target must be a loopback URL (127.0.0.0/8, ::1, localhost)",
            );
        }
    }
}

fn check_llm(c: &mut Ctx, l: &LlmSection, g: &GovernanceSection, insecure_loopback: bool) {
    check_dev_upstream_overrides(c, l, insecure_loopback);
    let mut ids = BTreeSet::new();
    for (i, e) in l.endpoints.iter().enumerate() {
        let k = |f: &str| format!("llm.endpoints[{i}].{f}");
        if !valid_id(&e.id) {
            c.err(k("id"), "required; lowercase letters, digits, `_` or `-`");
        } else if !ids.insert(e.id.as_str()) {
            c.err(k("id"), format!("duplicate endpoint id `{}`", e.id));
        }
        if e.provider.is_empty() {
            c.err(k("provider"), "required");
        }
        // `openai_compatible` may use plain http, which `check_url` would refuse; its own rule is below.
        if e.provider != "openai_compatible" {
            check_url(c, &k("base_url"), e.base_url.as_deref());
        }
        check_allowed_paths(c, &k("allowed_paths"), &e.provider, &e.allowed_paths);
        // (P4-LLM-1, C-800) The per-provider rules, one function shared with the settings writes.
        for fe in crate::endpoint_field_errors(e, crate::EntrySource::Helm) {
            c.err(k(fe.field), format!("{} ({})", fe.code, fe.field));
        }
        match &e.key_origin {
            Some(o) => {
                if !matches!(
                    o.method.as_str(),
                    "endpoint" | "litellm_team" | "provider_account"
                ) {
                    c.err(
                        k("key_origin.method"),
                        match nearest_origin_method(&o.method) {
                            Some(m) => format!(
                                "must be endpoint, litellm_team or provider_account \
                                 (did you mean `{m}`?)"
                            ),
                            None => "must be endpoint, litellm_team or provider_account".to_owned(),
                        },
                    );
                }
            }
            None if g.llm.require_key_origin => {
                c.err(
                    k("key_origin"),
                    "required because governance.llm.require_key_origin = true",
                );
            }
            None => {}
        }
    }
}

fn check_governance(c: &mut Ctx, raw: &RawConfig) -> Option<Governance> {
    let g = &raw.governance;
    let before = c.errors.len();
    let byo = check_byo(c, raw);
    let llm_posture = match g.llm.minimum_posture.as_str() {
        "open" => Some(LlmPosture::Open),
        "sanctioned_only" => Some(LlmPosture::SanctionedOnly),
        o => {
            c.err(
                "governance.llm.minimum_posture",
                format!("invalid value `{o}`; expected open or sanctioned_only"),
            );
            None
        }
    };
    let egress_posture = match g.egress.minimum_posture.as_str() {
        "open" => Some(EgressPosture::Open),
        "credentialed_only" => Some(EgressPosture::CredentialedOnly),
        o => {
            c.err(
                "governance.egress.minimum_posture",
                format!("invalid value `{o}`; expected open or credentialed_only"),
            );
            None
        }
    };
    let open_lane_minimum = match g.egress.open_lane_minimum.as_str() {
        "enabled" => Some(OpenLanePosture::Enabled),
        "allowlist_only" => Some(OpenLanePosture::AllowlistOnly),
        "disabled" => Some(OpenLanePosture::Disabled),
        o => {
            c.err(
                "governance.egress.open_lane_minimum",
                format!("invalid value `{o}`; expected enabled, allowlist_only or disabled"),
            );
            None
        }
    };
    for (i, s) in g.llm.allowed_key_scopes.iter().enumerate() {
        if !matches!(s.as_str(), "organization" | "workspace") {
            c.err(
                format!("governance.llm.allowed_key_scopes[{i}]"),
                format!("invalid scope `{s}`; expected organization or workspace"),
            );
        }
    }
    check_pos(
        c,
        "governance.llm.origin_recheck_secs",
        Some(g.llm.origin_recheck_secs),
    );
    for (i, h) in g.llm.known_llm_hosts.iter().flatten().enumerate() {
        check_host_pattern(c, &format!("governance.llm.known_llm_hosts[{i}]"), h);
    }
    for (i, h) in g.llm.known_llm_hosts_extra.iter().enumerate() {
        check_host_pattern(c, &format!("governance.llm.known_llm_hosts_extra[{i}]"), h);
    }
    for (i, e) in g.egress.baseline_allowlist.iter().enumerate() {
        check_host_pattern(
            c,
            &format!("governance.egress.baseline_allowlist[{i}].host"),
            &e.host,
        );
        if e.path.as_deref().is_some_and(|p| !p.starts_with('/')) {
            c.err(
                format!("governance.egress.baseline_allowlist[{i}].path"),
                "must start with `/`",
            );
        }
    }
    if let Some(d) = g.agent_tokens.max_age_days
        && !(aurora_core::limits::AGENT_TOKEN_MAX_AGE_MIN
            ..=aurora_core::limits::AGENT_TOKEN_MAX_AGE_MAX)
            .contains(&d)
    {
        c.err(
            "governance.agent_tokens.max_age_days",
            format!(
                "{d} is out of range; expected {}..={} days (or unset for no limit)",
                aurora_core::limits::AGENT_TOKEN_MAX_AGE_MIN,
                aurora_core::limits::AGENT_TOKEN_MAX_AGE_MAX
            ),
        );
    }
    if c.errors.len() > before {
        return None;
    }
    Some(Governance {
        allowed_key_scopes: g.llm.allowed_key_scopes.clone(),
        llm_minimum_posture: llm_posture?,
        require_key_origin: g.llm.require_key_origin,
        known_llm_hosts: raw.known_llm_hosts(),
        origin_recheck_secs: g.llm.origin_recheck_secs,
        egress_minimum_posture: egress_posture?,
        baseline_allowlist: g.egress.baseline_allowlist.clone(),
        open_lane_minimum: open_lane_minimum?,
        byo: byo?,
        agent_token_max_age_days: g
            .agent_tokens
            .max_age_days
            .and_then(|d| u32::try_from(d).ok()),
    })
}

/// Only used on paths where validation already failed and the value is discarded.
fn resolve_governance_lossy(raw: &RawConfig) -> Governance {
    let g = &raw.governance;
    Governance {
        allowed_key_scopes: g.llm.allowed_key_scopes.clone(),
        llm_minimum_posture: LlmPosture::Open,
        require_key_origin: g.llm.require_key_origin,
        known_llm_hosts: raw.known_llm_hosts(),
        origin_recheck_secs: g.llm.origin_recheck_secs,
        egress_minimum_posture: EgressPosture::Open,
        baseline_allowlist: g.egress.baseline_allowlist.clone(),
        open_lane_minimum: OpenLanePosture::Enabled,
        byo: Byo {
            enabled: raw.byo.enabled,
            minimum_posture: ByoPosture::OwnersOnly,
            default_source_cidrs: raw.byo.default_source_cidrs.clone(),
            require_context_credentials: raw.byo.require_context_credentials,
        },
        agent_token_max_age_days: None,
    }
}

fn check_byo(c: &mut Ctx, raw: &RawConfig) -> Option<Byo> {
    let b = &raw.byo;
    let minimum_posture = match b.minimum_posture.as_str() {
        "enabled" => Some(ByoPosture::Enabled),
        "owners_only" => Some(ByoPosture::OwnersOnly),
        "disabled" => Some(ByoPosture::Disabled),
        o => {
            c.err(
                "byo.minimum_posture",
                format!("invalid value `{o}`; expected enabled, owners_only or disabled"),
            );
            None
        }
    };
    check_cidr_list(c, "byo.default_source_cidrs", &b.default_source_cidrs, true);
    check_cidr_list(
        c,
        "gateway.trusted_proxies",
        &raw.gateway.trusted_proxies,
        false,
    );
    Some(Byo {
        enabled: b.enabled,
        minimum_posture: minimum_posture?,
        default_source_cidrs: b.default_source_cidrs.clone(),
        require_context_credentials: b.require_context_credentials,
    })
}

/// A CIDR list: strict syntax; `strict_list` also refuses `/0` and more than `BYO_CIDR_MAX`
/// entries (BYO source lists). Trusted-proxy lists are not bounded but still refuse `/0`
/// (trusting every peer would let any client forge its address).
fn check_cidr_list(c: &mut Ctx, key: &str, list: &[String], strict_list: bool) {
    if strict_list && list.len() > aurora_core::limits::BYO_CIDR_MAX {
        c.err(
            key,
            format!("at most {} entries", aurora_core::limits::BYO_CIDR_MAX),
        );
    }
    for (i, e) in list.iter().enumerate() {
        if let Err(err) = aurora_core::cidr::Cidr::parse(e) {
            c.err(format!("{key}[{i}]"), format!("`{e}`: {err}"));
        }
    }
}

fn check_host_pattern(c: &mut Ctx, key: &str, h: &str) {
    if h.is_empty()
        || h.chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '/' | ':' | '@'))
    {
        c.err(
            key,
            "must be a host name or wildcard pattern without scheme, port or path",
        );
    }
}

/// (RFE-011a, D-56) The instance maximum of approval timeouts: 300..=14400 s and strictly below
/// `hosted.turn_ceiling_secs - TURN_CEILING_WARNING`, so a hold cannot outlive the turn ceiling.
fn check_approvals(c: &mut Ctx, a: &ApprovalsSection, h: &HostedSection) {
    use aurora_core::limits::{
        APPROVAL_TIMEOUT_MAX_CONFIGURABLE, APPROVAL_TIMEOUT_MAX_FLOOR, TURN_CEILING_WARNING,
    };
    check_pos(c, "approvals.timeout_secs", Some(a.timeout_secs));
    // (FIX-116) rules have a 60 s floor; the instance default follows it.
    if a.timeout_secs < 60 {
        c.err("approvals.timeout_secs", "must be at least 60 seconds");
    }
    let (lo, hi) = (
        APPROVAL_TIMEOUT_MAX_FLOOR.as_secs(),
        APPROVAL_TIMEOUT_MAX_CONFIGURABLE.as_secs(),
    );
    if !(lo..=hi).contains(&a.max_timeout_secs) {
        c.err(
            "approvals.max_timeout_secs",
            format!("must be between {lo} and {hi}"),
        );
    }
    let limit = h
        .turn_ceiling_secs
        .saturating_sub(TURN_CEILING_WARNING.as_secs());
    if a.max_timeout_secs >= limit {
        c.err(
            "approvals.max_timeout_secs",
            "must be below hosted.turn_ceiling_secs minus 900 (a hold must not outlive the turn ceiling)",
        );
    }
    if a.timeout_secs > a.max_timeout_secs {
        c.err(
            "approvals.timeout_secs",
            "must not exceed approvals.max_timeout_secs",
        );
    }
    check_approvals_park(c, a);
}

/// (P4-011B, D-265(c), C-829) `approvals.park.*` bounds and the cross-key rule
/// `park.threshold_secs ≤ approvals.max_timeout_secs ≤ park.max_timeout_secs`, so every timeout
/// the hold cannot serve is parkable rather than silently clamped.
fn check_approvals_park(c: &mut Ctx, a: &ApprovalsSection) {
    let p = &a.park;
    let range = |c: &mut Ctx, key: &str, v: u64, lo: u64, hi: u64| {
        if !(lo..=hi).contains(&v) {
            c.err(key, format!("must be between {lo} and {hi}"));
        }
    };
    range(
        c,
        "approvals.park.max_timeout_secs",
        p.max_timeout_secs,
        3600,
        604_800,
    );
    range(
        c,
        "approvals.park.resume_window_secs",
        p.resume_window_secs,
        60,
        86_400,
    );
    range(
        c,
        "approvals.park.deny_cooldown_secs",
        p.deny_cooldown_secs,
        0,
        86_400,
    );
    range(
        c,
        "approvals.park.max_body_bytes",
        p.max_body_bytes,
        4096,
        1_048_576,
    );
    range(
        c,
        "approvals.park.max_pending_per_agent",
        u64::from(p.max_pending_per_agent),
        1,
        200,
    );
    range(
        c,
        "approvals.park.threshold_secs",
        p.threshold_secs,
        60,
        p.max_timeout_secs.max(60),
    );
    // D-357: the cross-key rule decides nothing while parking is off, so it must not break an
    // existing deployment's start (a hold maximum below the 900 s default threshold).
    if !p.enabled {
        return;
    }
    if p.threshold_secs > a.max_timeout_secs {
        c.err(
            "approvals.park.threshold_secs",
            "must not exceed approvals.max_timeout_secs (park_threshold_above_hold_max)",
        );
    }
    if a.max_timeout_secs > p.max_timeout_secs {
        c.err(
            "approvals.park.max_timeout_secs",
            "must be at least approvals.max_timeout_secs (park_max_below_hold_max)",
        );
    }
}

/// (RFE-016) `events.delta_bus` must name a known implementation; the window is 100..=500 ms.
fn check_events(c: &mut Ctx, e: &EventsSection) {
    if e.delta_bus != DELTA_BUS_NOTIFY {
        c.err(
            "events.delta_bus",
            format!(
                "unknown delta bus {:?}; the only implementation is {DELTA_BUS_NOTIFY:?}",
                e.delta_bus
            ),
        );
    }
    if !(DELTA_COALESCE_MS_MIN..=DELTA_COALESCE_MS_MAX).contains(&e.delta_coalesce_ms) {
        c.err(
            "events.delta_coalesce_ms",
            format!("must be between {DELTA_COALESCE_MS_MIN} and {DELTA_COALESCE_MS_MAX}"),
        );
    }
}

fn check_hosted(c: &mut Ctx, h: &HostedSection) {
    for (k, v) in [
        ("hosted.idle_stop_secs", h.idle_stop_secs),
        ("hosted.background_cap_secs", h.background_cap_secs),
        ("hosted.turn_ceiling_secs", h.turn_ceiling_secs),
        ("hosted.turn_stall_secs", h.turn_stall_secs),
    ] {
        check_pos(c, k, Some(v));
    }
    // (FIX-116) a background keep-awake longer than a week is a leak, not a setting.
    if h.background_cap_secs > 7 * 24 * 3600 {
        c.err(
            "hosted.background_cap_secs",
            "must be at most 604800 (7 days)",
        );
    }
    // (P6-LIM-8, C-1277) 0 = never remove; otherwise 14–3650 days. The code is the stable one the
    // settings write answers with (`<code> (<detail>)`).
    if h.home_idle_retention_days != 0
        && !(aurora_core::limits::HOME_RETENTION_MIN_DAYS
            ..=aurora_core::limits::HOME_RETENTION_MAX_DAYS)
            .contains(&h.home_idle_retention_days)
    {
        c.err(
            "hosted.home_idle_retention_days",
            "home_retention_out_of_range (0 for never, or 14 to 3650 days)",
        );
    }
    // (FIX-025, D-158)
    if !(60..=1800).contains(&h.sandbox_ready_timeout_secs) {
        c.err(
            "hosted.sandbox_ready_timeout_secs",
            "must be between 60 and 1800",
        );
    }
    if h.default_harness.is_empty() {
        c.err("hosted.default_harness", "must not be empty");
    }
    // (P4-HAR, D-122) the registry of compile-time harnesses; `fake` only for tests and dev.
    if h.enabled_harnesses.is_empty() {
        c.err("hosted.enabled_harnesses", "must not be empty");
    }
    for id in &h.enabled_harnesses {
        if !KNOWN_HARNESSES.contains(&id.as_str()) {
            c.err("hosted.enabled_harnesses", unknown_harness(id));
        } else if id == "fake" && !h.allow_fake_harness {
            c.err(
                "hosted.enabled_harnesses",
                "`fake` needs hosted.allow_fake_harness = true",
            );
        }
    }
    if !h.default_harness.is_empty()
        && !h.enabled_harnesses.contains(&h.default_harness)
        && !(h.default_harness == "fake" && h.allow_fake_harness)
    {
        c.err(
            "hosted.default_harness",
            "must be one of hosted.enabled_harnesses",
        );
    }
    // (P5-GUIDE-7, C-657) an unknown value refuses startup.
    if !matches!(h.platform_tools.as_str(), "on_demand" | "all") {
        c.err("hosted.platform_tools", "must be `on_demand` or `all`");
    }
    if h.default_timezone.is_empty() {
        c.err("hosted.default_timezone", "must not be empty");
    }
}

/// (C-837, SEC-75) One `push.allowed_endpoint_hosts` entry: a lower-case DNS name, or `*.` plus a name of at
/// least two labels (`*.com` would allow every site). No port, path, scheme or IP literal.
pub fn valid_push_host_pattern(p: &str) -> bool {
    let name = p.strip_prefix("*.").unwrap_or(p);
    let labels: Vec<&str> = name.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && !labels
            .last()
            .is_some_and(|t| t.bytes().all(|b| b.is_ascii_digit()))
}

/// (C-837, D-266(a), D-267(b)) `[push]` validation. Numbers are checked always; the rest only when `enabled`
/// (so an existing configuration is unchanged). Whether the operator key is readable is the API's startup check;
/// here its variable must exist and have a plausible shape.
fn check_push(c: &mut Ctx, p: &PushSection, external_url: &Option<String>) {
    if p.concurrency == 0 || p.concurrency > 64 {
        c.err("push.concurrency", "must be between 1 and 64");
    }
    if p.timeout_secs < 2 || p.timeout_secs > 30 {
        c.err("push.timeout_secs", "must be between 2 and 30 seconds");
    }
    for (i, h) in p.allowed_endpoint_hosts.iter().enumerate() {
        if !valid_push_host_pattern(h) {
            c.err(
                format!("push.allowed_endpoint_hosts[{i}]"),
                "must be a lower-case DNS name, or `*.` and a name of at least two labels",
            );
        }
    }
    if !p.dev_endpoint_overrides.is_empty() {
        let key = "push.dev_endpoint_overrides";
        if std::env::var_os("KUBERNETES_SERVICE_HOST").is_some() {
            c.err(
                key,
                "tests and development only: refused inside a Kubernetes cluster",
            );
        }
        let ext_loopback = external_url
            .as_deref()
            .and_then(host_of)
            .is_some_and(|h| is_loopback_host(&h));
        if !ext_loopback {
            c.err(
                key,
                "tests and development only: needs a loopback server.external_url",
            );
        }
        for (host, target) in &p.dev_endpoint_overrides {
            if !p.allowed_endpoint_hosts.iter().any(|a| a == host) {
                c.err(
                    format!("{key}.{host}"),
                    "the key must be a host listed in push.allowed_endpoint_hosts",
                );
            }
            let loopback = target
                .strip_prefix("http://")
                .map(|r| r.split('/').next().unwrap_or(""))
                .is_some_and(|authority| {
                    let h = authority
                        .strip_prefix('[')
                        .and_then(|v| v.split_once(']'))
                        .map_or_else(|| authority.split(':').next().unwrap_or(""), |(h, _)| h);
                    is_loopback_host(h)
                })
                && !target.contains(['@', '?', '#']);
            if !loopback {
                c.err(
                    format!("{key}.{host}"),
                    "the target must be a loopback http URL (127.0.0.0/8, ::1, localhost)",
                );
            }
        }
    }
    if !p.enabled {
        return;
    }
    if p.allowed_endpoint_hosts.is_empty() {
        c.err(
            "push.allowed_endpoint_hosts",
            "must not be empty while push.enabled is true",
        );
    }
    let subject = p
        .vapid
        .subject
        .clone()
        .or_else(|| external_url.clone())
        .unwrap_or_default();
    let subject_ok = subject.starts_with("mailto:") && subject.len() > "mailto:".len()
        || subject.starts_with("https://") && host_of(&subject).is_some();
    if !subject_ok {
        c.err(
            "push.vapid.subject",
            "must be a mailto: or https: contact (the default, server.external_url, is only valid when https)",
        );
    }
    if let Some(var) = p.vapid.private_key_env.as_deref() {
        let name_ok = !var.is_empty()
            && var
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
        if !name_ok {
            c.err(
                "push.vapid.private_key_env",
                "must be an environment variable name (upper-case letters, digits and `_`)",
            );
        } else if std::env::var(var).map_or(true, |v| v.trim().is_empty()) {
            c.err(
                "push.vapid.private_key_env",
                format!("the environment variable {var} is unset or empty"),
            );
        }
    }
}

/// (P4-PRV-1, D-144, SEC-80) `[previews]` validation (docs/15 §Port previews): `enabled`
/// requires a valid `previews.domain` that can never shadow a host carrying a session or a
/// credential. Inert when disabled (the default), so existing configurations are unchanged.
fn check_previews(
    c: &mut Ctx,
    p: &PreviewsSection,
    raw: &RawConfig,
    external_url: &Option<String>,
) -> PreviewsSection {
    let mut out = p.clone();
    if p.shares_per_agent == 0 || p.shares_per_agent > 10 {
        c.err(
            "previews.shares_per_agent",
            "must be between 1 and 10 (an operator may only lower PREVIEW_SHARES_PER_AGENT)",
        );
    }
    if p.shares_per_org == 0 || p.shares_per_org > 200 {
        c.err(
            "previews.shares_per_org",
            "must be between 1 and 200 (an operator may only lower PREVIEW_SHARES_PER_ORG)",
        );
    }
    if p.awake_cap_secs == 0 || p.awake_cap_secs > raw.hosted.background_cap_secs {
        c.err(
            "previews.awake_cap_secs",
            "must be greater than 0 and at most hosted.background_cap_secs",
        );
    }
    // (FIX-116) session clocks and the daily byte quota: an operator may only lower the limits
    // of docs/02 (`PREVIEW_SESSION_TTL`, `PREVIEW_SESSION_IDLE`).
    let (ttl_max, idle_max) = (
        aurora_core::limits::PREVIEW_SESSION_TTL.as_secs(),
        aurora_core::limits::PREVIEW_SESSION_IDLE.as_secs(),
    );
    if p.session_ttl_secs == 0 || p.session_ttl_secs > ttl_max {
        c.err(
            "previews.session_ttl_secs",
            format!(
                "must be between 1 and {ttl_max} (an operator may only lower PREVIEW_SESSION_TTL)"
            ),
        );
    }
    if p.session_idle_secs == 0 || p.session_idle_secs > idle_max {
        c.err(
            "previews.session_idle_secs",
            format!(
                "must be between 1 and {idle_max} (an operator may only lower PREVIEW_SESSION_IDLE)"
            ),
        );
    }
    if p.session_idle_secs > p.session_ttl_secs {
        c.err(
            "previews.session_idle_secs",
            "must not exceed previews.session_ttl_secs",
        );
    }
    if p.bytes_per_share_day == 0 {
        c.err("previews.bytes_per_share_day", "must be greater than 0");
    }
    let Some(domain) = p.domain.as_deref().map(str::trim) else {
        if p.enabled {
            c.err("previews.domain", "required when previews.enabled is true");
        }
        return out;
    };
    let domain_ok = valid_preview_domain(domain);
    if !domain_ok {
        c.err(
            "previews.domain",
            "must be a lower-case DNS name of at least two labels and at most 120 characters, not a bare public suffix",
        );
    }
    if p.enabled && !domain_ok {
        return out;
    }
    out.domain = Some(domain.to_owned());
    // Hosts the domain must be disjoint from: the dashboard (`server.external_url`), every
    // `auth.trusted_origins` entry and the gateway's advertised proxy host.
    let mut hosts: Vec<(String, String)> = Vec::new();
    if let Some(u) = external_url.as_deref().and_then(host_of) {
        hosts.push(("server.external_url".to_string(), u));
    }
    for (i, o) in raw.auth.trusted_origins.iter().enumerate() {
        if let Some(h) = host_of(o) {
            hosts.push((format!("auth.trusted_origins[{i}]"), h));
        }
    }
    if let Some(h) = host_of(&advertised_proxy_url(&raw.gateway, external_url.as_deref())) {
        hosts.push(("gateway.advertised_proxy_url".to_string(), h));
    }
    let d = domain.to_owned();
    for (key, host) in hosts {
        if host == d || d.ends_with(&format!(".{host}")) || host.ends_with(&format!(".{d}")) {
            c.err(
                "previews.domain",
                format!("must not be, contain or sit under the host of {key} (`{host}`)"),
            );
        }
    }
    out
}

/// A preview domain: lower-case DNS name, 1..=120 chars, at least two labels, no IP literal and
/// not a bare public suffix (coarse built-in list; a registrable domain is recommended).
fn valid_preview_domain(d: &str) -> bool {
    const PUBLIC_SUFFIXES: &[&str] = &[
        "co.uk",
        "org.uk",
        "ac.uk",
        "gov.uk",
        "com.au",
        "net.au",
        "org.au",
        "co.jp",
        "or.jp",
        "ne.jp",
        "com.br",
        "com.cn",
        "com.mx",
        "co.in",
        "co.nz",
        "co.za",
        "com.ar",
        "com.tr",
        "com.sg",
        "com.hk",
        "github.io",
        "pages.dev",
        "workers.dev",
        "netlify.app",
    ];
    if d.is_empty() || d.len() > 120 || d != d.to_ascii_lowercase() {
        return false;
    }
    if d.parse::<std::net::IpAddr>().is_ok() || d.starts_with('[') {
        return false;
    }
    // RFC 1123 labels: 1..=63 of `[a-z0-9-]`, starting and ending with a letter or digit (AUDIT-004
    // F-2: `previews.audit4` and `p.example.org` are valid names and used to be refused, which
    // crash-looped the chart's migrate hook). The last label must hold a letter, so no all-digit
    // name looks like an address.
    let alnum = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    let labels: Vec<&str> = d.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| {
            let b = l.as_bytes();
            (1..=63).contains(&b.len())
                && alnum(&b[0])
                && alnum(&b[b.len() - 1])
                && b.iter().all(|c| alnum(c) || *c == b'-')
        })
        && labels
            .last()
            .is_some_and(|t| t.bytes().any(|c| c.is_ascii_lowercase()))
        && !PUBLIC_SUFFIXES.contains(&d)
}
