//! aurora-connector-fake: Aurora fake connector (health on 4190)
#![forbid(unsafe_code)]

use aurora_config::ConnectorConfig;
use aurora_connector_fake::{FakeConnector, control};
use aurora_connector_sdk::{Connector, RuntimeConfig};
use aurora_core::service::{self, exit_config};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

const SERVICE: &str = "aurora-connector-fake";
const DEFAULT_OPS_PORT: u16 = 4190;

#[derive(Parser)]
#[command(
    name = "aurora-connector-fake",
    version,
    about = "Aurora fake connector (health on 4190)"
)]
struct Cli {
    /// Config file (else `AURORA_CONFIG`, else /etc/aurora/aurora.toml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Base URL of the Aurora API (the connector/1 core).
    #[arg(
        long,
        global = true,
        env = "AURORA_CORE_URL",
        default_value = "http://127.0.0.1:4100"
    )]
    core_url: String,
    /// Mount the `/fake/*` test control API (test profile only).
    #[arg(long, global = true, env = "AURORA_FAKE_CONTROL")]
    control: bool,
    /// Port of the health/metrics (and `/fake/*`) listener.
    #[arg(long, global = true, env = "AURORA_FAKE_PORT", default_value_t = DEFAULT_OPS_PORT)]
    port: u16,
    /// Comma-separated capability names to declare (default: all the fake supports).
    #[arg(
        long,
        global = true,
        env = "AURORA_FAKE_CAPABILITIES",
        value_delimiter = ','
    )]
    capabilities: Option<Vec<String>>,
    /// Run as an issue tracker (`open_spaces`, `dm: false`, `addressed`; test profile).
    #[arg(long, global = true, env = "AURORA_FAKE_OPEN_SPACES")]
    open_spaces: bool,
    /// Detached signature over the manifest digest (test profile; the core verifies it).
    #[arg(long, global = true, env = "AURORA_FAKE_MANIFEST_SIGNATURE")]
    manifest_signature: Option<String>,
    /// Manifest publisher (test profile; must match the key that signed the manifest).
    #[arg(long, global = true, env = "AURORA_FAKE_PUBLISHER")]
    publisher: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the service.
    Serve,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let cfg: ConnectorConfig = aurora_config::load(cli.config.as_deref(), std::env::vars())
        .and_then(|raw| raw.connector_config())
        .unwrap_or_else(|e| exit_config(e));
    let instance = service::init_telemetry(
        SERVICE,
        &cfg.telemetry.log_level,
        cfg.telemetry.otlp_endpoint.as_deref(),
        cfg.telemetry.sample_ratio,
    );
    tracing::info!(instance_id = %instance, "starting");
    let Command::Serve = cli.command;
    match serve(
        &cfg,
        &cli.core_url,
        cli.control,
        cli.port,
        cli.capabilities,
        cli.manifest_signature,
        cli.publisher,
        cli.open_spaces,
    )
    .await
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "fatal");
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[allow(clippy::too_many_arguments)] // one per command-line flag
async fn serve(
    cfg: &ConnectorConfig,
    core_url: &str,
    control_api: bool,
    port: u16,
    capabilities: Option<Vec<String>>,
    manifest_signature: Option<String>,
    publisher: Option<String>,
    open_spaces: bool,
) -> std::io::Result<()> {
    let metrics = service::install_metrics(SERVICE);
    let names: Option<Vec<&str>> = capabilities
        .as_ref()
        .map(|c| c.iter().map(String::as_str).collect());
    let mut fake = match (&names, open_spaces) {
        (names, true) => FakeConnector::open_spaces(
            names
                .as_deref()
                .unwrap_or(aurora_connector_fake::tracker::OPEN_CAPABILITIES),
        ),
        (Some(names), false) => FakeConnector::new(names),
        (None, false) => FakeConnector::default(),
    };
    if let Some(p) = &publisher {
        fake = fake.with_publisher(p);
    }
    let fake = Arc::new(fake);
    let mut app = service::ops_router(metrics, vec![]);
    if control_api {
        tracing::warn!("test control API mounted at /fake/*");
        app = app.merge(control::router(fake.clone()));
    }
    if let Some(r) = fake.router() {
        app = app.merge(r);
    }
    let listener = service::bind("0.0.0.0", port).await?;

    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let mut rt = RuntimeConfig::new(core_url, cfg.token.expose());
    if let Some(sig) = manifest_signature {
        rt.manifest_signature = sig;
    }
    let runtime = tokio::spawn(aurora_connector_sdk::run(fake.clone(), rt, stop_rx));
    let app = service::traced(app, service::INTERNAL_TRUST);
    let served = service::serve_all(vec![(listener, app)]).await;
    let _ = stop_tx.send(true);
    match runtime.await {
        Ok(Err(e)) => tracing::error!(error = %e, "connector runtime stopped"),
        Err(e) => tracing::error!(error = %e, "connector runtime panicked"),
        Ok(Ok(())) => {}
    }
    served
}
