//! (P6-DETAILS, C-1286, D-605, SEC-213) What a turn did in full. Details are their own stream and
//! table, never transcript events: nothing that reads the transcript can pick them up.
//!
//! Readers are those of `…/events`, without the emergency reader (Q-P6-DET-1 is unanswered:
//! built as "no"). Nothing else reads the table but the export.

use aurora_core::ApiError;
use aurora_core::sanitize;
use aurora_db::repo::turn_details::{self as repo, DetailRow, NewDetail};
use aurora_db::repo::turns;
use aurora_protocol::runner::DETAIL_BODY_MAX;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::PgConnection;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::service;
use crate::app::AppState;
use crate::http::auth::Caller;

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DetailsQuery {
    /// The call whose subagent thread to list; without it the turn's own rows.
    pub parent: Option<String>,
    /// The last `next_after`.
    pub after: Option<i64>,
    /// 1–500, default 200.
    pub limit: Option<u32>,
}

#[derive(Serialize, ToSchema)]
pub struct TurnDetail {
    pub id: Uuid,
    pub turn_id: Uuid,
    pub n: i64,
    /// `tool_input`, `tool_output`, `thinking`, or, of a subagent, `prompt` or `text`.
    pub part: String,
    pub call_id: Option<String>,
    pub parent_call_id: Option<String>,
    pub name: Option<String>,
    pub ok: Option<bool>,
    /// At most 200 characters of the body.
    pub preview: String,
    /// The body's size in bytes.
    pub size: i64,
    /// Bytes left out of the body.
    pub cut: Option<i64>,
    /// The rows under this call.
    pub children: i64,
    pub at: DateTime<Utc>,
}

impl From<DetailRow> for TurnDetail {
    fn from(r: DetailRow) -> Self {
        Self {
            id: r.id,
            turn_id: r.turn_id,
            n: r.n,
            part: r.part,
            call_id: r.call_id,
            parent_call_id: r.parent_call_id,
            name: r.name,
            ok: r.ok,
            preview: r.preview,
            size: r.size,
            cut: r.cut,
            children: r.children,
            at: r.at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct TurnDetailBody {
    #[serde(flatten)]
    pub detail: TurnDetail,
    /// Plain text.
    pub body: String,
}

#[derive(Serialize, ToSchema)]
pub struct TurnDetailsPage {
    pub items: Vec<TurnDetail>,
    pub next_after: i64,
    /// The turn's limit was reached: the rest was not stored.
    pub capped: bool,
    /// A redaction removed the turn's details.
    pub removed: bool,
    /// The turn read a private chat from somewhere else: nothing more is stored.
    pub withheld: bool,
}

/// Who may read details: who may read the transcript (with the same 404 and the same record of
/// an owner's view), except a caller reading through emergency access. And the turn must be this
/// conversation's.
async fn authorize(
    state: &AppState,
    c: &Caller,
    conversation: Uuid,
    turn: Uuid,
) -> Result<(), ApiError> {
    let (_, read) = service::load_conversation_read(state, c, conversation).await?;
    if read.own().is_none() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "details_emergency",
            "Emergency access does not include the details of what an agent did.",
        ));
    }
    service::read_conversation(state, c, conversation).await?;
    turns::get(&state.pool, turn)
        .await?
        .filter(|t| t.conversation_id == conversation && t.role == "turn")
        .ok_or_else(|| ApiError::not_found("Turn not found."))?;
    Ok(())
}

pub async fn list(
    state: &AppState,
    c: &Caller,
    conversation: Uuid,
    turn: Uuid,
    q: &DetailsQuery,
) -> Result<TurnDetailsPage, ApiError> {
    let after = q.after.unwrap_or(0);
    if after < 0 {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/after",
            "must be >= 0",
        ));
    }
    let limit = q.limit.unwrap_or(200);
    if !(1..=500).contains(&limit) {
        return Err(ApiError::invalid_field(
            "Invalid request.",
            "/limit",
            "must be between 1 and 500",
        ));
    }
    authorize(state, c, conversation, turn).await?;
    let marks = repo::marks(&state.pool, turn).await?;
    let rows = repo::list(
        &state.pool,
        conversation,
        turn,
        q.parent.as_deref(),
        after,
        i64::from(limit),
    )
    .await?;
    Ok(TurnDetailsPage {
        next_after: rows.last().map_or(after, |r| r.n),
        items: rows.into_iter().map(TurnDetail::from).collect(),
        capped: marks.capped,
        removed: marks.removed,
        withheld: marks.withheld,
    })
}

pub async fn get(
    state: &AppState,
    c: &Caller,
    conversation: Uuid,
    turn: Uuid,
    id: Uuid,
) -> Result<TurnDetailBody, ApiError> {
    authorize(state, c, conversation, turn).await?;
    let found = repo::get(&state.pool, conversation, turn, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Detail not found."))?;
    Ok(TurnDetailBody {
        detail: found.row.into(),
        body: found.body,
    })
}

fn text<'a>(d: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    d.get(key).and_then(Value::as_str)
}

/// A short value of the sandbox's: no control or format characters (the database takes no NUL,
/// and none of them belongs in an id or a name), at most 128 bytes, `None` when nothing is left.
fn id_of(d: &Map<String, Value>, key: &str) -> Option<String> {
    let mut v: String = text(d, key)?
        .chars()
        .filter(|c| !c.is_control() && !sanitize::is_stripped(*c))
        .take(128)
        .collect();
    v.truncate(v.floor_char_boundary(128));
    (!v.is_empty()).then_some(v)
}

/// Stores one `detail` event of a supervisor report, the turn locked by the caller, who read
/// `marks` under that lock: only this changes them while it is held. The body is masked and cut
/// here again: a sandbox's word for either is not enough. `true` when a row was written.
pub async fn store(
    tx: &mut PgConnection,
    conversation: Uuid,
    turn: Uuid,
    n: i64,
    d: &Map<String, Value>,
    marks: &mut repo::Marks,
) -> Result<bool, ApiError> {
    if marks.withheld || marks.removed || marks.capped {
        return Ok(false);
    }
    let parent = id_of(d, "parent_call_id");
    // A subagent's words and task belong to the call that started it; without one they are
    // nobody's.
    let Some(part) = id_of(d, "part").filter(|p| match p.as_str() {
        "tool_input" | "tool_output" | "thinking" => true,
        "text" | "prompt" => parent.is_some(),
        _ => false,
    }) else {
        return Ok(false);
    };
    // The supervisor never sends more than a detail holds: more is not read at all.
    let Some(body) = text(d, "body").filter(|b| b.len() <= DETAIL_BODY_MAX) else {
        return Ok(false);
    };
    let (body, more) = sanitize::cut_body(sanitize::body(body), DETAIL_BODY_MAX);
    let cut = d
        .get("cut")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0)
        .saturating_add(i64::try_from(more).unwrap_or(i64::MAX));
    // A NUL cannot be stored.
    let body = body.replace('\0', "");
    let call_id = id_of(d, "call_id");
    let name = id_of(d, "name");
    let done = repo::insert(
        tx,
        &NewDetail {
            conversation_id: conversation,
            turn_id: turn,
            n,
            part: &part,
            call_id: call_id.as_deref(),
            parent_call_id: parent.as_deref(),
            name: name.as_deref(),
            ok: d.get("ok").and_then(Value::as_bool),
            body: &body,
            cut: (cut > 0).then_some(cut),
        },
    )
    .await?;
    marks.capped |= done == repo::Inserted::Capped;
    Ok(done == repo::Inserted::Stored)
}
