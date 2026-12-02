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
    CARD_LOOKUP_PER_DAY, CARD_LOOKUP_PER_MINUTE, CARD_LOOKUP_TOTAL_MS, CARD_LOOKUP_WALL_MS,
};
use aurora_registry::manifest::{Approval, Lookup};
use aurora_summary::template::{LookupResult, LookupResults, NotVerified, PlannedLookup};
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
    /// The path as received, with the instance base path.
    pub path: &'a str,
    /// The path below the base path.
    pub app_path: &'a str,
    /// The registration that serves the request, when it is served by one.
    pub serving: Option<&'a aurora_db::repo::gateway::InstanceHostRow>,
    /// The approval, once there is one (the re-read at release).
    pub approval_id: Option<Uuid>,
}

fn all(c: &CardLookups<'_>, why: NotVerified) -> LookupResults {
    c.planned
        .iter()
        .map(|p| (p.name.clone(), LookupResult::NotVerified(why)))
        .collect()
}

fn slug(why: NotVerified) -> &'static str {
    match why {
        NotVerified::Unreadable => "lookup_unreadable",
        NotVerified::TimedOut => "lookup_timed_out",
        NotVerified::Error => "lookup_error_status",
        NotVerified::Missing => "lookup_value_missing",
        NotVerified::TooLarge => "lookup_too_large",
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
                    let r = tokio::time::timeout(
                        Duration::from_millis(CARD_LOOKUP_WALL_MS),
                        self.one_lookup(c, &p.name, decl, target),
                    )
                    .await
                    .unwrap_or(Err((NotVerified::TimedOut, None)));
                    self.log_lookup(c, &p.name, target, started, &r);
                    match r {
                        Ok(v) => v,
                        Err((why, _)) => LookupResult::NotVerified(why),
                    }
                }
            };
            (p.name.clone(), r)
        });
        match tokio::time::timeout(
            Duration::from_millis(CARD_LOOKUP_TOTAL_MS),
            futures::future::join_all(work),
        )
        .await
        {
            Ok(done) => done.into_iter().collect(),
            Err(_) => all(c, NotVerified::TimedOut),
        }
    }

    /// One read. `Err` carries the reason and the status the app answered, when it did.
    async fn one_lookup(
        &self,
        c: &CardLookups<'_>,
        name: &str,
        decl: &Lookup,
        target: &str,
    ) -> Result<LookupResult, (NotVerified, Option<u16>)> {
        let fail = |why: NotVerified| (why, None);
        let Some(runner) = &self.card_runner else {
            return Err(fail(NotVerified::Unreadable));
        };
        let m = c.app;
        let conn0 = c.conn;
        // Only for the tool whose package declared it: the read must itself be a read tool of
        // this app that the connection's scopes cover (what an agent could read with it).
        let (path_part, query) = match target.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (target, None),
        };
        let allowed = apps::identify_tool(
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
        .is_some_and(|t| {
            !apps::tool_tags(m.app, t, Some(conn0)).write && !conn0.lacks_scopes_for(t)
        });
        if !allowed || conn0.reauth_required {
            return Err(fail(NotVerified::Unreadable));
        }
        // The path the upstream gets: the registration's base path, then the app path.
        let prefix = c.path.strip_suffix(c.app_path).unwrap_or_default();
        let mut new_path = format!("{prefix}{path_part}");
        let mut query = query.map(str::to_owned);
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
        let vars = exec.vars();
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
            Err(()) => return Err(fail(NotVerified::Unreadable)),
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
            return Err(fail(NotVerified::Unreadable));
        }
        let app_host = mechanisms::route::self_hosted_allowance(
            c.serving.filter(|_| m.instance),
            conn.instance_id,
            c.scheme,
            &up_host,
            c.port,
        );
        // (FIX-104) A credential placed in the address must not come back in the answer.
        let needles = inject::url_needles(
            exec.string_values().map(str::as_bytes),
            &new_path,
            query.as_deref(),
        );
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
        let body = runner.fetch(prepared, &needles).await.map_err(fail)?;
        match aurora_summary::template::read_takes(decl, &body) {
            LookupResult::Verified(v) => Ok(LookupResult::Verified(v)),
            LookupResult::NotVerified(why) => {
                let _ = name;
                Err(fail(why))
            }
        }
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
        r: &Result<LookupResult, (NotVerified, Option<u16>)>,
    ) {
        let (decision, status, code) = match r {
            Ok(_) => (RequestDecision::Allow, 200, None),
            Err((why, _)) => (RequestDecision::Error, 502, Some(slug(*why))),
        };
        let ctx = Ctx {
            identity: c.identity.clone(),
            lane: "mitm",
            method: "GET".to_owned(),
            host: c.host.to_owned(),
            path: format!(
                "{}{}",
                c.path.strip_suffix(c.app_path).unwrap_or_default(),
                target.split('?').next().unwrap_or_default()
            ),
            started,
            secret_id: None,
            decision,
            rule: None,
            injected: 1,
            app_id: Some(c.app.entry.app_id.clone()),
            tool_id: Some(format!("lookup:{name}")),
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
