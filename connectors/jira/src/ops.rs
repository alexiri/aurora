//! Operations (docs/27 §Posting). Every one acts with the presence's own token, and only on an
//! issue of the project the operation names. A comment of a restricted conversation carries
//! exactly that restriction, whatever it says, and is deleted when Jira stores it otherwise
//! (SEC-178): nothing restricted is ever posted again without its restriction.

use std::sync::Arc;

use aurora_channels::Content;
use aurora_connector_sdk::CoreClient;
use aurora_protocol::connector::*;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{R, Reply, Session, Token, lock, parse, unreadable};
use crate::inbound::MAX_FILES;
use crate::integ::{Account, Integ};
use crate::model::{Attachment, Comment, CommentPage, ProjectRef, User, Visibility};
use crate::refs::{MessageRef, Thread};
use crate::render::{self, Lookups};

/// Distinct names of one message that are asked about; the rest stay words.
const MAX_NAMES: usize = 25;
/// How far back a re-claimed post looks for what it made.
const SENT_COMMENTS: &str = "50";
/// The comment property that names the operation that made a comment.
const OP_PROPERTY: &str = "aurora-op";
/// The most users a search returns.
const MAX_USERS: u32 = 20;

pub fn invalid(why: &str) -> OpError {
    OpError::new(ErrorCode::Invalid, why)
}

fn unsupported() -> OpError {
    OpError::new(ErrorCode::Unsupported, "Jira has no such operation")
}

fn restriction_not_kept() -> OpError {
    OpError::new(
        ErrorCode::Forbidden,
        "Jira did not keep the comment's restriction",
    )
}

/// The account an operation acts as: its sender, else the operation's presence. One that names
/// neither is refused: another agent's account may see what this one must not.
fn account_of(integ: &Integ, op: &Operation, sender: Option<&Sender>) -> R<Arc<Account>> {
    let id: Option<Uuid> = match sender {
        Some(Sender::Presence { presence_id }) => Some(*presence_id),
        Some(_) => return Err(invalid("Jira posts only as the agent's own account")),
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

/// The issue `issue`, which must be in the project `space_ref` names; a moved issue is read
/// again.
pub async fn in_project(account: &Account, s: &Session<'_>, issue: u64, space_ref: &str) -> R<()> {
    if account.place(s, issue, false).await?.project == space_ref
        || account.place(s, issue, true).await?.project == space_ref
    {
        return Ok(());
    }
    Err(invalid("the issue is not in that project"))
}

pub async fn execute(integ: &Integ, core: Option<Arc<CoreClient>>, op: &Operation) -> R<Value> {
    let payload = op
        .parse()
        .map_err(|_| invalid("unreadable operation payload"))?;
    let sender = match &payload {
        OpPayload::MessagePost(m) => Some(&m.sender),
        OpPayload::MessageUpdate(m) => Some(&m.sender),
        OpPayload::MessageDelete(m) => Some(&m.sender),
        OpPayload::FileFetch(_) | OpPayload::UserLookup(_) | OpPayload::HistoryRead(_) => None,
        _ => return Err(unsupported()),
    };
    let account = account_of(integ, op, sender)?;
    let token = account.token();
    let first = run(integ, &account, &token, core.clone(), op, payload).await;
    // A rotation deletes the old token once the new one is stored: an operation that began
    // with it is no sign of a dead token. It goes on with the new one, a post first looking
    // for what it may already have made.
    if first
        .as_ref()
        .is_err_and(|e| e.code == ErrorCode::CredentialDead)
    {
        let now = account.token();
        if now != token {
            let payload = op
                .parse()
                .map_err(|_| invalid("unreadable operation payload"))?;
            let again = Operation {
                maybe_sent: true,
                ..op.clone()
            };
            return run(integ, &account, &now, core, &again, payload).await;
        }
    }
    first
}

async fn run(
    integ: &Integ,
    account: &Account,
    token: &Token,
    core: Option<Arc<CoreClient>>,
    op: &Operation,
    payload: OpPayload,
) -> R<Value> {
    let s = integ.jira.session(token, Some(&account.meter));
    match payload {
        OpPayload::MessagePost(m) => post(integ, &s, account, op, m).await,
        OpPayload::MessageUpdate(m) => update(integ, &s, account, m).await,
        OpPayload::MessageDelete(m) => delete(&s, account, &m).await,
        OpPayload::FileFetch(f) => fetch(integ, &s, core, op.op_id, &f).await,
        OpPayload::UserLookup(l) => lookup(account, &s, &l).await,
        OpPayload::HistoryRead(h) => crate::history::read(&s, account, &h).await,
        _ => Err(unsupported()),
    }
}

// ------------------------------------------------------------ rendering

/// The speaker's user name, when it is one a mention can be written for.
fn speaker_name(s: &MentionSpeaker) -> Option<String> {
    let name = s.handle.strip_prefix('@')?;
    let broadcast = ["all", "here", "channel", "everyone"]
        .iter()
        .any(|b| name.eq_ignore_ascii_case(b));
    (render::is_user_name(name) && !broadcast).then(|| name.to_owned())
}

/// What a text needs: who its tokens are, and which `@name`s are users. Whatever cannot be
/// looked up is not mentioned.
async fn lookups(
    account: &Account,
    s: &Session<'_>,
    neutral: &str,
    speaker: Option<&str>,
    restricted: bool,
) -> Lookups {
    let mut lk = Lookups::default();
    let (users, spaces) = render::token_refs(neutral);
    for r in users.iter().take(MAX_NAMES) {
        if let Ok(Some(u)) = account.user_named(s, r).await {
            if restricted && !speaker.is_some_and(|sp| sp.eq_ignore_ascii_case(&u.name)) {
                lk.words.insert(r.clone(), format!("@{}", u.name));
            } else {
                lk.users.insert(r.clone(), u.name);
            }
        }
    }
    for r in spaces.iter().take(MAX_NAMES) {
        if !r.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(v) = s.get(&format!("/rest/api/2/project/{r}")).await
            && let Ok(p) = parse::<ProjectRef>(v)
        {
            lk.spaces.insert(r.clone(), p.key);
        }
    }
    // Jira may mail whoever is mentioned, with the comment's text: in a restricted
    // conversation only the speaker, who wrote in it, is mentioned.
    let names = if restricted {
        Vec::new()
    } else {
        render::mention_names(neutral)
    };
    for name in names.into_iter().take(MAX_NAMES) {
        if let Ok(Some(u)) = account.user_named(s, &name).await
            && render::is_user_name(&u.name)
        {
            lk.allowed.insert(name, u.name);
        }
    }
    if let Some(speaker) = speaker {
        lk.allowed
            .insert(speaker.to_lowercase(), speaker.to_owned());
    }
    lk
}

async fn body_of(
    account: &Account,
    s: &Session<'_>,
    content: &Value,
    speaker: Option<&str>,
    restricted: bool,
) -> R<String> {
    let content: Content =
        serde_json::from_value(content.clone()).map_err(|_| invalid("unreadable content"))?;
    let neutral = render::compose(&content);
    let lk = lookups(account, s, &neutral, speaker, restricted).await;
    Ok(render::render_text(&neutral, &lk))
}

/// A comment's opening mention and the blank line after it, which an edit keeps.
fn opening(body: &str) -> Option<&str> {
    let rest = body.strip_prefix("[~")?;
    let end = rest.find(']')?;
    let length = 2 + end + 1;
    (render::is_user_name(&rest[..end]) && body[length..].starts_with('\n'))
        .then(|| &body[..length])
}

fn opened(mention: Option<&str>, body: String) -> String {
    match mention {
        Some(m) if !body.starts_with(m) => format!("{m}\n\n{body}"),
        _ => body,
    }
}

// ------------------------------------------------------------ comments

/// One comment of `issue`; `None` when it is gone (or may not be read).
pub async fn comment(s: &Session<'_>, issue: u64, id: u64) -> R<Option<Comment>> {
    match s
        .get(&format!("/rest/api/2/issue/{issue}/comment/{id}"))
        .await
    {
        Ok(v) => parse(v).map(Some),
        Err(e) if e.code == ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// What a comment request carries. `visibility` is left out when there is none: Jira removes
/// a restriction when it is sent as `null`.
fn request(body: &str, visibility: Option<&Visibility>) -> Value {
    let mut r = json!({"body": body});
    if let Some(v) = visibility {
        r["visibility"] = json!({"type": v.kind, "value": v.value});
    }
    r
}

/// A refused comment. A restriction Jira will not take is `forbidden`: it is never tried
/// without it.
fn refused(reply: &Reply, restricted: bool) -> OpError {
    if restricted && reply.status == 400 && reply.body.pointer("/errors/commentLevel").is_some() {
        return OpError::new(
            ErrorCode::Forbidden,
            "Jira refused the comment's restriction",
        );
    }
    reply.error()
}

/// The comment Jira stored must be restricted exactly as asked; otherwise it is deleted. A
/// delete that fails is tried again with the account's current token (a rotation may just have
/// deleted the one this operation holds), and queued until the comment is gone.
async fn keep_restriction(
    integ: &Integ,
    account: &Account,
    s: &Session<'_>,
    issue: u64,
    made: &Comment,
    wanted: Option<&Visibility>,
) -> R<()> {
    if made.visibility.as_ref() == wanted {
        return Ok(());
    }
    if delete_comment(s, issue, &made.id).await.is_err() {
        let token = account.token();
        let now = integ.jira.session(&token, Some(&account.meter));
        if let Err(e) = delete_comment(&now, issue, &made.id).await {
            tracing::error!(
                code = e.code.as_str(),
                comment = %made.id,
                "a comment with the wrong restriction is still there; deleting it is retried"
            );
            let connection = lock(&account.state).connection;
            if let Some(c) = connection {
                integ.settings.host.ledger.unwanted(c, issue, &made.id);
            }
        }
    }
    Err(restriction_not_kept())
}

/// Deletes a comment; one that is already gone is deleted.
pub async fn delete_comment(s: &Session<'_>, issue: u64, comment: &str) -> R<()> {
    match s
        .delete(&format!("/rest/api/2/issue/{issue}/comment/{comment}"))
        .await
    {
        Err(e) if e.code != ErrorCode::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Marks a comment with the operation that made it. Best effort: where properties do not work,
/// a re-claimed post is recognised by its text.
async fn mark(s: &Session<'_>, comment: &str, op_marker: &str) {
    let path = format!("/rest/api/2/comment/{comment}/properties/{OP_PROPERTY}");
    if let Err(e) = s
        .raw(Method::PUT, &path, Some(&json!({"op": op_marker})))
        .await
    {
        tracing::debug!(code = e.code.as_str(), "the comment was not marked");
    }
}

/// The comment an earlier try of this operation made: by its marker, else by its text among
/// the account's own latest comments that no other operation marked and that are restricted as
/// the post is. The same words in another conversation are never taken for this one (and so
/// never deleted).
async fn already_made(
    s: &Session<'_>,
    me: &User,
    issue: u64,
    body: &str,
    op_marker: &str,
    wanted: Option<&Visibility>,
) -> R<Option<Comment>> {
    let reply = s
        .get_q(
            &format!("/rest/api/2/issue/{issue}/comment"),
            &[
                ("orderBy", "-created"),
                ("maxResults", SENT_COMMENTS),
                ("startAt", "0"),
                ("expand", "properties"),
            ],
        )
        .await?;
    if !reply.ok() {
        return Err(reply.error());
    }
    let page: CommentPage = parse(reply.body)?;
    let marker_of = |c: &Comment| {
        c.properties
            .iter()
            .find(|p| p.key == OP_PROPERTY)
            .map(|p| p.value.get("op").and_then(Value::as_str) == Some(op_marker))
    };
    let own: Vec<&Comment> = page.comments.iter().filter(|c| c.by(me)).collect();
    Ok(own
        .iter()
        .find(|c| marker_of(c) == Some(true))
        .or_else(|| {
            own.iter().find(|c| {
                marker_of(c).is_none()
                    && c.visibility.as_ref() == wanted
                    && c.body.trim_end() == body.trim_end()
            })
        })
        .map(|c| (*c).clone()))
}

/// Checks `reply_to`: a message of this conversation, still there, and restricted exactly as
/// the conversation is. A comment whose restriction changed takes no answer.
async fn check_reply(s: &Session<'_>, thread: &Thread, reply: &str) -> R<()> {
    let elsewhere = || invalid("reply_to is not a message of the target thread");
    match MessageRef::parse(reply).ok_or_else(elsewhere)? {
        MessageRef::Issue(t) if t == *thread && t.visibility.is_none() => Ok(()),
        MessageRef::Issue(_) => Err(elsewhere()),
        MessageRef::Comment {
            issue,
            comment: id,
            visibility,
        } => {
            if issue != thread.issue || visibility != thread.visibility {
                return Err(elsewhere());
            }
            let found = comment(s, issue, id)
                .await?
                .ok_or_else(|| invalid("the message to reply to is gone"))?;
            if found.visibility != thread.visibility {
                return Err(invalid(
                    "the message to reply to is no longer restricted the same way",
                ));
            }
            Ok(())
        }
    }
}

/// Whether an earlier try of `op` may have got through. A try whose answer was lost is claimed
/// again with `maybe_sent`; one the connector answered `unavailable` is rescheduled by the core
/// with no such flag, only a higher `attempt`.
pub fn may_have_sent(op: &Operation) -> bool {
    op.maybe_sent || op.attempt > 1
}

async fn post(
    integ: &Integ,
    s: &Session<'_>,
    account: &Account,
    op: &Operation,
    m: MessagePostOp,
) -> R<Value> {
    if m.ephemeral_to.is_some() {
        return Err(invalid("a Jira comment is never private to one reader"));
    }
    let Target::Space {
        space_ref,
        thread_ref: Some(thread_ref),
    } = &m.target
    else {
        return Err(invalid("a Jira post goes into an issue"));
    };
    let thread = Thread::parse(thread_ref).ok_or_else(|| invalid("unknown thread"))?;
    in_project(account, s, thread.issue, space_ref).await?;
    if let Some(reply) = &m.reply_to {
        check_reply(s, &thread, reply).await?;
    }
    let speaker = m.mention_speaker.as_ref().and_then(speaker_name);
    let restricted = thread.visibility.is_some();
    let mut body = body_of(account, s, &m.content, speaker.as_deref(), restricted).await?;
    if !m.files.is_empty() {
        // An attachment is shown to everyone who sees the issue, so no answer adds one.
        let note = format!(
            "_{} not attached here: open the conversation in Aurora to get {}._",
            if m.files.len() == 1 {
                "A file is".to_owned()
            } else {
                format!("{} files are", m.files.len().min(MAX_FILES))
            },
            if m.files.len() == 1 { "it" } else { "them" },
        );
        let note = render::render_text(&note, &Lookups::default());
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&note);
    }
    if body.trim().is_empty() {
        return Err(invalid("there is nothing to post"));
    }
    // A new comment starts by naming whom it is for, on a line of its own, so it cannot
    // change how the text after it reads.
    let mention = speaker.map(|name| format!("[~{name}]"));
    let body = opened(mention.as_deref(), body);
    let wanted = thread.visibility.as_ref();
    let answer = |id: &str| -> R<Value> {
        let comment = id.parse().map_err(|_| unreadable())?;
        let reference = MessageRef::Comment {
            issue: thread.issue,
            comment,
            visibility: wanted.cloned(),
        };
        Ok(json!({"message_ref": reference.to_string(), "thread_ref": thread_ref}))
    };
    if may_have_sent(op) {
        let me = account.me(s).await?;
        if let Some(made) = already_made(s, &me, thread.issue, &body, &m.op_marker, wanted).await? {
            keep_restriction(integ, account, s, thread.issue, &made, wanted).await?;
            return answer(&made.id);
        }
    }
    // A turn's seen-receipt: an issue assigned to this account that has not started moves to
    // In Progress instead (C-1282). It comes after the look for a comment an earlier try made
    // (a try that commented is never also moved). Any failure posts the comment below,
    // unchanged.
    if m.receipt
        && m.files.is_empty()
        && let Some(shown) = crate::receipt::show(s, account, thread.issue, op, thread_ref).await?
    {
        return Ok(shown);
    }
    let path = format!("/rest/api/2/issue/{}/comment", thread.issue);
    let reply = s
        .raw(Method::POST, &path, Some(&request(&body, wanted)))
        .await?;
    if !reply.ok() {
        return Err(refused(&reply, wanted.is_some()));
    }
    let made: Comment = parse(reply.body)?;
    // Marked first: a try that cannot delete a wrongly restricted comment still finds it.
    mark(s, &made.id, &m.op_marker).await;
    keep_restriction(integ, account, s, thread.issue, &made, wanted).await?;
    answer(&made.id)
}

/// The agent's own comment `message_ref` names, in the project `space_ref`, still restricted
/// as when the reference was made.
async fn own_comment(
    s: &Session<'_>,
    account: &Account,
    space_ref: &str,
    message_ref: &str,
) -> R<(u64, Comment, Option<Visibility>)> {
    let reference = MessageRef::parse(message_ref).ok_or_else(|| invalid("unknown message"))?;
    let MessageRef::Comment {
        issue,
        comment: id,
        visibility,
    } = reference
    else {
        return Err(invalid(
            "an issue's description is not the agent's to change",
        ));
    };
    in_project(account, s, issue, space_ref).await?;
    let found = comment(s, issue, id)
        .await?
        .ok_or_else(|| OpError::new(ErrorCode::NotFound, "the comment is gone"))?;
    if !found.by(&account.me(s).await?) {
        return Err(OpError::new(
            ErrorCode::Forbidden,
            "only the agent's own comment can be changed",
        ));
    }
    Ok((issue, found, visibility))
}

async fn update(integ: &Integ, s: &Session<'_>, account: &Account, m: MessageUpdateOp) -> R<Value> {
    let (issue, found, wanted) = own_comment(s, account, &m.space_ref, &m.message_ref).await?;
    // What a conversation writes is never put where more people read it.
    if found.visibility != wanted {
        return Err(OpError::new(
            ErrorCode::Forbidden,
            "the comment's restriction has changed",
        ));
    }
    // The comment's opening names the speaker the post was for.
    let speaker = opening(&found.body)
        .and_then(|m| m.strip_prefix("[~")?.strip_suffix(']'))
        .filter(|_| wanted.is_some());
    let body = body_of(account, s, &m.content, speaker, wanted.is_some()).await?;
    if body.trim().is_empty() {
        return Err(invalid("there is nothing to post"));
    }
    let body = opened(opening(&found.body), body);
    let path = format!("/rest/api/2/issue/{issue}/comment/{}", found.id);
    let reply = s
        .raw(Method::PUT, &path, Some(&request(&body, wanted.as_ref())))
        .await?;
    if !reply.ok() {
        return Err(refused(&reply, wanted.is_some()));
    }
    let made: Comment = parse(reply.body)?;
    keep_restriction(integ, account, s, issue, &made, wanted.as_ref()).await?;
    Ok(json!({}))
}

async fn delete(s: &Session<'_>, account: &Account, m: &MessageDeleteOp) -> R<Value> {
    let (issue, found, _) = own_comment(s, account, &m.space_ref, &m.message_ref).await?;
    s.delete(&format!("/rest/api/2/issue/{issue}/comment/{}", found.id))
        .await?;
    Ok(json!({}))
}

// ------------------------------------------------------------ files, users

/// The path of an attachment's download address below the server's own. Only the path is
/// taken: the token goes to the configured server and nowhere else.
pub fn download_path(server: &str, content: &str) -> Option<String> {
    let url = reqwest::Url::parse(content).ok()?;
    let base = reqwest::Url::parse(server).ok()?;
    let base = base.path().trim_end_matches('/');
    let path = url.path().strip_prefix(base)?;
    let plain = path.starts_with("/secure/attachment/") || path.starts_with("/rest/");
    let lower = path.to_ascii_lowercase();
    let walks = lower.contains("..") || lower.contains("%2e") || lower.contains("%2f");
    (plain && !walks).then(|| match url.query() {
        Some(q) => format!("{path}?{q}"),
        None => path.to_owned(),
    })
}

async fn fetch(
    integ: &Integ,
    s: &Session<'_>,
    core: Option<Arc<CoreClient>>,
    op_id: Uuid,
    f: &FileFetchOp,
) -> R<Value> {
    let id: u64 = f
        .file_ref
        .strip_prefix("attachment:")
        .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|d| d.parse().ok())
        .ok_or_else(|| invalid("unknown file"))?;
    let found: Attachment = parse(s.get(&format!("/rest/api/2/attachment/{id}")).await?)?;
    if found.size > f.max_bytes {
        return Err(OpError::new(ErrorCode::TooLarge, "the file is too large"));
    }
    let path = download_path(&integ.server, &found.content).ok_or_else(unreadable)?;
    let (bytes, content_type) = s.download(&path, f.max_bytes).await?;
    let core = core.ok_or_else(|| OpError::new(ErrorCode::Unavailable, "not connected"))?;
    let shown: String = found
        .filename
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .take(200)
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

async fn lookup(account: &Account, s: &Session<'_>, l: &UserLookupOp) -> R<Value> {
    let found: Vec<User> = match (&l.user_ref, &l.query) {
        (Some(r), _) => match account.user_named(s, r).await? {
            Some(u) => vec![u],
            None => return Err(OpError::new(ErrorCode::NotFound, "no such user")),
        },
        (None, Some(q)) => {
            let name = q.trim().trim_start_matches('@');
            match account.user_named(s, name).await? {
                Some(u) => vec![u],
                None => {
                    let max = l.limit.unwrap_or(MAX_USERS).clamp(1, MAX_USERS).to_string();
                    let reply = s
                        .get_q(
                            "/rest/api/2/user/search",
                            &[("username", name), ("maxResults", &max)],
                        )
                        .await?;
                    if !reply.ok() {
                        return Err(reply.error());
                    }
                    parse(reply.body)?
                }
            }
        }
        (None, None) => return Err(invalid("give user_ref or query")),
    };
    let users: Vec<PlatformUser> = found
        .into_iter()
        .filter(|u| u.active != Some(false))
        .take(MAX_USERS as usize)
        .map(|u| PlatformUser {
            display_name: u.shown().to_owned(),
            handle: format!("@{}", u.name),
            reference: u.name,
            email: None,
            email_verified: false,
            is_bot: false,
        })
        .collect();
    Ok(json!(UsersResult { users }))
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_download_stays_on_the_configured_server() {
        let server = "https://jira.example.org/jira";
        assert_eq!(
            download_path(
                server,
                "http://elsewhere.example/jira/secure/attachment/1/a%20b.txt"
            ),
            Some("/secure/attachment/1/a%20b.txt".to_owned())
        );
        for bad in [
            "https://jira.example.org/secure/attachment/1/a",
            "https://jira.example.org/jira/plugins/servlet/x",
            "https://jira.example.org/jira/secure/attachment/%2e%2e/x",
            "nonsense",
        ] {
            assert_eq!(download_path(server, bad), None, "{bad}");
        }
    }

    #[test]
    fn an_edit_keeps_the_comments_opening_mention() {
        assert_eq!(opening("[~ann]\n\nWorking…"), Some("[~ann]"));
        assert_eq!(opening("[~ann] and more"), None);
        assert_eq!(opening("see [~ann]\n"), None);
        assert_eq!(opened(Some("[~ann]"), "done".into()), "[~ann]\n\ndone");
    }
}
