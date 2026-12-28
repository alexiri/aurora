//! (FIX-234, D-477, C-1161) The self-grant notice. An administrator who gives themselves access
//! to a shared workspace they are not already a person of is audited critical
//! (`workspace_access.self_grant`, written by the route in the change's transaction) and every
//! other active own-right owner of the workspace is told — when there is none, every other
//! active org owner. One e-mail and one Web Push per recipient, no content: the fixed sentence
//! with names and the role, and a link to the workspace's People page.
//!
//! The routes that give a person access through their **direct** binding (add or raise; restore
//! or remove a suspended one, D-501) share [`require_session`], [`audit_tx`], [`recipients`]
//! and [`notify_committed`].

use crate::app::AppState;
use crate::audit::{self, AuditEvent};
use crate::domains::auth::mail::Mail;
use crate::http::auth::Caller;
use aurora_core::ApiError;
use aurora_core::sanitize::label as name;
use aurora_db::DbError;
use axum::http::StatusCode;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

/// A self-grant needs a signed-in session, never an API key.
pub fn require_session(c: &Caller) -> Result<(), ApiError> {
    if c.is_session() {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::FORBIDDEN,
        "session_required",
        "Adding yourself to a workspace needs a signed-in session, not an API key.",
    ))
}

/// The critical `workspace_access.self_grant` row of a caller's own direct binding, in the
/// change's transaction (which the change's own row commits as critical). `via` says which act
/// gave the access (`user`, `restore`, `remove`).
pub async fn audit_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    c: &Caller,
    org: Uuid,
    ws: Uuid,
    role: &str,
    via: &str,
) -> Result<(), ApiError> {
    let ev = AuditEvent::by(c, "workspace_access.self_grant")
        .org(org)
        .workspace(ws)
        .target("user", c.user_id)
        .metadata(json!({"role": role, "via": via}));
    audit::insert_tx(tx, &ev).await?;
    Ok(())
}

/// Tells `people` (read by [`recipients`] in the change's transaction) after the change
/// committed. It runs on [`AppState::notices`], not in the request: call it with no `.await`
/// after the commit, so that a request dropped from then on loses no notice. One dropped while
/// the commit itself is in flight can still commit and tell nobody. A notice that fails is
/// logged and the change stands.
pub fn notify_committed(
    state: &AppState,
    org: Uuid,
    ws: Uuid,
    actor: &Caller,
    role: &str,
    people: Recipients,
) {
    let (state, actor, role) = (state.clone(), actor.user_id, role.to_owned());
    state.notices.clone().spawn(async move {
        if let Err(e) = notify_for_user(&state, org, ws, actor, &role, people).await {
            tracing::error!(
                error = %e,
                workspace = %ws,
                "self-grant notice after the change failed; the change stands"
            );
        }
    });
}

/// One person to tell.
struct Recipient {
    user_id: Uuid,
    email: String,
}

/// The people a self-grant notice goes to.
#[derive(Default)]
pub struct Recipients(Vec<Recipient>);

/// The other active own-right owners of the workspace; when there is none, the other active
/// org owners (C-1161). People tables only (the `own_workspace_access` view). Called in the
/// change's transaction, so that whoever changes right after it does not alter who is told.
pub async fn recipients(
    conn: &mut PgConnection,
    org: Uuid,
    ws: Uuid,
    actor: &Caller,
) -> Result<Recipients, ApiError> {
    let actor = actor.user_id;
    let own: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT o.user_id, u.email::text \
         FROM own_workspace_access o \
         JOIN org_members m ON m.org_id = o.org_id AND m.user_id = o.user_id \
                              AND m.status = 'active' \
         JOIN users u ON u.id = o.user_id AND u.disabled_at IS NULL \
         WHERE o.workspace_id = $1 AND o.role = 'owner' AND o.user_id <> $2 \
         ORDER BY u.display_name, o.user_id",
    )
    .bind(ws)
    .bind(actor)
    .fetch_all(&mut *conn)
    .await
    .map_err(DbError::from)?;
    if !own.is_empty() {
        return Ok(Recipients(
            own.into_iter()
                .map(|(user_id, email)| Recipient { user_id, email })
                .collect(),
        ));
    }
    let org_owners: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT m.user_id, u.email::text \
         FROM org_members m \
         JOIN users u ON u.id = m.user_id AND u.disabled_at IS NULL \
         WHERE m.org_id = $1 AND m.role = 'owner' AND m.status = 'active' \
           AND m.user_id <> $2 \
         ORDER BY u.display_name, m.user_id",
    )
    .bind(org)
    .bind(actor)
    .fetch_all(conn)
    .await
    .map_err(DbError::from)?;
    Ok(Recipients(
        org_owners
            .into_iter()
            .map(|(user_id, email)| Recipient { user_id, email })
            .collect(),
    ))
}

/// The fixed sentence (C-1161): "<Name> (organization admin) gave themselves <role> access to
/// <Workspace>." The org role says which administrator acted.
fn sentence(actor_name: &str, org_role: &str, role: &str, ws_name: &str) -> String {
    format!(
        "{} ({}) gave themselves {} access to {}.",
        name(actor_name),
        org_role,
        role,
        name(ws_name)
    )
}

/// The People page of the workspace (C-1161's link), as a dashboard path: the push carries it
/// as it is (the service worker accepts nothing else), the e-mail prefixes the external URL.
fn people_path(org_slug: &str, ws_slug: &str) -> String {
    format!("/o/{org_slug}/w/{ws_slug}/people")
}

/// Tell the owners. Fire-and-forget per recipient (a failed send is logged, as in the other
/// notifiers); called after the self-grant's transaction committed.
#[allow(clippy::too_many_arguments)]
async fn notify(
    state: &AppState,
    people: Recipients,
    org_slug: &str,
    ws_slug: &str,
    ws_name: &str,
    actor_name: &str,
    org_role: &str,
    role: &str,
) {
    let people = people.0;
    if people.is_empty() {
        return;
    }
    let text = sentence(actor_name, org_role, role, ws_name);
    let path = people_path(org_slug, ws_slug);
    let link = format!("{}{path}", state.config.external_url.trim_end_matches('/'));
    for p in &people {
        let mail = Mail::new(
            &p.email,
            &format!(
                "{} gave themselves access to {}",
                name(actor_name),
                name(ws_name)
            ),
            &format!(
                "{text}\n\nOpen the workspace's People page to review it. You need to be signed \
                 in to manage it."
            ),
            &link,
        );
        if let Err(e) = state.mailer.send(mail).await {
            tracing::error!(error = %e, "self-grant e-mail send failed");
        }
        crate::domains::push::deliver::notify_self_grant(state, p.user_id, &text, &path).await;
    }
}

/// Fetches the names, slugs and the actor's org role, then sends.
async fn notify_for_user(
    state: &AppState,
    org: Uuid,
    ws: Uuid,
    actor: Uuid,
    role: &str,
    people: Recipients,
) -> Result<(), ApiError> {
    let (org_slug, ws_slug, ws_name): (String, String, String) = sqlx::query_as(
        "SELECT o.slug, w.slug, w.name FROM workspaces w \
         JOIN organizations o ON o.id = w.org_id WHERE w.id = $1",
    )
    .bind(ws)
    .fetch_one(&state.pool)
    .await
    .map_err(DbError::from)?;
    let (actor_name,): (String,) = sqlx::query_as("SELECT display_name FROM users WHERE id = $1")
        .bind(actor)
        .fetch_one(&state.pool)
        .await
        .map_err(DbError::from)?;
    let org_role = aurora_db::authz::effective_org_role(&state.pool, actor, org)
        .await?
        .map(|r| r.as_str())
        .unwrap_or("admin")
        .to_owned();
    notify(
        state,
        people,
        &org_slug,
        &ws_slug,
        &ws_name,
        &actor_name,
        &org_role,
        role,
    )
    .await;
    Ok(())
}
