//! BYO admission (phase 2, RFE-025; docs/06 §BYO admission, 08 §11.9).
//!
//! Runs after the credential authenticated and before the lane is chosen, for every `CONNECT`
//! and absolute-form request, from data cached with the identity (no database on the hot path):
//!
//! 1. BYO posture `disabled` → 403 `byo_disabled`;
//! 2. the client address must lie inside the effective source list → 403 `source_not_permitted`.
//!
//! The third check (`context_credential_required`) needs injection selection and lives in the
//! pipeline (`decide.rs`). Live tunnels are re-evaluated on invalidation by [`TunnelRegistry`].

use crate::auth::{CredentialKind, CredentialResolver, RequestIdentity, ResolveError};
use crate::invalidation::{Invalidatable, Invalidate, Scope};
use aurora_core::ApiError;
use aurora_llm::governance::{ByoLevel, ByoPosture};
use http::StatusCode;
use serde_json::json;
use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::watch;
use uuid::Uuid;

/// Why a BYO credential was refused at admission (the `reason` label of
/// `aurora_gateway_byo_refused_total`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Posture,
    Source,
    ContextRequired,
    /// (RFE-013) The agent token's `expires_at` passed while a tunnel it opened was live.
    TokenExpired,
}

impl Refusal {
    pub fn label(self) -> &'static str {
        match self {
            Self::Posture => "posture",
            Self::Source => "source",
            Self::ContextRequired => "context_required",
            Self::TokenExpired => "agent_token_expired",
        }
    }
}

fn level_page(level: ByoLevel, external_url: &str, org: &str, ws: &str) -> String {
    let external_url = external_url.trim_end_matches('/');
    match level {
        ByoLevel::Workspace | ByoLevel::Agent => format!("{external_url}/o/{org}/w/{ws}/settings"),
        ByoLevel::Org | ByoLevel::Instance => format!("{external_url}/o/{org}/governance"),
    }
}

/// Admission checks 1 and 2. `Ok(())` for credentials that are not subject to BYO control.
pub fn admit(
    id: &RequestIdentity,
    client: IpAddr,
    external_url: &str,
) -> Result<(), (Refusal, ApiError)> {
    let Some(b) = &id.byo else { return Ok(()) };
    let e = &b.effective;
    if e.posture == ByoPosture::Disabled {
        let url = level_page(e.posture_level, external_url, &b.org_slug, &b.ws_slug);
        return Err((
            Refusal::Posture,
            ApiError::new(
                StatusCode::FORBIDDEN,
                "byo_disabled",
                format!(
                    "BYO agents are disabled by the {} settings. Review them at {url}",
                    e.posture_level.as_str()
                ),
            )
            .with_details(json!({ "level": e.posture_level.as_str(), "manage_url": url })),
        ));
    }
    if !e.permits_source(client) {
        let level = e.source_level.unwrap_or(ByoLevel::Agent);
        let url = level_page(level, external_url, &b.org_slug, &b.ws_slug);
        return Err((
            Refusal::Source,
            ApiError::new(
                StatusCode::FORBIDDEN,
                "source_not_permitted",
                format!(
                    "This credential may not be used from {client}: the agent's source list does not include it. Review it at {url}"
                ),
            )
            .with_details(json!({ "source": client.to_string(), "manage_url": url })),
        ));
    }
    Ok(())
}

/// 403 `context_credential_required` (admission check 3).
pub fn context_required(mint_url: &str) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "context_credential_required",
        "This agent must use a context credential for requests that need a credential. Mint one with POST /v1/agent/context-credentials (the `aurora run` command does this for you).",
    )
    .with_details(json!({ "mint": format!("POST {mint_url}") }))
}

/// Whether the identity is an `aug_` credential of an agent that requires context credentials.
pub fn needs_context_credential(id: &RequestIdentity) -> bool {
    id.kind == CredentialKind::Agent && id.byo.as_ref().is_some_and(|b| b.effective.require_context)
}

/// One request-log row and one log line per credential per [`BYO_REFUSAL_LOG_INTERVAL`].
#[derive(Default)]
pub struct RefusalLimiter {
    last: Mutex<HashMap<Uuid, Instant>>,
}

impl RefusalLimiter {
    /// `true` when this refusal should be logged (the metric counts every refusal).
    pub fn should_log(&self, credential: Uuid) -> bool {
        let Ok(mut m) = self.last.lock() else {
            return true;
        };
        let now = Instant::now();
        if m.len() > 10_000 {
            m.retain(|_, t| now.duration_since(*t) < aurora_core::limits::BYO_REFUSAL_LOG_INTERVAL);
        }
        match m.get(&credential) {
            Some(t) if now.duration_since(*t) < aurora_core::limits::BYO_REFUSAL_LOG_INTERVAL => {
                false
            }
            _ => {
                m.insert(credential, now);
                true
            }
        }
    }
}

/// (P2-FU-2, D-97) The answer owed to requests still in the pipeline (held for approval, among
/// others) when a tunnel is closed for a reason a request may be told.
#[derive(Debug, Clone)]
pub struct ClosedBy {
    /// The refusal a new request would get.
    pub error: ApiError,
    /// The BYO admission refusal; `None` for `frozen` and for a credential that could not be
    /// checked. Selects the refusal counter.
    pub reason: Option<Refusal>,
    /// Until when an answer already on its way out may go on; `None` closes at once.
    pub until: Option<Instant>,
}

/// Where a context credential is minted, as the refusal names it.
pub(crate) const CONTEXT_MINT_PATH: &str = "/v1/agent/context-credentials";

/// Carries the [`ClosedBy`] answer; always set before the kill signal fires.
pub type ClosedByRx = watch::Receiver<Option<Arc<ClosedBy>>>;

/// What [`TunnelRegistry::register`] needs from the admission of the connection.
#[derive(Debug, Clone, Copy)]
pub struct Stamp {
    /// [`TunnelRegistry::generation`] as read before the credential was resolved.
    pub seen: u64,
    /// When the admitted agent token expires (`None` = never, or not an agent token).
    pub deadline: Option<std::time::Instant>,
}

/// After an answered close, how long in-flight work may take to deliver the answer before the
/// connection is dropped regardless.
pub const CLOSE_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// How long the re-read of an open connection's credential may take, the wait for a database
/// connection included. Longer counts as a database that cannot be read.
pub const RECHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

struct Entry {
    credential: Uuid,
    agent: Uuid,
    workspace: Uuid,
    org: Uuid,
    source: IpAddr,
    /// `require_context` at connect time: turning it on closes the tunnel.
    require_context: bool,
    kill: watch::Sender<bool>,
    closed_by: watch::Sender<Option<Arc<ClosedBy>>>,
}

/// Live BYO tunnels. On an invalidation that concerns a tunnel the credential is re-resolved from
/// the database; the tunnel is closed (and with it every WebSocket and request held for approval)
/// when the credential is gone, the posture is now `disabled`, the source address is no longer
/// permitted, or context credentials became required. Loosening never closes anything.
pub struct TunnelRegistry {
    next: AtomicU64,
    generation: AtomicU64,
    live: Mutex<HashMap<u64, Entry>>,
    resolver: Arc<dyn CredentialResolver>,
    external_url: String,
    /// [`RECHECK_TIMEOUT`], milliseconds (overridden by tests only).
    recheck_limit_ms: AtomicU64,
}

/// Held by a tunnel for its lifetime; deregisters on drop.
pub struct TunnelGuard {
    registry: Arc<TunnelRegistry>,
    id: u64,
    kill: watch::Receiver<bool>,
    closed_by: ClosedByRx,
}

impl TunnelGuard {
    pub fn killed(&self) -> watch::Receiver<bool> {
        self.kill.clone()
    }

    /// The answer owed to requests in flight when the tunnel is closed (freeze / BYO posture).
    pub fn closed_by(&self) -> ClosedByRx {
        self.closed_by.clone()
    }
}

impl Drop for TunnelGuard {
    fn drop(&mut self) {
        if let Ok(mut l) = self.registry.live.lock() {
            l.remove(&self.id);
        }
    }
}

/// Resolves when the tunnel is told to close.
pub async fn killed(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|k| *k).await;
}

impl TunnelRegistry {
    pub fn new(resolver: Arc<dyn CredentialResolver>, external_url: &str) -> Arc<Self> {
        Arc::new(Self {
            next: AtomicU64::new(1),
            generation: AtomicU64::new(0),
            live: Mutex::new(HashMap::new()),
            resolver,
            external_url: external_url.trim_end_matches('/').to_owned(),
            recheck_limit_ms: AtomicU64::new(
                u64::try_from(RECHECK_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
            ),
        })
    }

    /// Replace [`RECHECK_TIMEOUT`]; for tests, which do not wait 5 s.
    pub fn set_recheck_limit(&self, d: std::time::Duration) {
        let ms = u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        self.recheck_limit_ms.store(ms, Ordering::Relaxed);
    }

    pub fn len(&self) -> usize {
        self.live.lock().map(|l| l.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Registers a live tunnel. Every credential's tunnel is registered (phase 2, RFE-006): BYO
    /// admission changes (RFE-025) and freezes of the agent, its workspace or its organization
    /// (RFE-006) both close it on the next invalidation. Always `Some`.
    ///
    /// An invalidation that arrived between the resolution of the credential and this call did
    /// not see the tunnel: it is checked again before this returns. With none in between, nothing
    /// is read from the database.
    pub async fn register(
        self: &Arc<Self>,
        id: &RequestIdentity,
        source: IpAddr,
        stamp: Stamp,
    ) -> Option<TunnelGuard> {
        let require_context = id.byo.as_ref().is_some_and(|b| b.effective.require_context);
        let (tx, rx) = watch::channel(false);
        let (closed_tx, closed_rx) = watch::channel(None);
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        // (RFE-013, C-312) A tunnel opened with an agent token ends when the token expires: the
        // credential is only authenticated at CONNECT, so the deadline closes what it admitted.
        if let Some(deadline) = stamp.deadline
            && let Ok(h) = tokio::runtime::Handle::try_current()
        {
            let (kill, closed_by) = (tx.clone(), closed_tx.clone());
            h.spawn(async move {
                tokio::select! {
                    () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                        metrics::counter!("aurora_gateway_byo_tunnels_closed_total").increment(1);
                        // The answer first, then the close (as for a freeze).
                        let _ = closed_by.send(Some(Arc::new(ClosedBy {
                            error: crate::guidance::agent_token_expired(),
                            reason: Some(Refusal::TokenExpired),
                            until: Some(Instant::now() + CLOSE_GRACE),
                        })));
                        let _ = kill.send(true);
                    }
                    // The tunnel ended first (every receiver is gone).
                    () = kill.closed() => {}
                }
            });
        }
        let entry = Entry {
            credential: id.credential_id,
            agent: id.agent_id,
            workspace: id.workspace_id,
            org: id.org_id,
            source,
            require_context,
            kill: tx,
            closed_by: closed_tx,
        };
        let recheck = self.recheck(&entry);
        let mut missed = false;
        if let Ok(mut l) = self.live.lock() {
            l.insert(n, entry);
            missed = self.generation() != stamp.seen;
        }
        // The guard exists before the await, so a caller that goes away deregisters.
        let guard = TunnelGuard {
            registry: self.clone(),
            id: n,
            kill: rx,
            closed_by: closed_rx,
        };
        if missed {
            recheck.await;
        }
        Some(guard)
    }

    /// Grows with every invalidation that can close a tunnel. Read it before resolving a
    /// credential whose tunnel will be registered ([`Stamp::seen`]).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Re-resolves the tunnel's credential and closes the tunnel if it may no longer live.
    fn recheck(&self, e: &Entry) -> impl Future<Output = ()> + Send + 'static {
        let (credential, source, was_required) = (e.credential, e.source, e.require_context);
        let (kill, closed_by) = (e.kill.clone(), e.closed_by.clone());
        let resolver = self.resolver.clone();
        let external = self.external_url.clone();
        let limit = std::time::Duration::from_millis(self.recheck_limit_ms.load(Ordering::Relaxed));
        async move {
            let mut answer: Option<ClosedBy> = None;
            // A freeze and a posture tightening let answers already going out finish; every
            // other close is at once.
            // Counted from when the re-read answers, so a slow one does not use it up.
            let found = tokio::time::timeout(limit, resolver.resolve_credential(credential))
                .await
                .unwrap_or(Err(ResolveError::DatabaseUnavailable));
            let grace = Some(Instant::now() + CLOSE_GRACE);
            let keep = match found {
                // `admit` is a no-op for credentials without BYO control.
                Ok(Some(id)) => match admit(&id, source, &external) {
                    Ok(()) if was_required || !needs_context_credential(&id) => true,
                    Ok(()) => {
                        answer = Some(ClosedBy {
                            error: context_required(CONTEXT_MINT_PATH),
                            reason: Some(Refusal::ContextRequired),
                            until: None,
                        });
                        false
                    }
                    Err((reason, error)) => {
                        answer = Some(ClosedBy {
                            error,
                            reason: Some(reason),
                            until: grace.filter(|_| reason == Refusal::Posture),
                        });
                        false
                    }
                },
                // (RFE-006) The agent, its workspace or its org is frozen: close.
                Err(ResolveError::Frozen { level }) => {
                    metrics::counter!("aurora_gateway_frozen_tunnels_closed_total").increment(1);
                    answer = Some(ClosedBy {
                        error: crate::guidance::frozen(level),
                        reason: None,
                        until: grace,
                    });
                    false
                }
                // The credential cannot be checked: fail closed, and say that it is not the
                // credential's fault (`06 §Outage`).
                Err(e @ (ResolveError::DatabaseUnavailable | ResolveError::Unavailable(_))) => {
                    let error = if matches!(e, ResolveError::DatabaseUnavailable) {
                        crate::guidance::gateway_degraded("database_unavailable")
                    } else {
                        crate::guidance::credential_store_unavailable()
                    };
                    answer = Some(ClosedBy {
                        error,
                        reason: None,
                        until: None,
                    });
                    false
                }
                // Revoked, expired or gone.
                _ => false,
            };
            if !keep {
                metrics::counter!("aurora_gateway_byo_tunnels_closed_total").increment(1);
                // The answer first, then the close: in-flight requests are refused before the
                // connection goes (P2-FU-2).
                if let Some(a) = answer {
                    let _ = closed_by.send(Some(Arc::new(a)));
                }
                let _ = kill.send(true);
            }
        }
    }

    fn recheck_all(&self, matches: impl Fn(&Entry) -> bool) {
        let affected: Vec<_> = match self.live.lock() {
            Ok(l) => {
                // Under the lock: a tunnel is either in this list or sees the new number.
                self.generation.fetch_add(1, Ordering::SeqCst);
                l.values()
                    .filter(|e| matches(e))
                    .map(|e| (e.kill.clone(), self.recheck(e)))
                    .collect()
            }
            Err(_) => return,
        };
        for (kill, task) in affected {
            match tokio::runtime::Handle::try_current() {
                Ok(h) => {
                    h.spawn(task);
                }
                Err(_) => {
                    let _ = kill.send(true);
                }
            }
        }
    }
}

impl Invalidatable for TunnelRegistry {
    fn invalidate(&self, ev: &Invalidate) {
        match ev.scope {
            Scope::Org(i) => self.recheck_all(|e| e.org == i),
            Scope::Workspace(i) => self.recheck_all(|e| e.workspace == i),
            Scope::Agent(i) => self.recheck_all(|e| e.agent == i),
            Scope::Credential(i) => self.recheck_all(|e| e.credential == i),
            Scope::All => self.recheck_all(|_| true),
            // Users and connections do not influence BYO admission.
            Scope::User(_) | Scope::Connection(_) => {}
        }
    }

    fn flush_all(&self) {
        self.recheck_all(|_| true);
    }
}
