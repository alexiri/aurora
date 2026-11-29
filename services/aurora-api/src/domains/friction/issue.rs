//! (P6-FRIC-1A, C-1193, C-1195) Filing: one transaction that counts a repeat, or checks the daily
//! cap, routes the fingerprint and updates the issue, its reporter and the report together.

use super::evidence::Evidence;
use super::fingerprint::{self, Fingerprint};
use super::target::ResolvedTarget;
use super::triage::{self, ReportFacts};
use crate::domains::tools::ToolCallContext;
use aurora_core::limits;
use aurora_db::DbError;
use aurora_db::repo::{friction, friction_triage as triage_repo};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use uuid::Uuid;

/// What the agent said, already checked and cleaned.
pub struct Said<'a> {
    pub category: &'a str,
    pub outcome: &'a str,
    pub tried: &'a str,
    pub happened: &'a str,
    pub workaround: Option<&'a str>,
}

/// What the server adds (D-527(e)).
pub struct Added<'a> {
    pub turn: Uuid,
    pub turn_started_at: DateTime<Utc>,
    pub harness: Option<&'a str>,
    pub model: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filed {
    Recorded {
        number: i64,
        agents: i32,
    },
    AlreadyReported {
        number: i64,
        agents: i32,
    },
    /// The agent filed its daily number of new reports.
    RateLimited,
}

/// Adds `version` to the issue's kept versions, dropping the oldest-seen beyond the limit.
fn bump_version(kept: &Value, version: &str, oldest_first: &[String]) -> Value {
    let mut map: Map<String, Value> = kept.as_object().cloned().unwrap_or_default();
    let n = map.get(version).and_then(Value::as_i64).unwrap_or(0) + 1;
    map.insert(version.to_owned(), json!(n));
    while map.len() > limits::FRICTION_VERSIONS_MAX {
        // A version no stored report has is older than any that one has.
        let drop = map
            .keys()
            .find(|k| *k != version && !oldest_first.contains(k))
            .cloned()
            .or_else(|| {
                oldest_first
                    .iter()
                    .find(|k| *k != version && map.contains_key(*k))
                    .cloned()
            });
        let Some(drop) = drop else { break };
        map.remove(&drop);
    }
    Value::Object(map)
}

/// How often a filing routes again after an administrator's merge, split or delete moved the
/// issue it had routed to, before it gives up.
const ATTEMPTS: u32 = 5;

/// What a filing tells the dashboards' automatic returns.
fn facts<'a>(
    ctx: &ToolCallContext,
    target: &'a ResolvedTarget,
    added: &Added<'_>,
    new_reporter: bool,
) -> ReportFacts<'a> {
    ReportFacts {
        org: ctx.agent.org_id,
        library: target.library_id,
        version: &target.version,
        version_at: target.version_at,
        turn_started_at: added.turn_started_at,
        new_reporter,
    }
}

/// Files a report. A second one today about the same target and category is a repeat: counted
/// (on the report, the issue and the reporter, up to a ceiling a day), and nothing else of the
/// report changes. In the same transaction, the dashboards whose state the report ends (a
/// regression, enough new agents) return it to unresolved.
pub async fn file(
    ctx: &ToolCallContext,
    target: &ResolvedTarget,
    said: &Said<'_>,
    added: &Added<'_>,
    evidence: &Evidence,
) -> Result<Filed, DbError> {
    for _ in 0..ATTEMPTS {
        if let Some(filed) = attempt(ctx, target, said, added, evidence).await? {
            return Ok(filed);
        }
    }
    Err(DbError::from(sqlx::Error::RowNotFound))
}

/// Today's report of this agent about the target and category: `(report, issue)`.
async fn today(
    conn: &mut sqlx::PgConnection,
    ctx: &ToolCallContext,
    target: &ResolvedTarget,
    said: &Said<'_>,
) -> Result<Option<(Uuid, Uuid)>, DbError> {
    friction::report_today(
        conn,
        ctx.agent.agent_id,
        target.kind.as_str(),
        &target.target,
        said.category,
    )
    .await
}

/// One filing transaction. `None`: the issue it read was merged or deleted before it could be
/// locked (nothing is written): route again.
async fn attempt(
    ctx: &ToolCallContext,
    target: &ResolvedTarget,
    said: &Said<'_>,
    added: &Added<'_>,
    evidence: &Evidence,
) -> Result<Option<Filed>, DbError> {
    let mut tx = ctx.agent.pool.begin().await?;
    friction::lock_agent(&mut tx, ctx.agent.agent_id).await?;
    if let Some((report, issue)) = today(&mut tx, ctx, target, said).await? {
        // The issue's row first, as every change of an issue; then the report may have moved.
        triage_repo::lock_issues(&mut tx, &[issue]).await?;
        if today(&mut tx, ctx, target, said).await? != Some((report, issue)) {
            return Ok(None);
        }
        let (number, agents, counted) = friction::add_repeat(
            &mut tx,
            report,
            issue,
            ctx.agent.agent_id,
            limits::FRICTION_REPEATS_PER_REPORT_MAX,
        )
        .await?;
        if counted {
            triage::on_report(&mut tx, issue, &facts(ctx, target, added, false)).await?;
        }
        tx.commit().await?;
        return Ok(Some(Filed::AlreadyReported { number, agents }));
    }
    if friction::new_reports_today(&mut tx, ctx.agent.agent_id).await?
        >= limits::FRICTION_REPORTS_PER_AGENT_DAY
    {
        return Ok(Some(Filed::RateLimited));
    }
    let Fingerprint { hash, major } = fingerprint::of(target, said.category, &evidence.signal);
    let issue = friction::route_or_open(
        &mut tx,
        &friction::Fingerprint {
            hash: &hash,
            target_kind: target.kind.as_str(),
            target: &target.target,
            maintainer: &target.maintainer,
            major: &major,
            category: said.category,
            signal: &evidence.signal,
        },
        &fingerprint::title(&target.target, said.category, &evidence.signal),
    )
    .await?;
    // A merge or delete that committed after the route was read changed this row.
    let Some((kept, None)) = friction::lock_issue_versions(&mut tx, issue).await? else {
        return Ok(None);
    };
    let oldest_first = friction::versions_by_first_seen(&mut tx, issue).await?;
    let versions = bump_version(&kept, &target.version, &oldest_first);
    friction::insert_report(
        &mut tx,
        &friction::NewReport {
            issue_id: issue,
            org_id: ctx.agent.org_id,
            workspace_id: ctx.agent.workspace_id,
            agent_id: ctx.agent.agent_id,
            conversation_id: ctx.conversation_id,
            turn_id: added.turn,
            turn_started_at: added.turn_started_at,
            target_kind: target.kind.as_str(),
            target: &target.target,
            maintainer: &target.maintainer,
            package_id: target.package_id.as_deref(),
            library_id: target.library_id,
            version: &target.version,
            version_at: target.version_at,
            category: said.category,
            outcome: said.outcome,
            tried: said.tried,
            happened: said.happened,
            workaround: said.workaround,
            harness: added.harness,
            model: added.model,
            signal: &evidence.signal,
            flagged: evidence.flagged,
            evidence: json!({
                "request_log_ids": evidence.request_log_ids,
                "tool_call_ids": evidence.tool_call_ids,
            }),
            evidence_summary: json!(evidence.summary),
        },
    )
    .await?;
    let (number, agents, new_reporter) = friction::count_report(
        &mut tx,
        issue,
        ctx.agent.agent_id,
        ctx.agent.org_id,
        ctx.agent.workspace_id,
        &versions,
    )
    .await?;
    triage::on_report(&mut tx, issue, &facts(ctx, target, added, new_reporter)).await?;
    tx.commit().await?;
    Ok(Some(Filed::Recorded { number, agents }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_seen_version_is_dropped_beyond_the_limit() {
        let max = limits::FRICTION_VERSIONS_MAX;
        let mut kept = json!({});
        let mut order = Vec::new();
        for i in 0..max {
            kept = bump_version(&kept, &format!("v{i}"), &order);
            order.push(format!("v{i}"));
        }
        // `v0`'s reports are gone (retention): it goes before `v1`, which was seen first among
        // those with reports.
        let without_v0: Vec<String> = order.iter().skip(1).cloned().collect();
        let next = bump_version(&kept, "new", &without_v0);
        assert_eq!(next.as_object().map(Map::len), Some(max));
        assert!(next.get("v0").is_none() && next.get("v1").is_some() && next["new"] == 1);
        let mut stored = without_v0;
        stored.push("new".into());
        let after = bump_version(&next, "new2", &stored);
        assert!(after.get("v1").is_none() && after.get("new").is_some());
    }
}
