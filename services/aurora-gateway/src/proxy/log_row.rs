//! The request-log row of a decided request that a closed tunnel drops.

use super::tunnel::Held;
use crate::Body;
use crate::pipeline::{AnswerFilter, Outcome, PostHook};
use crate::seclink::Report;
use aurora_core::ApiError;
use http::{HeaderMap, Response, StatusCode};
use std::sync::Arc;

/// Wraps what writes the row of a request the handler decided to forward: its hook, or the
/// report of a secret-link or webhook request. Dropped unused while the tunnel is closed, either
/// records the refusal, so that the row (with its approval) is not lost.
pub(super) fn watch(outcome: Outcome, held: &Arc<Held>) -> Outcome {
    match outcome {
        Outcome::Forward(mut p) => {
            p.link = p.link.map(|mut link| {
                link.report = Box::new(WatchedReport {
                    report: Some(link.report),
                    held: held.clone(),
                });
                link
            });
            p.hook = p.hook.map(|hook| {
                Box::new(Watched {
                    hook: Some(hook),
                    held: held.clone(),
                }) as Box<dyn PostHook>
            });
            Outcome::Forward(p)
        }
        respond => respond,
    }
}

/// The report of a secret-link or webhook request as a hook, for an answer that ends the request
/// before the lane runs.
pub(super) struct ReportRow(pub(super) Box<dyn Report>);

impl PostHook for ReportRow {
    fn on_response(self: Box<Self>, _: StatusCode, _: &HeaderMap) -> Option<Response<Body>> {
        None
    }

    fn on_error(self: Box<Self>, err: &ApiError) {
        self.0.finish(err.status().as_u16(), None, Some(err.code()));
    }
}

struct WatchedReport {
    report: Option<Box<dyn Report>>,
    held: Arc<Held>,
}

impl Report for WatchedReport {
    fn finish(mut self: Box<Self>, status: u16, upstream: Option<u16>, code: Option<&str>) {
        if let Some(r) = self.report.take() {
            r.finish(status, upstream, code);
        }
    }
}

impl Drop for WatchedReport {
    fn drop(&mut self) {
        if let Some(r) = self.report.take()
            && self.held.is_killed()
        {
            let refusal = self.held.refusal();
            r.finish(refusal.status().as_u16(), None, Some(refusal.code()));
        }
    }
}

struct Watched {
    hook: Option<Box<dyn PostHook>>,
    held: Arc<Held>,
}

impl PostHook for Watched {
    fn echo_needles(&self) -> Vec<Vec<u8>> {
        self.hook
            .as_ref()
            .map(|h| h.echo_needles())
            .unwrap_or_default()
    }

    fn answer_filter(&self) -> Option<&AnswerFilter> {
        self.hook.as_ref().and_then(|h| h.answer_filter())
    }

    fn wire_context(&self) -> crate::wire::Decided {
        self.hook
            .as_ref()
            .map(|h| h.wire_context())
            .unwrap_or_default()
    }

    fn on_response(
        mut self: Box<Self>,
        status: StatusCode,
        headers: &HeaderMap,
    ) -> Option<Response<Body>> {
        self.hook
            .take()
            .and_then(|h| h.on_response(status, headers))
    }

    fn ldap_refusal(&self) -> Option<ApiError> {
        self.hook.as_ref().and_then(|h| h.ldap_refusal())
    }

    fn on_error(mut self: Box<Self>, err: &ApiError) {
        if let Some(h) = self.hook.take() {
            h.on_error(err);
        }
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        if let Some(h) = self.hook.take()
            && self.held.is_killed()
        {
            h.on_error(&self.held.refusal());
        }
    }
}
