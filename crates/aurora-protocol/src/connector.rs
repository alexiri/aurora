//! W8 connector plane messages (`connector/1`). Normative: `docs/13-channels-connectors.md`
//! §3, §4 and `docs/16-wire-protocols.md`.
//!
//! Envelope messages (`/v1/connector/*` bodies) are strict structs. Event and
//! operation payloads travel as JSON (`payload: Value`) beside an open `kind`
//! vocabulary: unknown kinds deserialize to `Other` and are logged and skipped
//! (or answered `unsupported`) by consumers, never fatal. `InboundEvent::parse`
//! and `Operation::parse` turn a payload into its typed body.
//!
//! `Content` (text + card) lives in `aurora-channels`, which depends on this
//! crate; operation payloads therefore carry it as raw JSON (`content: Value`)
//! and consumers deserialize it with `aurora_channels::Content`.

use std::collections::BTreeMap;

use aurora_core::limits;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::common::{Validate, ValidationError, check_chars, check_max};
use crate::open_vocab;
use crate::vocab::{BoundedString, OPEN_VOCAB_MAX};

/// Header carrying the connector replica id on every call after `register`.
pub const HDR_REPLICA: &str = "x-aurora-replica";
/// Header carrying the original filename on `PUT /files/{op_id}`.
pub const HDR_FILENAME: &str = "x-aurora-filename";
/// `X-Aurora-Protocol` value of this contract.
pub const PROTOCOL_HEADER_VALUE: &str = "connector/1";
/// Max events per `POST /events`.
pub const MAX_EVENTS_PER_BATCH: usize = 100;
/// Max results per `POST /ops/results`.
pub const MAX_RESULTS_PER_BATCH: usize = 100;
/// Max ops per claim.
pub const MAX_CLAIM: u32 = 100;
/// Max `wait_secs` of `POST /ops/claim`.
pub const MAX_WAIT_SECS: u32 = limits::CONNECTOR_OPS_WAIT.as_secs() as u32;
/// Default poll intervals advertised by `register`.
pub const DEFAULT_CONFIG_SECS: u32 = 15;
/// Max chars of neutral message text carried in an event.
pub const MAX_EVENT_TEXT_CHARS: usize = 64_000;
/// Max history messages per `history.read`.
pub const MAX_HISTORY_LIMIT: u32 = 50;
/// Max chars of free-text error messages.
pub const MAX_MESSAGE_CHARS: usize = 2_000;
const MAX_ID_CHARS: usize = 512;

/// Short open-vocabulary string.
pub type Code = BoundedString<OPEN_VOCAB_MAX>;

open_vocab! {
    /// Connector lifecycle status (`register` response).
    pub enum ConnectorStatus {
        AwaitingRegistration = "awaiting_registration",
        PendingApproval = "pending_approval",
        Active = "active",
        Disabled = "disabled",
    }
}
open_vocab! {
    pub enum EventKind {
        MessagePosted = "message.posted",
        MessageEdited = "message.edited",
        MessageDeleted = "message.deleted",
        BotAdded = "bot.added",
        BotRemoved = "bot.removed",
        ActionInvoked = "action.invoked",
        CommandInvoked = "command.invoked",
        PresenceRemoved = "presence.removed",
        ReactionAdded = "reaction.added",
        /// (phase 6, C-1180) A person tagged the agent's account without writing a message.
        ItemAddressed = "item.addressed",
    }
}
open_vocab! {
    /// (C-1180) What an `item.addressed` event is about.
    pub enum ItemKind {
        Issue = "issue", MergeRequest = "merge_request", Commit = "commit", WorkItem = "work_item",
    }
}
open_vocab! {
    /// (C-1180) Why the agent's account was tagged; a connector's `addressed` capability lists
    /// the ones it may send.
    pub enum AddressReason {
        Assigned = "assigned",
        ReviewRequested = "review_requested",
        ApprovalRequested = "approval_requested",
        ReviewSubmitted = "review_submitted",
    }
}
open_vocab! {
    /// (C-1187) Whether the connector renews a presence's token itself.
    pub enum TokenRenewal { Automatic = "automatic", Manual = "manual" }
}
open_vocab! {
    /// (C-1187) Why renewal is `manual`.
    pub enum TokenRenewalReason {
        NotSupported = "not_supported",
        Refused = "refused",
        MissingScope = "missing_scope",
        NoExpiry = "no_expiry",
        Failed = "failed",
        /// A new token was made and could not be stored: the stored one must be replaced now,
        /// whatever its expiry date.
        UnsavedRotation = "unsaved_rotation",
    }
}
open_vocab! {
    /// (C-1187) Whether a presence is polled at its normal pace.
    pub enum PollState { Normal = "normal", Slowed = "slowed" }
}

/// (C-1184) The neutral reaction of a refusal on a platform with no private channel.
pub const REACTION_SPEAK_NO_EVIL: &str = "speak_no_evil";
/// (C-1180) Max chars of an `item.addressed` title.
pub const MAX_ITEM_TITLE_CHARS: usize = 300;
const MAX_URL_CHARS: usize = 2_000;
open_vocab! {
    pub enum OpKind {
        MessagePost = "message.post",
        MessageUpdate = "message.update",
        MessageDelete = "message.delete",
        ReactionAdd = "reaction.add",
        ReactionRemove = "reaction.remove",
        StatusSet = "status.set",
        StatusClear = "status.clear",
        FileFetch = "file.fetch",
        UserLookup = "user.lookup",
        SpacesList = "spaces.list",
        SpaceMembers = "space.members",
        /// (phase 6, C-1226) One space with its member count.
        SpaceInfo = "space.info",
        HistoryRead = "history.read",
        PresenceProvision = "presence.provision",
        PresenceDeprovision = "presence.deprovision",
        PresenceRename = "presence.rename",
        PresenceSetIcon = "presence.set_icon",
        CredentialsValidate = "credentials.validate",
        /// (phase 5, P4-UTOK, C-854) Verify a person's token: the platform user it belongs to.
        UserTokenVerify = "user_token.verify",
    }
}
open_vocab! {
    /// Neutral operation error codes (13 §4.2).
    pub enum ErrorCode {
        CredentialDead = "credential_dead",
        RateLimited = "rate_limited",
        Unavailable = "unavailable",
        Forbidden = "forbidden",
        NotFound = "not_found",
        Invalid = "invalid",
        TooLarge = "too_large",
        Unsupported = "unsupported",
        StaleVersion = "stale_version",
        /// (C-1233) Pasted presence credentials: the account has administrator rights.
        AccountTooPowerful = "account_too_powerful",
        /// (C-1233) The account is not in the integration's team.
        AccountNotInTeam = "account_not_in_team",
        /// (C-1233) The account is the integration's shared bot.
        BotInUse = "bot_in_use",
    }
}
open_vocab! {
    pub enum SpaceKind {
        Dm = "dm", GroupDm = "group_dm", Channel = "channel", Private = "private",
    }
}
open_vocab! {
    pub enum AuthorKind { Person = "person", Bot = "bot" }
}
open_vocab! {
    pub enum MentionKind {
        User = "user", Bot = "bot", Space = "space", Broadcast = "broadcast",
    }
}
open_vocab! {
    pub enum PresenceRemovedReason {
        Uninstalled = "uninstalled", TokenRevoked = "token_revoked", Deleted = "deleted",
        // (C-1233) A pasted account that is no longer one an agent may have. The presence
        // needs attention.
        AccountTooPowerful = "account_too_powerful", AccountNotInTeam = "account_not_in_team",
    }
}
open_vocab! {
    pub enum PresenceMode { Dedicated = "dedicated", Shared = "shared" }
}
open_vocab! {
    pub enum ListenMode { Mentions = "mentions", All = "all" }
}

// ------------------------------------------------------------ manifest

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ManifestPackage {
    pub id: String,
    pub version: String,
    pub contract: u32,
    pub publisher: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ManifestAbout {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_png_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_guide_md: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ManifestLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_max_chars: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes_per_space_per_minute: Option<u32>,
}

/// Connector manifest (13 §3). `capabilities` is an open vocabulary: a name
/// maps to `true`/`false` or an object (`files`); unknown names are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConnectorManifest {
    pub package: ManifestPackage,
    pub about: ManifestAbout,
    #[serde(default)]
    pub capabilities: BTreeMap<String, Value>,
    #[serde(default)]
    pub integration_setup: Value,
    #[serde(default)]
    pub presence_setup: Value,
    #[serde(default)]
    pub limits: ManifestLimits,
    #[serde(default)]
    pub public_callbacks: Vec<String>,
    /// (P4-MCON, 13 §3) Connector-level settings an instance admin fills in when adding a
    /// managed connector. Absent = no instance settings (and the key is not serialized, so the
    /// digest of an older manifest is unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_setup: Option<InstanceSetup>,
    /// (C-1190) The address of the connector's `doorbell` callback. Only a managed connector of
    /// a built-in type may declare it. Absent = no doorbell (and the key is not serialized).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doorbell: Option<ManifestDoorbell>,
}

/// (C-1190) `doorbell`: the callback's path under the connector's public address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ManifestDoorbell {
    /// Starts with `/`; holds `{integration_id}` once and, for `secret_in: "path"`,
    /// `{secret}` once.
    pub path: String,
    pub secret_in: DoorbellSecretIn,
}

/// (C-1190) Where the platform presents the doorbell secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DoorbellSecretIn {
    Header,
    Path,
}

/// `instance_setup`: the integration form-field schema (09 §3.4) plus the field types `url`,
/// `number` and `generated_secret`, and an optional `default`. Fields stay raw JSON on the wire;
/// the API validates them (`services/aurora-api` `domains/connectors/setup.rs`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InstanceSetup {
    #[serde(default)]
    pub fields: Vec<Value>,
}

impl ConnectorManifest {
    /// Names of capabilities that are enabled (`true` or an object).
    pub fn enabled_capabilities(&self) -> Vec<&str> {
        self.capabilities
            .iter()
            .filter(|(_, v)| v.as_bool().unwrap_or_else(|| v.is_object()))
            .map(|(k, _)| k.as_str())
            .collect()
    }

    /// (C-1182) `dm`: absent = `true`. `false`: no private channel to a person.
    pub fn has_dm(&self) -> bool {
        self.capabilities.get("dm").and_then(Value::as_bool) != Some(false)
    }

    /// (C-1182) `open_spaces`: anyone on the platform can write where the agent is tagged.
    pub fn open_spaces(&self) -> bool {
        self.capabilities
            .get("open_spaces")
            .and_then(Value::as_bool)
            == Some(true)
    }

    /// (C-1180) The `item.addressed` reasons the connector may send (absent = none).
    pub fn addressed_reasons(&self) -> Vec<String> {
        self.capabilities
            .get("addressed")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// (C-1185) The app connection backing a dedicated presence, when the manifest names one.
    /// `Err` when the key is present and not the complete shape.
    pub fn presence_connection(&self) -> Result<Option<PresenceConnection>, serde_json::Error> {
        match self.presence_setup.pointer("/dedicated/connection") {
            None | Some(Value::Null) => Ok(None),
            Some(v) => serde_json::from_value(v.clone()).map(Some),
        }
    }
}

/// (C-1185) `presence_setup.dedicated.connection`: the app, its `fields` connect method, the
/// credential field that holds the token and the connection metadata key naming the account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresenceConnection {
    pub app_id: String,
    pub method_id: String,
    pub credential_field: String,
    pub account_metadata: String,
}

impl Validate for ConnectorManifest {
    fn validate(&self) -> Result<(), ValidationError> {
        check_chars("package.id", &self.package.id, 64)?;
        if self.package.id.is_empty() {
            return Err(ValidationError::Invalid {
                field: "package.id",
                reason: "empty",
            });
        }
        if self.package.contract != 1 {
            return Err(ValidationError::Invalid {
                field: "package.contract",
                reason: "unsupported contract",
            });
        }
        check_chars("package.version", &self.package.version, 64)?;
        check_chars("about.name", &self.about.name, 120)?;
        check_max("capabilities", self.capabilities.len(), 64)?;
        check_max("public_callbacks", self.public_callbacks.len(), 16)?;
        if let Some(s) = &self.instance_setup {
            check_max("instance_setup.fields", s.fields.len(), 32)?;
        }
        Ok(())
    }
}

// ------------------------------------------------------------ register

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterRequest {
    pub manifest: ConnectorManifest,
    /// Detached signature over sha256 of the canonical manifest JSON.
    pub signature: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replica_hint: Option<String>,
}

impl Validate for RegisterRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        self.manifest.validate()?;
        check_chars("signature", &self.signature, 4096)?;
        check_chars("version", &self.version, 64)?;
        if let Some(h) = &self.replica_hint {
            check_chars("replica_hint", h, 128)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PollConfig {
    pub config_secs: u32,
    pub ops_wait_secs: u32,
}

impl Default for PollConfig {
    fn default() -> Self {
        Self {
            config_secs: DEFAULT_CONFIG_SECS,
            ops_wait_secs: MAX_WAIT_SECS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterResponse {
    pub connector_id: String,
    pub replica_id: Uuid,
    pub status: ConnectorStatus,
    pub poll: PollConfig,
}

// -------------------------------------------------------------- config

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SharedBot {
    pub platform_user_ref: String,
    pub handle: String,
    pub display_name: String,
}

/// (C-1221) Who an integration belongs to. Informational: a connector does the same for both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationScope {
    /// One organization's.
    Org,
    /// Connected by an instance administrator for several organizations.
    Instance,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Integration {
    pub id: Uuid,
    /// The nil UUID for an instance integration. It authorizes nothing: a connector must not
    /// use it for anything.
    pub org_id: Uuid,
    /// (C-1221) `instance` for an instance integration; absent means `org`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<IntegrationScope>,
    pub tenant_ref: String,
    pub tenant_label: String,
    #[serde(default)]
    pub config: Value,
    /// Decrypted platform credentials (never log).
    #[serde(default)]
    pub credentials: Value,
    #[serde(default)]
    pub credentials_version: u64,
    #[serde(default)]
    pub shared_bot: Option<SharedBot>,
    pub status: String,
}

impl std::fmt::Debug for Integration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Integration")
            .field("id", &self.id)
            .field("tenant_ref", &self.tenant_ref)
            .field("credentials", &"[redacted]")
            .field("credentials_version", &self.credentials_version)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Presence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Presence")
            .field("id", &self.id)
            .field("integration_id", &self.integration_id)
            .field("mode", &self.mode)
            .field("credentials", &"[redacted]")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentRef {
    pub id: Uuid,
    pub handle: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Presence {
    pub id: Uuid,
    pub integration_id: Uuid,
    pub mode: PresenceMode,
    pub agent: AgentRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_user_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials_version: Option<u64>,
    pub status: String,
    /// (phase 6, C-1185) Why `status` is `needs_attention` (`connection_unavailable`: the
    /// connection behind it may not be used, so no credentials are served).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_reason: Option<String>,
    /// (phase 6, C-1185) Set for a presence backed by an app connection: then `credentials` is
    /// `{ "token" }` opened from that connection and `credentials_version` is the connection's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<Uuid>,
    /// (phase 6, C-1185) The presence's non-secret setup fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Value>,
    /// (phase 6, C-1180) When the presence was attached: its creation, or its last re-attach
    /// (RFC 3339). A tracker connector sends no tag made before it. Absent from an older core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached_at: Option<String>,
    /// (C-1233) `pasted` for an account whose token a person pasted: the connector checks that
    /// it is still one an agent may have. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<PresenceOrigin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Binding {
    pub integration_id: Uuid,
    pub space_ref: String,
    pub agent_id: Uuid,
    pub listen: ListenMode,
    #[serde(default)]
    pub followups_need_mention: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigResponse {
    pub etag: String,
    pub lease_secs: u32,
    #[serde(default)]
    pub integrations: Vec<Integration>,
    #[serde(default)]
    pub presences: Vec<Presence>,
    #[serde(default)]
    pub space_bindings: Vec<Binding>,
}

// -------------------------------------------------------------- events

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InboundEvent {
    /// The platform's own id (or deterministic hash); the core dedupes on `(connector, event_id)`.
    pub event_id: String,
    pub integration_id: Uuid,
    pub kind: EventKind,
    /// RFC 3339; informational only.
    pub occurred_at: String,
    pub payload: Value,
}

impl Validate for InboundEvent {
    fn validate(&self) -> Result<(), ValidationError> {
        check_chars("event_id", &self.event_id, MAX_ID_CHARS)?;
        if self.event_id.is_empty() {
            return Err(ValidationError::Invalid {
                field: "event_id",
                reason: "empty",
            });
        }
        check_chars("occurred_at", &self.occurred_at, 64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsRequest {
    pub events: Vec<InboundEvent>,
}

impl Validate for EventsRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        check_max("events", self.events.len(), MAX_EVENTS_PER_BATCH)?;
        self.events.iter().try_for_each(Validate::validate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RejectedEvent {
    pub event_id: String,
    pub code: ErrorCode,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsResponse {
    #[serde(default)]
    pub accepted: Vec<String>,
    #[serde(default)]
    pub duplicates: Vec<String>,
    #[serde(default)]
    pub rejected: Vec<RejectedEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Space {
    #[serde(rename = "ref")]
    pub reference: String,
    pub kind: SpaceKind,
    #[serde(default)]
    pub label: String,
    /// (phase 6, C-1226) The platform's own count of the space's members. Absent when the
    /// connector does not know it: on a chat platform the core then treats the space as closed
    /// (`13 §5.15`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Author {
    #[serde(rename = "ref")]
    pub reference: String,
    pub kind: AuthorKind,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_verified: Option<bool>,
    /// (phase 6, C-1183) The author's platform username with its sigil (`@ann`); the
    /// SSO-username link reads it. A connector that sends none links nobody that way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

open_vocab! {
    /// (C-1235) What a line or file comment points into.
    pub enum PositionKind { Text = "text", Image = "image", File = "file" }
}

/// (C-1235) Max entries of [`Location::ids`].
pub const MAX_LOCATION_IDS: usize = 16;

/// (C-1235) Where on the platform a tag was made, so the agent can be told. Every value is
/// untrusted platform data. All of it is optional: a connector fills what it knows or can read
/// with the presence's own token. A location that does not parse is dropped, never the event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Location {
    /// Permalink to the tagging message, or to the item when there is no message. `https`, on
    /// the integration's server, or the core drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The project or channel the message is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<LocationContainer>,
    /// The issue, merge request, commit or other item the message is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<LocationItem>,
    /// The platform's discussion or thread the message is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discussion_ref: Option<String>,
    /// `true`: the message answers an earlier one; `false`: it starts the discussion or thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<bool>,
    /// Set only when fewer people than the item's readers may read the message: who may, in
    /// the platform's words (`internal note`, `restricted to role Developers`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    /// The file and line a code comment is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<CodePosition>,
    /// The identifiers the platform's API takes, under the names its tools use
    /// (`project_id`, `merge_request_iid`, `discussion_id`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<LocationId>,
}

/// (C-1235) A project or a channel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LocationContainer {
    /// The key, path or URL name (`group/project`, `OPS`, `town-square`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The team or group the container belongs to, where the platform has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
}

/// (C-1235) The item a message is about.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LocationItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ItemKind>,
    /// The platform's own name for the item's type (`Bug`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    /// The number people use (`!12`, `#7`, `OPS-123`, a commit sha).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `https`, on the integration's server, or the core drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    /// The newest commit of a change request, when the message was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
}

/// (C-1235) One line of a diff: its number in the old file, in the new file, or both. `old`
/// only: a removed line; `new` only: an added line; both: an unchanged one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinePoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<u32>,
}

/// (C-1235) Where in a diff a code comment is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodePosition {
    /// `text` (a line or lines), `image`, or `file` (the whole file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<PositionKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_path: Option<String>,
    /// The commented line; the last one of a range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<LinePoint>,
    /// The first line of a comment on several lines (the last one is `line`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_line: Option<LinePoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    /// `true`: the comment is on an earlier version of the diff than the newest one. Absent
    /// when the platform does not tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outdated: Option<bool>,
    /// (C-1240) The code changes the comment proposes, in the order they are in the comment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<CodeSuggestion>,
}

open_vocab! {
    /// (C-1240) Whether a proposed change can still be applied, as the platform states it. A
    /// connector leaves the state out when the platform does not say.
    pub enum SuggestionState { Open = "open", Applied = "applied", Outdated = "outdated" }
}

/// (C-1240) A change a comment proposes to the lines it is on: the lines are replaced by `text`.
/// `text` is untrusted data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeSuggestion {
    /// The platform's id for it, under which its tools take it (apply).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The first and last line, of the file as it is after the change under review, that the
    /// proposal replaces. Absent when the platform does not state them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_line: Option<u32>,
    /// The lines of the commented line that the header of the proposal asks to replace above
    /// and below it, when the platform did not state the lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_above: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_below: Option<u32>,
    /// The proposed replacement (empty: the lines are deleted).
    #[serde(default)]
    pub text: String,
    /// Absent: the platform does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<SuggestionState>,
    /// `true`: the platform did not report this proposal; the connector read it from the
    /// comment's text, so it may be less than the platform understands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_text: Option<bool>,
}

/// (C-1235) One identifier a platform tool takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LocationId {
    pub name: String,
    pub value: String,
}

/// An optional typed field that is absent, rather than an error, when it does not parse.
fn lenient<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let v = Option::<Value>::deserialize(d)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

/// (C-1180) The item of an `item.addressed` event. Untrusted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Item {
    #[serde(rename = "ref")]
    pub reference: String,
    pub kind: ItemKind,
    pub title: String,
    /// `https`, on the integration's server.
    pub url: String,
}

/// (C-1180) Payload of `item.addressed`: a person tagged the agent's account without writing a
/// message. The actor is the speaker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ItemAddressed {
    pub space: Space,
    pub thread_ref: String,
    pub item: Item,
    pub actor: Author,
    pub reason: AddressReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_ref: Option<String>,
    pub addressed_bot_ref: String,
    /// (C-1235) Where the tag was made. Absent from an older connector.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub location: Option<Location>,
}

impl Validate for ItemAddressed {
    fn validate(&self) -> Result<(), ValidationError> {
        let required = |field, v: &str, max| {
            if v.is_empty() {
                Err(ValidationError::Invalid {
                    field,
                    reason: "empty",
                })
            } else {
                check_chars(field, v, max)
            }
        };
        required("thread_ref", &self.thread_ref, MAX_ID_CHARS)?;
        required("item.ref", &self.item.reference, MAX_ID_CHARS)?;
        required("item.title", &self.item.title, MAX_ITEM_TITLE_CHARS)?;
        required("item.url", &self.item.url, MAX_URL_CHARS)?;
        required("space.ref", &self.space.reference, MAX_ID_CHARS)?;
        required("actor.ref", &self.actor.reference, MAX_ID_CHARS)?;
        required("addressed_bot_ref", &self.addressed_bot_ref, MAX_ID_CHARS)?;
        if !self.item.url.starts_with("https://") {
            return Err(ValidationError::Invalid {
                field: "item.url",
                reason: "must be https",
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Mention {
    pub kind: MentionKind,
    #[serde(rename = "ref")]
    pub reference: String,
    /// (C-1146) The mention as the platform writes it, sigil included (`@jdoe`, `~town-square`).
    /// Must match `^[@~#][A-Za-z0-9][A-Za-z0-9._-]{0,63}$`; the core ignores one that does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// (C-1146) Display name of the person, bot or space; untrusted, sanitized by the core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileRef {
    #[serde(rename = "ref")]
    pub reference: String,
    pub name: String,
    pub size: u64,
    pub content_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessagePosted {
    pub space: Space,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ref: Option<String>,
    pub message_ref: String,
    pub author: Author,
    /// Neutral markup; untrusted.
    pub text: String,
    #[serde(default)]
    pub mentions: Vec<Mention>,
    #[serde(default)]
    pub bot_mentioned: bool,
    #[serde(default)]
    pub addressed_bot_ref: String,
    #[serde(default)]
    pub files: Vec<FileRef>,
    /// (C-1235) Where the message was written. Absent from an older connector.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub location: Option<Location>,
}

/// Payload of `message.edited` / `message.deleted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageChanged {
    pub space_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ref: Option<String>,
    pub message_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Payload of `bot.added` / `bot.removed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotMembership {
    pub space: Space,
    pub bot_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionInvoked {
    /// Opaque action token; never interpreted by the connector.
    pub token: String,
    pub clicker_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommandInvoked {
    pub name: String,
    #[serde(default)]
    pub args: String,
    pub space: Space,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ref: Option<String>,
    pub user_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresenceRemoved {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_id: Option<Uuid>,
    pub bot_ref: String,
    pub reason: PresenceRemovedReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReactionAdded {
    pub space_ref: String,
    pub message_ref: String,
    pub user_ref: String,
    pub emoji: String,
}

/// A typed event payload.
#[derive(Debug, Clone, PartialEq)]
pub enum EventPayload {
    MessagePosted(MessagePosted),
    MessageEdited(MessageChanged),
    MessageDeleted(MessageChanged),
    BotAdded(BotMembership),
    BotRemoved(BotMembership),
    ActionInvoked(ActionInvoked),
    CommandInvoked(CommandInvoked),
    PresenceRemoved(PresenceRemoved),
    ReactionAdded(ReactionAdded),
    ItemAddressed(ItemAddressed),
    /// Kind not known to this build; log and skip.
    Other,
}

impl InboundEvent {
    /// Builds an event from a typed payload.
    pub fn new<T: Serialize>(
        event_id: impl Into<String>,
        integration_id: Uuid,
        kind: EventKind,
        occurred_at: impl Into<String>,
        payload: &T,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            event_id: event_id.into(),
            integration_id,
            kind,
            occurred_at: occurred_at.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Deserializes the payload according to `kind`.
    pub fn parse(&self) -> Result<EventPayload, serde_json::Error> {
        let p = self.payload.clone();
        Ok(match self.kind {
            EventKind::MessagePosted => EventPayload::MessagePosted(serde_json::from_value(p)?),
            EventKind::MessageEdited => EventPayload::MessageEdited(serde_json::from_value(p)?),
            EventKind::MessageDeleted => EventPayload::MessageDeleted(serde_json::from_value(p)?),
            EventKind::BotAdded => EventPayload::BotAdded(serde_json::from_value(p)?),
            EventKind::BotRemoved => EventPayload::BotRemoved(serde_json::from_value(p)?),
            EventKind::ActionInvoked => EventPayload::ActionInvoked(serde_json::from_value(p)?),
            EventKind::CommandInvoked => EventPayload::CommandInvoked(serde_json::from_value(p)?),
            EventKind::PresenceRemoved => EventPayload::PresenceRemoved(serde_json::from_value(p)?),
            EventKind::ReactionAdded => EventPayload::ReactionAdded(serde_json::from_value(p)?),
            EventKind::ItemAddressed => EventPayload::ItemAddressed(serde_json::from_value(p)?),
            EventKind::Other(_) => EventPayload::Other,
        })
    }
}

// ----------------------------------------------------------------- ops

#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Operation {
    pub op_id: Uuid,
    pub kind: OpKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_id: Option<Uuid>,
    #[serde(default = "one")]
    pub attempt: u32,
    #[serde(default)]
    pub maybe_sent: bool,
    #[serde(default)]
    pub payload: Value,
    /// Decrypted credentials of a self-contained `presence.deprovision` op (RFE-024, C-360):
    /// present only on that kind, only when the op carries a sealed copy. Never log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<Value>,
    /// (phase 5, P4-UTOK, C-854, C-857, SEC-112) A person's platform token, opened at claim for
    /// this one operation: present only on a `user_token.verify` and on a `message.post` whose
    /// `sender` is a `user_token`. The connector uses it for that call alone and never stores or
    /// logs it. Never log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_credential: Option<String>,
}

impl std::fmt::Debug for Operation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Operation")
            .field("op_id", &self.op_id)
            .field("kind", &self.kind)
            .field("integration_id", &self.integration_id)
            .field("presence_id", &self.presence_id)
            .field("attempt", &self.attempt)
            .field("maybe_sent", &self.maybe_sent)
            .field(
                "credentials",
                &self.credentials.as_ref().map(|_| "[redacted]"),
            )
            .field(
                "user_credential",
                &self.user_credential.as_ref().map(|_| "[redacted]"),
            )
            .finish_non_exhaustive()
    }
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClaimRequest {
    pub max: u32,
    pub wait_secs: u32,
}

impl Validate for ClaimRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.max == 0 {
            return Err(ValidationError::Invalid {
                field: "max",
                reason: "must be at least 1",
            });
        }
        check_max("max", self.max as usize, MAX_CLAIM as usize)?;
        check_max("wait_secs", self.wait_secs as usize, MAX_WAIT_SECS as usize)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClaimResponse {
    #[serde(default)]
    pub ops: Vec<Operation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u32>,
}

impl OpError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retry_after_secs: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpResult {
    pub op_id: Uuid,
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<OpError>,
}

impl OpResult {
    pub fn ok(op_id: Uuid, data: Value) -> Self {
        Self {
            op_id,
            outcome: Outcome::Ok,
            data: Some(data),
            error: None,
        }
    }

    pub fn err(op_id: Uuid, error: OpError) -> Self {
        Self {
            op_id,
            outcome: Outcome::Error,
            data: None,
            error: Some(error),
        }
    }
}

impl Validate for OpResult {
    fn validate(&self) -> Result<(), ValidationError> {
        match (self.outcome, &self.error) {
            (Outcome::Error, None) => Err(ValidationError::Invalid {
                field: "error",
                reason: "required when outcome is error",
            }),
            (Outcome::Ok, Some(_)) => Err(ValidationError::Invalid {
                field: "error",
                reason: "forbidden when outcome is ok",
            }),
            (_, Some(e)) => check_chars("error.message", &e.message, MAX_MESSAGE_CHARS),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResultsRequest {
    pub results: Vec<OpResult>,
}

impl Validate for ResultsRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        check_max("results", self.results.len(), MAX_RESULTS_PER_BATCH)?;
        self.results.iter().try_for_each(Validate::validate)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OkResponse {
    pub ok: bool,
}

// ----------------------------------------------- credentials / link / files

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CredentialTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_id: Option<Uuid>,
    /// (phase 6, C-1186) The app connection a presence of this connector points at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CredentialsRequest {
    pub target: CredentialTarget,
    pub expected_version: u64,
    pub credentials: Value,
    /// (phase 6, C-1186) With a `connection_id` target: when the new token expires (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

impl Validate for CredentialsRequest {
    fn validate(&self) -> Result<(), ValidationError> {
        let t = &self.target;
        let set = [
            t.integration_id.is_some(),
            t.presence_id.is_some(),
            t.connection_id.is_some(),
        ];
        if set.iter().filter(|x| **x).count() != 1 {
            return Err(ValidationError::Invalid {
                field: "target",
                reason: "exactly one of integration_id, presence_id, connection_id",
            });
        }
        if self.expires_at.is_some() && t.connection_id.is_none() {
            return Err(ValidationError::Invalid {
                field: "expires_at",
                reason: "only with a connection_id target",
            });
        }
        if let Some(e) = &self.expires_at {
            check_chars("expires_at", e, 64)?;
        }
        Ok(())
    }
}

// ------------------------------------------------------------ presence report

/// (phase 6, C-1187) `POST /v1/connector/presence-report`: what a connector learned about a
/// presence's token and its polling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresenceReport {
    pub presence_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<TokenReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll: Option<PollReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TokenReport {
    /// RFC 3339; `null` when the token never expires or the platform cannot say.
    pub expires_at: Option<String>,
    pub renewal: TokenRenewal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<TokenRenewalReason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PollReport {
    pub state: PollState,
    pub interval_secs: u32,
}

impl Validate for PresenceReport {
    fn validate(&self) -> Result<(), ValidationError> {
        let unknown = |field| ValidationError::Invalid {
            field,
            reason: "unknown value",
        };
        if let Some(t) = &self.token {
            if matches!(t.renewal, TokenRenewal::Other(_)) {
                return Err(unknown("token.renewal"));
            }
            if matches!(t.reason, Some(TokenRenewalReason::Other(_))) {
                return Err(unknown("token.reason"));
            }
            if let Some(e) = &t.expires_at {
                check_chars("token.expires_at", e, 64)?;
            }
        }
        if let Some(p) = &self.poll
            && matches!(p.state, PollState::Other(_))
        {
            return Err(unknown("poll.state"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CredentialsResponse {
    pub version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkStartRequest {
    pub integration_id: Uuid,
    pub platform_user_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkStartResponse {
    pub url: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FilePutResponse {
    pub attachment_id: Uuid,
}

/// Error body shape returned by the core on 4xx/5xx (`code` open vocabulary).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorBody {
    pub code: Code,
    #[serde(default)]
    pub message: String,
}

// -------------------------------------------------- operation payloads

/// `"shared"` marker of [`Sender::Shared`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SharedTag {
    #[serde(rename = "shared")]
    Shared,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Sender {
    Shared(SharedTag),
    Presence {
        presence_id: Uuid,
    },
    /// (phase 5, P4-UTOK, C-857) Post as a person: the `user_tokens` id. Only a `message.post`
    /// carries it; the claim delivers the person's token as `Operation.user_credential`.
    UserToken {
        user_token: Uuid,
    },
}

impl Sender {
    pub fn shared() -> Self {
        Sender::Shared(SharedTag::Shared)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Target {
    Space {
        space_ref: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_ref: Option<String>,
    },
    User {
        user_ref: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutFile {
    pub attachment_id: Uuid,
    pub name: String,
    pub download_url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MessagePostOp {
    pub target: Target,
    pub sender: Sender,
    /// `aurora_channels::Content` as JSON.
    pub content: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<OutFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ephemeral_to: Option<String>,
    pub op_marker: String,
    /// (P4-UTOK, C-857, C-851) With `sender.user_token`: the names the connector puts in the
    /// post's footer, added at send time and never part of what the owner approved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_footer: Option<UserFooter>,
    /// (phase 6, C-1181) Set by the core on a turn's answer, failure line and frozen line: the
    /// message that started the turn, in the same thread. A connector refuses one outside
    /// `target.thread_ref` with `invalid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// (phase 6, C-1181) Whom a connector without reply threads mentions first when it cannot
    /// reply inside a discussion (set with `reply_to` in a group thread).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention_speaker: Option<MentionSpeaker>,
    /// (C-1282) This post is a turn's seen-receipt placeholder. A connector that can show the
    /// work another way may do that instead of posting, and then answers
    /// `MessagePostResult { message_ref: "", shown_as: Some("status") }`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub receipt: bool,
}

/// (C-1181) The platform handle (with sigil) of the person a reply is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MentionSpeaker {
    pub handle: String,
}

/// Who a post made with a person's token is credited to in its footer (C-851).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserFooter {
    pub agent_name: String,
    pub owner_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessagePostResult {
    pub message_ref: String,
    #[serde(default)]
    pub thread_ref: String,
    /// (C-1282) Set when a `receipt` post was shown another way and no message was made (the
    /// only value: `"status"`). An empty `message_ref` is allowed only with this, and only for
    /// a `receipt` post.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown_as: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MessageUpdateOp {
    pub space_ref: String,
    pub message_ref: String,
    pub sender: Sender,
    pub content: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageDeleteOp {
    pub space_ref: String,
    pub message_ref: String,
    pub sender: Sender,
}

/// `reaction.add` / `reaction.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReactionOp {
    pub space_ref: String,
    pub message_ref: String,
    pub sender: Sender,
    pub emoji: String,
}

/// `status.set` / `status.clear`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StatusOp {
    pub space_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ref: Option<String>,
    pub sender: Sender,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileFetchOp {
    pub file_ref: String,
    pub max_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileFetchResult {
    pub upload_url_used: bool,
    pub attachment_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserLookupOp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlatformUser {
    #[serde(rename = "ref")]
    pub reference: String,
    pub display_name: String,
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default)]
    pub email_verified: bool,
    #[serde(default)]
    pub is_bot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UsersResult {
    pub users: Vec<PlatformUser>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpacesListOp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpacesResult {
    pub spaces: Vec<Space>,
}

/// (phase 6, C-1226) `space.info`: one space the integration's bot is in. Correlated; every
/// connector of a platform without `open_spaces` implements it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpaceInfoOp {
    pub space_ref: String,
    /// (C-1233) The dedicated presence whose own post the question is for: without an admin
    /// token the connector may then ask with that presence's token. In the payload, not on the
    /// op, so that a rejected shared token is never taken for this presence's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpaceInfoResult {
    pub space: Space,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpaceMembersOp {
    pub space_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryReadOp {
    pub space_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ref: Option<String>,
    pub limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// (phase 6, C-1181) Only messages after this one in the same thread, oldest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryMessage {
    pub message_ref: String,
    pub author: Author,
    pub text: String,
    pub at: String,
    /// (C-1235) The discussion within the thread, named only where it tells messages apart: a
    /// discussion with replies, or one on a line of code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discussion_ref: Option<String>,
    /// (C-1235) `true`: an answer within `discussion_ref`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<bool>,
    /// (C-1235) The file and line the message's discussion is on.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub code: Option<CodePosition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryResult {
    pub messages: Vec<HistoryMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProvisionAgent {
    pub handle: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresenceProvisionOp {
    pub agent: ProvisionAgent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PresenceProvisionResult {
    pub platform_user_ref: String,
    pub handle: String,
    pub credentials: Value,
}

/// `presence.deprovision` (RFE-024, C-361): everything the connector needs to remove the
/// presence after the rows and secrets are gone; the credentials arrive in
/// `Operation.credentials`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresenceDeprovisionOp {
    pub presence_id: Uuid,
    pub reason: DeprovisionReason,
    pub platform_user_ref: String,
    #[serde(default)]
    pub handle: Option<String>,
    pub tenant_ref: String,
    pub tenant_label: String,
    /// The integration's non-secret setup fields (e.g. a server URL).
    #[serde(default)]
    pub config: Value,
    /// (C-1233) Whose account it is; absent means `created`. For `pasted` the connector does
    /// nothing on the platform and the op carries no credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<PresenceOrigin>,
}

/// (C-1233) How a dedicated presence got its account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PresenceOrigin {
    /// Aurora had the connector create it.
    Created,
    /// A person pasted the credential of an account that already existed: not Aurora's to
    /// disable, rename or re-icon.
    Pasted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeprovisionReason {
    Detached,
    AgentDeleted,
    WorkspaceDeleted,
    OrgDeleted,
}

impl DeprovisionReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Detached => "detached",
            Self::AgentDeleted => "agent_deleted",
            Self::WorkspaceDeleted => "workspace_deleted",
            Self::OrgDeleted => "org_deleted",
        }
    }
}

/// `presence.rename` / `presence.set_icon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresenceChangeOp {
    pub presence_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CredentialsValidateOp {
    #[serde(default)]
    pub config: Value,
    pub credentials: Value,
    /// (FIX-127, C-710) `"probe"`: validate what can be, change nothing on the platform and
    /// return `choices`/`warnings`; absent = the full validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// (FIX-321, probe mode) per field a text to search that field's choices for. Sent when
    /// the field's choices were cut ([`CredentialsValidateResult::choices_truncated`]); a
    /// connector that does not search ignores it and answers its usual choices.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub choices_query: BTreeMap<String, String>,
}

impl CredentialsValidateOp {
    /// The only defined mode string.
    pub const PROBE: &'static str = "probe";

    pub fn is_probe(&self) -> bool {
        self.mode.as_deref() == Some(Self::PROBE)
    }
}

/// One option of a field that declares `choices: "from_validate"` (C-710).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ValidateChoice {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CredentialsValidateResult {
    /// Empty in probe mode.
    #[serde(default)]
    pub tenant_ref: String,
    /// In probe mode: what could be named without the unset field, else empty.
    #[serde(default)]
    pub tenant_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_bot: Option<SharedBot>,
    /// May only narrow the manifest's capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<BTreeMap<String, Value>>,
    /// (C-710, probe mode) per field choices.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub choices: BTreeMap<String, Vec<ValidateChoice>>,
    /// (FIX-321, probe mode) `true` for a field whose `choices` are not all of them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub choices_truncated: BTreeMap<String, bool>,
    /// (C-710, probe mode) user-readable notes, never a credential.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// (phase 6, C-1185) For a presence token (`credentials: { token }`): the account it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<ValidatedPresence>,
    /// (C-1233) For pasted presence fields (the op names a `presence_id`): the account they
    /// belong to. Required then; the core refuses a result without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_identity: Option<PresenceIdentity>,
}

/// (C-1233) The platform account pasted presence fields belong to. Never carries a credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresenceIdentity {
    pub platform_user_ref: String,
    /// The account's username.
    pub handle: String,
    /// Whether the platform calls it a bot account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    /// Where the platform authenticates it, in the platform's own words (e.g. `saml`, `ldap`);
    /// absent or empty = the platform's own accounts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_service: Option<String>,
}

/// (C-1185) The platform account a presence token belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ValidatedPresence {
    pub platform_user_ref: String,
    pub handle: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_expires_at: Option<String>,
}

/// `user_token.verify` (P4-UTOK, C-854): the token itself arrives in `Operation.user_credential`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UserTokenVerifyOp {
    /// The integration's non-secret setup fields (e.g. a server URL).
    #[serde(default)]
    pub config: Value,
}

/// The platform user a verified token belongs to (C-854).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserTokenVerifyResult {
    pub platform_user_ref: String,
    pub handle: String,
}

/// A typed operation payload.
#[derive(Debug, Clone, PartialEq)]
pub enum OpPayload {
    UserTokenVerify(UserTokenVerifyOp),
    MessagePost(MessagePostOp),
    MessageUpdate(MessageUpdateOp),
    MessageDelete(MessageDeleteOp),
    ReactionAdd(ReactionOp),
    ReactionRemove(ReactionOp),
    StatusSet(StatusOp),
    StatusClear(StatusOp),
    FileFetch(FileFetchOp),
    UserLookup(UserLookupOp),
    SpacesList(SpacesListOp),
    SpaceMembers(SpaceMembersOp),
    SpaceInfo(SpaceInfoOp),
    HistoryRead(HistoryReadOp),
    PresenceProvision(PresenceProvisionOp),
    PresenceDeprovision(PresenceDeprovisionOp),
    PresenceRename(PresenceChangeOp),
    PresenceSetIcon(PresenceChangeOp),
    CredentialsValidate(CredentialsValidateOp),
    /// Kind not known to this build; answer `unsupported`.
    Other,
}

impl Operation {
    /// Deserializes the payload according to `kind`.
    pub fn parse(&self) -> Result<OpPayload, serde_json::Error> {
        let p = self.payload.clone();
        Ok(match self.kind {
            OpKind::MessagePost => OpPayload::MessagePost(serde_json::from_value(p)?),
            OpKind::MessageUpdate => OpPayload::MessageUpdate(serde_json::from_value(p)?),
            OpKind::MessageDelete => OpPayload::MessageDelete(serde_json::from_value(p)?),
            OpKind::ReactionAdd => OpPayload::ReactionAdd(serde_json::from_value(p)?),
            OpKind::ReactionRemove => OpPayload::ReactionRemove(serde_json::from_value(p)?),
            OpKind::StatusSet => OpPayload::StatusSet(serde_json::from_value(p)?),
            OpKind::StatusClear => OpPayload::StatusClear(serde_json::from_value(p)?),
            OpKind::FileFetch => OpPayload::FileFetch(serde_json::from_value(p)?),
            OpKind::UserLookup => OpPayload::UserLookup(serde_json::from_value(p)?),
            OpKind::SpacesList => OpPayload::SpacesList(serde_json::from_value(p)?),
            OpKind::SpaceMembers => OpPayload::SpaceMembers(serde_json::from_value(p)?),
            OpKind::SpaceInfo => OpPayload::SpaceInfo(serde_json::from_value(p)?),
            OpKind::HistoryRead => {
                let h: HistoryReadOp = serde_json::from_value(p)?;
                OpPayload::HistoryRead(h)
            }
            OpKind::PresenceProvision => OpPayload::PresenceProvision(serde_json::from_value(p)?),
            OpKind::PresenceDeprovision => {
                OpPayload::PresenceDeprovision(serde_json::from_value(p)?)
            }
            OpKind::PresenceRename => OpPayload::PresenceRename(serde_json::from_value(p)?),
            OpKind::PresenceSetIcon => OpPayload::PresenceSetIcon(serde_json::from_value(p)?),
            OpKind::CredentialsValidate => {
                OpPayload::CredentialsValidate(serde_json::from_value(p)?)
            }
            OpKind::UserTokenVerify => OpPayload::UserTokenVerify(serde_json::from_value(p)?),
            OpKind::Other(_) => OpPayload::Other,
        })
    }
}

impl Validate for HistoryReadOp {
    fn validate(&self) -> Result<(), ValidationError> {
        check_max("limit", self.limit as usize, MAX_HISTORY_LIMIT as usize)
    }
}

impl Validate for EventsResponse {
    fn validate(&self) -> Result<(), ValidationError> {
        check_max(
            "accepted+duplicates+rejected",
            self.accepted.len() + self.duplicates.len() + self.rejected.len(),
            MAX_EVENTS_PER_BATCH,
        )
    }
}
