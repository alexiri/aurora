//! (P6-MIX-2, C-1212, C-1213) The route table of one turn, built from its `ModelChoice` after the
//! SEC-122 re-check. Pure.

use aurora_protocol::runner::{ModelChoice, ModelRoleIds};
use uuid::Uuid;

use super::translate::{self, Format, Translation};

/// Where a request goes: the key the gateway is told to use, and the base URL the request's path is
/// appended to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub secret_id: Uuid,
    /// An `http`/`https` URL without a trailing slash.
    pub base: String,
    /// (D-528(r)) Another provider's key in a turn whose harness sends Anthropic's own parts to
    /// every key: they are taken out of what goes to this one.
    pub not_anthropic: bool,
    /// (P6-MIX-4, C-1214) Set when the endpoint speaks another format than the harness.
    pub translation: Option<Translation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selected<'a> {
    pub target: &'a Target,
    /// `(real, harness)` ids of a request routed to another key.
    pub rewrite: Option<(&'a str, &'a str)>,
}

#[derive(Debug, Clone)]
pub struct Table {
    dialect: String,
    default: Target,
    /// `(<prefix>:, target)`.
    routes: Vec<(String, Target)>,
}

/// A table that cannot be built; the turn fails `model_connection_unavailable`.
#[derive(Debug, thiserror::Error)]
#[error("the model connection cannot be set up")]
pub struct TableError;

/// An adapter's `rendered_base`: `(provider, dialect, base_url, client_env)`.
pub type Render<'a> = dyn Fn(&str, &str, &str, &[(String, String)]) -> String + 'a;

/// One key's endpoint as the choice names it.
struct Endpoint<'a> {
    provider: &'a str,
    dialect: &'a str,
    base_url: &'a str,
    client_env: &'a [(String, String)],
}

impl Table {
    /// The default route from the choice's own fields and `default_secret_id`, and one route per
    /// extra key; each base URL as `render` (the session's adapter) gives it. A key whose endpoint
    /// speaks another format than the harness (`upstream_dialect`, or the route's `dialect`) is
    /// translated, and its address is that format's ([`translate::api_root`]). `first_party` is the
    /// adapter's `sends_first_party`.
    pub fn build(
        m: &ModelChoice,
        render: &Render<'_>,
        first_party: bool,
    ) -> Result<Self, TableError> {
        let target = |secret_id: Uuid, e: Endpoint<'_>| -> Result<Target, TableError> {
            let translation = if e.dialect == m.dialect {
                None
            } else {
                Some(Translation {
                    harness: Format::of(&m.dialect).ok_or(TableError)?,
                    upstream: Format::of(e.dialect).ok_or(TableError)?,
                })
            };
            let rendered = match translation {
                Some(t) => translate::api_root(e.provider, t.upstream, e.base_url, e.client_env),
                None => render(e.provider, e.dialect, e.base_url, e.client_env),
            };
            let base = rendered.trim_end_matches('/').to_owned();
            if !crate::adapters::claude_code::config::is_base_url(&base) {
                return Err(TableError);
            }
            // A Messages request that is translated goes to another provider's API, whatever the
            // harness was told: it loses what only Anthropic's takes.
            let leaves_anthropic = translation.is_some_and(|t| t.harness == Format::Messages);
            Ok(Target {
                secret_id,
                base,
                not_anthropic: leaves_anthropic || (first_party && e.provider != "anthropic"),
                translation,
            })
        };
        let default = target(
            m.default_secret_id.ok_or(TableError)?,
            Endpoint {
                provider: &m.provider,
                dialect: m.upstream_dialect.as_deref().unwrap_or(&m.dialect),
                base_url: &m.base_url,
                client_env: &m.client_env,
            },
        )?;
        let routes = m
            .routes
            .iter()
            .flatten()
            .map(|r| {
                let endpoint = Endpoint {
                    provider: &r.provider,
                    dialect: &r.dialect,
                    base_url: &r.base_url,
                    client_env: &r.client_env,
                };
                Ok((format!("{}:", r.prefix), target(r.secret_id, endpoint)?))
            })
            .collect::<Result<_, TableError>>()?;
        Ok(Self {
            dialect: m.dialect.clone(),
            default,
            routes,
        })
    }

    /// The dialect the harness speaks: the shape of refusals and of the response's model field.
    pub fn dialect(&self) -> &str {
        &self.dialect
    }

    /// Where a request for `model` goes. Each route's `<prefix>:` is a reserved namespace (C-1212):
    /// whatever starts with one is that route's, listed in its `models` or not, as what follows it.
    /// Everything else, another `:` or no model at all included, is the default's, unchanged.
    pub fn select<'a>(&'a self, model: Option<&'a str>) -> Selected<'a> {
        model
            .and_then(|asked| {
                self.routes.iter().find_map(|(namespace, target)| {
                    asked.strip_prefix(namespace.as_str()).map(|real| Selected {
                        target,
                        rewrite: Some((real, asked)),
                    })
                })
            })
            .unwrap_or(Selected {
                target: &self.default,
                rewrite: None,
            })
    }
}

/// (P6-MIX-4, C-1214) Whether the default key's endpoint speaks another format than the harness.
pub fn translated_default(m: &ModelChoice) -> bool {
    m.upstream_dialect.as_ref().is_some_and(|d| *d != m.dialect)
}

/// The choice as the harness is set up with it. A translated default's `client_env` is the
/// endpoint's, in a format the harness does not speak: it is the router's alone.
pub fn harness_choice(m: &ModelChoice) -> ModelChoice {
    let mut c = m.clone();
    if translated_default(&c) {
        c.client_env.clear();
    }
    c
}

/// The choice as a caller without a router uses it (the web terminal, D-528(i)): the default key's
/// levels only, with no route and no key to name. A choice that asks for no router is returned as it
/// is.
pub fn direct_choice(m: &ModelChoice) -> ModelChoice {
    let mut c = m.clone();
    if c.default_secret_id.take().is_none() {
        return c;
    }
    let routes = c.routes.take().unwrap_or_default();
    let elsewhere = |id: &str| {
        routes.iter().any(|r| {
            id.strip_prefix(r.prefix.as_str())
                .is_some_and(|rest| rest.starts_with(':'))
        })
    };
    if let Some(roles) = c.roles.take() {
        let keep = |id: Option<String>| id.filter(|id| !elsewhere(id));
        let kept = ModelRoleIds {
            large: keep(roles.large),
            medium: keep(roles.medium),
            small: keep(roles.small),
        };
        let dropped = |role: &str| kept.set().all(|(r, _)| r != role);
        if c.subagent_role.as_deref().is_some_and(dropped) {
            c.subagent_role = None;
        }
        c.roles = (kept != ModelRoleIds::default()).then_some(kept);
    }
    if let Some(meta) = c.model_meta.take() {
        let kept: Vec<_> = meta.into_iter().filter(|x| !elsewhere(&x.model)).collect();
        c.model_meta = (!kept.is_empty()).then_some(kept);
    }
    c
}
