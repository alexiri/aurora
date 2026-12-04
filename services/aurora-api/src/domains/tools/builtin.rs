//! M4 built-in tools: `list_agents`, `list_apps` (plus the Phase 0 families registered below).
use super::agents::fail;
use super::registry::{PlatformTool, ToolCallContext, ToolContext, ToolError};
use crate::domains::peer_tasks::{cross_org, service::org_label};
use aurora_db::DbError;
use aurora_db::repo::{agent_links, agents, connections, freeze, grants};
use aurora_protocol::tools::{JsonContent, ToolContent};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub fn tools() -> Vec<Box<dyn PlatformTool>> {
    let mut v: Vec<Box<dyn PlatformTool>> = vec![Box::new(ListAgents), Box::new(ListApps)];
    v.extend(super::memory::tools());
    v.extend(super::skills::tools());
    v.extend(super::webhooks::tools());
    v.extend(super::schedules::tools());
    v.extend(super::agents::tools());
    v.extend(super::apps::tools());
    v.extend(super::messaging::tools());
    v.extend(super::conversations::tools());
    v.extend(super::calendar::tools());
    v.extend(super::feedback::tools());
    v
}

fn no_args(args: &Value) -> Result<(), ToolError> {
    match args {
        Value::Null => Ok(()),
        Value::Object(m) if m.is_empty() => Ok(()),
        _ => Err(ToolError::InvalidArguments(
            "This tool takes no arguments.".into(),
        )),
    }
}

fn json_out(value: Value) -> Vec<ToolContent> {
    vec![ToolContent::Json(JsonContent { value })]
}

struct ListAgents;

#[async_trait::async_trait]
impl PlatformTool for ListAgents {
    fn name(&self) -> &'static str {
        "list_agents"
    }
    fn family(&self) -> &'static str {
        "agents"
    }
    fn description(&self, _: &ToolContext) -> String {
        "List the agents you can message: those in your workspace, and agents of other \
         organizations you are linked to (id, handle, name; frozen ones are paused and can't \
         take tasks)."
            .into()
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    fn available(&self, _: &ToolContext) -> bool {
        true
    }
    async fn call(
        &self,
        ctx: &ToolCallContext,
        args: Value,
    ) -> Result<Vec<ToolContent>, ToolError> {
        no_args(&args)?;
        let mut conn = ctx.agent.pool.acquire().await.map_err(DbError::from)?;
        let rows = agents::list_for_workspace(
            &mut *conn,
            ctx.agent.workspace_id,
            None,
            LIST_AGENTS_MAX as i64,
        )
        .await?;
        let ids: Vec<Uuid> = rows.iter().map(|a| a.id).collect();
        let frozen = freeze::frozen_among(&mut conn, &ids).await?;
        let mut list: Vec<Value> = rows
            .iter()
            .map(|a| agent_entry(a, a.id == ctx.agent.agent_id, frozen.contains(&a.id)))
            .collect();
        list.extend(linked_entries(&mut conn, ctx).await?);
        Ok(json_out(json!({ "agents": list })))
    }
}

/// The cap of each part of `list_agents`: the own workspace's agents and the linked ones.
const LIST_AGENTS_MAX: usize = 200;

fn agent_entry(a: &agents::AgentRow, is_self: bool, frozen: bool) -> Value {
    json!({"id": a.id, "handle": a.handle, "name": a.name, "kind": a.kind,
           "is_self": is_self, "frozen": frozen})
}

/// The agents of other organizations this agent is linked to, as far as the cross-organization
/// check allows without knowing a person: a task still needs the requester's own access.
async fn linked_entries(
    conn: &mut PgConnection,
    ctx: &ToolCallContext,
) -> Result<Vec<Value>, ToolError> {
    let me = agents::get(&mut *conn, ctx.agent.agent_id)
        .await?
        .ok_or_else(|| ToolError::Failed("Unknown agent.".into()))?;
    let peers = agent_links::cross_org_peers(&mut *conn, me.id, me.org_id).await?;
    let frozen = freeze::frozen_among(conn, &peers).await?;
    let mut out = Vec::new();
    for id in peers {
        if out.len() == LIST_AGENTS_MAX {
            break;
        }
        let Some(peer) = agents::get(&mut *conn, id).await? else {
            continue;
        };
        let Some(link) = agent_links::get_pair(&mut *conn, me.id, id).await? else {
            continue;
        };
        if cross_org::standing_stop(conn, &link, &me, &peer, false)
            .await
            .map_err(fail)?
            .is_some()
        {
            continue;
        }
        let mut entry = agent_entry(&peer, false, frozen.contains(&id));
        entry["organization"] = json!(org_label(conn, peer.org_id).await.map_err(fail)?);
        out.push(entry);
    }
    Ok(out)
}

struct ListApps;

#[async_trait::async_trait]
impl PlatformTool for ListApps {
    fn name(&self) -> &'static str {
        "list_apps"
    }
    fn family(&self) -> &'static str {
        "apps"
    }
    fn description(&self, _: &ToolContext) -> String {
        "List the app connections granted to you (connection id, app, label, status).".into()
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    fn available(&self, _: &ToolContext) -> bool {
        true
    }
    async fn call(
        &self,
        ctx: &ToolCallContext,
        args: Value,
    ) -> Result<Vec<ToolContent>, ToolError> {
        no_args(&args)?;
        let pool = &ctx.agent.pool;
        let mut apps = Vec::new();
        for g in grants::list_connection_grants(pool, ctx.agent.agent_id).await? {
            let Some(c) = connections::get(pool, g.connection_id).await? else {
                continue;
            };
            if c.status == "orphaned" {
                continue;
            }
            apps.push(
                json!({"connection_id": c.id, "app_id": c.app_id, "label": c.label,
                             "status": c.status, "mode": g.mode}),
            );
        }
        Ok(json_out(json!({ "apps": apps })))
    }
}
