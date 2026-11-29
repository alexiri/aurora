//! (P6-FRIC-1A, C-1193, D-525, D-527(d), SEC-181 (1)) The evidence of a report: ids the server
//! picks from **this turn's** failures only (the agent can send none), the flags of the policy
//! decisions, and the text-free summary that outlives the request log.

use super::target::EvidenceOf;
use crate::domains::tools::ToolCallContext;
use aurora_core::limits;
use aurora_db::DbError;
use aurora_db::repo::{friction, tool_calls};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

/// The decisions and error codes that are policy's, not the tool's. The failed-call counts
/// (`signals`) leave out by this list what a report's evidence flags by it.
pub(super) const POLICY: [&str; 11] = [
    "blocked",
    "default_denied",
    "egress_denied",
    "governance_refused",
    "approval_denied",
    "approval_expired",
    "approval_parked",
    "eval_read_only",
    "guard_refused",
    "read_only_connection",
    "app_untooled_blocked",
];

pub fn is_policy(code: &str) -> bool {
    POLICY.contains(&code)
}

/// The error codes that make a logged request policy's whatever its decision says.
pub(super) const POLICY_REQUEST_CODES: [&str; 1] = ["read_only_connection"];

/// Whether policy, not the tool, decided a logged request.
fn is_policy_request(decision: &str, error_code: Option<&str>) -> bool {
    is_policy(decision) || error_code.is_some_and(|c| POLICY_REQUEST_CODES.contains(&c))
}

/// The signal of a failed platform tool call without an error code.
pub(super) const TOOL_FAILED: &str = "tool_failed";

/// One line of a report's evidence summary: no path, host, body or id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryLine {
    pub signal: String,
    pub count: i64,
    /// The request's catalogue tool, or the platform tool.
    pub operation: Option<String>,
    pub policy: bool,
}

#[derive(Debug, Default, Clone)]
pub struct Evidence {
    pub request_log_ids: Vec<Uuid>,
    pub tool_call_ids: Vec<Uuid>,
    pub summary: Vec<SummaryLine>,
    /// Some row is a policy decision.
    pub flagged: bool,
    /// The most frequent signal of the unflagged rows (ties: the smallest), `none` without
    /// evidence, `policy_refusal` when every row is flagged.
    pub signal: String,
}

/// One failed row: its signal, the operation it names and whether policy decided it.
struct Row {
    signal: String,
    operation: Option<String>,
    policy: bool,
}

fn summarize(rows: &[Row]) -> (Vec<SummaryLine>, bool, String) {
    let mut lines: BTreeMap<(String, Option<String>, bool), i64> = BTreeMap::new();
    let mut unflagged: BTreeMap<&str, i64> = BTreeMap::new();
    for r in rows {
        *lines
            .entry((r.signal.clone(), r.operation.clone(), r.policy))
            .or_default() += 1;
        if !r.policy {
            *unflagged.entry(&r.signal).or_default() += 1;
        }
    }
    // `BTreeMap` iterates in lexical order and `max_by_key` keeps the last of equals, so the
    // reverse iteration keeps the lexically smallest.
    let signal = match unflagged.iter().rev().max_by_key(|(_, n)| **n) {
        Some((s, _)) => (*s).to_owned(),
        None if rows.is_empty() => "none".to_owned(),
        None => "policy_refusal".to_owned(),
    };
    let summary = lines
        .into_iter()
        .map(|((signal, operation, policy), count)| SummaryLine {
            signal,
            count,
            operation,
            policy,
        })
        .collect();
    (summary, rows.iter().any(|r| r.policy), signal)
}

/// The failures of the call's turn that belong to the target, newest first, at most
/// `FRICTION_EVIDENCE_MAX` of a kind.
pub async fn collect(
    ctx: &ToolCallContext,
    turn: Uuid,
    started_at: DateTime<Utc>,
    of: &EvidenceOf,
) -> Result<Evidence, DbError> {
    let mut out = Evidence::default();
    let mut rows = Vec::new();
    match of {
        EvidenceOf::Nothing => {}
        EvidenceOf::Requests { app, tool } => {
            for r in friction::failed_requests(
                &ctx.agent.pool,
                ctx.agent.agent_id,
                turn,
                started_at,
                app,
                tool.as_deref(),
                limits::FRICTION_EVIDENCE_MAX,
            )
            .await?
            {
                out.request_log_ids.push(r.id);
                let policy = is_policy_request(&r.decision, r.error_code.as_deref());
                rows.push(Row {
                    signal: r.error_code.unwrap_or_else(|| format!("http_{}", r.status)),
                    operation: r.tool_id,
                    policy,
                });
            }
        }
        EvidenceOf::ToolCalls(tool) => {
            for c in tool_calls::failed_of_turn(
                &ctx.agent.pool,
                ctx.agent.agent_id,
                turn,
                started_at - chrono::Duration::minutes(5),
                tool.as_deref(),
                limits::FRICTION_EVIDENCE_MAX,
            )
            .await?
            {
                out.tool_call_ids.push(c.id);
                let signal = c.error_code.unwrap_or_else(|| TOOL_FAILED.into());
                rows.push(Row {
                    policy: is_policy(&signal),
                    signal,
                    operation: Some(c.tool),
                });
            }
        }
    }
    (out.summary, out.flagged, out.signal) = summarize(&rows);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(signal: &str, policy: bool) -> Row {
        Row {
            signal: signal.into(),
            operation: None,
            policy,
        }
    }

    #[test]
    fn the_signal_is_the_most_frequent_unflagged_one_ties_to_the_smallest() {
        let s = |rows: &[Row]| summarize(rows).2;
        assert_eq!(s(&[]), "none");
        assert_eq!(s(&[row("blocked", true)]), "policy_refusal");
        assert_eq!(
            s(&[row("http_500", false), row("http_400", false)]),
            "http_400"
        );
        assert_eq!(
            s(&[
                row("http_400", false),
                row("http_500", false),
                row("http_500", false),
                row("a", true),
                row("a", true),
                row("a", true),
            ]),
            "http_500"
        );
    }
}
