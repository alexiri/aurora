//! What the secret-grant pipeline and hold tests share: a counting secret store, the secret row,
//! its grant and the request's proxy credential.

use async_trait::async_trait;
use aurora_config::{LlmSection, SecretsSection};
use aurora_core::Secret;
use aurora_db::repo::gateway::{PolicyRuleRow, SecretMetaRow};
use aurora_secrets::{
    MemoryStore, SealContext, SecretRef, SecretStore, StoreCapabilities, StoreHealth, StoreRegistry,
};
use base64::Engine;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use uuid::Uuid;

/// Counts reads, delegates to a memory store.
struct Counting {
    inner: Arc<MemoryStore>,
    gets: Arc<AtomicUsize>,
}

#[async_trait]
impl SecretStore for Counting {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn kind(&self) -> &'static str {
        self.inner.kind()
    }
    fn capabilities(&self) -> StoreCapabilities {
        self.inner.capabilities()
    }
    async fn put(&self, c: &SealContext, p: &Secret<Vec<u8>>) -> aurora_secrets::Result<SecretRef> {
        self.inner.put(c, p).await
    }
    async fn get(&self, c: &SealContext, r: &SecretRef) -> aurora_secrets::Result<Secret<Vec<u8>>> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get(c, r).await
    }
    async fn delete(&self, c: &SealContext, r: &SecretRef) -> aurora_secrets::Result<()> {
        self.inner.delete(c, r).await
    }
    async fn resolve_reference(
        &self,
        c: &SealContext,
        p: &str,
        f: Option<&str>,
    ) -> aurora_secrets::Result<SecretRef> {
        self.inner.resolve_reference(c, p, f).await
    }
    async fn health(&self) -> StoreHealth {
        self.inner.health().await
    }
}

pub fn key_b64() -> String {
    base64::engine::general_purpose::STANDARD.encode([7u8; 32])
}

/// A registry with a counting memory store that holds `s3cr3t` for `org`, the ref of that value
/// and the read counter.
pub fn counting_backing(org: Uuid) -> (StoreRegistry, SecretRef, Arc<AtomicUsize>) {
    let mem = Arc::new(MemoryStore::new("mem"));
    mem.preload("k1", None, b"s3cr3t");
    mem.allow_reference(org, "*");
    let gets = Arc::new(AtomicUsize::new(0));
    let keyring =
        Arc::new(aurora_crypto::Keyring::parse(&format!("k1:{}", key_b64()), "k1").unwrap());
    let mut reg = StoreRegistry::from_config(&SecretsSection::default(), keyring).unwrap();
    reg.register(Arc::new(Counting {
        inner: mem,
        gets: gets.clone(),
    }));
    let vref = SecretRef::ext("mem", "k1", None, "1").unwrap();
    (reg, vref, gets)
}

pub fn rule(name: &str, action: &str, targets: Value, extra: Value) -> PolicyRuleRow {
    let mut r = PolicyRuleRow {
        logical_id: Uuid::now_v7(),
        name: name.into(),
        enabled: true,
        identities: json!([]),
        targets,
        action: action.into(),
        require_approval: false,
        approval_timeout_secs: None,
        rate_limit: None,
        conditions: json!([]),
    };
    if let Some(v) = extra.get("rate_limit") {
        r.rate_limit = Some(v.clone());
    }
    if let Some(v) = extra.get("conditions") {
        r.conditions = v.clone();
    }
    r
}

/// A workspace secret for host `127.0.0.1`.
pub fn secret(ws: Uuid, name: &str, injection: Value, vref: &SecretRef) -> SecretMetaRow {
    SecretMetaRow {
        id: Uuid::now_v7(),
        workspace_id: Some(ws),
        name: name.into(),
        kind: "generic".into(),
        llm_provider: None,
        llm_auth_mode: None,
        llm_endpoint_id: None,
        host_pattern: "127.0.0.1".into(),
        path_pattern: None,
        injection,
        value_ref: vref.to_column(),
        value_version: 1,
        origin: None,
    }
}

pub fn allow_secret(r: &SecretMetaRow) -> PolicyRuleRow {
    rule(
        "grant",
        "allow",
        json!([{"type":"secret","id":r.id}]),
        json!({}),
    )
}

pub fn no_llm() -> LlmSection {
    LlmSection {
        enabled_providers: vec![],
        provider_preference: vec![],
        dev_upstream_overrides: Default::default(),
        endpoints: vec![],
    }
}

/// The proxy credential header line of `token`.
pub fn auth(token: &str) -> String {
    format!(
        "Proxy-Authorization: Basic {}\r\n",
        base64::engine::general_purpose::STANDARD.encode(format!("agent:{token}"))
    )
}
