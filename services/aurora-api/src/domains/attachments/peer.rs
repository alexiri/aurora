//! Files that travel with a peer task's report (FIX-368, C-1275, SEC-205): the helper names files
//! it sent in the task, and each is copied, bytes and row, into the asking conversation.

use super::service::{self, NewBlob};
use super::{blob, quota};
use crate::app::AppState;
use aurora_core::ApiError;
use aurora_core::limits::{ATTACH_IN_FILE_MAX, PEER_REPORT_FILES_MAX};
use aurora_db::repo::attachments::{self, AttachmentRow};
use aurora_db::repo::conversations::ConversationRow;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// One copy to be: its bytes are stored, its row is not yet written.
pub struct PeerCopy {
    id: Uuid,
    workspace_id: Uuid,
    conversation_id: Uuid,
    pub filename: String,
    content_type: String,
    pub size_bytes: i64,
    sha256: String,
    backend: &'static str,
    key: String,
}

impl PeerCopy {
    /// The entry of the report notice's `files`.
    pub fn notice_entry(&self) -> Value {
        json!({"attachment_id": self.id, "filename": self.filename,
            "content_type": self.content_type, "size_bytes": self.size_bytes})
    }
}

fn not_sent_here(named: &str) -> String {
    format!("{named} is not a file you sent in this task.")
}

/// The files `named` for the report of the task working in `task_conversation`. Only a file sent
/// from that conversation qualifies; one refusal refuses all, and nothing is said about an id
/// beyond that.
async fn sources(
    conn: &mut PgConnection,
    task_conversation: Uuid,
    named: &[String],
) -> Result<Result<Vec<AttachmentRow>, String>, ApiError> {
    let mut unique: Vec<&str> = Vec::new();
    let mut ids: Vec<Uuid> = Vec::new();
    for raw in named {
        match Uuid::parse_str(raw.trim()) {
            Ok(id) if ids.contains(&id) => {}
            Ok(id) => {
                ids.push(id);
                unique.push(raw);
            }
            Err(_) => {
                return Ok(Err(not_sent_here(&aurora_core::sanitize::one_line(
                    raw, 64,
                ))));
            }
        }
    }
    if unique.len() > PEER_REPORT_FILES_MAX {
        return Ok(Err(format!(
            "A report can carry at most {PEER_REPORT_FILES_MAX} files."
        )));
    }
    let mut rows = Vec::new();
    for id in ids {
        let Some(row) = attachments::get(&mut *conn, id).await?.filter(|a| {
            a.conversation_id == task_conversation && a.direction == "out" && a.status == "bound"
        }) else {
            return Ok(Err(not_sent_here(&id.to_string())));
        };
        if row.purged_at.is_some() {
            return Ok(Err(format!("{id} was deleted.")));
        }
        if row.size_bytes > ATTACH_IN_FILE_MAX as i64 {
            return Ok(Err(format!(
                "{id} is larger than {} MiB.",
                ATTACH_IN_FILE_MAX / (1024 * 1024)
            )));
        }
        rows.push(row);
    }
    Ok(Ok(rows))
}

/// Check the named files and the asking organization's quota, then store each copy's bytes under
/// that organization's own key. The rows follow in the closing transaction ([`insert`]); bytes
/// left behind by a failure there are the orphan sweep's.
pub async fn prepare(
    state: &AppState,
    conn: &mut PgConnection,
    task_conversation: Uuid,
    origin: &ConversationRow,
    named: &[String],
) -> Result<Result<Vec<PeerCopy>, String>, ApiError> {
    let rows = match sources(conn, task_conversation, named).await? {
        Ok(r) => r,
        Err(why) => return Ok(Err(why)),
    };
    if rows.is_empty() {
        return Ok(Ok(Vec::new()));
    }
    quota::precheck(
        state,
        origin.workspace_id,
        rows.iter().map(|r| r.size_bytes).sum(),
    )
    .await?;
    let org = attachments::org_of_workspace(&mut *conn, origin.workspace_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Workspace not found."))?;
    let (backend, store) = blob::current(&state.pool);
    let mut copies = Vec::new();
    for row in rows {
        let bytes = service::read_blob(state, &row).await?;
        let id = Uuid::now_v7();
        let key = format!("attachments/{org}/{id}");
        store.put(&key, &bytes).await?;
        copies.push(PeerCopy {
            id,
            workspace_id: origin.workspace_id,
            conversation_id: origin.id,
            filename: row.filename,
            content_type: row.content_type,
            size_bytes: row.size_bytes,
            sha256: row.sha256,
            backend,
            key,
        });
    }
    Ok(Ok(copies))
}

/// Write the `pending` inbound rows, under the quota's counter lock.
pub async fn insert(
    state: &AppState,
    conn: &mut PgConnection,
    peer_task: Uuid,
    copies: &[PeerCopy],
) -> Result<(), ApiError> {
    for c in copies {
        service::insert_with_id(
            state,
            conn,
            c.id,
            NewBlob {
                workspace_id: c.workspace_id,
                conversation_id: c.conversation_id,
                turn_id: None,
                direction: "in",
                status: "pending",
                filename: &c.filename,
                content_type: &c.content_type,
                sha256: &c.sha256,
                caption: None,
                created_by_user_id: None,
            },
            &c.key,
            c.backend,
            usize::try_from(c.size_bytes).unwrap_or(0),
        )
        .await?;
        attachments::mark_from_peer(&mut *conn, c.id, peer_task).await?;
    }
    Ok(())
}
