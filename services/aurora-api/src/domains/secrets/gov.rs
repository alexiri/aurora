//! Governance helpers: instance ceiling from config, effective view, governed-host overlap.
use crate::app::AppState;
use aurora_core::ApiError;
use aurora_llm::governance::{EffectiveGovernance, Instance, OrgGovernance, effective};
use uuid::Uuid;

pub use aurora_llm::governance::{instance_from_config, instance_from_governance};

/// Effective governance of an org; a malformed stored document fails closed (500).
pub async fn effective_for(state: &AppState, org: Uuid) -> Result<EffectiveGovernance, ApiError> {
    let raw = aurora_db::repo::gateway::org_governance(&state.pool, org)
        .await?
        .ok_or_else(|| ApiError::not_found("Organization not found."))?;
    let inst = state.gov_instance();
    let doc: OrgGovernance = aurora_llm::governance::from_stored(&raw, &inst).map_err(|e| {
        tracing::error!(%org, error = %e, "malformed organization governance document");
        ApiError::internal("Internal error.")
    })?;
    Ok(effective(&inst, &doc))
}

enum Shape<'a> {
    Exact(&'a str),
    Wild(&'a str, &'a str),
}

fn split(p: &str) -> (Shape<'_>, Option<&str>) {
    let (host, port) = match p.rsplit_once(':') {
        Some((h, po)) if !po.is_empty() && po.bytes().all(|b| b.is_ascii_digit()) => (h, Some(po)),
        _ => (p, None),
    };
    match host.split_once('*') {
        Some((a, b)) => (Shape::Wild(a, b), port),
        None => (Shape::Exact(host), port),
    }
}

/// Conservative: can some host:port match both patterns? (A missing port matches any port.)
pub fn patterns_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    let ((sa, pa), (sb, pb)) = (split(&a), split(&b));
    if let (Some(x), Some(y)) = (pa, pb)
        && x != y
    {
        return false;
    }
    match (sa, sb) {
        (Shape::Exact(x), Shape::Exact(y)) => x == y,
        (Shape::Exact(x), Shape::Wild(p, s)) | (Shape::Wild(p, s), Shape::Exact(x)) => {
            x.len() > p.len() + s.len() && x.starts_with(p) && x.ends_with(s)
        }
        (Shape::Wild(p1, s1), Shape::Wild(p2, s2)) => {
            (p1.starts_with(p2) || p2.starts_with(p1)) && (s1.ends_with(s2) || s2.ends_with(s1))
        }
    }
}

/// Governed LLM hosts: endpoint hosts plus known LLM hosts.
pub fn governed_hosts(inst: &Instance) -> Vec<&str> {
    inst.endpoints
        .iter()
        .flat_map(|e| e.hosts.iter())
        .chain(inst.known_llm_hosts.iter())
        .map(String::as_str)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::patterns_overlap as o;
    #[test]
    fn overlap() {
        assert!(o("api.openai.com", "api.openai.com"));
        assert!(o("*.openai.com", "api.openai.com"));
        assert!(o("*", "api.openai.com"));
        assert!(o("api.*", "*.com"));
        assert!(!o("api.example.com", "api.openai.com"));
        assert!(!o("api.openai.com:8443", "api.openai.com:9000"));
        assert!(o("api.openai.com", "api.openai.com:8443"));
        assert!(!o("*.example.com", "api.openai.com"));
    }
}
