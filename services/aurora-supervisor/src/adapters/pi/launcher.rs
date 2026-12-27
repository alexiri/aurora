//! Child-process plumbing for the Pi adapter: [`Launcher`] abstracts "start `pi --mode rpc`" so the
//! session logic is testable with scripted streams.

use std::path::PathBuf;

use async_trait::async_trait;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

use super::config::LaunchSpec;
use crate::adapters::child;
use crate::harness::HarnessError;

pub use crate::adapters::child::{MAX_LINE_BYTES, OVERLONG_LINE, forward_lines};

/// Default install location (`images/sandbox/Containerfile`): the npm tree pinned by
/// `images/sandbox/harness/pi/package-lock.json`.
pub const DEFAULT_BIN: &str = "/opt/aurora/harness/pi/node_modules/.bin/pi";

/// The binary the adapter runs: always the image location. Tests build `ProcessLauncher { program }`
/// themselves; the release supervisor reads no override from the environment (FIX-095).
pub fn pi_bin() -> PathBuf {
    DEFAULT_BIN.into()
}

/// A running child: RPC command lines in, event lines out, and a kill switch.
pub struct ChildIo {
    pub stdin: mpsc::Sender<String>,
    /// Closed when the child's stdout ends.
    pub lines: mpsc::Receiver<String>,
    pub kill: Box<dyn FnOnce() + Send>,
}

#[async_trait]
pub trait Launcher: Send + Sync {
    async fn launch(&self, spec: LaunchSpec) -> Result<ChildIo, HarnessError>;
}

/// Spawns the real CLI through [`crate::spawn`] (allow-listed environment plus the session env).
#[derive(Debug, Clone)]
pub struct ProcessLauncher {
    pub program: PathBuf,
}

impl Default for ProcessLauncher {
    fn default() -> Self {
        Self { program: pi_bin() }
    }
}

#[async_trait]
impl Launcher for ProcessLauncher {
    async fn launch(&self, spec: LaunchSpec) -> Result<ChildIo, HarnessError> {
        let cmd = child::command(&self.program, &spec.args, &spec.env, &spec.cwd);
        let c = child::start(&self.program, cmd, spec.conversation_id, |l| {
            tracing::debug!(target: "pi", "stderr: {l}");
        })?;
        let mut stdin = c.stdin;
        let (in_tx, mut in_rx) = mpsc::channel::<String>(16);
        tokio::spawn(async move {
            while let Some(mut l) = in_rx.recv().await {
                l.push('\n');
                if stdin.write_all(l.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        Ok(ChildIo {
            stdin: in_tx,
            lines: c.lines,
            kill: c.kill,
        })
    }
}
