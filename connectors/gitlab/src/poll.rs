//! One presence's loop: the to-do list every `poll_seconds` (or at once when the doorbell
//! rings), the per-presence request budget, a dead token, and the daily expiry check
//! (docs/26 §Receiving, `13 §5.13`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aurora_connector_sdk::EventAck;
use aurora_protocol::connector::*;
use serde_json::Value;
use tokio::time::Instant;

use crate::api::{R, Session, lock};
use crate::inbound::{self, mentions_account};
use crate::integ::{Account, Integ, Location, Route, parse};
use crate::notes;
use crate::place::{self, ItemFacts, NotePlace};
use crate::refs::{ItemType, MessageRef, Thread, ThreadRef, UNKNOWN_DISCUSSION};
use crate::rotation;
use crate::todos::{self, Action, Todo, User};

/// Targets the first version does not deliver (group-level epics and work items).
pub const UNSUPPORTED_TARGET_METRIC: &str = "aurora_connector_gitlab_unsupported_target_total";

/// To-dos made before the presence was attached (or too old to tell).
pub const BEFORE_ATTACH_METRIC: &str = "aurora_connector_gitlab_before_attach_todo_total";
/// To-dos collapsed into another of the same tag.
pub const COLLAPSED_METRIC: &str = "aurora_connector_gitlab_collapsed_todo_total";
/// Mentions whose note or description changed after the to-do, by someone GitLab does not
/// name: dropped.
pub const EDITED_SINCE_METRIC: &str = "aurora_connector_gitlab_edited_since_todo_total";

/// Whether the text read now may no longer be what made the to-do: it changed after the to-do
/// was filed (or that cannot be told). A Maintainer may edit anyone's note and a Reporter a
/// description, and REST names no editor, so those words could be anybody's: they are never
/// sent under the to-do author's name.
fn changed_since(todo: &Todo, updated_at: &str) -> bool {
    let read = |s: &str| chrono::DateTime::parse_from_rfc3339(s).ok();
    match (read(&todo.created_at), read(updated_at)) {
        (Some(filed), Some(changed)) => changed > filed,
        _ => true,
    }
}

/// What makes two to-dos one tag: who made it, where it is (`target_url` names the comment when
/// there is one, so two comments are always two tags) and what it asks. GitLab's two mention
/// actions ask the same.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TagKey {
    action: String,
    target: String,
    author: u64,
}

impl TagKey {
    fn of(todo: &Todo) -> Option<Self> {
        let author = todo.author.as_ref()?.id;
        let action = match todos::action(&todo.action_name) {
            Action::Mention => "mention".to_owned(),
            _ => todo.action_name.clone(),
        };
        (!todo.target_url.is_empty()).then(|| Self {
            action,
            target: todo.target_url.clone(),
            author,
        })
    }
}

/// The tags an account's events were decided for lately.
#[derive(Debug, Default)]
pub struct Recent(Mutex<HashMap<TagKey, (u64, Instant)>>);

impl Recent {
    /// Whether another to-do than `todo` already made this tag's event within `window`. The same
    /// to-do read again (its mark did not take) is sent again: the core knows it.
    fn sent(&self, tag: &TagKey, todo: u64, window: Duration) -> bool {
        let mut sent = lock(&self.0);
        sent.retain(|_, (_, at)| at.elapsed() < window);
        sent.get(tag).is_some_and(|(first, _)| *first != todo)
    }

    fn record(&self, tag: TagKey, todo: u64) {
        lock(&self.0).insert(tag, (todo, Instant::now()));
    }
}

/// The to-dos that failed lately: how often, and when each is tried again.
#[derive(Debug, Default)]
pub struct Stuck(Mutex<HashMap<u64, (u32, Instant)>>);

impl Stuck {
    /// Whether `todo` is still backing off.
    fn waits(&self, todo: u64) -> bool {
        lock(&self.0)
            .get(&todo)
            .is_some_and(|(_, again)| *again > Instant::now())
    }

    fn failed(&self, todo: u64, (first, most): (Duration, Duration)) {
        let mut stuck = lock(&self.0);
        let entry = stuck.entry(todo).or_insert((0, Instant::now()));
        let wait = first.saturating_mul(1 << entry.0.min(16)).min(most);
        *entry = (entry.0.saturating_add(1), Instant::now() + wait);
    }

    fn clear(&self, todo: u64) {
        lock(&self.0).remove(&todo);
    }

    /// Forgets the to-dos that are no longer pending.
    fn keep_only(&self, pending: &[Todo]) {
        lock(&self.0).retain(|id, _| pending.iter().any(|t| t.id == *id));
    }
}

/// What happens to a to-do once it was looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handled {
    /// Its event was decided by the core: marked done.
    Sent,
    /// Marked done: there is nothing (more) to send.
    Done,
    /// Left pending: it is read again at the next poll.
    Keep,
}

/// The account's loop; ends when the presence or the integration goes away.
pub async fn run(integ: Arc<Integ>, account: Arc<Account>) {
    let mut stopped = account.stopped();
    let mut next_check = Instant::now();
    if !integ.settings.check_on_start {
        next_check += integ.settings.rotation_every;
    }
    let mut slowed: Option<Duration> = None;
    let mut last: Option<Instant> = None;
    let mut next = Next::after(Duration::ZERO);
    loop {
        let work = cycle(
            &integ,
            &account,
            &mut next_check,
            &mut slowed,
            &mut last,
            next,
        );
        tokio::select! {
            planned = work => next = planned,
            _ = stopped.wait_for(|s| *s) => return,
            () = integ.handle.closed() => return,
        }
    }
}

/// When the next poll is: after `wait`, which a doorbell may shorten, but never below `floor`
/// (what a rate limit asked for, or a slowed presence's interval).
#[derive(Debug, Clone, Copy)]
struct Next {
    wait: Duration,
    floor: Duration,
}

impl Next {
    /// An ordinary wait: a ring may bring the poll forward (as far as the doorbell gap).
    fn after(wait: Duration) -> Self {
        Self {
            wait,
            floor: Duration::ZERO,
        }
    }

    /// A wait no ring shortens.
    fn held(wait: Duration) -> Self {
        Self { wait, floor: wait }
    }
}

/// Waits for the next turn, polls once, and says when the one after is.
async fn cycle(
    integ: &Arc<Integ>,
    account: &Arc<Account>,
    next_check: &mut Instant,
    slowed: &mut Option<Duration>,
    last: &mut Option<Instant>,
    next: Next,
) -> Next {
    let base = integ.dynamic().poll;
    let planned = Instant::now();
    let due = planned + next.wait;
    loop {
        if blocked(account) {
            account.changed.notified().await;
            continue;
        }
        tokio::select! {
            () = tokio::time::sleep_until(due) => break,
            () = account.ring.notified() => {
                // Sooner, but never more often than the gap, and never before the floor.
                let gap = last.map_or(planned, |at| at + integ.settings.doorbell_gap);
                let earliest = gap.max(planned + next.floor);
                tokio::time::sleep_until(earliest.min(due)).await;
                break;
            }
            () = account.changed.notified() => {}
        }
    }
    if blocked(account) {
        return Next::after(base);
    }
    *last = Some(Instant::now());
    // Nothing is read with a token before its own scopes are.
    let may = rotation::allowed(integ, account).await;
    if rotation::is_refused(account) {
        too_powerful(integ, account).await;
        return Next::after(base);
    }
    if may.is_ok() && Instant::now() >= *next_check {
        // A failed read is tried again an hour later (at once in tests with a short day).
        let retry = integ.settings.rotation_every.min(Duration::from_secs(3600));
        *next_check = Instant::now()
            + match rotation::check(integ, account).await {
                Ok(()) => integ.settings.rotation_every,
                Err(e) => {
                    tracing::warn!(code = e.code.as_str(), "token expiry check failed");
                    retry
                }
            };
    }
    let slow_or = |slowed: &Option<Duration>| slowed.map_or(Next::after(base), Next::held);
    let polled = match may {
        Ok(()) => poll_once(integ, account).await,
        Err(e) => Err(e),
    };
    match polled {
        Ok(over) => {
            pace(integ, account, slowed, over, base).await;
            slow_or(slowed)
        }
        Err(e) if e.code == ErrorCode::CredentialDead => {
            dead(integ, account).await;
            Next::after(base)
        }
        Err(e) if e.code == ErrorCode::RateLimited => {
            let asked = Duration::from_secs(u64::from(e.retry_after_secs.unwrap_or(30)));
            let paced = pace(integ, account, slowed, true, base).await;
            Next::held(asked.max(paced))
        }
        Err(e) => {
            tracing::warn!(code = e.code.as_str(), "to-do poll failed");
            slow_or(slowed)
        }
    }
}

fn blocked(account: &Account) -> bool {
    let st = lock(&account.state);
    st.paused || st.dead == Some(st.served_version)
}

/// The budget: past it the interval doubles (at most `max_interval`) and the presence is
/// reported slowed; a cycle that fits again restores both.
async fn pace(
    integ: &Integ,
    account: &Account,
    slowed: &mut Option<Duration>,
    over: bool,
    base: Duration,
) -> Duration {
    if over || account.meter.used() > integ.settings.budget {
        let was = slowed.unwrap_or(base);
        let next = (was * 2).min(integ.settings.max_interval.max(base));
        let first = slowed.is_none();
        *slowed = Some(next);
        if first || next != was {
            report_poll(integ, account, PollState::Slowed, next).await;
        }
        next
    } else {
        if slowed.take().is_some() {
            report_poll(integ, account, PollState::Normal, base).await;
        }
        base
    }
}

async fn report_poll(integ: &Integ, account: &Account, state: PollState, interval: Duration) {
    let Some(core) = integ.core_client() else {
        return;
    };
    let report = PresenceReport {
        presence_id: account.presence_id,
        token: None,
        poll: Some(PollReport {
            state,
            interval_secs: u32::try_from(interval.as_secs()).unwrap_or(u32::MAX),
        }),
    };
    if let Err(e) = core.presence_report(&report).await {
        tracing::warn!(error = %e, "the poll report was not taken");
    }
}

/// The token was refused. A person may just have replaced it, so it has to stay refused past
/// the grace before the core hears of it.
async fn dead(integ: &Integ, account: &Account) {
    let version = lock(&account.state).served_version;
    let token = account.token();
    tokio::select! {
        () = tokio::time::sleep(integ.settings.dead_grace) => {}
        () = account.changed.notified() => {}
    }
    // A rotation under way has made the old token inactive: its answer is still to come.
    let (served, connection) = {
        let st = lock(&account.state);
        (st.served_version, st.connection)
    };
    if served != version
        || account.token() != token
        || connection.is_some_and(|c| integ.settings.unsaved.rotating(c))
    {
        return;
    }
    let probe = integ.gl.session(&token, Some(&account.meter));
    match probe.get("/api/v4/user").await {
        Err(e) if e.code == ErrorCode::CredentialDead => {}
        _ => return,
    }
    removed(integ, account, version, PresenceRemovedReason::TokenRevoked).await;
}

/// The served token can act as other users: it is used for nothing, and the core is told that
/// the presence needs another.
async fn too_powerful(integ: &Integ, account: &Account) {
    let version = lock(&account.state).served_version;
    removed(
        integ,
        account,
        version,
        PresenceRemovedReason::AccountTooPowerful,
    )
    .await;
}

/// Reports `presence.removed`; once the core has it, nothing more is done with `version`.
async fn removed(integ: &Integ, account: &Account, version: u64, reason: PresenceRemovedReason) {
    let payload = PresenceRemoved {
        presence_id: Some(account.presence_id),
        bot_ref: account.user_ref(),
        reason,
    };
    let event = InboundEvent::new(
        format!(
            "presence-removed:{}:{}:{version}",
            integ.id, account.presence_id
        ),
        integ.id,
        EventKind::PresenceRemoved,
        now(),
        &payload,
    );
    let Ok(event) = event else { return };
    if let Ok(ack) = integ.sink.post(event).await
        && ack != EventAck::Rejected(ErrorCode::Unavailable)
    {
        lock(&account.state).dead = Some(version);
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// One read of the to-do list, oldest first. `true` when the budget ran out before the end.
pub async fn poll_once(integ: &Integ, account: &Account) -> R<bool> {
    let token = account.token();
    let s = integ.gl.session(&token, Some(&account.meter));
    let reply = s
        .get_q(
            "/api/v4/todos",
            &[("state", "pending"), ("per_page", "100")],
        )
        .await?;
    let raw: Vec<Value> = parse(reply.body)?;
    let mut list: Vec<Todo> = raw
        .into_iter()
        .filter_map(|v| {
            serde_json::from_value(v)
                .inspect_err(|_| tracing::warn!("an unreadable to-do was left alone"))
                .ok()
        })
        .collect();
    list.sort_by_key(|t| t.id);
    account.stuck.keep_only(&list);
    // Tags whose to-do waits in this poll: its duplicates wait with it.
    let mut waiting: HashSet<TagKey> = HashSet::new();
    for todo in list {
        let tag = TagKey::of(&todo);
        if let Some(tag) = &tag {
            if account
                .recent
                .sent(tag, todo.id, integ.settings.collapse_window)
            {
                metrics::counter!(COLLAPSED_METRIC).increment(1);
                mark_done(&s, todo.id).await?;
                continue;
            }
            if waiting.contains(tag) {
                continue;
            }
        }
        // A failing to-do costs nothing while it backs off, so it cannot hold up newer tags.
        if account.stuck.waits(todo.id) {
            waiting.extend(tag);
            continue;
        }
        if account.meter.used() >= integ.settings.budget {
            return Ok(true);
        }
        let handled = match handle(integ, &s, account, &todo).await {
            Ok(h) => {
                account.stuck.clear(todo.id);
                h
            }
            Err(e) if matches!(e.code, ErrorCode::CredentialDead | ErrorCode::RateLimited) => {
                return Err(e);
            }
            // What the to-do names is gone: there is nothing to send, now or later.
            Err(e) if e.code == ErrorCode::NotFound => Handled::Done,
            Err(e) => {
                tracing::warn!(code = e.code.as_str(), "a to-do was left for later");
                account.stuck.failed(todo.id, integ.settings.stuck_backoff);
                Handled::Keep
            }
        };
        if let Some(tag) = tag {
            match handled {
                Handled::Sent => account.recent.record(tag, todo.id),
                Handled::Keep => {
                    waiting.insert(tag);
                }
                Handled::Done => {}
            }
        }
        if handled != Handled::Keep {
            mark_done(&s, todo.id).await?;
        }
    }
    Ok(false)
}

async fn mark_done(s: &Session<'_>, id: u64) -> R<()> {
    match s
        .post(&format!("/api/v4/todos/{id}/mark_as_done"), &Value::Null)
        .await
    {
        Ok(_) => Ok(()),
        Err(e) if e.code == ErrorCode::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// What a to-do is about.
struct Subject {
    thread: ThreadRef,
    at: Location,
    kind: ItemKind,
    title: String,
    url: String,
    description: String,
    /// When the item last changed; `None` for a commit, whose message cannot.
    updated_at: Option<String>,
    /// What the to-do says of the item, for the tag's location.
    facts: ItemFacts,
}

fn subject(todo: &Todo) -> Option<Subject> {
    let target = todo.target.as_ref()?;
    let project = todo.project.as_ref().map(|p| p.id).or(target.project_id)?;
    let url = target
        .web_url
        .clone()
        .or_else(|| Some(todo.target_url.split('#').next()?.to_owned()))
        .filter(|u| !u.is_empty())?;
    let (thread, route, kind) = if todo.target_type == "Commit" {
        let sha = target.id.as_str()?.to_owned();
        let thread = ThreadRef::parse(&format!("Commit:{project}:{sha}"))?;
        (thread, Route::Commit { sha }, ItemKind::Commit)
    } else {
        let item = ItemType::from_name(&todo.target_type)?;
        let thread = ThreadRef::Item {
            kind: item,
            id: target.id.as_u64()?,
        };
        let route = Route::Item {
            kind: item,
            iid: target.iid?,
        };
        let kind = match item {
            ItemType::Issue => ItemKind::Issue,
            ItemType::MergeRequest => ItemKind::MergeRequest,
            ItemType::WorkItem => ItemKind::WorkItem,
        };
        (thread, route, kind)
    };
    let (title, description) = if kind == ItemKind::Commit {
        let message = target.message.clone().unwrap_or_default();
        (
            inbound::title(target.title.as_deref().or(Some(&message))),
            message,
        )
    } else {
        (
            inbound::title(target.title.as_deref()),
            target.description.clone().unwrap_or_default(),
        )
    };
    let updated_at = (kind != ItemKind::Commit).then(|| target.updated_at.clone());
    let named = |s: &str| (!s.is_empty()).then(|| s.to_owned());
    let facts = ItemFacts {
        project_path: todo
            .project
            .as_ref()
            .and_then(|p| named(&p.path_with_namespace)),
        project_name: todo.project.as_ref().and_then(|p| named(&p.name)),
        title: title.clone(),
        url: url.clone(),
        state: target.state.clone(),
        draft: target.draft,
        source_branch: target.source_branch.clone(),
        target_branch: target.target_branch.clone(),
        head_sha: target.sha.clone(),
    };
    Some(Subject {
        facts,
        updated_at,
        thread,
        at: Location { project, route },
        kind,
        title,
        url,
        description,
    })
}

/// How far GitLab's clock may be behind the core's for a tag made just after the attach.
const ATTACH_SKEW: chrono::Duration = chrono::Duration::seconds(60);
/// Without an attach time (an older core): the oldest tag still sent.
const MAX_AGE: chrono::Duration = chrono::Duration::days(7);

/// Whether the tag was made before the account was the agent's: GitLab keeps every pending
/// to-do, so a newly attached account may hold years of them.
fn before_attach(account: &Account, todo: &Todo) -> bool {
    // The later of the two: GitLab puts an old to-do back to pending for a new request.
    let Some(made) = [&todo.created_at, &todo.updated_at]
        .into_iter()
        .filter_map(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .max()
    else {
        return false;
    };
    let from = match lock(&account.state).attached_at {
        Some(attached) => attached - ATTACH_SKEW,
        None => chrono::Utc::now() - MAX_AGE,
    };
    made < from
}

async fn handle(integ: &Integ, s: &Session<'_>, account: &Account, todo: &Todo) -> R<Handled> {
    if before_attach(account, todo) {
        metrics::counter!(BEFORE_ATTACH_METRIC).increment(1);
        return Ok(Handled::Done);
    }
    let action = todos::action(&todo.action_name);
    if action == Action::Ignore {
        return Ok(Handled::Done);
    }
    let Some(subject) = subject(todo) else {
        metrics::counter!(UNSUPPORTED_TARGET_METRIC).increment(1);
        return Ok(Handled::Done);
    };
    // A tag with no person behind it wakes nobody; the account's own actions are its own.
    let Some(author) = &todo.author else {
        return Ok(Handled::Done);
    };
    if author.id.to_string() == account.user_ref()
        || author.username.eq_ignore_ascii_case(&account.username())
    {
        return Ok(Handled::Done);
    }
    integ.remember_item(subject.thread.clone(), subject.at.clone());
    let event = match action {
        Action::Mention => match mention(integ, s, account, todo, &subject, author).await? {
            Some(e) => e,
            None => return Ok(Handled::Done),
        },
        Action::Addressed(reason) => {
            addressed(integ, s, account, todo, &subject, author, reason).await?
        }
        Action::Ignore => return Ok(Handled::Done),
    };
    // Marked done only once the core has decided.
    Ok(match integ.sink.post(event).await {
        Ok(EventAck::Accepted | EventAck::Duplicate) => Handled::Sent,
        // The core never answered for this event: that is no decision.
        Ok(EventAck::Rejected(ErrorCode::Unavailable)) | Err(_) => Handled::Keep,
        Ok(EventAck::Rejected(code)) => {
            tracing::warn!(code = code.as_str(), "the core refused a tag");
            Handled::Sent
        }
    })
}

async fn space(integ: &Integ, s: &Session<'_>, todo: &Todo, project: u64) -> R<Space> {
    let known = integ.project(s, project).await?;
    let label = todo
        .project
        .as_ref()
        .map(|p| p.path_with_namespace.clone())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| known.path_with_namespace.clone());
    let kind = if known.visibility == "public" {
        SpaceKind::Channel
    } else {
        SpaceKind::Private
    };
    Ok(Space {
        reference: project.to_string(),
        kind,
        label,
        // (C-1226) A project has no member limit (`13 §5.15`).
        member_count: None,
    })
}

async fn person(integ: &Integ, s: &Session<'_>, author: &User) -> R<Author> {
    // The to-do's author does not say whether it is a bot; the user record does.
    let bot = match integ.user(s, author.id).await {
        Ok(u) => u.bot,
        Err(e) if e.code == ErrorCode::NotFound => false,
        Err(e) => return Err(e),
    };
    Ok(Author {
        reference: author.id.to_string(),
        kind: if bot || author.bot {
            AuthorKind::Bot
        } else {
            AuthorKind::Person
        },
        display_name: if author.name.is_empty() {
            author.username.clone()
        } else {
            author.name.clone()
        },
        email: None,
        email_verified: None,
        handle: Some(format!("@{}", author.username)),
    })
}

fn event<T: serde::Serialize>(
    integ: &Integ,
    todo: &Todo,
    kind: EventKind,
    payload: &T,
) -> R<InboundEvent> {
    // To-do ids are numbered per server and one connector serves several: the integration
    // keeps them apart in the core's duplicate check.
    InboundEvent::new(
        format!("todo:{}:{}", integ.id, todo.id),
        integ.id,
        kind,
        if todo.created_at.is_empty() {
            now()
        } else {
            todo.created_at.clone()
        },
        payload,
    )
    .map_err(|_| OpError::new(ErrorCode::Invalid, "the event could not be built"))
}

/// A mention in a comment or a description, read back with the account's own token; `None`
/// when the account itself is not named (a group mention).
async fn mention(
    integ: &Integ,
    s: &Session<'_>,
    account: &Account,
    todo: &Todo,
    subject: &Subject,
    author: &User,
) -> R<Option<InboundEvent>> {
    let own = account.username();
    // The comment the tag is in; none for a description.
    let mut in_note = None;
    let (message_ref, raw) = match todos::note_id(&todo.target_url) {
        Some(id) => {
            let newest = subject.facts.head_sha.as_deref();
            let Some(note) = read_note(s, &subject.at, id).await? else {
                return Ok(None);
            };
            if !mentions_account(&note.body, &own) {
                return Ok(None);
            }
            if changed_since(todo, &note.updated_at) {
                metrics::counter!(EDITED_SINCE_METRIC).increment(1);
                return Ok(None);
            }
            // An internal note is its own conversation, apart from the item's public one.
            let thread = Thread {
                item: subject.thread.clone(),
                internal: note.internal,
            };
            // The reference keeps naming the note, so the answer can check who may read it. A
            // note's reply is never turned into a comment on the item, which anyone reads.
            let message = MessageRef::note(thread, id, &note.discussion);
            in_note = Some(NotePlace {
                id,
                discussion: note.discussion,
                reply: note.reply,
                internal: note.internal,
                code: match note.position {
                    Some(p) => place::code(&p, newest),
                    None => note.legacy,
                }
                .map(|c| {
                    let on_mr = matches!(
                        subject.at.route,
                        Route::Item {
                            kind: ItemType::MergeRequest,
                            ..
                        }
                    );
                    place::with_suggestions(c, note.suggestions.as_ref(), &note.body, on_mr)
                }),
            });
            (message, note.body)
        }
        None => {
            if !mentions_account(&subject.description, &own) {
                return Ok(None);
            }
            // The item as the to-do list gave it, with the description read here.
            if subject
                .updated_at
                .as_deref()
                .is_some_and(|at| changed_since(todo, at))
            {
                metrics::counter!(EDITED_SINCE_METRIC).increment(1);
                return Ok(None);
            }
            (
                MessageRef::item(subject.thread.clone()),
                subject.description.clone(),
            )
        }
    };
    let (text, mentions) = inbound::tokenize(integ, s, account, &raw).await;
    let text: String = text.chars().take(MAX_EVENT_TEXT_CHARS).collect();
    let message_url = match &in_note {
        Some(_) => todo.target_url.as_str(),
        None => subject.url.as_str(),
    };
    let location = place::location(
        subject.at.project,
        &subject.at.route,
        &subject.kind,
        &subject.facts,
        in_note.as_ref(),
        message_url,
    );
    let payload = MessagePosted {
        location: Some(location),
        space: space(integ, s, todo, subject.at.project).await?,
        thread_ref: Some(message_ref.thread.to_string()),
        message_ref: message_ref.to_string(),
        author: person(integ, s, author).await?,
        files: inbound::uploads(subject.at.project, &raw),
        text,
        mentions,
        bot_mentioned: true,
        addressed_bot_ref: account.user_ref(),
    };
    event(integ, todo, EventKind::MessagePosted, &payload).map(Some)
}

/// What a tagging note says, its discussion, whether it is internal, and where it is.
struct Tagging {
    body: String,
    updated_at: String,
    discussion: String,
    internal: bool,
    /// Whether it answers an earlier note; unknown when its discussion is not listed.
    reply: Option<bool>,
    /// Its discussion's diff position, else its own.
    position: Option<Value>,
    /// The line of a commit comment that has no position (made through the commit comments
    /// route).
    legacy: Option<CodePosition>,
    /// The note's own `suggestions` member ([`place::with_suggestions`]).
    suggestions: Option<Value>,
}

/// A commit comment as the commit comments route lists it: the one place that says which line
/// a `LegacyDiffNote` is on (CE 19.5.9: the discussions give it no position).
#[derive(serde::Deserialize)]
struct CommitComment {
    #[serde(default)]
    note: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    line_type: Option<String>,
    #[serde(default)]
    author: User,
    #[serde(default)]
    created_at: String,
}

/// The line of a legacy commit comment, read best-effort with the account's own token: the tag
/// is delivered without it when the read fails or names no comment exactly.
async fn legacy_line(
    s: &Session<'_>,
    at: &Location,
    sha: &str,
    note: &notes::Note,
) -> Option<CodePosition> {
    let reply = s
        .get_q(&format!("{}/comments", at.path()), &[("per_page", "100")])
        .await
        .ok()?;
    let list: Vec<CommitComment> = parse(reply.body).ok()?;
    let c = list.into_iter().find(|c| {
        c.author.id == note.author.id && c.created_at == note.created_at && c.note == note.body
    })?;
    let line = c.line.map(|n| match c.line_type.as_deref() {
        Some("old") => LinePoint {
            old: Some(n),
            new: None,
        },
        _ => LinePoint {
            old: None,
            new: Some(n),
        },
    });
    let path = c.path?;
    Some(CodePosition {
        content: Some(PositionKind::Text),
        old_path: Some(path.clone()),
        new_path: Some(path),
        line,
        head_sha: Some(sha.to_owned()),
        ..CodePosition::default()
    })
}

/// A tagging note. It does not name its discussion, so the item's discussions are listed.
/// `None`: the note is gone.
///
/// An internal note whose discussion is not listed is delivered all the same (its answer is a
/// new internal note); any other waits for a later poll, since it could not be replied to.
async fn read_note(s: &Session<'_>, at: &Location, id: u64) -> R<Option<Tagging>> {
    let tagging = |note: notes::Note, discussion: String, reply, position: Option<Value>| Tagging {
        internal: note.is_internal(),
        updated_at: note.updated_at,
        body: note.body,
        discussion,
        reply,
        position: position.or(note.position).filter(|p| !p.is_null()),
        legacy: None,
        suggestions: note.suggestions,
    };
    if let Route::Commit { sha } = &at.route {
        let Some(p) = notes::find(s, at, id).await? else {
            return Ok(None);
        };
        let position = p.position().cloned();
        let legacy = match &position {
            None if p.note.kind.as_deref() == Some("LegacyDiffNote") => {
                legacy_line(s, at, sha, &p.note).await
            }
            _ => None,
        };
        let mut found = tagging(p.note, p.discussion, Some(p.reply), position);
        found.legacy = legacy;
        return Ok(Some(found));
    }
    let note = match s.get(&format!("{}/notes/{id}", at.path())).await {
        Ok(v) => parse::<notes::Note>(v)?,
        Err(e) if e.code == ErrorCode::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match notes::find(s, at, id).await? {
        Some(p) => {
            let position = p.position().cloned();
            Ok(Some(tagging(note, p.discussion, Some(p.reply), position)))
        }
        None if note.is_internal() => Ok(Some(tagging(
            note,
            UNKNOWN_DISCUSSION.to_owned(),
            None,
            None,
        ))),
        None => Err(OpError::new(
            ErrorCode::Unavailable,
            "the note's discussion is not listed",
        )),
    }
}

async fn addressed(
    integ: &Integ,
    s: &Session<'_>,
    account: &Account,
    todo: &Todo,
    subject: &Subject,
    author: &User,
    reason: AddressReason,
) -> R<InboundEvent> {
    let thread = subject.thread.to_string();
    let location = place::location(
        subject.at.project,
        &subject.at.route,
        &subject.kind,
        &subject.facts,
        None,
        &subject.url,
    );
    let payload = ItemAddressed {
        location: Some(location),
        space: space(integ, s, todo, subject.at.project).await?,
        thread_ref: thread.clone(),
        item: Item {
            reference: thread,
            kind: subject.kind.clone(),
            title: subject.title.clone(),
            url: subject.url.clone(),
        },
        actor: person(integ, s, author).await?,
        reason,
        message_ref: None,
        addressed_bot_ref: account.user_ref(),
    };
    event(integ, todo, EventKind::ItemAddressed, &payload)
}
