//! (P6-FRIC-1B, C-1202, C-1274, SEC-181 (2), (4)) The history of an issue, as one dashboard sees
//! it: the instance's status events and its changes of the issue (merge, split). The instance gets
//! the notes of its status events; an organization gets no note and no id. Which events those are
//! is `repo::friction_triage::events`' rule, bound to the dashboard like every read (`visibility`).

use super::dto::{ToolProblemActor, ToolProblemHistoryEntry};
use super::triage::{Ignore, Resolve};
use super::visibility::Viewer;
use aurora_db::DbError;
use aurora_db::repo::friction_triage as repo;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

/// Entries shown at most; older ones are only counted by `history_more`.
const MAX: usize = 100;

fn part<T: serde::de::DeserializeOwned>(after: Option<&Value>, key: &str) -> Option<T> {
    after
        .and_then(|a| a.get(key))
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// `ids`: whether the dashboard is given the actor's user id beside the name.
fn entry(e: repo::EventRow, ids: bool) -> ToolProblemHistoryEntry {
    let after = e.after.as_ref();
    let resolve = (e.kind == "resolved")
        .then(|| part::<Resolve>(after, "resolve"))
        .flatten();
    let ignore = (e.kind == "ignored")
        .then(|| part::<Ignore>(after, "ignore"))
        .flatten();
    ToolProblemHistoryEntry {
        at: e.at,
        kind: e.kind,
        by: e
            .by_user_id
            .zip(e.by_name)
            .map(|(id, display_name)| ToolProblemActor {
                id: ids.then_some(id),
                display_name,
            }),
        resolve: resolve.map(|r| super::dto::ToolProblemResolveChoice {
            how: r.how,
            version: r.version,
            at: r.at,
        }),
        ignore: ignore.map(|i| super::dto::ToolProblemIgnoreCondition {
            until: i.until,
            ends_at: i.ends_at,
            agents: i.agents,
            agents_seen: i.agents_seen,
        }),
        note: e.note,
        other_issue: e.other_number.map(|n| format!("TP-{n}")),
    }
}

/// Newest first, with the first sighting (`first_seen_at`, the dashboard's own) in its place, and
/// whether older entries were left out. An organization's first sighting may be later than a
/// status the instance set before its agents reported.
pub async fn of(
    pool: &PgPool,
    viewer: Viewer,
    issue: Uuid,
    first_seen_at: DateTime<Utc>,
) -> Result<(Vec<ToolProblemHistoryEntry>, bool), DbError> {
    let rows = repo::events(
        pool,
        viewer.org(),
        issue,
        i64::try_from(MAX).unwrap_or(i64::MAX),
    )
    .await?;
    // An organization is shown who did something by name only (D-527, SEC-181).
    let ids = viewer.org().is_none();
    let mut out: Vec<ToolProblemHistoryEntry> = rows.into_iter().map(|e| entry(e, ids)).collect();
    out.push(ToolProblemHistoryEntry {
        at: first_seen_at,
        kind: "first_seen".into(),
        by: None,
        resolve: None,
        ignore: None,
        note: None,
        other_issue: None,
    });
    out.sort_by_key(|e| std::cmp::Reverse(e.at));
    let more = out.len() > MAX;
    out.truncate(MAX);
    Ok((out, more))
}
