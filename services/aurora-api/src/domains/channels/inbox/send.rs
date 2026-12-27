//! Outbound helpers of the inbox, commands and mirror: the integration's effective
//! capabilities and typed operation builders (docs/13 §4.2, §4.5).

use crate::domains::channels::{capability_enabled, has_dm};
use crate::domains::connectors::ops::{self, NewOp};
use aurora_channels::{Capability, CapabilitySet, Content};
use aurora_core::{ApiError, sanitize};
use aurora_db::DbError;
use aurora_db::repo::channel_integrations::IntegrationRow;
use aurora_db::repo::channel_ops::{SPACE_CHECK, SPEAKS_FOR};
use aurora_protocol::connector::{
    MentionSpeaker, MessagePostOp, MessageUpdateOp, OutFile, ReactionOp, Sender, Space, StatusOp,
    Target,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const CAPABILITY_NAMES: [&str; 15] = [
    "threads",
    "edits",
    "buttons",
    "menus",
    "text_input",
    "reactions",
    "ephemeral",
    "native_status",
    "presence_dedicated",
    "presence_shared",
    "user_tokens",
    "email_verified",
    "files",
    "commands",
    "history",
];

/// An integration with the capabilities it effectively has: the connector manifest's, narrowed
/// by what `credentials.validate` reported (`config._capabilities`).
#[derive(Clone)]
pub struct Ctx {
    pub integ: IntegrationRow,
    pub caps: CapabilitySet,
    pub manifest: Option<Value>,
    speaks_for: Option<Uuid>,
    asks_first: Option<Uuid>,
}

impl Ctx {
    pub fn new(integ: IntegrationRow, manifest: Option<Value>) -> Self {
        let caps = CapabilitySet::new(CAPABILITY_NAMES.iter().filter_map(|n| {
            capability_enabled(manifest.as_ref(), &integ.config, n)
                .then(|| Capability::from_wire(n).ok())
                .flatten()
        }));
        Self {
            integ,
            caps,
            manifest,
            speaks_for: None,
            asks_first: None,
        }
    }

    /// [`Ctx::new`] with the manifest the integration's connector has now.
    pub async fn load<'e>(
        exec: impl sqlx::PgExecutor<'e>,
        integ: IntegrationRow,
    ) -> Result<Self, DbError> {
        let manifest = aurora_db::repo::connectors::get(exec, &integ.connector_id)
            .await?
            .and_then(|c| crate::domains::connectors::effective_manifest(&c));
        Ok(Self::new(integ, manifest))
    }

    /// What is posted through this is **held** until the question about its space has been
    /// answered for `agent` (13 §5.15): it is a post of a turn nothing in that space started.
    /// For posts and the working status only; a removal is never held.
    #[must_use]
    pub fn asking_first(mut self, agent: Uuid) -> Self {
        self.asks_first = Some(agent);
        self
    }

    /// What is posted through this speaks **for the agent** (its answers, cards, narration,
    /// tool posts), not as the platform: on an instance integration such an op is dropped
    /// while the agent's organization is not served (13 §5.14 *Not served*).
    #[must_use]
    pub fn speaking_for(mut self, agent: Uuid) -> Self {
        self.speaks_for = Some(agent);
        self
    }

    /// Mark `payload` with the agent it speaks for, where that matters, and with the question
    /// it waits for.
    pub fn mark(&self, payload: &mut Value) {
        if let Some(agent) = self.asks_first {
            payload[SPACE_CHECK] = json!([agent]);
        }
        if self.integ.is_instance()
            && let Some(agent) = self.speaks_for
        {
            payload[SPEAKS_FOR] = json!(agent);
        }
    }

    pub fn id(&self) -> Uuid {
        self.integ.id
    }

    /// (C-1182) A private channel to a person (direct message or ephemeral post).
    pub fn has_dm(&self) -> bool {
        has_dm(self.manifest.as_ref(), &self.integ.config)
    }

    /// (C-1182) Anyone on the platform can write where the agent is tagged.
    pub fn open_spaces(&self) -> bool {
        capability_enabled(self.manifest.as_ref(), &self.integ.config, "open_spaces")
    }

    /// The thread a message belongs to: collapsed without `threads`, except in open spaces,
    /// where the connector always sends the item (C-1181).
    pub fn thread_of<'a>(&self, thread_ref: &'a str) -> &'a str {
        if self.open_spaces() {
            thread_ref
        } else {
            self.caps.thread_ref(thread_ref)
        }
    }

    fn shared_field(&self, key: &str) -> Option<String> {
        self.integ
            .shared_bot
            .as_ref()?
            .get(key)?
            .as_str()
            .map(str::to_owned)
    }

    /// The shared bot's platform user.
    pub fn shared_ref(&self) -> Option<String> {
        self.shared_field("platform_user_ref")
    }

    pub fn shared_display_name(&self) -> String {
        self.shared_field("display_name")
            .unwrap_or_else(|| "the bot".to_owned())
    }

    /// The manifest's per-message character limit.
    pub fn message_max_chars(&self) -> usize {
        self.manifest
            .as_ref()
            .and_then(|m| m.pointer("/limits/message_max_chars"))
            .and_then(Value::as_u64)
            .map_or(aurora_channels::content::MAX_TEXT_CHARS, |n| {
                usize::try_from(n).unwrap_or(usize::MAX)
            })
            .min(aurora_channels::content::MAX_TEXT_CHARS)
    }
}

pub fn presence_of(s: &Sender) -> Option<Uuid> {
    match s {
        Sender::Presence { presence_id } => Some(*presence_id),
        Sender::Shared(_) | Sender::UserToken { .. } => None,
    }
}

/// `Some(thread)` only for a non-empty thread ref.
pub fn thread_opt(thread_ref: &str) -> Option<String> {
    (!thread_ref.is_empty()).then(|| thread_ref.to_owned())
}

pub fn space_target(space_ref: &str, thread_ref: &str) -> Target {
    Target::Space {
        space_ref: space_ref.to_owned(),
        thread_ref: thread_opt(thread_ref),
    }
}

pub struct Post {
    pub sender: Sender,
    pub target: Target,
    pub content: Content,
    pub files: Vec<OutFile>,
    pub ephemeral_to: Option<String>,
    pub dedupe: String,
    /// (C-1181) Set on a turn's answer, failure line and frozen line.
    pub reply: Option<ReplyTo>,
    /// (C-1282) Set only on a turn's seen-receipt placeholder.
    pub receipt: bool,
}

/// (C-1181) The message a post answers: the event that started the turn in the same thread link
/// (never taken from text) and, where the connector cannot reply inside a discussion, whom to
/// mention first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyTo {
    pub message_ref: String,
    pub speaker_handle: Option<String>,
}

fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
}

/// The wire form of `p`.
fn post_payload(p: &Post) -> Result<Value, ApiError> {
    let (reply_to, mention_speaker) = match &p.reply {
        Some(r) => (
            Some(r.message_ref.clone()),
            r.speaker_handle
                .clone()
                .map(|handle| MentionSpeaker { handle }),
        ),
        None => (None, None),
    };
    to_value(&MessagePostOp {
        reply_to,
        mention_speaker,
        receipt: p.receipt,
        target: p.target.clone(),
        sender: p.sender.clone(),
        content: to_value(&p.content)?,
        files: p.files.clone(),
        ephemeral_to: p.ephemeral_to.clone(),
        op_marker: String::new(),
        user_footer: None,
    })
}

/// Queue a `message.post` (the op engine stamps `op_marker` with the op id).
///
/// (C-1182) What is for one person (a direct message, an ephemeral post) is not sent where the
/// platform has no private channel: `None`, nothing queued. Every such post comes through here.
pub async fn post(conn: &mut PgConnection, ctx: &Ctx, p: Post) -> Result<Option<Uuid>, ApiError> {
    let for_one_person = matches!(p.target, Target::User { .. }) || p.ephemeral_to.is_some();
    if for_one_person && !ctx.has_dm() {
        tracing::debug!(
            integration_id = %ctx.id(),
            "a message for one person is not sent: this platform has no private channel"
        );
        return Ok(None);
    }
    let mut payload = post_payload(&p)?;
    ctx.mark(&mut payload);
    ops::enqueue(
        conn,
        NewOp {
            kind: "message.post".to_owned(),
            connector_id: None,
            integration_id: Some(ctx.id()),
            presence_id: presence_of(&p.sender),
            payload,
            dedupe_key: Some(p.dedupe),
        },
    )
    .await
    .map(Some)
}

/// Queue `p` as an edit of the message `message_ref` in `space_ref`. The op keeps the whole post
/// ([`ops::REPOST_KEY`], never handed to the connector): if the edit fails, it is posted anew
/// under `repost_dedupe`, with the same target and `reply_to`.
pub async fn edit_into(
    conn: &mut PgConnection,
    ctx: &Ctx,
    p: Post,
    space_ref: &str,
    message_ref: &str,
    repost_dedupe: String,
) -> Result<Uuid, ApiError> {
    let mut payload = to_value(&MessageUpdateOp {
        space_ref: space_ref.to_owned(),
        message_ref: message_ref.to_owned(),
        sender: p.sender.clone(),
        content: to_value(&p.content)?,
    })?;
    let mut repost = post_payload(&p)?;
    ctx.mark(&mut repost);
    payload[ops::REPOST_KEY] = json!({"dedupe_key": repost_dedupe, "post": repost});
    enqueue_kind(conn, ctx, "message.update", &p.sender, payload, p.dedupe).await
}

/// The platform-voice text of [`say`], [`private`] and [`direct`].
#[derive(Debug, Clone, Copy)]
pub enum Line<'a> {
    /// A prompt, an announcement, the outcome of something that worked.
    Info(&'a str),
    /// (C-1285) Tells a person that something did not work.
    Notice(&'a str),
}

impl<'a> Line<'a> {
    fn text(self) -> &'a str {
        match self {
            Self::Info(t) | Self::Notice(t) => t,
        }
    }

    /// `text` (this line's, possibly prefixed) as content in this line's voice.
    fn content(self, text: &str) -> Content {
        match self {
            Self::Info(_) => Content::platform(text),
            Self::Notice(_) => Content::notice(text),
        }
    }
}

/// A platform-voice message in the thread everybody sees.
pub async fn say(
    conn: &mut PgConnection,
    ctx: &Ctx,
    sender: &Sender,
    space_ref: &str,
    thread_ref: &str,
    line: Line<'_>,
    dedupe: String,
) -> Result<(), ApiError> {
    post(
        conn,
        ctx,
        Post {
            sender: sender.clone(),
            target: space_target(space_ref, thread_ref),
            content: line.content(line.text()),
            files: Vec::new(),
            ephemeral_to: None,
            dedupe,
            reply: None,
            receipt: false,
        },
    )
    .await
    .map(|_| ())
}

/// What a private notice sent as a DM says about the space it concerns (docs/13 §4.5), or
/// `None` when the DM already *is* that space (FIX-128). Only ever the space's human label: a raw
/// space id (`<#space:ID>`, a platform's internal DM channel name) is meaningless to people.
pub fn notice_prefix(space: &Space, system_line: bool) -> Option<String> {
    let label: String = sanitize::label(&space.label)
        .chars()
        .filter(|c| !matches!(c, '<' | '>'))
        .collect();
    // In a system line the space's name, which people choose, is only text.
    let label = match system_line {
        true => sanitize::markdown_inert(label.trim(), 80),
        false => label.trim().to_owned(),
    };
    match space.kind.as_str() {
        "dm" => None,
        _ if label.is_empty() => None,
        "group_dm" => Some(format!("In your group message with {label}:")),
        _ => Some(format!("In #{label}:")),
    }
}

/// A platform-voice message for one person: ephemeral where the platform has it, otherwise a
/// DM that names the space it concerns unless it is sent in that very DM (docs/13 §4.5).
#[allow(clippy::too_many_arguments)]
pub async fn private(
    conn: &mut PgConnection,
    ctx: &Ctx,
    sender: &Sender,
    space: &Space,
    thread_ref: &str,
    user_ref: &str,
    line: Line<'_>,
    dedupe: String,
) -> Result<(), ApiError> {
    use aurora_channels::capability::PrivateNotice;
    let (target, ephemeral_to, text) = match ctx.caps.private_notice() {
        PrivateNotice::Ephemeral => (
            space_target(&space.reference, thread_ref),
            Some(user_ref.to_owned()),
            line.text().to_owned(),
        ),
        PrivateNotice::DirectMessage => (
            Target::User {
                user_ref: user_ref.to_owned(),
            },
            None,
            match notice_prefix(space, matches!(line, Line::Notice(_))) {
                Some(p) => format!("{p} {}", line.text()),
                None => line.text().to_owned(),
            },
        ),
    };
    post(
        conn,
        ctx,
        Post {
            sender: sender.clone(),
            target,
            content: line.content(&text),
            files: Vec::new(),
            ephemeral_to,
            dedupe,
            reply: None,
            receipt: false,
        },
    )
    .await
    .map(|_| ())
}

/// A DM to a person (nothing where the platform has no private channel, see [`post`]).
pub async fn direct(
    conn: &mut PgConnection,
    ctx: &Ctx,
    sender: &Sender,
    user_ref: &str,
    line: Line<'_>,
    dedupe: String,
) -> Result<(), ApiError> {
    post(
        conn,
        ctx,
        Post {
            sender: sender.clone(),
            target: Target::User {
                user_ref: user_ref.to_owned(),
            },
            content: line.content(line.text()),
            files: Vec::new(),
            ephemeral_to: None,
            dedupe,
            reply: None,
            receipt: false,
        },
    )
    .await
    .map(|_| ())
}

async fn enqueue_kind(
    conn: &mut PgConnection,
    ctx: &Ctx,
    kind: &str,
    sender: &Sender,
    mut payload: Value,
    dedupe: String,
) -> Result<Uuid, ApiError> {
    ctx.mark(&mut payload);
    ops::enqueue(
        conn,
        NewOp {
            kind: kind.to_owned(),
            connector_id: None,
            integration_id: Some(ctx.id()),
            presence_id: presence_of(sender),
            payload,
            dedupe_key: Some(dedupe),
        },
    )
    .await
}

/// `reaction.add` / `reaction.remove` of the seen receipt (`eyes`).
pub async fn reaction(
    conn: &mut PgConnection,
    ctx: &Ctx,
    kind: &str,
    sender: &Sender,
    space_ref: &str,
    message_ref: &str,
    dedupe: String,
) -> Result<Uuid, ApiError> {
    reaction_named(
        conn,
        ctx,
        kind,
        sender,
        space_ref,
        message_ref,
        "eyes",
        dedupe,
    )
    .await
}

/// `reaction.add` / `reaction.remove` with a neutral emoji name.
#[allow(clippy::too_many_arguments)]
pub async fn reaction_named(
    conn: &mut PgConnection,
    ctx: &Ctx,
    kind: &str,
    sender: &Sender,
    space_ref: &str,
    message_ref: &str,
    emoji: &str,
    dedupe: String,
) -> Result<Uuid, ApiError> {
    let payload = to_value(&ReactionOp {
        space_ref: space_ref.to_owned(),
        message_ref: message_ref.to_owned(),
        sender: sender.clone(),
        emoji: emoji.to_owned(),
    })?;
    enqueue_kind(conn, ctx, kind, sender, payload, dedupe).await
}

/// `status.set` / `status.clear`.
pub async fn status(
    conn: &mut PgConnection,
    ctx: &Ctx,
    kind: &str,
    sender: &Sender,
    space_ref: &str,
    thread_ref: &str,
    dedupe: String,
) -> Result<Uuid, ApiError> {
    let payload = to_value(&StatusOp {
        space_ref: space_ref.to_owned(),
        thread_ref: thread_opt(thread_ref),
        sender: sender.clone(),
        text: (kind == "status.set").then(|| "Working…".to_owned()),
    })?;
    enqueue_kind(conn, ctx, kind, sender, payload, dedupe).await
}

/// `message.delete`.
pub async fn delete(
    conn: &mut PgConnection,
    ctx: &Ctx,
    sender: &Sender,
    space_ref: &str,
    message_ref: &str,
    dedupe: String,
) -> Result<Uuid, ApiError> {
    let payload = json!({"space_ref": space_ref, "message_ref": message_ref, "sender": sender});
    enqueue_kind(conn, ctx, "message.delete", sender, payload, dedupe).await
}
