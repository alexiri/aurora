//! A turn's seen-receipt shown as a status change. An agent that is assigned an issue that has
//! not started moves it to an "in progress" status instead of posting "Working…" in it.
//!
//! The move is made only on the issue of the operation's own thread (the caller has checked it
//! is in the project the operation names), with the presence's own session, only when the issue
//! is assigned to that same account, only from a `new` status category to an `indeterminate`
//! one, and only through a transition that asks for nothing. The request carries exactly the
//! transition id Jira offered: nothing from the message, the person or the thread. Any failure
//! returns `None` and the caller posts the "Working…" comment as it always did.

use chrono::{DateTime, Utc};
use reqwest::Method;
use serde_json::{Value, json};

use aurora_protocol::connector::{ErrorCode, OpError, Operation};
use uuid::Uuid;

use crate::api::{R, Session};
use crate::integ::Account;
use crate::model::{User, time};

/// What a status category is called when the issue has not started / is under way.
const NEW: &str = "new";
const UNDER_WAY: &str = "indeterminate";

/// Why a receipt was not shown as a status (logged, never the issue's text).
#[derive(Debug)]
enum Why {
    NotAssigned,
    AlreadyStarted,
    Done,
    NoTransition,
    NeedsFields,
    Refused(u16),
    Unreadable,
    /// The move was sent and no answer came: it may have been made.
    Unknown(OpError),
}

impl Why {
    fn text(&self) -> String {
        match self {
            Why::NotAssigned => "not_assigned".to_owned(),
            Why::AlreadyStarted => "already_started".to_owned(),
            Why::Done => "done".to_owned(),
            Why::NoTransition => "no_transition".to_owned(),
            Why::NeedsFields => "needs_fields".to_owned(),
            Why::Refused(status) => format!("refused {status}"),
            Why::Unreadable => "unreadable".to_owned(),
            Why::Unknown(_) => "unknown".to_owned(),
        }
    }
}

fn category(issue: &Value) -> Option<&str> {
    issue
        .pointer("/fields/status/statusCategory/key")
        .and_then(Value::as_str)
}

/// The earliest a status change may be dated to count as this operation's own: the operation's
/// creation (its id is a UUIDv7) less a little clock skew between the core and Jira.
const SKEW: i64 = 30;

fn started(op_id: Uuid) -> Option<DateTime<Utc>> {
    let (secs, nanos) = op_id.get_timestamp()?.to_unix();
    DateTime::from_timestamp(i64::try_from(secs).ok()?, nanos)
        .map(|t| t - chrono::Duration::seconds(SKEW))
}

/// Tries to show the receipt of `issue` as a status change. `Some(answer)` when the issue is
/// (already, after an earlier try of this operation) moved; `None`: post the comment. An error
/// is returned only when it is not known whether the move was made: the operation is tried again
/// rather than commented.
pub async fn show(
    s: &Session<'_>,
    account: &Account,
    issue: u64,
    op: &Operation,
    thread_ref: &str,
) -> R<Option<Value>> {
    let shown = || json!({"message_ref": "", "thread_ref": thread_ref, "shown_as": "status"});
    let me = match account.me(s).await {
        Ok(me) => me,
        Err(e) => {
            log(&Why::Unreadable, Some(e.code.as_str()));
            return Ok(None);
        }
    };
    let since = started(op.op_id);
    if crate::ops::may_have_sent(op)
        && let Some(since) = since
        && moved_by(s, &me, issue, since).await.unwrap_or(false)
    {
        tracing::info!(
            outcome = "moved",
            retry = true,
            "receipt shown as a status change"
        );
        return Ok(Some(shown()));
    }
    match attempt(s, &me, issue).await {
        Ok(()) => {
            tracing::info!(outcome = "moved", "receipt shown as a status change");
            Ok(Some(shown()))
        }
        Err(Why::Unknown(e)) => {
            // The move may have been made and its answer lost: ask, and when that is not
            // known either, leave it to the retry.
            if let Some(since) = since
                && moved_by(s, &me, issue, since).await.unwrap_or(false)
            {
                tracing::info!(
                    outcome = "moved",
                    "receipt shown as a status change (answer lost)"
                );
                return Ok(Some(shown()));
            }
            log(&Why::Unknown(e.clone()), Some(e.code.as_str()));
            Err(OpError::new(
                ErrorCode::Unavailable,
                "the answer to the status change was lost",
            ))
        }
        Err(why) => {
            log(&why, None);
            Ok(None)
        }
    }
}

fn log(why: &Why, code: Option<&str>) {
    tracing::info!(
        outcome = %why.text(),
        code = code.unwrap_or(""),
        "receipt not shown as a status change; the comment is posted"
    );
}

/// This operation moved the issue: a status change of this account in its history dated at or
/// after the operation began. What was changed before, or after by anyone else, is not it.
async fn moved_by(s: &Session<'_>, me: &User, issue: u64, since: DateTime<Utc>) -> R<bool> {
    let reply = s
        .get_q(
            &format!("/rest/api/2/issue/{issue}"),
            &[("fields", "status"), ("expand", "changelog")],
        )
        .await?;
    if !reply.ok() {
        return Ok(false);
    }
    let body = reply.body;
    let histories = body
        .pointer("/changelog/histories")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // A history cut short may hide the latest change: nothing is concluded from it.
    if body
        .pointer("/changelog/total")
        .and_then(Value::as_u64)
        .is_some_and(|t| t > histories.len() as u64)
    {
        return Ok(false);
    }
    Ok(histories.iter().any(|h| {
        let status_change = h.get("items").and_then(Value::as_array).is_some_and(|i| {
            i.iter()
                .any(|c| c.get("field").and_then(Value::as_str) == Some("status"))
        });
        let recent = h
            .get("created")
            .and_then(Value::as_str)
            .and_then(time)
            .is_some_and(|at| at >= since);
        let mine = h
            .get("author")
            .cloned()
            .and_then(|a| serde_json::from_value::<User>(a).ok())
            .is_some_and(|a| a.is(me));
        status_change && recent && mine
    }))
}

/// Makes the move, or says why it was not made.
async fn attempt(s: &Session<'_>, me: &User, issue: u64) -> Result<(), Why> {
    let reply = s
        .get_q(
            &format!("/rest/api/2/issue/{issue}"),
            &[("fields", "assignee,status")],
        )
        .await
        .map_err(|_| Why::Unreadable)?;
    if !reply.ok() {
        return Err(Why::Refused(reply.status));
    }
    let assignee = reply
        .body
        .pointer("/fields/assignee")
        .filter(|a| !a.is_null())
        .cloned()
        .and_then(|a| serde_json::from_value::<User>(a).ok());
    if !assignee.is_some_and(|a| a.is(me)) {
        return Err(Why::NotAssigned);
    }
    match category(&reply.body) {
        Some(NEW) => {}
        Some("done") => return Err(Why::Done),
        Some(_) => return Err(Why::AlreadyStarted),
        None => return Err(Why::Unreadable),
    }
    let reply = s
        .get_q(
            &format!("/rest/api/2/issue/{issue}/transitions"),
            &[("expand", "transitions.fields")],
        )
        .await
        .map_err(|_| Why::Unreadable)?;
    if !reply.ok() {
        return Err(Why::Refused(reply.status));
    }
    let id = choose(&reply.body)?;
    let reply = s
        .raw(
            Method::POST,
            &format!("/rest/api/2/issue/{issue}/transitions"),
            Some(&json!({"transition": {"id": id}})),
        )
        .await
        .map_err(Why::Unknown)?;
    if reply.ok() {
        Ok(())
    } else {
        Err(Why::Refused(reply.status))
    }
}

/// Whether a transition screen asks for something that has no default.
fn needs_fields(t: &Value) -> bool {
    t.get("fields").and_then(Value::as_object).is_some_and(|f| {
        f.values().any(|field| {
            field.get("required").and_then(Value::as_bool) == Some(true)
                && field.get("hasDefaultValue").and_then(Value::as_bool) != Some(true)
        })
    })
}

/// The id of the transition to use among those Jira offers: one into an under-way status that
/// asks for nothing; the one to "In Progress", else "Start Progress", else Jira's first.
fn choose(offered: &Value) -> Result<String, Why> {
    let all = offered
        .get("transitions")
        .and_then(Value::as_array)
        .ok_or(Why::Unreadable)?;
    let into_progress: Vec<&Value> = all
        .iter()
        .filter(|t| t.pointer("/to/statusCategory/key").and_then(Value::as_str) == Some(UNDER_WAY))
        .collect();
    if into_progress.is_empty() {
        return Err(Why::NoTransition);
    }
    let usable: Vec<&Value> = into_progress
        .into_iter()
        .filter(|t| !needs_fields(t))
        .collect();
    let named = |key: &str, wanted: &str| {
        usable
            .iter()
            .find(|t| {
                t.pointer(key)
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case(wanted))
            })
            .copied()
    };
    let pick = named("/to/name", "In Progress")
        .or_else(|| named("/name", "Start Progress"))
        .or_else(|| usable.first().copied())
        .ok_or(Why::NeedsFields)?;
    match pick.get("id") {
        Some(Value::String(id)) if !id.is_empty() => Ok(id.clone()),
        Some(Value::Number(n)) => Ok(n.to_string()),
        _ => Err(Why::Unreadable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(v: Value) -> Value {
        json!({"transitions": v})
    }

    #[test]
    fn the_transition_to_in_progress_wins() {
        let o = offered(json!([
            {"id": "1", "name": "Start Progress", "to": {"name": "Working", "statusCategory": {"key": "indeterminate"}}},
            {"id": "2", "name": "Go", "to": {"name": "in progress", "statusCategory": {"key": "indeterminate"}}},
        ]));
        assert_eq!(choose(&o).unwrap(), "2");
    }

    #[test]
    fn a_screen_that_asks_for_something_is_not_filled() {
        let o = offered(json!([
            {"id": "1", "name": "Start", "to": {"name": "In Progress", "statusCategory": {"key": "indeterminate"}},
             "fields": {"resolution": {"required": true, "hasDefaultValue": false}}},
        ]));
        assert!(matches!(choose(&o).unwrap_err(), Why::NeedsFields));
    }

    #[test]
    fn a_required_field_with_a_default_is_fine() {
        let o = offered(json!([
            {"id": "1", "name": "Start", "to": {"name": "In Progress", "statusCategory": {"key": "indeterminate"}},
             "fields": {"priority": {"required": true, "hasDefaultValue": true}}},
        ]));
        assert_eq!(choose(&o).unwrap(), "1");
    }

    #[test]
    fn a_step_to_done_is_never_chosen() {
        let o = offered(json!([
            {"id": "1", "name": "Done", "to": {"name": "Done", "statusCategory": {"key": "done"}}},
        ]));
        assert!(matches!(choose(&o).unwrap_err(), Why::NoTransition));
    }
}
