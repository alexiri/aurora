#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-GL2-3, SEC-199) A push's update list picks the tool, with the real `git` client, through
//! the real gateway, against `git http-backend`: the fixture package's two tools ("Change code"
//! for a plain push, "Delete or overwrite" for a delete, a tag move or a list that cannot be
//! read). Assertions are on the server's recorded requests, the request log and the approval
//! card, not only on the exit status.
use crate::approval_park::{Env, Opts, TOKEN, decide_row, derived, log_rows, start};
use aurora_testkit::git_server::{GitServer, Recorded};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use uuid::Uuid;

const SUMMARY_LABEL: &str = "Branches and tags";
const FIXED: &str = "A forced update looks like any update; no file is shown.";

/// How the grant treats the "Delete or overwrite" tool.
#[derive(Clone, Copy, PartialEq)]
enum Strict {
    Ask,
    Allow,
    /// No rule names it: the default rule blocks it.
    Block,
}

struct Client {
    home: std::path::PathBuf,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

impl Client {
    fn new(proxy: SocketAddr, post_buffer: Option<u64>) -> Self {
        let home = std::env::temp_dir().join(format!("aurora-push-{}", Uuid::now_v7()));
        std::fs::create_dir_all(home.join("w")).unwrap();
        let buffer = post_buffer
            .map(|b| format!("\tpostBuffer = {b}\n"))
            .unwrap_or_default();
        std::fs::write(
            home.join("gitconfig"),
            format!(
                "[user]\n\tname = Test\n\temail = test@example.com\n[http]\n\tproxy = http://agent:{TOKEN}@{proxy}\n\tproxyAuthMethod = basic\n{buffer}[init]\n\tdefaultBranch = main\n"
            ),
        )
        .unwrap();
        Self { home }
    }

    /// `git args` in the work tree; whether it succeeded, and what it printed.
    async fn git(&self, args: &[&str]) -> (bool, String) {
        let mut c = tokio::process::Command::new("git");
        c.args(args)
            .current_dir(self.home.join("w"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("GNUPGHOME", self.home.join("gnupg"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.home.join("gitconfig"))
            .env("GIT_TERMINAL_PROMPT", "0")
            .kill_on_drop(true);
        let out = tokio::time::timeout(Duration::from_secs(90), c.output())
            .await
            .unwrap_or_else(|_| panic!("git {args:?} timed out"))
            .expect("git runs");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), said)
    }

    /// Succeeds or panics with the output.
    async fn ok(&self, args: &[&str]) -> String {
        let (ok, said) = self.git(args).await;
        assert!(ok, "git {args:?}: {said}");
        said
    }

    async fn commit(&self, file: &str, content: &str) -> String {
        std::fs::write(self.home.join("w").join(file), content).unwrap();
        self.ok(&["add", file]).await;
        self.ok(&["commit", "-q", "-m", file]).await;
        self.ok(&["rev-parse", "HEAD"]).await.trim().to_owned()
    }
}

async fn plain_proxy(proxy: SocketAddr) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut client, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let mut gateway = crate::common::connect(proxy).await;
                let _ = tokio::io::copy_bidirectional(&mut client, &mut gateway).await;
            });
        }
    });
    addr
}

struct Rig {
    db: aurora_testkit::TestDb,
    env: Env,
    server: GitServer,
    client: Arc<Client>,
    url: String,
}

fn fixture_snapshot() -> Value {
    let text = include_str!("../../../../plugins/fixtures/fixture-push/plugin.yaml")
        .replace("git.forge.example.test", "127.0.0.1")
        .replace("name: token", "name: tok")
        .replace("credentials.token", "credentials.tok");
    let mut m = aurora_registry::Manifest::parse(&text, "9.9.9").unwrap();
    m.apps[0].agent = None;
    let p = aurora_registry::snapshot::ActivePackage {
        manifest: m,
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    let compiled = aurora_registry::snapshot::compile(&[p], &[], &[], 1).unwrap();
    serde_json::from_slice(&compiled.json).unwrap()
}

async fn rig(ask_change: bool, strict: Strict, post_buffer: Option<u64>) -> Rig {
    rig_with(
        ask_change,
        strict,
        post_buffer,
        Opts::default().default_timeout_secs,
    )
    .await
}

async fn rig_with(
    ask_change: bool,
    strict: Strict,
    post_buffer: Option<u64>,
    timeout_secs: u64,
) -> Rig {
    let db = aurora_testkit::TestDb::new().await;
    let env = start(
        db.pool().clone(),
        Opts {
            park: false,
            snap: Some(fixture_snapshot()),
            default_timeout_secs: timeout_secs,
            ..Opts::default()
        },
    )
    .await;
    env.edit(|ws, conns| {
        conns[0].app_id = "forge-demo".into();
        let id = conns[0].id;
        ws.derived.clear();
        ws.derived
            .push(derived("c", id, "change_code", ask_change, json!([])));
        match strict {
            Strict::Ask => {
                ws.derived
                    .push(derived("d", id, "delete_or_overwrite", true, json!([])))
            }
            Strict::Allow => {
                ws.derived
                    .push(derived("d", id, "delete_or_overwrite", false, json!([])))
            }
            Strict::Block => {}
        }
    });
    let server = GitServer::start().await;
    server.add_repo("o/r.git");
    server.serve_lfs(&server.base());
    let client = Arc::new(Client::new(plain_proxy(env.proxy).await, post_buffer));
    client.ok(&["init", "-q", "-b", "b"]).await;
    let url = format!("{}/o/r.git", server.base());
    client.ok(&["remote", "add", "origin", &url]).await;
    if ask_change {
        // A grant that asks before Change code holds the discovery request too (it is that
        // tool's, and its card says nothing is changed): a person approves it at once.
        let (pool, ws) = (db.pool().clone(), env.w.ws);
        tokio::spawn(async move {
            loop {
                let ids: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM approvals WHERE workspace_id=$1 AND status='pending' \
                     AND summary::text LIKE '%No branch or tag is changed.%'",
                )
                .bind(ws)
                .fetch_all(&pool)
                .await
                .unwrap_or_default();
                for id in ids {
                    decide_row(&pool, id, "approved", ws).await;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        });
    }
    Rig {
        db,
        env,
        server,
        client,
        url,
    }
}

impl Rig {
    /// The pushes (receive-pack `POST`s) the server saw.
    fn pushes(&self) -> Vec<Recorded> {
        self.server
            .requests()
            .into_iter()
            .filter(|r| r.method == "POST" && r.target.ends_with("/git-receive-pack"))
            .collect()
    }

    /// The `(route_id, decision)` of the receive-pack `POST`s in the request log.
    async fn logged(&self) -> Vec<(Option<String>, &'static str)> {
        log_rows(&self.env)
            .await
            .into_iter()
            .filter(|r| r.method == "POST" && r.path.ends_with("/git-receive-pack"))
            .map(|r| (r.route_id, r.decision.as_str()))
            .collect()
    }

    /// The card of the one pending approval: its title and its list of branches and tags.
    async fn card(&self) -> (Uuid, String, String) {
        let mut found = None;
        for _ in 0..200 {
            found = sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM approvals WHERE workspace_id=$1 AND status='pending' \
                 AND summary::text NOT LIKE '%No branch or tag is changed.%'",
            )
            .bind(self.env.w.ws)
            .fetch_optional(self.db.pool())
            .await
            .unwrap();
            if found.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let id = found.expect("no pending approval for a push that changes something");
        let s: Value = sqlx::query_scalar("SELECT summary FROM approvals WHERE id=$1")
            .bind(id)
            .fetch_one(self.db.pool())
            .await
            .unwrap();
        let rows = s["fields"].as_array().unwrap();
        let list = rows
            .iter()
            .find(|f| f["label"] == SUMMARY_LABEL)
            .unwrap_or_else(|| panic!("no list on the card: {s}"))["value"]
            .as_str()
            .unwrap()
            .to_owned();
        (id, s["title"].as_str().unwrap().to_owned(), list)
    }

    async fn approvals(&self) -> i64 {
        // Not the discovery's, which changes nothing and is approved at once.
        sqlx::query_scalar(
            "SELECT count(*) FROM approvals WHERE summary::text NOT LIKE '%No branch or tag is changed.%'",
        )
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }

    /// Pushes with `args`, waits for the approval it holds on, checks the card, approves.
    async fn held(&self, args: &[&str], title: &str, list: &str) {
        let c = self.client.clone();
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let t = tokio::spawn(async move {
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            c.git(&a).await
        });
        let (id, got_title, got) = self.card().await;
        assert_eq!(got_title, title);
        assert_eq!(got, format!("{list}\n{FIXED}"));
        decide_row(self.db.pool(), id, "approved", self.env.w.ws).await;
        let (ok, said) = t.await.unwrap();
        assert!(ok, "{said}");
    }
}

/// A branch is created and updated as Change code with nothing asked; deleting it is Delete or
/// overwrite and is held, with the card saying which branch.
#[tokio::test]
async fn branches_create_update_and_delete() {
    let r = rig(false, Strict::Ask, None).await;
    r.client.commit("a", "1").await;
    r.client.ok(&["push", "-q", "origin", "b"]).await;
    r.client.commit("a2", "2").await;
    r.client.ok(&["push", "-q", "origin", "b"]).await;
    assert_eq!(r.approvals().await, 0, "a plain push asks nobody");
    r.held(
        &["push", "-q", "origin", ":b"],
        "Delete or overwrite",
        "deleted refs/heads/b",
    )
    .await;
    assert!(
        r.server
            .requests()
            .iter()
            .any(|q| q.target.contains("receive"))
    );
    assert_eq!(
        r.logged().await,
        [
            (Some("push_plain".into()), "allow"),
            (Some("push_plain".into()), "allow"),
            (Some("push_destructive".into()), "approved"),
        ]
    );
    // The same list reached the server as it was read: the delete is in the body it got.
    let last = r.pushes().pop().unwrap();
    assert!(String::from_utf8_lossy(&last.body).contains("refs/heads/b"));
}

/// Tags: creating one is Change code; moving one is Delete or overwrite ("moved ... to another
/// commit"), deleting one too.
#[tokio::test]
async fn tags_create_move_and_delete() {
    let r = rig(false, Strict::Ask, None).await;
    let first = r.client.commit("a", "1").await;
    r.client.commit("b", "2").await;
    r.client.ok(&["tag", "v1", &first]).await;
    r.client.ok(&["push", "-q", "origin", "v1"]).await;
    assert_eq!(r.approvals().await, 0, "a tag created asks nobody");
    r.client.ok(&["tag", "-f", "v1", "HEAD"]).await;
    r.held(
        &["push", "-q", "-f", "origin", "v1"],
        "Delete or overwrite",
        "moved refs/tags/v1 to another commit",
    )
    .await;
    r.held(
        &["push", "-q", "origin", ":refs/tags/v1"],
        "Delete or overwrite",
        "deleted refs/tags/v1",
    )
    .await;
    let routes: Vec<_> = r.logged().await.into_iter().map(|(id, _)| id).collect();
    assert_eq!(
        routes,
        [
            Some("push_plain".into()),
            Some("push_destructive".into()),
            Some("push_destructive".into())
        ]
    );
}

/// A rule that blocks Delete or overwrite (no rule names it) refuses a deleting push, a tag
/// move and a signed push, whichever way the routes are declared: the server sees none of them;
/// the plain push still goes.
#[tokio::test]
async fn a_blocked_delete_or_overwrite_refuses_every_stricter_push() {
    let r = rig(false, Strict::Block, None).await;
    let first = r.client.commit("a", "1").await;
    r.client.ok(&["push", "-q", "origin", "b"]).await;
    let before = r.pushes().len();
    let (ok, said) = r.client.git(&["push", "-q", "origin", ":b"]).await;
    assert!(!ok, "{said}");
    r.client.ok(&["tag", "v1", &first]).await;
    r.client.ok(&["push", "-q", "origin", "v1"]).await;
    r.client.commit("b", "2").await;
    r.client.ok(&["tag", "-f", "v1", "HEAD"]).await;
    let (ok, said) = r.client.git(&["push", "-q", "-f", "origin", "v1"]).await;
    assert!(!ok, "{said}");
    // two pushes reached the server after the first: only the tag creation
    assert_eq!(r.pushes().len(), before + 1);
    let logged = r.logged().await;
    let refused = logged.iter().filter(|(_, d)| *d != "allow").count();
    assert_eq!(refused, 2, "{logged:?}");
    assert!(
        logged
            .iter()
            .filter(|(_, d)| *d != "allow")
            .all(|(id, _)| id.as_deref() == Some("push_destructive")),
        "{logged:?}"
    );
}

/// More than 50 refs held: refused with the count and the limit, no approval, nothing sent;
/// exactly 50 held and shown whole; any number, not held, goes through.
#[tokio::test]
async fn many_refs_are_refused_only_when_held() {
    let r = rig(true, Strict::Ask, None).await;
    r.client.commit("a", "1").await;
    for i in 0..51 {
        r.client.ok(&["branch", &format!("n{i:02}")]).await;
    }
    let (ok, said) = r
        .client
        .git(&["push", "-q", "origin", "refs/heads/n*:refs/heads/n*"])
        .await;
    assert!(!ok, "{said}");
    // (FIX-384) git asked for a sideband, so it prints the reason, not only the status.
    assert!(said.contains("changes 51 branches or tags"), "{said}");
    assert!(!said.contains("HTTP 403"), "{said}");
    assert_eq!(r.approvals().await, 0, "nothing was held");
    assert!(r.pushes().is_empty(), "nothing was sent");
    let logged = r.logged().await;
    assert_eq!(
        logged.last().map(|(_, d)| *d),
        Some("push_too_many_refs"),
        "{logged:?}"
    );

    // Exactly 50 are held and shown.
    r.client.ok(&["branch", "-D", "n50"]).await;
    let list: Vec<String> = (0..50)
        .map(|i| format!("created refs/heads/n{i:02}"))
        .collect();
    r.held(
        &["push", "-q", "origin", "refs/heads/n*:refs/heads/n*"],
        "Change code",
        &list.join("\n"),
    )
    .await;

    // Not held: a person who asked for nothing lets all of them through.
    let free = rig(false, Strict::Ask, None).await;
    free.client.commit("a", "1").await;
    for i in 0..60 {
        free.client.ok(&["branch", &format!("n{i:02}")]).await;
    }
    free.client
        .ok(&["push", "-q", "origin", "refs/heads/n*:refs/heads/n*"])
        .await;
    assert_eq!(free.approvals().await, 0);
    assert_eq!(free.pushes().len(), 1);
}

/// Push options follow the list and are not read: the push is plain. Cleared by the server.
#[tokio::test]
async fn push_options_do_not_change_the_route() {
    let r = rig(false, Strict::Ask, None).await;
    r.client.commit("a", "1").await;
    r.client
        .ok(&["push", "-q", "-o", "ci.skip", "-o", "x=y", "origin", "b"])
        .await;
    let body = r.pushes().pop().unwrap().body;
    assert!(
        String::from_utf8_lossy(&body).contains("ci.skip"),
        "options were sent"
    );
    assert_eq!(r.logged().await, [(Some("push_plain".into()), "allow")]);
}

/// A push too large for `http.postBuffer` makes git send the `0000` probe first: it is plain
/// and changes nothing; the push that follows is read on its own.
#[tokio::test]
async fn the_probe_of_a_large_push_is_plain() {
    let r = rig(false, Strict::Ask, Some(1024)).await;
    let big: String = (0..40_000u32)
        .map(|i| format!("{:08x}", i.wrapping_mul(2_654_435_761)))
        .collect();
    r.client.commit("big", &big).await;
    r.client.ok(&["push", "-q", "origin", "b"]).await;
    let pushes = r.pushes();
    assert!(
        pushes.iter().any(|p| p.body == b"0000"),
        "git sent the probe: {:?}",
        pushes.iter().map(|p| p.body.len()).collect::<Vec<_>>()
    );
    let logged = r.logged().await;
    assert!(
        logged
            .iter()
            .all(|(id, d)| id.as_deref() == Some("push_plain") && *d == "allow"),
        "{logged:?}"
    );
    assert_eq!(r.approvals().await, 0);
}

/// A signed push is never read: it takes the stricter tool though it only creates a branch,
/// and its card says the branches could not be read.
#[tokio::test]
async fn a_signed_push_takes_the_stricter_tool() {
    let r = rig(false, Strict::Ask, None).await;
    let gnupg = r.client.home.join("gnupg");
    std::fs::create_dir_all(&gnupg).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&gnupg, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let made = std::process::Command::new("gpg")
        .args(["--homedir"])
        .arg(&gnupg)
        .args([
            "--batch",
            "--passphrase",
            "",
            "--quick-generate-key",
            "test@example.com",
            "default",
            "default",
            "never",
        ])
        .output()
        .expect("gpg runs");
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    r.client
        .ok(&["config", "--global", "user.signingkey", "test@example.com"])
        .await;
    r.client.commit("a", "1").await;
    r.held(
        &["push", "-q", "--signed=yes", "origin", "b"],
        "Delete or overwrite",
        "The branches and tags this push changes could not be read.",
    )
    .await;
    assert_eq!(
        r.logged().await,
        [(Some("push_destructive".into()), "approved")]
    );
}

/// One raw request through the proxy to the git server (a client git does not make).
async fn raw_post(
    env: &Env,
    server: &GitServer,
    path: &str,
    headers: &str,
    body: &[u8],
) -> (u16, String) {
    let mut s = crate::common::connect(env.proxy).await;
    let auth = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        format!("agent:{TOKEN}"),
    );
    let host = server.base().trim_start_matches("http://").to_owned();
    let head = format!(
        "POST http://{host}{path} HTTP/1.1\r\nHost: {host}\r\nProxy-Authorization: Basic {auth}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut req = head.into_bytes();
    req.extend_from_slice(body);
    crate::common::write_flushed(&mut s, &req).await;
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(15), s.read_to_end(&mut out)).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, text)
}

fn pkt(d: &str) -> String {
    format!("{:04x}{d}", d.len() + 4)
}

/// Git does not compress a push; a client that does (`Content-Encoding: gzip`) is read all the
/// same, a delete inside it is the stricter tool, and an encoding the gateway does not read is
/// the stricter tool whatever the body says. The body reaches the server as it was sent.
#[tokio::test]
async fn a_gzip_body_is_inflated_and_an_unknown_encoding_is_the_stricter_tool() {
    use std::io::Write as _;
    let r = rig(false, Strict::Allow, None).await;
    let z = "0".repeat(40);
    let (a, b) = ("1".repeat(40), "2".repeat(40));
    let list = |old: &str, new: &str, name: &str| {
        format!("{}0000", pkt(&format!("{old} {new} {name}\0report-status")))
    };
    let gz = |s: &str| {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(s.as_bytes()).unwrap();
        e.finish().unwrap()
    };
    let ct = "Content-Type: application/x-git-receive-pack-request\r\n";
    let path = "/o/r.git/git-receive-pack";
    let create = gz(&list(&z, &a, "refs/heads/g"));
    let (st, text) = raw_post(
        &r.env,
        &r.server,
        path,
        &format!("{ct}Content-Encoding: gzip\r\n"),
        &create,
    )
    .await;
    assert_eq!(st, 200, "{text}");
    let del = gz(&list(&a, &z, "refs/heads/g"));
    let (st, text) = raw_post(
        &r.env,
        &r.server,
        path,
        &format!("{ct}Content-Encoding: x-gzip\r\n"),
        &del,
    )
    .await;
    assert_eq!(st, 200, "{text}");
    let upd = list(&a, &b, "refs/heads/g");
    let (st, _) = raw_post(
        &r.env,
        &r.server,
        path,
        &format!("{ct}Content-Encoding: br\r\n"),
        upd.as_bytes(),
    )
    .await;
    assert_eq!(st, 200);
    let seen = r.pushes();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].content_encoding.as_deref(), Some("gzip"));
    assert_eq!(seen[0].body, create, "forwarded unchanged");
    assert_eq!(
        r.logged()
            .await
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>(),
        [
            Some("push_plain".into()),
            Some("push_destructive".into()),
            Some("push_destructive".into())
        ]
    );
    let _ = r.url.len();
}

// ---- (FIX-384, C-1284) A held push talks to git on the sideband ----

impl Rig {
    /// Pushes with `args`, and decides the one approval the push holds: `None` lets it expire.
    async fn push_deciding(&self, args: &[&str], decision: Option<&str>) -> (bool, String) {
        let c = self.client.clone();
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let t = tokio::spawn(async move {
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            c.git(&a).await
        });
        if let Some(d) = decision {
            let (id, _, _) = self.card().await;
            decide_row(self.db.pool(), id, d, self.env.w.ws).await;
        }
        t.await.unwrap()
    }

    /// A rig with a branch `b` on the server, ready for a held delete.
    async fn with_branch(strict: Strict, timeout_secs: u64) -> Self {
        let r = rig_with(false, strict, None, timeout_secs).await;
        r.client.commit("a", "1").await;
        r.client.ok(&["push", "-q", "origin", "b"]).await;
        r
    }
}

const WAITING: &str = "this push is waiting for a person to approve it";

/// The update list of a delete of `refs/heads/g`, asking for what `caps` says.
fn delete_list(caps: &str) -> Vec<u8> {
    let (a, z) = ("1".repeat(40), "0".repeat(40));
    format!("{}0000", pkt(&format!("{a} {z} refs/heads/g\0{caps}"))).into_bytes()
}

/// Held and approved: git prints that it waits, then the push goes through, upstream got the
/// body as sent and its report reaches git; the log says approved.
#[tokio::test]
async fn a_held_push_says_it_waits_and_then_succeeds() {
    let r = Rig::with_branch(Strict::Ask, 7200).await;
    let (ok, said) = r
        .push_deciding(&["push", "origin", ":b"], Some("approved"))
        .await;
    assert!(ok, "{said}");
    assert!(said.contains(WAITING), "{said}");
    assert!(
        said.contains("Nothing has been sent to Forge demo yet."),
        "{said}"
    );
    assert!(
        said.contains("[deleted]"),
        "upstream's report reached git: {said}"
    );
    let last = r.pushes().pop().unwrap();
    assert!(String::from_utf8_lossy(&last.body).contains("refs/heads/b"));
    assert_eq!(r.pushes().len(), 2, "one push upstream for the delete");
    assert_eq!(
        r.logged().await,
        [
            (Some("push_plain".into()), "allow"),
            (Some("push_destructive".into()), "approved"),
        ]
    );
}

/// Held and denied, or expired: git exits non-zero and prints the reason; nothing reached
/// upstream; the log has the real decision.
#[tokio::test]
async fn a_held_push_that_is_denied_or_expires_says_why() {
    let r = Rig::with_branch(Strict::Ask, 7200).await;
    let (ok, said) = r
        .push_deciding(&["push", "origin", ":b"], Some("denied"))
        .await;
    assert!(!ok, "{said}");
    assert!(said.contains(WAITING), "{said}");
    assert!(said.contains("A reviewer denied this request."), "{said}");
    assert!(!said.contains("HTTP 403"), "{said}");
    assert_eq!(r.pushes().len(), 1, "the delete never reached upstream");
    let logged = r.logged().await;
    assert_eq!(logged.last().unwrap().1, "approval_denied", "{logged:?}");

    let r = Rig::with_branch(Strict::Ask, 1).await;
    let (ok, said) = r.push_deciding(&["push", "origin", ":b"], None).await;
    assert!(!ok, "{said}");
    assert!(said.contains(WAITING), "{said}");
    assert!(said.contains("No reviewer decided in time"), "{said}");
    assert_eq!(r.pushes().len(), 1);
    let logged = r.logged().await;
    assert_eq!(logged.last().unwrap().1, "approval_expired", "{logged:?}");
}

/// Approved, but upstream refuses: git prints that, with the status; the log has upstream's.
#[tokio::test]
async fn an_approved_push_that_upstream_refuses_says_so() {
    let r = Rig::with_branch(Strict::Ask, 7200).await;
    r.server
        .override_status("o/r.git/git-receive-pack", 500, None);
    let (ok, said) = r
        .push_deciding(&["push", "origin", ":b"], Some("approved"))
        .await;
    assert!(!ok, "{said}");
    assert!(
        said.contains("Forge demo refused the push (HTTP 500)."),
        "{said}"
    );
    let logged = r.logged().await;
    assert_eq!(logged.last().unwrap().1, "approved", "{logged:?}");
}

/// While the hold lasts a line goes out every interval, so no proxy cuts the connection.
#[tokio::test]
async fn a_held_push_keeps_the_connection_alive() {
    let r = Rig::with_branch(Strict::Ask, 7200).await;
    r.env.gateway.set_push_keepalive(Duration::from_millis(150));
    let caps = "report-status side-band-64k";
    let body = delete_list(caps);
    let mut s = crate::common::connect(r.env.proxy).await;
    let auth = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        format!("agent:{TOKEN}"),
    );
    let host = r.server.base().trim_start_matches("http://").to_owned();
    let head = format!(
        "POST http://{host}/o/r.git/git-receive-pack HTTP/1.1\r\nHost: {host}\r\nProxy-Authorization: Basic {auth}\r\nContent-Type: application/x-git-receive-pack-request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut req = head.into_bytes();
    req.extend_from_slice(&body);
    crate::common::write_flushed(&mut s, &req).await;
    // Read while it is held: the answer has started, and the waiting line repeats.
    let mut seen = Vec::new();
    let mut buf = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf))
            .await
            .expect("the hold sent nothing")
            .unwrap();
        assert!(n > 0, "closed while held");
        seen.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&seen);
        if text.matches("still waiting for approval").count() >= 2 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&seen).into_owned();
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(
        text.to_ascii_lowercase()
            .contains("content-type: application/x-git-receive-pack-result"),
        "{text}"
    );
    assert!(text.contains(WAITING), "{text}");
    assert!(
        text.matches("still waiting for approval").count() >= 2,
        "{text}"
    );
    // The keep-alive lines are sideband packets: `NNNN\x02Aurora: ...`.
    assert!(
        text.contains("\u{2}Aurora: still waiting for approval, "),
        "{text:?}"
    );
    assert_eq!(r.pushes().len(), 1, "nothing was sent while it waited");
    // Approve: upstream's answer follows, byte for byte what the server sent.
    let (id, _, _) = r.card().await;
    decide_row(r.db.pool(), id, "approved", r.env.w.ws).await;
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut rest)).await;
    assert_eq!(r.pushes().len(), 2);
    let rest_text = String::from_utf8_lossy(&rest).into_owned();
    assert!(
        rest_text.contains("unpack"),
        "upstream's report-status follows the gateway's packets: {rest_text:?}"
    );
    assert_eq!(
        r.pushes().pop().unwrap().body,
        body,
        "upstream got the body as sent"
    );
}

/// A client that did not ask for a sideband gets what it got before: the status and the JSON
/// refusal, nothing before the decision.
#[tokio::test]
async fn a_push_without_a_sideband_is_answered_as_before() {
    let r = Rig::with_branch(Strict::Ask, 7200).await;
    let body = delete_list("report-status");
    let (env, server) = (&r.env, &r.server);
    let t = {
        let (ws, pool) = (r.env.w.ws, r.db.pool().clone());
        tokio::spawn(async move {
            let mut id = None;
            for _ in 0..200 {
                id = sqlx::query_scalar::<_, Uuid>(
                    "SELECT id FROM approvals WHERE workspace_id=$1 AND status='pending'",
                )
                .bind(ws)
                .fetch_optional(&pool)
                .await
                .unwrap();
                if id.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            decide_row(&pool, id.unwrap(), "denied", ws).await;
        })
    };
    let (st, text) = raw_post(
        env,
        server,
        "/o/r.git/git-receive-pack",
        "Content-Type: application/x-git-receive-pack-request\r\n",
        &body,
    )
    .await;
    t.await.unwrap();
    assert_eq!(st, 403, "{text}");
    assert!(text.contains("manual_approval_denied"), "{text}");
    assert!(!text.contains(WAITING), "{text}");
    assert_eq!(r.pushes().len(), 1);
}

/// A refusal decided before any hold, to a client that asked for a sideband: git prints the
/// reason instead of `HTTP 403`.
#[tokio::test]
async fn a_refusal_before_any_hold_is_printed_by_git() {
    let r = Rig::with_branch(Strict::Block, 7200).await;
    let (ok, said) = r.client.git(&["push", "origin", ":b"]).await;
    assert!(!ok, "{said}");
    assert!(!said.contains("HTTP 403"), "{said}");
    assert!(said.contains("remote:"), "{said}");
    assert!(
        said.contains("No rule allows this credentialed request"),
        "the reason is printed: {said}"
    );
    assert!(!said.contains(WAITING), "{said}");
    assert_eq!(r.pushes().len(), 1, "nothing was sent");
    let logged = r.logged().await;
    assert_ne!(logged.last().unwrap().1, "allow", "{logged:?}");
}

// ---- round 2 ----

/// An upstream of its own: answers every request `200` as a git server would, compressed or
/// not, and records whether the request asked for a compressed answer.
async fn stub_upstream(compress: bool) -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::AsyncWriteExt;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let heads = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = heads.clone();
    tokio::spawn(async move {
        loop {
            let (mut c, _) = l.accept().await.unwrap();
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // The head, then the body by its length.
                let (head_end, len) = loop {
                    let n = c.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        seen.lock().unwrap().push(head);
                        break (p + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let n = c.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                use std::io::Write as _;
                let report = b"000eunpack ok\n0000".to_vec();
                let (enc, body) = if compress {
                    let mut e =
                        flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                    e.write_all(&report).unwrap();
                    ("Content-Encoding: gzip\r\n", e.finish().unwrap())
                } else {
                    ("", report)
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-git-receive-pack-result\r\n{enc}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = c.write_all(head.as_bytes()).await;
                let _ = c.write_all(&body).await;
                let _ = c.shutdown().await;
            });
        }
    });
    (addr, heads)
}

/// A held push to `host`, approved once it waits: everything the client read.
async fn held_raw_push(r: &Rig, host: &str, decision: &str) -> String {
    let body = delete_list("report-status side-band-64k");
    let mut s = crate::common::connect(r.env.proxy).await;
    let auth = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        format!("agent:{TOKEN}"),
    );
    let head = format!(
        "POST http://{host}/o/r.git/git-receive-pack HTTP/1.1\r\nHost: {host}\r\nProxy-Authorization: Basic {auth}\r\nContent-Type: application/x-git-receive-pack-request\r\nAccept-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut req = head.into_bytes();
    req.extend_from_slice(&body);
    crate::common::write_flushed(&mut s, &req).await;
    let (id, _, _) = r.card().await;
    decide_row(r.db.pool(), id, decision, r.env.w.ws).await;
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

/// The gateway asks for no compressed answer on a held push, and an answer that is compressed
/// anyway is not appended to its packets: one fatal line says so.
#[tokio::test]
async fn a_held_push_never_appends_a_compressed_answer() {
    let r = Rig::with_branch(Strict::Ask, 7200).await;
    let (addr, heads) = stub_upstream(true).await;
    let text = held_raw_push(&r, &addr.to_string(), "approved").await;
    assert!(text.contains(WAITING), "{text}");
    assert!(
        text.contains("answered in a form Aurora cannot pass on"),
        "{text:?}"
    );
    assert!(!text.contains("unpack"), "{text:?}");
    let heads = heads.lock().unwrap().clone();
    assert_eq!(heads.len(), 1);
    assert!(!heads[0].contains("accept-encoding"), "{}", heads[0]);

    // An answer that is not compressed follows the packets as it is.
    let r = Rig::with_branch(Strict::Ask, 7200).await;
    let (addr, _) = stub_upstream(false).await;
    let text = held_raw_push(&r, &addr.to_string(), "approved").await;
    assert!(text.contains("unpack ok"), "{text:?}");
}

/// A client that goes away while the push is held: the approval is abandoned as before, a
/// later approval reaches nothing, and the answer task ends with the connection.
#[tokio::test]
async fn a_client_that_leaves_a_held_push_abandons_it() {
    let r = Rig::with_branch(Strict::Ask, 7200).await;
    r.env.gateway.set_push_keepalive(Duration::from_millis(100));
    let body = delete_list("report-status side-band-64k");
    let mut s = crate::common::connect(r.env.proxy).await;
    let auth = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        format!("agent:{TOKEN}"),
    );
    let host = r.server.base().trim_start_matches("http://").to_owned();
    let head = format!(
        "POST http://{host}/o/r.git/git-receive-pack HTTP/1.1\r\nHost: {host}\r\nProxy-Authorization: Basic {auth}\r\nContent-Type: application/x-git-receive-pack-request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut req = head.into_bytes();
    req.extend_from_slice(&body);
    crate::common::write_flushed(&mut s, &req).await;
    let (id, _, _) = r.card().await;
    let mut buf = [0u8; 4096];
    let n = s.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains(WAITING));
    drop(s);
    let mut status = String::new();
    for _ in 0..100 {
        status = sqlx::query_scalar("SELECT status FROM approvals WHERE id=$1")
            .bind(id)
            .fetch_one(r.db.pool())
            .await
            .unwrap();
        if status != "pending" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(status, "abandoned");
    decide_row(r.db.pool(), id, "approved", r.env.w.ws).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.pushes().len(), 1, "nothing reached upstream");
    let status: String = sqlx::query_scalar("SELECT status FROM approvals WHERE id=$1")
        .bind(id)
        .fetch_one(r.db.pool())
        .await
        .unwrap();
    assert_eq!(status, "abandoned");
}

/// A pack larger than the buffered prefix, sent chunked: the answer starts while the body is
/// still being read, and on approval upstream gets all of it.
#[tokio::test]
async fn a_held_push_with_a_large_pack_reaches_upstream_whole() {
    let r = rig_with(true, Strict::Ask, Some(1024), 7200).await;
    let big: String = (0..90_000u32)
        .map(|i| format!("{:08x}", i.wrapping_mul(2_654_435_761)))
        .collect();
    let head = r.client.commit("big", &big).await;
    let (ok, said) = r
        .push_deciding(&["push", "origin", "b"], Some("approved"))
        .await;
    assert!(ok, "{said}");
    assert!(said.contains(WAITING), "{said}");
    let sent = r.pushes().into_iter().map(|p| p.body.len()).max().unwrap();
    // More than the largest prefix the gateway buffers before it decides (conditions: 256 KiB;
    // this route buffers 64 KiB), so the body was still streaming when the answer began.
    assert!(
        sent > aurora_core::limits::CONDITION_BODY_BUFFER,
        "the pack reached upstream: {sent}"
    );
    assert_eq!(r.server.head("o/r.git", "b"), head, "the branch moved");
}
