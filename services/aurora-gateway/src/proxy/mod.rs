//! Proxy listener (4102): CONNECT (MITM / open lane) and absolute-form HTTP.

mod absolute;
mod body_idle;
mod connect;
mod database;
mod listener;
mod log_row;
mod push_wait;
mod tunnel;

use push_wait::{AbortOnDrop, sideband_refusal};

use crate::auth::{CredentialResolver, Lane, RequestIdentity, parse_proxy_authorization};
use crate::byo::Stamp;
use crate::ca::Ca;
use crate::guard::{DialError, Guard};
use crate::hygiene::{self, PathError};
use crate::pipeline::{AnswerFilter, Outcome, PipelineRequest, RequestHandler, Scheme};
use crate::proxy_tls::ProxyTls;
use crate::upstream::{EgressProxy, Upstream};
use crate::wire::Wire;
use crate::{Body, BoxError, empty_body, guidance};
use aurora_core::ApiError;
use http::{HeaderMap, Request, Response};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, watch};

pub use tunnel::{TunnelLimits, bridge};

/// In-flight work may finish for this long after SIGTERM.
/// Response-body prefix inspected for `token.stale_codes.body_contains`.
const STALE_BODY_PEEK: usize = 16 * 1024;
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(25);

pub struct ProxyParts {
    pub ca: Arc<Ca>,
    /// (phase 1, RFE-002) The listener's TLS configuration; there is no plaintext variant.
    pub tls: Arc<ProxyTls>,
    pub resolver: Arc<dyn CredentialResolver>,
    pub handler: Arc<dyn RequestHandler>,
    pub guard: Arc<Guard>,
    pub header_timeout: Duration,
    /// PEM bundle trusted for upstream TLS in addition to the native roots.
    pub extra_ca_pem: Option<Vec<u8>>,
    /// `gateway.egress_proxy`
    pub egress_proxy: Option<String>,
}

/// (phase 2, RFE-025) BYO admission inputs of the listener.
#[derive(Default)]
pub struct ByoParts {
    /// `gateway.trusted_proxies`: peers that must send a PROXY protocol header.
    pub trusted_proxies: Vec<aurora_core::cidr::Cidr>,
    /// Base of the `manage_url` links in refusals.
    pub external_url: String,
    /// Live-tunnel registry (closes BYO tunnels when their admission changes).
    pub tunnels: Option<Arc<crate::byo::TunnelRegistry>>,
    /// (phase 3, RFE-014) Outage state: new connections are refused while `down`.
    pub health: Option<Arc<crate::health::Health>>,
    /// (FIX-106) Inbound tunnel bounds; the defaults are the `aurora_core::limits` values.
    pub tunnel_limits: TunnelLimits,
}

#[derive(Default)]
struct Live {
    count: AtomicUsize,
    notify: Notify,
}

struct LiveGuard(Arc<Live>);
impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.count.fetch_sub(1, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }
}

pub struct Proxy {
    ca: Arc<Ca>,
    tls: Arc<ProxyTls>,
    resolver: Arc<dyn CredentialResolver>,
    handler: Arc<dyn RequestHandler>,
    guard: Arc<Guard>,
    upstream: Upstream,
    egress: Option<EgressProxy>,
    stop: watch::Sender<bool>,
    live: Arc<Live>,
    byo: ByoParts,
    /// (FIX-106) Live tunnels, per credential and in total.
    tunnel_caps: Arc<tunnel::TunnelCaps>,
    refusals: crate::byo::RefusalLimiter,
    /// (FIX-086) Rate limit of the CONNECT-authentication refusal log line, per source address.
    connect_log: SourceLimiter,
    /// (phase 2, P2-DBL-1) Cancel keys of live database sessions.
    db_cancel: crate::db::pg::CancelRegistry,
    /// (FIX-180) Idle limit of a request body, milliseconds (`GATEWAY_BODY_IDLE_TIMEOUT`;
    /// overridden by tests only).
    body_idle_ms: std::sync::atomic::AtomicU64,
    /// (FIX-384) How often a held push's line goes out, milliseconds (overridden by tests only).
    push_keepalive_ms: std::sync::atomic::AtomicU64,
}

/// Per-connection routing context.
#[derive(Clone)]
struct Target {
    identity: Arc<RequestIdentity>,
    lane: Lane,
    scheme: Scheme,
    host: String,
    port: u16,
    /// The connection's place in the tunnel registry, whose kill signal closes it (and its
    /// WebSockets) when its BYO admission changes (RFE-025), and its tunnel slot.
    held: Arc<tunnel::Held>,
}

impl Proxy {
    /// The destination guard this proxy dials through (its list is replaced live, SET-5).
    #[must_use]
    pub fn guard(&self) -> &Arc<Guard> {
        &self.guard
    }

    /// Replace the upstream header timeout live (SET-5, `gateway.upstream_header_timeout_secs`).
    pub fn set_header_timeout(&self, d: Duration) {
        self.upstream.set_header_timeout(d);
    }

    pub fn new(p: ProxyParts) -> Result<Arc<Self>, String> {
        Self::with_byo(p, ByoParts::default())
    }

    pub fn with_byo(p: ProxyParts, byo: ByoParts) -> Result<Arc<Self>, String> {
        let egress = p
            .egress_proxy
            .as_deref()
            .map(EgressProxy::parse)
            .transpose()?;
        let upstream = Upstream::new(
            p.guard.clone(),
            egress.clone(),
            p.extra_ca_pem.as_deref(),
            p.header_timeout,
        )?;
        Ok(Arc::new(Self {
            ca: p.ca,
            tls: p.tls,
            resolver: p.resolver,
            handler: p.handler,
            guard: p.guard,
            upstream,
            egress,
            stop: watch::channel(false).0,
            live: Arc::default(),
            byo,
            tunnel_caps: Arc::default(),
            refusals: crate::byo::RefusalLimiter::default(),
            connect_log: SourceLimiter::default(),
            db_cancel: crate::db::pg::CancelRegistry::default(),
            body_idle_ms: std::sync::atomic::AtomicU64::new(
                u64::try_from(aurora_core::limits::GATEWAY_BODY_IDLE_TIMEOUT.as_millis())
                    .unwrap_or(u64::MAX),
            ),
            push_keepalive_ms: std::sync::atomic::AtomicU64::new(
                u64::try_from(push_wait::KEEPALIVE.as_millis()).unwrap_or(u64::MAX),
            ),
        }))
    }

    /// (FIX-384) Replace how often a held push's keep-alive line goes out; for tests.
    pub fn set_push_keepalive(&self, d: Duration) {
        self.push_keepalive_ms.store(
            u64::try_from(d.as_millis()).unwrap_or(u64::MAX).max(1),
            Ordering::Relaxed,
        );
    }

    /// (FIX-180) Replace the request-body idle limit; for tests, which cannot wait 60 s.
    pub fn set_body_idle_timeout(&self, d: Duration) {
        self.body_idle_ms.store(
            u64::try_from(d.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    /// (FIX-180, D-395, C-1040) A request body that stopped arriving: `408 request_body_timeout`,
    /// the connection closed after it (HTTP/1), one request-log row (through the decision's hook
    /// when it already ran, else through the handler).
    fn answer_stalled(
        &self,
        t: &Target,
        hook: Option<Box<dyn crate::pipeline::PostHook>>,
        method: &str,
        http1: bool,
    ) -> Response<Body> {
        metrics::counter!("aurora_gateway_request_body_timeout_total").increment(1);
        let err = ApiError::new(
            http::StatusCode::REQUEST_TIMEOUT,
            "request_body_timeout",
            "The request body stopped arriving, so the request was ended.",
        );
        match hook {
            Some(h) => h.on_error(&err),
            None => self.handler.body_stalled(
                &t.identity,
                if t.lane == Lane::Mitm { "mitm" } else { "open" },
                method,
                &t.host,
                &err,
            ),
        }
        let mut res = guidance::response(&err);
        closing(&mut res, http1);
        res
    }

    /// [`Self::answer_stalled`] for a request whose decision may have been returned: a decision to
    /// forward writes the row itself, so that it is the only one and keeps its approval.
    fn answer_stalled_decided(
        &self,
        t: &Target,
        decided: Option<Outcome>,
        method: &str,
        http1: bool,
    ) -> Response<Body> {
        let row = match decided {
            Some(Outcome::Forward(mut p)) => p.hook.take().or_else(|| {
                p.link.take().map(|l| {
                    Box::new(log_row::ReportRow(l.report)) as Box<dyn crate::pipeline::PostHook>
                })
            }),
            _ => None,
        };
        self.answer_stalled(t, row, method, http1)
    }

    /// (RFE-025) BYO admission checks 1 (posture) and 2 (source address): counted, logged at
    /// most once per credential per minute, answered 403.
    fn byo_gate(
        &self,
        identity: &Arc<RequestIdentity>,
        client: std::net::IpAddr,
        method: &str,
        host: &str,
    ) -> Result<(), ApiError> {
        match crate::byo::admit(identity, client, &self.byo.external_url) {
            Ok(()) => Ok(()),
            Err((reason, err)) => {
                metrics::counter!("aurora_gateway_byo_refused_total", "reason" => reason.label())
                    .increment(1);
                if self.refusals.should_log(identity.credential_id) {
                    tracing::warn!(
                        credential = %identity.credential_id,
                        agent = %identity.agent_id,
                        reason = reason.label(),
                        source = %client,
                        "BYO credential refused"
                    );
                    self.handler
                        .byo_refused(identity, method, host, reason, &err);
                }
                Err(err)
            }
        }
    }

    /// (P2-FU-2) The answer of a request caught in the pipeline by a closed tunnel: the refusal
    /// a new request would get, counted in the same refusal counter, then the
    /// connection closes after it (`Connection: close`; a tunnel is shut by its task).
    /// `decided`: the handler had returned its decision, so the request has its row already (or
    /// gets it as the decision is dropped), and it may have been sent: not to be retried.
    fn answer_closed(
        &self,
        t: &Target,
        c: &crate::byo::ClosedBy,
        method: &str,
        http1: bool,
        decided: bool,
    ) -> Response<Body> {
        match c.reason {
            None if c.error.code() == "frozen" => {
                metrics::counter!("aurora_gateway_frozen_refused_total").increment(1);
            }
            None => {}
            Some(reason) => {
                metrics::counter!("aurora_gateway_byo_refused_total", "reason" => reason.label())
                    .increment(1);
                if !decided && self.refusals.should_log(t.identity.credential_id) {
                    self.handler
                        .byo_refused(&t.identity, method, &t.host, reason, &c.error);
                }
            }
        }
        closed_response(&c.error, http1, decided)
    }

    /// The answer when the tunnel was closed under a request: [`Self::answer_closed`] where the
    /// close says why; otherwise the 407 of a credential that is not accepted.
    fn answer_killed(
        &self,
        t: &Target,
        method: &str,
        http1: bool,
        decided: bool,
    ) -> Response<Body> {
        match t.held.closed() {
            Some(c) => self.answer_closed(t, &c, method, http1, decided),
            None => closed_response(&t.held.refusal(), http1, decided),
        }
    }

    fn track(&self) -> LiveGuard {
        self.live.count.fetch_add(1, Ordering::SeqCst);
        LiveGuard(self.live.clone())
    }

    /// (FIX-106) Concurrent-tunnel caps, per credential and in total: one authenticated agent
    /// cannot hold the shared gateway's tasks and sockets.
    fn take_slot(&self, credential: uuid::Uuid) -> Result<tunnel::TunnelSlot, ApiError> {
        self.tunnel_caps
            .acquire(credential, &self.byo.tunnel_limits)
            .map_err(|scope| {
                metrics::counter!("aurora_gateway_tunnel_refused_total", "scope" => scope)
                    .increment(1);
                guidance::tunnel_limit(scope)
            })
    }

    /// Registers the connection and keeps `slot` with it.
    async fn hold(
        &self,
        identity: &RequestIdentity,
        client: std::net::IpAddr,
        stamp: Stamp,
        slot: Option<tunnel::TunnelSlot>,
    ) -> Arc<tunnel::Held> {
        let guard = match self.byo.tunnels.as_ref() {
            Some(r) => r.register(identity, client, stamp).await,
            None => None,
        };
        Arc::new(tunnel::Held { guard, _slot: slot })
    }

    /// Read before a credential is resolved ([`Stamp::seen`]).
    fn registry_generation(&self) -> u64 {
        self.byo.tunnels.as_ref().map_or(0, |r| r.generation())
    }

    async fn authenticate(
        &self,
        headers: &HeaderMap,
        client: std::net::IpAddr,
    ) -> Result<(Arc<RequestIdentity>, Lane, Stamp), ApiError> {
        // (RFE-014, `down`) No snapshot loaded or draining: new connections are refused first,
        // whatever the credential.
        if let Some(r) = self.byo.health.as_ref().and_then(|h| h.down_reason()) {
            return Err(match r {
                crate::health::Reason::Draining => guidance::restarting_error(),
                _ => guidance::gateway_degraded("snapshot_not_loaded"),
            });
        }
        let Some((lane, token)) = parse_proxy_authorization(headers) else {
            self.connect_refused(client, "unknown", None);
            return Err(guidance::proxy_auth_required());
        };
        let seen = self.registry_generation();
        match self.resolver.resolve_admitted(&token).await {
            Ok(Some((id, deadline))) => Ok((Arc::new(id), lane, Stamp { seen, deadline })),
            // (FIX-050, C-630) A credential that is present but unusable (revoked, expired
            // non-agent kind, organization without an active owner) is answered exactly like an
            // unknown one, and classified in the log and the metric. `Ok(None)` stays the
            // unclassified `unknown`.
            Ok(None) => {
                self.connect_refused(client, "unknown", None);
                Err(guidance::proxy_auth_required())
            }
            Err(e @ crate::auth::ResolveError::Refused { .. }) => {
                self.connect_refused(client, e.reason(), e.credential_kind());
                Err(guidance::proxy_auth_required())
            }
            Err(crate::auth::ResolveError::Expired) => {
                metrics::counter!("aurora_gateway_agent_token_expired_total").increment(1);
                self.connect_refused(client, "expired", Some("agent"));
                Err(guidance::agent_token_expired())
            }
            Err(crate::auth::ResolveError::Frozen { level }) => {
                metrics::counter!("aurora_gateway_frozen_refused_total").increment(1);
                self.connect_refused(client, "frozen", None);
                Err(guidance::frozen(level))
            }
            // (RFE-014) The gateway cannot tell an invalid token from an unreadable store: 503,
            // never 407.
            Err(
                e @ (crate::auth::ResolveError::DatabaseUnavailable
                | crate::auth::ResolveError::Unavailable(_)),
            ) => {
                self.connect_refused(client, "store_unavailable", None);
                match e {
                    crate::auth::ResolveError::DatabaseUnavailable => {
                        Err(guidance::gateway_degraded("database_unavailable"))
                    }
                    _ => {
                        tracing::warn!(error = %e, "credential resolution failed");
                        Err(guidance::credential_store_unavailable())
                    }
                }
            }
        }
    }

    /// One `gateway {host}` span per proxied request (FIX-146, D-232 (8)): a child of the turn's
    /// trace context carried by the credential (copied at mint, never from the sandbox), else its
    /// own trace. Decision, app, tool, rule, connection and status are recorded by
    /// `RequestLog::record`. The sandbox's own `traceparent` is neither adopted nor stripped, and
    /// no Aurora `traceparent` is injected upstream. No model or token attributes: the gateway
    /// does not parse them today.
    async fn process(self: &Arc<Self>, t: &Target, req: Request<Incoming>) -> Response<Body> {
        let span = tracing::info_span!(
            "gateway",
            otel.name = %format!("gateway {}", t.host),
            otel.kind = "server",
            server.address = %t.host,
            http.request.method = %req.method(),
            aurora.agent_id = %t.identity.agent_id,
            aurora.conversation_id = tracing::field::Empty,
            aurora.turn_id = tracing::field::Empty,
            aurora.app_id = tracing::field::Empty,
            aurora.tool = tracing::field::Empty,
            aurora.decision = tracing::field::Empty,
            aurora.rule_id = tracing::field::Empty,
            aurora.connection_id = tracing::field::Empty,
            http.response.status_code = tracing::field::Empty,
        );
        if let Some(c) = t.identity.conversation_id {
            span.record("aurora.conversation_id", tracing::field::display(c));
        }
        if let Some(turn) = t.identity.turn_id {
            span.record("aurora.turn_id", tracing::field::display(turn));
        }
        if !aurora_core::telemetry::adopt_turn_context(&span, t.identity.trace_context.as_deref()) {
            aurora_core::telemetry::tag_request_id(&span);
        }
        tracing::Instrument::instrument(self.process_request(t, req), span).await
    }

    /// Pipeline steps 1-3, handler, forwarding (step 13).
    async fn process_request(
        self: &Arc<Self>,
        t: &Target,
        req: Request<Incoming>,
    ) -> Response<Body> {
        let mut wire = Wire::off();
        let resp = self.process_request_inner(t, req, &mut wire).await;
        // (FIX-166, D-368) The wire log's third event, once the answer to the agent is known.
        wire.response(resp.status());
        resp
    }

    async fn process_request_inner(
        self: &Arc<Self>,
        t: &Target,
        mut req: Request<Incoming>,
        wire: &mut Wire,
    ) -> Response<Body> {
        let upgrade_fut =
            hygiene::requested_upgrade(req.headers()).map(|_| hyper::upgrade::on(&mut req));
        let (parts, body) = req.into_parts();
        let mut headers = parts.headers;
        let wire_headers = crate::wire::enabled().then(|| headers.clone());
        let upgrade = hygiene::requested_upgrade(&headers);
        // 1. header hygiene
        let aurora_headers = hygiene::strip_request_headers(&mut headers);
        headers.remove(http::header::HOST);
        // 2. destination guard (IP literals; names are judged at dial time)
        if let Err(e) = self.guard.check_name(&t.host, t.port) {
            return guidance::response(&dial_error(&e));
        }
        // 3. method override and path hygiene
        let path = match hygiene::check_request_line(&headers, parts.uri.path(), parts.uri.query())
        {
            Ok(p) => p,
            Err(PathError::MethodOverride) => {
                return guidance::response(&guidance::method_override_refused());
            }
            Err(PathError::Ambiguous) => {
                return guidance::response(&guidance::ambiguous_path());
            }
        };
        // (FIX-180) A body that delivers nothing for the idle limit ends the request: 408.
        let stall = Arc::new(body_idle::Stall::default());
        let body: Body = body_idle::IdleBody::new(
            body,
            Duration::from_millis(self.body_idle_ms.load(Ordering::Relaxed)),
            stall.clone(),
        )
        .boxed_unsync();
        // A plain `http://` upload may go on after its request is over, on a connection nothing
        // else closes (a TLS tunnel is closed as a whole).
        let body = if t.scheme == Scheme::Http && !hyper::body::Body::is_end_stream(&body) {
            tunnel::CutBody::new(body, t.held.clone()).boxed_unsync()
        } else {
            body
        };
        if let Some(h) = &wire_headers {
            *wire = Wire::received(
                if t.lane == Lane::Mitm { "mitm" } else { "open" },
                parts.version,
                &parts.method,
                &t.host,
                t.port,
                &path,
                parts.uri.query(),
                h,
                &body,
            );
        }
        let method_name = parts.method.as_str().to_owned();
        let http1 = parts.version <= http::Version::HTTP_11;
        // (FIX-384, C-1284) A git push (a receive-pack `POST`) is decided on its own task, so
        // that the answer can start (on the sideband) while the decision is still held.
        let is_push = parts.method == http::Method::POST && path.ends_with("/git-receive-pack");
        let (signal, held_rx) = match is_push.then(crate::pipeline::PushSignal::new) {
            Some((s, r)) => (Some(s), Some(r)),
            None => (None, None),
        };
        let request = PipelineRequest {
            identity: t.identity.clone(),
            lane: t.lane,
            scheme: t.scheme,
            host: t.host.clone(),
            port: t.port,
            method: parts.method,
            path,
            query: parts.uri.query().map(str::to_owned),
            headers,
            aurora_headers,
            upgrade,
            body,
            push: signal.clone(),
        };
        // (P2-FU-2) A tunnel closed while the request is in the pipeline (held for approval,
        // among others) refuses it. Dropping the pipeline future abandons its approval and never
        // releases it upstream.
        let outcome = if let Some(mut held_rx) = held_rx {
            let handler = self.handler.clone();
            let held = t.held.clone();
            let mut job = AbortOnDrop(tokio::spawn(tracing::Instrument::in_current_span(
                async move { log_row::watch(handler.handle(request).await, &held) },
            )));
            tokio::select! {
                biased;
                () = t.held.killed() => {
                    // The job may have finished just before: its decision then has its row.
                    job.0.abort();
                    let decided = (&mut job.0).await.is_ok();
                    return self.answer_killed(t, &method_name, http1, decided);
                }
                () = stall.tripped() => {
                    job.0.abort();
                    let decided = (&mut job.0).await.ok();
                    return self.answer_stalled_decided(t, decided, &method_name, http1);
                }
                Ok(held) = &mut held_rx => {
                    return self.answer_held_push(
                        t.clone(),
                        held,
                        job,
                        stall.clone(),
                        upgrade_fut,
                        std::mem::replace(wire, Wire::off()),
                        method_name,
                        http1,
                    );
                }
                o = &mut job.0 => match o {
                    Ok(o) => o,
                    Err(e) => {
                        let r = self.decision_failed(t, &method_name, &e);
                        wire.response(r.status());
                        return r;
                    }
                },
            }
        } else {
            tokio::select! {
                biased;
                () = t.held.killed() => {
                    return self.answer_killed(t, &method_name, http1, false);
                }
                () = stall.tripped() => {
                    return self.answer_stalled(t, None, &method_name, http1);
                }
                o = self.handler.handle(request) => log_row::watch(o, &t.held),
            }
        };
        if stall.is_set() {
            return self.answer_stalled_decided(t, Some(outcome), &method_name, http1);
        }
        // Closed just as the decision came: nothing is sent upstream.
        if t.held.is_killed() {
            return self.answer_killed(t, &method_name, http1, true);
        }
        let prepared = match outcome {
            // (FIX-384) A refusal decided before any hold, to a client that asked for a
            // sideband: git prints nothing of a 403's body, so it is said on the sideband.
            Outcome::Respond(r)
                if signal.as_ref().is_some_and(|s| s.sideband())
                    && (r.status().is_client_error() || r.status().is_server_error()) =>
            {
                // The wire log gets the refusal the gateway made, not the 200 it is carried in.
                wire.response(r.status());
                return sideband_refusal(&r);
            }
            Outcome::Respond(r) => return r,
            Outcome::Forward(p) => p,
        };
        self.forward_prepared(t, prepared, &stall, upgrade_fut, wire, &method_name, http1)
            .await
    }

    /// [`Self::exchange`], given up when the tunnel is closed: nothing more is sent or waited
    /// for, and the client gets the refusal. An answer already returned here is not touched: it
    /// keeps the grace its connection has.
    #[allow(clippy::too_many_arguments)]
    async fn forward_prepared(
        &self,
        t: &Target,
        prepared: crate::pipeline::PreparedRequest,
        stall: &Arc<body_idle::Stall>,
        upgrade_fut: Option<hyper::upgrade::OnUpgrade>,
        wire: &mut Wire,
        method_name: &str,
        http1: bool,
    ) -> Response<Body> {
        let exchange = self.exchange(t, prepared, stall, upgrade_fut, wire, method_name, http1);
        tokio::select! {
            biased;
            () = t.held.killed() => self.answer_killed(t, method_name, http1, true),
            r = exchange => r,
        }
    }

    /// 13-15 for a prepared request: the special lanes, the upstream exchange, the stale-token
    /// retry and the one response path.
    #[allow(clippy::too_many_arguments)]
    async fn exchange(
        &self,
        t: &Target,
        prepared: crate::pipeline::PreparedRequest,
        stall: &Arc<body_idle::Stall>,
        upgrade_fut: Option<hyper::upgrade::OnUpgrade>,
        wire: &mut Wire,
        method_name: &str,
        http1: bool,
    ) -> Response<Body> {
        let mut prepared = prepared;
        let hook = prepared.hook.take();
        let response_headers = std::mem::take(&mut prepared.response_headers);
        let retry = prepared.retry.take();
        // (D-251) An LDAP app's request is answered by the LDAP lane, never forwarded.
        if let Some(cfg) = prepared.ldap.take() {
            return self
                .ldap_answer(prepared, &cfg, hook, response_headers)
                .await;
        }
        // (P5-ICS, D-273) A secret-link connection's request is answered by the secret-link lane
        // (the stored URL, fetched by the gateway), never forwarded.
        if let Some(link) = prepared.link.take() {
            let mut resp = crate::seclink::answer(&self.upstream, link).await;
            for (k, v) in &response_headers {
                resp.headers_mut().insert(k.clone(), v.clone());
            }
            hygiene::strip_hop_by_hop(resp.headers_mut());
            return resp;
        }
        // 13. forward
        let decided = hook.as_ref().map(|h| h.wire_context()).unwrap_or_default();
        wire.forwarded(
            prepared.scheme.as_str(),
            &prepared.host,
            prepared.port,
            &prepared.method,
            &prepared.path,
            prepared.query.as_deref(),
            &prepared.headers,
            &prepared.body,
            &decided,
        );
        wire.started();
        // (FIX-180) The request body streams upstream while `send` runs: a stall ends it with 408.
        let sent = tokio::select! {
            biased;
            () = stall.tripped() => None,
            r = self.upstream.send(prepared) => Some(r),
        };
        let resp = match sent {
            None => {
                wire.replaced("request_body_timeout");
                return self.answer_stalled(t, hook, method_name, http1);
            }
            Some(Err(_)) if stall.is_set() => {
                wire.replaced("request_body_timeout");
                return self.answer_stalled(t, hook, method_name, http1);
            }
            Some(Ok(r)) => r,
            Some(Err(e)) => {
                wire.replaced("upstream_error");
                return refused(hook, e);
            }
        };
        wire.upstream_answered(&resp);
        // 14. stale token: refresh and resend a body-less request once.
        if let Some(r) = retry
            && r.stale_codes()
                .iter()
                .any(|c| c.status == resp.status().as_u16())
        {
            let status = resp.status();
            let need_body = r
                .stale_codes()
                .iter()
                .any(|c| c.status == status.as_u16() && c.body_contains.is_some());
            let (parts, inc) = resp.into_parts();
            let body: Body = boxed_body(inc);
            let (prefix, replay) = if need_body {
                let (p, _, b) = crate::decide::buffer_prefix(body, STALE_BODY_PEEK).await;
                (p, b)
            } else {
                (bytes::Bytes::new(), body)
            };
            let text = String::from_utf8_lossy(&prefix);
            let stale = r.stale_codes().iter().any(|c| {
                c.status == status.as_u16()
                    && c.body_contains
                        .as_ref()
                        .is_none_or(|n| text.contains(n.as_str()))
            });
            if stale && let Some(next) = r.rebuild().await {
                wire.started();
                match self.upstream.send(next).await {
                    Ok(r2) => {
                        // The first response is dropped unread.
                        drop(replay);
                        wire.upstream_answered(&r2);
                        wire.replaced("stale_retry");
                        return self
                            .finish(
                                r2.map(boxed_body),
                                hook,
                                response_headers,
                                upgrade_fut,
                                t,
                                wire,
                            )
                            .await;
                    }
                    Err(e) => {
                        wire.replaced("upstream_error");
                        return refused(hook, e);
                    }
                }
            }
            // The same response path as the retry's answer — `finish` scrubs the echo
            // needles, applies a tool's response projection, replaces guidance and strips the
            // hop-by-hop headers, so the answer the caller gets is the same either way.
            return self
                .finish(
                    Response::from_parts(parts, replay),
                    hook,
                    response_headers,
                    upgrade_fut,
                    t,
                    wire,
                )
                .await;
        }
        self.finish(
            resp.map(boxed_body),
            hook,
            response_headers,
            upgrade_fut,
            t,
            wire,
        )
        .await
    }

    /// (D-251) The LDAP lane: read the (small) JSON body, run one search, answer as JSON; the
    /// request-log hook sees the outcome like any upstream answer.
    async fn ldap_answer(
        &self,
        p: crate::pipeline::PreparedRequest,
        cfg: &aurora_registry::manifest::Ldap,
        hook: Option<Box<dyn crate::pipeline::PostHook>>,
        response_headers: http::HeaderMap,
    ) -> Response<Body> {
        let (method, path) = (p.method, p.path);
        let (prefix, truncated, _) =
            crate::decide::buffer_prefix(p.body, crate::ldap::MAX_REQUEST_BODY).await;
        let mut resp = if truncated {
            guidance::response(&ApiError::new(
                http::StatusCode::PAYLOAD_TOO_LARGE,
                "ldap_request_invalid",
                "The search request is larger than 16 KiB.",
            ))
        } else {
            crate::ldap::run(self.upstream.ldap(), cfg, &method, &path, &prefix).await
        };
        if let Some(h) = hook
            && let Some(replacement) = h.on_response(resp.status(), resp.headers())
        {
            return replacement;
        }
        for (k, v) in &response_headers {
            resp.headers_mut().insert(k.clone(), v.clone());
        }
        resp
    }

    /// 14-15. echo scrub, response projection, guidance replacement, request log, upgrade
    /// bridging, response hygiene. Every upstream answer goes through this one response path
    /// (the stale-retry's answer included), so a needle answer is scrubbed and a projected
    /// tool's answer is reduced no matter which return produced it.
    async fn finish(
        &self,
        resp: Response<Body>,
        hook: Option<Box<dyn crate::pipeline::PostHook>>,
        response_headers: http::HeaderMap,
        upgrade_fut: Option<hyper::upgrade::OnUpgrade>,
        t: &Target,
        wire: &mut Wire,
    ) -> Response<Body> {
        // (FIX-086) A `101` to a request that asked for no (honoured) upgrade is a protocol error:
        // never bridged. The response is dropped, which closes that upstream connection; the agent
        // gets 502 and the exchange is logged once through the hook.
        if resp.status() == http::StatusCode::SWITCHING_PROTOCOLS && upgrade_fut.is_none() {
            tracing::warn!("upstream answered 101 to a request that asked for no upgrade");
            wire.replaced("unsolicited_101");
            return refused(hook, guidance::bad_gateway());
        }
        let needles = hook.as_ref().map(|h| h.echo_needles()).unwrap_or_default();
        // (FIX-104, SEC-01) A credential placed in the URL never comes back to the agent; and
        // (lane review 2026-11-25) a tool that declares a response projection has every answer
        // reduced to the projected paths for every caller: the body is buffered up to
        // `PROJECT_BODY_MAX`, parsed and rewritten; anything else is withheld instead of
        // forwarded. Both run on this one path — a needle answer is scrubbed, then a
        // projected one is reduced, on every return.
        let mut resp = resp;
        if !needles.is_empty() && resp.status() != http::StatusCode::SWITCHING_PROTOCOLS {
            resp = match echo_check(&needles, resp).await {
                Ok(r) => r,
                Err(e) => {
                    wire.replaced("echo_check");
                    return refused(hook, e);
                }
            };
        }
        if let Some(h) = &hook
            && let Some(filter) = h.answer_filter()
        {
            if !resp.status().is_success() {
                // The projection exists because the tool's answer must reach no caller
                // whole; its error answers carry the same kind of content and never pass
                // the projection, so the body is withheld and replaced with a short fixed
                // note that carries the upstream status. Only the body: the hook sees the
                // upstream's answer as for any tool (account health, the request log's
                // upstream status), and its own guidance, when it has one, is the note.
                let status = resp.status();
                let e = ApiError::new(
                    status,
                    "tool_error_withheld",
                    format!(
                        "The tool answered {} {}; its error body is withheld.",
                        status.as_u16(),
                        status.canonical_reason().unwrap_or("unknown")
                    ),
                );
                if let Some(h) = hook
                    && let Some(replacement) = h.on_response(status, resp.headers())
                {
                    wire.replaced("guidance");
                    return replacement;
                }
                wire.replaced("tool_error_withheld");
                return guidance::response(&e);
            }
            resp = match filtered_response(filter, resp).await {
                Ok(r) => r,
                Err(e) => {
                    wire.replaced("response_projection");
                    return refused(hook, e);
                }
            };
        }
        let shaped = hook.as_ref().is_some_and(|h| {
            matches!(
                h.answer_filter(),
                Some(AnswerFilter::Shape(_) | AnswerFilter::Drop(_))
            )
        });
        if let Some(h) = hook
            && let Some(replacement) = h.on_response(resp.status(), resp.headers())
        {
            wire.replaced("guidance");
            return replacement;
        }
        // A shaped answer is reduced because the server puts in it what no caller may have; its
        // headers (a cookie, anything of its own) could carry the same. Dropped after the hook,
        // which reads the answer as the server sent it, and before the gateway's own headers.
        if shaped {
            keep_shaped_headers(resp.headers_mut());
        }
        for (k, v) in &response_headers {
            resp.headers_mut().insert(k.clone(), v.clone());
        }
        if resp.status() == http::StatusCode::SWITCHING_PROTOCOLS
            && let Some(client_up) = upgrade_fut
        {
            let upstream_up = hyper::upgrade::on(&mut resp);
            let stop = self.stop.subscribe();
            let live = self.track();
            // The task serving this connection ends as it hands the stream over, so the
            // WebSocket holds the registration and the slot itself.
            let held = t.held.clone();
            tokio::spawn(async move {
                let _live = live;
                // Either side may take long to hand over (an upload still under way).
                let upgraded = tokio::select! {
                    () = held.killed() => return,
                    u = async { (client_up.await, upstream_up.await) } => u,
                };
                if let (Ok(c), Ok(u)) = upgraded {
                    let idle = aurora_core::limits::WEBSOCKET_IDLE_TIMEOUT;
                    // (RFE-025) A WebSocket dies with its BYO tunnel.
                    bridge(
                        hyper_util::rt::TokioIo::new(c),
                        hyper_util::rt::TokioIo::new(u),
                        Some(idle),
                        stop,
                        held.kill(),
                    )
                    .await;
                }
            });
            let (p, _) = resp.into_parts();
            return Response::from_parts(p, empty_body());
        }
        hygiene::strip_hop_by_hop(resp.headers_mut());
        // A plain `http://` answer may stream long after this returns, on a connection nothing
        // else closes (a TLS tunnel is closed as a whole).
        if t.scheme == Scheme::Http {
            let held = t.held.clone();
            return resp.map(|b| tunnel::CutBody::new(b, held).boxed_unsync());
        }
        resp
    }
}

/// The headers of an upstream answer that stay on one reduced to an `answer_shape`: what a
/// client reads the body by. Every other one, `Set-Cookie` included, is dropped.
const SHAPED_ANSWER_HEADERS: [&str; 4] = ["content-type", "cache-control", "date", "x-request-id"];

fn keep_shaped_headers(headers: &mut HeaderMap) {
    let mut kept = HeaderMap::new();
    for name in SHAPED_ANSWER_HEADERS {
        let name = http::HeaderName::from_static(name);
        for v in headers.get_all(&name) {
            kept.append(name.clone(), v.clone());
        }
    }
    *headers = kept;
}

/// Bytes of a response body searched for an injected value (docs/17 SEC-01); what follows is
/// streamed on unchecked.
const ECHO_BODY_CHECK: usize = 64 * 1024;

/// The body the gateway forwards on: boxed so `finish` can hold, scrub and rewrite it (every
/// upstream answer goes through that one response path).
fn boxed_body(inc: Incoming) -> Body {
    inc.map_err(|e| -> BoxError { Box::new(e) }).boxed_unsync()
}

/// Bytes of a response body the gateway buffers whole to apply a tool's response projection;
/// a longer answer is withheld (fail closed), never streamed unchecked.
const PROJECT_BODY_MAX: usize = 1024 * 1024;

/// (lane review 2026-11-25) A tool that declares a response projection or an answer shape
/// has every answer reduced to it for every caller, here on the response path (the agent
/// CLI reduces what it saves and prints the same way): the body is buffered up to
/// `PROJECT_BODY_MAX`, parsed and rewritten; anything else — truncated, not JSON, not the
/// declared shape — withholds the answer instead of forwarding what must never reach the
/// caller.
async fn filtered_response(
    filter: &AnswerFilter,
    resp: Response<Body>,
) -> Result<Response<Body>, ApiError> {
    let withheld = || {
        ApiError::new(
            http::StatusCode::BAD_GATEWAY,
            "tool_response_unprojectable",
            "The tool's answer could not be reduced to the fields the tool shows, so it was withheld.",
        )
    };
    let (mut parts, body) = resp.into_parts();
    let (prefix, truncated, _) = crate::decide::buffer_prefix(body, PROJECT_BODY_MAX).await;
    if truncated {
        return Err(withheld());
    }
    let bytes = match filter {
        AnswerFilter::Project(paths) => projected(paths, &prefix),
        AnswerFilter::Shape(reduction) => reduction.apply(&prefix),
        AnswerFilter::Drop(names) => aurora_registry::manifest::drop_members(&prefix, names),
    };
    let Some(bytes) = bytes else {
        return Err(withheld());
    };
    parts.headers.remove(http::header::CONTENT_LENGTH);
    parts.headers.remove(http::header::TRANSFER_ENCODING);
    Ok(Response::from_parts(parts, crate::full_body(bytes)))
}

/// A JSON answer, or every item of a JSON list, reduced to the projected `$`-paths.
fn projected(paths: &[String], body: &[u8]) -> Option<Vec<u8>> {
    let mut doc = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let out = match &mut doc {
        serde_json::Value::Array(items) => {
            let kept: Option<Vec<serde_json::Value>> =
                items.iter_mut().map(|i| project_item(i, paths)).collect();
            kept.map(serde_json::Value::Array)
        }
        _ => project_item(&mut doc, paths),
    }?;
    serde_json::to_vec(&out).ok()
}

/// Of `item`, keep only the values `paths` select, arranged as the paths name them (a nested
/// path becomes nested keys); a path the item does not have is simply absent. `None` when
/// `item` is not an object.
fn project_item(item: &mut serde_json::Value, paths: &[String]) -> Option<serde_json::Value> {
    item.as_object()?;
    let mut out = serde_json::Map::new();
    for p in paths {
        let keys = path_keys(p)?;
        if let Some(v) = select_at(item, &keys) {
            set_at(&mut out, &keys, v.clone());
        }
    }
    Some(serde_json::Value::Object(out))
}
/// The plain member names of a projection path (`$.a.b` → `["a", "b"]`); `None` when the path
/// is anything else (the manifest's schema keeps wildcards out; fail closed regardless).
fn path_keys(p: &str) -> Option<Vec<&str>> {
    let mut rest = p.strip_prefix('$')?;
    let mut keys = Vec::new();
    while let Some(r) = rest.strip_prefix('.') {
        let end = r.find(['.', '[']).unwrap_or(r.len());
        let name = &r[..end];
        if name.is_empty() {
            return None;
        }
        keys.push(name);
        rest = &r[end..];
    }
    (!keys.is_empty() && rest.is_empty()).then_some(keys)
}

/// The value `keys` select of `v`, if all of them are there.
fn select_at<'a>(v: &'a serde_json::Value, keys: &[&str]) -> Option<&'a serde_json::Value> {
    let mut cur = v;
    for k in keys {
        cur = cur.get(*k)?;
    }
    Some(cur)
}

/// Set `v` into `out` at `keys` (nested keys make nested objects).
fn set_at(
    out: &mut serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
    v: serde_json::Value,
) {
    let Some(last) = keys.last() else {
        return;
    };
    let mut cur = out;
    for k in &keys[..keys.len() - 1] {
        let next = cur
            .entry((*k).to_owned())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if !next.is_object() {
            *next = serde_json::Value::Object(serde_json::Map::new());
        }
        cur = match next {
            serde_json::Value::Object(m) => m,
            // Cannot happen: the line above made it an object.
            _ => return,
        };
    }
    cur.insert((*last).to_owned(), v);
}

/// (FIX-104, SEC-01) 502 `upstream_echoed_credential` when the response headers or the first
/// 64 KiB of its body carry one of `needles`; otherwise the response with its body intact.
async fn echo_check(needles: &[Vec<u8>], resp: Response<Body>) -> Result<Response<Body>, ApiError> {
    let echoed = || {
        ApiError::new(
            http::StatusCode::BAD_GATEWAY,
            "upstream_echoed_credential",
            "The upstream answered with a credential Aurora injected into the request URL, so the response was withheld.",
        )
    };
    if resp
        .headers()
        .values()
        .any(|v| crate::inject::echoes(needles, v.as_bytes()))
    {
        return Err(echoed());
    }
    let (parts, body) = resp.into_parts();
    let (prefix, _, rest) = crate::decide::buffer_prefix(body, ECHO_BODY_CHECK).await;
    if crate::inject::echoes(needles, &prefix[..prefix.len().min(ECHO_BODY_CHECK)]) {
        return Err(echoed());
    }
    Ok(Response::from_parts(parts, rest))
}

/// The refusal that replaces an answer: the request's hook records `e`, the agent gets it.
fn refused(hook: Option<Box<dyn crate::pipeline::PostHook>>, e: ApiError) -> Response<Body> {
    if let Some(h) = hook {
        h.on_error(&e);
    }
    guidance::response(&e)
}

/// Marks the refusal of a request a closed tunnel caught after its decision.
#[derive(Clone)]
struct AfterDecision;

/// The refusal of a request the closing of its tunnel caught. After the decision the request may
/// have reached the upstream, so the client is told not to send it again, whatever the refusal.
fn closed_response(error: &ApiError, http1: bool, decided: bool) -> Response<Body> {
    let mut res = guidance::response(error);
    if decided {
        let headers = res.headers_mut();
        headers.insert("x-should-retry", http::HeaderValue::from_static("false"));
        headers.remove(http::header::RETRY_AFTER);
        res.extensions_mut().insert(AfterDecision);
    }
    closing(&mut res, http1);
    res
}

/// Marks an HTTP/1 answer as the connection's last.
fn closing(res: &mut Response<Body>, http1: bool) {
    if http1 {
        res.headers_mut().insert(
            http::header::CONNECTION,
            http::HeaderValue::from_static("close"),
        );
    }
}

fn dial_error(e: &DialError) -> ApiError {
    match e {
        DialError::Refused(h) => guidance::destination_refused(h),
        DialError::Resolution(_) => guidance::resolution_failed(),
        DialError::Connect(_) => guidance::bad_gateway(),
    }
}

/// (FIX-086) At most one `connect_auth_refused` log line per source address per
/// [`aurora_core::limits::BYO_REFUSAL_LOG_INTERVAL`]; the metric counts every refusal.
#[derive(Default)]
pub struct SourceLimiter {
    /// Keyed by source address and reason class: every class stays observable (FIX-050, C-630)
    /// while a flood of one class from one address writes one line per interval.
    last: std::sync::Mutex<
        std::collections::HashMap<(std::net::IpAddr, &'static str), std::time::Instant>,
    >,
    counted: std::sync::atomic::AtomicU64,
    logged: std::sync::atomic::AtomicU64,
}

impl SourceLimiter {
    fn should_log(&self, source: std::net::IpAddr, reason: &'static str) -> bool {
        let key = (source, reason);
        self.counted.fetch_add(1, Ordering::Relaxed);
        let interval = aurora_core::limits::BYO_REFUSAL_LOG_INTERVAL;
        let now = std::time::Instant::now();
        let log = match self.last.lock() {
            Ok(mut m) => {
                if m.len() > 10_000 {
                    m.retain(|_, t| now.duration_since(*t) < interval);
                }
                match m.get(&key) {
                    Some(t) if now.duration_since(*t) < interval => false,
                    _ => {
                        m.insert(key, now);
                        true
                    }
                }
            }
            Err(_) => true,
        };
        if log {
            self.logged.fetch_add(1, Ordering::Relaxed);
        }
        log
    }

    /// `(refusals counted, log lines written)`.
    pub fn stats(&self) -> (u64, u64) {
        (
            self.counted.load(Ordering::Relaxed),
            self.logged.load(Ordering::Relaxed),
        )
    }
}

impl Proxy {
    /// (FIX-086) `(CONNECT-stage refusals, log lines written for them)`.
    pub fn connect_refusal_stats(&self) -> (u64, u64) {
        self.connect_log.stats()
    }

    /// (FIX-050, C-630) One metric per CONNECT-stage authentication refusal
    /// (`unknown | revoked | expired | no_active_owner | frozen | store_unavailable`), and (FIX-086)
    /// a warn line with the reason class, the credential kind when known and the source address
    /// — never the token, a prefix or its hash — at most once per source per interval. The answer
    /// itself is the caller's, unchanged.
    fn connect_refused(
        &self,
        client: std::net::IpAddr,
        reason: &'static str,
        kind: Option<&'static str>,
    ) {
        metrics::counter!("aurora_gateway_connect_refused_total", "reason" => reason).increment(1);
        if self.connect_log.should_log(client, reason) {
            tracing::warn!(
                reason,
                kind = kind.unwrap_or(""),
                source = %client,
                "connect_auth_refused"
            );
        }
    }
}
