#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::common::TempDir;
use aurora_protocol::runner::{GateOutcome, HomeSync};
use aurora_protocol::supervisor::{SupervisorToRunner, WatchArmResult};
use aurora_protocol::tools::{TextContent, ToolContent, ToolResult};
use aurora_supervisor::channel::ChannelSender;
use aurora_supervisor::home::{HomeConfig, HomeProjector, PartOutcome};
use aurora_supervisor::mcp_bridge;
use aurora_supervisor::process::{ProcessConfig, ProcessManager};
use aurora_supervisor::tools::{BridgeRequest, Method, ToolHub, ToolsConfig};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::time::timeout;
use uuid::Uuid;

const T: Duration = Duration::from_secs(10);
const CONV: &str = "00000000-0000-0000-0000-0000000000c1";

type Out = mpsc::Receiver<SupervisorToRunner>;

fn catalogue(dir: &std::path::Path, names: &[&str]) {
    fs::create_dir_all(dir.join(".aurora")).unwrap();
    let v: Vec<Value> = names
        .iter()
        .map(|n| json!({"name": n, "description": format!("{n} tool"), "input_schema": {"type": "object"}}))
        .collect();
    fs::write(
        dir.join(".aurora/tools.json"),
        serde_json::to_vec(&v).unwrap(),
    )
    .unwrap();
}

async fn next_matching<F: Fn(&SupervisorToRunner) -> bool>(
    rx: &mut Out,
    f: F,
) -> SupervisorToRunner {
    loop {
        let m = timeout(T, rx.recv()).await.unwrap().unwrap();
        if f(&m) {
            return m;
        }
    }
}

fn text(r: &ToolResult) -> String {
    match &r.content.as_ref().unwrap()[0] {
        ToolContent::Text(t) => t.text.clone(),
        _ => panic!("not text"),
    }
}

fn procs(dir: &std::path::Path) -> (Arc<ProcessManager>, Out) {
    let (tx, rx) = mpsc::channel(256);
    let mut cfg = ProcessConfig::new(dir.to_path_buf());
    cfg.uid = None;
    cfg.debounce = Duration::from_millis(100);
    cfg.tick = Duration::from_millis(50);
    cfg.stop_grace = Duration::from_millis(300);
    let pm = ProcessManager::new(cfg, ChannelSender::from_mpsc(tx));
    pm.spawn_background();
    (pm, rx)
}

fn hub(dir: &std::path::Path, mut tools: ToolsConfig) -> (Arc<ToolHub>, Out) {
    // (FIX-151) The test process is the harness of CONV, so its socket clients are allowed.
    if tools.registry.is_none() {
        tools.registry = Some(crate::common::registry_with_this_process_as_harness(CONV));
    }
    let (pm, _rx0) = procs(dir);
    let (tx, rx) = mpsc::channel(256);
    let hub = ToolHub::new(
        tools,
        dir.join(".aurora/tools.json"),
        ChannelSender::from_mpsc(tx),
        pm,
    );
    (hub, rx)
}

#[tokio::test]
async fn bridge_supervisor_runner_round_trip() {
    let d = TempDir::new();
    let root = d.path().to_path_buf();
    catalogue(&root, &["memory_save"]);
    let sock = root.join("tools.sock");
    // (FIX-110) A tool call needs a running turn: the hub serves the socket with one recorded.
    let (hub, mut out_rx) = hub(&root, ToolsConfig::default());
    hub.set_turn(Uuid::parse_str(CONV).unwrap(), Some(Uuid::now_v7()));
    tokio::spawn(hub.clone().serve_owned(sock.clone()));
    timeout(T, async {
        while !sock.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();

    // The harness side: an MCP client over a duplex pipe.
    let (client, server) = tokio::io::duplex(1 << 16);
    let (sr, sw) = tokio::io::split(server);
    tokio::spawn(mcp_bridge::run(CONV.into(), sock.clone(), false, sr, sw));
    let (cr, mut cw) = tokio::io::split(client);
    let mut lines = BufReader::new(cr).lines();
    let rpc = |v: Value| {
        let mut b = v.to_string().into_bytes();
        b.push(b'\n');
        b
    };
    cw.write_all(&rpc(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}))).await.unwrap();
    cw.write_all(&rpc(
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    ))
    .await
    .unwrap();
    cw.write_all(&rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})))
        .await
        .unwrap();
    let init: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let list: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(list["id"], 2);
    assert_eq!(list["result"]["tools"][0]["name"], "memory_save");
    assert_eq!(
        list["result"]["tools"][0]["inputSchema"],
        json!({"type":"object"})
    );
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for n in [
        "process_start",
        "process_status",
        "process_stop",
        "process_watch",
    ] {
        assert!(names.contains(&n), "tools/list lacks {n}: {names:?}");
    }

    cw.write_all(&rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memory_save","arguments":{"key":"k"}}}))).await.unwrap();
    let SupervisorToRunner::ToolCall(call) = next_matching(&mut out_rx, |m| {
        matches!(m, SupervisorToRunner::ToolCall(_))
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!(call.conversation_id, Uuid::parse_str(CONV).unwrap());
    assert_eq!(call.tool, "memory_save");
    assert_eq!(call.args, json!({"key":"k"}));
    hub.on_result(ToolResult::success(
        call.call_id,
        vec![ToolContent::Text(TextContent {
            text: "saved".into(),
        })],
    ));
    let res: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(res["id"], 3);
    assert_eq!(res["result"]["content"][0]["text"], "saved");
    assert_eq!(res["result"]["isError"], false);

    // A tool outside the catalogue is explained, not relayed.
    cw.write_all(&rpc(
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"gone"}}),
    ))
    .await
    .unwrap();
    let res: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(res["result"]["isError"], true);
    assert!(
        res["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not available")
    );
}

/// (P5-GUIDE-7, C-654, SEC-119) `tools/list` is the core descriptors when the bridge is core-only
/// and everything otherwise (an older API's descriptors carry no `exposure`: everything); a call
/// by name reaches the runner in both modes with the same frame. Also records the sizes of the
/// two lists (chars / 4) for the completion report.
#[tokio::test]
async fn the_bridge_lists_core_only_or_all_and_calls_any_tool_by_name() {
    let d = TempDir::new();
    let root = d.path().to_path_buf();
    fs::create_dir_all(root.join(".aurora")).unwrap();
    let schema = json!({"type": "object", "properties": {"key": {"type": "string"}}});
    let descs = json!([
        {"name": "complete_task", "description": "Finish.", "input_schema": schema, "family": "tasks", "exposure": "core"},
        {"name": "memory_save", "description": "Save a note.", "input_schema": schema, "family": "memory", "exposure": "on_demand"},
        {"name": "memory_get", "description": "Read a note.", "input_schema": schema, "family": "memory"},
    ]);
    fs::write(
        root.join(".aurora/tools.json"),
        serde_json::to_vec(&descs).unwrap(),
    )
    .unwrap();
    let sock = root.join("tools.sock");
    let (hub, mut out_rx) = hub(&root, ToolsConfig::default());
    hub.set_turn(Uuid::parse_str(CONV).unwrap(), Some(Uuid::now_v7()));
    tokio::spawn(hub.clone().serve_owned(sock.clone()));
    timeout(T, async {
        while !sock.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();

    let mut sizes = Vec::new();
    for core_only in [true, false] {
        let (client, server) = tokio::io::duplex(1 << 16);
        let (sr, sw) = tokio::io::split(server);
        tokio::spawn(mcp_bridge::run(
            CONV.into(),
            sock.clone(),
            core_only,
            sr,
            sw,
        ));
        let (cr, mut cw) = tokio::io::split(client);
        let mut lines = BufReader::new(cr).lines();
        let rpc = |v: Value| {
            let mut b = v.to_string().into_bytes();
            b.push(b'\n');
            b
        };
        cw.write_all(&rpc(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})))
            .await
            .unwrap();
        let raw = lines.next_line().await.unwrap().unwrap();
        let list: Value = serde_json::from_str(&raw).unwrap();
        let mut names: Vec<String> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        names.sort();
        if core_only {
            // The supervisor's own `send_file` is local and core too; the registry's core tool
            // is listed, no on-demand one (not the process tools either).
            assert_eq!(
                names,
                vec!["complete_task", "send_file"],
                "core only: {names:?}"
            );
        } else {
            for n in [
                "complete_task",
                "send_file",
                "memory_save",
                "memory_get",
                "process_start",
            ] {
                assert!(names.iter().any(|x| x == n), "all lists {n}: {names:?}");
            }
        }
        sizes.push((core_only, raw.chars().count()));

        // An on-demand tool is served by name in both modes: the same frame reaches the runner.
        cw.write_all(&rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_save","arguments":{"key":"k"}}}))).await.unwrap();
        let SupervisorToRunner::ToolCall(call) = next_matching(&mut out_rx, |m| {
            matches!(m, SupervisorToRunner::ToolCall(_))
        })
        .await
        else {
            unreachable!()
        };
        assert_eq!(call.tool, "memory_save");
        assert_eq!(call.args, json!({"key": "k"}));
        assert_eq!(call.conversation_id, Uuid::parse_str(CONV).unwrap());
        hub.on_result(ToolResult::success(
            call.call_id,
            vec![ToolContent::Text(TextContent { text: "ok".into() })],
        ));
        let res: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(res["result"]["isError"], false, "core_only={core_only}");
    }
    eprintln!(
        "tools/list sizes (chars; chars/4 = tokens): {:?}",
        sizes
            .iter()
            .map(|(c, n)| (if *c { "core-only" } else { "all" }, *n, *n / 4))
            .collect::<Vec<_>>()
    );
}

/// (FIX-110, SEC-24) With no turn running in the conversation (a process left behind by an
/// earlier turn) a tool call is refused locally: no frame reaches the runner.
#[tokio::test]
async fn no_frame_is_sent_without_a_running_turn() {
    let d = TempDir::new();
    catalogue(d.path(), &["memory_get"]);
    let (hub, mut rx) = hub(d.path(), ToolsConfig::default());
    let conv = Uuid::parse_str(CONV).unwrap();
    let r = hub.call(CONV, "memory_get", json!({})).await;
    assert_eq!(r.error.unwrap().code.as_str(), "no_active_turn");
    assert!(rx.try_recv().is_err(), "nothing was sent");
    // After the turn ended the same applies.
    hub.set_turn(conv, Some(Uuid::now_v7()));
    hub.set_turn(conv, None);
    let r = hub.call(CONV, "memory_get", json!({})).await;
    assert_eq!(r.error.unwrap().code.as_str(), "no_active_turn");
    assert!(rx.try_recv().is_err(), "nothing was sent");
}

#[tokio::test]
async fn call_frame_carries_current_turn() {
    let d = TempDir::new();
    catalogue(d.path(), &["memory_get"]);
    let (hub, mut rx) = hub(d.path(), ToolsConfig::default());
    let conv = Uuid::parse_str(CONV).unwrap();
    let turn = Uuid::now_v7();
    hub.set_turn(conv, Some(turn));
    let h = hub.clone();
    let task = tokio::spawn(async move { h.call(CONV, "memory_get", json!({})).await });
    let SupervisorToRunner::ToolCall(c) = next_matching(&mut rx, |_| true).await else {
        panic!()
    };
    assert_eq!(c.turn_id, Some(turn));
    hub.on_result(ToolResult::success(c.call_id, vec![]));
    assert!(task.await.unwrap().ok);
}

#[tokio::test]
async fn breaker_opens_after_two_transport_failures_and_closes_on_success() {
    let d = TempDir::new();
    catalogue(d.path(), &["memory_get"]);
    let (hub, mut rx) = hub(
        d.path(),
        ToolsConfig {
            call_timeout: Duration::from_millis(100),
            probe_interval: Duration::from_millis(300),
            ..ToolsConfig::default()
        },
    );
    hub.set_turn(Uuid::parse_str(CONV).unwrap(), Some(Uuid::now_v7()));
    for _ in 0..2 {
        let r = hub.call(CONV, "memory_get", json!({})).await;
        assert_eq!(r.error.unwrap().code.as_str(), "tool_timeout");
        next_matching(&mut rx, |_| true).await;
    }
    // Open: immediate answer, nothing sent.
    let r = hub.call(CONV, "memory_get", json!({})).await;
    assert_eq!(r.error.unwrap().code.as_str(), "tools_unavailable");
    assert!(rx.try_recv().is_err());
    // After the probe interval one call goes through; success closes the breaker.
    tokio::time::sleep(Duration::from_millis(350)).await;
    let h = hub.clone();
    let probe = tokio::spawn(async move { h.call(CONV, "memory_get", json!({})).await });
    let SupervisorToRunner::ToolCall(c) = next_matching(&mut rx, |_| true).await else {
        panic!()
    };
    hub.on_result(ToolResult::success(c.call_id, vec![]));
    assert!(probe.await.unwrap().ok);
    let h = hub.clone();
    let again = tokio::spawn(async move { h.call(CONV, "memory_get", json!({})).await });
    let SupervisorToRunner::ToolCall(c) = next_matching(&mut rx, |_| true).await else {
        panic!()
    };
    hub.on_result(ToolResult::success(c.call_id, vec![]));
    assert!(again.await.unwrap().ok);
}

#[tokio::test]
async fn oversized_results_are_truncated_with_a_note() {
    let d = TempDir::new();
    catalogue(d.path(), &["memory_get"]);
    let (hub, mut rx) = hub(d.path(), ToolsConfig::default());
    hub.set_turn(Uuid::parse_str(CONV).unwrap(), Some(Uuid::now_v7()));
    let h = hub.clone();
    let task = tokio::spawn(async move { h.call(CONV, "memory_get", json!({})).await });
    let SupervisorToRunner::ToolCall(c) = next_matching(&mut rx, |_| true).await else {
        panic!()
    };
    let big = "é\"".repeat(100_000);
    hub.on_result(ToolResult::success(
        c.call_id,
        vec![ToolContent::Text(TextContent { text: big })],
    ));
    let r = task.await.unwrap();
    assert!(r.ok);
    assert!(serde_json::to_vec(&r).unwrap().len() <= 64 * 1024);
    assert!(text(&r).ends_with("[result truncated: exceeded 64 KiB]"));
}

#[tokio::test]
async fn socket_speaks_s09() {
    let d = TempDir::new();
    catalogue(d.path(), &["process_status"]);
    let (hub, _rx) = hub(d.path(), ToolsConfig::default());
    let sock: PathBuf = d.path().join("t.sock");
    let s2 = sock.clone();
    tokio::spawn(hub.serve_owned(s2));
    timeout(T, async {
        while !sock.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    let mut s = tokio::net::UnixStream::connect(&sock).await.unwrap();
    let req = BridgeRequest {
        id: 7,
        session: CONV.into(),
        method: Method::Call,
        tool: Some("process_status".into()),
        arguments: Some(json!({})),
    };
    let mut line = serde_json::to_vec(&req).unwrap();
    line.push(b'\n');
    s.write_all(&line).await.unwrap();
    let mut r = BufReader::new(s);
    let mut resp = String::new();
    r.read_line(&mut resp).await.unwrap();
    let v: Value = serde_json::from_str(&resp).unwrap();
    assert_eq!(v["id"], 7);
    assert_eq!(v["result"]["ok"], true);
}

/// `process_watch` with the platform saying yes; the watch id.
async fn watch(pm: &Arc<ProcessManager>, rx: &mut Out, args: Value) -> String {
    let caller = pm.clone();
    let call = tokio::spawn(async move {
        caller
            .watch_armed(Uuid::now_v7(), Uuid::now_v7(), &args, T)
            .await
    });
    let SupervisorToRunner::WatchArm(a) =
        next_matching(rx, |m| matches!(m, SupervisorToRunner::WatchArm(_))).await
    else {
        panic!()
    };
    pm.on_arm_result(WatchArmResult {
        watch_id: a.watch_id,
        ok: true,
        error: None,
    });
    let answer = call.await.unwrap().unwrap();
    answer["watch_id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn process_pattern_watch_fires_and_state_is_reported() {
    let d = TempDir::new();
    let (pm, mut rx) = procs(d.path());
    let id = pm
        .call(
            "process_start",
            &json!({"name":"srv","command":"sleep 0.4; echo READY port 80; sleep 30"}),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    watch(
        &pm,
        &mut rx,
        json!({"id": id, "kind":"pattern","pattern":"READY"}),
    )
    .await;
    let SupervisorToRunner::WatchFired(w) =
        next_matching(&mut rx, |m| matches!(m, SupervisorToRunner::WatchFired(_))).await
    else {
        panic!()
    };
    assert!(w.detail.contains("READY port 80"));
    let SupervisorToRunner::ProcessState(s) = next_matching(&mut rx, |m| {
        matches!(m, SupervisorToRunner::ProcessState(_))
    })
    .await
    else {
        panic!()
    };
    assert_eq!(s.processes[0].process_id, id);
    let st = pm.call("process_status", &json!({"id": id})).unwrap();
    assert_eq!(st["state"], "running");
    assert!(st["tail"].as_str().unwrap().contains("READY"));
    pm.call("process_stop", &json!({"id": id})).unwrap();
    next_matching(&mut rx, |m| matches!(m, SupervisorToRunner::ProcessState(s) if s.processes.iter().any(|p| p.state.as_str() == "exited"))).await;
}

#[tokio::test]
async fn process_silence_and_exit_watches_fire() {
    let d = TempDir::new();
    let (pm, mut rx) = procs(d.path());
    let a = pm
        .call(
            "process_start",
            &json!({"name":"quiet","command":"sleep 30"}),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let w = watch(
        &pm,
        &mut rx,
        json!({"id": a, "kind":"silence","silence_secs":1}),
    )
    .await;
    let SupervisorToRunner::WatchFired(f) =
        next_matching(&mut rx, |m| matches!(m, SupervisorToRunner::WatchFired(_))).await
    else {
        panic!()
    };
    assert_eq!(f.watch_id, w);
    pm.call("process_stop", &json!({"id": a})).unwrap();

    let b = pm
        .call(
            "process_start",
            &json!({"name":"short","command":"sleep 0.3; exit 3"}),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let w = watch(&pm, &mut rx, json!({"id": b, "kind":"exit"})).await;
    let SupervisorToRunner::WatchFired(f) = next_matching(
        &mut rx,
        |m| matches!(m, SupervisorToRunner::WatchFired(f) if f.watch_id == w),
    )
    .await
    else {
        panic!()
    };
    assert!(f.detail.contains("code Some(3)"));
}

#[tokio::test]
async fn process_arguments_are_enforced() {
    let d = TempDir::new();
    let (pm, _rx) = procs(d.path());
    assert!(
        pm.call(
            "process_start",
            &json!({"name":"x","command":"true","cwd":"../etc"})
        )
        .is_err()
    );
    assert!(
        pm.call("process_start", &json!({"name":"","command":"true"}))
            .is_err()
    );
    assert!(
        pm.watch_armed(
            Uuid::now_v7(),
            Uuid::now_v7(),
            &json!({"id":"p9","kind":"exit"}),
            T
        )
        .await
        .is_err()
    );
    assert!(pm.call("process_stop", &json!({"id":"p9"})).is_err());
}

/// (FIX-114, `12` §Process model) A child nobody waits for (what an orphan reparented to PID 1
/// looks like) is reaped by the supervisor's reaper instead of staying a zombie. The test process
/// is the parent here; the real thing runs as PID 1 (hosted e2e).
#[tokio::test]
async fn the_reaper_collects_zombie_children_nobody_waits_for() {
    use aurora_supervisor::process::{parse_proc_stat, spawn_reaper};
    assert_eq!(parse_proc_stat("12 (a b) c) Z 7 1 1"), Some(('Z', 7)));
    assert_eq!(parse_proc_stat("garbage"), None);
    let child = aurora_supervisor::spawn::command("true", std::iter::empty::<(&str, &str)>())
        .spawn()
        .unwrap();
    let pid = child.id();
    // Leak the handle: nobody calls wait(), so the exited child stays a zombie.
    std::mem::forget(child);
    let state = |pid: u32| {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| parse_proc_stat(&s))
            .map(|(st, _)| st)
    };
    timeout(T, async {
        while state(pid) != Some('Z') {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .expect("the child became a zombie");
    let reaper = spawn_reaper(Duration::from_millis(100));
    timeout(T, async {
        while state(pid).is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .expect("the zombie was reaped");
    reaper.abort();
}

/// (SEC-165) The kernel cuts a process's name to 15 bytes, also inside a character: such a
/// zombie's `stat` is not UTF-8, and it is reaped all the same.
#[tokio::test]
async fn the_reaper_collects_a_zombie_whose_name_is_cut_inside_a_character() {
    use aurora_supervisor::process::spawn_reaper;
    use std::os::unix::fs::PermissionsExt;
    let d = TempDir::new();
    // 14 bytes, then a two-byte character: the cut falls between its bytes.
    let script = d.path().join("aaaaaaaaaaaaaaé");
    std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let child = aurora_supervisor::spawn::command(&script, std::iter::empty::<(&str, &str)>())
        .spawn()
        .unwrap();
    let pid = child.id();
    std::mem::forget(child);
    let stat = move || std::fs::read(format!("/proc/{pid}/stat")).ok();
    let zombie = |s: &[u8]| {
        let after = &s[s.iter().rposition(|b| *b == b')').unwrap() + 1..];
        after.trim_ascii_start().starts_with(b"Z")
    };
    timeout(T, async {
        while !stat().is_some_and(|s| zombie(&s)) {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .expect("the child became a zombie");
    assert!(
        std::str::from_utf8(&stat().unwrap()).is_err(),
        "the name was not cut inside a character"
    );
    let reaper = spawn_reaper(Duration::from_millis(100));
    timeout(T, async {
        while stat().is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .expect("the zombie was reaped");
    reaper.abort();
}

/// (SEC-165) A child the supervisor spawned is its owner's to wait for, however late it does
/// so: the reaper leaves it, and its exit status arrives. (The harness leader stays unwaited
/// through a whole stop, which keeps its pid and its group its own.)
#[tokio::test]
async fn the_reaper_leaves_a_child_its_owner_has_not_waited_for_yet() {
    use aurora_supervisor::process::spawn_reaper;
    let reaper = spawn_reaper(Duration::from_millis(50));
    let mut cmd = aurora_supervisor::spawn::tokio_command("sh", std::iter::empty::<(&str, &str)>());
    cmd.args(["-c", "exit 7"]);
    let mut child = aurora_supervisor::spawn::spawn(&mut cmd).unwrap();
    // Other children end meanwhile: each SIGCHLD makes the reaper scan again.
    for _ in 0..20 {
        let mut other =
            aurora_supervisor::spawn::tokio_command("true", std::iter::empty::<(&str, &str)>());
        aurora_supervisor::spawn::spawn(&mut other)
            .unwrap()
            .wait()
            .await
            .ok();
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let status = child.wait().await.expect("the exit status was taken away");
    assert_eq!(status.code(), Some(7));
    reaper.abort();
}

/// (FIX-114) Shutdown signals the registered process groups.
#[tokio::test]
async fn terminate_all_signals_running_groups() {
    let d = TempDir::new();
    let (pm, _rx) = procs(d.path());
    let id = pm.start("sleeper", "sleep 30", None).unwrap();
    // pid is recorded right after spawn
    timeout(T, async {
        while pm.terminate_all() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .expect("a running group was signalled");
    timeout(T, async {
        while pm.running_ids().contains(&id) {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .expect("the SIGTERM ended the process");
}

/// (FIX-114) 200 quick starts keep the table bounded (exited records are capped), and N+1
/// concurrent starts yield at most `max_running` (the slot is reserved under the check's lock).
#[tokio::test]
async fn process_table_is_bounded_and_concurrent_starts_respect_max_running() {
    use aurora_supervisor::process::MAX_EXITED_RECORDS;
    let d = TempDir::new();
    let (pm, mut rx) = procs(d.path());
    // The runner side drains the reports (records not yet reported are never pruned).
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    for i in 0..200 {
        // Stay below `max_running`: this part is about exited records, not the running cap.
        while pm.running_ids().len() >= 8 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let id = pm.start(&format!("q{i}"), "true", None);
        assert!(id.is_ok(), "{id:?}");
    }
    // Pruning runs inside `start` and spares records whose exit is not reported yet, so how many
    // survive the loop depends on how far the drain got (a fixed 500 ms sleep was flaky on a
    // loaded CI runner: 88 records). Once the reports drain, the next start prunes to the cap:
    // keep starting quick processes until it does. An unbounded table never gets there and
    // fails at the deadline.
    let bounded = timeout(T, async {
        while pm.record_count() > MAX_EXITED_RECORDS + 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            while pm.running_ids().len() >= 8 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            pm.start("prune-probe", "true", None).unwrap();
        }
    })
    .await;
    assert!(bounded.is_ok(), "{} records", pm.record_count());
    // N+1 concurrent starts of long-running processes: at most max_running (16) succeed.
    let (pm, _rx) = procs(d.path());
    let mut joins = Vec::new();
    for i in 0..24 {
        let pm = pm.clone();
        joins.push(tokio::task::spawn_blocking(move || {
            pm.start(&format!("s{i}"), "sleep 30", None).is_ok()
        }));
    }
    let mut ok = 0;
    for j in joins {
        ok += usize::from(j.await.unwrap());
    }
    assert_eq!(ok, 16, "exactly max_running starts win");
    for id in pm.running_ids() {
        let _ = pm.stop(&id);
    }
}

/// (FIX-114) Above the per-connection in-flight cap a call is refused `tools_unavailable`, and an
/// over-long bridge line is refused instead of being buffered.
#[tokio::test]
async fn over_cap_calls_and_over_long_bridge_lines_are_refused() {
    use aurora_supervisor::mcp_bridge::{Line, next_line_bounded};
    // The reader refuses a line over the bound, resynchronises at the next newline and keeps
    // the line after it.
    let mut data = vec![b'x'; 5000];
    data.extend_from_slice(b"\nshort\n");
    let mut r = BufReader::new(&data[..]);
    let (mut buf, mut skipping) = (Vec::new(), false);
    let first = next_line_bounded(&mut r, &mut buf, &mut skipping, 1000)
        .await
        .unwrap();
    assert!(matches!(first, Some(Line::TooLong)));
    let second = next_line_bounded(&mut r, &mut buf, &mut skipping, 1000)
        .await
        .unwrap();
    assert!(matches!(second, Some(Line::Ok(ref s)) if s == "short"));
    assert!(
        next_line_bounded(&mut r, &mut buf, &mut skipping, 1000)
            .await
            .unwrap()
            .is_none()
    );

    // In-flight cap on the tools socket: with the cap at 1 and one call waiting for its result,
    // the second request is refused.
    let d = TempDir::new();
    catalogue(d.path(), &["memory_get"]);
    let (hub, mut rx) = hub(
        d.path(),
        ToolsConfig {
            max_inflight: 1,
            ..ToolsConfig::default()
        },
    );
    hub.set_turn(Uuid::parse_str(CONV).unwrap(), Some(Uuid::now_v7()));
    let sock: PathBuf = d.path().join("cap.sock");
    tokio::spawn(hub.clone().serve_owned(sock.clone()));
    timeout(T, async {
        while !sock.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    let mut s = tokio::net::UnixStream::connect(&sock).await.unwrap();
    let req = |id: u64| {
        let r = BridgeRequest {
            id,
            session: CONV.into(),
            method: Method::Call,
            tool: Some("memory_get".into()),
            arguments: Some(json!({})),
        };
        let mut line = serde_json::to_vec(&r).unwrap();
        line.push(b'\n');
        line
    };
    s.write_all(&req(1)).await.unwrap();
    // The first call reaches the runner and waits for its result.
    let SupervisorToRunner::ToolCall(c) = next_matching(&mut rx, |_| true).await else {
        panic!()
    };
    s.write_all(&req(2)).await.unwrap();
    let mut r = BufReader::new(s);
    let mut resp = String::new();
    r.read_line(&mut resp).await.unwrap();
    let v: Value = serde_json::from_str(&resp).unwrap();
    assert_eq!(v["id"], 2, "{v}");
    assert_eq!(v["error"]["code"], "tools_unavailable", "{v}");
    hub.on_result(ToolResult::success(c.call_id, vec![]));
}

#[tokio::test]
async fn gates_capture_output_and_time_out() {
    let d = TempDir::new();
    let (pm, _rx) = procs(d.path());
    let t = Uuid::now_v7();
    let r = pm.run_gate(t, "echo changed", 5).await;
    assert_eq!(
        (r.outcome, r.output.as_deref()),
        (GateOutcome::Wake, Some("changed"))
    );
    let r = pm.run_gate(t, "printf ''", 5).await;
    assert_eq!(r.outcome, GateOutcome::Quiet);
    let r = pm.run_gate(t, "echo '{\"wake_agent\": false}'", 5).await;
    assert_eq!(r.outcome, GateOutcome::Quiet);
    let r = pm.run_gate(t, "echo oops; exit 1", 5).await;
    assert_eq!(
        (r.outcome, r.output.as_deref()),
        (GateOutcome::Failed, Some("oops"))
    );
    let started = std::time::Instant::now();
    let r = pm.run_gate(t, "sleep 30", 1).await;
    assert_eq!(r.outcome, GateOutcome::Failed);
    assert!(started.elapsed() < Duration::from_secs(5));
    let r = pm
        .run_gate(t, "head -c 100000 /dev/zero | tr '\\0' a", 5)
        .await;
    assert_eq!(r.outcome, GateOutcome::Wake);
    assert!(r.output.unwrap().len() <= aurora_protocol::runner::MAX_GATE_OUTPUT);
}

#[test]
fn skill_exec_bit_selects_0555_or_0444() {
    let d = TempDir::new();
    let mut p = HomeProjector::new(HomeConfig {
        root: d.path().to_path_buf(),
        skills_dir: Some(".claude/skills".into()),
        instruction_files: vec!["AGENTS.md".into()],
        pg: None,
        agent_cli: false,
    });
    let part = |i: u32, kind: &str, entries: Value| -> HomeSync {
        serde_json::from_value(json!({"generation":1,"part_index":i,"part_count":5,"part":{"kind":kind,"entries":entries}})).unwrap()
    };
    let parts = [
        part(
            0,
            "skills",
            json!([
                {"path": ".claude/skills/a/SKILL.md", "content": "doc"},
                {"path": ".claude/skills/a/run.sh", "content": "#!/bin/sh\n", "exec": true},
            ]),
        ),
        part(
            1,
            "render_inputs",
            json!([{"agent": {"name": "Ada", "handle": "ada", "workspace": "Acme"}}]),
        ),
        part(2, "tools", json!([])),
        part(
            3,
            "manifest",
            json!([{"path": ".claude/skills/a/SKILL.md"}, {"path": ".claude/skills/a/run.sh"}]),
        ),
        part(4, "final", json!([])),
    ];
    let mut last = PartOutcome::Staged;
    for s in &parts {
        last = p.apply_part(s).unwrap();
    }
    assert_eq!(last, PartOutcome::ReadyToCommit(1));
    p.commit(1).unwrap();
    let mode = |f: &str| fs::metadata(d.path().join(f)).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(".claude/skills/a/SKILL.md"), 0o444);
    assert_eq!(mode(".claude/skills/a/run.sh"), 0o555);
}

// ---- FIX-151 (D-301, SEC-121): a call is tied to the harness process that made it ----

const CONV_B: &str = "00000000-0000-0000-0000-0000000000c2";

/// A hub on a fresh socket with `memory_get` in the catalogue and a running turn for both
/// conversations, whose harness registry starts empty (nobody is a harness yet).
async fn caller_rig() -> (
    TempDir,
    Arc<ToolHub>,
    Out,
    PathBuf,
    Arc<aurora_supervisor::proc_ancestry::HarnessRegistry>,
) {
    let d = TempDir::new();
    catalogue(d.path(), &["memory_get"]);
    let registry = Arc::new(aurora_supervisor::proc_ancestry::HarnessRegistry::default());
    let (hub, rx) = hub(
        d.path(),
        ToolsConfig {
            registry: Some(registry.clone()),
            ..ToolsConfig::default()
        },
    );
    for c in [CONV, CONV_B] {
        hub.set_turn(Uuid::parse_str(c).unwrap(), Some(Uuid::now_v7()));
    }
    let sock = d.path().join("caller.sock");
    tokio::spawn(hub.clone().serve_owned(sock.clone()));
    timeout(T, async {
        while !sock.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    (d, hub, rx, sock, registry)
}

/// One S-09 `call` of `memory_get` for `session` from this (test) process; the raw response.
async fn call_from_this_process(sock: &std::path::Path, session: &str, method: Method) -> Value {
    let mut s = tokio::net::UnixStream::connect(sock).await.unwrap();
    let req = BridgeRequest {
        id: 3,
        session: session.into(),
        method,
        tool: (method == Method::Call).then(|| "memory_get".into()),
        arguments: (method == Method::Call).then(|| json!({})),
    };
    let mut line = serde_json::to_vec(&req).unwrap();
    line.push(b'\n');
    s.write_all(&line).await.unwrap();
    let mut resp = String::new();
    timeout(T, BufReader::new(s).read_line(&mut resp))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&resp).unwrap()
}

fn assert_refused(v: &Value) {
    assert_eq!(v["error"]["code"], "session_not_caller", "{v}");
    // Uniform text: no conversation id, nothing about which conversations exist.
    let text = v.to_string();
    assert!(!text.contains(CONV) && !text.contains(CONV_B), "{v}");
}

/// A real harness stand-in: `sh` registered for `conversation` that runs the real MCP bridge as its
/// child (as `claude` runs it), speaking MCP on this function's pipes. Returns the text of one
/// `tools/call memory_get` as the bridge shows it.
async fn bridge_call_under(
    sock: &std::path::Path,
    session: &str,
    harness_of: Option<(
        &Arc<aurora_supervisor::proc_ancestry::HarnessRegistry>,
        &str,
    )>,
) -> (
    String,
    Option<aurora_supervisor::proc_ancestry::Registration>,
) {
    let mut cmd = aurora_supervisor::spawn::tokio_command("sh", std::iter::empty::<(&str, &str)>());
    cmd.arg("-c")
        // The bridge is a child of the shell (not exec'd), so the call has an ancestry to walk.
        .arg("\"$0\" mcp-bridge --session \"$1\" --socket \"$2\"; true")
        // nextest's runtime path first: CI shards run an extracted archive, where the
        // compile-time path (the build runner's `target/`) does not exist.
        .arg(
            std::env::var_os("NEXTEST_BIN_EXE_aurora-supervisor")
                .unwrap_or_else(|| env!("CARGO_BIN_EXE_aurora-supervisor").into()),
        )
        .arg(session)
        .arg(sock)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut sh = aurora_supervisor::spawn::spawn(&mut cmd).unwrap();
    let registration =
        harness_of.and_then(|(reg, conv)| reg.register(sh.id().unwrap(), conv.parse().unwrap()));
    let mut stdin = sh.stdin.take().unwrap();
    let mut lines = BufReader::new(sh.stdout.take().unwrap()).lines();
    for m in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_get","arguments":{}}}),
    ] {
        stdin.write_all(format!("{m}\n").as_bytes()).await.unwrap();
    }
    let reply = timeout(T, async {
        loop {
            let l = lines.next_line().await.unwrap().expect("bridge ended");
            let v: Value = serde_json::from_str(&l).unwrap();
            if v["id"] == 2 {
                return v["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_owned();
            }
        }
    })
    .await
    .unwrap();
    drop(stdin);
    let _ = timeout(T, sh.wait()).await;
    (reply, registration)
}

/// Acceptance 1 and 2 with real processes: the MCP bridge under a registered harness is served for
/// that harness's conversation, and the same bridge naming another active conversation is refused
/// without a `tool.call` frame reaching the runner.
#[tokio::test]
async fn bridge_of_the_harness_is_served_and_another_conversation_is_refused() {
    let (_d, hub, mut rx, sock, registry) = caller_rig().await;

    let answer = {
        let hub = hub.clone();
        tokio::spawn(async move {
            let SupervisorToRunner::ToolCall(c) = next_matching(&mut rx, |_| true).await else {
                panic!()
            };
            assert_eq!(c.conversation_id, Uuid::parse_str(CONV).unwrap());
            hub.on_result(ToolResult::success(
                c.call_id,
                vec![ToolContent::Text(TextContent { text: "mem".into() })],
            ));
            rx
        })
    };
    let (own, _keep) = bridge_call_under(&sock, CONV, Some((&registry, CONV))).await;
    assert_eq!(own, "mem", "the harness's own bridge is served");
    let mut rx = answer.await.unwrap();

    // The same harness's bridge, naming the *other* conversation of the agent.
    let (other, _keep) = bridge_call_under(&sock, CONV_B, Some((&registry, CONV))).await;
    assert!(other.starts_with("session_not_caller:"), "{other}");
    assert!(!other.contains(CONV) && !other.contains(CONV_B), "{other}");
    assert!(
        rx.try_recv().is_err(),
        "a refused call must not reach the runner"
    );
    assert_eq!(hub.refused_calls(), 1);
}

/// Acceptance 3: a process that descends from no harness (a web-terminal shell, a `process_start`
/// child) is refused for every conversation, with a registered harness running next to it.
#[tokio::test]
async fn a_process_outside_every_harness_is_refused_for_every_conversation() {
    let (_d, hub, mut rx, sock, registry) = caller_rig().await;
    // A harness exists (a long-lived sibling process), but the caller is not below it.
    let mut sibling = aurora_supervisor::spawn::spawn(
        aurora_supervisor::spawn::tokio_command("sleep", std::iter::empty::<(&str, &str)>())
            .arg("30")
            .kill_on_drop(true),
    )
    .unwrap();
    let _g = registry
        .register(sibling.id().unwrap(), CONV.parse().unwrap())
        .unwrap();
    for conv in [CONV, CONV_B] {
        let (text, _) = bridge_call_under(&sock, conv, None).await;
        assert!(text.starts_with("session_not_caller:"), "{conv}: {text}");
        // `list` too: the catalogue is not for strangers either.
        assert_refused(&call_from_this_process(&sock, conv, Method::List).await);
        assert_refused(&call_from_this_process(&sock, conv, Method::Call).await);
    }
    assert!(rx.try_recv().is_err(), "nothing reached the runner");
    assert_eq!(hub.refused_calls(), 6);
    let _ = sibling.kill().await;
}

/// Acceptance 4: the harness exited and its pid went to an unrelated process: the registry entry's
/// start time differs from the process now holding the pid, so the call is refused.
#[tokio::test]
async fn a_recycled_harness_pid_is_refused() {
    let (_d, _hub, mut rx, sock, registry) = caller_rig().await;
    let me = std::process::id();
    let start = aurora_supervisor::proc_ancestry::read_stat(me)
        .unwrap()
        .start_time;
    let g = registry.register_with_start(me, CONV.parse().unwrap(), start + 1);
    assert_refused(&call_from_this_process(&sock, CONV, Method::Call).await);
    drop(g);
    // Control: the same process registered with its real start time is served.
    let _g = registry.register_with_start(me, CONV.parse().unwrap(), start);
    let ok = call_from_this_process(&sock, CONV, Method::List).await;
    assert!(ok["error"].is_null(), "{ok}");
    assert!(rx.try_recv().is_err());
}

/// Acceptance 5: the harness still runs but its turn ended: the caller is the harness's, so it is
/// not `session_not_caller`; the call is refused `no_active_turn` (FIX-110), nothing is relayed.
#[tokio::test]
async fn a_call_after_the_turn_ended_is_no_active_turn() {
    let (_d, hub, mut rx, sock, registry) = caller_rig().await;
    let _g = registry
        .register(std::process::id(), CONV.parse().unwrap())
        .unwrap();
    hub.set_turn(Uuid::parse_str(CONV).unwrap(), None);
    let v = call_from_this_process(&sock, CONV, Method::Call).await;
    let text = v["result"]["error"]["code"].as_str().map(str::to_owned);
    assert_eq!(text.as_deref(), Some("no_active_turn"), "{v}");
    assert!(rx.try_recv().is_err());
    assert_eq!(hub.refused_calls(), 0);
}

// ---- P5-GUIDE-7 (D-297, SEC-119, SEC-121): `aurora-agent … aurora` over the same socket ----

fn agent_env(
    sock: &std::path::Path,
    session: Option<&str>,
) -> aurora_supervisor::agent_cli::call::Env {
    aurora_supervisor::agent_cli::call::Env {
        client: reqwest::Client::new(),
        out_dir: std::env::temp_dir().join(format!("aurora-agent-platform-{}", std::process::id())),
        protected: vec![],
        cwd: std::env::temp_dir(),
        wait_notice: Duration::from_secs(60),
        tools_socket: sock.to_path_buf(),
        session: session.map(str::to_owned),
    }
}

fn agent_call(rest: &[&str]) -> aurora_supervisor::agent_cli::Verb {
    aurora_supervisor::agent_cli::Verb::Call {
        target: "aurora".into(),
        rest: rest.iter().map(|s| (*s).to_owned()).collect(),
        account: None,
        all: false,
        max_pages: None,
        path: None,
        method: None,
        body: None,
        out: None,
        raw: false,
    }
}

fn out_text(o: &aurora_supervisor::agent_cli::call::Outcome) -> String {
    String::from_utf8_lossy(&o.out).into_owned()
}

#[tokio::test]
async fn the_aurora_target_lists_describes_searches_and_calls_over_the_tools_socket() {
    use aurora_supervisor::agent_cli::{self, Verb};
    let d = TempDir::new();
    let tools = json!([{
        "name": "memory_save", "description": "Save a note.\nSecond line.",
        "family": "memory", "exposure": "on_demand",
        "input_schema": {"type": "object", "required": ["key"], "properties": {
            "key": {"type": "string", "description": "the note key"},
            "count": {"type": "integer"}, "flag": {"type": "boolean"},
            "tags": {"type": "array"}}}
    }]);
    fs::create_dir_all(d.path().join(".aurora")).unwrap();
    fs::write(d.path().join(".aurora/tools.json"), tools.to_string()).unwrap();
    let (hub, mut rx) = hub(d.path(), ToolsConfig::default());
    hub.set_turn(Uuid::parse_str(CONV).unwrap(), Some(Uuid::now_v7()));
    let sock = d.path().join("agent.sock");
    tokio::spawn(hub.clone().serve_owned(sock.clone()));
    timeout(T, async {
        while !sock.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    let env = agent_env(&sock, Some(CONV));
    let apps = d.path().join("apps");

    let l = agent_cli::execute(
        &env,
        &apps,
        Verb::List {
            target: Some("aurora".into()),
            from: None,
        },
    )
    .await;
    assert_eq!(l.code, 0, "{}", l.err);
    assert!(
        out_text(&l).contains("memory_save [memory] — Save a note."),
        "{}",
        out_text(&l)
    );
    let desc = agent_cli::execute(
        &env,
        &apps,
        Verb::Describe {
            target: "aurora".into(),
            name: "memory_save".into(),
            path: None,
        },
    )
    .await;
    assert_eq!(desc.code, 0, "{}", desc.err);
    let t = out_text(&desc);
    assert!(t.contains("key (string, required) — the note key"), "{t}");
    assert!(t.contains("count (integer)"), "{t}");
    assert!(
        t.contains("example: aurora-agent call aurora memory_save key=<text>"),
        "{t}"
    );
    let s = agent_cli::execute(
        &env,
        &apps,
        Verb::Search {
            words: vec!["memory".into()],
            target: None,
            limit: 15,
            from: 1,
        },
    )
    .await;
    assert!(
        out_text(&s).contains("aurora memory_save [memory]"),
        "{}",
        out_text(&s)
    );

    // `name=value` is coerced by the schema's type; `name:=<json>` is taken as given.
    let run = tokio::spawn({
        let env = agent_env(&sock, Some(CONV));
        let apps = apps.clone();
        async move {
            agent_cli::execute(
                &env,
                &apps,
                agent_call(&[
                    "memory_save",
                    "key=k",
                    "count=3",
                    "flag=true",
                    "tags:=[\"a\"]",
                ]),
            )
            .await
        }
    });
    let SupervisorToRunner::ToolCall(call) =
        next_matching(&mut rx, |m| matches!(m, SupervisorToRunner::ToolCall(_))).await
    else {
        unreachable!()
    };
    assert_eq!(call.conversation_id, Uuid::parse_str(CONV).unwrap());
    assert_eq!(call.tool, "memory_save");
    assert_eq!(
        call.args,
        json!({"key":"k","count":3,"flag":true,"tags":["a"]})
    );
    hub.on_result(ToolResult::success(
        call.call_id,
        vec![ToolContent::Text(TextContent {
            text: "saved".into(),
        })],
    ));
    let o = timeout(T, run).await.unwrap().unwrap();
    assert_eq!((o.code, out_text(&o).as_str()), (0, "saved\n"), "{}", o.err);

    // A tool's own error result is exit 1 with its code and message.
    let run = tokio::spawn({
        let env = agent_env(&sock, Some(CONV));
        let apps = apps.clone();
        async move { agent_cli::execute(&env, &apps, agent_call(&["memory_save", "key=k"])).await }
    });
    let SupervisorToRunner::ToolCall(call) =
        next_matching(&mut rx, |m| matches!(m, SupervisorToRunner::ToolCall(_))).await
    else {
        unreachable!()
    };
    hub.on_result(ToolResult::failure(
        call.call_id,
        aurora_protocol::tools::ToolError {
            code: aurora_supervisor::process::code("invalid_argument"),
            message: "key is too long".into(),
        },
    ));
    let o = timeout(T, run).await.unwrap().unwrap();
    assert_eq!(o.code, 1, "{}", o.err);
    assert!(o.err.contains("key is too long"), "{}", o.err);

    // Local refusals, nothing sent: a bad coercion, and no session.
    let bad = agent_cli::execute(&env, &apps, agent_call(&["memory_save", "count=three"])).await;
    assert_eq!(bad.code, 2, "{}", bad.err);
    assert!(bad.err.contains("not an integer"), "{}", bad.err);
    let none = agent_env(&sock, None);
    let o = agent_cli::execute(&none, &apps, agent_call(&["memory_save", "key=k"])).await;
    assert_eq!(o.code, 2);
    assert!(o.err.contains("inside a conversation turn"), "{}", o.err);
    assert!(rx.try_recv().is_err(), "nothing further reached the runner");
    // The socket not being there is a transport failure: exit 4.
    let gone = agent_env(&d.path().join("absent.sock"), Some(CONV));
    let o = agent_cli::execute(&gone, &apps, agent_call(&["memory_save", "key:=\"k\""])).await;
    assert_eq!(o.code, 4, "{}", o.err);
}

// ---- FIX-330 (D-553): `name=@file` and `name:=@file` arguments ----

/// A conversation turn whose catalogue has one tool with a field of each kind.
async fn file_args_rig() -> (TempDir, Arc<ToolHub>, Out, PathBuf) {
    let d = TempDir::new();
    let tools = json!([{
        "name": "memory_save", "description": "Save a note.",
        "input_schema": {"type": "object", "properties": {
            "content": {"type": "string"}, "note": {"type": "string"},
            "count": {"type": "integer"}, "field": {"type": "object"}}}
    }]);
    fs::create_dir_all(d.path().join(".aurora")).unwrap();
    fs::write(d.path().join(".aurora/tools.json"), tools.to_string()).unwrap();
    let (hub, rx) = hub(d.path(), ToolsConfig::default());
    hub.set_turn(Uuid::parse_str(CONV).unwrap(), Some(Uuid::now_v7()));
    let sock = d.path().join("agent.sock");
    tokio::spawn(hub.clone().serve_owned(sock.clone()));
    timeout(T, async {
        while !sock.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    (d, hub, rx, sock)
}

fn file_arg(d: &TempDir, name: &str, content: &[u8], head: &str) -> String {
    let p = d.path().join(name);
    fs::write(&p, content).unwrap();
    format!("{head}=@{}", p.display())
}

/// Runs a platform call that is expected to be sent, answers it, and returns what was sent.
async fn sent_args(
    hub: &Arc<ToolHub>,
    rx: &mut Out,
    sock: &std::path::Path,
    rest: &[&str],
) -> Value {
    let env = agent_env(sock, Some(CONV));
    let verb = agent_call(rest);
    let apps = sock.with_file_name("apps");
    let run =
        tokio::spawn(async move { aurora_supervisor::agent_cli::execute(&env, &apps, verb).await });
    let SupervisorToRunner::ToolCall(call) =
        next_matching(rx, |m| matches!(m, SupervisorToRunner::ToolCall(_))).await
    else {
        unreachable!()
    };
    hub.on_result(ToolResult::success(
        call.call_id,
        vec![ToolContent::Text(TextContent {
            text: "saved".into(),
        })],
    ));
    let o = timeout(T, run).await.unwrap().unwrap();
    assert_eq!(o.code, 0, "{}", o.err);
    call.args
}

/// Runs a platform call that must be refused locally (exit 2, nothing sent) and returns why.
async fn refused(
    rx: &mut Out,
    sock: &std::path::Path,
    verb: aurora_supervisor::agent_cli::Verb,
) -> String {
    let env = agent_env(sock, Some(CONV));
    let apps = sock.with_file_name("apps");
    let o = timeout(T, aurora_supervisor::agent_cli::execute(&env, &apps, verb))
        .await
        .expect("the call was sent instead of refused");
    assert_eq!(o.code, 2, "{}", o.err);
    assert!(rx.try_recv().is_err(), "nothing reached the runner");
    o.err
}

/// TP-2: `content=@file` saves the file's text, not the six characters of the argument.
#[tokio::test]
async fn a_file_argument_sends_the_files_text() {
    let (d, hub, mut rx, sock) = file_args_rig().await;
    let content = file_arg(&d, "file.md", b"# Notes\n\n- one\n", "content");
    let args = sent_args(&hub, &mut rx, &sock, &["memory_save", &content]).await;
    assert_eq!(args, json!({"content": "# Notes\n\n- one"}));
}

#[tokio::test]
async fn a_missing_file_argument_is_an_error_and_nothing_is_sent() {
    let (d, _hub, mut rx, sock) = file_args_rig().await;
    let missing = d.path().join("missing.md").display().to_string();
    for (head, name) in [("content", "content"), ("field:", "field")] {
        let a = format!("{head}=@{missing}");
        let e = refused(&mut rx, &sock, agent_call(&["memory_save", &a])).await;
        assert_eq!(
            e,
            format!(
                "argument {name}: cannot read file \"{missing}\": No such file or directory. \
                 To send text that starts with @, write {name}=\\@… or {name}:='\"@…\"'"
            )
        );
    }
    let e = refused(&mut rx, &sock, agent_call(&["memory_save", "content=@"])).await;
    assert_eq!(
        e,
        "argument content: no file path after @. To send text that starts with @, \
         write content=\\@… or content:='\"@…\"'"
    );
}

#[tokio::test]
async fn a_leading_at_is_sent_as_text_only_when_escaped_or_quoted_json() {
    let (_d, hub, mut rx, sock) = file_args_rig().await;
    let args = sent_args(
        &hub,
        &mut rx,
        &sock,
        &[
            "memory_save",
            "content=\\@alice",
            "note:=\"@alice\"",
            "other=a@b \\@c",
            "kept=\\\\@d",
        ],
    )
    .await;
    assert_eq!(
        args,
        json!({"content": "@alice", "note": "@alice", "other": "a@b \\@c", "kept": "\\\\@d"})
    );
}

/// One trailing newline of a file is dropped for every type, like `$(cat file)`; the rest is kept.
#[tokio::test]
async fn one_trailing_newline_of_a_file_argument_is_dropped() {
    let (d, hub, mut rx, sock) = file_args_rig().await;
    let count = file_arg(&d, "n.txt", b"7\n", "count");
    let content = file_arg(&d, "two.txt", b"  a\n\n", "content");
    let note = file_arg(&d, "crlf.txt", b"b\r\n", "note");
    let args = sent_args(
        &hub,
        &mut rx,
        &sock,
        &["memory_save", &count, &content, &note],
    )
    .await;
    assert_eq!(args, json!({"count": 7, "content": "  a\n", "note": "b"}));
    // A file's text is coerced like typed text.
    let bad = file_arg(&d, "word.txt", b"seven\n", "count");
    let e = refused(&mut rx, &sock, agent_call(&["memory_save", &bad])).await;
    assert_eq!(e, "argument count: \"seven\" is not an integer");
}

#[tokio::test]
async fn a_json_file_argument_sends_the_parsed_value() {
    let (d, hub, mut rx, sock) = file_args_rig().await;
    let ok = file_arg(&d, "obj.json", b"{\"a\":[1,\"@x\"]}\n", "field:");
    let args = sent_args(&hub, &mut rx, &sock, &["memory_save", &ok]).await;
    assert_eq!(args, json!({"field": {"a": [1, "@x"]}}));
    let bad = file_arg(&d, "bad.json", b"{\"a\":", "field:");
    let e = refused(&mut rx, &sock, agent_call(&["memory_save", &bad])).await;
    assert!(
        e.starts_with("argument field:=@") && e.contains("bad.json\": not valid JSON: "),
        "{e}"
    );
}

/// FIX-370: a file that is a whole request body for the field it is passed to is refused, and the
/// bridge sees no call; a file with undeclared keys, or the text of the field, is sent.
#[tokio::test]
async fn a_file_that_is_a_whole_request_body_for_its_field_is_refused() {
    let (d, hub, mut rx, sock) = file_args_rig().await;
    let whole = file_arg(&d, "m.json", b"{\"content\": \"x\"}\n", "content");
    let e = refused(&mut rx, &sock, agent_call(&["memory_save", &whole])).await;
    assert!(
        e.starts_with("argument content: file \"")
            && e.contains(
                "m.json\" holds a whole request body ({\"content\": …}), not the value of content."
            )
            && e.contains("Send it with --body @")
            && e.ends_with("m.json, or put only the value in the file."),
        "{e}"
    );
    let json = file_arg(&d, "f.json", b"{\"field\": {\"a\": 1}}", "field:");
    let e = refused(&mut rx, &sock, agent_call(&["memory_save", &json])).await;
    assert!(e.starts_with("argument field:=@…: file \""), "{e}");
    // Every key declared by the tool: refused. A key it does not declare: the file is the text.
    let two = file_arg(
        &d,
        "two.json",
        b"{\"content\": \"x\", \"note\": \"y\"}",
        "content",
    );
    let e = refused(&mut rx, &sock, agent_call(&["memory_save", &two])).await;
    assert!(e.contains("holds a whole request body"), "{e}");
    let text = "{\"content\": \"x\", \"other\": 1}";
    let other = file_arg(&d, "other.json", text.as_bytes(), "content");
    let args = sent_args(&hub, &mut rx, &sock, &["memory_save", &other]).await;
    assert_eq!(args, json!({"content": text}));
}

#[tokio::test]
async fn a_file_argument_over_the_size_cap_or_not_utf8_is_refused() {
    const CAP: usize = 1024 * 1024;
    let (d, hub, mut rx, sock) = file_args_rig().await;
    // A large file under the cap is sent whole (the socket's frame limit also counts the envelope).
    let large = file_arg(&d, "large.txt", &vec![b'a'; CAP - 1024], "content");
    let args = sent_args(&hub, &mut rx, &sock, &["memory_save", &large]).await;
    assert_eq!(args["content"].as_str().map(str::len), Some(CAP - 1024));
    let big = file_arg(&d, "big.txt", &vec![b'a'; CAP + 1], "content");
    let e = refused(&mut rx, &sock, agent_call(&["memory_save", &big])).await;
    assert!(
        e.starts_with("argument content: file \"")
            && e.ends_with("big.txt\" is over 1 MiB; nothing was sent"),
        "{e}"
    );
    // Each file fits, the arguments together do not.
    let a = file_arg(&d, "a.txt", &vec![b'a'; CAP / 2 + 1], "content");
    let b = file_arg(&d, "b.txt", &vec![b'b'; CAP / 2], "note");
    let e = refused(&mut rx, &sock, agent_call(&["memory_save", &a, &b])).await;
    assert_eq!(
        e,
        "argument note: the arguments together are over 1 MiB; nothing was sent"
    );
    for head in ["content", "field:"] {
        let bin = file_arg(&d, "bin.dat", &[0xff, 0xfe, 0x00], head);
        let e = refused(&mut rx, &sock, agent_call(&["memory_save", &bin])).await;
        assert!(
            e.contains(
                "bin.dat\" is not UTF-8 text; use --body @file, or an operation that takes binary"
            ),
            "{e}"
        );
    }
}

#[tokio::test]
async fn a_platform_body_path_without_at_is_refused() {
    let (d, _hub, mut rx, sock) = file_args_rig().await;
    let p = d.path().join("body.json");
    fs::write(&p, "{\"content\":\"x\"}").unwrap();
    let mut verb = agent_call(&["memory_save"]);
    if let aurora_supervisor::agent_cli::Verb::Call { body, .. } = &mut verb {
        *body = Some(p.display().to_string());
    }
    let e = refused(&mut rx, &sock, verb).await;
    assert_eq!(e, "--body takes @file or - (stdin)");
}

/// SEC-121 for the CLI: the command is bound like the MCP bridge. A process that is not below the
/// conversation's harness is refused `session_not_caller` (exit 2), whichever verb it uses, and no
/// frame reaches the runner.
#[tokio::test]
async fn the_aurora_target_from_a_process_outside_the_harness_is_session_not_caller() {
    use aurora_supervisor::agent_cli::{self, Verb};
    let (d, hub, mut rx, sock, registry) = caller_rig().await;
    // A harness exists for CONV (a sibling), but this process is not below it.
    let mut sibling = aurora_supervisor::spawn::spawn(
        aurora_supervisor::spawn::tokio_command("sleep", std::iter::empty::<(&str, &str)>())
            .arg("30")
            .kill_on_drop(true),
    )
    .unwrap();
    let _g = registry
        .register(sibling.id().unwrap(), CONV.parse().unwrap())
        .unwrap();
    let env = agent_env(&sock, Some(CONV));
    let apps = d.path().join("apps");
    for v in [
        agent_call(&["memory_get"]),
        Verb::List {
            target: Some("aurora".into()),
            from: None,
        },
        Verb::Describe {
            target: "aurora".into(),
            name: "memory_get".into(),
            path: None,
        },
        Verb::Search {
            words: vec!["memory".into()],
            target: Some("aurora".into()),
            limit: 5,
            from: 1,
        },
    ] {
        let o = agent_cli::execute(&env, &apps, v).await;
        assert_eq!(o.code, 2, "{}", o.err);
        assert!(o.err.starts_with("session_not_caller:"), "{}", o.err);
        assert!(!o.err.contains(CONV), "{}", o.err);
    }
    assert!(rx.try_recv().is_err(), "nothing reached the runner");
    assert_eq!(hub.refused_calls(), 4);
    let _ = sibling.kill().await;
}
