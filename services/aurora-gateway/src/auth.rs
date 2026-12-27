//! Proxy credential authentication (06 §Credential authentication).

use base64::{Engine, engine::general_purpose::STANDARD};
use http::HeaderMap;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Mitm,
    Open,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialKind {
    /// `aug_`
    Agent,
    /// `aub_`
    Boot,
    /// `auc_`
    Context,
}

/// Who is behind a proxy credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestIdentity {
    pub credential_id: Uuid,
    pub kind: CredentialKind,
    pub agent_id: Uuid,
    pub workspace_id: Uuid,
    pub org_id: Uuid,
    pub conversation_id: Option<Uuid>,
    pub turn_id: Option<Uuid>,
    /// (FIX-146, D-232 (7)) The turn's W3C traceparent (`gateway_credentials.trace_context`,
    /// copied at mint); the gateway's spans for this credential are children of it. Never taken
    /// from the sandbox.
    pub trace_context: Option<String>,
    pub context_label: Option<String>,
    /// (phase 2, RFE-005, D-49) The person who authored the turn this credential is bound to.
    /// Set only for hosted `context` credentials of person-authored turns, and only while that
    /// user still holds `can_use` on the workspace; `None` for every other credential (boot,
    /// BYO agent, BYO context, non-person turns). Policy `user` identities match only this.
    pub speaker_user_id: Option<Uuid>,
    /// (phase 4, P4-GRP-1, D-131, SEC-71) The ids of the speaker's groups of the agent's org
    /// (at most `GROUPS_PER_USER`), resolved with the speaker. Always empty when
    /// `speaker_user_id` is `None`: `group` identities never match speakerless traffic.
    pub speaker_group_ids: Vec<Uuid>,
    /// Credential capabilities (`gateway_credentials.capabilities`, 08 §7); only `boot`
    /// credentials can hold any. Phase 1: `browser` (open-lane use, RFE-003).
    pub capabilities: Vec<String>,
    /// (phase 2, RFE-025) Effective BYO controls of the credential's agent; `Some` only for the
    /// `agent` and BYO `context` credentials of a BYO agent. Computed with the identity and
    /// cached with it (invalidated by the `agent`, `workspace` and `org` scopes).
    pub byo: Option<ByoAdmission>,
}

/// The BYO inputs of admission (`06 §BYO admission`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByoAdmission {
    pub effective: aurora_llm::governance::EffectiveByo,
    pub org_slug: String,
    pub ws_slug: String,
}

/// Capability that admits the open lane (RFE-003).
pub const CAP_BROWSER: &str = "browser";

/// (P4-EVAL-2, C-868) Marks the `context` credential of a turn in an `eval` conversation: the
/// gateway refuses every write made with it (`eval_read_only`). Set at mint from the
/// conversation's kind; a sandbox cannot add or remove it.
pub const CAP_EVAL_READ_ONLY: &str = "eval_read_only";

impl RequestIdentity {
    /// A `context` credential of an eval turn (writes are refused).
    pub fn is_eval_read_only(&self) -> bool {
        self.kind == CredentialKind::Context
            && self.capabilities.iter().any(|c| c == CAP_EVAL_READ_ONLY)
    }

    pub fn has_capability(&self, cap: &str) -> bool {
        self.kind == CredentialKind::Boot && self.capabilities.iter().any(|c| c == cap)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// Backing store unreachable; the request is answered 503.
    #[error("credential store unavailable: {0}")]
    Unavailable(String),
    /// (phase 3, RFE-014) The database is unreachable (connection-class failure, or known to be
    /// down): answered 503 `gateway_degraded`, never 407 (`06 §Operation during a Postgres
    /// outage`).
    #[error("database unavailable")]
    DatabaseUnavailable,
    /// (phase 2, RFE-006) The credential is valid but its agent is effectively frozen (agent,
    /// workspace or org flag; `level` = where the broadest one is set). Answered 403 `frozen`.
    #[error("agent is frozen at the {level} level")]
    Frozen { level: &'static str },
    /// (phase 3, RFE-013) A BYO agent token (`aug_`) past its `expires_at`. Answered 407
    /// `proxy_auth_required` with `details.reason = "agent_token_expired"`, FATAL `28P01` on the
    /// database lane. Other expired kinds stay `Ok(None)`.
    #[error("agent token expired")]
    Expired,
    /// (FIX-050, C-630) A credential that was found but refused without an identity: `revoked`,
    /// `expired` (a non-agent kind past its `expires_at`), `no_active_owner` (its organization
    /// has no active owner, so the lookup requires one) or `unknown` (found but not usable for
    /// a reason the diagnostic did not classify). Answered like an unknown credential (plain
    /// 407 / FATAL `28P01`); `kind` is the credential kind when the row named one — never the
    /// token material or its hash.
    #[error("credential refused ({reason})")]
    Refused {
        reason: &'static str,
        kind: Option<&'static str>,
    },
}

impl ResolveError {
    /// (FIX-050, C-630) The reason class of a CONNECT-auth refusal
    /// (`06 §Credential authentication`): `unknown | revoked | expired | no_active_owner |
    /// frozen | store_unavailable`. An `Ok(None)` from [`CredentialResolver::resolve`] is the
    /// remaining class, `unknown`, named at the answer site.
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Refused { reason, .. } => reason,
            Self::Expired => "expired",
            Self::Frozen { .. } => "frozen",
            Self::DatabaseUnavailable | Self::Unavailable(_) => "store_unavailable",
        }
    }

    /// The credential kind when the refused row named one (`agent` | `boot` | `context`).
    #[must_use]
    pub fn credential_kind(&self) -> Option<&'static str> {
        match self {
            Self::Refused { kind, .. } => match kind.as_deref() {
                Some("agent") => Some("agent"),
                Some("boot") => Some("boot"),
                Some("context") => Some("context"),
                _ => None,
            },
            _ => None,
        }
    }
}

#[async_trait::async_trait]
pub trait CredentialResolver: Send + Sync + 'static {
    /// `Ok(None)` = unknown, revoked or expired credential.
    async fn resolve(&self, token: &str) -> Result<Option<RequestIdentity>, ResolveError>;

    /// [`Self::resolve`] together with when the admitted agent token expires (`None` = never,
    /// or not an agent token), for tunnels to close at that moment. Both come from one read.
    async fn resolve_admitted(
        &self,
        token: &str,
    ) -> Result<Option<(RequestIdentity, Option<std::time::Instant>)>, ResolveError> {
        Ok(self.resolve(token).await?.map(|id| {
            let deadline = self.token_deadline(id.credential_id);
            (id, deadline)
        }))
    }

    /// Fresh identity of a credential by id, bypassing caches (RFE-025: re-evaluating live BYO
    /// tunnels after an invalidation). `Ok(None)` = revoked, expired or gone. The default is
    /// `None`, i.e. a live tunnel is closed.
    async fn resolve_credential(&self, _id: Uuid) -> Result<Option<RequestIdentity>, ResolveError> {
        Ok(None)
    }

    /// (phase 3, RFE-013) When the agent token behind a just-resolved credential expires, for
    /// the default [`Self::resolve_admitted`]. `None` = no expiry (or not an agent token).
    fn token_deadline(&self, _credential: Uuid) -> Option<std::time::Instant> {
        None
    }
}

/// Every credential is rejected (production wiring until GW-002).
pub struct DenyAllResolver;

#[async_trait::async_trait]
impl CredentialResolver for DenyAllResolver {
    async fn resolve(&self, _token: &str) -> Result<Option<RequestIdentity>, ResolveError> {
        Ok(None)
    }
}

/// Parses `Proxy-Authorization: Basic base64(user:token)`.
pub fn parse_proxy_authorization(headers: &HeaderMap) -> Option<(Lane, String)> {
    let v = headers
        .get(http::header::PROXY_AUTHORIZATION)?
        .to_str()
        .ok()?;
    let (scheme, rest) = v.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let raw = STANDARD.decode(rest.trim()).ok()?;
    let raw = String::from_utf8(raw).ok()?;
    let (user, token) = raw.split_once(':')?;
    if token.is_empty() {
        return None;
    }
    let lane = if user == "open" {
        Lane::Open
    } else {
        Lane::Mitm
    };
    Some((lane, token.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(v: &str) -> HeaderMap {
        let mut m = HeaderMap::new();
        m.insert("proxy-authorization", v.parse().unwrap());
        m
    }

    #[test]
    fn parses_lanes() {
        let b = STANDARD.encode("agent:aug_x");
        assert_eq!(
            parse_proxy_authorization(&h(&format!("Basic {b}"))),
            Some((Lane::Mitm, "aug_x".into()))
        );
        let b = STANDARD.encode("open:aug_x:y");
        assert_eq!(
            parse_proxy_authorization(&h(&format!("basic {b}"))),
            Some((Lane::Open, "aug_x:y".into()))
        );
    }

    #[test]
    fn rejects_bad() {
        assert!(parse_proxy_authorization(&HeaderMap::new()).is_none());
        assert!(parse_proxy_authorization(&h("Bearer abc")).is_none());
        assert!(parse_proxy_authorization(&h("Basic !!!")).is_none());
        let b = STANDARD.encode("nocolon");
        assert!(parse_proxy_authorization(&h(&format!("Basic {b}"))).is_none());
    }
}
