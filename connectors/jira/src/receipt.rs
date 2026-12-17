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
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use crate::api::{R, Session};
use crate::integ::Account;
use crate::model::{User, time};

/// What a status category is called when the issue has not started / is under way.
const NEW: &str = "new";
const UNDER_WAY: &str = "indeterminate";

/// Why a receipt was not shown as a status (logged, never the issue's text).
#[derive(Debug, PartialEq, Eq)]
enum Why {
    NotAssigned,
    AlreadyStarted,
    Done,
    NoTransition,
    NeedsFields,
    Refused(u16),
    Unreadable,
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
        }
    }
}

fn category(issue: &Value) -> Option<&str> {
    issue
        .pointer("/fields/status/statusCategory/key")
        .and_then(Value::as_str)
}

/// Tries to show the receipt of `issue` as a status change. `Some(answer)` when the issue is
/// (already, after an earlier try of this operation) moved; `None`: post the comment.
pub async fn show(
    s: &Session<'_>,
    account: &Account,
    issue: u64,
    maybe_sent: bool,
    thread_ref: &str,
) -> Option<Value> {
    let shown = || json!({"message_ref": "", "thread_ref": thread_ref, "shown_as": "status"});
    let me = match account.me(s).await {
        Ok(me) => me,
        Err(e) => {
            log(&Why::Unreadable, Some(e.code.as_str()));
            return None;
        }
    };
    if maybe_sent && moved_by(s, &me, issue).await.unwrap_or(false) {
        tracing::info!(
            outcome = "moved",
            retry = true,
            "receipt shown as a status change"
        );
        return Some(shown());
    }
    match attempt(s, &me, issue).await {
        Ok(()) => {
            tracing::info!(outcome = "moved", "receipt shown as a status change");
            Some(shown())
        }
        Err(why) => {
            log(&why, None);
            None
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

/// An earlier try of this operation moved the issue: the latest status change in its history
/// is this account's and the issue is under way now.
async fn moved_by(s: &Session<'_>, me: &User, issue: u64) -> R<bool> {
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
    if category(&body) != Some(UNDER_WAY) {
        return Ok(false);
    }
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
    let mut latest: Option<(Option<DateTime<Utc>>, usize, &Value)> = None;
    for (n, h) in histories.iter().enumerate() {
        let changes_status = h.get("items").and_then(Value::as_array).is_some_and(|i| {
            i.iter()
                .any(|c| c.get("field").and_then(Value::as_str) == Some("status"))
        });
        if !changes_status {
            continue;
        }
        let at = h.get("created").and_then(Value::as_str).and_then(time);
        if latest.is_none_or(|(t, i, _)| (at, n) > (t, i)) {
            latest = Some((at, n, h));
        }
    }
    let Some((_, _, history)) = latest else {
        return Ok(false);
    };
    let author = history
        .get("author")
        .cloned()
        .and_then(|a| serde_json::from_value::<User>(a).ok());
    Ok(author.is_some_and(|a| a.is(me)))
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
        .map_err(|_| Why::Unreadable)?;
    if reply.status == StatusCode::NO_CONTENT.as_u16() {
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
        assert_eq!(choose(&o).unwrap_err(), Why::NeedsFields);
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
        assert_eq!(choose(&o).unwrap_err(), Why::NoTransition);
    }
}
