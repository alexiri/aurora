//! Platform-neutral commands (docs/13 §5.4): `help`, `agents`, `use`, `link`, `unlink`, `bind`,
//! `unbind`, `approve`, `deny`. Replies are private (ephemeral where the platform has it).
//! Every command resolves the caller through their user link, so the platform never
//! authorizes (§5.5); `approve`/`deny` need `can_approve` (phase 2, RFE-012) on the approval's workspace.

use super::inbox::send::{self, Ctx};
use super::inbox::{
    Retry, approval_code_matches, approval_code_prefix, choice_text, ignored, outcome,
    space_closed, spans_orgs,
};
use super::space_rules::Levels;
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::domains::connectors::inbox::InboxError;
use aurora_core::sanitize;
use aurora_db::authz;
use aurora_db::repo::channel_inbox::InboxRow;
use aurora_db::repo::channel_presences::{self, PresenceAgent};
use aurora_db::repo::{
    approvals, channel_integrations as integrations, dm_defaults, space_bindings, thread_links,
    user_links,
};
use aurora_protocol::connector::{CommandInvoked, Sender};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub const COMMANDS: [&str; 9] = [
    "help", "agents", "use", "link", "unlink", "bind", "unbind", "approve", "deny",
];

struct Cmd<'a> {
    state: &'a AppState,
    row: &'a InboxRow,
    ctx: &'a Ctx,
    c: &'a CommandInvoked,
    sender: Sender,
}

pub async fn handle(
    state: &AppState,
    row: &InboxRow,
    ctx: &Ctx,
    c: CommandInvoked,
) -> Result<Value, InboxError> {
    // (13 §5.15) Typed in a closed space: no reply and no effect, whatever the command is.
    if let Some(out) = space_closed(state, ctx, Levels::before_agent(&ctx.integ), &c.space).await? {
        return Ok(out);
    }
    let all = channel_presences::active_with_agents(&state.pool, ctx.id())
        .await
        .retry()?;
    // Replies come from the shared bot, else from the first active dedicated bot.
    let sender = if ctx.shared_ref().is_some() {
        Sender::shared()
    } else if let Some(p) = all.iter().find(|p| p.served) {
        Sender::Presence {
            presence_id: p.presence_id,
        }
    } else {
        return Ok(ignored("no_sender"));
    };
    let cmd = Cmd {
        state,
        row,
        ctx,
        c: &c,
        sender,
    };
    let name = c.name.trim().trim_start_matches('/').to_lowercase();
    let args = c.args.trim();
    match name.as_str() {
        "help" => cmd.help().await,
        "agents" => cmd.agents(&all).await,
        "use" => cmd.use_agent(&all, args).await,
        "link" => cmd.link().await,
        "unlink" => cmd.unlink().await,
        "bind" => cmd.bind(&all, args).await,
        "unbind" => cmd.unbind().await,
        "approve" => cmd.decide(args, true).await,
        "deny" => cmd.decide(args, false).await,
        _ => {
            cmd.refuse("I don't know that command. Try `help`.").await?;
            Ok(outcome("unknown_command"))
        }
    }
}

fn handle_of(args: &str) -> String {
    args.trim().trim_start_matches('@').to_lowercase()
}

impl Cmd<'_> {
    fn thread(&self) -> &str {
        self.ctx
            .caps
            .thread_ref(self.c.thread_ref.as_deref().unwrap_or(""))
    }

    async fn conn(&self) -> Result<sqlx::pool::PoolConnection<sqlx::Postgres>, InboxError> {
        self.state.pool.acquire().await.retry()
    }

    async fn reply(&self, text: &str) -> Result<(), InboxError> {
        self.send(send::Line::Info(text)).await
    }

    /// A reply saying the command did not do what was asked (C-1285).
    async fn refuse(&self, text: &str) -> Result<(), InboxError> {
        self.send(send::Line::Notice(text)).await
    }

    async fn send(&self, line: send::Line<'_>) -> Result<(), InboxError> {
        let mut conn = self.conn().await?;
        send::private(
            &mut conn,
            self.ctx,
            &self.sender,
            &self.c.space,
            self.thread(),
            &self.c.user_ref,
            line,
            format!("cmd:{}", self.row.event_id),
        )
        .await
        .retry()?;
        Ok(())
    }

    /// The caller's Aurora user, or a link prompt (and `None`).
    async fn user(&self) -> Result<Option<Uuid>, InboxError> {
        if let Some(l) =
            user_links::user_link_for(&self.state.pool, self.ctx.id(), &self.c.user_ref)
                .await
                .retry()?
        {
            return Ok(Some(l.user_id));
        }
        let mut conn = self.conn().await?;
        link_prompt(self, &mut conn).await?;
        Ok(None)
    }

    async fn help(&self) -> Result<Value, InboxError> {
        self.reply(
            "Commands: `help`, `agents` (agents you can reach here), `use <handle>` (default agent for your DMs), \
             `link` / `unlink` (your Aurora account), `bind <handle>` / `unbind` (agent of this space, workspace owners), \
             `approve <code>` / `deny <code>` (pending approvals).",
        )
        .await?;
        Ok(outcome("help"))
    }

    async fn reachable<'a>(
        &self,
        user: Uuid,
        all: &'a [PresenceAgent],
    ) -> Result<Vec<&'a PresenceAgent>, InboxError> {
        let pool = &self.state.pool;
        let mut out: Vec<&PresenceAgent> = Vec::new();
        for p in all.iter().filter(|p| p.served) {
            if out
                .iter()
                .any(|o| o.agent_id == p.agent_id && o.mode == p.mode)
            {
                continue;
            }
            // The person's own agents only (FIX-230, D-473): not the admin's implicit access.
            let ok = super::presences::is_own_agent(
                pool,
                user,
                p.workspace_id,
                p.agent_id,
                self.ctx.id(),
                std::slice::from_ref(&self.c.user_ref),
            )
            .await
            .retry()?;
            if ok {
                out.push(p);
            }
        }
        Ok(out)
    }

    async fn agents(&self, all: &[PresenceAgent]) -> Result<Value, InboxError> {
        let Some(user) = self.user().await? else {
            return Ok(outcome("link_prompt"));
        };
        let list = self.reachable(user, all).await?;
        if list.is_empty() {
            self.refuse("No agents are available to you here.").await?;
        } else {
            let span = spans_orgs(list.iter().copied());
            let lines: Vec<String> = list
                .iter()
                .map(|p| format!("- {}", choice_text(p, span)))
                .collect();
            self.reply(&format!("Agents you can reach here:\n{}", lines.join("\n")))
                .await?;
        }
        Ok(outcome("agents"))
    }

    async fn use_agent(&self, all: &[PresenceAgent], args: &str) -> Result<Value, InboxError> {
        let Some(user) = self.user().await? else {
            return Ok(outcome("link_prompt"));
        };
        let want = handle_of(args);
        let list = self.reachable(user, all).await?;
        let matches: Vec<&&PresenceAgent> = list
            .iter()
            .filter(|p| p.mode == "shared" && p.agent_handle.to_lowercase() == want)
            .filter(|_| !want.is_empty())
            .collect();
        // Handles are unique only per workspace: several own matches set nothing (D-473(d)).
        if matches.len() > 1 {
            let span = spans_orgs(matches.iter().map(|p| **p));
            let lines: Vec<String> = matches
                .iter()
                .map(|p| format!("- {}", choice_text(p, span)))
                .collect();
            let base = self.state.config.external_url.trim_end_matches('/');
            self.reply(&format!(
                "More than one of your agents has that handle, so I changed nothing:\n{}\nChoose one on your account page: {base}/account/channels",
                lines.join("\n")
            ))
            .await?;
            return Ok(outcome("use_ambiguous"));
        }
        let Some(p) = matches.first() else {
            self.refuse("I can't find an agent with that handle that you can reach. Try `agents`.")
                .await?;
            return Ok(outcome("use_not_found"));
        };
        dm_defaults::upsert(
            &self.state.pool,
            self.ctx.id(),
            &self.c.user_ref,
            p.agent_id,
        )
        .await
        .retry()?;
        self.reply(&format!(
            "Done: your direct messages now go to `{}`.",
            sanitize::label(&p.agent_handle)
        ))
        .await?;
        Ok(outcome("use"))
    }

    async fn link(&self) -> Result<Value, InboxError> {
        if user_links::user_link_for(&self.state.pool, self.ctx.id(), &self.c.user_ref)
            .await
            .retry()?
            .is_some()
        {
            self.reply("Your account is already linked.").await?;
            return Ok(outcome("already_linked"));
        }
        let mut conn = self.conn().await?;
        link_prompt(self, &mut conn).await?;
        Ok(outcome("link_prompt"))
    }

    async fn unlink(&self) -> Result<Value, InboxError> {
        let pool = &self.state.pool;
        let Some(l) = user_links::user_link_for(pool, self.ctx.id(), &self.c.user_ref)
            .await
            .retry()?
        else {
            self.refuse("Your account isn't linked.").await?;
            return Ok(outcome("not_linked"));
        };
        let mut tx = pool
            .begin()
            .await
            .map_err(aurora_db::DbError::from)
            .retry()?;
        user_links::delete(&mut *tx, l.id).await.retry()?;
        dm_defaults::delete(&mut *tx, l.integration_id, &l.platform_user_ref)
            .await
            .retry()?;
        // RFE-008: `user_link.delete` is security-critical: it commits with the unlink.
        let ev = AuditEvent::new(
            AuditActor::system(self.ctx.integ.connector_id.clone()).with_source("channel"),
            "user_link.delete",
            Outcome::Success,
        )
        .org_opt(l.org_id) // `None`: an instance integration, the instance log.
        .target("user_link", l.id)
        .metadata(
            json!({"integration_id": l.integration_id, "user_id": l.user_id, "via": "command"}),
        );
        // (P4-UTOK, D-284(a)) A token of that account ends with the link, in the same transaction.
        let discards = crate::domains::user_tokens::end::for_link(
            &mut tx,
            l.user_id,
            l.integration_id,
            &ev.actor,
        )
        .await
        .retry()?;
        audit::commit_critical(tx, &ev).await.retry()?;
        discards.run(self.state).await;
        self.reply("Unlinked. You'll be asked to link again next time you write to an agent.")
            .await?;
        Ok(outcome("unlinked"))
    }

    async fn bind(&self, all: &[PresenceAgent], args: &str) -> Result<Value, InboxError> {
        let pool = &self.state.pool;
        if self.c.space.kind.as_str() == "dm" {
            self.refuse("Bindings are for channels. Use `use <handle>` to choose your DM agent.")
                .await?;
            return Ok(outcome("bind_in_dm"));
        }
        let Some(user) = self.user().await? else {
            return Ok(outcome("link_prompt"));
        };
        let want = handle_of(args);
        let mut candidates = Vec::new();
        // Served organizations' agents only; `can_own` is the access law on the agent's
        // workspace, so an organization's admin binds nobody else's agent (13 §5.14).
        for p in all.iter().filter(|p| p.mode == "shared" && p.served) {
            if p.agent_handle.to_lowercase() == want
                && authz::can_own(pool, user, p.workspace_id).await.retry()?
            {
                candidates.push(p);
            }
        }
        let Some(p) = candidates.first().filter(|_| candidates.len() == 1) else {
            self.refuse("I can't find exactly one agent with that handle that you own and that is served by the shared bot.")
                .await?;
            return Ok(outcome("bind_not_found"));
        };
        // (13 §5.15) A space the agent's rules close is not bound, and nothing says so. An
        // agent that has just gone has no rules to ask, and is not bound either.
        let Some(agent) = aurora_db::repo::agents::get(pool, p.agent_id)
            .await
            .retry()?
        else {
            self.refuse("I can't find exactly one agent with that handle that you own and that is served by the shared bot.")
                .await?;
            return Ok(outcome("bind_not_found"));
        };
        if let Some(out) = space_closed(
            self.state,
            self.ctx,
            Levels::for_agent(&agent),
            &self.c.space,
        )
        .await?
        {
            return Ok(out);
        }
        // The binding, the one it replaces and their audit rows are one transaction.
        let event = AuditEvent::new(
            AuditActor::system(self.ctx.integ.connector_id.clone()).with_source("channel"),
            "space_binding.create",
            Outcome::Success,
        )
        .org(p.org_id)
        .workspace(p.workspace_id)
        .target("space_binding", p.agent_id)
        .metadata(json!({"integration_id": self.ctx.id(), "space_ref": self.c.space.reference, "user_id": user}));
        let label = sanitize::label(&self.c.space.label);
        let new = space_bindings::NewBinding {
            id: Uuid::now_v7(),
            integration_id: self.ctx.id(),
            space_ref: &self.c.space.reference,
            space_label: &label,
            agent_id: p.agent_id,
            listen: "mentions",
            bound_by_user_id: Some(user),
        };
        match super::bindings::bind_space(self.state, &new, &event).await {
            Ok(true) => {}
            Ok(false) => {
                self.refuse("This space already has an agent. Use `unbind` first.")
                    .await?;
                return Ok(outcome("already_bound"));
            }
            Err(e) => return Err(InboxError::Retry(e.message().to_owned())),
        }
        let mut conn = self.conn().await?;
        send::say(
            &mut conn,
            self.ctx,
            &Sender::shared(),
            &self.c.space.reference,
            "",
            send::Line::Info(&format!(
                "{} is now answering in this space. Mention me to talk.",
                sanitize::label(&p.agent_name)
            )),
            format!("bound:{}", self.row.event_id),
        )
        .await
        .retry()?;
        Ok(outcome("bound"))
    }

    async fn unbind(&self) -> Result<Value, InboxError> {
        let pool = &self.state.pool;
        let Some(user) = self.user().await? else {
            return Ok(outcome("link_prompt"));
        };
        let Some(b) = space_bindings::active_binding(pool, self.ctx.id(), &self.c.space.reference)
            .await
            .retry()?
        else {
            self.refuse("This space has no agent bound.").await?;
            return Ok(outcome("not_bound"));
        };
        let ws = aurora_db::repo::agents::get(pool, b.agent_id)
            .await
            .retry()?
            .map(|a| a.workspace_id);
        let owns = match ws {
            Some(w) => authz::can_own(pool, user, w).await.retry()?,
            None => false,
        };
        if !owns {
            self.refuse("Only an owner of the agent's workspace can unbind it.")
                .await?;
            return Ok(outcome("unbind_forbidden"));
        }
        // FIX-112: deactivating a binding commits with its audit row.
        let mut tx = audit::begin(self.state).await.retry()?;
        space_bindings::deactivate(&mut *tx, b.id).await.retry()?;
        let agent = aurora_db::repo::agents::get(pool, b.agent_id)
            .await
            .retry()?;
        let mut ev = AuditEvent::new(
            AuditActor::system(self.ctx.integ.connector_id.clone()).with_source("channel"),
            "space_binding.delete",
            Outcome::Success,
        )
        .target("space_binding", b.agent_id)
        .metadata(json!({
            "integration_id": self.ctx.id(),
            "space_ref": self.c.space.reference,
            "agent_id": b.agent_id,
            "user_id": user,
            "via": "channel"
        }));
        // The row names an agent: the agent's organization's log.
        if let Some(a) = &agent {
            ev = ev.org(a.org_id).workspace(a.workspace_id);
        }
        audit::insert_tx(&mut tx, &ev)
            .await
            .map_err(|e| InboxError::Retry(e.to_string()))?;
        tx.commit()
            .await
            .map_err(|e| InboxError::Retry(e.to_string()))?;
        self.reply("Unbound. Re-binding needs an owner again.")
            .await?;
        Ok(outcome("unbound"))
    }

    /// `approve <code>` / `deny <code>`: the code is `cards::approval_code` (S-12: base32 of the
    /// first 40 bits of sha256(id)); only approvals of conversations that live in this space are candidates,
    /// and the caller needs a user link and `can_approve` (the access law; phase 2, RFE-012).
    async fn decide(&self, args: &str, approve: bool) -> Result<Value, InboxError> {
        let pool = &self.state.pool;
        let Some(user) = self.user().await? else {
            return Ok(outcome("link_prompt"));
        };
        let code = args.trim();
        if code.is_empty() {
            self.refuse("Which approval? Use `approve <code>` or `deny <code>`.")
                .await?;
            return Ok(outcome("code_missing"));
        }
        // FIX-112: the code is looked up in SQL (a pending approval of any age is found); a string
        // that is not a code matches nothing.
        let prefix = approval_code_prefix(code);
        let mut matches = Vec::new();
        for a in match &prefix {
            Some(p) => approvals::list_pending_by_code(pool, user, p, 50)
                .await
                .retry()?,
            None => Vec::new(),
        } {
            let Some(conv) = a.conversation_id else {
                continue;
            };
            // As a card click (§5.5): the integration serves the subject's organization.
            if approval_code_matches(a.id, code)
                && thread_links::exists_in_space(pool, conv, self.ctx.id(), &self.c.space.reference)
                    .await
                    .retry()?
                && integrations::served(pool, self.ctx.id(), a.org_id)
                    .await
                    .retry()?
            {
                matches.push(a);
            }
        }
        if matches.is_empty() && prefix.is_some() {
            // Phase 2, RFE-012: a plain member who can see the approval is told why nothing happened.
            for a in approvals::list_pending_undecidable_by_code(
                pool,
                user,
                prefix.as_ref().map_or(&[][..], |p| &p[..]),
                50,
            )
            .await
            .retry()?
            {
                let Some(conv) = a.conversation_id else {
                    continue;
                };
                if approval_code_matches(a.id, code)
                    && thread_links::exists_in_space(
                        pool,
                        conv,
                        self.ctx.id(),
                        &self.c.space.reference,
                    )
                    .await
                    .retry()?
                    && integrations::served(pool, self.ctx.id(), a.org_id)
                        .await
                        .retry()?
                {
                    self.refuse("Only approvers can decide this.").await?;
                    return Ok(outcome("approver_required"));
                }
            }
        }
        let [a] = matches.as_slice() else {
            let msg = if matches.is_empty() {
                "I found no pending approval with that code that you may decide here."
            } else {
                "That code matches several approvals; please decide them in the dashboard."
            };
            self.refuse(msg).await?;
            return Ok(outcome(if matches.is_empty() {
                "approval_not_found"
            } else {
                "approval_ambiguous"
            }));
        };
        // (P6-CARD-4) The typed command allows only what a card in this space could show whole.
        let shared = self.c.space.kind.as_str() != "dm";
        if approve && !super::cards::build::chat_rows(&a.summary, shared).whole() {
            self.refuse(super::cards::build::NOT_WHOLE).await?;
            return Ok(outcome("not_whole"));
        }
        let mut tx = audit::begin(self.state).await.retry()?;
        // The conversation and its task before the approval row, as every decision takes them.
        let conversations: Vec<Uuid> = a.conversation_id.into_iter().collect();
        crate::domains::peer_tasks::service::lock_for_writes_in(&mut tx, &conversations)
            .await
            .retry()?;
        let done = approvals::decide(
            &mut tx,
            a.id,
            approve,
            user,
            "channel",
            self.state.ops().approvals.park.resume_window_secs,
        )
        .await
        .retry()?;
        let Some(done) = done else {
            self.refuse("That approval has already been resolved.")
                .await?;
            return Ok(outcome("already_decided"));
        };
        // (P4-011B-2) A parked approval's follow-up is part of the decision transaction.
        crate::domains::approvals::resume::after_decide(
            &mut tx,
            self.state,
            std::slice::from_ref(&done),
            approve,
        )
        .await
        .retry()?;
        // RFE-008: the decision commits with its audit row; an audit failure retries the event.
        audit::commit_critical(
            tx,
            &AuditEvent::new(
                AuditActor::system(self.ctx.integ.connector_id.clone()).with_source("channel"),
                "approval.decide",
                Outcome::Success,
            )
            .org(done.org_id)
            .workspace(done.workspace_id)
            .target("approval", done.id)
            .metadata(json!({"decision": if approve {"approved"} else {"denied"}, "via": "channel", "user_id": user})),
        )
        .await
        .retry()?;
        self.reply(if approve { "Approved." } else { "Denied." })
            .await?;
        Ok(outcome(if approve { "approved" } else { "denied" }))
    }
}

async fn link_prompt(cmd: &Cmd<'_>, conn: &mut PgConnection) -> Result<(), InboxError> {
    super::inbox::send_link_prompt(
        cmd.state,
        cmd.ctx,
        conn,
        &cmd.sender,
        &cmd.c.space,
        cmd.thread(),
        &cmd.c.user_ref,
        None,
        None,
        format!("link:{}", cmd.row.event_id),
    )
    .await
}
