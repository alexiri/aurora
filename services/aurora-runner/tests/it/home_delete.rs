#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-LIM-8, C-1277, SEC-206) The runner's side of a `home.delete` order, through the executor
//! and the fake backend: the guards it keeps, and what it reports. The substrates' own lookups are
//! covered where they have a fake (`k8s_mock.rs`); the decision they share is unit-tested in
//! `backend.rs`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use aurora_protocol::runner::{
    HomeDelete, HomeDeleteOutcome, HomeDeleteResult, Report, ReportBody, ReportsRequest, WorkItem,
    WorkItemBody,
};
use aurora_runner::api::{ApiClient, RetryPolicy};
use aurora_runner::backend::{Backend, ManagedObject, ObjectKind};
use aurora_runner::backends::fake::FakeBackend;
use aurora_runner::executor::{Executor, ExecutorSettings};
use aurora_runner::hub::StubHub;
use aurora_runner::reporter;
use chrono::Utc;
use serde_json::json;
use tokio::sync::watch;
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// Records every posted report and answers `applied`.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<Report>>>);

impl Respond for Recorder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: ReportsRequest = serde_json::from_slice(&req.body).unwrap();
        let results: Vec<_> = body
            .reports
            .iter()
            .map(|r| json!({ "report_id": r.report_id, "status": "applied" }))
            .collect();
        self.0.lock().unwrap().extend(body.reports);
        ResponseTemplate::new(200).set_body_json(json!({ "results": results }))
    }
}

struct World {
    _server: MockServer,
    backend: Arc<FakeBackend>,
    exec: Executor,
    reports: Recorder,
}

async fn world() -> World {
    let server = MockServer::start().await;
    let reports = Recorder::default();
    Mock::given(method("POST"))
        .and(path("/v1/runner/reports"))
        .respond_with(reports.clone())
        .mount(&server)
        .await;
    let retry = RetryPolicy {
        attempts: 2,
        initial: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    let api = Arc::new(ApiClient::new(&server.uri(), "aur_testtoken", retry).unwrap());
    let (_tx, rx) = watch::channel(false);
    let (sink, _task) = reporter::spawn(api, rx);
    let backend = Arc::new(FakeBackend::new(4));
    let exec = Executor::new(
        backend.clone(),
        Arc::new(StubHub::default()),
        sink,
        ExecutorSettings::default(),
    );
    World {
        _server: server,
        backend,
        exec,
        reports,
    }
}

fn order(sandbox: Uuid, home_ref: &str, order_id: Uuid) -> WorkItem {
    WorkItem {
        item_id: Uuid::new_v4(),
        sandbox_id: sandbox,
        boot_id: Uuid::new_v4(),
        trace_context: None,
        body: WorkItemBody::HomeDelete(HomeDelete {
            home_ref: home_ref.to_owned(),
            order_id,
        }),
    }
}

impl World {
    /// The `home.delete_result` reports so far.
    fn results(&self) -> Vec<HomeDeleteResult> {
        self.reports
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|r| match &r.body {
                ReportBody::HomeDeleteResult(d) => Some(d.clone()),
                _ => None,
            })
            .collect()
    }

    async fn result(&self, n: usize) -> HomeDeleteResult {
        for _ in 0..200 {
            if let Some(r) = self.results().get(n) {
                return r.clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no result {n} reported");
    }

    /// Order the deletion of `home_ref` and wait for its answer.
    async fn delete(&self, sandbox: Uuid, home_ref: &str) -> HomeDeleteResult {
        let n = self.results().len();
        self.exec.submit(order(sandbox, home_ref, Uuid::now_v7()));
        self.result(n).await
    }
}

/// The order's own id comes back in the result, so the API can ignore a stale one.
#[tokio::test]
async fn the_sandboxs_own_home_is_deleted_and_the_result_names_the_order() {
    let w = world().await;
    let (sbx, id) = (Uuid::now_v7(), Uuid::now_v7());
    let home = format!("home-{sbx}");
    w.backend.provision_home(sbx, &home, 1).await.unwrap();
    w.exec.submit(order(sbx, &home, id));
    let r = w.result(0).await;
    assert_eq!(r.outcome, HomeDeleteOutcome::Deleted);
    assert_eq!(r.order_id, id);
    assert!(!w.backend.has_home(&home));
}

/// SEC-206 (3): a container of the sandbox, whatever its state and boot, refuses; the home stays.
#[tokio::test]
async fn a_container_of_the_sandbox_refuses_and_the_home_stays() {
    let w = world().await;
    let sbx = Uuid::now_v7();
    let home = format!("home-{sbx}");
    w.backend.insert_home(&home, Some(&sbx.to_string()));
    w.backend.insert_object(ManagedObject {
        kind: ObjectKind::Container,
        reference: "left-over".into(),
        sandbox_id: Some(sbx),
        boot_id: Some(Uuid::new_v4()),
        runner: None,
        installation: None,
        created_at: Utc::now(),
        running: false,
        gated: true,
    });
    let r = w.delete(sbx, &home).await;
    assert_eq!(r.outcome, HomeDeleteOutcome::Refused);
    assert_eq!(r.code.as_deref(), Some("container_present"));
    assert!(w.backend.has_home(&home));
}

/// SEC-206 (3): a sandbox this runner believes to be running is never touched, even when the
/// substrate cannot be asked.
#[tokio::test]
async fn a_sandbox_the_runner_runs_is_refused() {
    let w = world().await;
    let sbx = Uuid::now_v7();
    let home = format!("home-{sbx}");
    w.backend.provision_home(sbx, &home, 1).await.unwrap();
    w.exec.seed_running([sbx]);
    let r = w.delete(sbx, &home).await;
    assert_eq!(r.outcome, HomeDeleteOutcome::Refused);
    assert_eq!(r.code.as_deref(), Some("container_present"));
    assert!(w.backend.has_home(&home));
}

/// SEC-206 (3): only the home that carries the sandbox's own label, whatever `home_ref` says.
#[tokio::test]
async fn a_home_without_the_sandboxs_own_label_is_refused_and_untouched() {
    let w = world().await;
    let sbx = Uuid::now_v7();
    let other = Uuid::now_v7();
    w.backend
        .insert_home("home-of-another", Some(&other.to_string()));
    w.backend.insert_home("home-unlabelled", None);
    for home in ["home-of-another", "home-unlabelled"] {
        let r = w.delete(sbx, home).await;
        assert_eq!(r.outcome, HomeDeleteOutcome::Refused, "{home}");
        assert_eq!(r.code.as_deref(), Some("label_mismatch"));
        assert!(w.backend.has_home(home), "{home} was not touched");
    }
}

#[tokio::test]
async fn a_home_that_is_already_gone_is_absent() {
    let w = world().await;
    let sbx = Uuid::now_v7();
    let r = w.delete(sbx, &format!("home-{sbx}")).await;
    assert_eq!(r.outcome, HomeDeleteOutcome::Absent);
}

/// A claim the substrate is still removing is `pending`; the order is sent again and then ends.
#[tokio::test]
async fn a_home_still_being_removed_is_pending_and_the_next_order_ends_it() {
    let w = world().await;
    let sbx = Uuid::now_v7();
    let home = format!("home-{sbx}");
    w.backend.provision_home(sbx, &home, 1).await.unwrap();
    w.backend.delete_home_pends_once();
    assert_eq!(
        w.delete(sbx, &home).await.outcome,
        HomeDeleteOutcome::Pending
    );
    assert!(w.backend.has_home(&home));
    assert_eq!(
        w.delete(sbx, &home).await.outcome,
        HomeDeleteOutcome::Deleted
    );
}

/// The wire shape: the order is an ordinary work item (`kind: home.delete`, the sandbox and the
/// last boot in the envelope) and survives a round trip.
#[test]
fn the_order_is_an_ordinary_work_item_on_the_wire() {
    let item = order(Uuid::now_v7(), "home-x", Uuid::now_v7());
    let v = serde_json::to_value(&item).unwrap();
    assert_eq!(v["kind"], "home.delete");
    assert_eq!(v["home_ref"], "home-x");
    assert!(v["sandbox_id"].is_string() && v["boot_id"].is_string());
    let back: WorkItem = serde_json::from_value(v).unwrap();
    assert_eq!(back, item);
}

/// Reconcile never deletes a home of a sandbox that still exists: only an order does (the pass
/// is `reconcile_adopt.rs`'s; here the order's absence leaves the home alone).
#[tokio::test]
async fn without_an_order_nothing_is_deleted() {
    let w = world().await;
    let sbx = Uuid::now_v7();
    let home = format!("home-{sbx}");
    w.backend.provision_home(sbx, &home, 1).await.unwrap();
    assert!(w.exec.drain(Duration::from_secs(1)).await);
    assert!(w.backend.has_home(&home));
    assert!(w.backend.destroyed().is_empty());
}
