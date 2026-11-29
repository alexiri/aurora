//! (P6-MIX-2, C-1212, SEC-182 (4), (6)) The model router in the supervisor's turns: when it runs,
//! what the harness is handed, when its table changes and its session restarts, and what a turn does
//! when it fails. The whole path is real: harness → router → session proxy (which adds the turn's
//! credential) → a gateway stand-in that records what reaches it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::common::{TempDir, decode_basic, tls_fixture};
use async_trait::async_trait;
use aurora_protocol::common::SecretString;
use aurora_supervisor::channel::{self, ChannelConfig};
use aurora_supervisor::fake::FakeHarness;
use aurora_supervisor::harness::{
    HarnessAdapter, HarnessCapabilities, HarnessError, HarnessEvent, HarnessEventStream,
    HarnessSession, SessionOptions, SteerAck, SteerInput, TurnInput,
};
use aurora_supervisor::proxy::GatewayUpstream;
use aurora_supervisor::router::Faults;
use aurora_supervisor::supervisor::{Supervisor, SupervisorConfig};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

const T: Duration = Duration::from_secs(20);
const CONV: &str = "00000000-0000-0000-0000-0000000000c1";
const DEFAULT_KEY: &str = "00000000-0000-0000-0000-00000000000d";
const NEW_KEY: &str = "00000000-0000-0000-0000-00000000000e";
const TEAM_KEY: &str = "00000000-0000-0000-0000-000000000007";

/// What reached the gateway: the request head and body.
type Gateway = Arc<Mutex<Vec<(String, String)>>>;

/// A TLS gateway stand-in. A body naming `stall` is never answered.
async fn gateway() -> (GatewayUpstream, Gateway) {
    let (ca, acceptor) = tls_fixture(&["localhost"]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let seen: Gateway = Arc::default();
    let record = seen.clone();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let (record, acceptor) = (record.clone(), acceptor.clone());
            tokio::spawn(async move {
                let Ok(mut c) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, body) = loop {
                    let n = c.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if body.len() >= length {
                        break (head.to_owned(), body.to_owned());
                    }
                };
                record.lock().unwrap().push((head, body.clone()));
                if body.contains("stall") {
                    std::future::pending::<()>().await;
                }
                let _ = c
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
                let _ = c.shutdown().await;
            });
        }
    });
    (GatewayUpstream::new(addr, &ca, "localhost").unwrap(), seen)
}

fn header<'a>(head: &'a str, name: &str) -> Vec<&'a str> {
    head.lines()
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
        .collect()
}

#[derive(Default)]
struct Log {
    /// Every session the adapter was asked to start.
    starts: Mutex<Vec<SessionOptions>>,
    aborts: Mutex<usize>,
}

/// A harness that asks its model endpoint once per turn, for the model the turn's text names.
struct Caller(Arc<Log>);
struct CallerSession(Arc<Log>, SessionOptions);

#[async_trait]
impl HarnessAdapter for Caller {
    fn id(&self) -> &'static str {
        "fake"
    }
    fn capabilities(&self) -> HarnessCapabilities {
        FakeHarness.capabilities()
    }
    fn rendered_base(&self, p: &str, d: &str, base: &str, env: &[(String, String)]) -> String {
        FakeHarness.rendered_base(p, d, base, env)
    }
    async fn start_session(
        &self,
        opts: SessionOptions,
    ) -> Result<Box<dyn HarnessSession>, HarnessError> {
        self.0.starts.lock().unwrap().push(opts.clone());
        Ok(Box::new(CallerSession(self.0.clone(), opts)))
    }
    async fn purge_session(&self, _: &std::path::Path, _: &str) -> Result<(), HarnessError> {
        Ok(())
    }
}

#[async_trait]
impl HarnessSession for CallerSession {
    fn session_ref(&self) -> Option<String> {
        Some("stored-session".into())
    }
    async fn run_turn(&mut self, input: TurnInput) -> Result<HarnessEventStream, HarnessError> {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let router = self.1.router_url.clone();
        tokio::spawn(async move {
            // What `claude-code` says when its AI service fails: the address it was given.
            if input.text == "complain" {
                let address = router.as_deref().unwrap_or_default();
                let authority = address.trim_start_matches("http://");
                let said = format!("API Error: 529. Check your inference gateway ({authority}).");
                let _ = tx
                    .send(HarnessEvent::TextDelta {
                        message_id: "m1".into(),
                        delta: said.clone(),
                        reply_to: None,
                    })
                    .await;
                let _ = tx
                    .send(HarnessEvent::Error {
                        code: "provider_overloaded".into(),
                        message: format!("{said} Request to {address}/v1/messages failed."),
                    })
                    .await;
                return;
            }
            // Without a router the harness would ask the endpoint itself: nothing to do here.
            let Some(router) = router else {
                let _ = tx.send(HarnessEvent::Done { usage: None }).await;
                return;
            };
            let sent = reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .post(format!("{router}/v1/messages"))
                .body(json!({"model": input.text}).to_string())
                .send()
                .await;
            let end = match sent {
                Ok(r) if r.status().is_success() => HarnessEvent::Done { usage: None },
                _ => HarnessEvent::Error {
                    code: "provider_overloaded".into(),
                    message: "API Error: Connection error.".into(),
                },
            };
            let _ = tx.send(end).await;
        });
        Ok(rx)
    }
    async fn steer(&mut self, _: SteerInput) -> Result<SteerAck, HarnessError> {
        Ok(SteerAck::Refused)
    }
    async fn background_running_tool(
        &mut self,
    ) -> Result<aurora_protocol::runner::SendNowOutcome, HarnessError> {
        Ok(aurora_protocol::runner::SendNowOutcome::Unsupported)
    }
    async fn abort(&mut self) -> Result<(), HarnessError> {
        *self.0.aborts.lock().unwrap() += 1;
        Ok(())
    }
    async fn release(&mut self) -> Result<(), HarnessError> {
        Ok(())
    }
}

struct Conn {
    ws: WebSocketStream<TcpStream>,
    seq: u64,
    turns: u32,
    /// The session reference the supervisor last reported, which the API sends back.
    stored: Option<String>,
}

impl Conn {
    async fn send(&mut self, kind: &str, body: Value) {
        self.seq += 1;
        let f = json!({"seq": self.seq, "ack": 0, "kind": kind, "body": body});
        self.ws.send(Message::text(f.to_string())).await.unwrap();
    }

    async fn next_of(&mut self, kind: &str) -> Value {
        loop {
            let m = timeout(T, self.ws.next())
                .await
                .unwrap_or_else(|_| panic!("no {kind}"))
                .expect("closed")
                .unwrap();
            let Message::Text(t) = m else { continue };
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if v["kind"] == "session" {
                self.stored = v["body"]["session_ref"].as_str().map(str::to_owned);
            }
            if v["kind"] == kind {
                return v["body"].clone();
            }
        }
    }

    /// Delivers a turn for `model` (the choice) whose harness asks for `asks`; returns its result.
    async fn turn(&mut self, choice: &Value, asks: &str) -> Value {
        let credential = self.deliver(choice, asks).await;
        let result = self.next_of("turn.result").await;
        assert_eq!(result["turn_id"], credential.1, "{result}");
        result
    }

    /// `(context credential, turn id)`.
    async fn deliver(&mut self, choice: &Value, asks: &str) -> (String, String) {
        self.turns += 1;
        let turn = format!("00000000-0000-0000-0000-{:012}", self.turns);
        let credential = format!("auc_turn{}", self.turns);
        self.send(
            "turn.deliver",
            json!({
                "conversation_id": CONV, "turn_id": turn,
                "session": {"epoch": 1, "resume_ref": self.stored},
                "model": choice,
                "context_credential": credential,
                "input": {"text": asks, "speaker_label": "", "door": "web",
                          "recall": {"index": "", "snippets": []}, "notices": []},
                "attachments": []
            }),
        )
        .await;
        (credential, turn)
    }
}

/// A single-key choice as the API sends it to a computer that reports `model_router`.
fn single_key() -> Value {
    json!({"provider": "litellm", "endpoint_id": "e", "base_url": "http://default.invalid/api",
           "dialect": "anthropic_messages", "model": "m", "effort": "low", "client_env": [],
           "default_secret_id": DEFAULT_KEY})
}

fn two_keys() -> Value {
    let mut c = single_key();
    c["roles"] = json!({"large": "team:opus"});
    c["routes"] = json!([{"prefix": "team", "secret_id": TEAM_KEY, "endpoint_id": "t",
        "provider": "litellm", "base_url": "http://team.invalid", "dialect": "anthropic_messages",
        "client_env": [], "models": ["opus"]}]);
    c
}

async fn start(faults: Arc<Faults>) -> (Conn, Arc<Log>, Gateway, Value) {
    let (upstream, seen) = gateway().await;
    let mut sc = SupervisorConfig::new(upstream, "aub_boot");
    sc.working_dir = TempDir::new().keep();
    sc.router.faults = Some(faults);
    let log: Arc<Log> = Arc::default();
    let (conn, ready) = connect(sc, Arc::new(Caller(log.clone()))).await;
    (conn, log, seen, ready)
}

/// A supervisor of `adapter` with its first home installed, and the runner's end of its channel.
async fn connect(sc: SupervisorConfig, adapter: Arc<dyn HarnessAdapter>) -> (Conn, Value) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/v1/supervisor", listener.local_addr().unwrap());
    let mut cfg = ChannelConfig::new(url, SecretString::new("aup_test"));
    cfg.ack_interval = Duration::from_millis(100);
    let chan = channel::spawn(cfg);
    let sup = Supervisor::new(
        sc,
        chan.sender,
        adapter,
        aurora_supervisor::streams::StreamsHandle::noop(),
        aurora_supervisor::pty::PtyHandle::noop(),
    );
    tokio::spawn(sup.run(chan.inbound));
    tokio::spawn(async move {
        let _ = chan.task.await;
    });
    let (tcp, _) = timeout(T, listener.accept()).await.unwrap().unwrap();
    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
    let _hello = timeout(T, ws.next()).await.unwrap();
    let welcome = json!({"welcome": {
        "session": {"sandbox_id": "00000000-0000-0000-0000-000000000001",
                    "boot_id": "00000000-0000-0000-0000-000000000002",
                    "issued_at": 1, "mac": "m"},
        "resume_from": 0 }});
    ws.send(Message::text(welcome.to_string())).await.unwrap();
    let mut conn = Conn {
        ws,
        seq: 0,
        turns: 0,
        stored: None,
    };
    let ready = conn.next_of("ready").await;
    for (index, kind) in ["manifest", "final"].into_iter().enumerate() {
        conn.send(
            "home.sync",
            json!({"generation": 1, "part_index": index, "part_count": 2,
                   "part": {"kind": kind, "entries": []}}),
        )
        .await;
    }
    conn.next_of("home.synced").await;
    (conn, ready)
}

fn assert_done(result: &Value) {
    assert_eq!(result["status"], "done", "{result}");
}

/// The failed turn says the code and nothing else: the dashboard has the words (D-528(p)).
fn assert_no_model_connection(result: &Value) {
    assert_eq!(result["status"], "failed", "{result}");
    assert_eq!(result["error_code"], "model_connection_unavailable");
    assert!(
        result.get("error_message").is_none_or(Value::is_null),
        "{result}"
    );
    assert!(!result.to_string().to_lowercase().contains("router"));
}

fn keys(seen: &Gateway) -> Vec<(String, String, String)> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|(head, body)| {
            (
                header(head, "x-aurora-connection-id").join(","),
                decode_basic(header(head, "proxy-authorization")[0]),
                body.clone(),
            )
        })
        .collect()
}

/// The pinned harnesses installed on this machine (`AURORA_<HARNESS>_BIN`, else the image's
/// path), each with a dialect to run it in.
fn installed_harnesses() -> Vec<(&'static str, Arc<dyn HarnessAdapter>, &'static str)> {
    use aurora_supervisor::adapters::{claude_code, codex, goose, opencode, pi};
    macro_rules! adapter {
        ($var:literal, $default:expr, $m:ident, $adapter:ident) => {{
            let program: std::path::PathBuf =
                std::env::var_os($var).map_or_else(|| $default.into(), Into::into);
            program.exists().then(|| {
                let launcher = Arc::new($m::launcher::ProcessLauncher { program });
                Arc::new($m::$adapter::with_launcher(launcher)) as Arc<dyn HarnessAdapter>
            })
        }};
    }
    [
        (
            "claude-code",
            adapter!(
                "AURORA_CLAUDE_BIN",
                claude_code::launcher::DEFAULT_BIN,
                claude_code,
                ClaudeCodeAdapter
            ),
            "anthropic_messages",
        ),
        (
            "codex",
            adapter!(
                "AURORA_CODEX_BIN",
                codex::launcher::codex_bin(),
                codex,
                CodexAdapter
            ),
            "openai_responses",
        ),
        (
            "pi",
            adapter!("AURORA_PI_BIN", pi::launcher::pi_bin(), pi, PiAdapter),
            "openai_chat",
        ),
        (
            "goose",
            adapter!(
                "AURORA_GOOSE_BIN",
                goose::launcher::goose_bin(),
                goose,
                GooseAdapter
            ),
            "anthropic_messages",
        ),
        (
            "opencode",
            adapter!(
                "AURORA_OPENCODE_BIN",
                opencode::launcher::opencode_bin(),
                opencode,
                OpenCodeAdapter
            ),
            "openai_responses",
        ),
    ]
    .into_iter()
    .filter_map(|(name, adapter, dialect)| Some((name, adapter?, dialect)))
    .collect()
}

/// (SEC-182 (6)) With the real harnesses in a real supervisor: a router that cannot start, and one
/// that dies mid-turn, end the turn `model_connection_unavailable`, nothing leaves the sandbox by
/// another path (every way out is the gateway stand-in, which records it), and the next turn works.
/// Skipped for a harness that is not installed.
#[tokio::test]
async fn every_installed_harness_fails_without_its_router_and_works_on_the_next_turn() {
    for (name, adapter, dialect) in installed_harnesses() {
        eprintln!("== {name}");
        let up = aurora_testkit::harness_upstream::HarnessUpstream::start_with_tools(
            "mcp__aurora__ping",
            "Bash",
        )
        .await;
        let (upstream, log) = crate::sandbox_path::gateway(Default::default()).await;
        let faults: Arc<Faults> = Arc::default();
        let mut sc = SupervisorConfig::new(upstream, "aub_boot");
        let home = TempDir::new().keep();
        sc.working_dir = home.clone();
        sc.router.faults = Some(faults.clone());
        let probe = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mcp-probe.js");
        sc.mcp_bridge_command = vec!["node".into(), probe.into()];
        let (mut c, _) = connect(sc, adapter).await;
        let base = if dialect == "anthropic_messages" {
            up.base().to_owned()
        } else {
            format!("{}/v1", up.base())
        };
        let choice = |model: &str| {
            json!({"provider": "litellm", "endpoint_id": "mock", "base_url": base,
                   "dialect": dialect, "model": model, "effort": "low",
                   "client_env": [["HOME", home.display().to_string()]],
                   "default_secret_id": DEFAULT_KEY})
        };
        let outward = || (log.lock().unwrap().len(), up.requests().len());
        for fault in [&faults.bind, &faults.client] {
            fault.store(true, Ordering::SeqCst);
            assert_no_model_connection(&c.turn(&choice("say"), "say pong").await);
            assert_eq!(outward(), (0, 0), "{name}: nothing left the sandbox");
        }
        assert_done(&c.turn(&choice("say"), "say pong").await);
        let after_working = outward();
        assert!(after_working.1 > 0, "{name}");

        let (_, turn) = c.deliver(&choice("long"), "count").await;
        for _ in 0..1_000 {
            if up.requests().len() > after_working.1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(up.requests().len() > after_working.1, "{name}: mid-turn");
        let in_flight = outward();
        faults.stop.notify_one();
        let result = c.next_of("turn.result").await;
        assert_eq!(result["turn_id"], turn, "{name}");
        assert_no_model_connection(&result);
        // Long enough for any retry the harness would make by another way.
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!(outward(), in_flight, "{name}: no request by another path");

        assert_done(&c.turn(&choice("say"), "say pong").await);
        for r in log.lock().unwrap().iter() {
            assert_eq!(r.key, DEFAULT_KEY, "{name}: {r:?}");
        }
    }
}

#[tokio::test]
async fn every_harness_reports_the_model_router_capability() {
    let (_c, _log, _seen, ready) = start(Arc::default()).await;
    assert!(
        ready["harness"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(aurora_protocol::runner::MODEL_ROUTER_CAPABILITY)),
        "{ready}"
    );
}

/// (P6-MIX-4, C-1214) The API sends a key in another format only to a computer that says it can
/// translate.
#[tokio::test]
async fn every_harness_reports_the_model_translation_capability() {
    let (_c, _log, _seen, ready) = start(Arc::default()).await;
    assert!(
        ready["harness"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(
                aurora_protocol::runner::MODEL_TRANSLATION_CAPABILITY
            )),
        "{ready}"
    );
}

/// (P6-MIX-4, C-1214, SEC-182 (5)) A translated default key: the gateway is sent an ordinary
/// request of the endpoint's format, and the endpoint's own placeholders stay out of the harness,
/// which is set up for its own format.
#[tokio::test]
async fn a_translated_default_reaches_the_gateway_in_the_endpoints_format() {
    let (mut c, log, seen, _) = start(Arc::default()).await;
    let mut m = single_key();
    m["upstream_dialect"] = json!("openai_chat");
    m["client_env"] = json!([
        ["OPENAI_BASE_URL", "http://default.invalid/api/v1"],
        ["OPENAI_API_KEY", "aurora-placeholder"]
    ]);
    // The stand-in's answer is no Chat answer, so the turn itself fails: what is asked is checked.
    c.turn(&m, "m").await;
    let starts = log.starts.lock().unwrap().clone();
    assert_eq!(starts[0].model.client_env, [], "{:?}", starts[0].model);
    assert_eq!(starts[0].model.dialect, "anthropic_messages");
    assert!(
        !starts[0].env.iter().any(|(k, _)| k.starts_with("OPENAI_")),
        "{:?}",
        starts[0].env
    );
    let got = seen.lock().unwrap().clone();
    let (head, body) = &got[0];
    let first = head.lines().next().unwrap_or_default();
    assert!(
        first.starts_with("POST ") && first.contains("/api/v1/chat/completions "),
        "{head}"
    );
    assert_eq!(header(head, "authorization"), ["Bearer aurora-placeholder"]);
    assert_eq!(header(head, "x-aurora-connection-id"), [DEFAULT_KEY]);
    assert!(header(head, "anthropic-version").is_empty(), "{head}");
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["model"], "m", "{body}");
}

#[tokio::test]
async fn a_single_key_turn_reaches_the_gateway_through_the_router_with_the_turns_credential() {
    let (mut c, log, seen, _) = start(Arc::default()).await;
    assert_done(&c.turn(&single_key(), "m").await);
    assert_done(&c.turn(&single_key(), "m").await);
    {
        let starts = log.starts.lock().unwrap();
        assert_eq!(starts.len(), 1, "the session is kept");
        let url = starts[0].router_url.as_deref().expect("a router");
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
        assert_ne!(url, starts[0].proxy_url);
    }
    // Each request under its own turn's credential: nothing of a connection outlives a turn.
    let got = keys(&seen);
    assert_eq!(
        got,
        [
            (
                DEFAULT_KEY.into(),
                "x:auc_turn1".into(),
                r#"{"model":"m"}"#.into()
            ),
            (
                DEFAULT_KEY.into(),
                "x:auc_turn2".into(),
                r#"{"model":"m"}"#.into()
            ),
        ]
    );
    let head = seen.lock().unwrap()[0].0.clone();
    assert!(
        head.starts_with("POST http://default.invalid/api/v1/messages HTTP/1.1"),
        "{head}"
    );
}

#[tokio::test]
async fn the_table_is_swapped_before_the_session_gets_the_turn() {
    let (mut c, log, seen, _) = start(Arc::default()).await;
    assert_done(&c.turn(&single_key(), "team:opus").await);
    let mut other_key = single_key();
    other_key["default_secret_id"] = json!(NEW_KEY);
    other_key["base_url"] = json!("http://moved.invalid");
    assert_done(&c.turn(&other_key, "m").await);
    assert_eq!(
        log.starts.lock().unwrap().len(),
        1,
        "nothing the harness was told has changed"
    );
    let got = keys(&seen);
    assert_eq!(
        (got[0].0.as_str(), got[1].0.as_str()),
        (DEFAULT_KEY, NEW_KEY)
    );
    assert!(
        seen.lock().unwrap()[1]
            .0
            .starts_with("POST http://moved.invalid/v1/messages")
    );
}

#[tokio::test]
async fn a_change_the_harness_must_see_restarts_the_session_where_it_was() {
    let (mut c, log, seen, _) = start(Arc::default()).await;
    assert_done(&c.turn(&single_key(), "m").await);
    // A size on a second key: the harness gets a new id for it.
    assert_done(&c.turn(&two_keys(), "team:opus").await);
    // The same again: kept. The route's listing alone changing is the table's business.
    let mut listing = two_keys();
    listing["routes"][0]["models"] = json!(["opus", "haiku"]);
    assert_done(&c.turn(&listing, "team:haiku").await);
    let mut other_model = listing.clone();
    other_model["model"] = json!("m2");
    assert_done(&c.turn(&other_model, "m2").await);
    let starts = log.starts.lock().unwrap();
    assert_eq!(starts.len(), 3);
    for s in &starts[1..] {
        assert_eq!(s.resume_ref.as_deref(), Some("stored-session"));
    }
    assert_eq!(
        starts[1].model.roles.as_ref().unwrap().large.as_deref(),
        Some("team:opus")
    );
    assert_eq!(starts[2].model.model, "m2");
    let got = keys(&seen);
    assert_eq!(got[1].0, TEAM_KEY);
    assert_eq!(got[1].2, r#"{"model":"opus"}"#);
}

#[tokio::test]
async fn a_turn_without_a_default_key_runs_as_before() {
    let (mut c, log, seen, _) = start(Arc::default()).await;
    let mut direct = single_key();
    direct.as_object_mut().unwrap().remove("default_secret_id");
    assert_done(&c.turn(&direct, "m").await);
    let mut changed = direct.clone();
    changed["model"] = json!("m2");
    assert_done(&c.turn(&changed, "m2").await);
    let starts = log.starts.lock().unwrap();
    assert_eq!(starts.len(), 1, "as before: no restart without a router");
    assert_eq!(starts[0].router_url, None);
    assert_eq!(starts[0].model.base_url, "http://default.invalid/api");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_value_that_is_not_inert_fails_the_turn_before_anything_is_started() {
    let (mut c, log, seen, _) = start(Arc::default()).await;
    let mut bad: Vec<Value> = Vec::new();
    for prefix in [
        "te am", "te\"am", "te'am", "te\nam", "$(id)", "Team", "team:", "",
    ] {
        let mut m = two_keys();
        m["routes"][0]["prefix"] = json!(prefix);
        bad.push(m);
    }
    for id in ["o pus", "o\"pus", "o'pus", "o\npus", "$(id)"] {
        let mut m = two_keys();
        m["roles"]["large"] = json!(format!("team:{id}"));
        bad.push(m);
        let mut m = two_keys();
        m["routes"][0]["models"] = json!([id]);
        bad.push(m);
        let mut m = single_key();
        m["model"] = json!(id);
        bad.push(m);
    }
    for url in [
        "ftp://x",
        "file:///etc/passwd",
        "http://u:p@h",
        "http://",
        "http://h/a b",
        "x",
    ] {
        let mut m = two_keys();
        m["routes"][0]["base_url"] = json!(url);
        bad.push(m);
        let mut m = single_key();
        m["base_url"] = json!(url);
        bad.push(m);
        let mut m = single_key();
        m["client_env"] = json!([["OPENAI_BASE_URL", url]]);
        bad.push(m);
    }
    let mut m = two_keys();
    m["routes"][0]["dialect"] = json!("anthropic_bedrock");
    bad.push(m);
    let mut m = single_key();
    m["dialect"] = json!("anthropic_vertex");
    bad.push(m);
    let mut m = two_keys();
    m["routes"] = json!(vec![m["routes"][0].clone(); 2]);
    bad.push(m);
    let mut m = two_keys();
    m["routes"][0]["models"] = json!(vec!["x"; 501]);
    bad.push(m);
    let mut m = two_keys();
    m.as_object_mut().unwrap().remove("default_secret_id");
    bad.push(m);
    // (P6-MIX-4) The other format of the default key's endpoint: one of the three that can be
    // translated, and only with the key it is the format of.
    for dialect in ["anthropic_bedrock", "openai_chat\n", "x", ""] {
        let mut m = single_key();
        m["upstream_dialect"] = json!(dialect);
        bad.push(m);
    }
    let mut m = single_key();
    m.as_object_mut().unwrap().remove("default_secret_id");
    m["upstream_dialect"] = json!("openai_chat");
    bad.push(m);
    for m in bad {
        let result = c.turn(&m, "m").await;
        assert_eq!(result["error_code"], "harness_failed", "{m} {result}");
        assert!(
            !result.to_string().to_lowercase().contains("router"),
            "{result}"
        );
    }
    assert!(log.starts.lock().unwrap().is_empty());
    assert!(seen.lock().unwrap().is_empty());
    // A running session is not handed such a table either.
    assert_done(&c.turn(&single_key(), "m").await);
    let mut m = two_keys();
    m["routes"][0]["prefix"] = json!("te am");
    assert_eq!(c.turn(&m, "m").await["error_code"], "harness_failed");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// (D-528(p)) A harness names the address it was given in its own error texts. The person reads the
/// endpoint's, as before the router; with a second key, which one failed is not known.
#[tokio::test]
async fn a_harness_error_names_the_ai_service_and_not_the_routers_address() {
    for (choice, shown) in [
        (single_key(), "default.invalid"),
        (two_keys(), "the AI service"),
    ] {
        let (mut c, _log, _seen, _) = start(Arc::default()).await;
        c.deliver(&choice, "complain").await;
        let event = c.next_of("turn.event").await;
        let result = c.next_of("turn.result").await;
        let said = format!("API Error: 529. Check your inference gateway ({shown}).");
        assert_eq!(event["event"]["delta"], said, "{event}");
        let message = result["error_message"].as_str().unwrap();
        assert!(message.starts_with(&said), "{message}");
        assert!(!message.contains("127.0.0.1"), "{message}");
        assert_eq!(result["error_code"], "provider_overloaded");
    }
}

#[tokio::test]
async fn a_router_that_cannot_start_fails_the_turn_and_the_next_one_works() {
    for fault in ["bind", "client"] {
        let faults: Arc<Faults> = Arc::default();
        let (mut c, log, seen, _) = start(faults.clone()).await;
        match fault {
            "bind" => faults.bind.store(true, Ordering::SeqCst),
            _ => faults.client.store(true, Ordering::SeqCst),
        }
        assert_no_model_connection(&c.turn(&single_key(), "m").await);
        assert!(
            log.starts.lock().unwrap().is_empty(),
            "{fault}: the harness was never started, with the endpoint's URL or any other"
        );
        assert!(seen.lock().unwrap().is_empty(), "{fault}: no request left");
        assert_done(&c.turn(&single_key(), "m").await);
        assert_eq!(log.starts.lock().unwrap().len(), 1, "{fault}");
        assert!(log.starts.lock().unwrap()[0].router_url.is_some());
        assert_eq!(keys(&seen).len(), 1);
    }
}

#[tokio::test]
async fn a_router_that_dies_during_a_turn_fails_it_and_the_next_one_gets_a_new_router() {
    let faults: Arc<Faults> = Arc::default();
    let (mut c, log, seen, _) = start(faults.clone()).await;
    assert_done(&c.turn(&single_key(), "m").await);
    let (_, turn) = c.deliver(&single_key(), "stall").await;
    for _ in 0..500 {
        if seen.lock().unwrap().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(seen.lock().unwrap().len(), 2, "the request is on its way");
    faults.stop.notify_one();
    let result = c.next_of("turn.result").await;
    assert_eq!(result["turn_id"], turn);
    assert_no_model_connection(&result);
    assert_eq!(*log.aborts.lock().unwrap(), 1, "the harness is stopped");
    assert_done(&c.turn(&single_key(), "m").await);
    let starts = log.starts.lock().unwrap();
    assert_eq!(starts.len(), 2, "a new session on a new router");
    assert_eq!(starts[1].resume_ref.as_deref(), Some("stored-session"));
    assert!(starts.iter().all(|s| {
        s.router_url
            .as_deref()
            .is_some_and(|u| u.starts_with("http://127.0.0.1:"))
    }));
    // The three requests the harness made, and no other.
    assert_eq!(keys(&seen).len(), 3);
    assert!(keys(&seen).iter().all(|(key, ..)| key == DEFAULT_KEY));
}
