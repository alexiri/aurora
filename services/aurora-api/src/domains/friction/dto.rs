//! (P6-FRIC-1A, C-1196, C-1197) The read shapes of the tool-problem routes. Every text field is
//! plain text: nothing here is ever rendered as Markdown or HTML (SEC-181).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ToolProblemResolveChoice {
    /// `now` | `next_version` | `version`.
    pub how: String,
    pub version: Option<String>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ToolProblemIgnoreCondition {
    /// `forever` | `date` | `agents`.
    pub until: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents_seen: Option<i64>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemCounts {
    pub reports: i64,
    pub repeats: i64,
    pub agents: i64,
    pub workspaces: i64,
    pub organizations: i64,
}

/// The instance-wide figures, shown beside an organization's own.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemGlobalCounts {
    pub reports: i64,
    pub agents: i64,
    pub organizations: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ToolProblemVersionCount {
    pub version: String,
    pub reports: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemIssueRow {
    pub id: Uuid,
    /// `TP-<number>`.
    #[serde(rename = "ref")]
    pub reference: String,
    pub title: String,
    /// `app_operation`, `app`, `platform_tool`, `aurora_agent`, `app_skill`, `library_skill` or
    /// `sandbox`: of the first report.
    pub target_kind: String,
    /// At most 5.
    pub targets: Vec<String>,
    pub category: String,
    pub signal: String,
    /// `unresolved` | `resolved` | `ignored`: this dashboard's own.
    pub status: String,
    /// `new`, `regressed`, `back_from_ignore`.
    pub badges: Vec<String>,
    pub ignore: Option<ToolProblemIgnoreCondition>,
    pub resolved: Option<ToolProblemResolveChoice>,
    pub known_issue: bool,
    pub counts: ToolProblemCounts,
    /// Organization view only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global: Option<ToolProblemGlobalCounts>,
    /// Reports per UTC day, the last 30, oldest first.
    pub daily: Vec<i64>,
    /// Reports in the last 7 days.
    pub trend: i64,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    /// At most 5, the most reported first.
    pub versions: Vec<ToolProblemVersionCount>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemMaintainer {
    /// `aurora` | `addon` | `publisher` | `library`.
    pub kind: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemTarget {
    pub kind: String,
    pub target: String,
    pub maintainer: ToolProblemMaintainer,
    pub versions: Vec<ToolProblemVersionCount>,
}

#[derive(Debug, Clone, Default, Serialize, ToSchema)]
pub struct ToolProblemOutcomes {
    pub worked_around: i64,
    pub retried_ok: i64,
    pub gave_up: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemModelCount {
    pub harness: Option<String>,
    pub model: Option<String>,
    pub reports: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemBreakdown {
    pub outcome: ToolProblemOutcomes,
    pub versions: Vec<ToolProblemVersionCount>,
    pub models: Vec<ToolProblemModelCount>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemSignal {
    pub signal: String,
    pub count: i64,
    pub policy: bool,
}

/// Reports the viewer can't read, as counts only.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemHidden {
    pub not_shared: i64,
    pub deleted: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemActor {
    /// Null on an organization's dashboard, which is given the name only.
    #[schema(required)]
    pub id: Option<Uuid>,
    pub display_name: String,
}

/// One event of an issue's history.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemHistoryEntry {
    pub at: DateTime<Utc>,
    pub kind: String,
    /// Null for an automatic change.
    pub by: Option<ToolProblemActor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolve: Option<ToolProblemResolveChoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore: Option<ToolProblemIgnoreCondition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_issue: Option<String>,
}

/// Calls that failed, and of those how many their turn got past.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemFailedCalls {
    pub days: i64,
    pub failed: i64,
    /// A later call to the same operation in the same turn succeeded.
    pub recovered: i64,
    /// None did.
    pub unrecovered: i64,
}

/// The issue a row of failed calls leads to.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemFailedIssue {
    pub id: Uuid,
    #[serde(rename = "ref")]
    pub reference: String,
    pub title: String,
}

/// One row of "Most failed operations".
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemFailedOperation {
    /// `app_operation` | `platform_tool`.
    pub target_kind: String,
    pub target: String,
    /// Left out when unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The gateway's or the tool's error code, else `http_<status>`.
    pub signal: String,
    pub failed: i64,
    pub recovered: i64,
    pub unrecovered: i64,
    /// Peak in one day: the largest number of distinct agents on any single day of the window.
    pub agents: i64,
    /// Peak in one day: the largest number of distinct organizations on any single day.
    pub organizations: i64,
    /// Of the issues about this target and signal, the one most agents reported.
    #[schema(required)]
    pub issue: Option<ToolProblemFailedIssue>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemFailedOperations {
    /// At most 50, the most failed first.
    pub items: Vec<ToolProblemFailedOperation>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemCan {
    pub triage: bool,
    pub edit: bool,
    pub merge: bool,
    pub split: bool,
    pub delete: bool,
    pub publish: bool,
    pub export: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemIssue {
    #[serde(flatten)]
    pub row: ToolProblemIssueRow,
    pub description: Option<String>,
    pub automatic_title: String,
    /// Refs of the issues merged into this one.
    pub merged_from: Vec<String>,
    pub targets_detail: Vec<ToolProblemTarget>,
    pub breakdown: ToolProblemBreakdown,
    pub signals: Vec<ToolProblemSignal>,
    pub reports_hidden: ToolProblemHidden,
    /// The failed calls of the last 7 days to the issue's targets with its signals, whether or
    /// not they were reported. Null on an organization's dashboard, and when none was counted.
    #[schema(required)]
    pub failed_calls: Option<ToolProblemFailedCalls>,
    /// Newest first, at most 100: this dashboard's status changes with their notes, the
    /// instance's merges and splits, and the first sighting.
    pub history: Vec<ToolProblemHistoryEntry>,
    /// Older entries were left out.
    pub history_more: bool,
    pub can: ToolProblemCan,
}

// ---- triage and the instance's actions (P6-FRIC-1B, C-1199..C-1201) ----

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolProblemResolveRequest {
    /// `now` (default) | `next_version` | `version`.
    pub how: String,
    /// With `version` only: 1..100 characters; a semver, or a 40-hex commit for a library skill.
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolProblemIgnoreRequest {
    /// `forever` (default) | `date` | `agents`.
    pub until: String,
    /// With `date`: 7, 30 or 90.
    pub days: Option<i64>,
    /// With `agents`: how many more agents, 1..1000 (default 10).
    pub agents: Option<i64>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolProblemTriageRequest {
    /// 1..100 issues.
    pub ids: Vec<Uuid>,
    /// `resolve` | `ignore` | `unresolve` | `review`.
    pub action: String,
    pub resolve: Option<ToolProblemResolveRequest>,
    pub ignore: Option<ToolProblemIgnoreRequest>,
    /// With resolve and ignore only: one line of plain text, at most 300 characters.
    pub note: Option<String>,
}

/// An issue's state: the instance's, the one every dashboard shows.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemState {
    pub status: String,
    pub badges: Vec<String>,
    pub ignore: Option<ToolProblemIgnoreCondition>,
    pub resolved: Option<ToolProblemResolveChoice>,
}

/// What a bulk action or an Undo did to one issue.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemActionResult {
    pub id: Uuid,
    pub ok: bool,
    /// The new state, when `ok`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<ToolProblemState>,
    /// Otherwise: `not_found`, `no_change` or `version_invalid`; for an Undo, `changed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemTriageResult {
    /// What `…/actions/{action_id}/undo` takes, for 10 minutes.
    pub action_id: Uuid,
    pub results: Vec<ToolProblemActionResult>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemUndoResult {
    pub results: Vec<ToolProblemActionResult>,
}

fn double_option<'de, D>(d: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(d).map(Some)
}

/// An omitted field stays; a null title restores the automatic one, a null description clears it.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolProblemPatch {
    /// 1..200 characters, or null.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<String>)]
    pub title: Option<Option<String>>,
    /// 1..2000 characters, or null.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<String>)]
    pub description: Option<Option<String>>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolProblemMergeRequest {
    /// The issues to merge, 1..100.
    pub ids: Vec<Uuid>,
    /// The issue they become part of.
    pub into: Uuid,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolProblemSplitRequest {
    /// Reports of the issue, 1..100.
    pub report_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolProblemDeleteRequest {
    pub ids: Vec<Uuid>,
    /// Must equal the number of `ids`.
    pub confirm_count: u64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemDeleteResult {
    pub deleted: usize,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemEvidence {
    pub conversation_id: Uuid,
    pub turn_id: Uuid,
    pub request_log_ids: Vec<Uuid>,
    pub tool_call_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemReport {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub category: String,
    pub outcome: String,
    pub tried: String,
    pub happened: String,
    pub workaround: Option<String>,
    pub repeats: i32,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub version: String,
    /// Instance view only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization_label: Option<String>,
    pub signals: Vec<ToolProblemSignal>,
    pub flagged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<ToolProblemEvidence>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemTabCounts {
    pub unresolved: i64,
    pub resolved: i64,
    pub ignored: i64,
    pub all: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemList {
    pub items: Vec<ToolProblemIssueRow>,
    pub counts: ToolProblemTabCounts,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ToolProblemReportPage {
    pub items: Vec<ToolProblemReport>,
    pub next_cursor: Option<String>,
    pub hidden: ToolProblemHidden,
}
