//! Request facts (07 §Rule anatomy).
use crate::git::GitOp;
use crate::graphql::{self, GraphqlKind};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Scope level a credential lives at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Workspace,
    Organization,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretKind {
    Generic,
    Llm,
}

/// A credential candidate / the winning credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Credential {
    Connection {
        id: Uuid,
        app_id: String,
        scope: Level,
        /// (P4-GRANTS, D-123) The app's manifest says `grants.custom_only`: a target without
        /// `tools` neither allows nor selects this connection (07 §App-level restrictions).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        custom_only: bool,
        /// (P4-GRANTS, D-123) The app's manifest says `grants.block_untooled`: a request on
        /// which this connection wins and that matches no catalogue tool is blocked.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        block_untooled: bool,
        /// (FIX-382, D-602, C-1283) The app's manifest says `grants.block_untooled: writes`: a
        /// request on which this connection wins, that matches no catalogue tool and whose method
        /// is not `GET`, `HEAD` or `OPTIONS` is blocked. Untooled reads follow the grant.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        block_untooled_writes: bool,
        /// (FIX-133, D-240) The connection is `access = read`: only read tools pass; a write
        /// tool or a request that matches no catalogue tool is blocked before any rule.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        read_only: bool,
    },
    Secret {
        id: Uuid,
        kind: SecretKind,
        scope: Level,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CredentialKey {
    Connection(Uuid),
    Secret(Uuid),
}

impl Credential {
    pub fn key(&self) -> CredentialKey {
        match self {
            Self::Connection { id, .. } => CredentialKey::Connection(*id),
            Self::Secret { id, .. } => CredentialKey::Secret(*id),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestIdentity {
    pub agent_id: Uuid,
    /// (phase 2, RFE-005, D-49) The person whose turn made the request: set only for hosted
    /// context credentials of person-authored turns whose speaker still holds `can_use`.
    /// `None` (boot, agent, BYO context, schedule/webhook/…, tunnels) means `user` identities
    /// never match (07 §Rule anatomy).
    #[serde(default)]
    pub speaker_user_id: Option<Uuid>,
    /// (phase 4, P4-GRP-1, D-131) The ids of the speaker's groups of the agent's org (the
    /// principal set is `{agent_id} ∪ speaker_group_ids`). Empty without a speaker.
    #[serde(default)]
    pub speaker_group_ids: Vec<Uuid>,
}

/// Classification tags declared by the matched tool (inputs only).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTags {
    #[serde(default)]
    pub graphql: bool,
    #[serde(default)]
    pub git: bool,
    /// (FIX-133, D-240) The matched tool is in the app's `write` group; a read-only connection
    /// refuses it.
    #[serde(default)]
    pub write: bool,
    /// (FIX-136, D-241) The matched tool declares `scopes` and the winning connection's known
    /// scopes hold none of them: the request is refused before any rule (the token cannot serve
    /// it). Never set when the connection's scopes are unknown.
    #[serde(default)]
    pub scope_missing: bool,
    /// (P5-TOOLASK, D-397, C-1043) The matched tool's package default is `approval: ask`: the
    /// request needs approval unless an explicit rule of either scope allows it (a block wins).
    #[serde(default)]
    pub ask_default: bool,
    /// (FIX-341) No tool is selected although the server may read the request as one: two could
    /// be it (a path that ends like a git operation, reached by a git tool and another), or one
    /// would but for what follows the digits of a number. The request is refused before any
    /// rule, whatever credential wins and whether or not the app blocks untooled requests.
    #[serde(default)]
    pub ambiguous: bool,
    /// (P6-GL2-2, SEC-198) The app's `refuse.paths` refuses the request: blocked before any
    /// rule, whatever credential wins. Not at `CONNECT` time.
    #[serde(default)]
    pub path_refused: bool,
    /// (P6-GL2-2, SEC-202, C-1262) The matched tool is `default: off`: no rule without `tools`
    /// allows it, only a target that names it.
    #[serde(default)]
    pub default_off: bool,
    /// (P6-GL2-2, SEC-201, C-1262) The matched tool is `approval: always`: every allow of it
    /// becomes an approval, also one that names the tool.
    #[serde(default)]
    pub ask_always: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestFacts {
    pub host: String,
    pub port: u16,
    /// Normalized path (no query).
    pub path: String,
    #[serde(default)]
    pub query: Option<String>,
    pub method: String,
    #[serde(default)]
    pub body_prefix: Vec<u8>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub tool_id: Option<String>,
    /// (P6-GL2-1) The route of the tool the request took: evidence for the log, the trace and
    /// the approval. **No rule, grant or limit reads it**; only the tool is decided about.
    #[serde(default)]
    pub route_id: Option<String>,
    #[serde(default)]
    pub tool_tags: ToolTags,
    #[serde(default)]
    pub winning_credential: Option<Credential>,
    #[serde(default)]
    pub is_llm_host: bool,
    pub identity: RequestIdentity,
    /// Open-lane tunnel judged at `CONNECT` time (07 §CONNECT-time evaluation,
    /// RFE-003): only host, port and identity are knowable and nothing is injected.
    #[serde(default)]
    pub connect_time: bool,
    /// Apps whose snapshot host index serves `host` (used by `app` targets at
    /// `CONNECT` time, where no tool is known).
    #[serde(default)]
    pub host_apps: Vec<String>,
}

impl RequestFacts {
    /// `injected` = a winning credential is present.
    pub fn injected(&self) -> bool {
        self.winning_credential.is_some()
    }

    /// GraphQL kind if the tool is graphql-tagged (fail-closed classification).
    pub fn graphql_kind(&self) -> Option<GraphqlKind> {
        self.tool_tags
            .graphql
            .then(|| graphql::classify(&self.body_prefix, self.truncated, self.query.as_deref()))
    }

    /// Git operation if the tool is git-tagged.
    pub fn git_op(&self) -> Option<GitOp> {
        if self.tool_tags.git {
            crate::git::classify(&self.path, self.query.as_deref())
        } else {
            None
        }
    }
}

/// (FIX-382, C-1283) Exactly `GET`, `HEAD` and `OPTIONS`: the methods `grants.block_untooled:
/// writes` lets through. Anything else (a lower-case spelling, an unknown method) counts as a write.
#[must_use]
pub fn is_safe_method(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "OPTIONS")
}

#[cfg(test)]
mod safe_method_tests {
    use super::is_safe_method;

    #[test]
    fn only_the_three_upper_case_methods_are_safe() {
        for m in ["GET", "HEAD", "OPTIONS"] {
            assert!(is_safe_method(m), "{m}");
        }
        for m in [
            "get", "Get", "head", "options", "POST", "PUT", "PATCH", "DELETE", "TRACE", "CONNECT",
            "PROPFIND", "", "GET ",
        ] {
            assert!(!is_safe_method(m), "{m:?}");
        }
    }
}
