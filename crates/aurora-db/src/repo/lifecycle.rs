//! Conversation data lifecycle (RFE-010, docs/10 §Archive, delete, redaction, retention, export):
//! archive flag, hard delete with its cascade, transcript redaction and `session_purges`.

use crate::DbError;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

// ------------------------------------------------------------------ archive

/// Set (`by = Some`) or clear the archive flag. Returns whether a row changed.
pub async fn set_archived(
    conn: &mut PgConnection,
    id: Uuid,
    archived: bool,
    by: Option<Uuid>,
) -> Result<bool, DbError> {
    let sql = if archived {
        "UPDATE conversations SET archived_at = now(), archived_by_user_id = $2, updated_at = now()
         WHERE id = $1 AND archived_at IS NULL"
    } else {
        "UPDATE conversations SET archived_at = NULL, archived_by_user_id = NULL, updated_at = now()
         WHERE id = $1 AND archived_at IS NOT NULL"
    };
    Ok(sqlx::query(sql)
        .bind(id)
        .bind(by)
        .execute(conn)
        .await?
        .rows_affected()
        > 0)
}

// ------------------------------------------------------------------ delete

/// What a delete removed (ids and counts only, never content).
#[derive(Debug, Clone, Default)]
pub struct Deleted {
    pub turns: i64,
    pub events: i64,
    pub attachments: i64,
    /// `(backend, key)` of every attachment blob that still has bytes to remove after commit.
    pub blobs: Vec<(String, String)>,
    pub session_purged: bool,
}

/// Number of non-terminal turns (`queued`/`dispatched`/`running`).
pub async fn has_active_turn(conn: &mut PgConnection, id: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM turns WHERE conversation_id = $1 AND role = 'turn'
                        AND status IN ('queued','dispatched','running'))",
    )
    .bind(id)
    .fetch_one(conn)
    .await?)
}

/// A pending gateway approval or action approval refers to the conversation.
pub async fn has_pending_approval(conn: &mut PgConnection, id: Uuid) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM approvals WHERE conversation_id = $1 AND status = 'pending')
             OR EXISTS (SELECT 1 FROM action_approvals WHERE conversation_id = $1 AND status = 'pending')",
    )
    .bind(id)
    .fetch_one(conn)
    .await?)
}

/// Hard-delete one conversation inside the caller's transaction (which holds the conversation
/// lock). Turns, events, buffers, attachment rows, thread links, context credentials and mention
/// anchors go with the row (FK cascade); approvals keep their row with the reference nulled; the
/// stored harness session is queued for purge. Blob bytes are returned for removal after commit.
pub async fn delete_conversation(conn: &mut PgConnection, id: Uuid) -> Result<Deleted, DbError> {
    let (agent, session_ref): (Uuid, Option<String>) =
        sqlx::query_as("SELECT agent_id, harness_session_ref FROM conversations WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
    let turns: i64 = sqlx::query_scalar("SELECT count(*) FROM turns WHERE conversation_id = $1")
        .bind(id)
        .fetch_one(&mut *conn)
        .await?;
    let events: i64 =
        sqlx::query_scalar("SELECT count(*) FROM transcript_events WHERE conversation_id = $1")
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
    // Purged rows (RFE-015) have an empty blob key; deleting it is a no-op.
    let blobs: Vec<(String, String)> =
        sqlx::query_as("SELECT blob_backend, blob_key FROM attachments WHERE conversation_id = $1")
            .bind(id)
            .fetch_all(&mut *conn)
            .await?;
    // (P4-011B-2, C-826) Parked approvals and `ready` grants of the conversation end with it.
    super::approvals::end_parked_of(&mut *conn, super::approvals::Scope::Conversation(id)).await?;
    // `approvals` (gateway) has no FK to conversations; `action_approvals` is set null by its FK.
    sqlx::query(
        "UPDATE approvals SET conversation_id = NULL, turn_id = NULL WHERE conversation_id = $1",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    let mut session_purged = false;
    if let Some(r) = session_ref.as_deref().filter(|r| !r.is_empty()) {
        enqueue_purge(&mut *conn, agent, Some(id), r).await?;
        session_purged = true;
    }
    // (C-1286, SEC-213) What other turns read here is in their details; those go too. Before
    // the cascade, which takes the record of what was read.
    let readers: Vec<Uuid> = super::turn_details::readers_of(&mut *conn, id)
        .await?
        .into_iter()
        .filter(|(_, c)| *c != id)
        .map(|(t, _)| t)
        .collect();
    if !readers.is_empty() {
        let mut locked: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM turns WHERE conversation_id = $1")
                .bind(id)
                .fetch_all(&mut *conn)
                .await?;
        locked.extend(&readers);
        super::turn_details::lock_turns(&mut *conn, &locked).await?;
        super::turn_details::remove(&mut *conn, &readers).await?;
    }
    sqlx::query("DELETE FROM conversations WHERE id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(Deleted {
        turns,
        events,
        attachments: i64::try_from(blobs.len()).unwrap_or(i64::MAX),
        blobs,
        session_purged,
    })
}

// ------------------------------------------------------------------ session purges

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SessionPurgeRow {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub conversation_id: Option<Uuid>,
    pub session_ref: String,
    /// (D-153) The harness that created the session; `None` = the sandbox's own.
    pub harness: Option<String>,
}

/// Queue the deletion of a stored harness session (idempotent per agent, conversation and ref).
/// The session belongs to the sandbox's own harness (`harness` stays NULL).
pub async fn enqueue_purge(
    conn: &mut PgConnection,
    agent: Uuid,
    conversation: Option<Uuid>,
    session_ref: &str,
) -> Result<(), DbError> {
    enqueue_purge_of(conn, agent, conversation, session_ref, None).await
}

/// [`enqueue_purge`] for a session of an explicit `harness` (the old one, when an agent's
/// harness is being switched).
pub async fn enqueue_purge_of(
    conn: &mut PgConnection,
    agent: Uuid,
    conversation: Option<Uuid>,
    session_ref: &str,
    harness: Option<&str>,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO session_purges (id, agent_id, conversation_id, session_ref, harness)
         SELECT $1, $2, $3, $4, $5
         WHERE NOT EXISTS (SELECT 1 FROM session_purges WHERE agent_id = $2 AND done_at IS NULL
                           AND conversation_id IS NOT DISTINCT FROM $3 AND session_ref = $4)",
    )
    .bind(Uuid::now_v7())
    .bind(agent)
    .bind(conversation)
    .bind(session_ref)
    .bind(harness)
    .execute(conn)
    .await?;
    Ok(())
}

/// Pending purges of one agent (part of the home sync); a conversation with a live turn waits.
pub async fn pending_for_agent(
    conn: &mut PgConnection,
    agent: Uuid,
) -> Result<Vec<SessionPurgeRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT p.id, p.agent_id, p.conversation_id, p.session_ref, p.harness
         FROM session_purges p JOIN agents a ON a.id = p.agent_id
         WHERE p.agent_id = $1 AND p.done_at IS NULL
           AND (p.conversation_id IS NULL
                -- (D-153) a session of another harness than the agent's is no live session
                OR (p.harness IS NOT NULL AND p.harness IS DISTINCT FROM a.harness)
                OR NOT EXISTS (
                SELECT 1 FROM turns t WHERE t.conversation_id = p.conversation_id
                  AND t.role = 'turn' AND t.status IN ('queued','dispatched','running')))
         ORDER BY p.created_at, p.id",
    )
    .bind(agent)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PurgeClaim {
    pub id: Uuid,
    pub conversation_id: Option<Uuid>,
    pub session_ref: String,
    pub harness: Option<String>,
    pub sandbox_id: Uuid,
    pub boot_id: Uuid,
}

/// Live delivery: pending purges of agents whose sandbox is running on this runner replica's
/// channel and whose conversation has no active turn. Re-sent every `lease_secs` until the
/// supervisor reports `session.purged`.
pub async fn claim_live(
    conn: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    lease_secs: f64,
    limit: i64,
) -> Result<Vec<PurgeClaim>, DbError> {
    Ok(sqlx::query_as(
        "WITH cand AS (
           SELECT p.id FROM session_purges p JOIN sandboxes s ON s.agent_id = p.agent_id
           WHERE p.done_at IS NULL AND p.conversation_id IS NOT NULL
             AND (p.leased_until IS NULL OR p.leased_until < now())
             AND s.runner_id = $1 AND s.channel_replica_id = $2 AND s.state = 'running'
             AND s.boot_id IS NOT NULL AND s.home_applied_generation > 0
             AND (NOT EXISTS (SELECT 1 FROM turns t WHERE t.conversation_id = p.conversation_id
                             AND t.role = 'turn' AND t.status IN ('queued','dispatched','running'))
                  OR (p.harness IS NOT NULL
                      AND p.harness IS DISTINCT FROM (SELECT a.harness FROM agents a WHERE a.id = p.agent_id)))
           ORDER BY p.created_at LIMIT $4 FOR UPDATE OF p SKIP LOCKED)
         UPDATE session_purges p SET leased_until = now() + make_interval(secs => $3)
         FROM cand, sandboxes s WHERE p.id = cand.id AND s.agent_id = p.agent_id
         RETURNING p.id, p.conversation_id, p.session_ref, p.harness, s.id AS sandbox_id, s.boot_id",
    )
    .bind(runner)
    .bind(replica)
    .bind(lease_secs)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// `session.purged`: `ok` stamps the row done; a failure keeps it pending (re-sent after the lease
/// and with the next home sync).
pub async fn complete_purge(
    conn: &mut PgConnection,
    agent: Uuid,
    conversation: Uuid,
    session_ref: &str,
    ok: bool,
) -> Result<bool, DbError> {
    let sql = if ok {
        "UPDATE session_purges SET done_at = now()
         WHERE agent_id = $1 AND conversation_id = $2 AND session_ref = $3 AND done_at IS NULL"
    } else {
        "UPDATE session_purges SET leased_until = NULL
         WHERE agent_id = $1 AND conversation_id = $2 AND session_ref = $3 AND done_at IS NULL"
    };
    Ok(sqlx::query(sql)
        .bind(agent)
        .bind(conversation)
        .bind(session_ref)
        .execute(conn)
        .await?
        .rows_affected()
        > 0)
}

/// Number of purges of an agent still pending (Computer tab, tests).
pub async fn pending_count(conn: &mut PgConnection, agent: Uuid) -> Result<i64, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM session_purges WHERE agent_id = $1 AND done_at IS NULL",
    )
    .bind(agent)
    .fetch_one(conn)
    .await?)
}

// ------------------------------------------------------------------ redaction

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct EventRef {
    pub seq: i64,
    pub turn_id: Option<Uuid>,
    #[sqlx(rename = "type")]
    pub ty: String,
    pub payload: serde_json::Value,
    pub redacted_at: Option<DateTime<Utc>>,
}

pub async fn event_ref(
    conn: &mut PgConnection,
    conversation: Uuid,
    seq: i64,
) -> Result<Option<EventRef>, DbError> {
    Ok(sqlx::query_as(
        "SELECT seq, turn_id, type, payload, redacted_at FROM transcript_events
         WHERE conversation_id = $1 AND seq = $2 FOR UPDATE",
    )
    .bind(conversation)
    .bind(seq)
    .fetch_optional(conn)
    .await?)
}

/// Every event of a turn (locked), ascending.
pub async fn turn_events(
    conn: &mut PgConnection,
    conversation: Uuid,
    turn: Uuid,
) -> Result<Vec<EventRef>, DbError> {
    Ok(sqlx::query_as(
        "SELECT seq, turn_id, type, payload, redacted_at FROM transcript_events
         WHERE conversation_id = $1 AND turn_id = $2 ORDER BY seq FOR UPDATE",
    )
    .bind(conversation)
    .bind(turn)
    .fetch_all(conn)
    .await?)
}

/// Replace one event's payload in place and stamp the redaction.
pub async fn write_redaction(
    conn: &mut PgConnection,
    conversation: Uuid,
    seq: i64,
    payload: &serde_json::Value,
    by: Option<Uuid>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE transcript_events SET payload = $3, redacted_at = now(), redacted_by_user_id = $4
         WHERE conversation_id = $1 AND seq = $2",
    )
    .bind(conversation)
    .bind(seq)
    .bind(payload)
    .bind(by)
    .execute(&mut *conn)
    .await?;
    // (P5-CHAT-4) The redacted text must not stay searchable: its row goes in this transaction.
    super::search::remove_event(conn, conversation, seq).await?;
    Ok(())
}

/// Scrub the stored copies of a turn's words (a redacted `turn.queued`): its text, its answer
/// buffer, and the title of a tagged tracker item in its door, also as the source branch named
/// after it (the reference and address stay).
/// Returns whether there was anything to remove.
pub async fn scrub_turn_text(conn: &mut PgConnection, turn: Uuid) -> Result<bool, DbError> {
    let row = sqlx::query(
        "UPDATE turns SET text = '', updated_at = now(), door = ((door #- '{item,title}')
                #- '{location,item,title}') #- '{location,item,source_branch}'
         WHERE id = $1 AND (text <> '' OR door #> '{item,title}' IS NOT NULL
                OR door #> '{location,item,title}' IS NOT NULL
                OR door #> '{location,item,source_branch}' IS NOT NULL)",
    )
    .bind(turn)
    .execute(&mut *conn)
    .await?;
    let buffer = sqlx::query(
        "UPDATE turn_answer_buffers SET msgs = '[]'::jsonb
         WHERE turn_id = $1 AND msgs <> '[]'::jsonb",
    )
    .bind(turn)
    .execute(&mut *conn)
    .await?;
    Ok(row.rows_affected() + buffer.rows_affected() > 0)
}

/// The turns that are one message with `turn`: a follow-up and the turn it was promoted to.
/// Empty when `turn` is neither, or when its other half cannot be told for certain.
///
/// The link is the promoted turn's `turn.queued` event (`promoted_from`). Redactions before the
/// marker kept that key removed it; the two rows were written by one transaction (`promoted_at`
/// = the turn's `created_at`), but one transaction can promote several follow-ups (a freeze, a
/// suspension), so the times count only when exactly one follow-up and one turn of that time
/// are left without such a link. A redaction is never guessed.
pub async fn promoted_pair(
    conn: &mut PgConnection,
    conversation: Uuid,
    turn: Uuid,
) -> Result<Vec<Uuid>, DbError> {
    let linked: Option<(String, Uuid)> = sqlx::query_as(
        "SELECT payload->>'promoted_from', turn_id FROM transcript_events
         WHERE conversation_id = $1 AND type = 'turn.queued' AND turn_id IS NOT NULL
           AND payload->>'promoted_from' IS NOT NULL
           AND (turn_id = $2 OR payload->>'promoted_from' = $2::text)
         ORDER BY seq LIMIT 1",
    )
    .bind(conversation)
    .bind(turn)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((from, t)) = linked {
        return Ok(Uuid::parse_str(&from).map_or_else(|_| Vec::new(), |f| vec![f, t]));
    }
    let pair: Option<(Uuid, Uuid)> = sqlx::query_as(
        "WITH at AS (
           SELECT CASE WHEN role = 'followup' THEN promoted_at ELSE created_at END AS time
             FROM turns WHERE conversation_id = $1 AND id = $2),
         f AS (
           SELECT x.id, x.speaker_user_id FROM turns x, at
            WHERE x.conversation_id = $1 AND x.role = 'followup' AND x.status = 'promoted'
              AND x.promoted_at = at.time
              AND NOT EXISTS (SELECT 1 FROM transcript_events e
                    WHERE e.conversation_id = $1 AND e.type = 'turn.queued'
                      AND e.payload->>'promoted_from' = x.id::text)),
         t AS (
           SELECT x.id, x.speaker_user_id FROM turns x, at
            WHERE x.conversation_id = $1 AND x.role = 'turn' AND x.created_at = at.time
              AND NOT EXISTS (SELECT 1 FROM transcript_events e
                    WHERE e.conversation_id = $1 AND e.type = 'turn.queued' AND e.turn_id = x.id
                      AND (e.redacted_at IS NULL OR e.payload->>'promoted_from' IS NOT NULL)))
         SELECT f.id, t.id FROM f, t
          WHERE (SELECT count(*) FROM f) = 1 AND (SELECT count(*) FROM t) = 1
            AND f.speaker_user_id IS NOT DISTINCT FROM t.speaker_user_id
            AND (f.id = $2 OR t.id = $2)",
    )
    .bind(conversation)
    .bind(turn)
    .fetch_optional(conn)
    .await?;
    Ok(pair.map_or_else(Vec::new, |(f, t)| vec![f, t]))
}

/// The events that hold the words of the message `turn`: its `turn.queued`, and the edits of it
/// as a waiting follow-up (which are filed under the turn that was running). Locked, ascending.
pub async fn message_events(
    conn: &mut PgConnection,
    conversation: Uuid,
    turn: Uuid,
) -> Result<Vec<EventRef>, DbError> {
    Ok(sqlx::query_as(
        "SELECT seq, turn_id, type, payload, redacted_at FROM transcript_events
         WHERE conversation_id = $1
           AND ((type = 'turn.queued' AND turn_id = $2)
                OR (type = 'followup.edited' AND payload->>'followup_id' = $2::text))
         ORDER BY seq FOR UPDATE",
    )
    .bind(conversation)
    .bind(turn)
    .fetch_all(conn)
    .await?)
}

/// `reset_session`: force a fresh session on the next turn. Returns the previous
/// `(agent_id, session_ref)` to purge.
pub async fn reset_session(
    conn: &mut PgConnection,
    conversation: Uuid,
) -> Result<(Uuid, Option<String>), DbError> {
    // (P4-011B-2, C-826) A new session epoch ends the parked approvals and grants of the
    // conversation: the approval was for the session that asked.
    super::approvals::end_parked_of(
        &mut *conn,
        super::approvals::Scope::Conversation(conversation),
    )
    .await?;
    Ok(sqlx::query_as(
        "UPDATE conversations c SET harness_session_epoch = c.harness_session_epoch + 1,
             harness_session_ref = NULL, updated_at = now()
         FROM (SELECT id, harness_session_ref AS old FROM conversations WHERE id = $1) o
         WHERE c.id = o.id RETURNING c.agent_id, o.old",
    )
    .bind(conversation)
    .fetch_one(conn)
    .await?)
}

/// (P4-HAR, D-122) The agent's harness changed from `old_harness`: every conversation gets a
/// fresh session on its next turn (epoch bumped, reference cleared) and the old sessions are
/// queued for purge by the old harness's adapter. The transcript is untouched. Returns the
/// number of conversations affected.
pub async fn switch_harness_sessions(
    conn: &mut PgConnection,
    agent: Uuid,
    old_harness: &str,
) -> Result<u64, DbError> {
    // (P4-011B-2, C-826) Every conversation of the agent gets a new epoch: its parked approvals
    // end and its `ready` grants are revoked.
    super::approvals::end_parked_of(&mut *conn, super::approvals::Scope::Agent(agent)).await?;
    let old: Vec<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT id, harness_session_ref FROM conversations WHERE agent_id = $1 ORDER BY id",
    )
    .bind(agent)
    .fetch_all(&mut *conn)
    .await?;
    for (id, r) in &old {
        if let Some(r) = r.as_deref().filter(|r| !r.is_empty()) {
            enqueue_purge_of(&mut *conn, agent, Some(*id), r, Some(old_harness)).await?;
        }
    }
    Ok(sqlx::query(
        "UPDATE conversations SET harness_session_epoch = harness_session_epoch + 1,
             harness_session_ref = NULL, updated_at = now() WHERE agent_id = $1",
    )
    .bind(agent)
    .execute(conn)
    .await?
    .rows_affected())
}

// ------------------------------------------------------------------ retention sweep

/// Conversations of an org older than `days`, without an active turn or a pending approval.
/// (FIX-097, docs/04 §Freeze) Retention is suspended for a frozen agent, workspace or
/// organization: freeze keeps every byte of state for forensics; the sweep resumes at unfreeze.
pub async fn retention_candidates(
    conn: &mut PgConnection,
    org: Uuid,
    days: i64,
    limit: i64,
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT c.id FROM conversations c
           JOIN workspaces w ON w.id = c.workspace_id
           JOIN organizations o ON o.id = w.org_id
           JOIN agents ag ON ag.id = c.agent_id
         WHERE w.org_id = $1 AND c.last_activity_at < now() - make_interval(days => $2::int)
           AND w.frozen_at IS NULL AND o.frozen_at IS NULL AND ag.frozen_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM turns t WHERE t.conversation_id = c.id AND t.role = 'turn'
                           AND t.status IN ('queued','dispatched','running'))
           AND NOT EXISTS (SELECT 1 FROM approvals a WHERE a.conversation_id = c.id AND a.status = 'pending')
           AND NOT EXISTS (SELECT 1 FROM action_approvals a WHERE a.conversation_id = c.id AND a.status = 'pending')
         ORDER BY c.last_activity_at, c.id LIMIT $3",
    )
    .bind(org)
    .bind(days)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// Orgs with a conversation retention window `(org_id, days)`.
pub async fn orgs_with_retention(conn: &mut PgConnection) -> Result<Vec<(Uuid, i64)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, (settings #>> '{retention,conversations_days}')::bigint FROM organizations
         WHERE settings #>> '{retention,conversations_days}' IS NOT NULL",
    )
    .fetch_all(conn)
    .await?)
}

/// An organization whose own retention values exceed an instance ceiling (SET-5 preview).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RetentionOver {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    pub conversations_days: Option<i64>,
    pub attachments_days: Option<i64>,
    pub attachment_quota_mib: Option<i64>,
}

/// Organizations that set a window or an attachment quota above a (lowered) instance ceiling
/// (`None` / `0` = no ceiling), with their total, first `limit` by slug. A quota of `0`
/// (unlimited) exceeds any ceiling.
pub async fn orgs_over_retention_ceilings(
    pool: &sqlx::PgPool,
    conversation_days_max: Option<i64>,
    attachment_days_max: Option<i64>,
    quota_mib_max: i64,
    limit: i64,
) -> Result<(Vec<RetentionOver>, i64), DbError> {
    const WHERE: &str = "((settings #>> '{retention,conversations_days}')::bigint > $1::bigint)
          OR ((settings #>> '{retention,attachments_days}')::bigint > $2::bigint)
          OR ($3::bigint > 0 AND (settings #>> '{retention,attachment_quota_mib}')::bigint IS NOT NULL
              AND ((settings #>> '{retention,attachment_quota_mib}')::bigint = 0
                   OR (settings #>> '{retention,attachment_quota_mib}')::bigint > $3::bigint))";
    let rows: Vec<RetentionOver> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, slug, name,
                (settings #>> '{{retention,conversations_days}}')::bigint AS conversations_days,
                (settings #>> '{{retention,attachments_days}}')::bigint AS attachments_days,
                (settings #>> '{{retention,attachment_quota_mib}}')::bigint AS attachment_quota_mib
           FROM organizations WHERE {WHERE} ORDER BY slug LIMIT $4"
    )))
    .bind(conversation_days_max)
    .bind(attachment_days_max)
    .bind(quota_mib_max)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM organizations WHERE {WHERE}"
    )))
    .bind(conversation_days_max)
    .bind(attachment_days_max)
    .bind(quota_mib_max)
    .fetch_one(pool)
    .await?;
    Ok((rows, total))
}

// ------------------------------------------------------------------ org retention setting

pub async fn org_conversations_days(
    conn: &mut PgConnection,
    org: Uuid,
) -> Result<Option<i64>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT (settings #>> '{retention,conversations_days}')::bigint FROM organizations WHERE id = $1",
    )
    .bind(org)
    .fetch_optional(conn)
    .await?
    .flatten())
}

/// Set or clear `settings.retention.conversations_days`, keeping the other retention keys.
pub async fn set_org_conversations_days(
    conn: &mut PgConnection,
    org: Uuid,
    days: Option<i64>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE organizations SET updated_at = now(), settings = CASE
             WHEN $2::bigint IS NULL THEN settings #- '{retention,conversations_days}'
             ELSE jsonb_set(settings, '{retention}',
                  COALESCE(settings->'retention', '{}'::jsonb)
                  || jsonb_build_object('conversations_days', $2::bigint), true) END
         WHERE id = $1",
    )
    .bind(org)
    .bind(days)
    .execute(conn)
    .await?;
    Ok(())
}

/// Set or clear one integer key of `settings.retention` (RFE-015: `attachments_days`,
/// `attachment_quota_mib`), keeping the others. `key` is a code constant, never user input.
pub async fn set_org_retention_key(
    conn: &mut PgConnection,
    org: Uuid,
    key: &str,
    value: Option<i64>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE organizations SET updated_at = now(), settings = CASE
             WHEN $3::bigint IS NULL THEN settings #- ARRAY['retention', $2]
             ELSE jsonb_set(settings, '{retention}',
                  COALESCE(settings->'retention', '{}'::jsonb)
                  || jsonb_build_object($2::text, $3::bigint), true) END
         WHERE id = $1",
    )
    .bind(org)
    .bind(key)
    .bind(value)
    .execute(conn)
    .await?;
    Ok(())
}

// ------------------------------------------------------------------ export

/// `(events after seq, approximate bytes of events + turn text)`.
pub async fn export_size(
    conn: &mut PgConnection,
    conversation: Uuid,
    after_seq: i64,
) -> Result<(i64, i64), DbError> {
    Ok(sqlx::query_as(
        "SELECT (SELECT count(*) FROM transcript_events WHERE conversation_id = $1 AND seq > $2),
                (SELECT COALESCE(sum(octet_length(payload::text)), 0)::bigint FROM transcript_events
                  WHERE conversation_id = $1 AND seq > $2)
              + (SELECT COALESCE(sum(octet_length(text)), 0)::bigint FROM turns WHERE conversation_id = $1)",
    )
    .bind(conversation)
    .bind(after_seq)
    .fetch_one(conn)
    .await?)
}

/// Turns of a conversation as JSON objects (content only as stored; redacted text is empty).
pub async fn export_turns(
    conn: &mut PgConnection,
    conversation: Uuid,
) -> Result<Vec<serde_json::Value>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT jsonb_build_object('id', id, 'role', role, 'status', status, 'parent_turn_id', parent_turn_id,
             'door', door - 'own_words', 'speaker_kind', speaker_kind, 'speaker_label', speaker_label, 'text', text,
             'error_code', error_code, 'usage', usage, 'created_at', created_at,
             'started_at', started_at, 'finished_at', finished_at)
         FROM turns WHERE conversation_id = $1 ORDER BY created_at, id",
    )
    .bind(conversation)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ExportAttachment {
    pub id: Uuid,
    pub filename: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub content_type: String,
    pub direction: String,
    pub blob_backend: String,
    pub blob_key: String,
    /// Bytes deleted by retention or an explicit delete (RFE-015).
    pub purged: bool,
}

pub async fn export_attachments(
    conn: &mut PgConnection,
    conversation: Uuid,
) -> Result<Vec<ExportAttachment>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, filename, size_bytes, sha256, content_type, direction, blob_backend, blob_key,
                purged_at IS NOT NULL AS purged
         FROM attachments WHERE conversation_id = $1 AND status = 'bound' ORDER BY created_at, id",
    )
    .bind(conversation)
    .fetch_all(conn)
    .await?)
}
