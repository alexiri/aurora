//! (FIX-389, D-606) What Aurora holds about the message a platform reply's thread starts with:
//! the events it may be quoted from, and the facts that decide whether the platform may be asked
//! for the thread instead. Reads only.

use crate::DbError;
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

/// An event of a turn as a quote candidate.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct EventRow {
    pub seq: i64,
    pub redacted: bool,
    /// Text written before a later tool call (never the answer). Not kept by a redaction.
    pub interim: bool,
}

/// The events of type `ty` of one turn of `conversation`, in order.
pub async fn turn_events(
    conn: &mut PgConnection,
    conversation: Uuid,
    turn: Uuid,
    ty: &str,
) -> Result<Vec<EventRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT seq, redacted_at IS NOT NULL AS redacted,
                COALESCE(payload->>'interim', 'false') = 'true' AS interim
           FROM transcript_events
          WHERE conversation_id = $1 AND turn_id = $2 AND type = $3
            AND (redacted_at IS NOT NULL OR type <> 'text' OR COALESCE(payload->>'text', '') <> '')
          ORDER BY seq",
    )
    .bind(conversation)
    .bind(turn)
    .bind(ty)
    .fetch_all(conn)
    .await?)
}

/// The `turn.queued` events of the turns of `conversation` that the platform message
/// `message_ref` of this integration and space made, in order.
pub async fn queued_by_message(
    conn: &mut PgConnection,
    conversation: Uuid,
    integration: Uuid,
    space_ref: &str,
    message_ref: &str,
) -> Result<Vec<EventRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT e.seq, e.redacted_at IS NOT NULL AS redacted, false AS interim
           FROM turns t
           JOIN thread_links l ON l.id::text = t.door->>'thread_link_id'
           JOIN transcript_events e
             ON e.conversation_id = t.conversation_id AND e.turn_id = t.id
                AND e.type = 'turn.queued'
          WHERE t.conversation_id = $1 AND t.door->>'kind' = 'thread' AND t.door->>'ref' = $4
            AND l.integration_id = $2 AND l.space_ref = $3
          ORDER BY e.seq",
    )
    .bind(conversation)
    .bind(integration)
    .bind(space_ref)
    .bind(message_ref)
    .fetch_all(conn)
    .await?)
}

/// The ledger keys of the delivered posts of this integration that made the message
/// `message_ref`, sent to the space `space_ref` or directly to the person `user_ref`.
pub async fn post_keys(
    conn: &mut PgConnection,
    integration: Uuid,
    space_ref: &str,
    user_ref: &str,
    message_ref: &str,
) -> Result<Vec<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT dedupe_key FROM channel_ops
          WHERE integration_id = $1 AND kind = 'message.post' AND status = 'done'
            AND dedupe_key IS NOT NULL AND result->>'message_ref' = $4
            AND (payload->'target'->>'space_ref' = $2 OR payload->'target'->>'user_ref' = $3)",
    )
    .bind(integration)
    .bind(space_ref)
    .bind(user_ref)
    .bind(message_ref)
    .fetch_all(conn)
    .await?)
}

/// Whether the platform message `event_id` made a turn of `agent` through this integration.
pub async fn event_made_turn_of<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    agent: Uuid,
    event_id: &str,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM thread_links l
           JOIN turns t ON t.conversation_id = l.conversation_id AND t.source_event_id = $3
          WHERE l.integration_id = $1 AND l.agent_id = $2
            AND t.door->>'thread_link_id' = l.id::text)",
    )
    .bind(integration)
    .bind(agent)
    .bind(event_id)
    .fetch_one(exec)
    .await?)
}

/// Whether anything in any conversation of `agent` was ever redacted. A post can come from any
/// of them (a schedule run, a message sent from another chat), so the thread it starts may hold
/// what was redacted there.
pub async fn agent_has_redaction<'e, E: PgExecutor<'e>>(
    exec: E,
    agent: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM conversations c
          WHERE c.agent_id = $1 AND EXISTS (SELECT 1 FROM transcript_events e
            WHERE e.conversation_id = c.id AND e.redacted_at IS NOT NULL))",
    )
    .bind(agent)
    .fetch_one(exec)
    .await?)
}

/// The thread link the newest turn of `conversation` came through (`None`: there is no turn, or
/// it came another way), not counting the turn of the event `except`.
pub async fn last_turn_link<'e, E: PgExecutor<'e>>(
    exec: E,
    conversation: Uuid,
    except: &str,
) -> Result<Option<String>, DbError> {
    let row: Option<(Option<String>,)> = sqlx::query_as(
        "SELECT door->>'thread_link_id' FROM turns
          WHERE conversation_id = $1 AND source_event_id IS DISTINCT FROM $2
          ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(conversation)
    .bind(except)
    .fetch_optional(exec)
    .await?;
    Ok(row.and_then(|r| r.0))
}

/// Whether a turn of `conversation` other than the event `except`'s came through `link`.
pub async fn link_has_turn<'e, E: PgExecutor<'e>>(
    exec: E,
    conversation: Uuid,
    link: Uuid,
    except: &str,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM turns
          WHERE conversation_id = $1 AND door->>'thread_link_id' = $2::text
            AND source_event_id IS DISTINCT FROM $3)",
    )
    .bind(conversation)
    .bind(link)
    .bind(except)
    .fetch_one(exec)
    .await?)
}

/// Whether an agent other than `agent` has a link anywhere in this space of the integration.
pub async fn space_has_other_agent<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    space_ref: &str,
    agent: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM thread_links
          WHERE integration_id = $1 AND space_ref = $2 AND agent_id <> $3)",
    )
    .bind(integration)
    .bind(space_ref)
    .bind(agent)
    .fetch_one(exec)
    .await?)
}

/// Whether an agent other than `agent` has a link on this platform thread.
pub async fn thread_has_other_agent<'e, E: PgExecutor<'e>>(
    exec: E,
    integration: Uuid,
    space_ref: &str,
    thread_ref: &str,
    agent: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM thread_links
          WHERE integration_id = $1 AND space_ref = $2 AND thread_ref = $3 AND agent_id <> $4)",
    )
    .bind(integration)
    .bind(space_ref)
    .bind(thread_ref)
    .bind(agent)
    .fetch_one(exec)
    .await?)
}
