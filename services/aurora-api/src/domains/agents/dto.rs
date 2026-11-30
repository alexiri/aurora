use aurora_db::repo::agents::AgentRow;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Agent {
    pub id: Uuid,
    pub org_id: Uuid,
    pub workspace_id: Uuid,
    pub handle: String,
    pub name: String,
    /// `byo` | `hosted`.
    pub kind: String,
    pub is_default: bool,
    pub harness: Option<String>,
    pub model_provider: Option<String>,
    pub model_endpoint_id: Option<String>,
    pub model_id: Option<String>,
    /// `low` | `medium` | `high` | `max`.
    pub effort: Option<String>,
    /// (P5-MODELS-1, C-876) Role models, stamped with the endpoint they were chosen for; null = none.
    pub model_roles: Option<ModelRoles>,
    /// (P5-MODELS-1, C-876) `inherit` | `large` | `medium` | `small`: the model of subagents whose
    /// definition names none.
    pub subagent_model: String,
    /// (P4-NARR, C-846) Show a live steps card for this agent's turns on chat platforms that can
    /// edit messages; default `false`.
    pub narration_cards: bool,
    /// `ask` | `allow` | `off`.
    pub proactive_messaging: String,
    pub brief: String,
    /// Root-relative public path of the avatar (`/v1/public/avatars/{key}`), or null.
    pub avatar_url: Option<String>,
    /// (phase 2, RFE-025) BYO governance of a BYO agent; `null` for hosted agents and in
    /// responses that do not load it.
    pub byo: Option<super::byo::ByoView>,
    /// (phase 2, RFE-006) The freeze that stops this agent (its own, its workspace's or its
    /// organization's; the broadest wins), `level` = where it is set; `null` when not frozen.
    pub frozen: Option<crate::domains::freeze::dto::Frozen>,
    /// (phase 2, RFE-006) Agent ∨ workspace ∨ organization is frozen.
    pub effective_frozen: bool,
    /// (P6-TPL-3, C-1112) The template this agent was created from; null otherwise. Plain
    /// text: deleting the source or the template changes no agent.
    pub template: Option<AgentTemplateRef>,
    /// (FIX-251, D-488(a)) The agent's template offers a semver-newer version than the agent's
    /// stored one — the **Update available** mark. Computed on the workspace agents list and
    /// the routes that read one agent fresh (`with_byo`); `false` where it is not computed
    /// (a fresh create, a default agent), and for an agent without a template.
    pub needs_update: bool,
    /// (phase 6, P6-CHL-1, D-536, C-1225) The agent's own channel member limit (`null` =
    /// inherit).
    pub channel_max_members: Option<i32>,
    /// (C-1225) The limit in force for the agent and the level that sets it; loaded by the
    /// routes that read one agent fresh (with `byo`), `null` in lists.
    pub effective_channel_max_members:
        Option<crate::domains::channels::space_rules::EffectiveLimit>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// (P6-TPL-3, C-1112) The template provenance shown on `Agent.template`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AgentTemplateRef {
    pub template_id: String,
    pub name: String,
    pub version: String,
}

impl From<AgentRow> for Agent {
    fn from(a: AgentRow) -> Self {
        Self {
            id: a.id,
            org_id: a.org_id,
            workspace_id: a.workspace_id,
            handle: a.handle,
            name: a.name,
            kind: a.kind,
            is_default: a.is_default,
            harness: a.harness,
            model_provider: a.model_provider,
            model_endpoint_id: a.model_endpoint_id,
            model_id: a.model_id,
            effort: a.effort,
            model_roles: a.model_roles.as_ref().and_then(ModelRoles::from_json),
            subagent_model: a.subagent_model,
            narration_cards: a.narration_cards,
            proactive_messaging: a.proactive_messaging,
            brief: a.brief,
            avatar_url: a
                .avatar_public_key
                .as_deref()
                .map(super::avatar::public_path),
            byo: None,
            frozen: None,
            effective_frozen: false,
            template: match (a.template_id, a.template_name, a.template_version) {
                (Some(template_id), Some(name), Some(version)) => Some(AgentTemplateRef {
                    template_id,
                    name,
                    version,
                }),
                _ => None,
            },
            needs_update: false,
            channel_max_members: a.channel_max_members,
            effective_channel_max_members: None,
            created_at: a.created_at,
            updated_at: a.updated_at,
        }
    }
}

/// (P6-MIX-1, C-1207) One model size: an LLM key granted to the agent and one of that key's models.
#[derive(Serialize, Deserialize, ToSchema, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelLevel {
    pub secret_id: Uuid,
    /// The real model id.
    pub model: String,
}

/// (P5-MODELS-1, C-1207) The agent's model sizes. A size that is null or absent is unset.
#[derive(Serialize, Deserialize, ToSchema, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelRoles {
    #[serde(default)]
    pub large: Option<ModelLevel>,
    #[serde(default)]
    pub medium: Option<ModelLevel>,
    #[serde(default)]
    pub small: Option<ModelLevel>,
}

impl ModelRoles {
    /// A request's object; `None` when it is not this shape (a list would otherwise be read by position).
    pub fn from_request(v: &serde_json::Value) -> Option<Self> {
        let object = v.as_object()?;
        if object.values().any(|l| !l.is_null() && !l.is_object()) {
            return None;
        }
        serde_json::from_value(v.clone()).ok()
    }

    /// The set sizes, `(size index, level)`, strongest first.
    pub fn set(&self) -> impl Iterator<Item = (usize, &ModelLevel)> {
        [&self.large, &self.medium, &self.small]
            .into_iter()
            .enumerate()
            .filter_map(|(i, l)| l.as_ref().map(|l| (i, l)))
    }

    /// The stored JSON (`agents.model_roles`): only the set sizes are written, `None` when none is.
    pub fn to_json(&self) -> Option<serde_json::Value> {
        let m: serde_json::Map<String, serde_json::Value> = self
            .set()
            .map(|(i, l)| {
                (
                    crate::domains::hosted::model::ROLES[i].to_owned(),
                    serde_json::json!({ "secret_id": l.secret_id, "model": l.model }),
                )
            })
            .collect();
        (!m.is_empty()).then_some(serde_json::Value::Object(m))
    }

    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        Self::from_request(v)
    }
}

/// `null` clears; an object replaces; an absent key is unchanged.
fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAgentRequest {
    pub name: String,
    pub handle: Option<String>,
    /// `byo` | `hosted`. (C-1066) Absent = `hosted` when hosted agents are enabled, else `byo`.
    pub kind: Option<String>,
    pub brief: Option<String>,
    pub harness: Option<String>,
    pub model_endpoint_id: Option<String>,
    pub model_id: Option<String>,
    pub effort: Option<String>,
    pub proactive_messaging: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchAgentRequest {
    pub name: Option<String>,
    pub brief: Option<String>,
    pub harness: Option<String>,
    pub model_endpoint_id: Option<String>,
    pub model_id: Option<String>,
    pub effort: Option<String>,
    /// (P5-MODELS-1, C-1207) Absent = unchanged, `null` = clear, an object = replace (the sizes it
    /// names; the others become unset). Hosted agents only. Read as a value first, so that another
    /// shape is refused as `model_roles_invalid`.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<ModelRoles>)]
    pub model_roles: Option<Option<serde_json::Value>>,
    /// (P5-MODELS-1, C-876) `inherit` | `large` | `medium` | `small`.
    pub subagent_model: Option<String>,
    /// (P4-NARR, C-846) A non-boolean is refused with 422 `invalid`.
    pub narration_cards: Option<bool>,
    pub proactive_messaging: Option<String>,
    /// Instance admins only.
    #[schema(value_type = Option<Object>)]
    pub resource_overrides: Option<serde_json::Value>,
    /// (phase 6, P6-CHL-1, D-536, C-1225) The agent's channel member limit, at least 2;
    /// `can_own` of the workspace. Absent = unchanged, `null` = inherit; above the workspace's
    /// effective value → 422 `channel_limit_above_ceiling`.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<i64>)]
    pub channel_max_members: Option<Option<i64>>,
}

#[derive(Serialize, ToSchema)]
pub struct StubFile {
    pub path: String,
    pub content: String,
    pub mode: String,
}

#[derive(Serialize, ToSchema)]
pub struct ContainerConfig {
    /// Contains `<AGENT_TOKEN>` unless the token is revealed.
    pub proxy_url: String,
    pub env: BTreeMap<String, String>,
    pub ca_pem: String,
    pub ca_path: String,
    /// (phase 1, RFE-002) File holding the trust anchor for the HTTPS proxy leg (curl
    /// `--proxy-cacert`, git `http.proxySSLCAInfo`); same file as `ca_path`.
    pub proxy_ca_path: String,
    /// (phase 1, RFE-002) `"operator_certificate"` when the proxy listener presents an
    /// operator-supplied certificate (verify the outer leg with the system roots); `null` when
    /// the gateway CA issued it.
    pub proxy_tls: Option<String>,
    pub llm_env: BTreeMap<String, String>,
    pub stubs: Vec<StubFile>,
    /// (phase 2, RFE-025) Effective BYO controls, so the CLI can warn before the first request.
    pub byo: Option<ContainerByo>,
    /// (phase 2, RFE-025) Human-readable notes, e.g. that a context credential is required.
    pub notes: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ContainerByo {
    /// Effective posture: `enabled` | `owners_only` | `disabled`.
    pub posture: String,
    /// Effective source CIDR list; `null` = unrestricted.
    pub source_cidrs: Option<Vec<String>>,
    /// Effective require-context flag; when `true`, `proxy_url` carries `<CONTEXT_TOKEN>`.
    pub require_context: bool,
}

#[derive(Serialize, ToSchema)]
pub struct CreatedAgent {
    pub agent: Agent,
    /// BYO only; shown once.
    pub token: Option<String>,
    pub container_config: Option<ContainerConfig>,
    /// (phase 3, RFE-013) When the token expires; `null` = never (no maximum age applies) and
    /// always `null` for hosted agents.
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct AgentToken {
    pub token: String,
    pub container_config: ContainerConfig,
    /// (phase 3, RFE-013) When the token expires; `null` = never.
    pub expires_at: Option<DateTime<Utc>>,
}

/// (phase 3, RFE-013, C-313) One live BYO agent token in the stale / expiring lists.
#[derive(Serialize, ToSchema)]
pub struct AgentTokenEntry {
    pub agent: AgentTokenAgent,
    pub workspace: AgentTokenWorkspace,
    pub display_prefix: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    /// Unused (or never used, counted from creation) for 30 days.
    pub stale: bool,
    /// Expires within 14 days, or already has.
    pub expiring: bool,
}

#[derive(Serialize, ToSchema)]
pub struct AgentTokenAgent {
    pub id: Uuid,
    pub handle: String,
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub struct AgentTokenWorkspace {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
}

impl From<aurora_db::repo::credentials::AgentTokenRow> for AgentTokenEntry {
    fn from(r: aurora_db::repo::credentials::AgentTokenRow) -> Self {
        Self {
            agent: AgentTokenAgent {
                id: r.agent_id,
                handle: r.agent_handle,
                name: r.agent_name,
            },
            workspace: AgentTokenWorkspace {
                id: r.workspace_id,
                slug: r.workspace_slug,
                name: r.workspace_name,
            },
            display_prefix: r.display_prefix,
            created_at: r.created_at,
            expires_at: r.expires_at,
            last_used_at: r.last_used_at,
            stale: r.stale,
            expiring: r.expiring,
        }
    }
}

/// Query of the agent-token lists (C-313).
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AgentTokenQuery {
    /// `true` keeps stale tokens, `false` the others.
    pub stale: Option<bool>,
    /// Keeps tokens expiring within this many days (1..=3650), expired ones included.
    pub expiring_within_days: Option<i64>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextCredentialRequest {
    pub label: String,
    pub conversation_id: Option<Uuid>,
    /// 60..=86400, default 3600.
    pub ttl_secs: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct ContextCredential {
    pub credential: String,
    pub expires_at: DateTime<Utc>,
    pub proxy_url: String,
}
