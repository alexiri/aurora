//! Kubernetes backend (`11 §Backend kubernetes`): Pods, per-boot Secrets and home PVCs in the
//! sandbox namespace, via `kube` (rustls). This module and its children are the only place
//! that names Kubernetes.

mod objects;
mod status;

use std::time::Duration;

use async_trait::async_trait;
use aurora_config::RunnerConfig;
use aurora_protocol::runner::{
    HarnessId, HomeDurability, Observed, Range, ResourceRanges, RunnerCapabilities,
};
use chrono::{DateTime, Utc};
use k8s_openapi::api::core::v1::{
    Event, Namespace, PersistentVolumeClaim, Pod, Secret, Service, Toleration,
};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::{Api, Client, ResourceExt};
use uuid::Uuid;

use crate::backend::{
    Backend, BackendError, ContainerRef, HoldCallback, HomeDeletion, HomeFacts, HomeOutcome,
    LABEL_BOOT, LABEL_INSTALLATION, LABEL_MANAGED, LABEL_RUNNER, LABEL_SANDBOX, ManagedObject,
    ObjectKind, Observation, StartRequest, judge_home_delete,
};
use crate::runner::installation_fingerprint;

pub use objects::{
    PodConfig, boot_labels, boot_secret, boot_short, container_env, home_pvc, is_dns_label,
    pod_name, pod_spec, sanitize_dns, secret_name,
};
pub use status::{PodState, classify, pending_progress, waits_for_unbound_pvc};

use objects::{LABEL_CREATED, LABEL_POD};

const DEFAULT_NAMESPACE: &str = "aurora-sandboxes";
const DEFAULT_GATEWAY_SERVICE: &str = "aurora-gateway";
const DEFAULT_RUNNER_SERVICE: &str = "aurora-runner";
const SERVICE_ACCOUNT_NAMESPACE: &str = "/var/run/secrets/kubernetes.io/serviceaccount/namespace";
/// Grace for Pods of superseded boots and for orphan removal.
const CLEANUP_GRACE_SECS: u32 = 5;
const STALE_WAIT: Duration = Duration::from_secs(60);
/// The least grace of a Pod delete (`delete_pod`).
const MIN_POD_GRACE_SECS: u32 = 1;
/// How long the cleanup of a failed start waits for its Pod to go.
const FAILED_START_WAIT: Duration = Duration::from_secs(15);
/// Reads of the sandbox namespace before registering without a home location.
const HOME_LOCATION_ATTEMPTS: u32 = 5;

/// Namespace of the core services: configured, else the runner pod's own, else `default`.
pub fn resolve_core_namespace(
    configured: Option<&str>,
    sa_namespace_file: &std::path::Path,
) -> String {
    configured
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::fs::read_to_string(sa_namespace_file)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "default".into())
}

#[derive(Debug, Clone)]
pub struct KubernetesSettings {
    /// Sandbox namespace.
    pub namespace: String,
    /// Namespace of the gateway / runner Services.
    pub core_namespace: String,
    pub gateway_service: String,
    pub runner_service: String,
    pub pod: PodConfig,
    pub max_sandboxes: u32,
    pub capacity_wait: Duration,
    /// Bound on scheduling-independent startup (image pull, container creation).
    pub start_timeout: Duration,
    pub poll: Duration,
}

impl KubernetesSettings {
    pub fn from_config(cfg: &RunnerConfig) -> Result<Self, String> {
        let r = &cfg.runner;
        let k = &r.k8s;
        let tolerations = k
            .tolerations
            .iter()
            .enumerate()
            .map(|(i, t)| {
                parse_toleration(t).map_err(|e| format!("runner.k8s.tolerations[{i}]: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            namespace: k
                .namespace
                .clone()
                .unwrap_or_else(|| DEFAULT_NAMESPACE.into()),
            core_namespace: resolve_core_namespace(
                k.core_namespace.as_deref(),
                std::path::Path::new(SERVICE_ACCOUNT_NAMESPACE),
            ),
            gateway_service: k
                .gateway_service
                .clone()
                .unwrap_or_else(|| DEFAULT_GATEWAY_SERVICE.into()),
            runner_service: k
                .runner_service
                .clone()
                .unwrap_or_else(|| DEFAULT_RUNNER_SERVICE.into()),
            pod: PodConfig {
                installation: installation_fingerprint(cfg.token.expose()),
                storage_class: k.storage_class.clone(),
                runtime_class: k.runtime_class.clone(),
                node_selector: k.node_selector.clone(),
                tolerations,
                image_pull_secrets: k.image_pull_secrets.clone(),
            },
            max_sandboxes: r.max_sandboxes,
            capacity_wait: Duration::from_secs(r.capacity_wait_secs),
            start_timeout: Duration::from_secs(300),
            poll: Duration::from_secs(2),
        })
    }
}

/// A TOML toleration table (`key`, `operator`, `value`, `effect`, `toleration_seconds`).
fn parse_toleration(t: &impl serde::Serialize) -> Result<Toleration, String> {
    let mut v = serde_json::to_value(t).map_err(|e| e.to_string())?;
    if let Some(o) = v.as_object_mut()
        && let Some(secs) = o.remove("toleration_seconds")
    {
        o.insert("tolerationSeconds".into(), secs);
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

pub struct KubernetesBackend {
    client: Client,
    s: KubernetesSettings,
}

fn other(e: impl std::fmt::Display) -> BackendError {
    BackendError::Other(e.to_string())
}

fn code(e: &kube::Error) -> Option<u16> {
    match e {
        kube::Error::Api(s) => Some(s.code),
        _ => None,
    }
}

/// Admission refused the Pod because the namespace quota is used up.
fn is_quota(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(s) if s.code == 403 && s.message.contains("exceeded quota"))
}

/// (FIX-025, C-581) A create the API server refused at admission or validation (Pod Security,
/// LimitRange, quota other than the capacity case, RBAC, invalid spec) becomes `Refused` with the
/// server's own message; anything else stays `Other`.
fn refused(what: &str, e: kube::Error) -> BackendError {
    match &e {
        kube::Error::Api(s) if matches!(s.code, 400 | 401 | 403 | 422) => {
            BackendError::Refused(format!(
                "the Kubernetes API refused to create the {what} ({} {}): {}",
                s.code, s.reason, s.message
            ))
        }
        _ => other(e),
    }
}

/// Hint appended to `home_volume_unbound` when the claim pins no storage class (a claim that
/// does pin one gets its name instead: the setting was already applied).
const STORAGE_CLASS_HINT: &str = "set runner.k8s.storageClass (Helm runner.k8s.storageClass) to an \
    existing StorageClass or mark one as the cluster default";

/// (FIX-049, D-164) How long a `ProvisioningFailed` warning on a still-Pending home claim is
/// treated as a slow-provisioning signal rather than a verdict (the in-tree controller's
/// "object has been modified" race, recovered by the external provisioner).
const PVC_PROVISION_GRACE: Duration = Duration::from_secs(90);

/// One Kubernetes event of an object, reduced to what the start diagnostics use.
struct ObjectEvent {
    at: i64,
    warning: bool,
    reason: String,
    /// `Reason: message`.
    line: String,
}

/// `Ok(())` for success or "already gone".
fn ignore_missing<T>(r: Result<T, kube::Error>) -> Result<(), BackendError> {
    match r {
        Err(e) if code(&e) != Some(404) => Err(other(e)),
        _ => Ok(()),
    }
}

fn selector(pairs: &[(&str, String)]) -> ListParams {
    let s = pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",");
    ListParams::default().labels(&s)
}

fn label<'a>(meta: &'a impl ResourceExt, key: &str) -> Option<&'a String> {
    meta.labels().get(key)
}

fn created_at(meta: &impl ResourceExt) -> DateTime<Utc> {
    label(meta, LABEL_CREATED)
        .and_then(|v| v.parse::<i64>().ok())
        .or_else(|| meta.creation_timestamp().map(|t| t.0.as_second()))
        .and_then(|t| DateTime::from_timestamp(t, 0))
        .unwrap_or_else(Utc::now)
}

/// Whether `obj` (a Pod or boot Secret of the sandbox) belongs to a boot newer than `req`'s,
/// whichever runner or replica made it. Boot ids are UUIDv7 minted by the control plane, so they
/// order by when it made them, and a newer boot always supersedes.
fn is_newer_boot(obj: &impl ResourceExt, req: &StartRequest) -> bool {
    label(obj, LABEL_BOOT)
        .and_then(|b| b.parse::<Uuid>().ok())
        .is_some_and(|b| b > req.boot_id)
}

/// A start that finds a newer boot is a late one: it must not touch that boot.
fn refuse_superseded(
    pods: &[Pod],
    secrets: &[Secret],
    req: &StartRequest,
) -> Result<(), BackendError> {
    if pods.iter().any(|p| is_newer_boot(p, req)) || secrets.iter().any(|s| is_newer_boot(s, req)) {
        return Err(other(
            "this sandbox has a newer boot; this start is a late one and leaves it alone",
        ));
    }
    Ok(())
}

/// Tracks a capacity wait across the admission and scheduling phases of one start.
struct CapacityWait {
    wait: Duration,
    reported: bool,
    since: Option<tokio::time::Instant>,
}

impl CapacityWait {
    fn new(wait: Duration) -> Self {
        Self {
            wait,
            reported: false,
            since: None,
        }
    }

    /// Called while blocked on capacity: reports the hold once, fails after the wait.
    fn blocked(&mut self, hold: &dyn HoldCallback, why: &str) -> Result<(), BackendError> {
        if self.wait.is_zero() {
            return Err(BackendError::Capacity(why.to_owned()));
        }
        if !self.reported {
            self.reported = true;
            hold.on_hold();
        }
        let since = *self.since.get_or_insert_with(tokio::time::Instant::now);
        if tokio::time::Instant::now() >= since + self.wait {
            // The last blocking reason is a scheduler/quota message (no secrets): D-90.
            tracing::warn!(
                reason = why,
                wait_secs = self.wait.as_secs(),
                "wake capacity wait expired"
            );
            return Err(BackendError::WakeCapacityTimeout);
        }
        Ok(())
    }

    fn unblocked(&mut self) {
        self.since = None;
    }
}

impl KubernetesBackend {
    /// Builds the client from the in-cluster service account and checks the sandbox namespace.
    pub async fn connect(s: KubernetesSettings) -> Result<Self, String> {
        let cfg = kube::Config::incluster().map_err(|e| {
            format!(
                "kubernetes backend needs in-cluster configuration \
                 (KUBERNETES_SERVICE_HOST and the service-account token): {e}"
            )
        })?;
        let client =
            Client::try_from(cfg).map_err(|e| format!("kubernetes client cannot be built: {e}"))?;
        let b = Self::with_client(client, s);
        b.pods()
            .list(&ListParams::default().limit(1))
            .await
            .map_err(|e| {
                format!(
                    "kubernetes API: cannot list pods in namespace `{}` (RBAC or namespace missing?): {e}",
                    b.s.namespace
                )
            })?;
        Ok(b)
    }

    /// For tests and embedding: use an already-built client.
    pub fn with_client(client: Client, s: KubernetesSettings) -> Self {
        Self { client, s }
    }

    fn pods(&self) -> Api<Pod> {
        Api::namespaced(self.client.clone(), &self.s.namespace)
    }
    fn secrets(&self) -> Api<Secret> {
        Api::namespaced(self.client.clone(), &self.s.namespace)
    }
    fn pvcs(&self) -> Api<PersistentVolumeClaim> {
        Api::namespaced(self.client.clone(), &self.s.namespace)
    }
    fn services(&self) -> Api<Service> {
        Api::namespaced(self.client.clone(), &self.s.core_namespace)
    }
    fn events(&self) -> Api<Event> {
        Api::namespaced(self.client.clone(), &self.s.namespace)
    }

    /// (FIX-025, C-580) `Warning` events of one object in the sandbox namespace, newest first, as
    /// `Reason: message`. A listing error (e.g. RBAC without `events`) yields none: diagnostics
    /// never fail a start.
    async fn warning_events(&self, kind: &str, name: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in self.object_events(kind, name).await {
            if e.warning && !out.contains(&e.line) {
                out.push(e.line);
            }
        }
        out
    }

    /// (FIX-049) All events (Normal and Warning) of one object, newest first. A listing error
    /// yields none. The type is classified client-side: a Warning can be superseded by a later
    /// Normal event of the same object.
    async fn object_events(&self, kind: &str, name: &str) -> Vec<ObjectEvent> {
        let fields = format!("involvedObject.kind={kind},involvedObject.name={name}");
        let list = match self
            .events()
            .list(&ListParams::default().fields(&fields))
            .await
        {
            Ok(l) => l.items,
            Err(e) => {
                tracing::debug!(error = %e, kind, name, "cannot list events");
                return Vec::new();
            }
        };
        let mut items: Vec<ObjectEvent> = list
            .into_iter()
            .map(|e| {
                let at = e
                    .last_timestamp
                    .as_ref()
                    .map(|t| t.0.as_second())
                    .or_else(|| e.event_time.as_ref().map(|t| t.0.as_second()))
                    .or_else(|| {
                        e.metadata
                            .creation_timestamp
                            .as_ref()
                            .map(|t| t.0.as_second())
                    })
                    .unwrap_or(0);
                let reason = e.reason.unwrap_or_default();
                let msg = e.message.unwrap_or_default();
                ObjectEvent {
                    at,
                    // An event without a type is treated as a warning (the pre-FIX-049 rule).
                    warning: e.type_.as_deref().is_none_or(|t| t == "Warning"),
                    line: format!("{reason}: {msg}"),
                    reason,
                }
            })
            .collect();
        items.sort_by_key(|e| std::cmp::Reverse(e.at));
        items
    }

    /// (FIX-025, FIX-049, D-164) The home PVC is unbound and will not bind by waiting:
    /// `Ok(Some(reason))` to fail the start, `Err(detail)` while the claim is still provisioning
    /// despite a `ProvisioningFailed` warning, `Ok(None)` when there is nothing to report.
    /// A `FailedBinding` warning always qualifies. A `ProvisioningFailed` one qualifies only when
    /// no Normal `Provisioning`/`ProvisioningSucceeded` event is as new as it and it is older than
    /// [`PVC_PROVISION_GRACE`]: the in-tree controller's annotation race is superseded by the
    /// external provisioner within seconds to minutes.
    async fn unbound_home(&self, home: &str) -> Result<Option<String>, String> {
        let Some(pvc) = self.pvcs().get_opt(home).await.ok().flatten() else {
            return Ok(None);
        };
        // (FIX-094) A `Lost` claim's volume is gone: waiting cannot bind it. Classify it now
        // instead of letting the start run to its deadline with a generic reason.
        if pvc.status.as_ref().and_then(|s| s.phase.as_deref()) == Some("Lost") {
            return Ok(Some(format!(
                "the sandbox home volume `{home}` is Lost: its volume no longer exists; \
                 an operator must recover or recreate it"
            )));
        }
        let pending = pvc
            .status
            .as_ref()
            .and_then(|s| s.phase.as_deref())
            .is_none_or(|p| p == "Pending");
        if !pending || pvc.spec.as_ref().is_some_and(|s| s.volume_name.is_some()) {
            return Ok(None);
        }
        let class = pvc
            .spec
            .as_ref()
            .and_then(|s| s.storage_class_name.clone())
            .filter(|c| !c.is_empty());
        let events = self.object_events("PersistentVolumeClaim", home).await;
        let provisioned_at = events
            .iter()
            .filter(|e| {
                !e.warning && matches!(e.reason.as_str(), "Provisioning" | "ProvisioningSucceeded")
            })
            .map(|e| e.at)
            .max();
        let now = Utc::now().timestamp();
        let mut waiting = None;
        let mut verdict = None;
        for e in events.iter().filter(|e| e.warning) {
            if e.reason == "FailedBinding" {
                verdict = Some(e);
                break;
            }
            if e.reason == "ProvisioningFailed" {
                let superseded = provisioned_at.is_some_and(|p| p >= e.at);
                if !superseded && now - e.at >= PVC_PROVISION_GRACE.as_secs() as i64 {
                    verdict = Some(e);
                    break;
                }
                waiting.get_or_insert_with(|| e.line.clone());
            }
        }
        let Some(ev) = verdict else {
            return waiting.map_or(Ok(None), Err);
        };
        let hint = match &class {
            Some(c) => format!("the claim's storage class is `{c}`"),
            None => STORAGE_CLASS_HINT.to_owned(),
        };
        Ok(Some(format!(
            "the sandbox home volume `{home}` cannot be bound: {}; {hint}",
            ev.line
        )))
    }

    async fn cluster_ip(&self, name: &str) -> Result<String, BackendError> {
        let svc = self.services().get(name).await.map_err(|e| {
            other(format!(
                "service `{name}` in namespace `{}` cannot be read: {e}",
                self.s.core_namespace
            ))
        })?;
        svc.spec
            .and_then(|s| s.cluster_ip)
            .filter(|ip| !ip.is_empty() && ip != "None")
            .ok_or_else(|| other(format!("service `{name}` has no ClusterIP")))
    }

    /// The only Pod delete. It never forces one: `gracePeriodSeconds: 0` removes the Pod object
    /// before the kubelet has confirmed that the container stopped, and the next start would find
    /// no Pod while one may still write to the home. A `Pending` Pod may well be running on a slow
    /// or cut-off node. With any grace the object stays until the kubelet is done with it.
    async fn delete_pod(&self, name: &str, grace: u32) -> Result<(), BackendError> {
        let dp = DeleteParams {
            grace_period_seconds: Some(grace.max(MIN_POD_GRACE_SECS)),
            ..DeleteParams::default()
        };
        ignore_missing(self.pods().delete(name, &dp).await)
    }

    async fn wait_pod_gone(&self, name: &str, max: Duration) -> Result<(), BackendError> {
        let deadline = tokio::time::Instant::now() + max;
        loop {
            if self.pods().get_opt(name).await.map_err(other)?.is_none() {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(other(format!("pod `{name}` is still terminating")));
            }
            tokio::time::sleep(self.s.poll).await;
        }
    }

    /// Deletes the boot Secrets matching `params` except the one named `keep`.
    async fn delete_secrets(
        &self,
        params: &ListParams,
        keep: Option<&str>,
    ) -> Result<(), BackendError> {
        for sec in self.secrets().list(params).await.map_err(other)? {
            let name = sec.name_any();
            if keep != Some(name.as_str()) {
                ignore_missing(self.secrets().delete(&name, &DeleteParams::default()).await)?;
            }
        }
        Ok(())
    }

    /// Removes a Pod and its boot Secret (the PVC stays).
    async fn remove_boot(&self, pod: &str, grace: u32, wait: Duration) -> Result<(), BackendError> {
        self.delete_pod(pod, grace).await?;
        let r = self.wait_pod_gone(pod, wait).await;
        // The Secret goes even when the Pod lingers: the env was resolved at container start.
        self.delete_secrets(&selector(&[(LABEL_POD, pod.to_owned())]), None)
            .await?;
        r
    }

    async fn active_other_pods(&self, sandbox_id: Uuid) -> Result<usize, BackendError> {
        let own = sandbox_id.to_string();
        let params = selector(&[(LABEL_INSTALLATION, self.s.pod.installation.clone())]);
        Ok(self
            .pods()
            .list(&params)
            .await
            .map_err(other)?
            .iter()
            .filter(|p| label(*p, LABEL_SANDBOX).is_none_or(|s| *s != own))
            .filter(|p| !matches!(classify(p), PodState::Terminated(_)))
            .count())
    }

    async fn ensure_secret(&self, secret: &Secret) -> Result<(), BackendError> {
        match self.secrets().create(&PostParams::default(), secret).await {
            Ok(_) => Ok(()),
            Err(e) if code(&e) == Some(409) => {
                // A leftover of an earlier attempt of this boot: replace it.
                let name = secret.name_any();
                ignore_missing(self.secrets().delete(&name, &DeleteParams::default()).await)?;
                self.secrets()
                    .create(&PostParams::default(), secret)
                    .await
                    .map(|_| ())
                    .map_err(other)
            }
            Err(e) => Err(other(e)),
        }
    }

    /// Takes up the claim `name` that already exists. It is the sandbox's home only if its
    /// `aurora.sandbox` label says so (the name alone proves nothing); any other is refused and
    /// left as it is.
    ///
    /// (FIX-025) A PVC's storage class is immutable. When the operator configured
    /// `runner.k8s.storageClass` after a home claim was created without it (or with another one)
    /// and that claim **never bound** (phase `Pending`, no volume: it holds no data), the claim
    /// is deleted and recreated with the configured class. A bound claim is never touched.
    async fn replace_unbound_home(
        &self,
        want: &PersistentVolumeClaim,
        name: &str,
    ) -> Result<(), BackendError> {
        let Some(have) = self.pvcs().get_opt(name).await.map_err(other)? else {
            return Ok(());
        };
        if label(&have, LABEL_SANDBOX) != label(want, LABEL_SANDBOX) {
            return Err(BackendError::Refused(format!(
                "the volume claim `{name}` in namespace `{}` is not this sandbox's home: its \
                 `{LABEL_SANDBOX}` label is missing or names another sandbox. It is left as it is \
                 (a restored home claim needs the labels it had)",
                self.s.namespace
            )));
        }
        let Some(wanted_class) = self.s.pod.storage_class.as_deref() else {
            return Ok(());
        };
        let spec = have.spec.as_ref();
        let class = spec.and_then(|s| s.storage_class_name.as_deref());
        let never_bound = spec.and_then(|s| s.volume_name.as_deref()).is_none()
            && have
                .status
                .as_ref()
                .and_then(|s| s.phase.as_deref())
                .is_none_or(|p| p == "Pending");
        if class == Some(wanted_class) || !never_bound {
            return Ok(());
        }
        tracing::info!(
            pvc = name,
            from = class.unwrap_or(""),
            to = wanted_class,
            "recreating a never-bound home volume claim with the configured storage class"
        );
        ignore_missing(self.pvcs().delete(name, &DeleteParams::default()).await)?;
        let deadline = tokio::time::Instant::now() + STALE_WAIT;
        while self.pvcs().get_opt(name).await.map_err(other)?.is_some() {
            if tokio::time::Instant::now() >= deadline {
                return Err(other(format!(
                    "the home volume claim `{name}` is still being deleted"
                )));
            }
            tokio::time::sleep(self.s.poll).await;
        }
        self.pvcs()
            .create(&PostParams::default(), want)
            .await
            .map(|_| ())
            .map_err(|e| refused("home volume claim", e))
    }

    /// Every Pod and boot Secret of a sandbox in the namespace, whichever runner or installation
    /// made it. (FIX-094) A transient apiserver error is retried at the poll interval until the
    /// start deadline instead of failing the start.
    async fn sandbox_boots(
        &self,
        sandbox: &ListParams,
    ) -> Result<(Vec<Pod>, Vec<Secret>), BackendError> {
        let began = tokio::time::Instant::now();
        loop {
            let listed = async {
                let pods = self.pods().list(sandbox).await?.items;
                let secrets = self.secrets().list(sandbox).await?.items;
                Ok::<_, kube::Error>((pods, secrets))
            };
            match listed.await {
                Ok(found) => return Ok(found),
                Err(e) if began.elapsed() < self.s.start_timeout => {
                    tracing::warn!(error = %e, "pod or secret list failed; retrying");
                    tokio::time::sleep(self.s.poll).await;
                }
                Err(e) => return Err(other(e)),
            }
        }
    }

    /// The fence: lets the Pod `own`, which exists and may still be gated, be scheduled, once a
    /// listing made after its creation shows no other Pod of the sandbox. An older one is removed
    /// and waited for first; a newer boot fails the start. Of two Pods of a sandbox, whichever was
    /// created later has the other in its own listing, so both are never schedulable at once.
    async fn open_gate(&self, req: &StartRequest, own: &str) -> Result<(), BackendError> {
        let sandbox = selector(&[(LABEL_SANDBOX, req.sandbox_id.to_string())]);
        let began = tokio::time::Instant::now();
        loop {
            let (pods, secrets) = self.sandbox_boots(&sandbox).await?;
            refuse_superseded(&pods, &secrets, req)?;
            let mut mine = None;
            let mut others = Vec::new();
            for p in pods {
                if p.name_any() == own {
                    mine = Some(p);
                } else {
                    others.push(p.name_any());
                }
            }
            let Some(mine) = mine else {
                return Err(other(format!("pod `{own}` disappeared while starting")));
            };
            if others.is_empty() {
                let gated = mine
                    .spec
                    .and_then(|s| s.scheduling_gates)
                    .is_some_and(|g| !g.is_empty());
                if !gated {
                    return Ok(());
                }
                // Removing gates is the one change the API allows to them.
                let open = Patch::Merge(serde_json::json!({ "spec": { "schedulingGates": null } }));
                match self.pods().patch(own, &PatchParams::default(), &open).await {
                    Ok(_) => return Ok(()),
                    Err(e) if code(&e) == Some(403) => {
                        return Err(BackendError::Refused(format!(
                            "the runner may not open the sandbox pod's scheduling gate: its Role \
                             needs the `patch` verb on `pods` in namespace `{}` (upgrade the Helm \
                             chart): {e}",
                            self.s.namespace
                        )));
                    }
                    Err(e) if began.elapsed() < self.s.start_timeout => {
                        tracing::warn!(pod = own, error = %e, "cannot open the scheduling gate; retrying");
                    }
                    Err(e) => return Err(other(e)),
                }
                tokio::time::sleep(self.s.poll).await;
                continue;
            }
            if began.elapsed() >= self.s.start_timeout {
                return Err(other("other pods of this sandbox keep appearing"));
            }
            for name in others {
                self.remove_boot(&name, CLEANUP_GRACE_SECS, STALE_WAIT)
                    .await?;
            }
        }
    }

    /// [`Self::open_gate`]; when it fails, the boot's own Pod and Secret go.
    async fn open_gate_or_discard(
        &self,
        req: &StartRequest,
        own: &str,
    ) -> Result<(), BackendError> {
        let Err(e) = self.open_gate(req, own).await else {
            return Ok(());
        };
        if let Err(cleanup) = self
            .remove_boot(own, CLEANUP_GRACE_SECS, FAILED_START_WAIT)
            .await
        {
            tracing::warn!(pod = own, error = %cleanup, "the failed start's Pod is not gone yet");
        }
        Err(e)
    }

    /// The look before the Pod is created: no other Pod of the sandbox may exist (it would also
    /// count against the namespace quota). An older one that appeared since the start began is
    /// removed, and one that does not go fails the start. [`Self::open_gate`] is the fence.
    async fn fence_before_create(&self, req: &StartRequest) -> Result<(), BackendError> {
        let sandbox = selector(&[(LABEL_SANDBOX, req.sandbox_id.to_string())]);
        let (pods, secrets) = self.sandbox_boots(&sandbox).await?;
        refuse_superseded(&pods, &secrets, req)?;
        for p in pods {
            self.remove_boot(&p.name_any(), CLEANUP_GRACE_SECS, STALE_WAIT)
                .await?;
        }
        Ok(())
    }

    /// Creates the Pod, waiting while the namespace is at its limits.
    async fn create_pod(
        &self,
        pod: &Pod,
        req: &StartRequest,
        hold: &dyn HoldCallback,
        cap: &mut CapacityWait,
    ) -> Result<(), BackendError> {
        loop {
            // The wait can outlast this runner's hold on the sandbox.
            self.fence_before_create(req).await?;
            if self.active_other_pods(req.sandbox_id).await? >= self.s.max_sandboxes as usize {
                cap.blocked(
                    hold,
                    &format!("{} sandboxes already running", self.s.max_sandboxes),
                )?;
            } else {
                match self.pods().create(&PostParams::default(), pod).await {
                    Ok(_) => {
                        cap.unblocked();
                        return Ok(());
                    }
                    Err(e) if is_quota(&e) => cap.blocked(hold, "namespace quota exceeded")?,
                    Err(e) => return Err(refused("sandbox pod", e)),
                }
            }
            tokio::time::sleep(self.s.poll).await;
        }
    }

    /// Waits until the Pod runs. Failures remove the Pod and its Secret.
    async fn await_running(
        &self,
        name: &str,
        home: &str,
        hold: &dyn HoldCallback,
        cap: &mut CapacityWait,
    ) -> Result<ContainerRef, BackendError> {
        let started = tokio::time::Instant::now();
        let outcome = loop {
            let pod = match self.pods().get_opt(name).await {
                Ok(Some(p)) => p,
                Ok(None) => break Err(other(format!("pod `{name}` disappeared while starting"))),
                // (FIX-094) A failed or timed-out API call is retried at the next poll; only the
                // start deadline or a terminal pod/claim state ends the attempt. One 503 from
                // the apiserver during an image pull must not delete a healthy starting pod.
                Err(e) => {
                    tracing::warn!(pod = name, error = %e, "pod status read failed; retrying at the next poll");
                    if started.elapsed() >= self.s.start_timeout {
                        break Err(BackendError::StartTimeout(format!(
                            "the Kubernetes API was unreachable for {} s while the pod was starting: {e}",
                            self.s.start_timeout.as_secs()
                        )));
                    }
                    tokio::time::sleep(self.s.poll).await;
                    continue;
                }
            };
            match classify(&pod) {
                PodState::Running => break Ok(()),
                PodState::ImageError(m) => {
                    let image = pod
                        .spec
                        .as_ref()
                        .and_then(|s| s.containers.first())
                        .and_then(|c| c.image.clone())
                        .unwrap_or_default();
                    break Err(BackendError::ImageUnavailable(format!("`{image}`: {m}")));
                }
                PodState::Terminated(m) => {
                    break Err(BackendError::Terminated(format!(
                        "the sandbox pod ended while starting: {m}"
                    )));
                }
                // (FIX-025) An unbound home volume is a configuration error, not capacity: fail
                // fast with the claim's own event once it has one.
                PodState::Unschedulable(m) if waits_for_unbound_pvc(&m) => {
                    cap.unblocked();
                    match self.unbound_home(home).await {
                        Ok(Some(why)) => break Err(BackendError::HomeVolumeUnbound(why)),
                        // (FIX-049) A `ProvisioningFailed` the provisioner may still recover from.
                        Err(warning) => hold.progress(
                            "provisioning",
                            &format!("waiting for the home volume to be provisioned: {warning}"),
                        ),
                        Ok(None) => hold
                            .progress("scheduling", &format!("waiting for the home volume: {m}")),
                    }
                }
                PodState::Unschedulable(m) => {
                    hold.progress("waiting_capacity", &format!("pod unschedulable: {m}"));
                    if let Err(e) = cap.blocked(hold, &format!("pod unschedulable: {m}")) {
                        break Err(e);
                    }
                }
                PodState::Pending => {
                    cap.unblocked();
                    let (phase, detail) = pending_progress(&pod);
                    hold.progress(phase, &detail);
                    if started.elapsed() >= self.s.start_timeout {
                        break Err(BackendError::StartTimeout(format!(
                            "the sandbox pod did not start within {} s ({detail})",
                            self.s.start_timeout.as_secs()
                        )));
                    }
                }
            }
            tokio::time::sleep(self.s.poll).await;
        };
        match outcome {
            Ok(()) => Ok(ContainerRef(name.to_owned())),
            Err(e) => {
                // A Pod that does not go in time stays visible: the next start waits for it.
                if let Err(cleanup) = self
                    .remove_boot(name, CLEANUP_GRACE_SECS, FAILED_START_WAIT)
                    .await
                {
                    tracing::warn!(pod = name, error = %cleanup, "the failed start's Pod is not gone yet");
                }
                Err(e)
            }
        }
    }
}

#[async_trait]
impl Backend for KubernetesBackend {
    fn id(&self) -> &'static str {
        "kubernetes"
    }

    fn capabilities(&self) -> RunnerCapabilities {
        RunnerCapabilities {
            backend: "kubernetes".into(),
            home_durability: HomeDurability::Resident,
            resources: ResourceRanges {
                cpu: Range {
                    min: 250,
                    max: 8000,
                },
                memory_mib: Range {
                    min: 256,
                    max: 32768,
                },
                // Declared for profile validation; Kubernetes limits PIDs per node (kubelet
                // `podPidsLimit`), not per Pod.
                pids: Range { min: 64, max: 8192 },
                home_gib: Range { min: 1, max: 1000 },
            },
            max_sandboxes: self.s.max_sandboxes,
            // Both ids, as podman (docs/16 `harnesses`): the image decides whether the CLI exists.
            harnesses: vec![HarnessId::ClaudeCode, HarnessId::Fake],
            max_attachment_bytes: 25 * 1024 * 1024,
            // Filled in by the runner from `runner.image` at registration.
            image: None,
            held_awake_ceiling: None,
            defaults: None,
            image_capabilities: vec![],
            // Set by the runner at registration when the stream listener opened (P4-PRV-2).
            previews: false,
            // (P4-PRV-2, `16 §W18`) Whether the stream listener speaks TLS; set by the runner
            // at registration from `runner.stream_tls` (the API derives the dial scheme).
            stream_tls: false,
            // (P4-TERM, C-623) Terminals are an operator/api decision, resolved at
            // registration from the answered `terminal` config flag.
            terminal: false,
            files: false,
            ssh: false,
            // Filled in by the runner at registration (`home_location`).
            home_location: None,
            home_delete: true,
        }
    }

    /// `<namespace>/<namespace uid>`: a claim lives and dies with its namespace, and the uid
    /// differs between clusters. Needs `get` on that one namespace.
    async fn home_location(&self) -> Option<String> {
        let name = &self.s.namespace;
        let namespaces: Api<Namespace> = Api::all(self.client.clone());
        let mut attempt = 1;
        loop {
            match namespaces.get(name).await {
                Ok(ns) => return ns.uid().map(|uid| format!("{name}/{uid}")),
                Err(e) if code(&e) != Some(403) && attempt < HOME_LOCATION_ATTEMPTS => {
                    attempt += 1;
                    tokio::time::sleep(self.s.poll).await;
                }
                Err(e) => {
                    tracing::warn!(
                        namespace = %name,
                        error = %e,
                        "cannot read the sandbox namespace (the runner's Role needs `get` on it; \
                         upgrade the Helm chart): agents whose home this runner holds cannot move \
                         to another runner, and it takes over no other runner's home"
                    );
                    return None;
                }
            }
        }
    }

    /// (P6-LIM-8, SEC-206) Any Pod of the sandbox (any state, a gated one too) refuses; the claim is
    /// looked up by `home_ref` and goes only with the sandbox's own label. `Deleted` is reported
    /// once the claim no longer exists (bounded wait); a claim still terminating is `Pending`.
    async fn delete_home(
        &self,
        sandbox_id: Uuid,
        home_ref: &str,
    ) -> Result<HomeDeletion, BackendError> {
        if !is_dns_label(home_ref) {
            return Ok(HomeDeletion::refused(
                "invalid_home_ref",
                "invalid home reference",
            ));
        }
        let sandbox = selector(&[(LABEL_SANDBOX, sandbox_id.to_string())]);
        let container_present = !self
            .pods()
            .list(&sandbox)
            .await
            .map_err(other)?
            .items
            .is_empty();
        let claim = self.pvcs().get_opt(home_ref).await.map_err(other)?;
        let facts = HomeFacts {
            container_present,
            home: claim.as_ref().map(|c| label(c, LABEL_SANDBOX).cloned()),
        };
        // A claim that is already terminating is waited for, not deleted again.
        let terminating = claim
            .as_ref()
            .is_some_and(|c| c.metadata.deletion_timestamp.is_some());
        if let Err(r) = judge_home_delete(sandbox_id, &facts) {
            return Ok(r);
        }
        if !terminating {
            ignore_missing(self.pvcs().delete(home_ref, &DeleteParams::default()).await)?;
        }
        let deadline = tokio::time::Instant::now() + STALE_WAIT;
        loop {
            if self
                .pvcs()
                .get_opt(home_ref)
                .await
                .map_err(other)?
                .is_none()
            {
                return Ok(HomeDeletion::new(HomeOutcome::Deleted));
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(HomeDeletion::new(HomeOutcome::Pending));
            }
            tokio::time::sleep(self.s.poll).await;
        }
    }

    async fn provision_home(
        &self,
        sandbox_id: Uuid,
        home_ref: &str,
        home_gib: u32,
    ) -> Result<(), BackendError> {
        if !is_dns_label(home_ref) {
            return Err(other("invalid home reference"));
        }
        let pvc = home_pvc(&self.s.pod, sandbox_id, home_ref, home_gib, Utc::now());
        // An existing claim holds the agent's files, also when another runner made it: it is used
        // as it is. Looked up first, because a full claim quota refuses a create before the API
        // server notices that the name is taken.
        if self
            .pvcs()
            .get_opt(home_ref)
            .await
            .map_err(other)?
            .is_some()
        {
            return self.replace_unbound_home(&pvc, home_ref).await;
        }
        match self.pvcs().create(&PostParams::default(), &pvc).await {
            Ok(_) => Ok(()),
            Err(e) if code(&e) == Some(409) => self.replace_unbound_home(&pvc, home_ref).await,
            Err(e) => Err(refused("home volume claim", e)),
        }
    }

    async fn start(
        &self,
        req: &StartRequest,
        hold: &dyn HoldCallback,
    ) -> Result<ContainerRef, BackendError> {
        if !is_dns_label(&req.spec.home_ref) {
            return Err(other("invalid home reference"));
        }
        let boot = req.boot_id.to_string();
        let sandbox = selector(&[(LABEL_SANDBOX, req.sandbox_id.to_string())]);

        // Fencing: before a Pod of this boot can mount the home, no other Pod of the sandbox may
        // exist, whichever runner made it (a `ReadWriteMany` storage class would let two nodes
        // mount it). Other boots are removed first; one that does not go fails the start.
        // Idempotent per boot.
        let mut existing: Option<String> = None;
        let (pods, secrets) = self.sandbox_boots(&sandbox).await?;
        refuse_superseded(&pods, &secrets, req)?;
        for p in pods {
            let name = p.name_any();
            let same_boot = label(&p, LABEL_BOOT).is_some_and(|b| *b == boot);
            let usable = matches!(
                classify(&p),
                PodState::Running | PodState::Pending | PodState::Unschedulable(_)
            );
            if same_boot && usable && existing.is_none() {
                existing = Some(name);
            } else {
                self.remove_boot(&name, CLEANUP_GRACE_SECS, STALE_WAIT)
                    .await?;
            }
        }
        // Boot Secrets of other boots (also those whose Pod is already gone). Listed again, as
        // removing a Pod can take a while, and only what this listing checked is deleted.
        let (pods, secrets) = self.sandbox_boots(&sandbox).await?;
        refuse_superseded(&pods, &secrets, req)?;
        let keep = secret_name(req.boot_id);
        for name in secrets.iter().map(ResourceExt::name_any) {
            if name != keep {
                ignore_missing(self.secrets().delete(&name, &DeleteParams::default()).await)?;
            }
        }

        let mut cap = CapacityWait::new(self.s.capacity_wait);
        let home = req.spec.home_ref.as_str();
        if let Some(name) = existing {
            // An earlier attempt at this boot may have stopped before opening the gate.
            self.open_gate_or_discard(req, &name).await?;
            return self.await_running(&name, home, hold, &mut cap).await;
        }

        self.provision_home(req.sandbox_id, &req.spec.home_ref, req.spec.home_gib)
            .await?;
        let gateway_ip = self.cluster_ip(&self.s.gateway_service).await?;
        let runner_ip = self.cluster_ip(&self.s.runner_service).await?;
        let now = Utc::now();
        let name = pod_name(&objects::handle_for(req), req.boot_id);
        let pod = pod_spec(&self.s.pod, req, &name, &gateway_ip, &runner_ip, now);
        self.ensure_secret(&boot_secret(&self.s.pod, req, &name, now))
            .await?;
        if let Err(e) = self.create_pod(&pod, req, hold, &mut cap).await {
            let _ = self
                .delete_secrets(&selector(&[(LABEL_POD, name)]), None)
                .await;
            return Err(e);
        }
        self.open_gate_or_discard(req, &name).await?;
        self.await_running(&name, home, hold, &mut cap).await
    }

    async fn start_events(&self, req: &StartRequest) -> Vec<String> {
        let pod = pod_name(&objects::handle_for(req), req.boot_id);
        let mut out = self.warning_events("Pod", &pod).await;
        for e in self
            .warning_events("PersistentVolumeClaim", &req.spec.home_ref)
            .await
        {
            if !out.contains(&e) {
                out.push(e);
            }
        }
        out
    }

    async fn supervisor_endpoint(&self) -> Option<String> {
        let ip = self.cluster_ip(&self.s.runner_service).await.ok()?;
        Some(format!(
            "{}.{} ({ip}):{}",
            self.s.runner_service,
            self.s.core_namespace,
            objects::SUPERVISOR_PORT
        ))
    }

    /// By this boot's Pod name: another Pod of the sandbox may be the newer one.
    async fn discard_boot(&self, req: &StartRequest) -> Result<(), BackendError> {
        let name = pod_name(&objects::handle_for(req), req.boot_id);
        self.remove_boot(&name, CLEANUP_GRACE_SECS, FAILED_START_WAIT)
            .await
    }

    async fn stop(&self, container: &ContainerRef, grace: Duration) -> Result<(), BackendError> {
        let secs = u32::try_from(grace.as_secs()).unwrap_or(u32::MAX);
        let wait = grace + Duration::from_secs(10);
        self.remove_boot(&container.0, secs, wait).await
    }

    async fn inspect(&self, sandbox_id: Uuid) -> Result<Option<Observation>, BackendError> {
        let params = selector(&[(LABEL_SANDBOX, sandbox_id.to_string())]);
        let pods = self.pods().list(&params).await.map_err(other)?;
        // Prefer a live Pod; among equals the newest.
        let Some(pod) = pods.into_iter().max_by_key(|p| {
            (
                !matches!(classify(p), PodState::Terminated(_)),
                p.creation_timestamp().map(|t| t.0.as_second()),
            )
        }) else {
            return Ok(None);
        };
        let running = matches!(classify(&pod), PodState::Running);
        let limits = pod
            .spec
            .as_ref()
            .and_then(|s| s.containers.first())
            .and_then(|c| c.resources.as_ref())
            .and_then(|r| r.limits.as_ref());
        // Enforced limits as the cluster reports them.
        let observed = limits.map(|l| Observed {
            cpu_millis: l
                .get("cpu")
                .and_then(|q| objects::cpu_millis(&q.0))
                .unwrap_or(0),
            memory_mib: l
                .get("memory")
                .and_then(|q| objects::memory_mib(&q.0))
                .unwrap_or(0),
        });
        Ok(Some(Observation {
            container: ContainerRef(pod.name_any()),
            running,
            boot_id: label(&pod, LABEL_BOOT).and_then(|b| b.parse().ok()),
            phase: status::phase_label(&pod),
            observed: observed.filter(|_| running),
        }))
    }

    async fn list_managed(&self) -> Result<Vec<ManagedObject>, BackendError> {
        let params = selector(&[(LABEL_MANAGED, "true".into())]);
        let mut out = Vec::new();
        let managed = |meta: &dyn Meta, kind, reference: String, running| ManagedObject {
            kind,
            reference,
            sandbox_id: meta.get(LABEL_SANDBOX).and_then(|v| v.parse().ok()),
            boot_id: meta.get(LABEL_BOOT).and_then(|v| v.parse().ok()),
            runner: meta.get(LABEL_RUNNER),
            installation: meta.get(LABEL_INSTALLATION),
            created_at: meta.created(),
            running,
            gated: false,
        };
        for p in self.pods().list(&params).await.map_err(other)? {
            let running = matches!(classify(&p), PodState::Running);
            let mut object = managed(&p, ObjectKind::Container, p.name_any(), running);
            object.gated = p
                .spec
                .as_ref()
                .and_then(|s| s.scheduling_gates.as_ref())
                .is_some_and(|g| !g.is_empty());
            // Reconcile removes a Pod left gated by its age. The `aurora.created` label is
            // stamped before the wait for capacity; the API server's stamp is the creation.
            if object.gated
                && let Some(created) = p
                    .creation_timestamp()
                    .and_then(|t| DateTime::from_timestamp(t.0.as_second(), 0))
            {
                object.created_at = created;
            }
            out.push(object);
        }
        for v in self.pvcs().list(&params).await.map_err(other)? {
            out.push(managed(&v, ObjectKind::Home, v.name_any(), false));
        }
        for s in self.secrets().list(&params).await.map_err(other)? {
            out.push(managed(&s, ObjectKind::Secret, s.name_any(), false));
        }
        Ok(out)
    }

    async fn destroy(&self, obj: &ManagedObject) -> Result<(), BackendError> {
        match obj.kind {
            ObjectKind::Container => {
                self.remove_boot(&obj.reference, CLEANUP_GRACE_SECS, STALE_WAIT)
                    .await
            }
            // The PVC delete is the home delete; the Pods using it are separate objects.
            ObjectKind::Home => ignore_missing(
                self.pvcs()
                    .delete(&obj.reference, &DeleteParams::default())
                    .await,
            ),
            ObjectKind::Secret => ignore_missing(
                self.secrets()
                    .delete(&obj.reference, &DeleteParams::default())
                    .await,
            ),
        }
    }

    async fn set_installation(
        &self,
        obj: &ManagedObject,
        installation: &str,
    ) -> Result<bool, BackendError> {
        // A merge patch of this one label: nothing else on the object changes.
        let patch = Patch::Merge(serde_json::json!({
            "metadata": { "labels": { LABEL_INSTALLATION: installation } }
        }));
        let (name, params) = (obj.reference.as_str(), PatchParams::default());
        let (resource, result) = match obj.kind {
            ObjectKind::Container => (
                "pods",
                self.pods().patch(name, &params, &patch).await.map(drop),
            ),
            ObjectKind::Home => (
                "persistentvolumeclaims",
                self.pvcs().patch(name, &params, &patch).await.map(drop),
            ),
            // The Role has no `patch` on Secrets and needs none: a boot Secret is removed with
            // its Pod, which selects it by the Pod's name.
            ObjectKind::Secret => return Ok(false),
        };
        match result {
            Ok(()) => Ok(true),
            Err(e) if code(&e) == Some(404) => Ok(false),
            Err(e) if code(&e) == Some(403) => Err(other(format!(
                "the runner's Role needs the `patch` verb on `{resource}` in namespace `{}` \
                 (upgrade the Helm chart): {e}",
                self.s.namespace
            ))),
            Err(e) => Err(other(e)),
        }
    }
}

/// Label/creation access shared by the object kinds `list_managed` maps.
trait Meta {
    fn get(&self, key: &str) -> Option<String>;
    fn created(&self) -> DateTime<Utc>;
}

impl<T: ResourceExt> Meta for T {
    fn get(&self, key: &str) -> Option<String> {
        label(self, key).cloned()
    }
    fn created(&self) -> DateTime<Utc> {
        created_at(self)
    }
}

#[cfg(test)]
mod tests;
