//! The SSH server (`16 §W20`, SEC-92, SEC-95, D-356): certificate-only, hint-free authentication,
//! pre-auth limits, the channel and request allow-list, and the bridge from each accepted channel
//! to a leg-1 WebSocket. Everything about the sandbox is decided by the API and the runner; this
//! file never names a sandbox, a boot or a runner, holds no signing key and logs no bytes,
//! commands or certificates.
//!
//! **Authentication order (D-356).** `russh` calls the *query* callback with the certificate's
//! subject key and an algorithm that is `ssh-ed25519` for a plain key and a certificate alike, so
//! the query phase answers OK to any ssh-ed25519 offer (every holder gets the same answer) and
//! refuses other algorithms. After the client's signature a plain key is refused; for a
//! certificate the whole law ([`crate::cert::check`]) runs before any API call, and only then is
//! the API asked to open a session. Every refusal is the same `USERAUTH_FAILURE` listing
//! `publickey` only, after the same delay, with no banner.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use aurora_core::limits::{
    SSH_AUTH_ATTEMPTS, SSH_CHANNEL_POLL_MAX, SSH_ENV_VARS_MAX, SSH_EXEC_COMMAND_MAX,
};
use aurora_protocol::common::SecretString;
use aurora_protocol::terminator::{ChannelMode, SessionOpenRequest, SessionRefusal};
use bytes::Bytes;
use russh::keys::ssh_key::{Algorithm, Certificate, PrivateKey};
use russh::server::{Auth, Config, Handler, Msg, Session, VerifiedPublicKey};
use russh::{
    Channel, ChannelId, ChannelOpenFailure, Disconnect, MethodKind, MethodSet, Preferred, Pty, Sig,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, Join, ReadBuf};
use tokio::net::TcpListener;
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::cert::{self, Refusal};
use crate::leg::{self, ChannelSink, LegEnd, LegOpen, ToLeg};
use crate::limits::{Admission, Refused};
use crate::state::{Sess, Settings, Shared};

/// Per-channel queue from the SSH side to the leg task (stdin before the leg is up waits here).
const CHAN_QUEUE: usize = 64;
/// The size a `pty-req` of 0×0 ("unspecified", RFC 4254 §6.2: a client whose stdin is not a terminal) gets.
const DEFAULT_COLS: u32 = 80;
const DEFAULT_ROWS: u32 = 24;
/// The terminal type of a `pty-req` with an empty `TERM` (the supervisor's fallback for an unusable one).
const DEFAULT_TERM: &str = "xterm-256color";
/// The SSH channel window: small on purpose (bulk data is paced by the runner's credit through
/// the leg's backpressure, not by a large window).
const WINDOW: u32 = 256 * 1024;
/// The notice of a service that is stopping.
const RESTARTING: &str = "disconnected: the SSH service is restarting; reconnect";
/// The time a leg that is being abandoned has to take its close frame.
const LEG_CLOSE_WAIT: Duration = Duration::from_secs(1);
/// The time input queued before the client closed a channel has to reach the sandbox.
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// What is read from a connection that has not signed in.
const PRE_AUTH_READ: usize = 256 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ConnError {
    #[error(transparent)]
    Russh(#[from] russh::Error),
    /// A policy ended the connection (too many attempts).
    #[error("connection ended by policy")]
    Policy,
}

const KEX: &[russh::kex::Name] = &[
    russh::kex::CURVE25519,
    russh::kex::CURVE25519_PRE_RFC_8731,
    russh::kex::EXTENSION_SUPPORT_AS_SERVER,
    russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
];
const CIPHERS: &[russh::cipher::Name] = &[
    russh::cipher::CHACHA20_POLY1305,
    russh::cipher::AES_256_GCM,
    russh::cipher::AES_128_GCM,
];
const MACS: &[russh::mac::Name] = &[russh::mac::NONE];
const COMPRESSION: &[russh::compression::Name] = &[russh::compression::NONE];
const HOST_KEY_ALGS: &[Algorithm] = &[Algorithm::Ed25519];

/// The transport configuration: SSH-2 only, ed25519 host key, curve25519 key exchange, AEAD
/// ciphers, no compression, `publickey` as the only method, a fixed delay on every failure and
/// our own attempt counter (russh's backstop is one more, for the `none` probe it also counts).
pub fn ssh_config(host_key: PrivateKey, s: &crate::state::Settings) -> Config {
    Config {
        server_id: russh::SshId::Standard(Cow::Borrowed("SSH-2.0-aurora")),
        methods: MethodSet::from(&[MethodKind::PublicKey][..]),
        auth_rejection_time: s.auth_failure_delay,
        auth_rejection_time_initial: Some(s.auth_failure_delay),
        keys: vec![host_key],
        max_auth_attempts: SSH_AUTH_ATTEMPTS + 1,
        inactivity_timeout: None,
        // No SSH keepalive of our own (D-434): a client's reply to it would count as activity
        // for every live client; a dead peer is found by TCP keepalive (`set_tcp_keepalive`).
        keepalive_interval: None,
        keepalive_max: 0,
        window_size: WINDOW,
        maximum_packet_size: 32 * 1024,
        preferred: Preferred {
            kex: Cow::Borrowed(KEX),
            key: Cow::Borrowed(HOST_KEY_ALGS),
            cipher: Cow::Borrowed(CIPHERS),
            mac: Cow::Borrowed(MACS),
            compression: Cow::Borrowed(COMPRESSION),
            ..Preferred::default()
        },
        ..Config::default()
    }
}

/// What the accept loop and the handler share about one connection.
struct Ctl {
    /// `true` once the client has signed in.
    authed: watch::Sender<bool>,
    session: OnceLock<Arc<Sess>>,
    /// `true` once the connection has been given up. Held while a session is registered and
    /// while the connection looks for one, so that one of the two always reports it.
    closed: Mutex<bool>,
    /// Open SSH channels (the watcher writes goodbyes to them and waits for them to close).
    open: Mutex<HashSet<ChannelId>>,
    /// Channels that have had their goodbye: each gets one.
    told: Mutex<HashSet<ChannelId>>,
    /// `true` once the connection is to end: from then it has a limited time.
    over: watch::Sender<bool>,
    /// `true` once the client has closed its side.
    left: watch::Sender<bool>,
    /// Whether the client has opened a session channel at all.
    had_channel: AtomicBool,
}

impl Ctl {
    /// Completes when the connection is to end.
    async fn ending(&self) {
        // The sender lives in `self`, so the channel cannot close while this waits.
        let _ = self.over.subscribe().wait_for(|v| *v).await;
    }

    /// Completes when the client has closed its side of the connection.
    async fn client_left(&self) {
        // The sender lives in `self`, so the channel cannot close while this waits.
        let _ = self.left.subscribe().wait_for(|v| *v).await;
    }

    /// A closed channel gives up its place, once.
    fn free(&self, ch: ChannelId, sess: &Sess) {
        if self
            .open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&ch)
        {
            sess.stats.channels_open.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Whether this is the first goodbye for the channel.
    fn first_goodbye(&self, ch: ChannelId) -> bool {
        self.told
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ch)
    }
}

/// (FIX-199, D-434) The connection's socket, watched for client traffic. russh 0.65.2 never
/// shows its handler a client's `keepalive@openssh.com` (global or channel request: it answers
/// them itself), so any byte read from the client restarts the session's idle clock instead:
/// keepalives, window adjusts and every other packet count, exactly like channel data. Only
/// reads count (never what the terminator writes), and the clock is touched at most once a
/// second ([`crate::state::Stats::touch_client`]). Before authentication there is no session
/// and nothing is counted.
///
/// It also cuts a connection that is over after its time limit, whatever the client does: russh
/// puts no limit of its own on a blocked write or on a client that does not close.
struct ClientActivity<S> {
    inner: S,
    ctl: Arc<Ctl>,
    /// Completes when the connection's time is up.
    cut: Pin<Box<dyn Future<Output = ()> + Send>>,
    gone: bool,
}

impl<S> ClientActivity<S> {
    fn new(inner: S, ctl: Arc<Ctl>, limit: Duration) -> Self {
        let told = ctl.clone();
        Self {
            inner,
            ctl,
            cut: Box::pin(async move {
                told.ending().await;
                tokio::time::sleep(limit).await;
            }),
            gone: false,
        }
    }

    fn is_gone(&mut self, cx: &mut TaskContext<'_>) -> bool {
        self.gone = self.gone || self.cut.as_mut().poll(cx).is_ready();
        self.gone
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for ClientActivity<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.is_gone(cx) {
            // End of stream.
            return Poll::Ready(Ok(()));
        }
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        if matches!(r, Poll::Ready(Ok(())))
            && buf.filled().len() > before
            && let Some(sess) = self.ctl.session.get()
        {
            sess.stats.touch_client();
        }
        r
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for ClientActivity<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if self.is_gone(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        if self.is_gone(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.is_gone(cx) {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// TCP keepalive of an accepted socket (D-434): the terminator sends no SSH keepalive, so a
/// dead peer is found here: first probe after 30 s of silence, then every 10 s, three
/// unanswered probes close it (about 60 s), instead of the kernel's two hours.
pub const TCP_KEEPALIVE_IDLE: Duration = Duration::from_secs(30);
pub const TCP_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
pub const TCP_KEEPALIVE_PROBES: u32 = 3;

pub fn set_tcp_keepalive(stream: &tokio::net::TcpStream) -> std::io::Result<()> {
    socket2::SockRef::from(stream).set_tcp_keepalive(
        &socket2::TcpKeepalive::new()
            .with_time(TCP_KEEPALIVE_IDLE)
            .with_interval(TCP_KEEPALIVE_INTERVAL)
            .with_retries(TCP_KEEPALIVE_PROBES),
    )
}

struct Chan {
    pty: Option<(String, u16, u16)>,
    env: Vec<(String, String)>,
    started: bool,
    tx: Option<mpsc::Sender<ToLeg>>,
    /// The channel's task; dropping the sender ends it.
    task: Option<(oneshot::Sender<()>, JoinHandle<()>)>,
    /// Whether the client has sent input, or its end, for the sandbox.
    has_input: bool,
}

/// A channel the client closed with input still queued: the task has until [`CLOSE_GRACE`] (or
/// the session's end) to deliver it, then is ended. The channel's place is free after that.
async fn finish_closed(
    ctl: Arc<Ctl>,
    sess: Arc<Sess>,
    ch: ChannelId,
    tx: mpsc::Sender<ToLeg>,
    end: oneshot::Sender<()>,
    mut task: JoinHandle<()>,
) {
    let delivered = async {
        let _ = tx.send(ToLeg::Close).await;
        let _ = (&mut task).await;
    };
    let done = tokio::select! {
        biased;
        () = sess.ended() => false,
        r = tokio::time::timeout(CLOSE_GRACE, delivered) => r.is_ok(),
    };
    if !done {
        drop(end);
        let _ = task.await;
    }
    ctl.free(ch, &sess);
}

struct Conn {
    shared: Arc<Shared>,
    ctl: Arc<Ctl>,
    peer: Option<IpAddr>,
    admission: Option<Admission>,
    attempts: usize,
    sess: Option<Arc<Sess>>,
    permit_pty: bool,
    handle: Option<russh::server::Handle>,
    chans: HashMap<ChannelId, Chan>,
}

/// The client's side of the socket, read ahead of russh by its own task: russh reads nothing
/// while a handler waits, and a close behind unread bytes never arrives. `ahead` holds all the
/// channel windows let a client send; one that sends more only fills it. Until the client has
/// signed in, no more than [`PRE_AUTH_READ`] is taken from it in total: the key exchange and
/// the sign-in attempts need far less, and anyone can open a connection.
fn read_ahead(
    stream: tokio::net::TcpStream,
    ctl: Arc<Ctl>,
    ahead: usize,
) -> (Join<DuplexStream, OwnedWriteHalf>, JoinSet<()>) {
    let (mut from, to_client) = stream.into_split();
    let (ours, mut into) = tokio::io::duplex(ahead);
    let mut pump = JoinSet::new();
    pump.spawn(async move {
        let mut signed_in = ctl.authed.subscribe();
        let mut chunk = vec![0; 8 * 1024];
        let mut taken = 0;
        loop {
            let mut room = chunk.len();
            if !*signed_in.borrow() {
                if taken >= PRE_AUTH_READ {
                    // The sender lives in `ctl`; a connection that ends first aborts this task.
                    let _ = signed_in.wait_for(|v| *v).await;
                    continue;
                }
                room = room.min(PRE_AUTH_READ - taken);
            }
            let n = match from.read(&mut chunk[..room]).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            taken += n;
            if into.write_all(&chunk[..n]).await.is_err() {
                break;
            }
        }
        // However the reading ends, the client is gone.
        ctl.left.send_replace(true);
    });
    (tokio::io::join(ours, to_client), pump)
}

fn refused_metric(kind: &'static str) {
    metrics::counter!("aurora_terminator_channel_refused_total", "kind" => kind).increment(1);
}

impl Conn {
    /// One counted refusal: the metric (reason never shown to the client), then the one
    /// hint-free failure. The seventh real attempt ends the connection.
    fn refuse(&mut self, r: Refusal) -> Result<Auth, ConnError> {
        self.attempts += 1;
        metrics::counter!("aurora_terminator_auth_failures_total", "reason" => r.label())
            .increment(1);
        Ok(Auth::reject())
    }

    fn check_attempts(&self) -> Result<(), ConnError> {
        if self.attempts >= SSH_AUTH_ATTEMPTS {
            return Err(ConnError::Policy);
        }
        Ok(())
    }

    fn sess_cfg_channels(&self) -> usize {
        self.shared.cfg().channels_per_session as usize
    }
}

impl Handler for Conn {
    type Error = ConnError;

    /// The `none` probe is answered (listing `publickey`) without counting.
    async fn auth_none(&mut self, _user: &str) -> Result<Auth, Self::Error> {
        Ok(Auth::reject())
    }

    async fn auth_password(&mut self, _user: &str, _password: &str) -> Result<Auth, Self::Error> {
        self.check_attempts()?;
        self.refuse(Refusal::NotCertificate)
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _user: &str,
        _submethods: &str,
        _response: Option<russh::server::Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        self.check_attempts()?;
        self.refuse(Refusal::NotCertificate)
    }

    /// The query phase (D-356): ssh-ed25519 only; the same answer for every holder.
    async fn auth_publickey_offered(
        &mut self,
        _user: &str,
        offer: russh::server::PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        if *offer.algorithm == Algorithm::Ed25519 {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    /// A verified plain key never authenticates.
    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        self.check_attempts()?;
        self.refuse(Refusal::NotCertificate)
    }

    /// The certificate law, then (only if it holds) the API's verdict.
    async fn auth_openssh_certificate(
        &mut self,
        user: &str,
        certificate: &Certificate,
    ) -> Result<Auth, Self::Error> {
        self.check_attempts()?;
        if !self.shared.is_healthy() {
            return self.refuse(Refusal::ApiError);
        }
        // SEC-147: the law answers the key id's agent; the typed name (the id or the handle) only
        // had to be one of the principals and is not used past this point.
        let agent = match cert::check(
            certificate,
            user,
            &self.shared.cas(),
            std::time::SystemTime::now(),
        ) {
            Ok(agent) => agent,
            Err(r) => return self.refuse(r),
        };
        let Ok(line) = certificate.to_openssh() else {
            return self.refuse(Refusal::KeyId);
        };
        let permit_pty = certificate.extensions().contains_key("permit-pty");
        let req = SessionOpenRequest {
            certificate: SecretString::new(line),
            username: agent.to_string(),
            client_address: self.peer.map(|p| p.to_string()),
        };
        match self.shared.plane.open_session(&req).await {
            Ok(crate::plane::Opened::Open(r)) => {
                let s = Sess::new(r.session_id);
                self.permit_pty = permit_pty;
                self.sess = Some(s.clone());
                let given_up = {
                    let closed = self.ctl.closed.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = self.ctl.session.set(s.clone());
                    self.shared.add_session(s.clone());
                    *closed
                };
                // The API answered after the connection was cut off: nobody else will finish it.
                if given_up {
                    s.request_close("client_disconnect");
                    self.shared.finish(&s, "client_disconnect").await;
                }
                Ok(Auth::Accept)
            }
            Ok(crate::plane::Opened::Refused(SessionRefusal::Limit)) => self.refuse(Refusal::Limit),
            Ok(crate::plane::Opened::Refused(_)) => self.refuse(Refusal::Denied),
            Err(_) => {
                metrics::counter!("aurora_terminator_connections_total", "outcome" => "api_error")
                    .increment(1);
                self.refuse(Refusal::ApiError)
            }
        }
    }

    async fn auth_succeeded(&mut self, session: &mut Session) -> Result<(), Self::Error> {
        // Authenticated: the connection leaves the pre-auth caps.
        self.admission = None;
        self.ctl.authed.send_replace(true);
        metrics::counter!("aurora_terminator_connections_total", "outcome" => "authenticated")
            .increment(1);
        let handle = session.handle();
        self.handle = Some(handle.clone());
        if let Some(sess) = self.sess.clone() {
            tokio::spawn(watch_session(
                self.shared.clone(),
                self.ctl.clone(),
                sess,
                handle,
            ));
        }
        Ok(())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let id = channel.id();
        // The channel's own message queue is not used (data arrives through the handler); drop
        // it so a full queue can never stall the connection.
        drop(channel);
        // Channels the server closed itself: russh never reports the client's answer.
        {
            let open = self.ctl.open.lock().unwrap_or_else(|e| e.into_inner());
            self.chans.retain(|id, _| open.contains(id));
        }
        // Counted from `open`: a closed channel has its place until its task has ended.
        let places = self
            .ctl
            .open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len();
        if self.sess.is_none() || places >= self.sess_cfg_channels() {
            refused_metric("other");
            reply.reject(ChannelOpenFailure::ResourceShortage).await;
            return Ok(());
        }
        self.chans.insert(
            id,
            Chan {
                pty: None,
                env: Vec::new(),
                started: false,
                tx: None,
                task: None,
                has_input: false,
            },
        );
        self.ctl
            .open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id);
        self.ctl.had_channel.store(true, Ordering::Release);
        if let Some(s) = &self.sess {
            s.stats.channels_open.fetch_add(1, Ordering::Relaxed);
        }
        reply.accept().await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        _channel: Channel<Msg>,
        _host: &str,
        _port: u32,
        _orig_host: &str,
        _orig_port: u32,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        refused_metric("direct-tcpip");
        reply
            .reject(ChannelOpenFailure::AdministrativelyProhibited)
            .await;
        Ok(())
    }

    async fn channel_open_direct_streamlocal(
        &mut self,
        _channel: Channel<Msg>,
        _path: &str,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        refused_metric("streamlocal");
        reply
            .reject(ChannelOpenFailure::AdministrativelyProhibited)
            .await;
        Ok(())
    }

    async fn channel_open_x11(
        &mut self,
        _channel: Channel<Msg>,
        _host: &str,
        _port: u32,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        refused_metric("x11");
        reply
            .reject(ChannelOpenFailure::AdministrativelyProhibited)
            .await;
        Ok(())
    }

    async fn channel_open_forwarded_tcpip(
        &mut self,
        _channel: Channel<Msg>,
        _host: &str,
        _port: u32,
        _orig_host: &str,
        _orig_port: u32,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        refused_metric("other");
        reply
            .reject(ChannelOpenFailure::AdministrativelyProhibited)
            .await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        cols: u32,
        rows: u32,
        _pix_w: u32,
        _pix_h: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        // RFC 4254 §6.2: a zero character dimension is "unspecified" — OpenSSH sends 0×0 when its stdin is not a
        // terminal (`ssh -tt host` fed by a pipe, a script). It gets the usual 80×24; anything above 1000 is refused.
        let (cols, rows) = (
            if cols == 0 { DEFAULT_COLS } else { cols },
            if rows == 0 { DEFAULT_ROWS } else { rows },
        );
        // An empty TERM is "unspecified" too (OpenSSH sends "" when TERM is unset: cron, CI, a script): the supervisor's
        // own default, the one it falls back to for a type it does not accept.
        let term = if term.is_empty() { DEFAULT_TERM } else { term };
        let ok = self.permit_pty
            && (1..=64).contains(&term.len())
            && term.bytes().all(|b| (0x20..=0x7e).contains(&b))
            && (1..=1000).contains(&cols)
            && (1..=1000).contains(&rows)
            && self
                .chans
                .get_mut(&channel)
                .filter(|c| !c.started && c.pty.is_none())
                .map(|c| c.pty = Some((term.to_owned(), cols as u16, rows as u16)))
                .is_some();
        if ok {
            session.channel_success(channel)?;
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }

    async fn env_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        value: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let allowed = (name == "LANG" || name.starts_with("LC_"))
            && name.len() <= 64
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && value.len() <= 256
            && !value.contains('\0');
        let ok = allowed
            && self
                .chans
                .get_mut(&channel)
                .filter(|c| !c.started && c.env.len() < SSH_ENV_VARS_MAX)
                .map(|c| c.env.push((name.to_owned(), value.to_owned())))
                .is_some();
        if ok {
            session.channel_success(channel)?;
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.begin(channel, ChannelMode::Shell, None, session)
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let cmd = std::str::from_utf8(data)
            .ok()
            .filter(|c| c.len() <= SSH_EXEC_COMMAND_MAX && !c.contains('\0'))
            .map(str::to_owned);
        if cmd.is_none() {
            session.channel_failure(channel)?;
            return Ok(());
        }
        self.begin(channel, ChannelMode::Exec, cmd, session)
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name != "sftp" {
            refused_metric("subsystem");
            session.channel_failure(channel)?;
            return Ok(());
        }
        self.begin(channel, ChannelMode::Sftp, None, session)
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        cols: u32,
        rows: u32,
        _pix_w: u32,
        _pix_h: u32,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(c) = self.chans.get(&channel)
            && c.pty.is_some()
            && (1..=1000).contains(&cols)
            && (1..=1000).contains(&rows)
            && let Some(tx) = &c.tx
        {
            let _ = tx.try_send(ToLeg::Resize(cols as u16, rows as u16));
        }
        Ok(())
    }

    async fn x11_request(
        &mut self,
        channel: ChannelId,
        _single: bool,
        _proto: &str,
        _cookie: &str,
        _screen: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        refused_metric("x11");
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn agent_request(
        &mut self,
        _channel: ChannelId,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        refused_metric("auth-agent");
        Ok(false)
    }

    async fn tcpip_forward(
        &mut self,
        _address: &str,
        _port: &mut u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        refused_metric("tcpip-forward");
        Ok(false)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        _address: &str,
        _port: u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        refused_metric("tcpip-forward");
        Ok(false)
    }

    async fn streamlocal_forward(
        &mut self,
        _path: &str,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        refused_metric("streamlocal");
        Ok(false)
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(tx) = self.input_of(channel) {
            // Awaiting here is the backpressure: a leg that is not draining stalls this
            // connection's reads, and the client's window with it.
            self.queue(&tx, ToLeg::Data(Bytes::copy_from_slice(data)))
                .await;
        }
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(tx) = self.input_of(channel) {
            self.queue(&tx, ToLeg::Eof).await;
        }
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let chan = self.chans.remove(&channel);
        let Some(sess) = self.sess.clone() else {
            return Ok(());
        };
        if let Some(Chan {
            tx: Some(tx),
            task: Some((end, task)),
            has_input,
            ..
        }) = chan
        {
            if has_input {
                // Not waited for here: russh serves nothing else meanwhile.
                tokio::spawn(finish_closed(
                    self.ctl.clone(),
                    sess,
                    channel,
                    tx,
                    end,
                    task,
                ));
                return Ok(());
            }
            // Nothing is on its way to the sandbox: the task ends where it is, at once.
            drop(end);
            let _ = task.await;
        }
        self.ctl.free(channel, &sess);
        Ok(())
    }
}

impl Conn {
    /// The queue for a started channel's input, noted as having some.
    fn input_of(&mut self, channel: ChannelId) -> Option<mpsc::Sender<ToLeg>> {
        let c = self.chans.get_mut(&channel)?;
        let tx = c.tx.clone()?;
        c.has_input = true;
        Some(tx)
    }

    /// Queues input for a channel's leg, waiting for room until the session is to end: russh
    /// serves nothing else of the connection while a handler waits, so a client that leaves
    /// meanwhile is looked for here.
    async fn queue(&self, tx: &mpsc::Sender<ToLeg>, msg: ToLeg) {
        let Some(sess) = &self.sess else {
            return;
        };
        let Err(TrySendError::Full(msg)) = tx.try_send(msg) else {
            return;
        };
        tokio::select! {
            biased;
            () = sess.ended() => {}
            _ = tx.send(msg) => {}
            () = self.ctl.client_left() => {
                sess.request_close("client_disconnect");
                self.ctl.over.send_replace(true);
            }
        }
    }

    /// A `shell`, `exec` or `subsystem sftp` request: the leg is opened by a task (the reply
    /// follows through the session handle), so a waking sandbox never blocks the connection.
    fn begin(
        &mut self,
        channel: ChannelId,
        mode: ChannelMode,
        command: Option<String>,
        session: &mut Session,
    ) -> Result<(), ConnError> {
        let (Some(sess), Some(handle)) = (self.sess.clone(), self.handle.clone()) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        let Some(c) = self.chans.get_mut(&channel).filter(|c| !c.started) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        if mode == ChannelMode::Sftp && c.pty.is_some() {
            session.channel_failure(channel)?;
            return Ok(());
        }
        // Nothing new starts once the service is stopping (a gone sender is a stop too).
        let stop = &self.shared.stop;
        if *stop.borrow() || stop.has_changed().is_err() {
            session.channel_failure(channel)?;
            if self.ctl.first_goodbye(channel) {
                session.extended_data(channel, 1, notice_line(RESTARTING))?;
                session.exit_status_request(channel, 255)?;
                session.eof(channel)?;
                session.close(channel)?;
            }
            return Ok(());
        }
        if sess.is_over() {
            session.channel_failure(channel)?;
            return Ok(());
        }
        c.started = true;
        let (tx, rx) = mpsc::channel(CHAN_QUEUE);
        c.tx = Some(tx);
        let open = LegOpen {
            mode,
            command,
            tty: c.pty.clone(),
            env: c.env.clone(),
        };
        let (end, ended) = oneshot::channel();
        let task = tokio::spawn(run_channel(
            self.shared.clone(),
            self.ctl.clone(),
            sess,
            handle,
            channel,
            open,
            rx,
            ended,
        ));
        c.task = Some((end, task));
        Ok(())
    }
}

/// The signal name → the SSH `exit-signal` name.
fn sig_of(name: &str) -> Sig {
    match name {
        "ABRT" => Sig::ABRT,
        "ALRM" => Sig::ALRM,
        "FPE" => Sig::FPE,
        "HUP" => Sig::HUP,
        "ILL" => Sig::ILL,
        "INT" => Sig::INT,
        "KILL" => Sig::KILL,
        "PIPE" => Sig::PIPE,
        "QUIT" => Sig::QUIT,
        "SEGV" => Sig::SEGV,
        "TERM" => Sig::TERM,
        "USR1" => Sig::USR1,
        other => Sig::Custom(other.to_owned()),
    }
}

/// One accepted channel: the API's grant (waiting for a waking sandbox), the leg to the runner,
/// the bytes, the exit status. A failure before the leg is up is a one-line notice on stderr and
/// a failed request; a leg that ends without an exit status is `relay_error` (`exit-status` 255
/// and a notice). Once the session is to end, or the client has closed the channel, nothing of
/// it starts or goes on: the leg is closed and no more input reaches the sandbox.
#[allow(clippy::too_many_arguments)]
async fn run_channel(
    shared: Arc<Shared>,
    ctl: Arc<Ctl>,
    sess: Arc<Sess>,
    handle: russh::server::Handle,
    ch: ChannelId,
    open: LegOpen,
    rx: mpsc::Receiver<ToLeg>,
    mut ended: oneshot::Receiver<()>,
) {
    let mut leg = None;
    // Leaving the select drops `rx`, which releases a sender waiting on the queue.
    let outcome = tokio::select! {
        biased;
        _ = &mut ended => None,
        () = sess.ended() => None,
        o = serve_channel(&shared, &sess, &handle, ch, &open, rx, &mut leg) => Some(o),
    };
    // An abandoned leg takes its close frame on its own time.
    if let Some(mut ws) = leg {
        tokio::spawn(async move {
            let _ = tokio::time::timeout(LEG_CLOSE_WAIT, ws.close(None)).await;
        });
    }
    match outcome {
        Some(Outcome::Closed) => ctl.free(ch, &sess),
        Some(Outcome::SessionClosed) => {
            // This refusal is the channel's goodbye. The session ends first, so that no other
            // channel takes more input while it waits to be sent.
            let first = ctl.first_goodbye(ch);
            sess.request_close("session_closed");
            if first {
                let send = refuse(&handle, ch, "this session is no longer open");
                tokio::select! {
                    _ = &mut ended => {}
                    _ = tokio::time::timeout(shared.settings.notice_wait, send) => {}
                }
            }
            ctl.free(ch, &sess);
        }
        // The channel stays for `watch_session`'s goodbye, or for the client's close.
        Some(Outcome::ClientClosed) | None => {}
    }
}

/// How a channel's own work finished.
enum Outcome {
    /// The server has closed the channel.
    Closed,
    ClientClosed,
    /// The API says the session is closed; nothing has been sent yet.
    SessionClosed,
}

/// The one-line refusal of a channel that gets no leg.
async fn refuse(handle: &russh::server::Handle, ch: ChannelId, why: &str) {
    let line = Bytes::from(format!("aurora: {why}\r\n"));
    let _ = handle.extended_data(ch, 1, line).await;
    let _ = handle.channel_failure(ch).await;
    let _ = handle.close(ch).await;
}

/// Opens the leg (kept in `leg` while it is in use) and relays until the channel is over.
async fn serve_channel(
    shared: &Shared,
    sess: &Sess,
    handle: &russh::server::Handle,
    ch: ChannelId,
    open: &LegOpen,
    rx: mpsc::Receiver<ToLeg>,
    leg: &mut Option<leg::Ws>,
) -> Outcome {
    let ws = match open_leg(shared, sess, open).await {
        Ok(ws) => leg.insert(ws),
        Err(NoLeg::SessionClosed) => return Outcome::SessionClosed,
        Err(NoLeg::Refused(why)) => {
            refuse(handle, ch, why).await;
            return Outcome::Closed;
        }
    };
    sess.stats.count_mode(open.mode);
    let _ = handle.channel_success(ch).await;
    // The channel's bytes count towards the session: the sink shares its stats.
    let sink = ChannelSink {
        handle: handle.clone(),
        channel: ch,
        stats: sess.stats.clone(),
    };
    let end = leg::bridge(ws, rx, sink).await;
    *leg = None;
    match end {
        LegEnd::Exit { status, signal } => {
            if let Some(sig) = signal {
                let _ = handle
                    .exit_signal_request(ch, sig_of(&sig), false, String::new(), String::new())
                    .await;
            } else {
                let _ = handle
                    .exit_status_request(ch, status.unwrap_or(255).max(0) as u32)
                    .await;
            }
        }
        LegEnd::RelayError => {
            let _ = handle
                .extended_data(
                    ch,
                    1,
                    Bytes::from_static(b"aurora: the connection to the sandbox was lost\r\n"),
                )
                .await;
            let _ = handle.exit_status_request(ch, 255).await;
        }
        LegEnd::ClientClosed => return Outcome::ClientClosed,
    }
    let _ = handle.eof(ch).await;
    let _ = handle.close(ch).await;
    Outcome::Closed
}

/// Why a channel got no leg.
enum NoLeg {
    SessionClosed,
    Refused(&'static str),
}

/// The API's grant (waiting for a waking sandbox), then the leg to the runner.
async fn open_leg(shared: &Shared, sess: &Sess, open: &LegOpen) -> Result<leg::Ws, NoLeg> {
    use crate::plane::Granted;
    let deadline =
        tokio::time::Instant::now() + Duration::from_secs(u64::from(shared.cfg().wake_wait_secs));
    let grant = loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let wait = left.as_secs().min(SSH_CHANNEL_POLL_MAX.as_secs()).max(1) as u32;
        match shared.plane.channel(sess.id, open.mode, wait).await {
            Ok(Granted::Grant(g)) => break g,
            Ok(Granted::NotRunning { retry_after_secs }) => {
                if left.is_zero() {
                    return Err(NoLeg::Refused("the sandbox did not start in time"));
                }
                tokio::time::sleep(Duration::from_secs(u64::from(retry_after_secs)).min(left))
                    .await;
            }
            Ok(Granted::SessionClosed) => return Err(NoLeg::SessionClosed),
            Ok(Granted::ChannelLimit) => return Err(NoLeg::Refused("too many open channels")),
            Ok(Granted::WakeLimited) => {
                return Err(NoLeg::Refused(
                    "the sandbox cannot be woken right now; try again later",
                ));
            }
            Err(_) => return Err(NoLeg::Refused("the service is unavailable; try again")),
        }
    };
    leg::connect(&grant.runner_endpoint, grant.grant.expose(), open)
        .await
        .map_err(|_| NoLeg::Refused("could not open a channel to the sandbox"))
}

/// Idle, lifetime, revocation and shutdown for one authenticated connection: when one fires the
/// open channels get a one-line notice on stderr, `exit-status` 255, EOF and CLOSE; the client
/// gets up to `notice_wait` to take them and close (so OpenSSH prints the notice), then
/// `DISCONNECT`. The socket is closed `end_limit` after the reason is known, whatever is queued.
async fn watch_session(
    shared: Arc<Shared>,
    ctl: Arc<Ctl>,
    sess: Arc<Sess>,
    handle: russh::server::Handle,
) {
    let mut stop = shared.stop.clone();
    let (idle, life) = (shared.idle_limit(), shared.lifetime_limit());
    let reason: String = loop {
        let life_left = life.saturating_sub(sess.opened.elapsed());
        let idle_left = idle.saturating_sub(sess.idle_for());
        if life_left.is_zero() {
            break "lifetime".to_owned();
        }
        if idle_left.is_zero() {
            break "idle".to_owned();
        }
        let wait = life_left
            .min(idle_left)
            .min(Duration::from_millis(500))
            .max(Duration::from_millis(5));
        tokio::select! {
            () = sess.ended() => {
                if let Some(r) = sess.close_tx.borrow().clone() { break r; }
            }
            // An error means the sender is gone, which is a stop too.
            _ = stop.wait_for(|v| *v) => break "terminator_shutdown".to_owned(),
            () = tokio::time::sleep(wait) => {}
        }
    };
    sess.request_close(&reason);
    ctl.over.send_replace(true);
    // Nobody is there to read a notice.
    if reason == "client_disconnect" {
        return;
    }
    let notice = match reason.split(':').next().unwrap_or("") {
        "idle" => "disconnected: no activity",
        "lifetime" => "disconnected: maximum session time reached",
        "terminator_shutdown" => RESTARTING,
        "lease_expired" => "disconnected: the SSH service lost contact with the platform",
        "revoked" => "disconnected: access to this agent was revoked or the session was ended",
        _ => "disconnected",
    };
    let no_channel = || {
        ctl.open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    };
    // One limit over the whole goodbye: each of these waits while the client takes no output.
    let goodbye = async {
        // A client that signed in while the service was stopping has not opened its first
        // channel yet: wait for it, so that the notice has somewhere to go.
        if reason == "terminator_shutdown" && sess.opened.elapsed() < shared.settings.notice_wait {
            while !ctl.had_channel.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
        let channels: Vec<ChannelId> = ctl
            .open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect();
        for ch in channels {
            if !ctl.first_goodbye(ch) {
                continue;
            }
            let _ = handle.extended_data(ch, 1, notice_line(notice)).await;
            let _ = handle.exit_status_request(ch, 255).await;
            let _ = handle.eof(ch).await;
            let _ = handle.close(ch).await;
        }
        while !no_channel() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    let _ = tokio::time::timeout(shared.settings.notice_wait, goodbye).await;
    disconnect(&shared.settings, &handle).await;
}

/// Sends the disconnect, in what is left of the end's time after the goodbye.
async fn disconnect(settings: &Settings, handle: &russh::server::Handle) {
    let left = settings.end_limit().saturating_sub(settings.notice_wait);
    let _ = tokio::time::timeout(
        left,
        handle.disconnect(Disconnect::ByApplication, String::new(), String::new()),
    )
    .await;
}

/// A goodbye as the client's terminal shows it.
fn notice_line(notice: &str) -> Bytes {
    Bytes::from(format!("aurora: {notice}\r\n"))
}

/// Accept loop: pre-auth admission (a refused socket is closed without a message), one task per
/// connection, graceful shutdown (every session closed with `terminator_shutdown` and given a
/// moment to say goodbye).
pub async fn serve(
    listener: TcpListener,
    shared: Arc<Shared>,
    host_key: PrivateKey,
    mut stop: watch::Receiver<bool>,
) {
    let cfg = Arc::new(ssh_config(host_key, &shared.settings));
    // Every connection, signed in or not: a shutdown waits for all of them.
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            // The guard `wait_for` returns must not live into the other arms.
            () = async { let _ = stop.wait_for(|v| *v).await; } => break,
            Some(_) = connections.join_next() => {}
            acc = listener.accept() => {
                let (stream, peer) = match acc {
                    Ok(a) => a,
                    Err(e) => {
                        tracing::warn!(error = %e, "SSH accept failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let adm = match shared.pre.admit(peer.ip()) {
                    Ok(a) => a,
                    Err(why) => {
                        let outcome = match why {
                            Refused::Preauth => "preauth_limited",
                            Refused::Rate => "rate_limited",
                        };
                        metrics::counter!("aurora_terminator_connections_total", "outcome" => outcome)
                            .increment(1);
                        drop(stream);
                        continue;
                    }
                };
                let _ = stream.set_nodelay(true);
                if let Err(e) = set_tcp_keepalive(&stream) {
                    tracing::warn!(error = %e, "could not set TCP keepalive on an SSH connection");
                }
                connections.spawn(connection(shared.clone(), cfg.clone(), stream, peer, adm));
            }
        }
    }
    // New clients are refused from here on.
    drop(listener);
    // Shutdown: every session ends with a notice; wait for the connections (bounded).
    for s in shared
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
    {
        s.request_close("terminator_shutdown");
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while connections.join_next().await.is_some() {}
    })
    .await;
}

async fn connection(
    shared: Arc<Shared>,
    cfg: Arc<Config>,
    stream: tokio::net::TcpStream,
    peer: SocketAddr,
    admission: Admission,
) {
    let ctl = Arc::new(Ctl {
        authed: watch::Sender::new(false),
        session: OnceLock::new(),
        open: Mutex::new(HashSet::new()),
        told: Mutex::new(HashSet::new()),
        over: watch::Sender::new(false),
        had_channel: AtomicBool::new(false),
        closed: Mutex::new(false),
        left: watch::Sender::new(false),
    });
    // Every channel's window, and as much again for the packets' own bytes.
    let ahead = 2 * WINDOW as usize * shared.cfg().channels_per_session.max(1) as usize;
    let (stream, _pump) = read_ahead(stream, ctl.clone(), ahead);
    let handler = Conn {
        shared: shared.clone(),
        ctl: ctl.clone(),
        peer: Some(peer.ip()),
        admission: Some(admission),
        attempts: 0,
        sess: None,
        permit_pty: false,
        handle: None,
        chans: HashMap::new(),
    };
    // `SSH_AUTH_TIMEOUT` runs from accept, so it also covers a client that never sends its
    // identification string (`run_stream` waits for it).
    let auth_timer = tokio::time::sleep(shared.settings.auth_timeout);
    tokio::pin!(auth_timer);
    let timeout = || {
        metrics::counter!("aurora_terminator_connections_total", "outcome" => "auth_timeout")
            .increment(1);
    };
    let limit = shared.settings.end_limit();
    let started = tokio::select! {
        r = russh::server::run_stream(
            cfg,
            ClientActivity::new(stream, ctl.clone(), limit),
            handler,
        ) => r,
        () = &mut auth_timer => {
            timeout();
            return;
        }
    };
    let Ok(rs) = started else {
        return;
    };
    let handle = rs.handle();
    tokio::pin!(rs);
    // russh is not waited for longer than the end's limit (its socket is cut at the same time),
    // so that the session is always reported and its place freed.
    let cut_off = async {
        ctl.ending().await;
        tokio::time::sleep(limit).await;
    };
    tokio::pin!(cut_off);
    let mut signing_in = true;
    let mut timed_out = false;
    loop {
        tokio::select! {
            _ = &mut rs => break,
            () = &mut cut_off => break,
            () = &mut auth_timer, if signing_in => {
                signing_in = false;
                if !*ctl.authed.borrow() {
                    timed_out = true;
                    timeout();
                    ctl.over.send_replace(true);
                    disconnect(&shared.settings, &handle).await;
                }
            }
        }
    }
    // From here on a sign-in still under way finishes its own session.
    let session = {
        let mut closed = ctl.closed.lock().unwrap_or_else(|e| e.into_inner());
        *closed = true;
        ctl.session.get()
    };
    match session {
        Some(sess) => {
            // Ends what still runs for the session: the legs and the watcher.
            sess.request_close("client_disconnect");
            let reason = sess
                .close_tx
                .borrow()
                .clone()
                .unwrap_or_else(|| "client_disconnect".to_owned());
            shared.finish(sess, &reason).await;
        }
        None if !timed_out => {
            metrics::counter!("aurora_terminator_connections_total", "outcome" => "auth_failed")
                .increment(1);
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (D-434) A dead peer is found in about a minute, not the kernel's two hours.
    #[tokio::test]
    async fn tcp_keepalive_is_set_with_explicit_timings() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let c = tokio::net::TcpStream::connect(l.local_addr().unwrap())
            .await
            .unwrap();
        let (s, _) = l.accept().await.unwrap();
        set_tcp_keepalive(&s).unwrap();
        let sock = socket2::SockRef::from(&s);
        assert!(sock.keepalive().unwrap());
        assert_eq!(sock.tcp_keepalive_time().unwrap(), TCP_KEEPALIVE_IDLE);
        assert_eq!(
            sock.tcp_keepalive_interval().unwrap(),
            TCP_KEEPALIVE_INTERVAL
        );
        assert_eq!(sock.tcp_keepalive_retries().unwrap(), TCP_KEEPALIVE_PROBES);
        drop(c);
    }

    /// Only reads restart the clock, and at most once a second.
    #[test]
    fn client_traffic_touches_once_per_second() {
        let st = crate::state::Stats::default();
        assert_eq!(st.last_activity.load(Ordering::Relaxed), 0);
        st.touch_client();
        let t = st.last_activity.load(Ordering::Relaxed);
        assert!(t > 0);
        st.touch_client();
        assert!(st.last_activity.load(Ordering::Relaxed) >= t);
        assert_eq!(st.bytes_in.load(Ordering::Relaxed), 0, "no byte is counted");
    }
}
