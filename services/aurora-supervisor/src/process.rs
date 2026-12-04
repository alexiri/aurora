//! Process manager: background processes, watches and schedule gates
//! (`docs/12-supervisor-harness.md` §Process manager).
//!
//! Every process runs as `sh -c <command>` in its own process group (uid/gid `cfg.uid` when the
//! supervisor runs as root) with the container env plus the machine-proxy variables. stdout and
//! stderr are interleaved into a ring buffer of `PROCESS_TAIL` bytes. `process.state` frames are
//! debounced (2 s). Watches (`pattern` substring, `silence`, `exit`) are evaluated in memory and
//! fire at most once, sending `watch.fired`.
//!
//! (FIX-334) A watch is only real once the platform has recorded it: [`ProcessManager::watch_armed`]
//! sends `watch.arm` and answers after `watch.arm.result`. What matches meanwhile is held. A
//! process that exits before a pattern or silence watch matched fires that watch saying so;
//! processes ended because the sandbox is shutting down fire nothing (the platform cancels
//! their watches itself).
//!
//! Known gap: "busy" is output within the busy window (60 s); the CPU > 5 % clause is not measured.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aurora_core::limits;
use aurora_protocol::runner::{
    Code, GateOutcome, GateResult, MAX_GATE_OUTPUT, MAX_WATCH_DETAIL, ProcessState, ProcessStates,
    ProcessStatus, WatchArm, WatchArmKind, WatchFired,
};
use aurora_protocol::supervisor::{SupervisorToRunner, WatchArmResult};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{Notify, oneshot};
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

use crate::channel::ChannelSender;

/// Captured gate stdout bound (`12 §Process manager`).
pub const GATE_CAPTURE: usize = 16 * 1024;
const MAX_NAME: usize = 64;
/// (FIX-114) Exited process records kept (beyond those still waiting to be reported).
pub const MAX_EXITED_RECORDS: usize = 64;
const MAX_COMMAND: usize = 4096;
const MAX_PATTERN: usize = aurora_core::limits::WATCH_PATTERN_MAX;
const MAX_WATCHES: usize = 8;
/// Longest wait for the platform's answer to `watch.arm`: beyond the runner's own API call
/// timeout (30 s), so that the platform answers before the supervisor gives up.
const ARM_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone)]
pub struct ProcessConfig {
    pub working_dir: PathBuf,
    /// Run children as this uid/gid, only effective when the supervisor itself is root.
    pub uid: Option<u32>,
    /// Extra env (machine proxy, app env) added to the allow-listed container env.
    pub env: Vec<(String, String)>,
    pub tail: usize,
    pub debounce: Duration,
    pub tick: Duration,
    pub busy_window: Duration,
    pub max_running: usize,
    pub stop_grace: Duration,
}

impl ProcessConfig {
    pub fn new(working_dir: PathBuf) -> Self {
        let proxy = "http://127.0.0.1:3128";
        Self {
            working_dir,
            uid: Some(1000),
            env: ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"]
                .iter()
                .map(|k| ((*k).to_owned(), proxy.to_owned()))
                .collect(),
            tail: limits::PROCESS_TAIL,
            debounce: Duration::from_secs(2),
            tick: Duration::from_secs(1),
            busy_window: Duration::from_secs(60),
            max_running: 16,
            stop_grace: Duration::from_secs(3),
        }
    }
}

enum WatchKind {
    Pattern(String),
    Silence(Duration),
    Exit,
}

struct Watch {
    id: Uuid,
    kind: WatchKind,
    /// The platform has recorded it; until then a match is only held.
    confirmed: bool,
    held: Option<WatchFired>,
}

impl Watch {
    /// The watch matched: a recorded one fires and is done (`false`), one still waiting for the
    /// platform keeps the first match.
    fn matched(
        &mut self,
        fire: impl FnOnce(Uuid) -> WatchFired,
        out: &mut Vec<WatchFired>,
    ) -> bool {
        if self.confirmed {
            out.push(fire(self.id));
            return false;
        }
        if self.held.is_none() {
            self.held = Some(fire(self.id));
        }
        true
    }
}

struct Proc {
    name: String,
    command: String,
    pid: Option<i32>,
    state: ProcessStatus,
    exit_code: Option<i32>,
    ring: VecDeque<u8>,
    last_output: Instant,
    busy: bool,
    watches: Vec<Watch>,
}

#[derive(Default)]
struct Inner {
    procs: BTreeMap<String, Proc>,
    dirty: BTreeSet<String>,
}

pub struct ProcessManager {
    cfg: ProcessConfig,
    out: ChannelSender,
    inner: Mutex<Inner>,
    dirty: Notify,
    /// `watch.arm` frames waiting for the platform's answer.
    arming: Mutex<HashMap<Uuid, oneshot::Sender<WatchArmResult>>>,
    /// The sandbox is shutting down: nothing that ends from here on is a wake.
    closing: AtomicBool,
}

/// (FIX-114) Drop the oldest exited records beyond `MAX_EXITED_RECORDS`, keeping any the API has
/// not been told about yet (`dirty`). Ids are UUID v7: the map is ordered oldest first.
fn prune_exited(procs: &mut BTreeMap<String, Proc>, dirty: &BTreeSet<String>) {
    let exited: Vec<String> = procs
        .iter()
        .filter(|(id, p)| {
            p.state != ProcessStatus::Running && !dirty.contains(*id) && p.watches.is_empty()
        })
        .map(|(id, _)| id.clone())
        .collect();
    let excess = (exited.len() + 1).saturating_sub(MAX_EXITED_RECORDS);
    for id in exited.into_iter().take(excess) {
        procs.remove(&id);
    }
}

fn tail_string(ring: &VecDeque<u8>, max: usize) -> String {
    let bytes: Vec<u8> = ring.iter().copied().collect();
    let mut s = String::from_utf8_lossy(&bytes).into_owned();
    if s.len() > max {
        let mut cut = s.len() - max;
        while !s.is_char_boundary(cut) {
            cut += 1;
        }
        s.drain(..cut);
    }
    s
}

fn truncate_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// `(state, ppid)` from the text of `/proc/<pid>/stat` (the command name may contain spaces and
/// parentheses, so the fields start after the **last** `)`).
pub fn parse_proc_stat(stat: &str) -> Option<(char, i32)> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let mut f = rest.split_whitespace();
    let state = f.next()?.chars().next()?;
    let ppid = f.next()?.parse().ok()?;
    Some((state, ppid))
}

/// Zombie children of this process, from `/proc`.
fn zombie_children(me: i32) -> Vec<i32> {
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    rd.filter_map(Result::ok)
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            // Bytes, not text: the kernel cuts the name to 15 bytes, also inside a
            // character.
            std::fs::read(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|s| parse_proc_stat(&String::from_utf8_lossy(&s)))
                .is_some_and(|(state, ppid)| state == 'Z' && ppid == me)
        })
        .collect()
}

/// (FIX-114, `12` §Process model) The supervisor runs as PID 1 of the sandbox: processes whose
/// parent died (tool subprocesses of an aborted turn, `sh -c 'server &'`) are reparented to it
/// and stay zombies until someone waits for them, eating the sandbox's pid budget.
///
/// A child the supervisor spawned ([`crate::spawn::spawn`]) is its owner's to wait for,
/// whenever it does so, and is never touched here. Any other zombie child that has stayed one
/// for `interval` of real time is an orphan nobody owns, and is reaped. (Scans come with every
/// `SIGCHLD`, so two of them may be microseconds apart.) Returns a task handle.
pub fn spawn_reaper(interval: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let me = i32::try_from(std::process::id()).unwrap_or(1);
        // When each zombie was first seen.
        let mut seen: BTreeMap<i32, std::time::Instant> = BTreeMap::new();
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut chld = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::child()).ok();
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                Some(()) = async { match chld.as_mut() { Some(s) => s.recv().await, None => None } } => {}
            }
            let zombies: BTreeSet<i32> = zombie_children(me).into_iter().collect();
            seen.retain(|pid, _| zombies.contains(pid));
            let now = std::time::Instant::now();
            for pid in zombies {
                let first = *seen.entry(pid).or_insert(now);
                if now.duration_since(first) >= interval {
                    crate::spawn::reap_unowned(pid);
                }
            }
        }
    })
}

fn signal_group(pid: i32, sig: Signal) {
    if let Some(p) = Pid::from_raw(pid) {
        let _ = kill_process_group(p, sig);
    }
}

/// Builds `sh -c <command>` with the shared posture (own group, uid, container env).
fn shell(cfg: &ProcessConfig, command: &str, cwd: &Path) -> Command {
    let mut c = crate::spawn::tokio_command("sh", cfg.env.iter().map(|(k, v)| (k, v)));
    c.arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .process_group(0);
    if let Some(uid) = cfg.uid
        && rustix::process::getuid().is_root()
    {
        c.uid(uid).gid(uid);
    }
    c
}

/// Resolves `cwd` against the working dir; it must stay inside it.
fn resolve_cwd(root: &Path, cwd: Option<&str>) -> Result<PathBuf, String> {
    let Some(cwd) = cwd.filter(|c| !c.is_empty()) else {
        return Ok(root.to_path_buf());
    };
    let p = Path::new(cwd);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    };
    if joined
        .components()
        .any(|c| matches!(c, Component::ParentDir))
        || !joined.starts_with(root)
    {
        return Err("cwd must be inside the workspace".into());
    }
    Ok(joined)
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

impl ProcessManager {
    pub fn new(cfg: ProcessConfig, out: ChannelSender) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            out,
            inner: Mutex::new(Inner::default()),
            dirty: Notify::new(),
            arming: Mutex::default(),
            closing: AtomicBool::new(false),
        })
    }

    /// Starts the debounced state reporter and the silence/busy ticker. Call once, inside a runtime.
    pub fn spawn_background(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                me.dirty.notified().await;
                sleep(me.cfg.debounce).await;
                me.flush_state().await;
            }
        });
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                sleep(me.cfg.tick).await;
                me.tick().await;
            }
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn flush_state(&self) {
        let processes: Vec<ProcessState> = {
            let mut g = self.lock();
            let ids = std::mem::take(&mut g.dirty);
            ids.iter()
                .filter_map(|id| g.procs.get(id).map(|p| (id, p)))
                .map(|(id, p)| self.state_of(id, p))
                .collect()
        };
        if !processes.is_empty() {
            let _ = self
                .out
                .send(SupervisorToRunner::ProcessState(ProcessStates {
                    processes,
                }))
                .await;
        }
    }

    fn state_of(&self, id: &str, p: &Proc) -> ProcessState {
        ProcessState {
            process_id: id.to_owned(),
            state: p.state.clone(),
            name: Some(p.name.clone()),
            command: Some(truncate_bytes(&p.command, 512)),
            busy: Some(p.busy),
            exit_code: p.exit_code,
            tail: Some(tail_string(&p.ring, self.cfg.tail)),
        }
    }

    async fn send_fires(&self, fires: Vec<WatchFired>) {
        for f in fires {
            if self.closing.load(Ordering::SeqCst) {
                return;
            }
            let watch = f.watch_id.clone();
            if self
                .out
                .send(SupervisorToRunner::WatchFired(f))
                .await
                .is_err()
            {
                tracing::warn!(%watch, "channel closed; a fired watch was not sent");
            }
        }
    }

    async fn tick(&self) {
        let mut fires = Vec::new();
        {
            let mut g = self.lock();
            let Inner { procs, dirty, .. } = &mut *g;
            for (id, p) in procs.iter_mut() {
                if p.state != ProcessStatus::Running {
                    continue;
                }
                let quiet = p.last_output.elapsed();
                let busy = quiet < self.cfg.busy_window;
                if busy != p.busy {
                    p.busy = busy;
                    dirty.insert(id.clone());
                    self.dirty.notify_one();
                }
                let tail = tail_string(&p.ring, self.cfg.tail);
                let name = p.name.clone();
                p.watches.retain_mut(|w| match w.kind {
                    WatchKind::Silence(d) if quiet >= d => w.matched(
                        |id| {
                            watch_fired(
                                id,
                                &format!(
                                    "process `{name}` produced no output for {}s",
                                    d.as_secs()
                                ),
                                &tail,
                            )
                        },
                        &mut fires,
                    ),
                    _ => true,
                });
            }
        }
        self.send_fires(fires).await;
    }

    fn append(&self, id: &str, chunk: &[u8]) -> Vec<WatchFired> {
        let mut g = self.lock();
        let Inner { procs, dirty, .. } = &mut *g;
        let Some(p) = procs.get_mut(id) else {
            return Vec::new();
        };
        p.ring.extend(chunk);
        while p.ring.len() > self.cfg.tail {
            p.ring.pop_front();
        }
        p.last_output = Instant::now();
        if !p.busy {
            p.busy = true;
        }
        dirty.insert(id.to_owned());
        self.dirty.notify_one();
        let mut fires = Vec::new();
        let name = p.name.clone();
        let tail = tail_string(&p.ring, self.cfg.tail);
        let ring = &p.ring;
        p.watches.retain_mut(|w| {
            let WatchKind::Pattern(pat) = &w.kind else {
                return true;
            };
            let take = (chunk.len() + pat.len()).min(ring.len());
            let window: Vec<u8> = ring.iter().skip(ring.len() - take).copied().collect();
            if !String::from_utf8_lossy(&window).contains(pat.as_str()) {
                return true;
            }
            let what = format!("process `{name}` output matched `{pat}`");
            w.matched(|id| watch_fired(id, &what, &tail), &mut fires)
        });
        fires
    }

    async fn pump<R: AsyncRead + Unpin>(self: Arc<Self>, id: String, mut r: R) {
        let mut buf = [0u8; 4096];
        loop {
            let n = match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let fires = self.append(&id, &buf[..n]);
            self.send_fires(fires).await;
        }
    }

    /// Ids of the processes that are running now.
    pub fn running_ids(&self) -> Vec<String> {
        self.lock()
            .procs
            .iter()
            .filter(|(_, p)| p.state == ProcessStatus::Running)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Number of process records held (running plus remembered exits).
    pub fn record_count(&self) -> usize {
        self.lock().procs.len()
    }

    /// Starts a process; returns its id.
    pub fn start(
        self: &Arc<Self>,
        name: &str,
        command: &str,
        cwd: Option<&str>,
    ) -> Result<String, String> {
        if name.is_empty() || name.chars().count() > MAX_NAME {
            return Err(format!("name must be 1..={MAX_NAME} characters"));
        }
        if command.trim().is_empty() || command.len() > MAX_COMMAND || command.contains('\0') {
            return Err(format!("command must be 1..={MAX_COMMAND} bytes, no NUL"));
        }
        let cwd = resolve_cwd(&self.cfg.working_dir, cwd)?;
        // (FIX-114) The slot is reserved under the same lock as the `max_running` check, so N+1
        // concurrent starts yield at most N; exited records are capped so the table stays bounded.
        let id = {
            let mut g = self.lock();
            let running = g
                .procs
                .values()
                .filter(|p| p.state == ProcessStatus::Running)
                .count();
            if running >= self.cfg.max_running {
                return Err(format!(
                    "at most {} processes may run at once",
                    self.cfg.max_running
                ));
            }
            // (P4-PRV-2) Supervisor-assigned UUID (`03 §processes`): the API's `process.state`
            // handler parses the id as a UUID — a `p{n}` string would invalidate the report.
            let id = Uuid::now_v7().to_string();
            let Inner { procs, dirty, .. } = &mut *g;
            prune_exited(procs, dirty);
            procs.insert(
                id.clone(),
                Proc {
                    name: name.to_owned(),
                    command: command.to_owned(),
                    pid: None,
                    state: ProcessStatus::Running,
                    exit_code: None,
                    ring: VecDeque::new(),
                    last_output: Instant::now(),
                    busy: false,
                    watches: Vec::new(),
                },
            );
            id
        };
        let mut child = match crate::spawn::spawn(
            shell(&self.cfg, command, &cwd)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        ) {
            Ok(c) => c,
            Err(e) => {
                self.lock().procs.remove(&id);
                return Err(format!("could not start process: {e}"));
            }
        };
        {
            let mut g = self.lock();
            if let Some(p) = g.procs.get_mut(&id) {
                p.pid = child.id().and_then(|p| i32::try_from(p).ok());
            }
            g.dirty.insert(id.clone());
        }
        self.dirty.notify_one();
        let readers: Vec<_> = [
            child
                .stdout
                .take()
                .map(|s| tokio::spawn(self.clone().pump(id.clone(), s))),
            child
                .stderr
                .take()
                .map(|s| tokio::spawn(self.clone().pump(id.clone(), s))),
        ]
        .into_iter()
        .flatten()
        .collect();
        let me = self.clone();
        let pid = id.clone();
        tokio::spawn(async move {
            let status = child.wait().await.ok();
            for r in readers {
                let _ = timeout(Duration::from_millis(500), r).await;
            }
            me.on_exit(&pid, status.and_then(|s| s.code())).await;
        });
        Ok(id)
    }

    async fn on_exit(&self, id: &str, code: Option<i32>) {
        let mut fires = Vec::new();
        {
            let mut g = self.lock();
            let Inner { procs, dirty, .. } = &mut *g;
            if let Some(p) = procs.get_mut(id) {
                p.state = ProcessStatus::Exited;
                p.exit_code = code;
                p.pid = None;
                p.busy = false;
                let tail = tail_string(&p.ring, self.cfg.tail);
                let name = p.name.clone();
                // Every watch ends with the process: the exit watch because it asked for this,
                // the others saying that what they waited for never came.
                let unmatched = match code {
                    Some(c) => format!("process `{name}` exited with code {c}"),
                    None => format!("process `{name}` was ended by a signal"),
                };
                p.watches.retain_mut(|w| {
                    let what = if matches!(w.kind, WatchKind::Exit) {
                        format!("process `{name}` exited with code {code:?}")
                    } else {
                        format!("{unmatched} before the watch matched")
                    };
                    w.matched(|id| watch_fired(id, &what, &tail), &mut fires)
                });
                if self.closing.load(Ordering::SeqCst) {
                    p.watches.clear();
                }
                dirty.insert(id.to_owned());
            }
        }
        self.dirty.notify_one();
        self.send_fires(fires).await;
    }

    /// (FIX-114) SIGTERM to the process group of every running process (shutdown, `docs/12`
    /// §Process model); returns how many groups were signalled.
    pub fn terminate_all(&self) -> usize {
        self.closing.store(true, Ordering::SeqCst);
        let pids: Vec<i32> = self
            .lock()
            .procs
            .values()
            .filter(|p| p.state == ProcessStatus::Running)
            .filter_map(|p| p.pid)
            .collect();
        for pid in &pids {
            signal_group(*pid, Signal::TERM);
        }
        pids.len()
    }

    /// SIGTERM to the group, SIGKILL after the grace period.
    pub fn stop(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let pid = {
            let g = self.lock();
            let p = g.procs.get(id).ok_or("unknown process id")?;
            if p.state != ProcessStatus::Running {
                return Err("process is not running".into());
            }
            p.pid.ok_or("process is not running")?
        };
        signal_group(pid, Signal::TERM);
        let me = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            sleep(me.cfg.stop_grace).await;
            let alive = me
                .lock()
                .procs
                .get(&id)
                .is_some_and(|p| p.state == ProcessStatus::Running);
            if alive {
                signal_group(pid, Signal::KILL);
            }
        });
        Ok(())
    }

    /// `process_watch {id, kind, pattern?, silence_secs?}` called by `turn_id` of
    /// `conversation_id`: registers the watch, has the platform record it (`watch.arm`) and only
    /// then answers `{ watch_id }`. A refusal, or no answer within `wait` (at most
    /// [`ARM_TIMEOUT`]), removes the watch; `Err` is shown to the model.
    pub async fn watch_armed(
        &self,
        conversation_id: Uuid,
        turn_id: Uuid,
        args: &Value,
        wait: Duration,
    ) -> Result<Value, String> {
        let id = str_arg(args, "id").ok_or("id required")?;
        let kind = str_arg(args, "kind").ok_or("kind required")?;
        let pattern = str_arg(args, "pattern");
        let silence_secs = args.get("silence_secs").and_then(Value::as_u64);
        let (watch_id, process, kind) = self.register_watch(id, kind, pattern, silence_secs)?;
        let (tx, rx) = oneshot::channel();
        self.arming().insert(watch_id, tx);
        let pattern = pattern
            .filter(|_| kind == WatchArmKind::Pattern)
            .map(str::to_owned);
        let silence_secs = silence_secs.filter(|_| kind == WatchArmKind::Silence);
        let frame = SupervisorToRunner::WatchArm(WatchArm {
            watch_id,
            process,
            kind,
            pattern,
            silence_secs,
            conversation_id,
            turn_id,
        });
        let answer = if self.out.send(frame).await.is_err() {
            Err("the platform connection is closed".to_owned())
        } else {
            match timeout(wait.min(ARM_TIMEOUT), rx).await {
                Ok(Ok(r)) if r.ok => Ok(()),
                Ok(Ok(r)) => Err(r
                    .error
                    .map_or_else(|| "the platform refused it".to_owned(), |e| e.message)),
                _ => Err("the platform did not answer".to_owned()),
            }
        };
        self.arming().remove(&watch_id);
        match answer {
            Ok(()) => {
                let held = self.confirm_watch(id, watch_id);
                self.send_fires(held.into_iter().collect()).await;
                Ok(json!({ "watch_id": watch_id }))
            }
            Err(why) => {
                if let Some(p) = self.lock().procs.get_mut(id) {
                    p.watches.retain(|w| w.id != watch_id);
                }
                Err(format!(
                    "the watch could not be set: {why}. Nothing will wake you for it; set a \
one-time schedule (schedule_create with run_at) to look again later."
                ))
            }
        }
    }

    /// The runner's `watch.arm.result`.
    pub fn on_arm_result(&self, r: WatchArmResult) {
        if let Some(tx) = self.arming().remove(&r.watch_id) {
            let _ = tx.send(r);
        }
    }

    fn arming(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, oneshot::Sender<WatchArmResult>>> {
        self.arming.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The platform recorded the watch: it fires from now on. Returns what it matched while
    /// waiting, which removes it.
    fn confirm_watch(&self, process: &str, watch_id: Uuid) -> Option<WatchFired> {
        let mut g = self.lock();
        let p = g.procs.get_mut(process)?;
        let at = p.watches.iter().position(|w| w.id == watch_id)?;
        if p.watches[at].held.is_some() {
            return p.watches.remove(at).held;
        }
        p.watches[at].confirmed = true;
        None
    }

    /// Registers a watch that is not yet recorded by the platform; returns its id, the state of
    /// the watched process and the kind.
    fn register_watch(
        &self,
        id: &str,
        kind: &str,
        pattern: Option<&str>,
        silence_secs: Option<u64>,
    ) -> Result<(Uuid, ProcessState, WatchArmKind), String> {
        let wire = match kind {
            "pattern" => WatchArmKind::Pattern,
            "silence" => WatchArmKind::Silence,
            "exit" => WatchArmKind::Exit,
            _ => return Err("kind must be pattern, silence or exit".into()),
        };
        let kind = match kind {
            "pattern" => {
                let pat = pattern
                    .filter(|p| !p.is_empty())
                    .ok_or("pattern required")?;
                if pat.len() > MAX_PATTERN {
                    return Err(format!("pattern must be at most {MAX_PATTERN} bytes"));
                }
                WatchKind::Pattern(pat.to_owned())
            }
            "silence" => match silence_secs {
                Some(s @ 1..=86_400) => WatchKind::Silence(Duration::from_secs(s)),
                _ => return Err("silence_secs must be 1..=86400".into()),
            },
            _ => WatchKind::Exit,
        };
        let mut g = self.lock();
        // (P4-PRV-2) Supervisor-assigned UUID (`03 §watches`): the API parses `watch_id` as a
        // UUID when a `watch.fired` report lands — a `w{n}` string would invalidate the report.
        let wid = Uuid::now_v7();
        let p = g.procs.get_mut(id).ok_or("unknown process id")?;
        if p.state != ProcessStatus::Running {
            return Err("process is not running".into());
        }
        if p.watches.len() >= MAX_WATCHES {
            return Err(format!("at most {MAX_WATCHES} watches per process"));
        }
        if matches!(kind, WatchKind::Silence(_)) {
            p.last_output = Instant::now();
        }
        p.watches.push(Watch {
            id: wid,
            kind,
            confirmed: false,
            held: None,
        });
        let state = self.state_of(id, p);
        Ok((wid, state, wire))
    }

    pub fn status(&self, id: Option<&str>) -> Result<Value, String> {
        let g = self.lock();
        let one = |id: &String, p: &Proc| {
            json!({
                "id": id,
                "name": p.name,
                "command": truncate_bytes(&p.command, 512),
                "state": p.state.as_str(),
                "busy": p.busy,
                "exit_code": p.exit_code,
                "tail": tail_string(&p.ring, self.cfg.tail),
            })
        };
        match id {
            Some(id) => {
                let (k, p) = g.procs.get_key_value(id).ok_or("unknown process id")?;
                Ok(one(k, p))
            }
            None => Ok(
                json!({ "processes": g.procs.iter().map(|(k, p)| one(k, p)).collect::<Vec<_>>() }),
            ),
        }
    }

    /// Executes a local `process_*` tool that answers at once (`process_watch` waits for the
    /// platform: [`ProcessManager::watch_armed`]); `Err` is shown to the model.
    pub fn call(self: &Arc<Self>, tool: &str, args: &Value) -> Result<Value, String> {
        let id = || str_arg(args, "id").ok_or_else(|| "id required".to_owned());
        match tool {
            "process_start" => {
                let name = str_arg(args, "name").ok_or("name required")?;
                let command = str_arg(args, "command").ok_or("command required")?;
                let id = self.start(name, command, str_arg(args, "cwd"))?;
                Ok(json!({ "id": id, "state": "running" }))
            }
            "process_status" => self.status(str_arg(args, "id")),
            "process_stop" => {
                self.stop(id()?)?;
                Ok(json!({ "stopping": true }))
            }
            _ => Err("unknown process tool".into()),
        }
    }

    /// Descriptors of the local `process_*` tools (merged into `tools/list`; the API catalogue
    /// holds remote tools only).
    pub fn local_descriptors() -> Vec<aurora_protocol::tools::ToolDescriptor> {
        let d = |name: &str, description: &str, input_schema: Value| {
            aurora_protocol::tools::ToolDescriptor {
                name: name.to_owned(),
                description: Some(description.to_owned()),
                input_schema,
                family: Some("processes".to_owned()),
                exposure: Some(aurora_protocol::tools::Exposure::OnDemand),
            }
        };
        vec![
            d(
                "process_start",
                "Start a background process (`sh -c command`) in the workspace; returns its id.",
                json!({"type":"object","additionalProperties":false,"required":["name","command"],"properties":{
                    "name":{"type":"string","maxLength":MAX_NAME},
                    "command":{"type":"string","maxLength":MAX_COMMAND},
                    "cwd":{"type":"string","description":"Directory inside the workspace"}}}),
            ),
            d(
                "process_status",
                "Status and output tail of one background process, or of all when `id` is omitted.",
                json!({"type":"object","additionalProperties":false,"properties":{"id":{"type":"string"}}}),
            ),
            d(
                "process_stop",
                "Stop a background process (SIGTERM, then SIGKILL after a grace period).",
                json!({"type":"object","additionalProperties":false,"required":["id"],"properties":{"id":{"type":"string"}}}),
            ),
            d(
                "process_watch",
                "Wake the agent when a process prints a pattern, is silent for a while, or exits. \
The wake starts a turn for you, so you can react and report. Fires once. A pattern or silence \
watch also fires, saying it did not match, when the process exits first. An error means no watch \
was set and nothing will wake you.",
                json!({"type":"object","additionalProperties":false,"required":["id","kind"],"properties":{
                    "id":{"type":"string"},
                    "kind":{"type":"string","enum":["pattern","silence","exit"]},
                    "pattern":{"type":"string","maxLength":MAX_PATTERN},
                    "silence_secs":{"type":"integer","minimum":1}}}),
            ),
        ]
    }

    pub fn is_local_tool(name: &str) -> bool {
        matches!(
            name,
            "process_start" | "process_status" | "process_stop" | "process_watch"
        )
    }

    /// Runs a schedule gate and returns the `gate.result` body. Empty stdout or
    /// `{"wake_agent": false}` is quiet, a non-zero exit or timeout is failed, other stdout wakes.
    pub async fn run_gate(&self, turn_id: Uuid, command: &str, timeout_secs: u32) -> GateResult {
        let limit = Duration::from_secs(u64::from(timeout_secs)).min(limits::GATE_TIMEOUT);
        let done = |outcome, output: Option<String>| GateResult {
            turn_id,
            outcome,
            output: output.map(|o| truncate_bytes(&o, MAX_GATE_OUTPUT)),
        };
        let mut child = match crate::spawn::spawn(
            shell(&self.cfg, command, &self.cfg.working_dir)
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        ) {
            Ok(c) => c,
            Err(e) => {
                return done(
                    GateOutcome::Failed,
                    Some(format!("gate did not start: {e}")),
                );
            }
        };
        let pid = child.id().and_then(|p| i32::try_from(p).ok());
        let Some(mut stdout) = child.stdout.take() else {
            return done(GateOutcome::Failed, None);
        };
        let run = async {
            let mut buf = Vec::new();
            let _ = (&mut stdout)
                .take(GATE_CAPTURE as u64)
                .read_to_end(&mut buf)
                .await;
            // Past the capture bound the rest is discarded; the gate still has to finish.
            let _ = tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await;
            let status = child.wait().await;
            (buf, status)
        };
        match timeout(limit, run).await {
            Err(_) => {
                if let Some(p) = pid {
                    signal_group(p, Signal::KILL);
                }
                done(GateOutcome::Failed, Some("gate timed out".into()))
            }
            Ok((buf, Ok(st))) if st.success() => {
                let text = String::from_utf8_lossy(&buf).trim().to_owned();
                let quiet = text.is_empty()
                    || serde_json::from_str::<Value>(&text)
                        .ok()
                        .and_then(|v| v.get("wake_agent").and_then(Value::as_bool))
                        == Some(false);
                if quiet {
                    done(GateOutcome::Quiet, None)
                } else {
                    done(GateOutcome::Wake, Some(text))
                }
            }
            Ok((buf, _)) => done(
                GateOutcome::Failed,
                Some(String::from_utf8_lossy(&buf).trim().to_owned()).filter(|s| !s.is_empty()),
            ),
        }
    }
}

fn watch_fired(watch_id: Uuid, what: &str, tail: &str) -> WatchFired {
    WatchFired {
        watch_id: watch_id.to_string(),
        detail: truncate_bytes(&format!("{what}\n{tail}"), MAX_WATCH_DETAIL),
    }
}

/// Short code helper for tool errors.
pub fn code(s: &str) -> Code {
    Code::new(s).unwrap_or_else(|_| Code::new("error").unwrap_or_else(|_| unreachable_code()))
}

#[allow(clippy::panic)]
fn unreachable_code() -> Code {
    panic!("fixed code vocabulary exceeds bound")
}
