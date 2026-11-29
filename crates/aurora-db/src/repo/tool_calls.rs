//! (P6-FRIC-1A, C-1194) `platform_tool_calls`: the ledger of platform tool calls. Ids, the tool,
//! its outcome and its error code only — never arguments or results.

use crate::DbError;
use chrono::{DateTime, Utc};
use sqlx::PgExecutor;
use uuid::Uuid;

/// One call to record.
pub struct NewToolCall<'a> {
    pub org_id: Uuid,
    pub workspace_id: Uuid,
    pub agent_id: Uuid,
    pub conversation_id: Uuid,
    pub turn_id: Option<Uuid>,
    pub tool: &'a str,
    pub ok: bool,
    pub error_code: Option<&'a str>,
    pub latency_ms: i32,
}

pub async fn insert<'e, E: PgExecutor<'e>>(exec: E, c: &NewToolCall<'_>) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO platform_tool_calls (id, ts, org_id, workspace_id, agent_id,
            conversation_id, turn_id, tool, ok, error_code, latency_ms)
         VALUES ($1, now(), $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(Uuid::now_v7())
    .bind(c.org_id)
    .bind(c.workspace_id)
    .bind(c.agent_id)
    .bind(c.conversation_id)
    .bind(c.turn_id)
    .bind(c.tool)
    .bind(c.ok)
    .bind(c.error_code)
    .bind(c.latency_ms)
    .execute(exec)
    .await?;
    Ok(())
}

/// A failed call of one turn (the evidence of a report, C-1193).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FailedCall {
    pub id: Uuid,
    pub tool: String,
    pub error_code: Option<String>,
}

/// The newest failed calls of `agent` in `turn` since `since` (the turn's start, which also keeps
/// the scan on the `(turn_id, ts)` index), of `tool` only when given.
pub async fn failed_of_turn<'e, E: PgExecutor<'e>>(
    exec: E,
    agent: Uuid,
    turn: Uuid,
    since: DateTime<Utc>,
    tool: Option<&str>,
    limit: i64,
) -> Result<Vec<FailedCall>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, tool, error_code FROM platform_tool_calls
          WHERE turn_id = $1 AND ts >= $2 AND agent_id = $3 AND NOT ok
            AND ($4::text IS NULL OR tool = $4)
          ORDER BY ts DESC, id DESC LIMIT $5",
    )
    .bind(turn)
    .bind(since)
    .bind(agent)
    .bind(tool)
    .bind(limit)
    .fetch_all(exec)
    .await?)
}
