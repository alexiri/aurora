//! Serde model of manifest contract v1 (09 §3). Strict: unknown keys fail.
use std::collections::{BTreeMap, BTreeSet};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_yaml::Value;

use aurora_policy::PathPattern;
pub use aurora_policy::params::{ParamCondition, ParamMatch, ParamSource};

use crate::manifest::{BodyCheck, Refuse, ToolRoute};
use crate::template::Template;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub package: Package,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub oauth_clients: Vec<OauthClient>,
    #[serde(default)]
    pub apps: Vec<App>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub id: String,
    pub version: String,
    pub contract: u32,
    pub min_core: String,
    pub publisher: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub homepage: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Hook {
    #[serde(rename = "connect.authorize")]
    ConnectAuthorize,
    #[serde(rename = "connect.exchange")]
    ConnectExchange,
    #[serde(rename = "token.mint")]
    TokenMint,
    #[serde(rename = "approval.summarize")]
    ApprovalSummarize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    #[serde(default)]
    pub hooks: Vec<Hook>,
    #[serde(default)]
    pub egress: BTreeMap<Hook, Vec<String>>,
    #[serde(default)]
    pub context: Vec<String>,
    /// (FIX-107, SEC-17) Hosts of static OAuth token or authorize endpoints that are not also a
    /// claimed host. Exact hosts only; a change is a widening and is shown at approval.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub token_hosts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientAuth {
    #[default]
    Body,
    Basic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyFormat {
    #[default]
    Form,
    Json,
}

/// A fixed URL, or a template constrained to a zone.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum UrlOrTemplate {
    Url(String),
    Templated(ZonedTemplate),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZonedTemplate {
    pub template: Template,
    pub zone: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientField {
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub secret: bool,
    /// (FIX-233, C-1159) The value used when a client leaves the field out; such a field is
    /// optional when a client is registered. Required for a field an OAuth URL places in its
    /// path (`{client.<name>}`); never on a secret field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OauthClient {
    pub id: String,
    pub authorize_url: UrlOrTemplate,
    pub token_url: UrlOrTemplate,
    #[serde(default)]
    pub pkce: bool,
    #[serde(default)]
    pub client_auth: ClientAuth,
    #[serde(default)]
    pub body_format: BodyFormat,
    #[serde(default)]
    pub fields: Vec<ClientField>,
    pub setup_note: Option<String>,
}

/// The whole-host placeholder of an instance-bound app (09 §3.4 Instance-bound hosts, D-74).
pub const INSTANCE_HOST: &str = "{instance}";

/// `instances` block: the app can be served by self-hosted deployments registered as app
/// instances (D-74).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instances {
    /// Shown in the registration form and the connect picker.
    pub label: String,
    /// The SaaS host, compiled as an ordinary static claim.
    pub default_host: Option<String>,
    /// (FIX-134, D-243) Hosts the package ships as ready-made instances next to `default_host`
    /// (a vendor's region hosts): static claims signed with the package, offered in the connect
    /// window with no registration. Each is served like a registered instance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<InstancePreset>,
    /// Optional reachability check run at registration.
    pub probe: Option<InstanceProbe>,
}

/// One preset instance of an `instances` block (FIX-134, D-243).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstancePreset {
    /// A plain lower-case DNS name inside a registrable domain, distinct from `default_host`.
    pub host: String,
    /// Shown in the connect picker ("US region").
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceProbe {
    #[serde(default)]
    pub method: ProbeMethod,
    pub path: String,
    #[serde(default = "default_status")]
    pub expect_status: Vec<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub about: About,
    #[serde(default)]
    pub instances: Option<Instances>,
    #[serde(default)]
    pub credentials: Vec<CredentialDecl>,
    #[serde(default)]
    pub metadata: Vec<MetadataDecl>,
    #[serde(default)]
    pub connect: Vec<Connect>,
    #[serde(default)]
    pub hosts: Vec<HostRule>,
    pub token: Option<Token>,
    pub tools: Option<Tools>,
    #[serde(default)]
    pub approvals: BTreeMap<String, Approval>,
    /// (FIX-380, C-1281) Facts the gateway checks on every request a tool takes, keyed by tool
    /// id. Absent = none, and no change to the package's snapshot hash. A core or gateway that
    /// does not know this key refuses the package (`deny_unknown_fields`, `min_core`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub conditions: BTreeMap<String, Condition>,
    pub agent: Option<Agent>,
    pub database: Option<Database>,
    /// (phase 5, D-251) the gateway LDAP lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ldap: Option<Ldap>,
    /// (phase 5, P5-ICS, D-273) the secret-link lane: the credential is the destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_link: Option<SecretLink>,
    /// (phase 5, P5-CALDAV, D-275) person-pinned servers: the connection, not the package, names the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_server: Option<OwnServer>,
    #[serde(default)]
    pub grants: Grants,
    /// (phase 4, P4-GSL, D-148, D-149) "this app is a git host that can serve a skill library":
    /// data-only `GET` templates (09 §3.4 `library`); absent = the app cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<Library>,
    /// (FIX-339, SEC-195) What the app is never sent (09 §3.4 `refuse`); absent = nothing is
    /// refused (and no change to the package's snapshot hash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refuse: Option<Refuse>,
    /// (P6-GL2-2, SEC-203) Presets of tools, narrowest first; absent = none (and no change to
    /// the package's snapshot hash).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<Role>,
}

/// `apps[].library` (phase 4, P4-GSL, D-149, SEC-84): three `GET` templates, a repository
/// grammar and JSON-path extractors. Never names a credential or a header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    /// What an admin may type as the repository (anchored regular expression).
    pub repo_pattern: String,
    /// Exactly one of the app's exact `hosts[]` entries (`{instance}` for instance-bound apps).
    pub request_host: String,
    pub resolve_ref: LibraryResolve,
    pub list_tree: LibraryTree,
    pub get_blob: LibraryBlob,
    #[serde(default)]
    pub required_access: LibraryAccess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryAccess {
    #[default]
    Read,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryResolve {
    /// `{ref}` (or `{ref|urlencode}`) → a response carrying the commit sha.
    pub path: String,
    /// Used when no ref is set: the default branch is read from this response.
    pub default_path: String,
    /// JSON path of the commit sha in the `path` response.
    pub sha: String,
    /// JSON path of the default branch name in the `default_path` response.
    pub default_branch: String,
    /// Only `GET` is accepted (`library_method`); absent = `GET`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryPaginate {
    #[default]
    None,
    LinkHeader,
    PageParam,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryTreeFields {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub mode: String,
    pub blob: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryTree {
    /// `{sha}` → the recursive tree of one commit.
    pub path: String,
    /// JSON path of the entries array.
    pub entries: String,
    pub fields: LibraryTreeFields,
    /// The `type` value that marks a regular file entry (`blob`).
    pub file_type: String,
    /// JSON path of the "listing is incomplete" flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<String>,
    #[serde(default)]
    pub paginate: LibraryPaginate,
    /// Upper bound of pages for `link_header` / `page_param`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_pages: Option<u32>,
    /// Only `GET` is accepted (`library_method`); absent = `GET`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryBlob {
    /// `{blob}` → one file.
    pub path: String,
    /// JSON path of the content (absent for a `raw` endpoint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// `raw` or `base64` (literal), or a JSON path of the response's own encoding field.
    pub encoding: String,
    /// Only `GET` is accepted (`library_method`); absent = `GET`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct About {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub api_docs: Option<String>,
    pub api_spec: Option<String>,
    #[serde(default)]
    pub web_hosts: Vec<String>,
    pub connect_note: Option<ConnectNote>,
    pub label_hint: Option<String>,
    /// (P5-POLISH-3, D-387, C-1031) One plain sentence, 1 to 100 characters, saying what an agent can do
    /// with the app; cards show it whole instead of cutting `description`. Presentation only: changing it
    /// never widens permissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// (P5-POLISH-3, D-387, C-1031) A question a person could send to try the app, 1 to 120 characters
    /// ("What's on my calendar this week?"); the journey's Done step opens it as a chat draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    /// (FIX-135, D-242) The product this app is a deployment of, shared with the other apps of
    /// the package that are the same product elsewhere (a vendor's hosted service and its
    /// self-hosted server): the catalogue and every picker show one product. Presentation only;
    /// the apps keep their own hosts, tools and token kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<Family>,
}

/// `about.family` (FIX-135, D-242).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Family {
    /// Lower-case slug, the same on every member.
    pub id: String,
    /// The product name shown first, identical on every member.
    pub name: String,
    /// This member's deployment, unique within the family (its host, "Self-hosted", "Data Center").
    pub variant_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectNote {
    pub text: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialDecl {
    pub name: String,
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetadataDecl {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Connect {
    Oauth2(Oauth2Connect),
    Fields(FieldsConnect),
    Hook(HookConnect),
}

impl Connect {
    /// (FIX-136) The scopes the method can grant or let a person declare (none for a hook).
    pub fn declared_scopes(&self) -> &[ScopeDecl] {
        match self {
            Self::Oauth2(c) => &c.scopes,
            Self::Fields(c) => &c.scopes,
            Self::Hook(_) => &[],
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Oauth2(c) => &c.id,
            Self::Fields(c) => &c.id,
            Self::Hook(c) => &c.id,
        }
    }

    /// (FIX-123, D-195, D-214) Short method name shown in the connect window's chooser.
    pub fn label(&self) -> Option<&str> {
        match self {
            Self::Oauth2(c) => c.label.as_deref(),
            Self::Fields(c) => c.label.as_deref(),
            Self::Hook(c) => c.label.as_deref(),
        }
    }

    /// One or two sentences: what the method is and when to use it.
    pub fn description(&self) -> Option<&str> {
        match self {
            Self::Oauth2(c) => c.description.as_deref(),
            Self::Fields(c) => c.description.as_deref(),
            Self::Hook(c) => c.description.as_deref(),
        }
    }

    /// (P5-UX-2, C-956) Who the method is for; `Admin` is never suggested.
    pub fn audience(&self) -> Audience {
        match self {
            Self::Oauth2(c) => c.audience,
            Self::Fields(c) => c.audience,
            Self::Hook(c) => c.audience,
        }
    }

    /// (P5-UX-13, C-942) Context values the person must copy into the other service.
    pub fn show_context(&self) -> &[String] {
        match self {
            Self::Oauth2(c) => &c.show_context,
            Self::Fields(c) => &c.show_context,
            Self::Hook(c) => &c.show_context,
        }
    }

    /// (P5-UX-2, C-956) The scopes of the journey's choices: the declared `scope_presets`, else
    /// `read` = the method's read scopes and `write` = all of its scopes.
    pub fn effective_scope_presets(&self) -> ScopePresets {
        let declared = match self {
            Self::Oauth2(c) => c.scope_presets.clone(),
            Self::Fields(c) => c.scope_presets.clone(),
            Self::Hook(_) => None,
        };
        declared.unwrap_or_else(|| {
            let all = self.declared_scopes();
            ScopePresets {
                read: all
                    .iter()
                    .filter(|d| d.access == Access::Read)
                    .map(|d| d.scope.clone())
                    .collect(),
                write: all.iter().map(|d| d.scope.clone()).collect(),
            }
        })
    }

    /// (P5-POLISH-3, C-1031) The method's access levels: an OAuth method's account choices, a token
    /// method's `read` / `write` choices with their `permission_hints` (none for a hook).
    pub fn access_levels(&self) -> &[AccessLevel] {
        match self {
            Self::Oauth2(c) => &c.access_levels,
            Self::Fields(c) => &c.access_levels,
            Self::Hook(_) => &[],
        }
    }

    /// The method the connect window preselects (at most one per app).
    pub fn recommended(&self) -> bool {
        match self {
            Self::Oauth2(c) => c.recommended,
            Self::Fields(c) => c.recommended,
            Self::Hook(c) => c.recommended,
        }
    }

    /// The `token` of this method, overriding the app's for connections made with it.
    pub fn token(&self) -> Option<&Token> {
        match self {
            Self::Oauth2(c) => c.token.as_ref(),
            Self::Fields(c) => c.token.as_ref(),
            Self::Hook(c) => c.token.as_ref(),
        }
    }

    /// The form fields of the method (the credentials and metadata it produces, with `store`).
    pub fn form_fields(&self) -> &[FormField] {
        match self {
            Self::Oauth2(c) => &c.fields,
            Self::Fields(c) => &c.fields,
            Self::Hook(c) => &c.fields,
        }
    }
}

/// (FIX-123) The `token` of connections made with `method`: the method's own when it declares
/// one, else the app's. `None` (a connection with no recorded method) = the app's.
pub fn token_for<'a>(
    connect: &'a [Connect],
    app_token: Option<&'a Token>,
    method: Option<&str>,
) -> Option<&'a Token> {
    method
        .and_then(|m| connect.iter().find(|c| c.id() == m))
        .and_then(Connect::token)
        .or(app_token)
}

impl App {
    pub fn token_for(&self, method: Option<&str>) -> Option<&Token> {
        token_for(&self.connect, self.token.as_ref(), method)
    }
}

impl ToolItem {
    /// The tool's `path` as requests are matched against it.
    #[must_use]
    pub fn path_pattern(&self) -> PathPattern {
        PathPattern::lenient(&self.path).with_numbers(&self.number_segments)
    }

    /// A concrete path the tool's `path` takes: `1` where only a number will do, `x` for
    /// every other `*`.
    #[must_use]
    pub fn example_path(&self) -> String {
        let path = self.path.strip_prefix('/').unwrap_or(&self.path);
        path.split('/')
            .zip(1u8..)
            .fold(String::new(), |mut out, (segment, position)| {
                out.push('/');
                let fill = if self.number_segments.contains(&position) {
                    "1"
                } else {
                    "x"
                };
                out.push_str(&segment.replace('*', fill));
                out
            })
    }

    /// (FIX-123) Does the tool apply to connections made with `method`? A tool without
    /// `connect_methods` applies to every method; so does any tool to a connection that
    /// records no method (unknown: nothing is hidden).
    pub fn applies_to(&self, method: Option<&str>) -> bool {
        self.connect_methods.is_empty()
            || method.is_none_or(|m| self.connect_methods.iter().any(|x| x == m))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Callback {
    #[default]
    Query,
    Fragment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Read,
    Write,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeDecl {
    pub scope: String,
    pub name: String,
    pub access: Access,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessLevel {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub authorize_params: BTreeMap<String, String>,
    /// (P5-POLISH-3, D-387, C-1031) The permissions to tick on the app's own token screen for this
    /// level, in the app's own words ("Contents · Read"): 1 to 60 characters each, at most 12. On a
    /// `fields` (token) method the levels are the journey's choices, `read` and `write`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permission_hints: Vec<String>,
}

/// (P5-UX-2, C-956) Who a connect method is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Audience {
    #[default]
    Person,
    Admin,
}

impl Audience {
    fn is_person(&self) -> bool {
        *self == Self::Person
    }
}

/// (P5-UX-2, C-956) The scopes each journey choice requests; each is one of the method's scopes,
/// and `read` holds only `access: read` ones.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopePresets {
    #[serde(default)]
    pub read: Vec<String>,
    #[serde(default)]
    pub write: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Oauth2Connect {
    pub id: String,
    /// (FIX-123, D-214) Presentation in the connect window's method chooser, and the `token`
    /// that overrides the app's for connections made with this method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub recommended: bool,
    /// (P5-UX-2, C-956) Who can use the method: `admin` needs material only an administrator
    /// holds, so the journey never suggests it.
    #[serde(default, skip_serializing_if = "Audience::is_person")]
    pub audience: Audience,
    /// (P5-UX-2, C-956) Scopes of the journey's "Read only" and "Read and change" choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_presets: Option<ScopePresets>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Token>,
    /// (P5-UX-13, C-942) Values the person copies into the other service.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub show_context: Vec<String>,
    pub client: String,
    #[serde(default)]
    pub scopes: Vec<ScopeDecl>,
    #[serde(default)]
    pub default_scopes: Vec<String>,
    #[serde(default)]
    pub authorize_params: BTreeMap<String, String>,
    #[serde(default)]
    pub access_levels: Vec<AccessLevel>,
    #[serde(default)]
    pub callback: Callback,
    #[serde(default)]
    pub token_response: BTreeMap<String, String>,
    /// Connect-form fields (S-14); only `store: metadata | tenant_host` is allowed.
    #[serde(default)]
    pub fields: Vec<FormField>,
    pub probe: Option<Probe>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldsConnect {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub recommended: bool,
    /// (P5-UX-2, C-956) Who can use the method: `admin` needs material only an administrator
    /// holds, so the journey never suggests it.
    #[serde(default, skip_serializing_if = "Audience::is_person")]
    pub audience: Audience,
    /// (P5-UX-2, C-956) Scopes of the journey's "Read only" and "Read and change" choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_presets: Option<ScopePresets>,
    /// (P5-POLISH-3, C-1031) The journey's `read` and `write` choices with the token permissions to
    /// tick for each (`permission_hints`); no other id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_levels: Vec<AccessLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Token>,
    /// (P5-UX-13, C-942) Values the person copies into the other service.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub show_context: Vec<String>,
    pub fields: Vec<FormField>,
    pub probe: Option<Probe>,
    /// (FIX-136, D-241) The scopes a pasted token may carry, which the connect form asks the
    /// person to declare ("Which scopes did you give this token?"); stored as the connection's
    /// `scopes` and trusted only to *refuse* a tool the token cannot serve, never to widen.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<ScopeDecl>,
    /// (FIX-136) Read probes that prefill the declaration: one entry per **read** scope; a probe
    /// answering one of its `expect_status` ticks the scope. Write scopes are never probed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub probe_scopes: BTreeMap<String, Probe>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookConnect {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub recommended: bool,
    /// (P5-UX-2, C-956) Who can use the method: `admin` needs material only an administrator
    /// holds, so the journey never suggests it.
    #[serde(default, skip_serializing_if = "Audience::is_person")]
    pub audience: Audience,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Token>,
    /// (P5-UX-13, C-942) Values the person copies into the other service.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub show_context: Vec<String>,
    #[serde(default)]
    pub authorize: bool,
    #[serde(default)]
    pub fields: Vec<FormField>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    #[default]
    Text,
    Secret,
    Select,
    File,
    JsonFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Store {
    #[default]
    Credentials,
    Metadata,
    TenantHost,
    /// (FIX-194, D-420, C-1091) The value is the connection's label; it is stored nowhere else.
    Label,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShowWhen {
    pub field: String,
    pub equals: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormField {
    pub name: String,
    pub label: String,
    #[serde(rename = "type", default)]
    pub kind: FieldType,
    #[serde(default)]
    pub store: Store,
    #[serde(default)]
    pub required: bool,
    pub placeholder: Option<String>,
    pub help_url: Option<String>,
    #[serde(default)]
    pub options: Vec<SelectOption>,
    pub show_when: Option<ShowWhen>,
    #[serde(default)]
    pub json_map: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ProbeMethod {
    #[default]
    Get,
    Head,
    Post,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    #[serde(default)]
    pub method: ProbeMethod,
    pub url: Template,
    #[serde(default = "default_status")]
    pub expect_status: Vec<u16>,
    pub label: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn default_status() -> Vec<u16> {
    vec![200]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostMatch {
    pub host: String,
    pub path_prefix: Option<String>,
}

/// Inject-stage mechanisms (09 §5). Unknown → deserialization error.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Inject {
    Bearer(Template),
    Basic {
        user: Template,
        password: Template,
    },
    Header {
        name: String,
        value: Template,
    },
    Query {
        name: String,
        value: Template,
    },
    RemoveHeader(String),
    PathTemplate {
        prefix: String,
        value: Template,
    },
    PathRegex {
        pattern: String,
        replacement: Template,
    },
}

/// route stage: `rewrite_host: { template, zone }`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RewriteHost {
    pub template: Template,
    pub zone: String,
}

/// guard stage: `tenant: { field, zone }`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tenant {
    pub field: String,
    pub zone: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AwsSigv4 {
    pub region: Template,
    pub service: String,
    pub access_key: Template,
    pub secret_key: Template,
    pub session_token: Option<Template>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Finalize {
    AwsSigv4(AwsSigv4),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitTrailer {
    pub trailer: Template,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transform {
    GitCommitTrailer(CommitTrailer),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenEndpoint {
    pub path: String,
    #[serde(default = "post")]
    pub method: String,
}

fn post() -> String {
    "POST".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intercept {
    OauthTokenEndpoint(TokenEndpoint),
}

/// passthrough stage: `passthrough: [registry_token_challenge]`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Passthrough {
    RegistryTokenChallenge,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRule {
    #[serde(rename = "match")]
    pub matcher: HostMatch,
    #[serde(default, deserialize_with = "de_vec")]
    pub inject: Vec<Inject>,
    pub tenant: Option<Tenant>,
    pub rewrite_host: Option<RewriteHost>,
    #[serde(default, deserialize_with = "de_opt")]
    pub finalize: Option<Finalize>,
    #[serde(default, deserialize_with = "de_opt")]
    pub transform: Option<Transform>,
    #[serde(default, deserialize_with = "de_opt")]
    pub intercept: Option<Intercept>,
    #[serde(default)]
    pub passthrough: Vec<Passthrough>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenKind {
    #[default]
    Static,
    Oauth2Refresh,
    Hook,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaleCode {
    pub status: u16,
    pub body_contains: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Token {
    #[serde(default)]
    pub kind: TokenKind,
    pub client: Option<String>,
    pub refresh_field: Option<String>,
    #[serde(default)]
    pub rotate_refresh_token: bool,
    pub max_lifetime_secs: Option<u64>,
    #[serde(default)]
    pub extra_params: BTreeMap<String, Template>,
    #[serde(default)]
    pub stale_codes: Vec<StaleCode>,
    #[serde(default)]
    pub reauth_codes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tools {
    pub read: Option<ToolGroup>,
    pub write: Option<ToolGroup>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolGroup {
    pub wildcard: Option<Wildcard>,
    #[serde(default)]
    pub items: Vec<ToolItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wildcard {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphqlKind {
    Query,
    Mutation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitKind {
    Fetch,
    Push,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolItem {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub host: String,
    pub path: String,
    /// (FIX-341) A path pattern this tool never matches, inside `path` (a git tool's REST
    /// prefix). Absent = none (and no change to the package's snapshot hash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub except_path: Option<String>,
    /// (FIX-346) The `*` segments of `path` that are an unsigned decimal number and nothing
    /// else, counted from 1 as a card's `segment`: a server that drops a suffix (`1.json`)
    /// from a number acts on a request this tool then does not take. Absent = any segment (and
    /// no change to the package's snapshot hash). A gateway that does not know this key
    /// refuses the snapshot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub number_segments: Vec<u8>,
    #[serde(default)]
    pub methods: Vec<String>,
    /// (FIX-123, D-214) Connect method ids this tool works with; empty = every method. The
    /// brief's `tools[].methods` is spelled `connect_methods` here: `methods` is the HTTP
    /// methods of the tool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connect_methods: Vec<String>,
    /// (FIX-136, D-241) Scope ids (any of) the tool needs; empty = no requirement. Ids come from
    /// the scopes of the app's connect methods (`oauth2` `scopes`, `fields` `scopes`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    pub graphql: Option<GraphqlKind>,
    pub git: Option<GitKind>,
    /// (phase 4, P4-GRANTS, Q8, D-124) 1–4 AND-ed parameter conditions (a classifier beside
    /// `graphql` and `git`); absent = matched on host, method and path only, as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Vec<ParamCondition>>,
    /// (P5-TOOLASK, D-397, C-1042) The package's default for this tool: `ask` = held for a person's
    /// approval unless an explicit workspace or organization rule allows or blocks it. Write group
    /// only; absent = no package default (and no change to the package's snapshot hash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ToolDefaultApproval>,
    /// A request-body shape the gateway enforces for this tool's raw sends: a body that is
    /// not the declared shape is refused before any rule, approval or injection, so nothing
    /// the approval card cannot show is ever held for a person's approval. Absent = no
    /// body check (and no change to the package's snapshot hash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_check: Option<BodyCheck>,
    /// The tool declares no query parameters: a request that carries a query string is
    /// refused before any rule, approval or injection (a parameter could make the answer
    /// carry what the tool's description says never reaches the agent, an alert server's
    /// `decrypt=true` on contact points). Absent = the query is not checked.
    #[serde(default, skip_serializing_if = "is_false")]
    pub refuse_query: bool,
    /// (lane review 2026-11-25) Response projection: of every item of the tool's JSON array
    /// answer (or of the object itself) only these `$`-paths stay, applied by the gateway on
    /// the response path for every caller; an answer that is not JSON in the projected shape
    /// is withheld. The agent CLI reduces what it saves and prints the same way. Absent = the
    /// answer is forwarded as it arrived (and no change to the package's snapshot hash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Vec<String>>,
    /// (FIX-343) The requests the tool is, by how the path ends, the method and a body member
    /// ([`crate::manifest::ToolRoute`]): a request takes the tool only on one of them, inside
    /// `host`, `path` and `methods`. Absent = no routes (and no change to the package's
    /// snapshot hash). A gateway that does not know this key refuses the snapshot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<ToolRoute>,
    /// (P6-GL2-2, SEC-202) `off`: no whole-connection allow covers the tool; only a rule that
    /// names it allows it. Absent = covered as any tool (and no change to the snapshot hash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ToolDefault>,
    /// (P6-GL2-2) The tool takes what no named route could be, after every other tool of its
    /// group, and nothing a named route nearly matched.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fallback: bool,
    /// (P6-GL2-2) Tool ids of the previous version this tool absorbs (the conversion of grants).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaces: Vec<String>,
    /// (P6-GL2-2, SEC-204) As a route's `answer_drop`, for every route of the tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_drop: Option<Vec<String>>,
}

/// (P6-GL2-2) The only value of a tool's `default`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolDefault {
    Off,
}

/// (P5-TOOLASK, C-1042; P6-GL2-2) The values of a tool's `approval`: `ask` is the package's
/// default that a rule can override; `always` holds every request, also under a rule that names
/// the tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolDefaultApproval {
    Ask,
    Always,
}

/// (P6-GL2-2, SEC-203) A preset a person picks instead of ticking tools: tools only, never
/// routes, ordered from the narrowest to the widest by [`App::roles`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub id: String,
    pub name: String,
    pub description: String,
    pub tools: Vec<String>,
}

/// (FIX-382, D-602, C-1283) The values of `grants.block_untooled`, ordered from the loosest to the
/// strictest. The YAML/JSON form of `No` and `All` stays the boolean the field always was.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum BlockUntooled {
    /// `false`: a request that matches no tool follows the grant (`full` allows it).
    #[default]
    No,
    /// `writes`: such a request whose method is not `GET`, `HEAD` or `OPTIONS` is blocked under
    /// every grant; a read keeps the rule of `No`.
    Writes,
    /// `true`: every such request is blocked.
    All,
}

impl BlockUntooled {
    /// Every request that matches no tool is blocked.
    #[must_use]
    pub fn blocks_all(self) -> bool {
        self == Self::All
    }

    /// Any untooled request is blocked (`writes` or `true`).
    #[must_use]
    pub fn is_set(self) -> bool {
        self != Self::No
    }

    /// An untooled request of this method is blocked by the flag, whatever the grant. The method
    /// is the request line's, compared exactly in upper case; anything but a safe method counts as a
    /// write.
    #[must_use]
    pub fn blocks_method(self, method: &str) -> bool {
        match self {
            Self::No => false,
            Self::All => true,
            Self::Writes => !aurora_policy::facts::is_safe_method(method),
        }
    }
}

impl Serialize for BlockUntooled {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::No => s.serialize_bool(false),
            Self::All => s.serialize_bool(true),
            Self::Writes => s.serialize_str("writes"),
        }
    }
}

impl<'de> Deserialize<'de> for BlockUntooled {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl serde::de::Visitor<'_> for V {
            type Value = BlockUntooled;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("`grants.block_untooled` is `true`, `false` or `writes`")
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(if v {
                    BlockUntooled::All
                } else {
                    BlockUntooled::No
                })
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                if v == "writes" {
                    Ok(BlockUntooled::Writes)
                } else {
                    Err(E::custom(format!(
                        "`grants.block_untooled` is `true`, `false` or `writes`, not `{v}`"
                    )))
                }
            }
        }
        d.deserialize_any(V)
    }
}

/// `apps[].grants` (phase 4, P4-GRANTS, D-123, SEC-67): restrictions that only tighten.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grants {
    /// `full` grants are refused for the app; the evaluator never lets a toolless target allow it.
    #[serde(default)]
    pub custom_only: bool,
    /// A request on the app's winning connection that matches no catalogue tool is blocked:
    /// `true` every such request, `writes` (FIX-382, C-1283) only one whose method is not `GET`,
    /// `HEAD` or `OPTIONS`, `false` none (the default). A gateway that does not know `writes`
    /// refuses the snapshot.
    #[serde(default)]
    pub block_untooled: BlockUntooled,
    /// (FIX-346) The app's server drops a format suffix from the end of an address
    /// (`…/merge.json` acts on `…/merge`): an address a tool would take without one is refused,
    /// whatever credential wins. Absent = no (and no change to the package's snapshot hash). A
    /// gateway that does not know this key refuses the snapshot.
    #[serde(default, skip_serializing_if = "is_false")]
    pub refuse_format_suffix: bool,
    /// (FIX-380) The app's server reads a `;` parameter on a path segment as part of the address
    /// (`…/issue;x=1/K` is `…/issue/K`): every request with a method other than `GET`, `HEAD` or
    /// `OPTIONS` whose path has a `;` (or `%3B`) in any segment is refused, whatever tool, grant or
    /// credential. Absent = no (and no change to the package's snapshot hash). A gateway that does
    /// not know this key refuses the snapshot.
    #[serde(default, skip_serializing_if = "is_false")]
    pub refuse_matrix_params: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub title: String,
    #[serde(default)]
    pub fields: Vec<SummaryField>,
    pub link: Option<Template>,
    #[serde(default)]
    pub summarize: Option<SummarizeMode>,
    /// (P6-CARD-1) Reads the gateway makes, with the held request's own connection, so a field
    /// can say what the request points at (a room's name instead of its id). Absent = none, and
    /// no change to the package's snapshot hash. A gateway that does not know this key refuses
    /// the snapshot (`deny_unknown_fields`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lookups: BTreeMap<String, Lookup>,
    /// (P6-CARD-1) A lookup of this entry that could not be verified refuses the request
    /// instead of asking about it (at the hold and again at release).
    #[serde(default, skip_serializing_if = "is_false")]
    pub lookup_required: bool,
    /// (P6-CARD-3) Context the caller may state about the request in the `X-Aurora-Context`
    /// header, by name, for a lookup's `get` to use as `{hint.<name>}`. A hint is a question
    /// the caller asks, never a fact: only what a lookup then finds is shown.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hints: BTreeMap<String, Hint>,
    /// (FIX-342) Files whose change the card points out first. Absent = none, and no change to
    /// the package's snapshot hash. A gateway that does not know this key refuses the snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_warnings: Option<crate::manifest::FileWarnings>,
    /// (P6-GL2-2, SEC-201) A raw card: for a request no route describes. It shows the method,
    /// the decoded path, the query as sent and the body whole; it has no other keys.
    #[serde(default, skip_serializing_if = "is_false")]
    pub raw: bool,
}

/// (FIX-380, C-1281) A tool's condition: reads (the card lookup grammar, over variables of the
/// request's path only) and comparisons of what they took. Every request the tool takes is
/// refused unless every read is verified and every comparison holds, whatever grant or approval
/// would otherwise let it through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    pub lookups: BTreeMap<String, Lookup>,
    pub require: Vec<Require>,
}

/// (FIX-380, C-1281) One comparison of a condition: two values taken by its lookups
/// (`<lookup>.<take>`) must be the same JSON type and the same text, or the request is refused
/// with `refusal` (words for the agent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Require {
    pub equal: [String; 2],
    pub refusal: String,
}

impl Condition {
    /// The lookups as the one entry the card's planner and reader work on (no fields, no
    /// hints): a condition is read exactly as a card's lookups are.
    #[must_use]
    pub fn entry(&self) -> Approval {
        Approval {
            title: String::new(),
            fields: Vec::new(),
            link: None,
            summarize: None,
            lookups: self.lookups.clone(),
            lookup_required: false,
            hints: BTreeMap::new(),
            file_warnings: None,
            raw: false,
        }
    }
}

/// (P6-CARD-3) One declared context hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hint {
    /// What the stated value must look like ([`crate::manifest::lookup::VarPattern`]); a value
    /// that does not match is never used.
    pub pattern: String,
    /// What to put there, in words for the caller: the refusal of a request that lacks it says it.
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummarizeMode {
    Hook,
}

/// (P6-CARD-1) One declared read of an approval entry: a `GET` on the held request's own host
/// (and instance base path), its path built from validated values of the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    /// What the `get` template may use: values of the held request, each validated.
    #[serde(default)]
    pub vars: BTreeMap<String, LookupVar>,
    /// The app path of the read: starts with `/`, `{name}` for a variable, no host, no `..`.
    pub get: String,
    /// Name -> JSON pointer into the answer (the `json` decoder's rules); a card field names one.
    /// With `find`, a pointer's `*` steps stand for the element found.
    pub take: BTreeMap<String, String>,
    /// (P6-CARD-3) The answer is a paged list: find in it the elements the request names, and
    /// take the values of each.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub find: Option<Find>,
    /// (P6-CARD-3) `take` names whose value the card shows quoted, with line breaks, tabs,
    /// repeated spaces and invisible characters written out, saying when it was cut: text that
    /// somebody on the platform typed and that the request acts on.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub quoted: BTreeSet<String>,
    /// (P6-CARD-3) The answer carries long text beside the values taken (an object with its
    /// description): it is read up to `CARD_FIND_RESPONSE_MAX` instead of
    /// `CARD_LOOKUP_RESPONSE_MAX`. A `find` lookup's pages are read up to that anyway.
    #[serde(default, skip_serializing_if = "is_false")]
    pub large_answer: bool,
}

impl Lookup {
    /// The most bytes of one answer of this lookup the gateway reads.
    #[must_use]
    pub fn response_max(&self) -> usize {
        if self.large_answer || self.find.is_some() {
            aurora_core::limits::CARD_FIND_RESPONSE_MAX
        } else {
            aurora_core::limits::CARD_LOOKUP_RESPONSE_MAX
        }
    }
}

/// (P6-CARD-3) "The element of this list whose `by` equals a value of the held request": one
/// list path, one equality, no expressions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Find {
    /// A pointer into each page with `*` steps, naming the elements searched; its first step
    /// before the first `*` is the page's list (an empty one ends the paging).
    pub each: String,
    /// A pointer inside an element: its value is compared with what the request names.
    pub by: String,
    /// What the request names: one value, or (a `body` source whose one `json` step ends in
    /// `/*`) every element of a list; each must match the pattern.
    pub wanted: LookupVar,
    /// Pointers inside the found element that must be `true`: else it is found but not open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub require_true: Vec<String>,
    pub pages: Pages,
}

/// (P6-CARD-3) How the list is paged: the gateway adds `<size_param>=<size>&<param>=<n>` to the
/// `get`, from 1, until an empty page, every value found, or `CARD_LOOKUP_PAGES_MAX`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pages {
    pub param: String,
    pub size_param: String,
    pub size: u32,
}

/// (P6-CARD-1) A value of the held request a lookup uses, and what it must look like.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupVar {
    #[serde(flatten)]
    pub source: Source,
    /// An anchored, bounded character class (`^[0-9]{1,12}$`), see
    /// [`crate::manifest::lookup::VarPattern`]. A value that does not match is never used.
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryField {
    pub label: String,
    #[serde(flatten)]
    pub source: Source,
    /// (P6-CARD-4) For a looked-up text that the card shows as a block: what stands above it,
    /// in the package's words with `{take}` placeholders of the same lookup
    /// (`{file}, lines {first_line} to {last_line}`). Absent: no heading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    /// (FIX-331, D-555) For a value of the request that the person must read all of before
    /// approving (a commit message): shown as a line or, when it has line breaks or is longer
    /// than a card value, as a block, never cut. One that does not fit a card refuses the
    /// request, and so, where the entry sets `lookup_required`, does a body whose value
    /// cannot be read.
    #[serde(default, skip_serializing_if = "is_false")]
    pub whole: bool,
    /// (FIX-343) The field is on the card only of a request whose path ends this way
    /// ([`crate::manifest::tail_match`]): one tool that is several requests says each one's
    /// own values. Absent = every request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// Summary value source (09 §3.4 `approvals`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum Source {
    /// (P6-CARD-1) A value a declared lookup of the entry took from the answer it read.
    Lookup {
        lookup: String,
        take: String,
    },
    Path {
        segment: u32,
    },
    /// (FIX-342) The path from this segment to its end, percent-decoded and as the request has
    /// it (a file's name is no secret): the file a contents route names.
    PathFrom {
        segment: u32,
    },
    Query {
        name: String,
    },
    Header {
        name: String,
    },
    /// (FIX-341) The request's method, in the words `say` gives it (the method itself when it
    /// lists none): a file card says whether the file is created, changed or deleted.
    Method {
        #[serde(default)]
        say: BTreeMap<String, String>,
    },
    Body {
        #[serde(deserialize_with = "de_vec")]
        steps: Vec<Decoder>,
    },
    /// (FIX-343) The repository the path addresses ([`crate::manifest::repository`]).
    Repository,
    /// (P6-GL2-3, SEC-199) The branches and tags a `git push` changes, one line each, read by
    /// the gateway from the push's update list (a card of a `git: push` route only).
    PushUpdates,
    /// (FIX-343) The path segment at the `{}` of `tail`, for a path that ends so.
    TailSegment {
        tail: String,
        /// The server reads a segment that does not start as a name (a letter, `_` or `.`) by
        /// its leading digits (`12-lint.yml`, `+12` are 12): only a name or plain digits are
        /// shown, and anything else is not asked about (on a `whole` field).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        name_or_number: bool,
    },
    /// (FIX-343) The package's own words (what the request on the field's `at` does).
    Words {
        text: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphqlSelect {
    OperationName,
    FieldNames,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoParams {}

/// Core decoders (09 §5). Unknown → deserialization error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decoder {
    Json(String),
    Form(String),
    Graphql(GraphqlSelect),
    Base64url(NoParams),
    Base64(NoParams),
    MimeHeader(String),
    MimeText(NoParams),
    /// (FIX-118) Number of attachments of an RFC 5322 message, as text.
    MimeAttachments(NoParams),
    /// (FIX-118) Number of elements of the JSON array at this pointer (`0` when it is absent).
    JsonCount(String),
    /// (FIX-118) Every `text`/`content` string below the JSON value at this pointer, joined with
    /// spaces (nested document and rich-text block formats).
    JsonText(String),
    /// (P5-CALDAV, D-275) Every value of this property (`SUMMARY`, `DTSTART`, `ATTENDEE`, …) of the
    /// iCalendar body's events, joined with `, `; a `TZID` is appended to a date-time and an
    /// attendee's name leads its address.
    Ical(String),
    /// (FIX-324) The code changes the JSON comment at `text` proposes, as a sentence per
    /// `suggestion` fence ("replacing lines 12-14 with …"); `line` is the pointer of the line
    /// the comment is on, to turn the fence's `-N+M` into line numbers (without it the sentence
    /// says "the commented line and N above it").
    Suggestion(SuggestionSource),
    /// (FIX-338) The `{key, value, variable_type?}` list at this pointer (a pipeline's
    /// variables), one line each, quoted so that no value passes for another line, every
    /// value whole. Anything else in the list gives nothing.
    Variables(String),
    /// (FIX-341) The `{action, file_path, previous_path?, content?, encoding?, last_commit_id?,
    /// execute_filemode?}` list at this pointer (a commit's file changes), one line each, with
    /// the size of the new content and never the content. Anything else in the list, and a list
    /// over `CARD_COMMIT_ACTIONS_MAX`, gives nothing.
    CommitActions(String),
    /// (FIX-341) The size of the file content at `content` (lines and bytes, decoded when
    /// `encoding` says `base64`), never the content.
    ContentSize(ContentSource),
    /// (FIX-343) The number of Git LFS objects in the `{oid, size}` list at this pointer and
    /// their total size. An entry without a text `oid` and a whole `size` of 0 or more gives
    /// nothing.
    LfsObjects(String),
    /// The list of names at this pointer, each quoted, so that a name holding a comma or a
    /// quote stays one name. An entry that is no string gives nothing.
    Names(String),
    /// The object of named inputs at this pointer (what a workflow is started with), one
    /// `"name" = value` line each, quoted so that no value passes for another line, every value
    /// whole. A value that is no string, number or boolean, and more than `CARD_INPUTS_MAX`
    /// of them, gives nothing.
    Inputs(String),
    /// (FIX-374) The members of the object at `at`, in the order sent, except the ones named in
    /// `except` (members another row of the same card shows): one `"name" = <compact JSON>`
    /// line each, the name quoted as `variables` quotes, every value whole. The field must be
    /// `whole`: a list that does not fit the card refuses the request.
    Members(MembersSource),
}

/// (FIX-374) What the `members` decoder reads: the object at `at` (a JSON pointer) and the
/// names of its members that another row of the same card already shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MembersSource {
    pub at: String,
    pub except: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentSource {
    pub content: String,
    pub encoding: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuggestionSource {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvVar {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stub {
    pub path: String,
    #[serde(default)]
    pub mode: Option<String>,
    pub content: String,
}

/// (P5-GUIDE-1, C-640) One `agent.guide[]` entry of a submitted manifest. Since P5-APPSKILL-1
/// (D-453) the key is only parsed, so an old manifest still compiles; the linter warns
/// `agent_guide_ignored` and nothing of it is used. The fields stay permissive for that reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuideEntry {
    pub file: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// (P5-GUIDE-1, `docs/24 §3.1`) One line of what the app is for; the only plugin text in the
    /// instruction file. Required when `guide` is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub instructions: String,
    /// (P5-GUIDE-1) Reference files and recipes of `agent/<app_id>/`, in listing order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guide: Vec<GuideEntry>,
    /// (P5-GUIDE-6, `docs/24 §3.5`, C-640) One `.json` file of `agent/<app_id>/` with the app's
    /// HTTP operations (C-651); it is not listed in `guide`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operations: Option<String>,
    #[serde(default)]
    pub env: Vec<EnvVar>,
    #[serde(default)]
    pub stubs: Vec<Stub>,
    #[serde(default)]
    pub default_blocklist: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Database {
    pub engine: String,
}

/// (phase 5, P5-CERN-ADDONS, D-251) "this app reads a directory over LDAP through the gateway
/// LDAP lane" (`docs/06 §LDAP lane`, `docs/09 §3 ldap`). Anonymous bind, search only, LDAPS only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ldap {
    /// Exact public DNS name of the directory server.
    pub server: String,
    /// LDAPS port; default 636.
    #[serde(default = "default_ldaps_port")]
    pub port: u16,
    /// Every search is confined to this subtree.
    pub base_dn: String,
    /// The only attributes a request may ask for and a result may carry.
    pub attributes: Vec<String>,
    /// Most entries one search returns (default 50, at most 500).
    #[serde(default = "default_ldap_max_entries")]
    pub max_entries: u32,
}

/// (phase 5, P5-ICS, D-273, C-843, SEC-107) "this app's credential is a URL the person typed, and the
/// gateway fetches exactly that URL" (`docs/09 §3.4 secret_link`). The app has no `hosts[]` entry;
/// its tools are `GET` on [`SECRET_LINK_TOOL_HOST`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretLink {
    /// Name of the declared `secret: true` credential that holds the URL.
    pub credential: String,
    /// What the body must start with at connect (≤ 64 characters), e.g. `BEGIN:VCALENDAR`.
    /// Refused in `send` mode (there is no read at connect).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_prefix: Option<String>,
    /// (P5-WEBHOOK-1, D-320, C-909) `fetch` (default): the gateway reads the stored URL.
    /// `send`: the gateway posts the person's rendered template to it (an outgoing webhook).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SecretLinkMode>,
    /// (C-909) `send` mode: archive files `presets/<file>`, each a `WebhookPreset` JSON. Refused in
    /// `fetch` mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presets: Option<Vec<String>>,
}

/// (P5-WEBHOOK-1, C-909) What a secret-link app does with its URL.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecretLinkMode {
    #[default]
    Fetch,
    Send,
}

/// Most presets one send-mode app lists.
pub const SECRET_LINK_PRESETS_MAX: usize = 20;
/// Archive directory of the webhook preset files (`presets/<file>.json`).
pub const PRESETS_DIR: &str = "presets/";

impl SecretLink {
    /// The effective mode (`fetch` when absent).
    #[must_use]
    pub fn mode(&self) -> SecretLinkMode {
        self.mode.unwrap_or_default()
    }
}

/// A preset file name: `^[a-z0-9][a-z0-9-]{0,40}\.json$`.
#[must_use]
pub fn preset_file_ok(f: &str) -> bool {
    let Some(stem) = f.strip_suffix(".json") else {
        return false;
    };
    let b = stem.as_bytes();
    !b.is_empty()
        && b.len() <= 41
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// (phase 5, P5-CALDAV, D-275, C-845, SEC-109) "the person points their own credential at a server
/// they choose" (`docs/09 §3.4 own_server`). The app has no `hosts[]` entry: the connection stores
/// the server's origins (`hosts_field`, metadata: `host:port` strings) and the discovered `url`
/// (`url_field`); the credential is injected only on those exact origins, over TLS.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnServer {
    /// Metadata field holding the server's calendar-home URL (shown to the agent).
    pub url_field: String,
    /// Metadata field holding the pinned origins (`host:port`, at most [`OWN_SERVER_HOSTS_MAX`]).
    pub hosts_field: String,
    /// Inject stages (only `basic`, `bearer`, `header`).
    #[serde(deserialize_with = "de_vec")]
    pub inject: Vec<Inject>,
}

/// The whole-host placeholder of a tool of an `own_server` app: any origin the connection pinned.
pub const CONNECTION_HOST: &str = "{connection}";
/// Most origins one own-server connection may pin.
pub const OWN_SERVER_HOSTS_MAX: usize = 4;

/// The synthetic host suffix of the secret-link lane: `<connection_id>.link.aurora.internal`.
pub const SECRET_LINK_HOST_SUFFIX: &str = ".link.aurora.internal";
/// The tool host pattern of a secret-link app.
pub const SECRET_LINK_TOOL_HOST: &str = "*.link.aurora.internal";
/// Longest `expect_prefix`.
pub const SECRET_LINK_PREFIX_MAX: usize = 64;

impl SecretLink {
    /// The synthetic request host of one connection.
    #[must_use]
    pub fn host_of(connection_id: impl std::fmt::Display) -> String {
        format!("{connection_id}{SECRET_LINK_HOST_SUFFIX}")
    }

    /// The label before the suffix of a synthetic host (the caller parses it as a connection id).
    #[must_use]
    pub fn id_label(host: &str) -> Option<&str> {
        let n = host.len().checked_sub(SECRET_LINK_HOST_SUFFIX.len())?;
        (host.is_char_boundary(n) && host[n..].eq_ignore_ascii_case(SECRET_LINK_HOST_SUFFIX))
            .then(|| &host[..n])
    }
}

pub const LDAP_HOST_SUFFIX: &str = ".ldap.aurora.internal";
pub const LDAP_MAX_ENTRIES: u32 = 500;
pub const LDAP_MAX_ATTRIBUTES: usize = 64;

fn default_ldaps_port() -> u16 {
    636
}

fn default_ldap_max_entries() -> u32 {
    50
}

impl Ldap {
    /// The synthetic request host of an LDAP app: `<app id>.ldap.aurora.internal`.
    #[must_use]
    pub fn host_of(app_id: &str) -> String {
        format!("{app_id}{LDAP_HOST_SUFFIX}")
    }
}

/// serde_yaml 0.9 reads enums from `!tag` only; the contract writes them as
/// single-key maps (`bearer: ...`). Re-tag the value, then decode.
fn retag<T: DeserializeOwned>(v: Value) -> Result<T, serde_yaml::Error> {
    let v = match v {
        Value::Mapping(m) if m.len() == 1 => match m.into_iter().next() {
            Some((Value::String(k), val)) => {
                Value::Tagged(Box::new(serde_yaml::value::TaggedValue {
                    tag: serde_yaml::value::Tag::new(k),
                    value: val,
                }))
            }
            Some((k, val)) => Value::Mapping([(k, val)].into_iter().collect()),
            None => Value::Null,
        },
        other => other,
    };
    serde_yaml::from_value(v)
}

pub(crate) fn de_vec<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    d: D,
) -> Result<Vec<T>, D::Error> {
    Vec::<Value>::deserialize(d)?
        .into_iter()
        .map(|v| retag(v).map_err(serde::de::Error::custom))
        .collect()
}

pub(crate) fn de_opt<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Option::<Value>::deserialize(d)?
        .map(|v| retag(v).map_err(serde::de::Error::custom))
        .transpose()
}
