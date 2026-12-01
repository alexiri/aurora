//! Presences backed by an app connection (docs/13 §5.13, `08 §8.1`, C-1182, C-1185, SEC-176): the
//! agent's own tracker account. The token is stored once, as the credential of one token-kind
//! (`fields`) app connection; a presence only points at it. This module holds the conditions
//! under which the connector host may receive it, the checks and the one transaction of an attach,
//! the probe, the setup fields and what the API reads of a backed presence.

use super::dto::*;
use super::map_correlated;
use super::presences::{self, AGENT_INTEGRATION_CONSTRAINT, IDENTITY_CONSTRAINT};
use crate::app::AppState;
use crate::audit::{self, AuditEvent};
use crate::domains::connect::service::{self as connect, PreparedConnection, TokenConnect};
use crate::domains::connectors::ops::{self, CORRELATED_WAIT, NewOp};
use crate::domains::grants::levels;
use crate::domains::grants::service as grants_service;
use crate::domains::plugins::registry;
use crate::http::auth::Caller;
use aurora_core::{ApiError, Secret};
use aurora_db::repo::agents::AgentRow;
use aurora_db::repo::channel_integrations::IntegrationRow;
use aurora_db::repo::channel_ops;
use aurora_db::repo::channel_presences::{self as repo, NewPresence, PresenceRow};
use aurora_db::repo::connections::{self as connections, ConnectionRow};
use aurora_db::repo::connectors::{self, ConnectorRow};
use aurora_db::repo::memory;
use aurora_db::{DbError, conflict_code};
use aurora_protocol::connector::{CredentialsValidateResult, PresenceConnection};
use aurora_registry::manifest::{Connect, FieldType, FormField};
use aurora_registry::snapshot::Snapshot;
use aurora_secrets::{Purpose, SealContext, SecretRef, ValueSource};
use serde_json::{Map, Value, json};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

/// Why a connection-backed presence has no token to hand out (the presence's `status_reason`).
pub const CONNECTION_UNAVAILABLE: &str = "connection_unavailable";
/// Why a presence whose polling is slowed needs attention (C-1187).
pub const POLL_SLOWED: &str = "poll_slowed";
const SETUP_KEYS_MAX: usize = 50;
const TOKEN_MAX: usize = 8 * 1024;
/// A probe keeps this many fields' choices, and this many choices of each.
const CHOICE_FIELDS_MAX: usize = 8;
const CHOICES_MAX: usize = 5_000;
/// Longest search text of a probe, and longest field name it names (in characters).
const SEARCH_MAX: usize = 200;
const SEARCH_FIELD_MAX: usize = 64;

/// `presence_setup.dedicated.connection` of the connector's **approved** manifest, only for a
/// managed connector: a self-hosted one can never be handed an app connection's token (D-519(a)).
pub fn connection_spec(connector: &ConnectorRow) -> Option<PresenceConnection> {
    if !connector.managed {
        return None;
    }
    let m = crate::domains::connectors::effective_manifest_ref(connector)?;
    serde_json::from_value(m.pointer("/presence_setup/dedicated/connection")?.clone()).ok()
}

/// `https://<host>[:port][/base]`, normalized (lower-case host, default port and trailing `/`
/// dropped). `None` when it is not such an address.
pub fn normalize_server(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() {
        return None;
    }
    let host = u.host_str()?.to_ascii_lowercase();
    let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
    let base = u.path().trim_end_matches('/');
    Some(format!("https://{host}{port}{base}"))
}

/// Whether the normalized address `server` is the integration's `tenant_ref`. An address that
/// cannot be read is no server: two of them are never the same one.
fn same_server(server: Option<String>, tenant_ref: &str) -> bool {
    server.is_some_and(|s| Some(s) == normalize_server(tenant_ref))
}

/// The server of an app host and its base path.
pub fn server_of(host: &str, base_path: Option<&str>) -> Option<String> {
    normalize_server(&format!("https://{host}{}", base_path.unwrap_or("")))
}

/// The server a connection talks to: its registered instance, else the app's default host.
fn connection_server(c: &ConnectionRow, snap: Option<&Snapshot>) -> Option<String> {
    if let Some(host) = &c.instance_host {
        return server_of(host, c.instance_base_path.as_deref());
    }
    let host = snap?
        .app(&c.app_id)?
        .instances
        .as_ref()?
        .default_host
        .clone()?;
    server_of(&host, None)
}

/// Whether `c` is the app and token method the manifest names, a `fields` method: never OAuth
/// (the gateway refreshes those, and a credential has one writer).
fn right_kind(c: &ConnectionRow, spec: &PresenceConnection, snap: Option<&Snapshot>) -> bool {
    c.app_id == spec.app_id
        && c.connect_method.as_deref() == Some(spec.method_id.as_str())
        && snap.and_then(|s| s.app(&c.app_id)).is_some_and(|a| {
            a.connect
                .iter()
                .any(|m| matches!(m, Connect::Fields(f) if f.id == spec.method_id))
        })
}

/// (D-519(k)) An organization account whose limit is `read`: no agent may change anything with
/// it, and the connector would post an agent's answers as it.
fn limited_to_reading(c: &ConnectionRow) -> bool {
    c.workspace_id.is_none()
        && levels::connection_limit(c.limit_level.as_deref(), &c.access) == levels::Level::Read
}

fn read_only_account() -> ApiError {
    ApiError::unprocessable(
        "presence_connection_read_only",
        "Your organization limits this account to reading, so an agent can't use it as its own: \
         its answers would be posted as that account. Choose another account.",
    )
}

/// (13 §5.13 *Host access*) Whether the connection behind a presence may be handed to the host:
/// active, in the **agent's** organization (13 §5.14), the manifest's app and token method, on
/// the integration's own server, and not limited to reading.
pub fn connection_usable(
    c: &ConnectionRow,
    spec: &PresenceConnection,
    snap: Option<&Snapshot>,
    integration: &IntegrationRow,
    agent_org: Uuid,
) -> bool {
    c.status == "active"
        && !limited_to_reading(c)
        && c.org_id == agent_org
        && right_kind(c, spec, snap)
        && same_server(connection_server(c, snap), &integration.tenant_ref)
}

/// A presence the host serves with its token: active, or only slowed.
pub fn presence_live(status: &str, reason: Option<&str>) -> bool {
    status == "active" || (status == "needs_attention" && reason == Some(POLL_SLOWED))
}

/// The connection's sealed credential, opened.
pub async fn open_credential(
    s: &AppState,
    c: &ConnectionRow,
) -> Result<Map<String, Value>, ApiError> {
    let (sealed, _) = connections::credentials_state(&s.pool, c.id)
        .await?
        .ok_or_else(|| ApiError::not_found("Connection not found."))?;
    let r: SecretRef = sealed
        .parse()
        .map_err(|_| ApiError::internal("Stored credentials are unreadable."))?;
    let plain = s
        .vault
        .open(&credential_ctx(c), &r)
        .await
        .map_err(crate::domains::secrets::service::secret_err)?;
    serde_json::from_slice(plain.expose())
        .map_err(|_| ApiError::internal("Stored credentials are unreadable."))
}

/// The seal context of a connection's credential.
pub fn credential_ctx(c: &ConnectionRow) -> SealContext {
    SealContext {
        purpose: Purpose::ConnectionCredentials,
        owner_id: c.id,
        org_id: c.org_id,
        workspace_id: c.workspace_id,
    }
}

// ------------------------------------------------------------------ the token check

/// A correlated `credentials.validate` of a presence token. The op row never holds the token: a
/// sealed copy rides it and the claim puts `credentials: { token }` into the payload it hands to
/// the connector (SEC-176).
async fn validate_token(
    s: &AppState,
    connector_id: &str,
    integration: &IntegrationRow,
    token: &str,
    // `Some` for a probe, with the texts to search choices for (often none).
    probe: Option<&BTreeMap<String, String>>,
    // The agent's: the copy is sealed under it.
    org: Uuid,
) -> Result<CredentialsValidateResult, ApiError> {
    let op = Uuid::now_v7();
    let ctx = token_copy_ctx(op, org);
    let sealed = s
        .vault
        .seal(&ctx, Secret::from(token.as_bytes().to_vec()))
        .await
        .map_err(crate::domains::secrets::service::secret_err)?;
    let mut payload = json!({
        "config": integration.config,
        "credentials": {},
        TOKEN_REF: sealed.to_column(),
        TOKEN_ORG: org,
    });
    if let Some(search) = probe {
        payload["mode"] = json!("probe");
        if !search.is_empty() {
            payload["choices_query"] = json!(search);
        }
    }
    let out = ops::call_correlated_with_id(
        s,
        op,
        NewOp {
            kind: "credentials.validate".to_owned(),
            connector_id: Some(connector_id.to_owned()),
            integration_id: None,
            presence_id: None,
            payload,
            dedupe_key: None,
        },
        CORRELATED_WAIT,
    )
    .await;
    if let Err(e) = s.vault.discard(&ctx, &sealed, ValueSource::Managed).await {
        tracing::warn!(error = %e, "presence token copy not discarded");
    }
    if let Err(e) = channel_ops::scrub_validate_payloads(&s.pool, connector_id).await {
        tracing::warn!(error = %e, "validate payload not scrubbed");
    }
    serde_json::from_value(out.map_err(map_correlated)?).map_err(|_| {
        ApiError::bad_gateway(
            "connector_error",
            "The connector returned an invalid validation result.",
        )
    })
}

/// Internal payload keys of the sealed token copy of a presence check (stripped at claim).
pub const TOKEN_REF: &str = "presence_token_ref";
pub const TOKEN_ORG: &str = "presence_token_org";
/// (C-1233) As [`TOKEN_REF`], for pasted presence fields: the sealed copy is the fields' JSON
/// object, which becomes `credentials` at claim.
pub const FIELDS_REF: &str = "presence_fields_ref";

/// The seal context of the per-op token copy.
pub fn token_copy_ctx(op: Uuid, org: Uuid) -> SealContext {
    SealContext {
        purpose: Purpose::ConnectionCredentials,
        owner_id: op,
        org_id: org,
        workspace_id: None,
    }
}

/// The account the connector read, on the integration's own server.
fn account_of(
    res: CredentialsValidateResult,
    integration: &IntegrationRow,
) -> Result<aurora_protocol::connector::ValidatedPresence, ApiError> {
    if !same_server(normalize_server(&res.tenant_ref), &integration.tenant_ref) {
        return Err(ApiError::unprocessable(
            "presence_server_mismatch",
            "This token belongs to a different server.",
        ));
    }
    res.presence.ok_or_else(|| {
        ApiError::bad_gateway("connector_error", "The connector did not name the account.")
    })
}

pub(crate) fn same_account(handle: &str, probed: &str) -> bool {
    let bare = |s: &str| s.trim().trim_start_matches('@').to_ascii_lowercase();
    !bare(probed).is_empty() && bare(handle) == bare(probed)
}

fn account_mismatch() -> ApiError {
    ApiError::unprocessable(
        "presence_account_mismatch",
        "The app and the chat platform read different accounts from this token.",
    )
}

/// Which token an attach or probe uses.
enum Source<'a> {
    Pasted(&'a str),
    Existing(Box<ConnectionRow>, String),
}

/// An existing connection, checked: visible to the caller, the manifest's app and token method
/// (never OAuth), givable to this agent (C-504: the workspace's or the organization's, active),
/// on the integration's server; and its token.
async fn existing_connection(
    s: &AppState,
    c: &Caller,
    agent: &AgentRow,
    spec: &PresenceConnection,
    snap: Option<&Snapshot>,
    integration: &IntegrationRow,
    id: Uuid,
) -> Result<(ConnectionRow, String), ApiError> {
    let (row, _) = crate::domains::connections::service::visible(c, s, id)
        .await
        .map_err(|_| not_givable())?;
    if row.org_id != agent.org_id
        || row.workspace_id.is_some_and(|w| w != agent.workspace_id)
        || row.status != "active"
    {
        return Err(not_givable());
    }
    if limited_to_reading(&row) {
        return Err(read_only_account());
    }
    if !right_kind(&row, spec, snap) {
        return Err(ApiError::unprocessable(
            "presence_connection_kind",
            "Choose a connection made with this app's personal token (not a sign-in).",
        ));
    }
    if !same_server(connection_server(&row, snap), &integration.tenant_ref) {
        return Err(ApiError::unprocessable(
            "presence_server_mismatch",
            "This connection is for a different server.",
        ));
    }
    let token = open_credential(s, &row)
        .await?
        .get(&spec.credential_field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(not_givable)?;
    Ok((row, token))
}

fn not_givable() -> ApiError {
    ApiError::unprocessable(
        "connection_not_givable",
        "You can't give this connection to the agent.",
    )
}

fn required_connection(
    input: Option<&PresenceConnectionInput>,
) -> Result<&PresenceConnectionInput, ApiError> {
    input.ok_or_else(|| {
        ApiError::invalid_field(
            "This platform needs the agent's account.",
            "/connection",
            "give a token or an existing connection",
        )
    })
}

fn pasted(token: &str) -> Result<&str, ApiError> {
    if token.trim().is_empty() || token.len() > TOKEN_MAX {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/connection/token",
            "required",
        ));
    }
    Ok(token)
}

// ------------------------------------------------------------------ setup fields

/// The non-secret presence fields of the manifest (the token is the connection's).
fn setup_fields(manifest: Option<&Value>) -> Vec<FormField> {
    manifest
        .and_then(|m| m.pointer("/presence_setup/dedicated/fields"))
        .and_then(|v| serde_json::from_value::<Vec<FormField>>(v.clone()).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.kind != FieldType::Secret)
        .collect()
}

/// A presence's `setup` against the manifest's non-secret presence fields: only declared keys, at
/// most 50, each a short string, number, boolean or list of short strings; required ones given.
pub fn check_setup(
    manifest: Option<&Value>,
    setup: Option<&Value>,
) -> Result<Option<Value>, ApiError> {
    let fields = setup_fields(manifest);
    let empty = Map::new();
    let map = match setup {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => return Err(bad_setup(vec!["setup".to_owned()])),
    };
    let mut bad: Vec<String> = Vec::new();
    if map.len() > SETUP_KEYS_MAX {
        bad.push("setup".to_owned());
    }
    let short = |s: &str| s.chars().count() <= 200 && !s.contains('\0');
    for (k, v) in map {
        let ok = fields.iter().any(|f| &f.name == k)
            && match v {
                Value::String(s) => short(s),
                Value::Bool(_) | Value::Number(_) => true,
                Value::Array(a) => {
                    a.len() <= 100 && a.iter().all(|x| x.as_str().is_some_and(short))
                }
                _ => false,
            };
        if !ok {
            bad.push(k.chars().take(64).collect());
        }
    }
    for f in &fields {
        if f.required && map.get(&f.name).is_none_or(Value::is_null) {
            bad.push(f.name.clone());
        }
    }
    if !bad.is_empty() {
        return Err(bad_setup(bad));
    }
    Ok((!map.is_empty()).then(|| Value::Object(map.clone())))
}

fn bad_setup(fields: Vec<String>) -> ApiError {
    ApiError::unprocessable("setup_invalid", "Some of the settings are not valid.")
        .with_details(json!({ "fields": fields }))
}

// ------------------------------------------------------------------ probe and attach

/// What an attach or a probe needs of the integration.
pub struct Platform<'a> {
    pub integration: &'a IntegrationRow,
    pub connector: &'a ConnectorRow,
    pub spec: PresenceConnection,
}

/// `POST /v1/agents/{agent}/presences:probe`: the account a token reads. Nothing is stored and
/// the token is never echoed.
pub async fn probe(
    s: &AppState,
    c: &Caller,
    agent: &AgentRow,
    p: &Platform<'_>,
    connection: &PresenceConnectionInput,
    search: &BTreeMap<String, String>,
) -> Result<PresenceProbe, ApiError> {
    if search.len() > CHOICE_FIELDS_MAX
        || search.iter().any(|(field, text)| {
            field.chars().count() > SEARCH_FIELD_MAX || text.chars().count() > SEARCH_MAX
        })
    {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/choices_query",
            "the search is too long",
        ));
    }
    let snap = registry::active_typed(s).await?;
    let token = match connection {
        PresenceConnectionInput::Token { token } => pasted(token)?.to_owned(),
        PresenceConnectionInput::Existing { connection_id } => {
            existing_connection(
                s,
                c,
                agent,
                &p.spec,
                snap.as_ref(),
                p.integration,
                *connection_id,
            )
            .await?
            .1
        }
    };
    let res = validate_token(
        s,
        &p.connector.id,
        p.integration,
        &token,
        Some(search),
        agent.org_id,
    )
    .await?;
    // What the connector says it cut, and what is cut here: never quietly.
    let choices_truncated = res
        .choices
        .iter()
        .take(CHOICE_FIELDS_MAX)
        .filter(|(k, v)| v.len() > CHOICES_MAX || res.choices_truncated.get(*k) == Some(&true))
        .map(|(k, _)| (k.clone(), true))
        .collect();
    let choices = res
        .choices
        .iter()
        .take(CHOICE_FIELDS_MAX)
        .map(|(k, v)| {
            let items = v
                .iter()
                .take(CHOICES_MAX)
                .map(|c| ProbeChoice {
                    value: c.value.chars().take(256).collect(),
                    label: c.label.chars().take(200).collect(),
                })
                .collect();
            (k.clone(), items)
        })
        .collect();
    let warnings = res
        .warnings
        .iter()
        .take(5)
        .map(|w| aurora_core::sanitize::one_line(w, 300))
        .collect();
    let who = account_of(res, p.integration)?;
    Ok(PresenceProbe {
        account: ProbedAccount {
            handle: aurora_core::sanitize::label(&who.handle),
            display_name: aurora_core::sanitize::label(&who.display_name),
        },
        token_expires_at: who.token_expires_at.as_deref().and_then(timestamp),
        choices,
        choices_truncated,
        warnings,
    })
}

fn timestamp(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&chrono::Utc))
}

/// The connection-backed attach (C-1185): every network check and the seal happen first; then
/// one transaction writes the connection (a pasted token), the grant when one is asked, the
/// presence and their audit rows. A failure leaves no row and no sealed value.
#[allow(clippy::too_many_arguments)]
pub async fn attach(
    s: &AppState,
    c: &Caller,
    agent: &AgentRow,
    p: &Platform<'_>,
    manifest: Option<&Value>,
    req: &AttachPresenceRequest,
) -> Result<Uuid, ApiError> {
    let input = required_connection(req.connection.as_ref())?;
    if req.fields.as_ref().is_some_and(|f| !f.is_empty()) {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/fields",
            "this platform takes the account as a connection",
        ));
    }
    let setup = check_setup(manifest, req.setup.as_ref())?;
    let snap = registry::active_typed(s).await?;
    let source = match input {
        PresenceConnectionInput::Token { token } => Source::Pasted(pasted(token)?),
        PresenceConnectionInput::Existing { connection_id } => {
            let (row, token) = existing_connection(
                s,
                c,
                agent,
                &p.spec,
                snap.as_ref(),
                p.integration,
                *connection_id,
            )
            .await?;
            Source::Existing(Box::new(row), token)
        }
    };
    // Repeated attaches are refused before any network call or seal.
    if repo::list_for_agent(&s.pool, agent.id)
        .await?
        .iter()
        .any(|x| x.integration_id == p.integration.id)
    {
        return Err(ApiError::conflict(
            "conflict",
            "The agent is already on this platform.",
        ));
    }
    let token = match &source {
        Source::Pasted(t) => *t,
        Source::Existing(_, t) => t.as_str(),
    };
    let res = validate_token(s, &p.connector.id, p.integration, token, None, agent.org_id).await?;
    let who = account_of(res, p.integration)?;
    let level = req.grant.as_ref().map(|g| g.level);
    let (prepared, connection_id) = match &source {
        Source::Pasted(t) => {
            let access = level.map(|l| levels::access_for_levels(&[l]).to_owned());
            let server = normalize_server(&p.integration.tenant_ref)
                .ok_or_else(|| ApiError::internal("The integration has no server address."))?;
            let prepared = connect::prepare_token_connection(
                s,
                c,
                agent.workspace_id,
                &TokenConnect {
                    app_id: &p.spec.app_id,
                    method_id: &p.spec.method_id,
                    credential_field: &p.spec.credential_field,
                    token: t,
                    server: &server,
                    access: access.as_deref(),
                },
            )
            .await?;
            let probed = prepared
                .metadata
                .get(&p.spec.account_metadata)
                .and_then(Value::as_str);
            if !probed.is_some_and(|x| same_account(&who.handle, x)) {
                prepared.discard(s).await;
                return Err(account_mismatch());
            }
            let id = prepared.id;
            (Some(prepared), id)
        }
        Source::Existing(row, _) => {
            let probed = row
                .metadata
                .get(&p.spec.account_metadata)
                .and_then(Value::as_str);
            if !probed.is_some_and(|x| same_account(&who.handle, x)) {
                return Err(account_mismatch());
            }
            (None, row.id)
        }
    };
    let id = Uuid::now_v7();
    let done = write_attach(
        s,
        c,
        agent,
        p,
        snap.as_ref(),
        id,
        connection_id,
        prepared.as_ref(),
        &who,
        setup.as_ref(),
        level,
    )
    .await;
    if let Err(e) = done {
        if let Some(prepared) = prepared {
            prepared.discard(s).await;
        }
        return Err(e);
    }
    Ok(id)
}

/// The one transaction of an attach: nothing here talks to the network.
#[allow(clippy::too_many_arguments)]
async fn write_attach(
    s: &AppState,
    c: &Caller,
    agent: &AgentRow,
    p: &Platform<'_>,
    snap: Option<&Snapshot>,
    id: Uuid,
    connection_id: Uuid,
    prepared: Option<&PreparedConnection>,
    who: &aurora_protocol::connector::ValidatedPresence,
    setup: Option<&Value>,
    level: Option<levels::Level>,
) -> Result<(), ApiError> {
    let mut tx = audit::begin(s).await?;
    let mut events: Vec<AuditEvent> = Vec::new();
    match prepared {
        Some(prepared) => {
            events.push(connect::write_token_connection_in_tx(s, &mut tx, c, prepared).await?);
        }
        None => {
            // The connection must still be what was checked, and cannot change under the attach.
            connections::lock_shared(&mut *tx, connection_id).await?;
            let row = connections::get(&mut *tx, connection_id)
                .await?
                .ok_or_else(not_givable)?;
            if !connection_usable(&row, &p.spec, snap, p.integration, agent.org_id)
                || row.workspace_id.is_some_and(|w| w != agent.workspace_id)
            {
                return Err(not_givable());
            }
        }
    }
    if let Some(level) = level {
        let tools = snap
            .and_then(|sn| sn.app(&p.spec.app_id))
            .map(crate::domains::apps::service::tools)
            .unwrap_or_default();
        let written = grants_service::grant_connection_in_tx(
            &mut tx,
            s,
            c,
            agent.id,
            connection_id,
            levels::expand(level, &tools),
            grants_service::Origin::ConnectJourney,
            false,
        )
        .await?;
        events.extend(written.event);
    }
    let handle = aurora_core::sanitize::one_line(who.handle.trim_start_matches('@'), 80);
    repo::insert(
        &mut *tx,
        &NewPresence {
            id,
            agent_id: agent.id,
            integration_id: p.integration.id,
            mode: "dedicated",
            status: "active",
            platform_user_ref: Some(&who.platform_user_ref),
            handle: Some(&handle),
        },
    )
    .await
    .map_err(map_insert)?;
    repo::set_connection(&mut *tx, id, connection_id, setup).await?;
    memory::bump_agent_sync(&mut tx, agent.id).await?;
    let attached = AuditEvent::by(c, "channel_presence.attach")
        .org(agent.org_id)
        .workspace(agent.workspace_id)
        .target("channel_presence", id)
        .metadata(json!({
            "integration_id": p.integration.id,
            "mode": "dedicated",
            "connection_id": connection_id,
        }));
    audit::insert_tx(&mut tx, &attached)
        .await
        .map_err(|_| audit::unavailable())?;
    audit::commit_critical_many(tx, &events).await
}

fn map_insert(e: DbError) -> ApiError {
    conflict_code(
        e,
        &[
            (AGENT_INTEGRATION_CONSTRAINT, "conflict"),
            (IDENTITY_CONSTRAINT, "conflict"),
        ],
    )
}

/// `POST /v1/presences/{id}/reattach` of a connection-backed presence: the connection's current
/// token is checked again, and the presence is active once it reads the same account.
pub async fn reattach(
    s: &AppState,
    presence: &PresenceRow,
    p: &Platform<'_>,
) -> Result<(), ApiError> {
    let connection_id = presence
        .connection_id
        .ok_or_else(|| ApiError::internal("The presence has no connection."))?;
    let snap = registry::active_typed(s).await?;
    let found = connections::get(&s.pool, connection_id).await?;
    if found.as_ref().is_some_and(limited_to_reading) {
        return Err(read_only_account());
    }
    let row = found
        .filter(|r| connection_usable(r, &p.spec, snap.as_ref(), p.integration, presence.org_id))
        .ok_or_else(|| {
            ApiError::unprocessable(
                CONNECTION_UNAVAILABLE,
                "The agent's account is not usable: check it under Accounts.",
            )
        })?;
    let token = open_credential(s, &row)
        .await?
        .get(&p.spec.credential_field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(not_givable)?;
    let res = validate_token(
        s,
        &p.connector.id,
        p.integration,
        &token,
        None,
        presence.org_id,
    )
    .await?;
    let who = account_of(res, p.integration)?;
    if presence
        .platform_user_ref
        .as_deref()
        .is_some_and(|r| r != who.platform_user_ref)
    {
        return Err(account_mismatch());
    }
    let handle = aurora_core::sanitize::one_line(who.handle.trim_start_matches('@'), 80);
    sqlx::query(
        "UPDATE channel_presences SET status='active', status_reason=NULL, platform_user_ref=$2, \
         handle=$3, updated_at=now() WHERE id=$1",
    )
    .bind(presence.id)
    .bind(&who.platform_user_ref)
    .bind(handle)
    .execute(&s.pool)
    .await
    .map_err(DbError::from)?;
    Ok(())
}

// ------------------------------------------------------------------ reads

/// The API view of presences: the stored row, and for a backed one its connection and whether the
/// host can use it right now.
pub async fn views(s: &AppState, rows: &[PresenceRow]) -> Result<Vec<Presence>, ApiError> {
    let mut out: Vec<Presence> = rows.iter().map(presences::view).collect();
    if rows.iter().all(|r| r.connection_id.is_none()) {
        return Ok(out);
    }
    let snap = registry::active_typed(s).await?;
    // A list of many presences (C-1230, C-1231) reads each connection, integration and
    // connector once, not once per row.
    let ids: Vec<Uuid> = rows.iter().filter_map(|r| r.connection_id).collect();
    let conns: HashMap<Uuid, ConnectionRow> = connections::get_many(&s.pool, &ids)
        .await?
        .into_iter()
        .map(|c| (c.id, c))
        .collect();
    let mut integrations: HashMap<Uuid, (IntegrationRow, Option<PresenceConnection>)> =
        HashMap::new();
    for (row, view) in rows.iter().zip(out.iter_mut()) {
        let Some(id) = row.connection_id else {
            continue;
        };
        let Some(conn) = conns.get(&id) else {
            continue;
        };
        view.connection = Some(PresenceConnectionRef {
            id,
            label: conn.label.clone(),
            scope: scope_of(conn),
        });
        if !presence_live(&row.status, row.status_reason.as_deref()) {
            continue;
        }
        let (integration, spec) = match integrations.entry(row.integration_id) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                let integration =
                    aurora_db::repo::channel_integrations::get(&s.pool, row.integration_id)
                        .await?
                        .ok_or_else(|| ApiError::internal("Integration vanished."))?;
                let spec = connectors::get(&s.pool, &integration.connector_id)
                    .await?
                    .as_ref()
                    .and_then(connection_spec);
                e.insert((integration, spec))
            }
        };
        let usable = spec.as_ref().is_some_and(|spec| {
            connection_usable(conn, spec, snap.as_ref(), integration, row.org_id)
        });
        if !usable {
            view.status = PresenceStatus::NeedsAttention;
            view.status_reason = Some(CONNECTION_UNAVAILABLE.to_owned());
        }
    }
    Ok(out)
}

pub fn scope_of(c: &ConnectionRow) -> ConnectionScope {
    if c.workspace_id.is_some() {
        ConnectionScope::Workspace
    } else {
        ConnectionScope::Organization
    }
}

/// `PresenceOption.connection` (C-1182): the backing app and the connections the caller may give
/// for this integration's server.
pub async fn option_spec(
    s: &AppState,
    c: &Caller,
    agent: &AgentRow,
    integration: &IntegrationRow,
    connector: &ConnectorRow,
    snap: Option<&Snapshot>,
) -> Result<Option<PresenceConnectionSpec>, ApiError> {
    let Some(spec) = connection_spec(connector) else {
        return Ok(None);
    };
    let app_name = snap
        .and_then(|sn| sn.app(&spec.app_id))
        .map_or_else(|| spec.app_id.clone(), |a| a.about.name.clone());
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM app_connections WHERE org_id = $1 AND app_id = $2 AND status = 'active' \
         AND (workspace_id IS NULL OR workspace_id = $3) ORDER BY created_at, id LIMIT 100",
    )
    .bind(agent.org_id)
    .bind(&spec.app_id)
    .bind(agent.workspace_id)
    .fetch_all(&s.pool)
    .await
    .map_err(DbError::from)?;
    let mut candidates = Vec::new();
    for id in ids {
        let Some(row) = connections::get(&s.pool, id).await? else {
            continue;
        };
        if !connection_usable(&row, &spec, snap, integration, agent.org_id)
            || crate::domains::connections::service::visible(c, s, id)
                .await
                .is_err()
        {
            continue;
        }
        candidates.push(PresenceCandidate {
            id,
            label: row.label.clone(),
            scope: scope_of(&row),
            account: row
                .metadata
                .get(&spec.account_metadata)
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
    }
    Ok(Some(PresenceConnectionSpec {
        app_id: spec.app_id,
        app_name,
        method_id: spec.method_id,
        candidates,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod server_tests {
    use super::*;

    /// Two addresses nobody can read are not the same server: no token is sent on that.
    #[test]
    fn an_unreadable_address_matches_nothing() {
        let git = || normalize_server("https://git.test");
        assert!(same_server(git(), "https://GIT.test:443/"));
        assert!(!same_server(git(), "https://other.test"));
        assert!(!same_server(git(), "git.test"));
        assert!(!same_server(None, "https://git.test"));
        assert!(!same_server(None, "git.test"));
        assert!(!same_server(normalize_server("http://git.test"), ""));
    }
}
