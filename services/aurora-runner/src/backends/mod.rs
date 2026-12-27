//! Backend registry: a new substrate is a module plus one line here.

use std::collections::BTreeMap;
use std::sync::Arc;

use aurora_config::{RunnerBackend, RunnerConfig};
use aurora_protocol::runner::{HarnessId, HomeDurability, ResourceRanges, RunnerCapabilities};

use crate::backend::{Backend, StartRequest};

pub mod fake;
pub mod kubernetes;
pub mod podman;
pub mod podman_state;

/// The sandbox seccomp profile (D-394, SEC-137): the container runtime's default plus a denial of
/// `ptrace`, `process_vm_readv` and `process_vm_writev` (EPERM). One file serves both backends: the
/// chart ships it to the nodes' kubelet seccomp directory (`Localhost` profile
/// [`SANDBOX_SECCOMP_LOCALHOST`]) and the podman backend hands it to podman as a file.
pub const SANDBOX_SECCOMP_PROFILE: &str =
    include_str!("../../../../deploy/helm/aurora/files/sandbox-seccomp.json");

/// The profile's path under the kubelet's seccomp directory (`/var/lib/kubelet/seccomp`), which the
/// chart's installer DaemonSet fills; must match `deploy/helm/aurora/templates/seccomp.yaml`.
pub const SANDBOX_SECCOMP_LOCALHOST: &str = "aurora/sandbox-seccomp.json";

/// What every backend declares alike; the arguments are what differs.
fn base_capabilities(
    backend: &str,
    resources: ResourceRanges,
    max_sandboxes: u32,
    harnesses: Vec<HarnessId>,
) -> RunnerCapabilities {
    RunnerCapabilities {
        backend: backend.into(),
        home_durability: HomeDurability::Resident,
        resources,
        max_sandboxes,
        harnesses,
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

/// The non-secret environment every sandbox gets (`11 §The boot document`); request entries
/// win. Each backend adds `AURORA_BOOT` its own way.
fn base_env(req: &StartRequest) -> BTreeMap<String, String> {
    let proxy = "http://127.0.0.1:3128";
    let ca = "/run/aurora/ca.pem";
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in [
        ("TZ", "UTC"),
        ("HOME", "/workspace"),
        ("LANG", "C.UTF-8"),
        ("HTTPS_PROXY", proxy),
        ("HTTP_PROXY", proxy),
        ("https_proxy", proxy),
        ("http_proxy", proxy),
        ("NO_PROXY", "localhost,127.0.0.1"),
        ("no_proxy", "localhost,127.0.0.1"),
        ("SSL_CERT_FILE", ca),
        ("NODE_EXTRA_CA_CERTS", ca),
        ("REQUESTS_CA_BUNDLE", ca),
        ("CURL_CA_BUNDLE", ca),
        ("GIT_SSL_CAINFO", ca),
    ] {
        env.insert(k.into(), v.into());
    }
    env.insert("AURORA_SANDBOX_ID".into(), req.sandbox_id.to_string());
    for (k, v) in &req.spec.env {
        env.insert(k.clone(), v.clone());
    }
    env
}

pub async fn build(cfg: &RunnerConfig) -> Result<Arc<dyn Backend>, String> {
    match cfg.backend {
        RunnerBackend::Fake => Ok(Arc::new(fake::FakeBackend::new(cfg.runner.max_sandboxes))),
        RunnerBackend::Podman => {
            let settings = podman::PodmanSettings::from_config(cfg);
            let backend = podman::PodmanBackend::connect(settings).await?;
            Ok(Arc::new(backend))
        }
        RunnerBackend::Kubernetes => {
            let settings = kubernetes::KubernetesSettings::from_config(cfg)?;
            let backend = kubernetes::KubernetesBackend::connect(settings).await?;
            Ok(Arc::new(backend))
        }
    }
}
