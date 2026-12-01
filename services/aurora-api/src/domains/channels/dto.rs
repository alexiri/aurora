//! API-006 wire types (docs/API_CONTRACTS.md §M6).

use super::space_rules::Closed;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationStatus {
    Validating,
    Active,
    NeedsAttention,
    Disabled,
}

impl IntegrationStatus {
    pub fn parse(s: &str) -> Self {
        match s {
            "active" => Self::Active,
            "needs_attention" => Self::NeedsAttention,
            "disabled" => Self::Disabled,
            _ => Self::Validating,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SharedBotInfo {
    pub handle: String,
    pub display_name: String,
}

/// (C-1215) Whose an integration is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelScope {
    /// One organization's.
    Org,
    /// Connected by an instance administrator for several organizations (13 §5.14).
    Instance,
}

/// (C-1215) Which organizations an instance integration is offered to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServesMode {
    All,
    Selected,
}

impl ServesMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Selected => "selected",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "selected" => Self::Selected,
            _ => Self::All,
        }
    }
}

/// (C-1215) What one organization's agents have on an instance integration.
#[derive(Debug, Clone, Copy, Default, Serialize, ToSchema)]
pub struct IntegrationUsage {
    pub presences: i64,
    pub bindings: i64,
    pub dm_defaults: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ChannelIntegration {
    pub id: Uuid,
    /// Null for an instance integration.
    #[schema(required = true)]
    pub org_id: Option<Uuid>,
    pub scope: ChannelScope,
    /// Instance integrations only.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub serves: Option<ServesMode>,
    /// Instance integrations only, and only for instance administrators: the selected
    /// organizations (empty with `serves: "all"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub served_org_ids: Option<Vec<Uuid>>,
    /// An instance integration as one organization's owners and admins read it: whether it
    /// serves that organization (offered, and not switched off).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub in_use: Option<bool>,
    /// With `in_use`: this organization's agents only.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub usage_here: Option<IntegrationUsage>,
    /// `false` on an instance integration read through an organization's rights.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub editable: Option<bool>,
    pub connector_id: String,
    pub tenant_ref: String,
    pub tenant_label: String,
    /// Connector configuration without credentials; `_capabilities` holds the narrowing
    /// reported by the connector.
    #[schema(value_type = Object)]
    pub config: serde_json::Value,
    /// (C-1183) Present only while `config.sso_username_autolink` is on: whether an active
    /// member of the organization has a username from the chosen sign-in service.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sso_username_seen: Option<bool>,
    pub shared_bot: Option<SharedBotInfo>,
    pub status: IntegrationStatus,
    pub status_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// (C-1190) The webhook a person sets up on the platform so that it rings the connector. Shown
/// once, so it has no `Debug`.
#[derive(Serialize, ToSchema)]
pub struct Doorbell {
    /// The address to call. When `secret` is null it holds the secret and is secret itself.
    pub url: String,
    /// The secret to enter beside the address; null when the address holds it.
    pub secret: Option<String>,
}

/// The answer to creating an integration: the only read of its doorbell besides making a new
/// secret.
#[derive(Serialize, ToSchema)]
pub struct CreatedChannelIntegration {
    #[serde(flatten)]
    pub integration: ChannelIntegration,
    /// Null when the connector has no doorbell.
    pub doorbell: Option<Doorbell>,
}

#[derive(Deserialize, ToSchema)]
pub struct CreateIntegrationRequest {
    pub connector_id: String,
    /// Non-secret settings from the connector's `integration_setup` form.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub config: serde_json::Value,
    /// Platform credentials. Write-only: never returned.
    #[schema(value_type = Object)]
    pub credentials: serde_json::Value,
}

/// `POST /admin/channel-integrations` (C-1216): the organization create's body, and who may
/// use it.
#[derive(Deserialize, ToSchema)]
pub struct CreateInstanceIntegrationRequest {
    pub connector_id: String,
    /// Non-secret settings from the connector's `integration_setup` form.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub config: serde_json::Value,
    /// Platform credentials. Write-only: never returned.
    #[schema(value_type = Object)]
    pub credentials: serde_json::Value,
    /// Default `all`.
    pub serves: Option<ServesMode>,
    /// With `serves: "selected"` only.
    pub org_ids: Option<Vec<Uuid>>,
}

/// `PUT …/served-orgs` (C-1217) and `POST …/promote` (C-1219).
#[derive(Deserialize, ToSchema)]
pub struct ServedOrgsRequest {
    pub serves: ServesMode,
    /// With `serves: "selected"` only.
    pub org_ids: Option<Vec<Uuid>>,
}

/// The organization's **Use in <Org>** switch (C-1217).
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct IntegrationUse {
    pub in_use: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct IntegrationOrg {
    pub id: Uuid,
    pub name: String,
}

/// One organization's use of an instance integration (C-1216).
#[derive(Debug, Serialize, ToSchema)]
pub struct IntegrationOrgUsage {
    pub org_id: Uuid,
    pub org_name: String,
    pub presences: i64,
    pub bindings: i64,
    pub dm_defaults: i64,
}

/// An integration as the instance administration lists it (C-1216).
#[derive(Debug, Serialize, ToSchema)]
pub struct AdminChannelIntegration {
    #[serde(flatten)]
    pub integration: ChannelIntegration,
    /// The organization of an organization's integration; null for an instance one.
    #[schema(required = true)]
    pub org: Option<IntegrationOrg>,
    /// Per organization with any agent, binding or direct-message choice on it.
    pub usage: Vec<IntegrationOrgUsage>,
}

/// Filters of `GET /admin/channel-integrations`.
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AdminIntegrationFilter {
    pub connector_id: Option<String>,
    /// `instance` or `org`; both when absent.
    #[param(inline)]
    pub scope: Option<AdminScopeFilter>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdminScopeFilter {
    Instance,
    Org,
}

/// `POST /orgs/{org}/channel-integrations:probe` body (C-711): the create shapes.
#[derive(Deserialize, ToSchema)]
pub struct ProbeIntegrationRequest {
    pub connector_id: String,
    #[serde(default)]
    #[schema(value_type = Object)]
    pub config: serde_json::Value,
    /// Write-only: used once, never stored or logged.
    #[schema(value_type = Object)]
    pub credentials: serde_json::Value,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProbeChoice {
    pub value: String,
    pub label: String,
}

#[derive(Serialize, ToSchema)]
pub struct ProbeIntegrationResponse {
    /// Per setup field that declares `choices: "from_validate"`.
    pub choices: std::collections::BTreeMap<String, Vec<ProbeChoice>>,
    pub tenant_label: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct PatchIntegrationRequest {
    /// Replaces the whole config (re-validated).
    #[schema(value_type = Option<Object>)]
    pub config: Option<serde_json::Value>,
    /// Replaces the credentials (re-validated). Write-only.
    #[schema(value_type = Option<Object>)]
    pub credentials: Option<serde_json::Value>,
    pub status: Option<SettableStatus>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SettableStatus {
    Active,
    Disabled,
}

impl SettableStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PresenceMode {
    Dedicated,
    Shared,
}

impl PresenceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dedicated => "dedicated",
            Self::Shared => "shared",
        }
    }
    pub fn parse(s: &str) -> Self {
        if s == "shared" {
            Self::Shared
        } else {
            Self::Dedicated
        }
    }
}

/// (C-1233) How a presence got its account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PresenceOrigin {
    /// Aurora had it created (and every shared or connection-backed presence).
    Created,
    /// It existed, and a person pasted its token.
    Pasted,
}

impl PresenceOrigin {
    pub fn parse(s: &str) -> Self {
        if s == "pasted" {
            Self::Pasted
        } else {
            Self::Created
        }
    }
}

/// (D-542) What a presence's account is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PresenceAccountKind {
    /// The platform calls it a bot.
    Bot,
    /// A regular account that a person confirmed is a service account.
    ServiceAccount,
}

impl PresenceAccountKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bot => "bot",
            Self::ServiceAccount => "service_account",
        }
    }
    pub fn parse(s: &str) -> Self {
        if s == "service_account" {
            Self::ServiceAccount
        } else {
            Self::Bot
        }
    }
}

/// (C-1233) A way to an account of the agent's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DedicatedWay {
    /// The connector creates one.
    Create,
    /// A person pastes the token of one that exists.
    Paste,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PresenceStatus {
    PendingSetup,
    Active,
    Disabled,
    NeedsAttention,
}

impl PresenceStatus {
    pub fn parse(s: &str) -> Self {
        match s {
            "active" => Self::Active,
            "disabled" => Self::Disabled,
            "needs_attention" => Self::NeedsAttention,
            _ => Self::PendingSetup,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Presence {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub integration_id: Uuid,
    pub connector_id: String,
    pub tenant_label: String,
    pub mode: PresenceMode,
    /// (C-1233) `pasted` while the account is one whose token a person pasted. Null for a
    /// caller who only administers the workspace (D-538).
    pub origin: Option<PresenceOrigin>,
    /// (D-542) Meaningful for a pasted account. Null for such a caller too.
    pub account_kind: Option<PresenceAccountKind>,
    pub handle: Option<String>,
    pub status: PresenceStatus,
    pub status_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    /// (C-1185) The app connection whose token the presence uses; null for any other presence.
    pub connection: Option<PresenceConnectionRef>,
    /// (C-1185) Its non-secret settings.
    #[schema(value_type = Option<Object>)]
    pub setup: Option<serde_json::Value>,
    /// (C-1187) `slowed` while its polling was slowed to keep within the platform's limits.
    pub poll: PresencePoll,
    /// (C-1215) False while the integration does not serve the agent's organization: the
    /// presence keeps its status, and the platform is silent for the agent.
    pub served: bool,
    /// (C-1229) How many channels the agent is bound in on this integration; their names are a
    /// separate read.
    pub bindings: PresenceBindings,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PresenceBindings {
    /// The agent's active space bindings.
    pub count: i64,
}

/// One integration an agent may attach a presence to (C-39): metadata only.
#[derive(Serialize, ToSchema)]
pub struct PresenceOption {
    pub integration_id: Uuid,
    pub connector_id: String,
    pub connector_name: String,
    pub tenant_label: String,
    pub modes: Vec<PresenceMode>,
    /// `{ dedicated?: { fields: FormField[] } }`.
    #[schema(value_type = Object)]
    pub presence_setup: serde_json::Value,
    /// The agent already has a presence on this integration.
    pub attached: bool,
    /// (C-1220) `instance` for an integration the instance admins connected for several
    /// organizations.
    pub scope: ChannelScope,
    /// (C-1182) The modes the caller may attach: a dedicated presence needs `can_own`.
    pub can_attach: Vec<PresenceMode>,
    /// (C-1233) The ways to an account of the agent's own that the integration offers; empty
    /// while `modes` has no `dedicated`.
    pub dedicated_ways: Vec<DedicatedWay>,
    /// (C-1182) The app connection a dedicated presence here is backed by, with the
    /// connections the caller may give; null for any other platform.
    pub connection: Option<PresenceConnectionSpec>,
}

#[derive(Serialize, ToSchema)]
pub struct PresenceOptionList {
    pub items: Vec<PresenceOption>,
}

#[derive(Serialize, ToSchema)]
pub struct PresenceList {
    pub items: Vec<Presence>,
}

#[derive(Deserialize, ToSchema)]
pub struct AttachPresenceRequest {
    pub integration_id: Uuid,
    pub mode: PresenceMode,
    /// Values for the connector's `presence_setup.dedicated.fields`: an existing account's
    /// token (write-only). Where the connector declares `fields_optional`, without them it
    /// creates the account (C-1233).
    #[serde(default)]
    pub fields: Option<BTreeMap<String, String>>,
    /// (D-542) "This is a service account, not a person's account": required to paste the
    /// token of an account that is not a bot.
    #[serde(default)]
    pub service_account: Option<bool>,
    /// (C-1185) The agent's account on a platform whose presence is backed by an app
    /// connection: a pasted token (write-only) or an existing connection.
    #[serde(default)]
    pub connection: Option<PresenceConnectionInput>,
    /// (C-1185) The agent's access to the account's app, given with the attach.
    #[serde(default)]
    pub grant: Option<PresenceGrant>,
    /// (C-1185) The non-secret presence settings (e.g. the projects to watch).
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub setup: Option<serde_json::Value>,
}

/// `{ "token": … }` or `{ "connection_id": … }`. The token is never returned or logged.
#[derive(Deserialize, ToSchema)]
#[serde(untagged)]
pub enum PresenceConnectionInput {
    Token { token: String },
    Existing { connection_id: Uuid },
}

impl std::fmt::Debug for PresenceConnectionInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Token { .. } => f.write_str("Token([redacted])"),
            Self::Existing { connection_id } => write!(f, "Existing({connection_id})"),
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
pub struct PresenceGrant {
    pub level: crate::domains::grants::levels::Level,
}

/// `PATCH /v1/presences/{id}`.
#[derive(Deserialize, ToSchema)]
pub struct PatchPresenceRequest {
    #[schema(value_type = Object)]
    pub setup: serde_json::Value,
}

/// `POST /v1/agents/{agent}/presences:probe`.
#[derive(Deserialize, ToSchema)]
pub struct ProbePresenceRequest {
    pub integration_id: Uuid,
    pub connection: PresenceConnectionInput,
    /// Per setup field a text to search that field's choices for (e.g. `projects`), for a
    /// list that came back in `choices_truncated`.
    #[serde(default)]
    pub choices_query: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProbedAccount {
    pub handle: String,
    pub display_name: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PresenceProbe {
    pub account: ProbedAccount,
    pub token_expires_at: Option<DateTime<Utc>>,
    /// Per setup field that declares `choices: "from_validate"` (e.g. `projects`).
    #[schema(value_type = Object)]
    pub choices: BTreeMap<String, Vec<ProbeChoice>>,
    /// `true` for a field whose `choices` are not all of them; left out when every list is
    /// complete.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub choices_truncated: BTreeMap<String, bool>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionScope {
    Workspace,
    Organization,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PresenceConnectionRef {
    pub id: Uuid,
    pub label: String,
    pub scope: ConnectionScope,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PresenceCandidate {
    pub id: Uuid,
    pub label: String,
    pub scope: ConnectionScope,
    pub account: Option<String>,
}

/// (C-1182) The app connection a dedicated presence on this integration is backed by.
#[derive(Debug, Serialize, ToSchema)]
pub struct PresenceConnectionSpec {
    pub app_id: String,
    pub app_name: String,
    pub method_id: String,
    /// Existing connections the caller may give for this server.
    pub candidates: Vec<PresenceCandidate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PresencePoll {
    Normal,
    Slowed,
}

/// `PUT /v1/presences/{id}/credentials` (C-1233).
#[derive(Deserialize, ToSchema)]
pub struct ReplacePresenceCredentialsRequest {
    /// A new token of the same account, in the connector's
    /// `presence_setup.dedicated.fields` (write-only).
    pub fields: BTreeMap<String, String>,
    /// (D-542) "This is a service account, not a person's account": needed when the account is
    /// not a bot and nobody said so when it was attached.
    #[serde(default)]
    pub service_account: Option<bool>,
}

#[derive(Deserialize, ToSchema, Default)]
pub struct ReattachRequest {
    /// Values for the connector's `presence_setup.dedicated.fields` (manual setup).
    #[serde(default)]
    pub fields: Option<BTreeMap<String, String>>,
    /// (D-542) As on the attach, for a pasted account that is not a bot.
    #[serde(default)]
    pub service_account: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Listen {
    Mentions,
    All,
}

impl Listen {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mentions => "mentions",
            Self::All => "all",
        }
    }
    pub fn parse(s: &str) -> Self {
        if s == "all" {
            Self::All
        } else {
            Self::Mentions
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserRef {
    pub id: Uuid,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SpaceBinding {
    pub id: Uuid,
    pub integration_id: Uuid,
    pub space_ref: String,
    pub space_label: String,
    pub agent_id: Uuid,
    pub listen: Listen,
    pub followups_need_mention: bool,
    pub active: bool,
    pub bound_by: Option<UserRef>,
    pub created_at: DateTime<Utc>,
    /// Why the rules close this space for the agent now (C-1225); `null` while it is open. A
    /// binding of a closed space routes nothing until it opens again.
    pub closed: Option<Closed>,
}

#[derive(Serialize, ToSchema)]
pub struct SpaceBindingList {
    pub items: Vec<SpaceBinding>,
}

/// `POST /agents/{agent}/space-bindings` (C-713).
#[derive(Deserialize, ToSchema)]
pub struct CreateBindingRequest {
    pub integration_id: Uuid,
    pub space_ref: String,
    /// Default `mentions`.
    pub listen: Option<Listen>,
}

/// `GET /integrations/{id}/spaces` query (C-714, C-1225): exactly one of `mine=true` and
/// `for=rules`.
#[derive(Deserialize, utoipa::IntoParams)]
pub struct MySpacesQuery {
    /// `true`: the bot's spaces the caller is a member of (to bind an agent to).
    pub mine: Option<bool>,
    /// `rules`: the spaces the caller may put on an allow or deny list.
    #[serde(rename = "for")]
    #[param(rename = "for")]
    pub purpose: Option<String>,
    pub query: Option<String>,
    /// 1..=50, default 25.
    pub limit: Option<u32>,
    /// With `mine=true`: each item also says whether it is closed for this agent (`can_own`).
    pub agent_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct MySpace {
    pub space_ref: String,
    pub label: String,
    /// `channel` or `private`.
    pub kind: String,
    /// Always true: `spaces.list` is the bot's own view (C-714).
    pub bot_present: bool,
    /// The platform's member count; absent when the connector sent none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_count: Option<u32>,
    /// Only with `agent_id=`: why the space is closed for that agent, `null` when it is open
    /// (C-1225). Absent without `agent_id=`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Closed>)]
    pub closed: Option<Option<Closed>>,
}

#[derive(Serialize, ToSchema)]
pub struct MySpacesList {
    pub items: Vec<MySpace>,
}

// ------------------------------------------------------ where agents answer (C-1224, C-1225)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelRuleEffect {
    Allow,
    Deny,
}

impl ChannelRuleEffect {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    pub fn parse(s: &str) -> Self {
        // The column's CHECK allows nothing else; anything unexpected reads as the narrower one.
        if s == "allow" {
            Self::Allow
        } else {
            Self::Deny
        }
    }
}

/// One allow or deny entry (C-1224).
#[derive(Serialize, ToSchema)]
pub struct ChannelSpaceRule {
    pub id: Uuid,
    /// `instance`, `org`, `workspace` or `agent`.
    pub level: String,
    pub integration_id: Uuid,
    pub integration_label: String,
    pub space_ref: String,
    /// `null` for a private channel the reader may not see.
    pub space_label: Option<String>,
    /// `channel` or `private`, as it was when the entry was made.
    pub space_kind: String,
    pub effect: ChannelRuleEffect,
    pub created_by_label: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Deserialize, ToSchema)]
pub struct CreateChannelSpaceRuleRequest {
    pub integration_id: Uuid,
    pub space_ref: String,
    pub effect: ChannelRuleEffect,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ChannelSpaceRulesQuery {
    pub integration_id: Option<Uuid>,
    /// Page size, 1..=200 (default 50).
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct EffectiveChannelRulesQuery {
    /// Required.
    pub integration_id: Option<Uuid>,
}

/// What decides where one agent answers on one platform (C-1225).
#[derive(Serialize, ToSchema)]
pub struct EffectiveChannelRules {
    pub max_members: crate::domains::channels::space_rules::EffectiveLimit,
    /// The instance's, the organization's, the workspace's and the agent's entries, in that
    /// order.
    pub entries: Vec<ChannelSpaceRule>,
}

/// (C-1232) A connection a workspace's lists can name: what any agent's presence options say
/// of it, and nothing more.
#[derive(Debug, Serialize, ToSchema)]
pub struct ChannelRulePlatform {
    pub integration_id: Uuid,
    pub connector_id: String,
    /// The platform's display name.
    pub platform_label: String,
    pub tenant_label: String,
    pub scope: ChannelScope,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ChannelRulePlatforms {
    /// By platform, then connection label.
    pub items: Vec<ChannelRulePlatform>,
}

#[derive(Deserialize, ToSchema)]
pub struct PatchBindingRequest {
    pub listen: Option<Listen>,
    pub followups_need_mention: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkMethod {
    VerifiedEmail,
    SignInLink,
    Admin,
}

impl LinkMethod {
    pub fn parse(s: &str) -> Self {
        match s {
            "verified_email" => Self::VerifiedEmail,
            "sign_in_link" => Self::SignInLink,
            _ => Self::Admin,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserLink {
    pub id: Uuid,
    pub integration_id: Uuid,
    pub connector_id: String,
    pub tenant_label: String,
    pub platform_user_ref: String,
    pub user: UserRef,
    pub method: LinkMethod,
    pub created_at: DateTime<Utc>,
    /// Only when an instance administrator lists the links of an instance integration: the
    /// organizations it serves that the linked person is an active member of (by name).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub orgs: Option<Vec<IntegrationOrg>>,
}

#[derive(Serialize, ToSchema)]
pub struct UserLinkList {
    pub items: Vec<UserLink>,
}

#[derive(Deserialize, ToSchema)]
pub struct CreateUserLinkRequest {
    pub platform_user_ref: String,
    pub user_id: Uuid,
}

#[derive(Deserialize, ToSchema)]
pub struct ConfirmLinkRequest {
    /// The `aui_…` token from the sign-in link.
    pub token: String,
    /// The platform user the confirm page showed (`LinkPreview.platform_user_ref`); the request is
    /// refused (422 `link_reference_mismatch`) when it is not the token's chat account.
    pub platform_user_ref: String,
    /// (FIX-220, C-36) The agent that answers the person's DMs with the shared bot. Same rule as
    /// `PUT /me/dm-defaults`, in the same transaction as the link: an agent of the integration's
    /// organization the person can use; one not on the shared bot yet is attached there. When it
    /// is refused (422 `agent_not_reachable`) nothing is linked and the token stays usable.
    #[serde(default)]
    pub agent_id: Option<Uuid>,
}

/// `GET /channel-links/preview?token=`: the chat account a sign-in link would bind (docs/13 §5.9).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LinkPreview {
    pub integration_id: Uuid,
    pub connector_id: String,
    pub tenant_label: String,
    /// The platform's reference for the person (what the confirm request repeats).
    pub platform_user_ref: String,
    /// What the platform called the person when the link was requested, if known.
    pub platform_display_name: Option<String>,
    /// The email the platform asserted, if any (a hint, never an authorization).
    pub platform_email_hint: Option<String>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Deserialize, utoipa::IntoParams)]
pub struct LinkPreviewParams {
    /// The `aui_…` token from the sign-in link.
    pub token: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DmDefault {
    pub integration_id: Uuid,
    pub platform_user_ref: String,
    pub agent_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct DmDefaultList {
    pub items: Vec<DmDefault>,
}

/// The shared bot of an integration, as the DM-default choice names it (FIX-220, C-1147).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SharedBotRef {
    pub handle: String,
    pub display_name: String,
}

/// One agent the caller may choose to answer their DMs with the shared bot (C-1147).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DmDefaultOption {
    pub agent_id: Uuid,
    pub name: String,
    pub handle: String,
    pub workspace_id: Uuid,
    pub workspace_name: String,
    /// The agent already has an active shared presence on the integration; choosing one that does
    /// not attaches it.
    pub attached: bool,
    /// (C-1222) The agent's organization: the choices of an instance integration span several.
    pub org_id: Uuid,
    pub org_name: String,
}

/// `GET /me/dm-default-options?integration_id=` (FIX-220, C-1147).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DmDefaultOptions {
    /// The integration's organization (the sign-in link page links to that organization's
    /// workspaces when the person has no agent yet); `null` for an instance integration
    /// (C-1222).
    #[schema(required = true)]
    pub org_id: Option<Uuid>,
    /// `null` (and `items` empty) when the integration is not active, has no shared bot or the
    /// shared mode is off.
    pub shared_bot: Option<SharedBotRef>,
    pub items: Vec<DmDefaultOption>,
}

#[derive(Deserialize, utoipa::IntoParams)]
pub struct DmDefaultOptionsParams {
    pub integration_id: Uuid,
}

#[derive(Deserialize, ToSchema)]
pub struct SetDmDefaultRequest {
    pub integration_id: Uuid,
    pub agent_id: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubjectKind {
    Space,
    Person,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReachState {
    Pending,
    Approved,
    Blocked,
    Left,
    Expired,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ReachGrant {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub integration_id: Uuid,
    pub subject_kind: SubjectKind,
    pub subject_ref: String,
    pub subject_label: String,
    pub state: ReachState,
    pub listen: Listen,
    pub revision: i64,
    pub decided_by: Option<UserRef>,
    pub decided_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReachDecision {
    Approve,
    Block,
}

#[derive(Deserialize, ToSchema)]
pub struct ReachDecisionRequest {
    pub decision: ReachDecision,
    /// Defaults to the grant's current listen mode.
    pub listen: Option<Listen>,
    pub revision: i64,
    /// (FIX-111) Approve only: the grant expires this many seconds from now (60 s to 365 days)
    /// and then needs a new approval; without it a grant does not expire.
    pub expires_in: Option<u32>,
}
