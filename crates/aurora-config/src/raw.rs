//! Raw (deserialized, not yet validated) configuration sections.
//!
//! Defaults follow `docs/15-deployment-operations.md` "Configuration reference".
//! Enum-like values are kept as strings here and validated (with all errors
//! collected) by the per-service `RawConfig::*_config` methods.

use crate::redacted::Redacted;
use serde::Deserialize;
use std::collections::BTreeMap;

fn default_preview_rate() -> u32 {
    aurora_core::limits::PREVIEW_API_RATE
}

fn default_preview_burst() -> u32 {
    200
}

pub const DEFAULT_AGENT_BRIEF: &str = "You are a general-purpose assistant in this workspace. Be concise and direct. Ask before acting on anything irreversible, and say which tools or apps you used.";

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

/// Secrets supplied through environment variables (or `<NAME>_FILE`).
/// Never read from the TOML file.
#[derive(Debug, Clone, Default)]
pub struct EnvSecrets {
    pub database_url: Option<Redacted<String>>,
    pub encryption_keys: Option<Redacted<String>>,
    pub encryption_active_key: Option<Redacted<String>>,
    /// Ring list or bare value (RFE-007, `08 §4`).
    pub signing_key: Option<Redacted<String>>,
    pub signing_active_key: Option<Redacted<String>>,
    /// Ring list or bare value (RFE-007, `08 §4`).
    pub internal_secret: Option<Redacted<String>>,
    pub internal_active_key: Option<Redacted<String>>,
    pub runner_session_key: Option<Redacted<String>>,
    pub runner_token: Option<Redacted<String>>,
    pub connector_token: Option<Redacted<String>>,
    /// (phase 4, P4-MCON) the connector host's anchor token `auh_…`.
    pub connector_host_token: Option<Redacted<String>>,
    pub bootstrap_runner_token: Option<Redacted<String>>,
    pub bootstrap_connector_tokens: Option<Redacted<String>>,
    pub bootstrap_connector_host_token: Option<Redacted<String>>,
    /// (FIX-120) JSON `[{"name","token","types":[…]}]`: per-host `auh_…` tokens bound to connector
    /// types, upserted at start.
    pub bootstrap_connector_host_tokens: Option<Redacted<String>>,
    /// (P4-PRV-2) `aul_…`: the relay's anchor token, upserted at start.
    pub bootstrap_relay_token: Option<Redacted<String>>,
    /// (P4-SSH-1, D-239(d)) `AURORA_SSH_CA_KEY`: the SSH user-certificate CA private key
    /// (`ed25519:<base64 seed>` or unencrypted OpenSSH ed25519); the API only.
    pub ssh_ca_key: Option<Redacted<String>>,
    /// (P4-SSH-2, C-794) `aut_…`: the SSH terminator's anchor token; the API holds its hash in
    /// memory. Without it every terminator-plane route answers 401.
    pub bootstrap_terminator_token: Option<Redacted<String>>,
    /// (P4-PRV-2) `aul_…`: the relay's own credential (`aurora-relay` only).
    pub relay_token: Option<Redacted<String>>,
    /// (P4-SSH-2, D-239) `AURORA_TERMINATOR_TOKEN`, `aut_…`: the terminator's own credential
    /// (`aurora-terminator` only; the API reads the same value as
    /// `AURORA_BOOTSTRAP_TERMINATOR_TOKEN`).
    pub terminator_token: Option<Redacted<String>>,
    /// (P4-SSH-2, SEC-96) `AURORA_SSH_HOST_KEY`: the SSH host key, same two formats as the CA
    /// key; terminator pods only, the same value on every replica.
    pub ssh_host_key: Option<Redacted<String>>,
    /// OIDC client secrets keyed by provider id (from each `client_secret_env`).
    pub oidc_client_secrets: BTreeMap<String, Redacted<String>>,
    /// (phase 4, P4-CNT) values of `ratelimit.counters.redis.username_env` / `password_env`.
    pub redis_username: Option<Redacted<String>>,
    pub redis_password: Option<Redacted<String>>,
    /// (FIX-116) `AURORA_SMTP_PASSWORD` / `_FILE`: the mailer's password, never in the config file.
    pub smtp_password: Option<Redacted<String>>,
}

/// The whole configuration file, merged with env overrides.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RawConfig {
    pub server: ServerSection,
    pub database: DatabaseSection,
    pub auth: AuthSection,
    pub email: EmailSection,
    pub secrets: SecretsSection,
    pub llm: LlmSection,
    pub governance: GovernanceSection,
    /// (phase 2, RFE-025) BYO agent controls (docs/08 §11.9).
    pub byo: ByoSection,
    pub agents: AgentsSection,
    pub hosted: HostedSection,
    pub api: ApiSection,
    pub gateway: GatewaySection,
    pub approvals: ApprovalsSection,
    /// (phase 1, RFE-016) ephemeral delta fan-out.
    pub events: EventsSection,
    pub plugins: PluginsSection,
    pub hookhost: HookhostSection,
    pub runner: RunnerSection,
    /// (phase 4, P4-MCON) the connector host (docs/15).
    pub connector_host: ConnectorHostSection,
    pub tls: TlsSection,
    pub retention: RetentionSection,
    pub attachments: AttachmentsSection,
    pub ratelimit: RatelimitSection,
    /// (phase 4, P4-GSL) git skill library switches and limits.
    pub skills: SkillsSection,
    /// (phase 4, P4-GRP-2, D-132) SCIM 2.0 provisioning (`/scim/v2`).
    pub scim: ScimSection,
    /// (phase 4, P4-PRV-1) port previews: master switch, domain and limits.
    pub previews: PreviewsSection,
    /// (phase 4, P4-PRV-2) the `aurora-relay` service.
    pub relay: RelaySection,
    /// (phase 5, P4-SSH-2) the `aurora-terminator` service.
    pub terminator: TerminatorSection,
    /// (phase 4, P4-TERM, D-161) the dashboard's web terminal: master switch and clocks.
    pub terminal: TerminalSection,
    /// (phase 5, P5-WEBHOOK-2, C-912) instance ceilings of the outgoing-webhook send limits.
    pub outgoing_webhooks: OutgoingWebhooksSection,
    /// (phase 6, P6-FRIC-1A, C-1198) tool-problem reports.
    pub tool_problems: ToolProblemsSection,
    /// (phase 6, P6-CHL-1, C-1223) the instance's channel member limit.
    pub channels: ChannelsSection,
    /// (phase 5, P4-SSH-1, D-239) SSH access to sandboxes: master switch, the public address
    /// people connect to, the certificate lifetime and the retired CA public keys.
    pub ssh: SshSection,
    /// (phase 5, P4-011B-3, D-134) Web Push for approvals.
    pub push: PushSection,
    pub telemetry: TelemetrySection,
    #[serde(skip)]
    pub env_secrets: EnvSecrets,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerSection {
    pub external_url: Option<String>,
    pub bind: String,
    pub trusted_proxies: Vec<String>,
}
impl Default for ServerSection {
    fn default() -> Self {
        Self {
            external_url: None,
            bind: "0.0.0.0".into(),
            trusted_proxies: vec![],
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DatabaseSection {
    /// Default: 20 (api), 10 (gateway).
    pub max_connections: Option<u32>,
    pub gateway_role: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthSection {
    pub signup_mode: String,
    pub org_creation: String,
    pub instance_admins: Vec<String>,
    pub trusted_origins: Vec<String>,
    pub session_idle_secs: u64,
    pub session_absolute_secs: u64,
    /// (FIX-108, D-178 Q-R5-16) Lifetime in days of an API key minted by the CLI device login;
    /// `0` = never expires. Keys minted before the setting keep their stored expiry.
    pub cli_key_ttl_days: u32,
    pub oidc_providers: Vec<OidcProvider>,
    /// (phase 1, RFE-004) The development IdP, `docs/04 §Development and end-to-end sign-in`.
    pub dev_idp: DevIdp,
}

/// Fixed development client of the `dev` provider (`aurora-dev-idp`, `aurora_testkit::oidc`).
pub const DEV_IDP_PROVIDER_ID: &str = "dev";
pub const DEV_IDP_CLIENT_ID: &str = "aurora-dev-client";
pub const DEV_IDP_CLIENT_SECRET: &str = "aurora-dev-secret";

/// `auth.dev_idp`: registers the extra provider `dev` served by `aurora-dev-idp`. Development
/// and tests only: refused on a non-loopback `server.external_url` (`validate::check_auth`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DevIdp {
    pub enabled: bool,
    /// Issuer URL as the *browser* reaches it (also the `iss` claim).
    pub issuer: Option<String>,
    /// Where the API itself reaches the IdP (discovery, token, JWKS) when that differs from
    /// `issuer` (e.g. the in-cluster Service while the browser uses the ingress). Default: `issuer`.
    pub internal_url: Option<String>,
    /// (P4-IDP-1) Role claim settings of the `dev` provider, as for `auth.oidc_providers[]`, so
    /// e2e runs can drive roles through the dev IdP's configurable claims (`PUT /dev/claims/…`).
    pub role_claim: Option<String>,
    pub role_claim_source: String,
    pub require_role: bool,
    pub role_mappings: Vec<OidcRoleMapping>,
    /// (P4-GRP-1, D-156) Group claim of the `dev` provider, as for `auth.oidc_providers[]`.
    pub group_claim: Option<String>,
    pub group_claim_source: String,
}
impl Default for AuthSection {
    fn default() -> Self {
        Self {
            signup_mode: "invite_only".into(),
            org_creation: "instance_admins".into(),
            instance_admins: vec![],
            trusted_origins: vec![],
            // (FIX-119) the docs/02 constants are the defaults, not a second copy of the numbers.
            session_idle_secs: aurora_core::limits::SESSION_IDLE.as_secs(),
            session_absolute_secs: aurora_core::limits::SESSION_ABSOLUTE.as_secs(),
            cli_key_ttl_days: 90,
            oidc_providers: vec![],
            dev_idp: DevIdp::default(),
        }
    }
}

/// `docs/04 §OIDC`. `issuer_url` is accepted as an alias of `issuer`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcProvider {
    pub id: String,
    pub display_name: Option<String>,
    #[serde(alias = "issuer_url")]
    pub issuer: String,
    pub client_id: String,
    /// Name of the environment variable holding the client secret (Helm-defined providers).
    pub client_secret_env: String,
    /// (SET-4, D-236(g)) The client secret the dashboard sealed in the inline store; exclusive
    /// with `client_secret_env`. Never a plaintext value.
    pub client_secret: Option<SealedSecret>,
    pub scopes: Vec<String>,
    /// Removed in phase 1 (RFE-004): an unverified e-mail is always refused. `false` fails
    /// startup; `true` is accepted and ignored.
    pub require_email_verified: Option<bool>,
    pub allowed_email_domains: Vec<String>,
    /// (D-118) Domains this provider is authoritative for: an `email` in one of them (exact
    /// domain, case-insensitive, no subdomains) counts as verified even when the ID token has no
    /// `email_verified = true`. For IdPs that never send the claim. Empty = claim required.
    pub trusted_email_domains: Vec<String>,
    /// (FIX-108, D-178 Q-R5-12) May a first sign-in through this provider link to an existing
    /// account that was created through **another** provider with the same e-mail? Unset: yes,
    /// except for a provider that relies on `trusted_email_domains` (its addresses are not
    /// proven by a `email_verified` claim, so linking would let it take that account over).
    pub link_existing_users: Option<bool>,
    pub jit: Option<OidcJit>,
    /// (phase 4, P4-IDP-1, D-139) Dot path into the validated ID token (or userinfo response)
    /// holding the IdP's role values, e.g. `cern_roles` or `resource_access.aurora.roles`.
    pub role_claim: Option<String>,
    /// `id_token` (default, also when empty) or `userinfo`.
    pub role_claim_source: String,
    /// A sign-in whose claim maps to nothing is refused (`no_mapped_role`, no user row).
    pub require_role: bool,
    pub role_mappings: Vec<OidcRoleMapping>,
    /// (phase 4, P4-GRP-1, D-156) Dot path into the validated ID token (or userinfo response)
    /// whose values feed IdP-linked groups, e.g. `cern_roles` or `groups`. Unset = this provider
    /// feeds no IdP-linked group.
    pub group_claim: Option<String>,
    /// `id_token` (default, also when empty) or `userinfo`.
    pub group_claim_source: String,
    /// (phase 6, P6-PINGS, D-519(g)) Dot path into the validated ID token holding the person's
    /// SSO username; unset = `preferred_username`. Written to `user_identities.username` at every
    /// sign-in; read only by a chat integration's SSO-username auto-link.
    pub username_claim: Option<String>,
}

/// The default of [`OidcProvider::username_claim`].
pub const DEFAULT_USERNAME_CLAIM: &str = "preferred_username";

impl OidcProvider {
    /// The claim the SSO username is read from.
    pub fn username_claim(&self) -> &str {
        self.username_claim
            .as_deref()
            .unwrap_or(DEFAULT_USERNAME_CLAIM)
    }
}

impl Default for OidcProvider {
    fn default() -> Self {
        Self {
            id: String::new(),
            display_name: None,
            issuer: String::new(),
            client_id: String::new(),
            client_secret_env: String::new(),
            client_secret: None,
            scopes: strs(&["openid", "email", "profile"]),
            require_email_verified: None,
            allowed_email_domains: vec![],
            trusted_email_domains: vec![],
            link_existing_users: None,
            jit: None,
            role_claim: None,
            role_claim_source: String::new(),
            require_role: false,
            role_mappings: vec![],
            group_claim: None,
            group_claim_source: String::new(),
            username_claim: None,
        }
    }
}

/// `{ "$secret": { "ref", "owner", "updated_at" } }` (SET-4, D-236(g)): a value the dashboard
/// sealed in the inline store (purpose `instance_setting`). Only the reference lives in the
/// configuration; the owner is the id the value was sealed under.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SealedSecret {
    #[serde(rename = "$secret")]
    pub inner: SealedSecretRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SealedSecretRef {
    #[serde(rename = "ref")]
    pub sealed_ref: String,
    pub owner: uuid::Uuid,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// (D-139) One exact, case-sensitive claim value and what it grants.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcRoleMapping {
    pub value: String,
    pub instance_admin: bool,
    pub org: Option<OidcOrgRole>,
    /// Workspaces of `org` (required when set).
    pub workspaces: Vec<OidcWorkspaceRole>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcOrgRole {
    pub slug: String,
    /// `owner` | `admin` | `member`.
    pub role: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcWorkspaceRole {
    pub slug: String,
    /// `owner` | `approver` | `member`.
    pub role: String,
}

impl OidcProvider {
    /// (FIX-108, D-178) The effective `link_existing_users`: the explicit value, else `true`
    /// unless the provider relies on `trusted_email_domains`.
    pub fn links_existing_users(&self) -> bool {
        self.link_existing_users
            .unwrap_or(self.trusted_email_domains.is_empty())
    }

    /// Whether the role claim is read from the userinfo response instead of the ID token.
    pub fn role_claim_from_userinfo(&self) -> bool {
        self.role_claim_source == "userinfo"
    }

    /// (D-156) Whether the group claim is read from the userinfo response.
    pub fn group_claim_from_userinfo(&self) -> bool {
        self.group_claim_source == "userinfo"
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcJit {
    pub org_slug: String,
    /// `member` or `admin`.
    pub role: String,
    pub workspace_slugs: Vec<String>,
    /// Phase 2, RFE-012: `member` (default, also when empty) or `approver`.
    pub workspace_role: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmailSection {
    /// `smtp://host:port` or `smtps://…`; **no userinfo** (the file lands in a ConfigMap).
    /// Unset => log-only mode.
    pub smtp_url: Option<Redacted<String>>,
    pub from: Option<String>,
    /// (FIX-116) SMTP user name; the password is `AURORA_SMTP_PASSWORD` (or `_FILE`).
    pub smtp_username: Option<String>,
    /// (FIX-116) The password read from the environment (never from the file).
    #[serde(skip)]
    pub smtp_password: Option<Redacted<String>>,
    /// (SET-4) The password the dashboard sealed (`email.smtp_password`); set by the settings
    /// merge, never read from the file. The environment's password wins when both exist.
    #[serde(skip)]
    pub smtp_password_sealed: Option<SealedSecret>,
    /// (FIX-116) Log-only mode writes the action link (sign-in / invitation tokens) to the log.
    /// Development only; default `false`.
    pub log_links: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecretsSection {
    pub default_store: String,
    pub stores: Vec<SecretStoreConfig>,
}
impl Default for SecretsSection {
    fn default() -> Self {
        Self {
            default_store: "inline".into(),
            stores: vec![],
        }
    }
}

/// Opaque store table: only `id` and `kind` are interpreted here; the rest is
/// kept (redacted in `Debug`) for `aurora-secrets`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SecretStoreConfig {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(flatten)]
    pub settings: Redacted<toml::Table>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmSection {
    pub enabled_providers: Vec<String>,
    pub provider_preference: Vec<String>,
    pub endpoints: Vec<LlmEndpoint>,
    /// (C-812, D-260(e)) **Tests and development only; the Helm chart never renders it; not an instance setting.**
    /// `{ "<origin>": "<loopback URL>" }`: replaces the fixed origin of a provider (`https://api.openai.com`,
    /// `https://api.anthropic.com`) so a real binary can be run against a mock. Accepted only with every target
    /// loopback and `gateway.insecure_loopback_injection = true`; refused inside Kubernetes.
    pub dev_upstream_overrides: BTreeMap<String, String>,
}

impl LlmSection {
    /// (P4-LLM, `08 §Phase 4 providers`) `provider_preference` with every enabled provider it does not name appended,
    /// in `enabled_providers` order, so a newly enabled provider is never unreachable by an omission.
    pub fn effective_provider_preference(&self) -> Vec<String> {
        let mut out = self.provider_preference.clone();
        for p in &self.enabled_providers {
            if !out.contains(p) {
                out.push(p.clone());
            }
        }
        out
    }
}
impl Default for LlmSection {
    fn default() -> Self {
        Self {
            enabled_providers: strs(&["litellm", "anthropic"]),
            provider_preference: strs(&["litellm", "anthropic"]),
            endpoints: vec![],
            dev_upstream_overrides: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmEndpoint {
    pub id: String,
    pub provider: String,
    pub display_name: Option<String>,
    pub base_url: Option<String>,
    /// `anthropic_messages`, `openai_chat`, `openai_responses`; empty = provider default.
    pub dialects: Vec<String>,
    pub default_model: Option<String>,
    /// Optional static fallback model list.
    pub models: Vec<String>,
    pub allowed_models: Vec<String>,
    pub key_origin: Option<KeyOrigin>,
    /// (D-177, FIX-105) `litellm` / `openai_compatible`: paths beyond the inference set that the
    /// sanctioned key may be injected on. Absolute; a trailing `/*` admits the subtree.
    pub allowed_paths: Vec<String>,
    /// (P4-LLM, C-800) `openai`: `OpenAI-Organization` / `OpenAI-Project` the gateway sets.
    pub organization: Option<String>,
    pub project: Option<String>,
    /// `openai_compatible`: the header carrying the key (`authorization`, `api-key`, `x-api-key`) and the
    /// model listing path.
    pub auth_header: Option<String>,
    pub models_path: Option<String>,
    /// `bedrock`: `region`. `vertex`: `project_id`, `location`.
    pub region: Option<String>,
    pub project_id: Option<String>,
    pub location: Option<String>,
    /// (P5-MODELS-1, C-875, D-303) `{ large?, medium?, small? }`: the models the harness's role aliases map to. The
    /// role names are checked by `endpoint_field_errors` (`value_invalid`), not by the deserializer.
    pub model_roles: BTreeMap<String, String>,
    /// (P5-MODELS-1, C-875) Per model id: `context_window` and `capabilities`. Named so the entry's credential-name
    /// check (`token…`) does not trip.
    pub model_info: BTreeMap<String, ModelInfoEntry>,
}

/// (C-875) One `model_info` value. `context_window` is wide so an out-of-range number is `value_invalid`, not a
/// deserialization failure.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ModelInfoEntry {
    pub context_window: Option<i64>,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KeyOrigin {
    /// `endpoint`, `litellm_team` or `provider_account`.
    pub method: String,
    pub allowed_organization_ids: Vec<String>,
    pub allowed_workspace_ids: Vec<String>,
    pub allowed_team_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GovernanceSection {
    pub llm: GovernanceLlm,
    pub egress: GovernanceEgress,
    pub agent_tokens: GovernanceAgentTokens,
}

/// `[governance.agent_tokens]` (phase 3, RFE-013, C-317).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GovernanceAgentTokens {
    /// Maximum age of BYO agent tokens in days (1..=3650); unset = none.
    pub max_age_days: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GovernanceLlm {
    pub allowed_key_scopes: Vec<String>,
    /// `open` or `sanctioned_only`.
    pub minimum_posture: String,
    pub require_key_origin: bool,
    /// `None` => built-in list.
    pub known_llm_hosts: Option<Vec<String>>,
    pub known_llm_hosts_extra: Vec<String>,
    pub origin_recheck_secs: u64,
}
impl Default for GovernanceLlm {
    fn default() -> Self {
        Self {
            allowed_key_scopes: strs(&["organization", "workspace"]),
            minimum_posture: "open".into(),
            require_key_origin: false,
            known_llm_hosts: None,
            known_llm_hosts_extra: vec![],
            origin_recheck_secs: 3600,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GovernanceEgress {
    /// `open` or `credentialed_only`.
    pub minimum_posture: String,
    pub baseline_allowlist: Vec<EgressEntry>,
    /// (RFE-003) `enabled`, `allowlist_only` or `disabled`: floor of the open-lane
    /// posture for every org and workspace.
    pub open_lane_minimum: String,
}
impl Default for GovernanceEgress {
    fn default() -> Self {
        Self {
            minimum_posture: "open".into(),
            baseline_allowlist: vec![],
            open_lane_minimum: "enabled".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct EgressEntry {
    pub host: String,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentsSection {
    pub default_name: String,
    pub default_brief: String,
    /// (phase 6, P6-TPL-2, C-1113) Agent templates: the kill switch and the default schedule.
    pub templates: AgentTemplatesSection,
}
impl Default for AgentsSection {
    fn default() -> Self {
        Self {
            default_name: "Daneel".into(),
            default_brief: DEFAULT_AGENT_BRIEF.into(),
            templates: AgentTemplatesSection::default(),
        }
    }
}

/// `[agents.templates]` (phase 6, P6-TPL-2, C-1113; docs/15). Not a settings-registry key: the
/// admin routes keep working while the feature is off, and a source's schedule is per source.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentTemplatesSection {
    /// The instance kill switch: when off, the organization and workspace template routes
    /// answer 404 `templates_disabled` and nothing else changes (C-1107).
    pub enabled: bool,
    /// The schedule a newly added template source starts with (an admin can change it per
    /// source): `6h|12h|1d|1w|2w|1mo|never` (`never` = manual checks only). Validated in
    /// `validate_for`.
    pub update_interval: String,
}
impl Default for AgentTemplatesSection {
    fn default() -> Self {
        Self {
            enabled: true,
            update_interval: "1d".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostedSection {
    pub enabled: bool,
    pub default_harness: String,
    /// (phase 4, P4-HAR, D-122) Harness ids agents may use; `fake` only with
    /// `allow_fake_harness`. Default `["claude-code"]`: Codex is opt-in.
    pub enabled_harnesses: Vec<String>,
    pub allow_fake_harness: bool,
    pub default_timezone: String,
    pub idle_stop_secs: u64,
    pub background_cap_secs: u64,
    pub turn_ceiling_secs: u64,
    pub turn_stall_secs: u64,
    /// (FIX-025, D-158) End-to-end bound from "a turn needs a sandbox" to "the supervisor is
    /// ready" (the runner's capacity wait counts inside it). 60–1800, default 300.
    pub sandbox_ready_timeout_secs: u64,
    /// (P5-GUIDE-7, C-657, D-297) How the MCP bridge lists platform tools: `on_demand` (default,
    /// only the core tools; the rest through `aurora-agent`) or `all` (every tool, as before).
    pub platform_tools: String,
    /// (P6-MIX-4, C-1214) Whether a key whose AI service speaks another API format than an agent's
    /// program may serve it: the agent's computer translates. Default on.
    pub model_translation: bool,
    /// (C-1289) Whether an agent's computer is started as soon as someone types to it. Default on.
    pub warm_on_intent: bool,
    /// (P6-LIM-8, D-593, C-1277) Days an agent's computer may sit unused before its files are
    /// removed (the agent is kept). `0` = never; otherwise 14–3650. Default 30.
    pub home_idle_retention_days: u32,
}
impl Default for HostedSection {
    fn default() -> Self {
        Self {
            enabled: true,
            default_harness: "claude-code".into(),
            enabled_harnesses: vec!["claude-code".into()],
            allow_fake_harness: false,
            default_timezone: "UTC".into(),
            idle_stop_secs: 30 * 60,
            background_cap_secs: 12 * 3600,
            turn_ceiling_secs: 6 * 3600,
            turn_stall_secs: 10 * 60,
            sandbox_ready_timeout_secs: 300,
            platform_tools: "on_demand".into(),
            model_translation: true,
            warm_on_intent: true,
            home_idle_retention_days: 30,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApiSection {
    pub hookhost_url: String,
    /// (phase 4, P4-GSL, D-154) The gateway's internal listener (4103) as the API reaches it for
    /// `POST /internal/v1/account-test` (docs/06); the internal secret ring authenticates the call.
    /// (The skill-library fetch route that first used it was removed, P5-SKLIB-1, D-448.)
    pub gateway_internal_url: String,
}
impl Default for ApiSection {
    fn default() -> Self {
        Self {
            hookhost_url: "http://aurora-hookhost:4104".into(),
            gateway_internal_url: "http://aurora-gateway:4103".into(),
        }
    }
}

/// `[skills]` (phase 4, P4-GSL).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SkillsSection {
    pub library: SkillsLibrarySection,
}
/// `[skills.library]` (phase 4, P4-GSL, D-149; docs/15 §Git skill library).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SkillsLibrarySection {
    /// Kill-switch: `false` hides the feature and stops the refresh job; stored skills keep
    /// working.
    pub enabled: bool,
    /// `LIBRARY_REFRESH_INTERVAL` in seconds (at least 300).
    pub refresh_interval_secs: u64,
    /// `LIBRARY_BYTES_PER_AGENT` (an operator may only lower it).
    pub bytes_per_agent: u64,
}
impl Default for SkillsLibrarySection {
    fn default() -> Self {
        Self {
            enabled: true,
            refresh_interval_secs: 900,
            bytes_per_agent: 4 * 1024 * 1024,
        }
    }
}

/// `[scim]` (phase 4, P4-GRP-2, D-132, SEC-72; docs/15 §SCIM directory sync).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScimSection {
    /// Serve `/scim/v2` and show the Directory sync page; while `false` every
    /// `/scim/v2` path is 404 and no org can enable SCIM.
    pub enabled: bool,
    /// (phase 5, SET-5, D-237(d)) The deployment routes `/scim/v2` to the API. Configuration only,
    /// never a setting: `enabled` cannot be turned on from the dashboard while it is `false`, and
    /// an unset `enabled` follows it.
    pub available: bool,
    /// Optional instance allow-list of the e-mail domains an org may provision (exact,
    /// case-insensitive; empty = any domain the org owner lists).
    pub allowed_email_domains: Vec<String>,
    /// `SCIM_RATE` per token per minute (burst is a fifth of it).
    pub rate_per_minute: u32,
    /// Longest lifetime of an `aud_` token, in days.
    pub token_max_days: u32,
}
impl Default for ScimSection {
    fn default() -> Self {
        Self {
            enabled: false,
            available: false,
            allowed_email_domains: vec![],
            rate_per_minute: 600,
            token_max_days: 730,
        }
    }
}

/// `[previews]` (phase 4, P4-PRV-1/2, D-144; docs/15 §Port previews operations).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PreviewsSection {
    /// Master switch: `false` (default) means every preview route answers 404
    /// `previews_disabled`, no relay is deployed and nothing else changes.
    pub enabled: bool,
    /// The DNS suffix of preview hostnames, e.g. `preview.example.org` (wildcard DNS and a
    /// wildcard TLS certificate). Required when `enabled` (startup validation).
    pub domain: Option<String>,
    /// `PREVIEW_SHARES_PER_AGENT` (an operator may only lower it).
    pub shares_per_agent: u32,
    /// `PREVIEW_SHARES_PER_ORG` (an operator may only lower it).
    pub shares_per_org: u32,
    /// `PREVIEW_AWAKE_CAP` in seconds; at most `hosted.background_cap_secs`.
    pub awake_cap_secs: u64,
    /// (P4-PRV-2) `PREVIEW_SESSION_TTL` in seconds (8 h); an operator may only lower it.
    pub session_ttl_secs: u64,
    /// (P4-PRV-2) `PREVIEW_SESSION_IDLE` in seconds (1 h); an operator may only lower it.
    pub session_idle_secs: u64,
    /// (P4-PRV-2) `PREVIEW_BYTES_PER_SHARE_DAY` in bytes (5 GiB).
    pub bytes_per_share_day: u64,
}
impl Default for PreviewsSection {
    fn default() -> Self {
        Self {
            enabled: false,
            domain: None,
            shares_per_agent: 10,
            shares_per_org: 200,
            awake_cap_secs: 4 * 3600,
            session_ttl_secs: 8 * 3600,
            session_idle_secs: 3600,
            bytes_per_share_day: 5 * 1024 * 1024 * 1024,
        }
    }
}

/// `[relay]` (phase 4, P4-PRV-2, D-146; docs/15 §Port previews): the `aurora-relay` service.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RelaySection {
    /// The API the relay registers with (default the local dev API).
    pub api_url: String,
    /// Edge-facing HTTP listen address (port 4112 behind the edge).
    pub listen: String,
    /// Health and metrics listener (4193).
    pub ops_port: u16,
    /// Per replica: concurrent streams in total / per user / request body bytes.
    pub max_streams: u32,
    pub max_streams_per_user: u32,
    pub request_body_max_bytes: usize,
    /// The API's `previews.domain` (the relay refuses to serve on mismatch after registering).
    pub previews_domain: Option<String>,
    /// CIDRs of the edge proxies in front of the relay (same syntax and semantics as
    /// `server.trusted_proxies`; default none): when the socket peer is inside one, the visitor's
    /// address is the rightmost untrusted `X-Forwarded-For` entry; otherwise the peer itself.
    pub trusted_proxies: Vec<String>,
}
impl Default for RelaySection {
    fn default() -> Self {
        Self {
            api_url: "http://127.0.0.1:4101".into(),
            listen: "0.0.0.0:4112".into(),
            ops_port: 4193,
            max_streams: 2048,
            max_streams_per_user: 64,
            request_body_max_bytes: 100 * 1024 * 1024,
            previews_domain: None,
            trusted_proxies: vec![],
        }
    }
}

/// `[terminator]` (phase 5, P4-SSH-2, D-239; docs/15 §SSH access): the `aurora-terminator`
/// service. The protocol limits live in `aurora_core::limits`; these are the per-replica
/// pre-auth ceilings an operator behind a load balancer that hides client addresses must be
/// able to raise.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TerminatorSection {
    /// The API the terminator registers with (default the local dev API).
    pub api_url: String,
    /// SSH listen address (published as `terminator.service.port` → 2222).
    pub listen: String,
    /// Health and metrics listener (4194).
    pub ops_port: u16,
    /// `SSH_PREAUTH_MAX` / `SSH_PREAUTH_PER_IP`: unauthenticated connections in total and per
    /// client address.
    pub max_preauth: u32,
    pub max_preauth_per_ip: u32,
    /// `SSH_CONNECT_RATE`: new connections per client address per minute, and the burst.
    pub connect_rate_per_min: u32,
    pub connect_burst: u32,
}
impl Default for TerminatorSection {
    fn default() -> Self {
        Self {
            api_url: "http://127.0.0.1:4101".into(),
            listen: "0.0.0.0:2222".into(),
            ops_port: 4194,
            max_preauth: aurora_core::limits::SSH_PREAUTH_MAX,
            max_preauth_per_ip: aurora_core::limits::SSH_PREAUTH_PER_IP,
            connect_rate_per_min: aurora_core::limits::SSH_CONNECT_RATE,
            connect_burst: aurora_core::limits::SSH_CONNECT_BURST,
        }
    }
}

/// `[terminal]` (phase 4, P4-TERM, D-161; docs/15 §Web terminal operations): the dashboard's
/// web-terminal surface. The limits themselves live in `aurora_core::limits` (C-623);
/// `awake_cap_secs` may only be lowered by an operator, like the previews cap.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TerminalSection {
    /// Master switch: `false` (default) means every terminal route answers 404
    /// `terminal_disabled`, the runner registers no `terminal` capability and the tab is
    /// hidden. An interactive path into sandboxes is a deliberate deployment choice.
    pub enabled: bool,
    /// (phase 5, SET-5, D-237(d)) The deployment provides the terminal's wiring (the runner's
    /// :4108 listener and the network flows). Configuration only, never a setting: `enabled`
    /// cannot be turned on from the dashboard while it is `false`, and an unset `enabled` follows
    /// it. Runners open :4108 and register the capability when this or `enabled` is `true`.
    pub available: bool,
    /// `TERMINAL_AWAKE_CAP` in seconds; at most `hosted.background_cap_secs`.
    pub awake_cap_secs: u64,
    /// (P4-TERM) `TERMINAL_WAKE_WINDOW` in seconds (60): how long a wake demand stays due work.
    pub wake_window_secs: u64,
    /// (P4-TERM) `TERMINAL_WAKE_WAIT` in seconds (45): how long the open may wait for a
    /// waking sandbox before answering.
    pub wake_wait_secs: u64,
}
impl Default for TerminalSection {
    fn default() -> Self {
        Self {
            enabled: false,
            available: false,
            awake_cap_secs: 4 * 3600,
            wake_window_secs: 60,
            wake_wait_secs: 45,
        }
    }
}

/// The smallest and largest channel member limit (C-1223).
pub const CHANNEL_MAX_MEMBERS_MIN: u32 = 2;
pub const CHANNEL_MAX_MEMBERS_MAX: u32 = 1_000_000;

/// `[channels]` (phase 6, P6-CHL-1, D-534, C-1223): where agents may answer on chat platforms.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChannelsSection {
    /// The most members a chat space may have, 2..=1 000 000. Organizations and workspaces may
    /// only set a lower one.
    pub max_members: u32,
}
impl Default for ChannelsSection {
    fn default() -> Self {
        Self {
            max_members: aurora_core::limits::CHANNEL_MAX_MEMBERS_DEFAULT,
        }
    }
}

/// `[tool_problems]` (phase 6, P6-FRIC-1A, C-1198): whether hosted agents may report tool
/// problems, and how long a report is kept.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolProblemsSection {
    /// Hosted agents have the `friction_report` tool.
    pub enabled: bool,
    /// Days a report is kept, 7..=365.
    pub report_retention_days: u32,
}
impl Default for ToolProblemsSection {
    fn default() -> Self {
        Self {
            enabled: true,
            report_retention_days: aurora_core::limits::FRICTION_REPORT_RETENTION_DAYS,
        }
    }
}

/// `[outgoing_webhooks]` (phase 5, P5-WEBHOOK-2, C-912): the instance ceilings of the per-connection
/// send limits (an org and a connection may only lower them).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutgoingWebhooksSection {
    /// Sends per minute per connection, 1–600.
    pub per_minute_max: u32,
    /// Sends per day per connection, 1–100,000.
    pub per_day_max: u32,
}
impl Default for OutgoingWebhooksSection {
    fn default() -> Self {
        Self {
            per_minute_max: 30,
            per_day_max: 500,
        }
    }
}

/// `[push]` (phase 5, P4-011B-3, D-134, D-266; docs/15 §Approval park-and-resume and Web Push): Web Push
/// for approvals. Helm-only (D-237(b)): nothing here is an instance setting.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PushSection {
    /// Master switch (`false`): every `/v1/push/config` and `/v1/me/push-subscriptions` route answers
    /// 404 `push_unavailable`, no key is generated and no outbound call is made.
    pub enabled: bool,
    pub vapid: PushVapidSection,
    /// Hosts a subscription endpoint may name (exact, or `*.suffix`); re-checked before every send.
    pub allowed_endpoint_hosts: Vec<String>,
    /// Pushes in flight per replica (1–64).
    pub concurrency: u32,
    /// Per-request timeout in seconds (2–30).
    pub timeout_secs: u64,
    /// (C-837, D-267(b)) **Tests and development only; the Helm chart never renders it; not a setting.**
    /// `{ "<allow-listed push host>": "http://127.0.0.1:<port>" }` sends pushes for that host to the test
    /// kit's mock push service. Accepted only with every target loopback and a loopback
    /// `server.external_url`; refused inside Kubernetes.
    pub dev_endpoint_overrides: BTreeMap<String, String>,
}
impl Default for PushSection {
    fn default() -> Self {
        Self {
            enabled: false,
            vapid: PushVapidSection::default(),
            allowed_endpoint_hosts: strs(&[
                "fcm.googleapis.com",
                "updates.push.services.mozilla.com",
                "*.push.services.mozilla.com",
                "web.push.apple.com",
                "*.push.apple.com",
                "*.notify.windows.com",
            ]),
            concurrency: 16,
            timeout_secs: 10,
            dev_endpoint_overrides: BTreeMap::new(),
        }
    }
}

/// `[push.vapid]` (C-833).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PushVapidSection {
    /// VAPID `sub` claim: `mailto:` or `https:`. Unset = `server.external_url` (which must then be https).
    pub subject: Option<String>,
    /// Name of an environment variable holding an operator-managed ES256 private key (PKCS#8 PEM or
    /// base64url raw 32-byte scalar). Unset = Aurora generates and seals one.
    pub private_key_env: Option<String>,
}

/// `[ssh]` (phase 5, P4-SSH-1, D-239; docs/15 §SSH access): SSH access to hosted agents'
/// sandboxes. The limits live in `aurora_core::limits`; the CA private key is the secret
/// `AURORA_SSH_CA_KEY` (never in the file). P4-SSH-2 adds the session caps and clocks.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SshSection {
    /// Master switch (default off; requires `terminal.enabled`, D-358): off means every SSH
    /// route answers 404 `ssh_disabled`. Startup refuses `true` without a parsable
    /// `AURORA_SSH_CA_KEY`.
    pub enabled: bool,
    /// The name people connect to; default: the host of `server.external_url`.
    pub public_host: Option<String>,
    /// The port people connect to (shown, returned, used in `known_hosts` lines).
    pub public_port: u16,
    /// `SSH_CERT_TTL` in seconds, 60 … 86 400.
    pub cert_ttl_secs: u64,
    pub ca: SshCaSection,
    /// (P4-SSH-2) `SSH_SESSIONS_PER_USER` / `SSH_SESSIONS_PER_AGENT`: may only lower the limits.
    pub sessions_per_user: u32,
    pub sessions_per_agent: u32,
    /// (P4-SSH-2) `SSH_IDLE_TIMEOUT` in seconds (lower only).
    pub idle_timeout_secs: u64,
    /// (P4-SSH-2) `SSH_AWAKE_CAP` in seconds, 1 … `hosted.background_cap_secs`.
    pub awake_cap_secs: u64,
    /// (P4-SSH-2) `SSH_WAKE_WAIT` in seconds (lower only).
    pub wake_wait_secs: u64,
}
impl Default for SshSection {
    fn default() -> Self {
        Self {
            enabled: false,
            public_host: None,
            public_port: 22,
            cert_ttl_secs: 900,
            ca: SshCaSection::default(),
            sessions_per_user: 4,
            sessions_per_agent: 8,
            idle_timeout_secs: 600,
            awake_cap_secs: 4 * 3600,
            wake_wait_secs: 90,
        }
    }
}

/// `[ssh.ca]`: CA rotation overlap.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SshCaSection {
    /// OpenSSH public-key lines of retired CA keys the terminators still accept (at least
    /// `ssh.cert_ttl_secs` of overlap); the API never signs with them.
    pub previous_public_keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GatewaySection {
    /// Default: derived from the external host plus `:4102`.
    pub advertised_proxy_url: Option<String>,
    /// (FIX-010, D-87) The proxy address hosted sandboxes dial (the boot document's
    /// `gateway.proxy` / `server_name`), `https://host[:port]` only. Default by `runner.backend`:
    /// `kubernetes` → `https://aurora-gateway:4102`; otherwise the advertised proxy URL.
    pub sandbox_proxy_url: Option<String>,
    /// Address for the internal listener (4103: health, metrics, status).
    /// Must NOT be reachable from sandboxes (SEC-09). Default: `server.bind`
    /// (startup logs a warning when it overlaps the proxy listener).
    pub internal_bind: Option<String>,
    pub allowed_private: Vec<String>,
    /// (FIX-290, SEC-170) CIDRs that the automatic allowance of a self-hosted app's host never
    /// reaches (a cluster's pod and Service ranges). Read by the gateway and the API; empty by
    /// default. It does not narrow `allowed_private`.
    pub self_hosted_refused_ranges: Vec<String>,
    pub egress_proxy: Option<String>,
    pub condition_body_bytes: u64,
    pub upstream_header_timeout_secs: u64,
    pub resolve_cache_ttl_secs: u64,
    pub ca_dir: String,
    pub hookhost_url: String,
    /// (phase 1, RFE-002) Proxy listener certificate settings (docs/06 §Proxy listener TLS).
    pub proxy_tls: ProxyTlsSection,
    /// (phase 2, RFE-025) CIDRs of layer-4 load balancers that send a PROXY protocol header on
    /// the proxy port (docs/06 §BYO admission). Not `server.trusted_proxies`.
    pub trusted_proxies: Vec<String>,
    /// (FIX-104, D-180) **Tests and development only; the Helm chart never renders it.** When
    /// `true`, a package's host claim is injected over any scheme and port if the destination is
    /// a loopback address (`127.0.0.0/8`, `::1`, `localhost`), so that plain-HTTP mock upstreams
    /// on random ports work. Default `false`: injection only over TLS to the claimed port.
    pub insecure_loopback_injection: bool,
}

/// `[byo]` (phase 2, RFE-025, D-59).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ByoSection {
    /// Master switch: `false` = BYO disabled everywhere.
    pub enabled: bool,
    /// `enabled` | `owners_only` | `disabled`: floor of the BYO posture.
    pub minimum_posture: String,
    /// Default source CIDR list of every BYO agent without its own or an org list.
    pub default_source_cidrs: Vec<String>,
    pub require_context_credentials: bool,
}
impl Default for ByoSection {
    fn default() -> Self {
        Self {
            enabled: true,
            minimum_posture: "owners_only".into(),
            default_source_cidrs: vec![],
            require_context_credentials: false,
        }
    }
}

/// `[gateway.proxy_tls]` (phase 1, RFE-002).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProxyTlsSection {
    /// Extra DNS names / IPs for the CA-issued proxy certificate.
    pub names: Vec<String>,
    /// Operator-supplied certificate chain (PEM); replaces the CA-issued leaf. Both or neither.
    pub cert_file: Option<String>,
    pub key_file: Option<String>,
}
impl Default for GatewaySection {
    fn default() -> Self {
        Self {
            advertised_proxy_url: None,
            sandbox_proxy_url: None,
            internal_bind: None,
            allowed_private: vec![],
            self_hosted_refused_ranges: vec![],
            egress_proxy: None,
            condition_body_bytes: aurora_core::limits::CONDITION_BODY_BUFFER as u64,
            upstream_header_timeout_secs: aurora_core::limits::UPSTREAM_HEADER_TIMEOUT.as_secs(),
            resolve_cache_ttl_secs: aurora_core::limits::GATEWAY_RESOLVE_CACHE_TTL.as_secs(),
            ca_dir: "/var/lib/aurora/ca".into(),
            hookhost_url: "http://aurora-hookhost:4104".into(),
            proxy_tls: ProxyTlsSection::default(),
            trusted_proxies: vec![],
            insecure_loopback_injection: false,
        }
    }
}

/// Id of the only `DeltaBus` implementation (Postgres `LISTEN`/`NOTIFY`).
pub const DELTA_BUS_NOTIFY: &str = "notify";
/// Bounds of `events.delta_coalesce_ms`.
pub const DELTA_COALESCE_MS_MIN: u32 = 100;
pub const DELTA_COALESCE_MS_MAX: u32 = 500;

/// (phase 1, RFE-016) `[events]`: which `DeltaBus` carries streaming deltas and the producer-side
/// coalescing window (`docs/15 §Configuration`).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EventsSection {
    /// `DeltaBus` implementation id; `notify` is the only one. Unknown ids fail startup.
    pub delta_bus: String,
    /// Delta coalescing window in milliseconds, 100..=500.
    pub delta_coalesce_ms: u32,
}
impl Default for EventsSection {
    fn default() -> Self {
        Self {
            delta_bus: DELTA_BUS_NOTIFY.to_owned(),
            delta_coalesce_ms: DELTA_COALESCE_MS_MIN,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApprovalsSection {
    pub timeout_secs: u64,
    /// (RFE-011a) Upper bound of per-rule / per-grant timeouts (300..=14400, below the turn ceiling).
    pub max_timeout_secs: u64,
    /// (RFE-011a) E-mail deciders when an approval has no live surface.
    pub email_notifications: bool,
    /// (phase 5, P4-011B, RFE-011b, D-265(c)) park approvals with long deadlines (`07 §Park and
    /// resume`).
    pub park: ApprovalsParkSection,
}
impl Default for ApprovalsSection {
    fn default() -> Self {
        Self {
            timeout_secs: aurora_core::limits::APPROVAL_TIMEOUT.as_secs(),
            max_timeout_secs: 3600,
            email_notifications: true,
            park: ApprovalsParkSection::default(),
        }
    }
}

/// `[approvals.park]` (phase 5, P4-011B, D-265(c), C-829; docs/15). Bounds and the cross-key rule
/// are checked in `validate`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApprovalsParkSection {
    /// Park approvals whose effective timeout exceeds `threshold_secs` instead of holding the
    /// connection. Off = exactly the phase 2 behaviour; governs only new approvals.
    pub enabled: bool,
    /// Effective timeouts above this park (60..=`max_timeout_secs`).
    pub threshold_secs: u64,
    /// Longest deadline of a parked approval (3600..=604800).
    pub max_timeout_secs: u64,
    /// How long an approved parked request can be repeated once (60..=86400; the API's).
    pub resume_window_secs: u64,
    /// A denied fingerprint repeated within this is answered `manual_approval_denied`
    /// (0..=86400).
    pub deny_cooldown_secs: u64,
    /// Largest request body that can be parked (4096..=1048576).
    pub max_body_bytes: u64,
    /// Parked pending approvals per agent (1..=200).
    pub max_pending_per_agent: u32,
}
impl Default for ApprovalsParkSection {
    fn default() -> Self {
        use aurora_core::limits as l;
        Self {
            enabled: false,
            threshold_secs: l::PARK_THRESHOLD.as_secs(),
            max_timeout_secs: l::PARK_MAX_TIMEOUT.as_secs(),
            resume_window_secs: l::PARK_RESUME_WINDOW.as_secs(),
            deny_cooldown_secs: l::PARK_DENY_COOLDOWN.as_secs(),
            max_body_bytes: l::PARK_BODY_MAX as u64,
            max_pending_per_agent: l::PARK_PENDING_PER_AGENT,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginsSection {
    pub dir: String,
    /// Built-in catalogue (09 §10): only archives signed by the project key are loaded from here.
    pub builtin_dir: String,
    pub allow_unsigned: bool,
    /// (phase 5, P5-ASRC, D-250) addon sources: the default poll interval of a new source.
    pub addon_sources: AddonSourcesSection,
}
impl Default for PluginsSection {
    fn default() -> Self {
        Self {
            dir: "/var/lib/aurora/plugins".into(),
            builtin_dir: "/usr/share/aurora/plugins".into(),
            allow_unsigned: false,
            addon_sources: AddonSourcesSection::default(),
        }
    }
}

/// `[plugins.addon_sources]` (phase 5, P5-ASRC, D-250; docs/15).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AddonSourcesSection {
    /// The schedule a newly registered addon source starts with (an admin can change it per
    /// source): `6h|12h|1d|1w|2w|1mo|never` (`never` = manual checks only). Validated in
    /// `validate_for`.
    pub update_interval: String,
}
impl Default for AddonSourcesSection {
    fn default() -> Self {
        Self {
            update_interval: "1d".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HookhostSection {
    pub api_internal_url: String,
}
impl Default for HookhostSection {
    fn default() -> Self {
        Self {
            api_internal_url: "http://aurora-api:4111".into(),
        }
    }
}

/// `connector_host.*` (docs/15). The token comes from `AURORA_CONNECTOR_HOST_TOKEN`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConnectorHostSection {
    /// The API the host registers with.
    pub api_url: String,
    /// Platform callbacks (`/connectors/<id>/…`).
    pub listen: String,
    /// Health and metrics.
    pub ops_port: u16,
    /// The built-in connector types the host announces; unset: every built-in type. The host
    /// refuses a name it does not know.
    pub types: Option<Vec<String>>,
    /// Also announce the `fake` type (development and e2e only).
    pub test_types: bool,
}
impl Default for ConnectorHostSection {
    fn default() -> Self {
        Self {
            api_url: "http://127.0.0.1:4101".into(),
            listen: "0.0.0.0:4110".into(),
            ops_port: 4192,
            types: None,
            test_types: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunnerSection {
    pub api_url: Option<String>,
    /// Address for the ops listener (4106: health, metrics). Must NOT be
    /// reachable from sandboxes (SEC-09). Default: `server.bind` (startup logs
    /// a warning when it overlaps the sandbox channel listener).
    pub ops_bind: Option<String>,
    /// `podman`, `kubernetes` or `fake`; required for the runner.
    pub backend: Option<String>,
    pub image: String,
    /// (phase 4, P4-HAR, D-153) Harness runtimes the sandbox image contains, for backends that
    /// cannot read the image label `org.aurora.harnesses` (Kubernetes). Empty = the backend
    /// default (`claude-code`, `fake`). Podman reads the label and ignores this.
    pub image_harnesses: Vec<String>,
    pub advertised_host: Option<String>,
    pub max_sandboxes: u32,
    /// Default: `max(1, max_sandboxes - 1)`.
    pub held_awake_ceiling: Option<u32>,
    pub sandbox_memory_mib: u32,
    pub sandbox_cpus: u32,
    pub sandbox_pids: u32,
    pub home_gib: u32,
    pub reconcile_interval_secs: u64,
    pub orphan_grace_secs: u64,
    /// `reap` or `log_only`.
    pub orphan_reap: String,
    pub capacity_wait_secs: u64,
    pub podman_socket: Option<String>,
    pub sandbox_network: String,
    pub sandbox_hosts: BTreeMap<String, String>,
    /// Dev escape hatch: run the podman backend on a non-internal sandbox network.
    pub dev_allow_external_network: bool,
    /// OPS-018, dev only: absolute host path of a host-built `aurora-supervisor`, bind-mounted
    /// read-only over the image's supervisor in new podman sandboxes. Refused unless the
    /// instance is in dev mode (loopback bind and external URL, podman backend).
    pub dev_supervisor_binary: Option<String>,
    /// (phase 4, P4-PRV-2) Address of the relay-facing stream listener (4108). Default:
    /// `server.bind` (startup warns when it overlaps the sandbox listener, like `ops_bind`).
    /// Opened only when the API reports `previews.enabled` at registration.
    pub stream_bind: Option<String>,
    /// (phase 4, P4-PRV-2) Optional TLS of the stream listener (`docs/16 §W18`): off by default
    /// in-cluster; a runner outside the cluster should set both files (the relay verifies
    /// against `relay.runner_ca_file`).
    pub stream_tls: StreamTlsSection,
    pub k8s: K8sSection,
}
impl Default for RunnerSection {
    fn default() -> Self {
        Self {
            api_url: None,
            ops_bind: None,
            backend: None,
            image: concat!("aurora-sandbox:", env!("CARGO_PKG_VERSION")).into(),
            image_harnesses: Vec::new(),
            advertised_host: None,
            max_sandboxes: aurora_core::limits::RUNNER_MAX_SANDBOXES,
            held_awake_ceiling: None,
            sandbox_memory_mib: aurora_core::limits::SANDBOX_DEFAULT_MEMORY_MIB,
            sandbox_cpus: aurora_core::limits::SANDBOX_DEFAULT_CPUS,
            sandbox_pids: aurora_core::limits::SANDBOX_DEFAULT_PIDS,
            home_gib: aurora_core::limits::SANDBOX_DEFAULT_HOME_MIB / 1024,
            reconcile_interval_secs: 60,
            orphan_grace_secs: 3600,
            orphan_reap: "reap".into(),
            capacity_wait_secs: 300,
            podman_socket: None,
            sandbox_network: "aurora-sandbox".into(),
            sandbox_hosts: BTreeMap::new(),
            dev_allow_external_network: false,
            dev_supervisor_binary: None,
            stream_bind: None,
            stream_tls: StreamTlsSection::default(),
            k8s: K8sSection::default(),
        }
    }
}

/// `[runner.stream_tls]` (phase 4, P4-PRV-2): optional TLS of the stream listener.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamTlsSection {
    /// Operator-supplied certificate chain (PEM). Both or neither.
    pub cert_file: Option<String>,
    pub key_file: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct K8sSection {
    /// Sandbox namespace (default `aurora-sandboxes`).
    pub namespace: Option<String>,
    /// Namespace of the core services (gateway/runner Services are looked up here).
    /// Default: the runner pod's own namespace (service-account namespace file), else `default`.
    pub core_namespace: Option<String>,
    pub storage_class: Option<String>,
    pub runtime_class: Option<String>,
    pub node_selector: BTreeMap<String, String>,
    pub tolerations: Vec<toml::Table>,
    pub gateway_service: Option<String>,
    pub runner_service: Option<String>,
    /// Names of `kubernetes.io/dockerconfigjson` Secrets in the sandbox namespace, set as the
    /// sandbox Pods' `imagePullSecrets` (private sandbox image registry). Never read or created
    /// by the runner. Each must be a DNS-1123 subdomain name. Default: none.
    pub image_pull_secrets: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TlsSection {
    pub extra_ca_bundle: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionSection {
    pub request_log_days: u32,
    /// (phase 2, RFE-010) Instance maximum of an org's conversation retention window, 7..=3650
    /// days. `None` = no ceiling. The instance can only tighten what orgs choose.
    pub conversation_days_max: Option<u32>,
}
impl Default for RetentionSection {
    fn default() -> Self {
        Self {
            request_log_days: 30,
            conversation_days_max: None,
        }
    }
}

/// `[attachments]` (phase 2, RFE-015): per-org attachment storage limits.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AttachmentsSection {
    /// Quota of an org that set none, MiB (`0` = unlimited).
    pub default_org_quota_mib: u64,
    /// Instance ceiling of an org's quota, MiB (`0` = no ceiling).
    pub org_quota_mib_max: u64,
    /// Instance maximum of an org's attachment retention window, 7..=3650 days; `None` = none.
    pub days_max: Option<u32>,
}
impl Default for AttachmentsSection {
    fn default() -> Self {
        Self {
            default_org_quota_mib: 10 * 1024,
            org_quota_mib_max: 50 * 1024,
            days_max: None,
        }
    }
}

/// `[ratelimit]` (phase 2, RFE-017).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RatelimitSection {
    pub api: ApiRateSection,
    /// (phase 4, P4-CNT, D-119) shared counters.
    pub counters: CountersSection,
}

/// `[ratelimit.counters]` (phase 4, P4-CNT, D-119, SEC-62; docs/15). Enum-like values stay
/// strings and are validated with every error collected.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CountersSection {
    /// `memory` (default) | `postgres` | `redis`.
    pub backend: String,
    /// `shared` | `memory`: whether the API limiter uses the backend.
    pub api: String,
    /// `shared` | `memory`: whether the gateway rule quotas use the backend.
    pub gateway: String,
    pub on_unavailable: OnUnavailableSection,
    /// `COUNTER_TIMEOUT` per store call, 10..=2000 ms.
    pub timeout_ms: u64,
    pub postgres: CountersPostgresSection,
    pub redis: CountersRedisSection,
}
impl Default for CountersSection {
    fn default() -> Self {
        Self {
            backend: "memory".into(),
            api: "shared".into(),
            gateway: "shared".into(),
            on_unavailable: OnUnavailableSection::default(),
            timeout_ms: 50,
            postgres: CountersPostgresSection::default(),
            redis: CountersRedisSection::default(),
        }
    }
}

/// `local` | `closed` per class; there is no `open` (SEC-62).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OnUnavailableSection {
    pub security: String,
    pub management: String,
    pub gateway: String,
}
impl Default for OnUnavailableSection {
    fn default() -> Self {
        Self {
            security: "local".into(),
            management: "local".into(),
            gateway: "local".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CountersPostgresSection {
    /// Dedicated pool size, 1..=32.
    pub pool_size: u32,
}
impl Default for CountersPostgresSection {
    fn default() -> Self {
        Self { pool_size: 4 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CountersRedisSection {
    /// `rediss://host[:port]`; required for the `redis` backend.
    pub address: Option<String>,
    pub allow_plaintext: bool,
    /// Names of the environment variables holding the ACL user / password (never the values).
    pub username_env: Option<String>,
    pub password_env: Option<String>,
    pub ca_file: Option<String>,
    pub db: i64,
    pub key_prefix: String,
}
impl Default for CountersRedisSection {
    fn default() -> Self {
        Self {
            address: None,
            allow_plaintext: false,
            username_env: None,
            password_env: None,
            ca_file: None,
            db: 0,
            key_prefix: "aurora:rl:".into(),
        }
    }
}

/// `[ratelimit.api]`: management-API token buckets (docs/05 §Conventions).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApiRateSection {
    pub enabled: bool,
    /// Scales every bucket (0.1-100).
    pub multiplier: f64,
    /// Per-organization bucket refill per minute (burst = one fifth of it).
    pub org_per_minute: u32,
    /// Per-class overrides keyed by class name.
    pub classes: BTreeMap<String, RateClassOverride>,
    /// (P4-PRV-2) the relay plane's own per-replica class: refill per second, burst.
    #[serde(default = "default_preview_rate")]
    pub preview_per_second: u32,
    /// (P4-PRV-2) burst of the relay plane's class.
    #[serde(default = "default_preview_burst")]
    pub preview_burst: u32,
}
impl Default for ApiRateSection {
    fn default() -> Self {
        Self {
            enabled: true,
            multiplier: 1.0,
            org_per_minute: 3000,
            classes: BTreeMap::new(),
            preview_per_second: aurora_core::limits::PREVIEW_API_RATE,
            preview_burst: 200,
        }
    }
}
/// `{ per_minute | per_hour, burst }`; omitted fields keep the class default.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RateClassOverride {
    pub per_minute: Option<u32>,
    pub per_hour: Option<u32>,
    pub burst: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TelemetrySection {
    pub otlp_endpoint: Option<String>,
    pub log_level: String,
    /// Fraction of traces sampled (FIX-146, C-732 (7)); validated to 0.0..=1.0.
    pub sample_ratio: f64,
}
impl Default for TelemetrySection {
    fn default() -> Self {
        Self {
            otlp_endpoint: None,
            log_level: "info".into(),
            sample_ratio: 1.0,
        }
    }
}
