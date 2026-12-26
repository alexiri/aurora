//! Due-work arms 4-8 (docs/05 §The due-work engine) plus the pre-start `no_model_key` check
//! (docs/10 §Failure semantics). All run inside the poll's transaction; every transition is
//! fenced, and turn changes take the conversation lock first.

use super::{home, lifecycle, model};
use crate::app::AppState;
use crate::domains::conversations::{dto::door_name, service as conv};
use crate::domains::peer_tasks::service as peers;
use aurora_core::token::{self, TokenPrefix};
use aurora_core::{ApiError, limits};
use aurora_db::repo::conversations as convs;
use aurora_db::repo::hosted::{self, Stale};
use aurora_db::repo::{agents, credentials, turns};
use aurora_protocol::runner::{
    AttachmentRef, Recall, SessionInfo, TurnDeliver, TurnInput, TurnMessage, TurnNotice, TurnRef,
    WorkItem, WorkItemBody,
};
use serde_json::json;
use sqlx::PgConnection;
use std::time::Duration;
use uuid::Uuid;

const ARM_LIMIT: i64 = 16;
/// (FIX-115) Pages of `ARM_LIMIT` agents the `no_model_key` sweep walks per poll (128 agents).
const NO_KEY_PAGES: usize = 8;
/// Lease on a home sync / abort delivery before it is re-sent.
const SYNC_LEASE_SECS: f64 = 60.0;
const ABORT_LEASE_SECS: f64 = 30.0;
const PURGE_LEASE_SECS: f64 = 30.0;
/// (FIX-253 review) A `session.release` is re-sent after this lease until the supervisor
/// acknowledges it; while one is in flight the Stop request waits.
const RELEASE_LEASE_SECS: f64 = 30.0;

/// Side effects the caller performs after the transaction commits.
#[derive(Default)]
pub struct After {
    /// `(conversation, turn)` whose buffered deltas must be flushed.
    pub flush: Vec<(Uuid, Uuid)>,
    /// (P5-MEMORY-1, C-1169) The memories a delivered turn's recall included, per conversation:
    /// recorded as used once the delivery is committed.
    pub memory_uses: Vec<(Vec<Uuid>, Uuid)>,
}

fn item(sandbox_id: Uuid, boot_id: Uuid, body: WorkItemBody) -> WorkItem {
    WorkItem {
        item_id: Uuid::now_v7(),
        sandbox_id,
        boot_id,
        trace_context: None,
        body,
    }
}

/// (FIX-146, C-732 (3)) Work items that concern a turn carry that turn's `trace_context`, read
/// from the database (never from the sandbox), so the runner's spans are children of the turn.
async fn attach_trace_contexts(
    tx: &mut PgConnection,
    items: &mut [WorkItem],
) -> Result<(), ApiError> {
    let turn_of = |b: &WorkItemBody| match b {
        WorkItemBody::TurnDeliver(d) => Some(d.turn_id),
        WorkItemBody::TurnMessage(m) => Some(m.turn_id),
        WorkItemBody::TurnSendNow(r) | WorkItemBody::TurnAbort(r) => Some(r.turn_id),
        WorkItemBody::TurnNotice(n) => Some(n.turn_id),
        _ => None,
    };
    let ids: Vec<Uuid> = items.iter().filter_map(|i| turn_of(&i.body)).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let rows = turns::trace_contexts(&mut *tx, &ids).await?;
    for i in items.iter_mut() {
        if let Some(t) = turn_of(&i.body) {
            i.trace_context = rows.get(&t).cloned();
        }
    }
    Ok(())
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

/// (D-372) Warms the key-listing cache for the agents with queued hosted turns, outside any transaction.
/// Never fails the poll: an agent whose listing cannot be read resolves without it.
pub async fn prewarm_listings(s: &AppState) {
    if let Err(e) = model::prewarm_queued(s, NO_KEY_PAGES, ARM_LIMIT).await {
        tracing::warn!(error = %e.code(), "model listing prewarm failed");
    }
}

/// `no_model_key` before any sandbox start: queued hosted turns of agents without a usable key.
pub async fn sweep_no_model_key(
    s: &AppState,
    tx: &mut PgConnection,
    after: &mut After,
) -> Result<(), ApiError> {
    // (FIX-115) Walk the agents with queued turns page by page (bounded), not just the sixteen
    // oldest turns: a keyless agent behind turns that wait for capacity is still found.
    let mut cursor = None;
    let mut agents_seen: Vec<Uuid> = Vec::new();
    for _ in 0..NO_KEY_PAGES {
        let page = hosted::queued_hosted_agents(tx, cursor, ARM_LIMIT).await?;
        let Some(last) = page.last().copied() else {
            break;
        };
        cursor = Some((last.1, last.0));
        agents_seen.extend(page.iter().map(|p| p.0));
        if (page.len() as i64) < ARM_LIMIT {
            break;
        }
    }
    for agent in agents_seen {
        let Some(a) = agents::get(&mut *tx, agent).await? else {
            continue;
        };
        let harness = a
            .harness
            .clone()
            .unwrap_or_else(|| s.ops().hosted.default_harness.clone());
        // (P4-HAR, D-122) A harness no live runner replica offers fails the turn before any
        // sandbox start. With no live replica at all the turn waits, as it always did.
        let (any_live, offered) = aurora_db::repo::runners::harness_availability(
            &mut *tx,
            &harness,
            aurora_core::limits::REPLICA_ONLINE_THRESHOLD.as_secs_f64(),
        )
        .await?;
        let failure = if any_live && !offered {
            Some((
                "harness_unavailable",
                format!(
                    "No runner offers the `{harness}` harness. Enable the sandbox image or runner that contains it, or choose another harness for this agent."
                ),
            ))
        } else {
            // Only the failure is read here, before the turn's computer is known: the path that
            // reaches the most keys, so an agent whose key needs translation is not failed before its
            // computer starts (C-1214). The turn's own selection judges the computer it gets.
            let path = model::TurnPath::Router { translates: true };
            model::select(s, tx, agent, a.org_id, a.workspace_id, &harness, path)
                .await?
                .failure()
        };
        if let Some((code, message)) = failure {
            // Every queued turn of the agent ends with the reason (the verdict is per agent).
            for (turn, conversation) in hosted::queued_turns_of_agent(tx, agent).await? {
                peers::lock_with_task_origins(tx, conversation).await?;
                if lifecycle::fail(tx, turn, conversation, code, &message)
                    .await?
                    .is_some()
                {
                    after.flush.push((conversation, turn));
                }
            }
        }
    }
    Ok(())
}

/// Arms 4-8 for one poll.
pub async fn arms(
    s: &AppState,
    tx: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    items: &mut Vec<WorkItem>,
    after: &mut After,
) -> Result<(), ApiError> {
    // (phase 2, RFE-006) Turns of effectively frozen agents end before anything is dispatched.
    crate::domains::freeze::service::sweep_frozen_turns(tx, &mut after.flush).await?;
    arm4_signals(tx, runner, replica, items).await?;
    arm4b_purges(tx, runner, replica, items).await?;
    arm5_home_sync(s, tx, runner, replica, items).await?;
    arm6_dispatch(s, tx, runner, replica, items, after).await?;
    arm7_steer(tx, runner, replica, items).await?;
    arm8_stale(s, tx, runner, replica, items, after).await?;
    attach_trace_contexts(tx, items).await?;
    Ok(())
}

async fn arm4_signals(
    tx: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    items: &mut Vec<WorkItem>,
) -> Result<(), ApiError> {
    for t in hosted::claim_aborts(tx, runner, replica, ABORT_LEASE_SECS, ARM_LIMIT).await? {
        items.push(item(
            t.sandbox_id,
            t.boot_id,
            WorkItemBody::TurnAbort(TurnRef { turn_id: t.turn_id }),
        ));
    }
    for t in hosted::claim_send_nows(tx, runner, replica, ARM_LIMIT).await? {
        items.push(item(
            t.sandbox_id,
            t.boot_id,
            WorkItemBody::TurnSendNow(TurnRef { turn_id: t.turn_id }),
        ));
    }
    // (FIX-253, D-490) Stop of the **Background activity** of a finished turn: release the
    // conversation's idle harness session; the child's background work dies with it. Re-sent
    // each lease until the supervisor acknowledges the release (FIX-253 review).
    for t in
        hosted::claim_background_stops(tx, runner, replica, RELEASE_LEASE_SECS, ARM_LIMIT).await?
    {
        items.push(item(
            t.sandbox_id,
            t.boot_id,
            WorkItemBody::SessionRelease(aurora_protocol::runner::SessionRelease {
                conversation_id: t.conversation_id,
            }),
        ));
    }
    Ok(())
}

/// (RFE-010) Live `session.purge` for deleted conversations; re-sent each lease until the
/// supervisor reports `session.purged`. Sandboxes that are not running get it with the home sync
/// at their next boot.
async fn arm4b_purges(
    tx: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    items: &mut Vec<WorkItem>,
) -> Result<(), ApiError> {
    for p in
        aurora_db::repo::lifecycle::claim_live(tx, runner, replica, PURGE_LEASE_SECS, ARM_LIMIT)
            .await?
    {
        let Some(conversation_id) = p.conversation_id else {
            continue;
        };
        items.push(item(
            p.sandbox_id,
            p.boot_id,
            WorkItemBody::SessionPurge(aurora_protocol::runner::SessionPurge {
                conversation_id,
                session_ref: p.session_ref,
                harness: p.harness,
            }),
        ));
    }
    Ok(())
}

async fn arm5_home_sync(
    s: &AppState,
    tx: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    items: &mut Vec<WorkItem>,
) -> Result<(), ApiError> {
    for c in hosted::claim_home_syncs(tx, runner, replica, SYNC_LEASE_SECS, 4).await? {
        for part in home::render(s, tx, &c).await? {
            items.push(item(c.sandbox_id, c.boot_id, WorkItemBody::HomeSync(part)));
        }
    }
    // (P4-PRV-1, D-145) On-demand starts: after the sync is applied (arm 5 claims only
    // `applied < desired`), a waiting request starts the share's app — an active share with a
    // start command, port not listening, not frozen, at most `PREVIEW_START_ATTEMPTS` per window.
    // The runner resolves the share to a port from the `previews` part it just forwarded.
    for d in aurora_db::repo::preview_shares::claim_start_demands(
        tx,
        runner,
        replica,
        secs(limits::PREVIEW_WAKE_WAIT),
        ARM_LIMIT,
    )
    .await?
    {
        if !aurora_db::repo::preview_shares::record_start_attempt(
            tx,
            d.share_id,
            aurora_db::repo::preview_shares::START_WINDOW_SECS,
            limits::PREVIEW_START_ATTEMPTS,
        )
        .await?
        {
            continue;
        }
        aurora_db::repo::preview_shares::stamp_start_requested(tx, d.agent_id).await?;
        items.push(item(
            d.sandbox_id,
            d.boot_id,
            WorkItemBody::PreviewStart(aurora_protocol::runner::PreviewStart {
                share_id: d.share_id,
            }),
        ));
    }
    Ok(())
}

async fn arm6_dispatch(
    s: &AppState,
    tx: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    items: &mut Vec<WorkItem>,
    after: &mut After,
) -> Result<(), ApiError> {
    let ttl = s.ops().hosted.turn_ceiling_secs as f64 + secs(limits::CONTEXT_CREDENTIAL_GRACE);
    for cand in hosted::dispatch_candidates(tx, runner, replica, ARM_LIMIT).await? {
        if !hosted::try_lock_sandbox(tx, cand.sandbox_id).await? {
            // Nothing may announce that the row is free again: this poll looks once more at once.
            crate::domains::conversations::service::notify_work(tx).await?;
            continue;
        }
        peers::lock_with_task_origins(tx, cand.conversation_id).await?;
        let Some(turn) = turns::get(&mut *tx, cand.turn_id)
            .await?
            .filter(|t| t.status == "queued" && t.role == "turn")
        else {
            continue;
        };
        let Some(agent) = agents::get(&mut *tx, cand.agent_id).await? else {
            continue;
        };
        let harness = agent
            .harness
            .clone()
            .unwrap_or_else(|| s.ops().hosted.default_harness.clone());
        // (P6-MIX-1, D-528(d)) A boot that reports the router gets every request routed.
        let path = model::TurnPath::of_boot(tx, agent.id).await?;
        let sel = model::select(
            s,
            tx,
            agent.id,
            agent.org_id,
            agent.workspace_id,
            &harness,
            path,
        )
        .await?;
        if let Some((code, message)) = sel.failure() {
            if lifecycle::fail(tx, turn.id, turn.conversation_id, code, &message)
                .await?
                .is_some()
            {
                after.flush.push((turn.conversation_id, turn.id));
            }
            continue;
        }
        let model::Selection::Chosen {
            choice,
            mut notices,
            stored_roles,
            key_id,
        } = sel
        else {
            continue;
        };
        if !hosted::mark_dispatched(tx, turn.id, cand.boot_id).await? {
            continue;
        }
        // (P5-MODELS-2, D-304) What the turn may legitimately have used: the trust rule at turn end reads it.
        hosted::set_model_basis(tx, turn.id, &model::basis_of(&choice, key_id)).await?;
        // (P5-MODELS-1, `08 §Model roles` drop rule) Roles that are no longer usable are cleared once, with
        // the notice below; they are never re-pointed.
        if let Some(rest) = &stored_roles {
            hosted::set_model_roles(tx, agent.id, rest.as_ref()).await?;
        }
        let tok = token::generate(TokenPrefix::Context);
        let revoked = hosted::mint_turn_credential(
            tx,
            agent.id,
            turn.conversation_id,
            turn.id,
            &token::hash(tok.expose()),
            &token::display_prefix(tok.expose()),
            ttl,
            // RFE-005: only a person-authored turn carries a speaker.
            turn.speaker_user_id
                .filter(|_| turn.speaker_kind == "person"),
        )
        .await?;
        for id in revoked {
            credentials::notify_gateway_invalidate(&mut *tx, "credential", id).await?;
        }
        for n in &notices {
            conv::append_event(
                tx,
                turn.conversation_id,
                Some(turn.id),
                "notice",
                &json!({"code": "model_override_dropped", "text": n}),
            )
            .await?;
        }
        let (resume_ref, epoch) = hosted::session_of(tx, turn.conversation_id).await?;
        let mems = hosted::memories(tx, agent.id).await?;
        let recalled = crate::domains::memory::recall_snippets(tx, agent.id, &turn.text).await?;
        if !recalled.memories.is_empty() {
            after
                .memory_uses
                .push((recalled.memories, turn.conversation_id));
        }
        let snippets = recalled.snippets;
        // (FIX-368) Files that came with a peer task's report go to the next turn delivered here.
        let from_peers =
            aurora_db::repo::turns::bind_peer_files(tx, turn.conversation_id, turn.id).await?;
        notices.extend(crate::domains::attachments::peer::delivery_notice(
            &from_peers,
        ));
        // (P6-LIM-8, C-1277 (7)) The first turn delivered in a conversation after the agent's
        // files were removed says so once.
        if let Some(removed) =
            aurora_db::repo::home_retention::take_removal_notice(tx, turn.conversation_id).await?
        {
            notices.push(removed.line());
        }
        let attachments: Vec<AttachmentRef> = hosted::turn_attachments(tx, turn.id)
            .await?
            .into_iter()
            .map(attachment_ref)
            .collect();
        // C-725/C-726: the quote block and the files-only line are built here, never stored.
        let delivered_text = crate::domains::conversations::reply::delivered_text_of(
            tx,
            turn.conversation_id,
            turn.agent_id,
            &turn.text,
            turn.reply_to_seq,
            attachments.len(),
        )
        .await?;
        // (P5-PERSON, C-1053) The turn context block goes in front, built here, never stored.
        let delivered_text = match crate::domains::people::turn_context::build(
            tx,
            &turn,
            &agent,
            chrono::Utc::now(),
        )
        .await?
        {
            Some(block) => crate::domains::people::turn_context::in_front(&block, &delivered_text),
            None => delivered_text,
        };
        items.push(item(
            cand.sandbox_id,
            cand.boot_id,
            WorkItemBody::TurnDeliver(Box::new(TurnDeliver {
                conversation_id: turn.conversation_id,
                turn_id: turn.id,
                session: SessionInfo {
                    resume_ref,
                    epoch: u64::try_from(epoch).unwrap_or(0),
                },
                model: choice,
                context_credential: aurora_protocol::common::SecretString::new(
                    tok.expose().as_str(),
                ),
                input: TurnInput {
                    text: delivered_text,
                    speaker_label: turn.speaker_label.clone(),
                    door: door_name(&turn.door),
                    recall: Recall {
                        index: home::memory_index(&mems),
                        snippets,
                    },
                    notices: std::mem::take(&mut notices),
                },
                attachments,
                gate: crate::domains::schedules::fire::gate_for_turn(tx, turn.id).await?,
            })),
        ));
    }
    Ok(())
}

fn attachment_ref(a: hosted::AttachmentMeta) -> AttachmentRef {
    AttachmentRef {
        attachment_id: a.id,
        filename: a.filename,
        size: u64::try_from(a.size_bytes).unwrap_or(0),
    }
}

async fn arm7_steer(
    tx: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    items: &mut Vec<WorkItem>,
) -> Result<(), ApiError> {
    for c in hosted::steer_candidates(tx, runner, replica, ARM_LIMIT).await? {
        convs::lock(tx, c.conversation_id).await?;
        // (FIX-225, C-1153) The claim re-checks, under the conversation lock every edit, cancel and
        // steer also takes, that the follow-up is still waiting and was asked for; and it returns the
        // row as it is now, so what the agent receives is what is stored (an edit that committed
        // after the candidate was read is delivered, never the stale text).
        let Some(f) = turns::claim_steer(tx, c.followup_id).await? else {
            continue;
        };
        let agent_id = turns::get(&mut *tx, c.turn_id)
            .await?
            .map(|t| t.agent_id)
            .ok_or_else(|| ApiError::internal("Turn vanished."))?;
        // The message's files go to the running turn with its text: the runner may only fetch
        // the files of a turn in flight.
        let attachments: Vec<AttachmentRef> = turns::hand_followup_files(tx, f.id, c.turn_id)
            .await?
            .into_iter()
            .map(attachment_ref)
            .collect();
        let text = crate::domains::conversations::reply::delivered_text_of(
            tx,
            c.conversation_id,
            agent_id,
            &f.text,
            f.reply_to_seq,
            attachments.len(),
        )
        .await?;
        // (C-1236) A message from a platform says where it was written: it may be another line
        // or another discussion than the one the running turn is about.
        let text = match crate::domains::people::turn_context::followup_block(tx, &f).await? {
            Some(block) => crate::domains::people::turn_context::in_front(&block, &text),
            None => text,
        };
        items.push(item(
            c.sandbox_id,
            c.boot_id,
            WorkItemBody::TurnMessage(TurnMessage {
                turn_id: c.turn_id,
                followup_id: c.followup_id,
                text,
                speaker_label: c.speaker_label,
                attachments,
            }),
        ));
    }
    Ok(())
}

/// Whether this poll can take the computer row the end of `turn` writes, before the
/// conversation's lock. It never waits; `false` leaves the turn for a later poll.
async fn may_end(tx: &mut PgConnection, turn: Uuid) -> Result<bool, ApiError> {
    Ok(!hosted::try_lock_sandboxes_of_turns(tx, &[turn])
        .await?
        .is_empty())
}

async fn arm8_stale(
    s: &AppState,
    tx: &mut PgConnection,
    runner: Uuid,
    replica: Uuid,
    items: &mut Vec<WorkItem>,
    after: &mut After,
) -> Result<(), ApiError> {
    let h = &s.ops().hosted;
    let abort = |items: &mut Vec<WorkItem>, t: &hosted::StaleTurn| {
        if let (true, Some(sb), Some(b)) = (t.channel_here, t.sandbox_id, t.boot_id) {
            items.push(item(
                sb,
                b,
                WorkItemBody::TurnAbort(TurnRef { turn_id: t.turn_id }),
            ));
        }
    };

    // Never started: revive once, then fail.
    for t in hosted::stale_turns(
        tx,
        runner,
        replica,
        Stale::NeverStarted,
        secs(limits::STALE_DISPATCH),
        ARM_LIMIT,
    )
    .await?
    {
        if !may_end(tx, t.turn_id).await? {
            continue;
        }
        peers::lock_with_task_origins(tx, t.conversation_id).await?;
        if hosted::revive(tx, t.turn_id).await? {
            conv::notify_work(tx).await?;
            continue;
        }
        let (code, msg) = if t.sandbox_dead {
            (
                "agent_restarted",
                "The agent's computer restarted before the turn began.",
            )
        } else {
            (
                "never_started",
                "The agent did not start working on this message.",
            )
        };
        if lifecycle::fail(tx, t.turn_id, t.conversation_id, code, msg)
            .await?
            .is_some()
        {
            after.flush.push((t.conversation_id, t.turn_id));
            abort(items, &t);
        }
    }
    // Stalled.
    for t in hosted::stale_turns(
        tx,
        runner,
        replica,
        Stale::Stalled,
        h.turn_stall_secs as f64,
        ARM_LIMIT,
    )
    .await?
    {
        if !may_end(tx, t.turn_id).await? {
            continue;
        }
        peers::lock_with_task_origins(tx, t.conversation_id).await?;
        if lifecycle::fail(
            tx,
            t.turn_id,
            t.conversation_id,
            "turn_stalled",
            "The turn made no progress and was stopped.",
        )
        .await?
        .is_some()
        {
            after.flush.push((t.conversation_id, t.turn_id));
            abort(items, &t);
        }
    }
    // Ceiling: abort + time_limit.
    for t in hosted::stale_turns(
        tx,
        runner,
        replica,
        Stale::Ceiling,
        h.turn_ceiling_secs as f64,
        ARM_LIMIT,
    )
    .await?
    {
        if !may_end(tx, t.turn_id).await? {
            continue;
        }
        peers::lock_with_task_origins(tx, t.conversation_id).await?;
        if lifecycle::fail(
            tx,
            t.turn_id,
            t.conversation_id,
            "time_limit",
            "The turn reached its time limit.",
        )
        .await?
        .is_some()
        {
            after.flush.push((t.conversation_id, t.turn_id));
            abort(items, &t);
        }
    }
    // Ceiling warning, once.
    let warn_at = h
        .turn_ceiling_secs
        .saturating_sub(limits::TURN_CEILING_WARNING.as_secs());
    for t in hosted::stale_turns(
        tx,
        runner,
        replica,
        Stale::CeilingWarn,
        warn_at as f64,
        ARM_LIMIT,
    )
    .await?
    {
        convs::lock(tx, t.conversation_id).await?;
        if !hosted::mark_ceiling_warned(tx, t.turn_id).await? {
            continue;
        }
        let text = "This turn is approaching its time limit. Wrap up and report what you have.";
        conv::append_event(
            tx,
            t.conversation_id,
            Some(t.turn_id),
            "notice",
            &json!({"code": "turn_ceiling_warning", "text": text}),
        )
        .await?;
        if let (true, Some(sb), Some(b)) = (t.channel_here, t.sandbox_id, t.boot_id) {
            items.push(item(
                sb,
                b,
                WorkItemBody::TurnNotice(TurnNotice {
                    turn_id: t.turn_id,
                    text: text.to_owned(),
                }),
            ));
        }
    }
    Ok(())
}
