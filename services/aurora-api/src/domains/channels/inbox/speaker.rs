//! Speaker resolution (docs/13 §5.1 step 4, §5.9) and the shared bits several handlers need.

use super::Retry;
use super::send::{self, Ctx};
use crate::app::AppState;
use crate::audit::{self, AuditActor, AuditEvent, Outcome};
use crate::domains::channels::links;
use crate::domains::channels::sign_in_link::{self, SignInLink};
use crate::domains::connectors::inbox::InboxError;
use aurora_core::sanitize;
use aurora_db::repo::{channel_integrations, identities, user_links, users};
use aurora_protocol::connector::{Sender, Space};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    /// A person with an Aurora user (linked now or before).
    User(Uuid),
    /// A bot author.
    Bot,
    /// A person with no link yet.
    NeedsLink,
}

/// Whether an org admin enabled verified-email auto-linking for the integration
/// (`config.verified_email_autolink`, default off; docs/13 §5.9, RFE-001).
pub fn autolink_enabled(config: &serde_json::Value) -> bool {
    config
        .get("verified_email_autolink")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Who a platform account is (docs/13 §5.1 step 4, §5.9), on every platform alike: an existing
/// link, else the verified-e-mail opt-in, else the SSO-username opt-in. Otherwise
/// [`Speaker::NeedsLink`]: the caller sends the sign-in link, or nothing where the platform has no
/// private channel.
pub async fn resolve_person(
    state: &AppState,
    ctx: &Ctx,
    user_ref: &str,
    email: Option<&str>,
    email_verified: bool,
    handle: Option<&str>,
) -> Result<Speaker, InboxError> {
    let pool = &state.pool;
    if let Some(l) = user_links::user_link_for(pool, ctx.id(), user_ref)
        .await
        .retry()?
    {
        return Ok(Speaker::User(l.user_id));
    }
    if let Some(s) = link_by_verified_email(state, ctx, user_ref, email, email_verified).await? {
        return Ok(s);
    }
    if let Some(s) = link_by_sso_username(state, ctx, user_ref, handle).await? {
        return Ok(s);
    }
    Ok(Speaker::NeedsLink)
}

/// Only when the integration opted in (`verified_email_autolink`), a person's
/// platform-verified email equal to a verified Aurora user's email links them
/// (`verified_email`), provided the platform reports it verified, the connector has
/// `email_verified`, and that user is an active member of the integration's org. `None`: this
/// path links nobody.
async fn link_by_verified_email(
    state: &AppState,
    ctx: &Ctx,
    user_ref: &str,
    email: Option<&str>,
    email_verified: bool,
) -> Result<Option<Speaker>, InboxError> {
    let pool = &state.pool;
    let method_ok = autolink_enabled(&ctx.integ.config)
        && matches!(
            ctx.caps.link_method(),
            aurora_channels::capability::LinkMethod::VerifiedEmail
        );
    let Some(email) = email.filter(|e| method_ok && email_verified && !e.trim().is_empty()) else {
        return Ok(None);
    };
    let Some(user) = users::find_by_email(pool, email).await.retry()? else {
        return Ok(None);
    };
    if user.email_verified_at.is_none() || user.disabled_at.is_some() {
        return Ok(None);
    }
    // An active member of an organization the integration serves (13 §5.14 *Linking*).
    let member = channel_integrations::is_member_of_served_org(pool, ctx.id(), user.id)
        .await
        .retry()?;
    if !member {
        return Ok(None);
    }
    let mut tx = pool.begin().await.retry()?;
    // (D-542) An agent's account is nobody's to link.
    if links::backs_an_agent(&mut tx, ctx.id(), user_ref)
        .await
        .retry()?
    {
        return Ok(None);
    }
    match user_links::insert(&mut *tx, ctx.id(), user_ref, user.id, "verified_email").await {
        Ok(link_id) => {
            tx.commit().await.retry()?;
            queue_lookup(state, ctx, link_id, user_ref).await;
            Ok(Some(Speaker::User(user.id)))
        }
        Err(aurora_db::DbError::UniqueViolation { .. }) => linked_now(state, ctx, user_ref).await,
        Err(e) => Err(InboxError::Retry(e.to_string())),
    }
}

/// (D-493(a), D-519(g), C-1183) The SSO-username auto-link: the integration's org admin opted in
/// and named the sign-in service, the connector sent the author's username, and **exactly one**
/// active member of the integration's org has that username at that provider. None or several
/// links nobody. The link and its critical audit row are one transaction.
async fn link_by_sso_username(
    state: &AppState,
    ctx: &Ctx,
    user_ref: &str,
    handle: Option<&str>,
) -> Result<Option<Speaker>, InboxError> {
    let Some((provider, user)) = sso_member(state, ctx.id(), &ctx.integ.config, handle)
        .await
        .retry()?
    else {
        return Ok(None);
    };
    let user = &user;
    let mut tx = audit::begin(state).await.retry()?;
    if links::backs_an_agent(&mut tx, ctx.id(), user_ref)
        .await
        .retry()?
    {
        return Ok(None);
    }
    let link_id =
        match user_links::insert(&mut *tx, ctx.id(), user_ref, *user, "sso_username").await {
            Ok(id) => id,
            Err(aurora_db::DbError::UniqueViolation { .. }) => {
                drop(tx);
                return linked_now(state, ctx, user_ref).await;
            }
            Err(e) => return Err(InboxError::Retry(e.to_string())),
        };
    let ev = AuditEvent::new(
        AuditActor::system(ctx.integ.connector_id.clone()).with_source("channel"),
        "user_link.create",
        Outcome::Success,
    )
    // The integration's own event: the instance log for an instance integration.
    .org_opt(ctx.integ.owner_org())
    .target("user_link", link_id)
    .metadata(json!({
        "via": "sso_username",
        "method": "sso_username",
        "provider": provider,
        "integration_id": ctx.id(),
        "platform_user_ref": user_ref,
        "user_id": user,
    }));
    audit::commit_critical(tx, &ev).await.retry()?;
    queue_lookup(state, ctx, link_id, user_ref).await;
    Ok(Some(Speaker::User(*user)))
}

/// (C-1183, 13 §5.14) **The SSO-username predicate**: with the integration's opt-in on and its
/// sign-in service configured, the **one** active member of a served organization whose username
/// there is `handle`, as `(provider, user)`. None or several: `None`. The auto-link links that
/// member; a regular account with such a username is that person's, never an agent's (D-542).
pub(crate) async fn sso_member<'a>(
    state: &AppState,
    integration: Uuid,
    config: &'a serde_json::Value,
    handle: Option<&str>,
) -> Result<Option<(&'a str, Uuid)>, aurora_db::DbError> {
    let Some(provider) = sso_autolink_provider(config) else {
        return Ok(None);
    };
    // The username is the handle without its sigil: nothing else is stripped or folded.
    let Some(username) = handle
        .map(|h| h.strip_prefix('@').unwrap_or(h))
        .filter(|u| !u.is_empty() && u.chars().count() <= 255)
    else {
        return Ok(None);
    };
    // A provider that was removed from the configuration names nobody.
    if crate::domains::oidc::service::provider(state, provider).is_err() {
        return Ok(None);
    }
    // "Exactly one" counts the active members of every served organization.
    let members =
        identities::active_members_by_username(&state.pool, provider, integration, username)
            .await?;
    Ok(match members.as_slice() {
        [user] => Some((provider, *user)),
        _ => None,
    })
}

/// The provider of the integration's SSO-username opt-in, when the switch is on.
fn sso_autolink_provider(config: &serde_json::Value) -> Option<&str> {
    if config
        .get("sso_username_autolink")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
    {
        return None;
    }
    config
        .get("identity_provider")
        .and_then(serde_json::Value::as_str)
        .filter(|p| !p.is_empty())
}

/// (FIX-193) Cache the person's handle: one queued lookup, best-effort.
async fn queue_lookup(state: &AppState, ctx: &Ctx, link_id: Uuid, user_ref: &str) {
    if let Ok(mut conn) = state.pool.acquire().await {
        crate::domains::channels::queue_handle_lookup(&mut conn, ctx.id(), link_id, user_ref).await;
    }
}

/// Linked concurrently (to this or another user): read what is there now.
async fn linked_now(
    state: &AppState,
    ctx: &Ctx,
    user_ref: &str,
) -> Result<Option<Speaker>, InboxError> {
    Ok(user_links::user_link_for(&state.pool, ctx.id(), user_ref)
        .await
        .retry()?
        .map(|l| Speaker::User(l.user_id)))
}

/// A person is prompted to link at most once per this long (FIX-112; docs/13 §5.9).
pub const LINK_PROMPT_INTERVAL_SECS: f64 = 10.0 * 60.0;

/// When each notice of one kind last went out, by key.
type NoticeTimes<K> =
    std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<K, std::time::Instant>>>;

static REFUSALS: NoticeTimes<(Uuid, Uuid, String)> = std::sync::OnceLock::new();
static NOT_SET_UP: NoticeTimes<(Uuid, String, String)> = std::sync::OnceLock::new();

/// Whether the "you can't talk to this agent yet" notice should go out now: at most one per
/// (integration, agent, person) per [`LINK_PROMPT_INTERVAL_SECS`] (FIX-112); records it when it
/// returns `true`. Per replica and not persisted: a restart only repeats a notice once.
pub fn refusal_due(integration: Uuid, agent: Uuid, person: &str) -> bool {
    notice_due(&REFUSALS, (integration, agent, person.to_owned()))
}

/// (13 §5.1 step 3) The same throttle for the shared bot's reply to a mention in a space with no
/// binding: at most one per (integration, space, person).
pub fn not_set_up_due(integration: Uuid, space: &str, person: &str) -> bool {
    notice_due(
        &NOT_SET_UP,
        (integration, space.to_owned(), person.to_owned()),
    )
}

fn notice_due<K: Eq + std::hash::Hash>(times: &NoticeTimes<K>, key: K) -> bool {
    let map = times.get_or_init(Default::default);
    let Ok(mut m) = map.lock() else { return true };
    let now = std::time::Instant::now();
    let interval = std::time::Duration::from_secs_f64(LINK_PROMPT_INTERVAL_SECS);
    if m.len() > 10_000 {
        m.retain(|_, t| now.duration_since(*t) < interval);
    }
    match m.get(&key) {
        Some(t) if now.duration_since(*t) < interval => false,
        _ => {
            m.insert(key, now);
            true
        }
    }
}

/// Creates a `link_requests` row and tells the person (privately) where to sign in. A person who
/// already has an unexpired, unused request made within [`LINK_PROMPT_INTERVAL_SECS`] gets neither
/// a new row nor another message (a `listen=all` channel or a hostile member cannot flood DMs).
#[allow(clippy::too_many_arguments)]
pub async fn send_link_prompt(
    state: &AppState,
    ctx: &Ctx,
    conn: &mut PgConnection,
    sender: &Sender,
    space: &Space,
    thread_ref: &str,
    user_ref: &str,
    platform_email: Option<&str>,
    platform_display_name: Option<&str>,
    dedupe: String,
) -> Result<(), InboxError> {
    let hint = platform_email.map(str::trim).filter(|e| !e.is_empty());
    let shown = platform_display_name
        .map(sanitize::label)
        .filter(|n| !n.is_empty());
    let made = sign_in_link::make(
        conn,
        &state.config.external_url,
        sign_in_link::Request {
            integration_id: ctx.id(),
            platform_user_ref: user_ref,
            email_hint: hint,
            display_name: shown.as_deref(),
            throttle_secs: Some(LINK_PROMPT_INTERVAL_SECS),
        },
    )
    .await
    .retry()?;
    let SignInLink::Made { url, .. } = made else {
        return Ok(());
    };
    let text = format!(
        "To work with agents here, link your Aurora account: {url} (the link works once, for 30 minutes)."
    );
    send::private(
        conn,
        ctx,
        sender,
        space,
        thread_ref,
        user_ref,
        send::Line::Info(&text),
        dedupe,
    )
    .await
    .retry()
    .map(|_| ())
}

/// The approval code (one implementation, decision S-12): see [`crate::domains::channels::cards::approval_code`].
pub fn approval_code(id: Uuid) -> String {
    crate::domains::channels::cards::approval_code(id)
}

/// (13 §5.14) A channel's "not set up" reply on an instance integration: it names nobody
/// (SEC-183 (3)).
pub fn nameless_not_set_up(state: &AppState) -> String {
    format!(
        "This channel isn't set up. An owner of an agent's workspace can set it up with `bind`, or from {}",
        state.config.external_url.trim_end_matches('/')
    )
}

/// Names for "ask X or Y to set this up" replies: the owners of `orgs`' workspaces. `None` (any
/// organization) is for an organization's own integration only.
pub async fn owner_names(
    state: &AppState,
    ctx: &Ctx,
    orgs: Option<&[Uuid]>,
) -> Result<String, InboxError> {
    let owners = aurora_db::repo::channel_presences::setup_owners(&state.pool, ctx.id(), orgs, 5)
        .await
        .retry()?;
    // Said in system lines: a name is only text there.
    let names: Vec<String> = owners
        .iter()
        .map(|(_, n)| sanitize::markdown_inert(n, 80))
        .collect();
    Ok(if names.is_empty() {
        "a workspace owner".to_owned()
    } else {
        names.join(", ")
    })
}

/// The five bytes (40 bits) a typed approval code encodes (the inverse of the base32 of
/// `cards::approval_code`), so the database can find the approval by `sha256(id)[..5]` instead of
/// the caller scanning a page of pending approvals. `None` for anything that is not a code.
pub fn approval_code_prefix(typed: &str) -> Option<[u8; 5]> {
    let mut bits: u64 = 0;
    let mut n = 0;
    for ch in typed.chars().filter(char::is_ascii_alphanumeric) {
        let v = match ch.to_ascii_uppercase() {
            c @ 'A'..='Z' => c as u64 - 'A' as u64,
            c @ '2'..='7' => c as u64 - '2' as u64 + 26,
            _ => return None,
        };
        bits = (bits << 5) | v;
        n += 1;
    }
    if n != 8 {
        return None;
    }
    let b = bits.to_be_bytes();
    Some([b[3], b[4], b[5], b[6], b[7]])
}

/// Whether a typed code names this approval (case-insensitive, spaces and dashes ignored).
pub fn approval_code_matches(id: Uuid, typed: &str) -> bool {
    let t: String = typed
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    t.len() == 8 && t == approval_code(id)
}
