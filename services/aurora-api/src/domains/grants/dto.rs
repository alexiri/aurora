use aurora_db::repo::grants::{ConnectionGrantRow, SecretGrantRow};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Serialize, ToSchema)]
pub struct SecretGrant {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub secret_id: Uuid,
    pub created_at: DateTime<Utc>,
}

impl From<SecretGrantRow> for SecretGrant {
    fn from(r: SecretGrantRow) -> Self {
        Self {
            id: r.id,
            agent_id: r.agent_id,
            secret_id: r.secret_id,
            created_at: r.created_at,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GrantMode {
    Full,
    Custom,
    /// (P6-GL2-4A, C-1260) A role of the app and the Ask before changes choice.
    Role,
}

impl GrantMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Custom => "custom",
            Self::Role => "role",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s {
            "full" => Self::Full,
            "role" => Self::Role,
            _ => Self::Custom,
        }
    }
}

/// The role a role grant names, in the active version's words.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct GrantRole {
    pub id: String,
    pub name: String,
    pub description: String,
}

/// What a role grant compiles to now: the tools it allows and the ones it asks about (every other
/// tool of the app is blocked). Read only; never accepted in a request.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CompiledAccess {
    pub allow_tools: Vec<String>,
    pub ask_tools: Vec<String>,
}

/// (phase 4, P4-GRANTS, D-123, C-410) The app's manifest restrictions, so clients can explain
/// them: `custom_only` (no `full` grants) and `block_untooled` (requests matching no catalogue
/// tool are blocked). Both `false` for an app without `grants`. (FIX-382, C-1283)
/// `block_untooled_writes`: only the requests that match no tool and are not reads
/// (`GET`, `HEAD`, `OPTIONS`) are blocked; a `full` grant still allows untooled reads. It is
/// `false` when `block_untooled` is `true`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct AppRestrictions {
    pub custom_only: bool,
    pub block_untooled: bool,
    /// Absent (not `false`) when the app does not set `writes`, so older clients see the shape they know.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub block_untooled_writes: bool,
}

impl From<aurora_registry::manifest::Grants> for AppRestrictions {
    fn from(g: aurora_registry::manifest::Grants) -> Self {
        Self {
            custom_only: g.custom_only,
            block_untooled: g.block_untooled.blocks_all(),
            block_untooled_writes: g.block_untooled
                == aurora_registry::manifest::BlockUntooled::Writes,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectionGrant {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub connection_id: Uuid,
    pub mode: GrantMode,
    pub allow_tools: Vec<String>,
    pub ask_tools: Vec<String>,
    /// (phase 2, RFE-011a) hold deadline preference of the ask tools in seconds; `null` = none.
    pub ask_timeout_secs: Option<i32>,
    /// (phase 4, P4-GRANTS, C-410) restrictions of the connection's app.
    pub app_restrictions: AppRestrictions,
    /// (P6-GL2-4A, C-1260) For `mode = role`: the role id and the Ask before changes choice; null otherwise.
    pub role_id: Option<String>,
    pub ask_changes: Option<bool>,
    /// The role in the active version's words; null for another mode, or when the version has no such role.
    pub role: Option<GrantRole>,
    /// For `mode = role`: what the role compiles to now; null otherwise.
    pub compiled: Option<CompiledAccess>,
    /// (P6-GL2-4C, C-1261) Set when an organization's account limit lowered this grant, until a
    /// person saves it again; null otherwise.
    pub lowered_by_limit: Option<LoweredByLimit>,
    pub created_at: DateTime<Utc>,
}

/// Who lowered a grant by a limit, and when.
#[derive(Debug, Serialize, ToSchema)]
pub struct LoweredByLimit {
    pub org_name: String,
    pub at: DateTime<Utc>,
}

impl ConnectionGrant {
    #[must_use]
    pub fn restricted(mut self, r: AppRestrictions) -> Self {
        self.app_restrictions = r;
        self
    }

    /// Fill `role` and `compiled` of a role grant from the app of the active version.
    #[must_use]
    pub fn resolved(mut self, app: Option<&aurora_registry::snapshot::AppEntry>) -> Self {
        if self.mode != GrantMode::Role {
            return self;
        }
        let Some(app) = app else { return self };
        let tools = crate::domains::apps::service::tools(app);
        let role = self
            .role_id
            .as_deref()
            .and_then(|id| app.roles.iter().find(|r| r.id == id));
        self.role = role.map(|r| GrantRole {
            id: r.id.clone(),
            name: r.name.clone(),
            description: r.description.clone(),
        });
        let (allow, ask) = super::levels::grant_lists(
            self.mode,
            self.role_id.as_deref(),
            self.ask_changes,
            &self.allow_tools,
            &self.ask_tools,
            &tools,
            &app.roles,
        );
        self.compiled = Some(CompiledAccess {
            allow_tools: allow,
            ask_tools: ask,
        });
        self
    }
}

impl From<ConnectionGrantRow> for ConnectionGrant {
    fn from(r: ConnectionGrantRow) -> Self {
        Self {
            id: r.id,
            agent_id: r.agent_id,
            connection_id: r.connection_id,
            mode: GrantMode::parse(&r.mode),
            allow_tools: r.allow_tools,
            ask_tools: r.ask_tools,
            ask_timeout_secs: r.ask_timeout_secs,
            app_restrictions: AppRestrictions::default(),
            role_id: r.role_id,
            ask_changes: r.ask_changes,
            role: None,
            compiled: None,
            lowered_by_limit: r
                .lowered_at
                .zip(r.lowered_by_org_name)
                .map(|(at, org_name)| LoweredByLimit { org_name, at }),
            created_at: r.created_at,
        }
    }
}

/// (FIX-020, `02` `GRANT_BULK_MAX`) most agents in one credential-side bulk grant.
pub const GRANT_BULK_MAX: usize = 50;

/// A secret grant seen from the secret (FIX-020, C-503).
#[derive(Debug, Serialize, ToSchema)]
pub struct SecretGrantView {
    #[serde(flatten)]
    pub grant: SecretGrant,
    pub agent_name: String,
    pub workspace_id: Uuid,
    pub workspace_name: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SecretGrantViewList {
    pub items: Vec<SecretGrantView>,
}

/// A connection grant seen from the connection (FIX-020, C-504).
#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectionGrantView {
    #[serde(flatten)]
    pub grant: ConnectionGrant,
    pub agent_name: String,
    pub workspace_id: Uuid,
    pub workspace_name: String,
}

/// `POST /v1/secrets/{id}/grants` body.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkSecretGrantRequest {
    /// 1–`GRANT_BULK_MAX` distinct agent ids.
    pub agent_ids: Vec<Uuid>,
}

/// `POST /v1/connections/{id}/grants` body: the agent-side grant body plus the agents.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkConnectionGrantRequest {
    /// 1–`GRANT_BULK_MAX` distinct agent ids.
    pub agent_ids: Vec<Uuid>,
    pub mode: GrantMode,
    #[serde(default)]
    pub allow_tools: Vec<String>,
    #[serde(default)]
    pub ask_tools: Vec<String>,
    #[serde(default)]
    pub ask_timeout_secs: Option<i64>,
    /// `mode = role` only (P6-GL2-4A).
    #[serde(default)]
    pub role_id: Option<String>,
    #[serde(default)]
    pub ask_changes: Option<bool>,
}

/// `created` | `existing` (an existing grant is never modified).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BulkStatus {
    Created,
    Existing,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkSecretGrantItem {
    pub agent_id: Uuid,
    pub grant: SecretGrant,
    pub status: BulkStatus,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkSecretGrantResponse {
    pub items: Vec<BulkSecretGrantItem>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkConnectionGrantItem {
    pub agent_id: Uuid,
    pub grant: ConnectionGrant,
    pub status: BulkStatus,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkConnectionGrantResponse {
    pub items: Vec<BulkConnectionGrantItem>,
    /// (phase 4, P4-GRANTS, C-504) the connection's app restrictions (also on each grant).
    pub app_restrictions: AppRestrictions,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PutConnectionGrant {
    pub mode: GrantMode,
    #[serde(default)]
    pub allow_tools: Vec<String>,
    #[serde(default)]
    pub ask_tools: Vec<String>,
    /// (phase 2, RFE-011a) custom grants with `ask_tools` only; validated like a rule's timeout
    /// (422 `approval_timeout_out_of_range`).
    #[serde(default)]
    pub ask_timeout_secs: Option<i64>,
    /// `mode = role` only (P6-GL2-4A, C-1260): a role of the app's active version. Missing
    /// `ask_changes` reads as `true` (Ask before changes).
    #[serde(default)]
    pub role_id: Option<String>,
    #[serde(default)]
    pub ask_changes: Option<bool>,
}

impl PutConnectionGrant {
    /// Mode `full`: no lists, no role.
    #[must_use]
    pub fn full() -> Self {
        Self {
            mode: GrantMode::Full,
            allow_tools: Vec::new(),
            ask_tools: Vec::new(),
            ask_timeout_secs: None,
            role_id: None,
            ask_changes: None,
        }
    }

    /// Mode `custom` with these lists and no ask timeout.
    #[must_use]
    pub fn custom(allow_tools: Vec<String>, ask_tools: Vec<String>) -> Self {
        Self {
            mode: GrantMode::Custom,
            allow_tools,
            ask_tools,
            ask_timeout_secs: None,
            role_id: None,
            ask_changes: None,
        }
    }

    /// Mode `role`: `exceptions` are the changes kept allowed without asking.
    #[must_use]
    pub fn role(
        role_id: Option<String>,
        exceptions: Vec<String>,
        ask_changes: Option<bool>,
    ) -> Self {
        Self {
            mode: GrantMode::Role,
            allow_tools: exceptions,
            ask_tools: Vec::new(),
            ask_timeout_secs: None,
            role_id,
            ask_changes,
        }
    }
}

/// (P5-UX-4, C-980) Body of `PUT /agents/{agent}/grants/connections/{conn}`: a `level`, or a
/// `mode` with its tool lists (the Custom editor). Exactly one of the two; a level carries no tool
/// list (the tools come from the app's catalogue, never from the request).
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PutConnectionAccess {
    /// `read` | `ask` | `act`: replaces what was saved, always-allowed changes included.
    #[serde(default)]
    pub level: Option<super::levels::Level>,
    #[serde(default)]
    pub mode: Option<GrantMode>,
    #[serde(default)]
    pub allow_tools: Vec<String>,
    #[serde(default)]
    pub ask_tools: Vec<String>,
    #[serde(default)]
    pub ask_timeout_secs: Option<i64>,
    /// `mode = role` only (P6-GL2-4A).
    #[serde(default)]
    pub role_id: Option<String>,
    #[serde(default)]
    pub ask_changes: Option<bool>,
}

/// (FIX-154, C-896) Answer of `PUT /agents/{agent}/grants/apps/{app}`.
#[derive(Debug, Serialize, ToSchema)]
pub struct GrantedApp {
    /// The workspace's connection of the app (reused or created by this call).
    pub connection: crate::domains::connections::dto::Connection,
    pub grant: ConnectionGrant,
    /// `true` when this call created the connection.
    pub created: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectionGrantList {
    pub items: Vec<ConnectionGrantView>,
}

/// (phase 4, P4-GRANTS, D-123, C-413) A grant an app update converted from full to custom access,
/// still as the update left it: the Access tab says so ("Access for <app> was converted from
/// full to custom by an app update").
#[derive(Debug, Serialize, ToSchema)]
pub struct GrantConversion {
    pub connection_id: Uuid,
    pub app_id: String,
    pub converted_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct GrantsResponse {
    pub secrets: Vec<SecretGrant>,
    pub connections: Vec<ConnectionGrant>,
    /// (phase 4, P4-GRANTS, C-413) conversions by an app update still standing on these grants.
    pub converted_by_app: Vec<GrantConversion>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EffectiveCredential {
    /// `secret` | `connection`.
    pub kind: String,
    pub id: Uuid,
    pub name: String,
    /// `organization` | `workspace`.
    pub scope: String,
    pub selected: bool,
    /// Logical ids of the allow rules that select it.
    pub selected_by: Vec<Uuid>,
    /// (phase 2, RFE-005) An enabled allow rule with a `user` identity targets this credential,
    /// so whether it is selected changes with the speaker (compare `?speaker=none`).
    pub depends_on_speaker: bool,
    /// (FIX-014) A connection's status (`active` | `disabled` | `reauth_required`); absent for
    /// secrets. A connection that is not `active` is not usable: the gateway refuses it and it
    /// contributes no app env, stubs or snippets to a boot, and no tool decisions are listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// Query of `GET /v1/agents/{agent}/effective` (phase 2, RFE-005).
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
pub struct EffectiveQuery {
    /// A user id (the person whose turns are evaluated) or `none` (speakerless traffic).
    /// Default: the caller.
    pub speaker: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EffectiveTool {
    /// Connection the decision was computed for.
    pub connection_id: Uuid,
    pub app_id: String,
    pub tool_id: String,
    /// `allow` | `needs_approval` | `rate_limited` | `block`, or `inert` for a granted tool
    /// that no longer exists in the app's catalogue.
    pub decision: String,
    pub inert: bool,
    pub org_ceiling: Option<String>,
    /// (phase 2, RFE-011a) Only for `needs_approval`: the hold timeout in seconds a call of this
    /// tool would get (minimum of the set rule timeouts, else `approvals.timeout_secs`).
    pub approval_timeout_secs: Option<u64>,
    /// (P4-011B-2, C-829) Only for `needs_approval`: the call parks (see `Simulation`).
    pub approval_parks: bool,
    /// (P4-011B-2, C-829) Only for `needs_approval`: the wanted timeout was cut to the maximum.
    pub approval_timeout_clamped: bool,
    /// (C-1263) `off` for a tool outside every whole-connection allow; absent = on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// (C-1263) The package's own default of asking: `ask` | `always`; absent = none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<String>,
    /// (C-1263) Why the tool is Off, or always asks ("Off until someone turns it on.", "A person
    /// always decides this."); absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<ToolReason>,
    /// (C-1263) The tool's routes, for people who want the detail. One decision belongs to the
    /// tool; a route carries its own only when a technical check makes it differ.
    pub routes: Vec<EffectiveRoute>,
}

/// (C-1263) One route of a tool in the effective view.
#[derive(Debug, Serialize, ToSchema)]
pub struct EffectiveRoute {
    pub route_id: String,
    /// The route's card title, else the tool's name.
    pub summary: String,
    pub methods: Vec<String>,
    pub path: String,
    /// Only when this route's result differs from its tool's (the token lacks a scope this route
    /// needs, the connection is read-only): `allow` | `ask` | `block` as on the access table.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<ToolReason>,
}

/// (P5-UX-10, C-934) Why a tool is not what the agent's access says: only when something else
/// decided.
#[derive(Debug, Serialize, ToSchema)]
pub struct ToolReason {
    /// `limit` | `workspace_rule` | `org_rule` | `organization` | `package` | `role`.
    pub layer: String,
    /// A sentence: "Limited by <org>", a rule's name, ….
    pub label: String,
    /// `internet_access` for a rule people wrote (the dashboard builds the address).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AppAccessTool {
    pub tool_id: String,
    pub name: String,
    pub description: Option<String>,
    /// `read` | `write`.
    pub access: String,
    /// What actually happens: `allow` | `ask` | `block`.
    pub decision: String,
    /// What the agent's own saved access says (`allow` | `ask` | `block`), so a reader who cannot
    /// read the grants can still show it beside a reason. Equal to `decision` when no `reason`.
    pub own: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<ToolReason>,
    /// (C-1263) `off` for a tool outside every whole-connection allow; absent = on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// `ask` | `always`; absent = none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<String>,
    pub routes: Vec<EffectiveRoute>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AccountRef {
    /// `connection`.
    pub r#type: String,
    pub id: Uuid,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AppAccessAccount {
    pub r#ref: AccountRef,
    pub name: String,
    pub tools: Vec<AppAccessTool>,
}

/// Answer of `GET /v1/agents/{agent}/apps/{app}/access` (C-934).
#[derive(Debug, Serialize, ToSchema)]
pub struct AppAccess {
    pub accounts: Vec<AppAccessAccount>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Effective {
    pub credentials: Vec<EffectiveCredential>,
    /// Per tool of every granted connection.
    pub tools: Vec<EffectiveTool>,
    /// (phase 4, P4-GRP-1, D-131) The selected speaker's current groups, evaluated as
    /// principals; empty for `speaker=none`.
    pub speaker_groups: Vec<SpeakerGroup>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SpeakerGroup {
    pub id: Uuid,
    pub name: String,
}
