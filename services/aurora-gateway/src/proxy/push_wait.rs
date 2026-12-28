//! (FIX-384, C-1284) A git push that is held for approval talks to git on the sideband: the
//! answer starts at once (`200`, `application/x-git-receive-pack-result`) with a progress line
//! (git prints it as `remote: ...`), a keep-alive line goes out while the hold lasts, and what
//! ends it is said in a fatal line git prints before it exits non-zero: upstream's own answer
//! when the push was approved and upstream took it, otherwise a sentence of the gateway's.
//!
//! Nothing here decides anything: the decision, the hold and the forwarding are the ones of
//! every request; this only carries their result to a client that asked for a sideband. A `200`
//! on the wire never says the push was applied: only upstream's own report-status, in the band
//! git reads it from, does.

use super::{AfterDecision, Proxy, Target, body_idle};
use crate::pipeline::{Outcome, PushHeld};
use crate::{Body, BoxError, full_body, guidance};
use bytes::Bytes;
use http::{HeaderValue, Response, StatusCode, header};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// How often a line goes out while the hold lasts, so no proxy cuts an idle connection.
pub(super) const KEEPALIVE: Duration = Duration::from_secs(30);

/// The media type of a receive-pack answer.
const RESULT_TYPE: &str = "application/x-git-receive-pack-result";

/// The most bytes of one line (a plain `side-band` packet carries at most 1000).
const LINE_MAX: usize = 900;

/// Aborts the task when dropped: a client that goes away ends the decision the way it does for
/// any request.
pub(super) struct AbortOnDrop<T>(pub(super) tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One sideband packet: `band` and one line of text, without control characters (git prints it
/// on the person's terminal).
fn packet(band: u8, text: &str) -> Bytes {
    // Printable ASCII only: an app's name can carry a bidirectional override or an escape.
    let mut line: String = text
        .chars()
        .map(|c| if (' '..='~').contains(&c) { c } else { '?' })
        .collect();
    while line.len() > LINE_MAX {
        line.pop();
    }
    line.push('\n');
    let mut out = format!("{:04x}", 4 + 1 + line.len()).into_bytes();
    out.push(band);
    out.extend_from_slice(line.as_bytes());
    Bytes::from(out)
}

fn progress(text: &str) -> Bytes {
    packet(2, text)
}

/// A fatal line (git prints it and exits non-zero), then the flush that ends the packets.
fn fatal(text: &str) -> Bytes {
    let mut out = packet(3, text).to_vec();
    out.extend_from_slice(b"0000");
    Bytes::from(out)
}

fn result_response(body: Body) -> Response<Body> {
    let mut res = Response::new(body);
    *res.status_mut() = StatusCode::OK;
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(RESULT_TYPE));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    res
}

/// The sentence a gateway answer carries, for the fatal line.
fn refusal_text(r: &Response<Body>) -> String {
    r.extensions().get::<guidance::Refusal>().map_or_else(
        || "Aurora did not send this push.".to_owned(),
        |x| x.message.clone(),
    )
}

/// (FIX-384) A refusal decided before any hold, to a client that asked for a sideband: `200`
/// and one fatal line with the sentence the JSON envelope carries.
pub(super) fn sideband_refusal(r: &Response<Body>) -> Response<Body> {
    result_response(full_body(fatal(&refusal_text(r))))
}

fn minutes(d: Duration) -> String {
    let m = d.as_secs().div_ceil(60).max(1);
    if m == 1 {
        "1 minute".to_owned()
    } else {
        format!("{m} minutes")
    }
}

impl Proxy {
    /// The answer to a push that is held: starts at once and is fed by a task that lives as long
    /// as the hold does.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn answer_held_push(
        self: &Arc<Self>,
        t: Target,
        held: PushHeld,
        job: AbortOnDrop<Outcome>,
        stall: Arc<body_idle::Stall>,
        upgrade_fut: Option<hyper::upgrade::OnUpgrade>,
        wire: crate::wire::Wire,
        method_name: String,
        http1: bool,
    ) -> Response<Body> {
        let (tx, mut rx) = mpsc::channel::<Bytes>(8);
        let this = self.clone();
        let live = self.track();
        // Set when the answer breaks off: the client's stream must not end as if it were whole.
        let cut = Arc::new(AtomicBool::new(false));
        let broken = cut.clone();
        tokio::spawn(tracing::Instrument::in_current_span(async move {
            let _live = live;
            this.run_held_push(
                tx,
                broken,
                t,
                held,
                job,
                stall,
                upgrade_fut,
                wire,
                method_name,
                http1,
            )
            .await;
        }));
        // The body ends when the task drops its sender; a client that goes away drops the body,
        // which the task sees as a closed channel.
        let stream = futures::stream::poll_fn(move |cx| {
            rx.poll_recv(cx).map(|o| match o {
                Some(b) => Some(Ok::<_, BoxError>(Frame::data(b))),
                None => cut
                    .swap(false, Ordering::SeqCst)
                    .then(|| Err("the connection was closed".into())),
            })
        });
        result_response(StreamBody::new(stream).boxed_unsync())
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_held_push(
        self: Arc<Self>,
        tx: mpsc::Sender<Bytes>,
        cut: Arc<AtomicBool>,
        t: Target,
        held: PushHeld,
        mut job: AbortOnDrop<Outcome>,
        stall: Arc<body_idle::Stall>,
        upgrade_fut: Option<hyper::upgrade::OnUpgrade>,
        mut wire: crate::wire::Wire,
        method_name: String,
        http1: bool,
    ) {
        let started = Instant::now();
        let total = held.timeout;
        let app = if held.app.is_empty() {
            "the app".to_owned()
        } else {
            held.app.clone()
        };
        if tx
            .send(progress(&format!(
                "Aurora: this push is waiting for a person to approve it (up to {}). Nothing has been sent to {app} yet.",
                minutes(total)
            )))
            .await
            .is_err()
        {
            return;
        }
        let every = Duration::from_millis(self.push_keepalive_ms.load(Ordering::Relaxed));
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // A tunnel closed with an answer says it on the sideband; otherwise the stream breaks.
        let end_killed = async |decided: bool| match t.held.closed() {
            Some(c) => {
                let r = self.answer_closed(&t, &c, &method_name, http1, decided);
                end_with(&tx, &wire, r).await;
            }
            None => cut.store(true, Ordering::SeqCst),
        };
        let outcome = loop {
            tokio::select! {
                biased;
                () = tx.closed() => return,
                () = t.held.killed() => {
                    // The job may have finished just before: its decision then has its row.
                    job.0.abort();
                    let decided = (&mut job.0).await.is_ok();
                    return end_killed(decided).await;
                }
                () = stall.tripped() => {
                    job.0.abort();
                    let decided = (&mut job.0).await.ok();
                    let r = self.answer_stalled_decided(&t, decided, &method_name, http1);
                    end_with(&tx, &wire, r).await;
                    return;
                }
                _ = tick.tick() => {
                    let left = total.saturating_sub(started.elapsed());
                    if tx
                        .send(progress(&format!(
                            "Aurora: still waiting for approval, {} left.",
                            minutes(left)
                        )))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                o = &mut job.0 => break o,
            }
        };
        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => {
                let r = self.decision_failed(&t, &method_name, &e);
                end_with(&tx, &wire, r).await;
                return;
            }
        };
        if stall.is_set() {
            let r = self.answer_stalled_decided(&t, Some(outcome), &method_name, http1);
            end_with(&tx, &wire, r).await;
            return;
        }
        // Closed just as the decision came: nothing is sent upstream.
        if t.held.is_killed() {
            return end_killed(true).await;
        }
        let mut prepared = match outcome {
            Outcome::Respond(r) => {
                end_with(&tx, &wire, r).await;
                return;
            }
            Outcome::Forward(p) => p,
        };
        // The answer is appended to the gateway's own packets as it comes: it must arrive
        // readable, so no compressed form is asked for.
        prepared.headers.remove(http::header::ACCEPT_ENCODING);
        let mut resp = tokio::select! {
            biased;
            () = tx.closed() => return,
            r = self.forward_prepared(&t, prepared, &stall, upgrade_fut, &mut wire, &method_name, http1) => r,
        };
        wire.response(resp.status());
        if !resp.status().is_success() {
            // The gateway's own sentence when it made the answer (a credential that upstream
            // refused, say); otherwise the status, never upstream's body.
            let text = resp.extensions().get::<guidance::Refusal>().map_or_else(
                || format!("{app} refused the push (HTTP {}).", resp.status().as_u16()),
                |x| x.message.clone(),
            );
            say_maybe_applied(&tx, resp.extensions().get::<AfterDecision>().is_some()).await;
            let _ = tx.send(fatal(&text)).await;
            return;
        }
        // An answer in a form the client cannot read after the gateway's packets is not passed on.
        let encoded = resp
            .headers()
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"));
        if encoded {
            let _ = tx
                .send(fatal(&format!(
                    "{app} answered in a form Aurora cannot pass on; the push may have been applied, check the branch before pushing again."
                )))
                .await;
            return;
        }
        // Upstream took the request: its answer goes on unchanged after the gateway's packets
        // (they concatenate; the client reads the report-status from the band it is in).
        let body = resp.body_mut();
        loop {
            tokio::select! {
                biased;
                () = tx.closed() => return,
                f = body.frame() => match f {
                    Some(Ok(frame)) => {
                        if let Ok(data) = frame.into_data()
                            && tx.send(data).await.is_err()
                        {
                            return;
                        }
                    }
                    Some(Err(_)) => {
                        cut.store(true, Ordering::SeqCst);
                        return;
                    }
                    None => return,
                },
            }
        }
    }
}

/// Ends a held push with a fatal line: the wire log first gets the answer the gateway made.
async fn end_with(tx: &mpsc::Sender<Bytes>, wire: &crate::wire::Wire, r: Response<Body>) {
    let text = refusal_text(&r);
    wire.response(r.status());
    let after_decision = r.extensions().get::<AfterDecision>().is_some();
    drop(r);
    say_maybe_applied(tx, after_decision).await;
    let _ = tx.send(fatal(&text)).await;
}

/// The line before the refusal of a push that a closed tunnel stopped after its decision. It goes
/// first: git stops reading at the fatal line.
async fn say_maybe_applied(tx: &mpsc::Sender<Bytes>, after_decision: bool) {
    if after_decision {
        let _ = tx
            .send(progress(
                "The push may have been applied; check the branch.",
            ))
            .await;
    }
}

impl Proxy {
    /// (FIX-384) The decision of a push ended abnormally: 502, with its request-log row.
    pub(super) fn decision_failed(
        &self,
        t: &Target,
        method: &str,
        e: &tokio::task::JoinError,
    ) -> Response<Body> {
        let err = guidance::bad_gateway();
        // A decision cancelled by the runtime shutting down is no fault: no row, no error line.
        if e.is_cancelled() {
            return guidance::response(&err);
        }
        tracing::error!(error = %e, "the decision of a push ended abnormally");
        self.handler.decision_failed(
            &t.identity,
            if t.lane == crate::auth::Lane::Mitm {
                "mitm"
            } else {
                "open"
            },
            method,
            &t.host,
            &err,
        );
        guidance::response(&err)
    }
}
