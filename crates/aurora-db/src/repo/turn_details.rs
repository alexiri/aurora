//! (C-1286, D-605, SEC-213) `turn_details`: the full parts of a turn, and the three marks on
//! `turns` that say why there are none.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgExecutor, PgPool};
use uuid::Uuid;

use crate::DbError;

/// Per turn: the most rows and bytes of bodies that are stored.
pub const MAX_ROWS_PER_TURN: i64 = 2_000;
pub const MAX_BYTES_PER_TURN: i64 = 8 * 1024 * 1024;

/// What a turn's details are marked with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct Marks {
    /// The turn, or an earlier turn of its conversation, read a private chat from somewhere else
    /// (the harness session keeps what it read): nothing more is stored.
    pub withheld: bool,
    /// A redaction removed the details: nothing more is stored.
    pub removed: bool,
    /// The turn's limit was reached: nothing more is stored.
    pub capped: bool,
}

/// The query of [`marks`]. Its `EXISTS` is answered by `turns_details_withheld_idx`.
pub const MARKS_SQL: &str = "SELECT EXISTS (SELECT 1 FROM turns e \
                     WHERE e.conversation_id = t.conversation_id \
                       AND e.details_withheld_at IS NOT NULL \
                       AND (e.created_at, e.id) <= (t.created_at, t.id)) AS withheld, \
            t.details_removed_at IS NOT NULL AS removed, \
            t.details_capped_at IS NOT NULL AS capped \
       FROM turns t WHERE t.id = $1";

pub async fn marks<'e, E: PgExecutor<'e>>(exec: E, turn: Uuid) -> Result<Marks, DbError> {
    Ok(sqlx::query_as::<_, Marks>(MARKS_SQL)
        .bind(turn)
        .fetch_optional(exec)
        .await?
        .unwrap_or_default())
}

pub struct NewDetail<'a> {
    pub conversation_id: Uuid,
    pub turn_id: Uuid,
    pub n: i64,
    pub part: &'a str,
    pub call_id: Option<&'a str>,
    pub parent_call_id: Option<&'a str>,
    pub name: Option<&'a str>,
    pub ok: Option<bool>,
    pub body: &'a str,
    pub cut: Option<i64>,
}

/// What [`insert`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inserted {
    Stored,
    /// The turn has a row with this number.
    Duplicate,
    /// The turn's limit is reached: it is marked capped now.
    Capped,
}

/// Stores one row unless the turn's limit is reached, which marks the turn capped. The caller
/// holds the turn's lock and has read [`marks`].
pub async fn insert(conn: &mut PgConnection, d: &NewDetail<'_>) -> Result<Inserted, DbError> {
    let (rows, bytes): (i64, i64) = sqlx::query_as(
        "SELECT count(*), COALESCE(sum(octet_length(body)), 0)::bigint \
           FROM turn_details WHERE turn_id = $1",
    )
    .bind(d.turn_id)
    .fetch_one(&mut *conn)
    .await?;
    let len = i64::try_from(d.body.len()).unwrap_or(i64::MAX);
    if rows >= MAX_ROWS_PER_TURN || bytes.saturating_add(len) > MAX_BYTES_PER_TURN {
        sqlx::query("UPDATE turns SET details_capped_at = now() WHERE id = $1")
            .bind(d.turn_id)
            .execute(&mut *conn)
            .await?;
        return Ok(Inserted::Capped);
    }
    let done = sqlx::query(
        "INSERT INTO turn_details \
           (id, conversation_id, turn_id, n, part, call_id, parent_call_id, name, ok, body, cut) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         ON CONFLICT (turn_id, n) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(d.conversation_id)
    .bind(d.turn_id)
    .bind(d.n)
    .bind(d.part)
    .bind(d.call_id)
    .bind(d.parent_call_id)
    .bind(d.name)
    .bind(d.ok)
    .bind(d.body)
    .bind(d.cut)
    .execute(&mut *conn)
    .await?;
    Ok(if done.rows_affected() > 0 {
        Inserted::Stored
    } else {
        Inserted::Duplicate
    })
}

/// Records that `turn` reads `conversations`, before their words are read for it, and returns
/// those recorded. Their rows are locked first: a redaction or a deletion holds that lock, so
/// one under way has committed before the read, and a later one finds the record.
pub async fn record_reads(
    pool: &PgPool,
    turn: Uuid,
    conversations: &[Uuid],
) -> Result<Vec<Uuid>, DbError> {
    let mut tx = pool.begin().await?;
    let found: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM conversations WHERE id = ANY($1) ORDER BY id FOR SHARE")
            .bind(conversations)
            .fetch_all(&mut *tx)
            .await?;
    sqlx::query(
        "INSERT INTO turn_reads (turn_id, conversation_id) \
         SELECT t.id, c.id FROM turns t, unnest($2::uuid[]) AS c (id) WHERE t.id = $1 \
         ON CONFLICT DO NOTHING",
    )
    .bind(turn)
    .bind(&found)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(found)
}

/// The turns that read `conversation`, each with its own conversation.
pub async fn readers_of(
    conn: &mut PgConnection,
    conversation: Uuid,
) -> Result<Vec<(Uuid, Uuid)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT t.id, t.conversation_id FROM turn_reads r JOIN turns t ON t.id = r.turn_id \
          WHERE r.conversation_id = $1",
    )
    .bind(conversation)
    .fetch_all(conn)
    .await?)
}

/// Locks the turns' rows, oldest first. A redaction or a deletion takes all the rows it will
/// change in one such step, before it changes any, so that two of them cannot wait for each
/// other; a report holds one turn's row and asks for nothing they hold.
pub async fn lock_turns(conn: &mut PgConnection, turns: &[Uuid]) -> Result<(), DbError> {
    sqlx::query("SELECT id FROM turns WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE")
        .bind(turns)
        .fetch_all(conn)
        .await?;
    Ok(())
}

/// One row without its body.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DetailRow {
    pub id: Uuid,
    pub turn_id: Uuid,
    pub n: i64,
    pub part: String,
    pub call_id: Option<String>,
    pub parent_call_id: Option<String>,
    pub name: Option<String>,
    pub ok: Option<bool>,
    pub preview: String,
    pub size: i64,
    pub cut: Option<i64>,
    /// The rows under a call, on its `tool_input`.
    pub children: i64,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DetailWithBody {
    #[sqlx(flatten)]
    pub row: DetailRow,
    pub body: String,
}

const COLUMNS: &str = "d.id, d.turn_id, d.n, d.part, d.call_id, d.parent_call_id, d.name, d.ok, \
    left(d.body, 200) AS preview, octet_length(d.body)::bigint AS size, d.cut, \
    CASE WHEN d.part = 'tool_input' THEN \
        (SELECT count(*) FROM turn_details c WHERE c.turn_id = d.turn_id \
           AND c.parent_call_id = d.call_id) ELSE 0 END AS children, d.at";

/// A turn's rows after `after` (an `n`), in order: its own, or those under the call `parent`.
pub async fn list<'e, E: PgExecutor<'e>>(
    exec: E,
    conversation: Uuid,
    turn: Uuid,
    parent: Option<&str>,
    after: i64,
    limit: i64,
) -> Result<Vec<DetailRow>, DbError> {
    Ok(sqlx::query_as::<_, DetailRow>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM turn_details d \
          WHERE d.conversation_id = $1 AND d.turn_id = $2 \
            AND d.parent_call_id IS NOT DISTINCT FROM $3 AND d.n > $4 \
          ORDER BY d.n LIMIT $5"
    )))
    .bind(conversation)
    .bind(turn)
    .bind(parent)
    .bind(after)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}

/// One row with its body; `None` when it is not of this conversation's turn.
pub async fn get<'e, E: PgExecutor<'e>>(
    exec: E,
    conversation: Uuid,
    turn: Uuid,
    id: Uuid,
) -> Result<Option<DetailWithBody>, DbError> {
    Ok(
        sqlx::query_as::<_, DetailWithBody>(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS}, d.body FROM turn_details d \
              WHERE d.conversation_id = $1 AND d.turn_id = $2 AND d.id = $3"
        )))
        .bind(conversation)
        .bind(turn)
        .bind(id)
        .fetch_optional(exec)
        .await?,
    )
}

/// The turn read a private chat from somewhere else: store nothing more.
pub async fn mark_withheld<'e, E: PgExecutor<'e>>(exec: E, turn: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE turns SET details_withheld_at = COALESCE(details_withheld_at, now()) WHERE id = $1",
    )
    .bind(turn)
    .execute(exec)
    .await?;
    Ok(())
}

/// A redaction or a deletion: every row of the turns goes, and nothing more is stored for them.
/// Returns how many rows went.
pub async fn remove(conn: &mut PgConnection, turns: &[Uuid]) -> Result<u64, DbError> {
    if turns.is_empty() {
        return Ok(0);
    }
    sqlx::query(
        "UPDATE turns SET details_removed_at = COALESCE(details_removed_at, now()) \
          WHERE id = ANY($1)",
    )
    .bind(turns)
    .execute(&mut *conn)
    .await?;
    let gone = sqlx::query("DELETE FROM turn_details WHERE turn_id = ANY($1)")
        .bind(turns)
        .execute(&mut *conn)
        .await?;
    Ok(gone.rows_affected())
}

/// The turns an export after `after_seq` carries details of: those with an event it carries, so
/// that paging an export pages the details too.
const EXPORTED: &str = "d.conversation_id = $1 AND d.turn_id IN \
    (SELECT turn_id FROM transcript_events WHERE conversation_id = $1 AND seq > $2)";

/// Rows and body bytes of a conversation's details, for the export limits.
pub async fn export_size(
    conn: &mut PgConnection,
    conversation: Uuid,
    after_seq: i64,
) -> Result<(i64, i64), DbError> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT count(*), COALESCE(sum(octet_length(d.body)), 0)::bigint \
           FROM turn_details d WHERE {EXPORTED}"
    )))
    .bind(conversation)
    .bind(after_seq)
    .fetch_one(conn)
    .await?)
}

/// The rows with their bodies, as JSON, turn by turn in order.
pub async fn export_rows(
    conn: &mut PgConnection,
    conversation: Uuid,
    after_seq: i64,
) -> Result<Vec<serde_json::Value>, DbError> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT jsonb_strip_nulls(jsonb_build_object('turn_id', d.turn_id, 'n', d.n, 'part', d.part, \
             'call_id', d.call_id, 'parent_call_id', d.parent_call_id, 'name', d.name, 'ok', d.ok, \
             'body', d.body, 'cut', d.cut, 'at', d.at)) \
           FROM turn_details d JOIN turns t ON t.id = d.turn_id \
          WHERE {EXPORTED} ORDER BY t.created_at, d.turn_id, d.n"
    )))
    .bind(conversation)
    .bind(after_seq)
    .fetch_all(conn)
    .await?)
}
