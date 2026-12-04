//! The SDK [`Connector`] implementation for Jira Data Center (docs/27).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use aurora_connector_sdk::{Connector, ConnectorError, CoreClient, EventSink, IntegrationHandle};
use aurora_protocol::connector::*;
use base64::Engine;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{Jira, R, Session, Token, lock, normalize_server, parse, server_label};
use crate::integ::{Account, Integ, Settings};
use crate::model::{ProjectRef, User};
use crate::rotation::{self, Expiry};
use crate::{ops, poll, render};

/// Below Jira's default comment limit of 32 767 characters.
pub const MESSAGE_MAX_CHARS: u32 = 30_000;
pub const MAX_FILE_BYTES: u64 = 10_485_760;
/// Most projects one probe offers: a safety ceiling, said when it cuts the list.
pub const MAX_PROJECT_CHOICES: usize = 5_000;
/// Longest project name a choice carries, so that a full list stays well inside what the core
/// takes as one operation result.
const MAX_PROJECT_LABEL: usize = 100;
const CLOUD: &str = "This is Jira Cloud. Only Jira Data Center is supported for now.";

/// The official Jira glyph (Simple Icons, `plugins/builtin/ICONS.md`).
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

const SETUP_GUIDE: &str = "\
Connect your Jira Data Center (or Jira Server) here. Jira Cloud is not supported. Then each \
agent gets an account of its own.\n\n\
**For each agent, create in Jira:**\n\
1. an account for the agent, with *Browse projects*, *Add comments* and *Edit own comments* \
in the projects it works in, and *Browse users* so that its mentions work;\n\
2. a personal access token of that account (Profile, Personal access tokens) with an expiry \
date. Give the account this one token only: Jira does not say which of several tokens is in \
use, so Aurora could not tell when it expires or renew it. Aurora renews it before it \
expires.\n\n\
When someone mentions the account in a comment or a description, in the projects chosen when \
the agent is connected, or assigns it an issue in any project, the agent answers on the issue. \
An answer to a comment restricted to a group or role is restricted the same way. Files an \
agent makes are not attached to the issue.\n\n\
**Optional webhook** (answers come faster; without it Aurora checks Jira every few \
seconds). It needs a Jira administrator: under Administration, System, WebHooks, add one for \
*comment created*, *comment updated* and *issue updated* with the address Aurora shows. The \
whole address is secret.";

/// State shared with the doorbell.
pub struct Shared {
    pub settings: Settings,
    pub integrations: RwLock<BTreeMap<Uuid, Arc<Integ>>>,
    pub core: Arc<Mutex<Option<Arc<CoreClient>>>>,
}

impl Shared {
    pub fn integration(&self, id: Uuid) -> Option<Arc<Integ>> {
        self.integrations
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned()
    }
}

pub struct JiraConnector {
    pub shared: Arc<Shared>,
    publisher: String,
    /// Managed (connector host) instances declare `instance_setup`.
    managed: bool,
}

impl JiraConnector {
    pub fn new(settings: Settings) -> Self {
        Self {
            shared: Arc::new(Shared {
                settings,
                integrations: RwLock::new(BTreeMap::new()),
                core: Arc::new(Mutex::new(None)),
            }),
            publisher: "aurora".to_owned(),
            managed: false,
        }
    }

    /// Marks this instance as run by the connector host: its manifest carries `instance_setup`.
    pub fn managed(mut self) -> Self {
        self.managed = true;
        self
    }

    fn instance_setup() -> InstanceSetup {
        InstanceSetup {
            fields: vec![
                json!({"name": "public_url", "label": "Aurora's address for Jira",
                    "type": "url", "required": false, "advanced": true,
                    "help": "Leave empty. Set it only if the Jira server must reach this \
                             Aurora under a different name. It is Aurora's address, followed by \
                             /connectors/<this connector's id>, for example \
                             https://aurora.example.org/connectors/jira."}),
                json!({"name": "catchup_window_secs", "label": "Catch-up window (seconds)",
                    "type": "number", "required": false, "advanced": true, "default": 600,
                    "min": 1, "max": 86400,
                    "help": "How far back Aurora looks for tags after a restart. A tag made \
                             before that, while Aurora was not running, is missed."}),
            ],
        }
    }

    fn integration_setup() -> Value {
        json!({"fields": [
            {"name": "server_url", "label": "Your Jira server", "type": "url",
             "required": true, "store": "config",
             "placeholder": "https://jira.example.org/jira",
             "help": "Keep the path if Jira is not at the root of the address."},
            {"name": "poll_seconds", "label": "Check interval (seconds)", "type": "number",
             "required": false, "store": "config", "advanced": true, "default": 30,
             "min": 15, "max": 3600,
             "help": "How often each agent's projects and assigned issues are searched."},
            {"name": "rotate_days_before", "label": "Renew tokens this many days before expiry",
             "type": "number", "required": false, "store": "config", "advanced": true,
             "default": 30, "min": 1, "max": 180,
             "help": "A token is renewed when its expiry is fewer than this many days away."},
            {"name": "token_lifetime_days", "label": "Lifetime of a renewed token (days)",
             "type": "number", "required": false, "store": "config", "advanced": true,
             "default": 365, "min": 1, "max": 3650,
             "help": "Jira's own maximum applies if it is shorter."},
            {"name": "doorbell_secret", "label": "Webhook secret",
             "type": "generated_secret", "required": false, "store": "credentials",
             "advanced": true,
             "help": "Generated by Aurora; it is the last part of the optional webhook's \
                      address."},
        ]})
    }

    /// The presence fields. The core reads the ones that are not secrets strictly (a form
    /// field and no other key), so these carry nothing more.
    fn presence_setup() -> Value {
        json!({"dedicated": {
            "fields": [
                {"name": "token", "label": "Personal access token", "type": "secret",
                 "required": true},
                {"name": "projects", "label": "Projects", "type": "text",
                 "store": "metadata", "required": false},
            ],
            "connection": {"app_id": "jira-dc", "method_id": "token",
                           "credential_field": "access_token",
                           "account_metadata": "account"},
        }})
    }

    fn capabilities() -> BTreeMap<String, Value> {
        let on = ["edits", "history", "presence_dedicated", "open_spaces"];
        let off = [
            "threads",
            "buttons",
            "menus",
            "text_input",
            "reactions",
            "ephemeral",
            "native_status",
            "presence_shared",
            "user_tokens",
            "email_verified",
            "commands",
            "dm",
        ];
        let mut caps: BTreeMap<String, Value> = on
            .iter()
            .map(|n| ((*n).to_owned(), Value::Bool(true)))
            .chain(off.iter().map(|n| ((*n).to_owned(), Value::Bool(false))))
            .collect();
        caps.insert("addressed".to_owned(), json!(["assigned"]));
        caps.insert(
            "files".to_owned(),
            json!({"max_bytes": MAX_FILE_BYTES, "max_count": crate::inbound::MAX_FILES}),
        );
        caps
    }

    /// `credentials.validate`: without a token the server alone, with one the account it is.
    /// Only reads, so a probe is the same, and also names the projects the token browses.
    pub async fn validate(&self, op: CredentialsValidateOp) -> R<Value> {
        let invalid = |m: &str| OpError::new(ErrorCode::Invalid, m);
        let configured = op
            .config
            .get("server_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if configured.is_empty() {
            if op.is_probe() {
                return Ok(json!({"tenant_ref": "", "tenant_label": ""}));
            }
            return Err(invalid("server_url is required"));
        }
        let settings = &self.shared.settings;
        let server = normalize_server(configured).map_err(|e| invalid(&e))?;
        let jira = Jira::new(
            settings.server_override.as_deref().unwrap_or(&server),
            &settings.net,
        )
        .map_err(|e| invalid(&e))?;
        let mut out = json!({"tenant_ref": server, "tenant_label": server_label(&server)});
        let token = op
            .credentials
            .get("token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty());
        let Some(token) = token else {
            data_center(&jira.anonymous(), true).await?;
            return Ok(out);
        };
        let token = Token::new(token);
        let s = jira.session(&token, None);
        data_center(&s, false).await?;
        let user: User = parse(s.get("/rest/api/2/myself").await?)?;
        if !render::is_user_name(&user.name) {
            return Err(invalid("this Jira user name cannot be mentioned"));
        }
        // The expiry only informs; the connector reads it again for each presence.
        let expires = rotation::expiry(&s, None, settings.now())
            .await
            .ok()
            .and_then(|e| e.timestamp());
        out["presence"] = json!(ValidatedPresence {
            platform_user_ref: user.name.clone(),
            handle: format!("@{}", user.name),
            display_name: user.shown().to_owned(),
            token_expires_at: expires,
        });
        if op.is_probe() {
            // Every project the token's account can browse: Jira answers them in one reply.
            let projects: Vec<ProjectRef> = parse(s.get("/rest/api/2/project").await?)?;
            let search = op.choices_query.get("projects").map(String::as_str);
            let (choices, truncated) = project_choices(projects, search);
            out["choices"] = json!({"projects": choices});
            if truncated {
                out["choices_truncated"] = json!({"projects": true});
            }
        }
        Ok(out)
    }

    fn served(&self, presence: Uuid) -> Result<(Arc<Integ>, Arc<Account>), String> {
        let all = self
            .shared
            .integrations
            .read()
            .unwrap_or_else(|e| e.into_inner());
        all.values()
            .find_map(|i| Some((i.clone(), i.account(presence)?)))
            .ok_or_else(|| "unknown presence".to_owned())
    }

    /// Renews a presence's token now, whatever its expiry (the conformance suite's hook), and
    /// waits for the write-back. `expected_version` replaces the served version.
    #[doc(hidden)]
    pub async fn rotate_now(
        &self,
        presence: Uuid,
        expected_version: Option<u64>,
    ) -> Result<u64, String> {
        let (integ, account) = self.served(presence)?;
        let current = rotation::current(&integ, &account)
            .await
            .map_err(|e| e.message)?;
        let Expiry::At { id, at } = current else {
            return Err("the token has no expiry".to_owned());
        };
        let lifetime = integ.dynamic().token_lifetime_days;
        let mut end = rotation::rotate(&integ, &account, (id, at), lifetime, expected_version)
            .await
            .map_err(|e| e.message)?
            .ok_or("the token was not renewed")?;
        let ended = end
            .wait_for(Option::is_some)
            .await
            .map_err(|_| "the write-back ended".to_owned())?
            .clone();
        ended.ok_or_else(|| "the write-back ended".to_owned())?
    }

    /// Runs a presence's daily token check now (tests).
    #[doc(hidden)]
    pub async fn check_now(&self, presence: Uuid) -> Result<(), String> {
        let (integ, account) = self.served(presence)?;
        rotation::check(&integ, &account)
            .await
            .map_err(|e| e.message)
    }

    /// Sends one presence report now (the conformance suite's hook).
    #[doc(hidden)]
    pub async fn report_now(&self, presence: Uuid, slowed: bool) -> Result<(), String> {
        let (integ, account) = self.served(presence)?;
        let current = rotation::current(&integ, &account)
            .await
            .map_err(|e| e.message)?;
        let interval = integ.dynamic().poll.as_secs();
        integ
            .core_client()
            .ok_or("not connected to a core")?
            .presence_report(&PresenceReport {
                presence_id: presence,
                token: Some(TokenReport {
                    expires_at: current.timestamp(),
                    renewal: TokenRenewal::Automatic,
                    reason: None,
                }),
                poll: Some(PollReport {
                    state: if slowed {
                        PollState::Slowed
                    } else {
                        PollState::Normal
                    },
                    interval_secs: u32::try_from(interval).unwrap_or(u32::MAX),
                }),
            })
            .await
            .map_err(|e| e.to_string())
    }

    fn open(&self, integ: Arc<Integ>, presences: &[Presence], integration: &Integration) {
        for account in integ.apply(integration, presences) {
            tokio::spawn(rotation::saver(integ.clone(), account.clone()));
            tokio::spawn(rotation::sweeper(integ.clone(), account.clone()));
            tokio::spawn(poll::run(integ.clone(), account));
        }
    }
}

/// The choices among `projects`, by key: those whose key or name contains `search` (any
/// case; none or blank matches all), at most [`MAX_PROJECT_CHOICES`]; `true` when more
/// matched than that.
fn project_choices(
    mut projects: Vec<ProjectRef>,
    search: Option<&str>,
) -> (Vec<ValidateChoice>, bool) {
    let needle = search.map_or_else(String::new, |t| t.trim().to_lowercase());
    projects.retain(|p| {
        crate::integ::is_project_key(&p.key)
            && (p.key.to_lowercase().contains(&needle) || p.name.to_lowercase().contains(&needle))
    });
    projects.sort_by(|a, b| a.key.cmp(&b.key));
    let truncated = projects.len() > MAX_PROJECT_CHOICES;
    let choices = projects
        .into_iter()
        .take(MAX_PROJECT_CHOICES)
        .map(|p| ValidateChoice {
            label: if p.name.is_empty() {
                p.key.clone()
            } else {
                p.name.chars().take(MAX_PROJECT_LABEL).collect()
            },
            value: p.key,
        })
        .collect();
    (choices, truncated)
}

/// `serverInfo` must name a Data Center (or Server): Cloud differs in sign-in, user ids and
/// text format. A private server answers a stranger nothing, which is allowed when
/// `anonymous`: the account's token is checked the same way later.
async fn data_center(s: &Session<'_>, anonymous: bool) -> R<()> {
    let reply = s.raw(Method::GET, "/rest/api/2/serverInfo", None).await?;
    if anonymous && matches!(reply.status, 401 | 403) {
        return Ok(());
    }
    if !reply.ok() {
        return Err(reply.error());
    }
    match reply.body.get("deploymentType").and_then(Value::as_str) {
        Some("Server" | "DataCenter") => Ok(()),
        Some("Cloud") => Err(OpError::new(ErrorCode::Invalid, CLOUD)),
        _ => Err(OpError::new(
            ErrorCode::Invalid,
            "This address does not answer as Jira Data Center.",
        )),
    }
}

#[async_trait]
impl Connector for JiraConnector {
    fn manifest(&self) -> ConnectorManifest {
        ConnectorManifest {
            package: ManifestPackage {
                id: "jira".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                contract: 1,
                publisher: self.publisher.clone(),
            },
            about: ManifestAbout {
                name: "Jira Data Center".into(),
                icon_png_b64: Some(base64::engine::general_purpose::STANDARD.encode(ICON_PNG)),
                setup_guide_md: Some(SETUP_GUIDE.into()),
            },
            capabilities: Self::capabilities(),
            integration_setup: Self::integration_setup(),
            presence_setup: Self::presence_setup(),
            limits: ManifestLimits {
                message_max_chars: Some(MESSAGE_MAX_CHARS),
                writes_per_space_per_minute: Some(20),
            },
            public_callbacks: vec!["doorbell".into()],
            instance_setup: self.managed.then(Self::instance_setup),
            doorbell: Some(ManifestDoorbell {
                path: "/jira/doorbell/{integration_id}/{secret}".into(),
                secret_in: DoorbellSecretIn::Path,
            }),
        }
    }

    fn attach_core_client(&self, client: Arc<CoreClient>) {
        *lock(&self.shared.core) = Some(client);
    }

    async fn open_integration(
        &self,
        integration: Integration,
        presences: Vec<Presence>,
        sink: EventSink,
    ) -> Result<IntegrationHandle, ConnectorError> {
        let handle = IntegrationHandle::new(integration.id);
        let integ = Arc::new(
            Integ::new(
                &integration,
                self.shared.settings.clone(),
                sink,
                handle.clone(),
                self.shared.core.clone(),
            )
            .map_err(ConnectorError)?,
        );
        self.shared
            .integrations
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(integration.id, integ.clone());
        self.open(integ.clone(), &presences, &integration);
        let shared = self.shared.clone();
        let (h, id) = (handle.clone(), integration.id);
        tokio::spawn(async move {
            h.closed().await;
            integ.stop_all();
            let mut all = shared
                .integrations
                .write()
                .unwrap_or_else(|e| e.into_inner());
            // A newer open of the same integration stays.
            if all.get(&id).is_some_and(|i| Arc::ptr_eq(i, &integ)) {
                all.remove(&id);
            }
        });
        Ok(handle)
    }

    async fn update_integration(
        &self,
        handle: &IntegrationHandle,
        integration: Integration,
        presences: Vec<Presence>,
    ) -> Result<(), ConnectorError> {
        let integ = self
            .shared
            .integration(handle.id())
            .ok_or_else(|| ConnectorError("integration is not open".into()))?;
        self.open(integ, &presences, &integration);
        Ok(())
    }

    async fn execute(&self, op: Operation) -> OpResult {
        let done = |r: R<Value>| match r {
            Ok(data) => OpResult::ok(op.op_id, data),
            Err(e) => OpResult::err(op.op_id, e),
        };
        if op.kind == OpKind::CredentialsValidate {
            return match op.parse() {
                Ok(OpPayload::CredentialsValidate(v)) => done(self.validate(v).await),
                _ => done(Err(ops::invalid("bad payload"))),
            };
        }
        // Nothing is removed on Jira: a person revokes the token there. The operation may
        // come after the integration is gone.
        if op.kind == OpKind::PresenceDeprovision {
            return done(Ok(json!({})));
        }
        let Some(id) = op.integration_id else {
            return done(Err(ops::invalid("operation without an integration")));
        };
        // An operation can be claimed in the moment the configuration hands over its
        // integration: the open gets a few seconds.
        let mut integ = self.shared.integration(id);
        for _ in 0..100 {
            if integ.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            integ = self.shared.integration(id);
        }
        let Some(integ) = integ else {
            return done(Err(OpError::new(
                ErrorCode::Unavailable,
                "integration is not open on this replica",
            )));
        };
        let core = integ.core_client();
        done(ops::execute(&integ, core, &op).await)
    }

    fn router(&self) -> Option<axum::Router> {
        Some(crate::doorbell::router(self.shared.clone()))
    }
}
