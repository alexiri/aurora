//! Test control API (`/fake/*`): inject platform events, read what was posted,
//! switch failures. Mounted only when explicitly enabled (test profile).

use std::sync::{Arc, Mutex, MutexGuard};

use aurora_connector_sdk::EventAck;
use aurora_protocol::connector::*;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::connector::{FakeConnector, now};
use crate::platform::{Failures, FakeFile, FakeItem, FakeSpace, FakeUser, PostedMessage};

type Ctl = State<Arc<FakeConnector>>;
type Reply = (StatusCode, Json<Value>);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn bad(msg: impl ToString) -> Reply {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": msg.to_string()})),
    )
}

fn ack_json(a: &EventAck) -> Value {
    match a {
        EventAck::Accepted => json!({"ack": "accepted"}),
        EventAck::Duplicate => json!({"ack": "duplicate"}),
        EventAck::Rejected(c) => json!({"ack": "rejected", "code": c.as_str()}),
    }
}

async fn emit<T: serde::Serialize>(
    f: &FakeConnector,
    integration: Option<Uuid>,
    kind: EventKind,
    payload: &T,
) -> Reply {
    match f.post_event(integration, kind, payload).await {
        Ok(a) => (StatusCode::OK, Json(ack_json(&a))),
        Err(e) => (StatusCode::CONFLICT, Json(json!({"error": e}))),
    }
}

pub fn router(f: Arc<FakeConnector>) -> Router {
    Router::new()
        .route("/fake/users", post(put_user))
        .route("/fake/person-tokens", post(put_person_token))
        .route("/fake/spaces", post(put_space))
        .route("/fake/messages", post(inject_message))
        .route("/fake/messages/edit", post(inject_edit))
        .route("/fake/actions", post(inject_action))
        .route("/fake/commands", post(inject_command))
        .route("/fake/bot/added", post(bot_added))
        .route("/fake/bot/removed", post(bot_removed))
        .route("/fake/presence-removed", post(presence_removed))
        .route("/fake/files", post(put_file))
        .route("/fake/attachments/{message_ref}/{name}", get(attachment))
        .route("/fake/status", get(status))
        .route("/fake/link-start", post(link_start))
        .route("/fake/posted", get(posted))
        .route("/fake/working", get(working))
        .route("/fake/failures", post(set_failures))
        .route("/fake/reset", post(reset))
        // (`open_spaces` mode, docs/13 §7)
        .route("/fake/items", post(put_item))
        .route("/fake/assign", post(assign))
        .route("/fake/account-tokens", post(put_account_token))
        .route("/fake/presences", get(list_presences))
        .route("/fake/doorbell", post(doorbell))
        .route("/fake/polls", get(polls))
        .route("/fake/rotate", post(rotate))
        .route("/fake/presence-report", post(report))
        .with_state(f)
}

#[derive(Deserialize)]
struct NewItem {
    #[serde(flatten)]
    item: FakeItem,
    reporter_ref: String,
    #[serde(default)]
    description: String,
}

async fn put_item(State(f): Ctl, Json(n): Json<NewItem>) -> Reply {
    lock(&f.platform).put_item(n.item, &n.reporter_ref, &n.description);
    (StatusCode::OK, Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct Assign {
    item_ref: String,
    actor_ref: String,
    assignee_ref: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    message_ref: Option<String>,
    #[serde(default)]
    event_id: Option<String>,
    /// Hold the tag until a poll (a doorbell) reads it.
    #[serde(default)]
    quiet: bool,
}

/// A person assigns an item to an agent account, or asks it to review or approve: the platform
/// holds the tag until a poll reads it, which happens at once unless `quiet`.
async fn assign(State(f): Ctl, Json(a): Json<Assign>) -> Reply {
    let (event_id, payload) = {
        let mut p = lock(&f.platform);
        let Some(item) = p.items.get(&a.item_ref).cloned() else {
            return bad("unknown item");
        };
        let Some(actor) = p.users.get(&a.actor_ref).cloned() else {
            return bad("unknown actor");
        };
        let Some(space) = p.spaces.get(&item.space_ref).cloned() else {
            return bad("unknown space");
        };
        let reason = a.reason.clone().unwrap_or_else(|| "assigned".to_owned());
        let (Ok(reason), Ok(kind), Ok(space_kind)) = (
            AddressReason::from_wire(&reason),
            ItemKind::from_wire(&item.kind),
            SpaceKind::from_wire(&space.kind),
        ) else {
            return bad("unknown reason or kind");
        };
        // A person's own action by the account itself is the agent's: never an event.
        if a.actor_ref == a.assignee_ref {
            return (StatusCode::OK, Json(json!({"ack": "ignored"})));
        }
        let payload = ItemAddressed {
            space: Space {
                reference: space.reference,
                kind: space_kind,
                label: space.label,
            },
            thread_ref: item.reference.clone(),
            item: Item {
                reference: item.reference,
                kind,
                title: item.title,
                url: item.url,
            },
            actor: Author {
                reference: actor.reference,
                kind: AuthorKind::Person,
                display_name: actor.display_name,
                email: None,
                email_verified: None,
                handle: Some(format!("@{}", actor.handle)),
            },
            reason,
            message_ref: a.message_ref.clone(),
            addressed_bot_ref: a.assignee_ref.clone(),
        };
        let id = a.event_id.clone().unwrap_or_else(|| p.next_id("fake-tag-"));
        match serde_json::to_value(payload) {
            Ok(v) => (id, v),
            Err(e) => return bad(e),
        }
    };
    f.queue_tag(event_id.clone(), EventKind::ItemAddressed, payload);
    if a.quiet {
        return (
            StatusCode::OK,
            Json(json!({"ack": "held", "event_id": event_id})),
        );
    }
    let mut out = json!({"event_id": event_id, "ack": "held"});
    for (id, ack) in f.poll().await {
        if id == event_id {
            out = match ack {
                Ok(a) => ack_json(&a),
                Err(e) => json!({"error": e}),
            };
            out["event_id"] = json!(event_id);
        }
    }
    (StatusCode::OK, Json(out))
}

#[derive(Deserialize)]
struct NewAccountToken {
    user_ref: String,
    #[serde(default)]
    expires_at: Option<String>,
}

async fn put_account_token(State(f): Ctl, Json(t): Json<NewAccountToken>) -> Reply {
    let mut p = lock(&f.platform);
    if !p.users.contains_key(&t.user_ref) {
        return bad("no such user");
    }
    let token = p.new_account_token(&t.user_ref, t.expires_at);
    (StatusCode::OK, Json(json!({"token": token})))
}

/// The served presences, without their credentials.
async fn list_presences(State(f): Ctl) -> Reply {
    let items: Vec<Value> = f
        .presences()
        .into_iter()
        .map(|p| {
            json!({"id": p.id, "status": p.status, "connection_id": p.connection_id,
                   "credentials_version": p.credentials_version,
                   "has_credentials": p.credentials.is_some()})
        })
        .collect();
    (StatusCode::OK, Json(json!({"presences": items})))
}

/// The public doorbell: the body is never read; it only causes a poll.
async fn doorbell(State(f): Ctl) -> Reply {
    let sent = f.doorbell().await;
    (StatusCode::OK, Json(json!({"polled": sent})))
}

async fn polls(State(f): Ctl) -> Reply {
    let p = lock(&f.platform);
    (
        StatusCode::OK,
        Json(json!({"polls": p.polls, "pending": p.pending_tags.len()})),
    )
}

#[derive(Deserialize)]
struct Rotate {
    presence_id: Uuid,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default)]
    expected_version: Option<u64>,
}

async fn rotate(State(f): Ctl, Json(r): Json<Rotate>) -> Reply {
    match f
        .rotate(r.presence_id, r.expires_at, r.expected_version)
        .await
    {
        Ok(version) => (StatusCode::OK, Json(json!({"version": version}))),
        Err(e) => (StatusCode::CONFLICT, Json(json!({"error": e}))),
    }
}

#[derive(Deserialize)]
struct Report {
    presence_id: Uuid,
    #[serde(default)]
    automatic: bool,
    #[serde(default)]
    slowed: Option<bool>,
}

async fn report(State(f): Ctl, Json(r): Json<Report>) -> Reply {
    let renewal = if r.automatic {
        TokenRenewal::Automatic
    } else {
        TokenRenewal::Manual
    };
    let poll = r.slowed.map(|slowed| PollReport {
        state: if slowed {
            PollState::Slowed
        } else {
            PollState::Normal
        },
        interval_secs: if slowed { 60 } else { 30 },
    });
    match f.report(r.presence_id, renewal, poll).await {
        Ok(()) => (StatusCode::OK, Json(json!({"ok": true}))),
        Err(e) => (StatusCode::CONFLICT, Json(json!({"error": e}))),
    }
}

async fn put_user(State(f): Ctl, Json(u): Json<FakeUser>) -> Reply {
    lock(&f.platform).upsert_user(u);
    (StatusCode::OK, Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct PersonToken {
    user_ref: String,
    /// Revoke instead of create (a later use answers `credential_dead`).
    #[serde(default)]
    revoke: Option<String>,
}

/// (P4-UTOK) Mint a personal access token for a platform user: the value the person would paste
/// into Aurora. `{"revoke": "<token>"}` kills one.
async fn put_person_token(State(f): Ctl, Json(t): Json<PersonToken>) -> Reply {
    let mut p = lock(&f.platform);
    if let Some(dead) = t.revoke {
        p.person_tokens.remove(&dead);
        return (StatusCode::OK, Json(json!({"ok": true})));
    }
    if !p.users.contains_key(&t.user_ref) {
        return bad("no such user");
    }
    let token = format!("fake-pat-{}", Uuid::now_v7().simple());
    p.person_tokens.insert(token.clone(), t.user_ref);
    (StatusCode::OK, Json(json!({"token": token})))
}

async fn put_space(State(f): Ctl, Json(s): Json<FakeSpace>) -> Reply {
    lock(&f.platform).upsert_space(s);
    (StatusCode::OK, Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct InjectMessage {
    #[serde(default)]
    integration_id: Option<Uuid>,
    /// Existing space, or omitted together with `dm_with` for a DM.
    #[serde(default)]
    space_ref: Option<String>,
    #[serde(default)]
    thread_ref: Option<String>,
    author_ref: String,
    text: String,
    #[serde(default)]
    files: Vec<FileRef>,
    /// Platform event id; omitted = a fresh one. Reusing an id redelivers the event.
    #[serde(default)]
    event_id: Option<String>,
    /// Platform message ref; omitted = a fresh one. A ref that already exists is
    /// a redelivery: the platform message is not duplicated.
    #[serde(default)]
    message_ref: Option<String>,
    /// (`open_spaces` mode) A restricted comment: `{"type", "value"}`.
    #[serde(default)]
    visibility: Option<Value>,
}

async fn inject_message(State(f): Ctl, Json(m): Json<InjectMessage>) -> Reply {
    let (payload, message_ref) = {
        let mut p = lock(&f.platform);
        let Some(author) = p.users.get(&m.author_ref).cloned() else {
            return bad("unknown author");
        };
        let space_ref = match &m.space_ref {
            Some(s) => s.clone(),
            None => p.dm_with(&m.author_ref),
        };
        let Some(space) = p.spaces.get(&space_ref).cloned() else {
            return bad("unknown space");
        };
        let message_ref = match &m.message_ref {
            Some(r) => r.clone(),
            None => p.next_id("m"),
        };
        let mut mentions = vec![];
        let mut rest = m.text.as_str();
        while let Some(i) = rest.find("<@") {
            let tail = &rest[i + 2..];
            let Some(end) = tail.find('>') else { break };
            let token = &tail[..end];
            if let Some(r) = token.strip_prefix("user:").or(token.strip_prefix("bot:")) {
                let kind = if p.is_bot(r) {
                    MentionKind::Bot
                } else {
                    MentionKind::User
                };
                mentions.push(Mention {
                    kind,
                    reference: r.to_owned(),
                    handle: Some(format!("@{r}")),
                    label: None,
                });
            } else if token == "here" {
                mentions.push(Mention {
                    kind: MentionKind::Broadcast,
                    reference: "here".into(),
                    handle: None,
                    label: None,
                });
            }
            rest = &tail[end + 1..];
        }
        let addressed = mentions
            .iter()
            .find(|x| x.kind == MentionKind::Bot)
            .map(|x| x.reference.clone())
            .or_else(|| {
                // In a DM every message is addressed to the DM's bot.
                (space.kind == "dm")
                    .then(|| {
                        p.users
                            .values()
                            .find(|u| u.is_bot)
                            .map(|u| u.reference.clone())
                    })
                    .flatten()
            })
            .unwrap_or_default();
        let payload = MessagePosted {
            space: Space {
                reference: space.reference.clone(),
                kind: SpaceKind::from_wire(&space.kind).unwrap_or(SpaceKind::Channel),
                label: space.label.clone(),
            },
            thread_ref: m.thread_ref.clone(),
            message_ref: message_ref.clone(),
            author: Author {
                reference: author.reference.clone(),
                kind: if author.is_bot {
                    AuthorKind::Bot
                } else {
                    AuthorKind::Person
                },
                display_name: author.display_name.clone(),
                email: author.email.clone(),
                email_verified: author.email.as_ref().map(|_| author.email_verified),
                handle: Some(format!("@{}", author.handle)),
            },
            text: m.text.clone(),
            bot_mentioned: mentions.iter().any(|x| x.kind == MentionKind::Bot),
            mentions,
            addressed_bot_ref: addressed,
            files: m.files.clone(),
        };
        if !p.messages.iter().any(|x| x.message_ref == message_ref) {
            p.messages.push(PostedMessage {
                message_ref: message_ref.clone(),
                space_ref,
                thread_ref: m.thread_ref.clone().unwrap_or_default(),
                author_ref: m.author_ref.clone(),
                text: m.text.clone(),
                card: None,
                ephemeral_to: None,
                op_marker: None,
                files: m.files.iter().map(|x| x.name.clone()).collect(),
                deleted: false,
                reactions: vec![],
                at: now(),
                reply_to: None,
                visibility: m.visibility.clone(),
            });
        }
        (payload, message_ref)
    };
    // (`open_spaces`) The agent account's own comment is never an event.
    if f.is_open_spaces() && f.is_own_account(&m.author_ref) {
        return (
            StatusCode::OK,
            Json(json!({"ack": "ignored", "message_ref": message_ref})),
        );
    }
    let (status, Json(mut body)) = match f
        .post_event_with_id(
            m.integration_id,
            EventKind::MessagePosted,
            &payload,
            m.event_id.clone(),
        )
        .await
    {
        Ok(a) => (StatusCode::OK, Json(ack_json(&a))),
        Err(e) => (StatusCode::CONFLICT, Json(json!({"error": e}))),
    };
    body["message_ref"] = json!(message_ref);
    (status, Json(body))
}

#[derive(Deserialize)]
struct InjectEdit {
    #[serde(default)]
    integration_id: Option<Uuid>,
    message_ref: String,
    /// `None` deletes the message.
    #[serde(default)]
    text: Option<String>,
}

async fn inject_edit(State(f): Ctl, Json(m): Json<InjectEdit>) -> Reply {
    let (space_ref, thread) = {
        let mut p = lock(&f.platform);
        let Some(msg) = p.find(&m.message_ref) else {
            return bad("unknown message");
        };
        match &m.text {
            Some(t) => msg.text = t.clone(),
            None => msg.deleted = true,
        }
        (msg.space_ref.clone(), msg.thread_ref.clone())
    };
    let payload = MessageChanged {
        space_ref,
        thread_ref: (!thread.is_empty()).then_some(thread),
        message_ref: m.message_ref,
        text: m.text.clone(),
    };
    let kind = if m.text.is_some() {
        EventKind::MessageEdited
    } else {
        EventKind::MessageDeleted
    };
    emit(&f, m.integration_id, kind, &payload).await
}

#[derive(Deserialize)]
struct InjectAction {
    #[serde(default)]
    integration_id: Option<Uuid>,
    #[serde(flatten)]
    action: ActionInvoked,
}

async fn inject_action(State(f): Ctl, Json(a): Json<InjectAction>) -> Reply {
    emit(&f, a.integration_id, EventKind::ActionInvoked, &a.action).await
}

#[derive(Deserialize)]
struct InjectCommand {
    #[serde(default)]
    integration_id: Option<Uuid>,
    #[serde(flatten)]
    command: CommandInvoked,
}

async fn inject_command(State(f): Ctl, Json(c): Json<InjectCommand>) -> Reply {
    emit(&f, c.integration_id, EventKind::CommandInvoked, &c.command).await
}

#[derive(Deserialize)]
struct BotChange {
    #[serde(default)]
    integration_id: Option<Uuid>,
    space_ref: String,
    bot_ref: String,
    #[serde(default)]
    actor_ref: Option<String>,
}

async fn bot_change(f: Arc<FakeConnector>, c: BotChange, add: bool) -> Reply {
    let space = {
        let mut p = lock(&f.platform);
        let Some(s) = p.spaces.get_mut(&c.space_ref) else {
            return bad("unknown space");
        };
        if add {
            s.members.insert(c.bot_ref.clone());
        } else {
            s.members.remove(&c.bot_ref);
        }
        Space {
            reference: s.reference.clone(),
            kind: SpaceKind::from_wire(&s.kind).unwrap_or(SpaceKind::Channel),
            label: s.label.clone(),
        }
    };
    let payload = BotMembership {
        space,
        bot_ref: c.bot_ref,
        actor_ref: c.actor_ref,
    };
    let kind = if add {
        EventKind::BotAdded
    } else {
        EventKind::BotRemoved
    };
    emit(&f, c.integration_id, kind, &payload).await
}

async fn bot_added(State(f): Ctl, Json(c): Json<BotChange>) -> Reply {
    bot_change(f, c, true).await
}

async fn bot_removed(State(f): Ctl, Json(c): Json<BotChange>) -> Reply {
    bot_change(f, c, false).await
}

#[derive(Deserialize)]
struct PresenceGone {
    #[serde(default)]
    integration_id: Option<Uuid>,
    #[serde(flatten)]
    removed: PresenceRemoved,
}

async fn presence_removed(State(f): Ctl, Json(c): Json<PresenceGone>) -> Reply {
    emit(&f, c.integration_id, EventKind::PresenceRemoved, &c.removed).await
}

#[derive(Deserialize)]
struct PostedQuery {
    #[serde(default)]
    space_ref: Option<String>,
    #[serde(default)]
    include_deleted: bool,
}

async fn posted(State(f): Ctl, Query(q): Query<PostedQuery>) -> Reply {
    let p = lock(&f.platform);
    let msgs: Vec<&PostedMessage> = p
        .messages
        .iter()
        .filter(|m| q.space_ref.as_ref().is_none_or(|s| &m.space_ref == s))
        .filter(|m| q.include_deleted || !m.deleted)
        .collect();
    (StatusCode::OK, Json(json!({"messages": msgs})))
}

/// Threads showing the working status now, as `space|thread` (empty thread for a space).
async fn working(State(f): Ctl) -> Reply {
    let p = lock(&f.platform);
    let w: Vec<&String> = p.working.iter().collect();
    (StatusCode::OK, Json(json!({"working": w})))
}

async fn set_failures(State(f): Ctl, Json(x): Json<Failures>) -> Reply {
    lock(&f.platform).failures = x;
    (StatusCode::OK, Json(json!({"ok": true})))
}

async fn reset(State(f): Ctl) -> Reply {
    *lock(&f.platform) = Default::default();
    (StatusCode::OK, Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct PutFile {
    #[serde(rename = "ref")]
    reference: String,
    name: String,
    #[serde(default = "octet")]
    content_type: String,
    /// File content as UTF-8 text.
    content: String,
}

fn octet() -> String {
    "application/octet-stream".into()
}

/// Registers a file hosted by the simulated platform (`file.fetch` downloads it).
async fn put_file(State(f): Ctl, Json(x): Json<PutFile>) -> Reply {
    lock(&f.platform).files.insert(
        x.reference,
        FakeFile {
            name: x.name,
            content_type: x.content_type,
            bytes: x.content.into_bytes(),
        },
    );
    (StatusCode::OK, Json(json!({"ok": true})))
}

/// Raw bytes of a file attached to a message the connector posted.
async fn attachment(
    State(f): Ctl,
    Path((message_ref, name)): Path<(String, String)>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    match lock(&f.platform).attachments.get(&(message_ref, name)) {
        Some(b) => (
            [(header::CONTENT_TYPE, "application/octet-stream")],
            b.clone(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Readiness and declared capabilities: `{ready, integrations, capabilities}`.
async fn status(State(f): Ctl) -> Reply {
    let open = f.open_integrations();
    (
        StatusCode::OK,
        Json(json!({
            "ready": !open.is_empty(),
            "integrations": open,
            "capabilities": f.capability_names(),
        })),
    )
}

#[derive(Deserialize)]
struct LinkReq {
    #[serde(default)]
    integration_id: Option<Uuid>,
    platform_user_ref: String,
}

/// The connector asks the core for a sign-in link (`POST /v1/connector/link-start`).
async fn link_start(State(f): Ctl, Json(r): Json<LinkReq>) -> Reply {
    match f.link_start(r.integration_id, &r.platform_user_ref).await {
        Ok(l) => (
            StatusCode::OK,
            Json(json!({"url": l.url, "expires_at": l.expires_at})),
        ),
        Err(e) => (StatusCode::CONFLICT, Json(json!({"error": e}))),
    }
}
