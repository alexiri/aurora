//! `history.read` (docs/26 §History): the item's number, title and description first (without
//! `after`), then its notes of every discussion, without system notes; at most 20, oldest first.
//! A note says which discussion it answers in and which line of code it is on.

use std::collections::HashMap;

use aurora_protocol::connector::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{R, Session};
use crate::inbound::neutralize_tokens;
use crate::integ::{Account, Integ, Location, Route, parse};
use crate::notes::{self, Placed};
use crate::place;
use crate::refs::{ItemType, MessageRef, Thread, ThreadRef};
use crate::todos::User;

/// The core's cap.
const MAX_ENTRIES: u32 = 20;

#[derive(Default, Deserialize)]
struct Described {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    iid: Option<u64>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    author: Option<User>,
    #[serde(default)]
    author_name: Option<String>,
    #[serde(default)]
    created_at: String,
}

/// The text a person or the agent wrote, without the connector's own marker.
fn visible(body: &str) -> String {
    let mut text = body.to_owned();
    while let Some(start) = text.find("<!-- aurora-op:") {
        let end = text[start..]
            .find("-->")
            .map_or(text.len(), |e| start + e + 3);
        text.replace_range(start..end, "");
    }
    neutralize_tokens(text.trim_end())
        .chars()
        .take(MAX_EVENT_TEXT_CHARS)
        .collect()
}

fn author(integ: &Integ, own: &str, u: &User) -> Author {
    let reference = u.id.to_string();
    let bot = reference == own || u.bot || integ.users.get(&u.id).is_some_and(|c| c.bot);
    Author {
        reference,
        kind: if bot {
            AuthorKind::Bot
        } else {
            AuthorKind::Person
        },
        display_name: if u.name.is_empty() {
            u.username.clone()
        } else {
            u.name.clone()
        },
        email: None,
        email_verified: None,
        handle: (!u.username.is_empty()).then(|| format!("@{}", u.username)),
    }
}

/// One note; `answered` when its discussion has more than this one note to be read.
fn note_message(
    integ: &Integ,
    own: &str,
    thread: &Thread,
    p: &Placed,
    answered: bool,
) -> HistoryMessage {
    let on_mr = matches!(
        thread.item,
        ThreadRef::Item {
            kind: ItemType::MergeRequest,
            ..
        }
    );
    // The note's own proposals, on its discussion's line.
    let code = p
        .position()
        .and_then(|v| place::code(v, None))
        .map(|c| place::with_suggestions(c, p.note.suggestions.as_ref(), &p.note.body, on_mr));
    let named = answered || p.reply || code.is_some();
    HistoryMessage {
        message_ref: MessageRef::note(thread.clone(), p.note.id, &p.discussion).to_string(),
        author: author(integ, own, &p.note.author),
        text: visible(&p.note.body),
        at: p.note.created_at.clone(),
        discussion_ref: named.then(|| p.discussion.clone()),
        reply: named.then_some(p.reply),
        code,
    }
}

/// The item's first line: what it is, its number and its title, so that an item with no
/// description still says what it is about.
fn heading(at: &Location, thread: &Thread, item: &Described) -> String {
    let title = item.title.as_deref().unwrap_or_default().trim();
    let name = match (&at.route, &thread.item) {
        (Route::Commit { sha }, _) => {
            return format!("Commit {}", sha.chars().take(8).collect::<String>());
        }
        (Route::Item { iid, .. }, ThreadRef::Item { kind, .. }) => {
            let iid = item.iid.unwrap_or(*iid);
            match kind {
                ItemType::MergeRequest => format!("Merge request !{iid}"),
                ItemType::Issue => format!("Issue #{iid}"),
                ItemType::WorkItem => format!("Work item #{iid}"),
            }
        }
        (Route::Item { iid, .. }, ThreadRef::Commit { .. }) => format!("Item {iid}"),
    };
    if title.is_empty() {
        name
    } else {
        format!("{name}: {title}")
    }
}

async fn description(
    integ: &Integ,
    s: &Session<'_>,
    own: &str,
    thread: &Thread,
    at: &Location,
) -> R<HistoryMessage> {
    let item: Described = parse(s.get(&at.path()).await?)?;
    let heading = heading(at, thread, &item);
    let (text, by) = if matches!(at.route, Route::Commit { .. }) {
        // A commit names its author as a name, not as an account.
        let name = item.author_name.unwrap_or_default();
        (
            item.message.unwrap_or_default(),
            Author {
                reference: "commit-author".to_owned(),
                kind: AuthorKind::Person,
                display_name: name,
                email: None,
                email_verified: None,
                handle: None,
            },
        )
    } else {
        (
            item.description.unwrap_or_default(),
            author(integ, own, &item.author.unwrap_or_default()),
        )
    };
    // A commit's message is its title and description in one.
    let text = if text.trim().is_empty() {
        heading
    } else {
        format!("{heading}\n\n{text}")
    };
    Ok(HistoryMessage {
        message_ref: thread.to_string(),
        author: by,
        text: visible(&text),
        at: item.created_at,
        discussion_ref: None,
        reply: None,
        code: None,
    })
}

pub async fn read(
    integ: &Integ,
    s: &Session<'_>,
    account: &Account,
    h: &HistoryReadOp,
) -> R<Value> {
    let thread = h
        .thread_ref
        .as_deref()
        .and_then(Thread::parse)
        .ok_or_else(|| OpError::new(ErrorCode::Invalid, "history is read per item"))?;
    let at = integ.locate(s, &thread.item).await?;
    if at.project.to_string() != h.space_ref {
        return Err(OpError::new(
            ErrorCode::Invalid,
            "the item is not in that project",
        ));
    }
    let limit = h.limit.clamp(1, MAX_ENTRIES) as usize;
    let all = notes::all(s, &at).await?;
    let here = |r: &String| MessageRef::parse(r).filter(|m| m.thread == thread);
    let index = |m: &MessageRef| {
        let id = m.note.as_ref()?.0;
        all.iter().position(|p| p.note.id == id)
    };
    let mut slice: &[Placed] = &all;
    // Up to `before`: a tag in the description has nothing before it.
    if let Some(before) = h.before.as_ref().and_then(here) {
        match (&before.note, index(&before)) {
            (None, _) => slice = &[],
            (Some(_), Some(i)) => slice = &all[..i],
            (Some(_), None) => {}
        }
    }
    let after = h.after.as_ref();
    if let Some(m) = after.and_then(here)
        && let Some(i) = index(&m)
    {
        slice = slice.get(i + 1..).unwrap_or_default();
    }
    // What is read as context is answered where the tag is. Internal notes are context only in
    // the internal conversation, and only when the tag (`before`) is an internal note itself;
    // with no tag, or one that cannot be found, they are left out.
    let internal = thread.internal
        && h.before
            .as_ref()
            .and_then(here)
            .and_then(|m| index(&m))
            .is_some_and(|i| all[i].note.is_internal());
    let readable: Vec<&Placed> = slice
        .iter()
        .filter(|p| internal || !p.note.is_internal())
        .collect();
    let own = account.user_ref();
    let mut messages = Vec::new();
    // The description is the thread's first message, and only when nothing is asked "after".
    let first = after.is_none();
    if first {
        messages.push(description(integ, s, &own, &thread, &at).await?);
    }
    let room = limit - messages.len();
    let newest = &readable[readable.len().saturating_sub(room)..];
    // Which discussions have more than one note to be read here.
    let mut notes_in: HashMap<&str, usize> = HashMap::new();
    for p in all.iter().filter(|p| internal || !p.note.is_internal()) {
        *notes_in.entry(p.discussion.as_str()).or_default() += 1;
    }
    messages.extend(newest.iter().map(|p| {
        let answered = notes_in.get(p.discussion.as_str()).is_some_and(|n| *n > 1);
        note_message(integ, &own, &thread, p, answered)
    }));
    Ok(json!(HistoryResult { messages }))
}
