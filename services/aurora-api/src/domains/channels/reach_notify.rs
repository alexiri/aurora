//! Telling a workspace's owners about a reach request where the platform has no private channel
//! (docs/13 §5.1 step 5, C-1182, D-495(c)): an e-mail and a push to each of the workspace's own
//! owners (an organization admin's administrative role does not count). The request itself is in
//! the dashboard. Nothing the person wrote is in either message, and nothing the platform says
//! about them: only the name Aurora has for the user their account is linked to.

use crate::app::AppState;
use crate::domains::auth::mail::Mail;
use aurora_core::{ApiError, sanitize};
use aurora_db::DbError;
use aurora_db::repo::agents::AgentRow;
use aurora_db::repo::users;
use uuid::Uuid;

const OWNERS_MAX: i64 = 50;

/// E-mail and push for a new (or reopened) reach request of `agent`, from the user `person`.
pub async fn tell_owners(
    state: &AppState,
    agent: &AgentRow,
    person: Option<Uuid>,
) -> Result<(), ApiError> {
    let who = match person {
        Some(id) => users::find_by_id(&state.pool, id)
            .await?
            .map(|u| u.display_name),
        None => None,
    };
    let Some((org_slug, ws_slug, ws_name)) = sqlx::query_as::<_, (String, String, String)>(
        "SELECT o.slug, w.slug, w.name FROM workspaces w
           JOIN organizations o ON o.id = w.org_id WHERE w.id = $1",
    )
    .bind(agent.workspace_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(DbError::from)?
    else {
        return Ok(());
    };
    let owners: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT u.id, u.email::text FROM own_workspace_access a
           JOIN users u ON u.id = a.user_id AND u.disabled_at IS NULL
          WHERE a.workspace_id = $1 AND a.role = 'owner'
          ORDER BY u.id LIMIT $2",
    )
    .bind(agent.workspace_id)
    .bind(OWNERS_MAX)
    .fetch_all(&state.pool)
    .await
    .map_err(DbError::from)?;
    let agent_name = sanitize::label(&agent.name);
    let who = sanitize::label(who.as_deref().unwrap_or_default());
    let who = if who.is_empty() { "Someone" } else { &who };
    let title = format!("{who} asks to reach {agent_name}");
    let path = format!(
        "/o/{org_slug}/w/{ws_slug}/agents/{}?tab=channels",
        agent.handle
    );
    let link = format!("{}{path}", state.config.external_url.trim_end_matches('/'));
    // `approvals.email_notifications = false` switches the e-mails about waiting decisions off.
    let mail_on = state.ops().approvals.email_notifications;
    for (user, email) in owners {
        if mail_on {
            let mail = Mail::new(
                &email,
                &title,
                &format!(
                    "{who} tagged {agent_name} of the workspace \"{}\" but cannot talk to it yet. \
                     Nothing they wrote reached the agent. Open the agent to let them in or not. \
                     You need to be signed in to decide.",
                    sanitize::label(&ws_name)
                ),
                &link,
            );
            if let Err(e) = state.mailer.send(mail).await {
                tracing::error!(error = %e, "reach request e-mail send failed");
            }
        }
        crate::domains::push::deliver::notify_reach_request(state, user, &title, &path).await;
    }
    Ok(())
}
