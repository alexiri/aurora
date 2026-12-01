//! The fake connector: SDK [`Connector`] implementation over [`Platform`].

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use aurora_channels::{Capability, CapabilitySet, Content, FallbackContext, render_card};
use aurora_connector_sdk::{
    ClientError, Connector, ConnectorError, CoreClient, EventAck, EventSink, IntegrationHandle,
};
use aurora_protocol::common::Validate;
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::platform::{FakeSpace, FakeUser, Platform, PostedMessage, to_platform_text};
pub use crate::tracker::{ADDRESSED, OPEN_CAPABILITIES};

/// Capability names the fake declares by default.
pub const DEFAULT_CAPABILITIES: &[&str] = &[
    "threads",
    "edits",
    "buttons",
    "menus",
    "text_input",
    "reactions",
    "ephemeral",
    "presence_dedicated",
    "presence_shared",
    "email_verified",
    "commands",
    "history",
    "files",
    "native_status",
    "user_tokens",
];

pub const MESSAGE_MAX_CHARS: u32 = 16_000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct FakeConnector {
    pub platform: Arc<Mutex<Platform>>,
    names: Vec<String>,
    caps: CapabilitySet,
    sinks: Arc<Mutex<BTreeMap<Uuid, EventSink>>>,
    pub(crate) core: Mutex<Option<Arc<CoreClient>>>,
    publisher: String,
    /// Run by the connector host: the manifest carries `instance_setup`.
    managed: bool,
    /// The issue-tracker mode (`open_spaces`, `dm: false`, `addressed`).
    open: bool,
    pub(crate) presences: Arc<Mutex<BTreeMap<Uuid, Presence>>>,
}

/// Type id of the fake connector (`package.id`).
pub const TYPE_ID: &str = "fake";

impl Default for FakeConnector {
    fn default() -> Self {
        Self::new(DEFAULT_CAPABILITIES)
    }
}

impl FakeConnector {
    /// A connector declaring exactly the capabilities in `names`.
    pub fn new(names: &[&str]) -> Self {
        let caps = CapabilitySet::new(names.iter().filter_map(|n| Capability::from_wire(n).ok()));
        Self {
            platform: Arc::new(Mutex::new(Platform::default())),
            names: names.iter().map(|s| (*s).to_owned()).collect(),
            caps,
            sinks: Arc::new(Mutex::new(BTreeMap::new())),
            core: Mutex::new(None),
            publisher: "aurora".into(),
            managed: false,
            open: false,
            presences: Self::presence_map(),
        }
    }

    /// The fake as an issue tracker declaring `names` (default: [`OPEN_CAPABILITIES`]) plus
    /// `open_spaces`, `dm: false` and `addressed`.
    pub fn open_spaces(names: &[&str]) -> Self {
        let mut f = Self::new(names);
        f.open = true;
        f
    }

    /// Whether this fake runs as an issue tracker.
    pub fn is_open_spaces(&self) -> bool {
        self.open
    }

    /// `space` as this fake reports it: a tracker's projects have no member count (C-1226).
    pub(crate) fn space_wire(&self, space: &FakeSpace) -> Space {
        let mut wire = space.wire();
        if self.open {
            wire.member_count = None;
        }
        wire
    }

    /// `instance_setup` of the managed fake: one `secret` and one `generated_secret` field so
    /// the e2e run exercises both (13 §3.1).
    pub fn instance_setup() -> InstanceSetup {
        InstanceSetup {
            fields: vec![
                json!({"name": "nickname", "label": "Nickname", "type": "text",
                    "required": false, "default": "fake"}),
                json!({"name": "api_key", "label": "Platform API key", "type": "secret",
                    "required": true}),
                json!({"name": "signing_key", "label": "Signing key",
                    "type": "generated_secret", "required": false}),
            ],
        }
    }

    /// The manifest the connector host announces for this type.
    pub fn catalogue_manifest() -> ConnectorManifest {
        Self::default().managed().manifest()
    }

    /// Marks this instance as run by the connector host.
    pub fn managed(mut self) -> Self {
        self.managed = true;
        self
    }

    /// The instance for a managed assignment: the settings are validated, never echoed.
    pub fn from_assignment(
        settings: &Value,
        secrets: &BTreeMap<String, String>,
    ) -> Result<Self, String> {
        for name in ["api_key", "signing_key"] {
            if secrets.get(name).is_none_or(|v| v.is_empty()) {
                return Err(format!("secret `{name}` is missing"));
            }
        }
        if let Some(v) = settings.get("nickname")
            && !v.is_null()
            && !v.is_string()
        {
            return Err("setting `nickname` must be a string".into());
        }
        Ok(Self::default().managed())
    }

    /// Manifest publisher (default `aurora`, which the core reserves for the project key: a
    /// core that verifies the manifest signature needs another, trusted publisher).
    pub fn with_publisher(mut self, publisher: &str) -> Self {
        self.publisher = publisher.to_owned();
        self
    }

    /// The names this connector declares as capabilities.
    pub fn capability_names(&self) -> &[String] {
        &self.names
    }

    fn core_client(&self) -> Result<Arc<CoreClient>, OpError> {
        lock(&self.core)
            .clone()
            .ok_or_else(|| OpError::new(ErrorCode::Unavailable, "not connected to a core"))
    }

    /// Posts an inbound event through the SDK sink of `integration` (or the
    /// first open one) and waits for the core's answer.
    pub async fn post_event<T: serde::Serialize>(
        &self,
        integration: Option<Uuid>,
        kind: EventKind,
        payload: &T,
    ) -> Result<EventAck, String> {
        self.post_event_with_id(integration, kind, payload, None)
            .await
    }

    /// Like [`Self::post_event`] with a caller-chosen platform event id (a
    /// redelivered platform event carries the same id).
    pub async fn post_event_with_id<T: serde::Serialize>(
        &self,
        integration: Option<Uuid>,
        kind: EventKind,
        payload: &T,
        event_id: Option<String>,
    ) -> Result<EventAck, String> {
        let (id, sink) = {
            let g = lock(&self.sinks);
            let pick = match integration {
                Some(i) => g.get(&i).map(|s| (i, s.clone())),
                None => g.iter().next().map(|(i, s)| (*i, s.clone())),
            };
            pick.ok_or("no open integration")?
        };
        let event_id = match event_id {
            Some(id) => id,
            None => lock(&self.platform).next_id("fake-ev-"),
        };
        let ev =
            InboundEvent::new(event_id, id, kind, now(), payload).map_err(|e| e.to_string())?;
        sink.post(ev).await.map_err(|e| e.to_string())
    }

    /// A platform-side "link my account" action: asks the core for a sign-in
    /// link for `user_ref` (`POST /link-start`) on `integration` (or the first open one).
    pub async fn link_start(
        &self,
        integration: Option<Uuid>,
        user_ref: &str,
    ) -> Result<LinkStartResponse, String> {
        let id = match integration {
            Some(i) => i,
            None => *lock(&self.sinks)
                .keys()
                .next()
                .ok_or("no open integration")?,
        };
        let client = lock(&self.core).clone().ok_or("not connected to a core")?;
        client
            .link_start(&LinkStartRequest {
                integration_id: id,
                platform_user_ref: user_ref.to_owned(),
            })
            .await
            .map_err(|e| e.to_string())
    }

    pub fn open_integrations(&self) -> Vec<Uuid> {
        lock(&self.sinks).keys().copied().collect()
    }

    fn fail(&self, p: &mut Platform, kind: &OpKind) -> Option<OpError> {
        if p.failures.dead_credentials {
            return Some(OpError::new(
                ErrorCode::CredentialDead,
                "credentials are dead",
            ));
        }
        if p.failures.rate_limit_next > 0 {
            p.failures.rate_limit_next -= 1;
            let mut e = OpError::new(ErrorCode::RateLimited, "slow down");
            e.retry_after_secs = Some(p.failures.rate_limit_retry_after_secs.unwrap_or(1));
            return Some(e);
        }
        if p.failures.unavailable_next > 0 {
            p.failures.unavailable_next -= 1;
            return Some(OpError::new(
                ErrorCode::Unavailable,
                format!("{} unavailable", kind.as_str()),
            ));
        }
        None
    }

    fn need(&self, c: Capability) -> Result<(), OpError> {
        if self.caps.has(&c) {
            Ok(())
        } else {
            Err(OpError::new(
                ErrorCode::Unsupported,
                format!("capability {} not declared", c.as_str()),
            ))
        }
    }

    fn render(
        &self,
        p: &Platform,
        content: &Value,
    ) -> Result<(String, Option<aurora_channels::Card>), OpError> {
        let c: Content = serde_json::from_value(content.clone())
            .map_err(|e| OpError::new(ErrorCode::Invalid, e.to_string()))?;
        // (P4-NARR, C-847) A narration card renders as plain lines, defused like any platform text.
        if let Some(n) = &c.narration {
            use aurora_channels::NarrationStatus as S;
            let header = match n.status {
                S::Running => "Working on it",
                S::Done => "Done",
                S::Failed | S::Stopped => "Stopped",
            };
            let mut text = if n.collapsed {
                format!(
                    "{header} - {} steps, {} failed",
                    n.step_count.unwrap_or(0),
                    n.failed_count.unwrap_or(0)
                )
            } else {
                let mut t = header.to_owned();
                for s in &n.steps {
                    t.push_str(&format!("\n- {}: {:?}", s.name, s.status));
                }
                if n.earlier > 0 {
                    t.push_str(&format!("\n- {} earlier", n.earlier));
                }
                t
            };
            text = to_platform_text(&text, p);
            return Ok((text, None));
        }
        let mut text = c
            .text
            .as_deref()
            .map(|t| to_platform_text(t, p))
            .unwrap_or_default();
        let mut card = None;
        if let Some(cd) = &c.card {
            cd.validate()
                .map_err(|e| OpError::new(ErrorCode::Invalid, e.to_string()))?;
            let r = render_card(cd, &self.caps, &FallbackContext::default());
            if let Some(extra) = r.text {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&to_platform_text(&extra, p));
            }
            card = r.card.map(|c| defuse_card(c, p));
        }
        if text.chars().count() > MESSAGE_MAX_CHARS as usize {
            return Err(OpError::new(ErrorCode::TooLarge, "message too long"));
        }
        Ok((text, card))
    }

    /// Runs one op against the platform. `Ok(None)` = effect applied but the result is lost.
    fn run(
        &self,
        op: &Operation,
        downloads: Vec<(String, Vec<u8>)>,
    ) -> Result<Option<Value>, OpError> {
        let payload = op
            .parse()
            .map_err(|e| OpError::new(ErrorCode::Invalid, e.to_string()))?;
        let mut p = lock(&self.platform);
        if let Some(e) = self.fail(&mut p, &op.kind) {
            return Err(e);
        }
        let ok = |v: Value| Ok(Some(v));
        match payload {
            // (P4-UTOK, C-854) The token's owner, or `credential_dead` for a token the platform
            // does not know (revoked, never issued).
            OpPayload::UserTokenVerify(_) => {
                self.need(Capability::UserTokens)?;
                let who = op
                    .user_credential
                    .as_deref()
                    .and_then(|t| p.person_tokens.get(t))
                    .and_then(|r| p.users.get(r))
                    .ok_or_else(|| OpError::new(ErrorCode::CredentialDead, "token rejected"))?;
                ok(json!({"platform_user_ref": who.reference, "handle": who.handle}))
            }
            OpPayload::MessagePost(mut m) => {
                // (P4-UTOK, C-857) A post as a person: their token, the footer, no ephemeral or file.
                let mut person: Option<String> = None;
                if matches!(m.sender, Sender::UserToken { .. }) {
                    self.need(Capability::UserTokens)?;
                    if m.ephemeral_to.is_some() || !m.files.is_empty() {
                        return Err(OpError::new(
                            ErrorCode::Invalid,
                            "a post as a person has no ephemeral or file part",
                        ));
                    }
                    person = Some(
                        op.user_credential
                            .as_deref()
                            .and_then(|t| p.person_tokens.get(t))
                            .cloned()
                            .ok_or_else(|| {
                                OpError::new(ErrorCode::CredentialDead, "token rejected")
                            })?,
                    );
                    let f = m.user_footer.take().ok_or_else(|| {
                        OpError::new(ErrorCode::Invalid, "a post as a person needs its footer")
                    })?;
                    if let Some(t) = m.content.get_mut("text")
                        && let Some(s) = t.as_str()
                    {
                        *t = json!(format!(
                            "{s}\n\n_Sent by {} for {}_",
                            f.agent_name, f.owner_label
                        ));
                    }
                }
                // At-most-once in practice: honour the invisible marker on re-claim.
                if op.maybe_sent
                    && let Some(prev) = p
                        .messages
                        .iter()
                        .find(|x| x.op_marker.as_deref() == Some(m.op_marker.as_str()))
                {
                    return ok(
                        json!({"message_ref": prev.message_ref, "thread_ref": prev.thread_ref}),
                    );
                }
                let (space_ref, thread_in) = match &m.target {
                    Target::Space {
                        space_ref,
                        thread_ref,
                    } => {
                        if !p.spaces.contains_key(space_ref) {
                            return Err(OpError::new(ErrorCode::NotFound, "no such space"));
                        }
                        (space_ref.clone(), thread_ref.clone().unwrap_or_default())
                    }
                    Target::User { user_ref } => {
                        if !p.users.contains_key(user_ref) {
                            return Err(OpError::new(ErrorCode::NotFound, "no such user"));
                        }
                        (p.dm_with(user_ref), String::new())
                    }
                };
                if m.ephemeral_to.is_some() {
                    self.need(Capability::Ephemeral)?;
                }
                // (C-1181) A `reply_to` belongs to the target's thread, or nothing is posted.
                if let Some(r) = &m.reply_to {
                    let belongs = p.messages.iter().any(|x| {
                        &x.message_ref == r
                            && !x.deleted
                            && x.space_ref == space_ref
                            && (thread_in.is_empty()
                                || x.thread_ref == thread_in
                                || x.message_ref == thread_in)
                    });
                    if !belongs {
                        return Err(OpError::new(
                            ErrorCode::Invalid,
                            "reply_to is not a message of the target thread",
                        ));
                    }
                }
                let (mut text, card) = self.render(&p, &m.content)?;
                // (C-1181) A tracker that cannot reply inside a discussion, or a tag on the item
                // itself: a new comment that starts with a mention of the speaker.
                if self.open
                    && let Some(r) = &m.reply_to
                    && (!self.caps.has(&Capability::Threads) || *r == thread_in)
                    && let Some(s) = &m.mention_speaker
                {
                    text = format!("{} {text}", s.handle);
                }
                let message_ref = p.next_id("m");
                let thread_ref = self.caps.thread_ref(
                    if thread_in.is_empty()
                        && p.spaces.get(&space_ref).is_some_and(|s| s.kind != "dm")
                    {
                        message_ref.as_str()
                    } else {
                        thread_in.as_str()
                    },
                );
                let thread_ref = thread_ref.to_owned();
                let author = match &m.sender {
                    Sender::Presence { presence_id } => format!("presence-{presence_id}"),
                    Sender::Shared(_) => "shared-bot".to_owned(),
                    Sender::UserToken { .. } => person.clone().unwrap_or_default(),
                };
                for (name, bytes) in downloads {
                    p.attachments.insert((message_ref.clone(), name), bytes);
                }
                // (C-1181) An answer never shows more people than its question did. Set when the
                // comment is created: an edit keeps it.
                let visibility = m
                    .reply_to
                    .as_ref()
                    .and_then(|r| p.find(r))
                    .and_then(|x| x.visibility.clone());
                p.messages.push(PostedMessage {
                    message_ref: message_ref.clone(),
                    space_ref,
                    thread_ref: thread_ref.clone(),
                    author_ref: author,
                    text,
                    card,
                    ephemeral_to: m.ephemeral_to,
                    op_marker: Some(m.op_marker),
                    files: m.files.iter().map(|f| f.name.clone()).collect(),
                    deleted: false,
                    reactions: vec![],
                    at: now(),
                    reply_to: m.reply_to,
                    visibility,
                });
                if p.failures.lose_results > 0 {
                    p.failures.lose_results -= 1;
                    return Ok(None);
                }
                ok(json!({"message_ref": message_ref, "thread_ref": thread_ref}))
            }
            OpPayload::MessageUpdate(m) => {
                self.need(Capability::Edits)?;
                let (text, card) = self.render(&p, &m.content)?;
                let msg = p
                    .find(&m.message_ref)
                    .filter(|x| !x.deleted && x.space_ref == m.space_ref)
                    .ok_or_else(|| OpError::new(ErrorCode::NotFound, "no such message"))?;
                msg.text = text;
                msg.card = card;
                ok(json!({}))
            }
            OpPayload::MessageDelete(m) => {
                let msg = p
                    .find(&m.message_ref)
                    .filter(|x| x.space_ref == m.space_ref)
                    .ok_or_else(|| OpError::new(ErrorCode::NotFound, "no such message"))?;
                msg.deleted = true;
                ok(json!({}))
            }
            OpPayload::ReactionAdd(r) | OpPayload::ReactionRemove(r) => {
                self.need(Capability::Reactions)?;
                let add = op.kind == OpKind::ReactionAdd;
                let by = match &r.sender {
                    Sender::Presence { presence_id } => format!("presence-{presence_id}"),
                    Sender::Shared(_) | Sender::UserToken { .. } => "shared-bot".to_owned(),
                };
                let msg = p
                    .find(&r.message_ref)
                    .ok_or_else(|| OpError::new(ErrorCode::NotFound, "no such message"))?;
                let entry = (r.emoji, by);
                if add {
                    if !msg.reactions.contains(&entry) {
                        msg.reactions.push(entry);
                    }
                } else {
                    msg.reactions.retain(|x| *x != entry);
                }
                ok(json!({}))
            }
            OpPayload::StatusSet(s) | OpPayload::StatusClear(s) => {
                self.need(Capability::NativeStatus)?;
                let key = format!("{}|{}", s.space_ref, s.thread_ref.unwrap_or_default());
                if op.kind == OpKind::StatusSet {
                    p.working.insert(key);
                } else {
                    p.working.remove(&key);
                }
                ok(json!({}))
            }
            // Handled asynchronously in `execute` (needs the core client).
            OpPayload::FileFetch(_) => Err(OpError::new(
                ErrorCode::Invalid,
                "file.fetch is executed asynchronously",
            )),
            OpPayload::UserLookup(l) => {
                let users: Vec<Value> = p
                    .users
                    .values()
                    .filter(|u| match (&l.user_ref, &l.query) {
                        (Some(r), _) => &u.reference == r,
                        (None, Some(q)) => {
                            let q = q.to_lowercase();
                            u.handle.to_lowercase().contains(&q)
                                || u.display_name.to_lowercase().contains(&q)
                        }
                        (None, None) => true,
                    })
                    .take(l.limit.unwrap_or(25) as usize)
                    .map(user_json)
                    .collect();
                if l.user_ref.is_some() && users.is_empty() {
                    return Err(OpError::new(ErrorCode::NotFound, "no such user"));
                }
                ok(json!({"users": users}))
            }
            OpPayload::SpacesList(l) => {
                let spaces: Vec<Value> = p
                    .spaces
                    .values()
                    .filter(|s| {
                        l.query
                            .as_ref()
                            .is_none_or(|q| s.label.to_lowercase().contains(&q.to_lowercase()))
                    })
                    .take(l.limit as usize)
                    .map(|s| json!(self.space_wire(s)))
                    .collect();
                ok(json!({"spaces": spaces}))
            }
            OpPayload::SpaceInfo(i) => {
                let s = p
                    .spaces
                    .get(&i.space_ref)
                    .ok_or_else(|| OpError::new(ErrorCode::NotFound, "no such space"))?;
                ok(json!({"space": self.space_wire(s)}))
            }
            OpPayload::SpaceMembers(m) => {
                let s = p
                    .spaces
                    .get(&m.space_ref)
                    .ok_or_else(|| OpError::new(ErrorCode::NotFound, "no such space"))?;
                let users: Vec<Value> = s
                    .members
                    .iter()
                    .filter_map(|r| p.users.get(r))
                    .map(user_json)
                    .collect();
                ok(json!({"users": users}))
            }
            OpPayload::HistoryRead(h) => {
                self.need(Capability::History)?;
                h.validate()
                    .map_err(|e| OpError::new(ErrorCode::Invalid, e.to_string()))?;
                if !p.spaces.contains_key(&h.space_ref) {
                    return Err(OpError::new(ErrorCode::NotFound, "no such space"));
                }
                let mut msgs: Vec<&PostedMessage> = p
                    .messages
                    .iter()
                    .filter(|m| {
                        m.space_ref == h.space_ref && !m.deleted && m.ephemeral_to.is_none()
                    })
                    .filter(|m| h.thread_ref.as_ref().is_none_or(|t| &m.thread_ref == t))
                    .collect();
                if let Some(b) = &h.before
                    && let Some(i) = msgs.iter().position(|m| &m.message_ref == b)
                {
                    msgs.truncate(i);
                }
                // (C-1181) The description of an item (open spaces) is the thread's first message
                // without `after`, and never part of an answer to one.
                let description = h
                    .thread_ref
                    .as_ref()
                    .filter(|t| self.open && p.items.contains_key(*t));
                let found = h
                    .after
                    .as_ref()
                    .and_then(|a| msgs.iter().position(|m| &m.message_ref == a));
                if let Some(i) = found {
                    msgs.drain(..=i);
                }
                let first = match description {
                    Some(d) => {
                        let i = msgs.iter().position(|m| &m.message_ref == d);
                        let d = i.map(|i| msgs.remove(i));
                        d.filter(|_| h.after.is_none())
                    }
                    None => None,
                };
                let room = (h.limit as usize).saturating_sub(usize::from(first.is_some()));
                let start = msgs.len().saturating_sub(room);
                let messages: Vec<Value> = first
                    .into_iter()
                    .chain(msgs[start..].iter().copied())
                    .map(|m| {
                        let handle = p.users.get(&m.author_ref).map(|u| format!("@{}", u.handle));
                        json!({
                            "message_ref": m.message_ref,
                            "author": {"ref": m.author_ref, "kind": "bot",
                                       "display_name": m.author_ref, "handle": handle},
                            "text": m.text, "at": m.at
                        })
                    })
                    .collect();
                ok(json!({"messages": messages}))
            }
            OpPayload::PresenceProvision(a) => {
                let reference = p.next_id("bot");
                let handle = a.agent.handle;
                p.upsert_user(FakeUser {
                    reference: reference.clone(),
                    display_name: a.agent.name,
                    handle: handle.clone(),
                    email: None,
                    email_verified: false,
                    is_bot: true,
                });
                ok(json!({
                    "platform_user_ref": reference, "handle": handle,
                    "credentials": {"token": format!("fake-bot-token-{reference}")}
                }))
            }
            OpPayload::PresenceDeprovision(c) => {
                // Self-contained (RFE-024): payload + `credentials` alone, no integration
                // lookup (it may be gone and never owned by this replica).
                // A tracker account is a person's to remove: nothing happens on the platform
                // (C-1185; the op of a connection-backed presence carries no credential).
                // (C-1233) Nor for a pasted account: it is not Aurora's.
                if self.open || c.origin == Some(PresenceOrigin::Pasted) {
                    return ok(json!({}));
                }
                let token = op
                    .credentials
                    .as_ref()
                    .and_then(|v| v.get("token"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if token.is_empty() {
                    return Err(OpError::new(
                        ErrorCode::Forbidden,
                        "the operation carries no credentials",
                    ));
                }
                if token == "dead" {
                    return Err(OpError::new(ErrorCode::CredentialDead, "token rejected"));
                }
                match p.users.remove(&c.platform_user_ref) {
                    Some(_) => ok(json!({})),
                    None => Err(OpError::new(ErrorCode::NotFound, "unknown bot")),
                }
            }
            OpPayload::PresenceRename(c) | OpPayload::PresenceSetIcon(c) => {
                let _ = c;
                ok(json!({}))
            }
            OpPayload::CredentialsValidate(c) if self.open => {
                let mut out = crate::tracker::validate(&p, &c)?;
                // (C-1233) Pasted presence fields: the account they belong to.
                if op.presence_id.is_some() && out.get("presence").is_some() {
                    let account = &out["presence"];
                    out["presence_identity"] = json!({
                        "platform_user_ref": account["platform_user_ref"],
                        "handle": account["handle"],
                    });
                }
                ok(out)
            }
            OpPayload::CredentialsValidate(c) if op.presence_id.is_some() => {
                ok(validate_pasted(&p, &c)?)
            }
            OpPayload::CredentialsValidate(c) => {
                let token = c
                    .credentials
                    .get("token")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if token.is_empty() || token == "dead" {
                    return Err(OpError::new(ErrorCode::CredentialDead, "token rejected"));
                }
                // Probe (C-710): no side effects; the fake's "teams" are two fixed choices, and
                // `{"token": .., "no_probe": true}` makes it behave as a connector without probe.
                if c.is_probe() {
                    if c.credentials.get("no_probe").and_then(Value::as_bool) == Some(true) {
                        return Err(OpError::new(ErrorCode::Unsupported, "probe not supported"));
                    }
                    return ok(json!({
                        "tenant_ref": "", "tenant_label": "Fake Workspace",
                        "choices": {"team": [
                            {"value": "T1", "label": "Fake Team One"},
                            {"value": "T2", "label": "Fake Team Two"}]},
                        "warnings": ["Fake connector: no admin token."]
                    }));
                }
                let mut res =
                    json!({"tenant_ref": "fake-tenant", "tenant_label": "Fake Workspace"});
                // `{"token": .., "shared_bot": true}` provisions the integration's shared bot.
                if c.credentials.get("shared_bot").and_then(Value::as_bool) == Some(true) {
                    res["shared_bot"] = json!({
                        "platform_user_ref": "B1", "handle": "daneel", "display_name": "Daneel"
                    });
                }
                ok(res)
            }
            OpPayload::Other => Err(OpError::new(
                ErrorCode::Unsupported,
                "unknown operation kind",
            )),
        }
    }
}

/// (C-1233) A pasted account token (`credentials.bot_token`): the account it belongs to, with
/// whether it is a bot. The integration's shared bot is refused.
fn validate_pasted(p: &Platform, op: &CredentialsValidateOp) -> Result<Value, OpError> {
    let account = op
        .credentials
        .get("bot_token")
        .and_then(Value::as_str)
        .and_then(|t| p.account_tokens.get(t))
        .and_then(|t| p.users.get(&t.user_ref))
        .ok_or_else(|| OpError::new(ErrorCode::CredentialDead, "token rejected"))?;
    let shared = op.config.get("_shared_bot_refs").and_then(Value::as_array);
    if shared.is_some_and(|refs| {
        refs.iter()
            .any(|r| r.as_str() == Some(account.reference.as_str()))
    }) {
        return Err(OpError::new(
            ErrorCode::BotInUse,
            "the account is already in use",
        ));
    }
    Ok(json!({
        "tenant_ref": "fake-tenant",
        "presence_identity": {
            "platform_user_ref": account.reference, "handle": account.handle,
            "is_bot": account.is_bot,
        },
    }))
}

fn user_json(u: &FakeUser) -> Value {
    json!({
        "ref": u.reference, "display_name": u.display_name, "handle": u.handle,
        "email": u.email, "email_verified": u.email_verified, "is_bot": u.is_bot
    })
}

/// Seconds since the epoch as RFC 3339 (UTC).
pub fn now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // civil-from-days (Howard Hinnant)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[async_trait]
impl Connector for FakeConnector {
    fn manifest(&self) -> ConnectorManifest {
        let mut capabilities: BTreeMap<String, Value> = self
            .names
            .iter()
            .map(|n| (n.clone(), Value::Bool(true)))
            .collect();
        if capabilities.contains_key("files") {
            capabilities.insert(
                "files".into(),
                json!({"max_bytes": 52_428_800, "max_count": 10}),
            );
        }
        if self.open {
            capabilities.insert("dm".into(), Value::Bool(false));
            capabilities.insert("open_spaces".into(), Value::Bool(true));
            capabilities.insert("addressed".into(), json!(ADDRESSED));
        }
        // (C-1233) The chat fake creates a bot, or takes an existing account's pasted token.
        let mut dedicated = json!({"fields_optional": true, "fields": [
            {"name": "bot_token", "label": "Bot access token", "type": "secret",
             "required": true}]});
        if self.open {
            dedicated = json!({"fields": [
                {"name": "token", "label": "Access token", "type": "secret", "required": true}]});
            if self.managed {
                dedicated["connection"] = crate::tracker::presence_connection();
            }
        }
        ConnectorManifest {
            package: ManifestPackage {
                id: "fake".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                contract: 1,
                publisher: self.publisher.clone(),
            },
            about: ManifestAbout {
                name: "Fake".into(),
                icon_png_b64: None,
                setup_guide_md: Some("Test-only simulated platform.".into()),
            },
            capabilities,
            // `team` demonstrates `choices: "from_validate"` (C-710); optional so existing
            // integrations of the fake stay valid.
            integration_setup: if self.open {
                json!({"fields": [
                    {"name": "server_url", "label": "Server", "type": "url", "required": true,
                     "store": "config"}]})
            } else {
                json!({"fields": [
                    {"name": "team", "label": "Team", "type": "text", "required": false,
                     "store": "config", "choices": "from_validate"}]})
            },
            presence_setup: json!({"dedicated": dedicated}),
            limits: ManifestLimits {
                message_max_chars: Some(MESSAGE_MAX_CHARS),
                writes_per_space_per_minute: Some(600),
            },
            public_callbacks: vec![],
            instance_setup: self.managed.then(Self::instance_setup),
            doorbell: None,
        }
    }

    async fn open_integration(
        &self,
        integration: Integration,
        presences: Vec<Presence>,
        sink: EventSink,
    ) -> Result<IntegrationHandle, ConnectorError> {
        self.remember_presences(integration.id, presences);
        let handle = IntegrationHandle::new(integration.id);
        lock(&self.sinks).insert(integration.id, sink);
        let sinks = self.sinks.clone();
        let (h, id) = (handle.clone(), integration.id);
        tokio::spawn(async move {
            h.closed().await;
            lock(&sinks).remove(&id);
        });
        Ok(handle)
    }

    async fn update_integration(
        &self,
        _handle: &IntegrationHandle,
        integration: Integration,
        presences: Vec<Presence>,
    ) -> Result<(), ConnectorError> {
        self.remember_presences(integration.id, presences);
        Ok(())
    }

    async fn execute(&self, op: Operation) -> OpResult {
        if op.kind == OpKind::FileFetch {
            return match self.file_fetch(&op).await {
                Ok(data) => OpResult::ok(op.op_id, data),
                Err(e) => OpResult::err(op.op_id, e),
            };
        }
        let downloads = match self.download_outbound(&op).await {
            Ok(d) => d,
            Err(e) => return OpResult::err(op.op_id, e),
        };
        match self.run(&op, downloads) {
            Ok(Some(data)) => OpResult::ok(op.op_id, data),
            Ok(None) => std::future::pending().await,
            Err(e) => OpResult::err(op.op_id, e),
        }
    }

    fn attach_core_client(&self, client: Arc<CoreClient>) {
        *lock(&self.core) = Some(client);
    }
}

fn map_client_error(e: &ClientError) -> OpError {
    let code = match e.status() {
        Some(404) => ErrorCode::NotFound,
        Some(413) => ErrorCode::TooLarge,
        Some(400 | 422) => ErrorCode::Invalid,
        Some(403) => ErrorCode::Forbidden,
        _ => ErrorCode::Unavailable,
    };
    OpError::new(code, e.to_string())
}

impl FakeConnector {
    /// `file.fetch`: reads the platform file and uploads it to `PUT /files/{op_id}`.
    async fn file_fetch(&self, op: &Operation) -> Result<Value, OpError> {
        let OpPayload::FileFetch(f) = op
            .parse()
            .map_err(|e| OpError::new(ErrorCode::Invalid, e.to_string()))?
        else {
            return Err(OpError::new(ErrorCode::Invalid, "not a file.fetch payload"));
        };
        self.need(Capability::Files)?;
        let file = {
            let mut p = lock(&self.platform);
            if let Some(e) = self.fail(&mut p, &op.kind) {
                return Err(e);
            }
            p.files
                .get(&f.file_ref)
                .cloned()
                .ok_or_else(|| OpError::new(ErrorCode::NotFound, "no such file"))?
        };
        if file.bytes.len() as u64 > f.max_bytes {
            return Err(OpError::new(
                ErrorCode::TooLarge,
                "file exceeds the operation's max_bytes",
            ));
        }
        let client = self.core_client()?;
        let r = client
            .put_file(op.op_id, &file.name, &file.content_type, file.bytes)
            .await
            .map_err(|e| map_client_error(&e))?;
        Ok(json!(FileFetchResult {
            upload_url_used: true,
            attachment_id: r.attachment_id,
        }))
    }

    /// Downloads the outbound files of a `message.post` from `GET /files/{id}`.
    async fn download_outbound(&self, op: &Operation) -> Result<Vec<(String, Vec<u8>)>, OpError> {
        if op.kind != OpKind::MessagePost {
            return Ok(vec![]);
        }
        let Ok(OpPayload::MessagePost(m)) = op.parse() else {
            return Ok(vec![]);
        };
        if m.files.is_empty() {
            return Ok(vec![]);
        }
        self.need(Capability::Files)?;
        let client = self.core_client()?;
        let mut out = Vec::with_capacity(m.files.len());
        for f in &m.files {
            let bytes = client
                .get_file(f.attachment_id)
                .await
                .map_err(|e| map_client_error(&e))?;
            out.push((f.name.clone(), bytes.to_vec()));
        }
        Ok(out)
    }
}

/// Defuses platform broadcast syntax in every text of a card.
fn defuse_card(card: aurora_channels::Card, p: &Platform) -> aurora_channels::Card {
    use aurora_channels::Block;
    let t = |s: String| to_platform_text(&s, p);
    let blocks = card
        .blocks
        .into_iter()
        .map(|b| match b {
            Block::Header { text } => Block::Header { text: t(text) },
            Block::Text { text } => Block::Text { text: t(text) },
            Block::Context { text } => Block::Context { text: t(text) },
            Block::Fields { pairs } => Block::Fields {
                pairs: pairs
                    .into_iter()
                    .map(|mut f| {
                        f.label = t(f.label);
                        f.value = t(f.value);
                        f
                    })
                    .collect(),
            },
            Block::Link { label, url } => Block::Link {
                label: t(label),
                url,
            },
            Block::Buttons { items } => Block::Buttons {
                items: items
                    .into_iter()
                    .map(|mut i| {
                        i.label = t(i.label);
                        i
                    })
                    .collect(),
            },
            Block::Select {
                placeholder,
                options,
                token,
            } => Block::Select {
                placeholder: t(placeholder),
                options: options
                    .into_iter()
                    .map(|mut o| {
                        o.label = t(o.label);
                        o
                    })
                    .collect(),
                token,
            },
            Block::Input { label, token } => Block::Input {
                label: t(label),
                token,
            },
        })
        .collect();
    aurora_channels::Card { blocks }
}
