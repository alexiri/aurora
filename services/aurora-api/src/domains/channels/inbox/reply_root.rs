//! (FIX-389, D-606, C-1287, SEC-214) A reply made in a thread of a direct message: which event
//! of the conversation the thread starts with, and, when that is not known, whether the platform
//! may be asked for the thread.

use aurora_db::DbError;
use aurora_db::repo::{conversations, reply_roots, turns};
use aurora_protocol::connector::Sender;
use sqlx::PgConnection;
use uuid::Uuid;

/// What stands in front of the message when the replied-to message cannot be shown.
pub(super) const NOT_AVAILABLE: &str = "[The person replied to an earlier message that is not \
     available here. Ask about it if it matters.]";

/// The thread's first message, as this conversation knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Root {
    /// The event to quote.
    Found(i64),
    /// Redacted here: never quoted, and the platform is not asked for it.
    Redacted,
    Unknown,
}

/// The thread a direct message replies in.
#[derive(Debug, Clone, Copy)]
pub(super) struct Thread<'a> {
    pub integration: Uuid,
    pub space: &'a str,
    /// The platform message the thread starts with.
    pub root: &'a str,
    pub author: &'a str,
    pub agent: Uuid,
}

/// The turn a ledger key speaks of, for the keys that name one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Posted<'a> {
    /// A part of an answer (or its failure line).
    Answer(Uuid),
    /// The files that followed an answer.
    Files(Uuid),
    /// The "Working…" placeholder the answer (or failure line) was edited into.
    Edited(&'a str),
    /// The placeholder as it still is.
    Placeholder(&'a str),
    /// A turn's narration card.
    Narration(Uuid),
    /// A message the agent sent with a tool, from this conversation.
    Sent(Uuid),
}

fn posted(key: &str) -> Option<Posted<'_>> {
    let (kind, rest) = key.split_once(':')?;
    let id = || Uuid::parse_str(rest.split(':').next()?).ok();
    match kind {
        "answer" | "answer-repost" => id().map(Posted::Answer),
        "answer-files" => id().map(Posted::Files),
        "placeholder-answered" => Some(Posted::Edited(rest)),
        "placeholder" => Some(Posted::Placeholder(rest)),
        "narr" => id().map(Posted::Narration),
        "tool-msg" => id().map(Posted::Sent),
        _ => None,
    }
}

async fn keys(conn: &mut PgConnection, t: &Thread<'_>) -> Result<Vec<String>, DbError> {
    reply_roots::post_keys(conn, t.integration, t.space, t.author, t.root).await
}

/// The last of `events` that is the answer's, unless any of them was redacted.
fn quotable(events: &[reply_roots::EventRow]) -> Option<Root> {
    if events.iter().any(|e| e.redacted) {
        return Some(Root::Redacted);
    }
    events
        .iter()
        .rfind(|e| !e.interim)
        .map(|e| Root::Found(e.seq))
}

/// Which event of `conversation` the thread starts with: a message the person wrote, or what a
/// finished turn of this conversation posted.
pub(super) async fn find(
    conn: &mut PgConnection,
    conversation: Uuid,
    t: &Thread<'_>,
) -> Result<Root, DbError> {
    let written =
        reply_roots::queued_by_message(conn, conversation, t.integration, t.space, t.root).await?;
    if written.iter().any(|e| e.redacted) {
        return Ok(Root::Redacted);
    }
    if let Some(e) = written.first() {
        return Ok(Root::Found(e.seq));
    }
    for key in keys(conn, t).await? {
        let (turn, ty) = match posted(&key) {
            Some(Posted::Answer(turn)) => (turns::get(&mut *conn, turn).await?, "text"),
            Some(Posted::Files(turn)) => (turns::get(&mut *conn, turn).await?, "attachment"),
            Some(Posted::Edited(event)) => (
                turns::by_source_event(conn, conversation, event).await?,
                "text",
            ),
            _ => continue,
        };
        // Another conversation's turn is never quoted here; a turn that did not finish `done`
        // posted its failure line, not what it had written.
        let Some(turn) =
            turn.filter(|x| x.conversation_id == conversation && x.status.as_str() == "done")
        else {
            continue;
        };
        let events = reply_roots::turn_events(conn, conversation, turn.id, ty).await?;
        if let Some(root) = quotable(&events) {
            return Ok(root);
        }
    }
    Ok(Root::Unknown)
}

/// The agents the ledger says a post was made for; none when its key names none or what it
/// names is gone.
async fn agents_of(
    conn: &mut PgConnection,
    integration: Uuid,
    key: &str,
) -> Result<Vec<Uuid>, DbError> {
    Ok(match posted(key) {
        Some(Posted::Answer(turn) | Posted::Files(turn) | Posted::Narration(turn)) => {
            turns::get(conn, turn)
                .await?
                .map(|x| x.agent_id)
                .into_iter()
                .collect()
        }
        Some(Posted::Edited(event) | Posted::Placeholder(event)) => {
            reply_roots::event_agents(conn, integration, event).await?
        }
        Some(Posted::Sent(conversation)) => conversations::get(conn, conversation)
            .await?
            .map(|c| c.agent_id)
            .into_iter()
            .collect(),
        None => Vec::new(),
    })
}

/// Whether the platform may be asked for a thread whose first message is unknown. A dedicated
/// bot's account may have been another agent's before, and the direct message then holds what the
/// person and that agent said: no read once another agent has a link anywhere in the space, or
/// when the ledger shows that the first message was posted for another agent. A shared bot's
/// direct message may hold other agents' messages: only when the ledger shows that the first
/// message was posted for this agent, and no other agent has a link on the thread.
pub(super) async fn may_read(
    conn: &mut PgConnection,
    sender: &Sender,
    t: &Thread<'_>,
) -> Result<bool, DbError> {
    let dedicated = matches!(sender, Sender::Presence { .. });
    let elsewhere = if dedicated {
        reply_roots::space_has_other_agent(&mut *conn, t.integration, t.space, t.agent).await?
    } else {
        reply_roots::thread_has_other_agent(&mut *conn, t.integration, t.space, t.root, t.agent)
            .await?
    };
    if elsewhere {
        return Ok(false);
    }
    let mut owners = Vec::new();
    for key in keys(conn, t).await? {
        owners.extend(agents_of(conn, t.integration, &key).await?);
    }
    Ok(if dedicated {
        owners.iter().all(|a| *a == t.agent)
    } else {
        owners.contains(&t.agent)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_keys_name_their_turn() {
        let id = Uuid::now_v7();
        assert_eq!(posted(&format!("answer:{id}")), Some(Posted::Answer(id)));
        assert_eq!(posted(&format!("answer:{id}:2")), Some(Posted::Answer(id)));
        assert_eq!(
            posted(&format!("answer-repost:{id}")),
            Some(Posted::Answer(id))
        );
        assert_eq!(
            posted(&format!("answer-files:{id}")),
            Some(Posted::Files(id))
        );
        assert_eq!(
            posted("placeholder-answered:ev:1"),
            Some(Posted::Edited("ev:1"))
        );
        assert_eq!(posted(&format!("tool-msg:{id}:k")), Some(Posted::Sent(id)));
        assert_eq!(posted(&format!("approval:{id}")), None);
        assert_eq!(posted("answer:nonsense"), None);
    }
}
