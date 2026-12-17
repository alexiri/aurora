//! The MITM-lane `RequestHandler`: resolution, credential selection, policy
//! decision, injection, guidance and request log (docs/06 steps 4, 6, 7, 11, 14, 15).
//!
//! Composition: [`PolicyHandler`] = [`Resolver`] (cached policy view and
//! candidates), [`PlaintextCache`] (lazy plaintext, after the decision),
//! `MemoryCounter` (rate limits) and [`RequestLog`].

use crate::account_health::{AccountHealth, AccountId, Observed};
use crate::apps::{self, Cand, Exec, Pick};
use crate::auth::{CredentialKind, RequestIdentity as Ident};
use crate::db::{DbAuthorizer, DbEndpoint, DbOpenError, DbOpened, DbVerdict};
use crate::governance::{BackstopInfo, Governance};
use crate::hold::{HoldOutcome, HoldRequest, Holds};
use crate::inject::{self, Target};
use crate::links::Links;
use crate::mechanisms;
use crate::pipeline::{
    AnswerFilter, OpenLaneDecision, Outcome, PipelineRequest, PostHook, PreparedRequest,
    RequestHandler, Retry, TunnelReport,
};
use crate::plaintext::{PlaintextCache, PlaintextError};
use crate::ratelimit::{Peeked, RuleCounters, Settled};
use crate::refresh::{RefreshError, TokenManager};
use crate::reqlog::{RequestDecision, RequestLog, Row};
use crate::resolve::{ResolvedHost, Resolver, SecretCand};
use crate::{Body, BoxError, guidance};
use aurora_core::ApiError;
use aurora_core::limits::{APPROVAL_BODY_PEEK, CONDITION_BODY_BUFFER};
use aurora_db::repo::gateway as repo;
use aurora_llm::governance::{OpenLaneAdmission, OpenLanePosture};
use aurora_policy::eval::{BlockReason, Decision, MemoryCounter, RateCounter, Verdict, Via};
use aurora_policy::{Credential, RequestFacts, RequestIdentity, evaluate, selected_candidates};
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use http::{HeaderMap, Response, StatusCode};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const TOUCH_INTERVAL: Duration = Duration::from_secs(60);

pub struct PolicyHandler {
    resolver: Arc<Resolver>,
    plaintext: Arc<PlaintextCache>,
    counters: Arc<MemoryCounter>,
    /// (P4-CNT, D-119) shared rule quotas; per replica (`counters` above) when not configured.
    rate: RuleCounters,
    log: Arc<RequestLog>,
    external_url: String,
    holds: Option<Arc<Holds>>,
    /// Churn column updates; `None` disables them (tests).
    touch_pool: Option<aurora_db::PgPool>,
    touched: Mutex<HashMap<Uuid, Instant>>,
    /// (P5-UX-14, C-985) What was last recorded per account about its credential's health.
    account_health: Arc<AccountHealth>,
    governance: Option<Arc<Governance>>,
    tokens: Option<Arc<TokenManager>>,
    summarizer: Option<Arc<dyn crate::summarize_client::Summarizer>>,
    /// Body prefix buffered for condition evaluation (`gateway.condition_body_bytes`); a live
    /// setting (SET-5), read once per request.
    condition_body_limit: std::sync::atomic::AtomicUsize,
    /// (RFE-014) Outage state: churn writes are skipped and refresh failures map to
    /// `gateway_degraded` while the database is unreachable.
    health: Option<Arc<crate::health::Health>>,
    /// (FIX-104, D-180) `gateway.insecure_loopback_injection`, tests only: package host claims
    /// are injected over any scheme and port when the destination is a loopback address.
    insecure_loopback_injection: bool,
    /// (P4-LLM-2, C-807) Mints the credential of the minted LLM modes; `None` refuses them (502
    /// `credential_unavailable`, `kind: llm_mint`).
    llm_mint: Option<Arc<crate::llm_mint::LlmMint>>,
    /// (P5-ICS, D-273) Bodies of secret links, answered after admission (registered with the
    /// invalidation hub by the binary).
    link_cache: Arc<crate::seclink::LinkCache>,
    /// (P5-WEBHOOK-2, C-912) The instance ceilings of the outgoing-webhook send limits (per
    /// minute, per day); replaced live when the `outgoing_webhooks` settings change.
    webhook_ceiling: Arc<arc_swap::ArcSwap<(u32, u32)>>,
    /// (P6-CARD-1) Sends the reads behind approval cards; `None` (tests, a build without it)
    /// leaves every lookup "not verified" and nothing is read.
    card_runner: Option<Arc<crate::lookup::Runner>>,
    /// (FIX-339) What was found of pasted tokens' scopes (`apps[].refuse.token_scopes`).
    token_verdicts: Arc<refuse::Verdicts>,
}

mod card_lookups;
mod link;
pub(crate) mod refuse;
pub(crate) use card_lookups::{
    read_tool_accepts, refusal as card_refusal, unshown_code, unshown_refusal,
};

pub struct PolicyHandlerParts {
    pub resolver: Arc<Resolver>,
    pub plaintext: Arc<PlaintextCache>,
    pub log: Arc<RequestLog>,
    pub external_url: String,
    /// Approval holds; `None` fails needs-approval requests closed (503).
    pub holds: Option<Arc<Holds>>,
    pub touch_pool: Option<aurora_db::PgPool>,
}

fn cred_kind(k: CredentialKind) -> &'static str {
    match k {
        CredentialKind::Agent => "agent",
        CredentialKind::Boot => "boot",
        CredentialKind::Context => "context",
    }
}

/// Per-request facts shared by the log row and the post hook.
/// What an agent is told besides the usual answer when a hold on a request that has no
/// description was denied or expired.
const RAW_CARD_SENTENCE: &str = " This request has no description in Aurora, so a person has to read the raw request to decide, every time. If what you want has a named operation, use it instead (`aurora-agent search <words>`): those are shown in plain words and a person can allow them ahead of time.";

pub(crate) struct AppWords<'a> {
    id: Option<&'a str>,
    name: Option<&'a str>,
    /// The named route a near miss nearly took, in words (its card's title).
    near: Option<&'a str>,
}

impl AppWords<'_> {
    const NONE: AppWords<'static> = AppWords {
        id: None,
        name: None,
        near: None,
    };
}

struct Ctx {
    identity: Arc<Ident>,
    lane: &'static str,
    method: String,
    host: String,
    path: String,
    started: Instant,
    secret_id: Option<Uuid>,
    decision: RequestDecision,
    rule: Option<(Uuid, String)>,
    injected: i16,
    app_id: Option<String>,
    tool_id: Option<String>,
    /// (P6-GL2-1) The route of the tool the request took (the tool's id for a tool without
    /// routes): audit only, no decision reads it.
    route_id: Option<String>,
    /// (P5-MODELS-2, C-880) the model an LLM request with an injected key asked for (audit only).
    llm_model: Option<String>,
    connection_id: Option<Uuid>,
    /// (P4-CNT, D-119) the rate-limit count of this request came from the local fallback because
    /// the shared counter backend was unreachable: the row carries `counter_fallback`.
    counter_fallback: bool,
    /// (P4-011B, C-827) the approval this request was held, parked or resumed under.
    approval_id: Option<Uuid>,
    /// (P4-011B, C-827) a parked approval's grant was consumed by this request.
    resumed: bool,
}

impl Ctx {
    fn row(&self, status: u16, upstream: Option<u16>, error_code: Option<&str>) -> Row {
        let i = &self.identity;
        Row {
            id: Uuid::now_v7(),
            ts: chrono::Utc::now(),
            org_id: i.org_id,
            workspace_id: i.workspace_id,
            agent_id: i.agent_id,
            conversation_id: i.conversation_id,
            turn_id: i.turn_id,
            credential_kind: cred_kind(i.kind),
            lane: self.lane,
            method: self.method.clone(),
            host: self.host.clone(),
            path: self.path.clone(),
            app_id: self.app_id.clone(),
            tool_id: self.tool_id.clone(),
            route_id: self.route_id.clone(),
            connection_id: self.connection_id,
            secret_id: self.secret_id,
            decision: self.decision,
            rule_logical_id: self.rule.as_ref().map(|r| r.0),
            rule_name: self.rule.as_ref().map(|r| r.1.clone()),
            upstream_status: upstream.map(i32::from),
            status: i32::from(status),
            error_code: error_code
                .map(str::to_owned)
                .or_else(|| self.counter_fallback.then(|| "counter_fallback".to_owned())),
            injected: self.injected,
            latency_ms: i32::try_from(self.started.elapsed().as_millis()).unwrap_or(i32::MAX),
            bytes_up: 0,
            bytes_down: 0,
            context_label: i.context_label.clone(),
            speaker_user_id: i.speaker_user_id,
            approval_id: self.approval_id,
            resumed: self.resumed,
            llm_model: self.llm_model.clone(),
        }
    }
}

struct Hook {
    ctx: Ctx,
    log: Arc<RequestLog>,
    /// Guidance for an upstream 401/403 when nothing was injected.
    fallback: Fallback,
    /// `registry_token_challenge`: let anonymous registry token flows proceed.
    passthrough_challenge: bool,
    create_secret_url: String,
    manage_url: String,
    /// (C-959) The journey's deep link for the requesting agent and the matched app.
    connect_url: String,
    /// (C-959) The workspace-level connect link, for people who start from the workspace.
    connect_url_workspace: String,
    /// (FIX-153, C-893) The requesting agent's Access tab.
    access_url: String,
    /// (FIX-153, C-892) The matched app's id and display name, for LDAP refusals.
    app: Option<AppRef>,
    /// Step 14 origin backstop for an injected LLM key.
    backstop: Option<(Arc<Governance>, BackstopInfo)>,
    /// Injected values placed in the URL (FIX-104).
    echo: Vec<Vec<u8>>,
    /// (lane review 2026-11-25) What the matched tool lets of its answer reach any caller.
    answer: Option<AnswerFilter>,
    /// (P4-LLM-1, C-808) `(provider, endpoint id)` of an injected LLM key: the response is classified for the
    /// request log and `aurora_gateway_llm_upstream_total`.
    llm: Option<(String, String)>,
    /// (P5-UX-14, C-985) Where to record what an upstream answer shows about the injected account;
    /// `None` while the database is unreachable and in tests without a pool.
    account_health: Option<(Arc<AccountHealth>, aurora_db::PgPool)>,
    /// (FIX-295) Set by the stale-code retry when it has already recorded why this answer stands:
    /// the answer then says nothing more about the account.
    health_told: Arc<AtomicBool>,
}

impl Hook {
    /// (FIX-154, C-897) The matched app `app_id` is credential-free.
    fn credential_free(&self, app_id: &str) -> bool {
        matches!(&self.app, Some((id, _, true)) if id == app_id)
    }

    /// The `app_not_connected` refusal (C-893, C-897): a credential-free app leads with the
    /// agent's Access tab, any other with the connect link.
    fn not_connected(
        status: StatusCode,
        app_id: &str,
        free: bool,
        connect_url: &str,
        connect_url_workspace: &str,
        access_url: &str,
    ) -> ApiError {
        let msg = if free {
            format!(
                "{app_id} is not connected in this workspace. A workspace owner can give this agent access on its Access tab: {access_url}"
            )
        } else {
            format!(
                "{app_id} is not connected in this workspace. Connect it at {connect_url}, then give this agent access"
            )
        };
        ApiError::new(status, "app_not_connected", msg).with_details(json!({
            "app_id": app_id, "connect_url": connect_url,
            "connect_url_workspace": connect_url_workspace, "access_url": access_url
        }))
    }
}

impl PostHook for Hook {
    fn echo_needles(&self) -> Vec<Vec<u8>> {
        self.echo.clone()
    }

    fn answer_filter(&self) -> Option<&AnswerFilter> {
        self.answer.as_ref()
    }

    fn wire_context(&self) -> crate::wire::Decided {
        crate::wire::Decided {
            decision: self.ctx.decision.as_str().to_owned(),
            app_id: self.ctx.app_id.clone().unwrap_or_default(),
            tool_id: self.ctx.tool_id.clone().unwrap_or_default(),
            connection_id: self
                .ctx
                .connection_id
                .map(|c| c.to_string())
                .unwrap_or_default(),
        }
    }

    fn ldap_refusal(&self) -> Option<ApiError> {
        let name = |id: &str| match &self.app {
            Some((aid, n, _)) if aid == id => n.clone(),
            _ => id.to_owned(),
        };
        let err = match &self.fallback {
            Fallback::Ungranted(kind, app_id) if kind == "connection" => {
                let n = name(app_id);
                ApiError::new(
                    StatusCode::FORBIDDEN,
                    "ldap_no_connection",
                    format!(
                        "This agent has not been given access to {n}. A workspace owner can give it on the agent's Access tab: {}",
                        self.access_url
                    ),
                )
                .with_details(json!({
                    "app_id": app_id, "app_name": n, "reason": "not_granted",
                    "access_url": self.access_url
                }))
            }
            Fallback::NotConnected(app_id) => {
                let n = name(app_id);
                // (FIX-154, C-897) Nothing to sign in to: the fix is the agent's Access tab.
                let msg = if self.credential_free(app_id) {
                    format!(
                        "{n} is not connected in this workspace. A workspace owner can give this agent access on its Access tab: {}",
                        self.access_url
                    )
                } else {
                    format!(
                        "{n} is not connected in this workspace. A workspace owner can connect it at {} and give this agent access.",
                        self.connect_url
                    )
                };
                ApiError::new(StatusCode::FORBIDDEN, "ldap_no_connection", msg).with_details(
                    json!({
                        "app_id": app_id, "app_name": n, "reason": "not_connected",
                        "connect_url": self.connect_url,
                        "connect_url_workspace": self.connect_url_workspace,
                        "access_url": self.access_url
                    }),
                )
            }
            _ => ApiError::new(
                StatusCode::FORBIDDEN,
                "ldap_no_connection",
                "No installed directory app serves this host.",
            )
            .with_details(json!({ "reason": "no_app" })),
        };
        Some(err)
    }

    fn on_response(
        self: Box<Self>,
        status: StatusCode,
        headers: &HeaderMap,
    ) -> Option<Response<Body>> {
        let mut ctx = self.ctx;
        let mut replacement = None;
        let mut code = None;
        if let Some((g, b)) = &self.backstop
            && ctx.injected > 0
            && let Some(err) = g.backstop(b, headers)
        {
            ctx.decision = RequestDecision::GovernanceRefused;
            code = Some(err.code().to_owned());
            let r = guidance::response(&err);
            self.log
                .record(ctx.row(r.status().as_u16(), Some(status.as_u16()), code.as_deref()));
            return Some(r);
        }
        // (P5-UX-14, C-985) What the answer shows about the account whose credential was injected: a 401 is
        // `rejected`, a later 2xx or 3xx is `ok`, a 403 nothing. Informational; the answer is never altered.
        if ctx.injected > 0
            && !self.health_told.load(Ordering::Relaxed)
            && let Some((h, pool)) = &self.account_health
            && let Some(account) = ctx
                .connection_id
                .map(AccountId::Connection)
                .or_else(|| ctx.secret_id.map(AccountId::Secret))
        {
            h.observe(pool, account, status.as_u16());
        }
        // (P4-LLM-1, C-808) Classify an injected LLM request's answer by status (and Bedrock's error-type header):
        // the request log's `error_code` and the upstream metric. Never reads a body, never alters the answer.
        if let Some((provider, endpoint)) = &self.llm
            && ctx.injected > 0
        {
            let class = if status.is_success() {
                "ok"
            } else {
                let error_type = (provider == "bedrock")
                    .then(|| {
                        headers
                            .get("x-amzn-errortype")
                            .and_then(|v| v.to_str().ok())
                    })
                    .flatten();
                let c = aurora_llm::classify(provider, status.as_u16(), error_type);
                code = c.error_code().map(str::to_owned);
                c.as_str()
            };
            metrics::counter!(
                "aurora_gateway_llm_upstream_total",
                "provider" => provider.clone(),
                "endpoint" => endpoint.clone(),
                "class" => class
            )
            .increment(1);
        }
        let challenge = self.passthrough_challenge
            && status.as_u16() == 401
            && headers
                .get(http::header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("bearer"));
        if ctx.injected == 0 && matches!(status.as_u16(), 401 | 403) && !challenge {
            let err = match &self.fallback {
                Fallback::Ungranted(kind, provider) => ApiError::new(
                    status,
                    "access_restricted",
                    format!(
                        "The upstream rejected the request. This workspace holds a credential for {} that this agent has not been granted. Ask a workspace owner to give this agent access: {}",
                        ctx.host, self.access_url
                    ),
                )
                .with_details(json!({
                    "kind": kind, "provider": provider, "manage_url": self.manage_url,
                    "access_url": self.access_url
                })),
                Fallback::Disabled(app_id) => ApiError::new(
                    status,
                    "access_restricted",
                    format!(
                        "The upstream rejected the request. The connection for {app_id} is disabled. Ask a workspace admin to enable it: {}",
                        self.manage_url
                    ),
                )
                .with_details(json!({
                    "kind": "connection", "provider": app_id, "reason": "disabled",
                    "manage_url": self.manage_url
                })),
                Fallback::NotConnected(app_id) => Hook::not_connected(
                    status,
                    app_id,
                    matches!(&self.app, Some((id, _, true)) if id == app_id),
                    &self.connect_url,
                    &self.connect_url_workspace,
                    &self.access_url,
                ),
                Fallback::PathUnserved => ApiError::new(
                    status,
                    "app_path_unserved",
                    format!(
                        "No installed app serves this path on {}. Check the request path.",
                        ctx.host
                    ),
                )
                .with_details(json!({ "host": ctx.host })),
                Fallback::NotFound => ApiError::new(
                    status,
                    "credential_not_found",
                    format!(
                        "The upstream rejected the request and Aurora holds no credential for {}. Store one at {}",
                        ctx.host, self.create_secret_url
                    ),
                )
                .with_details(json!({ "create_secret_url": self.create_secret_url })),
            };
            code = Some(err.code().to_owned());
            replacement = Some(guidance::response(&err));
        }
        self.log
            .record(ctx.row(status.as_u16(), Some(status.as_u16()), code.as_deref()));
        replacement
    }

    fn on_error(self: Box<Self>, err: &ApiError) {
        let mut ctx = self.ctx;
        ctx.decision = RequestDecision::Error;
        self.log
            .record(ctx.row(err.status().as_u16(), None, Some(err.code())));
    }
}

/// What to tell the agent when the upstream rejects an uncredentialed request.
enum Fallback {
    Ungranted(String, String),
    Disabled(String),
    NotConnected(String),
    PathUnserved,
    NotFound,
}

/// The matched app (for refusals that name it): id, display name and whether it is
/// credential-free (FIX-154, C-895), so its refusals lead with the Access tab.
type AppRef = (String, String, bool);

fn app_label(m: Option<&apps::AppMatch<'_>>) -> Option<AppRef> {
    m.map(|m| {
        (
            m.app.app_id.clone(),
            m.app.about.name.clone(),
            aurora_registry::credential_free::entry_is_credential_free(m.app),
        )
    })
}

fn facts_identity(i: &Ident) -> RequestIdentity {
    RequestIdentity {
        agent_id: i.agent_id,
        speaker_user_id: i.speaker_user_id,
        speaker_group_ids: i.speaker_group_ids.clone(),
    }
}

/// (P4-011B-1, `07 §Park and resume` eligibility 4) Does the decision not depend on who is
/// speaking? The resume turn is a system turn without a speaker, so the evaluator is run again
/// with the speaker and its groups removed: it must select the same credentials and give the
/// same verdict from the same requiring rule. Anything else is held, never parked. (Without a
/// speaker the two runs are the same run: nothing to check.)
fn speaker_independent(
    rv: &ResolvedHost,
    facts: &RequestFacts,
    d: &Decision,
    selected: &HashSet<aurora_policy::CredentialKey>,
    creds: &[Credential],
    agent_id: Uuid,
) -> bool {
    if facts.identity.speaker_user_id.is_none() && facts.identity.speaker_group_ids.is_empty() {
        return true;
    }
    let anon = RequestIdentity {
        agent_id,
        speaker_user_id: None,
        speaker_group_ids: Vec::new(),
    };
    if selected_candidates(rv.all_rules(), &anon, creds) != *selected {
        return false;
    }
    let mut again = facts.clone();
    again.identity = anon;
    let d2 = evaluate(&rv.org_policy, &rv.ws_policy, &again, &NoCount);
    d2.verdict == Verdict::NeedsApproval
        && d2.deciding_rule().map(|r| r.logical_id) == d.deciding_rule().map(|r| r.logical_id)
}

/// Reads up to `limit` bytes of the body; returns the prefix, `truncated`, and a
/// body that replays the prefix followed by the rest.
pub(crate) async fn buffer_prefix(mut body: Body, limit: usize) -> (Bytes, bool, Body) {
    let mut buf = BytesMut::new();
    let mut ended = false;
    let mut failed = None;
    while buf.len() < limit {
        match body.frame().await {
            None => {
                ended = true;
                break;
            }
            Some(Ok(f)) => {
                if let Ok(d) = f.into_data() {
                    buf.extend_from_slice(&d);
                }
            }
            Some(Err(e)) => {
                failed = Some(e);
                break;
            }
        }
    }
    let all = buf.freeze();
    let prefix = all.slice(..all.len().min(limit));
    let truncated = !ended || all.len() > limit;
    let replay = replay_body(all, ended, failed, body);
    (prefix, truncated, replay)
}

/// (FIX-166, D-368) The body that replays `read` (everything taken from `rest` so far) followed by
/// the rest. A body that **ended** keeps the framing it arrived with: empty stays empty (an h2
/// request stays END_STREAM on HEADERS, an h1 one gets no `Transfer-Encoding`), a whole body has an
/// exact size (`Content-Length`). Only a body that did not end (cut off by the limit, or failed)
/// is a stream of unknown length.
pub(crate) fn replay_body(read: Bytes, ended: bool, failed: Option<BoxError>, rest: Body) -> Body {
    if ended {
        return if read.is_empty() {
            crate::empty_body()
        } else {
            crate::full_body(read)
        };
    }
    let head = futures::stream::once(async move { Ok::<_, BoxError>(Frame::data(read)) });
    let tail: futures::stream::BoxStream<'static, Result<Frame<Bytes>, BoxError>> =
        if let Some(e) = failed {
            futures::stream::once(async move { Err(e) }).boxed()
        } else {
            futures::stream::unfold(rest, |mut b| async move { b.frame().await.map(|f| (f, b)) })
                .boxed()
        };
    StreamBody::new(head.chain(tail)).boxed_unsync()
}

impl PolicyHandler {
    pub fn new(p: PolicyHandlerParts) -> Self {
        Self {
            resolver: p.resolver,
            plaintext: p.plaintext,
            counters: Arc::new(MemoryCounter::new()),
            rate: RuleCounters::local(),
            log: p.log,
            external_url: p.external_url.trim_end_matches('/').to_owned(),
            holds: p.holds,
            touch_pool: p.touch_pool,
            touched: Mutex::new(HashMap::new()),
            account_health: Arc::new(AccountHealth::new()),
            governance: None,
            tokens: None,
            summarizer: None,
            condition_body_limit: std::sync::atomic::AtomicUsize::new(CONDITION_BODY_BUFFER),
            health: None,
            insecure_loopback_injection: false,
            llm_mint: None,
            link_cache: Arc::new(crate::seclink::LinkCache::default()),
            webhook_ceiling: Arc::new(arc_swap::ArcSwap::from_pointee((30, 500))),
            card_runner: None,
            token_verdicts: Arc::default(),
        }
    }

    /// (FIX-339) Reads and judges pasted tokens' scopes, on the gateway's own guarded reads.
    fn scope_gate(&self) -> refuse::ScopeGate {
        refuse::ScopeGate {
            runner: self.card_runner.clone(),
            verdicts: self.token_verdicts.clone(),
            pool: self.touch_pool.clone(),
        }
    }

    /// (P5-WEBHOOK-2) The live cell of the instance send ceilings (the binary wires it to the
    /// settings); tests set it directly.
    #[must_use]
    pub fn webhook_ceiling(&self) -> Arc<arc_swap::ArcSwap<(u32, u32)>> {
        self.webhook_ceiling.clone()
    }

    /// (P5-ICS) The secret-link body cache (the binary registers it with the invalidation hub).
    #[must_use]
    pub fn link_cache(&self) -> Arc<crate::seclink::LinkCache> {
        self.link_cache.clone()
    }

    /// (P5-ICS) Replace the secret-link cache (tests use a short TTL / small bound).
    #[must_use]
    pub fn with_link_cache(mut self, c: Arc<crate::seclink::LinkCache>) -> Self {
        self.link_cache = c;
        self
    }

    /// (P4-LLM-2) The LLM credential mint service.
    #[must_use]
    pub fn with_llm_mint(mut self, m: Arc<crate::llm_mint::LlmMint>) -> Self {
        self.llm_mint = Some(m);
        self
    }

    /// (P4-LLM-2, C-806, C-807) The minted credential a secret's recipe needs (`None` for plain keys): produced by the
    /// mint service from the secret's own value, never taken from the request.
    async fn llm_token(
        &self,
        c: &SecretCand,
        value: &[u8],
    ) -> Result<Option<Arc<aurora_core::Secret<String>>>, aurora_llm::mint::MintError> {
        use aurora_llm::{AuthMode, InjectionHeader};
        let crate::resolve::Injection::Llm(l) = &c.injection else {
            return Ok(None);
        };
        let mode = match l.header {
            InjectionHeader::GcpToken => AuthMode::GcpServiceAccount,
            InjectionHeader::EntraToken => AuthMode::AzureEntra,
            InjectionHeader::AwsAssumeRole => AuthMode::AwsAssumeRole,
            _ => return Ok(None),
        };
        let unavailable = aurora_llm::mint::MintError::unavailable;
        let mint = self.llm_mint.as_ref().ok_or_else(unavailable)?;
        let llm = self.resolver.llm();
        let ep = c
            .llm_endpoint
            .as_deref()
            .and_then(|id| llm.endpoint(id))
            .ok_or_else(unavailable)?;
        // (D-261(b)) The organization's own external id, read here and never taken from the request or the secret; without
        // it the role is not assumed at all (the confused-deputy guard fails closed).
        let external = if mode == AuthMode::AwsAssumeRole {
            let pool = self
                .touch_pool
                .as_ref()
                .or_else(|| self.tokens.as_ref().map(|t| t.pool()))
                .ok_or_else(unavailable)?;
            aurora_db::repo::connections::org_external_id(pool, c.org_id)
                .await
                .ok()
                .flatten()
                .filter(|e| !e.is_empty())
                .ok_or_else(unavailable)?
        } else {
            String::new()
        };
        mint.token(&crate::llm_mint::MintRequest {
            org_external_id: (mode == AuthMode::AwsAssumeRole).then_some(external.as_str()),
            secret_id: c.id,
            version: c.version,
            org_id: c.org_id,
            workspace_id: c.workspace_id,
            endpoint: ep,
            mode,
            value,
        })
        .await
        .map(Some)
    }

    /// (P4-LLM-4, D-261) SigV4-sign an LLM request with the static key (`aws_sigv4`) or the session credentials the mint
    /// produced (`aws_assume_role`; the source key never signs inference), service `bedrock`, the endpoint's region.
    #[allow(clippy::too_many_arguments)]
    fn sign_llm(
        &self,
        c: &SecretCand,
        minted: Option<&aurora_core::Secret<String>>,
        value: &[u8],
        method: &http::Method,
        scheme: crate::pipeline::Scheme,
        host: &str,
        port: u16,
        body: &[u8],
        target: Target<'_>,
    ) -> Result<(), inject::InjectError> {
        use aurora_llm::mint::sts;
        let llm = self.resolver.llm();
        let region = c
            .llm_endpoint
            .as_deref()
            .and_then(|id| llm.endpoint(id))
            .and_then(|e| e.region.clone())
            .filter(|r| !r.is_empty())
            .ok_or(inject::InjectError)?;
        let host_header = if port
            == if scheme == crate::pipeline::Scheme::Https {
                443
            } else {
                80
            } {
            host.to_owned()
        } else {
            format!("{host}:{port}")
        };
        let req = inject::SignReq {
            method,
            host_header: &host_header,
            region: &region,
            service: "bedrock",
            body,
            now: std::time::SystemTime::now(),
        };
        match minted {
            Some(m) => {
                let creds: sts::SessionCredentials =
                    serde_json::from_str(m.expose()).map_err(|_| inject::InjectError)?;
                inject::apply_signed(
                    c,
                    &inject::SigningKey {
                        access_key: &creds.access_key_id,
                        secret_key: &creds.secret_access_key,
                        session_token: Some(&creds.session_token),
                    },
                    &req,
                    target,
                )
            }
            None => {
                let k = sts::parse_sigv4_value(value).map_err(|_| inject::InjectError)?;
                inject::apply_signed(
                    c,
                    &inject::SigningKey {
                        access_key: &k.access_key_id,
                        secret_key: k.secret_access_key(),
                        session_token: k.session_token(),
                    },
                    &req,
                    target,
                )
            }
        }
    }

    /// (FIX-104, D-180) `gateway.insecure_loopback_injection`: tests and development only.
    #[must_use]
    pub fn with_insecure_loopback_injection(mut self, on: bool) -> Self {
        self.insecure_loopback_injection = on;
        self
    }

    /// (P4-CNT, D-119) Count rule quotas in the shared store of the `gateway` class.
    #[must_use]
    pub fn with_rule_counters(mut self, r: RuleCounters) -> Self {
        self.rate = r;
        self
    }

    /// (RFE-014) Attach the outage state.
    #[must_use]
    pub fn with_health(mut self, h: Arc<crate::health::Health>) -> Self {
        self.health = Some(h);
        self
    }

    fn db_down(&self) -> bool {
        self.health.as_ref().is_some_and(|h| h.db_unreachable())
    }

    /// 503 `approval_store_unavailable` for every lane (request, link, database, park): counted as
    /// refused while the database is down and carrying `details.reason = database_unavailable`.
    fn approval_store_unavailable(&self) -> ApiError {
        if self.db_down() {
            crate::health::count_refused("approval_store_unavailable");
        }
        ApiError::unavailable(
            "approval_store_unavailable",
            "The approval store is unavailable. Retry shortly.",
        )
        .with_details(json!({ "reason": "database_unavailable" }))
    }

    /// Set the condition body buffer (`gateway.condition_body_bytes`). Never below
    /// [`APPROVAL_BODY_PEEK`].
    pub fn with_condition_body_limit(self, bytes: usize) -> Self {
        self.set_condition_body_limit(bytes);
        self
    }

    /// Replace the condition body buffer live (SET-5); applies to the next request.
    pub fn set_condition_body_limit(&self, bytes: usize) {
        self.condition_body_limit.store(
            bytes.max(APPROVAL_BODY_PEEK),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// (P6-CARD-1) Enable the reads behind approval cards (`lookups` of a package's approvals).
    #[must_use]
    pub fn with_card_lookups(mut self, r: Arc<crate::lookup::Runner>) -> Self {
        self.card_runner = Some(r);
        self
    }

    /// Enable the `approval.summarize` hook for held requests.
    pub fn with_summarizer(mut self, s: Arc<dyn crate::summarize_client::Summarizer>) -> Self {
        self.summarizer = Some(s);
        self
    }

    /// (P5-UX-14) Another account-health recorder (tests change its spacing).
    #[must_use]
    pub fn with_account_health(mut self, h: Arc<AccountHealth>) -> Self {
        self.account_health = h;
        self
    }

    /// Enable token refresh / mint and stale-token retry for app connections.
    pub fn with_tokens(mut self, t: Arc<TokenManager>) -> Self {
        self.tokens = Some(t);
        self
    }

    /// Enable origin preflight/backstop (the resolver carries the effective governance).
    pub fn with_governance(mut self, g: Arc<Governance>) -> Self {
        self.governance = Some(g);
        self
    }

    fn url(&self, rv: &ResolvedHost, tail: &str) -> String {
        format!(
            "{}/o/{}/w/{}/{tail}",
            self.external_url, rv.org_slug, rv.ws_slug
        )
    }

    /// (FIX-153, C-891) The dashboard link builder for a resolved workspace.
    fn links<'a>(&'a self, rv: &'a ResolvedHost) -> Links<'a> {
        Links::new(&self.external_url, &rv.org_slug, &rv.ws_slug)
    }

    fn touch(&self, secret_id: Uuid) {
        // (RFE-014) `last_used_at` writes are skipped while the database is unreachable.
        if self.db_down() {
            return;
        }
        let Some(pool) = self.touch_pool.clone() else {
            return;
        };
        {
            let Ok(mut t) = self.touched.lock() else {
                return;
            };
            let now = Instant::now();
            if t.get(&secret_id)
                .is_some_and(|l| now.duration_since(*l) < TOUCH_INTERVAL)
            {
                return;
            }
            t.insert(secret_id, now);
        }
        // The id is a secret's or an app connection's (P5-UX-14: a connection's `last_used_at` was
        // never written, so its row read "Never used"); the other statement matches no row.
        tokio::spawn(async move {
            let _ = aurora_db::repo::gateway::touch_secret_last_used(&pool, secret_id).await;
            let _ = aurora_db::repo::gateway::touch_connection_last_used(&pool, secret_id).await;
        });
    }

    fn refuse(&self, mut ctx: Ctx, err: &ApiError, decision: RequestDecision) -> Response<Body> {
        ctx.decision = decision;
        self.log
            .record(ctx.row(err.status().as_u16(), None, Some(err.code())));
        guidance::response(err)
    }

    /// (P4-011B-1, C-820, C-827) The answer to a park attempt: 403 `approval_parked` (a new
    /// approval and its identical repeats), 403 `manual_approval_denied` inside the deny cooldown,
    /// 403 `approval_limit_reached`, or 503 `approval_store_unavailable`. Nothing of the request
    /// (body, header or query value) is ever put in `details`.
    fn park_refusal(
        &self,
        mut ctx: Ctx,
        rv: &ResolvedHost,
        cfg: &crate::park::ParkConfig,
        answer: crate::park::ParkAnswer,
    ) -> Response<Body> {
        use crate::park::ParkAnswer;
        match answer {
            ParkAnswer::Parked { id, expires_at } | ParkAnswer::Existing { id, expires_at } => {
                ctx.approval_id = Some(id);
                let err = ApiError::new(
                    StatusCode::FORBIDDEN,
                    "approval_parked",
                    crate::park::parked_message(cfg.resume_window_secs),
                )
                .with_details(json!({
                    "approval_id": id,
                    "expires_at": expires_at.to_rfc3339(),
                    "resume_window_secs": cfg.resume_window_secs,
                    "manage_url": self.url(rv, &format!("approvals?focus={id}")),
                }));
                self.refuse(ctx, &err, RequestDecision::ApprovalParked)
            }
            ParkAnswer::Cooldown { id, until } => {
                ctx.approval_id = Some(id);
                let err = ApiError::new(
                    StatusCode::FORBIDDEN,
                    "manual_approval_denied",
                    "A reviewer denied this identical request a short while ago, so no new approval was created. Do not retry it unchanged; tell the user it was denied.",
                )
                .with_details(json!({
                    "approval_id": id,
                    "cooldown_until": until.to_rfc3339(),
                }));
                self.refuse(ctx, &err, RequestDecision::ApprovalDenied)
            }
            ParkAnswer::Limit { limit, per } => {
                let err = ApiError::new(
                    StatusCode::FORBIDDEN,
                    "approval_limit_reached",
                    format!(
                        "This agent already has too many approvals waiting (limit {limit} per {per}), so this request was not sent and no approval was created. Do not retry it now: finish what you can without it and tell the user what is waiting for a decision."
                    ),
                )
                .with_details(json!({ "limit": limit, "per": per }));
                self.refuse(ctx, &err, RequestDecision::RateLimited)
            }
            ParkAnswer::StoreUnavailable => {
                let err = self.approval_store_unavailable();
                self.refuse(ctx, &err, RequestDecision::Error)
            }
        }
    }

    /// Maps a non-allow verdict to its guidance error and log decision.
    ///
    /// `words` names the app and the route a near miss nearly took, for the agent's text.
    #[allow(clippy::too_many_arguments)]
    fn verdict_error(
        &self,
        rv: &ResolvedHost,
        d: &Decision,
        method: &str,
        path: &str,
        host: &str,
        tool: Option<(&str, &[String])>,
        words: AppWords<'_>,
    ) -> Option<(ApiError, RequestDecision)> {
        let policy_url = self.url(rv, "policy");
        let app_name = words.name.unwrap_or("This app");
        match d.verdict {
            Verdict::Allow => None,
            // (P6-GL2-2, SEC-198) Refused by name before anything: no rule can allow it.
            Verdict::Block {
                reason: BlockReason::AppPathRefused,
            } => Some((
                ApiError::new(
                    StatusCode::FORBIDDEN,
                    "blocked_by_policy",
                    format!(
                        "{app_name} does not allow agents to use {method} {path}. That address deals with access tokens and keys, secrets and settings, who may do what in a project or group, or another API Aurora keeps closed. It stays a person's job: tell the person what you need done and let them do it in {app_name}. Trying another spelling of the same address will not work."
                    ),
                )
                .with_details(json!({
                    "reason": "app_path_refused", "method": method, "path": path,
                    "app_id": words.id
                })),
                RequestDecision::AppPathRefused,
            )),
            // (P6-GL2-2, SEC-202) The tool is off unless a rule names it.
            Verdict::Block {
                reason: BlockReason::ToolDefaultOff,
            } => Some((
                ApiError::new(
                    StatusCode::FORBIDDEN,
                    "blocked_by_policy",
                    format!(
                        "{app_name} has this read, but it is switched off for you: a person can turn it on in the agent's access. If a named operation does what you need, use it (`aurora-agent search <words>`)."
                    ),
                )
                .with_details(json!({
                    "reason": "tool_default_off", "app_id": words.id,
                    "tool_id": tool.map(|(id, _)| id),
                })),
                RequestDecision::ToolDefaultOff,
            )),
            // (FIX-136, D-241) The token cannot serve the tool: refused before injection, so the
            // agent gets a clear answer instead of an upstream 403 and the token is not sent.
            Verdict::Block {
                reason: BlockReason::ToolScopeMissing,
            } => {
                let (tool_id, needs) = tool.unwrap_or(("", &[]));
                Some((
                    ApiError::new(
                        StatusCode::FORBIDDEN,
                        "tool_scope_missing",
                        format!(
                            "This connection's token does not have the scope this tool needs ({}). Reconnect with it, or edit the connection's scopes if the token has it.",
                            needs.join(" or ")
                        ),
                    )
                    .with_details(json!({
                        "tool_id": tool_id, "needs": needs, "method": method, "path": path,
                        "manage_url": policy_url
                    })),
                    RequestDecision::ToolScopeMissing,
                ))
            }
            Verdict::Block {
                reason: BlockReason::Rule,
            } => {
                // (D-178, Q-R5-14) Workspace rules are named, with the workspace policy URL; an
                // organization-level rule is answered generically: no rule name, no policy URL.
                if d.trace.decided_by == Some(aurora_policy::eval::ScopeKind::Organization) {
                    return Some((
                        ApiError::new(
                            StatusCode::FORBIDDEN,
                            "blocked_by_policy",
                            "An organization policy blocks this request. Ask an organization admin if you need it allowed.".to_owned(),
                        )
                        .with_details(json!({
                            "scope": "organization", "method": method, "path": path
                        })),
                        RequestDecision::Blocked,
                    ));
                }
                let name = d.deciding_rule().map(|r| r.name.clone()).unwrap_or_default();
                Some((
                    ApiError::new(
                        StatusCode::FORBIDDEN,
                        "blocked_by_policy",
                        format!("The rule `{name}` blocks this request. Review policy at {policy_url}"),
                    )
                    .with_details(json!({
                        "rule_name": name, "method": method, "path": path, "manage_url": policy_url
                    })),
                    RequestDecision::Blocked,
                ))
            }
            // (P4-GRANTS, D-123, SEC-67) Decided before any rule: the app's manifest says only
            // catalogued tools may use its credential. (FIX-341) Or the request could be two of
            // the app's tools, which the message says instead.
            Verdict::Block {
                reason: BlockReason::AppUntooledBlocked,
            } => Some((
                ApiError::new(
                    StatusCode::FORBIDDEN,
                    "blocked_by_policy",
                    if words.near.is_some() {
                        format!(
                            "{method} {path} looks like an operation {app_name} has, but it is written in a way Aurora does not pass on (an extra ending such as `.json`, a number that is not plain digits, or a part that is not allowed). Write the address exactly as the operation lists it (`aurora-agent search`) and try again."
                        )
                    } else if [&d.trace.organization, &d.trace.workspace]
                        .iter()
                        .any(|t| t.via == Via::AmbiguousToolBlocked)
                    {
                        "This address could be a git operation or another of the app's tools, so it is refused. No rule can allow it.".to_owned()
                    } else {
                        format!(
                            "This app only allows the operations in its tool list, and this {method} request matches none of them. No rule can allow it."
                        )
                    },
                )
                .with_details(json!({
                    "reason": "app_untooled_blocked", "method": method, "path": path,
                    "manage_url": policy_url, "near_route": words.near
                })),
                RequestDecision::AppUntooledBlocked,
            )),
            // (FIX-133, D-240) Decided before any rule: the connection is read-only.
            Verdict::Block {
                reason: BlockReason::ReadOnlyConnection,
            } => Some((
                ApiError::new(
                    StatusCode::FORBIDDEN,
                    "blocked_by_policy",
                    "This connection is read-only: it allows only the app's read tools, and this request is not one of them. No rule can allow it.".to_owned(),
                )
                .with_details(json!({
                    "reason": "read_only_connection", "method": method, "path": path,
                    "manage_url": policy_url
                })),
                RequestDecision::ReadOnlyConnection,
            )),
            Verdict::Block {
                reason: BlockReason::DefaultDenied,
            } => Some((
                ApiError::new(
                    StatusCode::FORBIDDEN,
                    "blocked_by_default_policy",
                    format!("No rule allows this credentialed request (default policy is block). Add an allow rule at {policy_url}"),
                )
                .with_details(json!({ "manage_url": policy_url })),
                RequestDecision::DefaultDenied,
            )),
            Verdict::Block {
                reason: BlockReason::EgressDenied,
            } => {
                let url = format!("{}/o/{}/policy", self.external_url, rv.org_slug);
                Some((
                    ApiError::new(
                        StatusCode::FORBIDDEN,
                        "blocked_by_egress_policy",
                        format!("Uncredentialed requests to {host} are not allow-listed. Add the host to the egress allow-list at {url}"),
                    )
                    .with_details(json!({ "host": host, "manage_url": url })),
                    RequestDecision::EgressDenied,
                ))
            }
            Verdict::RateLimited => {
                let rl = d.deciding_rule().and_then(|m| {
                    rv.all_rules()
                        .find(|r| r.logical_id == m.logical_id)
                        .and_then(|r| r.rate_limit)
                });
                let (limit, per, secs) = match rl {
                    Some(r) => (
                        r.count,
                        format!("{:?}", r.per).to_lowercase(),
                        r.per.seconds().min(60),
                    ),
                    None => (0, "minute".to_owned(), 60),
                };
                let mut e = ApiError::rate_limited(
                    secs,
                    format!("Rate limit of {limit} per {per} reached. Retry after {secs} seconds."),
                );
                e = e.with_details(json!({ "limit": limit, "per": per }));
                Some((e, RequestDecision::RateLimited))
            }
            Verdict::NeedsApproval => Some((
                // Reached only without a hold store (and on the open lane, which refuses).
                ApiError::unavailable(
                    "approval_store_unavailable",
                    "This request needs manual approval, which is not available yet.",
                ),
                RequestDecision::Error,
            )),
        }
    }

    /// Record the hits in this replica's memory: the `memory` backend and the `local` fallback.
    /// Under a shared backend the consume already happened ([`RuleCounters::settle`]).
    fn apply_hits(&self, d: &Decision, pk: &Peeked) {
        if !pk.is_local() {
            return;
        }
        for h in d.rate_limit_hits() {
            self.counters.record(h.rule_key, h.agent, &h.window);
        }
    }
}

/// The refusal of a projected tool on a lane that cannot apply its response projection: the
/// request is not carried out.
fn lane_projection_refusal() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "tool_projection_unsupported",
        "This tool shows only some fields of its answer, and the gateway cannot apply that to this kind of app, so the request was not sent. Do not retry it; tell the user the app's package needs to be fixed.",
    )
}

/// (FIX-084) The state a released hold hands to the second pass of [`PolicyHandler::handle_with`].
#[derive(Clone, Copy)]
struct Released<'a> {
    /// The request's arrival, so the log row's latency includes the hold.
    started: Instant,
    /// (P6-CARD-1) What the looked-up fields of the card the approver saw showed (`None` for a
    /// card without lookups): the second pass reads again and asks again if it differs.
    card: Option<&'a [Option<String>]>,
    /// Whether the client's body was empty (the replay stream no longer says).
    bodyless: bool,
    /// The held request had a credential to inject. One that no longer has any is refused
    /// (`credential_unavailable`), not forwarded without it.
    had_credential: bool,
    /// The approval the request was held under (C-827: the second pass logs it).
    approval_id: Option<Uuid>,
}

/// What the agent is told when a hold expired: after an activation that changed the app's tools
/// (C-1266) the request is to be sent again; otherwise `otherwise` (no reviewer decided in time).
pub(crate) async fn expired_sentence(
    holds: &Holds,
    id: Uuid,
    otherwise: &'static str,
) -> &'static str {
    let updated = repo::approval_expired_reason(&holds.pool, id)
        .await
        .ok()
        .flatten()
        .as_deref()
        == Some("app_updated");
    if updated {
        "The app was updated while this waited; send the request again."
    } else {
        otherwise
    }
}

/// The counter of a released request: its rule quotas were consumed once when the hold was
/// created, so the second evaluation must neither be refused by that very count nor charge again.
struct NoCount;

impl RateCounter for NoCount {
    fn is_exhausted(
        &self,
        _rule_key: Uuid,
        _agent: Uuid,
        _window: &aurora_policy::rule::RateLimit,
    ) -> bool {
        false
    }
    fn record(&self, _rule_key: Uuid, _agent: Uuid, _window: &aurora_policy::rule::RateLimit) {}
}

impl PolicyHandler {
    /// The MITM-lane decision. `released` is `Some` on the second pass that follows an approved
    /// hold: an approval authorizes the held request only under the policy in force when it is
    /// released (docs/07 §Lifecycle), so the credential is resolved and the policy evaluated
    /// again; a request that would now be blocked is refused as on arrival, one that would still
    /// need approval is released (the approval stands, no second hold, no second charge).
    async fn handle_with(&self, req: PipelineRequest, released: Option<Released<'_>>) -> Outcome {
        let PipelineRequest {
            identity,
            lane,
            scheme,
            host,
            port,
            method,
            path,
            mut query,
            mut headers,
            aurora_headers,
            upgrade,
            body,
            push: push_signal,
        } = req;
        let bodyless =
            released.map_or_else(|| hyper::body::Body::is_end_stream(&body), |r| r.bodyless);
        let mut ctx = Ctx {
            identity: identity.clone(),
            lane: "mitm",
            method: method.to_string(),
            host: host.clone(),
            path: path.clone(),
            started: released.map_or_else(Instant::now, |r| r.started),
            secret_id: None,
            decision: RequestDecision::Allow,
            rule: None,
            injected: 0,
            app_id: None,
            tool_id: None,
            route_id: None,
            llm_model: None,
            connection_id: None,
            counter_fallback: false,
            approval_id: None,
            resumed: false,
        };
        // (P4-011B, C-827) The second pass of a released hold logs under the hold's approval.
        ctx.approval_id = released.and_then(|r| r.approval_id);
        // (P5-ICS, D-273, SEC-107) A secret-link connection's synthetic host is decided by its own
        // path (the host is no app's `hosts[]` entry): grant, policy, approval and Read only as for
        // any tool request, then the lane fetches the stored URL.
        if let Some(label) = aurora_registry::manifest::SecretLink::id_label(&host) {
            let conn_id = Uuid::parse_str(label).ok();
            // The agent's path and query are ignored by the lane and so never logged either.
            ctx.path = "/".to_owned();
            return self
                .link_request(
                    ctx,
                    &identity,
                    conn_id,
                    &method,
                    &headers,
                    released,
                    link::LinkBody::Stream(body),
                    aurora_headers.dry_run,
                )
                .await;
        }
        let rv = match self.resolver.resolve(&identity, &host, port).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "policy resolution failed");
                let err = policy_unavailable(&e);
                return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Error));
            }
        };
        let fi = facts_identity(&identity);
        // 5. app identification (host/path); the tool follows once the body is known.
        let registry = rv.registry.clone();
        // (D-74) A host that is exactly a registered app instance serves that app's `{instance}`
        // host entries; otherwise the static host index decides.
        // (D-231, SEC-59) Registrations may share the host under disjoint base paths: the one whose
        // base path covers the (already normalized) path serves the request, and every manifest
        // decision (host entry `path_prefix`, tool `path`/`params`, `{path.N}`) uses the **app
        // path**, the path below the base path. A path outside every base path matches no
        // instance: nothing is injected.
        // (FIX-159) One identification function, shared with the simulator.
        let reg_read: aurora_registry::identify::RegRead<
            aurora_db::repo::gateway::InstanceHostRow,
        > = |i| (i.app_id.as_str(), i.base_path.as_deref());
        let inst =
            aurora_registry::identify::instance_for(&rv.instances, &path, reg_read).map(|(_, i)| i);
        let inst_id = inst.map(|i| i.id);
        let req_app = registry.as_ref().and_then(|l| {
            aurora_registry::identify::identify_request(
                &l.snapshot,
                &rv.instances,
                reg_read,
                &host,
                port,
                &path,
            )
        });
        // (D-275, SEC-109) No static claim or instance serves the request: a person-pinned server
        // (the resolver kept only connections that pinned exactly this origin).
        let own_server = req_app.is_none();
        let (app_match, app_path): (Option<apps::AppMatch<'_>>, String) = match req_app {
            Some(r) => (Some(r.matched), r.app_path),
            None => (
                registry
                    .as_ref()
                    .zip(rv.own_server_app.as_deref())
                    .and_then(|(l, a)| {
                        aurora_registry::identify::identify_own_server_app(&l.snapshot, a)
                    }),
                path.clone(),
            ),
        };
        let own_server = own_server && app_match.is_some();
        // (P6-GL2-2, SEC-198) What the app refuses by name (`refuse.paths`) is refused first,
        // under every grant, whatever credential would win: none is selected, nothing injected.
        if let Some(m) = &app_match
            && let Some(entry) = aurora_registry::identify::refused_path(
                m.app,
                m.instance,
                &host,
                port,
                &app_path,
                method.as_str(),
            )
        {
            ctx.app_id = Some(m.entry.app_id.clone());
            let message = m
                .app
                .refuse
                .as_ref()
                .and_then(|r| r.message.as_deref())
                .map_or_else(String::new, |s| format!(" {s}"));
            let err = ApiError::new(
                StatusCode::FORBIDDEN,
                "blocked_by_policy",
                format!(
                    "This app refuses {} requests to {}.{message} No rule can allow it.",
                    entry.methods.join("/"),
                    entry.path
                ),
            )
            .with_details(json!({
                "reason": "app_path_refused", "method": method.as_str(), "path": path,
                "refused_methods": entry.methods, "refused_path": entry.path,
            }));
            return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::AppPathRefused));
        }
        // (FIX-339, SEC-195) What the app is never sent (a way to act as somebody else) is
        // refused for every request to it, before anything is decided about it.
        let body = match app_match
            .as_ref()
            .and_then(|m| m.app.refuse.as_ref().map(|r| (m, r)))
        {
            Some((m, rules)) => {
                let (refused, body) =
                    refuse::check_request(rules, &headers, query.as_deref(), body).await;
                if let Some(err) = refused {
                    ctx.app_id = Some(m.entry.app_id.clone());
                    return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::GuardRefused));
                }
                body
            }
            None => body,
        };
        // A named connection of a registration on this host, used outside every registered base
        // path: refused like a connection on the wrong host (421 with `expected_base_url`), when
        // the agent may use it at all.
        if inst.is_none()
            && !rv.instances.is_empty()
            && let Some(c) = aurora_headers
                .connection_id
                .as_deref()
                .and_then(|n| Uuid::parse_str(n).ok())
                .and_then(|n| rv.conns.iter().find(|c| c.id == n))
                .filter(|c| {
                    c.instance_id.is_some()
                        && c.instance_host
                            .as_deref()
                            .is_some_and(|h| h.eq_ignore_ascii_case(&host))
                })
            && !selected_candidates(rv.all_rules(), &fi, &[Cand::App(c.clone()).credential()])
                .is_empty()
        {
            let err = guidance::host_mismatch(&host, c.instance_base_path.as_deref());
            return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::GuardRefused));
        }
        // Candidates serving this path; selection by allow rules (07 §Injection selection).
        let mut cands: Vec<Cand> = rv
            .secrets
            .iter()
            .filter(|c| c.path.as_ref().is_none_or(|p| p.matches(&path)))
            .cloned()
            .map(Cand::Secret)
            .collect();
        let app_unavailable = app_match
            .as_ref()
            .is_some_and(|m| rv.unavailable_apps.contains(&m.entry.app_id));
        if let Some(m) = &app_match {
            let same: Vec<_> = rv
                .conns
                .iter()
                .filter(|c| c.app_id == m.entry.app_id)
                .cloned()
                .collect();
            // Tenant-bound entries only offer connections stored for this host; when none
            // does, the mismatching ones stay so that the guard answers 421.
            let on_instance = inst_id.filter(|_| m.instance);
            let bound = aurora_registry::identify::bind_connections(
                m,
                on_instance,
                &host,
                same,
                |c: &Arc<apps::ConnCand>| (c.instance_id, c.tenant_host.as_deref()),
            );
            cands.extend(bound.into_iter().map(Cand::App));
        }
        // (FIX-104, D-180, SEC-04) Transport rule: a package's or secret's host claim is injected
        // only over TLS to the claimed port; an operator-configured LLM endpoint only to the exact
        // scheme, host and port the operator configured. Otherwise the request is an
        // uncredentialed one to that destination, decided by policy as such.
        let https = scheme == crate::pipeline::Scheme::Https;
        if !(self.insecure_loopback_injection && mechanisms::route::is_loopback_host(&host)) {
            // An own-server origin was matched by host and port: TLS to that very port.
            let app_claim_port = if own_server {
                Some(port)
            } else {
                app_match
                    .as_ref()
                    .and_then(|m| mechanisms::route::claim_port(&m.entry.host))
            };
            let llm = self.resolver.llm();
            cands.retain(|c| match c {
                Cand::App(_) => mechanisms::route::claim_transport_ok(app_claim_port, https, port),
                Cand::Secret(s) if s.kind == aurora_policy::facts::SecretKind::Llm => llm
                    .accepts_injection(
                        s.llm_endpoint.as_deref(),
                        s.provider.as_deref(),
                        https,
                        &host,
                        port,
                    ),
                Cand::Secret(s) => mechanisms::route::claim_transport_ok(s.claim_port, https, port),
            });
        }
        let creds: Vec<Credential> = cands.iter().map(Cand::credential).collect();
        let selected: HashSet<_> = selected_candidates(rv.all_rules(), &fi, &creds);
        let (granted, ungranted): (Vec<_>, Vec<_>) = cands
            .into_iter()
            .partition(|c| selected.contains(&c.credential().key()));
        // (RFE-025) BYO admission check 3: an agent that requires context credentials never has a
        // credential injected for an `aug_`-authenticated request. Before any approval is created
        // and before any value is fetched.
        if !granted.is_empty() && crate::byo::needs_context_credential(&identity) {
            metrics::counter!(
                "aurora_gateway_byo_refused_total",
                "reason" => crate::byo::Refusal::ContextRequired.label()
            )
            .increment(1);
            let err = crate::byo::context_required("/v1/agent/context-credentials");
            return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Blocked));
        }
        let mut response_headers = HeaderMap::new();
        if granted.len() > 1
            && let Ok(v) = http::HeaderValue::from_str(&apps::choices(&granted).to_string())
        {
            response_headers.insert("x-aurora-connections", v);
        }
        let winner = match apps::pick(granted, aurora_headers.connection_id.as_deref()) {
            Pick::None => None,
            Pick::One(c) => Some(c),
            Pick::Refuse(e) => {
                return Outcome::Respond(self.refuse(ctx, &e, RequestDecision::Error));
            }
        };
        let wsec: Option<&SecretCand> = winner.as_ref().and_then(Cand::secret).map(|a| &**a);
        if let Some(Cand::App(c)) = &winner {
            ctx.connection_id = Some(c.id);
        }
        ctx.app_id = app_match.as_ref().map(|m| m.entry.app_id.clone());
        // (FIX-084) The grant or connection the hold stood on is gone: refuse, never send the
        // approved request on without the credential it was approved for.
        if winner.is_none() && released.is_some_and(|r| r.had_credential) {
            let kind = if app_match.is_some() {
                "connection"
            } else {
                "secret"
            };
            return Outcome::Respond(self.refuse(
                ctx,
                &credential_unavailable(kind),
                RequestDecision::Error,
            ));
        }
        if winner.is_none() && app_unavailable {
            let err = ApiError::new(
                StatusCode::FORBIDDEN,
                "app_unavailable",
                "This app is not available to this workspace under the organization's app policy.",
            )
            .with_details(json!({ "app_id": ctx.app_id }));
            return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Blocked));
        }
        // 4. body prefix, only when a rule inspects the body.
        let content_type = headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let may_hold = self.holds.is_some() && rv.all_rules().any(|r| r.require_approval);
        let host_port = format!("{host}:{port}");
        let llm_body = rv
            .governance
            .as_ref()
            .is_some_and(|g| Governance::needs_body(g, &host_port, wsec))
            || app_match
                .as_ref()
                .is_some_and(|m| apps::needs_body(m, &host, port, &app_path, method.as_str()));
        // (P6-GL2-3, SEC-199) A push a `push_updates` route may take: the start of the body holds
        // the update list, buffered whole whatever else wants the body.
        let push_body = app_match.as_ref().is_some_and(|m| {
            apps::needs_push_body(m, &host, port, &app_path, query.as_deref(), method.as_str())
        });
        let (body_prefix, truncated, mut body) =
            if rv.needs_body() || may_hold || llm_body || push_body {
                let mut limit = if rv.needs_body() || llm_body {
                    self.condition_body_limit
                        .load(std::sync::atomic::Ordering::Relaxed)
                } else {
                    APPROVAL_BODY_PEEK
                };
                if push_body {
                    limit = limit.max(aurora_core::limits::PUSH_UPDATES_PREFIX_MAX);
                }
                let (p, t, b) = buffer_prefix(body, limit).await;
                (p.to_vec(), t, b)
            } else {
                (Vec::new(), false, body)
            };
        // (P4-GRANTS, Q8) Headers for `params` conditions; an unreadable value stays visible (as
        // a replacement character) so that doubt can never look like "absent" or "identity".
        let param_headers: Vec<(&str, &str)> = if app_match.is_some() {
            headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.to_str().unwrap_or("\u{fffd}")))
                .collect()
        } else {
            Vec::new()
        };
        let identified = app_match.as_ref().and_then(|m| {
            apps::identify_route(
                m,
                &host,
                port,
                &app_path,
                query.as_deref(),
                method.as_str(),
                &body_prefix,
                truncated,
                &param_headers,
                winner.as_ref().and_then(Cand::connect_method),
            )
        });
        // (P6-GL2-3, SEC-199) The update list the matching read, for the push card: only for
        // a route that declares `push_updates`.
        let push_updates = identified
            .filter(|i| i.route.is_some_and(|r| r.push_updates.is_some()))
            .map(|_| {
                apps::push_list_for_card(
                    method.as_str(),
                    &app_path,
                    &param_headers,
                    &body_prefix,
                    truncated,
                )
            });
        // (FIX-384, C-1284) A push whose client asked for a sideband (read the way the list is
        // read, from the same buffered prefix) is answered on it: what the proxy is told here
        // changes how a refusal or a hold is sent, never whether it is.
        if let Some(sig) = &push_signal
            && push_updates.is_some()
        {
            let content_type_once = {
                let mut all = headers.get_all(http::header::CONTENT_TYPE).iter();
                match (all.next(), all.next()) {
                    (Some(v), None) => v.to_str().ok().map(str::to_owned),
                    _ => None,
                }
            };
            let encodings: Vec<&str> = headers
                .get_all(http::header::CONTENT_ENCODING)
                .iter()
                .map(|v| v.to_str().unwrap_or("\u{fffd}"))
                .collect();
            let joined = (!encodings.is_empty()).then(|| encodings.join(","));
            if aurora_policy::push::wants_sideband(
                content_type_once.as_deref(),
                joined.as_deref(),
                &body_prefix,
                truncated,
            ) {
                sig.set_sideband();
            }
        }
        let tool = identified.map(|i| i.tool);
        ctx.tool_id = tool.map(|t| t.id.clone());
        ctx.route_id = identified.map(|i| i.route_id.to_owned());
        // The route of a tool with `routes` the request takes: its refusals and its answer's
        // shape hold beside the tool's own.
        let route = identified.and_then(|i| i.route);
        // A tool's declared body shape is enforced before any rule, approval or injection:
        // nothing the approval card cannot show is ever held for a person's approval. Fail
        // closed: a body the gateway cannot check in full is refused too.
        let checks = [
            tool.and_then(|t| t.body_check.as_ref()),
            route.and_then(|r| r.body_check.as_ref()),
        ];
        if let Some(msg) = checks.into_iter().flatten().find_map(|bc| {
            // (FIX-338) Every `Content-Type` the request carries; an unreadable one is
            // no match for any.
            let types: Vec<&str> = headers
                .get_all(http::header::CONTENT_TYPE)
                .iter()
                .map(|v| v.to_str().unwrap_or("\u{fffd}"))
                .collect();
            bc.request_violation(&body_prefix, truncated, &types)
        }) {
            let err = ApiError::new(
                StatusCode::FORBIDDEN,
                "tool_body_refused",
                format!("This request was refused: {msg}."),
            );
            return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::ToolBodyRefused));
        }
        // A tool that declares no query parameters refuses any query string before any rule,
        // approval or injection: a parameter could make the answer carry what the tool's
        // description says never reaches the agent.
        if (tool.is_some_and(|t| t.refuse_query) || route.is_some_and(|r| r.refuse_query))
            && query.as_deref().is_some_and(|q| !q.is_empty())
        {
            let err = ApiError::new(
                StatusCode::FORBIDDEN,
                "tool_query_refused",
                "This tool sends no query parameters: repeat the request without the query string.",
            );
            return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::ToolQueryRefused));
        }
        // (FIX-259) The LDAP lane applies no response projection and no answer shape: such a
        // tool of an LDAP app (a package stored before the linter refused it) is refused here,
        // before any rule, approval or search, rather than answered whole. The secret-link lane
        // does the same.
        if app_match.as_ref().is_some_and(|m| m.app.ldap.is_some())
            && tool.is_some_and(aurora_registry::manifest::ToolItem::filters_answer)
        {
            return Outcome::Respond(self.refuse(
                ctx,
                &lane_projection_refusal(),
                RequestDecision::Blocked,
            ));
        }
        // (P5-MODELS-2, C-880) The model the request asks for, read the way the allow-list check reads it
        // (same body prefix); logged for every request with an injected key on a governed LLM endpoint.
        if let (Some(gov), Some(g)) = (&self.governance, &rv.governance)
            && rv.is_llm_host
        {
            ctx.llm_model =
                gov.llm_model(g, &host_port, &method, &path, &body_prefix, truncated, wsec);
        }
        // 6a. LLM governance (cached effective governance; nothing decrypted).
        if let (Some(gov), Some(g)) = (&self.governance, &rv.governance)
            && rv.is_llm_host
            && let Err(err) = gov.check_6a(
                g,
                &host_port,
                &method,
                &path,
                &body_prefix,
                truncated,
                wsec,
                &self.links(&rv).secrets(),
            )
        {
            ctx.secret_id = wsec.map(|c| c.id);
            return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::GovernanceRefused));
        }
        // 6b. (P4-EVAL-2, C-868, SEC-114) A turn of an eval conversation cannot change the world:
        // a request whose effect is a write is refused before any rule, approval or injection:
        // an app tool tagged write whatever its method, and anything that is not GET/HEAD and not
        // a read tool. The model provider's own calls (an LLM host) are the turn itself.
        if identity.is_eval_read_only() && !rv.is_llm_host {
            let tool_is_write = tool.zip(app_match.as_ref()).map(|(t, m)| {
                apps::tool_tags(
                    m.app,
                    t,
                    match &winner {
                        Some(Cand::App(c)) => Some(c.as_ref()),
                        _ => None,
                    },
                )
                .write
            });
            let read_tool = tool_is_write == Some(false);
            if tool_is_write == Some(true)
                || (!matches!(method, http::Method::GET | http::Method::HEAD) && !read_tool)
            {
                let err = ApiError::new(
                    StatusCode::FORBIDDEN,
                    "eval_read_only",
                    "This is an evaluation run: it cannot change anything. Answer from what you can read.",
                );
                return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::EvalReadOnly));
            }
        }
        // 7. decision (nothing decrypted yet).
        // (FIX-331 review, D-555) A card that shows a body value whole (a commit message next
        // to a file's content) reads a longer prefix: past it, the request is refused rather
        // than asked about with the value unshown. Rules still read only their own buffer.
        let peek_max = crate::hold::summary_peek(app_match.as_ref(), ctx.route_id.as_deref());
        let (peek, peek_truncated) = if may_hold && truncated && body_prefix.len() < peek_max {
            let (p, t, b) = buffer_prefix(body, peek_max).await;
            body = b;
            (p.to_vec(), t)
        } else {
            (
                body_prefix[..body_prefix.len().min(peek_max)].to_vec(),
                truncated || body_prefix.len() > peek_max,
            )
        };
        // (P6-GL2-2) A request of the app that took no tool: whether a named route nearly took
        // it (refused, never a fallback's), in words for the refusal, and by id for the log.
        let unmatched = match (&app_match, &identified) {
            (Some(m), None) => Some(apps::unmatched_tags(
                m,
                &host,
                port,
                &app_path,
                query.as_deref(),
                method.as_str(),
                &body_prefix,
                truncated,
                &param_headers,
                winner.as_ref().and_then(Cand::connect_method),
            )),
            _ => None,
        };
        let near_title = app_match
            .as_ref()
            .zip(unmatched.as_ref())
            .and_then(|(m, u)| u.near_title(m.app));
        let facts = RequestFacts {
            host: host.clone(),
            port,
            path: path.clone(),
            query: query.clone(),
            method: method.to_string(),
            body_prefix,
            truncated,
            app_id: ctx.app_id.clone(),
            tool_id: ctx.tool_id.clone(),
            route_id: ctx.route_id.clone(),
            tool_tags: match (&app_match, &identified) {
                (Some(m), Some(i)) => apps::route_tags(
                    m.app,
                    i,
                    match &winner {
                        Some(Cand::App(c)) => Some(c.as_ref()),
                        _ => None,
                    },
                ),
                (Some(_), None) => unmatched.as_ref().map(|u| u.tags).unwrap_or_default(),
                _ => aurora_policy::facts::ToolTags::default(),
            },
            winning_credential: winner.as_ref().map(Cand::credential),
            is_llm_host: rv.is_llm_host,
            identity: fi,
            connect_time: false,
            host_apps: Vec::new(),
        };
        // (P4-CNT) With a shared backend the counts are read first (peek) and passed in; the
        // evaluator stays pure.
        let pk = if released.is_some() {
            Peeked::Local { fallback: false }
        } else {
            self.rate.peek(&rv, identity.agent_id).await
        };
        let d = evaluate(
            &rv.org_policy,
            &rv.ws_policy,
            &facts,
            if released.is_some() {
                &NoCount
            } else {
                pk.counter(&self.counters)
            },
        );
        ctx.secret_id = wsec.map(|c| c.id);
        ctx.rule = d.deciding_rule().map(|r| (r.logical_id, r.name.clone()));
        // (FIX-380, C-1281) A tool's condition: reads the gateway makes with the connection the
        // request would use, on every request the tool takes whose verdict is to allow or to ask
        // (and again when an approved one is released, which comes through here a second time):
        // after the rules' blocks, so a blocked agent learns nothing of the app and spends no
        // read, and before any counter is charged, hold, approval, card, parking or injection.
        // A failed condition never asks anyone.
        if let (Some(t), Some(m)) = (tool, app_match.as_ref())
            && matches!(d.verdict, Verdict::Allow | Verdict::NeedsApproval)
            && let Some(cond) = m.app.conditions.get(&t.id)
        {
            let entry = cond.entry();
            let red_path = crate::reqlog::redact_path(&app_path);
            let no_header = |_: &str| None;
            let planned = registry.as_deref().map_or_else(Vec::new, |l| {
                crate::hold::plan_entry_lookups(
                    l,
                    m,
                    &entry,
                    &crate::hold::SummaryRequest {
                        method: &ctx.method,
                        host: &host,
                        base_path: inst
                            .filter(|_| m.instance)
                            .and_then(|i| i.base_path.as_deref()),
                        path: &red_path,
                        query: query.as_deref(),
                        content_type: None,
                        header: &no_header,
                        body_prefix: &[],
                        truncated: false,
                        headers: &[],
                        raw_path: &app_path,
                        lookups: aurora_summary::template::no_lookups(),
                        hints: aurora_summary::template::no_hints(),
                        push: None,
                    },
                )
            });
            let results = match (&winner, &registry) {
                (Some(Cand::App(conn)), Some(l)) => {
                    self.card_lookups(&card_lookups::CardLookups {
                        approval: &entry,
                        planned,
                        registry: l,
                        app: m,
                        conn,
                        identity: &identity,
                        scheme,
                        host: &host,
                        port,
                        serving: inst.filter(|_| m.instance),
                        instances: &rv.instances,
                        own_server,
                        approval_id: released.and_then(|r| r.approval_id),
                        condition: true,
                    })
                    .await
                }
                // No connection to read with: nothing is sent, and the request is refused.
                _ => entry
                    .lookups
                    .keys()
                    .map(|n| {
                        (
                            n.clone(),
                            aurora_summary::template::LookupResult::NotVerified(
                                aurora_summary::template::NotVerified::Unreadable,
                            ),
                        )
                    })
                    .collect(),
            };
            if let aurora_summary::template::ConditionOutcome::Refused {
                refusal,
                not_verified,
            } = aurora_summary::template::check_condition(cond, &results)
            {
                // The package's words, and the reason when a read could not be verified: never
                // anything the app answered.
                let message = match not_verified {
                    Some(why) => format!("{refusal} (not verified: {})", why.text()),
                    None => refusal,
                };
                let err = ApiError::new(StatusCode::FORBIDDEN, "tool_condition_failed", message)
                    .with_details(json!({
                        "app_id": ctx.app_id,
                        "tool_id": ctx.tool_id,
                        "stage": if released.is_some() { "release" } else { "request" },
                    }));
                return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Blocked));
            }
        }
        // The consume is the authority (all-or-nothing, after an allow / needs-approval verdict;
        // a held request consumes now, once, and is not charged again on approval).
        if released.is_none() {
            match self.rate.settle(&pk, &d, &self.counters).await {
                Settled::Refuse(err, decision) => {
                    return Outcome::Respond(self.refuse(ctx, &err, decision));
                }
                Settled::Proceed { fallback } => ctx.counter_fallback = fallback,
            }
        }
        // 8a. (P4-011B-1, SEC-74, D-264(b)) Grant lookup, on every `needs_approval` verdict
        // whatever `approvals.park.enabled` says now: an approved parked request repeated
        // identically is let through exactly once. The verdict was just evaluated above, so the
        // grant only replaces the outcome `needs_approval` (same rule, same credential, same
        // conversation); it never bypasses policy.
        let rule_id = ctx.rule.as_ref().map(|r| r.0);
        let cred_ref = match &winner {
            Some(Cand::App(c)) => aurora_policy::park::CredentialRef::Connection(c.id),
            Some(Cand::Secret(s)) => aurora_policy::park::CredentialRef::Secret(s.id),
            None => aurora_policy::park::CredentialRef::None,
        };
        let mut whole_body: Option<Bytes> = None;
        let mut whole_tried = false;
        let mut granted = false;
        // (P6-CARD-1) The entry of a tool whose card has lookups.
        let tool_approval = tool
            .zip(app_match.as_ref())
            .and_then(|(t, m)| m.app.approvals.get(&t.id))
            .filter(|a| !a.lookups.is_empty());
        // (P6-CARD-4, D-551) Such a tool is parked and let through on a grant like any other:
        // its card was built when the request was first received and is stored with the park, so
        // a consumed grant reads nothing. Where the tool now requires its lookups, only a grant
        // whose card was built under that declaration counts.
        let required_card = tool_approval
            .filter(|a| a.lookup_required)
            .and_then(crate::park::card_digest);
        if d.verdict == Verdict::NeedsApproval
            && released.is_none()
            && let Some(holds) = &self.holds
            && let Some(conversation_id) = identity.conversation_id
            && let Some(rule_id) = rule_id
        {
            match holds.open_grants(identity.agent_id, conversation_id).await {
                None => {
                    let err = self.approval_store_unavailable();
                    return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Error));
                }
                Some(rows) if !rows.is_empty() => {
                    let cap = holds.park_config().max_body_bytes;
                    whole_tried = true;
                    whole_body = crate::park::buffer_whole(
                        &mut body,
                        cap,
                        aurora_core::limits::PARK_BODY_READ_TIMEOUT,
                    )
                    .await
                    .whole;
                    if let Some(bytes) = &whole_body {
                        let inputs = aurora_policy::park::Inputs {
                            agent_id: identity.agent_id,
                            conversation_id,
                            method: &ctx.method,
                            host: &host,
                            port,
                            path: &path,
                            query: query.as_deref(),
                            body_sha256: aurora_policy::park::body_digest(bytes),
                            rule_logical_id: rule_id,
                            credential: cred_ref,
                            tool_id: ctx.tool_id.as_deref(),
                        };
                        match holds
                            .consume_from(&rows, &inputs, required_card.as_deref())
                            .await
                        {
                            crate::park::GrantOutcome::Consumed(id) => {
                                ctx.approval_id = Some(id);
                                ctx.resumed = true;
                                granted = true;
                            }
                            crate::park::GrantOutcome::None => {}
                            crate::park::GrantOutcome::StoreUnavailable => {
                                let err = self.approval_store_unavailable();
                                return Outcome::Respond(self.refuse(
                                    ctx,
                                    &err,
                                    RequestDecision::Error,
                                ));
                            }
                        }
                    }
                }
                Some(_) => {}
            }
        }
        // (P4-011B-1, C-820) Whether an approval of this request could be parked, as far as it
        // can be told without the whole body: every condition of `07 §Park and resume` but the
        // complete body and the speaker, which are checked where the body is read.
        // (P6-GL2-2, SEC-201) A request held on a raw card (one no route describes) is never
        // parked: a person reads the raw request each time it is asked, never ahead of time.
        let raw_card = app_match
            .as_ref()
            .zip(ctx.route_id.as_deref())
            .and_then(|(m, r)| m.app.approvals.get(r))
            .is_some_and(|a| a.raw);
        let park_on = match &self.holds {
            Some(holds)
                if d.verdict == Verdict::NeedsApproval && released.is_none() && !granted =>
            {
                let cfg = holds.park_config();
                let eligible = cfg.enabled
                    && !raw_card
                    && identity.kind == CredentialKind::Context
                    && identity.byo.is_none()
                    && identity.turn_id.is_some()
                    && upgrade.is_none()
                    && !rv.is_llm_host
                    && holds.park_timeout(d.approval_timeout_secs)
                        > Duration::from_secs(cfg.threshold_secs)
                    && (whole_tried
                        || bodyless
                        || headers
                            .get(http::header::CONTENT_LENGTH)
                            .and_then(|v| v.to_str().ok())
                            .and_then(|s| s.parse::<usize>().ok())
                            .is_some_and(|n| n <= cfg.max_body_bytes));
                identity
                    .conversation_id
                    .zip(rule_id)
                    .filter(|_| eligible)
                    .map(|(conversation, rule)| (cfg, conversation, rule))
            }
            _ => None,
        };
        // (P6-CARD-4, D-551) A request is looked up once, when it is first received: a repeat of
        // one that is already parked (waiting, or denied a moment ago) gets that answer before
        // anything is read for it.
        if tool_approval.is_some()
            && let Some((cfg, conversation_id, rule_id)) = &park_on
            && let Some(holds) = &self.holds
        {
            if !whole_tried {
                whole_tried = true;
                whole_body = crate::park::buffer_whole(
                    &mut body,
                    cfg.max_body_bytes,
                    aurora_core::limits::PARK_BODY_READ_TIMEOUT,
                )
                .await
                .whole;
            }
            if let Some(bytes) = &whole_body
                && speaker_independent(&rv, &facts, &d, &selected, &creds, identity.agent_id)
            {
                let inputs = aurora_policy::park::Inputs {
                    agent_id: identity.agent_id,
                    conversation_id: *conversation_id,
                    method: &ctx.method,
                    host: &host,
                    port,
                    path: &path,
                    query: query.as_deref(),
                    body_sha256: aurora_policy::park::body_digest(bytes),
                    rule_logical_id: *rule_id,
                    credential: cred_ref,
                    tool_id: ctx.tool_id.as_deref(),
                };
                if let Some(answer) = holds.parked_already(identity.workspace_id, &inputs).await {
                    return Outcome::Respond(self.park_refusal(ctx, &rv, cfg, answer));
                }
            }
        }
        // 7b. (P6-CARD-1) The reads behind the card, for a request that policy has already
        // decided to ask about (a denied request never gets here): when it is received they fill
        // the card, which a parked approval keeps as it is (nothing is read again for it,
        // D-551); a request held live is read again at release and compared with what was shown.
        let mut card_results = aurora_summary::template::LookupResults::new();
        let mut card_changed = false;
        if let Some(a) = tool_approval
            && d.verdict == Verdict::NeedsApproval
            && !granted
            && self.holds.is_some()
        {
            // (review) A header given more than once has more than one reading (receivers take
            // the first, the last or both): no lookup variable reads it.
            let hdr0 = |n: &str| {
                let mut all = headers.get_all(n).iter();
                let one = all.next()?;
                all.next()
                    .is_none()
                    .then(|| one.to_str().ok().map(str::to_owned))
                    .flatten()
            };
            let red_app_path0 = crate::reqlog::redact_path(&app_path);
            let planned = crate::hold::plan_card_lookups(
                registry.as_deref(),
                app_match.as_ref(),
                ctx.route_id.as_deref(),
                &crate::hold::SummaryRequest {
                    method: &ctx.method,
                    host: &host,
                    base_path: inst
                        .filter(|_| app_match.as_ref().is_some_and(|m| m.instance))
                        .and_then(|i| i.base_path.as_deref()),
                    path: &red_app_path0,
                    query: query.as_deref(),
                    content_type: content_type.as_deref(),
                    header: &hdr0,
                    body_prefix: &peek,
                    truncated: peek_truncated,
                    headers: &[],
                    raw_path: &app_path,
                    lookups: aurora_summary::template::no_lookups(),
                    hints: &aurora_headers.context,
                    push: push_updates.as_ref(),
                },
            );
            card_results = match (&winner, &registry, &app_match) {
                (Some(Cand::App(conn)), Some(l), Some(m)) => {
                    self.card_lookups(&card_lookups::CardLookups {
                        approval: a,
                        planned,
                        registry: l,
                        app: m,
                        conn,
                        identity: &identity,
                        scheme,
                        host: &host,
                        port,
                        serving: inst.filter(|_| m.instance),
                        instances: &rv.instances,
                        own_server,
                        approval_id: released.and_then(|r| r.approval_id),
                        condition: false,
                    })
                    .await
                }
                // No connection to read with: nothing is sent, and the card says so.
                _ => planned
                    .iter()
                    .map(|p| {
                        (
                            p.name.clone(),
                            aurora_summary::template::LookupResult::NotVerified(
                                aurora_summary::template::NotVerified::Unreadable,
                            ),
                        )
                    })
                    .collect(),
            };
            let unverified = aurora_summary::template::any_unverified(a, &card_results);
            if a.lookup_required && unverified {
                let err = ApiError::new(
                    StatusCode::FORBIDDEN,
                    "card_lookup_unverified",
                    card_lookups::refusal(a, &card_results),
                )
                .with_details(json!({
                    "app_id": ctx.app_id,
                    "tool_id": ctx.tool_id,
                    "stage": if released.is_some() { "release" } else { "hold" },
                }));
                return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Error));
            }
            if let Some(shown) = released.and_then(|r| r.card)
                && shown != aurora_summary::template::lookup_keys(a, &card_results).as_slice()
            {
                // What the approver saw is no longer what the app says: not executed, asked
                // again with the new card, not charged twice. The row says why.
                card_changed = true;
                ctx.decision = RequestDecision::Blocked;
                self.log
                    .record(ctx.row(409, None, Some("approval_card_changed")));
                ctx.decision = RequestDecision::Allow;
            }
        }
        // 7c. (FIX-331, D-555) Nobody is asked about a request whose card cannot show a value
        // the tool's entry declares whole (a commit message): refused instead.
        if d.verdict == Verdict::NeedsApproval && !granted && self.holds.is_some() {
            let hdr = |n: &str| {
                headers
                    .get(n)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            };
            let red_app_path = crate::reqlog::redact_path(&app_path);
            if let Some(why) = crate::hold::card_unshown(
                registry.as_deref(),
                app_match.as_ref(),
                ctx.route_id.as_deref(),
                &crate::hold::SummaryRequest {
                    method: &ctx.method,
                    host: &host,
                    base_path: inst
                        .filter(|_| app_match.as_ref().is_some_and(|m| m.instance))
                        .and_then(|i| i.base_path.as_deref()),
                    path: &red_app_path,
                    query: query.as_deref(),
                    content_type: content_type.as_deref(),
                    header: &hdr,
                    body_prefix: &peek,
                    truncated: peek_truncated,
                    headers: &[],
                    raw_path: &app_path,
                    lookups: &card_results,
                    hints: &aurora_headers.context,
                    push: push_updates.as_ref(),
                },
            ) {
                let err = ApiError::new(
                    StatusCode::FORBIDDEN,
                    card_lookups::unshown_code(&why),
                    card_lookups::unshown_refusal(&why),
                )
                .with_details(json!({
                    "app_id": ctx.app_id,
                    "tool_id": ctx.tool_id,
                }));
                // (P6-GL2-3) A held push naming more refs than a card lists is refused.
                let decision = if matches!(why, aurora_summary::template::Unshown::TooManyRefs(_)) {
                    RequestDecision::PushTooManyRefs
                } else {
                    RequestDecision::Error
                };
                return Outcome::Respond(self.refuse(ctx, &err, decision));
            }
        }
        if d.verdict == Verdict::NeedsApproval
            && (released.is_none() || card_changed)
            && !granted
            && let Some(holds) = &self.holds
        {
            // 8. approval hold (nothing decrypted yet).
            let red_path = crate::reqlog::redact_path(&path);
            let red_app_path = crate::reqlog::redact_path(&app_path);
            let hdr = |n: &str| {
                headers
                    .get(n)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            };
            let all_headers: Vec<(String, String)> = headers
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                .collect();
            let summary = crate::hold::build_summary_hooked(
                self.summarizer.as_deref(),
                registry.as_deref(),
                app_match.as_ref(),
                ctx.route_id.as_deref(),
                &crate::hold::SummaryRequest {
                    method: &ctx.method,
                    host: &host,
                    // (D-467) `{request.host}` in a link carries the registration's base path.
                    base_path: inst
                        .filter(|_| app_match.as_ref().is_some_and(|m| m.instance))
                        .and_then(|i| i.base_path.as_deref()),
                    // `{path.N}` in the summary counts from the app path (D-231); the approval
                    // display below keeps the full path.
                    path: &red_app_path,
                    query: query.as_deref(),
                    content_type: content_type.as_deref(),
                    header: &hdr,
                    body_prefix: &peek,
                    truncated: peek_truncated,
                    headers: &all_headers,
                    raw_path: &app_path,
                    lookups: &card_results,
                    hints: &aurora_headers.context,
                    push: push_updates.as_ref(),
                },
            )
            .await;
            let mk_hold = || HoldRequest {
                identity: &identity,
                method: &ctx.method,
                host: &host,
                path: &red_path,
                // (P6-GL2-2, SEC-201) A hold the tool's `approval: always` made, under a rule
                // that allows it, is the app's: no rule is named, and "Always allow" has none to
                // turn into an allowance.
                rule: ctx
                    .rule
                    .as_ref()
                    .filter(|_| !(d.always_ask && d.package_ask))
                    .map(|(i, n)| (*i, n.as_str())),
                package_ask: d.package_ask,
                connection_id: ctx.connection_id,
                app_id: ctx.app_id.as_deref(),
                tool_id: ctx.tool_id.as_deref(),
                route_id: ctx.route_id.as_deref(),
                batch: &aurora_headers,
                summary: &summary,
                rule_timeout_secs: d.approval_timeout_secs,
            };
            // 8b. (P4-011B-1, C-820) Park instead of hold when every eligibility condition of
            // `07 §Park and resume` holds at this moment; otherwise the request is held exactly as
            // before (timeout clamped to `approvals.max_timeout_secs`). Parking is decided when
            // the request is received: a live hold is never turned into a park, so the card of
            // a held request is always read again at release (P6-CARD-1) and a parked one never.
            if let Some((park_cfg, conversation_id, rule_id)) = park_on {
                if !whole_tried {
                    whole_body = crate::park::buffer_whole(
                        &mut body,
                        park_cfg.max_body_bytes,
                        aurora_core::limits::PARK_BODY_READ_TIMEOUT,
                    )
                    .await
                    .whole;
                }
                if let Some(bytes) = &whole_body
                    && speaker_independent(&rv, &facts, &d, &selected, &creds, identity.agent_id)
                {
                    let inputs = aurora_policy::park::Inputs {
                        agent_id: identity.agent_id,
                        conversation_id,
                        method: &ctx.method,
                        host: &host,
                        port,
                        path: &path,
                        query: query.as_deref(),
                        body_sha256: aurora_policy::park::body_digest(bytes),
                        rule_logical_id: rule_id,
                        credential: cred_ref,
                        tool_id: ctx.tool_id.as_deref(),
                    };
                    let answer = holds
                        .park(crate::park::ParkRequest {
                            hold: mk_hold(),
                            inputs: &inputs,
                            card_lookups: tool_approval.and_then(crate::park::card_digest),
                        })
                        .await;
                    return Outcome::Respond(self.park_refusal(ctx, &rv, &park_cfg, answer));
                }
            }
            // (FIX-384, C-1284) A push whose client asked for a sideband is told it waits, once
            // the approval is stored (a store that is down never shows "waiting").
            let notify: Option<Box<dyn FnOnce() + Send + '_>> = push_signal.as_ref().map(|sig| {
                let held = crate::pipeline::PushHeld {
                    timeout: holds.effective_timeout(d.approval_timeout_secs),
                    app: app_match
                        .as_ref()
                        .map_or_else(String::new, |m| m.app.about.name.clone()),
                };
                Box::new(move || sig.held(held)) as Box<dyn FnOnce() + Send + '_>
            });
            let (recorded, outcome) = holds.hold_notified(mk_hold(), notify).await;
            ctx.approval_id = recorded;
            match outcome {
                // (FIX-084) Not forwarded on the strength of the pre-hold decision: the second
                // pass resolves the credential and evaluates policy again, against the policy in
                // force now, with the request exactly as it was held (the body is the buffered one).
                HoldOutcome::Approved => {
                    let again = PipelineRequest {
                        identity,
                        lane,
                        scheme,
                        host,
                        port,
                        method,
                        path,
                        query,
                        headers,
                        aurora_headers,
                        upgrade,
                        body,
                        push: push_signal,
                    };
                    // What the approver was shown, to read again at release (P6-CARD-1).
                    let shown: Option<Vec<Option<String>>> = tool_approval
                        .map(|a| aurora_summary::template::lookup_keys(a, &card_results));
                    let released = Released {
                        card: shown.as_deref(),
                        started: ctx.started,
                        bodyless,
                        had_credential: winner.is_some(),
                        approval_id: recorded,
                    };
                    return Box::pin(self.handle_with(again, Some(released))).await;
                }
                HoldOutcome::Denied(id) => {
                    let err = ApiError::new(
                        StatusCode::FORBIDDEN,
                        "manual_approval_denied",
                        format!(
                            "A reviewer denied this request. Do not retry it unchanged.{}",
                            if raw_card { RAW_CARD_SENTENCE } else { "" }
                        ),
                    )
                    .with_details(json!({ "approval_id": id }));
                    return Outcome::Respond(self.refuse(
                        ctx,
                        &err,
                        RequestDecision::ApprovalDenied,
                    ));
                }
                HoldOutcome::Expired(id) => {
                    // (C-1266) An activation that changed the app's tools expired it.
                    let sentence = expired_sentence(
                        holds,
                        id,
                        "No reviewer decided in time, so this request was not sent.",
                    )
                    .await;
                    let err = ApiError::new(
                        StatusCode::FORBIDDEN,
                        "manual_approval_expired",
                        format!(
                            "{sentence}{}",
                            if raw_card { RAW_CARD_SENTENCE } else { "" }
                        ),
                    )
                    .with_details(json!({ "approval_id": id }));
                    return Outcome::Respond(self.refuse(
                        ctx,
                        &err,
                        RequestDecision::ApprovalExpired,
                    ));
                }
                HoldOutcome::Restarting => {
                    ctx.decision = RequestDecision::Error;
                    self.log
                        .record(ctx.row(503, None, Some("gateway_restarting")));
                    return Outcome::Respond(guidance::restarting());
                }
                HoldOutcome::StoreUnavailable => {
                    let err = self.approval_store_unavailable();
                    return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Error));
                }
            }
        } else if granted
            || (released.is_some() && matches!(d.verdict, Verdict::Allow | Verdict::NeedsApproval))
        {
            // The approval stands: released, whatever the rules now say about asking (or a
            // parked approval's grant was consumed above: logged `approved`, `resumed = true`).
            ctx.decision = RequestDecision::Approved;
        } else if let Some((err, decision)) = self.verdict_error(
            &rv,
            &d,
            &ctx.method,
            &path,
            &host,
            identified.map(|i| (i.tool.id.as_str(), i.scopes())),
            AppWords {
                id: ctx.app_id.as_deref(),
                name: app_match.as_ref().map(|m| m.app.about.name.as_str()),
                near: near_title.as_deref(),
            },
        ) {
            return Outcome::Respond(self.refuse(ctx, &err, decision));
        }
        self.apply_hits(&d, &pk);
        // (lane review 2026-11-25) A tool that declares a response projection, or a route that
        // declares its answer's shape, has every answer reduced to it on the response path, for
        // every caller. It belongs to the matched tool, so all three forwarding paths below
        // attach it: a connection, a granted secret on the app's host, and no credential at
        // all. (`block_untooled` does not keep such a tool off the last two: it only refuses
        // requests that match no tool, and only under a connection.) The answer must arrive
        // readable, so the request asks for no compressed encoding (an upstream that compresses
        // anyway is withheld, never streamed unchecked). Removed before injection, so no
        // signature covers the header.
        // (P6-GL2-2, SEC-204) An `answer_drop` of the route, else of the tool: the shape first,
        // then the drop.
        let drop_names: Vec<String> = route
            .and_then(|r| r.answer_drop.clone())
            .or_else(|| tool.and_then(|t| t.answer_drop.clone()))
            .unwrap_or_default();
        let answer = route
            .and_then(|r| {
                Some(AnswerFilter::Shape(Box::new(
                    aurora_registry::manifest::Reduction {
                        shape: r.answer_shape.clone()?,
                        own_server_actions: r.own_server_actions.clone(),
                        origin: aurora_registry::manifest::Origin {
                            https: scheme == crate::pipeline::Scheme::Https,
                            host: host.clone(),
                            port,
                        },
                        drop: drop_names.clone(),
                    },
                )))
            })
            .or_else(|| {
                route
                    .and_then(|r| r.project.clone())
                    .or_else(|| tool.and_then(|t| t.project.clone()))
                    .map(AnswerFilter::Project)
            })
            .or_else(|| (!drop_names.is_empty()).then(|| AnswerFilter::Drop(drop_names.clone())));
        if answer.is_some() {
            headers.remove("accept-encoding");
        }
        // 11. injection (plaintext fetched only now).
        if let Some(Cand::App(conn)) = &winner {
            let Some(m) = &app_match else {
                return Outcome::Respond(self.refuse(
                    ctx,
                    &credential_unavailable("connection"),
                    RequestDecision::Error,
                ));
            };
            let unavailable = |s: &Self, ctx: Ctx| {
                Outcome::Respond(s.refuse(
                    ctx,
                    &credential_unavailable("connection"),
                    RequestDecision::Error,
                ))
            };
            // (D-74, SEC-04/SEC-59) An instance-bound connection is injected only on its
            // instance's exact host; one that is not bound never rides on an instance host.
            match mechanisms::route::instance_guard(
                conn.instance_id,
                conn.instance_host.as_deref(),
                conn.instance_base_path.as_deref(),
                inst_id.filter(|_| m.instance),
                &host,
                &path,
            ) {
                Ok(()) => {}
                Err(mechanisms::route::GuardError::Mismatch { expected }) => {
                    let err =
                        guidance::host_mismatch(&expected, conn.instance_base_path.as_deref());
                    return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::GuardRefused));
                }
                Err(mechanisms::route::GuardError::Unavailable) => {
                    return unavailable(self, ctx);
                }
            }
            if let Some(t) = &m.entry.tenant {
                match mechanisms::route::tenant_guard(t, conn.tenant_host.as_deref(), &host) {
                    Ok(()) => {}
                    Err(mechanisms::route::GuardError::Mismatch { expected }) => {
                        let err = ApiError::new(
                            StatusCode::MISDIRECTED_REQUEST,
                            "host_mismatch",
                            format!("This connection is bound to {expected}; send the request to that host."),
                        )
                        .with_details(json!({ "expected_host": expected }));
                        return Outcome::Respond(self.refuse(
                            ctx,
                            &err,
                            RequestDecision::GuardRefused,
                        ));
                    }
                    Err(mechanisms::route::GuardError::Unavailable) => {
                        return unavailable(self, ctx);
                    }
                }
            }
            let pkg_ctx: &[String] = registry
                .as_ref()
                .and_then(|l| {
                    l.snapshot
                        .packages
                        .iter()
                        .find(|p| p.package_id == m.app.package_id)
                })
                .map_or(&[], |p| p.context.as_slice());
            if conn.reauth_required {
                return Outcome::Respond(self.refuse(
                    ctx,
                    &reauth_required(&conn.app_id, conn.id, &self.links(&rv).reconnect(conn.id)),
                    RequestDecision::Error,
                ));
            }
            let cmap = self.context_map(&identity, conn, pkg_ctx).await;
            // 10. token freshness (after the decision): refresh / mint under the lock.
            let refreshed;
            let conn: &Arc<apps::ConnCand> = match (&self.tokens, &registry) {
                (Some(t), Some(l))
                    if TokenManager::applies(m.app, conn.connect_method.as_deref()) =>
                {
                    match t.ensure_fresh(l, conn, &cmap, false).await {
                        Ok(c) => {
                            refreshed = Arc::new(c);
                            &refreshed
                        }
                        Err(e) => {
                            // (FIX-295) A refused token endpoint is the account's health line.
                            if matches!(e, RefreshError::Refused(_))
                                && let Some(pool) = &self.touch_pool
                            {
                                self.account_health.record(
                                    pool,
                                    AccountId::Connection(conn.id),
                                    Observed::Unreachable,
                                );
                            }
                            return Outcome::Respond(self.refuse(
                                ctx,
                                &self.refresh_error(&rv, conn, e),
                                RequestDecision::Error,
                            ));
                        }
                    }
                }
                _ => conn,
            };
            ctx.connection_id = Some(conn.id);
            let raw = match self.plaintext.get_connection(conn).await {
                Ok(v) => v,
                Err(PlaintextError::StoreUnavailable(store_id)) => {
                    let err = ApiError::unavailable(
                        "secret_store_unavailable",
                        "The secret store is unreachable. Retry shortly.",
                    )
                    .with_details(json!({ "store_id": store_id }));
                    return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Error));
                }
                Err(PlaintextError::DatabaseUnavailable) => {
                    let err = guidance::gateway_degraded("credential_store_unavailable");
                    return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Error));
                }
                Err(PlaintextError::Unavailable) => return unavailable(self, ctx),
            };
            let Some(exec) = Exec::new(m.app, pkg_ctx, conn, raw.expose(), cmap.clone()) else {
                return unavailable(self, ctx);
            };
            // (FIX-339) A pasted token the app's package refuses by its scopes is never used.
            let gate = self.scope_gate();
            let scopes = match &registry {
                Some(l) => {
                    let served = refuse::Served {
                        registry: l,
                        instances: &rv.instances,
                        scheme,
                        host: &host,
                        port,
                        serving: inst.filter(|_| m.instance),
                    };
                    gate.allow(m.app, &served, conn, &exec).await
                }
                None => Ok(None),
            };
            let scopes = match scopes {
                Ok(s) => s,
                Err(stop) => {
                    let decision = match &stop {
                        refuse::ScopeStop::Refused(_) => RequestDecision::GuardRefused,
                        refuse::ScopeStop::Unread { rejected } => {
                            if *rejected && let Some(pool) = &self.touch_pool {
                                self.account_health.record(
                                    pool,
                                    AccountId::Connection(conn.id),
                                    Observed::Rejected,
                                );
                            }
                            RequestDecision::Error
                        }
                    };
                    return Outcome::Respond(self.refuse(ctx, &stop.error(), decision));
                }
            };
            // 9. token interception: answered locally, never forwarded.
            if let Some(i) = &m.entry.intercept
                && mechanisms::intercept::matches(i, &method, &app_path)
            {
                let Some(tok) = exec.credential("access_token") else {
                    return unavailable(self, ctx);
                };
                let expires_in = conn
                    .expires_at
                    .map_or(3600, |e| (e - chrono::Utc::now()).num_seconds());
                ctx.injected = 1;
                self.touch(conn.id);
                self.log.record(ctx.row(200, None, None));
                return Outcome::Respond(mechanisms::intercept::token_response(tok, expires_in));
            }
            // 11-12. inject, route, transform, finalize.
            let vars = exec.vars();
            let refreshing = self.stale_retry_eligible(
                m,
                conn.connect_method.as_deref(),
                bodyless,
                upgrade.is_some(),
            );
            // (C-1186) A pasted token has another writer (a person, or a channel connector that
            // rotates it): a 401 may only mean that the cached one was replaced. The request can
            // be sent again when its body is held whole.
            let mut held: Option<Bytes> = None;
            let rereading = !own_server
                && upgrade.is_none()
                && m.entry.transform.is_none()
                && m.entry.intercept.is_none()
                && self.touch_pool.is_some()
                && !self.db_down()
                && from_fields_method(m.app, conn.connect_method.as_deref());
            if rereading {
                let limit = self.condition_body_limit.load(Ordering::Relaxed);
                (held, body) = hold_whole(body, bodyless, limit).await;
            }
            let pre = (refreshing || held.is_some()).then(|| (headers.clone(), query.clone()));
            let mut new_path = path.clone();
            let mut up_host = host.clone();
            let mut ok =
                match inject_and_route(m.entry, &vars, &mut headers, &mut new_path, &mut query) {
                    Ok(h) => {
                        if let Some(h) = h {
                            up_host = h;
                        }
                        true
                    }
                    Err(()) => false,
                };
            if ok && let Some(mechanisms::Transform::GitCommitTrailer(t)) = &m.entry.transform {
                match mechanisms::transform::git_commit_trailer(
                    t,
                    &vars,
                    &method,
                    &mut headers,
                    body,
                )
                .await
                {
                    Ok(b) => body = b,
                    Err(_) => return unavailable(self, ctx),
                }
            }
            if ok {
                ok = finalize_request(
                    m.entry,
                    &vars,
                    &method,
                    &up_host,
                    port,
                    scheme,
                    &new_path,
                    query.as_deref(),
                    &mut headers,
                )
                .is_ok();
            }
            if !ok {
                return unavailable(self, ctx);
            }
            // (FIX-290) This request won a granted connection: if an instance administrator's
            // registration serves it and the connection is that registration's, it may reach the
            // registered host on a private address.
            let app_host = mechanisms::route::self_hosted_allowance(
                inst.filter(|_| m.instance),
                conn.instance_id,
                scheme,
                &up_host,
                port,
            );
            ctx.injected = 1;
            self.touch(conn.id);
            let fb = self.fallback(&rv, app_match.as_ref(), &ungranted, &host);
            let passthrough = pass_challenge(app_match.as_ref());
            // (D-275, SEC-109) A person-pinned server's stages place nothing in the URL (`basic`,
            // `bearer`, `header` only), and its answers name the account (CalDAV hrefs carry the
            // username): the non-secret fields are no needles, but every secret field (raw,
            // percent-encoded, base64, and base64 of `user:secret`) is: a server reflecting the
            // `Authorization` header or the password is withheld.
            let echo = if own_server {
                inject::secret_needles(
                    m.app
                        .credentials
                        .iter()
                        .filter(|c| c.secret)
                        .filter_map(|c| exec.credential(&c.name)),
                    exec.credential("username"),
                )
            } else {
                inject::url_needles(
                    exec.string_values().map(str::as_bytes),
                    &new_path,
                    query.as_deref(),
                )
            };
            // The needles of the response check are made from the first send's values, so a
            // request that placed one in the URL is never sent again with other values.
            let placed_in_url = !echo.is_empty();
            let hook = self.hook(
                &rv,
                ctx,
                fb,
                app_label(app_match.as_ref()),
                passthrough,
                None,
                echo,
                answer,
            );
            let renew = match (&self.tokens, &self.touch_pool) {
                (Some(t), _) if refreshing => Some((
                    Renew::Refresh(t.clone()),
                    m.app
                        .token_for(conn.connect_method.as_deref())
                        .map(|t| t.stale_codes.clone())
                        .unwrap_or_default(),
                )),
                (_, Some(pool)) if held.is_some() && !placed_in_url => Some((
                    Renew::Reread(pool.clone()),
                    vec![aurora_registry::manifest::StaleCode {
                        status: 401,
                        body_contains: None,
                    }],
                )),
                _ => None,
            };
            // (FIX-380) A tool with a condition is never sent again with a renewed credential: the
            // condition was judged for the account that was used, not for the one that replaced it.
            let conditioned = tool.is_some_and(|t| m.app.conditions.contains_key(&t.id));
            let retry = match (pre, renew, &registry) {
                _ if conditioned => None,
                (Some((h0, q0)), Some((renew, codes)), Some(l)) => Some(Box::new(StaleRetry {
                    renew,
                    body: held,
                    plaintext: self.plaintext.clone(),
                    loaded: l.clone(),
                    conn: (**conn).clone(),
                    entry: m.entry.clone(),
                    codes,
                    pkg_ctx: pkg_ctx.to_vec(),
                    context: cmap,
                    scheme,
                    up_host: up_host.clone(),
                    port,
                    method: method.clone(),
                    path: path.clone(),
                    query: q0,
                    headers: h0,
                    app_host: app_host.clone(),
                    account_health: hook.account_health.clone(),
                    health_told: hook.health_told.clone(),
                    scopes: scopes.map(|s| (gate, s)),
                })
                    as Box<dyn Retry>),
                _ => None,
            };
            return Outcome::Forward(PreparedRequest {
                scheme,
                host: up_host,
                port,
                method,
                path: new_path,
                query,
                headers,
                upgrade,
                body,
                hook: Some(hook),
                response_headers,
                retry,
                // (D-251) Only a request that won a granted connection of an LDAP app carries
                // the block: the lane is a capability the grant confers, not open egress.
                ldap: crate::ldap::is_ldap_host(&host)
                    .then(|| m.app.ldap.clone())
                    .flatten(),
                link: None,
                app_host,
            });
        }
        if let Some(Cand::Secret(c)) = &winner {
            // (P4-LLM-4, 06 step 6a, C-805) A SigV4-signed LLM request is buffered whole, up to `LLM_SIGN_BODY_MAX`;
            // a larger one is refused 413 before any secret is opened.
            let signs = matches!(
                &c.injection,
                crate::resolve::Injection::Llm(l) if matches!(
                    l.header,
                    aurora_llm::InjectionHeader::AwsSigV4 | aurora_llm::InjectionHeader::AwsAssumeRole
                )
            );
            let sign_body = if signs {
                let limit = aurora_core::limits::LLM_SIGN_BODY_MAX;
                let (prefix, _, replay) = buffer_prefix(body, limit + 1).await;
                body = replay;
                if prefix.len() > limit {
                    let err = ApiError::new(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "llm_request_too_large",
                        "The request body is too large to be signed for this endpoint.",
                    )
                    .with_details(json!({ "limit_bytes": limit }));
                    return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Error));
                }
                Some(prefix)
            } else {
                None
            };
            let value = match self.plaintext.get(c).await {
                Ok(v) => v,
                Err(PlaintextError::StoreUnavailable(store_id)) => {
                    let err = ApiError::unavailable(
                        "secret_store_unavailable",
                        "The secret store is unreachable. Retry shortly.",
                    )
                    .with_details(json!({ "store_id": store_id }));
                    return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Error));
                }
                Err(PlaintextError::DatabaseUnavailable) => {
                    let err = guidance::gateway_degraded("credential_store_unavailable");
                    return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Error));
                }
                Err(PlaintextError::Unavailable) => {
                    let err = credential_unavailable("secret");
                    return Outcome::Respond(self.refuse(ctx, &err, RequestDecision::Error));
                }
            };
            let mut backstop = None;
            if let (Some(gov), Some(g)) = (&self.governance, &rv.governance)
                && let Some(info) =
                    Governance::backstop_info(g, &host_port, c, &self.links(&rv).secrets())
            {
                // Origin preflight: verify unseen key values before injecting.
                if let Err(err) = gov.preflight(&info, value.expose()).await {
                    return Outcome::Respond(self.refuse(
                        ctx,
                        &err,
                        RequestDecision::GovernanceRefused,
                    ));
                }
                backstop = Some((gov.clone(), info));
            }
            let mut new_path = path.clone();
            // (P4-LLM-2, C-807) A minted mode injects the token the mint service produced from the value.
            let minted = match self.llm_token(c, value.expose()).await {
                Ok(t) => t,
                Err(e) => {
                    let err = credential_unavailable("llm_mint")
                        .with_details(json!({ "kind": "llm_mint", "reason": e.reason() }));
                    let code = if e.class == aurora_llm::mint::MintClass::Rejected {
                        "llm_auth"
                    } else {
                        "credential_unavailable"
                    };
                    ctx.decision = RequestDecision::Error;
                    self.log.record(ctx.row(502, None, Some(code)));
                    return Outcome::Respond(guidance::response(&err));
                }
            };
            let target = Target {
                headers: &mut headers,
                path: &mut new_path,
                query: &mut query,
            };
            let r = if let Some(sb) = &sign_body {
                self.sign_llm(
                    c,
                    minted.as_deref(),
                    value.expose(),
                    &method,
                    scheme,
                    &host,
                    port,
                    sb,
                    target,
                )
            } else {
                match &minted {
                    Some(t) => inject::apply_minted(c, t.expose().as_bytes(), target),
                    None => inject::apply(c, value.expose(), target),
                }
            };
            if r.is_err() {
                return Outcome::Respond(self.refuse(
                    ctx,
                    &credential_unavailable("secret"),
                    RequestDecision::Error,
                ));
            }
            ctx.injected = 1;
            self.touch(c.id);
            let fb = self.fallback(&rv, app_match.as_ref(), &ungranted, &host);
            let echo =
                inject::url_needles([value.expose().as_slice()], &new_path, query.as_deref());
            let llm = (c.kind == aurora_policy::facts::SecretKind::Llm)
                .then(|| c.provider.clone().zip(c.llm_endpoint.clone()))
                .flatten();
            let mut hook = self.hook(
                &rv,
                ctx,
                fb,
                app_label(app_match.as_ref()),
                false,
                backstop,
                echo,
                answer,
            );
            hook.llm = llm;
            return Outcome::Forward(PreparedRequest {
                scheme,
                host,
                port,
                method,
                path: new_path,
                query,
                headers,
                upgrade,
                body,
                hook: Some(hook),
                response_headers,
                retry: None,
                ldap: None,
                link: None,
                app_host: None,
            });
        }
        let fb = self.fallback(&rv, app_match.as_ref(), &ungranted, &host);
        let passthrough = pass_challenge(app_match.as_ref());
        let hook = self.hook(
            &rv,
            ctx,
            fb,
            app_label(app_match.as_ref()),
            passthrough,
            None,
            Vec::new(),
            answer,
        );
        Outcome::Forward(PreparedRequest {
            scheme,
            host,
            port,
            method,
            path,
            query,
            headers,
            upgrade,
            body,
            hook: Some(hook),
            response_headers,
            retry: None,
            ldap: None,
            link: None,
            app_host: None,
        })
    }
}

impl PolicyHandler {
    /// One request-log row for an answer the proxy made without a decision.
    fn log_answer(
        &self,
        identity: &Arc<Ident>,
        lane: &'static str,
        method: &str,
        host: &str,
        err: &ApiError,
        decision: RequestDecision,
    ) {
        let ctx = Ctx {
            identity: identity.clone(),
            lane,
            method: method.to_owned(),
            host: host.to_owned(),
            path: "/".into(),
            started: Instant::now(),
            secret_id: None,
            decision,
            rule: None,
            injected: 0,
            app_id: None,
            tool_id: None,
            route_id: None,
            llm_model: None,
            connection_id: None,
            counter_fallback: false,
            approval_id: None,
            resumed: false,
        };
        self.log
            .record(ctx.row(err.status().as_u16(), None, Some(err.code())));
    }
}

#[async_trait::async_trait]
impl RequestHandler for PolicyHandler {
    async fn handle(&self, req: PipelineRequest) -> Outcome {
        let outcome = self.handle_with(req, None).await;
        match outcome {
            // (D-251) A request on an LDAP app's synthetic host is answered by the LDAP lane
            // only when it won a granted connection of that app (then it carries the approved
            // `ldap` block). Anything else on that host — no connection, no grant, a host of no
            // LDAP app — is never forwarded and never reaches a directory.
            Outcome::Forward(mut p)
                if crate::ldap::is_ldap_host(&p.host)
                    && (p.ldap.is_none() || p.scheme == crate::pipeline::Scheme::Http) =>
            {
                // (FIX-153, C-892) Plain HTTP is its own refusal; the others say why and where
                // to fix it, from the fallback the decision already computed.
                let err = if p.scheme == crate::pipeline::Scheme::Http {
                    let url = format!("https://{}/search", p.host);
                    ApiError::new(
                        StatusCode::BAD_REQUEST,
                        "ldap_https_required",
                        format!("This directory is only served over HTTPS. Use {url}"),
                    )
                    .with_details(json!({ "url": url }))
                } else {
                    p.hook
                        .as_ref()
                        .and_then(|h| h.ldap_refusal())
                        .unwrap_or_else(|| {
                            ApiError::new(
                                StatusCode::FORBIDDEN,
                                "ldap_no_connection",
                                "No installed directory app serves this host.",
                            )
                            .with_details(json!({ "reason": "no_app" }))
                        })
                };
                if let Some(h) = p.hook.take() {
                    h.on_error(&err);
                }
                Outcome::Respond(guidance::response(&err))
            }
            // (P5-ICS) Nothing on a secret-link host is ever forwarded as received: only the lane's
            // own answer (`link` set) leaves the decision path.
            Outcome::Forward(p)
                if aurora_registry::manifest::SecretLink::id_label(&p.host).is_some()
                    && p.link.is_none() =>
            {
                let err = ApiError::new(
                    StatusCode::FORBIDDEN,
                    "link_no_connection",
                    "No calendar link serves this host.",
                );
                Outcome::Respond(guidance::response(&err))
            }
            o => o,
        }
    }

    async fn db_open(
        self: Arc<Self>,
        identity: &Arc<Ident>,
        connection_id: Uuid,
    ) -> Result<DbOpened, DbOpenError> {
        let refuse = |code: &str, msg: &str| {
            DbOpenError::Refused(ApiError::new(StatusCode::FORBIDDEN, code, msg))
        };
        let unavailable = || {
            DbOpenError::Unavailable(ApiError::unavailable(
                "policy_unavailable",
                "Policy cannot be evaluated right now. Retry shortly.",
            ))
        };
        // One message for "no such connection" and "not granted": no enumeration of ids.
        let not_granted = || {
            refuse(
                "access_restricted",
                "This agent has not been granted a database connection with this id. Ask a workspace admin to grant it.",
            )
        };
        if crate::byo::needs_context_credential(identity) {
            return Err(DbOpenError::Refused(crate::byo::context_required(
                "/v1/agent/context-credentials",
            )));
        }
        let dbc = match self.resolver.db_connection(identity, connection_id).await {
            Ok(Some(c)) => c,
            Ok(None) => return Err(not_granted()),
            Err(e) => {
                tracing::warn!(error = %e, "database connection resolution failed");
                return Err(unavailable());
            }
        };
        let host = crate::db::synthetic_host(connection_id);
        let rv = match self.resolver.resolve(identity, &host, 443).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "policy resolution failed");
                return Err(unavailable());
            }
        };
        let cred = dbc.conn.credential();
        let selected: HashSet<_> = selected_candidates(
            rv.all_rules(),
            &facts_identity(identity),
            std::slice::from_ref(&cred),
        );
        if !selected.contains(&cred.key()) {
            return Err(not_granted());
        }
        if dbc.unavailable {
            return Err(refuse(
                "app_unavailable",
                "This app is not available to this workspace under the organization's app policy.",
            ));
        }
        match dbc.status.as_str() {
            "active" => {}
            "disabled" => {
                return Err(refuse(
                    "connection_disabled",
                    "This database connection is disabled. Ask a workspace admin to enable it.",
                ));
            }
            _ => {
                return Err(refuse(
                    "reauth_required",
                    "This database connection needs its credentials updated by a workspace admin.",
                ));
            }
        }
        let is_db = dbc
            .registry
            .as_ref()
            .and_then(|l| l.snapshot.app(&dbc.conn.app_id))
            .and_then(|a| a.database.as_ref())
            .is_some_and(|d| d.engine == "postgres");
        if !is_db {
            return Err(refuse(
                "not_a_database_connection",
                "This connection is not a PostgreSQL database connection.",
            ));
        }
        let raw = match self.plaintext.get_connection(&dbc.conn).await {
            Ok(v) => v,
            Err(PlaintextError::StoreUnavailable(_)) => {
                return Err(DbOpenError::Unavailable(ApiError::unavailable(
                    "secret_store_unavailable",
                    "The secret store is unreachable. Retry shortly.",
                )));
            }
            Err(PlaintextError::DatabaseUnavailable) => {
                return Err(DbOpenError::Unavailable(guidance::gateway_degraded(
                    "credential_store_unavailable",
                )));
            }
            Err(PlaintextError::Unavailable) => {
                return Err(DbOpenError::Unavailable(credential_unavailable(
                    "connection",
                )));
            }
        };
        let endpoint = DbEndpoint::from_credentials(raw.expose(), &dbc.conn.metadata).map_err(|e| {
            tracing::warn!(connection = %connection_id, error = %e, "unusable database credentials");
            DbOpenError::Unavailable(credential_unavailable("connection"))
        })?;
        self.touch(dbc.conn.id);
        Ok(DbOpened {
            endpoint,
            label: dbc.conn.label.clone(),
            authorizer: Arc::new(DbSession {
                handler: self.clone(),
                identity: identity.clone(),
                conn: dbc.conn,
                host,
            }),
        })
    }

    fn byo_refused(
        &self,
        identity: &Arc<Ident>,
        method: &str,
        host: &str,
        reason: crate::byo::Refusal,
        err: &ApiError,
    ) {
        let ctx = Ctx {
            identity: identity.clone(),
            lane: "mitm",
            method: method.to_owned(),
            host: host.to_owned(),
            path: "/".into(),
            started: Instant::now(),
            secret_id: None,
            decision: RequestDecision::Blocked,
            rule: None,
            injected: 0,
            app_id: None,
            tool_id: None,
            route_id: None,
            llm_model: None,
            connection_id: None,
            counter_fallback: false,
            approval_id: None,
            resumed: false,
        };
        let _ = reason;
        self.log
            .record(ctx.row(err.status().as_u16(), None, Some(err.code())));
    }

    fn decision_failed(
        &self,
        identity: &Arc<Ident>,
        lane: &'static str,
        method: &str,
        host: &str,
        err: &ApiError,
    ) {
        // A fault of the gateway's own, not a policy block.
        self.log_answer(identity, lane, method, host, err, RequestDecision::Error);
    }

    fn body_stalled(
        &self,
        identity: &Arc<Ident>,
        lane: &'static str,
        method: &str,
        host: &str,
        err: &ApiError,
    ) {
        self.log_answer(identity, lane, method, host, err, RequestDecision::Blocked);
    }

    async fn open_lane_check(&self, identity: &Ident, host: &str, port: u16) -> OpenLaneDecision {
        let ctx = Ctx {
            identity: Arc::new(identity.clone()),
            lane: "open",
            method: "CONNECT".into(),
            host: host.to_owned(),
            path: "/".into(),
            started: Instant::now(),
            secret_id: None,
            decision: RequestDecision::Allow,
            rule: None,
            injected: 0,
            app_id: None,
            tool_id: None,
            route_id: None,
            llm_model: None,
            connection_id: None,
            counter_fallback: false,
            approval_id: None,
            resumed: false,
        };
        let rv = match self.resolver.resolve(identity, host, port).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "policy resolution failed");
                let err = policy_unavailable(&e);
                self.refuse(ctx, &err, RequestDecision::Error);
                return OpenLaneDecision::Deny(err);
            }
        };
        // (RFE-003 a) Open-lane posture, before any policy evaluation. Facts are the
        // CONNECT-time facts of `07 §CONNECT-time evaluation`: host/port/identity only.
        let facts = RequestFacts {
            host: host.to_owned(),
            port,
            path: "/".into(),
            query: None,
            method: "CONNECT".into(),
            body_prefix: Vec::new(),
            truncated: false,
            app_id: None,
            tool_id: None,
            route_id: None,
            tool_tags: Default::default(),
            winning_credential: None,
            is_llm_host: rv.is_llm_host,
            identity: facts_identity(identity),
            connect_time: true,
            host_apps: if rv.is_llm_host {
                Vec::new()
            } else {
                rv.host_apps.clone()
            },
        };
        let admission = match &rv.governance {
            Some(g) => {
                g.open_lane_admission(rv.ws_open_lane, &rv.org_policy, &rv.ws_policy, &facts)
            }
            // Governance not wired (tests): the workspace's own posture still applies.
            None => match rv.ws_open_lane {
                OpenLanePosture::Enabled => OpenLaneAdmission::Admitted,
                OpenLanePosture::Disabled => OpenLaneAdmission::Disabled,
                OpenLanePosture::AllowlistOnly => {
                    let listed = rv
                        .ws_policy
                        .uncredentialed_allowlist
                        .iter()
                        .any(|a| a.path.is_none() && a.host.matches(host, port));
                    if listed || aurora_policy::connect_allow_admits(&rv.ws_policy, &facts) {
                        OpenLaneAdmission::Admitted
                    } else {
                        OpenLaneAdmission::NotAllowlisted
                    }
                }
            },
        };
        match admission {
            OpenLaneAdmission::Admitted => {}
            OpenLaneAdmission::Disabled => {
                let url = if rv.ws_open_lane == OpenLanePosture::Disabled {
                    self.url(&rv, "policy")
                } else {
                    format!("{}/o/{}/governance", self.external_url, rv.org_slug)
                };
                let err = guidance::open_lane_disabled(&url);
                self.refuse(ctx, &err, RequestDecision::Blocked);
                return OpenLaneDecision::Deny(err);
            }
            OpenLaneAdmission::NotAllowlisted => {
                let url = format!("{}/o/{}/governance", self.external_url, rv.org_slug);
                let err = ApiError::new(
                    StatusCode::FORBIDDEN,
                    "blocked_by_egress_policy",
                    format!("Browser tunnels are limited to allow-listed hosts and {host}:{port} is not on the allow-list. Review the egress allow-list at {url}"),
                )
                .with_details(json!({ "host": host, "port": port, "manage_url": url, "open_lane": true }));
                self.refuse(ctx, &err, RequestDecision::EgressDenied);
                return OpenLaneDecision::Deny(err);
            }
        }
        if let Some(g) = &rv.governance
            && rv.is_llm_host
            && let Err(err) = Governance::check_open_lane(g, &format!("{host}:{port}"))
        {
            self.refuse(ctx, &err, RequestDecision::GovernanceRefused);
            return OpenLaneDecision::Deny(err);
        }
        let pk = self.rate.peek(&rv, identity.agent_id).await;
        let d = evaluate(
            &rv.org_policy,
            &rv.ws_policy,
            &facts,
            pk.counter(&self.counters),
        );
        let mut ctx = ctx;
        ctx.rule = d.deciding_rule().map(|r| (r.logical_id, r.name.clone()));
        match self.verdict_error(&rv, &d, "CONNECT", "/", host, None, AppWords::NONE) {
            None => {
                // A CONNECT counts as one request (consumed once, when it is allowed).
                if let Settled::Refuse(err, decision) =
                    self.rate.settle(&pk, &d, &self.counters).await
                {
                    self.refuse(ctx, &err, decision);
                    return OpenLaneDecision::Deny(err);
                }
                self.apply_hits(&d, &pk);
                OpenLaneDecision::Allow
            }
            Some((err, decision)) => {
                // (RFE-003) A needs-approval verdict refuses the CONNECT (a tunnel is never
                // held); a block by rule says it was applied to the whole host.
                let (err, decision) = if d.verdict == Verdict::NeedsApproval {
                    let name = d
                        .deciding_rule()
                        .map(|r| r.name.clone())
                        .unwrap_or_default();
                    let url = self.url(&rv, "policy");
                    (
                        ApiError::new(
                            StatusCode::FORBIDDEN,
                            "blocked_by_policy",
                            format!("The rule `{name}` requires approval, and a browser tunnel cannot be held for approval. Use the default proxy lane. Review policy at {url}"),
                        )
                        .with_details(json!({
                            "rule_name": name, "reason": "approval_required",
                            "connect_time": true, "manage_url": url
                        })),
                        RequestDecision::ApprovalDenied,
                    )
                } else if matches!(
                    d.verdict,
                    Verdict::Block {
                        reason: BlockReason::Rule
                    }
                ) {
                    let details = err.details().cloned().unwrap_or_else(|| json!({}));
                    let mut details = details;
                    if let Some(o) = details.as_object_mut() {
                        o.insert("connect_time".into(), json!(true));
                    }
                    (err.with_details(details), decision)
                } else {
                    (err, decision)
                };
                self.refuse(ctx, &err, decision);
                OpenLaneDecision::Deny(err)
            }
        }
    }

    fn tunnel_closed(&self, r: TunnelReport) {
        let ctx = Ctx {
            identity: r.identity,
            lane: "open",
            method: "CONNECT".into(),
            host: r.host,
            path: "/".into(),
            started: Instant::now() - r.duration,
            secret_id: None,
            decision: RequestDecision::Allow,
            rule: None,
            injected: 0,
            app_id: None,
            tool_id: None,
            route_id: None,
            llm_model: None,
            connection_id: None,
            counter_fallback: false,
            approval_id: None,
            resumed: false,
        };
        let mut row = ctx.row(200, None, None);
        row.bytes_up = i64::try_from(r.bytes_up).unwrap_or(i64::MAX);
        row.bytes_down = i64::try_from(r.bytes_down).unwrap_or(i64::MAX);
        self.log.record(row);
    }
}

impl PolicyHandler {
    /// Body-less, non-upgrade app requests of a refreshing app may be resent once.
    fn stale_retry_eligible(
        &self,
        m: &apps::AppMatch<'_>,
        connect_method: Option<&str>,
        bodyless: bool,
        upgrade: bool,
    ) -> bool {
        self.tokens.is_some()
            && bodyless
            && !upgrade
            && m.entry.transform.is_none()
            && m.entry.intercept.is_none()
            && TokenManager::applies(m.app, connect_method)
            && m.app
                .token_for(connect_method)
                .is_some_and(|t| !t.stale_codes.is_empty())
    }

    /// Context variables of docs/09 §3.4 the package declared in `permissions.context`.
    async fn context_map(
        &self,
        ident: &Ident,
        conn: &apps::ConnCand,
        allowed: &[String],
    ) -> HashMap<String, String> {
        let want = |k: &str| allowed.iter().any(|a| a == k);
        let mut m = HashMap::new();
        let mut put = |k: &str, v: String| {
            if want(k) {
                m.insert(k.to_owned(), v);
            }
        };
        put("org_id", ident.org_id.to_string());
        put(
            "workspace_id",
            conn.workspace_id.unwrap_or(ident.workspace_id).to_string(),
        );
        put("instance_url", self.external_url.clone());
        if ["org_external_id", "agent_name", "agent_handle"]
            .iter()
            .any(|k| want(k))
            && let Some(pool) = self
                .touch_pool
                .as_ref()
                .or_else(|| self.tokens.as_ref().map(|t| t.pool()))
            && let Ok(Some((ext, name, handle))) =
                repo::context_names(pool, ident.org_id, ident.agent_id).await
        {
            put("org_external_id", ext);
            put("agent_name", name);
            put("agent_handle", handle);
        }
        m
    }

    fn refresh_error(&self, rv: &ResolvedHost, c: &apps::ConnCand, e: RefreshError) -> ApiError {
        match e {
            RefreshError::Reauth => {
                reauth_required(&c.app_id, c.id, &self.links(rv).reconnect(c.id))
            }
            RefreshError::StoreUnavailable(store_id) => ApiError::unavailable(
                "secret_store_unavailable",
                "The secret store is unreachable. Retry shortly.",
            )
            .with_details(json!({ "store_id": store_id })),
            // (RFE-014) A refresh needs the database; while it is unreachable the request is
            // refused as degraded, not as a broken credential.
            RefreshError::Unavailable if self.db_down() => {
                guidance::gateway_degraded("credential_store_unavailable")
            }
            RefreshError::Unavailable => credential_unavailable("connection"),
            RefreshError::Refused(host) => guidance::token_endpoint_refused(&host),
        }
    }

    fn fallback(
        &self,
        rv: &ResolvedHost,
        app: Option<&apps::AppMatch<'_>>,
        ungranted: &[Cand],
        _host: &str,
    ) -> Fallback {
        if let Some(c) = ungranted.first() {
            return match c {
                Cand::Secret(c) => Fallback::Ungranted(
                    "secret".to_owned(),
                    c.provider.clone().unwrap_or_else(|| c.name.clone()),
                ),
                Cand::App(c) => Fallback::Ungranted("connection".to_owned(), c.app_id.clone()),
            };
        }
        match app {
            Some(m) if rv.disabled_apps.contains(&m.entry.app_id) => {
                Fallback::Disabled(m.entry.app_id.clone())
            }
            Some(m) => Fallback::NotConnected(m.entry.app_id.clone()),
            None if rv.known_app_host => Fallback::PathUnserved,
            None => Fallback::NotFound,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn hook(
        &self,
        rv: &ResolvedHost,
        ctx: Ctx,
        fallback: Fallback,
        app: Option<AppRef>,
        passthrough_challenge: bool,
        backstop: Option<(Arc<Governance>, BackstopInfo)>,
        echo: Vec<Vec<u8>>,
        answer: Option<AnswerFilter>,
    ) -> Box<Hook> {
        let links = self.links(rv);
        // (C-959) A refusal that knows the agent (every request has one) carries the journey's
        // deep link as `connect_url` and keeps the workspace link as `connect_url_workspace`.
        let (connect_url, connect_url_workspace) = match &ctx.app_id {
            Some(a) => (
                links.connect(ctx.identity.agent_id, a),
                links.connect_workspace(a),
            ),
            None => (links.connect_any(), links.connect_any()),
        };
        let access_url = links.access(ctx.identity.agent_id);
        let account_health = match (&self.touch_pool, self.db_down()) {
            (Some(pool), false) => Some((self.account_health.clone(), pool.clone())),
            _ => None,
        };
        Box::new(Hook {
            llm: None,
            account_health,
            health_told: Arc::default(),
            ctx,
            log: self.log.clone(),
            fallback,
            passthrough_challenge,
            create_secret_url: links.secrets(),
            manage_url: links.policy(),
            connect_url,
            connect_url_workspace,
            access_url,
            app,
            backstop,
            echo,
            answer,
        })
    }
}

/// (phase 2, P2-DBL-1) The per-statement policy of one database session: each statement is the
/// synthetic request `POST https://<connection_id>.db.aurora.internal/<class>`, decided by the
/// same engine, approvals, rate limits and request log as HTTP.
struct DbSession {
    handler: Arc<PolicyHandler>,
    identity: Arc<Ident>,
    conn: Arc<apps::ConnCand>,
    host: String,
}

#[async_trait::async_trait]
impl DbAuthorizer for DbSession {
    async fn authorize(&self, class: aurora_sqlclass::Class, statement: &str) -> DbVerdict {
        self.authorize_with(class, statement, None).await
    }
}

impl DbSession {
    /// `released` is the arrival time on the second pass after an approved hold (FIX-084): the
    /// grant and the policy are read again, a statement that would now be refused is refused, and
    /// one that would still need approval is released without a second hold or charge.
    async fn authorize_with(
        &self,
        class: aurora_sqlclass::Class,
        statement: &str,
        released: Option<Instant>,
    ) -> DbVerdict {
        let h = &self.handler;
        let path = format!("/{}", class.as_str());
        let mut ctx = Ctx {
            identity: self.identity.clone(),
            lane: "db",
            method: "POST".to_owned(),
            host: self.host.clone(),
            path: path.clone(),
            started: released.unwrap_or_else(Instant::now),
            secret_id: None,
            decision: RequestDecision::Allow,
            rule: None,
            injected: 0,
            app_id: Some(self.conn.app_id.clone()),
            tool_id: None,
            route_id: None,
            llm_model: None,
            connection_id: Some(self.conn.id),
            counter_fallback: false,
            approval_id: None,
            resumed: false,
        };
        let rv = match h.resolver.resolve(&self.identity, &self.host, 443).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "policy resolution failed");
                let err = policy_unavailable(&e);
                h.refuse(ctx, &err, RequestDecision::Error);
                return DbVerdict::Unavailable(err);
            }
        };
        let fi = facts_identity(&self.identity);
        let cred = self.conn.credential();
        // The grant is re-checked per statement: a revoked grant ends access at once.
        let selected: HashSet<_> =
            selected_candidates(rv.all_rules(), &fi, std::slice::from_ref(&cred));
        if !selected.contains(&cred.key()) {
            let err = ApiError::new(
                StatusCode::FORBIDDEN,
                "access_restricted",
                "This agent is no longer granted this database connection.",
            );
            h.refuse(ctx, &err, RequestDecision::Blocked);
            return DbVerdict::Deny(err);
        }
        let app = rv
            .registry
            .as_ref()
            .and_then(|l| l.snapshot.app(&self.conn.app_id));
        let limit = h
            .condition_body_limit
            .load(std::sync::atomic::Ordering::Relaxed);
        let bytes = statement.as_bytes();
        let body_prefix = bytes[..bytes.len().min(limit)].to_vec();
        let truncated = bytes.len() > limit;
        let identified = app.and_then(|a| {
            apps::identify_route_in(
                a,
                false,
                &self.host,
                443,
                &path,
                None,
                "POST",
                &body_prefix,
                truncated,
                &[],
                self.conn.connect_method.as_deref(),
            )
        });
        let tool = identified.map(|i| i.tool);
        ctx.tool_id = tool.map(|t| t.id.clone());
        ctx.route_id = identified.map(|i| i.route_id.to_owned());
        // The database lane relays the server's rows and applies no response projection or answer
        // shape (see the LDAP check in `handle_with`): the statement is refused before any rule
        // or approval.
        if tool.is_some_and(aurora_registry::manifest::ToolItem::filters_answer) {
            let err = lane_projection_refusal();
            h.refuse(ctx, &err, RequestDecision::Blocked);
            return DbVerdict::Deny(err);
        }
        let facts = RequestFacts {
            host: self.host.clone(),
            port: 443,
            path: path.clone(),
            query: None,
            method: "POST".to_owned(),
            body_prefix,
            truncated,
            app_id: ctx.app_id.clone(),
            tool_id: ctx.tool_id.clone(),
            route_id: ctx.route_id.clone(),
            tool_tags: tool
                .zip(app)
                .map(|(t, a)| apps::tool_tags(a, t, None))
                .unwrap_or_default(),
            winning_credential: Some(cred),
            is_llm_host: false,
            identity: fi,
            connect_time: false,
            host_apps: Vec::new(),
        };
        let pk = if released.is_some() {
            Peeked::Local { fallback: false }
        } else {
            h.rate.peek(&rv, self.identity.agent_id).await
        };
        let d = evaluate(
            &rv.org_policy,
            &rv.ws_policy,
            &facts,
            if released.is_some() {
                &NoCount
            } else {
                pk.counter(&h.counters)
            },
        );
        ctx.rule = d.deciding_rule().map(|r| (r.logical_id, r.name.clone()));
        if released.is_none() {
            match h.rate.settle(&pk, &d, &h.counters).await {
                Settled::Refuse(err, decision) => {
                    h.refuse(ctx, &err, decision);
                    return if err.status() == StatusCode::SERVICE_UNAVAILABLE {
                        DbVerdict::Unavailable(err)
                    } else {
                        DbVerdict::Deny(err)
                    };
                }
                Settled::Proceed { fallback } => ctx.counter_fallback = fallback,
            }
        }
        if d.verdict == Verdict::NeedsApproval
            && released.is_none()
            && let Some(holds) = &h.holds
        {
            let summary = aurora_summary::ApprovalSummary {
                title: format!("Database {} on {}", class.as_str(), self.conn.label),
                fields: vec![
                    aurora_summary::SummaryField::line("Connection", self.conn.label.clone()),
                    aurora_summary::SummaryField::line("Class", class.as_str()),
                ],
                // Literals are redacted lexically; the text is clamped by `clamp`.
                text: Some(aurora_sqlclass::redact(statement, 2_000)),
                link: None,
                group: None,
                source: aurora_summary::SummarySource::Generic,
                raw: false,
            }
            .clamp();
            let outcome = holds
                .hold(HoldRequest {
                    identity: &self.identity,
                    method: "POST",
                    host: &self.host,
                    path: &path,
                    rule: ctx.rule.as_ref().map(|(i, n)| (*i, n.as_str())),
                    package_ask: false,
                    connection_id: Some(self.conn.id),
                    app_id: None,
                    tool_id: None,
                    route_id: None,
                    batch: &crate::hygiene::AuroraHeaders::default(),
                    summary: &summary,
                    // RFE-011a (D-56): the rule's approval timeout applies to statements too.
                    rule_timeout_secs: d.approval_timeout_secs,
                })
                .await;
            match outcome {
                // (FIX-084) Re-read the grant and the policy before the statement is released.
                HoldOutcome::Approved => {
                    return Box::pin(self.authorize_with(class, statement, Some(ctx.started)))
                        .await;
                }
                HoldOutcome::Denied(id) => {
                    let err = ApiError::new(
                        StatusCode::FORBIDDEN,
                        "manual_approval_denied",
                        "A reviewer denied this statement. Do not retry it unchanged.",
                    )
                    .with_details(json!({ "approval_id": id }));
                    h.refuse(ctx, &err, RequestDecision::ApprovalDenied);
                    return DbVerdict::Deny(err);
                }
                HoldOutcome::Expired(id) => {
                    let err = ApiError::new(
                        StatusCode::FORBIDDEN,
                        "manual_approval_expired",
                        expired_sentence(
                            holds,
                            id,
                            "No reviewer decided in time, so this statement was not sent.",
                        )
                        .await,
                    )
                    .with_details(json!({ "approval_id": id }));
                    h.refuse(ctx, &err, RequestDecision::ApprovalExpired);
                    return DbVerdict::Deny(err);
                }
                HoldOutcome::Restarting => {
                    ctx.decision = RequestDecision::Error;
                    h.log.record(ctx.row(503, None, Some("gateway_restarting")));
                    return DbVerdict::Unavailable(ApiError::unavailable(
                        "gateway_restarting",
                        "The gateway is restarting while this statement awaited approval. Retry shortly.",
                    ));
                }
                HoldOutcome::StoreUnavailable => {
                    let err = h.approval_store_unavailable();
                    h.refuse(ctx, &err, RequestDecision::Error);
                    return DbVerdict::Unavailable(err);
                }
            }
        } else if released.is_some() && matches!(d.verdict, Verdict::Allow | Verdict::NeedsApproval)
        {
            ctx.decision = RequestDecision::Approved;
        } else if let Some((err, decision)) =
            h.verdict_error(&rv, &d, "POST", &path, &self.host, None, AppWords::NONE)
        {
            h.refuse(ctx, &err, decision);
            return if err.status() == StatusCode::SERVICE_UNAVAILABLE {
                DbVerdict::Unavailable(err)
            } else {
                DbVerdict::Deny(err)
            };
        }
        h.apply_hits(&d, &pk);
        h.touch(self.conn.id);
        h.log.record(ctx.row(200, None, None));
        DbVerdict::Allow
    }
}

fn pass_challenge(m: Option<&apps::AppMatch<'_>>) -> bool {
    m.is_some_and(|m| {
        m.entry
            .passthrough
            .contains(&aurora_registry::manifest::Passthrough::RegistryTokenChallenge)
    })
}

/// The refusal of a failed policy resolution: 503 `gateway_degraded` when the database is
/// unreachable (RFE-014), else 503 `policy_unavailable`.
fn policy_unavailable(e: &crate::resolve::ResolveFailure) -> ApiError {
    if e.is_db_unavailable() {
        guidance::gateway_degraded("database_unavailable")
    } else {
        ApiError::unavailable(
            "policy_unavailable",
            "Policy cannot be evaluated right now. Retry shortly.",
        )
    }
}

fn credential_unavailable(kind: &str) -> ApiError {
    ApiError::bad_gateway(
        "credential_unavailable",
        "A granted credential could not be produced. Retry later or contact a workspace admin.",
    )
    .with_details(json!({ "kind": kind }))
}

fn reauth_required(app_id: &str, connection_id: Uuid, connect_url: &str) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "connection_reauth_required",
        format!("The {app_id} connection must be reconnected by a user before it can be used. Reconnect it at {connect_url}"),
    )
    .with_details(json!({
        "app_id": app_id, "connection_id": connection_id, "connect_url": connect_url
    }))
}

/// Inject and `rewrite_host`; returns the rewritten upstream host, if any.
#[allow(clippy::result_unit_err)]
pub fn inject_and_route(
    entry: &aurora_registry::snapshot::HostEntry,
    vars: &mechanisms::template::Vars<'_>,
    headers: &mut HeaderMap,
    path: &mut String,
    query: &mut Option<String>,
) -> Result<Option<String>, ()> {
    mechanisms::inject::apply_all(
        &entry.inject,
        vars,
        &mut Target {
            headers,
            path,
            query,
        },
    )
    .map_err(|_| ())?;
    match &entry.rewrite_host {
        Some(r) => mechanisms::route::rewrite_host(r, vars)
            .map(Some)
            .map_err(|_| ()),
        None => Ok(None),
    }
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::result_unit_err)]
pub fn finalize_request(
    entry: &aurora_registry::snapshot::HostEntry,
    vars: &mechanisms::template::Vars<'_>,
    method: &http::Method,
    up_host: &str,
    port: u16,
    scheme: crate::pipeline::Scheme,
    path: &str,
    query: Option<&str>,
    headers: &mut HeaderMap,
) -> Result<(), ()> {
    let Some(mechanisms::Finalize::AwsSigv4(f)) = &entry.finalize else {
        return Ok(());
    };
    let host_hdr = if port == scheme.default_port() {
        up_host.to_owned()
    } else {
        format!("{up_host}:{port}")
    };
    mechanisms::finalize::finalize(
        f,
        vars,
        method,
        &host_hdr,
        path,
        query,
        headers,
        chrono::Utc::now(),
    )
    .map_err(|_| ())
}

/// Whether the connection was made with a `fields` connect method: a pasted token.
fn from_fields_method(app: &aurora_registry::snapshot::AppEntry, method: Option<&str>) -> bool {
    method.is_some_and(|id| {
        app.connect
            .iter()
            .any(|c| matches!(c, aurora_registry::manifest::Connect::Fields(_)) && c.id() == id)
    })
}

/// (C-1186) The request body, when it can be held whole: there is none, or its declared size is
/// within `limit`. A body of undeclared size, or a larger one, streams and is not held. The
/// returned body is the one to send first.
async fn hold_whole(body: Body, bodyless: bool, limit: usize) -> (Option<Bytes>, Body) {
    if bodyless {
        return (Some(Bytes::new()), body);
    }
    let fits = hyper::body::Body::size_hint(&body)
        .exact()
        .is_some_and(|n| usize::try_from(n).is_ok_and(|n| n <= limit));
    if !fits {
        return (None, body);
    }
    // One byte past the limit, so that a body of exactly the limit is seen to end.
    let (prefix, truncated, replay) = buffer_prefix(body, limit.saturating_add(1)).await;
    ((!truncated).then_some(prefix), replay)
}

/// How a [`StaleRetry`] gets the credential it sends again with.
enum Renew {
    /// A refreshing token: refresh or mint it under the lock.
    Refresh(Arc<TokenManager>),
    /// A pasted token (C-1186): read the connection again; only a moved version is retried.
    Reread(aurora_db::PgPool),
}

/// Resend of a request with renewed credentials (step 14).
struct StaleRetry {
    renew: Renew,
    /// The body held whole; `None` is a request without one.
    body: Option<Bytes>,
    plaintext: Arc<PlaintextCache>,
    loaded: Arc<crate::snapshot::Loaded>,
    conn: apps::ConnCand,
    entry: aurora_registry::snapshot::HostEntry,
    codes: Vec<aurora_registry::manifest::StaleCode>,
    pkg_ctx: Vec<String>,
    context: HashMap<String, String>,
    scheme: crate::pipeline::Scheme,
    up_host: String,
    port: u16,
    method: http::Method,
    path: String,
    query: Option<String>,
    headers: HeaderMap,
    app_host: Option<aurora_core::ranges::AppHost>,
    /// The response hook's health recorder and the flag it reads (see [`Hook`]).
    account_health: Option<(Arc<AccountHealth>, aurora_db::PgPool)>,
    health_told: Arc<AtomicBool>,
    /// (FIX-339) A renewed credential is judged like the first one.
    scopes: Option<(refuse::ScopeGate, refuse::ScopeRead)>,
}

#[async_trait::async_trait]
impl Retry for StaleRetry {
    fn stale_codes(&self) -> &[aurora_registry::manifest::StaleCode] {
        &self.codes
    }

    async fn rebuild(self: Box<Self>) -> Option<PreparedRequest> {
        let s = *self;
        let conn = match &s.renew {
            Renew::Refresh(tokens) => {
                match tokens
                    .ensure_fresh(&s.loaded, &s.conn, &s.context, true)
                    .await
                {
                    Ok(c) => c,
                    Err(e) => {
                        // (FIX-295) The token endpoint is refused: signing in again would not
                        // help, so the app's answer that stands must not read as a refused
                        // sign-in.
                        if matches!(e, RefreshError::Refused(_))
                            && let Some((h, pool)) = &s.account_health
                        {
                            s.health_told.store(true, Ordering::Relaxed);
                            h.record(
                                pool,
                                AccountId::Connection(s.conn.id),
                                Observed::Unreachable,
                            );
                        }
                        return None;
                    }
                }
            }
            Renew::Reread(pool) => {
                let now = repo::connection_state(pool, s.conn.id).await.ok()??;
                if now.status != "active" || now.credentials_version == s.conn.version {
                    return None;
                }
                apps::ConnCand {
                    vref: now.credentials_ref.parse().ok()?,
                    version: now.credentials_version,
                    expires_at: now.credentials_expires_at,
                    ..s.conn.clone()
                }
            }
        };
        let app = s.loaded.snapshot.app(&conn.app_id)?;
        let raw = s.plaintext.get_connection(&conn).await.ok()?;
        let exec = Exec::new(app, &s.pkg_ctx, &conn, raw.expose(), s.context.clone())?;
        if let Some((gate, read)) = &s.scopes
            && gate.check(read, &conn, &exec).await.is_err()
        {
            return None;
        }
        let vars = exec.vars();
        let (mut headers, mut query, mut path) = (s.headers, s.query, s.path);
        let rewritten =
            inject_and_route(&s.entry, &vars, &mut headers, &mut path, &mut query).ok()?;
        let up_host = rewritten.unwrap_or(s.up_host);
        finalize_request(
            &s.entry,
            &vars,
            &s.method,
            &up_host,
            s.port,
            s.scheme,
            &path,
            query.as_deref(),
            &mut headers,
        )
        .ok()?;
        Some(PreparedRequest {
            scheme: s.scheme,
            host: up_host,
            port: s.port,
            method: s.method,
            path,
            query,
            headers,
            upgrade: None,
            body: s
                .body
                .filter(|b| !b.is_empty())
                .map_or_else(crate::empty_body, crate::full_body),
            hook: None,
            response_headers: HeaderMap::new(),
            retry: None,
            ldap: None,
            link: None,
            app_host: s.app_host,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod framing_tests {
    //! (FIX-166, D-368) A body read to its end keeps its framing.
    use super::*;
    use hyper::body::Body as _;

    fn chunked(parts: &[&'static [u8]]) -> Body {
        let frames: Vec<Result<Frame<Bytes>, BoxError>> = parts
            .iter()
            .map(|p| Ok(Frame::data(Bytes::from_static(p))))
            .collect();
        StreamBody::new(futures::stream::iter(frames)).boxed_unsync()
    }

    #[tokio::test]
    async fn ended_empty_body_stays_empty() {
        let (p, truncated, b) = buffer_prefix(crate::empty_body(), 16).await;
        assert!(p.is_empty() && !truncated);
        assert!(b.is_end_stream());
        assert_eq!(b.size_hint().exact(), Some(0));
        // A stream that ends without data is the same.
        let (_, _, b) = buffer_prefix(chunked(&[]), 16).await;
        assert!(b.is_end_stream());
    }

    #[tokio::test]
    async fn ended_body_with_bytes_has_an_exact_size() {
        let (p, truncated, b) = buffer_prefix(chunked(&[b"he", b"llo"]), 16).await;
        assert_eq!((&p[..], truncated), (&b"hello"[..], false));
        assert!(!b.is_end_stream());
        assert_eq!(b.size_hint().exact(), Some(5));
        assert_eq!(&b.collect().await.unwrap().to_bytes()[..], b"hello");
    }

    #[tokio::test]
    async fn a_body_cut_by_the_limit_is_still_a_stream_that_replays_everything() {
        let (p, truncated, b) = buffer_prefix(chunked(&[b"he", b"llo", b"!!"]), 4).await;
        assert!(truncated);
        assert_eq!(&p[..], b"hell");
        assert_eq!(b.size_hint().exact(), None);
        assert_eq!(&b.collect().await.unwrap().to_bytes()[..], b"hello!!");
    }

    #[tokio::test]
    async fn a_failed_body_replays_what_was_read_then_the_error() {
        let frames: Vec<Result<Frame<Bytes>, BoxError>> = vec![
            Ok(Frame::data(Bytes::from_static(b"ab"))),
            Err("boom".into()),
        ];
        let body = StreamBody::new(futures::stream::iter(frames)).boxed_unsync();
        let (_, truncated, b) = buffer_prefix(body, 16).await;
        assert!(truncated);
        assert_eq!(b.size_hint().exact(), None);
        assert!(b.collect().await.is_err());
    }

    #[tokio::test]
    async fn buffer_whole_keeps_framing_of_an_ended_body() {
        let within = Duration::from_secs(5);
        let mut b = crate::empty_body();
        let got = crate::park::buffer_whole(&mut b, 1024, within).await;
        assert_eq!(got.whole.as_deref(), Some(&b""[..]));
        assert!(b.is_end_stream());

        let mut b = chunked(&[b"he", b"llo"]);
        let got = crate::park::buffer_whole(&mut b, 1024, within).await;
        assert_eq!(got.whole.as_deref(), Some(&b"hello"[..]));
        assert_eq!(b.size_hint().exact(), Some(5));

        // Over the cap: not whole, still replayed intact as a stream.
        let mut b = chunked(&[b"he", b"llo"]);
        let got = crate::park::buffer_whole(&mut b, 3, within).await;
        assert!(got.whole.is_none());
        assert_eq!(&b.collect().await.unwrap().to_bytes()[..], b"hello");
    }
}
