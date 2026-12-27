//! One served integration: its Mattermost client, caches, event emission, the
//! WebSocket loop with catch-up, and the inbound event handlers (docs/20 §Transport).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use aurora_connector_sdk::{EventAck, EventSink, IntegrationHandle};
use aurora_protocol::connector::{
    BotMembership, CommandInvoked, EventKind, InboundEvent, Integration, MessageChanged, OpError,
    Presence, PresenceOrigin, PresenceRemoved, PresenceRemovedReason, ReactionAdded, Space,
};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{Mm, R, is_mm_id};
use crate::events::{
    Bots, MmChannel, MmFileInfo, MmPost, MmTeam, MmUser, WsEvent, command_from_text, dedupe_posts,
    location, mentioned_channel_names, mentioned_usernames, message_posted, now_ms, rfc3339_ms,
    space,
};
use crate::lanes::Lanes;
use crate::render::{Lookups, MentionRefs};
use crate::ws::{WsConn, WsError};

const USER_TTL: Duration = Duration::from_secs(300);
const CHANNEL_TTL: Duration = Duration::from_secs(600);
/// `~name` lookups and the private-channel membership answers (FIX-219).
const CHANNEL_NAME_TTL: Duration = Duration::from_secs(60);
/// Most entries each of the `~name` and membership caches holds (FIX-219).
const CHANNEL_CACHE_MAX: usize = 1024;

/// Inserts into a one-minute cache: expired entries are dropped first, and a map still at
/// [`CHANNEL_CACHE_MAX`] is cleared, so distinct names cannot grow it without bound.
fn insert_bounded<K: std::hash::Hash + Eq, V>(
    map: &mut HashMap<K, (Instant, V)>,
    key: K,
    value: V,
) {
    map.retain(|_, (at, _)| at.elapsed() < CHANNEL_NAME_TTL);
    if map.len() >= CHANNEL_CACHE_MAX && !map.contains_key(&key) {
        map.clear();
    }
    map.insert(key, (Instant::now(), value));
}
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Catch-up reads a channel this many posts at a time, for at most this many pages: 10 000 posts
/// per channel (docs/20 §Transport).
const CATCHUP_PER_PAGE: usize = 200;
const CATCHUP_MAX_PAGES: usize = 50;

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A dedicated bot of the integration (MM-002 provisions them; here they are
/// only used as senders and for the echo guard).
#[derive(Debug, Clone)]
pub struct PresenceBot {
    pub token: String,
    pub user_id: String,
    pub username: String,
    /// (C-1233) An existing account whose token a person pasted: checked again whenever its
    /// socket opens and with the token checks.
    pub pasted: bool,
    pub credentials_version: u64,
}

/// What a pasted account's token says of the account now.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Standing {
    Fine,
    /// No longer one an agent may have.
    Refused(PresenceRemovedReason),
    /// The token is dead.
    Dead,
    /// The platform did not say.
    Unknown,
}

/// The parts of an integration that change on `update_integration`.
#[derive(Debug, Clone)]
pub struct Dynamic {
    pub bot_token: String,
    pub admin_token: Option<String>,
    pub command_token: Option<String>,
    pub credentials_version: u64,
    pub caps: BTreeSet<String>,
    pub bot_id: String,
    pub bot_username: String,
    pub presences: HashMap<Uuid, PresenceBot>,
}

/// Deployment settings shared by all integrations of this process.
#[derive(Debug, Clone)]
pub struct Settings {
    /// `https://…` URL Mattermost reaches this connector at (no trailing slash).
    pub public_url: Option<String>,
    /// Key of the interactive-action signatures.
    pub hmac_key: Vec<u8>,
    pub catchup_window: Duration,
    /// Base URL of the Aurora API (the only origin avatars are fetched from).
    pub api_url: Option<String>,
    /// How often a socket's token is checked with a REST call: Mattermost keeps a
    /// socket open after its token is revoked.
    pub token_check: Duration,
    /// Test profile: declare only these capabilities.
    pub capabilities: Option<Vec<String>>,
    pub test_control: bool,
    /// Which addresses the tenant-supplied server URL may point at (docs/20 §Platform URL).
    pub net: crate::api::NetPolicy,
}

impl Settings {
    pub fn actions_url(&self) -> Option<String> {
        self.public_url
            .as_ref()
            .map(|u| format!("{}/mm/actions", u.trim_end_matches('/')))
    }
}

/// (FIX-209, D-446) Whether two URLs have the same origin (scheme, host, port).
pub fn same_origin(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a.trim()), reqwest::Url::parse(b.trim())) {
        (Ok(a), Ok(b)) => a.origin() == b.origin() && a.host_str().is_some(),
        _ => false,
    }
}

impl Settings {
    /// The callback address as seen by an integration on `server_url`: `None` when it is that
    /// Mattermost server's own address, where no callback can ever arrive.
    pub fn actions_url_for(&self, server_url: &str) -> Option<String> {
        let url = self.actions_url()?;
        if same_origin(&url, server_url) {
            None
        } else {
            Some(url)
        }
    }
}

pub struct Integ {
    pub id: Uuid,
    pub org_id: Uuid,
    pub mm: Mm,
    pub team_id: String,
    pub dynamic: RwLock<Dynamic>,
    pub sink: EventSink,
    pub handle: IntegrationHandle,
    pub settings: Settings,
    users: Mutex<HashMap<String, (Instant, MmUser)>>,
    names: Mutex<HashMap<String, (Instant, Option<MmUser>)>>,
    /// `@name` → user / group / neither (D-271(c)).
    mention_names: crate::mentions::NameCache,
    channels: Mutex<HashMap<String, (Instant, MmChannel)>>,
    /// Member counts (docs/20 §Member counts).
    counts: Mutex<crate::stats::Counts>,
    /// The team's names, for permalinks (a failed read too, for a minute).
    team: Mutex<Option<(Instant, Option<MmTeam>)>>,
    /// `~name` (lowercase) → channel of the team, or none (negative answers included).
    channel_names: Mutex<HashMap<String, (Instant, Option<MmChannel>)>>,
    /// `(channel id, user id)` → is the user a member (private channels only).
    memberships: Mutex<HashMap<(String, String), (Instant, bool)>>,
    ready: AtomicBool,
    catching_up: AtomicBool,
    /// Bots this connector disabled itself (`presence.deprovision`): their
    /// `user_updated` is not a `presence.removed`.
    retired: Mutex<HashSet<String>>,
    /// (C-1233) Pasted accounts found to be no longer an agent's to have, by presence and
    /// credential version: not used again until the core serves newer credentials.
    refused: Mutex<HashSet<(Uuid, u64)>>,
    /// (C-1233) Pasted accounts whose check has passed, by presence and credential version.
    /// Until a pasted account is here its token is used for nothing but the check.
    cleared: Mutex<HashSet<(Uuid, u64)>>,
    /// Dedicated bots with a running socket task: presence id → token it uses.
    bot_sockets: Mutex<HashMap<Uuid, String>>,
    /// Bumped whenever the presences change (wakes the per-bot socket tasks).
    bots_gen: tokio::sync::watch::Sender<u64>,
    /// `(kind, channel, user)` of recent membership events: the same change is seen
    /// on every bot's socket.
    recent_membership: Mutex<HashMap<String, (Instant, Option<Uuid>)>>,
    /// Per-channel ordered handling of socket events (docs/20 §Event ordering).
    lanes: Lanes<(WsEvent, Option<Uuid>)>,
    /// The "is typing…" refreshers of running turns (`status.set`, FIX-158).
    pub typing: crate::typing::Typing,
}

/// Capabilities left after the integration's own narrowing (`config._capabilities`).
pub fn effective_caps(declared: &BTreeSet<String>, config: &Value) -> BTreeSet<String> {
    let mut caps = declared.clone();
    if let Some(n) = config.get("_capabilities").and_then(Value::as_object) {
        // (C-1233) A narrowing stored before `presence_provision` existed said "no admin
        // token" with `presence_dedicated: false`: it narrows creating bots only.
        let before_provision = declared.contains("legacy_dedicated_narrowing")
            && declared.contains("presence_provision")
            && !n.contains_key("presence_provision")
            && n.get("presence_dedicated") == Some(&Value::Bool(false));
        for (name, v) in n {
            let on = v.as_bool().unwrap_or_else(|| v.is_object());
            let name = if before_provision && name == "presence_dedicated" {
                "presence_provision"
            } else {
                name.as_str()
            };
            if !on {
                caps.remove(name);
            }
        }
    }
    caps
}

tokio::task_local! {
    /// (SEC-185 (1)) The dedicated bot whose own work is being done: an event that arrived on
    /// its WebSocket, or an operation it sends.
    static ACTING: Uuid;
}

/// Runs `work` as the dedicated bot `presence`'s own (`None`: the shared bot's, or nobody's).
/// Only inside it may [`Integ::read`] use that bot's token.
pub(crate) async fn as_presence<T>(
    presence: Option<Uuid>,
    work: impl std::future::Future<Output = T>,
) -> T {
    match presence {
        Some(p) => ACTING.scope(p, work).await,
        None => work.await,
    }
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn presence_bots(presences: &[Presence]) -> HashMap<Uuid, PresenceBot> {
    presences
        .iter()
        .filter_map(|p| {
            let token = p
                .credentials
                .as_ref()
                .and_then(|c| str_field(c, "token").or_else(|| str_field(c, "bot_token")))?;
            Some((
                p.id,
                PresenceBot {
                    token,
                    user_id: p.platform_user_ref.clone()?,
                    username: p.handle.clone().unwrap_or_default(),
                    pasted: p.origin == Some(PresenceOrigin::Pasted),
                    credentials_version: p.credentials_version.unwrap_or(0),
                },
            ))
        })
        .collect()
}

impl Integ {
    /// Builds the integration from the core's `config` entry.
    pub fn from_config(
        integration: &Integration,
        presences: &[Presence],
        declared: &BTreeSet<String>,
        sink: EventSink,
        handle: IntegrationHandle,
        settings: Settings,
    ) -> Result<Self, String> {
        let server =
            str_field(&integration.config, "server_url").ok_or("config.server_url missing")?;
        let mm = Mm::with_policy(&server, &settings.net)?;
        let bot_token = str_field(&integration.credentials, "bot_token")
            .ok_or("credentials.bot_token missing")?;
        let bot = integration
            .shared_bot
            .as_ref()
            .ok_or("integration has no shared bot")?;
        let team_id = integration
            .tenant_ref
            .rsplit_once('/')
            .map(|(_, t)| t.to_owned())
            .filter(|t| !t.is_empty())
            .ok_or("tenant_ref has no team id")?;
        let dynamic = Dynamic {
            bot_token,
            admin_token: str_field(&integration.credentials, "admin_token"),
            command_token: str_field(&integration.credentials, "command_token"),
            credentials_version: integration.credentials_version,
            caps: effective_caps(declared, &integration.config),
            bot_id: bot.platform_user_ref.clone(),
            bot_username: bot.handle.clone(),
            presences: presence_bots(presences),
        };
        if let Some(url) = settings.actions_url()
            && settings.actions_url_for(&server).is_none()
        {
            tracing::warn!(
                actions_url = %url,
                integration = %integration.id,
                "callback address points at the Mattermost server itself: buttons and /aurora are disabled"
            );
        }
        Ok(Self {
            id: integration.id,
            org_id: integration.org_id,
            mm,
            team_id,
            dynamic: RwLock::new(dynamic),
            sink,
            handle,
            settings,
            users: Mutex::new(HashMap::new()),
            names: Mutex::new(HashMap::new()),
            mention_names: crate::mentions::NameCache::default(),
            channels: Mutex::new(HashMap::new()),
            counts: Mutex::default(),
            team: Mutex::default(),
            channel_names: Mutex::new(HashMap::new()),
            memberships: Mutex::new(HashMap::new()),
            ready: AtomicBool::new(false),
            catching_up: AtomicBool::new(false),
            retired: Mutex::new(HashSet::new()),
            refused: Mutex::new(HashSet::new()),
            cleared: Mutex::new(HashSet::new()),
            bot_sockets: Mutex::new(HashMap::new()),
            bots_gen: tokio::sync::watch::channel(0).0,
            recent_membership: Mutex::new(HashMap::new()),
            lanes: Lanes::default(),
            typing: crate::typing::Typing::default(),
        })
    }

    pub fn update(
        &self,
        integration: &Integration,
        presences: &[Presence],
        declared: &BTreeSet<String>,
    ) {
        let mut d = self.dynamic.write().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = str_field(&integration.credentials, "bot_token") {
            d.bot_token = t;
        }
        d.admin_token = str_field(&integration.credentials, "admin_token");
        d.command_token = str_field(&integration.credentials, "command_token");
        d.credentials_version = integration.credentials_version;
        d.caps = effective_caps(declared, &integration.config);
        d.presences = presence_bots(presences);
        let refused = lock(&self.refused);
        d.presences
            .retain(|id, p| !refused.contains(&(*id, p.credentials_version)));
    }

    /// Where this integration's buttons and `/aurora` call back; `None` when no public URL is set
    /// or it points at this integration's own Mattermost server (FIX-209).
    pub fn actions_url(&self) -> Option<String> {
        self.settings.actions_url_for(self.mm.base())
    }

    /// The configured callback address is the Mattermost server itself.
    pub fn callback_is_server(&self) -> bool {
        self.settings.actions_url().is_some() && self.actions_url().is_none()
    }

    pub fn snapshot(&self) -> Dynamic {
        self.dynamic
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn retire_bot(&self, user_id: &str) {
        lock(&self.retired).insert(user_id.to_owned());
    }

    /// GET with the shared bot's token; a bot that is not in the channel (a DM of a
    /// dedicated bot) gets 403/404, which the admin token can still read. Without one, only
    /// the dedicated bot whose own work this is reads with its own token (SEC-185 (1)).
    pub async fn read(&self, path: &str, q: &[(&str, &str)]) -> R<Value> {
        self.read_from(path, q).await.map(|(v, _)| v)
    }

    /// [`Integ::read`], and whether what was read may enter the integration's caches: not what
    /// only a dedicated bot's own token could read, which is for that bot's work alone.
    async fn read_from(&self, path: &str, q: &[(&str, &str)]) -> R<(Value, bool)> {
        let d = self.snapshot();
        match self.mm.get_q(&d.bot_token, path, q).await {
            Err(e) if refused_to_see(&e) => match &d.admin_token {
                Some(a) => self.mm.get_q(a, path, q).await.map(|v| (v, true)),
                None => match self.acting_token(&d) {
                    Some(t) => match self.mm.get_q(&t, path, q).await {
                        Ok(v) => Ok((v, false)),
                        Err(_) => Err(e),
                    },
                    None => Err(e),
                },
            },
            other => other.map(|v| (v, true)),
        }
    }

    /// (C-1233, SEC-185 (1)) **The one place a dedicated bot's token is taken to read in the
    /// shared bot's stead**, when there is no admin token: only the bot [`as_presence`] names,
    /// so a bot's token serves its own events and operations (its direct messages, a private
    /// channel only it is in, the files and history of its own conversation) and never another
    /// presence's or the shared bot's.
    fn acting_token(&self, d: &Dynamic) -> Option<String> {
        if d.admin_token.is_some() {
            return None;
        }
        let acting = ACTING.try_with(|p| *p).ok()?;
        d.presences
            .get(&acting)
            .filter(|p| self.may_use(acting, p))
            .map(|p| p.token.clone())
    }

    /// (C-1233, SEC-185 (1)) Whether a dedicated bot's token may be used: a created bot's
    /// always; a pasted account's only once its check has passed.
    pub(crate) fn may_use(&self, presence: Uuid, bot: &PresenceBot) -> bool {
        !bot.pasted || lock(&self.cleared).contains(&(presence, bot.credentials_version))
    }

    /// Forgets that a pasted account passed: its socket is opening again.
    fn check_again(&self, presence: Uuid) {
        lock(&self.cleared).retain(|(p, _)| *p != presence);
    }

    /// Before an operation uses a presence's token: a pasted account that has not passed its
    /// check yet is checked now. `Ok` means the token may be used (or there is no such
    /// presence, which the sender's lookup says).
    pub(crate) async fn clear(&self, presence: Uuid) -> R<()> {
        use aurora_protocol::connector::ErrorCode;
        match self.snapshot().presences.get(&presence) {
            Some(bot) if !self.may_use(presence, bot) => {}
            _ => return Ok(()),
        }
        match self.recheck(presence).await {
            Standing::Fine => Ok(()),
            Standing::Refused(_) => Err(OpError::new(ErrorCode::NotFound, "unknown presence")),
            Standing::Dead => Err(OpError::new(
                ErrorCode::CredentialDead,
                "the account's token was rejected by Mattermost",
            )),
            // The core tries the operation again.
            Standing::Unknown => Err(OpError::new(
                ErrorCode::Unavailable,
                "the account could not be checked yet",
            )),
        }
    }

    /// For the reads that never use the admin token (`file.fetch`, `history.read`): the shared
    /// bot's, else the acting dedicated bot's. Also says which token read.
    pub(crate) async fn get_shared_or_acting(
        &self,
        path: &str,
        q: &[(&str, &str)],
    ) -> R<(Value, String)> {
        let d = self.snapshot();
        match self.mm.get_q(&d.bot_token, path, q).await {
            Err(e) if refused_to_see(&e) => match self.acting_token(&d) {
                Some(t) => match self.mm.get_q(&t, path, q).await {
                    Ok(v) => Ok((v, t)),
                    Err(_) => Err(e),
                },
                None => Err(e),
            },
            other => other.map(|v| (v, d.bot_token)),
        }
    }

    // --------------------------------------------------- pasted accounts

    /// (C-1233, SEC-185 (1)) What the account behind a pasted token is now: it must still have
    /// only allowed roles and be in the team.
    async fn standing(&self, token: &str) -> Standing {
        let me = match self.mm.get(token, "/users/me").await {
            Ok(me) => me,
            Err(e) if e.code == aurora_protocol::connector::ErrorCode::CredentialDead => {
                return Standing::Dead;
            }
            Err(_) => return Standing::Unknown,
        };
        let Some(roles) = me.get("roles").and_then(Value::as_str) else {
            return Standing::Unknown;
        };
        if !crate::connector::roles_allowed(roles) {
            return Standing::Refused(PresenceRemovedReason::AccountTooPowerful);
        }
        let teams = self.mm.get(token, "/users/me/teams").await;
        let Some(teams) = teams.as_ref().ok().and_then(Value::as_array) else {
            return Standing::Unknown;
        };
        let member = teams
            .iter()
            .any(|t| t.get("id").and_then(Value::as_str) == Some(self.team_id.as_str()));
        if member {
            Standing::Fine
        } else {
            Standing::Refused(PresenceRemovedReason::AccountNotInTeam)
        }
    }

    /// Checks a pasted presence's account. One that is refused is dropped (its token reads,
    /// sends and listens no more) and the core is told why.
    pub(crate) async fn recheck(&self, presence: Uuid) -> Standing {
        let Some(bot) = self.snapshot().presences.get(&presence).cloned() else {
            return Standing::Fine;
        };
        if !bot.pasted {
            return Standing::Fine;
        }
        let standing = self.standing(&bot.token).await;
        if standing == Standing::Fine {
            lock(&self.cleared).insert((presence, bot.credentials_version));
        }
        let Standing::Refused(reason) = &standing else {
            return standing;
        };
        self.check_again(presence);
        lock(&self.refused).insert((presence, bot.credentials_version));
        {
            let mut d = self.dynamic.write().unwrap_or_else(|e| e.into_inner());
            // Unless newer credentials arrived while this one was checked.
            if d.presences
                .get(&presence)
                .is_some_and(|p| p.credentials_version == bot.credentials_version)
            {
                d.presences.remove(&presence);
            }
        }
        lock(&self.bot_sockets).remove(&presence);
        tracing::warn!(
            presence = %presence,
            reason = reason.as_str(),
            "a pasted account may no longer be an agent's: its token is not used"
        );
        let payload = PresenceRemoved {
            presence_id: Some(presence),
            bot_ref: bot.user_id.clone(),
            reason: reason.clone(),
        };
        self.emit(
            format!(
                "presence_removed:{}:{}:{}",
                bot.user_id,
                reason.as_str(),
                now_ms()
            ),
            EventKind::PresenceRemoved,
            &payload,
        )
        .await;
        standing
    }

    /// Starts a socket task for every dedicated bot that has none (or whose token
    /// changed), and wakes the running tasks so removed bots' tasks end.
    pub fn sync_bot_sockets(self: &Arc<Self>) {
        let wanted: HashMap<Uuid, String> = self
            .snapshot()
            .presences
            .iter()
            .map(|(id, p)| (*id, p.token.clone()))
            .collect();
        let mut running = lock(&self.bot_sockets);
        running.retain(|id, _| wanted.contains_key(id));
        for (id, token) in wanted {
            if running.get(&id) != Some(&token) {
                running.insert(id, token.clone());
                tokio::spawn(self.clone().run_bot_socket(id, token));
            }
        }
        drop(running);
        self.bots_gen.send_modify(|g| *g += 1);
    }

    pub fn has(&self, cap: &str) -> bool {
        self.snapshot().caps.contains(cap)
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Relaxed)
    }

    pub fn bots(&self) -> Bots {
        let d = self.snapshot();
        let mut list = vec![(d.bot_id, d.bot_username)];
        list.extend(
            d.presences
                .values()
                .map(|p| (p.user_id.clone(), p.username.clone())),
        );
        Bots { list }
    }

    // ------------------------------------------------------------ lookups

    pub async fn user(&self, id: &str) -> R<MmUser> {
        if !is_mm_id(id) {
            return Err(OpError::new(
                aurora_protocol::connector::ErrorCode::NotFound,
                "no such user",
            ));
        }
        if let Some((at, u)) = lock(&self.users).get(id)
            && at.elapsed() < USER_TTL
        {
            return Ok(u.clone());
        }
        let (v, shared) = self.read_from(&format!("/users/{id}"), &[]).await?;
        let u: MmUser = serde_json::from_value(v).map_err(bad_shape)?;
        if shared {
            lock(&self.users).insert(id.to_owned(), (Instant::now(), u.clone()));
        }
        Ok(u)
    }

    /// Users by lowercase username (negative answers are cached too).
    pub async fn users_by_names(&self, names: &[String]) -> HashMap<String, MmUser> {
        let mut found: HashMap<String, MmUser> = HashMap::new();
        let mut missing: Vec<String> = Vec::new();
        {
            let cache = lock(&self.names);
            for n in names {
                match cache.get(n) {
                    Some((at, u)) if at.elapsed() < USER_TTL => {
                        if let Some(u) = u {
                            found.insert(n.clone(), u.clone());
                        }
                    }
                    _ => missing.push(n.clone()),
                }
            }
        }
        if missing.is_empty() {
            return found;
        }
        let token = self.snapshot().bot_token;
        match self
            .mm
            .post(&token, "/users/usernames", &json!(missing))
            .await
            .and_then(|v| serde_json::from_value::<Vec<MmUser>>(v).map_err(bad_shape))
        {
            Ok(users) => {
                let mut cache = lock(&self.names);
                for n in &missing {
                    let hit = users.iter().find(|u| u.username.eq_ignore_ascii_case(n));
                    cache.insert(n.clone(), (Instant::now(), hit.cloned()));
                    if let Some(u) = hit {
                        found.insert(n.clone(), u.clone());
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e.message, "username lookup failed"),
        }
        found
    }

    pub async fn channel(&self, id: &str) -> R<MmChannel> {
        if !is_mm_id(id) {
            return Err(OpError::new(
                aurora_protocol::connector::ErrorCode::NotFound,
                "no such channel",
            ));
        }
        if let Some((at, c)) = lock(&self.channels).get(id)
            && at.elapsed() < CHANNEL_TTL
        {
            return Ok(c.clone());
        }
        self.channel_now(id).await
    }

    /// The channel as the platform has it now (and into the cache): its kind may have changed.
    pub async fn channel_now(&self, id: &str) -> R<MmChannel> {
        if !is_mm_id(id) {
            return Err(OpError::new(
                aurora_protocol::connector::ErrorCode::NotFound,
                "no such channel",
            ));
        }
        let (v, shared) = self.read_from(&format!("/channels/{id}"), &[]).await?;
        let c: MmChannel = serde_json::from_value(v).map_err(bad_shape)?;
        if shared {
            lock(&self.channels).insert(id.to_owned(), (Instant::now(), c.clone()));
        }
        Ok(c)
    }

    /// `channel_converted` / `channel_updated`: forget what was cached of the channel.
    fn forget_channel(&self, ev: &WsEvent) {
        let id = ev
            .channel_id()
            .or_else(|| ev.str_field("channel_id"))
            .map(str::to_owned)
            .or_else(|| {
                let channel: Value = serde_json::from_str(ev.str_field("channel")?).ok()?;
                channel.get("id")?.as_str().map(str::to_owned)
            });
        if let Some(id) = id {
            lock(&self.channels).remove(&id);
        }
    }

    // ------------------------------------------------------------ member counts

    /// The channel's member count as Mattermost counts it (docs/20 §Member counts), cached
    /// [`crate::stats::COUNT_TTL`]; `None` when it could not be read.
    pub async fn member_count(&self, channel_id: &str) -> Option<u32> {
        // "Could not be read" may be the shared bot's answer: a dedicated bot's own event
        // asks again, since its token may be the one that can.
        if let Some(known) = self.cached_member_count(channel_id)
            && (known.is_some() || ACTING.try_with(|_| ()).is_err())
        {
            return known;
        }
        if !is_mm_id(channel_id) {
            return None;
        }
        let read = self
            .read_from(
                &format!("/channels/{channel_id}/stats"),
                &[("exclude_files_count", "true")],
            )
            .await
            .and_then(|(v, shared)| {
                v.get("member_count")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .map(|n| (n, shared))
                    .ok_or_else(|| {
                        OpError::new(
                            aurora_protocol::connector::ErrorCode::Unavailable,
                            "channel stats without a member count",
                        )
                    })
            });
        let mut counts = lock(&self.counts);
        let now = Instant::now();
        match read {
            Ok((n, shared)) => {
                if shared {
                    counts.put(channel_id, Some(n), now);
                }
                Some(n)
            }
            Err(e) => {
                counts.put(channel_id, None, now);
                if counts.warn_due(channel_id, now) {
                    tracing::warn!(
                        %channel_id,
                        integration = %self.id,
                        error = %e.message,
                        "channel stats could not be read: Aurora treats the channel as closed"
                    );
                }
                None
            }
        }
    }

    /// What the cache holds for the channel now: `None` when Mattermost would have to be asked.
    pub fn cached_member_count(&self, channel_id: &str) -> Option<Option<u32>> {
        lock(&self.counts).get(channel_id, Instant::now())
    }

    /// The channel as events, `spaces.list` and `space.info` carry it: with its member count,
    /// except for a direct message.
    pub async fn space_of(&self, ch: &MmChannel) -> Space {
        let mut s = space(ch);
        if ch.kind != "D" {
            s.member_count = self.member_count(&ch.id).await;
        }
        s
    }

    /// The integration's team, read with the shared bot's token, or the token of the bot whose
    /// own event this is: never the admin token. `None` when neither may read it.
    pub async fn team(&self) -> Option<MmTeam> {
        if let Some((at, t)) = lock(&self.team).as_ref() {
            let ttl = if t.is_some() {
                CHANNEL_TTL
            } else {
                CHANNEL_NAME_TTL
            };
            if at.elapsed() < ttl {
                return t.clone();
            }
        }
        if !is_mm_id(&self.team_id) {
            return None;
        }
        let found = self
            .get_shared_or_acting(&format!("/teams/{}", self.team_id), &[])
            .await
            .ok()
            .and_then(|(v, _)| serde_json::from_value::<MmTeam>(v).ok())
            // The name goes into a link's path.
            .filter(|t| {
                !t.name.is_empty()
                    && t.name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            });
        *lock(&self.team) = Some((Instant::now(), found.clone()));
        found
    }

    /// The channel of this integration's team called `name` (lowercase), cached one minute;
    /// a failed lookup counts as "none", so a flood of `~x` cannot repeat the call.
    pub async fn channel_by_name(&self, name: &str) -> Option<MmChannel> {
        if let Some((at, c)) = lock(&self.channel_names).get(name)
            && at.elapsed() < CHANNEL_NAME_TTL
        {
            return c.clone();
        }
        let path = format!("/teams/{}/channels/name/{name}", self.team_id);
        let (found, shared) = match self.read_from(&path, &[]).await {
            Ok((v, shared)) => (serde_json::from_value::<MmChannel>(v).ok(), shared),
            Err(_) => (None, true),
        };
        if shared {
            insert_bounded(
                &mut lock(&self.channel_names),
                name.to_owned(),
                found.clone(),
            );
        }
        found
    }

    /// Is `user_id` a member of `channel_id`? Fails closed: anything but a 200 is "no".
    /// Definite answers (member / not a member) are cached one minute.
    pub async fn is_channel_member(&self, channel_id: &str, user_id: &str) -> bool {
        if !is_mm_id(channel_id) || !is_mm_id(user_id) {
            return false;
        }
        let key = (channel_id.to_owned(), user_id.to_owned());
        if let Some((at, m)) = lock(&self.memberships).get(&key)
            && at.elapsed() < CHANNEL_NAME_TTL
        {
            return *m;
        }
        match self
            .read_from(&format!("/channels/{channel_id}/members/{user_id}"), &[])
            .await
        {
            Ok((_, shared)) => {
                if shared {
                    insert_bounded(&mut lock(&self.memberships), key, true);
                }
                true
            }
            Err(e) => {
                if e.code == aurora_protocol::connector::ErrorCode::NotFound {
                    insert_bounded(&mut lock(&self.memberships), key, false);
                }
                false
            }
        }
    }

    /// (D-460(c)) The channels named by `names` that the message's author may be told about,
    /// keyed by name. Open channels of the team always; a private channel only when the author
    /// is a member; deleted channels, other teams' channels, DMs and group DMs never.
    pub async fn channels_by_names(
        &self,
        names: &[String],
        author_id: &str,
    ) -> HashMap<String, MmChannel> {
        let mut out = HashMap::new();
        for name in names.iter().take(crate::events::MAX_CHANNEL_LOOKUPS) {
            let Some(ch) = self.channel_by_name(name).await else {
                continue;
            };
            if ch.delete_at != 0 || ch.team_id != self.team_id || !is_mm_id(&ch.id) {
                continue;
            }
            let visible = match ch.kind.as_str() {
                "O" => true,
                "P" => self.is_channel_member(&ch.id, author_id).await,
                _ => false,
            };
            if visible {
                out.insert(name.clone(), ch);
            }
        }
        out
    }

    /// What the references of a message sent by the bot `sender` render as. A channel's name
    /// is given only when that bot is in the channel.
    pub async fn lookups(&self, refs: &MentionRefs, sender: &str) -> Lookups {
        let mut lk = Lookups::default();
        for id in &refs.users {
            if let Ok(u) = self.user(id).await {
                lk.users.insert(id.clone(), u.username);
            }
        }
        for id in &refs.spaces {
            if self.is_channel_member(id, sender).await
                && let Ok(c) = self.channel(id).await
            {
                lk.spaces.insert(id.clone(), c.name);
            }
        }
        // D-271(c): which typed `@name`s are a user and which a group; a lookup that fails
        // leaves the rest to be treated as groups.
        // (Always: it also records that a lookup ran, so a name it was not asked about — one a
        // conversion joined — is treated as a group.)
        let d = self.snapshot();
        crate::mentions::resolve(
            &self.mm,
            &d.bot_token,
            d.admin_token.as_deref(),
            &self.mention_names,
            &refs.names,
            &mut lk,
        )
        .await;
        lk
    }

    async fn file_info(&self, id: &str) -> Option<MmFileInfo> {
        let v = self.read(&format!("/files/{id}/info"), &[]).await.ok()?;
        serde_json::from_value(v).ok()
    }

    // ------------------------------------------------------------- events

    /// Posts an event through the SDK sink and waits for the core's answer.
    /// The platform needs no ack here; the wait keeps ordering honest and logs rejections.
    pub async fn emit<T: Serialize>(
        &self,
        event_id: String,
        kind: EventKind,
        payload: &T,
    ) -> Option<EventAck> {
        let ev = match InboundEvent::new(
            event_id.clone(),
            self.id,
            kind,
            rfc3339_ms(now_ms()),
            payload,
        ) {
            Ok(e) => e,
            Err(e) => {
                tracing::error!(error = %e, "event payload does not serialize");
                return None;
            }
        };
        match self.sink.post(ev).await {
            Ok(ack) => {
                if let EventAck::Rejected(code) = &ack {
                    tracing::warn!(%event_id, code = code.as_str(), "core rejected an event");
                }
                Some(ack)
            }
            Err(_) => None,
        }
    }

    /// `posted` (and catch-up): `message.posted`, or `command.invoked` for text commands.
    pub async fn handle_post(&self, post: &MmPost) {
        if !post.kind.is_empty() || post.delete_at > 0 || self.bots().contains(&post.user_id) {
            return;
        }
        let channel = match self.channel(&post.channel_id).await {
            Ok(c) => c,
            Err(e) => return tracing::warn!(error = %e.message, "post in an unknown channel"),
        };
        if !channel.team_id.is_empty() && channel.team_id != self.team_id {
            return;
        }
        let author = match self.user(&post.user_id).await {
            Ok(u) => u,
            Err(e) => return tracing::warn!(error = %e.message, "post by an unknown user"),
        };
        let d = self.snapshot();
        if let Some((name, args)) = command_from_text(&post.message, &channel.kind, &d.bot_username)
        {
            let payload = CommandInvoked {
                name,
                args,
                space: self.space_of(&channel).await,
                thread_ref: (!post.root_id.is_empty()).then(|| post.root_id.clone()),
                user_ref: author.id.clone(),
                response_ref: Some(post.id.clone()),
            };
            self.emit(
                format!("command:{}", post.id),
                EventKind::CommandInvoked,
                &payload,
            )
            .await;
            return;
        }
        let known = self
            .users_by_names(&mentioned_usernames(&post.message))
            .await;
        let spaces = self
            .channels_by_names(&mentioned_channel_names(&post.message), &author.id)
            .await;
        let mut files = Vec::new();
        for id in &post.file_ids {
            if let Some(f) = self.file_info(id).await {
                files.push(f);
            }
        }
        let mut payload = message_posted(
            post,
            &channel,
            &author,
            &files,
            &known,
            &spaces,
            &self.bots(),
        );
        payload.space = self.space_of(&channel).await;
        // Where it was written (one cached read of the team's name).
        let team = self.team().await;
        payload.location = Some(location(
            post,
            &channel,
            self.mm.base(),
            team.as_ref(),
            &self.team_id,
        ));
        self.emit(
            format!("posted:{}", post.id),
            EventKind::MessagePosted,
            &payload,
        )
        .await;
    }

    async fn handle_changed(&self, post: &MmPost, deleted: bool) {
        if !post.kind.is_empty() || self.bots().contains(&post.user_id) {
            return;
        }
        let Ok(channel) = self.channel(&post.channel_id).await else {
            return;
        };
        if !channel.team_id.is_empty() && channel.team_id != self.team_id {
            return;
        }
        let payload = MessageChanged {
            space_ref: post.channel_id.clone(),
            thread_ref: (!post.root_id.is_empty()).then(|| post.root_id.clone()),
            message_ref: post.id.clone(),
            text: (!deleted).then(|| crate::render::neutralize_tokens(&post.message)),
        };
        let (id, kind) = if deleted {
            (format!("deleted:{}", post.id), EventKind::MessageDeleted)
        } else {
            (
                format!("edited:{}:{}", post.id, post.edit_at.max(post.update_at)),
                EventKind::MessageEdited,
            )
        };
        self.emit(id, kind, &payload).await;
    }

    async fn handle_membership(&self, ev: &WsEvent, added: bool, via: Option<Uuid>) {
        let event_at = now_ms();
        let Some(user_id) = ev.member_id() else {
            return;
        };
        if !self.bots().contains(user_id) {
            return;
        }
        let Some(channel_id) = ev.channel_id().or_else(|| ev.str_field("channel_id")) else {
            return;
        };
        let Ok(channel) = self.channel(channel_id).await else {
            return;
        };
        if matches!(channel.kind.as_str(), "D" | "G") {
            return;
        }
        let actor_ref = if added {
            self.adder_of(channel_id, user_id, event_at).await
        } else {
            ev.str_field("remover_id")
                .filter(|r| *r != user_id)
                .map(str::to_owned)
        };
        {
            // Every bot in the channel sees the same change on its own socket.
            let key = format!("{added}:{channel_id}:{user_id}");
            let mut recent = lock(&self.recent_membership);
            recent.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(5));
            // Only a copy seen on a different socket is a duplicate; the same change
            // repeated on one socket is a new one (the bot left and came back).
            match recent.get(&key) {
                Some((_, first)) if *first != via => return,
                _ => {
                    recent.insert(key, (Instant::now(), via));
                }
            }
        }
        tracing::debug!(%channel_id, ?actor_ref, added, "bot membership change");
        // A removal is not asked about (the bot can no longer read the channel).
        let space = if added {
            self.space_of(&channel).await
        } else {
            space(&channel)
        };
        let payload = BotMembership {
            space,
            bot_ref: user_id.to_owned(),
            actor_ref,
        };
        let (tag, kind) = if added {
            ("bot_added", EventKind::BotAdded)
        } else {
            ("bot_removed", EventKind::BotRemoved)
        };
        self.emit(
            format!("{tag}:{channel_id}:{user_id}:{}", now_ms()),
            kind,
            &payload,
        )
        .await;
    }

    /// Who added the bot: the channel's `system_add_to_channel` post names the adder.
    /// The post is written just after the membership change; the one nearest to
    /// the event wins (the bot may have been added to the same channel before).
    async fn adder_of(&self, channel_id: &str, bot_id: &str, event_at: i64) -> Option<String> {
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let since = (event_at - 60_000).to_string();
            let Ok(v) = self
                .read(
                    &format!("/channels/{channel_id}/posts"),
                    &[("since", &since)],
                )
                .await
            else {
                continue;
            };
            let hit = posts_of(&v)
                .into_iter()
                .filter(|p| p.kind == "system_add_to_channel")
                .filter(|p| p.props.get("addedUserId").and_then(Value::as_str) == Some(bot_id))
                .filter(|p| (p.create_at - event_at).abs() <= 5_000)
                .min_by_key(|p| (p.create_at - event_at).abs());
            if let Some(p) = hit {
                return p
                    .props
                    .get("userId")
                    .and_then(Value::as_str)
                    .filter(|a| *a != bot_id)
                    .map(str::to_owned);
            }
        }
        None
    }

    async fn handle_reaction(&self, ev: &WsEvent) {
        let raw = ev.data.get("reaction");
        let r: Value = match raw {
            Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
            Some(v) => v.clone(),
            None => return,
        };
        let (Some(user), Some(post), Some(emoji)) = (
            r.get("user_id").and_then(Value::as_str),
            r.get("post_id").and_then(Value::as_str),
            r.get("emoji_name").and_then(Value::as_str),
        ) else {
            return;
        };
        if self.bots().contains(user) {
            return;
        }
        let Ok(p) = self.read(&format!("/posts/{post}"), &[]).await else {
            return;
        };
        let Some(channel) = p.get("channel_id").and_then(Value::as_str) else {
            return;
        };
        // Like posts and edits: a reaction in another team's channel is not ours.
        match self.channel(channel).await {
            Ok(c) if c.team_id.is_empty() || c.team_id == self.team_id => {}
            _ => return,
        }
        let at = r
            .get("create_at")
            .and_then(Value::as_i64)
            .unwrap_or_else(now_ms);
        let payload = ReactionAdded {
            space_ref: channel.to_owned(),
            message_ref: post.to_owned(),
            user_ref: user.to_owned(),
            emoji: emoji.to_owned(),
        };
        self.emit(
            format!("reaction:{post}:{user}:{emoji}:{at}"),
            EventKind::ReactionAdded,
            &payload,
        )
        .await;
    }

    async fn handle_user_updated(&self, ev: &WsEvent) {
        let Some(user) = ev.data.get("user") else {
            return;
        };
        let id = user.get("id").and_then(Value::as_str).unwrap_or("");
        if user.get("delete_at").and_then(Value::as_i64).unwrap_or(0) <= 0
            || !self.bots().contains(id)
        {
            return;
        }
        if lock(&self.retired).contains(id) {
            return;
        }
        let presence_id = self
            .snapshot()
            .presences
            .iter()
            .find(|(_, p)| p.user_id == id)
            .map(|(pid, _)| *pid);
        let payload = PresenceRemoved {
            presence_id,
            bot_ref: id.to_owned(),
            reason: PresenceRemovedReason::Deleted,
        };
        self.emit(
            format!("presence_removed:{id}:deleted"),
            EventKind::PresenceRemoved,
            &payload,
        )
        .await;
    }

    /// Queues a socket event on its channel's lane: events of one channel are handled in the
    /// order they arrived (a post and its deletion must not swap places while a lookup is slow),
    /// channels in parallel. Events that name no channel share one lane.
    pub fn dispatch_ws_event(self: &Arc<Self>, ev: WsEvent, via: Option<Uuid>) {
        let key = ev.lane_key();
        let me = self.clone();
        self.lanes.dispatch(&key, (ev, via), move |(ev, via)| {
            let me = me.clone();
            async move { me.handle_ws_event(ev, via).await }
        });
    }

    pub async fn handle_ws_event(self: &Arc<Self>, ev: WsEvent, via: Option<Uuid>) {
        // `via`: the dedicated bot on whose socket the event arrived.
        as_presence(via, self.handle_ws_event_of(ev, via)).await;
    }

    async fn handle_ws_event_of(self: &Arc<Self>, ev: WsEvent, via: Option<Uuid>) {
        tracing::debug!(event = %ev.event, seq = ev.seq, "websocket event");
        match ev.event.as_str() {
            "posted" => {
                if let Some(p) = ev.post() {
                    self.handle_post(&p).await;
                }
            }
            "post_edited" => {
                if let Some(p) = ev.post() {
                    self.handle_changed(&p, false).await;
                }
            }
            "post_deleted" => {
                if let Some(p) = ev.post() {
                    self.handle_changed(&p, true).await;
                }
            }
            "user_added" => self.handle_membership(&ev, true, via).await,
            "user_removed" => self.handle_membership(&ev, false, via).await,
            "reaction_added" => self.handle_reaction(&ev).await,
            "user_updated" => self.handle_user_updated(&ev).await,
            "channel_converted" | "channel_updated" => self.forget_channel(&ev),
            _ => {}
        }
    }

    // ----------------------------------------------------------- catch-up

    /// Re-reads recent posts of the bot's channels and DMs and emits them again;
    /// the core's deduplication on `event_id` makes replays harmless.
    pub async fn catch_up(&self) {
        self.catch_up_paged(CATCHUP_PER_PAGE, CATCHUP_MAX_PAGES)
            .await;
    }

    /// The posts of `channel` created at or after `since`, read newest-first a page at a time
    /// (`GET /channels/{id}/posts?page=&per_page=`; `?since=` is not used: Mattermost answers it
    /// with one capped batch and no way to continue, so a longer gap lost its oldest messages).
    /// Stops at a short page, at a page that reaches back past `since`, or after `max_pages`.
    /// Past the cap the oldest posts of the gap are not replayed (the newest `max_pages ×
    /// per_page` are), and that is logged: the window is bounded, not silently shortened.
    async fn channel_posts_since(
        &self,
        token: &str,
        channel: &str,
        since: i64,
        per_page: usize,
        max_pages: usize,
    ) -> Vec<MmPost> {
        let per = per_page.to_string();
        let mut out = Vec::new();
        for page in 0..max_pages {
            let p = page.to_string();
            let v = match self
                .mm
                .get_q(
                    token,
                    &format!("/channels/{channel}/posts"),
                    &[("page", &p), ("per_page", &per)],
                )
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(error = %e.message, %channel, page, "catch-up fetch failed");
                    return out;
                }
            };
            let in_page = v.get("order").and_then(Value::as_array).map_or(0, Vec::len);
            let batch = posts_of(&v);
            // The oldest post of the page decides whether the gap is covered: `posts` also holds
            // thread roots outside the page, so only the page's own `order` is looked at.
            let oldest = v
                .get("order")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(|id| batch.iter().find(|b| b.id == id))
                .map(|b| b.create_at)
                .min();
            out.extend(batch);
            if in_page < per_page || oldest.is_none_or(|t| t < since) {
                return out;
            }
        }
        tracing::warn!(
            %channel,
            pages = max_pages,
            "catch-up reached its page cap: older posts of the gap are not replayed"
        );
        out
    }

    async fn catch_up_paged(&self, per_page: usize, max_pages: usize) {
        let window = self.settings.catchup_window;
        let since = now_ms() - i64::try_from(window.as_millis()).unwrap_or(i64::MAX / 2);
        let d = self.snapshot();
        // The shared bot and every dedicated bot, each with its own channels and DMs.
        let mut bots = vec![(None, d.bot_id.clone(), d.bot_token.clone())];
        // A pasted account not yet checked catches up when its own socket opens, after it
        // passed.
        bots.extend(
            d.presences
                .iter()
                .filter(|(id, p)| self.may_use(**id, p))
                .map(|(id, p)| (Some(*id), p.user_id.clone(), p.token.clone())),
        );
        let mut posts: Vec<MmPost> = Vec::new();
        // Whose catch-up a post is: the first bot that listed it, the shared one first.
        let mut whose: HashMap<String, Option<Uuid>> = HashMap::new();
        for (presence, bot_id, token) in &bots {
            let path = format!("/users/{bot_id}/teams/{}/channels", self.team_id);
            let channels: Vec<MmChannel> = match self
                .mm
                .get(token, &path)
                .await
                .and_then(|v| serde_json::from_value(v).map_err(bad_shape))
            {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e.message, "catch-up could not list channels");
                    continue;
                }
            };
            for ch in channels
                .iter()
                .filter(|c| c.kind != "O" || !c.id.is_empty())
            {
                let found = self
                    .channel_posts_since(token, &ch.id, since, per_page, max_pages)
                    .await;
                for p in &found {
                    whose.entry(p.id.clone()).or_insert(*presence);
                }
                posts.extend(found);
            }
        }
        let posts = dedupe_posts(posts, since);
        tracing::info!(count = posts.len(), "catch-up replays recent posts");
        for p in &posts {
            let presence = whose.get(&p.id).copied().flatten();
            as_presence(presence, self.handle_post(p)).await;
        }
    }

    async fn catch_up_once(&self) {
        if self.catching_up.swap(true, Ordering::AcqRel) {
            return;
        }
        self.catch_up().await;
        self.catching_up.store(false, Ordering::Release);
    }

    // -------------------------------------------------------------- socket

    async fn report_token_revoked(&self, bot: &Option<(Uuid, String)>, user_id: &str) {
        if lock(&self.retired).contains(user_id) {
            return;
        }
        let payload = PresenceRemoved {
            presence_id: bot.as_ref().map(|(id, _)| *id),
            bot_ref: user_id.to_owned(),
            reason: PresenceRemovedReason::TokenRevoked,
        };
        self.emit(
            format!("presence_removed:{user_id}:token_revoked:{}", now_ms()),
            EventKind::PresenceRemoved,
            &payload,
        )
        .await;
    }

    /// The shared bot's socket; runs until ownership is lost.
    pub async fn run_socket(self: Arc<Self>) {
        self.socket_loop(None).await;
    }

    /// A dedicated bot's socket; ends when its presence is gone or its token changed.
    async fn run_bot_socket(self: Arc<Self>, presence: Uuid, token: String) {
        self.socket_loop(Some((presence, token))).await;
    }

    /// Connect, authenticate, read; reconnect with jittered backoff; catch up after
    /// every (re)connect and on `seq` gaps. `bot` is `None` for the shared bot.
    async fn socket_loop(self: Arc<Self>, bot: Option<(Uuid, String)>) {
        let mut backoff = Duration::from_millis(250);
        let mut auth_reported = false;
        let url = self.mm.websocket_url();
        let mut gen_rx = self.bots_gen.subscribe();
        loop {
            if self.handle.is_closed() {
                return;
            }
            // (C-1233) A pasted account is checked before each time its socket opens; one that
            // cannot be checked is not listened as until it can.
            if let Some((id, _)) = &bot {
                self.check_again(*id);
                match self.recheck(*id).await {
                    Standing::Refused(_) => return,
                    Standing::Unknown => {
                        tracing::warn!(presence = %id, "a pasted account could not be checked");
                        tokio::select! {
                            () = tokio::time::sleep(backoff) => {}
                            () = self.handle.closed() => return,
                        }
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                        continue;
                    }
                    // A dead token is reported by the connection's refusal below.
                    Standing::Fine | Standing::Dead => {}
                }
            }
            // (user id, token) this socket authenticates as.
            let (user_id, token) = match &bot {
                None => {
                    let d = self.snapshot();
                    (d.bot_id, d.bot_token)
                }
                Some((id, mine)) => match self.snapshot().presences.get(id) {
                    Some(p) if &p.token == mine => (p.user_id.clone(), p.token.clone()),
                    _ => return,
                },
            };
            let conn = tokio::select! {
                c = WsConn::connect(&url, &token, &self.settings.net) => c,
                () = self.handle.closed() => return,
            };
            match conn {
                Ok(mut conn) => {
                    backoff = Duration::from_millis(250);
                    auth_reported = false;
                    if bot.is_none() {
                        self.ready.store(true, Ordering::Relaxed);
                    }
                    let me = self.clone();
                    tokio::spawn(async move { me.catch_up_once().await });
                    let mut last_seq: Option<i64> = None;
                    let mut check = tokio::time::interval(self.settings.token_check);
                    check.reset();
                    loop {
                        let next = tokio::select! {
                            _ = check.tick() => {
                                let dead = matches!(
                                    self.mm.get(&token, "/users/me").await,
                                    Err(e) if e.code == aurora_protocol::connector::ErrorCode::CredentialDead
                                );
                                if dead {
                                    if !auth_reported {
                                        auth_reported = true;
                                        self.report_token_revoked(&bot, &user_id).await;
                                    }
                                    break;
                                }
                                if let Some((id, _)) = &bot
                                    && matches!(self.recheck(*id).await, Standing::Refused(_))
                                {
                                    return;
                                }
                                continue;
                            }
                            n = conn.next_event() => n,
                            () = self.handle.closed() => return,
                            _ = gen_rx.changed(), if bot.is_some() => {
                                // Presences changed: keep going only while ours is unchanged.
                                let still = bot.as_ref().is_some_and(|(id, mine)| {
                                    self.snapshot().presences.get(id).is_some_and(|p| &p.token == mine)
                                });
                                if still { continue } else { return }
                            }
                        };
                        match next {
                            Ok(Some(ev)) => {
                                if let Some(prev) = last_seq
                                    && ev.seq != prev + 1
                                {
                                    tracing::warn!(prev, seq = ev.seq, "websocket sequence gap");
                                    let me = self.clone();
                                    tokio::spawn(async move { me.catch_up_once().await });
                                }
                                last_seq = Some(ev.seq);
                                let via = bot.as_ref().map(|(id, _)| *id);
                                self.dispatch_ws_event(ev, via);
                            }
                            Ok(None) => break,
                            Err(e) => {
                                tracing::warn!(error = %e, "websocket read failed");
                                break;
                            }
                        }
                    }
                    if bot.is_none() {
                        self.ready.store(false, Ordering::Relaxed);
                    }
                }
                Err(WsError::Auth) => {
                    tracing::error!("mattermost refused a bot token on the websocket");
                    if !auth_reported {
                        auth_reported = true;
                        self.report_token_revoked(&bot, &user_id).await;
                    }
                }
                Err(e) => tracing::warn!(error = %e, "websocket connect failed"),
            }
            let jitter = Duration::from_millis(u64::from(now_ms().rem_euclid(250) as u32));
            tokio::select! {
                () = tokio::time::sleep(backoff + jitter) => {}
                () = self.handle.closed() => return,
            }
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }
}

/// The token that asked may not see it (403, or 404 for what it cannot see).
fn refused_to_see(e: &OpError) -> bool {
    matches!(
        e.code,
        aurora_protocol::connector::ErrorCode::Forbidden
            | aurora_protocol::connector::ErrorCode::NotFound
    )
}

pub fn bad_shape(e: serde_json::Error) -> OpError {
    OpError::new(
        aurora_protocol::connector::ErrorCode::Unavailable,
        format!("unexpected mattermost response: {e}"),
    )
}

/// The posts of a `{order, posts}` list answer.
pub fn posts_of(v: &Value) -> Vec<MmPost> {
    v.get("posts")
        .and_then(Value::as_object)
        .map(|m| {
            m.values()
                .filter_map(|p| serde_json::from_value(p.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// (C-1221) The config feed of an instance integration: the nil organization and
    /// `scope: "instance"`; an organization's integration has no `scope`.
    #[test]
    fn an_instance_integration_deserializes() {
        let feed = |extra: Value| {
            let mut v = json!({
                "id": Uuid::from_u128(1), "org_id": Uuid::nil(), "tenant_ref": "mm.test/t",
                "tenant_label": "T", "status": "active"
            });
            if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
                o.extend(e.clone());
            }
            serde_json::from_value::<Integration>(v).unwrap()
        };
        let i = feed(json!({"scope": "instance"}));
        assert_eq!(
            i.scope,
            Some(aurora_protocol::connector::IntegrationScope::Instance)
        );
        assert_eq!(i.org_id, Uuid::nil());
        assert_eq!(feed(json!({})).scope, None);
    }

    /// (C-1233, SEC-185 (1)) Without an admin token a dedicated bot's own work reads its own
    /// direct messages with its own token, and **no other bot's token** is ever tried: not for
    /// another presence's event, not for the shared bot's.
    #[tokio::test]
    async fn a_dedicated_bots_token_reads_only_for_its_own_events() {
        const DM: &str = "dm000000000000000000000001";
        let (a, b) = (Uuid::from_u128(7), Uuid::from_u128(9));
        let r = rig().await;
        // Only B's token may read the channel; the shared bot and A are refused.
        for (token, status) in [("bot", 403), ("a-token", 403), ("b-token", 200)] {
            Mock::given(method("GET"))
                .and(path(format!("/api/v4/channels/{DM}")))
                .and(wiremock::matchers::header(
                    "authorization",
                    format!("Bearer {token}").as_str(),
                ))
                .respond_with(
                    ResponseTemplate::new(status).set_body_json(
                        json!({"id": DM, "team_id": "", "type": "D", "name": "x__y"}),
                    ),
                )
                .mount(&r.mm)
                .await;
        }
        let presence = |id: Uuid, name: &str| {
            serde_json::from_value::<Presence>(json!({
                "id": id, "integration_id": Uuid::from_u128(1), "mode": "dedicated",
                "agent": {"id": Uuid::from_u128(8), "handle": name, "name": name},
                "platform_user_ref": format!("{name:0<26}"), "handle": name,
                "credentials": {"bot_token": format!("{name}-token")}, "status": "active"
            }))
            .unwrap()
        };
        r.integ.dynamic.write().unwrap().presences =
            presence_bots(&[presence(a, "a"), presence(b, "b")]);
        let used = async || {
            let mut used: Vec<String> =
                r.mm.received_requests()
                    .await
                    .unwrap()
                    .iter()
                    .map(|q| q.headers["authorization"].to_str().unwrap().to_owned())
                    .collect();
            used.sort();
            used.dedup();
            used
        };
        let refused = aurora_protocol::connector::ErrorCode::Forbidden;
        // The shared bot's work: no presence token at all.
        assert_eq!(r.integ.channel(DM).await.unwrap_err().code, refused);
        assert_eq!(used().await, ["Bearer bot"]);
        // A's work: A's token, never B's.
        let e = as_presence(Some(a), r.integ.channel(DM)).await.unwrap_err();
        assert_eq!(e.code, refused);
        assert_eq!(used().await, ["Bearer a-token", "Bearer bot"]);
        // B's own work reads its direct message.
        let ch = as_presence(Some(b), r.integ.channel(DM)).await.unwrap();
        assert_eq!(ch.kind, "D");
    }

    // ------------------------------------------------ a pasted account's token (SEC-185 (1))

    const PA: Uuid = Uuid::from_u128(7);
    const PB: Uuid = Uuid::from_u128(9);
    const A_BOT: &str = "abot0000000000000000000001";
    const B_BOT: &str = "bbot0000000000000000000001";
    const HIDDEN: &str = "hide0000000000000000000001";
    const THREAD: &str = "root0000000000000000000001";
    const FILE: &str = "file0000000000000000000001";

    fn own_presence(id: Uuid, bot: &str, token: &str, pasted: bool, version: u64) -> Presence {
        let mut v = json!({
            "id": id, "integration_id": Uuid::from_u128(1), "mode": "dedicated",
            "agent": {"id": Uuid::from_u128(8), "handle": "x", "name": "X"},
            "platform_user_ref": bot, "handle": "x", "credentials": {"bot_token": token},
            "credentials_version": version, "status": "active"
        });
        if pasted {
            v["origin"] = json!("pasted");
        }
        serde_json::from_value(v).unwrap()
    }

    /// `GET path` with `token` answers `status` and `body`.
    async fn answers(mm: &MockServer, at: &str, token: &str, status: u16, body: Value) {
        Mock::given(method("GET"))
            .and(path(format!("/api/v4{at}")))
            .and(wiremock::matchers::header(
                "authorization",
                format!("Bearer {token}").as_str(),
            ))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(mm)
            .await;
    }

    /// The tokens that asked anything whose path holds `part`.
    async fn tokens_used(mm: &MockServer, part: &str) -> Vec<String> {
        let mut used: Vec<String> = mm
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|q| q.url.path().contains(part))
            .map(|q| {
                q.headers["authorization"]
                    .to_str()
                    .unwrap()
                    .trim_start_matches("Bearer ")
                    .to_owned()
            })
            .collect();
        used.sort();
        used.dedup();
        used
    }

    /// What only B's own token reads: a private channel, a user, a thread and a file.
    async fn only_b_can_see(r: &Rig) {
        let channel = json!({"id": HIDDEN, "team_id": TEAM, "type": "P", "name": "secret-room",
            "display_name": "Secret"});
        for (at, body) in [
            (format!("/channels/{HIDDEN}"), channel),
            (format!("/channels/{HIDDEN}/members/{B_BOT}"), json!({})),
            (
                format!("/users/{USER}"),
                json!({"id": USER, "username": "seen-by-b"}),
            ),
            (
                format!("/posts/{THREAD}/thread"),
                json!({"order": [], "posts": {}}),
            ),
            (
                format!("/files/{FILE}/info"),
                json!({"id": FILE, "name": "f", "size": 99}),
            ),
            (
                format!("/channels/{HIDDEN}/stats"),
                json!({"member_count": 3}),
            ),
        ] {
            answers(&r.mm, &at, "b-token", 200, body).await;
            for refused in ["bot", "a-token"] {
                answers(&r.mm, &at, refused, 403, json!({"message": "no"})).await;
            }
        }
        r.integ.dynamic.write().unwrap().presences = presence_bots(&[
            own_presence(PA, A_BOT, "a-token", false, 1),
            own_presence(PB, B_BOT, "b-token", false, 1),
        ]);
    }

    fn own_op(
        kind: &str,
        presence: Option<Uuid>,
        payload: Value,
    ) -> aurora_protocol::connector::Operation {
        let mut op = json!({"op_id": Uuid::from_u128(11), "kind": kind,
            "integration_id": Uuid::from_u128(1), "payload": payload});
        if let Some(p) = presence {
            op["presence_id"] = json!(p);
        }
        serde_json::from_value(op).unwrap()
    }

    /// A presence's token reads the history, a file and the space of **its own** operations
    /// only: never for another presence's, nor the shared bot's.
    #[tokio::test]
    async fn a_dedicated_bots_token_serves_only_its_own_operations() {
        let r = rig_with(
            |_| "https://connector.test".into(),
            ["history", "files"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        )
        .await;
        only_b_can_see(&r).await;
        let history = json!({"space_ref": HIDDEN, "thread_ref": THREAD, "limit": 10});
        // The file is refused as too large once it can be read: nothing else is needed.
        let file = json!({"file_ref": FILE, "max_bytes": 1, "conversation_id": Uuid::from_u128(5)});
        for (kind, payload) in [("history.read", history), ("file.fetch", file)] {
            for who in [None, Some(PA)] {
                let e = crate::ops::execute(&r.integ, None, &own_op(kind, who, payload.clone()))
                    .await
                    .unwrap_err();
                assert_eq!(e.code.as_str(), "forbidden", "{kind} {who:?}: {e:?}");
            }
        }
        let space = |who: Option<Uuid>| {
            let mut p = json!({"space_ref": HIDDEN});
            if let Some(w) = who {
                p["presence_id"] = json!(w);
            }
            own_op("space.info", None, p)
        };
        for who in [None, Some(PA)] {
            assert!(
                crate::ops::execute(&r.integ, None, &space(who))
                    .await
                    .is_err(),
                "{who:?}"
            );
        }
        assert!(
            !tokens_used(&r.mm, "/")
                .await
                .contains(&"b-token".to_owned()),
            "B's token was used for another's work"
        );
        // B's own.
        let op = own_op(
            "history.read",
            Some(PB),
            json!({"space_ref": HIDDEN, "thread_ref": THREAD, "limit": 10}),
        );
        crate::ops::execute(&r.integ, None, &op).await.unwrap();
        let op = own_op(
            "file.fetch",
            Some(PB),
            json!({"file_ref": FILE, "max_bytes": 1, "conversation_id": Uuid::from_u128(5)}),
        );
        let e = crate::ops::execute(&r.integ, None, &op).await.unwrap_err();
        assert_eq!(e.code.as_str(), "too_large", "{e:?}");
        let info = crate::ops::execute(&r.integ, None, &space(Some(PB)))
            .await
            .unwrap();
        assert_eq!(info["space"]["member_count"], 3, "{info}");
    }

    /// What B's own token read stays out of the integration's caches: A's message does not
    /// render the channel's name, and nobody else is told of the channel or the user.
    #[tokio::test]
    async fn what_a_bots_own_token_read_serves_nobody_else() {
        let r = rig().await;
        only_b_can_see(&r).await;
        let b = Some(PB);
        assert_eq!(
            as_presence(b, r.integ.channel(HIDDEN)).await.unwrap().name,
            "secret-room"
        );
        assert_eq!(
            as_presence(b, r.integ.user(USER)).await.unwrap().username,
            "seen-by-b"
        );
        assert_eq!(as_presence(b, r.integ.member_count(HIDDEN)).await, Some(3));
        assert!(as_presence(b, r.integ.is_channel_member(HIDDEN, B_BOT)).await);
        let refs = MentionRefs {
            spaces: vec![HIDDEN.to_owned()],
            users: vec![USER.to_owned()],
            ..MentionRefs::default()
        };
        for who in [Some(PA), None] {
            assert!(as_presence(who, r.integ.channel(HIDDEN)).await.is_err());
            assert!(as_presence(who, r.integ.user(USER)).await.is_err());
            assert_eq!(as_presence(who, r.integ.member_count(HIDDEN)).await, None);
            assert!(!as_presence(who, r.integ.is_channel_member(HIDDEN, B_BOT)).await);
            let lk = as_presence(who, r.integ.lookups(&refs, A_BOT)).await;
            assert!(lk.spaces.is_empty() && lk.users.is_empty(), "{who:?}");
        }
        let lookup = own_op("user.lookup", None, json!({"user_ref": USER}));
        assert!(crate::ops::execute(&r.integ, None, &lookup).await.is_err());
    }

    /// A channel is named in a message only when the bot that sends it is in it.
    #[tokio::test]
    async fn a_channel_is_named_only_when_the_sender_is_in_it() {
        let r = rig().await;
        answers(
            &r.mm,
            &format!("/channels/{CH}/members/{BOT}"),
            "bot",
            200,
            json!({}),
        )
        .await;
        answers(
            &r.mm,
            &format!("/channels/{CH}/members/{A_BOT}"),
            "bot",
            404,
            json!({"message": "no"}),
        )
        .await;
        let refs = MentionRefs {
            spaces: vec![CH.to_owned()],
            ..MentionRefs::default()
        };
        assert_eq!(
            r.integ
                .lookups(&refs, BOT)
                .await
                .spaces
                .get(CH)
                .map(String::as_str),
            Some("general")
        );
        assert!(r.integ.lookups(&refs, A_BOT).await.spaces.is_empty());
    }

    /// The paths A's token asked.
    async fn asked_by_a(mm: &MockServer) -> Vec<String> {
        let mut asked: Vec<String> = mm
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|q| {
                q.headers
                    .get("authorization")
                    .is_some_and(|v| v.to_str().unwrap().ends_with("a-token"))
            })
            .map(|q| q.url.path().to_owned())
            .collect();
        asked.sort();
        asked.dedup();
        asked
    }

    /// (C-1233) A pasted account's token is used for nothing but the check until the check has
    /// passed once: no operation, no catch-up, no read of its own. One that fails it is dropped
    /// and reported.
    #[tokio::test]
    async fn an_unchecked_pasted_accounts_token_is_used_for_nothing() {
        let declared: BTreeSet<String> = ["history"].into_iter().map(str::to_owned).collect();
        let r = rig_with(|_| "https://connector.test".into(), declared).await;
        let checks = ["/api/v4/users/me".to_owned()];
        answers(&r.mm, "/users/me", "a-token", 500, json!({})).await;
        r.integ.dynamic.write().unwrap().presences =
            presence_bots(&[own_presence(PA, A_BOT, "a-token", true, 1)]);
        let post = || {
            own_op(
                "message.post",
                None,
                json!({"target": {"space_ref": CH}, "sender": {"presence_id": PA},
                    "content": {"text": "hi"}, "op_marker": "m1"}),
            )
        };
        let history = own_op(
            "history.read",
            Some(PA),
            json!({"space_ref": CH, "limit": 5}),
        );
        for op in [post(), history] {
            let e = crate::ops::execute(&r.integ, None, &op).await.unwrap_err();
            assert_eq!(e.code.as_str(), "unavailable", "{e:?}");
        }
        r.integ.catch_up().await;
        assert!(
            as_presence(Some(PA), r.integ.channel(HIDDEN))
                .await
                .is_err()
        );
        assert_eq!(asked_by_a(&r.mm).await, checks);

        // Mattermost answers the check: the same operation goes out with the token.
        r.mm.reset().await;
        answers(
            &r.mm,
            "/users/me",
            "a-token",
            200,
            json!({"roles": "system_user"}),
        )
        .await;
        answers(
            &r.mm,
            "/users/me/teams",
            "a-token",
            200,
            json!([{"id": TEAM}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/api/v4/posts"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": "post0000000000000000000009", "channel_id": CH, "user_id": A_BOT,
                "message": "hi", "create_at": 1
            })))
            .mount(&r.mm)
            .await;
        crate::ops::execute(&r.integ, None, &post()).await.unwrap();
        assert!(
            asked_by_a(&r.mm)
                .await
                .contains(&"/api/v4/posts".to_owned()),
            "{:?}",
            asked_by_a(&r.mm).await
        );

        // A socket opening again asks again, and one that now fails is never used.
        r.integ.check_again(PA);
        r.mm.reset().await;
        answers(
            &r.mm,
            "/users/me",
            "a-token",
            200,
            json!({"roles": "system_user system_admin"}),
        )
        .await;
        let e = crate::ops::execute(&r.integ, None, &post())
            .await
            .unwrap_err();
        assert_eq!(e.code.as_str(), "not_found", "{e:?}");
        assert_eq!(asked_by_a(&r.mm).await, checks);
        assert_eq!(
            removed(&r).await,
            [(PA.to_string(), "account_too_powerful".to_owned())]
        );
    }

    /// The rig's integration as the config feed would serve it again.
    fn feed_integration(r: &Rig) -> Integration {
        serde_json::from_value(json!({
            "id": Uuid::from_u128(1), "org_id": Uuid::nil(), "tenant_ref": format!("mm.test/{TEAM}"),
            "tenant_label": "T", "status": "active", "config": {"server_url": r.mm.uri()},
            "credentials": {"bot_token": "bot"}
        }))
        .unwrap()
    }

    /// The reasons the fake core was told for presences that were removed.
    async fn removed(r: &Rig) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for q in r.core.received_requests().await.unwrap() {
            let body: Value = serde_json::from_slice(&q.body).unwrap_or_default();
            for e in body["events"].as_array().into_iter().flatten() {
                if e["kind"] == "presence.removed" {
                    out.push((
                        e["payload"]["presence_id"].as_str().unwrap().to_owned(),
                        e["payload"]["reason"].as_str().unwrap().to_owned(),
                    ));
                }
            }
        }
        out
    }

    /// (C-1233) A pasted account is checked again before its socket opens and with the token
    /// checks: one that gained rights or left the team is reported and no longer used, until
    /// newer credentials arrive. A created bot is not checked.
    #[tokio::test]
    async fn a_pasted_account_that_may_no_longer_be_one_is_dropped() {
        let ok_teams = json!([{"id": TEAM}]);
        for (me, teams, reason) in [
            (
                json!({"roles": "system_user system_admin"}),
                ok_teams.clone(),
                "account_too_powerful",
            ),
            (
                json!({"roles": "system_user"}),
                json!([]),
                "account_not_in_team",
            ),
        ] {
            let r = rig().await;
            answers(&r.mm, "/users/me", "a-token", 200, me).await;
            answers(&r.mm, "/users/me/teams", "a-token", 200, teams).await;
            let presence = own_presence(PA, A_BOT, "a-token", true, 1);
            r.integ.dynamic.write().unwrap().presences =
                presence_bots(std::slice::from_ref(&presence));
            // The socket is never opened: the check comes first.
            r.integ.sync_bot_sockets();
            let deadline = Instant::now() + Duration::from_secs(5);
            while removed(&r).await.is_empty() {
                assert!(Instant::now() < deadline, "{reason} was not reported");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(removed(&r).await, [(PA.to_string(), reason.to_owned())]);
            assert!(r.integ.snapshot().presences.is_empty());
            assert!(tokens_used(&r.mm, "websocket").await.is_empty());
            // The same credentials stay unused, whatever the feed still says.
            let (integration, declared) = (feed_integration(&r), BTreeSet::new());
            r.integ
                .update(&integration, std::slice::from_ref(&presence), &declared);
            assert!(r.integ.snapshot().presences.is_empty());
            // Newer ones are tried.
            let newer = own_presence(PA, A_BOT, "a-token", true, 2);
            r.integ.update(&integration, &[newer], &declared);
            assert_eq!(r.integ.snapshot().presences.len(), 1);
            r.integ.handle.close();
        }
        let r = rig().await;
        answers(&r.mm, "/users/me", "a-token", 500, json!({})).await;
        r.integ.dynamic.write().unwrap().presences =
            presence_bots(&[own_presence(PA, A_BOT, "a-token", true, 1)]);
        assert_eq!(r.integ.recheck(PA).await, Standing::Unknown);
        assert_eq!(r.integ.snapshot().presences.len(), 1);
        r.integ.dynamic.write().unwrap().presences =
            presence_bots(&[own_presence(PB, B_BOT, "b-token", false, 1)]);
        assert_eq!(r.integ.recheck(PB).await, Standing::Fine);
        assert!(
            tokens_used(&r.mm, "/users/me")
                .await
                .iter()
                .all(|t| t != "b-token")
        );
    }

    /// (C-1233) A narrowing stored before `presence_provision` existed narrows creating bots
    /// only.
    #[test]
    fn a_narrowing_stored_before_presence_provision_keeps_dedicated() {
        let mut declared: BTreeSet<String> =
            ["presence_dedicated", "presence_provision", "threads"]
                .into_iter()
                .map(str::to_owned)
                .collect();
        // Without the declaration it is taken as written.
        let stored = json!({"_capabilities": {"presence_dedicated": false}});
        assert!(!effective_caps(&declared, &stored).contains("presence_dedicated"));
        declared.insert("legacy_dedicated_narrowing".to_owned());
        let caps = effective_caps(
            &declared,
            &json!({"_capabilities": {"presence_dedicated": false}}),
        );
        assert!(caps.contains("presence_dedicated"));
        assert!(!caps.contains("presence_provision"));
        // Stored by this version: taken as written.
        let caps = effective_caps(
            &declared,
            &json!({"_capabilities": {"presence_dedicated": false, "presence_provision": true}}),
        );
        assert!(!caps.contains("presence_dedicated"));
    }

    #[test]
    fn capabilities_only_narrow() {
        let declared: BTreeSet<String> = ["threads", "ephemeral", "files", "edits"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let cfg = json!({"_capabilities": {"ephemeral": false, "files": {"max_bytes": 1}, "history": true}});
        let caps = effective_caps(&declared, &cfg);
        assert!(!caps.contains("ephemeral"));
        assert!(caps.contains("files"));
        assert!(caps.contains("threads"));
        // `history` was never declared: the integration cannot widen the set.
        assert!(!caps.contains("history"));
        assert_eq!(effective_caps(&declared, &json!({})), declared);
    }

    #[test]
    fn posts_list_answers_are_flattened() {
        let v =
            json!({"order": ["a"], "posts": {"a": {"id": "a", "message": "x"}, "b": {"id": "b"}}});
        let mut ids: Vec<String> = posts_of(&v).into_iter().map(|p| p.id).collect();
        ids.sort();
        assert_eq!(ids, ["a", "b"]);
        assert!(posts_of(&json!({})).is_empty());
    }

    // ------------------------------------------------ a fake Mattermost + a fake core (FIX-139)

    use aurora_connector_sdk::{CoreClient, RetryPolicy, spawn_event_poster};
    use aurora_protocol::connector::{EventsRequest, EventsResponse, SharedBot, SpaceInfoOp};
    use wiremock::matchers::{method, path, path_regex};
    use wiremock::{Mock, MockServer, Request as WmRequest, Respond, ResponseTemplate};

    const TEAM: &str = "team0000000000000000000001";
    const CH: &str = "chan0000000000000000000001";
    const BOT: &str = "bot00000000000000000000001";
    const USER: &str = "user0000000000000000000001";

    /// The fake core accepts every event it is sent.
    struct AcceptAll;
    impl Respond for AcceptAll {
        fn respond(&self, req: &WmRequest) -> ResponseTemplate {
            let ev: EventsRequest = serde_json::from_slice(&req.body).unwrap();
            ResponseTemplate::new(200).set_body_json(EventsResponse {
                accepted: ev.events.iter().map(|e| e.event_id.clone()).collect(),
                duplicates: vec![],
                rejected: vec![],
            })
        }
    }

    /// `GET /channels/{id}/posts` over a fixed history, newest first, answering `page`/`per_page`
    /// like Mattermost (default 60 per page). `since` is ignored, as Mattermost ignores `page` with it.
    struct PagedPosts {
        newest_first: Vec<Value>,
    }
    impl Respond for PagedPosts {
        fn respond(&self, req: &WmRequest) -> ResponseTemplate {
            let q: HashMap<String, String> = req.url.query_pairs().into_owned().collect();
            let page: usize = q.get("page").and_then(|v| v.parse().ok()).unwrap_or(0);
            let per: usize = q.get("per_page").and_then(|v| v.parse().ok()).unwrap_or(60);
            let slice: Vec<&Value> = self
                .newest_first
                .iter()
                .skip(page * per)
                .take(per)
                .collect();
            let order: Vec<&Value> = slice.iter().map(|p| &p["id"]).collect();
            let posts: serde_json::Map<String, Value> = slice
                .iter()
                .map(|p| (p["id"].as_str().unwrap().to_owned(), (*p).clone()))
                .collect();
            ResponseTemplate::new(200).set_body_json(json!({"order": order, "posts": posts}))
        }
    }

    struct Rig {
        integ: Arc<Integ>,
        mm: MockServer,
        core: MockServer,
    }

    async fn rig() -> Rig {
        rig_with(|_| "https://connector.test".into(), BTreeSet::new()).await
    }

    /// `public` maps the Mattermost mock's address to the connector's callback address.
    async fn rig_with(public: impl FnOnce(&str) -> String, declared: BTreeSet<String>) -> Rig {
        let core = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/connector/events"))
            .respond_with(AcceptAll)
            .mount(&core)
            .await;
        let mm = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/api/v4/channels/{CH}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": CH, "team_id": TEAM, "type": "O", "name": "general", "display_name": "General"
            })))
            .mount(&mm)
            .await;
        let client =
            Arc::new(CoreClient::new(&core.uri(), "aun_test", RetryPolicy::default()).unwrap());
        let (tx, rx) = tokio::sync::watch::channel(false);
        let sink = spawn_event_poster(client, rx);
        std::mem::forget(tx);
        let settings = Settings {
            public_url: Some(public(&mm.uri())),
            hmac_key: b"k".to_vec(),
            catchup_window: Duration::from_secs(60),
            api_url: None,
            token_check: Duration::from_secs(3600),
            capabilities: None,
            test_control: false,
            net: crate::api::NetPolicy::allow_all(),
        };
        let id = Uuid::from_u128(1);
        let integration = Integration {
            id,
            org_id: Uuid::nil(),
            scope: None,
            tenant_ref: format!("mm.test/{TEAM}"),
            tenant_label: "T".into(),
            config: json!({"server_url": mm.uri()}),
            credentials: json!({"bot_token": "bot"}),
            credentials_version: 1,
            shared_bot: Some(SharedBot {
                platform_user_ref: BOT.into(),
                handle: "aurora".into(),
                display_name: "Aurora".into(),
            }),
            status: "active".into(),
        };
        let integ = Integ::from_config(
            &integration,
            &[],
            &declared,
            sink,
            IntegrationHandle::new(id),
            settings,
        )
        .unwrap();
        Rig {
            integ: Arc::new(integ),
            mm,
            core,
        }
    }

    impl Rig {
        async fn user_lookup(&self, delay: Duration) {
            Mock::given(method("GET"))
                .and(path(format!("/api/v4/users/{USER}")))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_delay(delay)
                        .set_body_json(json!({"id": USER, "username": "alice"})),
                )
                .mount(&self.mm)
                .await;
        }

        /// `(kind, event_id)` of the events the core received, in arrival order.
        async fn core_events(&self) -> Vec<(String, String)> {
            let mut out = Vec::new();
            for r in self.core.received_requests().await.unwrap() {
                if let Ok(req) = serde_json::from_slice::<EventsRequest>(&r.body) {
                    out.extend(
                        req.events
                            .iter()
                            .map(|e| (e.kind.as_str().to_owned(), e.event_id.clone())),
                    );
                }
            }
            out
        }

        /// Waits (bounded) until the core has `n` events, then returns them.
        async fn core_events_n(&self, n: usize) -> Vec<(String, String)> {
            let end = Instant::now() + Duration::from_secs(30);
            loop {
                let ev = self.core_events().await;
                if ev.len() >= n || Instant::now() >= end {
                    return ev;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    fn mm_post(id: &str, create_at: i64, deleted: bool) -> Value {
        json!({"id": id, "create_at": create_at, "update_at": create_at,
               "delete_at": if deleted { create_at + 1 } else { 0 },
               "user_id": USER, "channel_id": CH, "message": "hello", "type": ""})
    }

    fn ws_post_event(kind: &str, post: &Value, seq: i64) -> WsEvent {
        serde_json::from_value(json!({
            "event": kind, "data": {"post": post.to_string()},
            "broadcast": {"channel_id": CH}, "seq": seq
        }))
        .unwrap()
    }

    fn approval_card_content() -> Value {
        use aurora_channels::{Block, ButtonItem, ButtonStyle, Card};
        let card = Card::new(vec![
            Block::header("Approval needed"),
            Block::buttons(vec![ButtonItem::new(
                "Allow once",
                ButtonStyle::Primary,
                "tok-a".into(),
            )])
            .unwrap(),
        ])
        .unwrap();
        json!({"card": card})
    }

    fn buttons_declared() -> BTreeSet<String> {
        ["buttons", "menus"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn same_origin_compares_scheme_host_and_port() {
        assert!(same_origin(
            "https://mm.example/mm/actions",
            "https://mm.example"
        ));
        assert!(same_origin(
            "https://mm.example:443/x",
            "https://mm.example/"
        ));
        assert!(!same_origin("https://mm.example", "http://mm.example"));
        assert!(!same_origin(
            "https://mm.example:8065",
            "https://mm.example"
        ));
        assert!(!same_origin(
            "https://aurora.example/connectors/mm",
            "https://mm.example"
        ));
        assert!(!same_origin("nonsense", "https://mm.example"));
    }

    /// (FIX-209, D-446) A callback address on the Mattermost server's own origin counts as none:
    /// the card falls back to text (no `actions` in the attachment). A different origin keeps them.
    #[tokio::test]
    async fn a_callback_address_on_the_mattermost_server_gives_no_buttons() {
        let own = rig_with(
            |mm| format!("{mm}/connectors/mattermost"),
            buttons_declared(),
        )
        .await;
        assert!(own.integ.callback_is_server());
        assert_eq!(own.integ.actions_url(), None);
        let (_, attachments) =
            crate::ops::render_content(&own.integ, &approval_card_content(), BOT)
                .await
                .unwrap();
        assert!(
            attachments.iter().all(|a| a
                .get("actions")
                .is_none_or(|x| x.as_array().is_some_and(Vec::is_empty))),
            "{attachments:?}"
        );

        let other = rig_with(
            |_| "https://aurora.example/connectors/mattermost".into(),
            buttons_declared(),
        )
        .await;
        assert!(!other.integ.callback_is_server());
        let (_, attachments) =
            crate::ops::render_content(&other.integ, &approval_card_content(), BOT)
                .await
                .unwrap();
        assert!(
            attachments.iter().any(|a| a
                .get("actions")
                .and_then(Value::as_array)
                .is_some_and(|x| !x.is_empty())),
            "{attachments:?}"
        );
    }

    /// A person posts and deletes straight away while the author lookup is slow: the core must
    /// see `message.posted` and then `message.deleted`, never the deletion first and a "posted"
    /// with the original text after it (a message that would stay visible).
    #[tokio::test]
    async fn a_post_and_its_immediate_deletion_reach_the_core_in_order() {
        let rig = rig().await;
        rig.user_lookup(Duration::from_millis(400)).await;
        let post = mm_post("post0000000000000000000001", now_ms(), false);
        rig.integ
            .dispatch_ws_event(ws_post_event("posted", &post, 1), None);
        rig.integ
            .dispatch_ws_event(ws_post_event("post_deleted", &post, 2), None);
        let ev = rig.core_events_n(2).await;
        let kinds: Vec<&str> = ev.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(kinds, ["message.posted", "message.deleted"], "{ev:?}");
    }

    /// A gap longer than one page: catch-up delivers every post of it, oldest first.
    #[tokio::test]
    async fn catch_up_pages_through_a_gap_longer_than_one_page() {
        const N: usize = 450;
        let rig = rig().await;
        let ids = mount_history(&rig, N).await;

        rig.integ.catch_up().await;

        let got = posted_ids(rig.core_events_n(N).await);
        assert_eq!(got.len(), N, "catch-up lost messages");
        assert_eq!(got, ids, "catch-up replayed out of order");
    }

    /// Past the page cap the oldest posts of the gap are dropped (and logged), the newest are
    /// delivered in order, and the fetch does not go on forever.
    #[tokio::test]
    async fn catch_up_stops_at_its_page_cap_keeping_the_newest_posts() {
        let rig = rig().await;
        let ids = mount_history(&rig, 20).await;

        rig.integ.catch_up_paged(5, 3).await;

        let got = posted_ids(rig.core_events_n(15).await);
        assert_eq!(got, ids[5..], "the newest 15 of 20, oldest first");
        let pages = rig
            .mm
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path().ends_with("/posts"))
            .count();
        assert_eq!(pages, 3, "a fourth page was fetched");
    }

    /// Mounts a channel list and a history of `n` posts (ids ascending with age) and returns
    /// the `posted:` event ids the core should see, oldest first.
    async fn mount_history(rig: &Rig, n: usize) -> Vec<String> {
        rig.user_lookup(Duration::ZERO).await;
        Mock::given(method("GET"))
            .and(path(format!("/api/v4/users/{BOT}/teams/{TEAM}/channels")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                "id": CH, "team_id": TEAM, "type": "O", "name": "general"
            }])))
            .mount(&rig.mm)
            .await;
        let base = now_ms() - 30_000;
        let mut history: Vec<Value> = (0..n)
            .map(|i| {
                mm_post(
                    &format!("post{i:022}"),
                    base + i64::try_from(i).unwrap() * 10,
                    false,
                )
            })
            .collect();
        let ids = history
            .iter()
            .map(|p| format!("posted:{}", p["id"].as_str().unwrap()))
            .collect();
        history.reverse();
        Mock::given(method("GET"))
            .and(path_regex(format!("^/api/v4/channels/{CH}/posts$")))
            .respond_with(PagedPosts {
                newest_first: history,
            })
            .mount(&rig.mm)
            .await;
        ids
    }

    fn posted_ids(events: Vec<(String, String)>) -> Vec<String> {
        events.into_iter().map(|(_, id)| id).collect()
    }

    // ------------------------------------------------ `~channel` resolution (FIX-219, D-460)

    fn cid(n: u32) -> String {
        format!("chn{n:023}")
    }

    async fn mount_channel(rig: &Rig, name: &str, id: &str, kind: &str, team: &str, deleted: i64) {
        Mock::given(method("GET"))
            .and(path(format!("/api/v4/teams/{TEAM}/channels/name/{name}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": id, "team_id": team, "type": kind, "name": name,
                "display_name": format!("Display {name}"), "delete_at": deleted
            })))
            .mount(&rig.mm)
            .await;
    }

    /// `GET /channels/{id}/members/{USER}`: 200, or the given error status.
    async fn mount_member(rig: &Rig, id: &str, status: u16) {
        let body = if status == 200 {
            json!({"channel_id": id, "user_id": USER})
        } else {
            json!({"id": "x", "message": "no", "status_code": status})
        };
        Mock::given(method("GET"))
            .and(path(format!("/api/v4/channels/{id}/members/{USER}")))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&rig.mm)
            .await;
    }

    async fn api_calls(rig: &Rig, needle: &str) -> usize {
        rig.mm
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path().contains(needle))
            .count()
    }

    fn names(ns: &[&str]) -> Vec<String> {
        ns.iter().map(|s| (*s).to_owned()).collect()
    }

    #[tokio::test]
    async fn open_channels_of_the_team_resolve() {
        let rig = rig().await;
        mount_channel(&rig, "town-square", &cid(1), "O", TEAM, 0).await;
        let got = rig
            .integ
            .channels_by_names(&names(&["town-square"]), USER)
            .await;
        assert_eq!(got["town-square"].id, cid(1));
    }

    #[tokio::test]
    async fn a_private_channel_resolves_only_for_a_member_author() {
        let stranger = rig().await;
        mount_channel(&stranger, "secret", &cid(2), "P", TEAM, 0).await;
        mount_member(&stranger, &cid(2), 404).await;
        // D-460(c): not a member → no entry, so no label and no display name can leak.
        let got = stranger
            .integ
            .channels_by_names(&names(&["secret"]), USER)
            .await;
        assert!(got.is_empty());

        let member = rig().await;
        mount_channel(&member, "secret", &cid(2), "P", TEAM, 0).await;
        mount_member(&member, &cid(2), 200).await;
        let got = member
            .integ
            .channels_by_names(&names(&["secret"]), USER)
            .await;
        assert_eq!(got["secret"].id, cid(2));
    }

    #[tokio::test]
    async fn a_failed_membership_lookup_fails_closed() {
        let rig = rig().await;
        mount_channel(&rig, "secret", &cid(2), "P", TEAM, 0).await;
        mount_member(&rig, &cid(2), 500).await;
        let got = rig.integ.channels_by_names(&names(&["secret"]), USER).await;
        assert!(got.is_empty());
        // Nothing mounted at all for another private channel: also "no".
        mount_channel(&rig, "other", &cid(3), "P", TEAM, 0).await;
        let got = rig.integ.channels_by_names(&names(&["other"]), USER).await;
        assert!(got.is_empty());
    }

    #[tokio::test]
    async fn deleted_foreign_and_direct_channels_never_resolve() {
        let rig = rig().await;
        mount_channel(&rig, "gone", &cid(4), "O", TEAM, 5).await;
        mount_channel(
            &rig,
            "elsewhere",
            &cid(5),
            "O",
            "team0000000000000000000002",
            0,
        )
        .await;
        mount_channel(&rig, "dm", &cid(6), "D", TEAM, 0).await;
        mount_channel(&rig, "group", &cid(7), "G", TEAM, 0).await;
        mount_member(&rig, &cid(6), 200).await;
        mount_member(&rig, &cid(7), 200).await;
        // `nothing` has no mock at all: the mock server answers 404.
        let got = rig
            .integ
            .channels_by_names(
                &names(&["gone", "elsewhere", "dm", "group", "nothing"]),
                USER,
            )
            .await;
        assert!(got.is_empty(), "{got:?}");
    }

    #[tokio::test]
    async fn lookups_are_capped_and_cached() {
        let rig = rig().await;
        let all: Vec<String> = (0..11).map(|i| format!("c{i}")).collect();
        for (i, n) in all.iter().enumerate() {
            mount_channel(&rig, n, &cid(10 + u32::try_from(i).unwrap()), "O", TEAM, 0).await;
        }
        let got = rig.integ.channels_by_names(&all, USER).await;
        assert_eq!(got.len(), 10);
        assert!(!got.contains_key("c10"));
        assert_eq!(api_calls(&rig, "/channels/name/").await, 10);
        // The same names again (and a repeated one) cost no further call, negative answers included.
        rig.integ.channels_by_names(&all, USER).await;
        rig.integ.channel_by_name("nothing").await;
        rig.integ.channel_by_name("nothing").await;
        assert_eq!(api_calls(&rig, "/channels/name/").await, 11);
    }

    #[test]
    fn the_channel_caches_are_bounded() {
        let mut m: HashMap<String, (Instant, bool)> = HashMap::new();
        for i in 0..(CHANNEL_CACHE_MAX * 3) {
            insert_bounded(&mut m, format!("n{i}"), true);
            assert!(m.len() <= CHANNEL_CACHE_MAX, "grew to {}", m.len());
        }
        assert!(!m.is_empty());
        // Expired entries go on the next insert.
        let old = Instant::now() - CHANNEL_NAME_TTL - Duration::from_secs(1);
        let mut e: HashMap<u32, (Instant, bool)> = (0..10).map(|i| (i, (old, true))).collect();
        insert_bounded(&mut e, 99, false);
        assert_eq!(e.len(), 1);
    }

    // ------------------------------------------------------------ member counts (C-1226)

    async fn mount_stats(rig: &Rig, id: &str, answer: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(format!("/api/v4/channels/{id}/stats")))
            .and(wiremock::matchers::query_param(
                "exclude_files_count",
                "true",
            ))
            .respond_with(answer)
            .mount(&rig.mm)
            .await;
    }

    fn stats(n: u64) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"channel_id": "x", "member_count": n}))
    }

    fn channel_of(id: &str, kind: &str) -> MmChannel {
        MmChannel {
            id: id.into(),
            kind: kind.into(),
            team_id: TEAM.into(),
            ..MmChannel::default()
        }
    }

    /// The `space` of every event the core received.
    async fn event_spaces(rig: &Rig) -> Vec<Value> {
        let mut out = Vec::new();
        for r in rig.core.received_requests().await.unwrap() {
            if let Ok(req) = serde_json::from_slice::<EventsRequest>(&r.body) {
                out.extend(req.events.iter().map(|e| e.payload["space"].clone()));
            }
        }
        out
    }

    #[tokio::test]
    async fn a_posts_event_carries_the_member_count_read_once() {
        let rig = rig().await;
        rig.user_lookup(Duration::ZERO).await;
        mount_stats(&rig, CH, stats(101)).await;
        for n in 1..=3 {
            let p: MmPost = serde_json::from_value(mm_post(&cid(90 + n), now_ms(), false)).unwrap();
            rig.integ.handle_post(&p).await;
        }
        rig.core_events_n(3).await;
        let spaces = event_spaces(&rig).await;
        assert_eq!(spaces.len(), 3);
        for s in spaces {
            assert_eq!(s["member_count"], json!(101), "{s}");
        }
        assert_eq!(api_calls(&rig, "/stats").await, 1, "cached per channel");
    }

    #[tokio::test]
    async fn a_direct_message_has_no_count_and_is_not_asked_about() {
        let rig = rig().await;
        let s = rig.integ.space_of(&channel_of(&cid(6), "D")).await;
        assert_eq!(s.member_count, None);
        assert_eq!(api_calls(&rig, "/stats").await, 0);
    }

    #[tokio::test]
    async fn stats_that_cannot_be_read_leave_the_count_out() {
        let rig = rig().await;
        mount_stats(&rig, &cid(2), ResponseTemplate::new(500)).await;
        mount_stats(
            &rig,
            &cid(3),
            ResponseTemplate::new(200).set_body_json(json!({"member_count": "many"})),
        )
        .await;
        for id in [cid(2), cid(3)] {
            let s = rig.integ.space_of(&channel_of(&id, "O")).await;
            assert_eq!(s.member_count, None, "{id}");
            // The failure is remembered: no second call at once.
            let calls = api_calls(&rig, &format!("{id}/stats")).await;
            rig.integ.space_of(&channel_of(&id, "O")).await;
            assert_eq!(api_calls(&rig, &format!("{id}/stats")).await, calls);
            assert_eq!(rig.integ.cached_member_count(&id), Some(None));
        }
    }

    #[tokio::test]
    async fn space_info_answers_only_for_the_teams_channels_a_bot_is_in() {
        let rig = rig().await;
        for (id, team, member) in [
            (cid(21), TEAM, 200),
            (cid(22), TEAM, 404),
            (cid(23), "team0000000000000000000002", 200),
        ] {
            Mock::given(method("GET"))
                .and(path(format!("/api/v4/channels/{id}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "id": id, "team_id": team, "type": "P", "name": "n", "display_name": "N"
                })))
                .mount(&rig.mm)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/api/v4/channels/{id}/members/{BOT}")))
                .respond_with(ResponseTemplate::new(member).set_body_json(json!({})))
                .mount(&rig.mm)
                .await;
            mount_stats(&rig, &id, stats(12)).await;
        }
        let asked = SpaceInfoOp {
            space_ref: cid(21),
            presence_id: None,
        };
        let ours = crate::ops::space_info(&rig.integ, asked).await.unwrap();
        assert_eq!(
            ours,
            json!({"space": {"ref": cid(21), "kind": "private", "label": "N", "member_count": 12}})
        );
        for id in [cid(22), cid(23), cid(24), "../users".to_owned()] {
            let e = crate::ops::space_info(
                &rig.integ,
                SpaceInfoOp {
                    space_ref: id.clone(),
                    presence_id: None,
                },
            )
            .await
            .unwrap_err();
            assert_eq!(
                e.code,
                aurora_protocol::connector::ErrorCode::NotFound,
                "{id}"
            );
        }
        assert_eq!(api_calls(&rig, &format!("{}/stats", cid(22))).await, 0);
    }

    #[tokio::test]
    async fn spaces_list_reads_the_counts_of_the_first_fifty_unknown_channels() {
        let rig = rig().await;
        let channels: Vec<Value> = (0..60)
            .map(|i| json!({"id": cid(100 + i), "team_id": TEAM, "type": "O", "name": format!("c{i}")}))
            .collect();
        Mock::given(method("GET"))
            .and(path(format!("/api/v4/users/{BOT}/teams/{TEAM}/channels")))
            .respond_with(ResponseTemplate::new(200).set_body_json(channels))
            .mount(&rig.mm)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"/api/v4/channels/[a-z0-9]+/stats"))
            .respond_with(stats(4))
            .mount(&rig.mm)
            .await;
        let counted = |v: &Value| {
            v["spaces"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|s| s["member_count"] == json!(4))
                .count()
        };
        let list = || aurora_protocol::connector::SpacesListOp {
            query: None,
            limit: 200,
        };
        let first = crate::ops::spaces_list(&rig.integ, list()).await.unwrap();
        assert_eq!(counted(&first), 50);
        assert_eq!(api_calls(&rig, "/stats").await, 50);
        // The cached ones cost nothing; the other ten are read now.
        let second = crate::ops::spaces_list(&rig.integ, list()).await.unwrap();
        assert_eq!(counted(&second), 60);
        assert_eq!(api_calls(&rig, "/stats").await, 60);
    }

    #[tokio::test]
    async fn membership_answers_are_cached() {
        let rig = rig().await;
        mount_member(&rig, &cid(2), 200).await;
        assert!(rig.integ.is_channel_member(&cid(2), USER).await);
        assert!(rig.integ.is_channel_member(&cid(2), USER).await);
        assert_eq!(api_calls(&rig, "/members/").await, 1);
    }
}
