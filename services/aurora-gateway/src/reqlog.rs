//! Request-log batching (docs/06 step 15, §Telemetry): flushed every 5 s or 500 rows.

use crate::health::{Health, REQUEST_LOG_OUTAGE_BUFFER};
use async_trait::async_trait;
use aurora_db::repo::gateway::{self as repo, RequestLogRow};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::Notify;

pub use aurora_db::repo::gateway::{RequestDecision, RequestLogRow as Row};

pub const FLUSH_INTERVAL: Duration = aurora_core::limits::REQUEST_LOG_FLUSH;
pub const FLUSH_ROWS: usize = aurora_core::limits::REQUEST_LOG_FLUSH_ROWS as usize;
/// Beyond this, the oldest rows are dropped and counted (`REQUEST_LOG_OUTAGE_BUFFER`, 06
/// §Operation during a Postgres outage).
const MAX_BUFFERED: usize = REQUEST_LOG_OUTAGE_BUFFER;

/// Why a write failed. A write is all or nothing: on either error no row of it was saved.
#[derive(Debug, Clone, thiserror::Error)]
pub enum WriteError {
    /// The database refuses the data itself, so the same rows fail again. Holds only the
    /// SQLSTATE or violation kind and the constraint's name.
    #[error("the database refused the data: {0}")]
    Refused(String),
    /// Anything a later attempt may get through (connection, pool, server).
    #[error("{0}")]
    Retry(String),
}

#[async_trait]
pub trait LogWriter: Send + Sync + 'static {
    async fn write(&self, rows: &[RequestLogRow]) -> Result<(), WriteError>;
}

pub struct DbWriter(pub aurora_db::PgPool);

#[async_trait]
impl LogWriter for DbWriter {
    async fn write(&self, rows: &[RequestLogRow]) -> Result<(), WriteError> {
        repo::insert_request_log(&self.0, rows).await.map_err(|e| {
            if e.refused_data() {
                WriteError::Refused(e.refusal_kind())
            } else {
                WriteError::Retry(e.to_string())
            }
        })?;
        // (P5-REFINE-9, C-1084) One `aurora_timeline` hint per agent of the committed batch.
        aurora_db::repo::timeline::notify_requests(&self.0, rows).await;
        Ok(())
    }
}

/// The rows one flush dropped because the database refuses them.
#[derive(Default)]
struct Rejected {
    decisions: BTreeMap<&'static str, u64>,
    reasons: BTreeSet<String>,
}

impl Rejected {
    fn add(&mut self, row: &RequestLogRow, why: String) {
        let decision = row.decision.as_str();
        metrics::counter!("aurora_gateway_request_log_rejected_total", "decision" => decision)
            .increment(1);
        *self.decisions.entry(decision).or_default() += 1;
        self.reasons.insert(why);
    }

    /// One line a flush: decisions, counts and reasons, never a value of a row.
    fn report(&self) {
        if self.decisions.is_empty() {
            return;
        }
        tracing::error!(
            decisions = ?self.decisions,
            reasons = ?self.reasons,
            "request-log rows dropped: the database refuses them"
        );
    }
}

pub struct RequestLog {
    writer: Arc<dyn LogWriter>,
    buf: Mutex<VecDeque<RequestLogRow>>,
    wake: Notify,
    cap: usize,
    /// (RFE-014) While the database is unreachable nothing is written; rows wait here.
    health: OnceLock<Arc<Health>>,
}

/// Redact path segments that look like embedded credentials.
pub fn redact_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len().min(2048));
    for (i, seg) in path.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        let secretish = seg.len() >= 24
            && seg.chars().any(|c| c.is_ascii_digit())
            && seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_:.=".contains(c))
            || ["aug_", "aub_", "auc_", "sk-", "sk_"]
                .iter()
                .any(|p| seg.starts_with(p));
        if secretish {
            out.push_str("[redacted]");
        } else {
            out.push_str(seg);
        }
        if out.len() >= PATH_MAX {
            cut(&mut out, PATH_MAX);
            break;
        }
    }
    out
}

/// What a row keeps of the values a request chooses, in bytes.
const PATH_MAX: usize = 2048;
const HOST_MAX: usize = 255;
const METHOD_MAX: usize = 16;
const MODEL_MAX: usize = 200;

/// Cuts `s` to at most `max` bytes between two characters, and gives up the rest of the
/// allocation: a buffered row holds no more than it logs.
fn cut(s: &mut String, max: usize) {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.shrink_to_fit();
    }
}

/// Bounds the values the agent chooses. The model is the request body's, as long as the
/// gateway buffers it: rows too big for one insert lose the connection, which is retried.
fn bound_values(row: &mut RequestLogRow) {
    cut(&mut row.path, PATH_MAX);
    cut(&mut row.host, HOST_MAX);
    cut(&mut row.method, METHOD_MAX);
    if let Some(m) = &mut row.llm_model {
        cut(m, MODEL_MAX);
    }
}

/// Postgres stores no NUL in `text` and would refuse the row, and with it the record of the
/// request: some of these values are the agent's (the model its request names).
fn replace_nuls(row: &mut RequestLogRow) {
    let optional = [
        &mut row.app_id,
        &mut row.tool_id,
        &mut row.route_id,
        &mut row.rule_name,
        &mut row.error_code,
        &mut row.context_label,
        &mut row.llm_model,
    ];
    for s in [&mut row.method, &mut row.host, &mut row.path]
        .into_iter()
        .chain(optional.into_iter().filter_map(Option::as_mut))
    {
        if s.contains('\0') {
            *s = s.replace('\0', "\u{fffd}");
        }
    }
}

impl RequestLog {
    pub fn new(writer: Arc<dyn LogWriter>) -> Arc<Self> {
        Self::with_cap(writer, MAX_BUFFERED)
    }

    /// A log that buffers at most `cap` rows (tests).
    pub fn with_cap(writer: Arc<dyn LogWriter>, cap: usize) -> Arc<Self> {
        Arc::new(Self {
            writer,
            buf: Mutex::new(VecDeque::new()),
            wake: Notify::new(),
            cap,
            health: OnceLock::new(),
        })
    }

    /// (RFE-014) Holds rows back while the database is unreachable and flushes on recovery
    /// (set once, before `run`).
    pub fn set_health(&self, h: Arc<Health>) {
        let _ = self.health.set(h);
    }

    /// Rows waiting for the next flush.
    pub fn buffered(&self) -> usize {
        self.buf.lock().map_or(0, |b| b.len())
    }

    fn publish_buffered(&self, n: usize) {
        metrics::gauge!("aurora_gateway_request_log_buffered").set(n as f64);
    }

    pub fn record(&self, mut row: RequestLogRow) {
        row.path = redact_path(&row.path);
        replace_nuls(&mut row);
        // After the replacement, which grows a value.
        bound_values(&mut row);
        // (FIX-146, D-232 (8)) The row is the one place the outcome of a proxied request is known:
        // put the allowlisted facts on the request's `gateway` span (a no-op outside one).
        let span = tracing::Span::current();
        span.record("aurora.decision", row.decision.as_str());
        span.record("http.response.status_code", i64::from(row.status));
        if let Some(a) = &row.app_id {
            span.record("aurora.app_id", a.as_str());
        }
        if let Some(t) = &row.tool_id {
            span.record("aurora.tool", t.as_str());
        }
        if let Some(r) = row.rule_logical_id {
            span.record("aurora.rule_id", tracing::field::display(r));
        }
        if let Some(c) = row.connection_id {
            span.record("aurora.connection_id", tracing::field::display(c));
        }
        let Ok(mut b) = self.buf.lock() else { return };
        // The oldest rows go first, one per new row, and are counted.
        if b.len() >= self.cap {
            b.pop_front();
            metrics::counter!("aurora_gateway_request_log_dropped_total").increment(1);
        }
        b.push_back(row);
        let n = b.len();
        drop(b);
        self.publish_buffered(n);
        if n >= FLUSH_ROWS {
            self.wake.notify_one();
        }
    }

    pub async fn flush(&self) {
        // Nothing is attempted while the database is known to be down: the rows wait.
        if self.health.get().is_some_and(|h| h.db_unreachable()) {
            return;
        }
        let mut rejected = Rejected::default();
        loop {
            let batch: Vec<RequestLogRow> = {
                let Ok(mut b) = self.buf.lock() else { break };
                let n = b.len().min(1000);
                b.drain(..n).collect()
            };
            if batch.is_empty() {
                break;
            }
            if let Err((unwritten, e)) = self.write_batch(batch, &mut rejected).await {
                tracing::warn!(error = %e, rows = unwritten.len(), "request-log flush failed; retrying later");
                self.put_back(unwritten);
                break;
            }
            self.publish_buffered(self.buffered());
        }
        self.publish_buffered(self.buffered());
        rejected.report();
    }

    /// Writes a batch. A write the database refuses for its data is halved until each refused
    /// row stands alone: that row is dropped and counted, every other row is saved. On any
    /// other error, the rows not yet written come back in order with the error.
    async fn write_batch(
        &self,
        mut batch: Vec<RequestLogRow>,
        rejected: &mut Rejected,
    ) -> Result<(), (Vec<RequestLogRow>, String)> {
        // The ranges still to write, the earliest on top: every row before it is settled.
        let mut todo: Vec<Range<usize>> = std::iter::once(0..batch.len()).collect();
        while let Some(r) = todo.pop() {
            match self.writer.write(&batch[r.clone()]).await {
                Ok(()) => {}
                Err(WriteError::Refused(why)) if r.len() == 1 => {
                    rejected.add(&batch[r.start], why);
                }
                Err(WriteError::Refused(_)) => {
                    let mid = r.start + r.len() / 2;
                    todo.push(mid..r.end);
                    todo.push(r.start..mid);
                }
                Err(WriteError::Retry(e)) => return Err((batch.split_off(r.start), e)),
            }
        }
        Ok(())
    }

    /// Returns unwritten rows to the front of the buffer. Rows recorded meanwhile may have
    /// filled it: the oldest (these) yield first, counted.
    fn put_back(&self, rows: Vec<RequestLogRow>) {
        let Ok(mut b) = self.buf.lock() else { return };
        for row in rows.into_iter().rev() {
            if b.len() >= self.cap {
                metrics::counter!("aurora_gateway_request_log_dropped_total").increment(1);
                continue;
            }
            b.push_front(row);
        }
    }

    /// Flush periodically until `shutdown` flips, then flush once more.
    pub async fn run(
        self: Arc<Self>,
        interval: Duration,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) {
        loop {
            tokio::select! {
                () = crate::invalidation::stopped(&mut shutdown) => break,
                () = tokio::time::sleep(interval) => {}
                () = self.wake.notified() => {}
                () = async {
                    match self.health.get() {
                        Some(h) => h.wait_recovered().await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
            self.flush().await;
        }
        self.flush().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_db::repo::timeline::{HINT_MAX_BYTES, Hint, Source, request_hints};
    use std::sync::atomic::Ordering;
    use uuid::Uuid;

    fn row(agent: Uuid, age_ms: i64) -> RequestLogRow {
        RequestLogRow {
            id: Uuid::now_v7(),
            ts: chrono::Utc::now() - chrono::Duration::milliseconds(age_ms),
            org_id: Uuid::nil(),
            workspace_id: Uuid::nil(),
            agent_id: agent,
            conversation_id: None,
            turn_id: None,
            credential_kind: "agent",
            lane: "mitm",
            method: "GET".into(),
            host: "h.example".into(),
            path: "/secret/sk-abcdef".into(),
            app_id: None,
            tool_id: None,
            route_id: None,
            connection_id: None,
            secret_id: None,
            decision: RequestDecision::Allow,
            rule_logical_id: None,
            rule_name: None,
            upstream_status: Some(200),
            status: 200,
            error_code: None,
            injected: 0,
            latency_ms: 1,
            bytes_up: 0,
            bytes_down: 0,
            context_label: None,
            speaker_user_id: None,
            approval_id: None,
            resumed: false,
            llm_model: None,
        }
    }

    /// Refuses (as the database would) any write holding a row whose host is `poison`, and
    /// loses the connection on a write holding a row whose host is `cut` while `down`.
    #[derive(Default)]
    struct Picky {
        saved: Mutex<Vec<Uuid>>,
        down: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl LogWriter for Picky {
        async fn write(&self, rows: &[RequestLogRow]) -> Result<(), WriteError> {
            if rows.iter().any(|r| r.host == "poison") {
                return Err(WriteError::Refused("check violation".into()));
            }
            if self.down.load(Ordering::SeqCst) && rows.iter().any(|r| r.host == "cut") {
                return Err(WriteError::Retry("connection reset".into()));
            }
            self.saved.lock().unwrap().extend(rows.iter().map(|r| r.id));
            Ok(())
        }
    }

    /// Records `hosts`, one row each, and returns the ids.
    fn record_hosts(log: &RequestLog, hosts: &[&str]) -> Vec<Uuid> {
        hosts
            .iter()
            .map(|h| {
                let mut r = row(Uuid::nil(), 0);
                r.host = (*h).into();
                let id = r.id;
                log.record(r);
                id
            })
            .collect()
    }

    fn pick(ids: &[Uuid], at: &[usize]) -> Vec<Uuid> {
        at.iter().map(|i| ids[*i]).collect()
    }

    /// (FIX-308) A row the database will never accept costs only itself, and is counted.
    #[tokio::test]
    async fn a_refused_row_is_dropped_and_every_other_row_is_saved() {
        let metrics = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = metrics.handle();
        // The test runtime has one thread, so the thread's recorder sees the whole flush.
        let _guard = metrics::set_default_local_recorder(&metrics);
        let writer = Arc::new(Picky::default());
        let log = RequestLog::new(writer.clone());
        let ids = record_hosts(&log, &["a", "b", "c", "poison", "e", "f", "g"]);
        log.flush().await;
        assert_eq!(
            *writer.saved.lock().unwrap(),
            pick(&ids, &[0, 1, 2, 4, 5, 6]),
            "in order, once each"
        );
        assert_eq!(log.buffered(), 0);
        let text = handle.render();
        assert!(
            text.contains("aurora_gateway_request_log_rejected_total{decision=\"allow\"} 1"),
            "{text}"
        );
        // The next flush isn't blocked.
        let later = record_hosts(&log, &["h"]);
        log.flush().await;
        assert_eq!(writer.saved.lock().unwrap().last(), later.first());
    }

    /// (FIX-308) Refused rows at both ends and side by side: still only they are lost.
    #[tokio::test]
    async fn several_refused_rows_cost_only_themselves() {
        let writer = Arc::new(Picky::default());
        let log = RequestLog::new(writer.clone());
        let ids = record_hosts(&log, &["poison", "b", "poison", "poison", "e", "poison"]);
        log.flush().await;
        assert_eq!(*writer.saved.lock().unwrap(), pick(&ids, &[1, 4]));
        assert_eq!(log.buffered(), 0);
    }

    /// (FIX-308) A lost connection keeps the rows for the next flush, also when it happens
    /// while a refused batch is being taken apart: nothing is written twice.
    #[tokio::test]
    async fn a_connection_error_puts_the_unwritten_rows_back_in_order() {
        let writer = Arc::new(Picky::default());
        writer.down.store(true, Ordering::SeqCst);
        let log = RequestLog::new(writer.clone());
        let ids = record_hosts(&log, &["cut", "b"]);
        log.flush().await;
        assert!(writer.saved.lock().unwrap().is_empty());
        assert_eq!(log.buffered(), 2, "the whole batch waits");
        writer.down.store(false, Ordering::SeqCst);
        log.flush().await;
        assert_eq!(*writer.saved.lock().unwrap(), ids);

        writer.saved.lock().unwrap().clear();
        writer.down.store(true, Ordering::SeqCst);
        let ids = record_hosts(&log, &["a", "poison", "c", "cut", "e", "f"]);
        log.flush().await;
        assert_eq!(*writer.saved.lock().unwrap(), pick(&ids, &[0, 2]));
        // `cut`, `e` and `f` wait; `poison` is gone.
        assert_eq!(log.buffered(), 3);
        writer.down.store(false, Ordering::SeqCst);
        log.flush().await;
        assert_eq!(
            *writer.saved.lock().unwrap(),
            pick(&ids, &[0, 2, 3, 4, 5]),
            "in order, once each"
        );
        assert_eq!(log.buffered(), 0);
    }

    /// (FIX-308) A NUL, which Postgres stores in no `text`, can't make a row be refused: the
    /// agent writes some of these values (the model its request names).
    #[tokio::test]
    async fn a_nul_in_a_logged_value_is_replaced() {
        let writer = Arc::new(Keep::default());
        let log = RequestLog::new(writer.clone());
        let mut r = row(Uuid::nil(), 0);
        for s in [&mut r.method, &mut r.host, &mut r.path] {
            *s = "a\0b".into();
        }
        for s in [
            &mut r.app_id,
            &mut r.tool_id,
            &mut r.rule_name,
            &mut r.error_code,
            &mut r.context_label,
            &mut r.llm_model,
        ] {
            *s = Some("a\0b".into());
        }
        log.record(r);
        log.flush().await;
        let kept = format!("{:?}", writer.0.lock().unwrap()[0]);
        assert!(!kept.contains("\\0"), "{kept}");
        assert_eq!(kept.matches("a\u{fffd}b").count(), 9, "{kept}");
    }

    /// (FIX-308) The 2048-byte cut of a path can fall inside a character: the proxy accepts
    /// UTF-8 bytes in a path, and a panic here would leave a forwarded request unlogged.
    #[tokio::test]
    async fn a_long_path_is_cut_between_characters() {
        let path = format!("/{}", "é".repeat(1024));
        assert!(!path.is_char_boundary(2048));
        let writer = Arc::new(Keep::default());
        let log = RequestLog::new(writer.clone());
        let mut r = row(Uuid::nil(), 0);
        r.path = path;
        log.record(r);
        log.flush().await;
        assert_eq!(
            writer.0.lock().unwrap()[0].path,
            format!("/{}", "é".repeat(1023))
        );
    }

    /// (FIX-308) A buffered row is small whatever the agent sent: the model is the request
    /// body's, and rows too big for one insert would wait for a retry for ever.
    #[tokio::test]
    async fn the_agents_values_are_bounded_and_keep_no_large_allocation() {
        let writer = Arc::new(Keep::default());
        let log = RequestLog::new(writer.clone());
        let mut r = row(Uuid::nil(), 0);
        let big = 1 << 18;
        // Each limit falls inside a character.
        r.llm_model = Some(format!("a{}", "é".repeat(big)));
        r.host = "é".repeat(big);
        r.method = format!("a{}", "é".repeat(big));
        r.path = format!("/{}", "x".repeat(big));
        log.record(r);
        log.flush().await;
        let rows = writer.0.lock().unwrap();
        let r = &rows[0];
        let model = r.llm_model.as_ref().unwrap();
        assert_eq!(*model, format!("a{}", "é".repeat(99)));
        assert_eq!(r.host, "é".repeat(127));
        assert_eq!(r.method, format!("a{}", "é".repeat(7)));
        assert_eq!(r.path.len(), 2048);
        // The recorded row itself, not a copy of it, gives up the large buffers.
        drop(rows);
        let mut rows = writer.0.lock().unwrap();
        let r = rows.pop().unwrap();
        drop(rows);
        let log = RequestLog::new(Arc::new(Keep::default()));
        let mut big_row = r.clone();
        big_row.llm_model = Some("m".repeat(big));
        big_row.host = "h".repeat(big);
        big_row.method = "M".repeat(big);
        big_row.path = format!("/{}", "x".repeat(big));
        log.record(big_row);
        let buffered = log.buf.lock().unwrap();
        let r = &buffered[0];
        for (what, s, max) in [
            ("llm_model", r.llm_model.as_ref().unwrap(), 200),
            ("host", &r.host, 255),
            ("method", &r.method, 16),
            ("path", &r.path, 2048),
        ] {
            assert_eq!(s.len(), max, "{what}");
            assert!(s.capacity() < 2 * max, "{what}: {}", s.capacity());
        }
    }

    #[derive(Default)]
    struct Keep(Mutex<Vec<RequestLogRow>>);

    #[async_trait]
    impl LogWriter for Keep {
        async fn write(&self, rows: &[RequestLogRow]) -> Result<(), WriteError> {
            self.0.lock().unwrap().extend_from_slice(rows);
            Ok(())
        }
    }

    /// (P5-REFINE-9, C-1084) A flushed batch sends one hint per agent: its newest row and the
    /// oldest `ts` of its rows, ids and numbers only.
    #[test]
    fn a_flush_hints_once_per_agent() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let rows = vec![row(a, 30), row(b, 20), row(a, 10), row(a, 50)];
        let hints = request_hints(&rows);
        assert_eq!(hints.len(), 2);
        let ha = hints
            .iter()
            .map(|h| Hint::from_json(h).unwrap())
            .find(|h| h.agent == a)
            .unwrap();
        assert_eq!(ha.source, Source::Request);
        assert_eq!(ha.id, rows[2].id, "the agent's newest row");
        assert_eq!(ha.q, Some(rows[3].ts.timestamp_micros()), "the oldest ts");
        for h in &hints {
            let text = h.to_string();
            assert!(text.len() <= HINT_MAX_BYTES);
            assert!(!text.contains("secret") && !text.contains("h.example"));
        }
        assert!(request_hints(&[]).is_empty());
    }
}
