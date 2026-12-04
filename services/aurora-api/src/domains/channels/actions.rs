//! `action.invoked` inbox handler and action router (docs/13 §4.4, §5.5, §6.1; BE-073).
//!
//! Order of checks for every click: token signature, expiry and integration; not already used;
//! the clicker's user link (unlinked -> link prompt, nothing else); the access law for the
//! subject's workspace **at click time** (`can_approve` (phase 2, RFE-012) for approvals, action approvals, agent-link decisions; `can_use` for stop /
//! send-now, agent-link policies and DM defaults; `can_own` for reach and bindings); only then is
//! the token consumed (single use) and the action performed through the same service functions
//! the dashboard uses (same audit, same NOTIFY). Refused clicks do not burn the token. Transient
//! failures release the token and retry the inbox row. The platform never authorizes.
//!
//! Refusals and prompts are sent to the clicker as operations (ephemeral or DM), then the
//! card(s) of the subject are settled.

use super::cards::{self, fanout};
use super::dto::{ReachDecision, ReachDecisionRequest};
use super::space_facts;
use super::space_rules::{self, Closed, Levels};
use crate::app::AppState;
use crate::audit::{self, AuditEvent};
use crate::domains::action_approvals::dto::ActionDecision;
use crate::domains::agent_links::dto::{LinkPolicy, SetPolicyBody};
use crate::domains::approvals::dto::Decision as GateDecision;
use crate::domains::channels::sign_in_link::{self, SignInLink};
use crate::domains::connectors::inbox::{InboxError, InboxHandler};
use crate::domains::peer_tasks::service as peers;
use crate::http::auth::{Caller, Principal};
use aurora_channels::{ActionKind, ActionToken, Content, Decision, TokenError};
use aurora_core::ApiError;
use aurora_db::DbError;
use aurora_db::repo::agents::AgentRow;
use aurora_db::repo::channel_cards as card_repo;
use aurora_db::repo::channel_inbox::InboxRow;
use aurora_db::repo::channel_integrations::IntegrationRow;
use aurora_db::repo::{
    action_approvals, agent_links, agents, approvals, channel_integrations, channel_presences,
    connectors, dm_defaults, peer_tasks, reach_grants, space_bindings, turns, user_links, users,
};
use aurora_protocol::connector::ActionInvoked;
use chrono::{DateTime, Utc};
use http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

/// (FIX-225, D-470) What a click on a card control answers when the agent's harness cannot take a
/// message while its turn runs.
const NO_MID_TURN: &str =
    "This agent can't take messages mid-turn; they run when the current turn ends.";

pub struct ActionHandler;

enum Stop {
    /// Tell the clicker why nothing happened; the row is done.
    Refuse(&'static str, String),
    /// The clicker has no user link: send a sign-in link.
    LinkPrompt,
    Inbox(InboxError),
}

impl From<DbError> for Stop {
    fn from(e: DbError) -> Self {
        Stop::Inbox(InboxError::Retry(e.to_string()))
    }
}

impl From<ApiError> for Stop {
    fn from(e: ApiError) -> Self {
        match e.status() {
            StatusCode::NOT_FOUND | StatusCode::FORBIDDEN => {
                Stop::Refuse("forbidden", "You do not have access to do that.".to_owned())
            }
            StatusCode::CONFLICT => Stop::Refuse("conflict", e.message().to_owned()),
            s if s.is_client_error() => Stop::Refuse("invalid", e.message().to_owned()),
            _ => Stop::Inbox(InboxError::Retry(e.message().to_owned())),
        }
    }
}

fn refuse<T>(code: &'static str, text: &str) -> Result<T, Stop> {
    Err(Stop::Refuse(code, text.to_owned()))
}

struct Click<'a> {
    state: &'a AppState,
    row: &'a InboxRow,
    ev: ActionInvoked,
    integ: IntegrationRow,
}

#[async_trait::async_trait]
impl InboxHandler for ActionHandler {
    fn handles(&self, kind: &str) -> bool {
        kind == "action.invoked"
    }

    async fn handle(&self, state: &AppState, row: &InboxRow) -> Result<Value, InboxError> {
        let ev: ActionInvoked = serde_json::from_value(row.payload.clone())
            .map_err(|e| InboxError::Fatal(format!("bad action.invoked payload: {e}")))?;
        let Some(integ_id) = row.integration_id else {
            return Ok(json!({"result": "refused", "reason": "no_integration"}));
        };
        let Some(integ) = channel_integrations::get(&state.pool, integ_id)
            .await
            .map_err(|e| InboxError::Retry(e.to_string()))?
        else {
            return Ok(json!({"result": "refused", "reason": "no_integration"}));
        };
        let click = Click {
            state,
            row,
            ev,
            integ,
        };
        match click.run().await {
            Ok(outcome) => Ok(outcome),
            Err(Stop::Inbox(e)) => Err(e),
            Err(Stop::Refuse(code, text)) => {
                click
                    .tell(Content::platform(&text))
                    .await
                    .map_err(|e| InboxError::Retry(e.message().to_owned()))?;
                Ok(json!({"result": "refused", "reason": code}))
            }
            Err(Stop::LinkPrompt) => {
                click
                    .link_prompt()
                    .await
                    .map_err(|e| InboxError::Retry(e.message().to_owned()))?;
                Ok(json!({"result": "link_prompt"}))
            }
        }
    }
}

impl Click<'_> {
    /// A private notice to the clicker.
    async fn tell(&self, content: Content) -> Result<(), ApiError> {
        let mut tx = self.state.pool.begin().await.map_err(DbError::from)?;
        let caps = cards::capabilities(&mut tx, self.integ.id).await?;
        cards::notify_person(
            &mut tx,
            &caps,
            self.integ.id,
            &self.ev.clicker_ref,
            self.ev.space_ref.as_deref(),
            content,
            &format!("action-notice:{}", self.row.id),
        )
        .await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok(())
    }

    async fn link_prompt(&self) -> Result<(), ApiError> {
        let mut conn = self.state.pool.acquire().await.map_err(DbError::from)?;
        // FIX-112: at most one prompt per person per 10 minutes.
        let made = sign_in_link::make(
            &mut conn,
            &self.state.config.external_url,
            sign_in_link::Request {
                integration_id: self.integ.id,
                platform_user_ref: &self.ev.clicker_ref,
                email_hint: None,
                display_name: None,
                throttle_secs: Some(super::inbox::LINK_PROMPT_INTERVAL_SECS),
            },
        )
        .await?;
        let SignInLink::Made { url, .. } = made else {
            return Ok(());
        };
        drop(conn);
        self.tell(Content::platform(&format!(
            "Link your Aurora account to use this button: {url}"
        )))
        .await
    }

    async fn run(&self) -> Result<Value, Stop> {
        let s = self.state;
        let now = Utc::now();
        let claims =
            match ActionToken::verify(&s.derived, &self.ev.token, self.integ.id, now.timestamp()) {
                Ok(c) => c,
                Err(TokenError::Expired) => return refuse("expired", "This action has expired."),
                Err(TokenError::WrongIntegration) => {
                    return refuse("wrong_integration", "This action does not belong here.");
                }
                Err(_) => return refuse("invalid_token", "This action is not valid."),
            };
        if card_repo::token_used(&s.pool, claims.jti).await? {
            return refuse("already_used", "This action was already used.");
        }
        let Some(link) =
            user_links::user_link_for(&s.pool, self.integ.id, &self.ev.clicker_ref).await?
        else {
            return Err(Stop::LinkPrompt);
        };
        let Some(user) = users::find_by_id(&s.pool, link.user_id).await? else {
            return refuse("forbidden", "You do not have access to do that.");
        };
        if user.disabled_at.is_some() {
            return refuse("forbidden", "You do not have access to do that.");
        }
        let caller = Caller {
            user_id: user.id,
            email: user.email.clone(),
            is_instance_admin: false,
            principal: Principal::Channel {
                integration_id: self.integ.id,
            },
            ip: None,
        };
        let exp = DateTime::from_timestamp(claims.exp, 0).unwrap_or(now);
        let done = self.act(&caller, &claims, exp, &user.display_name).await;
        match done {
            Ok(settle) => {
                self.after(&settle, &claims).await;
                Ok(json!({"result": "done", "kind": settle.kind}))
            }
            Err(Stop::Inbox(e)) => {
                // Not performed: let the retry use the token.
                let _ = card_repo::release_token(&s.pool, claims.jti).await;
                Err(Stop::Inbox(e))
            }
            Err(Stop::Refuse(code, text)) if code == "conflict" => {
                // Already resolved elsewhere: the token is spent, the card may need settling.
                self.after(&Done::none("conflict"), &claims).await;
                Err(Stop::Refuse(code, text))
            }
            Err(e) => Err(e),
        }
    }

    /// `space_open` for binding `agent` to a space, on the count the core holds or the
    /// platform answers (13 §5.15).
    async fn closed(&self, agent: &AgentRow, space_ref: &str) -> Result<Option<Closed>, Stop> {
        let manifest = connectors::get(&self.state.pool, &self.integ.connector_id)
            .await?
            .and_then(|c| crate::domains::connectors::effective_manifest(&c));
        let open_spaces =
            super::capability_enabled(manifest.as_ref(), &self.integ.config, "open_spaces");
        let (facts, _) =
            space_facts::known(self.state, self.integ.id, space_ref, open_spaces, None).await?;
        Ok(space_rules::space_open(
            &self.state.pool,
            self.state.ops().channels.max_members,
            Levels::for_agent(agent),
            &self.integ,
            &facts,
        )
        .await?)
    }

    /// Record the use of the token. Called after the access law passed.
    async fn consume(
        &self,
        claims: &aurora_channels::Claims,
        exp: DateTime<Utc>,
    ) -> Result<(), Stop> {
        if card_repo::consume_token(&self.state.pool, claims.jti, exp).await? {
            Ok(())
        } else {
            refuse("already_used", "This action was already used.")
        }
    }

    /// Membership (`c.workspace`) / `can_own` of the clicker on the subject's workspace, whose
    /// organization the integration must serve (13 §5.14, SEC-183 (2)).
    async fn authorize(&self, c: &Caller, ws: Uuid, own: bool) -> Result<(), Stop> {
        let auth = c.workspace(self.state, ws).await?;
        self.require_served(auth.org_id).await?;
        if own && !auth.can_own() {
            return refuse("forbidden", "You do not have access to do that.");
        }
        Ok(())
    }

    /// Every click needs the integration to serve the subject's organization, also the ones
    /// whose right is not a workspace role (the requester's own buttons).
    async fn require_served(&self, org: Uuid) -> Result<(), Stop> {
        if !channel_integrations::served(&self.state.pool, self.integ.id, org).await? {
            return refuse("forbidden", "You do not have access to do that.");
        }
        Ok(())
    }

    /// `authorize`, plus (phase 1, RFE-009) `can_see_conversation` for subjects that name a
    /// conversation: a DM approval card clicked by anyone but that person or an owner is refused
    /// before the token is consumed.
    async fn authorize_subject(
        &self,
        c: &Caller,
        ws: Uuid,
        conversation: Option<Uuid>,
    ) -> Result<(), Stop> {
        self.authorize(c, ws, false).await?;
        if !aurora_db::repo::approvals::conversation_visible(
            &self.state.pool,
            c.user_id,
            ws,
            conversation,
        )
        .await?
        {
            return refuse("forbidden", "You do not have access to do that.");
        }
        // Phase 2, RFE-012 (D-55, SEC-28): deciding needs `can_approve`; refused clicks change
        // nothing (the token is not consumed and the card stays pending).
        self.require_approver(c, ws).await
    }

    /// (P6-CARD-4 review) The kind of space this click on a card of approval `a` came from: the
    /// approval's cards go to one thread link (`fanout::card_link`); a click from that link's
    /// space is judged by its kind, anything else (no link, another space, none said) by what
    /// both kinds would show.
    async fn click_space(
        &self,
        a: &aurora_db::repo::approvals::ApprovalRow,
    ) -> Result<cards::build::ClickSpace, Stop> {
        use cards::build::ClickSpace;
        let Some(conv) = a.conversation_id else {
            return Ok(ClickSpace::Unknown);
        };
        let mut conn = self.state.pool.acquire().await.map_err(DbError::from)?;
        let peer = peer_tasks::by_task_conversation(&mut *conn, conv).await?;
        let link = cards::fanout::card_link(&mut conn, conv, peer.as_ref()).await?;
        Ok(match link {
            Some(l) if self.ev.space_ref.as_deref() == Some(l.space_ref.as_str()) => {
                if l.kind == "direct" {
                    ClickSpace::Direct
                } else {
                    ClickSpace::Shared
                }
            }
            _ => ClickSpace::Unknown,
        })
    }

    /// `can_approve` of the clicker on `ws`, else an ephemeral "Only approvers can decide this".
    async fn require_approver(&self, c: &Caller, ws: Uuid) -> Result<(), Stop> {
        let auth = c.workspace(self.state, ws).await?;
        if !auth.can_approve() {
            return refuse("forbidden", "Only approvers can decide this.");
        }
        Ok(())
    }

    async fn act(
        &self,
        c: &Caller,
        claims: &aurora_channels::Claims,
        exp: DateTime<Utc>,
        user_name: &str,
    ) -> Result<Done, Stop> {
        let s = self.state;
        let gone = || Stop::Refuse("not_found", "That request no longer exists.".to_owned());
        match &claims.action {
            ActionKind::ApprovalDecide { decision } => {
                let a = approvals::get(&s.pool, claims.subject_id)
                    .await?
                    .ok_or_else(gone)?;
                self.authorize_subject(c, a.workspace_id, a.conversation_id)
                    .await?;
                // (P6-CARD-4) Such a card mints no Allow; nor does a click allow what a card
                // in the space it came from cannot show.
                if *decision == Decision::Approve
                    && !cards::build::allowable_from(&a.summary, self.click_space(&a).await?)
                {
                    return refuse("not_whole", cards::build::NOT_WHOLE);
                }
                self.consume(claims, exp).await?;
                let d = gate(*decision);
                crate::domains::approvals::service::decide(s, c, a.id, d, false, &[]).await?;
                Ok(Done::new("approval.decide"))
            }
            ActionKind::ApprovalBatchDecide {
                batch_id,
                agent_id,
                decision,
            } => {
                let a = approvals::get(&s.pool, claims.subject_id)
                    .await?
                    .ok_or_else(gone)?;
                let Some(batch) = a.batch_id.clone() else {
                    return refuse("invalid_token", "This action is not valid.");
                };
                if cards::build::batch_uuid(&batch) != *batch_id || a.agent_id != *agent_id {
                    return refuse("invalid_token", "This action is not valid.");
                }
                self.authorize_subject(c, a.workspace_id, a.conversation_id)
                    .await?;
                // (FIX-331, D-555) "Allow all once" allows what the person had in front of
                // them: this card's request and the earlier waiting members of the batch whose
                // cards were posted in the same space before it. A later one stays waiting.
                // (P6-CARD-4) And not from chat while one of those cannot be read in the space
                // the click came from (a shared space shows no proposed text, review).
                // "Block all" blocks every waiting member: it lets nothing through.
                let shown = if *decision == Decision::Approve {
                    let space = self.click_space(&a).await?;
                    let shown = approvals::batch_shown_in_chat(
                        &s.pool,
                        *agent_id,
                        &batch,
                        a.id,
                        self.integ.id,
                        self.ev.space_ref.as_deref(),
                        self.ev.message_ref.as_deref(),
                    )
                    .await?;
                    if shown
                        .iter()
                        .any(|(_, x)| !cards::build::allowable_from(x, space))
                    {
                        return refuse("not_whole", cards::build::NOT_WHOLE);
                    }
                    Some(shown.into_iter().map(|(id, _)| id).collect::<Vec<_>>())
                } else {
                    None
                };
                self.consume(claims, exp).await?;
                crate::domains::approvals::service::decide_batch(
                    s,
                    c,
                    &batch,
                    *agent_id,
                    gate(*decision),
                    shown.as_deref(),
                )
                .await?;
                Ok(Done::new("approval.batch_decide"))
            }
            ActionKind::ActionApprovalDecide { decision } => {
                let a = action_approvals::get(&s.pool, claims.subject_id)
                    .await?
                    .ok_or_else(gone)?;
                self.authorize_subject(c, a.workspace_id, a.conversation_id)
                    .await?;
                self.consume(claims, exp).await?;
                let d = match decision {
                    Decision::Approve => ActionDecision::Approve,
                    Decision::Deny => ActionDecision::Deny,
                };
                crate::domains::action_approvals::service::decide(s, c, a.id, d).await?;
                Ok(Done::new("action_approval.decide"))
            }
            // (FIX-252) The peer-origin card's Ask an approver: e-mails the people with
            // `can_approve` in the approval's workspace now (the same mail the notifier sends,
            // claimed so the sweep does not repeat it). It grants nobody a right; the button is
            // single-use like every card action, so one card asks once.
            ActionKind::PeerTaskAskApprover => {
                let a = approvals::get(&s.pool, claims.subject_id)
                    .await?
                    .ok_or_else(gone)?;
                if a.status != "pending" {
                    return refuse("not_found", "That request no longer exists.");
                }
                self.require_served(a.org_id).await?;
                let mut tx = s.pool.begin().await.map_err(DbError::from)?;
                // The ask exists only on a peer-origin card; anything else is not valid.
                let Some(conv) = a.conversation_id else {
                    return refuse("invalid_token", "This action is not valid.");
                };
                // (FIX-252 review) The ask is the requester's button, like Cancel the task
                // (the route inventory classifies both requester-only): any other linked
                // person gets the ephemeral refusal and the single-use button stays usable
                // (the token is consumed only after this check).
                let Some(pt) = peer_tasks::by_task_conversation(&mut *tx, conv).await? else {
                    return refuse("invalid_token", "This action is not valid.");
                };
                if pt.requester_user_id != Some(c.user_id) {
                    return refuse(
                        "forbidden",
                        "Only the person who asked for this task can ask for an approver.",
                    );
                }
                drop(tx);
                self.consume(claims, exp).await?;
                crate::domains::peer_tasks::service::ask_approvers(s, &a).await?;
                audit::record(
                    s,
                    AuditEvent::by(c, "approval.ask_approver")
                        .org(a.org_id)
                        .workspace(a.workspace_id)
                        .target("approval", a.id)
                        .metadata(json!({"via": "channel", "peer_task": true})),
                );
                Ok(Done::new("approval.ask_approver"))
            }
            // (FIX-252) The peer-origin card's Cancel the task: the person who asked for the
            // task only (the stored requester, checked here); the task closes with its close
            // line to the origin and its pending approval is abandoned.
            ActionKind::PeerTaskCancel => {
                let a = approvals::get(&s.pool, claims.subject_id)
                    .await?
                    .ok_or_else(gone)?;
                if a.status != "pending" {
                    return refuse("not_found", "That request no longer exists.");
                }
                self.require_served(a.org_id).await?;
                let mut tx = s.pool.begin().await.map_err(DbError::from)?;
                let Some(conv) = a.conversation_id else {
                    return refuse("invalid_token", "This action is not valid.");
                };
                let Some(pt) = peer_tasks::by_task_conversation(&mut *tx, conv).await? else {
                    return refuse("invalid_token", "This action is not valid.");
                };
                if pt.requester_user_id != Some(c.user_id) {
                    return refuse(
                        "forbidden",
                        "Only the person who asked for this task can cancel it.",
                    );
                }
                self.consume(claims, exp).await?;
                let closed =
                    peers::close_with_promotion(&mut tx, &pt, &peers::Close::Cancelled(None))
                        .await?;
                tx.commit().await.map_err(DbError::from)?;
                if let Some(t) = closed {
                    audit::record(
                        s,
                        AuditEvent::by(c, "peer_task.cancel")
                            .org(a.org_id)
                            .workspace(a.workspace_id)
                            .target("peer_task", t.id)
                            .metadata(json!({"via": "channel"})),
                    );
                }
                Ok(Done::new("peer_approval.cancel"))
            }
            ActionKind::ReachDecide { decision } => {
                let g = reach_grants::get(&s.pool, claims.subject_id)
                    .await?
                    .ok_or_else(gone)?;
                if g.integration_id != self.integ.id {
                    return refuse("invalid_token", "This action is not valid.");
                }
                let agent = agents::get(&s.pool, g.agent_id).await?.ok_or_else(gone)?;
                self.authorize(c, agent.workspace_id, true).await?;
                if g.state != "pending" {
                    // Resolved already (e.g. from the dashboard): nothing to do but settle.
                    self.consume(claims, exp).await?;
                    return Ok(Done::new("reach.decide"));
                }
                self.consume(claims, exp).await?;
                super::reach::decide(
                    s,
                    c,
                    g.id,
                    ReachDecisionRequest {
                        decision: match decision {
                            Decision::Approve => ReachDecision::Approve,
                            Decision::Deny => ReachDecision::Block,
                        },
                        listen: None,
                        revision: g.revision,
                        expires_in: None,
                    },
                )
                .await?;
                Ok(Done::new("reach.decide"))
            }
            ActionKind::BindingChoose {
                space_ref,
                allowed_agent_ids,
            } => {
                let agent = self.chosen_agent(allowed_agent_ids).await?;
                let card = card_repo::get(&s.pool, claims.subject_id)
                    .await?
                    .ok_or_else(gone)?;
                if card.integration_id != self.integ.id {
                    return refuse("invalid_token", "This action is not valid.");
                }
                self.authorize(c, agent.workspace_id, true).await?;
                if channel_presences::active_shared(&s.pool, agent.id, self.integ.id)
                    .await?
                    .is_none()
                {
                    return refuse(
                        "unavailable",
                        "That agent is not available in this workspace chat.",
                    );
                }
                // (13 §5.15, C-1225) A space closed for the agent is not bound. The select
                // is in the adder's direct message, so the reason is said there; the choice
                // is not used up.
                if let Some(closed) = self.closed(&agent, space_ref.as_str()).await? {
                    return refuse(
                        "space_closed",
                        &format!(
                            "This agent can't answer in that channel: {}.",
                            closed.words()
                        ),
                    );
                }
                self.consume(claims, exp).await?;
                let space = space_ref.as_str();
                let new = space_bindings::NewBinding {
                    id: Uuid::now_v7(),
                    integration_id: self.integ.id,
                    space_ref: space,
                    space_label: space,
                    agent_id: agent.id,
                    listen: "mentions",
                    bound_by_user_id: Some(c.user_id),
                };
                let event = AuditEvent::by(c, "space_binding.create")
                    .org(agent.org_id)
                    .workspace(agent.workspace_id)
                    .target("space_binding", agent.id)
                    .metadata(json!({"integration_id": self.integ.id, "space_ref": space,
                    "agent_id": agent.id, "via": "channel"}));
                if !super::bindings::bind_space(s, &new, &event).await? {
                    return refuse("conflict", "This space is already bound to an agent.");
                }
                Ok(Done::card(
                    "binding.choose",
                    card.id,
                    format!(
                        "Bound to {} by {}.",
                        aurora_core::sanitize::markdown_as_data(&agent.name, 80),
                        aurora_core::sanitize::markdown_as_data(user_name, 80)
                    ),
                ))
            }
            ActionKind::DmDefaultChoose { allowed_agent_ids } => {
                let agent = self.chosen_agent(allowed_agent_ids).await?;
                let card = card_repo::get(&s.pool, claims.subject_id)
                    .await?
                    .ok_or_else(gone)?;
                // The menu was DMed to one person; only they may set their own default.
                // FIX-112: the addressee recorded at posting, not `space_ref` (which a click
                // replaces with the learned DM channel); a card without one fails closed.
                if card.integration_id != self.integ.id
                    || card.addressee_ref.as_deref() != Some(self.ev.clicker_ref.as_str())
                {
                    return refuse("forbidden", "This menu was not sent to you.");
                }
                self.authorize(c, agent.workspace_id, false).await?;
                self.consume(claims, exp).await?;
                dm_defaults::upsert(&s.pool, self.integ.id, &self.ev.clicker_ref, agent.id).await?;
                audit::record(
                    s,
                    AuditEvent::by(c, "dm_default.set")
                        .org(agent.org_id)
                        .workspace(agent.workspace_id)
                        .target("agent", agent.id)
                        .metadata(json!({"integration_id": self.integ.id, "via": "channel"})),
                );
                Ok(Done::card(
                    "dm_default.choose",
                    card.id,
                    format!(
                        "{} will answer your direct messages.",
                        aurora_core::sanitize::markdown_as_data(&agent.name, 80)
                    ),
                ))
            }
            ActionKind::TurnStop { turn_id } | ActionKind::FollowupSendNow { turn_id } => {
                let stop = matches!(claims.action, ActionKind::TurnStop { .. });
                let t = turns::get(&s.pool, *turn_id).await?.ok_or_else(gone)?;
                // The conversation's workspace and (for directs) privacy decide.
                let conv = crate::domains::conversations::service::load_conversation(
                    s,
                    c,
                    t.conversation_id,
                )
                .await?;
                self.authorize(c, conv.workspace_id, false).await?;
                if !stop {
                    // (FIX-225, D-470) An old card's Send now on an agent that cannot do it is
                    // answered, never silent, and does not burn the token.
                    let mut conn = s.pool.acquire().await.map_err(DbError::from)?;
                    let a = crate::domains::conversations::followups::agent_facts(
                        s, &mut conn, t.agent_id,
                    )
                    .await?;
                    drop(conn);
                    if a.tc.steer {
                        return refuse(
                            "unsupported",
                            "Send now isn't available for this agent. Steer hands a waiting message to the running turn.",
                        );
                    }
                    if !a.tc.background_tool {
                        return refuse("unsupported", NO_MID_TURN);
                    }
                }
                self.consume(claims, exp).await?;
                if stop {
                    crate::domains::conversations::service::abort(s, c, t.id).await?;
                    self.tell(Content::platform("Stopping this turn.")).await?;
                    Ok(Done::new("turn.stop"))
                } else {
                    crate::domains::conversations::service::send_now(s, c, t.id).await?;
                    self.tell(Content::platform(
                        "Asked the agent to move the running step to the background.",
                    ))
                    .await?;
                    Ok(Done::new("followup.send_now"))
                }
            }
            ActionKind::FollowupSteer { turn_id } => {
                use crate::domains::conversations::followups::{CardSteer, steer_turn_followups};
                let t = turns::get(&s.pool, *turn_id).await?.ok_or_else(gone)?;
                // Same authority as Stop: the conversation's workspace and (for directs) privacy.
                let conv = crate::domains::conversations::service::load_conversation(
                    s,
                    c,
                    t.conversation_id,
                )
                .await?;
                self.authorize(c, conv.workspace_id, false).await?;
                self.consume(claims, exp).await?;
                match steer_turn_followups(s, c, t.id).await? {
                    CardSteer::Steered(n) => {
                        self.tell(Content::platform(&format!(
                            "Steering {} in at the next step.",
                            if n == 1 {
                                "1 message".to_owned()
                            } else {
                                format!("{n} messages")
                            }
                        )))
                        .await?;
                        Ok(Done::new("followup.steer"))
                    }
                    // Nothing happened: the card stays usable, and the clicker is told why.
                    CardSteer::NothingWaiting => {
                        let _ = card_repo::release_token(&s.pool, claims.jti).await;
                        refuse("nothing_waiting", "No message is waiting to be steered.")
                    }
                    CardSteer::Unsupported => {
                        let _ = card_repo::release_token(&s.pool, claims.jti).await;
                        refuse("unsupported", NO_MID_TURN)
                    }
                }
            }
            ActionKind::AgentLinkDecide { side, decision } => {
                let link = agent_links::get(&s.pool, claims.subject_id)
                    .await?
                    .ok_or_else(gone)?;
                let agent_id = match side.as_str() {
                    "a" => link.agent_a_id,
                    "b" => link.agent_b_id,
                    _ => return refuse("invalid_token", "This action is not valid."),
                };
                let agent = agents::get(&s.pool, agent_id).await?.ok_or_else(gone)?;
                self.authorize(c, agent.workspace_id, false).await?;
                self.require_approver(c, agent.workspace_id).await?;
                if link.policy_of(agent_id) != Some("ask") {
                    return refuse("conflict", "This request was already answered.");
                }
                self.consume(claims, exp).await?;
                crate::domains::agent_links::service::set_policy(
                    s,
                    c,
                    link.id,
                    SetPolicyBody {
                        agent_id,
                        policy: match decision {
                            Decision::Approve => LinkPolicy::Allow,
                            Decision::Deny => LinkPolicy::Blocked,
                        },
                        revision: link.revision,
                    },
                )
                .await?;
                Ok(Done::new("agent_link.decide"))
            }
        }
    }

    /// The agent named by the select `value`, which must be one the card offered.
    async fn chosen_agent(
        &self,
        allowed: &[Uuid],
    ) -> Result<aurora_db::repo::agents::AgentRow, Stop> {
        let Some(id) = self
            .ev
            .value
            .as_deref()
            .and_then(|v| v.parse::<Uuid>().ok())
            .filter(|id| allowed.contains(id))
        else {
            return refuse("invalid_choice", "That choice is not available.");
        };
        match agents::get(&self.state.pool, id).await? {
            Some(a) => Ok(a),
            None => refuse("invalid_choice", "That choice is not available."),
        }
    }

    /// Learn the DM space of the clicked card, then settle: the clicked card by `text`, and any
    /// card whose subject is now decided (approvals, action approvals, reach).
    async fn after(&self, d: &Done, _claims: &aurora_channels::Claims) {
        let s = self.state;
        if let (Some(space), Some(m)) = (&self.ev.space_ref, &self.ev.message_ref) {
            let _ = card_repo::learn_space(&s.pool, self.integ.id, m, space).await;
        }
        if let Err(e) = fanout::sync_posting(s).await {
            tracing::warn!(error = %e.message(), "card sync after click failed");
        }
        if let (Some(id), Some(text)) = (d.card, &d.text)
            && let Ok(Some(card)) = card_repo::get(&s.pool, id).await
            && let Ok(mut tx) = s.pool.begin().await
            && let Ok(caps) = cards::capabilities(&mut tx, card.integration_id).await
            && cards::settle_card(&mut tx, &card, &caps, text)
                .await
                .is_ok()
        {
            let _ = tx.commit().await;
        }
        if let Err(e) = fanout::settle_resolved(s).await {
            tracing::warn!(error = %e.message(), "card settle after click failed");
        }
    }
}

fn gate(d: Decision) -> GateDecision {
    match d {
        Decision::Approve => GateDecision::Approve,
        Decision::Deny => GateDecision::Deny,
    }
}

struct Done {
    kind: &'static str,
    card: Option<Uuid>,
    text: Option<String>,
}

impl Done {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            card: None,
            text: None,
        }
    }
    fn none(kind: &'static str) -> Self {
        Self::new(kind)
    }
    fn card(kind: &'static str, card: Uuid, text: String) -> Self {
        Self {
            kind,
            card: Some(card),
            text: Some(text),
        }
    }
}
