//! Turns and follow-ups (docs/03 §6, docs/10 §Turns). Both live in `turns` (`role`).
//!
//! Lock order for writers that touch several rows: conversation row, then turn rows.
//! Every state change is **fenced** on the expected current status and returns `None` when the
//! fence no longer holds (idempotent replays, I-25).

use crate::DbError;
use crate::repo::hosted::AttachmentMeta;
use chrono::{DateTime, Utc};
use sqlx::{Connection, PgConnection, PgExecutor};
use uuid::Uuid;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TurnRow {
    pub id: Uuid,
    pub conversation_id: Uuid,
    pub agent_id: Uuid,
    pub role: String,
    pub status: String,
    pub parent_turn_id: Option<Uuid>,
    pub door: serde_json::Value,
    pub speaker_kind: String,
    pub speaker_user_id: Option<Uuid>,
    pub speaker_label: String,
    pub text: String,
    pub source_event_id: Option<String>,
    pub abort_requested_at: Option<DateTime<Utc>>,
    pub send_now_requested_at: Option<DateTime<Utc>>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub usage: Option<serde_json::Value>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub attachment_ids: Vec<Uuid>,
    /// (P5-CHAT-1, C-725) The `seq` of the event this message replies to.
    pub reply_to_seq: Option<i64>,
    /// (FIX-146, D-232) the W3C traceparent of the span that inserted the turn.
    pub trace_context: Option<String>,
    /// (FIX-225, C-1153) Follow-ups: the engine handed it to the live turn (stamped once).
    pub steer_delivered_at: Option<DateTime<Utc>>,
    /// (FIX-225) Follow-ups: a person asked to steer it.
    pub steer_requested_at: Option<DateTime<Utc>>,
    /// (FIX-225) Follow-ups: the harness did not take the steer (`missed` | `refused`).
    pub steer_error: Option<String>,
    /// (FIX-225) Follow-ups: last edit by its author.
    pub edited_at: Option<DateTime<Utc>>,
}

const COLS: &str = "turns.id, turns.conversation_id, turns.agent_id, turns.role, turns.status, \
    turns.parent_turn_id, turns.door, turns.speaker_kind, turns.speaker_user_id, \
    turns.speaker_label, turns.text, turns.source_event_id, turns.reply_to_seq, \
    turns.trace_context, \
    turns.steer_delivered_at, turns.steer_requested_at, turns.steer_error, turns.edited_at, \
    turns.abort_requested_at, \
    turns.send_now_requested_at, turns.error_code, turns.error_message, turns.usage, \
    turns.started_at, turns.finished_at, turns.created_at, \
    COALESCE((SELECT array_agg(a.id ORDER BY a.created_at, a.id) FROM attachments a \
        WHERE a.turn_id = turns.id AND NOT a.from_peer), '{}'::uuid[]) AS attachment_ids";

const ACTIVE: &str = "('queued','dispatched','running')";

pub struct NewTurn<'a> {
    pub conversation_id: Uuid,
    pub agent_id: Uuid,
    pub door: &'a serde_json::Value,
    /// `person` | `bot` | `agent` | `system`
    pub speaker_kind: &'a str,
    pub speaker_user_id: Option<Uuid>,
    pub speaker_label: &'a str,
    pub text: &'a str,
    pub source_event_id: Option<&'a str>,
    /// (C-725) validated by the caller.
    pub reply_to_seq: Option<i64>,
    /// (FIX-146, SEC-88) the inserting span's W3C traceparent, from the API's own span only
    /// (never from a sandbox or supervisor); an invalid value is stored as NULL.
    pub trace_context: Option<&'a str>,
}

/// `trace_context` of the given turns (those that have one), for work items (C-732 (3)).
pub async fn trace_contexts<'e, E: PgExecutor<'e>>(
    exec: E,
    ids: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, String>, DbError> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, trace_context FROM turns WHERE id = ANY($1) AND trace_context IS NOT NULL",
    )
    .bind(ids)
    .fetch_all(exec)
    .await?;
    Ok(rows.into_iter().collect())
}

/// The `trace_context` of the oldest queued turn of an agent: the turn that triggered a
/// `sandbox.start` (a start with no queued turn — wake, schedule — starts its own trace).
pub async fn queued_trace_context<'e, E: PgExecutor<'e>>(
    exec: E,
    agent_id: Uuid,
) -> Result<Option<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT trace_context FROM turns WHERE agent_id = $1 AND role = 'turn'
            AND status = 'queued' ORDER BY created_at, id LIMIT 1",
    )
    .bind(agent_id)
    .fetch_optional(exec)
    .await?
    .flatten())
}

/// The format the `turns.trace_context` CHECK enforces.
pub fn valid_traceparent(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 55
        && s.starts_with("00-")
        && b[35] == b'-'
        && b[52] == b'-'
        && s.bytes().enumerate().all(|(i, c)| {
            matches!(i, 2 | 35 | 52) || c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
        })
}

pub enum Created {
    Turn(TurnRow),
    Followup(TurnRow),
}

pub async fn get<'e, E: PgExecutor<'e>>(exec: E, id: Uuid) -> Result<Option<TurnRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM turns WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(exec)
    .await?)
}

/// The active `turn` (queued/dispatched/running) of a conversation.
pub async fn active_turn<'e, E: PgExecutor<'e>>(
    exec: E,
    conversation_id: Uuid,
) -> Result<Option<TurnRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM turns WHERE conversation_id = $1 AND role = 'turn' AND status IN {ACTIVE}"
    )))
    .bind(conversation_id)
    .fetch_optional(exec)
    .await?)
}

/// The `turn` of a conversation that ran and finished last (a turn that never started, such as
/// a cancelled queued one, does not count).
pub async fn latest_finished<'e, E: PgExecutor<'e>>(
    exec: E,
    conversation_id: Uuid,
) -> Result<Option<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM turns WHERE conversation_id = $1 AND role = 'turn'
           AND started_at IS NOT NULL AND finished_at IS NOT NULL
         ORDER BY finished_at DESC, id DESC LIMIT 1",
    )
    .bind(conversation_id)
    .fetch_optional(exec)
    .await?)
}

pub async fn active_turns<'e, E: PgExecutor<'e>>(
    exec: E,
    conversation_ids: &[Uuid],
) -> Result<Vec<TurnRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM turns WHERE conversation_id = ANY($1) AND role = 'turn' AND status IN {ACTIVE}"
    )))
    .bind(conversation_ids)
    .fetch_all(exec)
    .await?)
}

async fn insert(
    conn: &mut PgConnection,
    n: &NewTurn<'_>,
    role: &str,
    status: &str,
    parent: Option<Uuid>,
) -> Result<TurnRow, DbError> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO turns (id, conversation_id, agent_id, role, status, parent_turn_id, door,
            speaker_kind, speaker_user_id, speaker_label, text, source_event_id, reply_to_seq,
            trace_context)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)",
    )
    .bind(id)
    .bind(n.conversation_id)
    .bind(n.agent_id)
    .bind(role)
    .bind(status)
    .bind(parent)
    .bind(n.door)
    .bind(n.speaker_kind)
    .bind(n.speaker_user_id)
    .bind(n.speaker_label)
    .bind(n.text)
    .bind(n.source_event_id)
    .bind(n.reply_to_seq)
    .bind(n.trace_context.filter(|t| valid_traceparent(t)))
    .execute(&mut *conn)
    .await?;
    get(&mut *conn, id).await?.ok_or(DbError::NotFound)
}

fn is_active_conflict(e: &DbError) -> bool {
    matches!(e, DbError::UniqueViolation { constraint: Some(c) } if c == "turns_one_active_per_conversation_uq")
}

/// Insert a `queued` turn; if the partial unique index rejects it (an active turn exists) insert a
/// `joining` follow-up under that turn instead (the index is the race arbiter). Emits
/// `NOTIFY aurora_work` on commit. A `source_event_id` duplicate surfaces as `UniqueViolation`.
pub async fn create(conn: &mut PgConnection, n: &NewTurn<'_>) -> Result<Created, DbError> {
    for _ in 0..4 {
        let mut sp = conn.begin().await?;
        match insert(&mut sp, n, "turn", "queued", None).await {
            Ok(row) => {
                sp.commit().await?;
                return Ok(Created::Turn(row));
            }
            Err(e) if is_active_conflict(&e) => sp.rollback().await?,
            Err(e) => return Err(e),
        }
        // Share-lock the live turn so a concurrent finish waits for (and then sees) the follow-up.
        let parent: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM turns WHERE conversation_id = $1 AND role = 'turn' AND status IN {ACTIVE} FOR SHARE"
        )))
        .bind(n.conversation_id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(p) = parent {
            let row = insert(conn, n, "followup", "joining", Some(p)).await?;
            return Ok(Created::Followup(row));
        }
        // The live turn finished in between: retry as a fresh turn.
    }
    Err(DbError::Other(sqlx::Error::Protocol(
        "turn creation did not settle".into(),
    )))
}

/// `dispatched` -> `running` (supervisor `turn.started`); fenced.
pub async fn set_running(
    conn: &mut PgConnection,
    id: Uuid,
    boot_id: Option<Uuid>,
) -> Result<Option<TurnRow>, DbError> {
    let done = sqlx::query(
        "UPDATE turns SET status = 'running', started_at = COALESCE(started_at, now()),
            last_progress_at = now(), boot_id = COALESCE($2, boot_id), updated_at = now()
         WHERE id = $1 AND role = 'turn' AND status = 'dispatched'",
    )
    .bind(id)
    .bind(boot_id)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(None);
    }
    get(conn, id).await
}

/// End an active turn (`done` | `failed` | `aborted`); fenced on the turn still being active, so a
/// replayed terminal report returns `None`.
pub async fn finish(
    conn: &mut PgConnection,
    id: Uuid,
    status: &str,
    error_code: Option<&str>,
    error_message: Option<&str>,
    usage: Option<&serde_json::Value>,
) -> Result<Option<TurnRow>, DbError> {
    if !matches!(status, "done" | "failed" | "aborted") {
        return Err(DbError::CheckViolation {
            constraint: Some("turns_finish_status".into()),
        });
    }
    // (FIX-253 review) The answer's Stop ends at the terminal transition: a leftover flag would
    // arm the background-stop dispatch for a turn whose Background activity entry only says what
    // kept running. A stop of the finished turn's entry sets the flag again afterwards.
    let done = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE turns SET status = $2, error_code = $3, error_message = $4, usage = COALESCE($5, usage),
            abort_requested_at = NULL, finished_at = now(), updated_at = now()
         WHERE id = $1 AND role = 'turn' AND status IN {ACTIVE}"
    )))
    .bind(id)
    .bind(status)
    .bind(error_code)
    .bind(error_message)
    .bind(usage)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(None);
    }
    get(conn, id).await
}

/// Mark an active turn abort-requested (idempotent); returns the row or `None` when finished.
pub async fn request_abort(conn: &mut PgConnection, id: Uuid) -> Result<Option<TurnRow>, DbError> {
    let done = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE turns SET abort_requested_at = COALESCE(abort_requested_at, now()), updated_at = now()
         WHERE id = $1 AND role = 'turn' AND status IN {ACTIVE}"
    )))
    .bind(id)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(None);
    }
    get(conn, id).await
}

/// (FIX-253, D-490) Set the abort flag on a **finished** turn so the due-work dispatch releases
/// the conversation's idle harness session and its background work with it. Only a turn that has
/// an unstopped Background activity entry that no newer one replaced qualifies, and only once:
/// the **Stop requested** mark
/// the first request leaves stands until the supervisor's release is acknowledged
/// (FIX-253 review) — until then the request is in flight, never re-armed by a second Stop.
pub async fn request_background_stop(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<TurnRow>, DbError> {
    let done = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE turns SET abort_requested_at = COALESCE(abort_requested_at, now()), updated_at = now()
         WHERE id = $1 AND role = 'turn' AND status NOT IN {ACTIVE}
           AND EXISTS (
             SELECT 1 FROM transcript_events e
             WHERE e.conversation_id = turns.conversation_id AND e.turn_id = turns.id
               AND e.type = 'notice' AND e.payload->>'code' = 'background_activity'
               AND NOT EXISTS (
                 SELECT 1 FROM transcript_events e2
                 WHERE e2.conversation_id = e.conversation_id AND e2.seq > e.seq
                   AND e2.type = 'notice'
                   AND e2.payload->>'code' IN
                     ('background_activity', 'background_stopped', 'background_stop_requested')))"
    )))
    .bind(id)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(None);
    }
    get(conn, id).await
}

/// Set the send-now flag on an active turn (idempotent).
pub async fn request_send_now(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<TurnRow>, DbError> {
    let done = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE turns SET send_now_requested_at = COALESCE(send_now_requested_at, now()), updated_at = now()
         WHERE id = $1 AND role = 'turn' AND status IN {ACTIVE}"
    )))
    .bind(id)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(None);
    }
    get(conn, id).await
}

/// `joining` follow-ups of a turn, oldest first, row-locked.
pub async fn joining_of(conn: &mut PgConnection, parent: Uuid) -> Result<Vec<TurnRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM turns WHERE parent_turn_id = $1 AND role = 'followup' AND status = 'joining'
         ORDER BY created_at, id FOR UPDATE"
    )))
    .bind(parent)
    .fetch_all(&mut *conn)
    .await?)
}

/// `joining` -> `joined` (supervisor `message.joined`); fenced.
pub async fn mark_joined(conn: &mut PgConnection, id: Uuid) -> Result<Option<TurnRow>, DbError> {
    let done = sqlx::query(
        "UPDATE turns SET status = 'joined', updated_at = now()
         WHERE id = $1 AND role = 'followup' AND status = 'joining'",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(None);
    }
    get(conn, id).await
}

/// Due-work arm 7's claim (C-1153): stamp `steer_delivered_at` once and return the row **as it is
/// now**, so the text delivered to the harness is the text stored (an edit that committed after the
/// candidate was read is not lost). It re-checks everything the candidate read assumed: still
/// `joining`, not yet delivered, and someone asked to steer it or it is a platform-made `system`
/// follow-up. `None` when the row changed (edited out of reach, cancelled, promoted, delivered).
/// The caller holds the conversation lock, which every edit, cancel and steer also takes.
pub async fn claim_steer(conn: &mut PgConnection, id: Uuid) -> Result<Option<TurnRow>, DbError> {
    let done = sqlx::query(
        "UPDATE turns SET steer_delivered_at = now(), updated_at = now()
         WHERE id = $1 AND role = 'followup' AND status = 'joining' AND steer_delivered_at IS NULL
           AND (steer_requested_at IS NOT NULL OR door->>'kind' = 'system')",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(None);
    }
    get(conn, id).await
}

/// *Waiting* (C-1155): `joining`, and the harness has not been handed it (or was, and failed).
const WAITING: &str =
    "status = 'joining' AND (steer_delivered_at IS NULL OR steer_error IS NOT NULL)";

/// Lock one follow-up row (`FOR UPDATE`); the caller took the conversation lock first (lock order:
/// conversation, then turn rows). `None` when `id` is not a follow-up.
pub async fn lock_followup(conn: &mut PgConnection, id: Uuid) -> Result<Option<TurnRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM turns WHERE id = $1 AND role = 'followup' FOR UPDATE"
    )))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?)
}

/// A person asked to steer a follow-up (idempotent); `None` unless it is `joining` and not yet
/// handed to the harness. Call under [`lock_followup`].
pub async fn request_steer(conn: &mut PgConnection, id: Uuid) -> Result<Option<TurnRow>, DbError> {
    let done = sqlx::query(
        "UPDATE turns SET steer_requested_at = COALESCE(steer_requested_at, now()), updated_at = now()
         WHERE id = $1 AND role = 'followup' AND status = 'joining' AND steer_delivered_at IS NULL",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(None);
    }
    get(conn, id).await
}

/// Withdraw a waiting follow-up: `joining` -> `cancelled` (never promoted). `None` unless waiting.
pub async fn cancel_followup(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<TurnRow>, DbError> {
    let done = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE turns SET status = 'cancelled', updated_at = now()
         WHERE id = $1 AND role = 'followup' AND {WAITING}"
    )))
    .bind(id)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(None);
    }
    get(conn, id).await
}

/// Replace the text of a waiting follow-up. `None` unless waiting (so never after delivery).
pub async fn edit_followup(
    conn: &mut PgConnection,
    id: Uuid,
    text: &str,
) -> Result<Option<TurnRow>, DbError> {
    let done = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE turns SET text = $2, edited_at = now(), updated_at = now()
         WHERE id = $1 AND role = 'followup' AND {WAITING}"
    )))
    .bind(id)
    .bind(text)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(None);
    }
    get(conn, id).await
}

/// The harness did not take a steer (`missed` | `refused`): the follow-up stays `joining`, is not
/// re-sent (`steer_delivered_at` stays stamped) and is promoted when the turn ends. Fenced on the
/// row still being `joining`; `None` when it joined, was promoted or cancelled meanwhile.
pub async fn set_steer_error(
    conn: &mut PgConnection,
    id: Uuid,
    reason: &str,
) -> Result<Option<TurnRow>, DbError> {
    let done = sqlx::query(
        "UPDATE turns SET steer_error = $2, updated_at = now()
         WHERE id = $1 AND role = 'followup' AND status = 'joining'
           AND steer_delivered_at IS NOT NULL AND steer_error IS NULL",
    )
    .bind(id)
    .bind(reason)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(None);
    }
    return_followup_files(conn, id).await?;
    get(conn, id).await
}

/// Move the files bound to a follow-up to the turn that receives its text: a turn of the same
/// conversation and agent, else nothing moves. Returns the files moved, oldest first.
pub async fn hand_followup_files(
    conn: &mut PgConnection,
    followup_id: Uuid,
    turn_id: Uuid,
) -> Result<Vec<AttachmentMeta>, DbError> {
    Ok(sqlx::query_as(
        "WITH moved AS (
           UPDATE attachments a SET turn_id = t.id, updated_at = now()
             FROM turns f JOIN turns t ON t.conversation_id = f.conversation_id
                  AND t.agent_id = f.agent_id AND t.role = 'turn'
            WHERE f.id = $1 AND f.role = 'followup' AND t.id = $2
              AND a.turn_id = f.id AND a.conversation_id = f.conversation_id
              AND a.direction = 'in' AND a.purged_at IS NULL AND NOT a.from_peer
           RETURNING a.id, a.filename, a.size_bytes, a.created_at)
         SELECT id, filename, size_bytes FROM moved ORDER BY created_at, id",
    )
    .bind(followup_id)
    .bind(turn_id)
    .fetch_all(conn)
    .await?)
}

/// Take back the files a still `joining` follow-up handed to its running turn (the steer did not
/// arrive). The message's own `turn.queued` event says which files are its.
async fn return_followup_files(conn: &mut PgConnection, followup_id: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE attachments a SET turn_id = f.id, updated_at = now()
           FROM turns f JOIN transcript_events e ON e.conversation_id = f.conversation_id
                AND e.turn_id = f.id AND e.type = 'turn.queued'
          WHERE f.id = $1 AND f.role = 'followup' AND f.status = 'joining'
            AND a.turn_id = f.parent_turn_id AND a.conversation_id = f.conversation_id
            AND a.direction = 'in' AND NOT a.from_peer
            AND (e.payload -> 'attachments') ? a.id::text",
    )
    .bind(followup_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// (C-1154) The conversation's `joining` follow-ups whose parent turn is still active, oldest
/// first, at most `limit`.
pub async fn waiting_of_conversation<'e, E: PgExecutor<'e>>(
    exec: E,
    conversation_id: Uuid,
    limit: i64,
) -> Result<Vec<TurnRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM turns WHERE turns.conversation_id = $1 AND turns.role = 'followup'
           AND turns.status = 'joining'
           AND EXISTS (SELECT 1 FROM turns p WHERE p.id = turns.parent_turn_id AND p.role = 'turn'
                       AND p.status IN {ACTIVE})
         ORDER BY turns.created_at, turns.id LIMIT $2"
    )))
    .bind(conversation_id)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// Promote a `joining` follow-up into a new `queued` turn (one promotion per follow-up, fenced by
/// `promoted_at`). Returns the new turn, or `None` when already promoted/joined or when another
/// turn became active meanwhile (then the follow-up is re-parented under that turn and stays
/// `joining`). Its files go to the new turn; a follow-up that stays `joining` keeps them.
pub async fn promote_followup(
    conn: &mut PgConnection,
    followup_id: Uuid,
) -> Result<Option<TurnRow>, DbError> {
    // A steer nobody confirmed leaves its files on the turn that is ending.
    return_followup_files(&mut *conn, followup_id).await?;
    let mut sp = conn.begin().await?;
    let done = sqlx::query(
        "UPDATE turns SET status = 'promoted', promoted_at = now(), updated_at = now()
         WHERE id = $1 AND role = 'followup' AND status = 'joining' AND promoted_at IS NULL",
    )
    .bind(followup_id)
    .execute(&mut *sp)
    .await?;
    if done.rows_affected() == 0 {
        sp.rollback().await?;
        return Ok(None);
    }
    let f = get(&mut *sp, followup_id).await?.ok_or(DbError::NotFound)?;
    let n = NewTurn {
        conversation_id: f.conversation_id,
        agent_id: f.agent_id,
        door: &f.door,
        speaker_kind: &f.speaker_kind,
        speaker_user_id: f.speaker_user_id,
        speaker_label: &f.speaker_label,
        text: &f.text,
        source_event_id: None,
        reply_to_seq: f.reply_to_seq,
        // The promoted follow-up keeps the context it was inserted under.
        trace_context: f.trace_context.as_deref(),
    };
    match insert(&mut sp, &n, "turn", "queued", None).await {
        Ok(row) => {
            hand_followup_files(&mut sp, followup_id, row.id).await?;
            // Re-read: the row's `attachment_ids` now has them.
            let row = get(&mut *sp, row.id).await?.ok_or(DbError::NotFound)?;
            sp.commit().await?;
            Ok(Some(row))
        }
        Err(e) if is_active_conflict(&e) => {
            sp.rollback().await?;
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE turns SET parent_turn_id = (SELECT id FROM turns WHERE conversation_id = $2
                    AND role = 'turn' AND status IN {ACTIVE}), updated_at = now() WHERE id = $1"
            )))
            .bind(followup_id)
            .bind(f.conversation_id)
            .execute(&mut *conn)
            .await?;
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Bind pending inbound attachments of a conversation to a turn; returns how many were bound.
pub async fn bind_attachments(
    conn: &mut PgConnection,
    conversation_id: Uuid,
    turn_id: Uuid,
    ids: &[Uuid],
) -> Result<u64, DbError> {
    let done = sqlx::query(
        "UPDATE attachments SET turn_id = $3, status = 'bound', updated_at = now()
         WHERE id = ANY($1) AND conversation_id = $2 AND direction = 'in' AND status = 'pending'
           AND turn_id IS NULL AND purged_at IS NULL AND NOT from_peer",
    )
    .bind(ids)
    .bind(conversation_id)
    .bind(turn_id)
    .execute(&mut *conn)
    .await?;
    Ok(done.rows_affected())
}

/// (FIX-368) Bind the files that came with peer task reports and wait in this conversation to the
/// turn being delivered. The dispatcher's alone: a queued follow-up row never hands its files to
/// the turn it becomes. Returns `(filename, peer_source)` of every such file the turn now holds,
/// for the notice that goes with them.
pub async fn bind_peer_files(
    conn: &mut PgConnection,
    conversation_id: Uuid,
    turn_id: Uuid,
) -> Result<Vec<(String, String)>, DbError> {
    sqlx::query(
        "UPDATE attachments SET turn_id = $2, status = 'bound', updated_at = now()
         WHERE conversation_id = $1 AND from_peer AND direction = 'in' AND status = 'pending'
           AND purged_at IS NULL",
    )
    .bind(conversation_id)
    .bind(turn_id)
    .execute(&mut *conn)
    .await?;
    Ok(sqlx::query_as(
        "SELECT filename, coalesce(peer_source, 'another agent') FROM attachments
         WHERE turn_id = $1 AND from_peer AND purged_at IS NULL ORDER BY created_at, id",
    )
    .bind(turn_id)
    .fetch_all(&mut *conn)
    .await?)
}

/// (FIX-368) A turn that never started used nothing: its peer files wait for the next one.
pub async fn release_peer_files(conn: &mut PgConnection, turn_id: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE attachments SET turn_id = NULL, status = 'pending', updated_at = now()
         WHERE turn_id = $1 AND from_peer",
    )
    .bind(turn_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// The turn a promoted follow-up became: the `turn_id` of the durable `turn.queued` event whose
/// `promoted_from` is the follow-up's id (C-26, D-107). `None` if none (or swept by retention).
pub async fn promoted_turn_id<'e, E: PgExecutor<'e>>(
    exec: E,
    conversation_id: Uuid,
    followup_id: Uuid,
) -> Result<Option<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT turn_id FROM transcript_events
         WHERE conversation_id = $1 AND type = 'turn.queued'
           AND payload->>'promoted_from' = $2::text AND turn_id IS NOT NULL
         ORDER BY seq LIMIT 1",
    )
    .bind(conversation_id)
    .bind(followup_id.to_string())
    .fetch_optional(exec)
    .await?)
}

/// The turn (or follow-up) a connector event already created in this conversation.
pub async fn by_source_event(
    conn: &mut PgConnection,
    conversation_id: Uuid,
    source_event_id: &str,
) -> Result<Option<TurnRow>, DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM turns WHERE conversation_id = $1 AND source_event_id = $2"
    )))
    .bind(conversation_id)
    .bind(source_event_id)
    .fetch_optional(conn)
    .await?)
}
