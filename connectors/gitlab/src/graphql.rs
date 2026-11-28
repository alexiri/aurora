//! A global id back to its project and number (docs/26 §Receiving), for a thread the to-do list
//! no longer names (after a restart).

use aurora_protocol::connector::{ErrorCode, OpError};
use serde_json::{Value, json};

use crate::api::{R, Session};
use crate::integ::{Location, Route};
use crate::refs::ItemType;

const ISSUE: &str = "query($id: IssueID!) { issue(id: $id) { iid projectId } }";
const MERGE_REQUEST: &str =
    "query($id: MergeRequestID!) { mergeRequest(id: $id) { iid projectId } }";
const WORK_ITEM: &str = "query($id: WorkItemID!) { workItem(id: $id) { iid project { id } } }";

/// A number, a numeric string or the last part of `gid://gitlab/<Type>/<n>`.
fn number(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str()?.rsplit('/').next()?.parse().ok())
}

pub async fn resolve(s: &Session<'_>, kind: ItemType, id: u64) -> R<Location> {
    let (query, root, gid) = match kind {
        ItemType::Issue => (ISSUE, "issue", format!("gid://gitlab/Issue/{id}")),
        ItemType::MergeRequest => (
            MERGE_REQUEST,
            "mergeRequest",
            format!("gid://gitlab/MergeRequest/{id}"),
        ),
        ItemType::WorkItem => (WORK_ITEM, "workItem", format!("gid://gitlab/WorkItem/{id}")),
    };
    let data = s.graphql(query, json!({"id": gid})).await?;
    let found = data.get(root).filter(|v| !v.is_null());
    let location = found.and_then(|v| {
        let iid = number(v.get("iid")?)?;
        let project = v
            .get("projectId")
            .and_then(number)
            .or_else(|| v.pointer("/project/id").and_then(number))?;
        Some(Location {
            project,
            route: Route::Item { kind, iid },
        })
    });
    location.ok_or_else(|| OpError::new(ErrorCode::NotFound, "GitLab knows no such item"))
}
