//! (P6-MIX-2, `docs/12 §Model router`, C-1212, SEC-182) The per-conversation model router: a
//! loopback HTTP/1.1 listener the harness takes for its model endpoint. It reads each request's
//! `model`, names the key that serves it, and sends the request on **through the conversation's own
//! proxy port**, where the turn's credential is added and every gateway check applies.
//!
//! It holds no credential, retries nothing, follows no redirect, and logs no body, header value or
//! model id. Nothing it says to a harness names it (D-528(p)). Where the harness was told it talks
//! to Anthropic's API, a key of another provider gets the request without what only that API takes
//! ([`first_party`], D-528(r)). A key whose endpoint speaks another format than the harness is sent
//! the request in that format, and its answer comes back in the harness's ([`translate`], C-1214).

pub mod body;
mod first_party;
mod shown;
pub mod sse;
mod table;
pub mod translate;

use std::collections::HashSet;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use aurora_core::limits::MODEL_ROUTER_BODY_MAX;
use futures::{Stream, StreamExt as _};
use http_body_util::{BodyExt as _, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Body as _, Bytes, Frame, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::{JoinHandle, JoinSet};
use uuid::Uuid;

pub use shown::Shown;
pub use table::{
    Render, Selected, Table, TableError, Target, direct_choice, harness_choice, translated_default,
};
use translate::{Ask, Translation, Untranslatable};

/// The header that names the key of a model request (`06` step 6).
const CONNECTION_HEADER: &str = "x-aurora-connection-id";
/// The only time limit: a model may think for as long as it likes.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How many request bodies one router holds at once: each is read whole, up to
/// `MODEL_ROUTER_BODY_MAX`. The next request waits, unread, until one has been answered.
const BODIES_AT_ONCE: usize = 16;
/// (C-1214) How many translated answers one router reads at once: each is held and parsed here (a
/// whole one up to `MODEL_ROUTER_BODY_MAX`; a stream, its unfinished line and event, and what the
/// translation keeps of the answer so far). The next waits, its answer unread. Apart from
/// [`BODIES_AT_ONCE`], so that long translated streams hold back no other key's requests.
const TRANSLATED_ANSWERS_AT_ONCE: usize = 16;
const REQUESTS_METRIC: &str = "aurora_supervisor_model_router_requests_total";

/// What every session's router is started with.
#[derive(Debug, Clone, Default)]
pub struct RouterSettings {
    /// The port on 127.0.0.1; 0 (always, outside the tests) takes any free one. The address itself
    /// is not configurable.
    pub port: u16,
    /// The boot CA (`/run/aurora/ca.pem`), under which the gateway presents itself.
    pub ca_pem: String,
    /// The supervisor's failure tests only; `None` in the sandbox.
    pub faults: Option<Arc<Faults>>,
}

/// Fault injection: each makes the real step fail, the first two once.
#[derive(Debug, Default)]
pub struct Faults {
    /// The next start finds its port taken.
    pub bind: AtomicBool,
    /// The next start cannot build its client (its CA holds no certificate).
    pub client: AtomicBool,
    /// Notifying it ends the running listener.
    pub stop: Notify,
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("cannot listen on loopback: {0}")]
    Bind(#[from] std::io::Error),
    #[error("cannot build the upstream client: {0}")]
    Client(String),
}

struct Shared {
    table: RwLock<Arc<Table>>,
    client: reqwest::Client,
    /// One place for each request body in flight ([`BODIES_AT_ONCE`]).
    bodies: Semaphore,
    /// One place for each translated answer ([`TRANSLATED_ANSWERS_AT_ONCE`]).
    translated_answers: Arc<Semaphore>,
}

/// A running router. Dropping it closes the listener and every connection.
pub struct ModelRouter {
    pub addr: SocketAddr,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
    down: watch::Receiver<bool>,
}

impl Drop for ModelRouter {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Says the router is gone however its task ends, a panic included.
struct Down(watch::Sender<bool>);

impl Drop for Down {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

/// The one client of a router: through the session's proxy only, trusting the boot CA as well.
/// No connection is kept: a `CONNECT` is authorised with the credential of the moment it is made, so
/// a kept tunnel would carry one turn's credential into the next.
fn client(proxy_url: &str, ca_pem: &str) -> Result<reqwest::Client, StartError> {
    let err = |e: reqwest::Error| StartError::Client(e.to_string());
    let ca = reqwest::Certificate::from_pem_bundle(ca_pem.as_bytes()).map_err(err)?;
    if ca.is_empty() {
        return Err(StartError::Client(
            "the boot CA holds no certificate".into(),
        ));
    }
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(proxy_url).map_err(err)?)
        .tls_certs_merge(ca)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .pool_max_idle_per_host(0)
        .http1_only()
        .referer(false)
        .build()
        .map_err(err)
}

impl ModelRouter {
    /// Listens on `127.0.0.1` and forwards through `proxy_url`, the session's proxy port.
    pub async fn start(
        settings: &RouterSettings,
        proxy_url: &str,
        table: Table,
    ) -> Result<Self, StartError> {
        let faults = settings.faults.clone();
        let once = |flag: fn(&Faults) -> &AtomicBool| {
            faults
                .as_deref()
                .is_some_and(|f| flag(f).swap(false, Ordering::SeqCst))
        };
        let ca = if once(|f| &f.client) {
            ""
        } else {
            &settings.ca_pem
        };
        let shared = Arc::new(Shared {
            table: RwLock::new(Arc::new(table)),
            client: client(proxy_url, ca)?,
            bodies: Semaphore::new(BODIES_AT_ONCE),
            translated_answers: Arc::new(Semaphore::new(TRANSLATED_ANSWERS_AT_ONCE)),
        });
        // A port that is certainly taken stands in for a bind that fails.
        let _taken;
        let port = if once(|f| &f.bind) {
            _taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            _taken.local_addr()?.port()
        } else {
            settings.port
        };
        let bind = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = TcpListener::bind(bind).await?;
        let addr = listener.local_addr()?;
        let (tx, down) = watch::channel(false);
        let said = Down(tx);
        let serving = shared.clone();
        let task = tokio::spawn(async move {
            // Declared first, so dropped last: by then nothing listens.
            let _said = said;
            let listener = listener;
            let mut connections = JoinSet::new();
            let stopped = async {
                match &faults {
                    Some(f) => f.stop.notified().await,
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(stopped);
            loop {
                tokio::select! {
                    () = &mut stopped => break,
                    Some(_) = connections.join_next() => {}
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            connections.spawn(serve(stream, serving.clone()));
                        }
                        // Out of descriptors, or a connection that was gone already.
                        Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                    },
                }
            }
            drop(listener);
            connections.shutdown().await;
        });
        Ok(Self {
            addr,
            shared,
            task,
            down,
        })
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The table of the turn about to run.
    pub fn set_table(&self, table: Table) {
        *self.shared.table.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(table);
    }

    /// Turns `true` when the router no longer serves.
    pub fn down(&self) -> watch::Receiver<bool> {
        self.down.clone()
    }

    pub fn is_down(&self) -> bool {
        *self.down.borrow() || self.task.is_finished()
    }
}

async fn serve(stream: tokio::net::TcpStream, shared: Arc<Shared>) {
    let _ = stream.set_nodelay(true);
    let service = hyper::service::service_fn(move |request| {
        let shared = shared.clone();
        async move { Ok::<_, Infallible>(shared.handle(request).await) }
    });
    // The error of a broken connection can quote what was being read: it is not logged.
    let _ = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

type Answer = Response<UnsyncBoxBody<Bytes, std::io::Error>>;

#[derive(Debug, Clone, Copy)]
enum Refusal {
    TooLarge,
    Invalid,
    Unreachable,
    /// (C-1214) Something a translated key's endpoint has no equivalent of.
    NotFound,
    /// (C-1214) An answer that cannot be carried over to the harness's format.
    Unreadable,
}

impl Refusal {
    fn parts(self) -> (StatusCode, &'static str, &'static str) {
        match self {
            Self::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "request_too_large",
                "The request is too large for the AI service.",
            ),
            Self::Invalid => (
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "The request to the AI service isn't valid.",
            ),
            Self::Unreachable => (
                StatusCode::BAD_GATEWAY,
                "upstream_unreachable",
                "The AI service couldn't be reached.",
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found_error",
                "The AI service has no such function for this model.",
            ),
            Self::Unreadable => (
                StatusCode::BAD_GATEWAY,
                "upstream_unreachable",
                "The AI service's answer couldn't be read.",
            ),
        }
    }
}

fn full(bytes: Bytes) -> UnsyncBoxBody<Bytes, std::io::Error> {
    Full::new(bytes).map_err(|e| match e {}).boxed_unsync()
}

/// The router's own refusal, in the error shape of the harness's dialect.
fn refusal(dialect: &str, why: Refusal) -> Answer {
    let (status, code, message) = why.parts();
    let body = if dialect.starts_with("anthropic") {
        serde_json::json!({"type": "error", "error": {"type": code, "message": message}})
    } else {
        serde_json::json!({"error": {"type": code, "code": code, "message": message}})
    };
    let mut answer = Response::new(full(Bytes::from(body.to_string())));
    *answer.status_mut() = status;
    answer.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    answer
}

/// The path and query of an origin-form request target that stays below whatever it is appended to.
fn origin_form(method: &Method, uri: &hyper::Uri) -> Option<String> {
    if method == Method::CONNECT || uri.scheme().is_some() || uri.authority().is_some() {
        return None;
    }
    let path = uri.path();
    if !path.starts_with('/') || path.starts_with("//") || path.contains('\\') {
        return None;
    }
    // As the far end may read it: encoded dots and separators included.
    let decoded = path
        .to_ascii_lowercase()
        .replace("%2e", ".")
        .replace("%2f", "/")
        .replace("%5c", "/");
    if decoded.split('/').any(|segment| segment == "..") {
        return None;
    }
    Some(uri.path_and_query()?.as_str().to_owned())
}

/// `base` with `path_and_query` appended: never a URL parsed from the request, and still on the
/// base's origin and below its path.
fn join(base: &str, path_and_query: &str) -> Option<reqwest::Url> {
    let base_url = reqwest::Url::parse(base).ok()?;
    let url = reqwest::Url::parse(&format!("{base}{path_and_query}")).ok()?;
    let below = base_url.path().trim_end_matches('/');
    (url.origin() == base_url.origin() && url.path().starts_with(below)).then_some(url)
}

/// The whole body, up to the bound. Past it the rest is read and thrown away (as far again), so the
/// refusal reaches a client that is still sending.
async fn read_body(mut body: Incoming) -> Result<Vec<u8>, Refusal> {
    let declared = body.size_hint().lower();
    let mut out = Vec::with_capacity(usize::try_from(declared.min(1 << 20)).unwrap_or(0));
    let mut total = 0usize;
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame.map_err(|_| Refusal::Invalid)?.into_data() else {
            continue;
        };
        total = total.saturating_add(data.len());
        if total <= MODEL_ROUTER_BODY_MAX {
            out.extend_from_slice(&data);
        } else {
            out = Vec::new();
            if total > 2 * MODEL_ROUTER_BODY_MAX {
                break;
            }
        }
    }
    if total > MODEL_ROUTER_BODY_MAX {
        return Err(Refusal::TooLarge);
    }
    Ok(out)
}

/// Headers of one hop, which neither direction passes on.
fn hop_by_hop(name: &HeaderName, named_by_connection: &HashSet<String>) -> bool {
    let n = name.as_str();
    matches!(
        n,
        "connection" | "keep-alive" | "te" | "trailer" | "transfer-encoding" | "upgrade"
    ) || n.starts_with("proxy-")
        || named_by_connection.contains(n)
}

fn named_by_connection(headers: &HeaderMap) -> HashSet<String> {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|v| v.trim().to_ascii_lowercase())
        .collect()
}

/// The request's headers as the AI service is to see them, with the key named by the router: whatever
/// the client said about Aurora is dropped.
fn forward_headers(from: &HeaderMap, key: Uuid, edits_response: bool) -> HeaderMap {
    let named = named_by_connection(from);
    let mut out = HeaderMap::with_capacity(from.len() + 1);
    for (name, value) in from {
        let ours = name.as_str().starts_with("x-aurora-");
        // `host` and `content-length` are the client's to write for what it sends; a response that
        // is to be edited is asked for unencoded.
        let rewritten = name == header::HOST
            || name == header::CONTENT_LENGTH
            || name == header::EXPECT
            || (edits_response && name == header::ACCEPT_ENCODING);
        if !(ours || rewritten || hop_by_hop(name, &named)) {
            out.append(name, value.clone());
        }
    }
    name_key(&mut out, key);
    out
}

/// The header that names the key.
fn name_key(headers: &mut HeaderMap, key: Uuid) {
    if let Ok(v) = HeaderValue::from_str(&key.to_string()) {
        headers.insert(HeaderName::from_static(CONNECTION_HEADER), v);
    }
}

fn streamed(
    chunks: impl Stream<Item = std::io::Result<Bytes>> + Send + 'static,
) -> UnsyncBoxBody<Bytes, std::io::Error> {
    StreamBody::new(chunks.map(|c| c.map(Frame::data))).boxed_unsync()
}

fn upstream_chunks(
    response: reqwest::Response,
) -> impl Stream<Item = std::io::Result<Bytes>> + Send + Unpin + 'static {
    Box::pin(response.bytes_stream().map(|c| c.map_err(|_| broke_off())))
}

fn broke_off() -> std::io::Error {
    std::io::Error::other("the AI service's answer broke off")
}

/// (C-1214) The endpoint's event stream in the harness's format, event by event as it arrives. A
/// stream that breaks, or ends without saying it was done, breaks the harness's too.
fn translated_events(
    chunks: impl Stream<Item = std::io::Result<Bytes>> + Send + Unpin + 'static,
    stream: translate::Stream,
) -> impl Stream<Item = std::io::Result<Bytes>> + Send + Unpin + 'static {
    enum Next<C> {
        Read(C, Box<translate::Stream>),
        Break,
        End,
    }
    let state = Next::Read(chunks, Box::new(stream));
    Box::pin(
        futures::stream::unfold(state, |state| async move {
            let (mut chunks, mut stream) = match state {
                Next::Read(chunks, stream) => (chunks, stream),
                Next::Break => return Some((Err(broke_off()), Next::End)),
                Next::End => return None,
            };
            let (out, broken, last) = match chunks.next().await {
                Some(Ok(chunk)) => {
                    let (out, broken) = stream.push(&chunk);
                    (out, broken, stream.is_over())
                }
                Some(Err(e)) => return Some((Err(e), Next::End)),
                None => {
                    let (out, broken) = stream.finish();
                    (out, broken, true)
                }
            };
            let next = match broken {
                // What was translated goes out first.
                Some(translate::Broken) => Next::Break,
                // Dropping the endpoint's stream cancels it.
                None if last => Next::End,
                None => Next::Read(chunks, stream),
            };
            Some((Ok(Bytes::from(out)), next))
        })
        .filter(|c| std::future::ready(!c.as_ref().is_ok_and(Bytes::is_empty))),
    )
}

/// Up to `max` bytes of an answer, and whether that is the whole of it.
async fn read_up_to(
    chunks: &mut (impl Stream<Item = std::io::Result<Bytes>> + Unpin),
    max: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut read = Vec::new();
    while let Some(chunk) = chunks.next().await {
        read.extend_from_slice(&chunk?);
        if read.len() > max {
            return Ok((read, false));
        }
    }
    Ok((read, true))
}

/// (C-1214) A translated key's answer in the harness's format: its errors, its whole answers, its
/// streams and its model list.
async fn translated_answer(
    translation: Translation,
    ask: Ask,
    response: reqwest::Response,
    mut headers: HeaderMap,
    restore: Option<sse::Restore>,
) -> Result<Answer, Refusal> {
    let status = response.status();
    let plain = headers
        .get(header::CONTENT_ENCODING)
        .is_none_or(|v| v == "identity");
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    // The endpoint was asked for no encoding; one it used all the same cannot be read.
    if !plain {
        return Err(Refusal::Unreadable);
    }
    headers.remove(header::CONTENT_LENGTH);
    headers.remove(header::CONTENT_ENCODING);
    let json = HeaderValue::from_static("application/json");
    let mut chunks = upstream_chunks(response);
    let (status, body) = if !status.is_success() {
        let (read, whole) = read_up_to(&mut chunks, translate::ERROR_BODY_MAX)
            .await
            .map_err(|_| Refusal::Unreadable)?;
        let body = match translation.error(status, &read) {
            Some(reshaped) => {
                headers.insert(header::CONTENT_TYPE, json);
                full(Bytes::from(reshaped))
            }
            // The gateway's own refusal, which is short.
            None if whole => full(Bytes::from(read)),
            None => return Err(Refusal::Unreadable),
        };
        (status, body)
    } else if ask == Ask::Answer && kind.starts_with("text/event-stream") {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        let events = translated_events(chunks, translation.stream());
        let body = match restore {
            Some(restore) => edited_events(events, restore),
            None => streamed(events),
        };
        (status, body)
    } else if kind.contains("json") {
        let (read, whole) = read_up_to(&mut chunks, MODEL_ROUTER_BODY_MAX)
            .await
            .map_err(|_| Refusal::Unreadable)?;
        if !whole {
            return Err(Refusal::Unreadable);
        }
        let translated = match ask {
            Ask::Answer => translation.answer(&read),
            Ask::Models => translation.models(&read),
        };
        let (status, mut bytes) = match translated {
            Ok(bytes) => (status, bytes),
            Err(Untranslatable::Failed(error)) => (StatusCode::BAD_GATEWAY, error),
            Err(Untranslatable::Invalid) => return Err(Refusal::Unreadable),
        };
        if let Some(edited) = restore.and_then(|r| sse::json_body(&r, &bytes)) {
            bytes = edited;
        }
        headers.insert(header::CONTENT_TYPE, json);
        (status, full(Bytes::from(bytes)))
    } else {
        return Err(Refusal::Unreadable);
    };
    let mut answer = Response::new(body);
    *answer.status_mut() = status;
    *answer.headers_mut() = headers;
    Ok(answer)
}

/// `answer`, keeping its place until its body is gone: sent whole, ended, or dropped with a
/// harness that went away.
fn holding(answer: Answer, place: Option<OwnedSemaphorePermit>) -> Answer {
    let Some(place) = place else { return answer };
    answer.map(|body| {
        body.map_frame(move |frame| {
            // Naming it here is what makes the body own it.
            let _held = &place;
            frame
        })
        .boxed_unsync()
    })
}

/// The event stream with the harness id put back, line by line as it arrives.
fn edited_events(
    chunks: impl Stream<Item = std::io::Result<Bytes>> + Send + Unpin + 'static,
    restore: sse::Restore,
) -> UnsyncBoxBody<Bytes, std::io::Error> {
    let state = (chunks, sse::Lines::new(restore), false);
    streamed(
        futures::stream::unfold(state, |(mut chunks, mut lines, done)| async move {
            if done {
                return None;
            }
            let (out, done) = match chunks.next().await {
                Some(Ok(chunk)) => (Ok(Bytes::from(lines.push(&chunk))), false),
                Some(Err(e)) => (Err(e), true),
                None => (Ok(Bytes::from(lines.finish())), true),
            };
            Some((out, (chunks, lines, done)))
        })
        .filter(|c| std::future::ready(!c.as_ref().is_ok_and(Bytes::is_empty))),
    )
}

/// A JSON answer with the harness id put back; one past the bound passes as it is.
async fn edited_json(
    mut chunks: impl Stream<Item = std::io::Result<Bytes>> + Send + Unpin + 'static,
    restore: sse::Restore,
) -> UnsyncBoxBody<Bytes, std::io::Error> {
    let mut whole = Vec::new();
    while let Some(chunk) = chunks.next().await {
        match chunk {
            Ok(c) => whole.extend_from_slice(&c),
            Err(e) => {
                let so_far = Ok(Bytes::from(whole));
                return streamed(futures::stream::iter([so_far, Err(e)]));
            }
        }
        if whole.len() > MODEL_ROUTER_BODY_MAX {
            let so_far = futures::stream::iter([Ok(Bytes::from(whole))]);
            return streamed(so_far.chain(chunks));
        }
    }
    let edited = sse::json_body(&restore, &whole).unwrap_or(whole);
    full(Bytes::from(edited))
}

impl Shared {
    async fn handle(&self, request: Request<Incoming>) -> Answer {
        let table = self.table.read().unwrap_or_else(|e| e.into_inner()).clone();
        let (answer, route) = match self.forward(&table, request).await {
            Ok((answer, route)) => (answer, route),
            Err((why, route)) => (refusal(table.dialect(), why), route),
        };
        let class = match answer.status().as_u16() {
            200..=299 => "2xx",
            300..=399 => "3xx",
            400..=499 => "4xx",
            _ => "5xx",
        };
        metrics::counter!(REQUESTS_METRIC, "route" => route, "class" => class).increment(1);
        answer
    }

    async fn forward(
        &self,
        table: &Table,
        request: Request<Incoming>,
    ) -> Result<(Answer, &'static str), (Refusal, &'static str)> {
        const DEFAULT: &str = "default";
        let (parts, incoming) = request.into_parts();
        let Some(path) = origin_form(&parts.method, &parts.uri) else {
            return Err((Refusal::Invalid, DEFAULT));
        };
        let has_body = parts.headers.contains_key(header::CONTENT_LENGTH)
            || parts.headers.contains_key(header::TRANSFER_ENCODING);
        // Waited for before the body is read, and kept until the request has been answered (its
        // body is sent by then). Never closed, so there is no error to see.
        let place = self.bodies.acquire().await.ok();
        let mut sent = read_body(incoming).await.map_err(|e| (e, DEFAULT))?;
        let (model, span) = match body::find_model(&sent) {
            body::Found::Model { value, span } => (Some(value), Some(span)),
            body::Found::Nothing => (None, None),
            body::Found::Duplicate => return Err((Refusal::Invalid, DEFAULT)),
        };
        let selected = table.select(model.as_deref());
        let restore = selected.rewrite.map(|(real, harness)| sse::Restore {
            dialect: table.dialect().to_owned(),
            real: real.to_owned(),
            harness: harness.to_owned(),
        });
        let route = if restore.is_some() { "other" } else { DEFAULT };
        // (C-1214) A translated key is asked for an answer or its model list, and nothing else.
        let translated = match selected.target.translation {
            Some(t) => {
                let ask = t.ask(&parts.method, &path);
                Some((t, ask.ok_or((Refusal::NotFound, route))?))
            }
            None => None,
        };
        let clean = selected.target.not_anthropic;
        let mut edits = if clean {
            first_party::body_edits(&sent).map_err(|_| (Refusal::Invalid, route))?
        } else {
            Vec::new()
        };
        if let (Some(restore), Some(span)) = (&restore, span) {
            edits.push(body::string_at(span, &restore.real));
        }
        if !edits.is_empty() {
            sent = body::apply(&sent, edits).ok_or((Refusal::Invalid, route))?;
        }
        let (url, headers, body) = match translated {
            // The path is the endpoint format's own, and the headers are written anew.
            Some((t, ask)) => {
                let (body, streamed) = match ask {
                    Ask::Answer => {
                        let (body, streamed) =
                            t.request(&sent).map_err(|_| (Refusal::Invalid, route))?;
                        (Some(body), streamed)
                    }
                    Ask::Models => (None, false),
                };
                let mut headers = t.headers(&parts.headers, streamed);
                name_key(&mut headers, selected.target.secret_id);
                (join(&selected.target.base, t.path(ask)), headers, body)
            }
            None => {
                let mut headers =
                    forward_headers(&parts.headers, selected.target.secret_id, restore.is_some());
                if clean {
                    first_party::headers(&mut headers);
                }
                let url = join(&selected.target.base, &path);
                (url, headers, has_body.then_some(sent))
            }
        };
        let url = url.ok_or((Refusal::Invalid, route))?;
        let mut upstream = self.client.request(parts.method, url).headers(headers);
        if let Some(body) = body {
            upstream = upstream.body(body);
        }
        // Dropped with this future when the harness goes away, which cancels the request.
        let response = upstream.send().await.map_err(|e| {
            // Not `e` itself: it quotes the request's URL.
            tracing::warn!(
                connect = e.is_connect(),
                timeout = e.is_timeout(),
                "a model request did not reach the AI service"
            );
            (Refusal::Unreachable, route)
        })?;
        // The answer's stream, which may run for long, holds no place.
        drop(place);

        let status = response.status();
        let mut headers = response.headers().clone();
        let named = named_by_connection(&headers);
        let gone: Vec<HeaderName> = headers
            .keys()
            .filter(|n| hop_by_hop(n, &named))
            .cloned()
            .collect();
        for name in gone {
            headers.remove(name);
        }
        if let Some((t, ask)) = translated {
            // (C-1214) A successful answer is held and parsed here: it waits for a place before a
            // byte of it is read. (An error is read up to its own small bound.) Taken only after
            // the request's place is given back, so nothing waits here holding one.
            let held = if status.is_success() {
                // Never closed, so there is no error to see.
                self.translated_answers.clone().acquire_owned().await.ok()
            } else {
                None
            };
            let answer = translated_answer(t, ask, response, headers, restore)
                .await
                .map_err(|e| (e, route))?;
            return Ok((holding(answer, held), route));
        }
        let plain = headers
            .get(header::CONTENT_ENCODING)
            .is_none_or(|v| v == "identity");
        let kind = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let chunks = upstream_chunks(response);
        // Only an answer to a routed request is edited, and only a successful, readable one.
        let body = match restore.filter(|_| status.is_success() && plain) {
            Some(restore) if kind.starts_with("text/event-stream") => {
                headers.remove(header::CONTENT_LENGTH);
                edited_events(chunks, restore)
            }
            Some(restore) if kind.contains("json") => {
                headers.remove(header::CONTENT_LENGTH);
                edited_json(chunks, restore).await
            }
            _ => streamed(chunks),
        };
        let mut answer = Response::new(body);
        *answer.status_mut() = status;
        *answer.headers_mut() = headers;
        Ok((answer, route))
    }
}

#[cfg(test)]
mod tests;
