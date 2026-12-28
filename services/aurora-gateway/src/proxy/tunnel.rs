//! Byte pipes: open-lane tunnels and upgraded (WebSocket) connections, and what keeps their
//! traffic registered and counted.

use crate::byo::{ClosedBy, ClosedByRx, TunnelGuard};
use crate::{Body, BoxError, guidance};
use aurora_core::ApiError;
use bytes::Bytes;
use hyper::body::{Frame, SizeHint};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use uuid::Uuid;

/// Copies both ways until EOF, error, idle timeout, shutdown or the kill signal. Returns
/// `(client->upstream, upstream->client)` byte counts.
pub async fn bridge<A, B>(
    client: A,
    upstream: B,
    idle: Option<Duration>,
    mut stop: watch::Receiver<bool>,
    kill: Option<watch::Receiver<bool>>,
) -> (u64, u64)
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    let act = Activity::new();
    let mut a = Active {
        inner: client,
        act: act.clone(),
        read: 0,
    };
    let mut b = Active {
        inner: upstream,
        act: act.clone(),
        read: 0,
    };
    let idle_watch = async {
        match idle {
            None => std::future::pending().await,
            Some(d) => act.expired(d).await,
        }
    };
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut a, &mut b) => {}
        () = idle_watch => {}
        () = stopped(&mut stop) => {}
        () = async {
            match kill {
                Some(mut k) => crate::byo::killed(&mut k).await,
                None => std::future::pending().await,
            }
        } => {}
    }
    (a.read, b.read)
}

/// What keeps a connection's traffic in the tunnel registry and under the tunnel caps. Whatever
/// carries the traffic holds it (a task, or a streamed answer), so both last as long as that.
pub(super) struct Held {
    pub(super) guard: Option<TunnelGuard>,
    pub(super) _slot: Option<TunnelSlot>,
}

impl Held {
    pub(super) fn kill(&self) -> Option<watch::Receiver<bool>> {
        self.guard.as_ref().map(TunnelGuard::killed)
    }

    pub(super) fn closed_by(&self) -> Option<ClosedByRx> {
        self.guard.as_ref().map(TunnelGuard::closed_by)
    }

    pub(super) fn is_killed(&self) -> bool {
        self.kill().is_some_and(|k| *k.borrow())
    }

    /// Resolves on the kill signal. Never without a registry.
    pub(super) async fn killed(&self) {
        match self.kill() {
            Some(mut k) => crate::byo::killed(&mut k).await,
            None => std::future::pending().await,
        }
    }

    /// What the closing of the tunnel says to a request, where it may say something.
    pub(super) fn closed(&self) -> Option<Arc<ClosedBy>> {
        self.closed_by().and_then(|c| c.borrow().clone())
    }

    /// The refusal of a request the closing caught: [`Held::closed`]'s, otherwise the 407 of a
    /// credential that is not accepted, which names no reason.
    pub(super) fn refusal(&self) -> ApiError {
        self.closed()
            .map_or_else(guidance::proxy_auth_required, |c| c.error.clone())
    }

    /// Until when an answer on its way out may go on after the kill.
    fn grace(&self) -> Option<Instant> {
        self.closed().and_then(|c| c.until)
    }

    /// Whether the traffic has to be dropped by now.
    fn stopped(&self) -> bool {
        self.is_killed() && self.grace().is_none_or(|until| until <= Instant::now())
    }

    /// Resolves when the traffic has to be dropped: on the kill signal, or when the grace it
    /// gives is over. Never without a registry.
    pub(super) async fn hard_stop(&self) {
        self.killed().await;
        if let Some(until) = self.grace() {
            tokio::time::sleep_until(until.into()).await;
        }
    }
}

/// A body of a plain connection (the request's or the answer's) that holds the connection's
/// [`Held`]. When the traffic has to be dropped its source is dropped, whether or not anyone is
/// reading, and the next read fails: a stream cut short never looks whole.
pub(super) struct CutBody {
    state: Arc<Mutex<CutState>>,
    /// `None` when the body started cut.
    watcher: Option<AbortHandle>,
}

struct CutState {
    /// `None` once cut.
    inner: Option<Body>,
    reader: Option<Waker>,
}

impl CutBody {
    /// Starts cut when the traffic already has to be dropped: the first read must not depend on
    /// the watcher having run.
    pub(super) fn new(inner: Body, held: Arc<Held>) -> Self {
        let stopped = held.stopped();
        let state = Arc::new(Mutex::new(CutState {
            inner: (!stopped).then_some(inner),
            reader: None,
        }));
        if stopped {
            return Self {
                state,
                watcher: None,
            };
        }
        let cut = state.clone();
        let watcher = tokio::spawn(async move {
            held.hard_stop().await;
            let (inner, reader) = {
                let mut s = cut.lock().unwrap_or_else(PoisonError::into_inner);
                (s.inner.take(), s.reader.take())
            };
            drop(inner);
            if let Some(r) = reader {
                r.wake();
            }
        })
        .abort_handle();
        Self {
            state,
            watcher: Some(watcher),
        }
    }

    fn state(&self) -> MutexGuard<'_, CutState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for CutBody {
    fn drop(&mut self) {
        if let Some(w) = &self.watcher {
            w.abort();
        }
    }
}

impl hyper::body::Body for CutBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let mut state = self.state();
        let Some(inner) = state.inner.as_mut() else {
            return Poll::Ready(Some(Err("the connection was closed".into())));
        };
        let polled = Pin::new(inner).poll_frame(cx);
        if polled.is_pending() {
            state.reader = Some(cx.waker().clone());
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.state()
            .inner
            .as_ref()
            .is_some_and(hyper::body::Body::is_end_stream)
    }

    fn size_hint(&self) -> SizeHint {
        self.state()
            .inner
            .as_ref()
            .map_or_else(SizeHint::default, hyper::body::Body::size_hint)
    }
}

/// (FIX-106, `06` §Tunnel limits) Inbound bounds of a `CONNECT` tunnel.
#[derive(Debug, Clone, Copy)]
pub struct TunnelLimits {
    /// The inner TLS handshake of a MITM tunnel, and the dial of an open-lane tunnel.
    pub handshake: Duration,
    /// A request head inside a MITM tunnel.
    pub header: Duration,
    /// Every tunnel kind ends after this long without traffic.
    pub idle: Duration,
    /// Live tunnels of one credential.
    pub per_credential: usize,
    /// Live tunnels of the gateway.
    pub total: usize,
}

impl Default for TunnelLimits {
    fn default() -> Self {
        use aurora_core::limits as l;
        Self {
            handshake: l::TUNNEL_HANDSHAKE_TIMEOUT,
            header: l::TUNNEL_HEADER_TIMEOUT,
            idle: l::TUNNEL_IDLE_TIMEOUT,
            per_credential: l::TUNNEL_PER_CREDENTIAL_MAX,
            total: l::TUNNEL_TOTAL_MAX,
        }
    }
}

/// Live-tunnel counters (total and per credential).
#[derive(Default)]
pub(super) struct TunnelCaps {
    total: AtomicUsize,
    per: Mutex<HashMap<Uuid, usize>>,
}

/// Held for a tunnel's whole life; releases its slot on drop.
pub(super) struct TunnelSlot {
    caps: Arc<TunnelCaps>,
    credential: Uuid,
}

impl TunnelCaps {
    /// Takes a slot for `credential`, or says which cap is full.
    pub(super) fn acquire(
        self: &Arc<Self>,
        credential: Uuid,
        limits: &TunnelLimits,
    ) -> Result<TunnelSlot, &'static str> {
        let mut per = self.per.lock().unwrap_or_else(PoisonError::into_inner);
        if self.total.load(Ordering::SeqCst) >= limits.total {
            return Err("total");
        }
        let n = per.entry(credential).or_insert(0);
        if *n >= limits.per_credential {
            return Err("credential");
        }
        *n += 1;
        self.total.fetch_add(1, Ordering::SeqCst);
        Ok(TunnelSlot {
            caps: self.clone(),
            credential,
        })
    }
}

impl Drop for TunnelSlot {
    fn drop(&mut self) {
        let mut per = self.caps.per.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = per.get_mut(&self.credential) {
            *n -= 1;
            if *n == 0 {
                per.remove(&self.credential);
            }
        }
        self.caps.total.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Last traffic of a MITM tunnel and the requests it has in flight (a request held for approval
/// or waiting on its upstream is not idle).
pub(super) struct Activity {
    start: Instant,
    last_ms: AtomicU64,
    in_flight: AtomicUsize,
}

impl Activity {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            start: Instant::now(),
            last_ms: AtomicU64::new(0),
            in_flight: AtomicUsize::new(0),
        })
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn touch(&self) {
        self.last_ms.store(self.now_ms(), Ordering::Relaxed);
    }

    fn idle_for(&self) -> Duration {
        if self.in_flight.load(Ordering::SeqCst) > 0 {
            return Duration::ZERO;
        }
        Duration::from_millis(
            self.now_ms()
                .saturating_sub(self.last_ms.load(Ordering::Relaxed)),
        )
    }

    /// Resolves once the tunnel has been idle for `limit`.
    pub(super) async fn expired(&self, limit: Duration) {
        loop {
            let since = self.idle_for();
            if since >= limit {
                return;
            }
            tokio::time::sleep(limit - since).await;
        }
    }
}

/// Marks one request in flight for its lifetime.
pub(super) struct InFlight(Arc<Activity>);

impl InFlight {
    pub(super) fn new(a: &Arc<Activity>) -> Self {
        a.in_flight.fetch_add(1, Ordering::SeqCst);
        Self(a.clone())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.touch();
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// An IO wrapper recording traffic in an [`Activity`].
pub(super) struct Active<T> {
    pub(super) inner: T,
    pub(super) act: Arc<Activity>,
    /// Bytes read from `inner`.
    pub(super) read: u64,
}

impl<T: AsyncRead + Unpin> AsyncRead for Active<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &r {
            self.read += (buf.filled().len() - before) as u64;
            self.act.touch();
        }
        r
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Active<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let r = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(_)) = &r {
            self.act.touch();
        }
        r
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Resolves when shutdown has been signalled.
pub(super) async fn stopped(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|s| *s).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{CredentialKind, CredentialResolver, RequestIdentity, ResolveError};
    use http_body_util::BodyExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn bridge_counts_the_bytes_of_each_direction() {
        let (mut client, near) = tokio::io::duplex(64);
        let (mut server, far) = tokio::io::duplex(64);
        let (_stop, stopped) = watch::channel(false);
        let pipe = tokio::spawn(bridge(near, far, None, stopped, None));
        let mut buf = [0u8; 7];
        client.write_all(b"hello").await.unwrap();
        server.read_exact(&mut buf[..5]).await.unwrap();
        server.write_all(b"goodbye").await.unwrap();
        client.read_exact(&mut buf).await.unwrap();
        drop((client, server));
        assert_eq!(pipe.await.unwrap(), (5, 7));
    }

    /// Knows no credential on a re-read, so a tunnel that is checked again is closed.
    struct Gone;

    #[async_trait::async_trait]
    impl CredentialResolver for Gone {
        async fn resolve(&self, _: &str) -> Result<Option<RequestIdentity>, ResolveError> {
            Ok(None)
        }
    }

    /// On a tunnel closed without grace the body is cut from the start: its first read fails
    /// although nothing else has run since.
    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn a_body_made_after_the_close_starts_cut() {
        let registry = crate::byo::TunnelRegistry::new(Arc::new(Gone), "https://aurora.test");
        let id = Uuid::nil();
        let identity = RequestIdentity {
            credential_id: id,
            kind: CredentialKind::Boot,
            agent_id: id,
            workspace_id: id,
            org_id: id,
            conversation_id: None,
            turn_id: None,
            trace_context: None,
            context_label: None,
            speaker_user_id: None,
            speaker_group_ids: Vec::new(),
            capabilities: Vec::new(),
            byo: None,
        };
        // A generation never seen: the credential is read again at registration.
        let stamp = crate::byo::Stamp {
            seen: u64::MAX,
            deadline: None,
        };
        let held = Arc::new(Held {
            guard: registry
                .register(&identity, std::net::Ipv4Addr::LOCALHOST.into(), stamp)
                .await,
            _slot: None,
        });
        let mut body = CutBody::new(crate::full_body("data"), held);
        assert!(body.frame().await.unwrap().is_err());
    }
}
