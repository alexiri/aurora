//! (P6-FRIC-1A, C-1193, `24 §10c`, SEC-181) `friction_report`: a hosted agent reports a tool it
//! struggled with. The agent sends what it tried and what happened; everything else, the evidence
//! included, the server adds. The result carries nothing written by anyone else. Not in the eval
//! write-refusal set: eval turns may report.

use super::registry::{PlatformTool, ToolCallContext, ToolContext, ToolError};
use crate::domains::friction::issue::{self, Added, Filed, Said};
use crate::domains::friction::target::{self, ResolvedTarget, TargetError};
use crate::domains::friction::{evidence, text};
use crate::http::ratelimit::Bucket;
use aurora_config::ApiConfig;
use aurora_core::limits;
use aurora_db::repo::{agents, friction};
use aurora_protocol::tools::{JsonContent, ToolContent};
use serde::Deserialize;
use serde_json::{Value, json};

pub fn tools() -> Vec<Box<dyn PlatformTool>> {
    vec![Box::new(Report)]
}

const CATEGORIES: [&str; 8] = [
    "error_unclear",
    "docs_wrong",
    "docs_missing",
    "missing_operation",
    "unexpected_response",
    "limits",
    "access_confusing",
    "other",
];
const OUTCOMES: [&str; 3] = ["worked_around", "retried_ok", "gave_up"];

const DESCRIPTION: &str = "Report a problem you had with a tool, once you have finished the task: an error that did not say what was wrong, documentation or a skill that was wrong or missing, an operation that was missing, a response you did not expect, a limit, or access that was confusing. Say what you tried, what happened and how you got around it. Describe the shape of the problem, never the data: no names, ids, addresses or content from the conversation. Refusals by policy and approvals are intended; do not report them. Report a problem once: a repeat only adds a count.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    target: String,
    category: String,
    outcome: String,
    tried: String,
    happened: String,
    workaround: Option<String>,
}

fn invalid(field: &str, why: &str) -> ToolError {
    ToolError::InvalidArguments(format!("{field} {why}."))
}

fn one_of(field: &str, value: &str, allowed: &[&str]) -> Result<(), ToolError> {
    if allowed.contains(&value) {
        Ok(())
    } else {
        Err(invalid(
            field,
            &format!("must be one of {}", allowed.join(", ")),
        ))
    }
}

fn cleaned(field: &str, raw: &str, max: usize) -> Result<String, ToolError> {
    text::clean(raw, max)
        .map_err(|why| invalid(field, &format!("{why} (at most {max} characters)")))
}

/// (C-1193, SEC-181 (1)) Resolves the target within the agent's allowance of names that don't
/// resolve. Looking a name up costs the platform and a refusal writes no report, so the daily
/// cap never sees it. The token is taken **before** the lookup, so concurrent probes cannot get
/// past the allowance, and given back unless the name is unknown. With none left, every name
/// gets the same answer without being looked at.
async fn resolve_within_allowance(
    ctx: &ToolCallContext,
    name: &str,
) -> Result<ResolvedTarget, ToolError> {
    let limiter = &ctx.state.rate_limiter;
    let key = ctx.agent.agent_id.to_string();
    if limiter.check(Bucket::FrictionUnknownTarget, &key).is_err() {
        return Err(ToolError::Coded(
            "rate_limited",
            "Too many of your reports named something you can't report on. Try again later.".into(),
        ));
    }
    let resolved = target::resolve(ctx, name).await;
    if !matches!(resolved, Err(TargetError::Unknown)) {
        limiter.refund(Bucket::FrictionUnknownTarget, &key);
    }
    match resolved {
        Ok(t) => Ok(t),
        Err(TargetError::Unknown) => Err(ToolError::Coded(
            "target_unknown",
            target::UNKNOWN_MESSAGE.into(),
        )),
        Err(TargetError::Failed(e)) => {
            tracing::error!(error = %e.message(), "tool problem target not resolved");
            Err(ToolError::Failed("internal error".into()))
        }
    }
}

struct Report;

#[async_trait::async_trait]
impl PlatformTool for Report {
    fn name(&self) -> &'static str {
        "friction_report"
    }
    fn family(&self) -> &'static str {
        "feedback"
    }
    fn description(&self, _: &ToolContext) -> String {
        DESCRIPTION.into()
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object", "additionalProperties": false,
        "required": ["target", "category", "outcome", "tried", "happened"],
        "properties": {
            "target": {"type": "string", "maxLength": limits::FRICTION_TARGET_MAX,
                "description": "What the problem is about: `<app>/<operation>`, `<app>` (the app as a whole), `aurora/<tool>`, `aurora-agent`, `skill/<name>` (an app or library skill) or `sandbox` (your computer: a missing command, the image)."},
            "category": {"type": "string", "enum": CATEGORIES},
            "outcome": {"type": "string", "enum": OUTCOMES},
            "tried": {"type": "string", "maxLength": limits::FRICTION_TRIED_MAX,
                "description": "What you tried, in one or two sentences."},
            "happened": {"type": "string", "maxLength": limits::FRICTION_HAPPENED_MAX,
                "description": "What happened instead."},
            "workaround": {"type": "string", "maxLength": limits::FRICTION_WORKAROUND_MAX,
                "description": "How you got around it, or what finally worked. Required when the outcome is `worked_around`."}
        }})
    }
    fn available(&self, _: &ToolContext) -> bool {
        true
    }
    /// The instance setting `tool_problems.enabled`, read live.
    fn instance_enabled(&self, ops: &ApiConfig) -> bool {
        ops.tool_problems.enabled
    }
    fn unavailable_reason(&self) -> &'static str {
        "Reporting tool problems is switched off on this instance."
    }
    async fn call(
        &self,
        ctx: &ToolCallContext,
        args: Value,
    ) -> Result<Vec<ToolContent>, ToolError> {
        let a: Args =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArguments(e.to_string()))?;
        if a.target.chars().count() > limits::FRICTION_TARGET_MAX {
            return Err(invalid("target", "is too long (at most 200 characters)"));
        }
        one_of("category", &a.category, &CATEGORIES)?;
        one_of("outcome", &a.outcome, &OUTCOMES)?;
        let tried = cleaned("tried", &a.tried, limits::FRICTION_TRIED_MAX)?;
        let happened = cleaned("happened", &a.happened, limits::FRICTION_HAPPENED_MAX)?;
        let workaround = match a.workaround.as_deref() {
            Some(w) if !w.trim().is_empty() => {
                Some(cleaned("workaround", w, limits::FRICTION_WORKAROUND_MAX)?)
            }
            _ if a.outcome == "worked_around" => {
                return Err(invalid(
                    "workaround",
                    "is required when the outcome is `worked_around`",
                ));
            }
            _ => None,
        };
        let Some(turn) = ctx.turn_id else {
            return Err(ToolError::Coded(
                "no_active_turn",
                "Platform tools can only be used while a turn is running.".into(),
            ));
        };
        let target = resolve_within_allowance(ctx, &a.target).await?;
        let facts = friction::turn_facts(&ctx.agent.pool, turn)
            .await?
            .ok_or_else(|| ToolError::Failed("internal error".into()))?;
        let agent = agents::get(&ctx.agent.pool, ctx.agent.agent_id)
            .await?
            .ok_or_else(|| ToolError::Failed("Unknown agent.".into()))?;
        let found = evidence::collect(ctx, turn, facts.started_at, &target.evidence).await?;
        let filed = issue::file(
            ctx,
            &target,
            &Said {
                category: &a.category,
                outcome: &a.outcome,
                tried: &tried,
                happened: &happened,
                workaround: workaround.as_deref(),
            },
            &Added {
                turn,
                turn_started_at: facts.started_at,
                harness: agent.harness.as_deref(),
                model: facts.model.as_deref().or(agent.model_id.as_deref()),
            },
            &found,
        )
        .await?;
        let (status, number, agents) = match filed {
            Filed::Recorded { number, agents } => ("recorded", number, agents),
            Filed::AlreadyReported { number, agents } => ("already_reported", number, agents),
            Filed::RateLimited => {
                return Err(ToolError::Coded(
                    "rate_limited",
                    format!(
                        "You have reported {} problems today. Report more tomorrow.",
                        limits::FRICTION_REPORTS_PER_AGENT_DAY
                    ),
                ));
            }
        };
        Ok(vec![ToolContent::Json(JsonContent {
            value: json!({"status": status, "issue": format!("TP-{number}"), "agents": agents}),
        })])
    }
}
