//! `history.read` (docs/27 §History): the issue's key, title and description first (without
//! `after`), then its comments; at most 20, oldest first.

use aurora_protocol::connector::*;
use serde_json::{Value, json};

use crate::api::{R, Session, parse};
use crate::inbound;
use crate::integ::Account;
use crate::model::{Comment, CommentPage, History, Issue, User};
use crate::ops::{in_project, invalid};
use crate::poll::{self, COMMENT_PAGE};
use crate::refs::{self, MessageRef, Thread};

/// The core's cap.
const MAX_ENTRIES: u32 = 20;

fn author(me: &User, u: Option<&User>) -> Author {
    let nobody = User::default();
    let u = u.unwrap_or(&nobody);
    let name = if u.name.is_empty() {
        "unknown".to_owned()
    } else {
        u.name.clone()
    };
    Author {
        kind: if u.is(me) {
            AuthorKind::Bot
        } else {
            AuthorKind::Person
        },
        display_name: if u.shown().is_empty() {
            name.clone()
        } else {
            u.shown().to_owned()
        },
        handle: inbound::handle_of(&name),
        reference: name,
        email: None,
        email_verified: None,
    }
}

/// Who the description's words are: anyone who may edit the issue may rewrite it, so the last
/// editor in its changelog. `None` (unknown): the changelog was not answered whole, or the
/// creator edited it after someone else did, whose words may still be in it.
fn description_speaker(issue: &Issue) -> Option<&User> {
    let log = &issue.changelog;
    if log.total.is_none_or(|total| total > log.histories.len()) {
        return None;
    }
    let creator = issue.fields.creator.as_ref();
    let edits = poll::description_edits(&log.histories);
    let Some((last, _)) = edits.last() else {
        return creator;
    };
    let by_creator = |h: &History| h.author.as_ref().zip(creator).is_some_and(|(a, c)| a.is(c));
    if !by_creator(last) {
        return last.author.as_ref();
    }
    edits
        .iter()
        .all(|(h, _)| by_creator(h))
        .then_some(creator)
        .flatten()
}

/// The issue's newest comments, oldest first.
async fn newest(s: &Session<'_>, issue: u64) -> R<Vec<Comment>> {
    let max = COMMENT_PAGE.to_string();
    let reply = s
        .get_q(
            &format!("/rest/api/2/issue/{issue}/comment"),
            &[
                ("orderBy", "-created"),
                ("maxResults", &max),
                ("startAt", "0"),
            ],
        )
        .await?;
    if !reply.ok() {
        return Err(reply.error());
    }
    let mut all = parse::<CommentPage>(reply.body)?.comments;
    all.sort_by_key(|c| (crate::model::time(&c.created), c.number()));
    Ok(all)
}

pub async fn read(s: &Session<'_>, account: &Account, h: &HistoryReadOp) -> R<Value> {
    let thread = h
        .thread_ref
        .as_deref()
        .and_then(Thread::parse)
        .ok_or_else(|| invalid("history is read per issue"))?;
    in_project(account, s, thread.issue, &h.space_ref).await?;
    let me = account.me(s).await?;
    let limit = h.limit.clamp(1, MAX_ENTRIES) as usize;
    let all = newest(s, thread.issue).await?;
    let here = |r: &String| MessageRef::parse(r).filter(|m| m.issue() == thread.issue);
    let index = |m: &MessageRef| match m {
        MessageRef::Issue(_) => None,
        MessageRef::Comment { comment, .. } => {
            all.iter().position(|c| c.number() == Some(*comment))
        }
    };
    let before = h.before.as_ref().and_then(here);
    let mut slice: &[Comment] = &all;
    // Up to `before`: a tag in the description has no comment before it.
    match &before {
        Some(MessageRef::Issue(_)) => slice = &[],
        Some(m) => {
            if let Some(i) = index(m) {
                slice = &all[..i];
            }
        }
        None => {}
    }
    let after = h.after.as_ref();
    if let Some(m) = after.and_then(here)
        && let Some(i) = index(&m)
    {
        slice = slice.get(i + 1..).unwrap_or_default();
    }
    // What is read as context is answered where the tag is. A restricted comment is context
    // only in the conversation of its own restriction, and only when the tag (`before`) is
    // such a comment itself.
    let restricted_tag = thread.visibility.is_some()
        && before
            .as_ref()
            .and_then(index)
            .is_some_and(|i| all[i].visibility == thread.visibility);
    let readable: Vec<&Comment> = slice
        .iter()
        .filter(|c| match &c.visibility {
            None => true,
            Some(v) => {
                restricted_tag && refs::supported(v) && thread.visibility.as_ref() == Some(v)
            }
        })
        .collect();
    let mut messages = Vec::new();
    // The description is the thread's first message, and only when nothing is asked "after".
    if after.is_none() {
        let issue: Issue = parse(
            s.get(&format!(
                "/rest/api/2/issue/{}?fields=summary,description,creator,created&expand=changelog",
                thread.issue
            ))
            .await?,
        )?;
        let f = &issue.fields;
        // The key and title first, so that an issue with no description still says what it
        // is about.
        let mut text = format!("{}: {}", issue.key, inbound::title(f.summary.as_deref()));
        if let Some(d) = f.description.as_deref().filter(|d| !d.trim().is_empty()) {
            text.push_str("\n\n");
            text.push_str(d);
        }
        messages.push(HistoryMessage {
            message_ref: MessageRef::Issue(thread.clone()).to_string(),
            // Never the reporter: anyone who may edit the issue sets that.
            author: author(&me, description_speaker(&issue)),
            text: inbound::readable(&text),
            at: crate::model::time(&f.created).map_or_else(String::new, crate::model::rfc3339),
            discussion_ref: None,
            reply: None,
            code: None,
        });
    }
    let room = limit - messages.len();
    let newest = &readable[readable.len().saturating_sub(room)..];
    messages.extend(newest.iter().filter_map(|c| {
        Some(HistoryMessage {
            message_ref: MessageRef::Comment {
                issue: thread.issue,
                comment: c.number()?,
                visibility: c.visibility.clone(),
            }
            .to_string(),
            // Who wrote these words: an editor's are never shown as the first writer's.
            author: author(&me, c.speaker()),
            text: inbound::readable(&c.body),
            at: crate::model::time(&c.created).map_or_else(String::new, crate::model::rfc3339),
            discussion_ref: None,
            reply: None,
            code: None,
        })
    }));
    Ok(json!(HistoryResult { messages }))
}
