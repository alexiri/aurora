//! Card builders per subject (docs/13 §5.6). All untrusted text goes through the card
//! constructors, which wrap it as data.

use super::Minter;
use crate::domains::channels::card_requests::AgentChoice;
use aurora_channels::card::{Block, ButtonItem, ButtonStyle, Card, MAX_OPTIONS};
use aurora_channels::{ActionKind, Decision};
use aurora_core::{ApiError, sanitize};
use aurora_db::repo::action_approvals::ActionApprovalRow;
use aurora_db::repo::approvals::ApprovalRow;
use aurora_protocol::vocab::BoundedString;
use serde_json::Value;
use uuid::Uuid;

fn card(blocks: Vec<Block>) -> Result<Card, ApiError> {
    Card::new(blocks).map_err(|e| ApiError::internal(format!("card: {e}")))
}

fn blk<T>(r: Result<T, aurora_channels::CardError>) -> Result<T, ApiError> {
    r.map_err(|e| ApiError::internal(format!("card: {e}")))
}

fn decide_buttons(
    m: &Minter<'_>,
    subject: Uuid,
    mk: impl Fn(Decision) -> ActionKind,
    labels: (&str, &str),
) -> Result<Vec<ButtonItem>, ApiError> {
    Ok(vec![
        ButtonItem::new(
            labels.0,
            ButtonStyle::Primary,
            m.mint(subject, mk(Decision::Approve))?,
        ),
        ButtonItem::new(
            labels.1,
            ButtonStyle::Danger,
            m.mint(subject, mk(Decision::Deny))?,
        ),
    ])
}

/// (P6-CARD-3 review) The decide buttons of an approval card: both when the card shows every
/// row of the request, else only the refusal (no allow token is minted).
fn approval_buttons(
    m: &Minter<'_>,
    subject: Uuid,
    mk: impl Fn(Decision) -> ActionKind,
    labels: (&str, &str),
    whole: bool,
) -> Result<Vec<ButtonItem>, ApiError> {
    if whole {
        return decide_buttons(m, subject, mk, labels);
    }
    Ok(vec![ButtonItem::new(
        labels.1,
        ButtonStyle::Danger,
        m.mint(subject, mk(Decision::Deny))?,
    )])
}

/// The parked sentence of `13 §5.6`; the window is rounded up to whole minutes.
pub fn parked_sentence(resume_window_secs: u64) -> String {
    format!(
        "The agent has stopped waiting and will resume when this is approved (valid for {} min after approval).",
        resume_window_secs.div_ceil(60).max(1)
    )
}

/// (FIX-252) The extra facts of an approval raised in a peer task: its card at the origin
/// conversation says the receiving agent is waiting and who asked for it (the delegating agent's
/// label, never the requester's e-mail). The buttons follow the **requester's** rights at the
/// approval's (target) workspace: with `can_approve` the card offers Approve and Deny (the decide
/// route and the click handler re-check at decide time; being the requester grants nothing);
/// without, it says who can and offers Ask an approver and Cancel the task.
pub struct PeerOrigin {
    /// `<Agent name> (@handle)`, sanitized, of the agent the task was asked through.
    pub asked_for_by: String,
    /// The target workspace's name, for the "Ask an approver of …" line.
    pub workspace_name: String,
    /// Whether the requester has `can_approve` in the approval's workspace (read at post time;
    /// every decide is re-checked there).
    pub requester_may_decide: bool,
}

/// Gateway approval card: header, summary title (and fields in a 1:1 conversation), context,
/// Approve/Deny and, for batches with more than one approval, Approve all / Deny all.
///
/// D-178 (Q-R5-9): in a **shared** space (`shared`: every member of the channel sees the card, not
/// only people who may use the agent) the card carries the title, agent, rule and expiry only. The
/// request's details (method, host, path, body keys) are on the dashboard page the card links to.
///
/// (P4-011B-2, C-825) A **parked** approval's card adds the sentence of `13 §5.6` (`resume_window_secs`
/// is the instance's `approvals.park.resume_window_secs`); it carries no request detail, so D-192
/// is unchanged.
///
/// (FIX-252) A **peer** origin card (`peer`) says "<Agent> is waiting for your approval to <action>
/// (asked for by <agent>)" — the same facts as every approval card plus the delegating agent.
pub fn approval(
    m: &Minter<'_>,
    row: &ApprovalRow,
    shared: bool,
    resume_window_secs: u64,
    peer: Option<&PeerOrigin>,
) -> Result<Card, ApiError> {
    // (P5-UX-16, C-983) The same sentence as the dashboard's card: "<Agent> wants to <action>".
    let sentence = crate::domains::approvals::dto::Approval::from(row.clone()).sentence;
    let title = match peer {
        Some(p) => format!(
            "{} is waiting for your approval to {} (asked for by {})",
            sentence.agent.name, sentence.action, p.asked_for_by
        ),
        None => format!("{} wants to {}", sentence.agent.name, sentence.action),
    };
    let mut blocks = vec![Block::header("Approval needed"), Block::data(&title)];
    let mut fields: Vec<(String, String)> = row
        .summary
        .get("fields")
        .and_then(Value::as_array)
        .filter(|_| !shared)
        .map(|a| {
            a.iter()
                .filter_map(|f| {
                    Some((
                        f.get("label")?.as_str()?.to_owned(),
                        f.get("value")?.as_str()?.to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    // (P6-CARD-3) A chat card holds a limited number of rows: it never shows fewer than the
    // approval has without saying so.
    let left_out = fields
        .len()
        .saturating_sub(aurora_channels::card::MAX_FIELDS);
    fields.truncate(aurora_channels::card::MAX_FIELDS);
    if !fields.is_empty() {
        blocks.push(blk(Block::fields(
            fields.iter().map(|(l, v)| (l.as_str(), v.as_str())),
        ))?);
    }
    // (P6-CARD-3 review) Nobody approves what they could not read: a card that leaves rows out
    // offers only the refusal here; allowing is done on the approval page, which shows them all.
    let whole = left_out == 0;
    if !whole {
        blocks.push(Block::text(&format!(
            "Not everything is shown here: {left_out} more rows of this request are only on its approval page in Aurora. To allow it, read all of them and decide there."
        )));
    }
    let mut ctx = format!("Agent: {}", row.agent_name.as_deref().unwrap_or("unknown"));
    if let Some(rule) = &row.rule_name {
        ctx.push_str(&format!(" · Rule: {rule}"));
    }
    ctx.push_str(&format!(
        " · Expires {}",
        row.deadline.format("%Y-%m-%d %H:%M UTC")
    ));
    let mut items = Vec::new();
    match peer {
        // (FIX-252) The requester may decide: the same decide route as every card; the handler
        // re-checks `can_approve` at the approval's workspace at click time.
        Some(p) if p.requester_may_decide => {
            ctx.push_str(" · Needs an approver");
            items = approval_buttons(
                m,
                row.id,
                |decision| ActionKind::ApprovalDecide { decision },
                ("Approve", "Deny"),
                whole,
            )?;
        }
        // (FIX-252) The requester may not decide: the card says who can, links the approvals
        // page and offers Ask an approver and Cancel the task. Nobody gains a right.
        Some(p) => {
            ctx.push_str(&format!(
                " · Ask an approver of {}",
                sanitize::label(&p.workspace_name)
            ));
            items.push(ButtonItem::new(
                "Ask an approver",
                ButtonStyle::Primary,
                m.mint(row.id, ActionKind::PeerTaskAskApprover)?,
            ));
            items.push(ButtonItem::new(
                "Cancel the task",
                ButtonStyle::Danger,
                m.mint(row.id, ActionKind::PeerTaskCancel)?,
            ));
        }
        None => {
            ctx.push_str(" · Needs an approver");
            items = approval_buttons(
                m,
                row.id,
                |decision| ActionKind::ApprovalDecide { decision },
                ("Allow once", "Block"),
                whole,
            )?;
        }
    }
    blocks.push(Block::context(&ctx));
    if row.parked {
        blocks.push(Block::text(&parked_sentence(resume_window_secs)));
    }
    if let Some(batch) = &row.batch_id
        && row.batch_total.is_some_and(|total| total > 1)
    {
        // Allowing the batch allows this one too: not from a card that leaves rows out.
        items.extend(approval_buttons(
            m,
            row.id,
            |decision| ActionKind::ApprovalBatchDecide {
                batch_id: batch_uuid(batch),
                agent_id: row.agent_id,
                decision,
            },
            ("Allow all once", "Block all"),
            whole,
        )?);
    }
    blocks.push(blk(Block::buttons(items))?);
    card(blocks)
}

/// `batch_id` is free text on the approval; the token carries a stable UUID derived from it and
/// the router resolves the batch back through [`batch_uuid`] over the agent's pending rows.
pub fn batch_uuid(batch: &str) -> Uuid {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(batch.as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&d[..16]);
    Uuid::from_bytes(b)
}

pub fn action_approval(
    m: &Minter<'_>,
    row: &ActionApprovalRow,
    agent_label: &str,
) -> Result<Card, ApiError> {
    let ctx = format!(
        "Agent: {} · Action: {} · Expires {} · Needs an approver",
        agent_label,
        row.action_key,
        row.expires_at.format("%Y-%m-%d %H:%M UTC")
    );
    let buttons = decide_buttons(
        m,
        row.id,
        |decision| ActionKind::ActionApprovalDecide { decision },
        ("Approve", "Deny"),
    )?;
    card(vec![
        Block::header("Approval needed"),
        Block::data(&row.summary),
        Block::context(&ctx),
        blk(Block::buttons(buttons))?,
    ])
}

pub fn reach(
    m: &Minter<'_>,
    grant: Uuid,
    agent_label: &str,
    subject_label: &str,
) -> Result<Card, ApiError> {
    let buttons = decide_buttons(
        m,
        grant,
        |decision| ActionKind::ReachDecide { decision },
        ("Allow", "Block"),
    )?;
    card(vec![
        Block::header("Reach request"),
        Block::text("Someone wants to talk to an agent you own through this bot. Allow it?"),
        blk(Block::fields([
            ("Agent", agent_label),
            ("Requested by", subject_label),
        ]))?,
        blk(Block::buttons(buttons))?,
    ])
}

/// Longest option label the builder keeps (`sanitize::label`).
const OPTION_LABEL_MAX: usize = 80;

/// `Name (@handle) · Workspace` (FIX-230, D-473(d)). The builder bounds a label to 80 characters;
/// the workspace part is shortened first so the name and handle stay whole when they fit.
fn agent_option_label(name: &str, handle: &str, workspace: &str) -> String {
    let head = format!("{} (@{})", sanitize::label(name), sanitize::label(handle));
    let ws = sanitize::label(workspace);
    let sep = " · ";
    let head_len = head.chars().count();
    let ws_len = ws.chars().count();
    if head_len + sep.chars().count() + ws_len <= OPTION_LABEL_MAX {
        return format!("{head}{sep}{ws}");
    }
    // Room left for the workspace after the head and the separator, with an ellipsis.
    let room = OPTION_LABEL_MAX.saturating_sub(head_len + sep.chars().count());
    if room >= 2 {
        let kept: String = ws.chars().take(room - 1).collect();
        format!("{head}{sep}{}…", kept.trim_end())
    } else {
        // No room for the workspace: the builder's own bound keeps the start of the name.
        sanitize::label(&head)
    }
}

fn options(agents: &[AgentChoice]) -> Vec<(String, String)> {
    agents
        .iter()
        .take(MAX_OPTIONS)
        .map(|a| {
            let place = match &a.org_name {
                Some(org) => format!("{} · {org}", a.workspace_name),
                None => a.workspace_name.clone(),
            };
            (
                agent_option_label(&a.label, &a.handle, &place),
                a.agent_id.to_string(),
            )
        })
        .collect()
}

pub fn binding_choose(
    m: &Minter<'_>,
    card_id: Uuid,
    space_ref: &str,
    agents: &[AgentChoice],
) -> Result<Card, ApiError> {
    let allowed: Vec<Uuid> = agents
        .iter()
        .take(MAX_OPTIONS)
        .map(|a| a.agent_id)
        .collect();
    let token = m.mint(
        card_id,
        ActionKind::BindingChoose {
            space_ref: BoundedString::new(space_ref)
                .map_err(|_| ApiError::internal("space_ref too long"))?,
            allowed_agent_ids: allowed,
        },
    )?;
    card(vec![
        Block::header("Choose an agent"),
        Block::text("Which agent should answer in this space?"),
        blk(Block::select("Choose an agent", options(agents), token))?,
    ])
}

pub fn dm_default_choose(
    m: &Minter<'_>,
    card_id: Uuid,
    agents: &[AgentChoice],
) -> Result<Card, ApiError> {
    let allowed: Vec<Uuid> = agents
        .iter()
        .take(MAX_OPTIONS)
        .map(|a| a.agent_id)
        .collect();
    let token = m.mint(
        card_id,
        ActionKind::DmDefaultChoose {
            allowed_agent_ids: allowed,
        },
    )?;
    card(vec![
        Block::header("Choose an agent"),
        Block::text("Which agent should answer your direct messages?"),
        blk(Block::select("Choose an agent", options(agents), token))?,
    ])
}

/// Agent-link request card (docs/07 agent links): `side` is `a` or `b` of the ordered pair.
pub fn agent_link(
    m: &Minter<'_>,
    link: Uuid,
    side: &str,
    requester_label: &str,
    target_label: &str,
) -> Result<Card, ApiError> {
    let side = BoundedString::<32>::new(side).map_err(|_| ApiError::internal("side too long"))?;
    let buttons = decide_buttons(
        m,
        link,
        |decision| ActionKind::AgentLinkDecide {
            side: side.clone(),
            decision,
        },
        ("Allow", "Block"),
    )?;
    card(vec![
        Block::header("Agent link request"),
        blk(Block::fields([
            ("From", requester_label),
            ("To", target_label),
        ]))?,
        blk(Block::buttons(buttons))?,
    ])
}

/// Buttons for a running turn's status card (D-469(c), D-470, C-1156): **Stop** always; **Steer**
/// only when the agent's harness steers; **Send now** only when it declares `background_tool` and
/// does not steer. A button whose action cannot apply is never offered.
pub fn turn_controls(
    m: &Minter<'_>,
    turn: Uuid,
    subject: Uuid,
    tc: aurora_protocol::runner::TurnControls,
) -> Result<Block, ApiError> {
    let mut buttons = vec![ButtonItem::new(
        "Stop",
        ButtonStyle::Danger,
        m.mint(subject, ActionKind::TurnStop { turn_id: turn })?,
    )];
    if tc.steer {
        buttons.push(ButtonItem::new(
            "Steer",
            ButtonStyle::Default,
            m.mint(subject, ActionKind::FollowupSteer { turn_id: turn })?,
        ));
    } else if tc.background_tool {
        buttons.push(ButtonItem::new(
            "Send now",
            ButtonStyle::Default,
            m.mint(subject, ActionKind::FollowupSendNow { turn_id: turn })?,
        ));
    }
    blk(Block::buttons(buttons))
}

#[cfg(test)]
mod option_label_tests {
    use super::*;

    #[test]
    fn label_is_name_handle_workspace() {
        assert_eq!(
            agent_option_label("Daneel", "daneel", "Alex's workspace"),
            "Daneel (@daneel) · Alex's workspace"
        );
    }

    #[test]
    fn a_long_workspace_is_shortened_and_the_name_is_kept() {
        let ws = "W".repeat(200);
        let l = agent_option_label("Daneel", "daneel", &ws);
        assert!(l.starts_with("Daneel (@daneel) · W"), "{l}");
        assert!(l.ends_with('…'), "{l}");
        assert!(l.chars().count() <= OPTION_LABEL_MAX, "{l}");
        // The builder's own bound keeps it unchanged.
        assert_eq!(sanitize::label(&l), l);
    }

    #[test]
    fn a_very_long_name_keeps_its_start() {
        let l = agent_option_label(&"N".repeat(200), "h", "Ws");
        assert!(l.starts_with("NNNN"), "{l}");
        assert!(l.chars().count() <= OPTION_LABEL_MAX, "{l}");
    }
}
