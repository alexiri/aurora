//! Reconcile adopts this runner's own objects after a token change (`11 §Reconcile and orphan
//! reaping`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use aurora_config::OrphanReap;
use aurora_protocol::common::SecretString;
use aurora_protocol::runner::{
    DesiredState, SandboxAssignment, SandboxResources, SandboxSpec, SandboxStart,
    SandboxesResponse, WorkItem, WorkItemBody,
};
use aurora_runner::api::{ApiClient, RetryPolicy};
use aurora_runner::backend::{Backend, ManagedObject, ObjectKind};
use aurora_runner::backends::fake::FakeBackend;
use aurora_runner::executor::{Executor, ExecutorSettings};
use aurora_runner::hub::StubHub;
use aurora_runner::reconcile::{ReconcileCtx, ReconcileOutcome, reconcile_once};
use aurora_runner::reporter;
use aurora_runner::runner::installation_fingerprint;
use chrono::Utc;
use serde_json::json;
use tokio::sync::watch;
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "aur_new-token";
const OLD: &str = "0000000000000000";

struct Rig {
    server: MockServer,
    api: ApiClient,
    backend: FakeBackend,
    exec: Executor,
    runner_id: Uuid,
    fp: String,
}

fn retry() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        initial: Duration::from_millis(1),
        max: Duration::from_millis(1),
    }
}

fn assignment(sandbox: Uuid, boot: Option<Uuid>, home_ref: &str) -> SandboxAssignment {
    SandboxAssignment {
        sandbox_id: sandbox,
        agent_id: Uuid::new_v4(),
        boot_id: boot,
        desired: DesiredState::Running,
        home_ref: home_ref.into(),
    }
}

async fn rig() -> Rig {
    let server = MockServer::start().await;
    let api = ApiClient::new(&server.uri(), TOKEN, retry()).unwrap();
    let (_t, rx) = watch::channel(false);
    let (sink, _) = reporter::spawn(
        Arc::new(ApiClient::new(&server.uri(), TOKEN, retry()).unwrap()),
        rx,
    );
    let exec = Executor::new(
        Arc::new(FakeBackend::new(1)),
        Arc::new(StubHub::default()),
        sink,
        ExecutorSettings::default(),
    );
    Rig {
        server,
        api,
        backend: FakeBackend::new(4),
        exec,
        runner_id: Uuid::new_v4(),
        fp: installation_fingerprint(TOKEN),
    }
}

impl Rig {
    /// The API's expected set for this runner; `sandboxes/check` knows exactly those ids, and
    /// no other sandbox exists.
    async fn assigned(&self, sandboxes: Vec<SandboxAssignment>) {
        let ids: Vec<Uuid> = sandboxes.iter().map(|a| a.sandbox_id).collect();
        self.answers(sandboxes, json!({ "known": ids, "existing": ids }))
            .await;
    }

    async fn answers(&self, sandboxes: Vec<SandboxAssignment>, check: serde_json::Value) {
        self.server.reset().await;
        Mock::given(method("GET"))
            .and(path("/v1/runner/sandboxes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(SandboxesResponse { sandboxes }))
            .mount(&self.server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/runner/sandboxes/check"))
            .respond_with(ResponseTemplate::new(200).set_body_json(check))
            .mount(&self.server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/runner/strays"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&self.server)
            .await;
    }

    async fn reconcile(&self, mode: OrphanReap) -> ReconcileOutcome {
        let ctx = ReconcileCtx {
            runner_id: self.runner_id,
            installation: &self.fp,
            mode,
            grace: Duration::from_secs(3600),
            now: Utc::now(),
        };
        reconcile_once(&self.api, &self.backend, &self.exec, &ctx)
            .await
            .unwrap()
    }
}

fn object(
    kind: ObjectKind,
    name: &str,
    sandbox: Option<Uuid>,
    inst: Option<&str>,
) -> ManagedObject {
    ManagedObject {
        kind,
        reference: name.into(),
        sandbox_id: sandbox,
        boot_id: None,
        runner: None,
        installation: inst.map(str::to_owned),
        created_at: Utc::now() - chrono::Duration::seconds(7200),
        running: false,
        gated: false,
    }
}

/// This runner's own Pod of the sandbox's current boot, `age_secs` old and not running.
fn waiting_pod(r: &Rig, name: &str, sandbox: Uuid, boot: Uuid, age_secs: i64) -> ManagedObject {
    ManagedObject {
        boot_id: Some(boot),
        runner: Some(r.runner_id.to_string()),
        created_at: Utc::now() - chrono::Duration::seconds(age_secs),
        ..object(ObjectKind::Container, name, Some(sandbox), Some(&r.fp))
    }
}

/// A pass with no orphan grace, so that only the start timeout (270 s) decides about age.
async fn reconcile_without_grace(r: &Rig, exec: &Executor, mode: OrphanReap) -> ReconcileOutcome {
    let ctx = ReconcileCtx {
        runner_id: r.runner_id,
        installation: &r.fp,
        mode,
        grace: Duration::ZERO,
        now: Utc::now(),
    };
    reconcile_once(&r.api, &r.backend, exec, &ctx)
        .await
        .unwrap()
}

/// A Pod whose runner stopped before opening its scheduling gate never runs, is neither a stale
/// boot nor a stray, and holds a Pod slot until the sandbox's next start. Once it is older than
/// any start, reconcile removes it.
#[tokio::test]
async fn a_pod_left_behind_its_scheduling_gate_is_removed() {
    let r = rig().await;
    let mut assigned = Vec::new();
    // Gated and old; gated but young (its start may be another replica's, still under way);
    // old and not running but not gated (a real Pod waiting for its image or a node); and
    // gated and old but another runner's.
    for (name, age, gated, own) in [
        ("left-behind", 600, true, true),
        ("young", 100, true, true),
        ("pending", 600, false, true),
        ("other-runners", 600, true, false),
    ] {
        let (sbx, boot) = (Uuid::new_v4(), Uuid::new_v4());
        let mut pod = waiting_pod(&r, name, sbx, boot, age);
        pod.gated = gated;
        if !own {
            pod.runner = Some(Uuid::new_v4().to_string());
        }
        r.backend.insert_object(pod);
        assigned.push(assignment(sbx, Some(boot), "home-x"));
    }
    r.assigned(assigned).await;

    let logged = reconcile_without_grace(&r, &r.exec, OrphanReap::LogOnly).await;
    assert_eq!(logged.would_destroy, ["left-behind"]);
    assert!(r.backend.destroyed().is_empty());

    reconcile_without_grace(&r, &r.exec, OrphanReap::Reap).await;
    assert_eq!(r.backend.destroyed(), ["left-behind"]);
}

/// While the executor works on the sandbox, its gated Pod is that work's.
#[tokio::test]
async fn a_gated_pod_of_a_busy_sandbox_is_left_alone() {
    let r = rig().await;
    let (sbx, boot) = (Uuid::new_v4(), Uuid::new_v4());
    let mut pod = waiting_pod(&r, "in-progress", sbx, boot, 600);
    pod.gated = true;
    r.backend.insert_object(pod);
    r.assigned(vec![assignment(sbx, Some(boot), "home-x")])
        .await;
    let slow = Arc::new(FakeBackend::new(1));
    slow.set_delays(Duration::from_secs(600), Duration::ZERO);
    let (_tx, rx) = watch::channel(false);
    let (sink, _) = reporter::spawn(
        Arc::new(ApiClient::new(&r.server.uri(), TOKEN, retry()).unwrap()),
        rx,
    );
    let exec = Executor::new(
        slow,
        Arc::new(StubHub::default()),
        sink,
        ExecutorSettings::default(),
    );
    exec.submit(WorkItem {
        item_id: Uuid::new_v4(),
        sandbox_id: sbx,
        boot_id: boot,
        trace_context: None,
        body: WorkItemBody::SandboxStart(SandboxStart {
            spec: SandboxSpec {
                image: "i".into(),
                env: vec![],
                boot_secret: SecretString::new("s"),
                home_ref: "home-x".into(),
                home_gib: 1,
                resources: SandboxResources {
                    cpu_millis: 500,
                    memory_mib: 512,
                    pids: 256,
                },
                labels: BTreeMap::new(),
            },
            start_timeout_secs: None,
        }),
    });
    assert!(exec.is_busy(sbx));

    reconcile_without_grace(&r, &exec, OrphanReap::Reap).await;

    assert!(r.backend.destroyed().is_empty());
}

/// The reported leak: a home labelled with the previous token's hash must still go when its
/// agent is deleted.
#[tokio::test]
async fn a_home_from_before_a_token_change_is_removed_after_its_agent_is_deleted() {
    let r = rig().await;
    let sbx = Uuid::new_v4();
    let home = format!("home-{sbx}");
    r.backend
        .insert_object(object(ObjectKind::Home, &home, Some(sbx), Some(OLD)));

    r.assigned(vec![assignment(sbx, None, &home)]).await;
    r.reconcile(OrphanReap::Reap).await;
    assert!(r.backend.destroyed().is_empty(), "the agent still exists");

    r.assigned(vec![]).await;
    r.reconcile(OrphanReap::Reap).await;
    assert_eq!(r.backend.destroyed(), vec![home]);
}

fn pod(name: &str, sandbox: Uuid, boot: Uuid, runner: Option<Uuid>) -> ManagedObject {
    ManagedObject {
        boot_id: Some(boot),
        runner: runner.map(|r| r.to_string()),
        running: true,
        ..object(ObjectKind::Container, name, Some(sandbox), Some(OLD))
    }
}

async fn labels(r: &Rig) -> Vec<(String, Option<String>)> {
    let mut v: Vec<_> = r
        .backend
        .list_managed()
        .await
        .unwrap()
        .into_iter()
        .map(|o| (o.reference, o.installation))
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn a_home_and_a_pod_meeting_every_condition_are_adopted() {
    let r = rig().await;
    let (sbx, boot) = (Uuid::new_v4(), Uuid::new_v4());
    r.backend
        .insert_object(object(ObjectKind::Home, "home-a", Some(sbx), Some(OLD)));
    r.backend
        .insert_object(pod("pod-a", sbx, boot, Some(r.runner_id)));
    r.assigned(vec![assignment(sbx, Some(boot), "home-a")])
        .await;

    let out = r.reconcile(OrphanReap::Reap).await;

    let mut adopted = out.adopted.clone();
    adopted.sort();
    assert_eq!(adopted, ["home-a", "pod-a"]);
    assert_eq!(
        labels(&r).await,
        [
            ("home-a".to_owned(), Some(r.fp.clone())),
            ("pod-a".to_owned(), Some(r.fp.clone())),
        ]
    );
    assert!(r.backend.destroyed().is_empty() && out.destroyed.is_empty());
    // Start-up counted only current labels: the adopted running container is counted now.
    assert_eq!(r.exec.running_count(), 1);
    // Idempotent: nothing left to patch.
    let patched = r.backend.relabelled().len();
    assert!(r.reconcile(OrphanReap::Reap).await.adopted.is_empty());
    assert_eq!(r.backend.relabelled().len(), patched);
}

#[tokio::test]
async fn nothing_else_with_another_label_is_patched_or_destroyed() {
    let r = rig().await;
    let (mine, boot, theirs) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let other_runner = Uuid::new_v4();
    let objects = [
        // A sandbox the API does not know at all.
        object(ObjectKind::Home, "home-unknown", Some(theirs), Some(OLD)),
        // Another runner's sandbox, and its container.
        pod("pod-other-runners", theirs, boot, Some(other_runner)),
        // This runner's sandbox, but not the home the API names.
        object(ObjectKind::Home, "home-wrong-name", Some(mine), Some(OLD)),
        // This runner's sandbox, but the container is labelled for another runner, or none.
        pod("pod-other-label", mine, boot, Some(other_runner)),
        pod("pod-no-label", mine, boot, None),
        // No installation label at all.
        object(ObjectKind::Home, "home-a", Some(mine), None),
        // No sandbox label.
        object(ObjectKind::Home, "home-a", None, Some(OLD)),
        // A secret is never relabelled.
        ManagedObject {
            runner: Some(r.runner_id.to_string()),
            ..object(ObjectKind::Secret, "home-a", Some(mine), Some(OLD))
        },
    ];
    for o in objects {
        r.backend.insert_object(o);
    }
    r.assigned(vec![assignment(mine, Some(boot), "home-a")])
        .await;
    let before = labels(&r).await;

    for mode in [OrphanReap::Reap, OrphanReap::LogOnly] {
        let out = r.reconcile(mode).await;
        assert!(
            out.adopted.is_empty() && out.destroyed.is_empty(),
            "{out:?}"
        );
        assert!(out.would_destroy.is_empty(), "{out:?}");
    }
    assert!(r.backend.relabelled().is_empty());
    assert!(r.backend.destroyed().is_empty());
    assert_eq!(labels(&r).await, before);
    assert_eq!(r.exec.running_count(), 0);
}

/// An adoptable home beside an orphan this installation would destroy.
fn plant_adoptable_and_orphan(r: &Rig, sbx: Uuid) {
    r.backend
        .insert_object(object(ObjectKind::Home, "home-a", Some(sbx), Some(OLD)));
    r.backend.insert_object(ManagedObject {
        runner: Some(r.runner_id.to_string()),
        ..object(
            ObjectKind::Container,
            "orphan",
            Some(Uuid::new_v4()),
            Some(&r.fp),
        )
    });
}

#[tokio::test]
async fn a_failed_listing_patches_and_destroys_nothing() {
    // The API's list fails.
    let r = rig().await;
    plant_adoptable_and_orphan(&r, Uuid::new_v4());
    Mock::given(method("GET"))
        .and(path("/v1/runner/sandboxes"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&r.server)
        .await;
    let ctx = ReconcileCtx {
        runner_id: r.runner_id,
        installation: &r.fp,
        mode: OrphanReap::Reap,
        grace: Duration::ZERO,
        now: Utc::now(),
    };
    assert!(
        reconcile_once(&r.api, &r.backend, &r.exec, &ctx)
            .await
            .is_err()
    );
    assert!(r.backend.relabelled().is_empty() && r.backend.destroyed().is_empty());

    // The backend's list fails.
    let r = rig().await;
    let sbx = Uuid::new_v4();
    plant_adoptable_and_orphan(&r, sbx);
    r.assigned(vec![assignment(sbx, None, "home-a")]).await;
    r.backend.fail_listing();
    let ctx = ReconcileCtx {
        runner_id: r.runner_id,
        installation: &r.fp,
        mode: OrphanReap::Reap,
        grace: Duration::ZERO,
        now: Utc::now(),
    };
    assert!(
        reconcile_once(&r.api, &r.backend, &r.exec, &ctx)
            .await
            .is_err()
    );
    assert!(r.backend.relabelled().is_empty() && r.backend.destroyed().is_empty());
}

#[tokio::test]
async fn a_refused_patch_leaves_that_object_alone_and_the_pass_goes_on() {
    let r = rig().await;
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    plant_adoptable_and_orphan(&r, a);
    r.backend
        .insert_object(object(ObjectKind::Home, "home-b", Some(b), Some(OLD)));
    r.backend.refuse_relabel("home-a");
    r.assigned(vec![
        assignment(a, None, "home-a"),
        assignment(b, None, "home-b"),
    ])
    .await;

    let out = r.reconcile(OrphanReap::Reap).await;

    assert_eq!(out.adopted, ["home-b"]);
    assert_eq!(out.destroyed, ["orphan"]);
    assert_eq!(r.backend.destroyed(), ["orphan"]);
    assert!(
        labels(&r)
            .await
            .contains(&("home-a".to_owned(), Some(OLD.to_owned())))
    );
}

#[tokio::test]
async fn log_only_relabels_and_destroys_nothing() {
    let r = rig().await;
    let (sbx, boot) = (Uuid::new_v4(), Uuid::new_v4());
    r.backend
        .insert_object(object(ObjectKind::Home, "home-a", Some(sbx), Some(OLD)));
    // A superseded boot: adopted, so the same pass sees it as this installation's.
    r.backend
        .insert_object(pod("pod-stale", sbx, Uuid::new_v4(), Some(r.runner_id)));
    r.assigned(vec![assignment(sbx, Some(boot), "home-a")])
        .await;

    let out = r.reconcile(OrphanReap::LogOnly).await;

    assert_eq!(out.adopted.len(), 2);
    assert_eq!(out.would_destroy, ["pod-stale"]);
    assert!(r.backend.destroyed().is_empty());
    assert!(
        labels(&r)
            .await
            .iter()
            .all(|(_, i)| *i == Some(r.fp.clone()))
    );
    assert_eq!(
        r.exec.running_count(),
        0,
        "a superseded boot is not counted"
    );

    let out = r.reconcile(OrphanReap::Reap).await;
    assert_eq!(out.destroyed, ["pod-stale"]);
}

/// After a lost runner the API holds the sandbox for no runner (`runner_id` NULL): it is in
/// neither the assignments nor `known`, but the agent and its files still exist.
#[tokio::test]
async fn a_home_survives_while_its_sandbox_exists_whoever_holds_it() {
    let r = rig().await;
    let sbx = Uuid::new_v4();
    // As the real backends label homes (no runner label), and one with this runner's.
    r.backend
        .insert_object(object(ObjectKind::Home, "home-a", Some(sbx), Some(&r.fp)));
    r.backend.insert_object(ManagedObject {
        runner: Some(r.runner_id.to_string()),
        ..object(ObjectKind::Home, "home-own-label", Some(sbx), Some(&r.fp))
    });
    r.answers(vec![], json!({ "known": [], "existing": [sbx] }))
        .await;

    for mode in [OrphanReap::LogOnly, OrphanReap::Reap] {
        let out = r.reconcile(mode).await;
        assert!(
            out.destroyed.is_empty() && out.would_destroy.is_empty(),
            "{out:?}"
        );
    }

    // The agent is deleted: no sandbox row has the id any more.
    r.assigned(vec![]).await;
    let mut destroyed = r.reconcile(OrphanReap::Reap).await.destroyed;
    destroyed.sort();
    assert_eq!(destroyed, ["home-a", "home-own-label"]);
}

/// An older API does not say which sandboxes exist: no home goes, and the rest of the pass is as
/// before.
#[tokio::test]
async fn without_existing_in_the_answer_no_home_is_removed() {
    let r = rig().await;
    let sbx = Uuid::new_v4();
    r.backend
        .insert_object(object(ObjectKind::Home, "home-a", Some(sbx), Some(&r.fp)));
    r.backend.insert_object(ManagedObject {
        runner: Some(r.runner_id.to_string()),
        ..object(ObjectKind::Home, "home-own-label", Some(sbx), Some(&r.fp))
    });
    // A home that says no sandbox at all cannot be proven gone either.
    r.backend
        .insert_object(object(ObjectKind::Home, "home-nameless", None, Some(&r.fp)));
    r.backend.insert_object(object(
        ObjectKind::Container,
        "orphan-pod",
        Some(sbx),
        Some(&r.fp),
    ));
    r.backend.insert_object(object(
        ObjectKind::Secret,
        "orphan-secret",
        Some(sbx),
        Some(&r.fp),
    ));
    r.answers(vec![], json!({ "known": [] })).await;

    let mut destroyed = r.reconcile(OrphanReap::Reap).await.destroyed;
    destroyed.sort();
    assert_eq!(destroyed, ["orphan-pod", "orphan-secret"]);

    // Even from a newer API, a home without a sandbox id stays.
    r.assigned(vec![]).await;
    let mut destroyed = r.reconcile(OrphanReap::Reap).await.destroyed;
    destroyed.sort();
    assert_eq!(destroyed, ["home-a", "home-own-label"]);
}
