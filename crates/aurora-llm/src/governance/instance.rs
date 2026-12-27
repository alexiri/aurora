//! Instance ceiling (08 §11.1) built from configuration and the provider registry.
use super::byo::ByoInstance;
use super::model::{AllowEntry, EgressPosture, LlmPosture, OpenLanePosture};
use crate::{KeyOriginRule, LlmError, OriginMethod, ProviderRegistry, Result};
use aurora_config::RawConfig;

#[derive(Debug, Clone)]
pub struct InstanceEndpoint {
    pub id: String,
    pub allowed_models: Vec<String>,
    pub key_origin: Option<KeyOriginRule>,
    /// Host patterns (`host` or `host:port`) of the endpoint.
    pub hosts: Vec<String>,
    /// Origin methods the endpoint's provider supports.
    pub origin_methods: Vec<OriginMethod>,
}

#[derive(Debug, Clone)]
pub struct Instance {
    pub allowed_key_scopes: Vec<String>,
    pub llm_minimum_posture: LlmPosture,
    pub egress_minimum_posture: EgressPosture,
    /// (RFE-003) floor of the open-lane posture.
    pub open_lane_minimum: OpenLanePosture,
    /// (RFE-025) the instance level of BYO governance.
    pub byo: ByoInstance,
    pub require_key_origin: bool,
    pub endpoints: Vec<InstanceEndpoint>,
    /// Known LLM hosts (providers Aurora has no configured endpoint for).
    pub known_llm_hosts: Vec<String>,
    pub baseline_allowlist: Vec<AllowEntry>,
    /// (RFE-013) `governance.agent_tokens.max_age_days`; `None` = no instance limit.
    pub agent_token_max_age_days: Option<u32>,
}

/// The configured endpoints of `registry`, as the ceiling lists them.
fn endpoints_of(registry: &ProviderRegistry) -> Vec<InstanceEndpoint> {
    registry
        .endpoints()
        .iter()
        .map(|ep| {
            let provider = registry.provider_for(ep);
            InstanceEndpoint {
                id: ep.id.clone(),
                allowed_models: ep.allowed_models.clone(),
                key_origin: ep.key_origin.clone(),
                hosts: provider.map(|p| p.hosts(ep)).unwrap_or_default(),
                origin_methods: provider
                    .map(|p| p.origin_methods().to_vec())
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// The instance ceiling from the validated configuration.
#[must_use]
pub fn instance_from_config(
    g: &aurora_config::Governance,
    registry: &ProviderRegistry,
) -> Instance {
    instance_from_governance(g, endpoints_of(registry))
}

/// The instance ceiling from the resolved governance settings and the endpoints in force.
#[must_use]
pub fn instance_from_governance(
    g: &aurora_config::Governance,
    endpoints: Vec<InstanceEndpoint>,
) -> Instance {
    Instance {
        allowed_key_scopes: g.allowed_key_scopes.clone(),
        llm_minimum_posture: match g.llm_minimum_posture {
            aurora_config::LlmPosture::Open => LlmPosture::Open,
            aurora_config::LlmPosture::SanctionedOnly => LlmPosture::SanctionedOnly,
        },
        egress_minimum_posture: match g.egress_minimum_posture {
            aurora_config::EgressPosture::Open => EgressPosture::Open,
            aurora_config::EgressPosture::CredentialedOnly => EgressPosture::CredentialedOnly,
        },
        open_lane_minimum: g.open_lane_minimum.into(),
        byo: ByoInstance::from_config(&g.byo),
        require_key_origin: g.require_key_origin,
        endpoints,
        known_llm_hosts: g.known_llm_hosts.clone(),
        baseline_allowlist: g
            .baseline_allowlist
            .iter()
            .map(|e| AllowEntry {
                host: e.host.clone(),
                path: e.path.clone(),
            })
            .collect(),
        agent_token_max_age_days: g.agent_token_max_age_days,
    }
}

impl Instance {
    /// Build from the `llm` and `governance` sections of the raw configuration.
    pub fn from_config(cfg: &RawConfig, registry: &ProviderRegistry) -> Result<Self> {
        let g = &cfg.governance;
        let llm_minimum_posture = LlmPosture::parse(&g.llm.minimum_posture).ok_or_else(|| {
            LlmError::Config("governance.llm.minimum_posture: invalid value".into())
        })?;
        let egress_minimum_posture =
            EgressPosture::parse(&g.egress.minimum_posture).ok_or_else(|| {
                LlmError::Config("governance.egress.minimum_posture: invalid value".into())
            })?;
        let open_lane_minimum =
            OpenLanePosture::parse(&g.egress.open_lane_minimum).ok_or_else(|| {
                LlmError::Config("governance.egress.open_lane_minimum: invalid value".into())
            })?;
        let byo = ByoInstance::from_raw(&cfg.byo)
            .ok_or_else(|| LlmError::Config("byo: invalid value".into()))?;
        let endpoints = endpoints_of(registry);
        Ok(Self {
            allowed_key_scopes: g.llm.allowed_key_scopes.clone(),
            llm_minimum_posture,
            egress_minimum_posture,
            open_lane_minimum,
            byo,
            require_key_origin: g.llm.require_key_origin,
            endpoints,
            known_llm_hosts: cfg.known_llm_hosts(),
            baseline_allowlist: g
                .egress
                .baseline_allowlist
                .iter()
                .map(|e| AllowEntry {
                    host: e.host.clone(),
                    path: e.path.clone(),
                })
                .collect(),
            agent_token_max_age_days: match g.agent_tokens.max_age_days {
                None => None,
                Some(d)
                    if (aurora_core::limits::AGENT_TOKEN_MAX_AGE_MIN
                        ..=aurora_core::limits::AGENT_TOKEN_MAX_AGE_MAX)
                        .contains(&d) =>
                {
                    u32::try_from(d).ok()
                }
                Some(_) => {
                    return Err(LlmError::Config(
                        "governance.agent_tokens.max_age_days: out of range".into(),
                    ));
                }
            },
        })
    }

    pub fn endpoint(&self, id: &str) -> Option<&InstanceEndpoint> {
        self.endpoints.iter().find(|e| e.id == id)
    }
}
