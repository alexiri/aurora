//! Concrete harness adapters (the vendor-neutral traits live in [`crate::harness`]) and the
//! compile-time registry the supervisor instantiates them from (`docs/12-supervisor-harness.md`
//! §Harness selection and adapter contract, D-122, SEC-66).

pub mod claude_code;
pub mod codex;
pub mod goose;
pub mod opencode;
pub mod pi;
pub(crate) mod provider_error;
pub mod render;
#[cfg(test)]
mod router_config_tests;
pub mod skill_use;

use std::sync::Arc;

use crate::fake::FakeHarness;
use crate::harness::{HarnessAdapter, HarnessError};

/// (FIX-151, FIX-176) Registers a harness child for its conversation: platform-tool calls from the
/// process's descendants act for that conversation, and the returned guard ends the registration
/// when it is dropped (hold it until the process exits). Every launcher calls this right after
/// spawning, so a new harness cannot forget it.
pub fn register_harness(
    child: &tokio::process::Child,
    conversation: uuid::Uuid,
) -> Option<crate::proc_ancestry::Registration> {
    child
        .id()
        .and_then(|pid| crate::proc_ancestry::HarnessRegistry::global().register(pid, conversation))
}

/// Error code of a boot (or purge) that names a harness this build or image cannot run.
pub const UNSUPPORTED: &str = "harness_unsupported";

/// Ids of the compiled-in adapters.
pub const KNOWN: [&str; 6] = ["claude-code", "codex", "pi", "goose", "opencode", "fake"];

fn unsupported(msg: String) -> HarnessError {
    HarnessError::new(UNSUPPORTED, msg)
}

/// The adapter for harness `id`, by the boot document's `harness.id`. An id this build does not
/// know, or a runtime that is not in the image, is [`UNSUPPORTED`]: there is no fallback to
/// another harness, ever (SEC-66).
pub fn adapter_for(id: &str) -> Result<Arc<dyn HarnessAdapter>, HarnessError> {
    adapter_with(id, |p| p.exists())
}

/// [`adapter_for`] with the "is this runtime installed" probe injected (tests).
pub fn adapter_with(
    id: &str,
    exists: impl Fn(&std::path::Path) -> bool,
) -> Result<Arc<dyn HarnessAdapter>, HarnessError> {
    match id {
        "fake" => Ok(Arc::new(FakeHarness)),
        "claude-code" => {
            let l = claude_code::launcher::ProcessLauncher::default();
            if !exists(&l.program) {
                return Err(unsupported(format!(
                    "the claude-code runtime is not in this image ({})",
                    l.program.display()
                )));
            }
            Ok(Arc::new(claude_code::ClaudeCodeAdapter::with_launcher(
                Arc::new(l),
            )))
        }
        "codex" => {
            let l = codex::launcher::ProcessLauncher::default();
            if !exists(&l.program) {
                return Err(unsupported(format!(
                    "the codex runtime is not in this image ({})",
                    l.program.display()
                )));
            }
            Ok(Arc::new(codex::CodexAdapter::with_launcher(Arc::new(l))))
        }
        "pi" => {
            let l = pi::launcher::ProcessLauncher::default();
            if !exists(&l.program) {
                return Err(unsupported(format!(
                    "the pi runtime is not in this image ({})",
                    l.program.display()
                )));
            }
            Ok(Arc::new(pi::PiAdapter::with_launcher(Arc::new(l))))
        }
        "goose" => {
            let l = goose::launcher::ProcessLauncher::default();
            if !exists(&l.program) {
                return Err(unsupported(format!(
                    "the goose runtime is not in this image ({})",
                    l.program.display()
                )));
            }
            Ok(Arc::new(goose::GooseAdapter::with_launcher(Arc::new(l))))
        }
        "opencode" => {
            let l = opencode::launcher::ProcessLauncher::default();
            if !exists(&l.program) {
                return Err(unsupported(format!(
                    "the opencode runtime is not in this image ({})",
                    l.program.display()
                )));
            }
            Ok(Arc::new(opencode::OpenCodeAdapter::with_launcher(
                Arc::new(l),
            )))
        }
        other => Err(unsupported(format!(
            "harness `{other}` is not available in this build"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A harness stand-in: the child's own child reports its pid on stdout and then waits, so the
    /// pid read back is that of a *descendant* of the process the launcher started.
    fn descendant_script() -> Vec<String> {
        vec![
            "-c".into(),
            "/bin/sh -c 'echo $$; exec /bin/sleep 30'; true".into(),
        ]
    }

    async fn first_pid(rx: &mut tokio::sync::mpsc::Receiver<String>) -> u32 {
        let line = tokio::time::timeout(std::time::Duration::from_secs(20), rx.recv())
            .await
            .expect("the stand-in harness printed no pid")
            .expect("stdout closed");
        line.trim().parse().expect("a pid")
    }

    /// (FIX-176) The conformance case for the launchers: a process the harness starts is admitted
    /// for its conversation, and one outside the harness is not (`session_not_caller`). Every
    /// launcher in the registry is in this list; a new harness that forgets to register fails here.
    #[tokio::test]
    async fn every_launcher_registers_the_harness_process_for_its_conversation() {
        use std::path::PathBuf;
        let reg = crate::proc_ancestry::HarnessRegistry::global();
        let outside = std::process::id();
        let sh = PathBuf::from("/bin/sh");
        let cwd = std::env::temp_dir();
        let mut seen = Vec::new();

        macro_rules! check {
            ($name:literal, $m:ident, $spec:expr, $io:ident, $kill:expr) => {{
                let conv = uuid::Uuid::now_v7();
                let l = $m::launcher::ProcessLauncher {
                    program: sh.clone(),
                };
                let mut $io = $m::launcher::Launcher::launch(&l, ($spec)(conv))
                    .await
                    .unwrap();
                let pid = first_pid(&mut $io.lines).await;
                assert_eq!(
                    reg.conversation_of(pid),
                    Some(conv),
                    "{}: a descendant of the harness process is not admitted",
                    $name
                );
                assert_eq!(
                    reg.conversation_of(outside),
                    None,
                    "{}: a process outside the harness is admitted",
                    $name
                );
                ($kill)($io.kill);
                seen.push($name);
            }};
        }
        let kill = |k: Box<dyn FnOnce() + Send>| k();

        check!(
            "claude-code",
            claude_code,
            |c| claude_code::config::LaunchSpec {
                args: descendant_script(),
                env: vec![],
                cwd: cwd.clone(),
                conversation_id: c,
            },
            io,
            kill
        );
        check!(
            "codex",
            codex,
            |c| codex::config::LaunchSpec {
                args: descendant_script(),
                env: vec![],
                cwd: cwd.clone(),
                conversation_id: c,
                stdin: String::new(),
            },
            io,
            kill
        );
        check!(
            "pi",
            pi,
            |c| pi::config::LaunchSpec {
                args: descendant_script(),
                env: vec![],
                cwd: cwd.clone(),
                conversation_id: c,
            },
            io,
            kill
        );
        check!(
            "goose",
            goose,
            |c| goose::config::LaunchSpec {
                args: descendant_script(),
                env: vec![],
                cwd: cwd.clone(),
                conversation_id: c,
                stdin: String::new(),
            },
            io,
            kill
        );
        check!(
            "opencode",
            opencode,
            |c| opencode::config::LaunchSpec {
                args: descendant_script(),
                env: vec![],
                cwd: cwd.clone(),
                conversation_id: c,
                stdin: String::new(),
            },
            io,
            kill
        );
        assert_eq!(
            seen,
            ["claude-code", "codex", "pi", "goose", "opencode"],
            "every adapter in KNOWN (but fake) is covered"
        );
    }

    /// (FIX-176) claude-code's stdout is read with the shared bounded reader: a line over 16 MiB is
    /// replaced by the over-long marker (never buffered whole) and the stream continues.
    #[tokio::test]
    async fn claude_code_cuts_an_overlong_line_and_the_stream_continues() {
        let l = claude_code::launcher::ProcessLauncher {
            program: "/bin/sh".into(),
        };
        let spec = claude_code::config::LaunchSpec {
            args: vec![
                "-c".into(),
                "/usr/bin/head -c 17000000 /dev/zero | /usr/bin/tr '\\0' a; echo; echo after"
                    .into(),
            ],
            env: vec![],
            cwd: std::env::temp_dir(),
            conversation_id: uuid::Uuid::now_v7(),
        };
        let mut io = claude_code::launcher::Launcher::launch(&l, spec)
            .await
            .unwrap();
        async fn recv(rx: &mut tokio::sync::mpsc::Receiver<String>) -> String {
            tokio::time::timeout(std::time::Duration::from_secs(60), rx.recv())
                .await
                .expect("no line")
                .expect("closed")
        }
        assert_eq!(
            recv(&mut io.lines).await,
            claude_code::launcher::OVERLONG_LINE
        );
        assert_eq!(recv(&mut io.lines).await, "after");
        let mut m = claude_code::stream::StreamMapper::new();
        let mapped = m.map_line(claude_code::launcher::OVERLONG_LINE);
        assert!(matches!(
            mapped.terminal,
            Some(crate::harness::HarnessEvent::Error { .. })
        ));
    }

    /// (FIX-253) Stop reaches the harness's own background work: the claude-code child runs in its
    /// own process group, so a command it started in the background (a `run_in_background` shell)
    /// shares the group and dies when the session is released — no leftover pid.
    #[tokio::test]
    async fn claude_code_release_kills_the_childs_background_work() {
        fn gone(pid: u32) -> bool {
            !std::path::Path::new(&format!("/proc/{pid}")).exists()
        }
        let l = claude_code::launcher::ProcessLauncher {
            program: "/bin/sh".into(),
        };
        let spec = claude_code::config::LaunchSpec {
            // The fake harness: a background child (its own shell) that outlives the reply, then
            // the harness idles on like the CLI does between turns.
            args: vec![
                "-c".into(),
                "/bin/sleep 300 & echo $!; exec /bin/sleep 600".into(),
            ],
            env: vec![],
            cwd: std::env::temp_dir(),
            conversation_id: uuid::Uuid::now_v7(),
        };
        let mut io = claude_code::launcher::Launcher::launch(&l, spec)
            .await
            .unwrap();
        let bg: u32 = tokio::time::timeout(std::time::Duration::from_secs(20), io.lines.recv())
            .await
            .expect("the fake harness printed no background pid")
            .expect("closed")
            .trim()
            .parse()
            .expect("a pid");
        assert!(!gone(bg), "the background child is not running");
        (io.kill)();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !gone(bg) {
            assert!(
                std::time::Instant::now() < deadline,
                "background pid {bg} survived the release"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// (FIX-253) Releasing an idle child with no background work still works: the group kill finds
    /// nothing else and the launch ends cleanly.
    #[tokio::test]
    async fn claude_code_release_of_an_idle_child_with_no_background_work_still_works() {
        let l = claude_code::launcher::ProcessLauncher {
            program: "/bin/sh".into(),
        };
        let spec = claude_code::config::LaunchSpec {
            args: vec!["-c".into(), "echo ready; exec /bin/sleep 600".into()],
            env: vec![],
            cwd: std::env::temp_dir(),
            conversation_id: uuid::Uuid::now_v7(),
        };
        let mut io = claude_code::launcher::Launcher::launch(&l, spec)
            .await
            .unwrap();
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(20), io.lines.recv())
                .await
                .expect("no line")
                .expect("closed")
                .trim(),
            "ready"
        );
        (io.kill)();
        // The child is gone: its stdout closed after the kill.
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while io.lines.recv().await.is_some() {}
        })
        .await
        .expect("the child did not end after the release");
    }

    /// (FIX-253 fixes2) A descendant that ignores HUP (`nohup`, `trap "" HUP`) does not survive a
    /// release: the KILL always follows the grace, even when the leader died on the HUP — the old
    /// code skipped the KILL when the leader exited within it.
    #[tokio::test]
    async fn claude_code_release_kills_an_hup_immune_background_child_even_when_the_leader_dies() {
        fn gone(pid: u32) -> bool {
            !std::path::Path::new(&format!("/proc/{pid}")).exists()
        }
        let l = claude_code::launcher::ProcessLauncher {
            program: "/bin/sh".into(),
        };
        let spec = claude_code::config::LaunchSpec {
            // The background shell ignores HUP; the leader itself dies on it at once.
            args: vec![
                "-c".into(),
                "/bin/sh -c 'trap \"\" HUP; /bin/sleep 300' & echo $!; exec /bin/sleep 600".into(),
            ],
            env: vec![],
            cwd: std::env::temp_dir(),
            conversation_id: uuid::Uuid::now_v7(),
        };
        let mut io = claude_code::launcher::Launcher::launch(&l, spec)
            .await
            .unwrap();
        let bg: u32 = tokio::time::timeout(std::time::Duration::from_secs(20), io.lines.recv())
            .await
            .expect("the fake harness printed no background pid")
            .expect("closed")
            .trim()
            .parse()
            .expect("a pid");
        assert!(!gone(bg), "the background child is not running");
        // Let the background shell finish setting its HUP immunity before the release.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!gone(bg), "the background child is not running");
        (io.kill)();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !gone(bg) {
            assert!(
                std::time::Instant::now() < deadline,
                "the HUP-immune background pid {bg} survived the release"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// (FIX-253 fixes2) A leader that exits by itself (or is dropped) still takes its group with
    /// it: whatever it left in the group dies, instead of being orphaned.
    #[tokio::test]
    async fn claude_code_a_leader_that_exits_by_itself_still_kills_the_group() {
        fn gone(pid: u32) -> bool {
            !std::path::Path::new(&format!("/proc/{pid}")).exists()
        }
        let l = claude_code::launcher::ProcessLauncher {
            program: "/bin/sh".into(),
        };
        let spec =
            claude_code::config::LaunchSpec {
                // The background shell ignores HUP; the leader exits at once, without any release.
                args: vec!["-c".into(),
                "/bin/sh -c 'trap \"\" HUP; /bin/sleep 300' & echo $!; echo leader-done; exit 0"
                    .into()],
                env: vec![],
                cwd: std::env::temp_dir(),
                conversation_id: uuid::Uuid::now_v7(),
            };
        let mut io = claude_code::launcher::Launcher::launch(&l, spec)
            .await
            .unwrap();
        let bg: u32 = tokio::time::timeout(std::time::Duration::from_secs(20), io.lines.recv())
            .await
            .expect("the fake harness printed no background pid")
            .expect("closed")
            .trim()
            .parse()
            .expect("a pid");
        assert!(!gone(bg), "the background child is not running");
        // The leader ends by itself; it says so on its last line. No `kill` is called. (The
        // stream does not end with the leader: the background child holds the pipe.)
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            loop {
                match io.lines.recv().await {
                    Some(l) if l.trim() == "leader-done" => break,
                    Some(_) => {}
                    None => panic!("the stream ended before the leader's last line"),
                }
            }
        })
        .await
        .expect("the leader did not exit by itself");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !gone(bg) {
            assert!(
                std::time::Instant::now() < deadline,
                "the background pid {bg} was orphaned by the leader's own exit"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// (FIX-253 fixes2) A background command that detached into its own session (`setsid`) is in
    /// no group of ours, so the group kill misses it: the descendant sweep walks /proc and kills
    /// it anyway.
    #[tokio::test]
    async fn claude_code_release_kills_a_detached_setsid_background_child() {
        fn gone(pid: u32) -> bool {
            !std::path::Path::new(&format!("/proc/{pid}")).exists()
        }
        let l = claude_code::launcher::ProcessLauncher {
            program: "/bin/sh".into(),
        };
        let spec = claude_code::config::LaunchSpec {
            args: vec![
                "-c".into(),
                "setsid /bin/sleep 300 & echo $!; exec /bin/sleep 600".into(),
            ],
            env: vec![],
            cwd: std::env::temp_dir(),
            conversation_id: uuid::Uuid::now_v7(),
        };
        let mut io = claude_code::launcher::Launcher::launch(&l, spec)
            .await
            .unwrap();
        let bg: u32 = tokio::time::timeout(std::time::Duration::from_secs(20), io.lines.recv())
            .await
            .expect("the fake harness printed no background pid")
            .expect("closed")
            .trim()
            .parse()
            .expect("a pid");
        assert!(!gone(bg), "the detached background child is not running");
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        (io.kill)();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !gone(bg) {
            assert!(
                std::time::Instant::now() < deadline,
                "the detached background pid {bg} survived the release"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    #[test]
    fn known_ids_resolve_when_the_runtime_is_present() {
        for id in KNOWN {
            let a = adapter_with(id, |_| true).unwrap();
            assert_eq!(a.id(), id);
        }
    }

    #[test]
    fn unknown_id_or_missing_runtime_is_harness_unsupported_never_a_fallback() {
        for id in ["", "gemini", "CODEX", "claude_code"] {
            assert_eq!(adapter_with(id, |_| true).err().unwrap().code, UNSUPPORTED);
        }
        for id in ["claude-code", "codex", "pi", "goose", "opencode"] {
            let e = adapter_with(id, |_| false).err().unwrap();
            assert_eq!(e.code, UNSUPPORTED, "{id}");
        }
        // `fake` has no runtime to miss.
        assert!(adapter_with("fake", |_| false).is_ok());
    }
}
