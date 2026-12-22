//! The mirror (docs/13 §5.2): what a finished turn posts back to the platform. Runs on the
//! turn-finished lifecycle hook, inside the finishing transaction, behind a savepoint so a
//! mirror problem can never fail or roll back the turn's own completion.
//!
//! * a turn with door `thread` posts its durable answer text once, complete (`dedupe_key`
//!   `answer:<turn_id>`, further chunks `answer:<turn_id>:<n>`) to that link, then `send_file`
//!   files, then the receipt is removed;
//! * doorless turns (schedule, webhook, watch, peer, system) go to the conversation's most
//!   recently used thread link; web and API turns are never mirrored;
//! * a failed turn posts a short failure line with a dashboard link;
//! * a shared bot starts its first post in a thread, and every proactive post, with
//!   "Agent · via Bot".
//!
//! The answer is the agent's own message body: it goes out through `Content::agent_markdown`
//! (D-226/D-227): its Markdown is kept byte for byte except the four security exceptions (no
//! inline images, link-scheme allowlist, raw HTML allowlist, typed neutral tokens inert), and a
//! standalone `@here` is the only broadcast. Long answers are split at Markdown block
//! boundaries (`sanitize::markdown_chunks`). Everything else the mirror posts (failure lines,
//! attribution, file names) is platform voice.

use super::failure_line;
use super::inbox::send::{self, Ctx};
use aurora_channels::Content;
use aurora_core::{ApiError, sanitize};
use aurora_db::repo::turns::TurnRow;
use aurora_db::repo::{
    agents, attachments, channel_integrations as integrations, channel_ops, connectors,
    thread_links, transcript,
};
use aurora_protocol::connector::{OutFile, Sender, Target};
use serde_json::Value;
use sqlx::{Connection, PgConnection};
use std::sync::OnceLock;

/// Raw characters per chunk. `markdown_safe` and the connector's conversions (footnote notes,
/// alert prefixes, HTML → Markdown, a reopened fence) can lengthen a piece a little, so a chunk
/// is also capped at half the integration's `message_max_chars`: that margin, not a measured
/// length, keeps the converted post under the platform limit.
const CHUNK_MAX: usize = 3_500;

static EXTERNAL_URL: OnceLock<String> = OnceLock::new();

/// The dashboard origin used in links (the lifecycle hook has no `AppState`); set once at
/// startup and by the first inbox event. Unset, links are origin-relative.
pub fn init(external_url: &str) {
    let _ = EXTERNAL_URL.set(external_url.to_owned());
}

fn external_url() -> &'static str {
    EXTERNAL_URL.get().map_or("", String::as_str)
}

/// Hook from `hosted::lifecycle::finish`.
pub async fn on_turn_finished(conn: &mut PgConnection, t: &TurnRow) -> Result<(), ApiError> {
    let external_url = external_url();
    if t.role != "turn" || !matches!(t.status.as_str(), "done" | "failed" | "aborted") {
        return Ok(());
    }
    let door = t.door.get("kind").and_then(Value::as_str).unwrap_or("");
    if !is_mirrored_door(door) {
        return Ok(());
    }
    let mut sp = conn.begin().await.map_err(aurora_db::DbError::from)?;
    match mirror(&mut sp, external_url, t, door).await {
        Ok(()) => sp.commit().await.map_err(aurora_db::DbError::from)?,
        Err(e) => {
            tracing::warn!(turn = %t.id, error = %e.message(), "mirror failed; turn completion kept");
            sp.rollback().await.map_err(aurora_db::DbError::from)?;
        }
    }
    // (P4-NARR, D-286) The turn's narration card is collapsed whatever became of the answer.
    let mut sp = conn.begin().await.map_err(aurora_db::DbError::from)?;
    match super::narration::finish(&mut sp, t).await {
        Ok(()) => sp.commit().await.map_err(aurora_db::DbError::from)?,
        Err(e) => {
            tracing::warn!(turn = %t.id, error = %e.message(), "narration collapse failed; turn completion kept");
            sp.rollback().await.map_err(aurora_db::DbError::from)?;
        }
    }
    Ok(())
}

/// Dashboard and API turns are never mirrored; every other kind of door may be.
fn is_mirrored_door(door: &str) -> bool {
    !matches!(door, "web" | "api")
}

/// Where a turn's text is posted on a platform.
pub(crate) struct Destination {
    pub(crate) link: thread_links::ThreadLinkRow,
    integration: integrations::IntegrationRow,
    sender: Sender,
}

/// (D-557) Whether what turn `t` writes is posted on a platform, and where: the one condition
/// the mirror posts by and the turn context tells the agent by, so no kind of turn can be
/// posted without being told. A space closed to the agent can still hold the post back (13
/// §5.15), and a schedule run that does not finish `done` posts nothing into its origin thread.
pub(crate) async fn destination(
    conn: &mut PgConnection,
    t: &TurnRow,
) -> Result<Option<Destination>, aurora_db::DbError> {
    let door = t.door.get("kind").and_then(Value::as_str).unwrap_or("");
    if !is_mirrored_door(door) {
        return Ok(None);
    }
    let Some(link) = link_of(conn, t, door != "thread").await? else {
        return Ok(None);
    };
    let Some(integration) = integrations::get(&mut *conn, link.integration_id).await? else {
        return Ok(None);
    };
    if integration.status != "active" {
        return Ok(None);
    }
    let Ok(sender) = serde_json::from_value::<Sender>(link.sender.clone()) else {
        return Ok(None);
    };
    Ok(Some(Destination {
        link,
        integration,
        sender,
    }))
}

async fn mirror(
    conn: &mut PgConnection,
    external_url: &str,
    t: &TurnRow,
    door: &str,
) -> Result<(), ApiError> {
    let proactive = door != "thread";
    let Some(Destination {
        link,
        integration: integ,
        sender,
    }) = destination(conn, t).await?
    else {
        return Ok(());
    };
    let manifest = connectors::get(&mut *conn, &integ.connector_id)
        .await?
        .and_then(|c| crate::domains::connectors::effective_manifest(&c));
    // Everything the mirror posts is the agent's turn speaking.
    let ctx = Ctx::new(integ, manifest).speaking_for(t.agent_id);
    let Some(agent) = agents::get(&mut *conn, t.agent_id).await? else {
        return Ok(());
    };
    let target = send::space_target(&link.space_ref, &link.thread_ref);
    let reply = reply_of(t, &link, proactive);

    // (13 §5.15, §6 invariant 8) What this turn says is posted through this.
    let says = voice(&ctx, &t.door, &link, t.agent_id);

    // The working indicator goes first, so the platform never shows "typing" under the answer.
    clear_working(conn, t.id).await?;

    // (FIX-192) A schedule run reports into its origin's thread only with its answer: a failed
    // or aborted run leaves the thread the `schedule_run` notice alone.
    if door == "schedule" && t.status != "done" && link.conversation_id != t.conversation_id {
        return Ok(());
    }

    // (FIX-158, D-319) The receipt stays until this thread link gets the answer or the failure
    // line; aborted turns only clear their own.
    let own = t.source_event_id.as_deref().filter(|_| !proactive);
    let mut posted = false;
    if t.status != "aborted" {
        let shared = matches!(sender, Sender::Shared(_));
        let first =
            proactive || thread_links::finished_turns_via(&mut *conn, link.id, t.id).await? == 0;
        // FIX-128 (docs/13 §5.2): no "Agent · via Bot" line in a 1:1 DM with the bot, where one
        // agent answers and the line only repeats what the conversation already says.
        let attribution = (shared && first && link.kind != "direct").then(|| {
            format!(
                "{} · via {}",
                sanitize::label(&agent.name),
                sanitize::label(&ctx.shared_display_name())
            )
        });
        if t.status == "failed" {
            let agent_url = super::cards::workspace_page_url_for(
                &mut *conn,
                external_url,
                agent.workspace_id,
                &format!("agents/{}", agent.handle),
            )
            .await?;
            let keys_url = super::cards::workspace_page_url_for(
                &mut *conn,
                external_url,
                agent.workspace_id,
                "apps?tab=accounts&kind=ai-key",
            )
            .await?;
            let key_class =
                crate::domains::conversations::service::ai_key_class(&mut *conn, t.id).await?;
            // (SEC-212) The provider's words and the keys link are for a direct message with a
            // person who can use the workspace now: a reach grant alone shows neither in the
            // dashboard. A person not known is not one.
            let direct = link.kind == "direct";
            let member = match direct {
                true => match aurora_db::repo::conversations::get(&mut *conn, link.conversation_id)
                    .await?
                    .and_then(|c| c.direct_user_id)
                {
                    Some(u) => aurora_db::authz::can_use(&mut *conn, u, agent.workspace_id).await?,
                    None => false,
                },
                false => false,
            };
            let mut text = failure_line::text(&failure_line::Failure {
                code: t.error_code.as_deref().unwrap_or("error"),
                message: t.error_message.as_deref(),
                agent: &sanitize::markdown_inert(&agent.name, 80),
                // Someone who cannot use the workspace cannot replace its key either.
                key_class: key_class.filter(|_| member || !direct),
                direct: member,
                keys_url: &keys_url,
                agent_url: &agent_url,
            });
            // One paragraph: a connector may show a system line as a single styled line.
            if attribution.is_some() {
                text = format!(
                    "{} · via {}: {text}",
                    sanitize::markdown_inert(&agent.name, 80),
                    sanitize::markdown_inert(&ctx.shared_display_name(), 80)
                );
            }
            first_post(
                conn,
                &says,
                t.id,
                own,
                send::Post {
                    sender: sender.clone(),
                    target: target.clone(),
                    content: Content::notice(&text),
                    files: Vec::new(),
                    ephemeral_to: None,
                    dedupe: format!("answer:{}", t.id),
                    reply: reply.clone(),
                    receipt: false,
                },
            )
            .await?;
            posted = true;
        } else {
            posted = post_answer(
                conn,
                &says,
                t,
                &sender,
                &target,
                attribution.as_deref(),
                external_url,
                reply.as_ref(),
                own,
            )
            .await?;
        }
    }
    if posted {
        let reason = if t.status == "failed" {
            "failed"
        } else {
            "answer_posted"
        };
        if let Some(event_id) = own {
            clear_receipt(conn, &ctx, &sender, event_id, Some(t.id), reason).await?;
        }
        // Receipts of earlier messages of this thread whose own turn ended silent while work was
        // pending (a watch, an approval) are answered by this post too.
        for r in channel_ops::open_receipts(&mut *conn, Some(link.id), None, 50).await? {
            clear_receipt(conn, &ctx, &sender, &r.event_id, Some(t.id), reason).await?;
        }
    } else if let Some(event_id) = own {
        if t.status == "aborted" {
            clear_receipt(conn, &ctx, &sender, event_id, Some(t.id), "aborted").await?;
        } else if channel_ops::follow_on_pending(&mut *conn, t.conversation_id, Some(t.id)).await? {
            tracing::info!(
                target: "aurora_api::channels::receipt",
                event_id,
                turn_id = %t.id,
                integration_id = %ctx.id(),
                reason = "follow_on_pending",
                "receipt kept open"
            );
        } else {
            clear_receipt(conn, &ctx, &sender, event_id, Some(t.id), "no_followon").await?;
        }
    }
    thread_links::bump_revision(&mut *conn, link.id).await?;
    Ok(())
}

/// (13 §6 invariant 8) Whether the turn behind `door` was **accepted** through `link`: its own
/// `thread` door names it. Only the inbox writes that door, after it found the space open, so
/// such a turn finishes there whatever the rules say now. No other turn has such a thread,
/// whichever thread its conversation used last.
pub(crate) fn accepted_door(door: &Value, link: &thread_links::ThreadLinkRow) -> bool {
    door.get("kind").and_then(Value::as_str) == Some("thread")
        && door
            .get("thread_link_id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<uuid::Uuid>().ok())
            == Some(link.id)
}

/// What the turn behind `door` posts into `link` through (13 §5.15 *Where it applies*). A turn
/// accepted through the link finishes there ([`accepted_door`]); a direct message is never
/// closed. Anything else posts only while the space is open for the agent: its posts are held
/// until that has been asked.
fn voice(ctx: &Ctx, door: &Value, link: &thread_links::ThreadLinkRow, agent: uuid::Uuid) -> Ctx {
    if link.kind == "direct" || accepted_door(door, link) {
        ctx.clone()
    } else {
        ctx.clone().asking_first(agent)
    }
}

/// (C-1181) What a turn's answer, failure line and attachments reply to: the message that
/// started the turn **in this thread link**, from the turn's door (never from text). A doorless
/// turn's post replies to nothing. In a group thread the speaker's handle goes with it, for a
/// platform that cannot reply inside a discussion.
fn reply_of(
    t: &TurnRow,
    link: &thread_links::ThreadLinkRow,
    proactive: bool,
) -> Option<send::ReplyTo> {
    if proactive {
        return None;
    }
    reply_to_door(&t.door, &link.kind)
}

/// What a post of the turn behind `door` replies to, in a thread link of `kind`.
pub(super) fn reply_to_door(door: &Value, kind: &str) -> Option<send::ReplyTo> {
    let text = |k: &str| {
        door.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Some(send::ReplyTo {
        message_ref: text("ref")?,
        speaker_handle: text("speaker_handle").filter(|_| kind == "group"),
    })
}

/// (P5-UX-17, C-984) An agent asked for an app in a conversation that is mirrored to a chat
/// platform: in a **direct** conversation one platform line with the link to the journey, nothing
/// in a shared space (D-192). Platform voice only; the agent's reason is not posted. Behind a
/// savepoint: a mirror problem never fails the tool call. Idempotent per request.
pub async fn post_access_request(
    conn: &mut PgConnection,
    conversation_id: uuid::Uuid,
    request_id: uuid::Uuid,
    agent_name: &str,
    app_name: &str,
    link: &str,
) {
    let mut sp = match conn.begin().await {
        Ok(sp) => sp,
        Err(e) => {
            tracing::warn!(error = %e, "access-request line: no savepoint");
            return;
        }
    };
    match access_request_line(
        &mut sp,
        conversation_id,
        request_id,
        agent_name,
        app_name,
        link,
    )
    .await
    {
        Ok(()) => {
            if let Err(e) = sp.commit().await {
                tracing::warn!(error = %e, "access-request line: commit failed");
            }
        }
        Err(e) => {
            tracing::warn!(error = %e.message(), "access-request line failed; request kept");
            let _ = sp.rollback().await;
        }
    }
}

async fn access_request_line(
    conn: &mut PgConnection,
    conversation_id: uuid::Uuid,
    request_id: uuid::Uuid,
    agent_name: &str,
    app_name: &str,
    link: &str,
) -> Result<(), ApiError> {
    let Some(tl) = thread_links::latest_for_conversation(&mut *conn, conversation_id).await? else {
        return Ok(());
    };
    if tl.kind != "direct" {
        return Ok(());
    }
    let Some(ctx) = ctx_of(conn, tl.integration_id)
        .await?
        .map(|c| c.speaking_for(tl.agent_id))
    else {
        return Ok(());
    };
    let Ok(sender) = serde_json::from_value::<Sender>(tl.sender.clone()) else {
        return Ok(());
    };
    let text = format!(
        "{} needs {} for this. Give access: {link}",
        sanitize::label(agent_name),
        sanitize::label(app_name)
    );
    send::post(
        conn,
        &ctx,
        send::Post {
            sender,
            target: send::space_target(&tl.space_ref, &tl.thread_ref),
            content: Content::platform(&text),
            files: Vec::new(),
            ephemeral_to: None,
            reply: None,
            receipt: false,
            dedupe: format!("access-request:{request_id}"),
        },
    )
    .await?;
    Ok(())
}

/// (FIX-225, D-470, C-1156) A control the person used did not do what it promised (a steer the
/// harness missed, a send-now that found nothing running): one short platform line in the
/// conversation's chat thread, if it has one. Platform voice only, no model text. Behind a
/// savepoint, idempotent per `dedupe`: a mirror problem never fails the report. `door` is the
/// door of the turn the control was about: unless that turn was accepted through the thread,
/// the line is held until the space has been asked about (13 §5.15).
pub async fn post_platform_note(
    conn: &mut PgConnection,
    conversation_id: uuid::Uuid,
    door: &Value,
    dedupe: &str,
    text: &str,
) {
    let mut sp = match conn.begin().await {
        Ok(sp) => sp,
        Err(e) => {
            tracing::warn!(error = %e, "platform note: no savepoint");
            return;
        }
    };
    match platform_note(&mut sp, conversation_id, door, dedupe, text).await {
        Ok(()) => {
            if let Err(e) = sp.commit().await {
                tracing::warn!(error = %e, "platform note: commit failed");
            }
        }
        Err(e) => {
            tracing::warn!(error = %e.message(), "platform note failed; report kept");
            let _ = sp.rollback().await;
        }
    }
}

async fn platform_note(
    conn: &mut PgConnection,
    conversation_id: uuid::Uuid,
    door: &Value,
    dedupe: &str,
    text: &str,
) -> Result<(), ApiError> {
    let Some(tl) = thread_links::latest_for_conversation(&mut *conn, conversation_id).await? else {
        return Ok(());
    };
    let Some(ctx) = ctx_of(conn, tl.integration_id)
        .await?
        .map(|c| voice(&c.speaking_for(tl.agent_id), door, &tl, tl.agent_id))
    else {
        return Ok(());
    };
    let Ok(sender) = serde_json::from_value::<Sender>(tl.sender.clone()) else {
        return Ok(());
    };
    send::post(
        conn,
        &ctx,
        send::Post {
            sender,
            target: send::space_target(&tl.space_ref, &tl.thread_ref),
            content: Content::notice(text),
            files: Vec::new(),
            ephemeral_to: None,
            reply: None,
            receipt: false,
            dedupe: dedupe.to_owned(),
        },
    )
    .await?;
    Ok(())
}

/// Hook from the supervisor's `turn.started` report (FIX-158 Part C, D-319): a running turn of a
/// chat thread shows the platform's working status ("is typing…" where the platform has it) until the turn
/// finishes. Only on integrations that declare `native_status`; web and API turns have none.
pub async fn on_turn_started(conn: &mut PgConnection, t: &TurnRow) -> Result<(), ApiError> {
    if t.role != "turn" {
        return Ok(());
    }
    let door = t.door.get("kind").and_then(Value::as_str).unwrap_or("");
    if !is_mirrored_door(door) {
        return Ok(());
    }
    let mut sp = conn.begin().await.map_err(aurora_db::DbError::from)?;
    match set_working(&mut sp, t, door != "thread").await {
        Ok(()) => sp.commit().await.map_err(aurora_db::DbError::from)?,
        Err(e) => {
            tracing::warn!(turn = %t.id, error = %e.message(), "working status failed; turn start kept");
            sp.rollback().await.map_err(aurora_db::DbError::from)?;
        }
    }
    // (P4-NARR) The live narration card, for agents that opted in.
    let mut sp = conn.begin().await.map_err(aurora_db::DbError::from)?;
    match super::narration::start(&mut sp, t).await {
        Ok(()) => sp.commit().await.map_err(aurora_db::DbError::from)?,
        Err(e) => {
            tracing::warn!(turn = %t.id, error = %e.message(), "narration card not posted; turn start kept");
            sp.rollback().await.map_err(aurora_db::DbError::from)?;
        }
    }
    Ok(())
}

/// The thread link a turn's mirror goes to: its own (door `thread`), else the conversation's
/// latest, else (FIX-192, a schedule run, whose own conversation has no link) the latest link
/// of the schedule's origin conversation, where the person asked for it.
pub async fn link_of(
    conn: &mut PgConnection,
    t: &TurnRow,
    proactive: bool,
) -> Result<Option<thread_links::ThreadLinkRow>, aurora_db::DbError> {
    if proactive {
        if let Some(l) =
            thread_links::latest_for_conversation(&mut *conn, t.conversation_id).await?
        {
            return Ok(Some(l));
        }
        return schedule_origin_link(conn, t).await;
    }
    match t
        .door
        .get("thread_link_id")
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
    {
        Some(id) => Ok(thread_links::get(&mut *conn, id).await?),
        None => Ok(None),
    }
}

/// (FIX-192) For a schedule run turn, the latest thread link of the schedule's origin
/// conversation; `None` for any other turn or an origin without a link.
pub async fn schedule_origin_link(
    conn: &mut PgConnection,
    t: &TurnRow,
) -> Result<Option<thread_links::ThreadLinkRow>, aurora_db::DbError> {
    if t.door.get("kind").and_then(Value::as_str) != Some("schedule") {
        return Ok(None);
    }
    let Some(origin) = aurora_db::repo::conversations::get(&mut *conn, t.conversation_id)
        .await?
        .and_then(|c| c.origin_conversation_id)
    else {
        return Ok(None);
    };
    thread_links::latest_for_conversation(&mut *conn, origin).await
}

/// `integration` with its manifest, when active.
pub(super) async fn ctx_of(
    conn: &mut PgConnection,
    integration: uuid::Uuid,
) -> Result<Option<Ctx>, ApiError> {
    let Some(integ) = integrations::get(&mut *conn, integration).await? else {
        return Ok(None);
    };
    if integ.status != "active" {
        return Ok(None);
    }
    let manifest = connectors::get(&mut *conn, &integ.connector_id)
        .await?
        .and_then(|c| crate::domains::connectors::effective_manifest(&c));
    Ok(Some(Ctx::new(integ, manifest)))
}

async fn set_working(
    conn: &mut PgConnection,
    t: &TurnRow,
    proactive: bool,
) -> Result<(), ApiError> {
    let Some(link) = link_of(conn, t, proactive).await? else {
        return Ok(());
    };
    let Some(ctx) = ctx_of(conn, link.integration_id)
        .await?
        .map(|c| c.speaking_for(t.agent_id))
    else {
        return Ok(());
    };
    if !ctx.caps.has(&aurora_channels::Capability::NativeStatus) {
        return Ok(());
    }
    let Ok(sender) = serde_json::from_value::<Sender>(link.sender.clone()) else {
        return Ok(());
    };
    send::status(
        conn,
        &voice(&ctx, &t.door, &link, t.agent_id),
        "status.set",
        &sender,
        &link.space_ref,
        &link.thread_ref,
        format!("working:{}", t.id),
    )
    .await?;
    Ok(())
}

/// `status.clear` for the turn's working indicator, to where it was set.
async fn clear_working(conn: &mut PgConnection, turn: uuid::Uuid) -> Result<(), ApiError> {
    let Some(op) = channel_ops::by_dedupe_key(&mut *conn, &format!("working:{turn}")).await? else {
        return Ok(());
    };
    // Still waiting for the question about its space: it was never shown, and must not be
    // after the clear.
    if op.status == "pending" && op.payload.get(channel_ops::SPACE_CHECK).is_some() {
        channel_ops::drop_pending(&mut *conn, op.id).await?;
        return Ok(());
    }
    // Never sent (its space was closed): there is nothing to take away.
    if op.status == "dropped" {
        return Ok(());
    }
    let Some(integration) = op.integration_id else {
        return Ok(());
    };
    let Some(ctx) = ctx_of(conn, integration).await? else {
        return Ok(());
    };
    let Some(sender) = op
        .payload
        .get("sender")
        .and_then(|s| serde_json::from_value::<Sender>(s.clone()).ok())
    else {
        return Ok(());
    };
    let space = op
        .payload
        .get("space_ref")
        .and_then(Value::as_str)
        .unwrap_or("");
    let thread = op
        .payload
        .get("thread_ref")
        .and_then(Value::as_str)
        .unwrap_or("");
    send::status(
        conn,
        &ctx,
        "status.clear",
        &sender,
        space,
        thread,
        format!("working-clear:{turn}"),
    )
    .await?;
    Ok(())
}

/// The channel-op sweep (FIX-158 Part B): clears open receipts whose conversation has had no
/// active turn and no pending follow-on work for `RECEIPT_ORPHAN_SECS`, so a receipt never
/// sticks. Returns how many were cleared.
pub async fn sweep_orphan_receipts(pool: &sqlx::PgPool) -> Result<usize, ApiError> {
    let secs = aurora_core::limits::RECEIPT_ORPHAN_SECS as f64;
    let mut conn = pool.acquire().await.map_err(aurora_db::DbError::from)?;
    let open = channel_ops::open_receipts(&mut *conn, None, Some(secs), 100).await?;
    let mut cleared = 0;
    for r in open {
        if !channel_ops::conversation_quiet(&mut *conn, r.conversation_id, secs).await?
            || channel_ops::follow_on_pending(&mut *conn, r.conversation_id, None).await?
        {
            continue;
        }
        let mut sp = conn.begin().await.map_err(aurora_db::DbError::from)?;
        let done: Result<(), ApiError> = async {
            let Some(link) = thread_links::get(&mut *sp, r.thread_link_id).await? else {
                return Ok(());
            };
            let Some(ctx) = ctx_of(&mut sp, link.integration_id).await? else {
                return Ok(());
            };
            let Ok(sender) = serde_json::from_value::<Sender>(link.sender.clone()) else {
                return Ok(());
            };
            clear_receipt(&mut sp, &ctx, &sender, &r.event_id, None, "orphan").await
        }
        .await;
        match done {
            Ok(()) => {
                sp.commit().await.map_err(aurora_db::DbError::from)?;
                cleared += 1;
            }
            Err(e) => {
                tracing::warn!(event_id = %r.event_id, error = %e.message(), "orphan receipt not cleared");
                sp.rollback().await.map_err(aurora_db::DbError::from)?;
            }
        }
    }
    Ok(cleared)
}

/// Posts the turn's answer chunks and files; `true` when anything was posted.
#[allow(clippy::too_many_arguments)]
async fn post_answer(
    conn: &mut PgConnection,
    ctx: &Ctx,
    t: &TurnRow,
    sender: &Sender,
    target: &Target,
    attribution: Option<&str>,
    external_url: &str,
    reply: Option<&send::ReplyTo>,
    own: Option<&str>,
) -> Result<bool, ApiError> {
    let texts = transcript::answer_texts(&mut *conn, t.conversation_id, t.id).await?;
    let answer = texts.join("\n\n");
    let chunk_max = CHUNK_MAX.min((ctx.message_max_chars() / 2).max(200));
    let mut posted = false;
    for (n, chunk) in sanitize::markdown_chunks(&answer, chunk_max)
        .into_iter()
        .enumerate()
    {
        posted = true;
        let mut text = Content::agent_markdown(&chunk).text.unwrap_or_default();
        if n == 0
            && let Some(a) = attribution
        {
            text = format!(
                "{}\n\n{text}",
                Content::platform(a).text.unwrap_or_default()
            );
        }
        let post = send::Post {
            sender: sender.clone(),
            target: target.clone(),
            content: Content::parts(Some(text), None),
            files: Vec::new(),
            ephemeral_to: None,
            reply: reply.cloned(),
            receipt: false,
            dedupe: if n == 0 {
                format!("answer:{}", t.id)
            } else {
                format!("answer:{}:{n}", t.id)
            },
        };
        if n == 0 {
            first_post(conn, ctx, t.id, own, post).await?;
        } else {
            send::post(conn, ctx, post).await?;
        }
    }
    // Files from `send_file` follow the answer.
    let files = attachments::out_for_turn(&mut *conn, t.id).await?;
    if files.is_empty() {
        return Ok(posted);
    }
    let (content, out) = if ctx.caps.has(&aurora_channels::Capability::Files) {
        let base = external_url.trim_end_matches('/');
        let list: Vec<OutFile> = files
            .iter()
            .map(|f| OutFile {
                attachment_id: f.id,
                name: sanitize::label(&f.filename),
                download_url: format!("{base}/v1/connector/files/{}", f.id),
            })
            .collect();
        let names: Vec<String> = list.iter().map(|f| f.name.clone()).collect();
        (Content::platform(&names.join(", ")), list)
    } else {
        (
            Content::notice(&format!(
                "{} file(s) were not sent: this platform doesn't support files here.",
                files.len()
            )),
            Vec::new(),
        )
    };
    send::post(
        conn,
        ctx,
        send::Post {
            sender: sender.clone(),
            target: target.clone(),
            content,
            files: out,
            ephemeral_to: None,
            reply: reply.cloned(),
            receipt: false,
            dedupe: format!("answer-files:{}", t.id),
        },
    )
    .await?;
    Ok(true)
}

/// The message a delivered placeholder made. `None` when it made none (C-1282): the connector
/// showed the receipt another way (`shown_as`), or the result names no message.
fn placeholder_message(op: &channel_ops::OpRow) -> Option<&str> {
    let result = op.result.as_ref()?;
    if result.get("shown_as").is_some_and(|v| !v.is_null()) {
        return None;
    }
    result
        .get("message_ref")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
}

/// The first thing a turn says in its thread, the answer's first part or the failure line
/// (C-1181). Where the platform has `edits` and the turn's "Working…" placeholder is posted, the
/// placeholder is edited into it (it keeps what it was created with: where it replies and who
/// may see it) and stops being a receipt. A placeholder that is not posted is left to
/// [`clear_receipt`] and this is an ordinary post.
async fn first_post(
    conn: &mut PgConnection,
    ctx: &Ctx,
    turn: uuid::Uuid,
    own: Option<&str>,
    post: send::Post,
) -> Result<(), ApiError> {
    if let Some(event_id) = own
        && ctx.caps.has(&aurora_channels::Capability::Edits)
        && let Some(op) =
            channel_ops::by_dedupe_key(&mut *conn, &format!("placeholder:{event_id}")).await?
        && op.status == "done"
        && op.integration_id == Some(ctx.id())
        && let Some(message) = placeholder_message(&op)
        && let Some(space) = op
            .payload
            .pointer("/target/space_ref")
            .and_then(Value::as_str)
    {
        // A failed edit must not lose what it carried (a person may delete the comment).
        send::edit_into(
            conn,
            ctx,
            post,
            space,
            message,
            format!("answer-repost:{turn}"),
        )
        .await?;
        let answered = format!("placeholder-answered:{event_id}");
        channel_ops::set_dedupe_key(&mut *conn, op.id, &answered).await?;
        return Ok(());
    }
    send::post(conn, ctx, post).await?;
    Ok(())
}

/// Removes whatever receipt the inbox left: the reaction, the native status, or the
/// "Working…" placeholder (dropped while still queued, deleted once posted). A reaction whose add
/// is still queued is dropped with no remove; one whose add is in flight is removed only after
/// the add finishes (the claim waits). One `info` line per receipt cleared, with its reason.
async fn clear_receipt(
    conn: &mut PgConnection,
    ctx: &Ctx,
    sender: &Sender,
    event_id: &str,
    turn_id: Option<uuid::Uuid>,
    reason: &str,
) -> Result<(), ApiError> {
    let log = |what: &str| {
        tracing::info!(
            target: "aurora_api::channels::receipt",
            event_id,
            turn_id = ?turn_id,
            integration_id = %ctx.id(),
            reason,
            "receipt {what}"
        );
    };
    if let Some(op) = channel_ops::by_dedupe_key(&mut *conn, &format!("receipt:{event_id}")).await?
    {
        let space = op
            .payload
            .get("space_ref")
            .and_then(Value::as_str)
            .unwrap_or("");
        let key = format!("receipt-clear:{event_id}");
        match op.kind.as_str() {
            "reaction.add" if op.status == "pending" => {
                channel_ops::drop_pending(&mut *conn, op.id).await?;
                log("dropped before it was added");
            }
            "reaction.add" if matches!(op.status.as_str(), "claimed" | "done") => {
                let msg = op
                    .payload
                    .get("message_ref")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                send::reaction(conn, ctx, "reaction.remove", sender, space, msg, key).await?;
                log("cleared");
            }
            "status.set" => {
                let thread = op
                    .payload
                    .get("thread_ref")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                send::status(conn, ctx, "status.clear", sender, space, thread, key).await?;
                log("cleared");
            }
            _ => {}
        }
    }
    if let Some(op) =
        channel_ops::by_dedupe_key(&mut *conn, &format!("placeholder:{event_id}")).await?
    {
        match op.status.as_str() {
            "pending" => {
                channel_ops::drop_pending(&mut *conn, op.id).await?;
                log("placeholder dropped before it was posted");
            }
            "done" => {
                let space = op
                    .payload
                    .pointer("/target/space_ref")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(msg) = placeholder_message(&op) {
                    send::delete(
                        conn,
                        ctx,
                        sender,
                        space,
                        msg,
                        format!("placeholder-clear:{event_id}"),
                    )
                    .await?;
                    log("placeholder deleted");
                } else if op
                    .result
                    .as_ref()
                    .is_some_and(|r| r.get("shown_as").is_some_and(|v| !v.is_null()))
                {
                    // (C-1282) The connector showed the receipt as a status change: no message.
                    log("shown as status, nothing to clear");
                }
            }
            _ => {}
        }
    }
    Ok(())
}
