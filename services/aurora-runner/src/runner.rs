//! Runner loop: register, poll, dispatch, report, reconcile, retire.

use std::sync::Arc;
use std::time::Duration;

use aurora_config::{OrphanReap, RunnerConfig};
use aurora_protocol::runner::{
    Capacity, HarnessId, MAX_WAIT_SECS, RegisterRequest, ReportBody, SandboxDefaults,
    StreamsConfig, WorkRequest, frame_report_id,
};
use chrono::Utc;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::api::{ApiClient, ApiError, RetryPolicy};
use crate::backend::Backend;
use crate::executor::{Executor, ExecutorSettings};
use crate::hub::{ChannelHub, HubEvent};
use crate::reconcile::{ReconcileCtx, reconcile_once};
use crate::reporter::{self, ReportSink, report};

/// Empty polls returning faster than this are paced (guards against a hot loop).
const MIN_EMPTY_POLL: Duration = Duration::from_millis(100);

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("registration rejected: {0}")]
    Auth(ApiError),
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error("shutdown requested before registration")]
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct RunnerSettings {
    /// `runner.held_awake_ceiling` (resolved), advertised at registration.
    pub held_awake_ceiling: Option<u32>,
    /// `runner.sandbox_*` / `runner.home_gib`, advertised at registration (FIX-011, D-90).
    pub defaults: Option<SandboxDefaults>,
    /// `runner.image_harnesses`: for backends that cannot read the image label (Kubernetes).
    pub image_harnesses: Vec<HarnessId>,
    /// `runner.stream_bind` / `runner.stream_tls` (P4-PRV-2): whether the relay-facing
    /// stream listener speaks TLS — registered as the `stream_tls` capability so the API
    /// hands the relay the right scheme (`ws://` vs `wss://`, `16 §W18`).
    pub stream_tls: bool,
    /// (P4-TERM, C-623) The operator turned the web terminal on: registered as the
    /// `terminal` capability and enables the W19 `pty.*` frames on redemption.
    pub terminal: bool,
    pub api_url: String,
    pub token: String,
    pub version: String,
    pub advertised_host: String,
    pub orphan_reap: OrphanReap,
    pub retry: RetryPolicy,
    pub executor: ExecutorSettings,
    pub drain_timeout: Duration,
    pub min_empty_poll: Duration,
}

impl RunnerSettings {
    pub fn from_config(cfg: &RunnerConfig) -> Self {
        Self {
            held_awake_ceiling: Some(cfg.held_awake_ceiling),
            defaults: Some(SandboxDefaults {
                cpu_millis: cfg.runner.sandbox_cpus.saturating_mul(1000),
                memory_mib: cfg.runner.sandbox_memory_mib,
                pids: cfg.runner.sandbox_pids,
                home_gib: cfg.runner.home_gib,
            }),
            image_harnesses: cfg
                .runner
                .image_harnesses
                .iter()
                .filter_map(|h| HarnessId::from_wire(h).ok())
                .collect(),
            api_url: cfg.api_url.clone(),
            token: cfg.token.expose().clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            advertised_host: cfg
                .runner
                .advertised_host
                .clone()
                .unwrap_or_else(|| "aurora-runner".into()),
            orphan_reap: cfg.orphan_reap,
            retry: RetryPolicy::default(),
            stream_tls: cfg.runner.stream_tls.cert_file.is_some()
                && cfg.runner.stream_tls.key_file.is_some(),
            // (SET-5, D-237(d)) A runner serves the terminal whenever the deployment provides the
            // wiring or the switch is on; the API's live switch decides who may open one.
            terminal: cfg.terminal.enabled || cfg.terminal.available,
            executor: ExecutorSettings {
                max_concurrency: cfg.runner.max_sandboxes.max(1) as usize,
                image: Some(cfg.runner.image.clone()),
                ..ExecutorSettings::default()
            },
            drain_timeout: Duration::from_secs(30),
            min_empty_poll: MIN_EMPTY_POLL,
        }
    }
}

/// (P5-REFINE-4, C-1057) Apply the API's stream-listener flags (registration's `RunnerConfig`
/// or a work poll's `streams`): the :4108 listener opens the first time either feature is on
/// and stays open for the life of the process; `auz_` SSH grants follow `ssh_enabled` both ways.
pub fn apply_streams(hub: &dyn ChannelHub, streams: StreamsConfig) {
    hub.set_previews_enabled(streams.listener_on());
    hub.set_ssh_enabled(streams.ssh_enabled);
}

/// First 16 hex of `sha256(token)`; labels every infrastructure object.
pub fn installation_fingerprint(token: &str) -> String {
    let d = Sha256::digest(token.as_bytes());
    hex::encode(d)[..16].to_owned()
}

pub struct Runner {
    settings: RunnerSettings,
    backend: Arc<dyn Backend>,
    hub: Arc<dyn ChannelHub>,
}

impl Runner {
    pub fn new(
        settings: RunnerSettings,
        backend: Arc<dyn Backend>,
        hub: Arc<dyn ChannelHub>,
    ) -> Self {
        Self {
            settings,
            backend,
            hub,
        }
    }

    /// Runs until `shutdown` turns true, then drains, flushes reports and retires.
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) -> Result<(), RunnerError> {
        let s = &self.settings;
        let api = Arc::new(ApiClient::new(&s.api_url, &s.token, s.retry)?);
        let mut caps = self.backend.capabilities();
        caps.image.clone_from(&self.settings.executor.image);
        caps.held_awake_ceiling = self.settings.held_awake_ceiling;
        caps.defaults = self.settings.defaults;
        // (P4-PRV-2, `16 §W18`) The API derives the relay's dial scheme from this.
        caps.stream_tls = self.settings.stream_tls;
        // (P4-TERM, C-623) The runner speaks the W19 `pty.*` frames and redeems
        // `kind: "terminal"` grants when the operator turned the terminal on here.
        caps.terminal = s.terminal;
        // (P5-FILES-1, D-316) `auf_` legs ride the same listener and are accepted wherever the
        // terminal is enabled; an older runner lacks this field and refuses the grant kind.
        caps.files = s.terminal;
        // (P4-SSH-2, D-239) This binary redeems `auz_` SSH grants; the API's answer
        // (`config.ssh_enabled`) decides whether it does.
        caps.ssh = true;
        // (C-1192, D-524) Which homes this runner can see.
        caps.home_location = self.backend.home_location().await;
        if let Some(image) = &self.settings.executor.image {
            caps.image_capabilities = self.backend.image_capabilities(image).await;
            // (P4-HAR) The registered `harnesses` are what the image contains.
            if let Some(h) = self.backend.image_harnesses(image).await {
                caps.harnesses = h;
            } else if !self.settings.image_harnesses.is_empty() {
                caps.harnesses.clone_from(&self.settings.image_harnesses);
            }
        }
        let max = caps.max_sandboxes;
        let max_attachment_bytes = caps.max_attachment_bytes;
        let reg = RegisterRequest {
            version: s.version.clone(),
            backend: self.backend.id().to_owned(),
            capabilities: caps,
            advertised_host: s.advertised_host.clone(),
        };
        let registered = loop {
            match api.register(&reg).await {
                Ok(r) => break r,
                Err(e) if e.is_auth() => return Err(RunnerError::Auth(e)),
                Err(e) => {
                    tracing::warn!(error = %e, "registration failed; retrying");
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_secs(2)) => {}
                        _ = shutdown.wait_for(|v| *v) => return Err(RunnerError::Shutdown),
                    }
                }
            }
        };
        tracing::info!(runner_id = %registered.runner_id, replica_id = %registered.replica_id, "registered");
        self.hub.attach_api(api.clone());
        let cfg = registered.config;
        // (P4-PRV-2, W18) The API decides whether this runner serves preview byte streams;
        // (P4-TERM, C-623) terminal grants share the listener: the port opens when either
        // feature is enabled. (P5-REFINE-4, C-1057) This is the first answer; every work poll
        // re-decides (`apply_streams` below).
        apply_streams(
            self.hub.as_ref(),
            StreamsConfig {
                previews: cfg.previews,
                terminal: cfg.terminal,
                ssh_enabled: cfg.ssh_enabled,
            },
        );
        let fingerprint = installation_fingerprint(&s.token);

        let (sink, reporter_task) =
            reporter::spawn_with_drain(api.clone(), shutdown.clone(), s.drain_timeout);
        let exec = Executor::new(
            self.backend.clone(),
            self.hub.clone(),
            sink.clone(),
            s.executor.clone(),
        );
        exec.set_inbound_api(api.clone(), max_attachment_bytes);
        if let Ok(objs) = self.backend.list_managed().await {
            let rid = registered.runner_id.to_string();
            exec.seed_running(
                objs.iter()
                    .filter(|o| {
                        o.running
                            && o.runner.as_deref() == Some(rid.as_str())
                            && o.installation.as_deref() == Some(fingerprint.as_str())
                    })
                    .filter_map(|o| o.sandbox_id),
            );
        }

        let translator = self.hub.take_events().map(|mut rx| {
            let sink = sink.clone();
            tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    translate(&sink, ev);
                }
            })
        });

        let reconciler = {
            let (api, backend, exec) = (api.clone(), self.backend.clone(), exec.clone());
            let (mode, runner_id, fp) = (s.orphan_reap, registered.runner_id, fingerprint.clone());
            let every = Duration::from_secs(u64::from(cfg.reconcile_interval_secs.max(1)));
            let grace = Duration::from_secs(u64::from(cfg.orphan_grace_secs));
            let mut stop = shutdown.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        () = tokio::time::sleep(every) => {}
                        _ = stop.wait_for(|v| *v) => return,
                    }
                    if !api.is_reconciler() {
                        continue;
                    }
                    let ctx = ReconcileCtx {
                        runner_id,
                        installation: &fp,
                        mode,
                        grace,
                        now: Utc::now(),
                    };
                    if let Err(e) = reconcile_once(&api, backend.as_ref(), &exec, &ctx).await {
                        tracing::warn!(error = %e, "reconcile aborted");
                    }
                }
            })
        };

        let wait_secs = cfg.poll_wait_secs.min(MAX_WAIT_SECS);
        let mut failures = 0u32;
        while !*shutdown.borrow() {
            let req = WorkRequest {
                wait_secs,
                capacity: Capacity {
                    running: exec.running_count(),
                    max,
                },
            };
            let started = tokio::time::Instant::now();
            let polled = tokio::select! {
                r = api.work(&req) => r,
                _ = shutdown.wait_for(|v| *v) => break,
            };
            match polled {
                Ok(resp) => {
                    failures = 0;
                    // (P5-REFINE-4, C-1057, D-416) A runner that registered with an API pod that
                    // said "off" opens :4108 within one poll of the setting turning on. An older
                    // API omits `streams`: the registration's answer stands.
                    if let Some(streams) = resp.streams {
                        apply_streams(self.hub.as_ref(), streams);
                    }
                    let empty = resp.items.is_empty();
                    for item in resp.items {
                        exec.submit(item);
                    }
                    if empty && started.elapsed() < s.min_empty_poll {
                        tokio::time::sleep(s.min_empty_poll).await;
                    }
                }
                Err(e) if e.is_auth() => {
                    tracing::error!(error = %e, "work poll rejected");
                    tokio::time::sleep(s.retry.max).await;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "work poll failed");
                    let d = s.retry.delay(failures);
                    failures = failures.saturating_add(1);
                    tokio::select! {
                        () = tokio::time::sleep(d) => {}
                        _ = shutdown.wait_for(|v| *v) => break,
                    }
                }
            }
        }

        // Clean shutdown: stop reconcile/translation, finish steps, flush, retire.
        reconciler.abort();
        if !exec.drain(s.drain_timeout).await {
            tracing::warn!("executor did not drain before the deadline");
        }
        if let Some(t) = translator {
            t.abort();
        }
        sink.finish();
        let _ = reporter_task.await;
        if let Err(e) = api.retire().await {
            tracing::warn!(error = %e, "retire failed");
        }
        Ok(())
    }
}

/// Supervisor frame -> report (1:1; identity from the channel, id per S-07).
pub fn translate(sink: &ReportSink, ev: HubEvent) {
    let HubEvent {
        sandbox_id,
        boot_id,
        seq,
        frame,
    } = ev;
    let mut body = match frame.body {
        serde_json::Value::Object(m) => m,
        serde_json::Value::Null => serde_json::Map::new(),
        _ => {
            tracing::warn!(kind = %frame.kind, "frame body is not an object; dropped");
            return;
        }
    };
    let kind = match frame.kind.as_str() {
        "ready" => "supervisor.ready".to_owned(),
        // Single-event frame becomes a one-event batch.
        "turn.event" => {
            let (Some(turn_id), Some(n), Some(event)) = (
                body.remove("turn_id"),
                body.remove("n"),
                body.remove("event"),
            ) else {
                tracing::warn!("malformed turn.event frame; dropped");
                return;
            };
            body.insert("turn_id".into(), turn_id);
            body.insert(
                "events".into(),
                serde_json::json!([{ "n": n, "event": event }]),
            );
            "turn.events".to_owned()
        }
        // Not W5 reports: tool/memory/file frames are plane calls handled by the hub (RUN-002).
        "tool.call" | "memory.write" | "watch.arm" | "file.part" | "file.commit" | "ack" => return,
        other => other.to_owned(),
    };
    body.insert("kind".into(), serde_json::Value::String(kind.clone()));
    match serde_json::from_value::<ReportBody>(serde_json::Value::Object(body)) {
        Ok(ReportBody::Other(_)) => tracing::warn!(%kind, "unknown supervisor frame kind dropped"),
        Ok(b) => sink.send(report(
            frame_report_id(boot_id, seq),
            sandbox_id,
            boot_id,
            b,
        )),
        Err(e) => tracing::warn!(%kind, error = %e, "undecodable supervisor frame dropped"),
    }
}

#[cfg(test)]
mod apply_streams_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::channel::{ChannelServer, ChannelSettings};

    fn cfg(previews: bool, terminal: bool, ssh_enabled: bool) -> StreamsConfig {
        StreamsConfig {
            previews,
            terminal,
            ssh_enabled,
        }
    }

    /// Whether the listener's wait for "on" has resolved.
    async fn port_on(hub: &ChannelServer) -> bool {
        let (_tx, mut stop) = watch::channel(false);
        tokio::time::timeout(Duration::from_millis(50), hub.previews_wait(&mut stop))
            .await
            .is_ok()
    }

    #[tokio::test]
    async fn any_stream_feature_opens_the_port_and_ssh_follows_its_flag() {
        let hub = ChannelServer::new(ChannelSettings::new([1; 32]));
        apply_streams(&hub, cfg(false, false, false));
        assert!(!port_on(&hub).await && !hub.ssh_enabled());
        for (p, t, s) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let hub = ChannelServer::new(ChannelSettings::new([1; 32]));
            apply_streams(&hub, cfg(p, t, s));
            assert!(port_on(&hub).await, "{p} {t} {s}");
            assert_eq!(hub.ssh_enabled(), s);
        }
        apply_streams(&hub, cfg(false, true, true));
        assert!(port_on(&hub).await && hub.ssh_enabled());
        apply_streams(&hub, cfg(false, true, false));
        assert!(!hub.ssh_enabled(), "ssh turns off again");
    }
}
