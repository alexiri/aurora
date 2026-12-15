//! Permission-widening diff (09 §10). Widening needs instance-admin approval;
//! an empty result means the upgrade auto-activates. First install is always
//! approval-gated by the caller (diff against an empty manifest is not needed).
//!
//! Comparison is by exact (lowercased for hosts) string: a different egress
//! pattern, even if narrower, counts as new (conservative).
use std::collections::{BTreeMap, BTreeSet};

mod tools;

use crate::claims::{claim_key, rule_fingerprint, static_hosts};
use crate::manifest::{App, Hook, HostRule, INSTANCE_HOST, Manifest, UrlOrTemplate};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Widening {
    Hook(Hook),
    Egress {
        hook: Hook,
        host: String,
    },
    Context(String),
    HostClaim(String),
    /// New zone used by `tenant`, `rewrite_host` or a templated `token_url`.
    Zone(String),
    /// (P4-GSL, D-149) a new or changed `library` block on this app id: "can serve a skill
    /// library: reads repository files from <request_host>".
    Library {
        app: String,
        host: String,
    },
    /// (FIX-107, SEC-17) a static OAuth token endpoint on a host the installed version did not
    /// use: the next refresh posts every connection's refresh token and the client secret there.
    TokenHost(String),
    /// (D-251) a new or changed `ldap` block on this app id: "can read directory entries from
    /// <server>:<port> under <base_dn>"; a wider attribute list or entry cap counts too.
    Directory {
        app: String,
        server: String,
        base_dn: String,
    },
    /// (P6-CARD-1) a new or changed approval lookup: "reads <get> on <app> with the connection to
    /// fill the card of <tool>". The path is the lookup's `get` template as declared.
    Lookup {
        app: String,
        tool: String,
        lookup: String,
        get: String,
        /// (review) The pointers of the answer the card shows, in `take` name order: what an
        /// admin approves the gateway to read and show, not only where.
        take: Vec<String>,
    },
    /// (FIX-339, SEC-195) something the installed version refused for this app is no longer
    /// refused: a request header or parameter, or tokens with a scope. `what` says which.
    Refusal {
        app: String,
        what: String,
    },
    /// (FIX-344) The app no longer sets `grants.block_untooled`: requests that match no tool are
    /// sent under a full grant.
    Untooled {
        app: String,
    },
    /// (FIX-344) The app no longer sets `grants.custom_only`: full access grants are allowed.
    FullGrants {
        app: String,
    },
    /// (FIX-344) A new app (not in the installed version) with its tools. A renamed app counts
    /// as removed and added.
    NewApp {
        app: String,
        read: usize,
        write: usize,
    },
    /// (FIX-344) A new tool of an app the installed version has. A renamed tool is new.
    NewTool {
        app: String,
        tool: String,
        write: bool,
    },
    /// (FIX-344) A tool moved from the write group to the read group.
    ReadGroup {
        app: String,
        tool: String,
    },
    /// (FIX-344) A tool the package asked about by default no longer does.
    AskDefault {
        app: String,
        tool: String,
    },
    /// (P6-GL2-2) A tool lost `default: off` (every whole-connection allow covers it now) or
    /// `approval: always` (a rule that names it allows it now). `what` says which.
    DefaultWidened {
        app: String,
        tool: String,
        what: String,
    },
    /// (P6-GL2-2) A role of the app lists a tool it did not: grants of the role reach further.
    RoleGainsTool {
        app: String,
        role: String,
        tool: String,
    },
    /// (P6-GL2-2) The app has a role the installed version did not.
    RoleAdded {
        app: String,
        role: String,
    },
    /// (FIX-344) A tool's body check is dropped, or accepts a body it refused.
    BodyCheck {
        app: String,
        tool: String,
        dropped: bool,
    },
    /// (FIX-344) A tool no longer refuses a query string.
    QueryCheck {
        app: String,
        tool: String,
    },
    /// (FIX-344) A tool no longer requires its body to be sent as JSON.
    JsonOnly {
        app: String,
        tool: String,
    },
    /// (FIX-344) A tool no longer keeps all of its answer's other members from the agent.
    Projection {
        app: String,
        tool: String,
    },
    /// (FIX-344) A tool matches requests it did not before; `what` says how.
    ToolReach {
        app: String,
        tool: String,
        what: String,
    },
    /// (P6-GL2-1) A tool takes a request shape it did not: a route with an id the tool's old
    /// version had none of. `from` is the old tool whose id the route took, if any.
    RouteAdded {
        app: String,
        tool: String,
        route: String,
        from: Option<String>,
    },
    /// (FIX-344) A tool covers fewer requests (or is gone) while what it left can still be sent,
    /// so rules and checks that named it no longer meet those requests.
    ToolEscape {
        app: String,
        tool: String,
        removed: bool,
    },
    /// (FIX-344) A row of a tool's approval card is gone or reads something else; `row` `None`
    /// means the tool has no card of its own any more.
    CardRow {
        app: String,
        tool: String,
        row: Option<String>,
    },
    /// (FIX-344) A row the card showed whole is cut again.
    CardCut {
        app: String,
        tool: String,
        row: String,
    },
    /// (FIX-344) A card whose unverifiable lookup refused the request now only asks about it.
    CardRequired {
        app: String,
        tool: String,
    },
    /// (FIX-342) A card no longer warns about files it did: `path` is the pattern, `kind` what
    /// the warning was about.
    CardWarning {
        app: String,
        tool: String,
        kind: String,
        path: String,
    },
    /// (FIX-344) A host rule both versions claim treats requests and credentials differently
    /// (`inject`, `tenant`, `rewrite_host`, `finalize`, `transform`, `intercept`,
    /// `passthrough`); `host` is the claim's host, with its path prefix if it has one.
    HostRule {
        app: String,
        host: String,
    },
    /// (FIX-344) The default server of an app with instances moved: connections on it follow.
    DefaultHost {
        app: String,
        was: String,
        now: String,
    },
    /// (FIX-344) A host the app's `agent.default_blocklist` blocked is no longer listed.
    Blocklist {
        app: String,
        host: String,
    },
    /// (FIX-344) A tool refuses fewer connections for lacking a scope.
    Scopes {
        app: String,
        tool: String,
    },
    /// (FIX-380, C-1281) A tool's condition is gone or weaker: a request it refused is sent
    /// now. `what` says how (removed, a comparison dropped or changed, a read changed).
    Condition {
        app: String,
        tool: String,
        what: String,
    },
}

/// Lowercase host of a static `https://` URL (no port, userinfo or path); `None` for templates
/// and the `{instance}` placeholder.
pub fn static_url_host(u: &str) -> Option<String> {
    let rest = u.strip_prefix("https://")?;
    let auth = rest.split(['/', '?', '#']).next()?;
    let auth = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    let host = auth.rsplit_once(':').map_or(auth, |(h, _)| h);
    (!host.is_empty() && !host.contains(['{', '}'])).then(|| host.to_ascii_lowercase())
}

fn token_hosts(m: &Manifest) -> BTreeSet<String> {
    let mut s: BTreeSet<String> = m
        .permissions
        .token_hosts
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    for c in &m.oauth_clients {
        if let UrlOrTemplate::Url(u) = &c.token_url
            && let Some(h) = static_url_host(u)
        {
            s.insert(h);
        }
    }
    s
}

fn zones(m: &Manifest) -> BTreeSet<String> {
    let mut z = BTreeSet::new();
    for c in &m.oauth_clients {
        if let UrlOrTemplate::Templated(t) = &c.token_url {
            z.insert(t.zone.to_ascii_lowercase());
        }
    }
    for h in m.apps.iter().flat_map(|a| &a.hosts) {
        if let Some(t) = &h.tenant {
            z.insert(t.zone.to_ascii_lowercase());
        }
        if let Some(r) = &h.rewrite_host {
            z.insert(r.zone.to_ascii_lowercase());
        }
    }
    z
}

/// What a rule claims, as `(claim key, the host in words)`: its own matcher and, for an
/// `{instance}` rule, the app's default server and presets.
fn rule_keys<'a>(app: &'a App, r: &'a HostRule) -> impl Iterator<Item = (String, String)> + 'a {
    let prefix = r.matcher.path_prefix.as_deref();
    let own = r.matcher.host.as_str();
    std::iter::once(own)
        .chain(static_hosts(app, r).filter(move |h| *h != own))
        .map(move |host| {
            let shown = if host == INSTANCE_HOST {
                "the app's registered servers"
            } else {
                host
            };
            (
                claim_key(host, prefix),
                format!("{shown}{}", prefix.filter(|p| *p != "/").unwrap_or("")),
            )
        })
}

fn claim_keys(m: &Manifest) -> BTreeSet<String> {
    m.apps
        .iter()
        .flat_map(|a| a.hosts.iter().flat_map(move |r| rule_keys(a, r)))
        .map(|(key, _)| key)
        .collect()
}

/// Rules over a claim both versions hold that do something else with its requests. A claim is
/// compared with the same app's; a named host another app held before, with that app's.
fn host_rules(old: &Manifest, new: &Manifest, out: &mut Vec<Widening>) {
    for a in &new.apps {
        for r in &a.hosts {
            for (key, shown) in rule_keys(a, r) {
                let held: Vec<(&App, &HostRule)> = old
                    .apps
                    .iter()
                    .flat_map(|o| o.hosts.iter().map(move |x| (o, x)))
                    .filter(|(o, x)| rule_keys(o, x).any(|(k, _)| k == key))
                    .collect();
                let own = held.iter().any(|(o, _)| o.about.id == a.about.id);
                // Every app with instances claims `{instance}`: another's says nothing.
                if !own && key.starts_with(INSTANCE_HOST) {
                    continue;
                }
                let mut before = held
                    .iter()
                    .filter(|(o, _)| !own || o.about.id == a.about.id)
                    .peekable();
                let now = rule_fingerprint(&key, r);
                if before.peek().is_some() && !before.any(|(_, x)| rule_fingerprint(&key, x) == now)
                {
                    out.push(Widening::HostRule {
                        app: a.about.id.clone(),
                        host: shown,
                    });
                }
            }
        }
    }
}

/// (docs/09 §10 The mapping) For each tool of `new`, the tools of `old` whose id equals one of
/// its route ids: what a conversion of rules and grants that named the old tools maps to the new
/// tool. Pure; a tool keeps itself (an old-style tool's route id is its id). `replaces` extends
/// it in P6-GL2-2.
#[must_use]
pub fn old_tools_of(new: &Manifest, old: &Manifest) -> BTreeMap<String, BTreeSet<String>> {
    let tools = |m: &Manifest| -> Vec<crate::manifest::ToolItem> {
        m.apps
            .iter()
            .filter_map(|a| a.tools.as_ref())
            .flat_map(|t| [&t.read, &t.write])
            .flatten()
            .flat_map(|g| g.items.iter().cloned())
            .collect()
    };
    let before: BTreeSet<String> = tools(old).into_iter().map(|t| t.id).collect();
    tools(new)
        .into_iter()
        .map(|t| {
            let from = t
                .routes_effective()
                .map(|r| r.id().to_owned())
                .chain(t.replaces.iter().cloned())
                .filter(|id| before.contains(id))
                .collect();
            (t.id.clone(), from)
        })
        .collect()
}

pub fn widens(old: &Manifest, new: &Manifest) -> Vec<Widening> {
    let mut out = Vec::new();
    for h in &new.permissions.hooks {
        if !old.permissions.hooks.contains(h) {
            out.push(Widening::Hook(*h));
        }
    }
    for (hook, hosts) in &new.permissions.egress {
        let had: BTreeSet<String> = old
            .permissions
            .egress
            .get(hook)
            .into_iter()
            .flatten()
            .map(|h| h.to_ascii_lowercase())
            .collect();
        for host in hosts {
            let host = host.to_ascii_lowercase();
            if !had.contains(&host) {
                out.push(Widening::Egress { hook: *hook, host });
            }
        }
    }
    for c in &new.permissions.context {
        if !old.permissions.context.contains(c) {
            out.push(Widening::Context(c.clone()));
        }
    }
    let old_keys = claim_keys(old);
    out.extend(
        claim_keys(new)
            .difference(&old_keys)
            .cloned()
            .map(Widening::HostClaim),
    );
    host_rules(old, new, &mut out);
    let old_zones = zones(old);
    out.extend(
        zones(new)
            .difference(&old_zones)
            .cloned()
            .map(Widening::Zone),
    );
    let old_th = token_hosts(old);
    out.extend(
        token_hosts(new)
            .difference(&old_th)
            .cloned()
            .map(Widening::TokenHost),
    );
    for a in &new.apps {
        let Some(lib) = &a.library else { continue };
        let same = old
            .apps
            .iter()
            .find(|o| o.about.id == a.about.id)
            .and_then(|o| o.library.as_ref())
            .is_some_and(|o| o == lib);
        if !same {
            out.push(Widening::Library {
                app: a.about.id.clone(),
                host: lib.request_host.clone(),
            });
        }
    }
    for a in &new.apps {
        let Some(l) = &a.ldap else { continue };
        let old_l = old
            .apps
            .iter()
            .find(|o| o.about.id == a.about.id)
            .and_then(|o| o.ldap.as_ref());
        // Anything but an identical or narrower block (same server, port and base; a subset of
        // the attributes; no larger cap) is a widening.
        let narrower = old_l.is_some_and(|o| {
            o.server.eq_ignore_ascii_case(&l.server)
                && o.port == l.port
                && o.base_dn.eq_ignore_ascii_case(&l.base_dn)
                && l.max_entries <= o.max_entries
                && l.attributes
                    .iter()
                    .all(|x| o.attributes.iter().any(|y| y.eq_ignore_ascii_case(x)))
        });
        if !narrower {
            out.push(Widening::Directory {
                app: a.about.id.clone(),
                server: format!("{}:{}", l.server.to_ascii_lowercase(), l.port),
                base_dn: l.base_dn.clone(),
            });
        }
    }
    // (P6-CARD-1) A lookup is a read the gateway makes for the package with the person's own
    // connection. Anything but an identical declaration of the same name on the same entry
    // (the variables and what is taken included: they decide what is read and shown) is new.
    for a in &new.apps {
        let old_app = old.apps.iter().find(|o| o.about.id == a.about.id);
        for (tool, ap) in &a.approvals {
            for (name, l) in &ap.lookups {
                let same = old_app
                    .and_then(|o| o.approvals.get(tool))
                    .is_some_and(|o| {
                        // (P6-CARD-3) So is what a hint its `get` uses may say: it decides what
                        // is read too (the words describing it do not).
                        o.lookups.get(name) == Some(l)
                            && ap.hints.iter().all(|(h, now)| {
                                !l.get.contains(&format!("{{hint.{h}}}"))
                                    || o.hints.get(h).is_some_and(|was| was.pattern == now.pattern)
                            })
                    });
                if !same {
                    out.push(Widening::Lookup {
                        app: a.about.id.clone(),
                        tool: tool.clone(),
                        lookup: name.clone(),
                        get: l.get.clone(),
                        take: l.take.values().cloned().collect(),
                    });
                }
            }
        }
    }
    // (FIX-380, C-1281) A condition's lookups are reads the gateway makes with the connection,
    // listed as a card's are. A condition that is gone, or no longer requires everything it did
    // (the same comparison, over the same reads), widens access: requests it refused go through.
    for a in &new.apps {
        let old_app = old.apps.iter().find(|o| o.about.id == a.about.id);
        for (tool, c) in &a.conditions {
            let was = old_app.and_then(|o| o.conditions.get(tool));
            for (name, l) in &c.lookups {
                if was.and_then(|w| w.lookups.get(name)) != Some(l) {
                    out.push(Widening::Lookup {
                        app: a.about.id.clone(),
                        tool: tool.clone(),
                        lookup: name.clone(),
                        get: l.get.clone(),
                        take: l.take.values().cloned().collect(),
                    });
                }
            }
        }
        let Some(o) = old_app else { continue };
        let tool_kept = |tool: &str| {
            a.tools.as_ref().is_some_and(|t| {
                [&t.read, &t.write]
                    .into_iter()
                    .flatten()
                    .any(|g| g.items.iter().any(|i| i.id == tool))
            })
        };
        for (tool, was) in &o.conditions {
            if !tool_kept(tool) {
                continue;
            }
            let what = match a.conditions.get(tool) {
                None => Some("the condition is removed".to_owned()),
                Some(now) => was
                    .require
                    .iter()
                    .find(|r| {
                        // Kept: the same comparison, over reads that are exactly the old ones.
                        !now.require.iter().any(|n| n.equal == r.equal)
                            || r.equal.iter().any(|side| {
                                let lookup = side.split_once('.').map(|(l, _)| l);
                                lookup.is_some_and(|l| now.lookups.get(l) != was.lookups.get(l))
                            })
                    })
                    .map(|r| format!("`{} = {}` is no longer required", r.equal[0], r.equal[1])),
            };
            if let Some(what) = what {
                out.push(Widening::Condition {
                    app: a.about.id.clone(),
                    tool: tool.clone(),
                    what,
                });
            }
        }
    }
    for a in &new.apps {
        let Some(was) = old.apps.iter().find(|o| o.about.id == a.about.id) else {
            let (read, write) = tools::counts(a);
            out.push(Widening::NewApp {
                app: a.about.id.clone(),
                read,
                write,
            });
            continue;
        };
        out.extend(
            crate::manifest::refuse::dropped(was, a)
                .into_iter()
                .map(|what| Widening::Refusal {
                    app: a.about.id.clone(),
                    what,
                }),
        );
        tools::loosened(was, a, &mut out);
        // (P6-GL2-2) A role is the way a grant reaches a tool: a tool added to a role widens
        // the grants that name it; a new role is listed so the review shows what can be picked.
        for r in &a.roles {
            match was.roles.iter().find(|o| o.id == r.id) {
                None => out.push(Widening::RoleAdded {
                    app: a.about.id.clone(),
                    role: r.id.clone(),
                }),
                Some(o) => out.extend(r.tools.iter().filter(|t| !o.tools.contains(t)).map(|t| {
                    Widening::RoleGainsTool {
                        app: a.about.id.clone(),
                        role: r.id.clone(),
                        tool: t.clone(),
                    }
                })),
            }
        }
    }
    out.sort();
    out.dedup();
    out
}
