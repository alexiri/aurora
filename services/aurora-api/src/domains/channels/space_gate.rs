//! The question a turn with no door waits on (docs/13 §5.15 *Where it applies*, `§6`
//! invariant 8). A turn accepted from a space may finish in its thread; any other turn (a
//! schedule, a watch, a webhook, a peer task, a follow-up of an approval) posts into a space
//! only while the space is open for the agent. Its mirror runs inside the transaction that
//! finishes the turn, where nothing can wait for the platform, so its posts are queued **held**
//! ([`aurora_db::repo::channel_ops::SPACE_CHECK`]: no claim takes them). Here `space_open` is
//! asked, with the agent's levels, and each is released or dropped.
//!
//! It runs when the connector that would take the ops asks for work ([`kick`]), so there is
//! somebody to answer `space.info`. An error leaves an op held, to be asked again, for at most
//! `SPACE_HELD_MAX_AGE`: then it is dropped unsent ([`drop_stale`]).

use super::space_facts;
use super::space_rules::{self, Levels};
use crate::app::AppState;
use crate::domains::connectors::ops;
use aurora_core::ApiError;
use aurora_core::limits::{CHANNEL_SPACE_COUNTS_IN_FLIGHT, SPACE_HELD_MAX_AGE};
use aurora_db::DbError;
use aurora_db::repo::channel_ops::{self as repo, Held, SPACE_CHECK};
use aurora_db::repo::{agents, channel_integrations as integrations, connectors};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Mutex, PoisonError};
use uuid::Uuid;

/// Held ops read at a time.
const BATCH: i64 = 100;

/// The connectors whose held ops this replica is asking about now.
#[derive(Default)]
pub struct SpaceGate {
    running: Mutex<HashSet<String>>,
}

impl SpaceGate {
    fn enter(&self, connector: &str) -> bool {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(connector.to_owned())
    }

    fn leave(&self, connector: &str) {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(connector);
    }
}

/// Decides the connector's held ops in the background, unless that is already under way. Never
/// waited for: the connector that asked for work is the one that answers `space.info`.
pub fn kick(state: &AppState, connector: &str) {
    if !state.space_gate.enter(connector) {
        return;
    }
    let (state, connector) = (state.clone(), connector.to_owned());
    tokio::spawn(async move {
        if let Err(e) = decide_held(&state, &connector).await {
            tracing::warn!(
                connector_id = %connector,
                error = %e.message(),
                "held posts not decided; they are asked about again"
            );
        }
        state.space_gate.leave(&connector);
    });
}

/// (integration, agents, space, posting presence): one question. The space must be open for
/// every agent: the one speaking, and for a peer task's card also the one whose thread it is.
/// The presence is the dedicated one that sends the held post, if one does (C-1233).
type Question = (Uuid, Vec<Uuid>, String, Option<Uuid>);

fn question_of(held: &Held) -> Question {
    let agents = held
        .payload
        .get(SPACE_CHECK)
        .and_then(|v| serde_json::from_value::<Vec<Uuid>>(v.clone()).ok())
        .unwrap_or_default();
    let space = held
        .payload
        .pointer("/target/space_ref")
        .or_else(|| held.payload.get("space_ref"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let posting = held
        .payload
        .pointer("/sender/presence_id")
        .and_then(Value::as_str)
        .and_then(|v| v.parse().ok());
    (held.integration_id, agents, space.to_owned(), posting)
}

/// Gives up on every post held longer than `SPACE_HELD_MAX_AGE`: dropped unsent as
/// `space_unknown`, so that nothing said before an outage appears after it. The text stays in
/// its conversation. Run before the held ops are asked about, and by the connector-op sweep for
/// a connector that asks for no work. Returns how many.
pub async fn drop_stale(pool: &aurora_db::PgPool) -> Result<u64, ApiError> {
    let dropped = repo::drop_stale(pool, SPACE_HELD_MAX_AGE.as_secs_f64()).await?;
    if dropped > 0 {
        tracing::warn!(
            ops = dropped,
            "chat posts not sent: whether their space is open could not be told in time"
        );
    }
    Ok(dropped)
}

async fn decide_held(s: &AppState, connector: &str) -> Result<(), ApiError> {
    loop {
        drop_stale(&s.pool).await?;
        let rows = repo::held(&s.pool, connector, BATCH).await?;
        if rows.is_empty() {
            return Ok(());
        }
        let mut questions: BTreeMap<Question, Vec<Uuid>> = BTreeMap::new();
        for row in &rows {
            questions.entry(question_of(row)).or_default().push(row.id);
        }
        let questions: Vec<_> = questions.into_iter().collect();
        let mut settled = 0;
        let mut failed = None;
        for chunk in questions.chunks(CHANNEL_SPACE_COUNTS_IN_FLIGHT) {
            let answers =
                futures::future::join_all(chunk.iter().map(|(question, _)| may_post(s, question)))
                    .await;
            for ((_, ids), open) in chunk.iter().zip(answers) {
                // All of one question at once, so a long answer keeps its order.
                match open {
                    Ok(true) => {
                        settled +=
                            repo::release_held(&s.pool, ids, SPACE_HELD_MAX_AGE.as_secs_f64())
                                .await?;
                        let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
                        ops::wake(&mut conn, connector).await?;
                    }
                    Ok(false) => {
                        settled += repo::drop_closed(&s.pool, ids).await?;
                        tracing::info!(
                            connector_id = %connector,
                            ops = ids.len(),
                            "posts of a turn with no door not sent: the space is closed"
                        );
                    }
                    // One question that cannot be answered does not keep the others waiting.
                    Err(e) => failed = Some(e),
                }
            }
        }
        // Nothing moved: what is left is asked about again when the connector next comes.
        if settled == 0 {
            return failed.map_or(Ok(()), Err);
        }
    }
}

/// `space_open` for the question. What cannot be told apart from a closed space (no agent, no
/// active integration, no space named) is closed; an error is neither.
async fn may_post(
    s: &AppState,
    (integration, asked, space, posting): &Question,
) -> Result<bool, ApiError> {
    if asked.is_empty() {
        return Ok(false);
    }
    let Some(integ) = integrations::get(&s.pool, *integration)
        .await?
        .filter(|i| i.status == "active")
    else {
        return Ok(false);
    };
    if space.is_empty() {
        return Ok(false);
    }
    let manifest = connectors::get(&s.pool, &integ.connector_id)
        .await?
        .and_then(|c| crate::domains::connectors::effective_manifest(&c));
    let open_spaces = super::capability_enabled(manifest.as_ref(), &integ.config, "open_spaces");
    let (facts, _) = space_facts::known(s, integ.id, space, open_spaces, *posting).await?;
    for agent in asked {
        let Some(agent) = agents::get(&s.pool, *agent).await? else {
            return Ok(false);
        };
        let closed = space_rules::space_open(
            &s.pool,
            s.ops().channels.max_members,
            Levels::for_agent(&agent),
            &integ,
            &facts,
        )
        .await?;
        if closed.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}
