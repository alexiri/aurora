//! The fakes and HTTP helpers the lane tests share: an in-memory policy source, a one-token
//! credential resolver, the parsed reply and the handler with approval holds.

use super::Capture;
use async_trait::async_trait;
use aurora_config::{LlmSection, SecretsSection};
use aurora_db::repo::gateway::{AppConnectionRow, InstanceHostRow, ScopePolicyRows, SecretMetaRow};
use aurora_gateway::auth::{CredentialKind, CredentialResolver, RequestIdentity, ResolveError};
use aurora_gateway::decide::{PolicyHandler, PolicyHandlerParts};
use aurora_gateway::hold::Holds;
use aurora_gateway::invalidation::Hub;
use aurora_gateway::park::ParkConfig;
use aurora_gateway::plaintext::PlaintextCache;
use aurora_gateway::reqlog::RequestLog;
use aurora_gateway::resolve::{PolicySource, Resolver};
use aurora_gateway::snapshot::{SnapshotStore, parse};
use aurora_secrets::{MemoryStore, SecretVault, StoreRegistry};
use base64::Engine;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

/// What [`MemPolicy`] serves. An empty field answers like the trait's default.
#[derive(Default)]
pub struct Rows {
    /// The organization's rules (default: none).
    pub org: ScopePolicyRows,
    pub ws: ScopePolicyRows,
    pub secrets: Vec<SecretMetaRow>,
    pub conns: Vec<AppConnectionRow>,
    /// `(restricted, available)`
    pub availability: (bool, Vec<String>),
    /// Active app instances visible to the org (D-74).
    pub instances: Vec<InstanceHostRow>,
    /// (P5-WEBHOOK-2) Per connection: the stored webhook configuration and the org's
    /// `settings.outgoing_webhooks`.
    pub webhooks: HashMap<Uuid, (Value, Option<Value>)>,
}

/// A policy source in memory.
#[derive(Default)]
pub struct MemPolicy(pub Mutex<Rows>);

#[async_trait]
impl PolicySource for MemPolicy {
    async fn scope_policy(&self, _o: Uuid, ws: Option<Uuid>) -> Result<ScopePolicyRows, String> {
        let r = self.0.lock().unwrap();
        Ok(if ws.is_some() {
            r.ws.clone()
        } else {
            r.org.clone()
        })
    }
    async fn webhook_config(
        &self,
        _o: Uuid,
        id: Uuid,
    ) -> Result<(Option<Value>, Option<Value>), String> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .webhooks
            .get(&id)
            .map_or((None, None), |(c, o)| (Some(c.clone()), o.clone())))
    }
    async fn connection(
        &self,
        _o: Uuid,
        _w: Uuid,
        id: Uuid,
    ) -> Result<Option<AppConnectionRow>, String> {
        let r = self.0.lock().unwrap();
        Ok(r.conns.iter().find(|c| c.id == id).cloned())
    }
    async fn secrets(&self, _o: Uuid, _w: Uuid) -> Result<Vec<SecretMetaRow>, String> {
        Ok(self.0.lock().unwrap().secrets.clone())
    }
    async fn slugs(&self, _w: Uuid) -> Result<Option<(String, String)>, String> {
        Ok(Some(("acme".into(), "main".into())))
    }
    async fn connections(
        &self,
        _o: Uuid,
        _w: Uuid,
        app_ids: &[String],
    ) -> Result<Vec<AppConnectionRow>, String> {
        let r = self.0.lock().unwrap();
        let of_apps = r.conns.iter().filter(|c| app_ids.contains(&c.app_id));
        Ok(of_apps.cloned().collect())
    }
    async fn app_availability(&self, _o: Uuid, _w: Uuid) -> Result<(bool, Vec<String>), String> {
        Ok(self.0.lock().unwrap().availability.clone())
    }
    async fn instances(&self, _o: Uuid) -> Result<Vec<InstanceHostRow>, String> {
        Ok(self.0.lock().unwrap().instances.clone())
    }
}

/// Resolves `token` to one agent's own credential ([`super::identity`]).
pub struct OneAgent {
    pub token: &'static str,
    pub agent: Uuid,
    pub ws: Uuid,
    pub org: Uuid,
}

impl OneAgent {
    pub fn new(token: &'static str, agent: Uuid, ws: Uuid, org: Uuid) -> Self {
        Self {
            token,
            agent,
            ws,
            org,
        }
    }
}

#[async_trait]
impl CredentialResolver for OneAgent {
    async fn resolve(&self, token: &str) -> Result<Option<RequestIdentity>, ResolveError> {
        Ok((token == self.token)
            .then(|| super::identity(CredentialKind::Agent, self.agent, self.ws, self.org)))
    }
}

/// The credential of a turn of a hosted agent, in the conversation given: parkable.
pub struct Hosted(pub OneAgent, pub Uuid);

#[async_trait]
impl CredentialResolver for Hosted {
    async fn resolve(&self, token: &str) -> Result<Option<RequestIdentity>, ResolveError> {
        Ok(self.0.resolve(token).await?.map(|mut i| {
            i.kind = CredentialKind::Context;
            i.conversation_id = Some(self.1);
            i.turn_id = Some(Uuid::now_v7());
            i
        }))
    }
}

/// A store registry over `mem`, which `org` may reference in full.
pub fn mem_registry(org: Uuid, mem: MemoryStore) -> StoreRegistry {
    mem.allow_reference(org, "*");
    let key = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
    let keyring = Arc::new(aurora_crypto::Keyring::parse(&format!("k1:{key}"), "k1").unwrap());
    let mut reg = StoreRegistry::from_config(&SecretsSection::default(), keyring).unwrap();
    reg.register(Arc::new(mem));
    reg
}

/// A model provider registry with nothing enabled.
pub fn no_llm_registry() -> Arc<aurora_llm::ProviderRegistry> {
    let cfg = LlmSection {
        enabled_providers: vec![],
        provider_preference: vec![],
        dev_upstream_overrides: Default::default(),
        endpoints: vec![],
    };
    Arc::new(aurora_llm::ProviderRegistry::from_config(&cfg).unwrap())
}

/// The handler of the card-lookup tests: approval holds on `pool` (`parking`: long approvals are
/// parked) and card lookups, over the snapshot `snap`. Also returns the request log and its rows.
pub async fn held_handler(
    pool: &sqlx::PgPool,
    src: Arc<MemPolicy>,
    snap: Value,
    reg: StoreRegistry,
    parking: bool,
    touch_pool: Option<sqlx::PgPool>,
) -> (Arc<PolicyHandler>, Arc<RequestLog>, Arc<Capture>) {
    let store = SnapshotStore::new();
    store.install(parse("h1", snap).unwrap());
    let resolver = Arc::new(Resolver::new(src, no_llm_registry()).with_snapshots(store));
    let plaintext = Arc::new(PlaintextCache::new(Arc::new(SecretVault::new(reg))));
    let (shutdown, rx) = tokio::sync::watch::channel(false);
    std::mem::forget(shutdown);
    let hub = Hub::new();
    tokio::spawn(hub.clone().run(pool.clone(), rx.clone()));
    while !hub.is_connected() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let holds = Arc::new(
        Holds::new(
            pool.clone(),
            hub,
            Uuid::now_v7(),
            Duration::from_secs(60),
            Some(rx),
        )
        .with_park(ParkConfig {
            enabled: parking,
            threshold_secs: 30,
            ..ParkConfig::default()
        }),
    );
    let rows = Arc::new(Capture::default());
    let log = RequestLog::new(rows.clone());
    let guard = Arc::new(
        aurora_gateway::guard::Guard::new(&["127.0.0.0/8".to_owned()], Vec::new()).unwrap(),
    );
    let runner = Arc::new(aurora_gateway::lookup::Runner::new(Arc::new(
        aurora_gateway::upstream::Upstream::new(guard, None, None, Duration::from_secs(3)).unwrap(),
    )));
    let handler = Arc::new(
        PolicyHandler::new(PolicyHandlerParts {
            resolver,
            plaintext,
            log: log.clone(),
            external_url: "https://aurora.test/".into(),
            holds: Some(holds),
            touch_pool,
        })
        .with_insecure_loopback_injection(true)
        .with_card_lookups(runner),
    );
    (handler, log, rows)
}

/// A reply as read off the proxy connection.
pub struct Reply {
    pub status: u16,
    pub head: String,
    pub body: String,
}

/// Splits what was read into the status, the head and the body as it came.
pub fn parse_reply(out: &[u8]) -> Reply {
    let text = String::from_utf8_lossy(out).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Reply {
        status,
        head: head.to_owned(),
        body: body.to_owned(),
    }
}

/// The payload of a chunked body; anything else as it is.
pub fn dechunk(b: &str) -> String {
    let mut out = String::new();
    let mut rest = b;
    while let Some((len, tail)) = rest.split_once("\r\n") {
        let Ok(n) = usize::from_str_radix(len.trim(), 16) else {
            return b.to_owned();
        };
        if n == 0 || tail.len() < n {
            break;
        }
        out.push_str(&tail[..n]);
        rest = tail[n..].trim_start_matches("\r\n");
    }
    if out.is_empty() { b.to_owned() } else { out }
}

impl Reply {
    /// The same reply with its body [`dechunk`]ed.
    pub fn dechunked(mut self) -> Self {
        self.body = dechunk(&self.body);
        self
    }
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
    pub fn details(&self) -> Value {
        self.json()["error"]["details"].clone()
    }
    pub fn code(&self) -> String {
        self.json()["error"]["code"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    }
    /// `error.details.reason`.
    pub fn reason(&self) -> String {
        self.details()["reason"].as_str().unwrap_or("").to_owned()
    }
    pub fn header(&self, name: &str) -> Option<String> {
        self.head.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_owned())
        })
    }
}
