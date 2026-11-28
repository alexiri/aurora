//! The fake connector's `open_spaces` mode (docs/13 §7): an issue tracker. Items with a
//! description and comments, assignments, agent accounts with personal tokens, tags held until a
//! poll reads them, and the connector's two calls back to the core: the presence report and the
//! token write-back.

use std::collections::BTreeMap;

use aurora_connector_sdk::{ClientError, EventAck};
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::connector::{FakeConnector, now};
use crate::platform::{AccountToken, FakeItem, Platform, PostedMessage};

/// Capability names the tracker mode declares as `true`.
pub const OPEN_CAPABILITIES: &[&str] = &[
    "threads",
    "edits",
    "reactions",
    "history",
    "presence_dedicated",
    "files",
];

/// The `item.addressed` reasons the tracker mode sends.
pub const ADDRESSED: &[&str] = &[
    "assigned",
    "review_requested",
    "approval_requested",
    "review_submitted",
];

/// The app connection that backs a presence of the **managed** tracker fake.
pub fn presence_connection() -> Value {
    json!({"app_id": "fake-tracker", "method_id": "token",
           "credential_field": "access_token", "account_metadata": "username"})
}

fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Platform {
    /// A new item and its description (a message whose ref is the item's ref).
    pub fn put_item(&mut self, item: FakeItem, reporter: &str, description: &str) {
        let reference = item.reference.clone();
        let space_ref = item.space_ref.clone();
        self.items.insert(reference.clone(), item);
        if !self.messages.iter().any(|m| m.message_ref == reference) {
            self.messages.push(PostedMessage {
                message_ref: reference.clone(),
                space_ref,
                thread_ref: reference,
                author_ref: reporter.to_owned(),
                text: description.to_owned(),
                card: None,
                ephemeral_to: None,
                op_marker: None,
                files: vec![],
                deleted: false,
                reactions: vec![],
                at: now(),
                reply_to: None,
                visibility: None,
            });
        }
    }

    /// A new personal token of `user_ref`, optionally expiring.
    pub fn new_account_token(&mut self, user_ref: &str, expires_at: Option<String>) -> String {
        let token = format!("fake-glpat-{}", Uuid::now_v7().simple());
        self.account_tokens.insert(
            token.clone(),
            AccountToken {
                user_ref: user_ref.to_owned(),
                expires_at,
            },
        );
        token
    }
}

/// What `credentials.validate` answers in tracker mode: without a token the server alone; with
/// one, the account it belongs to.
pub fn validate(p: &Platform, op: &CredentialsValidateOp) -> Result<Value, OpError> {
    let server = op
        .config
        .get("server_url")
        .and_then(Value::as_str)
        .unwrap_or("https://tracker.test")
        .trim_end_matches('/')
        .to_owned();
    let label = server.trim_start_matches("https://").to_owned();
    let mut out = json!({"tenant_ref": server, "tenant_label": label});
    let Some(token) = op.credentials.get("token").and_then(Value::as_str) else {
        return Ok(out);
    };
    let account = p
        .account_tokens
        .get(token)
        .and_then(|t| p.users.get(&t.user_ref).map(|u| (u, t)))
        .ok_or_else(|| OpError::new(ErrorCode::CredentialDead, "token rejected"))?;
    out["presence"] = json!(ValidatedPresence {
        platform_user_ref: account.0.reference.clone(),
        handle: format!("@{}", account.0.handle),
        display_name: account.0.display_name.clone(),
        token_expires_at: account.1.expires_at.clone(),
    });
    Ok(out)
}

impl FakeConnector {
    /// The presences the core serves this connector (as of its last config poll).
    pub fn presences(&self) -> Vec<Presence> {
        lock(&self.presences).values().cloned().collect()
    }

    pub(crate) fn remember_presences(&self, integration: Uuid, presences: Vec<Presence>) {
        let mut g = lock(&self.presences);
        g.retain(|_, p| p.integration_id != integration);
        g.extend(presences.into_iter().map(|p| (p.id, p)));
    }

    /// Whether `user_ref` is the account of one of the served presences: what it writes is the
    /// agent's own and is never sent to the core.
    pub fn is_own_account(&self, user_ref: &str) -> bool {
        lock(&self.presences)
            .values()
            .any(|p| p.platform_user_ref.as_deref() == Some(user_ref))
    }

    /// A tag the platform now holds until a poll reads it.
    pub fn queue_tag(&self, event_id: String, kind: EventKind, payload: Value) {
        lock(&self.platform)
            .pending_tags
            .push((event_id, kind.as_str().to_owned(), payload));
    }

    /// One poll: every held tag is sent; the platform forgets a tag (marks it done) only once the
    /// core answered `accepted`, `duplicate` or `rejected`, so a failed send is sent again.
    pub async fn poll(&self) -> Vec<(String, Result<EventAck, String>)> {
        let tags = {
            let mut p = lock(&self.platform);
            p.polls += 1;
            p.pending_tags.clone()
        };
        let mut out = Vec::new();
        for (id, kind, payload) in tags {
            let kind = match EventKind::from_wire(&kind) {
                Ok(k) => k,
                Err(_) => continue,
            };
            let ack = self
                .post_event_with_id(None, kind, &payload, Some(id.clone()))
                .await;
            if ack.is_ok() {
                lock(&self.platform).pending_tags.retain(|t| t.0 != id);
            }
            out.push((id, ack));
        }
        out
    }

    /// A doorbell: it only makes the connector poll. Its body is never read.
    pub async fn doorbell(&self) -> usize {
        self.poll().await.len()
    }

    fn presence(&self, id: Uuid) -> Result<Presence, String> {
        lock(&self.presences)
            .get(&id)
            .cloned()
            .ok_or_else(|| "unknown presence".to_owned())
    }

    /// `POST /v1/connector/presence-report` for a presence: its token's expiry as the platform
    /// has it.
    pub async fn report(
        &self,
        presence: Uuid,
        renewal: TokenRenewal,
        poll: Option<PollReport>,
    ) -> Result<(), String> {
        let p = self.presence(presence)?;
        let token = p
            .credentials
            .as_ref()
            .and_then(|c| c.get("token"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let expires_at = token.and_then(|t| {
            lock(&self.platform)
                .account_tokens
                .get(&t)
                .and_then(|a| a.expires_at.clone())
        });
        let client = self.client()?;
        client
            .presence_report(&PresenceReport {
                presence_id: presence,
                token: Some(TokenReport {
                    expires_at,
                    renewal,
                    reason: None,
                }),
                poll,
            })
            .await
            .map_err(|e| e.to_string())
    }

    /// Rotates a presence's token: a new one on the platform, written back with a
    /// compare-and-set on `expected_version` (the served version unless given). On
    /// `409 stale_version` a person replaced the token meanwhile: theirs wins and the new one is
    /// revoked. Returns the stored version.
    pub async fn rotate(
        &self,
        presence: Uuid,
        expires_at: Option<String>,
        expected_version: Option<u64>,
    ) -> Result<u64, String> {
        let p = self.presence(presence)?;
        let connection = p.connection_id.ok_or("not a connection-backed presence")?;
        let version = expected_version
            .or(p.credentials_version)
            .ok_or("no credential version")?;
        let user = p.platform_user_ref.clone().ok_or("no account")?;
        let token = lock(&self.platform).new_account_token(&user, expires_at.clone());
        let client = self.client()?;
        let done = client
            .write_credentials(&CredentialsRequest {
                target: CredentialTarget {
                    integration_id: None,
                    presence_id: None,
                    connection_id: Some(connection),
                },
                expected_version: version,
                credentials: json!({"token": token}),
                expires_at,
            })
            .await;
        match done {
            Ok(r) => Ok(r.version),
            Err(e) => {
                if matches!(&e, ClientError::Status { status: 409, .. }) {
                    lock(&self.platform).account_tokens.remove(&token);
                }
                Err(e.to_string())
            }
        }
    }

    fn client(&self) -> Result<std::sync::Arc<aurora_connector_sdk::CoreClient>, String> {
        lock(&self.core)
            .clone()
            .ok_or_else(|| "not connected to a core".to_owned())
    }

    pub(crate) fn presence_map() -> std::sync::Arc<std::sync::Mutex<BTreeMap<Uuid, Presence>>> {
        Default::default()
    }
}
