//! Git LFS from inside a container of the built sandbox image: the image's own `git`, `git-lfs`
//! and system git configuration, its supervisor's loopback proxy, and this gateway, which
//! presents its own certificate to the sandbox and talks TLS to the git server. The container is
//! started the way the podman runner starts a sandbox (`backends/podman.rs`), with a boot
//! document that points at this gateway; no runner or API is involved.

use super::*;
use crate::card_lookups::{approve, pending};
use aurora_testkit::git_server::{Change, GitServer};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use std::process::Output;
use tokio::process::Command;

const CONNECTION_TOKEN: &str = "glpat-sandbox-journey-connection";
/// The credential the test kit's server puts in its batch answers
/// (`lfs:token-the-caller-must-not-see`).
const ANSWER_CREDENTIAL: &str = "bGZzOnRva2VuLXRoZS1jYWxsZXItbXVzdC1ub3Qtc2Vl";
/// Makes `git` and `git-lfs` print what they send and receive: headers, none redacted, and the
/// batch answers' bodies.
const TRACE: &str = "export GIT_TRACE=1 GIT_CURL_VERBOSE=1 LFS_DEBUG_HTTP=1";

/// `traced` is what a command printed under [`TRACE`]: it shows a batch answer, and neither the
/// credential the server put in it nor the connection's. This is where a credential the gateway
/// let through would be seen: `git-lfs` keeps it in memory, and the gateway's own replaces it on
/// the way out.
fn assert_never_received(traced: &str) {
    assert!(
        traced.contains(r#""actions""#) && traced.contains("/gitlab-lfs/objects/"),
        "no batch answer in the trace: {traced}"
    );
    for needle in [ANSWER_CREDENTIAL, CONNECTION_TOKEN] {
        assert!(
            !traced.contains(needle),
            "{needle} reached the sandbox: {traced}"
        );
    }
    assert!(
        !traced.contains(&STANDARD.encode(format!("oauth2:{CONNECTION_TOKEN}"))),
        "the connection's credential reached the sandbox: {traced}"
    );
}

async fn podman(args: &[&str]) -> Output {
    let mut c = Command::new("podman");
    c.args(args).kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(120), c.output())
        .await
        .unwrap_or_else(|_| panic!("podman {args:?} timed out"))
        .expect("podman runs")
}

fn said(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Removes the container and its home volume when the test ends, passed or not.
struct Sandbox {
    name: String,
    volume: String,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        for args in [
            vec!["rm", "-f", "-t", "1", &self.name],
            vec!["volume", "rm", &self.volume],
        ] {
            let _ = std::process::Command::new("podman").args(args).output();
        }
    }
}

impl Sandbox {
    /// Runs `script` in the sandbox as the agent, in its home.
    async fn sh(&self, script: &str) -> Output {
        podman(&["exec", "-w", "/workspace", &self.name, "bash", "-c", script]).await
    }

    async fn ok(&self, script: &str) -> String {
        let o = self.sh(script).await;
        assert!(o.status.success(), "{script}: {}", said(&o));
        said(&o)
    }

    /// Runs `script`, approving whatever it is held for; it must succeed and be held at least
    /// once.
    async fn approving(
        &self,
        script: &str,
        pool: &sqlx::PgPool,
        ws: Uuid,
        seen: &mut Vec<Uuid>,
    ) -> Output {
        let before = seen.len();
        let running = self.sh(script);
        tokio::pin!(running);
        let done = loop {
            tokio::select! {
                o = &mut running => break o,
                id = pending(pool, ws, seen) => {
                    seen.push(id);
                    approve(pool, id, ws).await;
                }
            }
        };
        assert!(done.status.success(), "{script}: {}", said(&done));
        assert!(seen.len() > before, "{script}: asked about nothing");
        done
    }
}

/// Every approval so far as `(method, status, tool)`.
async fn approvals(pool: &sqlx::PgPool) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as("SELECT method, status, tool_id FROM approvals ORDER BY created_at")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// The git server's name: one that resolves nowhere, so only the gateway's egress proxy
/// below can reach it, on the port a self-hosted instance is served on.
const HOST: &str = "gitlab.sandbox-journey.test";

/// A TLS server for `hosts` (certificate of a CA made here) in front of the plain git server,
/// behind an egress proxy that answers `CONNECT <host>:443` with it for each of them. Returns
/// the egress proxy's address and the CA.
pub(super) async fn tls_front(
    plain: SocketAddr,
    hosts: &'static [&'static str],
) -> (SocketAddr, String) {
    let (cfg, ca) = crate::common::private_ca_server_for(hosts);
    let acceptor = tokio_rustls::TlsAcceptor::from(cfg);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let egress = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    let Ok(b) = s.read_u8().await else {
                        return;
                    };
                    head.push(b);
                }
                if !hosts
                    .iter()
                    .any(|h| head.starts_with(format!("CONNECT {h}:443 ").as_bytes()))
                {
                    let _ = s.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await;
                    return;
                }
                s.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
                let Ok(mut tls) = acceptor.accept(s).await else {
                    return;
                };
                let mut up = tokio::net::TcpStream::connect(plain).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut tls, &mut up).await;
            });
        }
    });
    (egress, ca)
}

/// The organization, workspace and connection the approval holds refer to.
async fn seed(pool: &sqlx::PgPool, w: &World, c: &AppConnectionRow, app: &str) {
    sqlx::query(
        "INSERT INTO organizations (id, slug, name, external_id) VALUES ($1,'o','O','ext')",
    )
    .bind(w.org)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO workspaces (id, org_id, slug, name) VALUES ($1,$2,'w','W')")
        .bind(w.ws)
        .bind(w.org)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO app_connections (id, org_id, workspace_id, app_id, package_id, app_version, label, status, credentials_ref) \
         VALUES ($1,$2,$3,$4,'pkg','1','L','active',$5)",
    )
    .bind(c.id)
    .bind(w.org)
    .bind(w.ws)
    .bind(app)
    .bind(&c.credentials_ref)
    .execute(pool)
    .await
    .unwrap();
}

/// A container of `image` started as the podman runner starts a sandbox, its supervisor's
/// proxy pointed at the gateway of `env`.
async fn start_sandbox(image: &str, env: &Env) -> Sandbox {
    let gw_ca = crate::common::trust_pem(env.proxy);
    let run = Uuid::now_v7().simple().to_string();
    let sandbox = Sandbox {
        name: format!("aurora-journey-{run}"),
        volume: format!("aurora-journey-{run}-home"),
    };
    let gw_port = env.proxy.port();
    let boot = json!({
        "v": 1,
        "sandbox_id": Uuid::now_v7(),
        "boot_id": Uuid::now_v7(),
        "agent": {"id": Uuid::now_v7(), "handle": "journey", "name": "Journey"},
        // No runner: the supervisor keeps trying, and its proxy serves meanwhile.
        "runner_url": "ws://127.0.0.1:9/runner",
        "bootstrap_token": "unused",
        "gateway": {"proxy": format!("127.0.0.1:{gw_port}"), "tls": true,
                    "server_name": "localhost", "boot_token": TOKEN},
        "ca_pem": gw_ca,
        "harness": {"id": "fake"},
    });
    let seccomp = format!(
        "seccomp={}/../../deploy/helm/aurora/files/sandbox-seccomp.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let volume = format!("{}:/workspace", sandbox.volume);
    // Container loopback `gw_port` is this machine's.
    let network = format!("pasta:-T,{gw_port}");
    let proxy = "http://127.0.0.1:3128";
    let ca = "/run/aurora/ca.pem";
    let mut vars = vec![
        "TZ=UTC".to_owned(),
        "HOME=/workspace".to_owned(),
        "LANG=C.UTF-8".to_owned(),
        "NO_PROXY=localhost,127.0.0.1".to_owned(),
        "no_proxy=localhost,127.0.0.1".to_owned(),
        "AURORA_GIT_NAME=Journey".to_owned(),
        "AURORA_GIT_EMAIL=agent-journey@noreply.invalid".to_owned(),
        format!("AURORA_BOOT={}", URL_SAFE_NO_PAD.encode(boot.to_string())),
    ];
    for k in ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"] {
        vars.push(format!("{k}={proxy}"));
    }
    for k in [
        "SSL_CERT_FILE",
        "NODE_EXTRA_CA_CERTS",
        "REQUESTS_CA_BUNDLE",
        "CURL_CA_BUNDLE",
        "GIT_SSL_CAINFO",
    ] {
        vars.push(format!("{k}={ca}"));
    }
    let mut args = vec![
        "run",
        "-d",
        "--name",
        &sandbox.name,
        "--read-only",
        "--read-only-tmpfs=false",
        "--tmpfs",
        "/tmp:rw,nosuid,nodev,size=512m",
        "--tmpfs",
        "/run/aurora:rw,nosuid,nodev,noexec,size=16m,mode=1777",
        "--cap-drop",
        "all",
        "--security-opt",
        "no-new-privileges",
        "--security-opt",
        &seccomp,
        "--network",
        &network,
        "-v",
        &volume,
    ];
    for v in &vars {
        args.extend(["-e", v.as_str()]);
    }
    args.push(image);
    let o = podman(&args).await;
    assert!(o.status.success(), "podman run: {}", said(&o));
    let up = sandbox
        .sh("for i in $(seq 100); do (exec 3<>/dev/tcp/127.0.0.1/3128) 2>/dev/null && test -s /run/aurora/ca.pem && exit 0; sleep 0.1; done; exit 1")
        .await;
    assert!(
        up.status.success(),
        "the supervisor's proxy: {}",
        said(&podman(&["logs", &sandbox.name]).await)
    );
    println!(
        "{}",
        sandbox
            .ok("git --version; git lfs version || true; git config --system --list")
            .await
    );
    sandbox
}

/// github.com and the hosts its Git LFS answers point at.
const GITHUB_HOSTS: &[&str] = &[
    "github.com",
    "github-cloud.githubusercontent.com",
    "github-cloud.s3.amazonaws.com",
    "lfs.github.com",
];

/// The same journey on the shipped GitHub package (github.com) against the test kit's server
/// answering as GitHub does: objects on other hosts, a signed address to download, headers that
/// hold credentials to upload.
///
/// ```sh
/// AURORA_SANDBOX_IMAGE=localhost/<lane>-sandbox:dev \
///   scripts/dev/test.sh <lane> rust -p aurora-gateway -E 'test(/sandbox_image_github_lfs/)' \
///   --run-ignored only --no-capture
/// ```
#[tokio::test]
#[ignore = "needs a built sandbox image (AURORA_SANDBOX_IMAGE)"]
async fn sandbox_image_github_lfs_clones_and_pushes_without_a_credential_from_the_answer() {
    use aurora_testkit::git_server::{GITHUB_ANSWER_REMOTE_AUTH, GITHUB_ANSWER_SIGNATURE};
    const TOKEN_OF_CONNECTION: &str = "ghp-sandbox-journey-connection";
    let image = std::env::var("AURORA_SANDBOX_IMAGE").expect("AURORA_SANDBOX_IMAGE");
    let server = GitServer::start().await;
    server.add_repo("group/demo.git");
    let plain: SocketAddr = server
        .base()
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .expect("the git server listens on an address");
    let (egress, server_ca) = tls_front(plain, GITHUB_HOSTS).await;
    server.serve_lfs_as_github("https://github-cloud.githubusercontent.com");
    // Every request on github.com wants the connection's credential; objects are elsewhere.
    server.require_token("x-access-token", TOKEN_OF_CONNECTION);
    let content = b"the content of a large file\n";
    let pointer = server.add_lfs_object(content);
    server.commit(
        "group/demo.git",
        "main",
        &[
            Change::Put(
                ".gitattributes".into(),
                b"*.bin filter=lfs diff=lfs merge=lfs -text\n".to_vec(),
            ),
            Change::Put("big.bin".into(), pointer.into_bytes()),
        ],
    );

    let mut db = aurora_testkit::TestDb::new().await;
    let role_url = db.gateway_role_url().await.unwrap();
    let pool = aurora_db::PgPool::connect(&role_url).await.unwrap();
    let w = World {
        org: Uuid::now_v7(),
        ws: Uuid::now_v7(),
        agent: Uuid::now_v7(),
    };
    let manifest = format!(
        "{}/../../plugins/builtin/github/plugin.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut m =
        aurora_registry::Manifest::parse(&std::fs::read_to_string(&manifest).unwrap(), "9.9.9")
            .unwrap();
    for a in &mut m.apps {
        a.agent = None;
    }
    let p = aurora_registry::snapshot::ActivePackage {
        manifest: m,
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    let compiled = aurora_registry::snapshot::compile(&[p], &[], &[], 1).unwrap();
    let snap: Value = serde_json::from_slice(&compiled.json).unwrap();
    let c = conn(&w, "github", "gh", None);
    seed(db.pool(), &w, &c, "github").await;
    let creds = json!({ "access_token": TOKEN_OF_CONNECTION }).to_string();
    let (env, ..) = start_via(
        w,
        snap,
        &[("gh", creds.as_str())],
        move |w| {
            let asked = rule(
                "uploads",
                "allow",
                json!([{"type": "connection", "id": c.id, "tools": ["git_lfs_push"]}]),
                true,
            );
            let mut r = granted(c)(w);
            r.ws.rules.insert(0, asked);
            // The hosts GitHub keeps objects on: no app claims them, the workspace allows them.
            for host in &GITHUB_HOSTS[1..] {
                r.ws.rules.push(rule(
                    host,
                    "allow",
                    json!([{"type": "network", "host": host}]),
                    false,
                ));
            }
            r
        },
        Some(server_ca),
        Some(pool),
        None,
        true,
        Some(egress.to_string()),
    )
    .await;
    let sandbox = start_sandbox(&image, &env).await;

    // What a command printed under the traces: a batch answer, and no credential.
    let assert_clean = |traced: &str| {
        assert!(traced.contains(r#""objects""#), "no batch answer: {traced}");
        for needle in [
            GITHUB_ANSWER_SIGNATURE,
            GITHUB_ANSWER_REMOTE_AUTH,
            TOKEN_OF_CONNECTION,
            &STANDARD.encode(format!("x-access-token:{TOKEN_OF_CONNECTION}")),
        ] {
            assert!(
                !traced.contains(needle),
                "{needle} reached the sandbox: {traced}"
            );
        }
    };
    const GIT_TRACE: &str =
        "export GIT_TRACE=1 GIT_TRACE_CURL=1 GIT_CURL_VERBOSE=1 LFS_DEBUG_HTTP=1";

    // A normal clone: the real file, from the signed address on the other host.
    let url = "https://github.com/group/demo.git";
    let cloned = sandbox
        .sh(&format!("{GIT_TRACE}; git clone {url} demo 2>&1"))
        .await;
    if !cloned.status.success() {
        env.log.flush().await;
        for r in env.rows.lock().unwrap().iter() {
            println!("{r:?}");
        }
        println!("{:#?}", server.requests());
    }
    assert!(cloned.status.success(), "{}", said(&cloned));
    assert_clean(&said(&cloned));
    let got = sandbox.ok("cat demo/big.bin").await;
    assert_eq!(got.as_bytes(), content, "the clone holds a pointer file");

    // A file GitHub already has though no commit of the repository names it: the upload batch
    // is asked about, GitHub asks for nothing, and the push goes through.
    let known = "a large file the server already holds";
    server.add_lfs_object(known.as_bytes());
    sandbox
        .ok(&format!(
            "cd demo && printf '%s' '{known}' > known.bin && git add known.bin && git commit -qm known"
        ))
        .await;
    let push = &format!("{GIT_TRACE}; cd demo && git push origin main 2>&1");
    let ws = w.ws;
    let mut seen: Vec<Uuid> = Vec::new();
    let pushed = sandbox.approving(push, db.pool(), ws, &mut seen).await;
    println!("{}", said(&pushed));

    // A new object: asked about once, and the push fails with a message that says why, for the
    // header its upload needs stays away.
    let added = "another large file, pushed from the sandbox";
    sandbox
        .ok(&format!(
            "cd demo && printf '%s' '{added}' > new.bin && git add new.bin && git commit -qm add"
        ))
        .await;
    let before = seen.len();
    let running = sandbox.sh(push);
    tokio::pin!(running);
    let failed = loop {
        tokio::select! {
            o = &mut running => break o,
            id = pending(db.pool(), ws, &seen) => {
                seen.push(id);
                approve(db.pool(), id, ws).await;
            }
        }
    };
    println!("{}", said(&failed));
    assert!(!failed.status.success(), "{}", said(&failed));
    assert_eq!(seen.len(), before + 1, "one push, one approval");
    assert!(
        said(&failed).contains("cannot be uploaded"),
        "{}",
        said(&failed)
    );
    assert_clean(&said(&failed));
    assert!(!server.has_lfs_object(added.as_bytes()), "uploaded");

    // Locks, and a release by force asked about as its own tool.
    let locking = "cd demo && git lfs lock big.bin && git lfs locks && git lfs unlock big.bin \
                   && git lfs lock big.bin && git lfs unlock --force big.bin 2>&1";
    let locked = sandbox.approving(locking, db.pool(), ws, &mut seen).await;
    println!("{}", said(&locked));
    let asked = approvals(db.pool()).await;
    println!("approvals: {asked:?}");
    assert!(
        asked
            .iter()
            .any(|a| a.2.as_deref() == Some("git_lfs_force_unlock")),
        "{asked:?}"
    );

    // github.com got the connection's credential on every request; the storage hosts never got
    // it, and no header of the answer reached them either.
    let sent = format!(
        "Basic {}",
        STANDARD.encode(format!("x-access-token:{TOKEN_OF_CONNECTION}"))
    );
    let requests = server.requests();
    for r in &requests {
        if r.target.starts_with("/alambic/") {
            assert_eq!(r.authorization, None, "{r:?}");
        } else {
            assert_eq!(r.authorization.as_deref(), Some(sent.as_str()), "{r:?}");
        }
    }
    assert!(
        requests.iter().all(|r| r.method != "PUT"),
        "an upload was tried"
    );

    // No credential stays in the sandbox.
    for needle in [
        TOKEN_OF_CONNECTION,
        GITHUB_ANSWER_SIGNATURE,
        GITHUB_ANSWER_REMOTE_AUTH,
    ] {
        let o = sandbox
            .sh(&format!(
                "grep -rls -e '{needle}' /workspace /tmp /run/aurora; true"
            ))
            .await;
        assert_eq!(said(&o), "", "{needle}");
    }
}

/// The real journey. `AURORA_SANDBOX_IMAGE` is a built `--target sandbox` image. Not a CI job.
/// Needs rootless podman with pasta.
///
/// ```sh
/// AURORA_SANDBOX_IMAGE=localhost/<lane>-sandbox:dev \
///   scripts/dev/test.sh <lane> rust -p aurora-gateway -E 'test(/sandbox_image_lfs/)' \
///   --run-ignored only --no-capture
/// ```
#[tokio::test]
#[ignore = "needs a built sandbox image (AURORA_SANDBOX_IMAGE)"]
async fn sandbox_image_lfs_a_clone_gets_real_files_and_a_push_waits_for_approval() {
    let image = std::env::var("AURORA_SANDBOX_IMAGE").expect("AURORA_SANDBOX_IMAGE");

    // The git server, behind TLS.
    let server = GitServer::start().await;
    server.add_repo("group/demo.git");
    let plain: SocketAddr = server
        .base()
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .expect("the git server listens on an address");
    let (egress, server_ca) = tls_front(plain, &[HOST]).await;
    let public = format!("https://{HOST}");
    server.serve_lfs(&public);
    server.require_token("oauth2", CONNECTION_TOKEN);
    let content = b"the content of a large file\n";
    let pointer = server.add_lfs_object(content);
    server.commit(
        "group/demo.git",
        "main",
        &[
            Change::Put(
                ".gitattributes".into(),
                b"*.bin filter=lfs diff=lfs merge=lfs -text\n".to_vec(),
            ),
            Change::Put("big.bin".into(), pointer.into_bytes()),
        ],
    );

    // The gateway: the shipped GitLab package, a connection granted whole, uploads asked about.
    let mut db = aurora_testkit::TestDb::new().await;
    let role_url = db.gateway_role_url().await.unwrap();
    let pool = aurora_db::PgPool::connect(&role_url).await.unwrap();
    let w = World {
        org: Uuid::now_v7(),
        ws: Uuid::now_v7(),
        agent: Uuid::now_v7(),
    };
    let manifest = format!(
        "{}/../../plugins/builtin/gitlab/plugin.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut m =
        aurora_registry::Manifest::parse(&std::fs::read_to_string(&manifest).unwrap(), "9.9.9")
            .unwrap();
    m.apps[0].agent = None;
    let p = aurora_registry::snapshot::ActivePackage {
        manifest: m,
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    let compiled = aurora_registry::snapshot::compile(&[p], &[], &[], 1).unwrap();
    let snap: Value = serde_json::from_slice(&compiled.json).unwrap();
    let inst = Uuid::now_v7();
    let mut c = conn(&w, "gitlab", "gl", None);
    c.instance_id = Some(inst);
    seed(db.pool(), &w, &c, "gitlab").await;
    let creds = json!({ "access_token": CONNECTION_TOKEN }).to_string();
    let (env, ..) = start_via(
        w,
        snap,
        &[("gl", creds.as_str())],
        move |w| {
            let asked = rule(
                "uploads",
                "allow",
                json!([{"type": "connection", "id": c.id, "tools": ["git_lfs_push"]}]),
                true,
            );
            let mut r = granted(c)(w);
            // The first rule that matches decides.
            r.ws.rules.insert(0, asked);
            r.instances
                .push(instance_row_at(inst, "gitlab", HOST, None));
            r
        },
        Some(server_ca),
        Some(pool),
        None,
        true,
        Some(egress.to_string()),
    )
    .await;
    let sandbox = start_sandbox(&image, &env).await;

    // A normal clone, nothing set up by the agent: the real file, not a pointer.
    let url = format!("{public}/group/demo.git");
    let cloned = sandbox
        .sh(&format!("{TRACE}; git clone {url} demo 2>&1"))
        .await;
    if !cloned.status.success() {
        env.log.flush().await;
        for r in env.rows.lock().unwrap().iter() {
            println!("{r:?}");
        }
        println!("{:#?}", server.requests());
    }
    assert!(cloned.status.success(), "{}", said(&cloned));
    assert_never_received(&said(&cloned));
    let got = sandbox.ok("cat demo/big.bin").await;
    assert_eq!(got.as_bytes(), content, "the clone holds a pointer file");

    // A new LFS object: held until approved, refused when denied, sent when approved.
    let added = "another large file, pushed from the sandbox";
    sandbox
        .ok(&format!(
            "cd demo && printf '%s' '{added}' > new.bin && git add new.bin && git commit -qm add"
        ))
        .await;
    let push = &format!("{TRACE}; cd demo && git push origin main 2>&1");
    let ws = w.ws;
    let mut seen: Vec<Uuid> = Vec::new();
    let (denied, ()) = tokio::join!(sandbox.sh(push), async {
        let id = pending(db.pool(), ws, &seen).await;
        assert!(!server.has_lfs_object(added.as_bytes()), "sent unapproved");
        sqlx::query("UPDATE approvals SET status='denied', decided_at=now() WHERE id=$1")
            .bind(id)
            .execute(db.pool())
            .await
            .unwrap();
        seen.push(id);
    });
    assert!(!denied.status.success(), "{}", said(&denied));
    assert!(
        !server.has_lfs_object(added.as_bytes()),
        "sent though denied"
    );

    let pushed = sandbox.approving(push, db.pool(), ws, &mut seen).await;
    assert_never_received(&said(&pushed));
    assert!(
        server.has_lfs_object(added.as_bytes()),
        "the object was not uploaded"
    );
    let asked = approvals(db.pool()).await;
    println!("approvals: {asked:?}");
    assert!(
        asked.iter().all(|a| a.2.as_deref() == Some("git_lfs_push")),
        "{asked:?}"
    );
    // The object itself was asked about before it was sent.
    assert!(
        asked.iter().any(|a| a.0 == "PUT" && a.1 == "approved"),
        "{asked:?}"
    );

    // The lock requests as this `git-lfs` writes them pass the tools' checks; a release by
    // force is asked about as its own tool.
    let locking = "cd demo && git lfs lock new.bin && git lfs locks && git lfs unlock new.bin \
                   && git lfs lock new.bin && git lfs unlock --force new.bin 2>&1";
    let locked = sandbox.approving(locking, db.pool(), ws, &mut seen).await;
    println!("{}", said(&locked));
    assert!(said(&locked).contains("new.bin"));
    let released: Vec<bool> = server
        .requests()
        .iter()
        .filter(|r| r.target.ends_with("/unlock"))
        .map(|r| serde_json::from_slice::<Value>(&r.body).unwrap()["force"] == true)
        .collect();
    assert_eq!(released, [false, true]);
    let asked = approvals(db.pool()).await;
    println!("approvals: {asked:?}");
    assert!(
        asked
            .iter()
            .any(|a| a.2.as_deref() == Some("git_lfs_force_unlock")),
        "{asked:?}"
    );

    // Every git and LFS request reached the server with the connection's credential, which the
    // gateway added: not the one the batch answer offered.
    let sent = format!(
        "Basic {}",
        STANDARD.encode(format!("oauth2:{CONNECTION_TOKEN}"))
    );
    for r in server
        .requests()
        .iter()
        .filter(|r| !r.target.starts_with("/api/"))
    {
        assert_eq!(r.authorization.as_deref(), Some(sent.as_str()), "{r:?}");
    }

    // No credential stays in the sandbox: not in git's configuration, a credential store, the
    // environment, or any file the agent can read (the repository's and git-lfs's logs included).
    let config = sandbox
        .ok("cd demo && git config --list --show-origin --show-scope")
        .await;
    println!("{config}");
    for key in ["credential.", "extraheader", "authorization"] {
        assert!(
            !config.to_ascii_lowercase().contains(key),
            "{key}: {config}"
        );
    }
    let lfs_env = sandbox.ok("cd demo && git lfs env && env").await;
    println!("{lfs_env}");
    assert!(!lfs_env.to_ascii_lowercase().contains("authorization"));
    sandbox
        .ok("test ! -e ~/.git-credentials && test ! -e ~/.netrc && test ! -e ~/.config/git/credentials")
        .await;
    let needles = [
        CONNECTION_TOKEN.to_owned(),
        STANDARD.encode(format!("oauth2:{CONNECTION_TOKEN}")),
        ANSWER_CREDENTIAL.to_owned(),
    ];
    // The files that hold `needle`, among all the agent can read (`-s`: the others are root's).
    let holding = |needle: String| {
        let sandbox = &sandbox;
        async move {
            let o = sandbox
                .sh(&format!(
                    "grep -rls -e '{needle}' /workspace /tmp /run/aurora; true"
                ))
                .await;
            assert!(o.status.success(), "{}", said(&o));
            said(&o)
        }
    };
    // The search does find what is there.
    assert!(holding(HOST.to_owned()).await.contains("demo/.git/config"));
    for needle in needles {
        assert!(!lfs_env.contains(&needle) && !config.contains(&needle));
        assert_eq!(holding(needle.clone()).await, "", "{needle}");
    }
    println!(
        "{}",
        sandbox
            .ok("cd demo && ls -A ~ .git .git/lfs; cat .git/config")
            .await
    );
}
