use aurora_db::repo::connections::ConnectionRow;
use aurora_registry::snapshot::{ClaimStatus, Snapshot};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectedBy {
    pub id: Uuid,
    pub display_name: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Injecting {
    pub host: String,
    pub lost_to_app_id: Option<String>,
}

/// The registered self-hosted instance a connection is bound to (C-243).
#[derive(Debug, Serialize, ToSchema)]
pub struct InstanceRef {
    pub id: Uuid,
    pub host: String,
    /// (C-731, D-231) The path the app is served under on `host`; `null` = the host root.
    pub base_path: Option<String>,
    /// `https://<host><base_path>`.
    pub base_url: String,
    pub label: String,
}

/// How an agent reaches a database connection (P2-DBL-2, C-230); `null` for other apps.
#[derive(Debug, Serialize, ToSchema)]
pub struct DatabaseRef {
    /// `postgres`.
    pub engine: String,
    /// The libpq service name in the agent's `pg_service.conf`: `psql service=<service>`. When two
    /// database connections granted to one agent share it, each gets `-<first 8 characters of the
    /// connection id>` appended (`aurora_core::pgservice`).
    pub service: String,
}

/// (P6-PINGS, C-1187) What the connector of a presence this connection backs reported about its
/// token.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ConnectionToken {
    pub expires_at: Option<DateTime<Utc>>,
    /// `automatic` | `manual`; null when not known.
    pub renewal: Option<String>,
    pub renewal_reason: Option<String>,
    /// (C-1190) When an automatically renewed token is next renewed; null otherwise.
    pub renews_at: Option<DateTime<Utc>>,
}

impl ConnectionToken {
    /// `None` for a connection no presence ever reported on.
    pub fn of(r: &ConnectionRow) -> Option<Self> {
        (r.token_expires_at.is_some() || r.token_renewal.is_some()).then(|| Self {
            expires_at: r.token_expires_at,
            renewal: r.token_renewal.clone(),
            renewal_reason: r.token_renewal_reason.clone(),
            renews_at: renews_at(r),
        })
    }
}

/// The connector renews a token that expires in fewer than the integration's
/// `rotate_days_before` days.
fn renews_at(r: &ConnectionRow) -> Option<DateTime<Utc>> {
    if r.token_renewal.as_deref() != Some("automatic") {
        return None;
    }
    let days = TimeDelta::try_days(i64::from(r.token_rotate_days_before?))?;
    r.token_expires_at?.checked_sub_signed(days)
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BackingAgent {
    pub id: Uuid,
    pub name: String,
}

/// (C-1187) A chat presence that uses this connection's token.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BackedPresence {
    pub id: Uuid,
    pub agent: BackingAgent,
    pub integration_label: String,
}

impl From<aurora_db::repo::channel_presences::BackingPresence> for BackedPresence {
    fn from(p: aurora_db::repo::channel_presences::BackingPresence) -> Self {
        Self {
            id: p.presence_id,
            agent: BackingAgent {
                id: p.agent_id,
                name: p.agent_name,
            },
            integration_label: p.integration_label,
        }
    }
}

/// A connection. Credentials are never returned (SEC-12).
#[derive(Debug, Serialize, ToSchema)]
pub struct Connection {
    pub id: Uuid,
    pub org_id: Uuid,
    pub workspace_id: Option<Uuid>,
    /// `organization` | `workspace`.
    pub scope: String,
    pub app_id: String,
    pub package_id: String,
    pub app_version: String,
    pub label: String,
    /// `active` | `reauth_required` | `disabled` | `orphaned`.
    pub status: String,
    pub status_reason: Option<String>,
    pub scopes: Vec<String>,
    /// Scopes requested at authorize time that the provider did not grant (C-42).
    pub missing_scopes: Vec<String>,
    pub metadata: BTreeMap<String, String>,
    pub tenant_host: Option<String>,
    pub oauth_client_id: Option<Uuid>,
    /// (FIX-123, D-214) The `connect[]` method id the connection was made with; `null` when
    /// unknown (rows older than the column of an app with several methods).
    pub connect_method: Option<String>,
    /// (FIX-133, D-240) `read` | `write`: a `read` connection allows only the app's read tools
    /// (the gateway blocks write tools and untooled requests through it, whatever the grants say).
    pub access: String,
    /// (P5-UX-11, C-990) The limit of an organization's account: no agent's access may exceed it;
    /// `null` for a workspace's account.
    pub limit: Option<crate::domains::grants::levels::Level>,
    /// (P6-GL2-4A, C-1261) The widest role an agent may be given on an organization's account of
    /// an app with roles; `null` = no role limit (and for a workspace's account).
    pub max_role_id: Option<String>,
    /// The registered instance of an instance-bound app; `null` for `default_host` and other apps.
    pub instance: Option<InstanceRef>,
    pub credentials_expires_at: Option<DateTime<Utc>>,
    pub connected_by: Option<ConnectedBy>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub injecting: Vec<Injecting>,
    /// Present for a connection of an app with a `database` section (C-230).
    pub database: Option<DatabaseRef>,
    /// (C-1187) The expiry and renewal of a token that backs a chat presence; null otherwise.
    pub token: Option<ConnectionToken>,
    /// (C-1185) The chat presences that use this connection: it cannot be removed while any
    /// does.
    pub backs_presences: Vec<BackedPresence>,
}

impl Connection {
    pub fn new(r: ConnectionRow, snap: Option<&Snapshot>) -> Self {
        let metadata = r
            .metadata
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let injecting = match (snap, r.status.as_str(), &r.instance_host) {
            // An instance connection injects on its instance's host only (D-74).
            (Some(_), "active" | "reauth_required", Some(h)) => vec![Injecting {
                host: h.clone(),
                lost_to_app_id: None,
            }],
            (Some(s), "active" | "reauth_required", None) => injecting(s, &r.app_id),
            _ => Vec::new(),
        };
        let instance = match (r.instance_id, r.instance_host.clone()) {
            (Some(id), Some(host)) => Some(InstanceRef {
                id,
                base_url: aurora_registry::instance::InstanceBase::new(
                    &host,
                    r.instance_base_path.as_deref(),
                )
                .base_url(),
                base_path: r.instance_base_path.clone(),
                host,
                label: r.instance_label.clone().unwrap_or_default(),
            }),
            _ => None,
        };
        let token = ConnectionToken::of(&r);
        let missing_scopes = r
            .requested_scopes
            .iter()
            .filter(|s| !r.scopes.contains(s))
            .cloned()
            .collect();
        let database = snap
            .and_then(|s| s.app(&r.app_id))
            .and_then(|a| a.database.as_ref())
            .map(|d| DatabaseRef {
                engine: d.engine.clone(),
                service: aurora_core::pgservice::service_base(&r.label),
            });
        Self {
            id: r.id,
            org_id: r.org_id,
            workspace_id: r.workspace_id,
            scope: if r.workspace_id.is_some() {
                "workspace"
            } else {
                "organization"
            }
            .into(),
            app_id: r.app_id,
            package_id: r.package_id,
            app_version: r.app_version,
            label: r.label,
            status: r.status,
            status_reason: r.status_reason,
            scopes: r.scopes,
            missing_scopes,
            metadata,
            tenant_host: r.tenant_host,
            oauth_client_id: r.oauth_client_id,
            connect_method: r.connect_method,
            limit: r.workspace_id.is_none().then(|| {
                crate::domains::grants::levels::connection_limit(
                    r.limit_level.as_deref(),
                    &r.access,
                )
            }),
            max_role_id: r
                .workspace_id
                .is_none()
                .then(|| r.max_role_id.clone())
                .flatten(),
            access: r.access,
            instance,
            credentials_expires_at: r.credentials_expires_at,
            connected_by: r.connected_by.map(|id| ConnectedBy {
                id,
                display_name: r.connected_by_name.unwrap_or_default(),
            }),
            last_used_at: r.last_used_at,
            created_at: r.created_at,
            updated_at: r.updated_at,
            injecting,
            database,
            token,
            backs_presences: Vec::new(),
        }
    }
}

/// Hosts the app's rules cover; lost claims name the winning app when one claims the same
/// host and path prefix.
fn injecting(snap: &Snapshot, app_id: &str) -> Vec<Injecting> {
    snap.hosts
        .iter()
        .filter(|h| h.app_id == app_id)
        .map(|h| Injecting {
            host: h.host.clone(),
            lost_to_app_id: (h.claim_status == ClaimStatus::Lost)
                .then(|| {
                    snap.hosts
                        .iter()
                        .find(|o| {
                            o.claim_status == ClaimStatus::Active
                                && o.host == h.host
                                && o.path_prefix == h.path_prefix
                                && o.app_id != app_id
                        })
                        .map(|o| o.app_id.clone())
                })
                .flatten(),
        })
        .collect()
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    pub app_id: Option<String>,
    /// `active` | `reauth_required` | `disabled` | `orphaned`.
    pub status: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct LimitPreviewQuery {
    /// The limit being considered (required; checked after the caller is authorized).
    pub limit: Option<crate::domains::grants::levels::Level>,
    /// (C-1261) The role limit being considered (an organization's account of an app with roles).
    pub max_role_id: Option<String>,
}

/// An agent a lower limit would change (C-990). `from` and `to` are `read` | `ask` | `act` |
/// `custom`; `to` is `none` when nothing of the agent's access is left.
#[derive(Debug, Serialize, ToSchema)]
pub struct LoweredAgentView {
    pub agent: LoweredAgentRef,
    pub workspace: LoweredWorkspaceRef,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LoweredAgentRef {
    pub id: Uuid,
    pub name: String,
    pub handle: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LoweredWorkspaceRef {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LimitPreview {
    pub lowered: Vec<LoweredAgentView>,
}

/// Present (even as `null`) is `Some`; absent is `None`.
fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchConnectionRequest {
    pub label: Option<String>,
    /// `active` | `disabled`.
    pub status: Option<String>,
    /// (FIX-133, D-240) `read` | `write`; whoever can manage the connection may change it.
    pub access: Option<String>,
    /// (P5-UX-11, C-990, SEC-131) The limit of an organization's account (org owner/admin).
    /// Lowering it lowers every agent's access above it, in the same transaction. `access` on an
    /// organization's account maps to a limit (`read` → `read`, `write` → `act`).
    pub limit: Option<crate::domains::grants::levels::Level>,
    /// (P6-GL2-4A, C-1261, SEC-203) The widest role an agent may be given on an organization's
    /// account of an app with roles (org owner/admin); `null` removes the role limit. Absent =
    /// unchanged. Lowering it lowers the role grants above it, in the same transaction.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<String>)]
    pub max_role_id: Option<Option<String>>,
    /// (FIX-136, D-241) Replace the scopes the connection has: only for a connection made with a
    /// `fields` method that declares scopes (a pasted token's scopes are declared by the person, an
    /// OAuth connection's are what the provider granted), each one of that method's scopes.
    pub scopes: Option<Vec<String>>,
}
