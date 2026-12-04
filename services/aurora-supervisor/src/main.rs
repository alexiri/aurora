//! aurora-supervisor binary: `run` (supervisor) and `mcp-bridge` (SUP-002).
#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use aurora_supervisor::adapters;
use aurora_supervisor::boot::{self, BootDocument};
use aurora_supervisor::channel::{self, ChannelConfig};
use aurora_supervisor::harness::HarnessAdapter;
use aurora_supervisor::logging;
use aurora_supervisor::proxy::{Credential, GatewayUpstream, ProxyMode, spawn_proxy};
use aurora_supervisor::supervisor::{Supervisor, SupervisorConfig, boot_refusal};
use clap::{Parser, Subcommand};

const MACHINE_PROXY_PORT: u16 = 3128;
const OPEN_PROXY_PORT: u16 = 3129;

#[derive(Parser)]
#[command(
    name = "aurora-supervisor",
    version,
    about = "Aurora in-sandbox supervisor"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the supervisor.
    Run,
    /// Run the MCP bridge.
    McpBridge {
        /// Conversation id the harness session belongs to.
        #[arg(long)]
        session: String,
        #[arg(long, default_value = aurora_supervisor::tools::DEFAULT_SOCKET)]
        socket: PathBuf,
        /// (P5-GUIDE-7, C-654) `tools/list` returns the core tools only; `tools/call` still
        /// forwards any name.
        #[arg(long)]
        core_only: bool,
    },
    /// `aurora-agent` (P5-GUIDE-6, `24 §10a`): list, search, describe and call the operations of
    /// the connected apps. Installed in the sandbox as `/opt/aurora/bin/aurora-agent`.
    Agent(aurora_supervisor::agent_cli::AgentArgs),
    /// Hidden: the PTY bootstrap (`12 §Terminal`, FIX-054). The supervisor re-executes
    /// itself to give a terminal shell a controlling terminal without `unsafe` (setsid +
    /// TIOCSCTTY, then exec the shell); not an operator command.
    #[command(hide = true, name = "__pty-exec")]
    PtyExec {
        /// A one-line notice printed on the pty before the shell starts (FIX-138).
        #[arg(long)]
        notice: Option<String>,
        /// The shell to exec (`pty_exec::run`).
        shell: String,
        /// Its arguments (`-l`: a login shell).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    logging::init();
    match Cli::parse().command {
        Command::Run => match run().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                tracing::error!(error = %e, "supervisor failed");
                ExitCode::FAILURE
            }
        },
        Command::McpBridge {
            session,
            socket,
            core_only,
        } => {
            aurora_supervisor::mcp_bridge::run(
                session,
                socket,
                core_only,
                tokio::io::stdin(),
                tokio::io::stdout(),
            )
            .await;
            ExitCode::SUCCESS
        }
        Command::Agent(args) => aurora_supervisor::agent_cli::run(args).await,
        Command::PtyExec {
            notice,
            shell,
            args,
        } => aurora_supervisor::pty_exec::run(&shell, &args, notice.as_deref()),
    }
}

/// Sends `sandbox.status failed <code>` over a short-lived channel (the bootstrap token is still
/// unused: nothing connected yet), then lets it flush and close (D-153, FIX-025).
async fn report_boot_failure(doc: &BootDocument, code: &str, message: &str) {
    let chan = channel::spawn(ChannelConfig::new(
        &doc.runner_url,
        doc.bootstrap_token.clone(),
    ));
    let _ = chan.sender.send(boot_refusal(code, message)).await;
    // Dropping the sender lets the channel task flush and close.
    drop(chan.sender);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), chan.task).await;
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let raw = boot::read_boot_env()?;
    boot::make_non_dumpable()?;
    let doc = BootDocument::parse(&raw)?;
    drop(raw);
    let skipped = boot::write_boot_files(&doc, Path::new(boot::DEFAULT_CA_PATH))?;
    for p in skipped {
        tracing::info!(path = %p.display(), "boot file kept (exists without sentinel)");
    }
    // (FIX-337, D-559) The default git identity, before anything of the agent's starts.
    boot::write_git_identity(
        Path::new(boot::GIT_CONFIG_PATH),
        std::env::var(boot::GIT_NAME_ENV).ok().as_deref(),
        std::env::var(boot::GIT_EMAIL_ENV).ok().as_deref(),
    )?;

    // (D-517) Before anything of the agent's starts: a one-off tool cache that grew over its
    // budget is set aside now (an instant rename) and deleted while the sandbox runs.
    let _pruning =
        aurora_supervisor::tool_cache::prune_at_boot(PathBuf::from(boot::HOME_DIR), doc.boot_id)
            .await;

    // (P4-HAR, D-122, SEC-66) The harness is the boot document's, from the compile-time
    // registry. An unknown id or a runtime missing from the image refuses the boot before
    // `ready` (reason `harness_unsupported`): there is no fallback to another harness.
    let adapter: Arc<dyn HarnessAdapter> = match adapters::adapter_for(&doc.harness.id) {
        Ok(a) => a,
        Err(e) => {
            tracing::error!(harness = %doc.harness.id, code = %e.code, error = %e.message, "boot refused");
            report_boot_failure(&doc, &e.code, &e.message).await;
            return Err(format!("{}: {}", e.code, e.message).into());
        }
    };

    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let boot_token = doc.gateway.boot_token.expose().to_owned();
    // (FIX-025, C-585) A boot step that fails before the channel exists is reported to the runner
    // as `sandbox.status failed supervisor_boot_failed` with the error, instead of a silent exit.
    let proxies = async {
        let upstream = GatewayUpstream::new(
            doc.gateway.proxy.clone(),
            &doc.ca_pem,
            &doc.gateway.verify_name(),
        )?;
        let machine = spawn_proxy(
            SocketAddr::new(lo, MACHINE_PROXY_PORT),
            upstream.clone(),
            Credential::new("x", boot_token.clone()),
            ProxyMode::Mitm,
        )
        .await?;
        // (RFE-003) The open proxy exists only for a sandbox booted with the `browser`
        // capability; otherwise nothing listens on 3129 (the gateway also refuses the lane).
        let open = if doc.has_capability("browser") {
            Some(
                spawn_proxy(
                    SocketAddr::new(lo, OPEN_PROXY_PORT),
                    upstream.clone(),
                    Credential::new("open", boot_token.clone()),
                    ProxyMode::ConnectOnly,
                )
                .await?,
            )
        } else {
            tracing::info!("no browser capability: open proxy not started");
            None
        };
        Ok::<_, Box<dyn std::error::Error>>((upstream, machine, open))
    }
    .await;
    let (upstream, _machine, _open) = match proxies {
        Ok(p) => p,
        Err(e) => {
            let msg = format!("the supervisor could not start its gateway proxies: {e}");
            tracing::error!(error = %msg, "boot failed");
            report_boot_failure(&doc, "supervisor_boot_failed", &msg).await;
            return Err(msg.into());
        }
    };

    let chan = channel::spawn(ChannelConfig::new(
        &doc.runner_url,
        doc.bootstrap_token.clone(),
    ));
    let streams = aurora_supervisor::streams::Streams::spawn(chan.streams);
    // (FIX-138 item 1b) What the terminal's `claude`/`codex` wrappers source: the machine proxy,
    // the CA, the placeholder and the enabled harnesses; no secret. Written now (before any
    // turn), rewritten with the agent's models by each `pty.open` (before the shell starts) and
    // by each session start (the agent's own harness's section).
    let harness_env = std::sync::Arc::new(aurora_supervisor::harness_env::HarnessEnv::new(
        aurora_supervisor::harness_env::HarnessEnvConfig {
            path: PathBuf::from(aurora_supervisor::harness_env::DEFAULT_PATH),
            enabled: doc.terminal_harnesses(),
            proxy_url: format!("http://127.0.0.1:{MACHINE_PROXY_PORT}"),
            ca_path: boot::DEFAULT_CA_PATH.to_owned(),
        },
    ));
    if let Err(e) = harness_env.write_current() {
        tracing::warn!(error = %e, "could not write harness.env for the terminal wrappers");
    }
    // (P4-TERM, W19/C-623) The terminal PTY engine beside the stream engine: the boot
    // document's `terminal` capability gates it (the operator's `terminal.enabled` at start
    // time); the agent uid is the process manager's.
    let ptys = aurora_supervisor::pty::PtyEngine::spawn_with_harness_env(
        chan.ptys,
        doc.has_capability("terminal"),
        Some(1000),
        std::path::PathBuf::from("/workspace"),
        std::env::current_exe().map_err(|e| {
            tracing::error!(error = %e, "cannot locate this supervisor for the pty bootstrap");
            e
        })?,
        aurora_supervisor::pty::ShellPaths::default(),
        Some(harness_env.clone()),
        // (P5-SKILLDIR, D-454) `SKILLS_DIR` for every terminal shell and SSH exec.
        Some(aurora_supervisor::harness::skills_dir_abs(
            Path::new("/workspace"),
            &adapter.capabilities().skills_dir,
        )),
    );
    let mut cfg = SupervisorConfig::new(upstream, boot_token);
    if let Err(e) =
        aurora_supervisor::harness_env::ensure_state_dirs(Path::new(boot::HOME_DIR), 1000, 1000)
    {
        tracing::warn!(error = %e, "could not create the terminal harness state directories");
    }
    cfg.harness_env = Some(harness_env);
    cfg.pg = Some(aurora_supervisor::pgrelay::RELAY_PORT);
    cfg.tools.socket = Some(PathBuf::from(aurora_supervisor::tools::DEFAULT_SOCKET));
    if let Ok(exe) = std::env::current_exe() {
        cfg.mcp_bridge_command = vec![exe.display().to_string(), "mcp-bridge".to_owned()];
    }
    let sup = Supervisor::new(
        cfg,
        chan.sender,
        adapter,
        (*streams).clone(),
        (*ptys).clone(),
    );
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // (FIX-114) PID 1 reaps orphans, and forwards SIGTERM to registered process groups.
    // (FIX-265) Not PID 1 (an init in front of it): orphans still come here to be reaped.
    if std::process::id() != 1
        && let Err(e) = rustix::process::set_child_subreaper(Some(rustix::process::getpid()))
    {
        tracing::warn!(error = %e, "cannot become the child subreaper");
    }
    let _reaper = aurora_supervisor::process::spawn_reaper(std::time::Duration::from_secs(1));
    let procs = sup.process_manager();
    tokio::select! {
        () = sup.run(chan.inbound) => Ok(()),
        r = chan.task => Ok(r??),
        _ = term.recv() => {
            procs.terminate_all();
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            Ok(())
        }
    }
}
