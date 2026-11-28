//! One served integration: its GitLab server, its accounts (one per presence), their tokens and
//! the lookups they share (docs/26).

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use aurora_connector_sdk::{CoreClient, EventSink, IntegrationHandle};
use aurora_protocol::connector::*;
use serde_json::Value;
use tokio::sync::{Notify, watch};
use uuid::Uuid;

use crate::api::{Gl, Meter, NetPolicy, R, Session, Token, lock, normalize_server, server_label};
use crate::poll::{Recent, Stuck};
use crate::refs::{ItemType, ThreadRef};
use crate::todos::{Project, User};
use crate::unsaved::UnsavedTokens;

/// A user's account data (`bot`), a project's visibility.
const USER_TTL: Duration = Duration::from_secs(300);
const PROJECT_TTL: Duration = Duration::from_secs(300);
/// Whether a `@name` is a user (docs/26 §Rendering).
const NAME_TTL: Duration = Duration::from_secs(60);
const CACHE_MAX: usize = 2048;

/// Deployment settings shared by all integrations of this process. Everything but the first two
/// is fixed in production; tests shorten them.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Where GitLab reaches the doorbell.
    pub public_url: Option<String>,
    pub net: NetPolicy,
    /// Replaces the integration's server address for every request (tests only: no setting of
    /// an assignment reaches it).
    pub server_override: Option<String>,
    /// Replaces the integration's `poll_seconds` (tests only).
    pub poll_override: Option<Duration>,
    /// At most one doorbell poll per presence per this long.
    pub doorbell_gap: Duration,
    /// How long a `401` has to persist before the presence is reported dead (a replaced token
    /// reaches the host at its next config poll).
    pub dead_grace: Duration,
    /// Between two expiry checks of one presence.
    pub rotation_every: Duration,
    /// Whether the first expiry check runs with the first poll.
    pub check_on_start: bool,
    /// Delay of a write-back retry, doubling from the first to the second.
    pub writeback_backoff: (Duration, Duration),
    /// Between retries of a write-back the core refused.
    pub refused_retry: Duration,
    /// Platform requests per presence per window.
    pub budget: usize,
    pub budget_window: Duration,
    pub max_interval: Duration,
    /// The day "today" is (tests only).
    pub today: Option<chrono::NaiveDate>,
    /// When a failing to-do is tried again: after the first, doubling up to the second.
    pub stuck_backoff: (Duration, Duration),
    /// How long after a tag's event the same action, target and author is the same tag.
    pub collapse_window: Duration,
    /// Rotated tokens the core has not stored yet; one for the whole host process.
    pub unsaved: Arc<UnsavedTokens>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            public_url: None,
            net: NetPolicy::default(),
            server_override: None,
            poll_override: None,
            doorbell_gap: Duration::from_secs(5),
            dead_grace: Duration::from_secs(40),
            rotation_every: Duration::from_secs(86_400),
            check_on_start: true,
            writeback_backoff: (Duration::from_secs(1), Duration::from_secs(60)),
            refused_retry: Duration::from_secs(86_400),
            budget: 60,
            budget_window: Duration::from_secs(60),
            max_interval: Duration::from_secs(300),
            today: None,
            stuck_backoff: (Duration::from_secs(60), Duration::from_secs(3600)),
            collapse_window: Duration::from_secs(600),
            unsaved: Arc::default(),
        }
    }
}

impl Settings {
    pub fn today(&self) -> chrono::NaiveDate {
        self.today
            .unwrap_or_else(|| chrono::Utc::now().date_naive())
    }
}

/// A bounded cache with one lifetime.
#[derive(Debug)]
pub struct Cache<K, V> {
    ttl: Duration,
    map: Mutex<HashMap<K, (Instant, V)>>,
}

impl<K: Hash + Eq, V: Clone> Cache<K, V> {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            map: Mutex::new(HashMap::new()),
        }
    }

    pub fn get<Q>(&self, key: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        lock(&self.map)
            .get(key)
            .filter(|(at, _)| at.elapsed() < self.ttl)
            .map(|(_, v)| v.clone())
    }

    pub fn put(&self, key: K, value: V) {
        let mut m = lock(&self.map);
        m.retain(|_, (at, _)| at.elapsed() < self.ttl);
        if m.len() >= CACHE_MAX && !m.contains_key(&key) {
            m.clear();
        }
        m.insert(key, (Instant::now(), value));
    }
}

/// Where an item is: its project, and its number there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub project: u64,
    pub route: Route,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Item { kind: ItemType, iid: u64 },
    Commit { sha: String },
}

impl Location {
    /// `/api/v4/projects/:id/<issues|merge_requests>/:iid` or `…/repository/commits/:sha`.
    pub fn path(&self) -> String {
        let p = self.project;
        match &self.route {
            Route::Item { kind, iid } => {
                format!("/api/v4/projects/{p}/{}/{iid}", kind.collection())
            }
            Route::Commit { sha } => format!("/api/v4/projects/{p}/repository/commits/{sha}"),
        }
    }
}

/// The parts of an account that change.
#[derive(Debug)]
pub struct AccountState {
    /// The token the core last served and its version.
    pub served: Token,
    pub served_version: u64,
    pub connection: Option<Uuid>,
    /// The core serves the presence without credentials: nothing is polled.
    pub paused: bool,
    /// The served version that was reported dead: nothing is polled until it changes.
    pub dead: Option<u64>,
    pub user_ref: String,
    pub username: String,
    /// When the presence was attached, when the core says.
    pub attached_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// One presence: the agent's own GitLab account.
#[derive(Debug)]
pub struct Account {
    pub presence_id: Uuid,
    pub state: Mutex<AccountState>,
    pub meter: Meter,
    /// The doorbell rang.
    pub ring: Notify,
    /// The configuration changed.
    pub changed: Notify,
    /// The tags lately sent, so their duplicates are not.
    pub recent: Recent,
    pub stuck: Stuck,
    unsaved: Arc<UnsavedTokens>,
    stop: watch::Sender<bool>,
}

impl Account {
    /// The token in use: the one rotated from the served version and not stored yet, else the
    /// served one.
    pub fn token(&self) -> Token {
        let (connection, version, served) = {
            let st = lock(&self.state);
            (st.connection, st.served_version, st.served.clone())
        };
        connection
            .and_then(|c| self.unsaved.pending(c))
            .filter(|p| p.expected_version == version)
            .map_or(served, |p| p.token.clone())
    }

    pub fn user_ref(&self) -> String {
        lock(&self.state).user_ref.clone()
    }

    pub fn username(&self) -> String {
        lock(&self.state).username.clone()
    }

    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    pub fn stopped(&self) -> watch::Receiver<bool> {
        self.stop.subscribe()
    }
}

/// The settings of the integration's form that may change.
#[derive(Debug, Clone)]
pub struct Dynamic {
    pub poll: Duration,
    pub rotate_days_before: i64,
    pub token_lifetime_days: i64,
    pub doorbell_secret: Option<Token>,
}

const MIN_DOORBELL_SECRET: usize = 16;

fn number(config: &Value, name: &str, default: i64, min: i64, max: i64) -> i64 {
    config
        .get(name)
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()))
        .unwrap_or(default)
        .clamp(min, max)
}

impl Dynamic {
    fn of(i: &Integration, settings: &Settings) -> Self {
        let poll = u64::try_from(number(&i.config, "poll_seconds", 30, 15, 3600)).unwrap_or(30);
        Self {
            poll: settings.poll_override.unwrap_or(Duration::from_secs(poll)),
            rotate_days_before: number(&i.config, "rotate_days_before", 30, 1, 180),
            token_lifetime_days: number(&i.config, "token_lifetime_days", 365, 1, 3650),
            // Generated by the core and delivered as a credential, never as configuration.
            doorbell_secret: i
                .credentials
                .get("doorbell_secret")
                .and_then(Value::as_str)
                .filter(|s| s.len() >= MIN_DOORBELL_SECRET)
                .map(Token::new),
        }
    }
}

pub struct Integ {
    pub id: Uuid,
    /// The normalized server address (`tenant_ref`).
    pub server: String,
    pub gl: Gl,
    pub settings: Settings,
    pub sink: EventSink,
    pub handle: IntegrationHandle,
    pub core: Arc<Mutex<Option<Arc<CoreClient>>>>,
    pub dynamic: RwLock<Dynamic>,
    accounts: RwLock<BTreeMap<Uuid, Arc<Account>>>,
    pub users: Cache<u64, User>,
    pub names: Cache<String, Option<User>>,
    pub projects: Cache<u64, Project>,
    items: Mutex<HashMap<ThreadRef, Location>>,
}

impl Integ {
    pub fn new(
        i: &Integration,
        settings: Settings,
        sink: EventSink,
        handle: IntegrationHandle,
        core: Arc<Mutex<Option<Arc<CoreClient>>>>,
    ) -> Result<Self, String> {
        let configured = i
            .config
            .get("server_url")
            .and_then(Value::as_str)
            .ok_or("the integration has no server_url")?;
        let server = normalize_server(configured)?;
        let gl = Gl::new(
            settings.server_override.as_deref().unwrap_or(&server),
            &settings.net,
        )?;
        Ok(Self {
            id: i.id,
            server,
            gl,
            dynamic: RwLock::new(Dynamic::of(i, &settings)),
            settings,
            sink,
            handle,
            core,
            accounts: RwLock::new(BTreeMap::new()),
            users: Cache::new(USER_TTL),
            names: Cache::new(NAME_TTL),
            projects: Cache::new(PROJECT_TTL),
            items: Mutex::new(HashMap::new()),
        })
    }

    pub fn label(&self) -> String {
        server_label(&self.server)
    }

    pub fn dynamic(&self) -> Dynamic {
        self.dynamic
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn core_client(&self) -> Option<Arc<CoreClient>> {
        lock(&self.core).clone()
    }

    pub fn account(&self, id: Uuid) -> Option<Arc<Account>> {
        self.accounts
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned()
    }

    pub fn accounts(&self) -> Vec<Arc<Account>> {
        self.accounts
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// Applies the integration's settings and presences; returns the accounts that are new (each
    /// needs its poll task). A presence that is gone stops its task.
    pub fn apply(&self, i: &Integration, presences: &[Presence]) -> Vec<Arc<Account>> {
        *self.dynamic.write().unwrap_or_else(|e| e.into_inner()) = Dynamic::of(i, &self.settings);
        let mut accounts = self.accounts.write().unwrap_or_else(|e| e.into_inner());
        accounts.retain(|id, a| {
            let keep = presences.iter().any(|p| p.id == *id);
            if !keep {
                a.stop();
            }
            keep
        });
        let mut new = Vec::new();
        for p in presences {
            let token = p
                .credentials
                .as_ref()
                .and_then(|c| c.get("token"))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty());
            let version = p.credentials_version.unwrap_or(0);
            let username = p
                .handle
                .as_deref()
                .unwrap_or_default()
                .trim_start_matches('@')
                .to_owned();
            let user_ref = p.platform_user_ref.clone().unwrap_or_default();
            let attached_at = p
                .attached_at
                .as_deref()
                .and_then(|a| chrono::DateTime::parse_from_rfc3339(a).ok())
                .map(|a| a.with_timezone(&chrono::Utc));
            if let Some(a) = accounts.get(&p.id) {
                let mut st = lock(&a.state);
                st.user_ref = user_ref;
                st.attached_at = attached_at;
                st.username = username;
                st.connection = p.connection_id;
                match token {
                    None => st.paused = true,
                    Some(t) => {
                        // A new version is a new stored token (a person's, or this
                        // connector's own write-back): it replaces what is in use. The same
                        // version leaves a newer, not yet stored token in use.
                        if version != st.served_version {
                            st.served = Token::new(t);
                            st.served_version = version;
                            st.dead = None;
                        }
                        st.paused = false;
                    }
                }
                drop(st);
                a.changed.notify_one();
                continue;
            }
            let Some(t) = token else { continue };
            let a = Arc::new(Account {
                presence_id: p.id,
                state: Mutex::new(AccountState {
                    served: Token::new(t),
                    served_version: version,
                    connection: p.connection_id,
                    paused: false,
                    dead: None,
                    user_ref,
                    username,
                    attached_at,
                }),
                meter: Meter::new(self.settings.budget_window),
                ring: Notify::new(),
                changed: Notify::new(),
                recent: Recent::default(),
                stuck: Stuck::default(),
                unsaved: self.settings.unsaved.clone(),
                stop: watch::channel(false).0,
            });
            accounts.insert(p.id, a.clone());
            new.push(a);
        }
        new
    }

    pub fn stop_all(&self) {
        for a in self.accounts() {
            a.stop();
        }
    }

    // -------------------------------------------------------------- lookups

    pub fn remember_item(&self, thread: ThreadRef, at: Location) {
        let mut m = lock(&self.items);
        if m.len() >= CACHE_MAX * 4 {
            m.clear();
        }
        m.insert(thread, at);
    }

    /// Where `thread` is: from the to-do that named it, else asked through GraphQL.
    pub async fn locate(&self, s: &Session<'_>, thread: &ThreadRef) -> R<Location> {
        if let ThreadRef::Commit { project, sha } = thread {
            return Ok(Location {
                project: *project,
                route: Route::Commit { sha: sha.clone() },
            });
        }
        if let Some(at) = lock(&self.items).get(thread).cloned() {
            return Ok(at);
        }
        let ThreadRef::Item { kind, id } = thread else {
            unreachable!("commits returned above");
        };
        let at = crate::graphql::resolve(s, *kind, *id).await?;
        self.remember_item(thread.clone(), at.clone());
        Ok(at)
    }

    pub async fn user(&self, s: &Session<'_>, id: u64) -> R<User> {
        if let Some(u) = self.users.get(&id) {
            return Ok(u);
        }
        let u: User = parse(s.get(&format!("/api/v4/users/{id}")).await?)?;
        self.users.put(id, u.clone());
        Ok(u)
    }

    /// The user named `username` (without `@`); `None` when no user has that name.
    pub async fn user_named(&self, s: &Session<'_>, username: &str) -> R<Option<User>> {
        let key = username.to_ascii_lowercase();
        if let Some(u) = self.names.get(&key) {
            return Ok(u);
        }
        let reply = s.get_q("/api/v4/users", &[("username", username)]).await?;
        let found: Vec<User> = parse(reply.body)?;
        let u = found
            .into_iter()
            .find(|u| u.username.eq_ignore_ascii_case(username));
        self.names.put(key, u.clone());
        if let Some(u) = &u
            && let Some(mut cached) = self.users.get(&u.id)
        {
            cached.username.clone_from(&u.username);
            self.users.put(u.id, cached);
        }
        Ok(u)
    }

    pub async fn project(&self, s: &Session<'_>, id: u64) -> R<Project> {
        if let Some(p) = self.projects.get(&id) {
            return Ok(p);
        }
        let p: Project = parse(s.get(&format!("/api/v4/projects/{id}")).await?)?;
        self.projects.put(id, p.clone());
        Ok(p)
    }
}

/// A GitLab answer read into `T`; anything unreadable is `unavailable` (never echoed).
pub fn parse<T: serde::de::DeserializeOwned>(v: Value) -> R<T> {
    serde_json::from_value(v).map_err(|_| {
        OpError::new(
            ErrorCode::Unavailable,
            "GitLab answered something unreadable",
        )
    })
}
