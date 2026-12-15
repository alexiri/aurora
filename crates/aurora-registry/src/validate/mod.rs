//! Validation rules (09 §6): in-manifest rules ([`manifest`]) and full package
//! rules ([`package`]). `hooks.wasm` world-shape checks: [`hooks_component`].
pub mod agent_operations_rules;
pub mod agent_rules;
mod fallback_rules;
mod hooks_component;
mod library_rules;
mod package_rules;
mod params_rules;
mod route_rules;
mod wildcard;

pub use hooks_component::hooks_component;
pub use package_rules::{ValidationContext, package, zone_too_broad};
pub use params_rules::fixtures as params_fixtures;
pub use wildcard::wildcards;

use std::collections::BTreeSet;
use std::sync::OnceLock;

use aurora_core::limits::{
    AGENT_SNIPPET_MAX, SUMMARY_FIELDS_MAX, SUMMARY_TITLE_MAX, SUMMARY_VALUE_MAX,
};
use aurora_policy::HostPattern;
use regex::Regex;

use crate::Violation;
use crate::manifest::{
    Access, App, BodyCheck, CONNECTION_HOST, Connect, Decoder, FieldType, Finalize, FormField,
    Hook, HostRule, INSTANCE_HOST, Inject, LDAP_MAX_ATTRIBUTES, LDAP_MAX_ENTRIES, Ldap, Manifest,
    OwnServer, Probe, ProbeMethod, SECRET_LINK_HOST_SUFFIX, SECRET_LINK_PREFIX_MAX,
    SECRET_LINK_PRESETS_MAX, SECRET_LINK_TOOL_HOST, SecretLink, SecretLinkMode, Source, Store,
    TokenKind, Transform, UrlOrTemplate, preset_file_ok,
};
use crate::template::{CONTEXT_VARS, Declared, Place, Template};

const FORBIDDEN_HEADERS: [&str; 3] = ["authorization", "cookie", "x-api-key"];
/// `body_check.one_of`: variants of one check.
const BODY_CHECK_VARIANTS_MAX: usize = 4;
/// `body_check.entry_len`, `entry_max_len` and `entry_greater`: rules each, per check or
/// variant.
const BODY_CHECK_LENGTH_PINS_MAX: usize = 16;
/// The values a `body_check` pin may list.
const BODY_CHECK_PIN_VALUES_MAX: usize = 8;
/// One key of a `body_check` rule that reads along a path: the array it reads, and each rule
/// as (entry, member path, whether its own numbers or names are in range).
type PathRules<'a> = (&'a String, Vec<(u32, &'a str, bool)>);

/// What is wrong with a `body_check` pin: it declares exactly one of `value` (a scalar) and
/// `values` (at most [`BODY_CHECK_PIN_VALUES_MAX`] scalars), each at most 64 characters of
/// JSON.
fn pin_problem(
    value: Option<&serde_json::Value>,
    values: &[serde_json::Value],
) -> Option<&'static str> {
    if value.is_some() != values.is_empty() {
        return Some("declares exactly one of `value` and `values`");
    }
    if values.len() > BODY_CHECK_PIN_VALUES_MAX {
        return Some("lists at most 8 values");
    }
    let mut all = value.into_iter().chain(values);
    if all.clone().any(|v| v.is_object() || v.is_array()) {
        return Some("is a scalar the body must carry exactly");
    }
    all.any(|v| v.to_string().len() > 64)
        .then_some("is at most 64 characters of JSON")
}
/// The tool host pattern of a database app (`docs/06 §Database lane`, C-222).
const DATABASE_TOOL_HOST: &str = "*.db.aurora.internal";
const RESERVED_ENV: [&str; 16] = [
    "PATH",
    "HOME",
    "USER",
    "SHELL",
    "TZ",
    "LANG",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REQUESTS_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "CURL_CA_BUNDLE",
    "FTP_PROXY",
];

/// Whether an `agent.env` name is reserved (09 §`agent`); shared with the boot path.
#[must_use]
pub fn env_name_reserved(name: &str) -> bool {
    RESERVED_ENV.contains(&name.to_ascii_uppercase().as_str())
        || ["AURORA_", "ANTHROPIC_", "OPENAI_"]
            .iter()
            .any(|p| name.starts_with(p))
}

/// Whether an `agent.env` name matches `[A-Z][A-Z0-9_]*`.
#[must_use]
pub fn env_name_valid(name: &str) -> bool {
    let mut c = name.chars();
    c.next().is_some_and(|f| f.is_ascii_uppercase())
        && c.all(|x| x.is_ascii_uppercase() || x.is_ascii_digit() || x == '_')
}

/// Whether an `agent.stubs` path is relative, normalized and confined to the home.
#[must_use]
pub fn stub_path_ok(path: &str) -> bool {
    !(path.is_empty()
        || path.starts_with('/')
        || path.contains(['\\', '\0'])
        || path
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == ".."))
}

fn re(cell: &'static OnceLock<Option<Regex>>, pat: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pat).ok()).as_ref()
}

/// A plain lower-case DNS name: labels of `[a-z0-9-]`, at least two labels, no IP literal, no port,
/// path or userinfo (the shape an app instance host must have, D-74).
#[must_use]
pub fn plain_dns_name(h: &str) -> bool {
    h.len() <= 253
        && h.contains('.')
        && h.parse::<std::net::IpAddr>().is_err()
        && h.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// `{instance}` may stand for a whole host only: in a URL it must be the authority and nothing
/// else in the string may contain braces (09 §6).
fn instance_url_ok(raw: &str) -> bool {
    let n = raw.matches(INSTANCE_HOST).count();
    if n == 0 {
        return true;
    }
    let Some(rest) = raw.strip_prefix("https://{instance}") else {
        return false;
    };
    n == 1 && (rest.is_empty() || rest.starts_with(['/', '?', '#']))
}

/// A host string that carries braces must be exactly `{instance}`.
fn host_braces_ok(h: &str) -> bool {
    h == INSTANCE_HOST || h == CONNECTION_HOST || !h.contains(['{', '}'])
}

fn zone_ok(z: &str) -> bool {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    re(
        &R,
        r"^\*\.([a-z0-9]([a-z0-9-]*[a-z0-9])?\.)+[a-z0-9]([a-z0-9-]*[a-z0-9])?$",
    )
    .is_some_and(|r| r.is_match(z))
        && HostPattern::parse(z).is_ok()
}

/// Host part of an `https://host[:port]/...` style string.
fn url_host(u: &str) -> Option<&str> {
    let rest = u
        .strip_prefix("https://")
        .or_else(|| u.strip_prefix("http://"))?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let auth = &rest[..end];
    let auth = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    Some(auth.rsplit_once(':').map_or(auth, |(h, _)| h))
}

struct Ctx<'a> {
    out: Vec<Violation>,
    app: &'a App,
    base: String,
    declared: Declared<'a>,
}

impl Ctx<'_> {
    /// (P6-GL2-1 review) A route's own `host` is held to the rules of a tool's: a valid pattern,
    /// `{instance}` and `{connection}` only where the app declares them, and covered by the
    /// app's `hosts[].match` (or the database / secret-link tool hosts).
    fn route_host_rules(&mut self, host: &str, at: &str) {
        let app = self.app;
        if !host_braces_ok(host) || (host == INSTANCE_HOST && app.instances.is_none()) {
            self.v(
                "instance_placeholder_misuse",
                at,
                "`{instance}` is only valid as a whole host in an app that declares `instances`",
            );
        }
        if host == CONNECTION_HOST {
            if app.own_server.is_none() {
                self.v(
                    "connection_placeholder_misuse",
                    at,
                    "`{connection}` is only valid in an app that declares `own_server`",
                );
            }
            return;
        }
        match HostPattern::parse(host) {
            Err(e) => self.v("host_pattern_invalid", at, e.to_string()),
            Ok(hp) => {
                let covered = (app.database.is_some() && hp.as_str() == DATABASE_TOOL_HOST)
                    || (app.secret_link.is_some() && hp.as_str() == SECRET_LINK_TOOL_HOST)
                    || app.hosts.iter().any(|h| {
                        HostPattern::parse(&h.matcher.host).is_ok_and(|c| {
                            c.as_str() == hp.as_str()
                                || (!hp.as_str().contains('*') && c.matches(hp.as_str(), 443))
                        })
                    });
                if !covered {
                    self.v(
                        "tool_host_uncovered",
                        at,
                        format!("host `{host}` is not covered by hosts[].match"),
                    );
                }
            }
        }
    }

    fn v(&mut self, code: &'static str, path: &str, msg: impl Into<String>) {
        self.out
            .push(Violation::new(code, format!("{}{path}", self.base), msg));
    }

    fn tmpl(&mut self, t: &Template, place: Place, path: &str, extra_fields: &[&str]) {
        let mut d = Declared {
            credentials: self.declared.credentials.clone(),
            metadata: self.declared.metadata.clone(),
            fields: self.declared.fields.clone(),
            context: self.declared.context.clone(),
        };
        d.fields.extend(extra_fields.iter().copied());
        for i in t.check(place, &d) {
            self.v(i.code, path, i.message);
        }
        if self.app.instances.is_none()
            && t.references()
                .any(|r| r.ns == crate::template::Ns::Instance)
        {
            self.v(
                "instance_placeholder_misuse",
                path,
                "`{instance}` needs an `instances` block on the app",
            );
        }
    }

    fn host_declared(&self, host: &str) -> bool {
        self.app.hosts.iter().any(|h| {
            HostPattern::parse(&h.matcher.host)
                .is_ok_and(|p| p.matches(host, 443) || p.as_str() == host.to_ascii_lowercase())
        }) || self
            .app
            .about
            .web_hosts
            .iter()
            .any(|w| w.eq_ignore_ascii_case(host))
    }
}

/// (FIX-135, D-242) `about.family`: a lower-case slug id, non-empty names, the same `name` on
/// every member of a family, a unique `variant_label`, and at most one member without
/// `instances` (the SaaS deployment; the others are instance-bound).
fn family_rules(m: &Manifest, out: &mut Vec<Violation>) {
    let mut by_family: std::collections::BTreeMap<&str, Vec<(usize, &crate::manifest::App)>> =
        std::collections::BTreeMap::new();
    for (i, a) in m.apps.iter().enumerate() {
        let Some(f) = &a.about.family else { continue };
        let at = format!("/apps/{i}/about/family");
        let slug = !f.id.is_empty()
            && f.id.len() <= 64
            && f.id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !slug {
            out.push(Violation::new(
                "family_id_invalid",
                format!("{at}/id"),
                "a family id is a lower-case slug (a-z, 0-9, -)",
            ));
        }
        if f.name.trim().is_empty() || f.variant_label.trim().is_empty() {
            out.push(Violation::new(
                "family_label_empty",
                at,
                "a family needs a name and a variant_label",
            ));
        }
        by_family.entry(f.id.as_str()).or_default().push((i, a));
    }
    for members in by_family.values() {
        let first = members[0].1.about.family.as_ref();
        let mut labels = BTreeSet::new();
        let mut saas = 0;
        for (i, a) in members {
            let Some(f) = &a.about.family else { continue };
            if first.is_some_and(|x| x.name != f.name) {
                out.push(Violation::new(
                    "family_name_mismatch",
                    format!("/apps/{i}/about/family/name"),
                    "every member of a family has the same name",
                ));
            }
            if !labels.insert(f.variant_label.as_str()) {
                out.push(Violation::new(
                    "family_variant_duplicate",
                    format!("/apps/{i}/about/family/variant_label"),
                    "a variant_label is unique within its family",
                ));
            }
            if a.instances.is_none() {
                saas += 1;
                if saas > 1 {
                    out.push(Violation::new(
                        "family_two_hosted",
                        format!("/apps/{i}/about/family"),
                        "at most one member of a family is not instance-bound",
                    ));
                }
            }
        }
    }
}

pub fn manifest(m: &Manifest) -> Vec<Violation> {
    let mut out = Vec::new();
    let mut ids = BTreeSet::new();
    for (i, a) in m.apps.iter().enumerate() {
        if agent_rules::RESERVED_APP_IDS.contains(&a.about.id.as_str()) {
            out.push(Violation::new(
                "app_id_reserved",
                format!("/apps/{i}/about/id"),
                format!(
                    "`{}` names something of the platform and cannot be an app id",
                    a.about.id
                ),
            ));
        }
        if !ids.insert(a.about.id.as_str()) {
            out.push(Violation::new(
                "duplicate_app_id",
                format!("/apps/{i}/about/id"),
                format!("app id `{}` appears twice in the package", a.about.id),
            ));
        }
    }
    family_rules(m, &mut out);
    for c in &m.permissions.context {
        if !CONTEXT_VARS.contains(&c.as_str()) {
            out.push(Violation::new(
                "unknown_context",
                "/permissions/context",
                format!("unknown context variable `{c}`"),
            ));
        }
    }
    // (P5-UX-13, C-942) `show_context`: only `org_external_id`, and only when the package is
    // allowed to read it (`permissions.context`).
    for (i, a) in m.apps.iter().enumerate() {
        for (j, c) in a.connect.iter().enumerate() {
            for (k, v) in c.show_context().iter().enumerate() {
                let p = format!("/apps/{i}/connect/{j}/show_context/{k}");
                if v != "org_external_id" {
                    out.push(Violation::new(
                        "show_context_unknown",
                        p,
                        format!("`show_context` accepts only `org_external_id`, not `{v}`"),
                    ));
                } else if !m.permissions.context.iter().any(|c| c == v) {
                    out.push(Violation::new(
                        "show_context_not_permitted",
                        p,
                        "`org_external_id` must be listed in permissions.context",
                    ));
                }
            }
        }
    }
    if m.permissions.egress.contains_key(&Hook::ApprovalSummarize) {
        out.push(Violation::new(
            "egress_summarize",
            "/permissions/egress/approval.summarize",
            "approval.summarize may not have egress",
        ));
    }
    let clients: BTreeSet<&str> = m.oauth_clients.iter().map(|c| c.id.as_str()).collect();
    // OAuth clients used by an app that declares `instances` may template `{instance}` (D-74).
    let instance_clients: BTreeSet<&str> = m
        .apps
        .iter()
        .filter(|a| a.instances.is_some())
        .flat_map(|a| {
            a.connect
                .iter()
                .filter_map(|c| match c {
                    Connect::Oauth2(o) => Some(o.client.as_str()),
                    _ => None,
                })
                .chain(a.token.iter().filter_map(|t| t.client.as_deref()))
                .chain(
                    a.connect
                        .iter()
                        .filter_map(|c| c.token().and_then(|t| t.client.as_deref())),
                )
        })
        .collect();
    for (i, c) in m.oauth_clients.iter().enumerate() {
        for (key, url) in [
            ("authorize_url", &c.authorize_url),
            ("token_url", &c.token_url),
        ] {
            check_oauth_url(
                &mut out,
                &format!("/oauth_clients/{i}/{key}"),
                key,
                url,
                instance_clients.contains(c.id.as_str()),
                &c.fields,
            );
        }
        // (FIX-233, C-1159) A default makes a field optional; a secret never has one.
        for (j, f) in c.fields.iter().enumerate() {
            let Some(d) = &f.default else { continue };
            if f.secret || d.trim().is_empty() || d.len() > 256 {
                out.push(Violation::new(
                    "client_field_default_invalid",
                    format!("/oauth_clients/{i}/fields/{j}/default"),
                    "a default is 1-256 characters and never on a secret field",
                ));
            }
        }
    }
    let any_instances = m.apps.iter().any(|a| a.instances.is_some());
    for (hook, hosts) in &m.permissions.egress {
        for (i, h) in hosts.iter().enumerate() {
            if !host_braces_ok(h) || (h == INSTANCE_HOST && !any_instances) {
                out.push(Violation::new(
                    "instance_placeholder_misuse",
                    format!("/permissions/egress/{}/{i}", hook_key(*hook)),
                    "`{instance}` is only valid as a whole host in an app that declares `instances`",
                ));
            }
        }
    }

    let mut used_hooks = BTreeSet::new();
    for (i, app) in m.apps.iter().enumerate() {
        let mut cx = Ctx {
            out: Vec::new(),
            app,
            base: format!("/apps/{i}"),
            declared: Declared {
                credentials: app.credentials.iter().map(|c| c.name.as_str()).collect(),
                metadata: app.metadata.iter().map(|c| c.name.as_str()).collect(),
                fields: BTreeSet::new(),
                context: m.permissions.context.iter().map(String::as_str).collect(),
            },
        };
        app_rules(&mut cx, &clients, &mut used_hooks);
        params_rules::app_rules(app, &format!("/apps/{i}"), &mut cx.out);
        route_rules::app_rules(app, &format!("/apps/{i}"), &mut cx.out);
        fallback_rules::app_rules(app, &format!("/apps/{i}"), &mut cx.out);
        library_rules::app_rules(app, &format!("/apps/{i}"), &mut cx.out);
        cx.out.extend(
            crate::manifest::refuse::problems(app)
                .into_iter()
                .map(|(at, why)| Violation::new("refuse", format!("/apps/{i}{at}"), why)),
        );
        out.append(&mut cx.out);
    }

    let declared: BTreeSet<Hook> = m.permissions.hooks.iter().copied().collect();
    if declared != used_hooks {
        out.push(Violation::new(
            "hooks_mismatch",
            "/permissions/hooks",
            format!("declared {declared:?} but manifest references {used_hooks:?}"),
        ));
    }
    out
}

/// (P5-UX-13, C-939) Findings that do not reject a package: a tool without a description shows
/// as a bare method and host on the access screens. `aurora plugin validate` prints them;
/// `check-builtin.sh` turns them into failures for the builtin packages.
pub fn warnings(m: &Manifest) -> Vec<Violation> {
    let mut out = manifest_warnings(m);
    out.extend(agent_rules::ignored_warnings(m, None));
    out
}

/// [`warnings`] for a whole package: also `agent_guide_ignored` for guide files that are still in
/// the archive under `agent/<app_id>/` (C-1130).
pub fn package_warnings(m: &Manifest, pkg: &crate::Package) -> Vec<Violation> {
    let mut out = manifest_warnings(m);
    out.extend(agent_rules::ignored_warnings(m, Some(pkg)));
    out
}

fn manifest_warnings(m: &Manifest) -> Vec<Violation> {
    let mut out = Vec::new();
    for (i, a) in m.apps.iter().enumerate() {
        // (P5-SKLIB-1, D-448) The `library` block is still parsed (contract 1 is additive) but a skill
        // library is now an https git URL read by the API: nothing uses the block any more.
        if a.library.is_some() {
            out.push(Violation::new(
                "library_ignored",
                format!("/apps/{i}/library"),
                "the `library` block is ignored: skill libraries take a git URL (D-448); remove it",
            ));
        }
        let Some(tools) = &a.tools else { continue };
        for (gname, g) in [("read", &tools.read), ("write", &tools.write)] {
            let Some(g) = g else { continue };
            for (j, it) in g.items.iter().enumerate() {
                if it
                    .description
                    .as_deref()
                    .is_none_or(|d| d.trim().is_empty())
                {
                    out.push(Violation::new(
                        "tool_description_missing",
                        format!("/apps/{i}/tools/{gname}/items/{j}/description"),
                        format!("tool `{}` has no description", it.id),
                    ));
                }
            }
        }
    }
    out
}

fn hook_key(h: Hook) -> &'static str {
    match h {
        Hook::ConnectAuthorize => "connect.authorize",
        Hook::ConnectExchange => "connect.exchange",
        Hook::TokenMint => "token.mint",
        Hook::ApprovalSummarize => "approval.summarize",
    }
}

fn check_oauth_url(
    out: &mut Vec<Violation>,
    base: &str,
    key: &str,
    url: &UrlOrTemplate,
    instance_bound: bool,
    fields: &[crate::manifest::ClientField],
) {
    match url {
        // (FIX-233, C-1159) A client field as a whole path segment of a fixed https URL.
        UrlOrTemplate::Url(u)
            if crate::manifest::has_client_refs(u) && !u.contains(INSTANCE_HOST) =>
        {
            for msg in crate::manifest::check_client_url(u, fields) {
                out.push(Violation::new(
                    "oauth_url_client_field_invalid",
                    base,
                    format!("{key}: {msg}"),
                ));
            }
        }
        UrlOrTemplate::Url(u) if u.contains(INSTANCE_HOST) => {
            if !instance_bound
                || !instance_url_ok(u)
                || u.replacen(INSTANCE_HOST, "", 1).contains(['{', '}'])
            {
                out.push(Violation::new(
                    "instance_placeholder_misuse",
                    base,
                    format!(
                        "`{{instance}}` in {key} must be the whole https host, in a client used by an app that declares `instances`"
                    ),
                ));
            }
        }
        UrlOrTemplate::Url(u) => {
            if u.contains('{') || u.contains('}') {
                out.push(Violation::new(
                    if key == "token_url" {
                        "token_url_template_no_zone"
                    } else {
                        "authorize_url_template_no_zone"
                    },
                    base,
                    format!("templated {key} needs the {{template, zone}} form"),
                ));
            } else if !u.starts_with("https://") {
                out.push(Violation::new(
                    if key == "token_url" {
                        "token_url_not_https"
                    } else {
                        "authorize_url_not_https"
                    },
                    base,
                    format!("{key} must be https"),
                ));
            }
        }
        UrlOrTemplate::Templated(z) => {
            if !z.template.as_str().starts_with("https://") {
                out.push(Violation::new(
                    if key == "token_url" {
                        "token_url_not_https"
                    } else {
                        "authorize_url_not_https"
                    },
                    base,
                    format!("{key} must be https"),
                ));
            }
            if !zone_ok(&z.zone) {
                out.push(Violation::new(
                    "bad_zone",
                    format!("{base}/zone"),
                    "invalid zone",
                ));
            }
            let d = Declared::default();
            for iss in z.template.check(Place::TokenUrl, &d) {
                out.push(Violation::new(iss.code, base, iss.message));
            }
        }
    }
}

fn app_rules(cx: &mut Ctx<'_>, clients: &BTreeSet<&str>, used: &mut BTreeSet<Hook>) {
    let app = cx.app;
    // instances (D-74)
    if let Some(ins) = &app.instances {
        if ins.label.trim().is_empty() {
            cx.v(
                "instances_label_empty",
                "/instances/label",
                "label is empty",
            );
        }
        if let Some(d) = &ins.default_host
            && !plain_dns_name(d)
        {
            cx.v(
                "instance_default_host_invalid",
                "/instances/default_host",
                "default_host must be a plain lower-case DNS name",
            );
        }
        // (FIX-134, D-243) Preset instances are static claims like `default_host`: plain DNS
        // names inside a registrable domain, distinct from it and from each other.
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        seen.extend(ins.default_host.as_deref());
        for (i, p) in ins.presets.iter().enumerate() {
            let at = format!("/instances/presets/{i}");
            if !plain_dns_name(&p.host) {
                cx.v(
                    "instance_preset_invalid",
                    &format!("{at}/host"),
                    "a preset host must be a plain lower-case DNS name",
                );
            } else if psl::domain(p.host.as_bytes()).is_none() {
                cx.v(
                    "instance_preset_not_registrable",
                    &format!("{at}/host"),
                    "a preset host must lie inside a registrable domain, not be a public suffix",
                );
            }
            if !seen.insert(p.host.as_str()) {
                cx.v(
                    "instance_preset_duplicate",
                    &format!("{at}/host"),
                    "a preset host repeats default_host or another preset",
                );
            }
            if p.label.trim().is_empty() {
                cx.v(
                    "instance_preset_label_empty",
                    &format!("{at}/label"),
                    "a preset needs a label",
                );
            }
        }
        if let Some(p) = &ins.probe
            && (!p.path.starts_with('/')
                || p.path.contains(['{', '}', '#'])
                || p.path.starts_with("//"))
        {
            cx.v(
                "instance_probe_invalid",
                "/instances/probe/path",
                "probe path must start with a single `/` and carry no placeholder",
            );
        }
        if !app.hosts.iter().any(|h| h.matcher.host == INSTANCE_HOST) {
            cx.v(
                "instances_without_instance_host",
                "/instances",
                "an app with `instances` needs a hosts[] entry for `{instance}`",
            );
        }
    }
    for (i, w) in app.about.web_hosts.iter().enumerate() {
        if w.contains(['{', '}']) {
            cx.v(
                "instance_placeholder_misuse",
                &format!("/about/web_hosts/{i}"),
                "web_hosts are plain hosts",
            );
        }
    }
    // hosts
    for (i, h) in app.hosts.iter().enumerate() {
        host_rule(cx, h, &format!("/hosts/{i}"));
    }
    // connect
    for (i, c) in app.connect.iter().enumerate() {
        let p = format!("/connect/{i}");
        match c {
            Connect::Oauth2(o) => {
                if !clients.contains(o.client.as_str()) {
                    cx.v(
                        "unknown_oauth_client",
                        &format!("{p}/client"),
                        format!("no oauth client `{}`", o.client),
                    );
                }
                label_fields(cx, &o.fields, &p, false);
                for (j, f) in o.fields.iter().enumerate() {
                    if f.store == Store::Credentials || f.kind == FieldType::JsonFile {
                        cx.v(
                            "oauth_field_store",
                            &format!("{p}/fields/{j}"),
                            "oauth2 fields may only use `store: metadata | tenant_host` (credentials come from the token response)",
                        );
                    }
                }
                if let Some(pr) = &o.probe {
                    probe(cx, pr, &format!("{p}/probe"), &[], false);
                }
                for (k, _) in o.token_response.iter().filter(|(k, _)| {
                    !["expires_in", "scope"].contains(&k.as_str())
                        && !app.credentials.iter().any(|c| &c.name == *k)
                }) {
                    cx.v(
                        "undeclared_credential",
                        &format!("{p}/token_response/{k}"),
                        format!("credential `{k}` is not declared"),
                    );
                }
            }
            Connect::Fields(f) => {
                label_fields(cx, &f.fields, &p, true);
                if let Some(pr) = &f.probe {
                    let names: Vec<&str> = f
                        .fields
                        .iter()
                        .map(|x: &FormField| x.name.as_str())
                        .collect();
                    probe(cx, pr, &format!("{p}/probe"), &names, true);
                }
            }
            Connect::Hook(h) => {
                label_fields(cx, &h.fields, &p, false);
                used.insert(Hook::ConnectExchange);
                if h.authorize {
                    used.insert(Hook::ConnectAuthorize);
                }
            }
        }
    }
    // token: the app's, then each connect method's own (FIX-123, D-214)
    let method_tokens = app
        .connect
        .iter()
        .enumerate()
        .filter_map(|(i, c)| c.token().map(|t| (format!("/connect/{i}/token"), t)));
    for (tp, t) in app
        .token
        .iter()
        .map(|t| ("/token".to_owned(), t))
        .chain(method_tokens)
    {
        if let Some(c) = &t.client
            && !clients.contains(c.as_str())
        {
            cx.v(
                "unknown_oauth_client",
                &format!("{tp}/client"),
                format!("no oauth client `{c}`"),
            );
        }
        if t.kind == TokenKind::Hook {
            used.insert(Hook::TokenMint);
        }
        for (k, v) in &t.extra_params {
            cx.tmpl(
                v,
                Place::TokenParams,
                &format!("{tp}/extra_params/{k}"),
                &[],
            );
        }
    }
    method_rules(cx);
    // tools
    if let Some(t) = &app.tools {
        let mut ids = BTreeSet::new();
        for (gname, g) in [("read", &t.read), ("write", &t.write)] {
            let Some(g) = g else { continue };
            if let Some(w) = &g.wildcard
                && !ids.insert(w.id.as_str())
            {
                cx.v(
                    "duplicate_tool_id",
                    &format!("/tools/{gname}/wildcard/id"),
                    format!("duplicate tool id `{}`", w.id),
                );
            }
            for (j, it) in g.items.iter().enumerate() {
                let p = format!("/tools/{gname}/items/{j}");
                if !ids.insert(it.id.as_str()) {
                    cx.v(
                        "duplicate_tool_id",
                        &format!("{p}/id"),
                        format!("duplicate tool id `{}`", it.id),
                    );
                }
                if !host_braces_ok(&it.host)
                    || (it.host == INSTANCE_HOST && app.instances.is_none())
                {
                    cx.v(
                        "instance_placeholder_misuse",
                        &format!("{p}/host"),
                        "`{instance}` is only valid as a whole host in an app that declares `instances`",
                    );
                }
                if it.host == CONNECTION_HOST {
                    // (P5-CALDAV) any origin the connection pinned; valid only with `own_server`.
                    if app.own_server.is_none() {
                        cx.v(
                            "connection_placeholder_misuse",
                            &format!("{p}/host"),
                            "`{connection}` is only valid in an app that declares `own_server`",
                        );
                    }
                } else {
                    match HostPattern::parse(&it.host) {
                        Err(e) => cx.v("host_pattern_invalid", &format!("{p}/host"), e.to_string()),
                        Ok(hp) => {
                            // (P2-DBL-2) The tools of a database app are matched on the synthetic
                            // host of the database lane (docs/06), which no host entry can claim.
                            let covered = (app.database.is_some() && hp.as_str() == DATABASE_TOOL_HOST)
                            // (P5-ICS) ... and the tools of a secret-link app on the link lane's.
                            || (app.secret_link.is_some() && hp.as_str() == SECRET_LINK_TOOL_HOST)
                            || app.hosts.iter().any(|h| {
                                HostPattern::parse(&h.matcher.host).is_ok_and(|c| {
                                    c.as_str() == hp.as_str()
                                        || (!hp.as_str().contains('*')
                                            && c.matches(hp.as_str(), 443))
                                })
                            });
                            if !covered {
                                cx.v(
                                    "tool_host_uncovered",
                                    &format!("{p}/host"),
                                    format!("host `{}` is not covered by hosts[].match", it.host),
                                );
                            }
                        }
                    }
                }
                for (n, r) in it.routes.iter().enumerate() {
                    if let Some(h) = &r.host {
                        cx.route_host_rules(h, &format!("{p}/routes/{n}/host"));
                    }
                }
                if it.path.contains(['{', '}']) {
                    cx.v(
                        "instance_placeholder_misuse",
                        &format!("{p}/path"),
                        "`{instance}` never appears in a path",
                    );
                }
                if aurora_policy::PathPattern::parse(&it.path).is_err() {
                    cx.v(
                        "tool_path_invalid",
                        &format!("{p}/path"),
                        "invalid path pattern",
                    );
                }
                let ascending = it.number_segments.windows(2).all(|w| w[0] < w[1]);
                if !ascending
                    || aurora_policy::PathPattern::parse(&it.path)
                        .is_ok_and(|x| !x.with_numbers(&it.number_segments).is_valid())
                {
                    cx.v(
                        "tool_path_invalid",
                        &format!("{p}/number_segments"),
                        "lists, in ascending order, `*` segments of `path`, counted from 1",
                    );
                }
                if it
                    .except_path
                    .as_deref()
                    .is_some_and(|x| aurora_policy::PathPattern::parse(x).is_err())
                {
                    cx.v(
                        "tool_path_invalid",
                        &format!("{p}/except_path"),
                        "invalid path pattern",
                    );
                }
            }
        }
    }
    // approvals
    let injected: BTreeSet<String> = app
        .hosts
        .iter()
        .flat_map(|h| h.inject.iter())
        .chain(app.own_server.iter().flat_map(|o| o.inject.iter()))
        .filter_map(|i| match i {
            Inject::Header { name, .. } | Inject::RemoveHeader(name) => {
                Some(name.to_ascii_lowercase())
            }
            Inject::Bearer(_) | Inject::Basic { .. } => Some("authorization".to_owned()),
            _ => None,
        })
        .collect();
    for (k, a) in &app.approvals {
        let p = format!("/approvals/{k}");
        if a.title.chars().count() > SUMMARY_TITLE_MAX {
            cx.v(
                "summary_title_too_long",
                &format!("{p}/title"),
                "title too long",
            );
        }
        // One slot of the card stays free for the Warning row it may put first.
        if a.fields.len() >= SUMMARY_FIELDS_MAX as usize {
            cx.v(
                "summary_too_many_fields",
                &format!("{p}/fields"),
                "too many summary fields",
            );
        }
        for (j, f) in a.fields.iter().enumerate() {
            if let Source::Header { name } = &f.source {
                let n = name.to_ascii_lowercase();
                if FORBIDDEN_HEADERS.contains(&n.as_str())
                    || n.starts_with("proxy-")
                    || injected.contains(&n)
                {
                    cx.v(
                        "approval_header_forbidden",
                        &format!("{p}/fields/{j}/name"),
                        format!("header `{name}` may not be shown"),
                    );
                }
            }
        }
        members_rules(a, &p, cx);
        lookup_rules(a, &p, &injected, cx);
        if let Some(w) = &a.file_warnings {
            file_warning_rules(a, w, &p, cx);
        }
        if let Some(l) = &a.link {
            cx.tmpl(l, Place::Link, &format!("{p}/link"), &[]);
            let raw = l.as_str();
            if !raw.starts_with("https://") {
                cx.v(
                    "link_not_https",
                    &format!("{p}/link"),
                    "approval link must be https",
                );
            } else if let Some(h) = url_host(raw).filter(|h| !h.contains('{'))
                && !cx.host_declared(h)
            {
                cx.v(
                    "link_host_undeclared",
                    &format!("{p}/link"),
                    format!("link host `{h}` is not declared"),
                );
            }
        }
        if a.summarize.is_some() {
            used.insert(Hook::ApprovalSummarize);
        }
    }
    condition_rules(app, cx);
    // agent
    if let Some(ag) = &app.agent {
        // (P5-GUIDE-1) the guide keys; the base path is the app's, without the `/agent` part.
        let base = cx.base.clone();
        agent_rules::manifest_rules(ag, &base, &mut cx.out);
        if ag.instructions.chars().count() > AGENT_SNIPPET_MAX {
            cx.v(
                "agent_instructions_too_long",
                "/agent/instructions",
                "instructions too long",
            );
        }
        for (i, e) in ag.env.iter().enumerate() {
            if env_name_reserved(&e.name) {
                cx.v(
                    "env_name_reserved",
                    &format!("/agent/env/{i}/name"),
                    format!("`{}` is reserved", e.name),
                );
            } else if !env_name_valid(&e.name) {
                cx.v(
                    "env_name_invalid",
                    &format!("/agent/env/{i}/name"),
                    format!("`{}` is not a valid name", e.name),
                );
            }
        }
        for (i, s) in ag.stubs.iter().enumerate() {
            if !stub_path_ok(&s.path) {
                cx.v(
                    "stub_path_invalid",
                    &format!("/agent/stubs/{i}/path"),
                    "stub path must be relative, normalized and inside home",
                );
            }
        }
    }
    if let Some(d) = &app.database
        && d.engine != "postgres"
    {
        cx.v(
            "database_engine",
            "/database/engine",
            "only postgres is supported",
        );
    }
    if let Some(l) = &app.ldap {
        ldap_rules(app, l, cx);
    }
    if let Some(s) = &app.secret_link {
        secret_link_rules(app, s, cx);
    }
    if let Some(o) = &app.own_server {
        own_server_rules(app, o, cx);
    }
    // No host entry can claim the link lane's synthetic hosts, section or not.
    for (i, h) in app.hosts.iter().enumerate() {
        if h.matcher
            .host
            .to_ascii_lowercase()
            .ends_with(SECRET_LINK_HOST_SUFFIX)
        {
            cx.v(
                "secret_link_host_reserved",
                &format!("/hosts/{i}/match/host"),
                "`*.link.aurora.internal` is the secret-link lane's host; no host entry may claim it",
            );
        }
    }
}

/// (P5-CALDAV, D-275, C-845, SEC-109) The shape of an own-server app (`docs/09 §3.4 own_server`):
/// the server is the connection's, so the package declares no host; the credential is injected by
/// the section's stages only (`basic`, `bearer`, `header`) and every tool is addressed to the
/// connection's pinned origins (`{connection}`).
fn own_server_rules(app: &App, o: &OwnServer, cx: &mut Ctx<'_>) {
    if !app.hosts.is_empty()
        || app.instances.is_some()
        || app.database.is_some()
        || app.ldap.is_some()
        || app.secret_link.is_some()
        || app.token.is_some()
    {
        cx.v(
            "own_server_exclusive",
            "/own_server",
            "an own-server app declares no hosts[] and is not also instance-bound, a database, LDAP, secret-link or token app",
        );
    }
    for (name, field) in [("url_field", &o.url_field), ("hosts_field", &o.hosts_field)] {
        if !app.metadata.iter().any(|m| &m.name == field) {
            cx.v(
                "own_server_field",
                &format!("/own_server/{name}"),
                format!("`{field}` is not a declared metadata field"),
            );
        }
    }
    if o.inject.is_empty() {
        cx.v(
            "own_server_inject",
            "/own_server/inject",
            "at least one inject stage is required",
        );
    }
    for (i, inj) in o.inject.iter().enumerate() {
        let ip = format!("/own_server/inject/{i}");
        let ts: Vec<&Template> = match inj {
            Inject::Bearer(t) => vec![t],
            Inject::Basic { user, password } => vec![user, password],
            Inject::Header { name, value } => {
                if FORBIDDEN_HEADERS.contains(&name.to_ascii_lowercase().as_str())
                    && !name.eq_ignore_ascii_case("authorization")
                {
                    cx.v("own_server_inject", &ip, "this header may not be injected");
                }
                vec![value]
            }
            _ => {
                cx.v(
                    "own_server_inject",
                    &ip,
                    "an own-server app injects only `basic`, `bearer` or `header`",
                );
                vec![]
            }
        };
        for t in ts {
            cx.tmpl(t, Place::Inject, &ip, &[]);
        }
    }
    if let Some(t) = &app.tools {
        for (gname, g) in [("read", &t.read), ("write", &t.write)] {
            let Some(g) = g else { continue };
            for (j, it) in g.items.iter().enumerate() {
                if it.host != CONNECTION_HOST {
                    cx.v(
                        "own_server_tool",
                        &format!("/tools/{gname}/items/{j}/host"),
                        "an own-server tool's host is `{connection}`",
                    );
                }
            }
        }
    }
}

/// (P5-ICS, D-273, C-843) The shape of a secret-link app (`docs/09 §3.4 secret_link`): the URL is
/// a declared secret credential, the app claims no host, and every tool is a `GET` of `/` on the
/// lane's synthetic host (the gateway, not the agent, decides what is fetched).
fn secret_link_rules(app: &App, s: &SecretLink, cx: &mut Ctx<'_>) {
    match app.credentials.iter().find(|c| c.name == s.credential) {
        Some(c) if c.secret && !c.optional => {}
        _ => cx.v(
            "secret_link_credential",
            "/secret_link/credential",
            "the credential must be declared with `secret: true` and not be optional",
        ),
    }
    let send = s.mode() == SecretLinkMode::Send;
    if send {
        send_mode_rules(app, s, cx);
    } else if s.presets.is_some() {
        cx.v(
            "secret_link_presets_mode",
            "/secret_link/presets",
            "presets belong to `mode: send`",
        );
    }
    if let Some(p) = &s.expect_prefix
        && !send
        && (p.is_empty()
            || p.chars().count() > SECRET_LINK_PREFIX_MAX
            || p.chars().any(char::is_control))
    {
        cx.v(
            "secret_link_prefix",
            "/secret_link/expect_prefix",
            format!(
                "expect_prefix is 1..{SECRET_LINK_PREFIX_MAX} characters without control characters"
            ),
        );
    }
    if !app.hosts.is_empty() {
        cx.v(
            "secret_link_hosts",
            "/hosts",
            "a secret-link app declares no hosts[]: the person's URL is the destination",
        );
    }
    if app.database.is_some()
        || app.ldap.is_some()
        || app.instances.is_some()
        || app.token.is_some()
    {
        cx.v(
            "secret_link_exclusive",
            "/secret_link",
            "a secret-link app is not also a database, LDAP, instance-bound or token app",
        );
    }
    if send {
        return;
    }
    if let Some(t) = &app.tools {
        for (gname, g) in [("read", &t.read), ("write", &t.write)] {
            let Some(g) = g else { continue };
            if g.wildcard.is_some() {
                cx.v(
                    "secret_link_tool",
                    &format!("/tools/{gname}/wildcard"),
                    "a secret-link app has no wildcard tool",
                );
            }
            for (j, it) in g.items.iter().enumerate() {
                let p = format!("/tools/{gname}/items/{j}");
                let get_only = !it.methods.is_empty() && it.methods.iter().all(|m| m == "GET");
                if !get_only || gname == "write" {
                    cx.v(
                        "secret_link_tool",
                        &format!("{p}/methods"),
                        "a secret-link tool is a read tool and its only method is GET",
                    );
                }
                if !it.host.eq_ignore_ascii_case(SECRET_LINK_TOOL_HOST) || it.path != "/" {
                    cx.v(
                        "secret_link_tool",
                        &format!("{p}/host"),
                        "a secret-link tool is `GET` of `/` on `*.link.aurora.internal`",
                    );
                }
            }
        }
    }
}
/// (P5-WEBHOOK-1, D-320, C-909) The extra shape of a send-mode secret-link app (an outgoing
/// webhook): the URL is its only declared credential (the core adds the secret values and the
/// signing secret to the sealed credential), no read at connect, exactly one `write` tool that posts
/// to `*.link.aurora.internal` `/`, and well-formed preset names.
fn send_mode_rules(app: &App, s: &SecretLink, cx: &mut Ctx<'_>) {
    if s.expect_prefix.is_some() {
        cx.v(
            "secret_link_send_expect_prefix",
            "/secret_link/expect_prefix",
            "a send-mode secret link reads nothing at connect: no expect_prefix",
        );
    }
    if app.credentials.iter().any(|c| c.name != s.credential) {
        cx.v(
            "secret_link_mode",
            "/credentials",
            "a send-mode secret-link app declares only the URL credential",
        );
    }
    let tool_msg = "a send-mode secret link has exactly one tool: a `write` tool with methods POST or PUT on `*.link.aurora.internal` `/`";
    let mut total = 0;
    if let Some(t) = &app.tools {
        for (gname, g) in [("read", &t.read), ("write", &t.write)] {
            let Some(g) = g else { continue };
            total += g.items.len() + usize::from(g.wildcard.is_some());
            if g.wildcard.is_some() {
                cx.v(
                    "secret_link_send_tool",
                    &format!("/tools/{gname}/wildcard"),
                    tool_msg,
                );
            }
            for (j, it) in g.items.iter().enumerate() {
                let p = format!("/tools/{gname}/items/{j}");
                if gname != "write" {
                    cx.v("secret_link_send_tool", &p, tool_msg);
                }
                if it.methods.is_empty()
                    || !it
                        .methods
                        .iter()
                        .all(|m| m.eq_ignore_ascii_case("POST") || m.eq_ignore_ascii_case("PUT"))
                {
                    cx.v("secret_link_send_tool", &format!("{p}/methods"), tool_msg);
                }
                if !it.host.eq_ignore_ascii_case(SECRET_LINK_TOOL_HOST) || it.path != "/" {
                    cx.v("secret_link_send_tool", &format!("{p}/host"), tool_msg);
                }
            }
        }
    }
    if total != 1 {
        cx.v("secret_link_send_tool", "/tools", tool_msg);
    }
    if let Some(files) = &s.presets {
        if files.len() > SECRET_LINK_PRESETS_MAX {
            cx.v(
                "webhook_preset_invalid",
                "/secret_link/presets",
                format!("at most {SECRET_LINK_PRESETS_MAX} presets"),
            );
        }
        let mut seen = BTreeSet::new();
        for (i, f) in files.iter().enumerate() {
            if !preset_file_ok(f) || !seen.insert(f.as_str()) {
                cx.v(
                    "webhook_preset_invalid",
                    &format!("/secret_link/presets/{i}"),
                    "a preset is a unique file name like `first-preset.json` (lowercase letters, digits, `-`)",
                );
            }
        }
    }
}

/// The most rows an entry's fields put on a card: a field of a `find` lookup stands once for
/// each value it may look for.
fn declared_rows(a: &crate::manifest::Approval) -> usize {
    let repeated = a
        .fields
        .iter()
        .filter(|f| {
            matches!(&f.source, Source::Lookup { lookup, .. }
                if a.lookups.get(lookup).is_some_and(|l| l.find.is_some()))
        })
        .count();
    a.fields.len() + repeated * (aurora_core::limits::CARD_FIND_VALUES_MAX - 1)
}

/// (FIX-342, `docs/09 §3.4 approvals`) A card's file warnings: places that name files, kinds
/// with a sentence and usable patterns, and a row left for each kind beside the fields and
/// the card's other warnings (the address's, the body's or form's, the hidden characters' and
/// the unverified values').
fn file_warning_rules(
    a: &crate::manifest::Approval,
    w: &crate::manifest::FileWarnings,
    p: &str,
    cx: &mut Ctx<'_>,
) {
    use crate::manifest::{FILE_WARNING_SAY_MAX, FilePath, valid_file_pattern};
    const CODE: &str = "card_file_warning_invalid";
    let p = format!("{p}/file_warnings");
    let readable = |at: &FilePath| match at {
        FilePath::Json(pointer) => pointer.starts_with('/'),
        FilePath::Segment(n) | FilePath::SegmentsFrom(n) => *n > 0,
        FilePath::LookedUp { lookup, take } => a
            .lookups
            .get(lookup)
            .is_some_and(|l| l.take.contains_key(take)),
    };
    if w.files.is_empty() || !w.files.iter().all(readable) {
        cx.v(
            CODE,
            &format!("{p}/files"),
            "`files` names at least one place: a body pointer, a path segment from 1, or a take of a lookup",
        );
    }
    let mut kinds = BTreeSet::new();
    for (i, m) in w.marked.iter().enumerate() {
        let say = m.say.trim();
        if !kinds.insert(m.kind.as_str())
            || m.kind.is_empty()
            || say.is_empty()
            || say.chars().count() > FILE_WARNING_SAY_MAX
            || m.say.chars().any(char::is_control)
            || m.paths.is_empty()
            || !m.paths.iter().all(|x| valid_file_pattern(x))
        {
            cx.v(
                CODE,
                &format!("{p}/marked/{i}"),
                "a kind of file has its own `kind`, a one-line `say` of at most 120 characters, and paths from the repository's root (a file or `folder/**`)",
            );
        }
    }
    if w.marked.is_empty() || declared_rows(a) + 4 + w.marked.len() > SUMMARY_FIELDS_MAX as usize {
        cx.v(
            CODE,
            &format!("{p}/marked"),
            "`marked` names at least one kind, and the card keeps a row for each beside its fields and warnings",
        );
    }
}

/// (P6-CARD-1, `docs/09 §3.4 approvals`) The lookups of one approval entry and the fields that
/// read them. A lookup is a read the gateway makes with the held request's own connection, so the
/// linter keeps it to: one `GET` path of the same host built from values that match an anchored,
/// bounded character class, at most [`CARD_LOOKUPS_MAX`] of them, each used by a field.
/// (FIX-374) The `members` decoder: the only step of a `whole` body field, reading an object at
/// a plain pointer, and leaving off only members that another row of the same card shows
/// (`card_except_unshown`), so a card never shows less than the request sends.
fn members_rules(a: &crate::manifest::Approval, p: &str, cx: &mut Ctx<'_>) {
    /// The pointer segment of a member name.
    fn segment(name: &str) -> String {
        name.replace('~', "~0").replace('/', "~1")
    }
    for (j, f) in a.fields.iter().enumerate() {
        let Source::Body { steps } = &f.source else {
            continue;
        };
        if !steps.iter().any(|s| matches!(s, Decoder::Members(_))) {
            continue;
        }
        let fp = format!("{p}/fields/{j}");
        let [Decoder::Members(m)] = steps.as_slice() else {
            cx.v(
                "card_members_invalid",
                &format!("{fp}/steps"),
                "`members` is the only step of its field",
            );
            continue;
        };
        if !f.whole {
            cx.v(
                "card_members_invalid",
                &format!("{fp}/whole"),
                "a field that reads `members` is `whole: true`, so a list that does not fit the card refuses the request",
            );
        }
        let plain_name = |n: &String| {
            !n.is_empty() && n.chars().count() <= 128 && !n.chars().any(char::is_control)
        };
        if !m.at.starts_with('/') || m.at.contains('*') {
            cx.v(
                "card_members_invalid",
                &format!("{fp}/steps/0/members/at"),
                "`at` is a JSON pointer to an object, with no `*`",
            );
        }
        let distinct = m
            .except
            .iter()
            .enumerate()
            .all(|(i, n)| !m.except[..i].contains(n));
        if m.except.is_empty()
            || m.except.len() > 16
            || !m.except.iter().all(plain_name)
            || !distinct
        {
            cx.v(
                "card_members_invalid",
                &format!("{fp}/steps/0/members/except"),
                "`except` holds 1 to 16 different plain member names (one line, at most 128 characters)",
            );
            continue;
        }
        // Each name left off has a row of its own on this card: a `json` or `json_text` row that
        // reads exactly that member (a row that reads only a part of it leaves the rest unshown),
        // on every request this field is on (no `at`, or the same `at`).
        for name in &m.except {
            let own = format!("{}/{}", m.at, segment(name));
            let shown = a.fields.iter().any(|r| match &r.source {
                Source::Body { steps } => match steps.as_slice() {
                    [Decoder::Json(q) | Decoder::JsonText(q)] => {
                        *q == own && (r.at.is_none() || r.at == f.at)
                    }
                    _ => false,
                },
                _ => false,
            });
            if !shown {
                cx.v(
                    "card_except_unshown",
                    &format!("{fp}/steps/0/members/except"),
                    format!(
                        "`{name}` is left off Other fields, but no `json` row of this card reads exactly `{own}`"
                    ),
                );
            }
        }
    }
}

fn lookup_rules(
    a: &crate::manifest::Approval,
    p: &str,
    injected: &BTreeSet<String>,
    cx: &mut Ctx<'_>,
) {
    use crate::manifest::lookup::{
        GetError, HINT_PREFIX, VarPattern, parse_get, valid_find_take, valid_name,
        valid_take_pointer,
    };
    use aurora_core::limits::{
        CARD_HINT_DESCRIPTION_MAX, CARD_HINTS_MAX, CARD_LOOKUP_TAKES_MAX, CARD_LOOKUP_VARS_MAX,
        CARD_LOOKUPS_MAX,
    };
    // (P6-CARD-3) Context hints: declared, bounded, described, and used by a lookup.
    if a.hints.len() > CARD_HINTS_MAX {
        cx.v(
            "lookup_hint_invalid",
            &format!("{p}/hints"),
            format!("at most {CARD_HINTS_MAX} hints per entry"),
        );
    }
    for (name, h) in &a.hints {
        let hp = format!("{p}/hints/{name}");
        let said = h.description.trim();
        if !valid_name(name)
            || said.is_empty()
            || said.chars().count() > CARD_HINT_DESCRIPTION_MAX
            || h.description.chars().any(char::is_control)
        {
            cx.v(
                "lookup_hint_invalid",
                &hp,
                "a hint has a name `[a-z][a-z0-9_]{0,31}` and a one-line description of at most 120 characters",
            );
        }
        if VarPattern::parse(&h.pattern).is_none() {
            cx.v(
                "lookup_var_pattern_invalid",
                &format!("{hp}/pattern"),
                "a pattern is `^[class]{min,max}$` over letters, digits, `_` and `-`, at most 128 long",
            );
        }
        let place = format!("{{{HINT_PREFIX}{name}}}");
        if !a.lookups.values().any(|l| l.get.contains(&place)) {
            cx.v(
                "lookup_hint_unused",
                &hp,
                format!("no lookup's `get` uses `{place}`"),
            );
        }
    }
    // (P6-CARD-3) One list lookup per card, and room for a row per value it may look for.
    let finds: BTreeSet<&str> = a
        .lookups
        .iter()
        .filter(|(_, l)| l.find.is_some())
        .map(|(n, _)| n.as_str())
        .collect();
    if finds.len() > 1 {
        cx.v(
            "lookup_find_invalid",
            &format!("{p}/lookups"),
            "at most one lookup of an entry has `find`",
        );
    }
    let rows = declared_rows(a);
    let mut used: BTreeSet<(&str, &str)> = BTreeSet::new();
    for (j, f) in a.fields.iter().enumerate() {
        if let Some(h) = &f.heading {
            // (P6-CARD-4) A heading stands above a looked-up text, over takes of its lookup.
            let known = match &f.source {
                Source::Lookup { lookup, .. } => a.lookups.get(lookup),
                _ => None,
            };
            let takes_known = known.is_some_and(|l| {
                crate::manifest::lookup::parse_heading(h).is_some_and(|parts| {
                    parts.iter().all(|p| match p {
                        crate::manifest::lookup::HeadingPart::Take(t) => l.take.contains_key(t),
                        crate::manifest::lookup::HeadingPart::Words(_) => true,
                    })
                })
            });
            if !takes_known {
                cx.v(
                    "lookup_heading_invalid",
                    &format!("{p}/fields/{j}/heading"),
                    "`heading` belongs to a looked-up field: one line of at most 120 characters in which `{name}` names a take of that lookup",
                );
            }
        }
        // (FIX-331) A looked-up text is shown whole through `quoted`, not through this.
        if f.whole && matches!(f.source, Source::Lookup { .. }) {
            cx.v(
                "card_whole_invalid",
                &format!("{p}/fields/{j}/whole"),
                "`whole` belongs to a value of the request; a looked-up text is shown whole through the lookup's `quoted`",
            );
        }
        let Source::Lookup { lookup, take } = &f.source else {
            continue;
        };
        used.insert((lookup.as_str(), take.as_str()));
        match a.lookups.get(lookup) {
            None => cx.v(
                "lookup_unknown",
                &format!("{p}/fields/{j}/lookup"),
                format!("`{lookup}` is not a lookup of this entry"),
            ),
            Some(l) if !l.take.contains_key(take) => cx.v(
                "lookup_take_unknown",
                &format!("{p}/fields/{j}/take"),
                format!("lookup `{lookup}` takes no `{take}`"),
            ),
            Some(_) => {}
        }
    }
    if a.lookups.is_empty() {
        if a.lookup_required {
            cx.v(
                "lookup_required_without_lookups",
                &format!("{p}/lookup_required"),
                "`lookup_required` needs at least one lookup",
            );
        }
        return;
    }
    // Room for every Warning row a card may put first, so the card's row cap never drops a
    // row unsaid: (P6-CARD-3 review) the address's, the form's, the body's, the lookups' and
    // the one for quoted text not shown whole.
    if rows > SUMMARY_FIELDS_MAX as usize - 5 {
        cx.v(
            "summary_too_many_fields",
            &format!("{p}/fields"),
            "a card with lookups has at most 28 rows (a field of a `find` lookup counts four times)",
        );
    }
    if a.lookups.len() > CARD_LOOKUPS_MAX {
        cx.v(
            "lookup_too_many",
            &format!("{p}/lookups"),
            format!("at most {CARD_LOOKUPS_MAX} lookups per entry"),
        );
    }
    // The hook's card replaces the template's: lookups would be declared and never shown.
    if a.summarize.is_some() {
        cx.v(
            "lookup_with_hook",
            &format!("{p}/lookups"),
            "an entry whose card is made by a hook cannot declare lookups",
        );
    }
    for (name, l) in &a.lookups {
        let lp = format!("{p}/lookups/{name}");
        if !valid_name(name) {
            cx.v(
                "lookup_name_invalid",
                &lp,
                "a lookup name is `[a-z][a-z0-9_]{0,31}`",
            );
        }
        if l.vars.len() > CARD_LOOKUP_VARS_MAX {
            cx.v(
                "lookup_too_many_vars",
                &format!("{lp}/vars"),
                format!("at most {CARD_LOOKUP_VARS_MAX} variables per lookup"),
            );
        }
        for (v, var) in &l.vars {
            let vp = format!("{lp}/vars/{v}");
            if !valid_name(v) {
                cx.v(
                    "lookup_name_invalid",
                    &vp,
                    "a variable name is `[a-z][a-z0-9_]{0,31}`",
                );
            }
            if VarPattern::parse(&var.pattern).is_none() {
                cx.v(
                    "lookup_var_pattern_invalid",
                    &format!("{vp}/pattern"),
                    "a pattern is `^[class]{min,max}$` over letters, digits, `_` and `-`, at most 128 long",
                );
            }
            match &var.source {
                Source::Lookup { .. } => cx.v(
                    "lookup_var_source",
                    &format!("{vp}/source"),
                    "a variable reads the request, not another lookup",
                ),
                Source::Method { .. }
                | Source::PathFrom { .. }
                | Source::Repository
                | Source::PushUpdates
                | Source::TailSegment { .. }
                | Source::Words { .. } => cx.v(
                    "lookup_var_source",
                    &format!("{vp}/source"),
                    "a variable reads a value of the request: its path, query, a header or its body",
                ),
                Source::Path { segment } if *segment == 0 => cx.v(
                    "lookup_var_source",
                    &format!("{vp}/segment"),
                    "path segments count from 1",
                ),
                Source::Header { name } => {
                    let n = name.to_ascii_lowercase();
                    if FORBIDDEN_HEADERS.contains(&n.as_str())
                        || n.starts_with("proxy-")
                        || n.starts_with("x-aurora-")
                        || injected.contains(&n)
                    {
                        cx.v(
                            "approval_header_forbidden",
                            &format!("{vp}/name"),
                            format!("header `{name}` may not be read"),
                        );
                    }
                }
                _ => {}
            }
        }
        let vars: Vec<&str> = l.vars.keys().map(String::as_str).collect();
        let hints: Vec<&str> = a.hints.keys().map(String::as_str).collect();
        if let Some(f) = &l.find {
            find_rules(f, &l.get, &lp, injected, cx);
        }
        for q in &l.quoted {
            if !l.take.contains_key(q) {
                cx.v(
                    "lookup_take_unknown",
                    &format!("{lp}/quoted"),
                    format!("`quoted` names `{q}`, which the lookup does not take"),
                );
            }
        }
        match parse_get(&l.get, &vars, &hints) {
            Ok(pieces) => {
                for v in &vars {
                    let appears = pieces
                        .iter()
                        .any(|x| matches!(x, crate::manifest::lookup::Piece::Var(n) if n == v));
                    if !appears {
                        cx.v(
                            "lookup_var_unused",
                            &format!("{lp}/vars/{v}"),
                            format!("variable `{v}` is not used by `get`"),
                        );
                    }
                }
            }
            Err(e) => {
                let (code, msg) = match e {
                    GetError::UnknownVar(n) => (
                        "lookup_get_unknown_var",
                        format!(
                            "`get` names `{{{n}}}`, which the lookup does not declare in `vars`"
                        ),
                    ),
                    GetError::TooLong => ("lookup_get_invalid", "`get` is too long".to_owned()),
                    GetError::NotAPath => (
                        "lookup_get_invalid",
                        "`get` is a path starting with a single `/`: never a host or a scheme"
                            .to_owned(),
                    ),
                    GetError::Placeholder => (
                        "lookup_get_invalid",
                        "`{` and `}` only as a whole `{name}` of a declared variable".to_owned(),
                    ),
                    GetError::Forbidden(w) => {
                        ("lookup_get_invalid", format!("`get` may not contain {w}"))
                    }
                };
                cx.v(code, &format!("{lp}/get"), msg);
            }
        }
        if l.take.is_empty() || l.take.len() > CARD_LOOKUP_TAKES_MAX {
            cx.v(
                "lookup_take_invalid",
                &format!("{lp}/take"),
                format!("a lookup takes between 1 and {CARD_LOOKUP_TAKES_MAX} values"),
            );
        }
        for (t, ptr) in &l.take {
            let pointed = match &l.find {
                Some(f) => valid_find_take(&f.each, ptr),
                None => valid_take_pointer(ptr),
            };
            if !valid_name(t) || !pointed {
                cx.v(
                    "lookup_take_invalid",
                    &format!("{lp}/take/{t}"),
                    "a take is `name: /json/pointer`; it has a `*` only in a `find` lookup, where it follows the steps of `each`",
                );
            }
            if !used.contains(&(name.as_str(), t.as_str())) {
                cx.v(
                    "lookup_take_unused",
                    &format!("{lp}/take/{t}"),
                    format!("no field shows `{t}` of lookup `{name}`: a read nobody shows is not declared"),
                );
            }
        }
    }
}

/// (FIX-380, C-1281) The conditions of an app: keyed by a write tool's id, with lookups of the
/// card grammar over variables of the request's path, and at most `CONDITION_REQUIRE_MAX`
/// comparisons of what they took, each with a refusal in words for the agent.
fn condition_rules(app: &App, cx: &mut Ctx<'_>) {
    use crate::manifest::lookup::{
        GetError, Piece, VarPattern, parse_get, valid_name, valid_take_pointer,
    };
    use aurora_core::limits::{
        CARD_LOOKUP_TAKES_MAX, CARD_LOOKUP_VARS_MAX, CARD_LOOKUPS_MAX, CONDITION_REFUSAL_MAX,
        CONDITION_REQUIRE_MAX,
    };
    if app.conditions.is_empty() {
        return;
    }
    let group = |g: &Option<crate::manifest::ToolGroup>| -> BTreeSet<String> {
        g.iter()
            .flat_map(|g| g.items.iter())
            .map(|t| t.id.clone())
            .collect()
    };
    let (reads, writes) = app
        .tools
        .as_ref()
        .map_or((BTreeSet::new(), BTreeSet::new()), |t| {
            (group(&t.read), group(&t.write))
        });
    for (tool, c) in &app.conditions {
        let p = format!("/conditions/{tool}");
        if reads.contains(tool) {
            cx.v(
                "condition_on_read_tool",
                &p,
                format!("`{tool}` is a read tool: a condition guards a write"),
            );
        } else if !writes.contains(tool) {
            cx.v(
                "condition_unknown_tool",
                &p,
                format!("`{tool}` is not a tool of this app"),
            );
        }
        if c.lookups.is_empty() || c.lookups.len() > CARD_LOOKUPS_MAX {
            cx.v(
                "condition_lookup_invalid",
                &format!("{p}/lookups"),
                format!("a condition has between 1 and {CARD_LOOKUPS_MAX} lookups"),
            );
        }
        let mut used: BTreeSet<(String, String)> = BTreeSet::new();
        if c.require.is_empty() || c.require.len() > CONDITION_REQUIRE_MAX {
            cx.v(
                "condition_require_invalid",
                &format!("{p}/require"),
                format!("a condition has between 1 and {CONDITION_REQUIRE_MAX} `require` entries"),
            );
        }
        for (j, r) in c.require.iter().enumerate() {
            let rp = format!("{p}/require/{j}");
            let said = r.refusal.trim();
            if said.is_empty()
                || r.refusal.chars().count() > CONDITION_REFUSAL_MAX
                || r.refusal.chars().any(char::is_control)
            {
                cx.v(
                    "condition_refusal_invalid",
                    &format!("{rp}/refusal"),
                    format!(
                        "`refusal` is one line of words for the agent, 1 to {CONDITION_REFUSAL_MAX} characters"
                    ),
                );
            }
            for (k, side) in r.equal.iter().enumerate() {
                let known = side.split_once('.').and_then(|(l, t)| {
                    c.lookups
                        .get(l)
                        .filter(|lk| lk.take.contains_key(t))
                        .map(|_| (l.to_owned(), t.to_owned()))
                });
                match known {
                    Some(x) => {
                        used.insert(x);
                    }
                    None => cx.v(
                        "condition_equal_unknown",
                        &format!("{rp}/equal/{k}"),
                        format!("`{side}` is not `<lookup>.<take>` of a lookup of this condition"),
                    ),
                }
            }
        }
        for (name, l) in &c.lookups {
            let lp = format!("{p}/lookups/{name}");
            if !valid_name(name) {
                cx.v(
                    "condition_lookup_invalid",
                    &lp,
                    "a lookup name is `[a-z][a-z0-9_]{0,31}`",
                );
            }
            if l.find.is_some() || !l.quoted.is_empty() || l.large_answer {
                cx.v(
                    "condition_lookup_invalid",
                    &lp,
                    "a condition's lookup reads one small answer: no `find`, `quoted` or `large_answer`",
                );
            }
            if l.vars.len() > CARD_LOOKUP_VARS_MAX {
                cx.v(
                    "condition_lookup_invalid",
                    &format!("{lp}/vars"),
                    format!("at most {CARD_LOOKUP_VARS_MAX} variables per lookup"),
                );
            }
            for (v, var) in &l.vars {
                let vp = format!("{lp}/vars/{v}");
                if !valid_name(v) {
                    cx.v(
                        "condition_lookup_invalid",
                        &vp,
                        "a variable name is `[a-z][a-z0-9_]{0,31}`",
                    );
                }
                if VarPattern::parse(&var.pattern).is_none() {
                    cx.v(
                        "condition_var_pattern_invalid",
                        &format!("{vp}/pattern"),
                        "a pattern is `^[class]{min,max}$` over letters, digits, `_` and `-`, at most 128 long",
                    );
                }
                // The address is what the request is judged by: a header, the query or a body
                // can be read two ways, so a condition's variables come from the path only.
                if !matches!(&var.source, Source::Path { segment } if *segment > 0) {
                    cx.v(
                        "condition_var_source",
                        &format!("{vp}/source"),
                        "a condition's variable reads a segment of the request's path (counted from 1)",
                    );
                }
            }
            let vars: Vec<&str> = l.vars.keys().map(String::as_str).collect();
            match parse_get(&l.get, &vars, &[]) {
                Ok(pieces) => {
                    for v in &vars {
                        if !pieces.iter().any(|x| matches!(x, Piece::Var(n) if n == v)) {
                            cx.v(
                                "condition_lookup_invalid",
                                &format!("{lp}/vars/{v}"),
                                format!("variable `{v}` is not used by `get`"),
                            );
                        }
                    }
                }
                Err(e) => {
                    let msg = match e {
                        GetError::UnknownVar(n) => {
                            format!("`get` names `{{{n}}}`, which the lookup does not declare")
                        }
                        GetError::TooLong => "`get` is too long".to_owned(),
                        GetError::NotAPath => {
                            "`get` is a path starting with a single `/`: never a host or a scheme"
                                .to_owned()
                        }
                        GetError::Placeholder => {
                            "`{` and `}` only as a whole `{name}` of a declared variable".to_owned()
                        }
                        GetError::Forbidden(w) => format!("`get` may not contain {w}"),
                    };
                    cx.v("condition_get_invalid", &format!("{lp}/get"), msg);
                }
            }
            if l.take.is_empty() || l.take.len() > CARD_LOOKUP_TAKES_MAX {
                cx.v(
                    "condition_take_invalid",
                    &format!("{lp}/take"),
                    format!("a lookup takes between 1 and {CARD_LOOKUP_TAKES_MAX} values"),
                );
            }
            for (t, ptr) in &l.take {
                if !valid_name(t) || !valid_take_pointer(ptr) {
                    cx.v(
                        "condition_take_invalid",
                        &format!("{lp}/take/{t}"),
                        "a take is `name: /json/pointer` with no `*`",
                    );
                }
                if !used.contains(&(name.clone(), t.clone())) {
                    cx.v(
                        "condition_take_unused",
                        &format!("{lp}/take/{t}"),
                        format!(
                            "no `require` compares `{name}.{t}`: a read nobody uses is not declared"
                        ),
                    );
                }
            }
        }
    }
}

/// (P6-CARD-3) A lookup's `find`: one list with `*` steps, one pointer compared with a value (or
/// the values of one list) of the held request that matches a bounded pattern, `require_true`
/// pointers, and paging whose two parameters the `get` does not set itself.
fn find_rules(
    f: &crate::manifest::Find,
    get: &str,
    lp: &str,
    injected: &BTreeSet<String>,
    cx: &mut Ctx<'_>,
) {
    use crate::manifest::lookup::{
        VarPattern, valid_each_pointer, valid_page_param, valid_take_pointer,
    };
    use aurora_core::limits::CARD_FIND_PAGE_SIZE_MAX;
    let fp = format!("{lp}/find");
    let mut bad = |at: &str, msg: &str| cx.v("lookup_find_invalid", &format!("{fp}{at}"), msg);
    if !valid_each_pointer(&f.each) {
        bad("/each", "`each` is a pointer that ends in `*`");
    }
    if !valid_take_pointer(&f.by) {
        bad("/by", "`by` is a pointer inside the element, with no `*`");
    }
    if f.require_true.len() > 4 || !f.require_true.iter().all(|p| valid_take_pointer(p)) {
        bad(
            "/require_true",
            "at most 4 pointers inside the element, with no `*`",
        );
    }
    let (a, b) = (&f.pages.param, &f.pages.size_param);
    if !valid_page_param(a) || !valid_page_param(b) || a == b {
        bad(
            "/pages",
            "`param` and `size_param` are two names of `a-z` and `_`",
        );
    }
    if f.pages.size == 0 || f.pages.size > CARD_FIND_PAGE_SIZE_MAX {
        bad("/pages/size", "a page holds between 1 and 100 elements");
    }
    let set = get.split_once('?').is_some_and(|(_, q)| {
        q.split('&')
            .filter_map(|kv| kv.split('=').next())
            .any(|k| k == a || k == b)
    });
    if set {
        bad("/pages", "`get` may not set the paging parameters itself");
    }
    if VarPattern::parse(&f.wanted.pattern).is_none() {
        cx.v(
            "lookup_var_pattern_invalid",
            &format!("{fp}/wanted/pattern"),
            "a pattern is `^[class]{min,max}$` over letters, digits, `_` and `-`, at most 128 long",
        );
    }
    let read = match &f.wanted.source {
        Source::Path { segment } => *segment > 0,
        Source::Query { .. } => true,
        // A list is one `json` step whose only `*` is its last.
        Source::Body { steps } => match steps.as_slice() {
            [Decoder::Json(p)] => {
                let all = p.split('/').filter(|s| *s == "*").count();
                all == 0 || (all == 1 && p.ends_with("/*"))
            }
            _ => false,
        },
        Source::Header { name } => {
            let n = name.to_ascii_lowercase();
            !(FORBIDDEN_HEADERS.contains(&n.as_str())
                || n.starts_with("proxy-")
                || n.starts_with("x-aurora-")
                || injected.contains(&n))
        }
        Source::Lookup { .. }
        | Source::Method { .. }
        | Source::PathFrom { .. }
        | Source::Repository
        | Source::PushUpdates
        | Source::TailSegment { .. }
        | Source::Words { .. } => false,
    };
    if !read {
        cx.v(
            "lookup_var_source",
            &format!("{fp}/wanted"),
            "`wanted` reads one value of the request, or the elements of one JSON list of its body",
        );
    }
}

/// (D-251) The shape of an LDAP app (`docs/09 §3 ldap`): a plain public server name, LDAPS, a
/// subtree, a bounded attribute allow-list, one synthetic host entry and nothing that carries a
/// credential — the lane binds anonymously and can only search.
fn ldap_rules(app: &App, l: &Ldap, cx: &mut Ctx<'_>) {
    let server = l.server.as_str();
    let plain_name = !server.is_empty()
        && server.len() <= 253
        && server.contains('.')
        && server
            .split('.')
            .all(|p| !p.is_empty() && p.len() <= 63 && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        // An IPv4 literal ends in a number; a registrable name's last label never does.
        && !server.rsplit('.').next().is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()));
    if !plain_name
        || server.ends_with(".internal")
        || server.ends_with(".local")
        || server.ends_with(".localhost")
    {
        cx.v(
            "ldap_server_invalid",
            "/ldap/server",
            "the server is an exact public DNS name (no IP literal, wildcard, port or internal name)",
        );
    }
    if l.port == 0 {
        cx.v("ldap_port_invalid", "/ldap/port", "the port is 1..65535");
    }
    if l.base_dn.trim().is_empty()
        || l.base_dn.len() > 256
        || l.base_dn.chars().any(char::is_control)
    {
        cx.v(
            "ldap_base_dn_invalid",
            "/ldap/base_dn",
            "the base DN is 1..256 characters without control characters",
        );
    }
    if l.attributes.is_empty() || l.attributes.len() > LDAP_MAX_ATTRIBUTES {
        cx.v(
            "ldap_attributes_invalid",
            "/ldap/attributes",
            format!("list 1..{LDAP_MAX_ATTRIBUTES} attributes"),
        );
    }
    for (i, a) in l.attributes.iter().enumerate() {
        let ok = a.len() <= 64
            && a.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && a.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !ok {
            cx.v(
                "ldap_attributes_invalid",
                &format!("/ldap/attributes/{i}"),
                "an attribute is a plain name (letters, digits, `-`); `*`, `+` and options are not allowed",
            );
        }
    }
    if l.max_entries == 0 || l.max_entries > LDAP_MAX_ENTRIES {
        cx.v(
            "ldap_max_entries_invalid",
            "/ldap/max_entries",
            format!("max_entries is 1..{LDAP_MAX_ENTRIES}"),
        );
    }
    let host = Ldap::host_of(&app.about.id);
    if app.database.is_some() {
        cx.v(
            "ldap_database_exclusive",
            "/ldap",
            "an app is either a database or an LDAP app",
        );
    }
    // Anonymous bind: no credential is declared, so none can be requested or injected.
    if !app.credentials.is_empty() {
        cx.v(
            "ldap_credentials_declared",
            "/credentials",
            "an LDAP app binds anonymously and declares no credentials",
        );
    }
    let own = |h: &HostRule| h.matcher.host.eq_ignore_ascii_case(&host);
    if app.hosts.iter().filter(|h| own(h)).count() != 1 {
        cx.v(
            "ldap_host_missing",
            "/hosts",
            format!("declare exactly one hosts[] entry for `{host}`"),
        );
    }
    for (i, h) in app.hosts.iter().enumerate() {
        if !own(h) {
            cx.v(
                "ldap_host_foreign",
                &format!("/hosts/{i}/match/host"),
                format!("an LDAP app claims only `{host}`"),
            );
        } else if !h.inject.is_empty() {
            cx.v(
                "ldap_host_inject",
                &format!("/hosts/{i}/inject"),
                "the LDAP host injects nothing",
            );
        }
    }
}

/// Every template of a host rule that can read a credential.
fn host_templates(h: &HostRule) -> Vec<&Template> {
    let mut out: Vec<&Template> = Vec::new();
    for i in &h.inject {
        match i {
            Inject::Bearer(t)
            | Inject::Header { value: t, .. }
            | Inject::Query { value: t, .. }
            | Inject::PathTemplate { value: t, .. }
            | Inject::PathRegex { replacement: t, .. } => out.push(t),
            Inject::Basic { user, password } => out.extend([user, password]),
            Inject::RemoveHeader(_) => {}
        }
    }
    if let Some(r) = &h.rewrite_host {
        out.push(&r.template);
    }
    if let Some(Finalize::AwsSigv4(a)) = &h.finalize {
        out.extend([&a.region, &a.access_key, &a.secret_key]);
        out.extend(a.session_token.iter());
    }
    if let Some(Transform::GitCommitTrailer(t)) = &h.transform {
        out.push(&t.trailer);
    }
    out
}

/// Connect-method rules (FIX-123, D-195, D-214, 09 §3.4 `connect[]`): unique ids, presentation
/// text, at most one `recommended`, `tools[].connect_methods` naming real methods, and (for an
/// app with several methods) every credential its host templates read, unless optional, is one
/// that each method produces.
fn method_rules(cx: &mut Ctx<'_>) {
    let app = cx.app;
    let mut ids = BTreeSet::new();
    let mut recommended = 0;
    for (i, c) in app.connect.iter().enumerate() {
        let p = format!("/connect/{i}");
        if !ids.insert(c.id()) {
            cx.v(
                "duplicate_connect_method",
                &format!("{p}/id"),
                format!("connect method id `{}` appears twice", c.id()),
            );
        }
        // (FIX-133, D-240) `aurora_*` form keys are Aurora's own channel to the hooks
        // (`aurora_access`): a package may not declare one, so a user can never supply it.
        for (j, f) in c.form_fields().iter().enumerate() {
            if f.name.starts_with("aurora_") {
                cx.v(
                    "field_name_reserved",
                    &format!("{p}/fields/{j}/name"),
                    format!(
                        "`{}` is reserved: field names may not start with `aurora_`",
                        f.name
                    ),
                );
            }
        }
        for (key, v, max) in [
            ("label", c.label(), METHOD_LABEL_MAX),
            ("description", c.description(), METHOD_DESCRIPTION_MAX),
        ] {
            if let Some(v) = v
                && (v.trim().is_empty()
                    || v.chars().count() > max
                    || v.chars().any(char::is_control))
            {
                cx.v(
                    "method_text_invalid",
                    &format!("{p}/{key}"),
                    format!("`{key}` must be 1 to {max} characters without control characters"),
                );
            }
        }
        permission_hint_rules(cx, c, &p);
        if c.recommended() {
            recommended += 1;
        }
    }
    about_text_rules(cx);
    if recommended > 1 {
        cx.v(
            "recommended_multiple",
            "/connect",
            "at most one connect method may be `recommended`",
        );
    }
    if let Some(t) = &app.tools {
        for (gname, g) in [("read", &t.read), ("write", &t.write)] {
            let Some(g) = g else { continue };
            for (j, it) in g.items.iter().enumerate() {
                for m in &it.connect_methods {
                    if !ids.contains(m.as_str()) {
                        cx.v(
                            "tool_method_unknown",
                            &format!("/tools/{gname}/items/{j}/connect_methods"),
                            format!("tool `{}` names unknown connect method `{m}`", it.id),
                        );
                    }
                }
                // (P5-TOOLASK, C-1042) A read tool cannot default to Ask.
                if it.approval.is_some() && gname != "write" {
                    cx.v(
                        "tool_approval_read",
                        &format!("/tools/{gname}/items/{j}/approval"),
                        format!(
                            "tool `{}` is in the read group: `approval: ask` is for write tools only",
                            it.id
                        ),
                    );
                }
                // (FIX-136, D-241) A tool's `scopes` are ids some connect method declares.
                for s in &it.scopes {
                    if !app
                        .connect
                        .iter()
                        .any(|c| c.declared_scopes().iter().any(|d| &d.scope == s))
                    {
                        cx.v(
                            "tool_scope_unknown",
                            &format!("/tools/{gname}/items/{j}/scopes"),
                            format!(
                                "tool `{}` needs scope `{s}`, which no connect method declares",
                                it.id
                            ),
                        );
                    }
                }
                // (lane review 2026-11-25) A `project` selects named fields of every answer
                // item: plain `$`-paths only (no wildcards, no filters), at most 8.
                if let Some(project) = &it.project {
                    let pp = format!("/tools/{gname}/items/{j}/project");
                    if project.is_empty() || project.len() > 8 {
                        cx.v(
                            "tool_project",
                            &pp,
                            format!("tool `{}`: `project` holds 1 to 8 paths", it.id),
                        );
                    }
                    for p in project {
                        match crate::library::JsonPath::parse(p) {
                            Ok(path) if path.simple() => {}
                            _ => cx.v(
                                "tool_project",
                                &pp,
                                format!(
                                    "tool `{}`: `{p}` is not a plain `$`-path of member names",
                                    it.id
                                ),
                            ),
                        }
                    }
                }
                // The LDAP and secret-link lanes apply no response projection, and each such
                // app is served by its lane alone: a `project` there would promise a narrower
                // answer than the caller gets.
                if it.project.is_some() && (app.ldap.is_some() || app.secret_link.is_some()) {
                    cx.v(
                        "tool_project_lane",
                        &format!("/tools/{gname}/items/{j}/project"),
                        format!(
                            "tool `{}`: `project` is not applied to the answers of an LDAP or secret-link app; remove it",
                            it.id
                        ),
                    );
                }
                if it.project.is_some() && app.database.is_some() {
                    cx.v(
                        "tool_project_lane",
                        &format!("/tools/{gname}/items/{j}/project"),
                        format!(
                            "tool `{}`: `project` is not applied to the rows a database app returns; remove it",
                            it.id
                        ),
                    );
                }
                // A `body_check` only ever refuses, and its key names are quoted in the
                // refusal message, so they are plain identifiers and the lists stay small.
                // The check and each of its `one_of` variants are held to the same limits.
                let tp = format!("/tools/{gname}/items/{j}");
                let roots = it
                    .body_check
                    .iter()
                    .map(|c| (format!("{tp}/body_check"), c))
                    .chain(it.routes.iter().enumerate().filter_map(|(n, r)| {
                        Some((
                            format!("{tp}/routes/{n}/body_check"),
                            r.body_check.as_ref()?,
                        ))
                    }));
                let shapes = roots.flat_map(|(root_bp, root)| {
                    std::iter::once((root_bp.clone(), root, None)).chain(
                        root.one_of.iter().enumerate().map(move |(n, variant)| {
                            (format!("{root_bp}/one_of/{n}"), variant, Some(root))
                        }),
                    )
                });
                for (bp, bc, base) in shapes {
                    let empty = BodyCheck::default();
                    // (FIX-343) Another JSON media type than `application/json`.
                    if bc.media_type.as_deref().is_some_and(|m| {
                        !bc.json_only
                            || base.is_some()
                            || m.len() > 100
                            || !m.starts_with("application/")
                            || !m.ends_with("+json")
                            || !m.bytes().all(|b| {
                                b.is_ascii_lowercase()
                                    || b.is_ascii_digit()
                                    || matches!(b, b'/' | b'.' | b'+' | b'-')
                            })
                    }) {
                        cx.v(
                            "body_check_media_type",
                            &format!("{bp}/media_type"),
                            format!(
                                "tool `{}`: `media_type` is an `application/…+json` type beside `json_only`",
                                it.id
                            ),
                        );
                    }
                    if bc.one_of.len() > BODY_CHECK_VARIANTS_MAX
                        || (base.is_some()
                            && (!bc.one_of.is_empty()
                                || bc.json_only
                                || bc.empty_ok
                                || bc.refuse_body
                                || *bc == empty))
                    {
                        cx.v(
                            "body_check_one_of",
                            &bp,
                            format!(
                                "tool `{}`: `one_of` holds at most {BODY_CHECK_VARIANTS_MAX} variants, each checking something and none with a `one_of`, `json_only` or `empty_ok` of its own",
                                it.id
                            ),
                        );
                    }
                    // A variant's rules force keys onto entries of the same bodies as the
                    // base: either `entry_keys` may be the one that lists them.
                    let entry_key_listed = |k: &str, key: &String| {
                        std::iter::once(bc)
                            .chain(base)
                            .any(|c| c.entry_keys.get(k).is_some_and(|a| a.contains(key)))
                    };
                    let key_ok = |k: &str| {
                        !k.is_empty()
                            && k.len() <= 64
                            && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    };
                    macro_rules! name {
                        ($field:expr, $k:expr) => {
                            if !key_ok($k) {
                                cx.v(
                                    "body_check_key",
                                    &format!("{bp}/{}", $field),
                                    format!(
                                        "tool `{}`: `{}` names `{}`, not an identifier of at most 64 characters",
                                        it.id, $field, $k
                                    ),
                                );
                            }
                        };
                    }
                    if bc.refuse_keys.len() > 8 {
                        cx.v(
                            "body_check_refuse_keys",
                            &format!("{bp}/refuse_keys"),
                            format!("tool `{}`: `refuse_keys` holds at most 8 keys", it.id),
                        );
                    }
                    for (a, k) in bc.refuse_keys.iter().enumerate() {
                        if bc.refuse_keys[..a].contains(k) {
                            cx.v(
                                "body_check_refuse_keys",
                                &format!("{bp}/refuse_keys"),
                                format!("tool `{}`: `refuse_keys` names `{k}` twice", it.id),
                            );
                        }
                        name!("refuse_keys", k);
                    }
                    if bc.allow_keys.len() > 16 {
                        cx.v(
                            "body_check_allow_keys",
                            &format!("{bp}/allow_keys"),
                            format!("tool `{}`: `allow_keys` holds at most 16 keys", it.id),
                        );
                    }
                    for k in &bc.allow_keys {
                        name!("allow_keys", k);
                    }
                    if bc.only_keys.len() > 8 {
                        cx.v(
                            "body_check_only_keys",
                            &format!("{bp}/only_keys"),
                            format!("tool `{}`: `only_keys` covers at most 8 keys", it.id),
                        );
                    }
                    for (k, allowed) in &bc.only_keys {
                        name!("only_keys", k);
                        if allowed.is_empty() {
                            cx.v(
                                "body_check_only_keys",
                                &format!("{bp}/only_keys/{k}"),
                                format!(
                                    "tool `{}`: `only_keys.{k}` allows at least one key",
                                    it.id
                                ),
                            );
                        }
                        if allowed.len() > 16 {
                            cx.v(
                                "body_check_only_keys",
                                &format!("{bp}/only_keys/{k}"),
                                format!("tool `{}`: `only_keys.{k}` allows at most 16 keys", it.id),
                            );
                        }
                        for a in allowed {
                            name!("only_keys", a);
                        }
                    }
                    for (k, len) in &bc.exact_len {
                        name!("exact_len", k);
                        if *len == 0 {
                            cx.v(
                                "body_check_exact_len",
                                &format!("{bp}/exact_len/{k}"),
                                format!("tool `{}`: `exact_len.{k}` is at least 1", it.id),
                            );
                        }
                    }
                    for (k, allowed) in &bc.entry_keys {
                        name!("entry_keys", k);
                        if allowed.is_empty() {
                            cx.v(
                                "body_check_entry_keys",
                                &format!("{bp}/entry_keys/{k}"),
                                format!(
                                    "tool `{}`: `entry_keys.{k}` allows at least one key",
                                    it.id
                                ),
                            );
                        }
                        if allowed.len() > 16 {
                            cx.v(
                                "body_check_entry_keys",
                                &format!("{bp}/entry_keys/{k}"),
                                format!(
                                    "tool `{}`: `entry_keys.{k}` allows at most 16 keys",
                                    it.id
                                ),
                            );
                        }
                        for a in allowed {
                            name!("entry_keys", a);
                        }
                    }
                    for (k, ev) in &bc.entry_value {
                        name!("entry_value", k);
                        name!("entry_value", &ev.key);
                        // The rule forces `key` onto every entry from `from` on: a key the
                        // matching `entry_keys` does not list would have the two rules refuse
                        // every body, whatever it carries.
                        if !entry_key_listed(k, &ev.key) {
                            cx.v(
                                "body_check_entry_value",
                                &format!("{bp}/entry_value/{k}/key"),
                                format!(
                                    "tool `{}`: `entry_value.{k}.key` names `{}`, which `entry_keys.{k}` does not list",
                                    it.id, ev.key
                                ),
                            );
                        }
                        if ev.from > 64 {
                            cx.v(
                                "body_check_entry_value",
                                &format!("{bp}/entry_value/{k}/from"),
                                format!("tool `{}`: `entry_value.{k}.from` is at most 64", it.id),
                            );
                        }
                        if ev.value.is_object() || ev.value.is_array() {
                            cx.v(
                                "body_check_entry_value",
                                &format!("{bp}/entry_value/{k}/value"),
                                format!(
                                    "tool `{}`: `entry_value.{k}.value` is a scalar the body must carry exactly",
                                    it.id
                                ),
                            );
                        } else if ev.value.to_string().len() > 64 {
                            cx.v(
                                "body_check_entry_value",
                                &format!("{bp}/entry_value/{k}/value"),
                                format!(
                                    "tool `{}`: `entry_value.{k}.value` is at most 64 characters of JSON",
                                    it.id
                                ),
                            );
                        }
                    }
                    // (FIX-380) `nested_keys`: a path of object keys (a last `*` = every element
                    // of the array there) and the plain key names it allows.
                    if bc.nested_keys.len() > 8 {
                        cx.v(
                            "body_check_nested_keys",
                            &format!("{bp}/nested_keys"),
                            format!("tool `{}`: `nested_keys` holds at most 8 rules", it.id),
                        );
                    }
                    for (n, rule) in bc.nested_keys.iter().enumerate() {
                        if rule.steps().is_none()
                            || rule.allow_keys.len() > 16
                            || !rule.allow_keys.iter().all(|k| key_ok(k))
                        {
                            cx.v(
                                "body_check_nested_keys",
                                &format!("{bp}/nested_keys/{n}"),
                                format!(
                                    "tool `{}`: `nested_keys[{n}]` is `at`, a path `/name/name` that may end in `/*` (every element of the array), and `allow_keys`, at most 16 plain names",
                                    it.id
                                ),
                            );
                        }
                    }
                    for (k, members) in &bc.entry_member {
                        name!("entry_member", k);
                        if members.len() > 8 {
                            cx.v(
                                "body_check_entry_member",
                                &format!("{bp}/entry_member/{k}"),
                                format!(
                                    "tool `{}`: `entry_member.{k}` checks at most 8 members",
                                    it.id
                                ),
                            );
                        }
                        for m in members {
                            // The member path is quoted in the refusal message: object keys
                            // and array indexes, at most 8 of them.
                            let segs: Vec<&str> = m.member.split('/').collect();
                            let seg_ok = |s: &str| s.parse::<u32>().is_ok() || key_ok(s);
                            if m.member.is_empty()
                                || segs.len() > 8
                                || segs.iter().any(|s| !seg_ok(s))
                            {
                                cx.v(
                                    "body_check_key",
                                    &format!("{bp}/entry_member/{k}/member"),
                                    format!(
                                        "tool `{}`: `entry_member.{k}.member` is a path of at most 8 identifiers or indexes",
                                        it.id
                                    ),
                                );
                            }
                            if m.at > 64 {
                                cx.v(
                                    "body_check_entry_member",
                                    &format!("{bp}/entry_member/{k}/at"),
                                    format!(
                                        "tool `{}`: `entry_member.{k}.at` is at most 64",
                                        it.id
                                    ),
                                );
                            }
                            if m.keys.is_empty() {
                                cx.v(
                                    "body_check_entry_member",
                                    &format!("{bp}/entry_member/{k}/keys"),
                                    format!(
                                        "tool `{}`: `entry_member.{k}.keys` allows at least one key",
                                        it.id
                                    ),
                                );
                            }
                            if m.keys.len() > 16 {
                                cx.v(
                                    "body_check_entry_member",
                                    &format!("{bp}/entry_member/{k}/keys"),
                                    format!(
                                        "tool `{}`: `entry_member.{k}.keys` allows at most 16 keys",
                                        it.id
                                    ),
                                );
                            }
                            for a in &m.keys {
                                name!("entry_member", a);
                            }
                            if let Some(v) = &m.value {
                                name!("entry_member", &v.key);
                                if let Some(why) = pin_problem(v.value.as_ref(), &v.values) {
                                    cx.v(
                                        "body_check_entry_member",
                                        &format!("{bp}/entry_member/{k}/value"),
                                        format!("tool `{}`: `entry_member.{k}.value` {why}", it.id),
                                    );
                                }
                            }
                        }
                    }
                    if bc.value.len() > 8 {
                        cx.v(
                            "body_check_value",
                            &format!("{bp}/value"),
                            format!("tool `{}`: `value` covers at most 8 keys", it.id),
                        );
                    }
                    for (k, v) in &bc.value {
                        name!("value", k);
                        if v.is_object() || v.is_array() {
                            cx.v(
                                "body_check_value",
                                &format!("{bp}/value/{k}"),
                                format!(
                                    "tool `{}`: `value.{k}` is a scalar the body must carry exactly",
                                    it.id
                                ),
                            );
                        } else if v.to_string().len() > 64 {
                            cx.v(
                                "body_check_value",
                                &format!("{bp}/value/{k}"),
                                format!(
                                    "tool `{}`: `value.{k}` is at most 64 characters of JSON",
                                    it.id
                                ),
                            );
                        }
                    }
                    if bc.kinds.len() > 16 {
                        cx.v(
                            "body_check_kinds",
                            &format!("{bp}/kinds"),
                            format!("tool `{}`: `kinds` covers at most 16 keys", it.id),
                        );
                    }
                    for (k, kinds) in &bc.kinds {
                        name!("kinds", k);
                        if kinds.is_empty() {
                            cx.v(
                                "body_check_kinds",
                                &format!("{bp}/kinds/{k}"),
                                format!("tool `{}`: `kinds.{k}` allows at least one kind", it.id),
                            );
                        }
                        if kinds.len() > 4 {
                            cx.v(
                                "body_check_kinds",
                                &format!("{bp}/kinds/{k}"),
                                format!("tool `{}`: `kinds.{k}` allows at most 4 kinds", it.id),
                            );
                        }
                        for (a, kind) in kinds.iter().enumerate() {
                            if kinds[..a].contains(kind) {
                                cx.v(
                                    "body_check_kinds",
                                    &format!("{bp}/kinds/{k}"),
                                    format!("tool `{}`: `kinds.{k}` names `{kind:?}` twice", it.id),
                                );
                            }
                        }
                    }
                    for (k, pins) in &bc.entry_at {
                        name!("entry_at", k);
                        if pins.is_empty() {
                            cx.v(
                                "body_check_entry_at",
                                &format!("{bp}/entry_at/{k}"),
                                format!("tool `{}`: `entry_at.{k}` holds at least one pin", it.id),
                            );
                        }
                        if pins.len() > 16 {
                            cx.v(
                                "body_check_entry_at",
                                &format!("{bp}/entry_at/{k}"),
                                format!("tool `{}`: `entry_at.{k}` holds at most 16 pins", it.id),
                            );
                        }
                        for p in pins {
                            name!("entry_at", &p.key);
                            if p.at > 64 {
                                cx.v(
                                    "body_check_entry_at",
                                    &format!("{bp}/entry_at/{k}/at"),
                                    format!("tool `{}`: `entry_at.{k}.at` is at most 64", it.id),
                                );
                            }
                            if let Some(m) = &p.member {
                                // The member path is quoted in the refusal message: object
                                // keys and array indexes, at most 8 of them.
                                let segs: Vec<&str> = m.split('/').collect();
                                let seg_ok = |s: &str| s.parse::<u32>().is_ok() || key_ok(s);
                                if m.is_empty() || segs.len() > 8 || segs.iter().any(|s| !seg_ok(s))
                                {
                                    cx.v(
                                        "body_check_key",
                                        &format!("{bp}/entry_at/{k}/member"),
                                        format!(
                                            "tool `{}`: `entry_at.{k}.member` is a path of at most 8 identifiers or indexes",
                                            it.id
                                        ),
                                    );
                                }
                            } else {
                                // A pin on the entry itself forces a key onto it: one
                                // `entry_keys` lists, or the two rules contradict each
                                // other and refuse every body, whatever it carries.
                                if !entry_key_listed(k, &p.key) {
                                    cx.v(
                                        "body_check_entry_at",
                                        &format!("{bp}/entry_at/{k}/key"),
                                        format!(
                                            "tool `{}`: `entry_at.{k}.key` names `{}`, which `entry_keys.{k}` does not list",
                                            it.id, p.key
                                        ),
                                    );
                                }
                            }
                            if let Some(why) = pin_problem(p.value.as_ref(), &p.values) {
                                cx.v(
                                    "body_check_entry_at",
                                    &format!("{bp}/entry_at/{k}/value"),
                                    format!("tool `{}`: `entry_at.{k}.value` {why}", it.id),
                                );
                            }
                        }
                    }
                    // A path of object keys and array indexes, quoted in refusal messages.
                    let path_ok = |m: &str| {
                        let segs: Vec<&str> = m.split('/').collect();
                        !m.is_empty()
                            && segs.len() <= 8
                            && segs.iter().all(|s| s.parse::<u32>().is_ok() || key_ok(s))
                    };
                    // Each rule as (entry, member path, whether its length is in range).
                    let lens: Vec<PathRules<'_>> = bc
                        .entry_len
                        .iter()
                        .map(|(k, rules)| {
                            let rules = rules.iter().map(|r| (r.at, r.member.as_str(), r.len >= 1));
                            (k, rules.collect())
                        })
                        .collect();
                    // A string rule is no longer than an approval card shows a value.
                    let max_lens: Vec<PathRules<'_>> = bc
                        .entry_max_len
                        .iter()
                        .map(|(k, rules)| {
                            let rules = rules.iter().map(|r| {
                                let fits = (1..=SUMMARY_VALUE_MAX).contains(&(r.max as usize));
                                (r.at, r.member.as_str(), fits)
                            });
                            (k, rules.collect())
                        })
                        .collect();
                    // A comparison names two different keys.
                    let greater: Vec<PathRules<'_>> = bc
                        .entry_greater
                        .iter()
                        .map(|(k, rules)| {
                            let rules = rules
                                .iter()
                                .map(|r| (r.at, r.member.as_str(), r.key != r.than));
                            (k, rules.collect())
                        })
                        .collect();
                    for r in bc.entry_greater.values().flatten() {
                        name!("entry_greater", &r.key);
                        name!("entry_greater", &r.than);
                    }
                    for (field, code, rules) in [
                        ("entry_len", "body_check_entry_len", lens),
                        ("entry_max_len", "body_check_entry_max_len", max_lens),
                        ("entry_greater", "body_check_entry_greater", greater),
                    ] {
                        let total: usize = rules.iter().map(|(_, pins)| pins.len()).sum();
                        if total > BODY_CHECK_LENGTH_PINS_MAX {
                            cx.v(
                                code,
                                &format!("{bp}/{field}"),
                                format!(
                                    "tool `{}`: `{field}` holds at most {BODY_CHECK_LENGTH_PINS_MAX} rules",
                                    it.id
                                ),
                            );
                        }
                        for (k, pins) in &rules {
                            name!(field, k);
                            if pins.is_empty() {
                                cx.v(
                                    code,
                                    &format!("{bp}/{field}/{k}"),
                                    format!(
                                        "tool `{}`: `{field}.{k}` holds at least one rule",
                                        it.id
                                    ),
                                );
                            }
                            for (at, member, length_ok) in pins {
                                if !path_ok(member) {
                                    cx.v(
                                        "body_check_key",
                                        &format!("{bp}/{field}/{k}/member"),
                                        format!(
                                            "tool `{}`: `{field}.{k}.member` is a path of at most 8 identifiers or indexes",
                                            it.id
                                        ),
                                    );
                                }
                                if *at > 64 || !length_ok {
                                    cx.v(
                                        code,
                                        &format!("{bp}/{field}/{k}"),
                                        format!(
                                            "tool `{}`: `{field}.{k}` needs `at` of at most 64, a length of at least 1 (`max` at most {SUMMARY_VALUE_MAX}) and, to compare, two different keys",
                                            it.id
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // (P5-UX-2, C-956) `scope_presets`: each entry is a scope the method declares, and `read`
    // holds only read scopes (so "Read only" can never request a write scope).
    for (i, c) in app.connect.iter().enumerate() {
        let presets = match c {
            Connect::Oauth2(o) => o.scope_presets.as_ref(),
            Connect::Fields(f) => f.scope_presets.as_ref(),
            Connect::Hook(_) => None,
        };
        let Some(presets) = presets else { continue };
        for (key, list) in [("read", &presets.read), ("write", &presets.write)] {
            for (j, s) in list.iter().enumerate() {
                let pp = format!("/connect/{i}/scope_presets/{key}/{j}");
                match c.declared_scopes().iter().find(|d| &d.scope == s) {
                    None => cx.v(
                        "scope_preset_unknown",
                        &pp,
                        format!("`scope_presets.{key}` names scope `{s}`, which the method does not declare"),
                    ),
                    Some(d) if key == "read" && d.access != Access::Read => cx.v(
                        "scope_preset_write",
                        &pp,
                        format!("scope `{s}` is a write scope: `scope_presets.read` may hold only read scopes"),
                    ),
                    Some(_) => {}
                }
            }
        }
    }
    // (FIX-136) `fields` method scope declarations and their read probes.
    for (i, c) in app.connect.iter().enumerate() {
        let Connect::Fields(f) = c else { continue };
        let mut seen = BTreeSet::new();
        for (j, s) in f.scopes.iter().enumerate() {
            if !seen.insert(s.scope.as_str()) {
                cx.v(
                    "duplicate_scope",
                    &format!("/connect/{i}/scopes/{j}"),
                    format!("scope `{}` is declared twice", s.scope),
                );
            }
        }
        let names: Vec<&str> = f.fields.iter().map(|x| x.name.as_str()).collect();
        for (k, pr) in &f.probe_scopes {
            let pp = format!("/connect/{i}/probe_scopes/{k}");
            match f.scopes.iter().find(|s| &s.scope == k) {
                None => cx.v(
                    "probe_scope_unknown",
                    &pp,
                    format!("`probe_scopes` names scope `{k}`, which the method does not declare"),
                ),
                // Write scopes are never probed: a probe must not change anything, and a
                // successful read says nothing about a write scope.
                Some(s) if s.access != Access::Read => cx.v(
                    "probe_scope_write",
                    &pp,
                    format!("scope `{k}` is a write scope: write scopes are never probed"),
                ),
                Some(_) => {}
            }
            if pr.method != ProbeMethod::Get {
                cx.v("probe_scope_method", &pp, "a scope probe must be a GET");
            }
            probe(cx, pr, &pp, &names, true);
        }
    }
    // Only an app that uses the per-method `token` is held to the union rule: a package written
    // before it (several methods, one shared token) stays valid (the key is additive).
    if app.connect.len() < 2 || !app.connect.iter().any(|c| c.token().is_some()) {
        return;
    }
    let optional: BTreeSet<&str> = app
        .credentials
        .iter()
        .filter(|c| c.optional)
        .map(|c| c.name.as_str())
        .collect();
    let mut read: BTreeSet<&str> = BTreeSet::new();
    for t in app.hosts.iter().flat_map(host_templates) {
        read.extend(
            t.references()
                .filter(|r| r.ns == crate::template::Ns::Credentials)
                .map(|r| r.name.as_str()),
        );
    }
    for (i, c) in app.connect.iter().enumerate() {
        // A hook method's credentials come from the hook, which the manifest cannot see.
        let produced: BTreeSet<&str> = match c {
            Connect::Hook(_) => continue,
            Connect::Fields(f) => f
                .fields
                .iter()
                .filter(|x| x.store == Store::Credentials)
                .map(|x| x.name.as_str())
                .collect(),
            Connect::Oauth2(o) => o
                .token_response
                .keys()
                .map(String::as_str)
                .filter(|k| !["expires_in", "scope"].contains(k))
                .collect(),
        };
        // What this method's own token templates read counts too.
        let mut needs = read.clone();
        if let Some(t) = c.token() {
            for tpl in t.extra_params.values() {
                needs.extend(
                    tpl.references()
                        .filter(|r| r.ns == crate::template::Ns::Credentials)
                        .map(|r| r.name.as_str()),
                );
            }
        }
        for r in needs
            .iter()
            .filter(|r| !optional.contains(*r) && !produced.contains(*r))
        {
            cx.v(
                "method_credential_unproduced",
                &format!("/connect/{i}"),
                format!(
                    "connect method `{}` does not produce credential `{r}`, which host templates read (declare it `optional` or produce it)",
                    c.id()
                ),
            );
        }
    }
}

const METHOD_LABEL_MAX: usize = 60;
const METHOD_DESCRIPTION_MAX: usize = 400;
/// (P5-POLISH-3, C-1031) `about.summary` and `about.first_prompt`, in characters.
const ABOUT_SUMMARY_MAX: usize = 100;
const ABOUT_FIRST_PROMPT_MAX: usize = 120;
/// (C-1031) One `permission_hints` entry, and how many a level may carry.
const HINT_MAX: usize = 60;
const HINTS_PER_LEVEL_MAX: usize = 12;

fn plain_text_ok(v: &str, max: usize) -> bool {
    !v.trim().is_empty() && v.chars().count() <= max && !v.chars().any(char::is_control)
}

/// (P5-POLISH-3, D-387, C-1031) The texts that describe an app to people: one plain line each.
fn about_text_rules(cx: &mut Ctx<'_>) {
    let about = &cx.app.about;
    let findings: Vec<(&str, usize)> = [
        ("summary", about.summary.as_deref(), ABOUT_SUMMARY_MAX),
        (
            "first_prompt",
            about.first_prompt.as_deref(),
            ABOUT_FIRST_PROMPT_MAX,
        ),
    ]
    .into_iter()
    .filter_map(|(key, v, max)| v.filter(|v| !plain_text_ok(v, max)).map(|_| (key, max)))
    .collect();
    for (key, max) in findings {
        cx.v(
            "about_text_invalid",
            &format!("/about/{key}"),
            format!("`{key}` must be 1 to {max} characters without control characters"),
        );
    }
}

/// (P5-POLISH-3, D-387, C-1031) `access_levels[].permission_hints`: at most 12 short plain entries per
/// level; a token (`fields`) method's levels are the journey's `read` and `write`, each once.
fn permission_hint_rules(cx: &mut Ctx<'_>, c: &Connect, p: &str) {
    let mut seen = BTreeSet::new();
    for (k, l) in c.access_levels().iter().enumerate() {
        let lp = format!("{p}/access_levels/{k}");
        if matches!(c, Connect::Fields(_)) && !(l.id == "read" || l.id == "write") {
            cx.v(
                "access_level_unknown",
                &format!("{lp}/id"),
                format!(
                    "a token method's access level is `read` or `write`, not `{}`",
                    l.id
                ),
            );
        }
        if !seen.insert(l.id.as_str()) {
            cx.v(
                "access_level_duplicate",
                &format!("{lp}/id"),
                format!("access level `{}` appears twice", l.id),
            );
        }
        if l.permission_hints.len() > HINTS_PER_LEVEL_MAX {
            cx.v(
                "permission_hints_invalid",
                &format!("{lp}/permission_hints"),
                format!("at most {HINTS_PER_LEVEL_MAX} permission hints per access level"),
            );
        }
        for (j, h) in l.permission_hints.iter().enumerate() {
            if !plain_text_ok(h, HINT_MAX) {
                cx.v(
                    "permission_hints_invalid",
                    &format!("{lp}/permission_hints/{j}"),
                    format!("a permission hint must be 1 to {HINT_MAX} characters without control characters"),
                );
            }
        }
    }
}

/// (FIX-194, C-1091) `store: label` names the connection: `fields` methods only, one per method,
/// text fields only.
fn label_fields(cx: &mut Ctx<'_>, fields: &[FormField], p: &str, allowed: bool) {
    let mut seen = false;
    for (j, f) in fields.iter().enumerate() {
        if f.store != Store::Label {
            continue;
        }
        let fp = format!("{p}/fields/{j}");
        if !allowed {
            cx.v(
                "label_field_method",
                &fp,
                "`store: label` is only allowed in a `kind: fields` method",
            );
            continue;
        }
        if seen {
            cx.v(
                "label_field_duplicate",
                &fp,
                "a method may have at most one `store: label` field",
            );
        }
        seen = true;
        if f.kind != FieldType::Text {
            cx.v(
                "label_field_type",
                &fp,
                "a `store: label` field must be `type: text`",
            );
        }
    }
}

fn probe(cx: &mut Ctx<'_>, pr: &Probe, p: &str, fields: &[&str], fields_connect: bool) {
    cx.tmpl(
        &pr.url,
        Place::Probe { fields_connect },
        &format!("{p}/url"),
        fields,
    );
    if pr.url.as_str().contains(INSTANCE_HOST) && !instance_url_ok(pr.url.as_str()) {
        cx.v(
            "instance_placeholder_misuse",
            &format!("{p}/url"),
            "`{instance}` must be the whole https host of the probe URL",
        );
    }
    if let Some(h) = url_host(pr.url.as_str()).filter(|h| !h.contains('{')) {
        if !cx
            .app
            .hosts
            .iter()
            .any(|r| HostPattern::parse(&r.matcher.host).is_ok_and(|c| c.matches(h, 443)))
            && !cx
                .app
                .about
                .web_hosts
                .iter()
                .any(|w| w.eq_ignore_ascii_case(h))
        {
            cx.v(
                "probe_host_undeclared",
                &format!("{p}/url"),
                format!("probe host `{h}` is not declared"),
            );
        }
    } else if url_host(pr.url.as_str()).is_none() {
        cx.v(
            "probe_host_undeclared",
            &format!("{p}/url"),
            "probe url must be an absolute URL",
        );
    }
    for k in pr.metadata.keys() {
        if !cx.declared.metadata.contains(k.as_str()) {
            cx.v(
                "undeclared_metadata",
                &format!("{p}/metadata/{k}"),
                format!("metadata `{k}` is not declared"),
            );
        }
    }
}

fn host_rule(cx: &mut Ctx<'_>, h: &HostRule, p: &str) {
    if !host_braces_ok(&h.matcher.host) {
        cx.v(
            "instance_placeholder_misuse",
            &format!("{p}/match/host"),
            "`{instance}` stands for a whole host only, never part of one",
        );
    } else if h.matcher.host == INSTANCE_HOST {
        if cx.app.instances.is_none() {
            cx.v(
                "instance_placeholder_misuse",
                &format!("{p}/match/host"),
                "`{instance}` needs an `instances` block on the app",
            );
        }
        if h.tenant.is_some() || h.rewrite_host.is_some() {
            cx.v(
                "instance_placeholder_misuse",
                p,
                "an `{instance}` host rule cannot also be tenant-bound or rewrite the host",
            );
        }
    }
    if h.matcher
        .path_prefix
        .as_deref()
        .is_some_and(|x| x.contains(['{', '}']))
    {
        cx.v(
            "instance_placeholder_misuse",
            &format!("{p}/match/path_prefix"),
            "`{instance}` never appears in a path",
        );
    }
    if let Err(e) = HostPattern::parse(&h.matcher.host) {
        cx.v(
            "host_pattern_invalid",
            &format!("{p}/match/host"),
            e.to_string(),
        );
    }
    for (i, inj) in h.inject.iter().enumerate() {
        let ip = format!("{p}/inject/{i}");
        let ts: Vec<&Template> = match inj {
            Inject::Bearer(t) => vec![t],
            Inject::Basic { user, password } => vec![user, password],
            Inject::Header { value, .. }
            | Inject::Query { value, .. }
            | Inject::PathTemplate { value, .. } => vec![value],
            Inject::RemoveHeader(_) => vec![],
            Inject::PathRegex {
                pattern,
                replacement,
            } => {
                let ok = pattern.len() <= 256
                    && pattern.starts_with('^')
                    && pattern.ends_with('$')
                    && Regex::new(pattern).is_ok();
                if !ok {
                    cx.v(
                        "bad_path_regex",
                        &ip,
                        "path_regex must be anchored (^...$), <= 256 chars and compile",
                    );
                }
                vec![replacement]
            }
        };
        for t in ts {
            cx.tmpl(t, Place::Inject, &ip, &[]);
        }
    }
    if let Some(t) = &h.tenant {
        if t.field != "connection.tenant_host" {
            cx.v(
                "bad_tenant_field",
                &format!("{p}/tenant/field"),
                "tenant field must be connection.tenant_host",
            );
        }
        if !zone_ok(&t.zone) {
            cx.v("bad_zone", &format!("{p}/tenant/zone"), "invalid zone");
        }
    }
    if let Some(r) = &h.rewrite_host {
        if !zone_ok(&r.zone) {
            cx.v(
                "bad_zone",
                &format!("{p}/rewrite_host/zone"),
                "invalid zone",
            );
        }
        cx.tmpl(
            &r.template,
            Place::RewriteHost,
            &format!("{p}/rewrite_host/template"),
            &[],
        );
    }
    if let Some(crate::manifest::Finalize::AwsSigv4(a)) = &h.finalize {
        let fp = format!("{p}/finalize/aws_sigv4");
        for t in [&a.region, &a.access_key, &a.secret_key]
            .into_iter()
            .chain(a.session_token.as_ref())
        {
            cx.tmpl(t, Place::Finalize, &fp, &[]);
        }
    }
    if let Some(crate::manifest::Transform::GitCommitTrailer(t)) = &h.transform {
        cx.tmpl(&t.trailer, Place::Transform, &format!("{p}/transform"), &[]);
    }
}
