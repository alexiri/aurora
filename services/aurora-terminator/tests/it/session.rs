//! Authenticated sessions: the leg round trip, the channel/request allow-list, notices before a
//! disconnect, revocation, idle and the heartbeat fail-closed rule.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use aurora_terminator::state::Sess;

use russh::ChannelMsg;
use russh::client::Msg;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use uuid::Uuid;

use crate::common::*;

async fn login(r: &Rig) -> Conn {
    let mut c = connect(r.ssh).await;
    let res = c
        .authenticate_openssh_cert(r.agent.to_string(), r.user_key.clone(), r.good())
        .await
        .unwrap();
    assert!(
        failure(&res).is_none(),
        "a valid certificate must authenticate"
    );
    c
}

/// The next success/failure reply of a request, skipping anything else.
async fn reply(ch: &mut russh::Channel<Msg>) -> bool {
    loop {
        match tokio::time::timeout(Duration::from_secs(10), ch.wait())
            .await
            .expect("no reply")
        {
            Some(ChannelMsg::Success) => return true,
            Some(ChannelMsg::Failure) => return false,
            Some(_) => {}
            None => panic!("the channel ended before a reply"),
        }
    }
}

/// Everything until the channel closes: (stdout, stderr, exit status, saw eof).
async fn drain(ch: &mut russh::Channel<Msg>) -> (Vec<u8>, Vec<u8>, Option<u32>) {
    let (mut o, mut e, mut st) = (Vec::new(), Vec::new(), None);
    while let Ok(Some(m)) = tokio::time::timeout(Duration::from_secs(10), ch.wait()).await {
        match m {
            ChannelMsg::Data { data } => o.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, .. } => e.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => st = Some(exit_status),
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    (o, e, st)
}

async fn wait_for<F: Fn() -> bool>(f: F, what: &str) {
    for _ in 0..300 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_exec_channel_round_trips_with_status_stderr_and_one_close_report() {
    let r = rig(RigOpts::default()).await;
    let c = login(&r).await;
    let mut ch = c.channel_open_session().await.unwrap();
    ch.set_env(true, "LANG", "C.UTF-8").await.unwrap();
    assert!(reply(&mut ch).await, "LANG is accepted");
    ch.exec(true, "echo hi").await.unwrap();
    assert!(reply(&mut ch).await, "exec accepted");
    ch.data_bytes(&b"ping"[..]).await.unwrap();
    ch.eof().await.unwrap();
    let (out, err, status) = drain(&mut ch).await;
    assert_eq!(out, b"ping", "stdin is echoed by the stub runner");
    assert_eq!(err, b"bye");
    assert_eq!(status, Some(7), "the exit status is propagated");

    let opens = r.runner.opens.lock().unwrap().clone();
    assert_eq!(opens.len(), 1);
    assert_eq!(opens[0]["kind"], "exec.open");
    assert_eq!(opens[0]["mode"], "exec");
    assert_eq!(opens[0]["command"], "echo hi");
    assert_eq!(opens[0]["env"]["LANG"], "C.UTF-8");
    assert!(opens[0].get("tty").is_none());
    assert_eq!(
        r.runner.grants.lock().unwrap().as_slice(),
        ["Bearer auz_stubgrant"]
    );
    assert_eq!(r.stub.count("channels:\"exec\""), 1);
    drop(ch);
    drop(c);
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let closes = r.stub.closes.lock().unwrap().clone();
    assert_eq!(closes.len(), 1, "exactly one close report");
    assert_eq!(closes[0].1["reason"], "client_disconnect");
    assert_eq!(closes[0].1["channels_total"], 1);
    assert_eq!(closes[0].1["channels_by_mode"]["exec"], 1);
    assert_eq!(closes[0].1["bytes_in"], 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_channels_and_requests_open_nothing_downstream() {
    let r = rig(RigOpts::default()).await;
    let c = login(&r).await;
    assert!(
        c.channel_open_direct_tcpip("10.0.0.1", 22, "127.0.0.1", 1)
            .await
            .is_err()
    );
    assert!(
        c.channel_open_direct_streamlocal("/var/run/docker.sock")
            .await
            .is_err()
    );
    assert!(c.channel_open_x11("127.0.0.1", 1).await.is_err());
    assert!(c.tcpip_forward("0.0.0.0", 8080).await.is_err());
    assert!(c.streamlocal_forward("/tmp/x").await.is_err());

    let mut ch = c.channel_open_session().await.unwrap();
    ch.request_x11(true, false, "MIT-MAGIC-COOKIE-1", "00", 0)
        .await
        .unwrap();
    assert!(!reply(&mut ch).await, "x11-req");
    ch.agent_forward(true).await.unwrap();
    assert!(!reply(&mut ch).await, "auth-agent-req");
    ch.set_env(true, "AURORA_X", "1").await.unwrap();
    assert!(!reply(&mut ch).await, "env AURORA_X");
    ch.set_env(true, "PATH", "/evil").await.unwrap();
    assert!(!reply(&mut ch).await, "env PATH");
    ch.request_subsystem(true, "netconf").await.unwrap();
    assert!(!reply(&mut ch).await, "another subsystem");
    ch.exec(true, "a\0b").await.unwrap();
    assert!(!reply(&mut ch).await, "a command with NUL");
    ch.request_pty(true, &"x".repeat(65), 80, 24, 0, 0, &[])
        .await
        .unwrap();
    assert!(!reply(&mut ch).await, "a 65-byte TERM");
    ch.request_pty(true, "xt\u{7}erm", 80, 24, 0, 0, &[])
        .await
        .unwrap();
    assert!(!reply(&mut ch).await, "a TERM with a control character");
    assert_eq!(
        r.stub.count("channels"),
        0,
        "no grant was requested for a refused request"
    );
    assert!(r.runner.opens.lock().unwrap().is_empty());

    // The shell still works on a fresh channel, with the pty the certificate permits.
    let mut sh = c.channel_open_session().await.unwrap();
    sh.request_pty(true, "xterm", 100, 30, 0, 0, &[])
        .await
        .unwrap();
    assert!(reply(&mut sh).await, "pty-req");
    sh.request_shell(true).await.unwrap();
    assert!(reply(&mut sh).await, "shell");
    let opens = r.runner.opens.lock().unwrap().clone();
    assert_eq!(opens.len(), 1);
    assert_eq!(opens[0]["mode"], "shell");
    assert_eq!(
        opens[0]["tty"],
        serde_json::json!({"term": "xterm", "cols": 100, "rows": 30})
    );
    // A second `shell` on the same channel is refused.
    sh.request_shell(true).await.unwrap();
    assert!(!reply(&mut sh).await);

    // A client with no terminal of its own (`ssh -tt host` fed by a pipe) sends 0×0: "unspecified", so the pty gets
    // 80×24 (found by the kind SSH e2e with a real OpenSSH client). Above 1000 stays refused.
    let mut z = c.channel_open_session().await.unwrap();
    z.request_pty(true, "xterm", 0, 0, 0, 0, &[]).await.unwrap();
    assert!(reply(&mut z).await, "pty-req 0x0");
    z.request_shell(true).await.unwrap();
    assert!(reply(&mut z).await, "shell");
    let opens = r.runner.opens.lock().unwrap().clone();
    assert_eq!(
        opens.last().unwrap()["tty"],
        serde_json::json!({"term": "xterm", "cols": 80, "rows": 24})
    );
    let mut big = c.channel_open_session().await.unwrap();
    big.request_pty(true, "xterm", 1001, 24, 0, 0, &[])
        .await
        .unwrap();
    assert!(!reply(&mut big).await, "pty-req above 1000 columns");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_without_permit_pty_gets_no_pty() {
    let r = rig(RigOpts::default()).await;
    let mut c = connect(r.ssh).await;
    let mut s = r.spec();
    s.permit_pty = false;
    let res = c
        .authenticate_openssh_cert(r.agent.to_string(), r.user_key.clone(), r.cert(&s))
        .await
        .unwrap();
    assert!(failure(&res).is_none());
    let mut ch = c.channel_open_session().await.unwrap();
    ch.request_pty(true, "xterm", 80, 24, 0, 0, &[])
        .await
        .unwrap();
    assert!(!reply(&mut ch).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn at_most_the_configured_channels_are_open_at_once() {
    let r = rig(RigOpts::default()).await;
    let c = login(&r).await;
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(c.channel_open_session().await.unwrap());
    }
    assert!(
        c.channel_open_session().await.is_err(),
        "the fifth channel is refused"
    );
}

/// Heartbeat failures ×3 close every session and refuse new authentications until one succeeds.
#[tokio::test(flavor = "multi_thread")]
async fn three_failed_heartbeats_close_every_session_and_refuse_new_ones() {
    let mut o = RigOpts::default();
    o.settings.heartbeat_period = Some(Duration::from_millis(80));
    o.settings.notice_wait = Duration::from_millis(200);
    let r = rig(o).await;
    let c = login(&r).await;
    let mut ch = c.channel_open_session().await.unwrap();
    ch.request_shell(true).await.unwrap();
    assert!(reply(&mut ch).await);
    *r.stub.heartbeat_fail.lock().unwrap() = true;
    let (_, err, status) = drain(&mut ch).await;
    let notice = String::from_utf8_lossy(&err).into_owned();
    assert!(notice.contains("lost contact"), "{notice}");
    assert_eq!(status, Some(255));
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
    assert_eq!(
        r.stub.closes.lock().unwrap()[0].1["reason"],
        "lease_expired"
    );
    // New authentications are refused (and never reach the API) while unhealthy.
    let before = r.stub.count("sessions");
    let mut c2 = connect(r.ssh).await;
    let res = c2
        .authenticate_openssh_cert(r.agent.to_string(), r.user_key.clone(), r.good())
        .await
        .unwrap();
    assert!(failure(&res).is_some());
    assert_eq!(r.stub.count("sessions"), before);
    // A successful heartbeat reopens the door.
    *r.stub.heartbeat_fail.lock().unwrap() = false;
    wait_for(|| r.shared.is_healthy(), "a healthy heartbeat").await;
    let mut c3 = connect(r.ssh).await;
    let res = c3
        .authenticate_openssh_cert(r.agent.to_string(), r.user_key.clone(), r.good())
        .await
        .unwrap();
    assert!(failure(&res).is_none());
}

/// A revoked session (heartbeat answer) prints its notice on stderr before the disconnect and is
/// reported closed once with the cause.
#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_session_gets_a_notice_then_a_disconnect() {
    let mut o = RigOpts::default();
    o.settings.heartbeat_period = Some(Duration::from_millis(80));
    o.settings.notice_wait = Duration::from_millis(300);
    let r = rig(o).await;
    let id = Uuid::new_v4();
    *r.stub.next.lock().unwrap() = Some(id);
    let c = login(&r).await;
    let mut ch = c.channel_open_session().await.unwrap();
    ch.request_shell(true).await.unwrap();
    assert!(reply(&mut ch).await);
    r.stub.revoke.lock().unwrap().push(id);
    let (_, err, status) = drain(&mut ch).await;
    let notice = String::from_utf8_lossy(&err).into_owned();
    assert!(
        notice.contains("revoked or the session was ended"),
        "{notice}"
    );
    assert_eq!(status, Some(255));
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
    let closes = r.stub.closes.lock().unwrap().clone();
    assert_eq!(closes.len(), 1);
    assert_eq!(closes[0].0, id);
    assert_eq!(closes[0].1["reason"], "revoked:user_disconnect");
    wait_for(|| c.is_closed(), "the disconnect").await;
}

/// The idle timeout (shortened) ends a session that carries no bytes, notice first.
#[tokio::test(flavor = "multi_thread")]
async fn an_idle_session_is_closed_with_a_notice() {
    let mut o = RigOpts::default();
    o.settings.idle = Some(Duration::from_millis(400));
    o.settings.notice_wait = Duration::from_millis(300);
    let r = rig(o).await;
    let c = login(&r).await;
    let mut ch = c.channel_open_session().await.unwrap();
    ch.request_shell(true).await.unwrap();
    assert!(reply(&mut ch).await);
    let (_, err, status) = drain(&mut ch).await;
    assert!(String::from_utf8_lossy(&err).contains("no activity"));
    assert_eq!(status, Some(255));
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
    assert_eq!(r.stub.closes.lock().unwrap()[0].1["reason"], "idle");
}

/// (FIX-199, D-434) A client that only sends `keepalive@openssh.com` is a live client: it keeps
/// a session open for several idle timeouts, and the idle timeout runs again once it stops.
#[tokio::test(flavor = "multi_thread")]
async fn keepalives_alone_keep_a_session_open_and_silence_ends_it() {
    let mut o = RigOpts::default();
    o.settings.idle = Some(Duration::from_millis(1500));
    o.settings.notice_wait = Duration::from_millis(300);
    let r = rig(o).await;
    let c = login(&r).await;
    let mut ch = c.channel_open_session().await.unwrap();
    ch.request_shell(true).await.unwrap();
    assert!(reply(&mut ch).await);
    // Three idle timeouts of keepalives and nothing else.
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_millis(4500) {
        c.send_keepalive(true).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(
            r.stub.closes.lock().unwrap().is_empty(),
            "closed after {:?} although the client sent keepalives",
            start.elapsed()
        );
    }
    // Silence: closed as idle, notice first.
    let (_, err, status) = drain(&mut ch).await;
    assert!(String::from_utf8_lossy(&err).contains("no activity"));
    assert_eq!(status, Some(255));
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
    assert_eq!(r.stub.closes.lock().unwrap()[0].1["reason"], "idle");
}

/// (FIX-199, D-434) Keepalives restart the idle clock only: the lifetime still ends them.
#[tokio::test(flavor = "multi_thread")]
async fn the_lifetime_still_ends_a_keepalive_only_session() {
    let mut o = RigOpts::default();
    o.settings.idle = Some(Duration::from_millis(1500));
    o.settings.lifetime = Some(Duration::from_millis(2500));
    o.settings.notice_wait = Duration::from_millis(300);
    let r = rig(o).await;
    let c = login(&r).await;
    let mut ch = c.channel_open_session().await.unwrap();
    ch.request_shell(true).await.unwrap();
    assert!(reply(&mut ch).await);
    let pump = async {
        loop {
            if c.send_keepalive(true).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    };
    let (_, err, status) = tokio::select! {
        out = drain(&mut ch) => out,
        () = pump => unreachable!("the keepalive pump ends only when the connection does"),
    };
    assert!(String::from_utf8_lossy(&err).contains("maximum session time"));
    assert_eq!(status, Some(255));
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
    assert_eq!(r.stub.closes.lock().unwrap()[0].1["reason"], "lifetime");
}

/// A graceful shutdown says goodbye to every session (`terminator_shutdown`).
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_says_goodbye_to_every_session() {
    let mut o = RigOpts::default();
    o.settings.notice_wait = Duration::from_millis(300);
    let r = rig(o).await;
    let c = login(&r).await;
    let mut ch = c.channel_open_session().await.unwrap();
    ch.request_shell(true).await.unwrap();
    assert!(reply(&mut ch).await);
    r.stop.send(true).unwrap();
    let (_, err, _) = drain(&mut ch).await;
    assert!(String::from_utf8_lossy(&err).contains("restarting"));
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
    assert_eq!(
        r.stub.closes.lock().unwrap()[0].1["reason"],
        "terminator_shutdown"
    );
}

/// The stop channel fires while one session is open and another has not signed in yet: both get
/// the notice and end, and the server returns.
async fn stop_with_a_session_open_and_one_signing_in(stop: impl FnOnce(watch::Sender<bool>)) {
    let mut o = RigOpts::default();
    // The late client has this long to open its channel.
    o.settings.notice_wait = Duration::from_secs(2);
    let r = rig(o).await;
    let cert = r.good();
    let c = login(&r).await;
    let mut ch = c.channel_open_session().await.unwrap();
    ch.request_shell(true).await.unwrap();
    assert!(reply(&mut ch).await);
    let mut late = connect(r.ssh).await;

    stop(r.stop);
    let (_, err, status) = drain(&mut ch).await;
    assert!(String::from_utf8_lossy(&err).contains("restarting"));
    assert_eq!(status, Some(255));

    let res = late
        .authenticate_openssh_cert(r.agent.to_string(), r.user_key.clone(), cert)
        .await
        .unwrap();
    assert!(failure(&res).is_none());
    let mut ch = late.channel_open_session().await.unwrap();
    let (_, err, status) = drain(&mut ch).await;
    let notice = String::from_utf8_lossy(&err).into_owned();
    assert!(notice.contains("restarting"), "late session: {notice:?}");
    assert_eq!(status, Some(255));

    tokio::time::timeout(Duration::from_secs(10), r.server)
        .await
        .expect("the server did not return")
        .unwrap();
    wait_for(
        || r.stub.closes.lock().unwrap().len() == 2,
        "both close reports",
    )
    .await;
    for (_, close) in r.stub.closes.lock().unwrap().iter() {
        assert_eq!(close["reason"], "terminator_shutdown");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_signal_ends_open_and_late_sessions_with_the_notice() {
    stop_with_a_session_open_and_one_signing_in(|stop| stop.send(true).unwrap()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_stop_channel_ends_open_and_late_sessions_with_the_notice() {
    stop_with_a_session_open_and_one_signing_in(drop).await;
}

/// Signs in a client whose session the API is still opening when the stop is sent.
async fn signing_in_at_the_stop(r: &Rig) -> Conn {
    *r.stub.open_delay.lock().unwrap() = Duration::from_millis(700);
    let mut c = connect(r.ssh).await;
    let (user, key, cert) = (r.agent.to_string(), r.user_key.clone(), r.good());
    let signing = tokio::spawn(async move {
        let res = c.authenticate_openssh_cert(user, key, cert).await.unwrap();
        assert!(failure(&res).is_none());
        // In a tuple: the handle is itself awaitable.
        (c,)
    });
    wait_for(|| r.stub.count("sessions") == 1, "the sign-in at the API").await;
    r.stop.send(true).unwrap();
    signing.await.unwrap().0
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_signing_in_at_the_stop_gets_the_notice_and_its_close_report() {
    let mut o = RigOpts::default();
    o.settings.notice_wait = Duration::from_secs(2);
    let r = rig(o).await;
    let c = signing_in_at_the_stop(&r).await;
    let mut ch = c.channel_open_session().await.unwrap();
    let (_, err, status) = drain(&mut ch).await;
    assert!(String::from_utf8_lossy(&err).contains("restarting"));
    assert_eq!(status, Some(255));
    tokio::time::timeout(Duration::from_secs(10), r.server)
        .await
        .expect("the server did not return")
        .unwrap();
    let closes = r.stub.closes.lock().unwrap().clone();
    assert_eq!(closes.len(), 1, "reported before the server returned");
    assert_eq!(closes[0].1["reason"], "terminator_shutdown");
}

/// A client that grants no window: a command prints on one channel, so that nothing the server
/// queues for the client gets out, while a `silent` command and a channel with nothing started
/// are open beside it.
struct Stalled {
    c: Conn,
    silent: russh::Channel<Msg>,
    spare: russh::Channel<Msg>,
    _flood: russh::Channel<Msg>,
}

async fn stalled(r: &Rig) -> Stalled {
    let mut c = connect_without_window(r.ssh).await;
    let res = c
        .authenticate_openssh_cert(r.agent.to_string(), r.user_key.clone(), r.good())
        .await
        .unwrap();
    assert!(failure(&res).is_none());
    let mut silent = c.channel_open_session().await.unwrap();
    silent.exec(true, "silent").await.unwrap();
    assert!(reply(&mut silent).await);
    let spare = c.channel_open_session().await.unwrap();
    let mut flood = c.channel_open_session().await.unwrap();
    flood.exec(true, "flood").await.unwrap();
    assert!(reply(&mut flood).await);
    // Long enough for the output to back up.
    tokio::time::sleep(Duration::from_millis(500)).await;
    silent.data_bytes(&b"before"[..]).await.unwrap();
    wait_for(
        || *r.runner.input.lock().unwrap() == b"before",
        "the input at the sandbox",
    )
    .await;
    Stalled {
        c,
        silent,
        spare,
        _flood: flood,
    }
}

/// The end is known: no input passes, the socket closes within the limit, and the close is
/// reported once with `reason`.
async fn the_stalled_session_ends(r: &Rig, s: Stalled, sess: &Sess, reason: &str) {
    wait_for(|| sess.is_over(), "the end of the session").await;
    let _ = s.silent.data_bytes(&b"after"[..]).await;
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
    wait_for(|| s.c.is_closed(), "the closed socket").await;
    assert_eq!(*r.runner.input.lock().unwrap(), b"before");
    let closes = r.stub.closes.lock().unwrap().clone();
    assert_eq!(closes.len(), 1, "{closes:?}");
    assert_eq!(closes[0].1["reason"], reason);
}

/// The one session of the rig, to see when its end is known.
fn only_session(r: &Rig) -> Arc<Sess> {
    let sessions = r.shared.sessions.lock().unwrap();
    assert_eq!(sessions.len(), 1);
    sessions.values().next().unwrap().clone()
}

fn short_end() -> RigOpts {
    let mut o = RigOpts::default();
    o.settings.notice_wait = Duration::from_secs(1);
    o
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revocation_ends_a_session_that_takes_no_output() {
    let mut o = short_end();
    o.settings.heartbeat_period = Some(Duration::from_millis(80));
    let r = rig(o).await;
    let id = Uuid::new_v4();
    *r.stub.next.lock().unwrap() = Some(id);
    let s = stalled(&r).await;
    let sess = only_session(&r);
    r.stub.revoke.lock().unwrap().push(id);
    the_stalled_session_ends(&r, s, &sess, "revoked:user_disconnect").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lifetime_ends_a_session_that_takes_no_output() {
    let mut o = short_end();
    // Long enough to set the channels up on a slow machine.
    o.settings.lifetime = Some(Duration::from_secs(5));
    let r = rig(o).await;
    let s = stalled(&r).await;
    let sess = only_session(&r);
    the_stalled_session_ends(&r, s, &sess, "lifetime").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_ends_a_session_that_takes_no_output() {
    let r = rig(short_end()).await;
    let s = stalled(&r).await;
    r.stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(10), r.server)
        .await
        .expect("the server did not return")
        .unwrap();
    assert_eq!(r.stub.closes.lock().unwrap().len(), 1, "reported first");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = s.silent.data_bytes(&b"after"[..]).await;
    wait_for(|| s.c.is_closed(), "the closed socket").await;
    assert_eq!(*r.runner.input.lock().unwrap(), b"before");
    assert_eq!(
        r.stub.closes.lock().unwrap()[0].1["reason"],
        "terminator_shutdown"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_after_the_stop_is_not_started() {
    let mut o = RigOpts::default();
    o.settings.notice_wait = Duration::from_secs(1);
    let r = rig(o).await;
    let mut s = stalled(&r).await;
    r.stop.send(true).unwrap();
    s.spare.exec(true, "echo hi").await.unwrap();
    assert!(!reply(&mut s.spare).await, "refused");
    assert_eq!(r.stub.count("channels"), 2, "no grant was asked for");
    assert_eq!(r.runner.opens.lock().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_does_not_read_does_not_keep_the_session() {
    let mut o = short_end();
    o.settings.heartbeat_period = Some(Duration::from_millis(80));
    let r = rig(o).await;
    let id = Uuid::new_v4();
    *r.stub.next.lock().unwrap() = Some(id);
    let c = login(&r).await;
    let mut ch = c.channel_open_session().await.unwrap();
    ch.exec(true, "deaf").await.unwrap();
    assert!(reply(&mut ch).await);
    let writing = tokio::spawn(async move { ch.data_bytes(vec![b'y'; 64 << 20]).await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!writing.is_finished(), "the input is blocked");
    r.stub.revoke.lock().unwrap().push(id);
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
    wait_for(|| c.is_closed(), "the closed socket").await;
    wait_for(
        || r.runner.closed.load(Ordering::SeqCst) == 1,
        "the closed leg",
    )
    .await;
    let closes = r.stub.closes.lock().unwrap().clone();
    assert_eq!(closes.len(), 1, "{closes:?}");
    assert_eq!(closes[0].1["reason"], "revoked:user_disconnect");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_waiting_for_the_sandbox_is_not_started_after_the_end() {
    let mut o = short_end();
    o.settings.heartbeat_period = Some(Duration::from_millis(80));
    let r = rig(o).await;
    let id = Uuid::new_v4();
    *r.stub.next.lock().unwrap() = Some(id);
    r.stub.hold_grants.send_replace(true);
    let c = login(&r).await;
    let ch = c.channel_open_session().await.unwrap();
    ch.exec(true, "echo hi").await.unwrap();
    wait_for(|| r.stub.count("channels") == 1, "the grant request").await;
    r.stub.revoke.lock().unwrap().push(id);
    wait_for(
        || r.stub.abandoned.load(Ordering::SeqCst) == 1,
        "the command to give up",
    )
    .await;
    r.stub.hold_grants.send_replace(false);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(r.runner.opens.lock().unwrap().is_empty(), "no leg");
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_one_after_another_each_get_a_channel() {
    let mut o = RigOpts::default();
    o.settings.notice_wait = Duration::from_secs(10);
    let r = rig(o).await;
    let c = login(&r).await;
    for n in 0..6 {
        let mut ch = c
            .channel_open_session()
            .await
            .unwrap_or_else(|e| panic!("command {n}: {e}"));
        ch.exec(true, "x").await.unwrap();
        assert!(reply(&mut ch).await, "command {n}");
        ch.eof().await.unwrap();
        let (_, _, status) = drain(&mut ch).await;
        assert_eq!(status, Some(7), "command {n}");
    }
    // The goodbye has no channel to wait for.
    r.stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(3), r.server)
        .await
        .expect("the server waited for channels that are gone")
        .unwrap();
}

/// A signed-in client with a shell, whose socket stays open whatever the server says.
async fn holding_on(r: &Rig) -> (Conn, russh::Channel<Msg>) {
    let mut c = connect(never_closes(r.ssh).await).await;
    let res = c
        .authenticate_openssh_cert(r.agent.to_string(), r.user_key.clone(), r.good())
        .await
        .unwrap();
    assert!(failure(&res).is_none());
    let mut ch = c.channel_open_session().await.unwrap();
    ch.request_shell(true).await.unwrap();
    assert!(reply(&mut ch).await);
    (c, ch)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_ignores_the_disconnect_does_not_keep_its_session() {
    let mut o = RigOpts::default();
    o.settings.idle = Some(Duration::from_millis(400));
    o.settings.notice_wait = Duration::from_millis(500);
    let r = rig(o).await;
    let (_c, mut ch) = holding_on(&r).await;
    let (_, err, _) = drain(&mut ch).await;
    assert!(String::from_utf8_lossy(&err).contains("no activity"));
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_connection_after_the_stop_is_refused() {
    let mut o = RigOpts::default();
    // The client holding on keeps the shutdown under way for seconds.
    o.settings.notice_wait = Duration::from_secs(2);
    let r = rig(o).await;
    let _held = holding_on(&r).await;
    r.stop.send(true).unwrap();
    let mut refused = false;
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(r.ssh).await.is_err() {
            refused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(refused);
    assert!(!r.server.is_finished(), "the shutdown is still under way");
    tokio::time::timeout(Duration::from_secs(10), r.server)
        .await
        .expect("the server did not return")
        .unwrap();
    assert_eq!(r.stub.closes.lock().unwrap().len(), 1);
}

/// The process exits when the server returns, so the close report must be with the API by then.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_returns_only_after_the_close_report() {
    let r = rig(RigOpts::default()).await;
    let _c = login(&r).await;
    *r.stub.close_delay.lock().unwrap() = Duration::from_millis(700);
    r.stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(10), r.server)
        .await
        .expect("the server did not return")
        .unwrap();
    assert_eq!(r.stub.closes.lock().unwrap().len(), 1);
}

/// The API answers a sign-in only after the connection was cut off.
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_answered_after_the_cut_leaves_no_session() {
    let mut o = RigOpts::default();
    o.settings.auth_timeout = Duration::from_secs(3);
    let limit = o.settings.end_limit();
    let r = rig(o).await;
    r.stub.hold_opens.send_replace(true);
    let mut c = connect(r.ssh).await;
    let (agent, key, cert) = (r.agent.to_string(), r.user_key.clone(), r.good());
    tokio::spawn(async move {
        let _ = c.authenticate_openssh_cert(agent, key, cert).await;
    });
    wait_for(|| r.stub.count("sessions") == 1, "the sign-in at the API").await;
    // Past the sign-in timeout and the time the end may take.
    tokio::time::sleep(Duration::from_secs(3) + limit + Duration::from_secs(1)).await;
    r.stub.hold_opens.send_replace(false);
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(r.stub.closes.lock().unwrap().len(), 1);
    assert!(r.shared.sessions.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_leaves_while_its_input_waits_ends_its_leg() {
    let r = rig(short_end()).await;
    let (addr, cut) = cuttable(r.ssh).await;
    let mut c = connect(addr).await;
    let res = c
        .authenticate_openssh_cert(r.agent.to_string(), r.user_key.clone(), r.good())
        .await
        .unwrap();
    assert!(failure(&res).is_none());
    let mut ch = c.channel_open_session().await.unwrap();
    ch.exec(true, "deaf").await.unwrap();
    assert!(reply(&mut ch).await);
    let writing = tokio::spawn(async move { ch.data_bytes(vec![b'y'; 64 << 20]).await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!writing.is_finished(), "the input is blocked");
    cut.send(()).unwrap();
    wait_for(
        || r.runner.closed.load(Ordering::SeqCst) == 1,
        "the closed leg",
    )
    .await;
    wait_for(
        || !r.stub.closes.lock().unwrap().is_empty(),
        "the close report",
    )
    .await;
    assert_eq!(
        r.stub.closes.lock().unwrap()[0].1["reason"],
        "client_disconnect"
    );
}

/// Four commands wait for their sandbox, are closed by the client and replaced by four more.
#[tokio::test(flavor = "multi_thread")]
async fn a_channel_the_client_closes_stops_waiting_for_the_sandbox() {
    let r = rig(RigOpts::default()).await;
    r.stub.hold_grants.send_replace(true);
    let c = login(&r).await;
    for round in 1..=2 {
        let mut opened = Vec::new();
        for n in 0..4 {
            let ch = c
                .channel_open_session()
                .await
                .unwrap_or_else(|e| panic!("round {round}, command {n}: {e}"));
            ch.exec(true, "silent").await.unwrap();
            opened.push(ch);
        }
        wait_for(
            || r.stub.count("channels") == 4 * round,
            "the grant requests",
        )
        .await;
        if round == 1 {
            for ch in &opened {
                ch.close().await.unwrap();
            }
            wait_for(
                || r.stub.abandoned.load(Ordering::SeqCst) == 4,
                "the closed channels to give up",
            )
            .await;
        } else {
            r.stub.hold_grants.send_replace(false);
            wait_for(|| r.runner.opens.lock().unwrap().len() >= 4, "the legs").await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(r.runner.opens.lock().unwrap().len(), 4);
        }
    }
}

/// A refusal that cannot be delivered does not keep the other channels taking input.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_the_api_has_closed_takes_no_more_input_at_once() {
    let mut o = RigOpts::default();
    o.settings.notice_wait = Duration::from_secs(3);
    let r = rig(o).await;
    let s = stalled(&r).await;
    let sess = only_session(&r);
    *r.stub.grant_closed.lock().unwrap() = true;
    s.spare.exec(true, "echo hi").await.unwrap();
    wait_for(|| r.stub.count("channels") == 3, "the grant request").await;
    // Sooner than the refusal's own limit (`notice_wait`).
    tokio::time::timeout(Duration::from_secs(2), async {
        while !sess.is_over() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the session is to end");
    the_stalled_session_ends(&r, s, &sess, "session_closed").await;
}

/// A signed-in client's command on a new channel, its reply not awaited.
async fn command(c: &Conn, name: &str) -> russh::Channel<Msg> {
    let ch = c.channel_open_session().await.unwrap();
    ch.exec(true, name).await.unwrap();
    ch
}

#[tokio::test(flavor = "multi_thread")]
async fn input_queued_before_a_close_arrives_whole() {
    let r = rig(RigOpts::default()).await;
    r.stub.hold_grants.send_replace(true);
    let c = login(&r).await;
    let ch = command(&c, "silent").await;
    let input = vec![b'i'; 100 * 1024];
    ch.data_bytes(input.clone()).await.unwrap();
    ch.eof().await.unwrap();
    ch.close().await.unwrap();
    wait_for(|| r.stub.count("channels") == 1, "the grant request").await;
    // The sandbox takes a while to wake, within the time queued input has.
    tokio::time::sleep(Duration::from_millis(600)).await;
    r.stub.hold_grants.send_replace(false);
    wait_for(
        || r.runner.input.lock().unwrap().len() == input.len(),
        "the whole input at the sandbox",
    )
    .await;
}

/// A closed channel whose input is still on its way keeps its place, and delays nobody.
#[tokio::test(flavor = "multi_thread")]
async fn closing_one_channel_does_not_delay_another() {
    let r = rig(RigOpts::default()).await;
    let c = login(&r).await;
    let mut other = command(&c, "x").await;
    assert!(reply(&mut other).await);
    r.stub.hold_grants.send_replace(true);
    let closed = command(&c, "silent").await;
    closed.data_bytes(&b"queued"[..]).await.unwrap();
    // Four places: the other channel, the one to be closed, and two more.
    let _third = c.channel_open_session().await.unwrap();
    let _fourth = c.channel_open_session().await.unwrap();
    closed.close().await.unwrap();
    other.data_bytes(&b"ping"[..]).await.unwrap();
    let echo = tokio::time::timeout(Duration::from_secs(1), other.wait()).await;
    assert!(
        matches!(echo, Ok(Some(ChannelMsg::Data { ref data })) if &data[..] == b"ping"),
        "{echo:?}"
    );
    assert!(
        c.channel_open_session().await.is_err(),
        "the closed channel still has its place"
    );
    wait_for(
        || r.stub.abandoned.load(Ordering::SeqCst) == 1,
        "the end of the closed channel",
    )
    .await;
    let sess = only_session(&r);
    wait_for(
        || sess.stats.channels_open.load(Ordering::Relaxed) == 3,
        "its place",
    )
    .await;
    c.channel_open_session().await.unwrap();
}

/// Far more than the bound, sent without signing in while the server reads and discards it.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_has_not_signed_in_is_read_only_so_far() {
    let mut o = RigOpts::default();
    o.settings.auth_timeout = Duration::from_secs(15);
    let r = rig(o).await;
    let mut tcp = raw_tcp(r.ssh).await;
    tcp.write_all(b"SSH-2.0-flood\r\n").await.unwrap();
    let packet = ignore_packet(32_000);
    let sent = Arc::new(AtomicUsize::new(0));
    let count = sent.clone();
    let flood = tokio::spawn(async move {
        while count.load(Ordering::SeqCst) < 64 << 20 {
            if tcp.write_all(&packet).await.is_err() {
                return;
            }
            count.fetch_add(packet.len(), Ordering::SeqCst);
        }
    });
    tokio::time::sleep(Duration::from_secs(3)).await;
    let taken = sent.load(Ordering::SeqCst);
    // The bound and the two sockets' buffers.
    assert!(taken < 32 << 20, "{taken} bytes were taken");
    assert!(!flood.is_finished(), "the connection was not dropped");
    // Others sign in meanwhile, also when the API is slow to answer.
    *r.stub.open_delay.lock().unwrap() = Duration::from_millis(700);
    let c = login(&r).await;
    let mut ch = command(&c, "x").await;
    assert!(reply(&mut ch).await);
}

/// An unencrypted `SSH_MSG_IGNORE` of `n` bytes of data.
fn ignore_packet(n: usize) -> Vec<u8> {
    let payload = 1 + 4 + n;
    let mut padding = 8 - (4 + 1 + payload) % 8;
    if padding < 4 {
        padding += 8;
    }
    let mut p = Vec::new();
    p.extend_from_slice(&((1 + payload + padding) as u32).to_be_bytes());
    p.push(padding as u8);
    p.push(2);
    p.extend_from_slice(&(n as u32).to_be_bytes());
    p.resize(p.len() + n + padding, 0);
    p
}
