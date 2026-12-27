//! Child-process plumbing for the Codex adapter: [`Launcher`] abstracts "start `codex exec`" so
//! the session logic is testable with scripted streams.

use std::path::PathBuf;

use async_trait::async_trait;
use tokio::sync::mpsc;

use super::config::LaunchSpec;
use crate::adapters::child;
use crate::harness::HarnessError;

pub use crate::adapters::child::{MAX_LINE_BYTES, OVERLONG_LINE, forward_lines};

/// Default install location (`images/sandbox/Containerfile`).
pub const DEFAULT_BIN: &str = "/opt/aurora/harness/codex/codex";

/// The binary the adapter runs: always the image location. Tests build
/// `ProcessLauncher { program }` themselves; the release supervisor reads no override from the
/// environment (FIX-095).
pub fn codex_bin() -> PathBuf {
    DEFAULT_BIN.into()
}

/// A running `codex exec`: its stdout lines and a kill switch. The prompt has been written to
/// its stdin, which is closed.
pub struct ChildIo {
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
        Self {
            program: codex_bin(),
        }
    }
}

#[async_trait]
impl Launcher for ProcessLauncher {
    async fn launch(&self, spec: LaunchSpec) -> Result<ChildIo, HarnessError> {
        let cmd = child::command(&self.program, &spec.args, &spec.env, &spec.cwd);
        let c = child::start(&self.program, cmd, spec.conversation_id, |l| {
            tracing::debug!(target: "codex", "stderr: {l}");
        })?;
        child::write_prompt(c.stdin, spec.stdin);
        Ok(ChildIo {
            lines: c.lines,
            kill: c.kill,
        })
    }
}
