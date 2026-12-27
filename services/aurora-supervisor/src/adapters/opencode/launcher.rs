//! Child-process plumbing for the OpenCode adapter: [`Launcher`] abstracts "start `opencode run`" and
//! "run `opencode db`" so the session logic is testable with scripted streams.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, oneshot};

use super::config::LaunchSpec;
use crate::adapters::child;
use crate::harness::HarnessError;

pub use crate::adapters::child::{MAX_LINE_BYTES, OVERLONG_LINE, StderrTail, forward_lines};

/// Default install location (`images/sandbox/Containerfile`).
pub const DEFAULT_BIN: &str = "/opt/aurora/harness/opencode/opencode";

/// The binary the adapter runs: always the image location. Tests build `ProcessLauncher { program }`
/// themselves; the release supervisor reads no override from the environment (FIX-095).
pub fn opencode_bin() -> PathBuf {
    DEFAULT_BIN.into()
}

/// How long a database query may take.
const QUERY_TIMEOUT: Duration = Duration::from_secs(15);

/// A running `opencode run`: its stdout lines, the tail of its stderr, a kill switch and its exit
/// status (`None` = killed or unknown). The prompt has been written to its stdin, which is closed.
pub struct ChildIo {
    /// Closed when the child's stdout ends.
    pub lines: mpsc::Receiver<String>,
    pub stderr: StderrTail,
    pub kill: Box<dyn FnOnce() + Send>,
    pub exit: oneshot::Receiver<Option<i32>>,
}

#[async_trait]
pub trait Launcher: Send + Sync {
    async fn launch(&self, spec: LaunchSpec) -> Result<ChildIo, HarnessError>;
    /// Runs the spec to its end and returns its stdout (`opencode db`). A non-zero exit or a
    /// timeout is an error.
    async fn query(&self, spec: LaunchSpec) -> Result<String, HarnessError>;
}

/// Spawns the real CLI through [`crate::spawn`] (allow-listed environment plus the session env).
#[derive(Debug, Clone)]
pub struct ProcessLauncher {
    pub program: PathBuf,
}

impl Default for ProcessLauncher {
    fn default() -> Self {
        Self {
            program: opencode_bin(),
        }
    }
}

impl ProcessLauncher {
    fn command(&self, spec: &LaunchSpec) -> tokio::process::Command {
        child::command(&self.program, &spec.args, &spec.env, &spec.cwd)
    }
}

#[async_trait]
impl Launcher for ProcessLauncher {
    async fn launch(&self, spec: LaunchSpec) -> Result<ChildIo, HarnessError> {
        let cmd = self.command(&spec);
        let c = child::start(&self.program, cmd, spec.conversation_id, |l| {
            tracing::debug!(target: "opencode", "stderr: {l}");
        })?;
        child::write_prompt(c.stdin, spec.stdin);
        Ok(ChildIo {
            lines: c.lines,
            stderr: c.stderr,
            kill: c.kill,
            exit: c.exit,
        })
    }

    async fn query(&self, spec: LaunchSpec) -> Result<String, HarnessError> {
        let fail = |m: String| HarnessError::new("harness_failed", m);
        let mut child = crate::spawn::spawn(&mut self.command(&spec))
            .map_err(|e| fail(format!("cannot start {}: {e}", self.program.display())))?;
        drop(child.stdin.take());
        let Some(mut out) = child.stdout.take() else {
            return Err(fail("child pipes unavailable".into()));
        };
        let run = async {
            let mut buf = String::new();
            out.read_to_string(&mut buf)
                .await
                .map_err(|e| e.to_string())?;
            let st = child.wait().await.map_err(|e| e.to_string())?;
            if st.success() {
                Ok(buf)
            } else {
                Err(format!("exit status {st}"))
            }
        };
        match tokio::time::timeout(QUERY_TIMEOUT, run).await {
            Ok(Ok(s)) => Ok(s),
            Ok(Err(e)) => Err(fail(format!("opencode db failed: {e}"))),
            Err(_) => Err(fail("opencode db timed out".into())),
        }
    }
}
