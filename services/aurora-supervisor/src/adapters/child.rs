//! The child process behind the codex, goose, opencode and pi launchers: started through
//! [`crate::spawn`], stdout read line by line, stderr logged, registered for its conversation and
//! killed on request. claude-code handles a whole process tree and has its own.

use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};

use crate::harness::HarnessError;

/// The longest stdout line read (one JSONL event). A longer line is discarded without being
/// buffered and replaced by [`OVERLONG_LINE`].
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Delivered in place of a line longer than the bound; the stream mapper turns it into a failed
/// turn, never a success. (A raw NUL cannot occur in the CLI's JSON output.)
pub const OVERLONG_LINE: &str = "\0aurora:line-too-long";

/// The last stderr lines of a child (what the harness says when it refuses to start).
pub type StderrTail = Arc<Mutex<Vec<String>>>;

/// How many stderr lines are kept.
const TAIL_LINES: usize = 8;

/// Reads `\n`-terminated lines holding at most `max` bytes each in memory; an over-long line is
/// skipped to its end and reported as [`OVERLONG_LINE`]. Returns when the reader ends, errors or
/// `out` is closed.
pub async fn forward_lines<R: tokio::io::AsyncRead + Unpin>(
    reader: R,
    max: usize,
    out: mpsc::Sender<String>,
) {
    let mut r = BufReader::new(reader);
    let mut line: Vec<u8> = Vec::new();
    let mut overlong = false;
    loop {
        let Ok(chunk) = r.fill_buf().await else {
            return;
        };
        if chunk.is_empty() {
            // EOF: a final unterminated line still counts.
            if !overlong && !line.is_empty() {
                let _ = out.send(String::from_utf8_lossy(&line).into_owned()).await;
            } else if overlong {
                let _ = out.send(OVERLONG_LINE.to_owned()).await;
            }
            return;
        }
        let (take, ended) = chunk
            .iter()
            .position(|b| *b == b'\n')
            .map_or((chunk.len(), false), |i| (i, true));
        if !overlong {
            if line.len() + take > max {
                overlong = true;
                line = Vec::new(); // release what was buffered
            } else {
                line.extend_from_slice(&chunk[..take]);
            }
        }
        r.consume(take + usize::from(ended));
        if ended {
            let msg = if overlong {
                OVERLONG_LINE.to_owned()
            } else {
                String::from_utf8_lossy(&std::mem::take(&mut line)).into_owned()
            };
            overlong = false;
            if out.send(msg).await.is_err() {
                return;
            }
        }
    }
}

/// The harness command: the allow-listed environment plus the session's, piped stdio, killed when
/// dropped.
pub(crate) fn command(
    program: &Path,
    args: &[String],
    env: &[(String, String)],
    cwd: &Path,
) -> Command {
    let mut cmd = crate::spawn::tokio_command(program, env.iter().map(|(k, v)| (k, v)));
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// A started harness child.
pub(crate) struct Spawned {
    pub stdin: ChildStdin,
    /// Closed when the child's stdout ends.
    pub lines: mpsc::Receiver<String>,
    pub stderr: StderrTail,
    pub kill: Box<dyn FnOnce() + Send>,
    /// The exit status once the child ended (`None` = killed or unknown).
    pub exit: oneshot::Receiver<Option<i32>>,
}

/// Starts `cmd` (made by [`command`] for `program`) for `conversation`; every stderr line goes to
/// `log` and the last few are kept.
pub(crate) fn start(
    program: &Path,
    mut cmd: Command,
    conversation: uuid::Uuid,
    log: fn(&str),
) -> Result<Spawned, HarnessError> {
    let mut child = crate::spawn::spawn(&mut cmd).map_err(|e| {
        HarnessError::new(
            "harness_failed",
            format!("cannot start {}: {e}", program.display()),
        )
    })?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(HarnessError::new(
            "harness_failed",
            "child pipes unavailable",
        ));
    };
    let (out_tx, out_rx) = mpsc::channel::<String>(256);
    tokio::spawn(forward_lines(stdout, MAX_LINE_BYTES, out_tx));
    let tail: StderrTail = Arc::default();
    let tail2 = tail.clone();
    tokio::spawn(async move {
        let mut r = BufReader::new(stderr).lines();
        while let Ok(Some(l)) = r.next_line().await {
            log(&l);
            if let Ok(mut t) = tail2.lock() {
                t.push(l);
                if t.len() > TAIL_LINES {
                    t.remove(0);
                }
            }
        }
    });
    let (kill_tx, kill_rx) = oneshot::channel::<()>();
    let (exit_tx, exit_rx) = oneshot::channel::<Option<i32>>();
    // (FIX-151, FIX-176) Platform-tool calls from this process's descendants act for this
    // conversation; the registration ends when the process does.
    let registration = crate::adapters::register_harness(&child, conversation);
    tokio::spawn(async move {
        let _registration = registration;
        tokio::select! {
            st = child.wait() => { let _ = exit_tx.send(st.ok().and_then(|s| s.code())); }
            _ = kill_rx => { let _ = child.kill().await; let _ = exit_tx.send(None); }
        }
    });
    Ok(Spawned {
        stdin,
        lines: out_rx,
        stderr: tail,
        kill: Box::new(move || {
            let _ = kill_tx.send(());
        }),
        exit: exit_rx,
    })
}

/// Writes the turn's prompt to the child's stdin and closes it.
pub(crate) fn write_prompt(mut stdin: ChildStdin, prompt: String) {
    tokio::spawn(async move {
        let _ = stdin.write_all(prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    });
}
