//! Kubernetes backend against an in-memory fake API server (no cluster needed).
//!
//! The fake implements just what the backend uses: get/list/create/delete (and merge patch) of
//! Pods, Secrets and PVCs in a namespace, label selectors, and `get Service`. Pod statuses are
//! scripted.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aurora_config::OrphanReap;
use aurora_protocol::common::SecretString;
use aurora_protocol::runner::{
    DesiredState, SandboxAssignment, SandboxResources, SandboxSpec, SandboxStart,
    SandboxesResponse, WorkItem, WorkItemBody,
};
use aurora_runner::api::{ApiClient, RetryPolicy};
use aurora_runner::backend::{
    Backend, BackendError, HoldCallback, HomeOutcome, ManagedObject, ObjectKind, StartRequest,
};
use aurora_runner::backends::fake::FakeBackend;
use aurora_runner::backends::kubernetes::{KubernetesBackend, KubernetesSettings, PodConfig};
use aurora_runner::executor::{Executor, ExecutorSettings};
use aurora_runner::hub::StubHub;
use aurora_runner::reconcile::{ReconcileCtx, reconcile_once};
use aurora_runner::reporter;
use http::{Method, Request, Response};
use kube::Client;
use kube::client::Body;
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NS: &str = "sbx";
const CORE: &str = "core";
const BOOT_DOC: &str = "c2VjcmV0LWJvb3QtZG9jdW1lbnQ";

/// How the fake cluster treats a newly created Pod.
#[derive(Clone, Debug)]
enum Behaviour {
    Run,
    /// Unschedulable for the first `n` reads of the Pod, then running.
    UnschedulableFor(usize),
    ImagePull,
    /// Admission says "exceeded quota" for the first `n` creates.
    QuotaFor(usize),
    /// (FIX-025) Admission refuses every pod (Pod Security).
    Refused,
    /// (FIX-025) The pod fails right after scheduling (exit code 1).
    Terminated,
    /// (FIX-025) The pod waits for its unbound home PVC (no storage class).
    PvcUnbound,
    /// (FIX-049) The pod waits for its home PVC for the first `n` reads, then runs (the
    /// provisioner caught up).
    PvcUnboundFor(usize),
}

#[derive(Default)]
struct State {
    objects: BTreeMap<(String, String), Value>, // (kind, name) -> object
    behaviour: Option<Behaviour>,
    reads: BTreeMap<String, usize>,
    quota_hits: usize,
    deletes: Vec<(String, String, Option<u64>)>,
    patches: Vec<(String, String, Value)>,
    creates: Vec<(String, String)>,
    secret_bodies: Vec<Value>,
    /// (FIX-094) Fault injection: `(kind, method, named)` → the next `n` such requests answer
    /// `status` (5xx) instead of being served; `named` is a GET of one object (vs a list).
    faults: BTreeMap<(String, String, bool), (usize, u16)>,
    /// Every create and delete in order: `(op, kind, name)`.
    log: Vec<(&'static str, String, String)>,
    /// Pods whose delete is accepted but which stay (`Terminating` on a node that is gone).
    stuck: Vec<String>,
    /// Objects another creator makes at the moment the next Pod is created.
    beside_next_pod: Vec<(String, String, Value)>,
    /// The sandbox namespace's uid; `None` answers 403 (a Role without `get` on it).
    namespace_uid: Option<String>,
    /// Pods deleted with grace 0.
    forced: Vec<String>,
    /// Every Pod as it was created.
    pod_bodies: Vec<Value>,
    /// Every Pod list fails (503) from the moment the next Pod is created.
    lists_fail_after_next_pod: bool,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);

/// The guard of every test that uses this fake: no Pod delete uses grace 0. That is a force
/// delete, which removes the Pod object before the kubelet has stopped the container, so the next
/// start finds no Pod while one may still be writing to the home. (Checked when a handle is
/// dropped: the test's own is, on the test's thread.)
impl Drop for Fake {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let forced = self.0.lock().unwrap().forced.clone();
            assert!(forced.is_empty(), "force-deleted Pods: {forced:?}");
        }
    }
}

fn status_body(code: u16, reason: &str, message: &str) -> Response<Body> {
    let v = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
                   "code": code, "reason": reason, "message": message});
    Response::builder()
        .status(code)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&v).unwrap()))
        .unwrap()
}

fn json_body(code: u16, v: &Value) -> Response<Body> {
    Response::builder()
        .status(code)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(v).unwrap()))
        .unwrap()
}

fn merge(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = json!({});
    }
    let target = target.as_object_mut().unwrap();
    for (k, v) in patch {
        if v.is_null() {
            target.remove(k);
        } else {
            merge(target.entry(k.clone()).or_insert(Value::Null), v);
        }
    }
}

fn matches_selector(obj: &Value, selector: &str) -> bool {
    selector.split(',').filter(|s| !s.is_empty()).all(|term| {
        let (k, v) = term.split_once('=').unwrap();
        obj["metadata"]["labels"][k].as_str() == Some(v)
    })
}

impl Fake {
    fn with(b: Behaviour) -> Self {
        let f = Self::default();
        f.0.lock().unwrap().behaviour = Some(b);
        f.put("services", "aurora-gateway", core_service("10.1.0.1"));
        f.put("services", "aurora-runner", core_service("10.1.0.2"));
        f
    }

    /// The next `n` requests of `method` on `kind` (a named GET when `named`, else a list or a
    /// create) answer `status`.
    fn fail_next(&self, kind: &str, method: &str, named: bool, n: usize, status: u16) {
        self.0
            .lock()
            .unwrap()
            .faults
            .insert((kind.into(), method.into(), named), (n, status));
    }

    fn put(&self, kind: &str, name: &str, v: Value) {
        self.0
            .lock()
            .unwrap()
            .objects
            .insert((kind.into(), name.into()), v);
    }

    fn names(&self, kind: &str) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .objects
            .keys()
            .filter(|(k, _)| k == kind)
            .map(|(_, n)| n.clone())
            .collect()
    }

    fn get(&self, kind: &str, name: &str) -> Option<Value> {
        self.0
            .lock()
            .unwrap()
            .objects
            .get(&(kind.into(), name.into()))
            .cloned()
    }

    fn handle(&self, method: Method, path: &str, query: &str, body: Vec<u8>) -> Response<Body> {
        let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
        if let ["api", "v1", "namespaces", ns] = segs.as_slice() {
            assert_eq!(*ns, NS, "only the sandbox namespace is read");
            assert_eq!(method, Method::GET);
            return match &self.0.lock().unwrap().namespace_uid {
                Some(uid) => json_body(
                    200,
                    &json!({"apiVersion": "v1", "kind": "Namespace",
                            "metadata": {"name": ns, "uid": uid}}),
                ),
                None => status_body(403, "Forbidden", "namespaces is forbidden"),
            };
        }
        // /api/v1/namespaces/{ns}/{kind}[/{name}]
        let ["api", "v1", "namespaces", ns, kind, rest @ ..] = segs.as_slice() else {
            return status_body(404, "NotFound", "unknown path");
        };
        if !matches!(
            *kind,
            "pods" | "secrets" | "persistentvolumeclaims" | "services" | "events"
        ) {
            return status_body(404, "NotFound", "unknown kind");
        }
        let expected_ns = if *kind == "services" { CORE } else { NS };
        assert_eq!(*ns, expected_ns, "{kind} must live in {expected_ns}");
        let mut st = self.0.lock().unwrap();
        // (FIX-094) Injected apiserver faults (a 5xx for the next n matching requests).
        if let Some((left, status)) =
            st.faults
                .get_mut(&(kind.to_string(), method.to_string(), !rest.is_empty()))
            && *left > 0
        {
            *left -= 1;
            let status = *status;
            let reason = if status == 404 {
                "NotFound"
            } else {
                "ServiceUnavailable"
            };
            return status_body(status, reason, "injected fault");
        }
        // (FIX-025) events: list filtered by the field selector's involvedObject terms.
        if *kind == "events" {
            let fields = query
                .split('&')
                .find_map(|p| p.strip_prefix("fieldSelector="))
                .map(|s| s.replace("%3D", "=").replace("%2C", ","))
                .unwrap_or_default();
            let items: Vec<Value> = st
                .objects
                .iter()
                .filter(|((k, _), _)| k == "events")
                .map(|(_, v)| v.clone())
                .filter(|e| {
                    fields.split(',').filter(|t| !t.is_empty()).all(|t| {
                        let (k, v) = t.split_once('=').unwrap();
                        match k {
                            "involvedObject.kind" => e["involvedObject"]["kind"] == v,
                            "involvedObject.name" => e["involvedObject"]["name"] == v,
                            "type" => e["type"] == v,
                            _ => true,
                        }
                    })
                })
                .collect();
            return json_body(
                200,
                &json!({"apiVersion": "v1", "kind": "EventList", "metadata": {}, "items": items}),
            );
        }
        match (method, rest) {
            (Method::GET, []) => {
                let sel = query
                    .split('&')
                    .find_map(|p| p.strip_prefix("labelSelector="))
                    .map(|s| s.replace("%3D", "=").replace("%2C", ","))
                    .unwrap_or_default();
                let mut items = Vec::new();
                let names: Vec<_> = st
                    .objects
                    .keys()
                    .filter(|(k, _)| k == kind)
                    .map(|(_, n)| n.clone())
                    .collect();
                for n in names {
                    let o = pod_view(&mut st, kind, &n);
                    if matches_selector(&o, &sel) {
                        items.push(o);
                    }
                }
                json_body(
                    200,
                    &json!({"apiVersion": "v1", "kind": "List", "metadata": {}, "items": items}),
                )
            }
            (Method::GET, [name]) => {
                if !st
                    .objects
                    .contains_key(&(kind.to_string(), name.to_string()))
                {
                    return status_body(404, "NotFound", &format!("{kind} \"{name}\" not found"));
                }
                json_body(200, &pod_view(&mut st, kind, name))
            }
            (Method::POST, []) => {
                let mut o: Value = serde_json::from_slice(&body).unwrap();
                let name = o["metadata"]["name"].as_str().unwrap().to_owned();
                if *kind == "pods" {
                    let n = match st.behaviour {
                        Some(Behaviour::QuotaFor(n)) => n,
                        _ => 0,
                    };
                    if st.quota_hits < n {
                        st.quota_hits += 1;
                        return status_body(
                            403,
                            "Forbidden",
                            "pods \"x\" is forbidden: exceeded quota: q, requested: pods=1",
                        );
                    }
                    if matches!(st.behaviour, Some(Behaviour::Refused)) {
                        return status_body(
                            403,
                            "Forbidden",
                            "pods \"x\" is forbidden: violates PodSecurity \"restricted:latest\": seccompProfile",
                        );
                    }
                }
                if *kind == "persistentvolumeclaims"
                    && matches!(
                        st.behaviour,
                        Some(Behaviour::PvcUnbound | Behaviour::PvcUnboundFor(_))
                    )
                {
                    o["status"] = json!({"phase": "Pending"});
                }
                let key = (kind.to_string(), name.clone());
                if st.objects.contains_key(&key) {
                    return status_body(
                        409,
                        "AlreadyExists",
                        &format!("{kind} \"{name}\" already exists"),
                    );
                }
                if *kind == "secrets" {
                    st.secret_bodies.push(o.clone());
                }
                o["metadata"]["creationTimestamp"] = json!("2026-01-01T00:00:00Z");
                o["metadata"]["uid"] = json!(Uuid::new_v4().to_string());
                st.creates.push((kind.to_string(), name.clone()));
                st.log.push(("create", kind.to_string(), name));
                st.objects.insert(key, o.clone());
                if *kind == "pods" {
                    st.pod_bodies.push(o.clone());
                    for (k, n, v) in std::mem::take(&mut st.beside_next_pod) {
                        st.objects.insert((k, n), v);
                    }
                    if std::mem::take(&mut st.lists_fail_after_next_pod) {
                        st.faults
                            .insert(("pods".into(), "GET".into(), false), (usize::MAX, 503));
                    }
                }
                json_body(201, &o)
            }
            (Method::DELETE, [name]) => {
                let grace = serde_json::from_slice::<Value>(&body)
                    .ok()
                    .and_then(|v| v["gracePeriodSeconds"].as_u64());
                // Every test that uses this fake guards this: grace 0 is a force delete, which
                // removes the Pod object before the kubelet has stopped the container, and the
                // next start then finds no Pod while one may still be writing to the home.
                if *kind == "pods" && grace == Some(0) {
                    st.forced.push(name.to_string());
                }
                if st.stuck.iter().any(|s| s == name) {
                    let o = st.objects[&(kind.to_string(), name.to_string())].clone();
                    return json_body(200, &o);
                }
                match st.objects.remove(&(kind.to_string(), name.to_string())) {
                    Some(o) => {
                        st.deletes.push((kind.to_string(), name.to_string(), grace));
                        st.log.push(("delete", kind.to_string(), name.to_string()));
                        json_body(200, &o)
                    }
                    None => status_body(404, "NotFound", "not found"),
                }
            }
            // A JSON merge patch (RFC 7386); every body is kept for the tests.
            (Method::PATCH, [name]) => {
                let patch: Value = serde_json::from_slice(&body).unwrap();
                st.patches
                    .push((kind.to_string(), name.to_string(), patch.clone()));
                let key = (kind.to_string(), name.to_string());
                let was_gated = st.objects.get(&key).is_some_and(is_gated);
                match st.objects.get_mut(&key) {
                    Some(o) => {
                        merge(o, &patch);
                        let o = o.clone();
                        if was_gated && !is_gated(&o) {
                            st.log.push(("ungate", kind.to_string(), name.to_string()));
                        }
                        json_body(200, &o)
                    }
                    None => status_body(404, "NotFound", "not found"),
                }
            }
            _ => status_body(405, "MethodNotAllowed", "unsupported"),
        }
    }

    fn client(&self) -> Client {
        let fake = self.clone();
        let svc = tower::service_fn(move |req: Request<Body>| {
            let fake = fake.clone();
            async move {
                let (parts, body) = req.into_parts();
                let bytes = http_body_util_collect(body).await;
                let resp = fake.handle(
                    parts.method,
                    parts.uri.path(),
                    parts.uri.query().unwrap_or(""),
                    bytes,
                );
                Ok::<_, Infallible>(resp)
            }
        });
        Client::new(svc, NS)
    }
}

async fn http_body_util_collect(body: Body) -> Vec<u8> {
    use http_body_util::BodyExt;
    body.collect().await.unwrap().to_bytes().to_vec()
}

fn core_service(ip: &str) -> Value {
    json!({"apiVersion": "v1", "kind": "Service", "metadata": {"name": "svc"}, "spec": {"clusterIP": ip}})
}

fn is_gated(pod: &Value) -> bool {
    pod["spec"]["schedulingGates"]
        .as_array()
        .is_some_and(|g| !g.is_empty())
}

/// Pods get their scripted status when read.
fn pod_view(st: &mut State, kind: &str, name: &str) -> Value {
    let mut o = st.objects[&(kind.to_string(), name.to_string())].clone();
    if kind != "pods" {
        return o;
    }
    // A Pod with a scheduling gate is never bound to a node, whatever the cluster would do next.
    if is_gated(&o) {
        o["status"] = json!({"phase": "Pending", "conditions": [{"type": "PodScheduled",
            "status": "False", "reason": "SchedulingGated",
            "message": "Scheduling is blocked due to non-empty scheduling gates"}]});
        return o;
    }
    let reads = st.reads.entry(name.to_owned()).or_insert(0);
    *reads += 1;
    let reads = *reads;
    let status = match st.behaviour.clone().unwrap_or(Behaviour::Run) {
        Behaviour::UnschedulableFor(n) if reads <= n => json!({
            "phase": "Pending",
            "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                            "message": "0/3 nodes are available: insufficient cpu"}]
        }),
        Behaviour::Terminated => json!({
            "phase": "Failed",
            "containerStatuses": [{"name": "sandbox", "image": "i", "imageID": "", "ready": false,
                "restartCount": 0, "state": {"terminated": {"exitCode": 1, "reason": "Error",
                "message": "supervisor: cannot write /run/aurora"}}}]
        }),
        Behaviour::PvcUnbound => json!({
            "phase": "Pending",
            "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/3 nodes are available: pod has unbound immediate PersistentVolumeClaims. preemption: 0/3 nodes are available"}]
        }),
        Behaviour::PvcUnboundFor(n) if reads <= n => json!({
            "phase": "Pending",
            "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/3 nodes are available: pod has unbound immediate PersistentVolumeClaims. preemption: 0/3 nodes are available"}]
        }),
        Behaviour::ImagePull => json!({
            "phase": "Pending",
            "conditions": [{"type": "PodScheduled", "status": "True"}],
            "containerStatuses": [{"name": "sandbox", "image": "i", "imageID": "", "ready": false,
                "restartCount": 0, "state": {"waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image"}}}]
        }),
        _ => json!({"phase": "Running"}),
    };
    o["status"] = status;
    o
}

#[derive(Default)]
struct Holds(AtomicUsize, Mutex<Vec<(String, String)>>);
impl HoldCallback for Holds {
    fn on_hold(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    fn progress(&self, phase: &str, detail: &str) {
        self.1.lock().unwrap().push((phase.into(), detail.into()));
    }
}
impl Holds {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
    /// (FIX-049) Detail of every progress report of `phase`.
    fn progress_of(&self, phase: &str) -> Vec<String> {
        self.1
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == phase)
            .map(|(_, d)| d.clone())
            .collect()
    }
}

fn settings(max: u32, wait: Duration) -> KubernetesSettings {
    KubernetesSettings {
        namespace: NS.into(),
        core_namespace: CORE.into(),
        gateway_service: "aurora-gateway".into(),
        runner_service: "aurora-runner".into(),
        pod: PodConfig {
            installation: "0123456789abcdef".into(),
            storage_class: None,
            runtime_class: None,
            node_selector: BTreeMap::new(),
            tolerations: vec![],
            image_pull_secrets: vec![],
        },
        max_sandboxes: max,
        capacity_wait: wait,
        start_timeout: Duration::from_secs(5),
        poll: Duration::from_millis(5),
    }
}

fn backend(fake: &Fake, max: u32, wait: Duration) -> KubernetesBackend {
    KubernetesBackend::with_client(fake.client(), settings(max, wait))
}

fn request(sandbox: Uuid, boot: Uuid) -> StartRequest {
    StartRequest {
        sandbox_id: sandbox,
        boot_id: boot,
        spec: SandboxSpec {
            image: "registry.example/aurora-sandbox:1".into(),
            env: vec![("AURORA_AGENT_HANDLE".into(), "daneel".into())],
            boot_secret: SecretString::new(BOOT_DOC),
            home_ref: format!("home-{sandbox}"),
            home_gib: 5,
            resources: SandboxResources {
                cpu_millis: 500,
                memory_mib: 1024,
                pids: 256,
            },
            labels: BTreeMap::from([("aurora.runner".into(), Uuid::nil().to_string())]),
        },
    }
}

#[tokio::test]
async fn start_creates_home_secret_and_pod() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let (sbx, boot) = (Uuid::now_v7(), Uuid::now_v7());
    let holds = Holds::default();
    let c = b.start(&request(sbx, boot), &holds).await.unwrap();
    assert!(c.0.starts_with("sbx-daneel-"), "{}", c.0);
    assert_eq!(holds.count(), 0);

    assert_eq!(
        fake.names("persistentvolumeclaims"),
        vec![format!("home-{sbx}")]
    );
    assert_eq!(fake.names("pods"), vec![c.0.clone()]);
    assert_eq!(fake.names("secrets"), vec![format!("boot-{boot}")]);

    let pod = fake.get("pods", &c.0).unwrap();
    let pod_text = serde_json::to_string(&pod).unwrap();
    assert!(
        !pod_text.contains(BOOT_DOC),
        "boot document leaked into the Pod"
    );
    let envs = pod["spec"]["containers"][0]["env"].as_array().unwrap();
    let boot_env = envs.iter().find(|e| e["name"] == "AURORA_BOOT").unwrap();
    assert!(boot_env.get("value").is_none());
    assert_eq!(
        boot_env["valueFrom"]["secretKeyRef"]["name"],
        format!("boot-{boot}")
    );
    // Host aliases come from the Service lookup in the core namespace.
    let aliases = pod["spec"]["hostAliases"].as_array().unwrap();
    assert_eq!(aliases[0]["ip"], "10.1.0.1");
    assert_eq!(aliases[1]["ip"], "10.1.0.2");

    let secret = fake.get("secrets", &format!("boot-{boot}")).unwrap();
    assert_eq!(secret["stringData"]["AURORA_BOOT"], BOOT_DOC);
    assert_eq!(secret["metadata"]["labels"]["aurora.pod"], c.0);
}

#[tokio::test]
async fn start_is_idempotent_per_boot() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let (sbx, boot) = (Uuid::now_v7(), Uuid::now_v7());
    let req = request(sbx, boot);
    let first = b.start(&req, &Holds::default()).await.unwrap();
    let pod_creates = |f: &Fake| {
        f.0.lock()
            .unwrap()
            .creates
            .iter()
            .filter(|(k, _)| k == "pods")
            .count()
    };
    assert_eq!(pod_creates(&fake), 1);
    let again = b.start(&req, &Holds::default()).await.unwrap();
    assert_eq!(again, first);
    assert_eq!(pod_creates(&fake), 1, "no second Pod");
    assert!(
        fake.0
            .lock()
            .unwrap()
            .deletes
            .iter()
            .all(|(k, ..)| k != "pods"),
        "the running Pod of the same boot is left alone"
    );
    assert_eq!(fake.names("secrets").len(), 1);
}

#[tokio::test]
async fn start_removes_other_boots_first() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let sbx = Uuid::now_v7();
    // Boot ids order by when they were made: the leftover below is from before the new boot.
    let (old_boot, stale_boot, new_boot) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let old = b
        .start(&request(sbx, old_boot), &Holds::default())
        .await
        .unwrap();

    // An unrelated sandbox must not be touched.
    let other_sbx = Uuid::now_v7();
    let other_boot = Uuid::now_v7();
    let other = b
        .start(&request(other_sbx, other_boot), &Holds::default())
        .await
        .unwrap();

    // A leftover Secret whose Pod is already gone.
    fake.put("secrets", "boot-stale", json!({
        "apiVersion": "v1", "kind": "Secret",
        "metadata": {"name": "boot-stale", "labels": {"aurora.sandbox": sbx.to_string(), "aurora.boot": stale_boot.to_string()}}
    }));

    let new = b
        .start(&request(sbx, new_boot), &Holds::default())
        .await
        .unwrap();
    assert_ne!(old, new);
    let pods = fake.names("pods");
    assert!(!pods.contains(&old.0), "old boot's Pod removed");
    assert!(pods.contains(&new.0) && pods.contains(&other.0));
    let secrets = fake.names("secrets");
    assert!(!secrets.contains(&format!("boot-{old_boot}")));
    assert!(!secrets.contains(&"boot-stale".to_string()));
    assert!(secrets.contains(&format!("boot-{new_boot}")));
    assert!(secrets.contains(&format!("boot-{other_boot}")));
    // The home is shared across boots.
    assert_eq!(
        fake.names("persistentvolumeclaims")
            .iter()
            .filter(|n| **n == format!("home-{sbx}"))
            .count(),
        1
    );
}

#[tokio::test]
async fn unschedulable_reports_hold_then_runs() {
    let fake = Fake::with(Behaviour::UnschedulableFor(3));
    let b = backend(&fake, 4, Duration::from_secs(5));
    let holds = Holds::default();
    let c = b
        .start(&request(Uuid::now_v7(), Uuid::now_v7()), &holds)
        .await
        .unwrap();
    assert_eq!(holds.count(), 1, "hold reported exactly once");
    assert!(fake.names("pods").contains(&c.0));
}

#[tokio::test]
async fn unschedulable_times_out_and_cleans_up() {
    let fake = Fake::with(Behaviour::UnschedulableFor(usize::MAX));
    let b = backend(&fake, 4, Duration::from_millis(60));
    let holds = Holds::default();
    let err = b
        .start(&request(Uuid::now_v7(), Uuid::now_v7()), &holds)
        .await
        .unwrap_err();
    assert!(matches!(err, BackendError::WakeCapacityTimeout), "{err:?}");
    assert_eq!(err.reason_code(), "at_capacity");
    assert_eq!(holds.count(), 1);
    assert!(fake.names("pods").is_empty());
    assert!(fake.names("secrets").is_empty(), "boot Secret removed");
    assert_eq!(
        fake.names("persistentvolumeclaims").len(),
        1,
        "the home stays"
    );
}

/// (FIX-094 LIFE-10) One 503 on the pod GET while the start waits does not fail the start and
/// does not delete the pod; the next poll reads it and the start succeeds.
#[tokio::test]
async fn a_503_on_the_pod_get_does_not_fail_or_delete_a_starting_pod() {
    let fake = Fake::with(Behaviour::UnschedulableFor(2));
    fake.fail_next("pods", "GET", true, 3, 503);
    let b = backend(&fake, 4, Duration::from_secs(30));
    let holds = Holds::default();
    let req = request(Uuid::now_v7(), Uuid::now_v7());
    b.start(&req, &holds)
        .await
        .expect("a transient apiserver error must not end the start");
    assert_eq!(fake.names("pods").len(), 1, "the pod was not deleted");
    assert!(
        fake.0
            .lock()
            .unwrap()
            .deletes
            .iter()
            .all(|(kind, _, _)| kind != "pods"),
        "no pod delete was issued"
    );
}

/// (FIX-094 LIFE-10) A 503 on the pod *list* at the start of an attempt is retried too.
#[tokio::test]
async fn a_503_on_the_pod_list_is_retried() {
    let fake = Fake::with(Behaviour::Run);
    fake.fail_next("pods", "GET", false, 2, 503);
    let b = backend(&fake, 4, Duration::from_secs(30));
    b.start(&request(Uuid::now_v7(), Uuid::now_v7()), &Holds::default())
        .await
        .expect("the list is retried");
}

/// (FIX-094 RUN-5) A `Lost` home claim is classified at once as `home_volume_unbound`, not
/// waited out to the start deadline with a generic reason.
#[tokio::test]
async fn a_lost_home_claim_is_home_volume_unbound() {
    let fake = Fake::with(Behaviour::PvcUnbound);
    let req = request(Uuid::now_v7(), Uuid::now_v7());
    fake.put(
        "persistentvolumeclaims",
        &req.spec.home_ref,
        json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
               "metadata": {"name": req.spec.home_ref, "labels": {"aurora.managed": "true",
                            "aurora.sandbox": req.sandbox_id.to_string()}},
               "spec": {"accessModes": ["ReadWriteOnce"], "volumeName": "pv-gone",
                        "resources": {"requests": {"storage": "5Gi"}}},
               "status": {"phase": "Lost"}}),
    );
    let b = backend(&fake, 4, Duration::from_secs(600));
    let started = std::time::Instant::now();
    let err = b.start(&req, &Holds::default()).await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5), "failed fast");
    assert_eq!(err.reason_code(), "home_volume_unbound", "{err:?}");
    assert!(err.sanitized_message().contains("Lost"), "{err:?}");
}

#[tokio::test]
async fn unschedulable_without_wait_is_immediate_capacity_error() {
    let fake = Fake::with(Behaviour::UnschedulableFor(usize::MAX));
    let b = backend(&fake, 4, Duration::ZERO);
    let holds = Holds::default();
    let err = b
        .start(&request(Uuid::now_v7(), Uuid::now_v7()), &holds)
        .await
        .unwrap_err();
    assert!(matches!(err, BackendError::Capacity(_)), "{err:?}");
    assert_eq!(holds.count(), 0);
    assert!(fake.names("pods").is_empty());
}

fn warning(kind: &str, name: &str, reason: &str, message: &str, at: &str) -> Value {
    json!({"apiVersion": "v1", "kind": "Event",
           "metadata": {"name": format!("{name}.{reason}.{at}"), "namespace": NS},
           "involvedObject": {"kind": kind, "name": name, "namespace": NS},
           "reason": reason, "message": message, "type": "Warning",
           "lastTimestamp": at})
}

/// (FIX-025, coordinator: owner's production cluster) A pod waiting for an unbound home PVC
/// whose claim has a `FailedBinding` warning fails fast with `home_volume_unbound` and the
/// claim's message, without a capacity hold and without waiting the capacity wait out.
#[tokio::test]
async fn unbound_home_volume_fails_fast_with_its_own_reason() {
    let fake = Fake::with(Behaviour::PvcUnbound);
    let req = request(Uuid::now_v7(), Uuid::now_v7());
    fake.put(
        "events",
        "e1",
        warning(
            "PersistentVolumeClaim",
            &req.spec.home_ref,
            "FailedBinding",
            "no persistent volumes available for this claim and no storage class is set",
            "2026-11-10T10:00:00Z",
        ),
    );
    // A capacity wait far longer than the test: failing fast must not wait it out.
    let b = backend(&fake, 4, Duration::from_secs(600));
    let holds = Holds::default();
    let started = std::time::Instant::now();
    let err = b.start(&req, &holds).await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(matches!(err, BackendError::HomeVolumeUnbound(_)), "{err:?}");
    assert_eq!(err.reason_code(), "home_volume_unbound");
    let m = err.sanitized_message();
    assert!(m.contains("no storage class is set"), "{m}");
    assert!(m.contains("runner.k8s.storageClass"), "{m}");
    assert_eq!(holds.count(), 0, "not a capacity hold");
    assert!(fake.names("pods").is_empty(), "the pod is removed");
    let ev = b.start_events(&req).await;
    assert!(ev.iter().any(|e| e.starts_with("FailedBinding:")), "{ev:?}");
}

fn normal(kind: &str, name: &str, reason: &str, message: &str, at: &str) -> Value {
    let mut e = warning(kind, name, reason, message, at);
    e["type"] = json!("Normal");
    e
}

const RACE: &str = "Error saving claim: Operation cannot be fulfilled on persistentvolumeclaims: \
    the object has been modified; please apply your changes to the latest version and try again";

/// (FIX-049) The owner's manila CephFS sequence: the claim pins a class, the in-tree controller
/// loses the annotation race (`ProvisioningFailed`), then the external provisioner works.
fn seed_manila_claim(fake: &Fake, home: &str) {
    // A home claim is named `home-<sandbox id>` and labelled with that id.
    let sandbox = home.trim_start_matches("home-");
    fake.put(
        "persistentvolumeclaims",
        home,
        json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
               "metadata": {"name": home, "labels": {"aurora.managed": "true",
                                                      "aurora.sandbox": sandbox}},
               "spec": {"accessModes": ["ReadWriteOnce"],
                        "storageClassName": "prevessin-cephfs-ssd-a-delete",
                        "resources": {"requests": {"storage": "5Gi"}}},
               "status": {"phase": "Pending"}}),
    );
}

fn rfc3339(ago_secs: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::seconds(ago_secs))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// (FIX-049, a) `ProvisioningFailed` followed by the provisioner's own `Provisioning` /
/// `ProvisioningSucceeded` is slow provisioning, not a failure: the start waits and proceeds,
/// the pod is kept. Fails without the fix (the old code failed on the warning alone).
#[tokio::test]
async fn provisioning_failed_superseded_by_the_provisioner_does_not_fail_the_start() {
    let fake = Fake::with(Behaviour::PvcUnboundFor(3));
    let req = request(Uuid::now_v7(), Uuid::now_v7());
    let home = req.spec.home_ref.clone();
    let pvc = "PersistentVolumeClaim";
    // Old enough that only the supersession keeps the start alive.
    fake.put(
        "events",
        "e1",
        warning(pvc, &home, "ProvisioningFailed", RACE, &rfc3339(600)),
    );
    fake.put(
        "events",
        "e2",
        normal(
            pvc,
            &home,
            "Provisioning",
            "External provisioner is provisioning volume",
            &rfc3339(590),
        ),
    );
    fake.put(
        "events",
        "e3",
        normal(
            pvc,
            &home,
            "ProvisioningSucceeded",
            "Successfully provisioned volume pvc-8e931fc3",
            &rfc3339(580),
        ),
    );
    let b = backend(&fake, 4, Duration::from_secs(600));
    let holds = Holds::default();
    let c = b.start(&req, &holds).await.unwrap();
    assert!(fake.names("pods").contains(&c.0), "pod kept");
    assert_eq!(holds.count(), 0, "not a capacity hold");
    assert!(
        !holds.progress_of("provisioning").is_empty()
            || !holds.progress_of("scheduling").is_empty(),
        "waited for the volume"
    );
}

/// (FIX-049, b) A `ProvisioningFailed` that is the newest event and older than the grace fails
/// fast with the event's message; the claim pins a class, so no storage-class hint but the
/// class name.
#[tokio::test]
async fn stale_unrecovered_provisioning_failed_fails_fast_without_the_class_hint() {
    let fake = Fake::with(Behaviour::PvcUnbound);
    let req = request(Uuid::now_v7(), Uuid::now_v7());
    let home = req.spec.home_ref.clone();
    seed_manila_claim(&fake, &home);
    fake.put(
        "events",
        "e1",
        warning(
            "PersistentVolumeClaim",
            &home,
            "ProvisioningFailed",
            RACE,
            &rfc3339(300),
        ),
    );
    let b = backend(&fake, 4, Duration::from_secs(600));
    let holds = Holds::default();
    let err = b.start(&req, &holds).await.unwrap_err();
    assert!(matches!(err, BackendError::HomeVolumeUnbound(_)), "{err:?}");
    assert_eq!(err.reason_code(), "home_volume_unbound");
    let m = err.sanitized_message();
    assert!(m.contains("the object has been modified"), "{m}");
    assert!(m.contains("`prevessin-cephfs-ssd-a-delete`"), "{m}");
    assert!(!m.contains("runner.k8s.storageClass"), "{m}");
    assert!(fake.names("pods").is_empty(), "the pod is removed");
}

/// (FIX-049, c) A fresh `ProvisioningFailed` (within the grace) keeps the start waiting and
/// reports `provisioning` progress with the warning; the pod is kept.
#[tokio::test]
async fn fresh_provisioning_failed_keeps_waiting_with_provisioning_progress() {
    let fake = Fake::with(Behaviour::PvcUnboundFor(3));
    let req = request(Uuid::now_v7(), Uuid::now_v7());
    let home = req.spec.home_ref.clone();
    seed_manila_claim(&fake, &home);
    fake.put(
        "events",
        "e1",
        warning(
            "PersistentVolumeClaim",
            &home,
            "ProvisioningFailed",
            RACE,
            &rfc3339(5),
        ),
    );
    let b = backend(&fake, 4, Duration::from_secs(600));
    let holds = Holds::default();
    let c = b.start(&req, &holds).await.unwrap();
    assert!(fake.names("pods").contains(&c.0), "pod kept");
    let p = holds.progress_of("provisioning");
    assert!(!p.is_empty(), "provisioning progress reported");
    assert!(p[0].contains("the object has been modified"), "{p:?}");
}

/// (FIX-025) After `runner.k8s.storageClass` is set, a never-bound home claim with another
/// class is recreated with the configured one; a bound claim is never touched.
#[tokio::test]
async fn never_bound_home_claim_is_recreated_with_the_configured_class() {
    let fake = Fake::with(Behaviour::Run);
    let mut s = settings(4, Duration::ZERO);
    s.pod.storage_class = Some("fast".into());
    let b = KubernetesBackend::with_client(fake.client(), s);
    let (sb, sb2) = (Uuid::now_v7(), Uuid::now_v7());
    let pvc = |name: &str, status: Value, volume: Option<&str>| {
        json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
               "metadata": {"name": name, "labels": {"aurora.managed": "true",
                            "aurora.sandbox": name.trim_start_matches("home-")}},
               "spec": {"accessModes": ["ReadWriteOnce"], "volumeName": volume,
                        "resources": {"requests": {"storage": "5Gi"}}},
               "status": status})
    };
    let pending = format!("home-{sb}");
    let bound = format!("home-{sb2}");
    fake.put(
        "persistentvolumeclaims",
        &pending,
        pvc(&pending, json!({"phase": "Pending"}), None),
    );
    fake.put(
        "persistentvolumeclaims",
        &bound,
        pvc(&bound, json!({"phase": "Bound"}), Some("pv-1")),
    );
    b.provision_home(sb, &pending, 5).await.unwrap();
    b.provision_home(sb2, &bound, 5).await.unwrap();
    let now = fake.get("persistentvolumeclaims", &pending).unwrap();
    assert_eq!(now["spec"]["storageClassName"], "fast", "recreated");
    let kept = fake.get("persistentvolumeclaims", &bound).unwrap();
    assert!(
        kept["spec"]["storageClassName"].is_null(),
        "bound claim untouched"
    );
    let deletes = fake.0.lock().unwrap().deletes.clone();
    assert!(
        deletes
            .iter()
            .any(|(k, n, _)| k == "persistentvolumeclaims" && *n == pending)
    );
    assert!(!deletes.iter().any(|(_, n, _)| *n == bound));
}

/// (FIX-025, C-581) Admission refusal is `pod_refused` with the API server's message.
#[tokio::test]
async fn refused_pod_creation_is_pod_refused_with_the_server_message() {
    let fake = Fake::with(Behaviour::Refused);
    let b = backend(&fake, 4, Duration::from_secs(60));
    let err = b
        .start(&request(Uuid::now_v7(), Uuid::now_v7()), &Holds::default())
        .await
        .unwrap_err();
    assert_eq!(err.reason_code(), "pod_refused", "{err:?}");
    assert!(err.sanitized_message().contains("violates PodSecurity"));
    assert!(fake.names("pods").is_empty());
    assert!(fake.names("secrets").is_empty(), "boot Secret removed");
}

/// (FIX-025, C-581) A pod that ends while starting is `pod_failed` with exit code and reason.
#[tokio::test]
async fn pod_ending_while_starting_is_pod_failed_with_exit_code() {
    let fake = Fake::with(Behaviour::Terminated);
    let b = backend(&fake, 4, Duration::ZERO);
    let err = b
        .start(&request(Uuid::now_v7(), Uuid::now_v7()), &Holds::default())
        .await
        .unwrap_err();
    assert_eq!(err.reason_code(), "pod_failed", "{err:?}");
    let m = err.sanitized_message();
    assert!(m.contains("exit code 1 (Error)"), "{m}");
    assert!(fake.names("pods").is_empty());
}

#[tokio::test]
async fn quota_exceeded_holds_then_succeeds() {
    let fake = Fake::with(Behaviour::QuotaFor(2));
    let b = backend(&fake, 4, Duration::from_secs(5));
    let holds = Holds::default();
    b.start(&request(Uuid::now_v7(), Uuid::now_v7()), &holds)
        .await
        .unwrap();
    assert_eq!(holds.count(), 1);
    assert_eq!(fake.names("pods").len(), 1);
}

#[tokio::test]
async fn max_sandboxes_is_enforced_like_podman() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 1, Duration::ZERO);
    b.start(&request(Uuid::now_v7(), Uuid::now_v7()), &Holds::default())
        .await
        .unwrap();
    let err = b
        .start(&request(Uuid::now_v7(), Uuid::now_v7()), &Holds::default())
        .await
        .unwrap_err();
    assert!(matches!(err, BackendError::Capacity(_)), "{err:?}");
    assert_eq!(fake.names("pods").len(), 1);
}

#[tokio::test]
async fn image_pull_failure_maps_to_image_unavailable() {
    let fake = Fake::with(Behaviour::ImagePull);
    let b = backend(&fake, 4, Duration::ZERO);
    let err = b
        .start(&request(Uuid::now_v7(), Uuid::now_v7()), &Holds::default())
        .await
        .unwrap_err();
    assert!(matches!(err, BackendError::ImageUnavailable(_)), "{err:?}");
    assert_eq!(err.reason_code(), "image_unavailable");
    assert!(fake.names("pods").is_empty());
    assert!(fake.names("secrets").is_empty());
}

#[tokio::test]
async fn missing_service_is_a_clear_error() {
    let fake = Fake::with(Behaviour::Run);
    fake.0
        .lock()
        .unwrap()
        .objects
        .remove(&("services".to_string(), "aurora-gateway".to_string()));
    let b = backend(&fake, 4, Duration::ZERO);
    let err = b
        .start(&request(Uuid::now_v7(), Uuid::now_v7()), &Holds::default())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("aurora-gateway"), "{err}");
    assert!(fake.names("pods").is_empty());
}

#[tokio::test]
async fn stop_removes_pod_and_secret_but_keeps_the_pvc() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let sbx = Uuid::now_v7();
    let c = b
        .start(&request(sbx, Uuid::now_v7()), &Holds::default())
        .await
        .unwrap();
    b.stop(&c, Duration::from_secs(20)).await.unwrap();
    assert!(fake.names("pods").is_empty());
    assert!(fake.names("secrets").is_empty());
    assert_eq!(
        fake.names("persistentvolumeclaims"),
        vec![format!("home-{sbx}")]
    );
    {
        let st = fake.0.lock().unwrap();
        let pod_delete = st.deletes.iter().find(|(k, ..)| k == "pods").unwrap();
        assert_eq!(pod_delete.2, Some(20), "stop passes the grace period");
        assert!(
            st.deletes
                .iter()
                .all(|(k, ..)| k != "persistentvolumeclaims")
        );
    }
    // Stopping again is fine.
    b.stop(&c, Duration::from_secs(1)).await.unwrap();
}

#[tokio::test]
async fn inspect_list_and_destroy() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let (sbx, boot) = (Uuid::now_v7(), Uuid::now_v7());
    assert!(b.inspect(sbx).await.unwrap().is_none());
    let c = b
        .start(&request(sbx, boot), &Holds::default())
        .await
        .unwrap();

    let o = b.inspect(sbx).await.unwrap().unwrap();
    assert_eq!(o.container, c);
    assert!(o.running);
    assert_eq!(o.boot_id, Some(boot));
    assert_eq!(o.phase, "running");
    let observed = o.observed.unwrap();
    assert_eq!((observed.cpu_millis, observed.memory_mib), (500, 1024));

    let objs = b.list_managed().await.unwrap();
    let kinds: Vec<_> = objs.iter().map(|o| o.kind).collect();
    assert!(kinds.contains(&ObjectKind::Container));
    assert!(kinds.contains(&ObjectKind::Home));
    assert!(kinds.contains(&ObjectKind::Secret));
    let pod = objs
        .iter()
        .find(|o| o.kind == ObjectKind::Container)
        .unwrap();
    assert_eq!(pod.sandbox_id, Some(sbx));
    assert_eq!(pod.boot_id, Some(boot));
    assert_eq!(
        pod.runner.as_deref(),
        Some(Uuid::nil().to_string().as_str())
    );
    assert_eq!(pod.installation.as_deref(), Some("0123456789abcdef"));
    assert!(pod.running);

    // Destroying a home deletes the PVC; destroying the container removes Pod + Secret.
    let home = objs.iter().find(|o| o.kind == ObjectKind::Home).unwrap();
    b.destroy(pod).await.unwrap();
    assert!(fake.names("pods").is_empty() && fake.names("secrets").is_empty());
    assert_eq!(fake.names("persistentvolumeclaims").len(), 1);
    b.destroy(home).await.unwrap();
    assert!(fake.names("persistentvolumeclaims").is_empty());
    b.destroy(home).await.unwrap(); // already gone
}

#[tokio::test]
async fn provision_home_is_idempotent_and_validates_the_name() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let sbx = Uuid::now_v7();
    let name = format!("home-{sbx}");
    b.provision_home(sbx, &name, 3).await.unwrap();
    b.provision_home(sbx, &name, 3).await.unwrap();
    assert_eq!(fake.names("persistentvolumeclaims"), vec![name.clone()]);
    let pvc = fake.get("persistentvolumeclaims", &name).unwrap();
    assert_eq!(pvc["spec"]["resources"]["requests"]["storage"], "3Gi");
    assert_eq!(pvc["spec"]["accessModes"][0], "ReadWriteOnce");
    assert!(b.provision_home(sbx, "../etc", 1).await.is_err());
    assert!(b.provision_home(sbx, "Home_X", 1).await.is_err());
}

/// The token hash of [`settings`], and of the token after a rotation.
const OLD_INSTALLATION: &str = "0123456789abcdef";
const NEW_INSTALLATION: &str = "fedcba9876543210";

fn rotated_backend(fake: &Fake, max: u32) -> KubernetesBackend {
    let mut s = settings(max, Duration::ZERO);
    s.pod.installation = NEW_INSTALLATION.into();
    KubernetesBackend::with_client(fake.client(), s)
}

/// One reconcile pass of the rotated runner (runner id nil, as [`request`] labels it) against an
/// API that assigns it `assigned`.
async fn rotated_pass(
    b: &KubernetesBackend,
    assigned: &[(Uuid, Option<Uuid>)],
) -> aurora_runner::reconcile::ReconcileOutcome {
    let ids: Vec<Uuid> = assigned.iter().map(|a| a.0).collect();
    pass(
        b,
        NEW_INSTALLATION,
        assigned,
        json!({ "known": ids, "existing": ids }),
    )
    .await
}

/// A home whose sandbox no runner holds (after a lost runner) is kept; it goes once the agent is
/// deleted. An API that does not say which sandboxes exist gets no home removed.
#[tokio::test]
async fn a_home_goes_only_when_no_sandbox_row_has_its_id() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let sbx = Uuid::now_v7();
    let home = format!("home-{sbx}");
    b.provision_home(sbx, &home, 1).await.unwrap();

    for check in [
        json!({ "known": [], "existing": [sbx] }),
        // An older API.
        json!({ "known": [] }),
    ] {
        let out = pass(&b, OLD_INSTALLATION, &[], check).await;
        assert!(out.destroyed.is_empty(), "{out:?}");
        assert_eq!(
            fake.names("persistentvolumeclaims"),
            std::slice::from_ref(&home)
        );
    }

    let out = pass(
        &b,
        OLD_INSTALLATION,
        &[],
        json!({ "known": [], "existing": [] }),
    )
    .await;
    assert_eq!(out.destroyed, std::slice::from_ref(&home));
    assert!(fake.names("persistentvolumeclaims").is_empty());
}

async fn pass(
    b: &KubernetesBackend,
    installation: &str,
    assigned: &[(Uuid, Option<Uuid>)],
    check: Value,
) -> aurora_runner::reconcile::ReconcileOutcome {
    let server = MockServer::start().await;
    let sandboxes = assigned
        .iter()
        .map(|(sandbox, boot)| SandboxAssignment {
            sandbox_id: *sandbox,
            agent_id: Uuid::new_v4(),
            boot_id: *boot,
            desired: DesiredState::Running,
            home_ref: format!("home-{sandbox}"),
        })
        .collect();
    Mock::given(method("GET"))
        .and(path("/v1/runner/sandboxes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(SandboxesResponse { sandboxes }))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/runner/sandboxes/check"))
        .respond_with(ResponseTemplate::new(200).set_body_json(check))
        .mount(&server)
        .await;
    let retry = RetryPolicy {
        attempts: 1,
        initial: Duration::from_millis(1),
        max: Duration::from_millis(1),
    };
    let api = ApiClient::new(&server.uri(), "aur_new", retry).unwrap();
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let (sink, _) = reporter::spawn(
        Arc::new(ApiClient::new(&server.uri(), "aur_new", retry).unwrap()),
        rx,
    );
    let exec = Executor::new(
        Arc::new(FakeBackend::new(1)),
        Arc::new(StubHub::default()),
        sink,
        ExecutorSettings::default(),
    );
    let ctx = ReconcileCtx {
        runner_id: Uuid::nil(),
        installation,
        mode: OrphanReap::Reap,
        grace: Duration::ZERO,
        now: chrono::Utc::now(),
    };
    reconcile_once(&api, b, &exec, &ctx).await.unwrap()
}

#[tokio::test]
async fn after_a_token_change_home_and_pod_are_adopted_and_later_removed() {
    let fake = Fake::with(Behaviour::Run);
    let (sbx, boot) = (Uuid::now_v7(), Uuid::now_v7());
    let pod = backend(&fake, 4, Duration::ZERO)
        .start(&request(sbx, boot), &Holds::default())
        .await
        .unwrap()
        .0;
    let home = format!("home-{sbx}");
    let labels_of =
        |kind: &str, name: &str| fake.get(kind, name).unwrap()["metadata"]["labels"].clone();
    let pod_before = labels_of("pods", &pod);
    let home_before = labels_of("persistentvolumeclaims", &home);
    let secret_before = labels_of("secrets", &format!("boot-{boot}"));
    // The start's own patch (it opens the scheduling gate) is not what this test counts.
    fake.0.lock().unwrap().patches.clear();
    let b = rotated_backend(&fake, 1);

    let out = rotated_pass(&b, &[(sbx, Some(boot))]).await;

    assert_eq!(out.adopted, [pod.clone(), home.clone()]);
    assert!(out.destroyed.is_empty(), "{out:?}");
    // Only the one label changed, by a merge patch holding only that label.
    for (kind, name, mut before) in [
        ("pods", &pod, pod_before),
        ("persistentvolumeclaims", &home, home_before),
    ] {
        assert_eq!(before["aurora.installation"], OLD_INSTALLATION);
        before["aurora.installation"] = json!(NEW_INSTALLATION);
        assert_eq!(labels_of(kind, name), before);
    }
    {
        let st = fake.0.lock().unwrap();
        let body = json!({"metadata": {"labels": {"aurora.installation": NEW_INSTALLATION}}});
        assert_eq!(
            st.patches,
            [
                ("pods".to_owned(), pod.clone(), body.clone()),
                ("persistentvolumeclaims".to_owned(), home.clone(), body),
            ],
            "the boot Secret is never patched"
        );
        assert!(st.deletes.is_empty());
    }
    assert_eq!(labels_of("secrets", &format!("boot-{boot}")), secret_before);
    // The adopted Pod counts against max_sandboxes again.
    let err = b
        .start(&request(Uuid::now_v7(), Uuid::now_v7()), &Holds::default())
        .await
        .unwrap_err();
    assert!(matches!(err, BackendError::Capacity(_)), "{err:?}");

    // The agent is deleted: Pod, its old-label boot Secret and the home all go.
    rotated_pass(&b, &[]).await;
    assert!(fake.names("pods").is_empty());
    assert!(fake.names("persistentvolumeclaims").is_empty());
    assert!(!fake.names("secrets").contains(&format!("boot-{boot}")));
}

#[tokio::test]
async fn a_role_without_patch_is_named_and_the_pass_goes_on() {
    let fake = Fake::with(Behaviour::Run);
    let sbx = Uuid::now_v7();
    let home = format!("home-{sbx}");
    backend(&fake, 4, Duration::ZERO)
        .provision_home(sbx, &home, 1)
        .await
        .unwrap();
    // An orphan the rotated runner already owns: unknown sandbox, its own label.
    let orphan = Uuid::now_v7();
    let orphan_home = format!("home-{orphan}");
    let b = rotated_backend(&fake, 4);
    b.provision_home(orphan, &orphan_home, 1).await.unwrap();

    // The backend's own error says which permission and where.
    fake.fail_next("persistentvolumeclaims", "PATCH", true, 1, 403);
    let obj = b
        .list_managed()
        .await
        .unwrap()
        .into_iter()
        .find(|o| o.reference == home)
        .unwrap();
    let err = b
        .set_installation(&obj, NEW_INSTALLATION)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("`patch`") && err.contains("`persistentvolumeclaims`") && err.contains(NS),
        "{err}"
    );

    fake.fail_next("persistentvolumeclaims", "PATCH", true, 1, 403);
    let out = rotated_pass(&b, &[(sbx, None)]).await;
    assert!(out.adopted.is_empty(), "{out:?}");
    assert_eq!(out.destroyed, [orphan_home]);
    assert_eq!(
        fake.names("persistentvolumeclaims"),
        std::slice::from_ref(&home)
    );
    let kept = fake.get("persistentvolumeclaims", &home).unwrap();
    assert_eq!(
        kept["metadata"]["labels"]["aurora.installation"],
        OLD_INSTALLATION
    );
}

#[tokio::test]
async fn relabelling_a_missing_object_is_not_an_error_and_a_secret_is_never_patched() {
    let fake = Fake::with(Behaviour::Run);
    let b = rotated_backend(&fake, 4);
    let mut obj = ManagedObject {
        kind: ObjectKind::Home,
        reference: "gone".into(),
        sandbox_id: Some(Uuid::now_v7()),
        boot_id: None,
        runner: None,
        installation: Some(OLD_INSTALLATION.into()),
        created_at: chrono::Utc::now(),
        running: false,
        gated: false,
    };
    for kind in [ObjectKind::Home, ObjectKind::Container] {
        obj.kind = kind;
        assert!(!b.set_installation(&obj, NEW_INSTALLATION).await.unwrap());
    }
    let patched = fake.0.lock().unwrap().patches.len();
    obj.kind = ObjectKind::Secret;
    assert!(!b.set_installation(&obj, NEW_INSTALLATION).await.unwrap());
    assert_eq!(fake.0.lock().unwrap().patches.len(), patched);
}

fn runner_config(k8s_toml: &str) -> aurora_config::RunnerConfig {
    const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    let dir = std::env::temp_dir().join(format!(
        "aurora-k8s-cfg-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("aurora.toml");
    std::fs::write(
        &path,
        format!(
            "[server]\nexternal_url = \"https://aurora.example.org\"\n\
             [runner]\nbackend = \"kubernetes\"\napi_url = \"http://api:4101\"\ncapacity_wait_secs = 7\n\
             [runner.k8s]\n{k8s_toml}\n"
        ),
    )
    .unwrap();
    let env = [
        ("AURORA_RUNNER_TOKEN", "aur_abc"),
        ("AURORA_RUNNER_SESSION_KEY", KEY),
    ]
    .map(|(a, b)| (a.to_owned(), b.to_owned()));
    aurora_config::load(Some(&path), env.into_iter())
        .unwrap()
        .runner_config()
        .unwrap()
}

// FIX-011 (C-191): `runner.sandbox_*` / `runner.home_gib` become the advertised defaults
// (docs/15: 1 CPU, 2048 MiB, 512 pids, 10 GiB).
#[test]
fn runner_settings_advertise_the_configured_sandbox_defaults() {
    let s = aurora_runner::runner::RunnerSettings::from_config(&runner_config(""));
    let d = s.defaults.unwrap();
    assert_eq!(
        (d.cpu_millis, d.memory_mib, d.pids, d.home_gib),
        (1000, 2048, 512, 10)
    );
}

#[test]
fn settings_come_from_config() {
    let cfg = runner_config(
        "namespace = \"sbx\"\ncore_namespace = \"core\"\nstorage_class = \"fast\"\n\
         runtime_class = \"gvisor\"\ngateway_service = \"gw\"\nrunner_service = \"rn\"\n\
         node_selector = { pool = \"sandbox\" }\n\
         image_pull_secrets = [\"regcred\", \"second\"]\n\
         tolerations = [{ key = \"sandbox\", operator = \"Exists\", effect = \"NoSchedule\" }]",
    );
    let s = KubernetesSettings::from_config(&cfg).unwrap();
    assert_eq!(
        (s.namespace.as_str(), s.core_namespace.as_str()),
        ("sbx", "core")
    );
    assert_eq!(
        (s.gateway_service.as_str(), s.runner_service.as_str()),
        ("gw", "rn")
    );
    assert_eq!(s.pod.storage_class.as_deref(), Some("fast"));
    assert_eq!(s.pod.runtime_class.as_deref(), Some("gvisor"));
    assert_eq!(s.pod.node_selector["pool"], "sandbox");
    assert_eq!(s.pod.image_pull_secrets, ["regcred", "second"]);
    assert_eq!(s.pod.tolerations.len(), 1);
    assert_eq!(s.pod.tolerations[0].key.as_deref(), Some("sandbox"));
    assert_eq!(s.capacity_wait, Duration::from_secs(7));
    assert_eq!(s.pod.installation.len(), 16);

    // Defaults.
    let s = KubernetesSettings::from_config(&runner_config("")).unwrap();
    assert_eq!(s.namespace, "aurora-sandboxes");
    assert_eq!(s.gateway_service, "aurora-gateway");
    assert_eq!(s.runner_service, "aurora-runner");

    // A malformed toleration stops startup with a pointer to the key.
    let bad = runner_config("tolerations = [{ key = 5 }]");
    let err = KubernetesSettings::from_config(&bad).unwrap_err();
    assert!(err.contains("runner.k8s.tolerations[0]"), "{err}");
}

// ------------------------------------------------------------------ no forced deletes

/// The grace of each Pod delete, in order.
fn pod_delete_graces(fake: &Fake) -> Vec<Option<u64>> {
    let st = fake.0.lock().unwrap();
    st.deletes
        .iter()
        .filter(|(k, ..)| k == "pods")
        .map(|(.., grace)| *grace)
        .collect()
}

/// A Pod that looks `Pending` may already run on a slow or cut-off node: the cleanup of a failed
/// start gives it a grace period, so that the object stays until the kubelet confirms the stop.
#[tokio::test]
async fn a_failed_start_removes_its_pod_with_a_grace_period() {
    let fake = Fake::with(Behaviour::ImagePull);
    let (sbx, boot) = (Uuid::now_v7(), Uuid::now_v7());
    backend(&fake, 4, Duration::ZERO)
        .start(&request(sbx, boot), &Holds::default())
        .await
        .unwrap_err();
    let graces = pod_delete_graces(&fake);
    assert!(
        !graces.is_empty() && graces.iter().all(|g| g.is_some_and(|g| g >= 1)),
        "{graces:?}"
    );
}

/// A stop asked for with no grace still sends one.
#[tokio::test]
async fn a_stop_with_no_grace_is_not_a_force_delete() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let (sbx, boot) = (Uuid::now_v7(), Uuid::now_v7());
    let c = b
        .start(&request(sbx, boot), &Holds::default())
        .await
        .unwrap();
    b.stop(&c, Duration::ZERO).await.unwrap();
    assert_eq!(pod_delete_graces(&fake), [Some(1)]);
}

// ------------------------------------------------- an agent that moves to another runner

/// A start of `sandbox` placed on `runner`.
fn request_on(runner: Uuid, sandbox: Uuid, boot: Uuid) -> StartRequest {
    let mut r = request(sandbox, boot);
    r.spec.labels = BTreeMap::from([("aurora.runner".into(), runner.to_string())]);
    r
}

/// The Pod another creator would make for `boot` of `sandbox` on `runner`.
fn foreign_pod(runner: Uuid, sandbox: Uuid, boot: Uuid) -> Value {
    json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "sbx-other", "labels": {
        "aurora.managed": "true", "aurora.runner": runner.to_string(),
        "aurora.sandbox": sandbox.to_string(), "aurora.boot": boot.to_string()}},
        "spec": {"containers": [{"name": "sandbox", "image": "i"}]}})
}

const DATA_MARKER: &str = "aurora.test/data";

/// Runner A runs the sandbox; its home gets a marker standing for the agent's files.
async fn started_on_a(fake: &Fake, a: Uuid, sbx: Uuid) -> (String, Uuid) {
    let boot = Uuid::now_v7();
    let pod = backend(fake, 4, Duration::ZERO)
        .start(&request_on(a, sbx, boot), &Holds::default())
        .await
        .unwrap()
        .0;
    let home = format!("home-{sbx}");
    let mut pvc = fake.get("persistentvolumeclaims", &home).unwrap();
    pvc["metadata"]["annotations"] = json!({ DATA_MARKER: "kept" });
    fake.put("persistentvolumeclaims", &home, pvc);
    (pod, boot)
}

/// The namespace's claim quota is used up, so no claim can be created, the existing one's name
/// included: quota admission answers before the name conflict. The home is found and used.
#[tokio::test]
async fn a_runner_taking_over_reuses_the_home_even_when_no_claim_can_be_created() {
    let fake = Fake::with(Behaviour::Run);
    let (a, b_id, sbx) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::now_v7());
    let (old_pod, _) = started_on_a(&fake, a, sbx).await;
    let home = format!("home-{sbx}");
    let before = fake.0.lock().unwrap().log.len();
    fake.fail_next("persistentvolumeclaims", "POST", false, 8, 403);

    let b = rotated_backend(&fake, 4);
    let req = request_on(b_id, sbx, Uuid::now_v7());
    b.provision_home(sbx, &req.spec.home_ref, req.spec.home_gib)
        .await
        .unwrap();
    let new_pod = b.start(&req, &Holds::default()).await.unwrap().0;

    assert_eq!(
        fake.names("persistentvolumeclaims"),
        std::slice::from_ref(&home)
    );
    let pvc = fake.get("persistentvolumeclaims", &home).unwrap();
    assert_eq!(pvc["metadata"]["annotations"][DATA_MARKER], "kept");
    let pod = fake.get("pods", &new_pod).unwrap();
    assert!(
        serde_json::to_string(&pod).unwrap().contains(&home),
        "the new Pod mounts the moved home"
    );
    let st = fake.0.lock().unwrap();
    let after = &st.log[before..];
    let at = |op: &str, kind: &str, name: &str| {
        after
            .iter()
            .position(|(o, k, n)| *o == op && k == kind && n == name)
    };
    assert!(
        at("delete", "pods", &old_pod).unwrap() < at("create", "pods", &new_pod).unwrap(),
        "A's Pod is gone before B's exists: {after:?}"
    );
    assert!(
        after.iter().all(|(_, k, _)| k != "persistentvolumeclaims"),
        "the claim is neither created nor deleted: {after:?}"
    );
}

/// A claim of the right name is the sandbox's home only if its label says so. One with no
/// `aurora.sandbox` label, or another sandbox's, is neither mounted nor replaced, also when it
/// appears between the lookup and the create.
#[tokio::test]
async fn a_claim_not_labelled_as_this_sandboxs_home_is_refused() {
    for labels in [
        json!({ "aurora.managed": "true" }),
        json!({ "aurora.managed": "true", "aurora.sandbox": Uuid::now_v7().to_string() }),
    ] {
        for appears_late in [false, true] {
            let fake = Fake::with(Behaviour::Run);
            let sbx = Uuid::now_v7();
            let home = format!("home-{sbx}");
            // Never bound and of another class: the kind of claim that gets replaced.
            let claim = json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
                "metadata": {"name": home, "labels": labels},
                "spec": {"storageClassName": "elsewhere"}, "status": {"phase": "Pending"}});
            fake.put("persistentvolumeclaims", &home, claim.clone());
            if appears_late {
                // The lookup misses it; the create answers 409.
                fake.fail_next("persistentvolumeclaims", "GET", true, 1, 404);
            }
            let mut s = settings(4, Duration::ZERO);
            s.pod.storage_class = Some("wanted".into());
            let b = KubernetesBackend::with_client(fake.client(), s);

            let err = b
                .start(&request(sbx, Uuid::now_v7()), &Holds::default())
                .await
                .unwrap_err();

            assert!(
                err.to_string().contains("aurora.sandbox"),
                "{labels} {appears_late}: {err}"
            );
            assert!(fake.names("pods").is_empty());
            assert_eq!(fake.get("persistentvolumeclaims", &home).unwrap(), claim);
        }
    }
}

/// A's Pod does not go (its node is unreachable): B's start fails, retryably, and no second Pod
/// of the sandbox is ever created.
#[tokio::test(start_paused = true)]
async fn if_the_old_pod_does_not_go_no_second_pod_is_started() {
    let fake = Fake::with(Behaviour::Run);
    let (a, b_id, sbx) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::now_v7());
    let (old_pod, _) = started_on_a(&fake, a, sbx).await;
    fake.0.lock().unwrap().stuck.push(old_pod.clone());
    let began = tokio::time::Instant::now();

    let err = rotated_backend(&fake, 4)
        .start(&request_on(b_id, sbx, Uuid::now_v7()), &Holds::default())
        .await
        .unwrap_err();

    assert!(err.to_string().contains("still terminating"), "{err}");
    assert_eq!(err.reason_code(), "agent_start_failed");
    assert!(began.elapsed() >= Duration::from_secs(60));
    assert_eq!(fake.names("pods"), [old_pod]);
    let st = fake.0.lock().unwrap();
    assert_eq!(st.creates.iter().filter(|(k, _)| k == "pods").count(), 1);
}

/// A start that A received before it lost the sandbox runs late: B's newer boot is there. A
/// leaves B's Pod and boot Secret alone and starts nothing.
#[tokio::test]
async fn a_late_start_never_removes_a_newer_boot_of_another_runner() {
    let fake = Fake::with(Behaviour::Run);
    let (a, b_id, sbx) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::now_v7());
    let (old_boot, new_boot) = (Uuid::now_v7(), Uuid::now_v7());
    let b_pod = backend(&fake, 4, Duration::ZERO)
        .start(&request_on(b_id, sbx, new_boot), &Holds::default())
        .await
        .unwrap()
        .0;

    let res = backend(&fake, 4, Duration::ZERO)
        .start(&request_on(a, sbx, old_boot), &Holds::default())
        .await;

    assert_eq!(fake.names("pods"), std::slice::from_ref(&b_pod));
    assert_eq!(fake.names("secrets"), [format!("boot-{new_boot}")]);
    let err = res.unwrap_err().to_string();
    assert!(err.contains("newer boot"), "{err}");
}

/// Replicas of one runner (a rolling update's surge, a takeover) are fenced against each other
/// too: the control plane made the newer boot later, and it supersedes whoever runs it.
#[tokio::test]
async fn a_late_start_never_removes_a_newer_boot_of_its_own_runner() {
    let fake = Fake::with(Behaviour::Run);
    let (a, sbx) = (Uuid::new_v4(), Uuid::now_v7());
    let (old_boot, new_boot) = (Uuid::now_v7(), Uuid::now_v7());
    let newer = backend(&fake, 4, Duration::ZERO)
        .start(&request_on(a, sbx, new_boot), &Holds::default())
        .await
        .unwrap()
        .0;

    let res = backend(&fake, 4, Duration::ZERO)
        .start(&request_on(a, sbx, old_boot), &Holds::default())
        .await;

    assert_eq!(fake.names("pods"), std::slice::from_ref(&newer));
    assert_eq!(fake.names("secrets"), [format!("boot-{new_boot}")]);
    assert!(res.unwrap_err().to_string().contains("newer boot"));
}

/// The same when only B's boot Secret exists yet (B has not created its Pod).
#[tokio::test]
async fn a_late_start_leaves_a_newer_boot_secret_alone() {
    let fake = Fake::with(Behaviour::Run);
    let (a, b_id, sbx) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::now_v7());
    let (old_boot, new_boot) = (Uuid::now_v7(), Uuid::now_v7());
    let name = format!("boot-{new_boot}");
    fake.put(
        "secrets",
        &name,
        json!({"apiVersion": "v1", "kind": "Secret", "metadata": {"name": name, "labels": {
            "aurora.runner": b_id.to_string(), "aurora.sandbox": sbx.to_string(),
            "aurora.boot": new_boot.to_string()}}}),
    );

    let res = backend(&fake, 4, Duration::ZERO)
        .start(&request_on(a, sbx, old_boot), &Holds::default())
        .await;

    assert_eq!(fake.names("secrets"), [name]);
    assert!(fake.names("pods").is_empty());
    assert!(res.unwrap_err().to_string().contains("newer boot"));
}

/// A waits for room in the namespace while B takes the sandbox over: A creates no Pod.
#[tokio::test]
async fn a_start_waiting_for_room_gives_up_when_another_runner_takes_over() {
    let fake = Fake::with(Behaviour::QuotaFor(usize::MAX));
    let (a, b_id, sbx) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::now_v7());
    let (old_boot, new_boot) = (Uuid::now_v7(), Uuid::now_v7());
    let waiting = backend(&fake, 4, Duration::from_secs(30));
    let task = tokio::spawn(async move {
        waiting
            .start(&request_on(a, sbx, old_boot), &Holds::default())
            .await
    });
    while fake.0.lock().unwrap().quota_hits == 0 {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    fake.put("pods", "sbx-other", foreign_pod(b_id, sbx, new_boot));
    fake.0.lock().unwrap().behaviour = Some(Behaviour::Run);

    let res = task.await.unwrap();

    assert_eq!(fake.names("pods"), ["sbx-other"]);
    assert!(res.unwrap_err().to_string().contains("newer boot"));
}

/// An older Pod can appear after the first look, from a late start of the old runner that was
/// already past its own checks: the new runner removes it before it creates its Pod.
#[tokio::test]
async fn an_older_pod_that_appears_during_the_start_is_removed_before_the_new_one() {
    let fake = Fake::with(Behaviour::QuotaFor(usize::MAX));
    let (a, b_id, sbx) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::now_v7());
    let (old_boot, new_boot) = (Uuid::now_v7(), Uuid::now_v7());
    let waiting = backend(&fake, 4, Duration::from_secs(30));
    let task = tokio::spawn(async move {
        waiting
            .start(&request_on(b_id, sbx, new_boot), &Holds::default())
            .await
    });
    while fake.0.lock().unwrap().quota_hits == 0 {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    fake.put("pods", "sbx-other", foreign_pod(a, sbx, old_boot));
    fake.0.lock().unwrap().behaviour = Some(Behaviour::Run);

    let new_pod = task.await.unwrap().unwrap().0;

    assert_eq!(fake.names("pods"), std::slice::from_ref(&new_pod));
    let st = fake.0.lock().unwrap();
    let at = |op: &str, name: &str| st.log.iter().position(|(o, _, n)| *o == op && n == name);
    assert!(at("delete", "sbx-other").unwrap() < at("create", &new_pod).unwrap());
}

/// Where `(op, name)` is in the fake's log of creates, gate openings and deletes.
fn logged(fake: &Fake, op: &str, name: &str) -> Option<usize> {
    let st = fake.0.lock().unwrap();
    st.log.iter().position(|(o, _, n)| *o == op && n == name)
}

/// Every Pod is created with a scheduling gate, so that it is bound to no node and mounts
/// nothing, and the gate is opened only afterwards.
#[tokio::test]
async fn a_pod_is_created_gated_and_the_gate_is_opened_afterwards() {
    let fake = Fake::with(Behaviour::Run);
    let (sbx, boot) = (Uuid::now_v7(), Uuid::now_v7());
    let pod = backend(&fake, 4, Duration::ZERO)
        .start(&request(sbx, boot), &Holds::default())
        .await
        .unwrap()
        .0;
    let created = fake.0.lock().unwrap().pod_bodies[0].clone();
    assert_eq!(
        created["spec"]["schedulingGates"],
        json!([{"name": "aurora.cern.ch/fence"}])
    );
    assert!(!is_gated(&fake.get("pods", &pod).unwrap()));
    assert!(logged(&fake, "create", &pod).unwrap() < logged(&fake, "ungate", &pod).unwrap());
}

/// An older runner's Pod made at the same moment as the new one: the new runner removes it and
/// waits until it is gone before its own Pod may be scheduled.
#[tokio::test]
async fn an_older_pod_made_at_the_same_moment_is_gone_before_the_gate_opens() {
    let fake = Fake::with(Behaviour::Run);
    let (a, b_id, sbx) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::now_v7());
    let (old_boot, new_boot) = (Uuid::now_v7(), Uuid::now_v7());
    fake.0.lock().unwrap().beside_next_pod.push((
        "pods".into(),
        "sbx-other".into(),
        foreign_pod(a, sbx, old_boot),
    ));

    let new_pod = backend(&fake, 4, Duration::ZERO)
        .start(&request_on(b_id, sbx, new_boot), &Holds::default())
        .await
        .unwrap()
        .0;

    assert_eq!(fake.names("pods"), std::slice::from_ref(&new_pod));
    assert!(
        logged(&fake, "delete", "sbx-other").unwrap() < logged(&fake, "ungate", &new_pod).unwrap()
    );
}

/// A late start whose check after the create never completes: its Pod keeps the gate, and when
/// the runner gives the start up it removes that Pod by name. Asking which Pod of the sandbox is
/// the newest would have named the other runner's.
#[tokio::test(start_paused = true)]
async fn a_start_that_times_out_removes_its_own_pod_by_name() {
    let fake = Fake::with(Behaviour::Run);
    let (a, b_id, sbx) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::now_v7());
    let (old_boot, new_boot) = (Uuid::now_v7(), Uuid::now_v7());
    let mut newer = foreign_pod(b_id, sbx, new_boot);
    newer["metadata"]["creationTimestamp"] = json!("2027-01-01T00:00:00Z");
    {
        let mut st = fake.0.lock().unwrap();
        st.beside_next_pod
            .push(("pods".into(), "sbx-other".into(), newer));
        st.lists_fail_after_next_pod = true;
    }
    let retry = RetryPolicy {
        attempts: 1,
        initial: Duration::from_millis(1),
        max: Duration::from_millis(1),
    };
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let (sink, _) = reporter::spawn(
        Arc::new(ApiClient::new("http://127.0.0.1:9", "aur_t", retry).unwrap()),
        rx,
    );
    let exec = Executor::new(
        Arc::new(backend(&fake, 4, Duration::ZERO)),
        Arc::new(StubHub::default()),
        sink,
        ExecutorSettings::default(),
    );
    let spec = request_on(a, sbx, old_boot).spec;
    exec.submit(WorkItem {
        item_id: Uuid::now_v7(),
        sandbox_id: sbx,
        boot_id: old_boot,
        trace_context: None,
        // The executor gives up before the backend's own list retries do (5 s).
        body: WorkItemBody::SandboxStart(SandboxStart {
            spec,
            start_timeout_secs: Some(1),
        }),
    });
    for _ in 0..10_000 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        if exec.is_idle() {
            break;
        }
    }

    assert!(exec.is_idle(), "the start was given up");
    let own = fake.0.lock().unwrap().pod_bodies[0].clone();
    let own = own["metadata"]["name"].as_str().unwrap().to_owned();
    assert!(logged(&fake, "ungate", &own).is_none(), "never schedulable");
    assert!(logged(&fake, "delete", &own).is_some(), "its own Pod goes");
    assert_eq!(fake.names("pods"), ["sbx-other"]);
}

/// A start that stopped between creating its Pod and opening the gate (the runner restarted) is
/// taken up again by the same boot: the gate is opened once nothing else is there.
#[tokio::test]
async fn a_gated_pod_of_the_same_boot_is_opened_when_the_start_is_repeated() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let (sbx, boot) = (Uuid::now_v7(), Uuid::now_v7());
    let pod = b
        .start(&request(sbx, boot), &Holds::default())
        .await
        .unwrap()
        .0;
    let mut left = fake.get("pods", &pod).unwrap();
    left["spec"]["schedulingGates"] = json!([{"name": "aurora.cern.ch/fence"}]);
    fake.put("pods", &pod, left);

    let again = b
        .start(&request(sbx, boot), &Holds::default())
        .await
        .unwrap();

    assert_eq!(again.0, pod);
    assert!(!is_gated(&fake.get("pods", &pod).unwrap()));
}

/// The Kubernetes listing says which Pods are still gated, and dates such a Pod by when the API
/// server created it. Its `aurora.created` label is stamped before the wait for capacity, which
/// would make a Pod created after a long wait look old at once.
#[tokio::test]
async fn a_gated_pod_is_listed_as_gated_and_dated_by_its_creation() {
    let fake = Fake::with(Behaviour::Run);
    let created = chrono::Utc::now() - chrono::Duration::seconds(30);
    let created = created.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut pod = foreign_pod(Uuid::new_v4(), Uuid::now_v7(), Uuid::now_v7());
    pod["metadata"]["creationTimestamp"] = json!(created);
    pod["metadata"]["labels"]["aurora.created"] = json!("1000000000");
    pod["spec"]["schedulingGates"] = json!([{"name": "aurora.cern.ch/fence"}]);
    fake.put("pods", "sbx-other", pod);
    let b = backend(&fake, 4, Duration::ZERO);

    let listed = b.list_managed().await.unwrap();

    assert!(listed[0].gated, "{listed:?}");
    assert_eq!(
        listed[0]
            .created_at
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        created
    );
}

/// A Role without `patch` on Pods (a chart from before) cannot open the gate: the start says so
/// at once and leaves no Pod behind.
#[tokio::test]
async fn a_gate_that_cannot_be_opened_fails_the_start_and_names_the_permission() {
    let fake = Fake::with(Behaviour::Run);
    fake.fail_next("pods", "PATCH", true, usize::MAX, 403);
    let err = backend(&fake, 4, Duration::ZERO)
        .start(&request(Uuid::now_v7(), Uuid::now_v7()), &Holds::default())
        .await
        .unwrap_err();
    assert_eq!(err.reason_code(), "pod_refused", "{err}");
    assert!(err.to_string().contains("`patch`"), "{err}");
    assert!(fake.names("pods").is_empty() && fake.names("secrets").is_empty());
}

/// Both create at the same moment: the one with the older boot sees the other's Pod right after
/// creating its own, and removes only its own.
#[tokio::test]
async fn the_older_of_two_concurrent_creators_removes_its_own_pod() {
    let fake = Fake::with(Behaviour::Run);
    let (a, b_id, sbx) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::now_v7());
    let (old_boot, new_boot) = (Uuid::now_v7(), Uuid::now_v7());
    fake.0.lock().unwrap().beside_next_pod.push((
        "pods".into(),
        "sbx-other".into(),
        foreign_pod(b_id, sbx, new_boot),
    ));

    let res = backend(&fake, 4, Duration::ZERO)
        .start(&request_on(a, sbx, old_boot), &Holds::default())
        .await;

    assert_eq!(fake.names("pods"), ["sbx-other"]);
    assert!(fake.names("secrets").is_empty(), "A's own boot Secret goes");
    assert!(res.unwrap_err().to_string().contains("newer boot"));
}

/// A comes back after B took the sandbox over and A's own Pod is still there: the API no longer
/// assigns it the sandbox, so reconcile removes that Pod and its Secret. B's Pod and the home
/// stay, whichever runner's token the home still carries.
#[tokio::test]
async fn a_returning_runner_removes_only_its_own_stale_pod() {
    let fake = Fake::with(Behaviour::Run);
    // `pass` reconciles as the runner with the nil id.
    let (a, b_id, sbx) = (Uuid::nil(), Uuid::new_v4(), Uuid::now_v7());
    let (a_pod, a_boot) = started_on_a(&fake, a, sbx).await;
    let mut b_pod = foreign_pod(b_id, sbx, Uuid::now_v7());
    b_pod["metadata"]["labels"]["aurora.installation"] = json!(NEW_INSTALLATION);
    fake.put("pods", "sbx-other", b_pod);
    let home = format!("home-{sbx}");
    let home_before = fake.get("persistentvolumeclaims", &home).unwrap();
    // The setup start's own patch (the scheduling gate) is not the reconcile's.
    fake.0.lock().unwrap().patches.clear();

    let out = pass(
        &backend(&fake, 4, Duration::ZERO),
        OLD_INSTALLATION,
        &[],
        json!({ "known": [], "existing": [sbx] }),
    )
    .await;

    assert!(out.adopted.is_empty(), "{out:?}");
    assert_eq!(fake.names("pods"), ["sbx-other"], "{a_pod} is gone");
    assert!(!fake.names("secrets").contains(&format!("boot-{a_boot}")));
    assert_eq!(
        fake.get("persistentvolumeclaims", &home).unwrap(),
        home_before
    );
    assert!(fake.0.lock().unwrap().patches.is_empty());
}

/// The runner says which namespace of which cluster its home claims are in: the namespace's uid
/// differs between clusters and between two lives of one namespace name. A Role that may not
/// read it, or an API server that does not answer, yields nothing rather than a guess.
#[tokio::test]
async fn the_home_location_is_the_namespace_and_its_uid() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    assert_eq!(b.home_location().await, None, "refused");
    fake.0.lock().unwrap().namespace_uid = Some("6f1c2a9e-uid".into());
    assert_eq!(b.home_location().await.as_deref(), Some("sbx/6f1c2a9e-uid"));
}

#[tokio::test]
async fn missing_in_cluster_config_is_a_clear_startup_error() {
    if std::env::var_os("KUBERNETES_SERVICE_HOST").is_some() {
        return; // running inside a cluster: nothing to assert
    }
    let cfg = runner_config("");
    let err = match aurora_runner::backends::build(&cfg).await {
        Ok(_) => panic!("must not start without in-cluster configuration"),
        Err(e) => e,
    };
    assert!(err.contains("in-cluster"), "{err}");
}

// ---------------------------------------------------------------------------------------------
// (P6-LIM-8, C-1277, SEC-206) `delete_home`: an explicit order, and the guards the runner keeps.
// ---------------------------------------------------------------------------------------------

fn own_claim(fake: &Fake, sbx: Uuid) -> String {
    let home = format!("home-{sbx}");
    fake.put(
        "persistentvolumeclaims",
        &home,
        json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
               "metadata": {"name": home, "labels": {
                   "aurora.managed": "true", "aurora.sandbox": sbx.to_string()}},
               "spec": {}, "status": {"phase": "Bound"}}),
    );
    home
}

/// The sandbox's own claim goes once no Pod of it exists, and only it.
#[tokio::test]
async fn delete_home_removes_the_sandboxs_own_claim_and_nothing_else() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let (sbx, other) = (Uuid::now_v7(), Uuid::now_v7());
    let home = own_claim(&fake, sbx);
    let other_home = own_claim(&fake, other);
    let done = b.delete_home(sbx, &home).await.unwrap();
    assert_eq!(done.outcome, HomeOutcome::Deleted);
    assert!(fake.get("persistentvolumeclaims", &home).is_none());
    assert!(
        fake.get("persistentvolumeclaims", &other_home).is_some(),
        "another sandbox's claim is untouched"
    );
}

/// SEC-206 (3): a Pod of the sandbox, in any state, refuses; nothing is deleted.
#[tokio::test]
async fn delete_home_refuses_while_a_pod_of_the_sandbox_exists() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let sbx = Uuid::now_v7();
    // A real start: Pod, Secret and claim.
    b.start(&request(sbx, Uuid::now_v7()), &Holds::default())
        .await
        .unwrap();
    let home = format!("home-{sbx}");
    let done = b.delete_home(sbx, &home).await.unwrap();
    assert_eq!(done.outcome, HomeOutcome::Refused);
    assert_eq!(done.code, Some("container_present"));
    assert!(fake.get("persistentvolumeclaims", &home).is_some());
    assert!(
        fake.0
            .lock()
            .unwrap()
            .deletes
            .iter()
            .all(|(k, ..)| k != "persistentvolumeclaims"),
        "no claim delete was issued"
    );
}

/// SEC-206 (3): a claim without the sandbox's own label (none, or another sandbox's) is never
/// deleted, whatever its name.
#[tokio::test]
async fn delete_home_refuses_a_claim_without_the_sandboxs_own_label() {
    for labels in [
        json!({ "aurora.managed": "true" }),
        json!({ "aurora.managed": "true", "aurora.sandbox": Uuid::now_v7().to_string() }),
    ] {
        let fake = Fake::with(Behaviour::Run);
        let b = backend(&fake, 4, Duration::ZERO);
        let sbx = Uuid::now_v7();
        let home = format!("home-{sbx}");
        fake.put(
            "persistentvolumeclaims",
            &home,
            json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
                   "metadata": {"name": home, "labels": labels}, "spec": {}}),
        );
        let done = b.delete_home(sbx, &home).await.unwrap();
        assert_eq!(done.outcome, HomeOutcome::Refused, "{labels}");
        assert_eq!(done.code, Some("label_mismatch"));
        assert!(fake.get("persistentvolumeclaims", &home).is_some());
        assert!(fake.0.lock().unwrap().deletes.is_empty());
    }
}

#[tokio::test]
async fn delete_home_of_a_missing_claim_is_absent() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let sbx = Uuid::now_v7();
    let done = b.delete_home(sbx, &format!("home-{sbx}")).await.unwrap();
    assert_eq!(done.outcome, HomeOutcome::Absent);
}

/// A claim the cluster keeps (finalizers, a slow provisioner) is `pending` after the bounded wait,
/// not `deleted`: the order stays and is sent again.
#[tokio::test(start_paused = true)]
async fn delete_home_is_pending_while_the_claim_is_still_terminating() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let sbx = Uuid::now_v7();
    let home = own_claim(&fake, sbx);
    fake.0.lock().unwrap().stuck.push(home.clone());
    let done = b.delete_home(sbx, &home).await.unwrap();
    assert_eq!(done.outcome, HomeOutcome::Pending);
    assert!(fake.get("persistentvolumeclaims", &home).is_some());
}

#[tokio::test]
async fn delete_home_validates_the_name() {
    let fake = Fake::with(Behaviour::Run);
    let b = backend(&fake, 4, Duration::ZERO);
    let done = b.delete_home(Uuid::now_v7(), "Not_A_Label").await.unwrap();
    assert_eq!(done.outcome, HomeOutcome::Refused);
}
