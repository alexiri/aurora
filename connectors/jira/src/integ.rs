//! One served integration: its Jira server, its accounts (one per presence), their tokens and
//! each account's own lookups (docs/27).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use aurora_connector_sdk::cache::{CACHE_MAX, Cache};
use aurora_connector_sdk::{CoreClient, EventSink, IntegrationHandle};
use aurora_protocol::connector::*;
use serde_json::Value;
use tokio::sync::{Notify, watch};
use uuid::Uuid;

use crate::api::{
    Jira, Meter, NetPolicy, R, Session, Token, lock, normalize_server, parse, server_label,
};
use crate::ledger::Ledger;
use crate::model::{Issue, User};
use crate::poll::Memory;
use crate::unsaved::UnsavedTokens;

/// A user looked up by name; a name nobody has.
const USER_TTL: Duration = Duration::from_secs(300);
const NAME_TTL: Duration = Duration::from_secs(60);

/// What the connector keeps for the whole host process.
#[derive(Debug, Default)]
pub struct Host {
    pub unsaved: Arc<UnsavedTokens>,
    pub ledger: Ledger,
}

/// Deployment settings shared by all integrations of this process. Everything but the first
/// three is fixed in production; tests shorten them.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Where Jira reaches the doorbell.
    pub public_url: Option<String>,
    pub net: NetPolicy,
    /// How far back a started or taken-over integration looks (`catchup_window_secs`).
    pub catchup: Duration,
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
    /// Between tries of a delete Jira refused.
    pub retire_retry: Duration,
    /// How long a refused write-back (`409`) waits for the configuration to show which token
    /// was stored.
    pub conflict_wait: Duration,
    /// Platform requests per presence per window.
    pub budget: usize,
    pub budget_window: Duration,
    pub max_interval: Duration,
    /// The day "today" is (tests only).
    pub today: Option<chrono::NaiveDate>,
    pub host: Arc<Host>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            public_url: None,
            net: NetPolicy::default(),
            catchup: Duration::from_secs(600),
            server_override: None,
            poll_override: None,
            doorbell_gap: Duration::from_secs(5),
            dead_grace: Duration::from_secs(40),
            rotation_every: Duration::from_secs(86_400),
            check_on_start: true,
            writeback_backoff: (Duration::from_secs(1), Duration::from_secs(60)),
            refused_retry: Duration::from_secs(86_400),
            retire_retry: Duration::from_secs(86_400),
            // Many configuration polls.
            conflict_wait: Duration::from_secs(600),
            budget: 60,
            budget_window: Duration::from_secs(60),
            max_interval: Duration::from_secs(300),
            today: None,
            host: Arc::default(),
        }
    }
}

impl Settings {
    /// The one clock of every date decision: the real one, or with `today` replaced, the
    /// start of that day (UTC).
    pub fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.today.map_or_else(chrono::Utc::now, |day| {
            day.and_time(chrono::NaiveTime::MIN).and_utc()
        })
    }

    pub fn today(&self) -> chrono::NaiveDate {
        self.now().date_naive()
    }
}

/// The parts of an account that change.
#[derive(Debug)]
pub struct AccountState {
    /// The token the core last served and its version.
    pub served: Token,
    pub served_version: u64,
    pub connection: Option<Uuid>,
    /// The core serves the presence without credentials: nothing is polled or done.
    pub paused: bool,
    /// The served version that was reported dead: nothing is polled until it changes.
    pub dead: Option<u64>,
    /// The account's Jira user name (the presence's platform user).
    pub name: String,
    /// The projects the agent listens in for mentions.
    pub projects: Vec<String>,
    /// When the presence was attached, when the core says.
    pub attached_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// One presence: the agent's own Jira account.
#[derive(Debug)]
pub struct Account {
    pub presence_id: Uuid,
    pub state: Mutex<AccountState>,
    pub meter: Meter,
    /// The doorbell rang.
    pub ring: Notify,
    /// The configuration changed.
    pub changed: Notify,
    /// What the polls have seen.
    pub memory: Mutex<Memory>,
    /// `(the token version it was read with, the account)`.
    me: Mutex<Option<(u64, User)>>,
    /// Lowercase name → the user this account looked up, or nobody.
    users: Cache<String, Option<User>>,
    absent: Cache<String, ()>,
    /// Where the issues this account read are.
    places: Mutex<HashMap<u64, Place>>,
    stop: watch::Sender<bool>,
}

impl Account {
    pub fn token(&self) -> Token {
        lock(&self.state).served.clone()
    }

    pub fn name(&self) -> String {
        lock(&self.state).name.clone()
    }

    pub fn version(&self) -> u64 {
        lock(&self.state).served_version
    }

    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    pub fn stopped(&self) -> watch::Receiver<bool> {
        self.stop.subscribe()
    }

    /// The account as Jira describes it (its key and time zone); read once per token. A token
    /// of another account than the presence's is refused: its name is what a tag must name.
    pub async fn me(&self, s: &Session<'_>) -> R<User> {
        let version = self.version();
        if let Some((_, me)) = lock(&self.me).clone().filter(|(v, _)| *v == version) {
            return Ok(me);
        }
        let me: User = parse(s.get("/rest/api/2/myself").await?)?;
        if !me.name.eq_ignore_ascii_case(&self.name()) {
            return Err(OpError::new(
                ErrorCode::Forbidden,
                "the token is of another Jira account than the agent's",
            ));
        }
        *lock(&self.me) = Some((version, me.clone()));
        Ok(me)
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

/// A project key as JQL and the API take it: nothing that could change the query.
pub fn is_project_key(key: &str) -> bool {
    (1..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

const MAX_PROJECTS: usize = 50;

fn projects_of(p: &Presence) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for key in p
        .setup
        .as_ref()
        .and_then(|s| s.get("projects"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|k| is_project_key(k))
    {
        if out.len() < MAX_PROJECTS && !out.iter().any(|k| k == key) {
            out.push(key.to_owned());
        }
    }
    out
}

/// Where an issue is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub project: String,
    pub project_key: String,
}

pub struct Integ {
    pub id: Uuid,
    /// The normalized server address (`tenant_ref`).
    pub server: String,
    pub jira: Jira,
    pub settings: Settings,
    pub sink: EventSink,
    pub handle: IntegrationHandle,
    pub core: Arc<Mutex<Option<Arc<CoreClient>>>>,
    pub dynamic: RwLock<Dynamic>,
    accounts: RwLock<BTreeMap<Uuid, Arc<Account>>>,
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
        let jira = Jira::new(
            settings.server_override.as_deref().unwrap_or(&server),
            &settings.net,
        )?;
        Ok(Self {
            id: i.id,
            server,
            jira,
            dynamic: RwLock::new(Dynamic::of(i, &settings)),
            settings,
            sink,
            handle,
            core,
            accounts: RwLock::new(BTreeMap::new()),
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

    /// Applies the integration's settings and presences; returns the accounts that are new
    /// (each needs its tasks). A presence that is gone stops its tasks.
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
            // The platform user of a Data Center account is its name.
            let name = p
                .platform_user_ref
                .clone()
                .filter(|n| !n.is_empty())
                .or_else(|| {
                    p.handle
                        .as_deref()
                        .map(|h| h.trim_start_matches('@').to_owned())
                })
                .unwrap_or_default();
            let projects = projects_of(p);
            let attached_at = p.attached_at.as_deref().and_then(crate::model::time);
            if let Some(a) = accounts.get(&p.id) {
                let mut st = lock(&a.state);
                st.name = name;
                st.projects = projects;
                st.attached_at = attached_at;
                st.connection = p.connection_id;
                match token {
                    None => st.paused = true,
                    Some(t) => {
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
                    name,
                    projects,
                    attached_at,
                }),
                meter: Meter::new(self.settings.budget_window),
                ring: Notify::new(),
                changed: Notify::new(),
                memory: Mutex::new(Memory::default()),
                me: Mutex::new(None),
                users: Cache::new(USER_TTL),
                absent: Cache::new(NAME_TTL),
                places: Mutex::new(HashMap::new()),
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
}

/// The lookups one account made. One account may see what another must not, so none of them
/// answers another presence.
impl Account {
    pub fn remember_place(&self, issue: u64, place: Place) {
        let mut m = lock(&self.places);
        if m.len() >= CACHE_MAX * 4 {
            m.clear();
        }
        m.insert(issue, place);
    }

    /// The project of `issue`, read again when `fresh`.
    pub async fn place(&self, s: &Session<'_>, issue: u64, fresh: bool) -> R<Place> {
        if !fresh && let Some(p) = lock(&self.places).get(&issue).cloned() {
            return Ok(p);
        }
        let found: Issue = parse(
            s.get(&format!("/rest/api/2/issue/{issue}?fields=project"))
                .await?,
        )?;
        let project = found.fields.project.ok_or_else(crate::api::unreadable)?;
        let place = Place {
            project: project.id,
            project_key: project.key,
        };
        self.remember_place(issue, place.clone());
        Ok(place)
    }

    /// The user named `name`; `None` when no active user has that name.
    pub async fn user_named(&self, s: &Session<'_>, name: &str) -> R<Option<User>> {
        let key = name.to_lowercase();
        if let Some(u) = self.users.get(&key) {
            return Ok(u);
        }
        if self.absent.get(&key).is_some() {
            return Ok(None);
        }
        let reply = s.get_q("/rest/api/2/user", &[("username", name)]).await?;
        if reply.status == 404 {
            self.absent.put(key, ());
            return Ok(None);
        }
        if !reply.ok() {
            return Err(reply.error());
        }
        let found: User = parse(reply.body)?;
        let found =
            (found.name.to_lowercase() == key && found.active != Some(false)).then_some(found);
        match &found {
            Some(_) => self.users.put(key, found.clone()),
            None => self.absent.put(key, ()),
        }
        Ok(found)
    }
}
