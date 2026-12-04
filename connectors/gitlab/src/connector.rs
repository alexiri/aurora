//! The SDK [`Connector`] implementation for GitLab (docs/26).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use aurora_connector_sdk::{Connector, ConnectorError, CoreClient, EventSink, IntegrationHandle};
use aurora_protocol::connector::*;
use base64::Engine;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{Gl, R, Token, lock, server_label};
use crate::integ::{Integ, Settings, parse};
use crate::todos::User;
use crate::{ops, poll};

/// Longest answer in one comment: shorter than GitLab's own limit, to keep answers readable.
pub const MESSAGE_MAX_CHARS: u32 = 60_000;
pub const MAX_FILE_BYTES: u64 = 10_485_760;

/// The official GitLab glyph (Simple Icons, `plugins/builtin/ICONS.md`).
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

const SETUP_GUIDE: &str = "\
Connect your GitLab server here. Then each agent gets an account of its own.\n\n\
**For each agent, create in GitLab:**\n\
1. an account for the agent (a normal user or a service account), added to the projects it \
should work in;\n\
2. a personal access token of that account with the `api` scope and an expiry date. Aurora \
renews the token before it expires. Don't tick `sudo`: a token that can act as other users is \
refused.\n\n\
When someone mentions the account, assigns it an issue or merge request, asks it to review or \
approve, or reviews its merge request, the agent answers in the same place. Items that belong \
to a group (epics and group work items) are not handled yet.\n\n\
**Optional webhook** (answers come faster; without it Aurora checks GitLab every few seconds). \
In a project or group, add a webhook for *Comments*, *Issues events* and *Merge request \
events* with the address and the secret token Aurora shows. GitLab sends the token as \
`X-Gitlab-Token`. Group webhooks need a paid GitLab tier.";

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

pub struct GitlabConnector {
    pub shared: Arc<Shared>,
    publisher: String,
    /// Managed (connector host) instances declare `instance_setup`.
    managed: bool,
}

impl GitlabConnector {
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
                json!({"name": "public_url", "label": "Aurora's address for GitLab",
                    "type": "url", "required": false, "advanced": true,
                    "help": "Leave empty. Set it only if the GitLab server must reach this \
                             Aurora under a different name. It is Aurora's address, followed by \
                             /connectors/<this connector's id>, for example \
                             https://aurora.example.org/connectors/gitlab."}),
                json!({"name": "catchup_window_secs", "label": "Catch-up window (seconds)",
                    "type": "number", "required": false, "advanced": true, "default": 600,
                    "min": 1, "max": 86400,
                    "help": "GitLab keeps every tag until it is handled, so nothing is missed \
                             after a restart whatever this says."}),
            ],
        }
    }

    fn integration_setup() -> Value {
        json!({"fields": [
            {"name": "server_url", "label": "Your GitLab server", "type": "url",
             "required": true, "store": "config",
             "placeholder": "https://gitlab.example.org",
             "help": "Keep the path if GitLab is not at the root of the address."},
            {"name": "poll_seconds", "label": "Check interval (seconds)", "type": "number",
             "required": false, "store": "config", "advanced": true, "default": 30,
             "min": 15, "max": 3600,
             "help": "How often each agent's to-do list is read."},
            {"name": "rotate_days_before", "label": "Renew tokens this many days before expiry",
             "type": "number", "required": false, "store": "config", "advanced": true,
             "default": 30, "min": 1, "max": 180,
             "help": "A token is renewed when its expiry is fewer than this many days away."},
            {"name": "token_lifetime_days", "label": "Lifetime of a renewed token (days)",
             "type": "number", "required": false, "store": "config", "advanced": true,
             "default": 365, "min": 1, "max": 3650,
             "help": "GitLab's own maximum applies if it is shorter."},
            {"name": "doorbell_secret", "label": "Webhook secret token",
             "type": "generated_secret", "required": false, "store": "credentials",
             "advanced": true,
             "help": "Generated by Aurora; GitLab sends it as X-Gitlab-Token with the \
                      optional webhook."},
        ]})
    }

    fn presence_setup() -> Value {
        json!({"dedicated": {
            "fields": [
                {"name": "token", "label": "Personal access token", "type": "secret",
                 "required": true,
                 "help": "A token of the agent's own GitLab account with the api scope and an \
                          expiry date. Don't tick sudo."}],
            "connection": {"app_id": "gitlab", "method_id": "token",
                           "credential_field": "access_token",
                           "account_metadata": "username"},
        }})
    }

    fn capabilities() -> BTreeMap<String, Value> {
        let on = [
            "threads",
            "edits",
            "reactions",
            "history",
            "presence_dedicated",
            "open_spaces",
        ];
        let off = [
            "buttons",
            "menus",
            "text_input",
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
        caps.insert(
            "addressed".to_owned(),
            json!([
                "assigned",
                "review_requested",
                "approval_requested",
                "review_submitted"
            ]),
        );
        caps.insert(
            "files".to_owned(),
            json!({"max_bytes": MAX_FILE_BYTES, "max_count": crate::inbound::MAX_FILES}),
        );
        caps
    }

    /// `credentials.validate`: without a token the server alone (reachable), with one the
    /// account it is. Only reads, so a probe is the same.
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
        let server = crate::api::normalize_server(configured).map_err(|e| invalid(&e))?;
        let gl = Gl::new(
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
            gl.reachable().await?;
            return Ok(out);
        };
        out["presence"] = json!(account_of(&gl, &Token::new(token)).await?);
        Ok(out)
    }

    fn served(&self, presence: Uuid) -> Result<(Arc<Integ>, Arc<crate::integ::Account>), String> {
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
        let token = account.token();
        let s = integ.gl.session(&token, None);
        let current = crate::rotation::expiry(&s)
            .await
            .map_err(|e| e.message)?
            .ok_or("the token has no expiry")?;
        let lifetime = integ.dynamic().token_lifetime_days;
        let mut end =
            crate::rotation::rotate(&integ, &account, &current, lifetime, expected_version)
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

    /// Sends one presence report now (the conformance suite's hook).
    #[doc(hidden)]
    pub async fn report_now(&self, presence: Uuid, slowed: bool) -> Result<(), String> {
        let (integ, account) = self.served(presence)?;
        let token = account.token();
        let expires = crate::rotation::expiry(&integ.gl.session(&token, None))
            .await
            .map_err(|e| e.message)?;
        let interval = integ.dynamic().poll.as_secs();
        integ
            .core_client()
            .ok_or("not connected to a core")?
            .presence_report(&PresenceReport {
                presence_id: presence,
                token: Some(TokenReport {
                    expires_at: expires.as_deref().map(crate::rotation::timestamp),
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
            tokio::spawn(crate::rotation::saver(integ.clone(), account.clone()));
            tokio::spawn(poll::run(integ.clone(), account));
        }
    }
}

/// The account a presence token belongs to; the token needs the `api` scope.
async fn account_of(gl: &Gl, token: &Token) -> R<ValidatedPresence> {
    #[derive(serde::Deserialize)]
    struct Own {
        #[serde(default)]
        scopes: Vec<String>,
        #[serde(default)]
        expires_at: Option<String>,
        #[serde(default = "yes")]
        active: bool,
    }
    fn yes() -> bool {
        true
    }
    let s = gl.session(token, None);
    let user: User = parse(s.get("/api/v4/user").await?)?;
    let own: Own = parse(s.get("/api/v4/personal_access_tokens/self").await?)?;
    if !own.active {
        return Err(OpError::new(
            ErrorCode::CredentialDead,
            "This token is no longer active.",
        ));
    }
    if crate::rotation::can_act_as_others(&own.scopes) {
        return Err(OpError::new(
            ErrorCode::Invalid,
            crate::rotation::SUDO_REFUSED,
        ));
    }
    if !own.scopes.iter().any(|s| s == "api") {
        return Err(OpError::new(
            ErrorCode::Invalid,
            "This token needs the api scope.",
        ));
    }
    Ok(ValidatedPresence {
        platform_user_ref: user.id.to_string(),
        handle: format!("@{}", user.username),
        display_name: user.name,
        token_expires_at: own.expires_at.as_deref().map(crate::rotation::timestamp),
    })
}

#[async_trait]
impl Connector for GitlabConnector {
    fn manifest(&self) -> ConnectorManifest {
        ConnectorManifest {
            package: ManifestPackage {
                id: "gitlab".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                contract: 1,
                publisher: self.publisher.clone(),
            },
            about: ManifestAbout {
                name: "GitLab".into(),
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
                path: "/gl/doorbell/{integration_id}".into(),
                secret_in: DoorbellSecretIn::Header,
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
                _ => done(Err(OpError::new(ErrorCode::Invalid, "bad payload"))),
            };
        }
        // Nothing is removed on GitLab: a person revokes the token there. The operation may
        // come after the integration is gone.
        if op.kind == OpKind::PresenceDeprovision {
            return done(Ok(json!({})));
        }
        let Some(id) = op.integration_id else {
            return done(Err(OpError::new(
                ErrorCode::Invalid,
                "operation without an integration",
            )));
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
