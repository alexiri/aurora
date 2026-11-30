use super::dto::*;
use crate::app::AppState;
use crate::audit::{self, AuditEvent};
use crate::http::auth::Caller;
use aurora_core::ApiError;
use aurora_core::token::{self, TokenPrefix};
use aurora_db::repo::agents::{self, AgentPatch, AgentRow, NewAgent};
use aurora_db::repo::{credentials, hosted};
use aurora_db::{DbError, conflict_code};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const CA_PATH: &str = "/aurora/ca.pem";
const EFFORTS: [&str; 4] = ["low", "medium", "high", "max"];
const PROACTIVE: [&str; 3] = ["ask", "allow", "off"];

fn bad(path: &str, msg: &str) -> ApiError {
    ApiError::invalid_field("Invalid agent.", path, msg)
}

pub(crate) fn name_ok(n: &str) -> Result<String, ApiError> {
    aurora_core::names::clean(n, 80).map_err(|e| bad("/name", &e.to_string()))
}

/// (C-1066) A hosted agent is created only while hosted agents are on.
pub(crate) fn hosted_enabled(state: &AppState) -> Result<(), ApiError> {
    if state.ops().hosted.enabled {
        return Ok(());
    }
    Err(ApiError::unprocessable(
        "hosted_disabled",
        "Hosted agents are disabled on this instance.",
    ))
}

/// (P4-HAR, D-122) A harness must be one `hosted.enabled_harnesses` allows (`fake` only with
/// `hosted.allow_fake_harness`); the API is the only place it is chosen.
pub(crate) fn harness_ok(state: &AppState, h: &str) -> Result<(), ApiError> {
    if crate::domains::hosted::model::allowed_harnesses(state)
        .iter()
        .any(|a| a == h)
    {
        return Ok(());
    }
    Err(ApiError::unprocessable(
        "harness_not_enabled",
        "This harness is not enabled on this instance.",
    ))
}

/// The brief limit of agent creation (C-1111's `template_too_large` uses it too).
pub(crate) const BRIEF_MAX: usize = 20_000;

pub(crate) fn brief_ok(b: &str) -> Result<(), ApiError> {
    if b.chars().count() > BRIEF_MAX {
        return Err(bad("/brief", "must be at most 20000 characters"));
    }
    Ok(())
}

/// The provider of the configured endpoint named by an explicit model choice: an explicit model
/// is stamped with provider + endpoint, or the dispatcher cannot honour it (08 §Model selection).
/// An endpoint not in the configuration stamps nothing (the override is then not usable).
fn provider_of(state: &AppState, endpoint: Option<&str>) -> Option<String> {
    state.llm().endpoint(endpoint?).map(|e| e.provider.clone())
}

const SUBAGENT_MODELS: [&str; 4] = ["inherit", "large", "medium", "small"];

/// (SEC-122, C-876) 422 `model_id_invalid { field }`.
fn model_id_ok(field: &str, id: &str) -> Result<(), ApiError> {
    if aurora_core::model_id::validate_model_id(id) {
        return Ok(());
    }
    Err(ApiError::unprocessable(
        "model_id_invalid",
        "A model id may contain only letters, digits and . _ : / @ - (1 to 200 characters).",
    )
    .with_details(serde_json::json!({ "field": field })))
}

/// The harness the agent will have after this PATCH.
fn switch_target(state: &AppState, new: &Option<String>, old: &Option<String>) -> String {
    new.clone()
        .or_else(|| old.clone())
        .unwrap_or_else(|| state.ops().hosted.default_harness.clone())
}

/// (C-1207) A PATCH's `model_roles` object: the v2 shape (anything else, a v1 body or a `subagent`
/// member, is 422 `model_roles_invalid`) with valid model ids.
fn parse_roles(v: &serde_json::Value) -> Result<ModelRoles, ApiError> {
    let roles = ModelRoles::from_request(v).ok_or_else(|| {
        ApiError::unprocessable(
            "model_roles_invalid",
            "Model sizes now name a key and a model.",
        )
    })?;
    for (i, level) in roles.set() {
        let field = format!("model_roles.{}", crate::domains::hosted::model::ROLES[i]);
        model_id_ok(&field, &level.model)?;
    }
    Ok(roles)
}

fn effort_ok(e: &str) -> Result<(), ApiError> {
    if EFFORTS.contains(&e) {
        Ok(())
    } else {
        Err(bad("/effort", "must be low, medium, high or max"))
    }
}

fn proactive_ok(e: &str) -> Result<(), ApiError> {
    if PROACTIVE.contains(&e) {
        Ok(())
    } else {
        Err(bad("/proactive_messaging", "must be ask, allow or off"))
    }
}

pub fn valid_handle(h: &str) -> bool {
    let b = h.as_bytes();
    (1..=40).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Slugify a name into a valid handle base.
pub fn derive_handle(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut out = out.trim_matches('-').to_owned();
    if !out.starts_with(|c: char| c.is_ascii_lowercase()) {
        out = format!("agent-{out}");
    }
    out.truncate(36);
    out.trim_end_matches('-').to_owned()
}

pub fn proxy_url_with(state: &AppState, token: &str) -> String {
    let base = &state.config.advertised_proxy_url;
    match base.split_once("://") {
        Some((scheme, rest)) => format!("{scheme}://x:{token}@{rest}"),
        None => format!("x:{token}@{base}"),
    }
}

pub async fn read_ca(state: &AppState) -> Result<String, ApiError> {
    let path = std::path::Path::new(&state.config.gateway_ca_dir).join("ca.pem");
    tokio::fs::read_to_string(path).await.map_err(|e| {
        tracing::warn!(error = %e, "gateway CA unreadable");
        ApiError::unavailable("gateway_ca_unavailable", "The gateway CA is not available.")
    })
}

/// Bootstrap document; `token` embeds the agent token, otherwise `<AGENT_TOKEN>`. For an agent
/// that requires context credentials (RFE-025) the proxy URL carries `<CONTEXT_TOKEN>` instead:
/// the agent token is only for minting `auc_` credentials (`aurora run` does that).
pub async fn container_config(
    state: &AppState,
    token: Option<&str>,
    byo: Option<&aurora_llm::governance::EffectiveByo>,
) -> Result<ContainerConfig, ApiError> {
    let ca_pem = read_ca(state).await?;
    let need_context = byo.is_some_and(|b| b.require_context);
    let proxy_url = proxy_url_with(
        state,
        if need_context {
            "<CONTEXT_TOKEN>"
        } else {
            token.unwrap_or("<AGENT_TOKEN>")
        },
    );
    let mut env = BTreeMap::new();
    for k in ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"] {
        env.insert(k.to_owned(), proxy_url.clone());
    }
    env.insert("NO_PROXY".into(), "localhost,127.0.0.1".into());
    let operator_cert = state.config.gateway_proxy_operator_cert;
    if !operator_cert {
        // (phase 1, RFE-002) git trusts the HTTPS proxy leg separately from the origin leg.
        env.insert("GIT_CONFIG_COUNT".into(), "1".into());
        env.insert("GIT_CONFIG_KEY_0".into(), "http.proxySSLCAInfo".into());
        env.insert("GIT_CONFIG_VALUE_0".into(), CA_PATH.to_owned());
    }
    for k in [
        "SSL_CERT_FILE",
        "NODE_EXTRA_CA_CERTS",
        "REQUESTS_CA_BUNDLE",
        "CURL_CA_BUNDLE",
        "GIT_SSL_CAINFO",
    ] {
        env.insert(k.to_owned(), CA_PATH.to_owned());
    }
    Ok(ContainerConfig {
        proxy_url,
        env,
        ca_pem,
        ca_path: CA_PATH.into(),
        proxy_ca_path: CA_PATH.into(),
        proxy_tls: operator_cert.then(|| "operator_certificate".to_owned()),
        // Placeholders only; filled once model selection exists.
        llm_env: BTreeMap::new(),
        // Credential stubs arrive with M3 apps (08 §9).
        stubs: Vec::new(),
        byo: byo.map(|b| ContainerByo {
            posture: b.posture.as_str().to_owned(),
            source_cidrs: b.source_strings(),
            require_context: b.require_context,
        }),
        notes: if need_context {
            vec![
                "This agent must use a context credential for requests that need a credential: replace <CONTEXT_TOKEN> in proxy_url with one minted by POST /v1/agent/context-credentials, or run commands through `aurora run -- <command>`, which does that for you.".to_owned(),
            ]
        } else {
            Vec::new()
        },
    })
}

pub struct Created {
    pub agent: AgentRow,
    pub token: Option<String>,
    /// (RFE-013) `expires_at` of the minted token (`None` = no maximum age applies).
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub async fn create(
    state: &AppState,
    c: &Caller,
    auth: &aurora_db::authz::WorkspaceAuth,
    org_id: Uuid,
    ws: Uuid,
    req: CreateAgentRequest,
) -> Result<Created, ApiError> {
    let name = name_ok(&req.name)?;
    // (C-1066) No kind: a hosted agent when hosted agents are on, else a BYO one.
    let kind: &str = match req.kind.as_deref() {
        Some(k @ ("byo" | "hosted")) => k,
        Some(_) => return Err(bad("/kind", "must be byo or hosted")),
        None if state.ops().hosted.enabled => "hosted",
        None => "byo",
    };
    if kind == "hosted" {
        hosted_enabled(state)?;
    }
    if kind == "byo" {
        // (phase 2, RFE-025) creation is governed by the effective BYO posture.
        let org = super::byo::org_byo(state, org_id).await?;
        let wsrow = aurora_db::repo::workspaces::get(&state.pool, ws)
            .await?
            .ok_or_else(|| ApiError::not_found("Workspace not found."))?;
        let eff = super::byo::effective(state, &org, wsrow.byo_posture.as_deref(), None);
        super::byo::require_creation(state, auth, ws, &eff).await?;
    }
    let brief = req.brief.as_deref().unwrap_or("");
    brief_ok(brief)?;
    if let Some(e) = &req.effort {
        effort_ok(e)?;
    }
    let proactive = req.proactive_messaging.as_deref().unwrap_or("ask");
    proactive_ok(proactive)?;
    let explicit = match &req.handle {
        Some(h) if !valid_handle(h) => {
            return Err(bad("/handle", "must match [a-z][a-z0-9-]{0,39}"));
        }
        Some(h) => Some(h.clone()),
        None => None,
    };
    let harness = if kind == "hosted" {
        let h = req
            .harness
            .clone()
            .unwrap_or_else(|| state.ops().hosted.default_harness.clone());
        harness_ok(state, &h)?;
        Some(h)
    } else {
        req.harness.clone()
    };

    let model_provider = provider_of(state, req.model_endpoint_id.as_deref());
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    let row = insert_in_tx(
        &mut tx,
        state,
        c,
        org_id,
        ws,
        kind,
        &name,
        explicit,
        harness,
        req.effort.as_deref(),
        proactive,
        brief,
        req.model_endpoint_id.as_deref(),
        req.model_id.as_deref(),
        model_provider.as_deref(),
    )
    .await?;
    let (tok, expires_at) = if row.kind == "byo" {
        let max = super::byo::token_max_age_days(state, &mut tx, org_id).await?;
        let (t, exp) = mint_agent_token(&mut tx, row.id, max).await?;
        (Some(t), exp)
    } else {
        (None, None)
    };
    tx.commit().await.map_err(DbError::from)?;
    Ok(Created {
        agent: row,
        token: tok,
        expires_at,
    })
}

/// The transaction body of [`create`]: the agent-limit lock and handle rules, the insert (its
/// unique violation is 409 `handle_taken`) and the kind's tail (the BYO token mint or the
/// starter grants of a new hosted agent, C-1061). P6-TPL-3's from-template route calls it
/// inside its own bigger transaction; the rules live here and nowhere else.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_in_tx(
    tx: &mut audit::Tx,
    state: &AppState,
    c: &Caller,
    org_id: Uuid,
    ws: Uuid,
    kind: &str,
    name: &str,
    explicit_handle: Option<String>,
    harness: Option<String>,
    effort: Option<&str>,
    proactive_messaging: &str,
    brief: &str,
    model_endpoint_id: Option<&str>,
    model_id: Option<&str>,
    model_provider: Option<&str>,
) -> Result<AgentRow, ApiError> {
    let (max, count) = agents::lock_org_agent_limit(tx, org_id).await?;
    if max.is_some_and(|m| count >= m) {
        return Err(ApiError::unprocessable(
            "agent_limit_reached",
            "The organization's agent limit has been reached.",
        ));
    }
    let handle = match explicit_handle {
        Some(h) => h,
        None => {
            let base = derive_handle(name);
            let mut cand = base.clone();
            let mut n = 2;
            while agents::handle_exists(&mut **tx, ws, &cand).await? {
                let suffix = format!("-{n}");
                let keep = base.len().min(40 - suffix.len());
                cand = format!("{}{suffix}", &base[..keep]);
                n += 1;
            }
            cand
        }
    };
    let row = agents::insert(
        &mut **tx,
        &NewAgent {
            id: Uuid::now_v7(),
            org_id,
            workspace_id: ws,
            handle: &handle,
            name,
            kind,
            harness: harness.as_deref(),
            model_provider,
            model_endpoint_id,
            model_id,
            effort,
            proactive_messaging,
            brief,
            created_by: c.user_id,
        },
    )
    .await
    .map_err(|e| conflict_code(e, &[(agents::HANDLE_CONSTRAINT, "handle_taken")]))?;
    if row.kind != "byo" {
        // (C-1061) A new hosted agent of the placement's default organization gets the
        // starter grants in this transaction.
        crate::domains::placement::service::apply_new_agent_starters(&mut *tx, state, &row).await?;
    }
    Ok(row)
}

/// Mints the agent's `aug_` token with `expires_at = now() + max age` (C-311).
async fn mint_agent_token(
    tx: &mut sqlx::PgConnection,
    agent_id: Uuid,
    max_age_days: Option<u32>,
) -> Result<(String, Option<chrono::DateTime<chrono::Utc>>), ApiError> {
    let t = token::generate(TokenPrefix::Gateway);
    let t = t.expose();
    let (_, exp) = credentials::insert_agent_credential(
        &mut *tx,
        agent_id,
        &token::hash(t),
        &token::display_prefix(t),
        max_age_days,
    )
    .await?;
    Ok((t.clone(), exp))
}

/// Revoke the previous agent + context credentials and mint a new token. The audit row
/// `agent.token_regenerate` is written in the same transaction (RFE-025): no audit, no new token.
pub async fn regenerate(
    state: &AppState,
    caller: &Caller,
    row: &AgentRow,
) -> Result<(String, Option<chrono::DateTime<chrono::Utc>>), ApiError> {
    let agent_id = row.id;
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    let max = super::byo::token_max_age_days(state, &mut tx, row.org_id).await?;
    credentials::revoke_for_agent(&mut *tx, agent_id, false).await?;
    let (t, expires_at) = mint_agent_token(&mut tx, agent_id, max).await?;
    let ev = AuditEvent::by(caller, "agent.token_regenerate")
        .org(row.org_id)
        .workspace(row.workspace_id)
        .target("agent", agent_id);
    audit::insert_tx(&mut tx, &ev).await.map_err(|e| {
        tracing::error!(error = %e, "agent.token_regenerate audit write failed");
        ApiError::unavailable("audit_unavailable", "The audit log is unavailable.")
    })?;
    credentials::notify_gateway_invalidate(&mut *tx, "agent", agent_id).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok((t, expires_at))
}

/// `PUT /v1/agents/{agent}/byo`: the agent's own source list and require-context flag, with the
/// audit row in the same transaction.
pub async fn put_byo(
    state: &AppState,
    caller: &Caller,
    row: &AgentRow,
    req: &super::byo::PutByoRequest,
) -> Result<AgentRow, ApiError> {
    if row.kind != "byo" {
        return Err(ApiError::unprocessable(
            "not_byo",
            "Source lists and context-credential requirements apply to BYO agents only.",
        ));
    }
    let org = super::byo::org_byo(state, row.org_id).await?;
    let list = match &req.source_cidrs {
        None => None,
        Some(l) => {
            let inherited = super::byo::inherited_list(state, &org);
            Some(super::byo::validate_source_list(l, inherited.as_deref())?)
        }
    };
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    let updated = agents::set_byo_settings(&mut *tx, row.id, list.as_deref(), req.require_context)
        .await?
        .ok_or_else(|| ApiError::not_found("Agent not found."))?;
    let ev = AuditEvent::by(caller, "agent.byo_settings.update")
        .org(row.org_id)
        .workspace(row.workspace_id)
        .target("agent", row.id)
        .metadata(serde_json::json!({
            "source_cidrs": list,
            "previous_source_cidrs": row.byo_source_cidrs,
            "require_context": req.require_context,
            "previous_require_context": row.byo_require_context,
        }));
    audit::insert_tx(&mut tx, &ev).await.map_err(|e| {
        tracing::error!(error = %e, "agent.byo_settings.update audit write failed");
        ApiError::unavailable("audit_unavailable", "The audit log is unavailable.")
    })?;
    credentials::notify_gateway_invalidate(&mut *tx, "agent", row.id).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(updated)
}

pub async fn patch(
    state: &AppState,
    c: &Caller,
    id: Uuid,
    req: &PatchAgentRequest,
) -> Result<AgentRow, ApiError> {
    let name = req.name.as_deref().map(name_ok).transpose()?;
    if let Some(b) = &req.brief {
        brief_ok(b)?;
    }
    if let Some(e) = &req.effort {
        effort_ok(e)?;
    }
    if let Some(p) = &req.proactive_messaging {
        proactive_ok(p)?;
    }
    if req.resource_overrides.is_some() && !c.is_instance_admin {
        return Err(ApiError::forbidden(
            "Only instance administrators can set resource overrides.",
        ));
    }
    if let Some(h) = &req.harness {
        harness_ok(state, h)?;
    }
    if let Some(m) = &req.model_id {
        model_id_ok("model_id", m)?;
    }
    if let Some(s) = &req.subagent_model
        && !SUBAGENT_MODELS.contains(&s.as_str())
    {
        return Err(bad(
            "/subagent_model",
            "must be inherit, large, medium or small",
        ));
    }
    let mut tx = state.pool.begin().await.map_err(DbError::from)?;
    // (P4-HAR, D-122) A harness switch: lock the agent, refuse during a turn, and after the
    // update give every conversation a fresh session, queue the purge of the old ones and
    // restart the computer so it boots with the new adapter.
    let current = sqlx::query_as::<_, (String, Option<String>, Uuid, Uuid)>(
        "SELECT kind, harness, org_id, workspace_id FROM agents WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(DbError::from)?
    .ok_or_else(|| ApiError::not_found("Agent not found."))?;
    let switch_from = match (&req.harness, current.0.as_str()) {
        (Some(new), "hosted") => {
            let old = current
                .1
                .clone()
                .unwrap_or_else(|| state.ops().hosted.default_harness.clone());
            (*new != old).then_some(old)
        }
        _ => None,
    };
    if switch_from.is_some() && !hosted::active_turns_of_agent(&mut tx, id).await?.is_empty() {
        return Err(ApiError::conflict(
            "turn_active",
            "The agent's harness cannot change while a turn is running.",
        ));
    }
    let model_provider = provider_of(state, req.model_endpoint_id.as_deref());
    // (P5-MODELS-1, C-1207) Sizes are checked against the default selection the agent will have, with
    // the same readiness a turn uses; stored as the set sizes only.
    let roles_json = match &req.model_roles {
        Some(Some(body)) => {
            if current.0 != "hosted" {
                return Err(bad("/model_roles", "only hosted agents have model roles"));
            }
            let roles = parse_roles(body)?;
            let stored = roles.to_json();
            if let Some(stored) = &stored {
                let harness = switch_target(state, &req.harness, &current.1);
                let levels: Vec<(usize, Uuid, &str)> = roles
                    .set()
                    .map(|(i, l)| (i, l.secret_id, l.model.as_str()))
                    .collect();
                crate::domains::hosted::model::check_levels(
                    state,
                    &mut tx,
                    (id, current.2, current.3, &harness),
                    &crate::domains::hosted::model::NewDefault {
                        provider: model_provider.as_deref(),
                        endpoint_id: req.model_endpoint_id.as_deref(),
                        model_id: req.model_id.as_deref(),
                    },
                    &levels,
                    stored,
                )
                .await?;
            }
            Some(stored)
        }
        Some(None) => Some(None),
        None => None,
    };
    // (P6-CHL-1, D-536, C-1225) The channel member limit, at most the workspace's effective
    // value, written with its audit row. Before the update, whose row is the answer.
    if let Some(v) = req.channel_max_members {
        use crate::domains::channels::{space_rule_routes, space_rules};
        let (org, workspace) = (current.2, current.3);
        let above = space_rules::Levels {
            org: Some(org),
            workspace: Some(workspace),
            agent: None,
        };
        let ceiling =
            space_rules::member_limit(&state.pool, state.ops().channels.max_members, above).await?;
        let after = v
            .map(|n| space_rule_routes::checked_limit("/channel_max_members", n, ceiling))
            .transpose()?;
        let before = aurora_db::repo::channel_space_rules::agent_limit(&mut *tx, id).await?;
        agents::set_channel_max_members(&mut *tx, id, after).await?;
        let row = space_rule_routes::limit_event(
            AuditEvent::by(c, "channel_limits.update")
                .org(org)
                .workspace(workspace)
                .target("agent", id),
            "agent",
            before,
            after,
        );
        crate::domains::tenancy::service::insert_limit_row(&mut tx, &row).await?;
    }
    let updated = agents::update(
        &mut *tx,
        id,
        &AgentPatch {
            name: name.as_deref(),
            brief: req.brief.as_deref(),
            harness: req.harness.as_deref(),
            model_provider: model_provider.as_deref(),
            model_endpoint_id: req.model_endpoint_id.as_deref(),
            model_id: req.model_id.as_deref(),
            effort: req.effort.as_deref(),
            proactive_messaging: req.proactive_messaging.as_deref(),
            resource_overrides: req.resource_overrides.as_ref(),
            model_roles: roles_json.as_ref().map(Option::as_ref),
            subagent_model: req.subagent_model.as_deref(),
            narration_cards: req.narration_cards,
        },
    )
    .await?;
    if let Some(old) = &switch_from {
        // (C-826) Ended here, not inside the repository call, so that the notices and the metric
        // are written (the repository's own call then finds nothing).
        crate::domains::approvals::resume::end_parked(
            &mut tx,
            aurora_db::repo::approvals::Scope::Agent(id),
            "session_reset",
        )
        .await?;
        aurora_db::repo::lifecycle::switch_harness_sessions(&mut tx, id, old).await?;
        hosted::request_restart(&mut tx, id).await?;
        crate::domains::conversations::service::notify_work(&mut tx).await?;
    }
    tx.commit().await.map_err(DbError::from)?;
    if let Some(n) = &name {
        // Dedicated channel bots follow the agent's name (best effort: the patch succeeded).
        if let Err(e) = crate::domains::channels::presences::on_agent_renamed(state, id, n).await {
            tracing::warn!(error = %e.message(), agent_id = %id, "presence.rename not queued");
        }
    }
    Ok(updated)
}

pub async fn delete(state: &AppState, id: Uuid) -> Result<(), ApiError> {
    use crate::domains::channels::deprovision::{self, Scope};
    // Self-contained deprovision ops (RFE-024): credential copies sealed first (a seal failure
    // refuses the delete with 503), the ops committed with the delete, before the cascade.
    let mut dep = deprovision::prepare(state, Scope::Agent(id)).await?;
    let mut refs = Vec::new();
    let mut token_discards = crate::domains::user_tokens::custody::Discards::default();
    let done = async {
        let mut tx = state.pool.begin().await.map_err(DbError::from)?;
        credentials::revoke_for_agent(&mut *tx, id, true).await?;
        dep.enqueue(&mut tx).await?;
        // (P4-UTOK, D-284(a)) Every grant of a person's token to this agent ends with it: the
        // agent's pending posts as that person are cancelled in this transaction.
        token_discards = crate::domains::user_tokens::end::for_agent(
            &mut tx,
            id,
            &crate::audit::AuditActor::system("agent-delete"),
        )
        .await?;
        // (FIX-122) The agent's webhook secrets and dedicated-presence credentials lose their
        // rows with the cascade: collect the refs now, discard the stored values after the
        // commit (a failed discard is logged; the row and every reference are already gone).
        if let Some(row) = agents::get(&mut *tx, id).await? {
            refs = aurora_db::repo::orgs::agent_owned_refs(&mut tx, row.org_id, None, Some(id))
                .await?;
        }
        // (FIX-097) The agent's grants cascade without touching their compiled rules: remove
        // those first, or they stay in the policy as rules of a source that no longer exists.
        aurora_db::repo::derived_rules::delete_for_agent_grants(&mut *tx, id).await?;
        // (P4-011B-2, C-826) Parked approvals and `ready` grants of the agent end with it.
        crate::domains::approvals::resume::end_parked(
            &mut tx,
            aurora_db::repo::approvals::Scope::Agent(id),
            "access_removed",
        )
        .await?;
        agents::delete(&mut *tx, id).await?;
        // (13 §5.14) What the agent had queued on an instance integration goes nowhere.
        crate::domains::connectors::ops::drop_unserved(&mut tx, None).await?;
        credentials::notify_gateway_invalidate(&mut *tx, "agent", id).await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok::<_, ApiError>(())
    }
    .await;
    if let Err(e) = done {
        dep.rollback(state).await;
        return Err(e);
    }
    dep.committed(state).await;
    token_discards.run(state).await;
    crate::domains::tenancy::service::discard_managed(state, refs).await;
    Ok(())
}

/// Sanitize a context label: strip control characters, trim, 1..=128 chars.
pub fn sanitize_label(l: &str) -> Result<String, ApiError> {
    let s: String = l.chars().filter(|c| !c.is_control()).collect();
    let s = s.trim().to_owned();
    if !(1..=128).contains(&s.chars().count()) {
        return Err(ApiError::invalid_field(
            "Invalid context credential.",
            "/label",
            "must be 1-128 characters",
        ));
    }
    Ok(s)
}

pub async fn mint_context(
    state: &AppState,
    agent_id: Uuid,
    req: ContextCredentialRequest,
) -> Result<ContextCredential, ApiError> {
    let label = sanitize_label(&req.label)?;
    let ttl = req.ttl_secs.unwrap_or(3600);
    if !(60..=86400).contains(&ttl) {
        return Err(ApiError::invalid_field(
            "Invalid context credential.",
            "/ttl_secs",
            "must be between 60 and 86400",
        ));
    }
    if let Some(conv) = req.conversation_id
        && !credentials::conversation_of_agent(&state.pool, conv, agent_id).await?
    {
        return Err(ApiError::not_found("Conversation not found."));
    }
    let t = token::generate(TokenPrefix::Context);
    let t = t.expose();
    let (_, exp) = credentials::insert_context_credential(
        &state.pool,
        agent_id,
        req.conversation_id,
        &token::hash(t),
        &token::display_prefix(t),
        &label,
        ttl,
    )
    .await?;
    Ok(ContextCredential {
        credential: t.clone(),
        expires_at: exp,
        proxy_url: proxy_url_with(state, t),
    })
}
