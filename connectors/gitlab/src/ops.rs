//! Operations (docs/26 §Posting). Every one acts with the presence's own token, and only on an
//! item of the project the operation names.

use std::sync::Arc;

use aurora_channels::Content;
use aurora_connector_sdk::{ClientError, CoreClient};
use aurora_protocol::connector::*;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{R, Session, lock, map_status};
use crate::inbound::{self, MAX_FILES};
use crate::integ::{Account, Integ, Location, Route, parse};
use crate::notes;
use crate::refs::{MessageRef, Thread, ThreadRef, UNKNOWN_DISCUSSION};
use crate::render::{self, Lookups};

/// Distinct names of one message that are asked about; the rest are defused.
const MAX_NAMES: usize = 25;
/// How far back a re-claimed post looks for its own marker.
const MARKER_NOTES: usize = 50;
/// The neutral reaction names, which GitLab's award emoji share.
const REACTIONS: [&str; 5] = [
    "eyes",
    "white_check_mark",
    "x",
    "hourglass_flowing_sand",
    "speak_no_evil",
];

fn invalid(why: &str) -> OpError {
    OpError::new(ErrorCode::Invalid, why)
}

fn unsupported() -> OpError {
    OpError::new(ErrorCode::Unsupported, "GitLab has no such operation")
}

/// The account an operation acts as: its sender, else the operation's presence. One that names
/// neither is refused: another agent's account may see what this one must not.
fn account_of(integ: &Integ, op: &Operation, sender: Option<&Sender>) -> R<Arc<Account>> {
    let id: Option<Uuid> = match sender {
        Some(Sender::Presence { presence_id }) => Some(*presence_id),
        Some(_) => return Err(invalid("GitLab posts only as the agent's own account")),
        None => op.presence_id,
    };
    let id = id.ok_or_else(|| invalid("the operation names no agent account"))?;
    let account = integ.account(id).ok_or_else(|| {
        OpError::new(
            ErrorCode::Unavailable,
            "the account is not served by this replica",
        )
    })?;
    if lock(&account.state).paused {
        return Err(OpError::new(
            ErrorCode::Unavailable,
            "the account is paused",
        ));
    }
    Ok(account)
}

/// Where `thread` is, which must be in the project `space_ref` names.
async fn place(integ: &Integ, s: &Session<'_>, thread: &ThreadRef, space_ref: &str) -> R<Location> {
    let at = integ.locate(s, thread).await?;
    if at.project.to_string() != space_ref {
        return Err(invalid("the item is not in that project"));
    }
    Ok(at)
}

pub async fn execute(integ: &Integ, core: Option<Arc<CoreClient>>, op: &Operation) -> R<Value> {
    let payload = op
        .parse()
        .map_err(|_| invalid("unreadable operation payload"))?;
    let sender = match &payload {
        OpPayload::MessagePost(m) => Some(&m.sender),
        OpPayload::MessageUpdate(m) => Some(&m.sender),
        OpPayload::MessageDelete(m) => Some(&m.sender),
        OpPayload::ReactionAdd(m) | OpPayload::ReactionRemove(m) => Some(&m.sender),
        OpPayload::FileFetch(_) | OpPayload::UserLookup(_) | OpPayload::HistoryRead(_) => None,
        _ => return Err(unsupported()),
    };
    let account = account_of(integ, op, sender)?;
    crate::rotation::allowed(integ, &account).await?;
    let token = account.token();
    let s = integ.gl.session(&token, Some(&account.meter));
    match payload {
        OpPayload::MessagePost(m) => post(integ, &s, &account, core, op, m).await,
        OpPayload::MessageUpdate(m) => update(integ, &s, &account, m).await,
        OpPayload::MessageDelete(m) => delete(integ, &s, &account, &m).await,
        OpPayload::ReactionAdd(m) => react(integ, &s, &account, &m, true).await,
        OpPayload::ReactionRemove(m) => react(integ, &s, &account, &m, false).await,
        OpPayload::FileFetch(f) => fetch(&s, core, op.op_id, &f).await,
        OpPayload::UserLookup(l) => lookup(integ, &s, &l).await,
        OpPayload::HistoryRead(h) => crate::history::read(integ, &s, &account, &h).await,
        _ => Err(unsupported()),
    }
}

// ------------------------------------------------------------ posting

/// The names a text needs: who its tokens are, and which `@name`s are users. Whatever cannot be
/// looked up is not allowed.
async fn lookups(integ: &Integ, s: &Session<'_>, neutral: &str, speaker: Option<&str>) -> Lookups {
    let mut lk = Lookups::default();
    let (users, spaces) = render::token_refs(neutral);
    for r in users.iter().take(MAX_NAMES) {
        if let Ok(id) = r.parse()
            && let Ok(u) = integ.user(s, id).await
        {
            lk.users.insert(r.clone(), u.username);
        }
    }
    for r in spaces.iter().take(MAX_NAMES) {
        if let Ok(id) = r.parse()
            && let Ok(p) = integ.project(s, id).await
        {
            lk.spaces.insert(r.clone(), p.path_with_namespace);
        }
    }
    let speaker = speaker.map(|h| h.trim_start_matches('@').to_ascii_lowercase());
    for name in render::mention_names(neutral).into_iter().take(MAX_NAMES) {
        if speaker.as_deref() == Some(name.as_str())
            || matches!(integ.user_named(s, &name).await, Ok(Some(_)))
        {
            lk.allowed.insert(name);
        }
    }
    if let Some(speaker) = speaker {
        lk.allowed.insert(speaker);
    }
    lk
}

async fn body_of(
    integ: &Integ,
    s: &Session<'_>,
    content: &Value,
    speaker: Option<&str>,
) -> R<String> {
    let content: Content =
        serde_json::from_value(content.clone()).map_err(|_| invalid("unreadable content"))?;
    let neutral = render::compose(&content);
    let lk = lookups(integ, s, &neutral, speaker).await;
    Ok(render::render_text(&neutral, &lk))
}

/// The speaker's handle, when it is one a user can have.
fn speaker_mention(s: &MentionSpeaker) -> Option<String> {
    let name = s.handle.strip_prefix('@')?;
    let spans = render::mention_spans(&s.handle);
    let one = spans.len() == 1 && spans[0].name == name && !spans[0].open && !name.contains('/');
    let broadcast = ["all", "here", "channel", "everyone"]
        .iter()
        .any(|b| name.eq_ignore_ascii_case(b));
    (one && !broadcast).then(|| s.handle.clone())
}

/// The invisible line that marks a note as the result of one operation.
fn marker(op_marker: &str) -> String {
    let id: String = op_marker
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(64)
        .collect();
    format!("<!-- aurora-op:{id} -->")
}

/// Where an answer goes: into a discussion or as a new comment, and whether it is internal.
#[derive(Default)]
struct Place {
    discussion: Option<String>,
    internal: bool,
}

/// Where a post into `thread` is answered; a `reply_to` message must still exist. Everything in
/// an internal conversation, and the answer to an internal note, is internal: it is asked for,
/// never left to GitLab to carry over.
async fn answer_place(
    s: &Session<'_>,
    at: &Location,
    thread: &Thread,
    reply: Option<&MessageRef>,
) -> R<Place> {
    let Some((note, discussion)) = reply.and_then(|r| r.note.as_ref()) else {
        return Ok(Place {
            discussion: None,
            internal: thread.internal,
        });
    };
    // GitLab finds a discussion only under its own item; the note must still be in it.
    let gone = || invalid("the message to reply to is not in this item");
    let read = |path: String| async move {
        match s.get(&path).await {
            Err(e) if e.code == ErrorCode::NotFound => Err(gone()),
            other => other,
        }
    };
    if discussion == UNKNOWN_DISCUSSION {
        // The only such answer is a new comment, which is safe only as an internal one for an
        // internal note. Anything else would show it to more readers than a reply would.
        if matches!(at.route, Route::Commit { .. }) {
            return Err(invalid("the message's discussion is unknown"));
        }
        let found: notes::Note = parse(read(format!("{}/notes/{note}", at.path())).await?)?;
        if !found.is_internal() {
            return Err(invalid("the message's discussion is unknown"));
        }
        return Ok(Place {
            discussion: None,
            internal: true,
        });
    }
    let found: notes::Discussion =
        parse(read(format!("{}/discussions/{discussion}", at.path())).await?)?;
    let Some(tag) = found.notes.iter().find(|n| n.id == *note) else {
        return Err(gone());
    };
    let opened_internal = found.notes.first().is_some_and(notes::Note::is_internal);
    // A reply takes its discussion's visibility, so an internal conversation never replies in a
    // discussion that is not internal: it writes a new internal comment.
    if thread.internal && !opened_internal {
        return Ok(Place {
            discussion: None,
            internal: true,
        });
    }
    Ok(Place {
        internal: thread.internal || tag.is_internal() || opened_internal,
        discussion: Some(discussion.clone()),
    })
}

async fn post(
    integ: &Integ,
    s: &Session<'_>,
    account: &Account,
    core: Option<Arc<CoreClient>>,
    op: &Operation,
    m: MessagePostOp,
) -> R<Value> {
    if m.ephemeral_to.is_some() {
        return Err(invalid("a GitLab comment is never private to one reader"));
    }
    let Target::Space {
        space_ref,
        thread_ref: Some(thread_ref),
    } = &m.target
    else {
        return Err(invalid("a GitLab post goes into an issue or merge request"));
    };
    let thread = Thread::parse(thread_ref).ok_or_else(|| invalid("unknown thread"))?;
    let reply = match &m.reply_to {
        None => None,
        Some(r) => Some(
            MessageRef::parse(r)
                .filter(|r| r.thread == thread)
                .ok_or_else(|| invalid("reply_to is not a message of the target thread"))?,
        ),
    };
    let at = place(integ, s, &thread.item, space_ref).await?;
    let sent = marker(&m.op_marker);
    if op.maybe_sent {
        let own = account.user_ref();
        let all = notes::all(s, &at).await?;
        let found = all
            .iter()
            .rev()
            .take(MARKER_NOTES)
            .find(|p| p.note.author.id.to_string() == own && p.note.body.contains(&sent));
        if let Some(p) = found {
            let reference = MessageRef::note(thread.clone(), p.note.id, &p.discussion);
            return Ok(json!({"message_ref": reference.to_string(), "thread_ref": thread_ref}));
        }
    }
    let answer = answer_place(s, &at, &thread, reply.as_ref()).await?;
    let speaker = m.mention_speaker.as_ref().and_then(speaker_mention);
    let mut body = body_of(integ, s, &m.content, speaker.as_deref()).await?;
    let links = upload(s, core, &at, &m.files).await?;
    if body.trim().is_empty() && links.is_empty() {
        return Err(invalid("there is nothing to post"));
    }
    // A new comment (not a reply in a discussion) starts by naming whom it is for. The name is
    // on a line of its own, so it cannot change how the text after it reads.
    if answer.discussion.is_none()
        && let Some(handle) = &speaker
    {
        body = format!("{handle}\n\n{body}");
    }
    for link in links {
        body.push_str("\n\n");
        body.push_str(&link);
    }
    body.push_str("\n\n");
    body.push_str(&sent);
    let (note, discussion) = create(s, &at, answer, &body).await?;
    let reference = MessageRef::note(thread, note, &discussion);
    Ok(json!({"message_ref": reference.to_string(), "thread_ref": thread_ref}))
}

fn no_note() -> OpError {
    OpError::new(ErrorCode::Unavailable, "GitLab named no note")
}

/// A note that had to be internal is taken back when GitLab did not say it is: a GitLab that
/// dropped the request would have shown its text to everyone who reads the item.
async fn keep_internal(s: &Session<'_>, wanted: bool, made: &notes::Note, path: String) -> R<()> {
    if !wanted || made.is_internal() {
        return Ok(());
    }
    if let Err(e) = s.delete(&path).await {
        tracing::error!(
            code = e.code.as_str(),
            note = made.id,
            "a comment that should be internal is not, and could not be deleted"
        );
    }
    Err(OpError::new(
        ErrorCode::Forbidden,
        "GitLab did not keep the comment internal",
    ))
}

/// Writes one note where `answer` says. Returns the note and its discussion.
async fn create(s: &Session<'_>, at: &Location, answer: Place, body: &str) -> R<(u64, String)> {
    let mut request = json!({"body": body});
    if answer.internal {
        request["internal"] = Value::Bool(true);
    }
    if let Some(d) = answer.discussion {
        let base = format!("{}/discussions/{d}/notes", at.path());
        let made: notes::Note = parse(s.post(&base, &request).await?).map_err(|_| no_note())?;
        // A commit's notes are changed through their discussion only.
        let path = match at.route {
            Route::Commit { .. } => format!("{base}/{}", made.id),
            Route::Item { .. } => format!("{}/notes/{}", at.path(), made.id),
        };
        keep_internal(s, answer.internal, &made, path).await?;
        return Ok((made.id, d));
    }
    // A commit has comments only as discussions. On an issue or a merge request a plain note is
    // used: a discussion started by the API is a thread a merge request may have to resolve.
    if matches!(at.route, Route::Commit { .. }) {
        let made: notes::Discussion = parse(
            s.post(&format!("{}/discussions", at.path()), &request)
                .await?,
        )?;
        let note = made.notes.first().ok_or_else(no_note)?;
        let path = format!("{}/discussions/{}/notes/{}", at.path(), made.id, note.id);
        keep_internal(s, answer.internal, note, path).await?;
        return Ok((note.id, made.id));
    }
    let made: notes::Note =
        parse(s.post(&format!("{}/notes", at.path()), &request).await?).map_err(|_| no_note())?;
    let path = format!("{}/notes/{}", at.path(), made.id);
    keep_internal(s, answer.internal, &made, path).await?;
    let note = made.id;
    // The note is posted: a failure to learn its discussion must not post it again.
    let discussion = match notes::find(s, at, note).await {
        Ok(Some(p)) => p.discussion,
        _ => UNKNOWN_DISCUSSION.to_owned(),
    };
    Ok((note, discussion))
}

/// Uploads the answer's files to the item's project; returns the links to put in the note.
async fn upload(
    s: &Session<'_>,
    core: Option<Arc<CoreClient>>,
    at: &Location,
    files: &[OutFile],
) -> R<Vec<String>> {
    let mut links = Vec::new();
    for f in files.iter().take(MAX_FILES) {
        let core = core
            .as_ref()
            .ok_or_else(|| OpError::new(ErrorCode::Unavailable, "not connected to a core"))?;
        let bytes = core.get_file(f.attachment_id).await.map_err(core_error)?;
        let made = s
            .upload(
                &format!("/api/v4/projects/{}/uploads", at.project),
                &f.name,
                &bytes,
            )
            .await?;
        let url = made
            .get("url")
            .and_then(Value::as_str)
            .filter(|u| {
                u.starts_with("/uploads/") && !u.contains(|c: char| c.is_whitespace() || c == ')')
            })
            .ok_or_else(|| OpError::new(ErrorCode::Unavailable, "GitLab named no upload"))?;
        // The file's name is the agent's text: escaped, and unable to ping.
        let label = render::defuse(
            &aurora_core::sanitize::markdown_as_data(&f.name.replace(['\n', '\r'], " "), 200),
            &Default::default(),
        );
        links.push(format!("[{label}]({url})"));
    }
    Ok(links)
}

fn core_error(e: ClientError) -> OpError {
    match e.status() {
        Some(404) => OpError::new(ErrorCode::NotFound, "the file is gone"),
        _ => OpError::new(ErrorCode::Unavailable, "the core did not hand out the file"),
    }
}

/// The API path that changes a note of this project, which `account` itself must have written:
/// GitLab lets a maintainer change other people's notes too.
async fn own_note_path(
    integ: &Integ,
    s: &Session<'_>,
    account: &Account,
    space_ref: &str,
    message_ref: &str,
) -> R<String> {
    let reference = MessageRef::parse(message_ref).ok_or_else(|| invalid("unknown message"))?;
    let Some((note, discussion)) = reference.note else {
        return Err(invalid(
            "an item's description is not the agent's to change",
        ));
    };
    let at = place(integ, s, &reference.thread.item, space_ref).await?;
    // A commit's notes are read and changed through their discussion only.
    let (path, found) = match at.route {
        Route::Commit { .. } => {
            let base = format!("{}/discussions/{discussion}", at.path());
            let d: notes::Discussion = parse(s.get(&base).await?)?;
            (
                format!("{base}/notes/{note}"),
                d.notes.into_iter().find(|n| n.id == note),
            )
        }
        Route::Item { .. } => {
            let path = format!("{}/notes/{note}", at.path());
            let found: notes::Note = parse(s.get(&path).await?)?;
            (path, Some(found))
        }
    };
    let found = found.ok_or_else(|| OpError::new(ErrorCode::NotFound, "the note is gone"))?;
    if found.author.id.to_string() != account.user_ref() {
        return Err(OpError::new(
            ErrorCode::Forbidden,
            "only the agent's own comment can be changed",
        ));
    }
    // What the internal conversation writes is for those who read internal notes.
    if reference.thread.internal && !found.is_internal() {
        return Err(OpError::new(
            ErrorCode::Forbidden,
            "the comment is not internal",
        ));
    }
    Ok(path)
}

async fn update(integ: &Integ, s: &Session<'_>, account: &Account, m: MessageUpdateOp) -> R<Value> {
    let path = own_note_path(integ, s, account, &m.space_ref, &m.message_ref).await?;
    let body = body_of(integ, s, &m.content, None).await?;
    if body.trim().is_empty() {
        return Err(invalid("there is nothing to post"));
    }
    s.put(&path, &json!({"body": body})).await?;
    Ok(json!({}))
}

async fn delete(
    integ: &Integ,
    s: &Session<'_>,
    account: &Account,
    m: &MessageDeleteOp,
) -> R<Value> {
    let path = own_note_path(integ, s, account, &m.space_ref, &m.message_ref).await?;
    s.delete(&path).await?;
    Ok(json!({}))
}

// ------------------------------------------------------------ reactions

async fn react(
    integ: &Integ,
    s: &Session<'_>,
    account: &Account,
    m: &ReactionOp,
    add: bool,
) -> R<Value> {
    if !REACTIONS.contains(&m.emoji.as_str()) {
        return Err(invalid("unknown reaction"));
    }
    let reference = MessageRef::parse(&m.message_ref).ok_or_else(|| invalid("unknown message"))?;
    let at = place(integ, s, &reference.thread.item, &m.space_ref).await?;
    if matches!(at.route, Route::Commit { .. }) {
        return Err(OpError::new(
            ErrorCode::Forbidden,
            "GitLab has no reactions on commits",
        ));
    }
    let path = match &reference.note {
        Some((note, _)) => format!("{}/notes/{note}/award_emoji", at.path()),
        None => format!("{}/award_emoji", at.path()),
    };
    if add {
        let reply = s
            .raw(Method::POST, &path, Some(&json!({"name": m.emoji})))
            .await?;
        // Awarding twice answers 404 "… has already been taken": it is there.
        let taken = reply.body.to_string().contains("already been taken");
        if !(200..300).contains(&reply.status) && !taken {
            return Err(map_status(reply.status, reply.retry_after));
        }
    } else {
        let listed = s.get_q(&path, &[("per_page", "100")]).await?;
        let own = account.user_ref();
        let mine = listed.body.as_array().into_iter().flatten().find(|a| {
            a.get("name").and_then(Value::as_str) == Some(m.emoji.as_str())
                && a.pointer("/user/id")
                    .and_then(Value::as_u64)
                    .is_some_and(|id| id.to_string() == own)
        });
        if let Some(id) = mine.and_then(|a| a.get("id")).and_then(Value::as_u64) {
            s.delete(&format!("{path}/{id}")).await?;
        }
    }
    Ok(json!({}))
}

// ------------------------------------------------------------ files, users

async fn fetch(
    s: &Session<'_>,
    core: Option<Arc<CoreClient>>,
    op_id: Uuid,
    f: &FileFetchOp,
) -> R<Value> {
    let (project, secret, name) =
        inbound::parse_upload_ref(&f.file_ref).ok_or_else(|| invalid("unknown file"))?;
    let (bytes, content_type) = s
        .download(
            &format!("/api/v4/projects/{project}/uploads/{secret}/{name}"),
            f.max_bytes,
        )
        .await?;
    let core = core.ok_or_else(|| OpError::new(ErrorCode::Unavailable, "not connected"))?;
    let shown: String = percent_encoding::percent_decode_str(name)
        .decode_utf8_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stored = core
        .put_file(op_id, &shown, &content_type, bytes)
        .await
        .map_err(|e| match e.status() {
            Some(413) => OpError::new(ErrorCode::TooLarge, "the core refused the file's size"),
            _ => OpError::new(ErrorCode::Unavailable, "the core did not take the file"),
        })?;
    Ok(json!({"upload_url_used": true, "attachment_id": stored.attachment_id}))
}

async fn lookup(integ: &Integ, s: &Session<'_>, l: &UserLookupOp) -> R<Value> {
    let found = match (&l.user_ref, &l.query) {
        (Some(r), _) => {
            let id = r.parse().map_err(|_| invalid("unknown user"))?;
            vec![integ.user(s, id).await?]
        }
        (None, Some(q)) => {
            let name = q.trim().trim_start_matches('@');
            match integ.user_named(s, name).await? {
                Some(u) => vec![integ.user(s, u.id).await?],
                None => Vec::new(),
            }
        }
        (None, None) => return Err(invalid("give user_ref or query")),
    };
    let users: Vec<PlatformUser> = found
        .into_iter()
        .map(|u| PlatformUser {
            reference: u.id.to_string(),
            display_name: u.name,
            handle: format!("@{}", u.username),
            email: None,
            email_verified: false,
            is_bot: u.bot,
        })
        .collect();
    Ok(json!(UsersResult { users }))
}
