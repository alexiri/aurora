//! (P6-CARD-1) The reads behind an approval card (`docs/06 §Approval holds`), made by the gateway
//! with the connection the held request would use.
//!
//! **The credential.** The hold builds its card before any credential is opened (step 8 comes
//! before step 11). A lookup needs the connection's credential, so this module opens it itself,
//! per lookup, and only for a request policy has already decided to ask about, on a connection
//! the agent was granted, for the tool whose package declared the lookup. It goes through the
//! functions the normal path uses (the instance and tenant guards, `ensure_fresh`,
//! `get_connection`, `inject_and_route`, `finalize_request`, the guarded `Upstream`), starts from
//! an empty header map (nothing of the agent's request is forwarded, only `Accept`), and keeps
//! the plaintext only for the length of one call: it is never put in a card, an error, a log row
//! or a span. A refresh that fails is "not verified", never an error to the agent.
//!
//! What a lookup may read is narrower than what the agent may: the path comes from the package's
//! template over validated values, the same host as the held request, `GET`, and it must be a
//! read tool of the same app that the connection's scopes cover.

use super::*;
use aurora_core::limits::{
    CARD_FIND_TOTAL_MS, CARD_FIND_WALL_MS, CARD_LOOKUP_PAGES_MAX, CARD_LOOKUP_PER_DAY,
    CARD_LOOKUP_PER_MINUTE, CARD_LOOKUP_TOTAL_MS, CARD_LOOKUP_WALL_MS,
};
use aurora_registry::manifest::lookup::page_target;
use aurora_registry::manifest::{Approval, Lookup};
use aurora_summary::template::{FindRead, LookupResult, LookupResults, NotVerified, PlannedLookup};
use http::{HeaderValue, Method};

/// What the reads of one card need to know about the held request.
pub(super) struct CardLookups<'a> {
    pub approval: &'a Approval,
    pub planned: Vec<PlannedLookup>,
    pub registry: &'a Arc<crate::snapshot::Loaded>,
    pub app: &'a apps::AppMatch<'a>,
    /// The connection the request would use.
    pub conn: &'a Arc<apps::ConnCand>,
    pub identity: &'a Arc<Ident>,
    pub scheme: crate::pipeline::Scheme,
    pub host: &'a str,
    pub port: u16,
    /// The registration that serves the request, when it is served by one.
    pub serving: Option<&'a aurora_db::repo::gateway::InstanceHostRow>,
    /// (P6-CARD-1 review) The registrations on the request's host, to identify the lookup's
    /// own path exactly as a request's.
    pub instances: &'a [aurora_db::repo::gateway::InstanceHostRow],
    /// The request was matched to a person-pinned server (no claim or registration serves it).
    pub own_server: bool,
    /// The approval, once there is one (the re-read at release).
    pub approval_id: Option<Uuid>,
    /// (FIX-380, C-1281) These are a tool's condition's reads: the values taken keep their JSON
    /// type in front, and the log names them `condition:<name>`.
    pub condition: bool,
}

impl CardLookups<'_> {
    /// (review, D-467) The registration's base path, put before every lookup path: read from the
    /// registration itself, never derived from the held request's path (which may be the base
    /// path alone).
    fn base_path(&self) -> &str {
        self.serving
            .and_then(|i| i.base_path.as_deref())
            .unwrap_or("")
    }
}

fn all(c: &CardLookups<'_>, why: NotVerified) -> LookupResults {
    c.planned
        .iter()
        .map(|p| (p.name.clone(), LookupResult::NotVerified(why)))
        .collect()
}

/// (P6-CARD-1 review) Whether the lookup's own address is served the way the held request is:
/// identified as a request's (D-74, D-231, D-275; the one function requests use), it is the
/// same host entry of the same app, under the same registration, with the lookup's path as its
/// app path; or, for a person-pinned server, no claim or registration serves it either. Else a
/// request to that address would carry another credential, or none, so the lookup sends nothing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn served_alike(
    snap: &aurora_registry::index::Snapshot,
    instances: &[repo::InstanceHostRow],
    host: &str,
    port: u16,
    full_path: &str,
    app_path: &str,
    held: &apps::AppMatch<'_>,
    serving: Option<&repo::InstanceHostRow>,
    own_server: bool,
) -> bool {
    let reg_read: aurora_registry::identify::RegRead<repo::InstanceHostRow> =
        |i| (i.app_id.as_str(), i.base_path.as_deref());
    match aurora_registry::identify::identify_request(
        snap, instances, reg_read, host, port, full_path,
    ) {
        None => own_server,
        Some(r) => {
            !own_server
                && std::ptr::eq(r.matched.entry, held.entry)
                && r.matched.instance == held.instance
                && r.app_path == app_path
                && r.instance.and_then(|ix| instances.get(ix)).map(|i| i.id)
                    == serving.map(|i| i.id)
        }
    }
}

/// (P6-CARD-1 review) What the read tool would refuse from an agent before anything else is
/// refused for the lookup too: a query string on a tool that sends none, a body its shape
/// check does not accept (a lookup has none).
pub(crate) fn read_tool_accepts(i: &apps::Identified<'_>, query: Option<&str>) -> bool {
    let (t, r) = (i.tool, i.route);
    // The route's checks hold beside the tool's, as on the request path.
    !((t.refuse_query || r.is_some_and(|r| r.refuse_query)) && query.is_some_and(|q| !q.is_empty()))
        && [t.body_check.as_ref(), r.and_then(|r| r.body_check.as_ref())]
            .into_iter()
            .flatten()
            .all(|bc| bc.violation(b"", false).is_none())
}

fn slug(why: NotVerified) -> &'static str {
    match why {
        NotVerified::Unreadable => "lookup_unreadable",
        NotVerified::TimedOut => "lookup_timed_out",
        NotVerified::Error => "lookup_error_status",
        NotVerified::Missing => "lookup_value_missing",
        NotVerified::TooLarge => "lookup_too_large",
        NotVerified::NoContext => "lookup_no_context",
        NotVerified::NotFound => "lookup_not_found",
        NotVerified::NotOpen => "lookup_not_open",
        NotVerified::TooMany => "lookup_list_too_long",
        NotVerified::TooLong => "lookup_text_too_long",
    }
}

/// The sentence of a `lookup_required` refusal. For an entry with context hints it says what to
/// send, in the package's own words. It tells apart only what the request itself shows (the
/// hints stated or not): what the app answered stays in the request log, so a refusal is no
/// way to ask the gateway about the app.
pub(crate) fn refusal(a: &Approval, results: &LookupResults) -> String {
    // (P6-CARD-4, D-551) Read, but longer than a card shows whole: said as it is, so the agent
    // can ask for less at once.
    if aurora_summary::template::only_too_long(a, results) {
        return format!(
            "This request was not sent and nobody was asked to approve it: the text it would apply is too long to show in full on an approval card (all of it together at most {} lines and {} KiB). Post smaller suggestions, or apply fewer at once.",
            aurora_core::limits::CARD_BLOCK_LINES_MAX,
            aurora_core::limits::CARD_BLOCK_BYTES_MAX / 1024,
        );
    }
    if a.hints.is_empty() {
        return "This request needs the app to confirm what it points at, and the gateway could not get that confirmation right now, so the request was not sent and nobody was asked to approve it. Retry shortly; if it keeps failing, tell the user that the app could not be checked.".to_owned();
    }
    let header = a
        .hints
        .keys()
        .map(|n| format!("{n}=<{n}>"))
        .collect::<Vec<_>>()
        .join("; ");
    let where_ = a
        .hints
        .iter()
        .map(|(n, h)| format!("{n} is {}", h.description.trim_end_matches('.')))
        .collect::<Vec<_>>()
        .join(", and ");
    let unstated = results
        .values()
        .any(|r| matches!(r, LookupResult::NotVerified(NotVerified::NoContext)));
    if unstated {
        format!(
            "This request was not sent: it does not say, in a form that can be used, where to find what it points at, so what it would do cannot be shown. Send it again with exactly one header `X-Aurora-Context: {header}`, where {where_}."
        )
    } else {
        format!(
            "This request was not sent: what it points at could not be confirmed where its header `X-Aurora-Context: {header}` says to look ({where_}). Check that the header names the right place and that everything the request names is listed there and still open, then send it again. If it is right and this keeps happening, tell the user that it could not be checked."
        )
    }
}

/// (P6-GL2-2) The code a request is refused with when its card cannot show it in full: a raw
/// card's body that is not shown whole is `tool_body_refused`.
pub(crate) fn unshown_code(why: &aurora_summary::template::Unshown) -> &'static str {
    match why {
        aurora_summary::template::Unshown::BodyRefused(_) => "tool_body_refused",
        aurora_summary::template::Unshown::TooManyRefs(_) => "push_too_many_refs",
        _ => "card_text_not_whole",
    }
}

/// (FIX-331, D-555) The sentence of a request whose card cannot show a value in full.
pub(crate) fn unshown_refusal(why: &aurora_summary::template::Unshown) -> String {
    use aurora_summary::template::Unshown;
    match why {
        Unshown::TooLong(label) => format!(
            "This request was not sent and nobody was asked to approve it: \"{label}\" is too long to show in full on an approval card (all long texts of one card together at most {} lines and {} KiB). Shorten it, or ask for less at once, then send it again.",
            aurora_core::limits::CARD_BLOCK_LINES_MAX,
            aurora_core::limits::CARD_BLOCK_BYTES_MAX / 1024,
        ),
        Unshown::BodyRefused(_) => "A person has to be able to read everything this request sends before it goes. This one has a part that cannot be shown whole (a file or form upload, a compressed or very long body, or a body read two ways). Send it as a short JSON body or use a named operation.".to_owned(),
        Unshown::TooManyRefs(count) => format!(
            "This push changes {count} branches or tags, and a person can be shown at most {} before approving, so none of it was sent. Push fewer at once (one branch per push is the safest) and try again.",
            aurora_core::limits::CARD_PUSH_REFS_MAX,
        ),
        Unshown::Unread(label) => format!(
            "This request was not sent and nobody was asked to approve it: \"{label}\" cannot be read for certain from the request, so an approval card could not show it. Send one JSON body with `Content-Type: application/json`, each name once, no longer than {} KiB in all (split a larger change into several smaller requests).",
            aurora_core::limits::APPROVAL_WHOLE_BODY_PEEK / 1024,
        ),
    }
}

/// The reason a result is logged under when a read was answered but does not back the card.
fn shortfall(r: &LookupResult) -> Option<NotVerified> {
    match r {
        LookupResult::Verified(_) => None,
        LookupResult::NotVerified(w) => Some(*w),
        LookupResult::Each(items) => items.iter().find_map(|i| i.result.as_ref().err().copied()),
    }
}

impl PolicyHandler {
    /// Runs every planned lookup of the card together; each ends as verified values or a reason.
    pub(super) async fn card_lookups(&self, c: &CardLookups<'_>) -> LookupResults {
        let work = c.planned.iter().map(|p| async move {
            let r = match (&p.target, c.approval.lookups.get(&p.name)) {
                (Err(why), _) => LookupResult::NotVerified(*why),
                (Ok(_), None) => LookupResult::NotVerified(NotVerified::Unreadable),
                (Ok(target), Some(decl)) => {
                    let started = Instant::now();
                    let wall = if decl.find.is_some() {
                        CARD_FIND_WALL_MS
                    } else {
                        CARD_LOOKUP_WALL_MS
                    };
                    let r = tokio::time::timeout(
                        Duration::from_millis(wall),
                        self.one_lookup(c, &p.name, decl, target, &p.wanted),
                    )
                    .await
                    // It may have been sent: the row says a credential may have gone out.
                    .unwrap_or(Err((NotVerified::TimedOut, true)));
                    let logged = match &r {
                        Ok(v) => shortfall(v).map_or(Ok(()), |why| Err((why, true))),
                        Err(e) => Err(*e),
                    };
                    self.log_lookup(c, &p.name, target, started, logged);
                    match r {
                        Ok(v) => v,
                        Err((why, _)) => LookupResult::NotVerified(why),
                    }
                }
            };
            (p.name.clone(), r)
        });
        let total = if c.approval.lookups.values().any(|l| l.find.is_some()) {
            CARD_FIND_TOTAL_MS
        } else {
            CARD_LOOKUP_TOTAL_MS
        };
        match tokio::time::timeout(
            Duration::from_millis(total),
            futures::future::join_all(work),
        )
        .await
        {
            Ok(done) => done.into_iter().collect(),
            Err(_) => all(c, NotVerified::TimedOut),
        }
    }

    /// One lookup: one read, or for a `find` lookup the pages of its list. `Err` carries the
    /// reason and whether a request was sent (with the credential).
    async fn one_lookup(
        &self,
        c: &CardLookups<'_>,
        name: &str,
        decl: &Lookup,
        target: &str,
        wanted: &[String],
    ) -> Result<LookupResult, (NotVerified, bool)> {
        let fail = |why: NotVerified| (why, false);
        let Some(runner) = &self.card_runner else {
            return Err(fail(NotVerified::Unreadable));
        };
        let m = c.app;
        let conn0 = c.conn;
        // (P6-CARD-3) A `find` lookup reads its list page by page; each page is this request
        // with its own paging parameters.
        let mut find = match &decl.find {
            None => None,
            Some(_) => {
                Some(FindRead::new(decl, wanted).ok_or_else(|| fail(NotVerified::Unreadable))?)
            }
        };
        let page_of = |n: u32| match &decl.find {
            Some(f) => page_target(target, &f.pages, n),
            None => target.to_owned(),
        };
        let first = page_of(1);
        // Only for the tool whose package declared it: the read must itself be a read tool of
        // this app that the connection's scopes cover (what an agent could read with it).
        let (path_part, query) = match first.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (first.as_str(), None),
        };
        // The path the upstream gets: the registration's base path, then the app path.
        let new_path = format!("{}{path_part}", c.base_path());
        // (review) Served by the very host entry and registration that serve the held request,
        // so the credential goes nowhere a request with this path would not take it.
        if !served_alike(
            &c.registry.snapshot,
            c.instances,
            c.host,
            c.port,
            &new_path,
            path_part,
            m,
            c.serving,
            c.own_server,
        ) {
            return Err(fail(NotVerified::Unreadable));
        }
        // (review) A path the gateway answers itself (a token endpoint it intercepts) is never sent.
        if m.entry
            .intercept
            .as_ref()
            .is_some_and(|i| mechanisms::intercept::matches(i, &Method::GET, path_part))
        {
            return Err(fail(NotVerified::Unreadable));
        }
        let allowed = apps::identify_route(
            m,
            c.host,
            c.port,
            path_part,
            query,
            "GET",
            b"",
            false,
            &[],
            conn0.connect_method.as_deref(),
        )
        .is_some_and(|i| {
            !apps::route_tags(m.app, &i, Some(conn0)).write
                && !aurora_registry::identify::scope_missing(i.scopes(), &conn0.scopes)
                && read_tool_accepts(&i, query)
        });
        if !allowed || conn0.reauth_required {
            return Err(fail(NotVerified::Unreadable));
        }
        let on_instance = c.serving.map(|i| i.id).filter(|_| m.instance);
        if mechanisms::route::instance_guard(
            conn0.instance_id,
            conn0.instance_host.as_deref(),
            conn0.instance_base_path.as_deref(),
            on_instance,
            c.host,
            &new_path,
        )
        .is_err()
        {
            return Err(fail(NotVerified::Unreadable));
        }
        if let Some(t) = &m.entry.tenant
            && mechanisms::route::tenant_guard(t, conn0.tenant_host.as_deref(), c.host).is_err()
        {
            return Err(fail(NotVerified::Unreadable));
        }
        // A read is a read with the connection's credential: it counts against the connection.
        if !self
            .rate
            .take_lookup(conn0.id, CARD_LOOKUP_PER_MINUTE, CARD_LOOKUP_PER_DAY)
            .await
        {
            return Err(fail(NotVerified::Unreadable));
        }
        let Some(_place) = runner.place().await else {
            return Err(fail(NotVerified::Unreadable));
        };
        let pkg_ctx: &[String] = c
            .registry
            .snapshot
            .packages
            .iter()
            .find(|p| p.package_id == m.app.package_id)
            .map_or(&[], |p| p.context.as_slice());
        let cmap = self.context_map(c.identity, conn0, pkg_ctx).await;
        // 10. token freshness, as for a request (no account-health line: a failure here is
        // only "not verified").
        let refreshed;
        let conn: &Arc<apps::ConnCand> = match &self.tokens {
            Some(t) if TokenManager::applies(m.app, conn0.connect_method.as_deref()) => {
                match t.ensure_fresh(c.registry, conn0, &cmap, false).await {
                    Ok(fresh) => {
                        refreshed = Arc::new(fresh);
                        &refreshed
                    }
                    Err(_) => return Err(fail(NotVerified::Unreadable)),
                }
            }
            _ => conn0,
        };
        let raw = self
            .plaintext
            .get_connection(conn)
            .await
            .map_err(|_| fail(NotVerified::Unreadable))?;
        let exec = Exec::new(m.app, pkg_ctx, conn, raw.expose(), cmap)
            .ok_or_else(|| fail(NotVerified::Unreadable))?;
        // (FIX-339) A token the app's package refuses reads nothing for a card either.
        let served = refuse::Served {
            registry: c.registry,
            instances: c.instances,
            scheme: c.scheme,
            host: c.host,
            port: c.port,
            serving: c.serving.filter(|_| m.instance),
        };
        if self
            .scope_gate()
            .allow(m.app, &served, conn, &exec)
            .await
            .is_err()
        {
            return Err(fail(NotVerified::Unreadable));
        }
        let vars = exec.vars();
        let pages = if decl.find.is_some() {
            CARD_LOOKUP_PAGES_MAX
        } else {
            1
        };
        let max = decl.response_max();
        for n in 1..=pages {
            let sent_before = n > 1;
            // Every page is a read of its own with the credential: counted and logged as one.
            if sent_before
                && !self
                    .rate
                    .take_lookup(conn0.id, CARD_LOOKUP_PER_MINUTE, CARD_LOOKUP_PER_DAY)
                    .await
            {
                return Err((NotVerified::Unreadable, false));
            }
            let started = Instant::now();
            let target = page_of(n);
            let mut new_path = new_path.clone();
            let mut query = target.split_once('?').map(|(_, q)| q.to_owned());
            // Nothing of the agent's request is forwarded.
            let mut headers = HeaderMap::new();
            headers.insert(
                http::header::ACCEPT,
                HeaderValue::from_static("application/json"),
            );
            headers.insert(
                http::header::ACCEPT_ENCODING,
                HeaderValue::from_static("identity"),
            );
            let mut up_host = c.host.to_owned();
            match inject_and_route(m.entry, &vars, &mut headers, &mut new_path, &mut query) {
                Ok(Some(h)) => up_host = h,
                Ok(None) => {}
                Err(()) => return Err((NotVerified::Unreadable, false)),
            }
            if finalize_request(
                m.entry,
                &vars,
                &Method::GET,
                &up_host,
                c.port,
                c.scheme,
                &new_path,
                query.as_deref(),
                &mut headers,
            )
            .is_err()
            {
                return Err((NotVerified::Unreadable, false));
            }
            let app_host = mechanisms::route::self_hosted_allowance(
                c.serving.filter(|_| m.instance),
                conn.instance_id,
                c.scheme,
                &up_host,
                c.port,
            );
            // (FIX-104) A credential placed in the address must not come back in the answer;
            // and (review) since the answer is shown to approvers, not to the connection's own
            // agent, no secret value in any form (raw, percent-encoded, base64, `user:secret`)
            // may either, as for a person-pinned server's answers (D-275).
            let mut needles = inject::url_needles(
                exec.string_values().map(str::as_bytes),
                &new_path,
                query.as_deref(),
            );
            for s in inject::secret_needles(exec.secret_values(m.app), exec.credential("username"))
            {
                if !needles.contains(&s) {
                    needles.push(s);
                }
            }
            let prepared = PreparedRequest {
                scheme: c.scheme,
                host: up_host,
                port: c.port,
                method: Method::GET,
                path: new_path,
                query,
                headers,
                upgrade: None,
                body: crate::empty_body(),
                hook: None,
                response_headers: HeaderMap::new(),
                retry: None,
                ldap: None,
                link: None,
                app_host,
            };
            let body = tokio::time::timeout(
                Duration::from_millis(CARD_LOOKUP_WALL_MS),
                runner.fetch(prepared, &needles, max),
            )
            .await
            .unwrap_or(Err(NotVerified::TimedOut))
            .map_err(|why| (why, true))?;
            let Some(read) = find.as_mut() else {
                let read = if c.condition {
                    aurora_summary::template::read_typed_takes(decl, &body)
                } else {
                    aurora_summary::template::read_takes(decl, &body)
                };
                return match read {
                    LookupResult::NotVerified(why) => Err((why, true)),
                    verified => Ok(verified),
                };
            };
            if read.page(&body).map_err(|why| (why, true))? || n == pages {
                break;
            }
            // The row of this page; the last page's is written with the lookup's result.
            self.log_lookup(c, name, &target, started, Ok(()));
        }
        find.map(FindRead::finish)
            .ok_or((NotVerified::Unreadable, false))
    }

    /// The request-log row of one read: a gateway-made `GET` (lane `mitm`, tool `lookup:<name>`,
    /// which no package tool id can be: ids hold no colon), not an agent request. Its approval
    /// is the one the re-read at release belongs to; at the hold there is none yet.
    fn log_lookup(
        &self,
        c: &CardLookups<'_>,
        name: &str,
        target: &str,
        started: Instant,
        r: Result<(), (NotVerified, bool)>,
    ) {
        // (review) `injected` says whether the credential left the gateway: a lookup stopped
        // before sending (no read tool, another destination, a limit) injected nothing.
        let (decision, status, code, sent) = match r {
            Ok(()) => (RequestDecision::Allow, 200, None, true),
            Err((why, sent)) => (RequestDecision::Error, 502, Some(slug(why)), sent),
        };
        let ctx = Ctx {
            identity: c.identity.clone(),
            lane: "mitm",
            method: "GET".to_owned(),
            host: c.host.to_owned(),
            path: format!(
                "{}{}",
                c.base_path(),
                target.split('?').next().unwrap_or_default()
            ),
            started,
            secret_id: None,
            decision,
            rule: None,
            injected: i16::from(sent),
            app_id: Some(c.app.entry.app_id.clone()),
            tool_id: Some(format!(
                "{}:{name}",
                if c.condition { "condition" } else { "lookup" }
            )),
            route_id: None,
            llm_model: None,
            connection_id: Some(c.conn.id),
            counter_fallback: false,
            approval_id: c.approval_id,
            resumed: false,
        };
        self.log
            .record(ctx.row(status, (status == 200).then_some(200), code));
    }
}

#[cfg(test)]
mod route_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use aurora_registry::manifest::ToolItem;

    /// The route's own query refusal and body check hold for a lookup beside the tool's.
    #[test]
    fn a_lookup_obeys_the_checks_of_the_route_it_would_take() {
        let tool: ToolItem = serde_json::from_value(serde_json::json!({
            "id": "t", "name": "t", "host": "h", "path": "/**", "methods": ["GET"],
            "graphql": null, "git": null,
            "routes": [
                {"id": "open", "path": "/open"},
                {"id": "noquery", "path": "/noquery", "refuse_query": true},
                {"id": "shaped", "path": "/shaped", "body_check": {"refuse_keys": ["x"]}}
            ]
        }))
        .unwrap();
        let at = |n: usize| apps::Identified {
            tool: &tool,
            route: tool.routes.get(n),
            route_id: tool.routes[n].id.as_deref().unwrap(),
        };
        assert!(read_tool_accepts(&at(0), Some("q=1")));
        assert!(read_tool_accepts(&at(1), None));
        assert!(!read_tool_accepts(&at(1), Some("q=1")));
        assert!(!read_tool_accepts(&at(2), None));
    }
}
