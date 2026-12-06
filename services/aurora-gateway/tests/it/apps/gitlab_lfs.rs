//! Git LFS on the shipped GitLab package: the batch, object and lock requests are the
//! routes of Read code (downloads) and Change code (uploads and locks; the force release is
//! Delete or overwrite's), the batch body's `operation` picks the one, and
//! the batch answer reaches the caller without the credential GitLab puts in it.

use super::*;
use base64::engine::general_purpose::STANDARD;

const LFS: &str = "Content-Type: application/vnd.git-lfs+json; charset=utf-8\r\n";
const OID: &str = "4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393";
const DOWNLOAD: &str = r#"{"operation":"download","transfers":["basic"],"ref":{"name":"refs/heads/main"},"objects":[{"oid":"4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393","size":5}],"hash_algo":"sha256"}"#;
const UPLOAD: &str = r#"{"operation":"upload","transfers":["basic"],"ref":{"name":"refs/heads/main"},"objects":[{"oid":"4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393","size":5}],"hash_algo":"sha256"}"#;
const BATCH: &str = "/group/sub/demo.git/info/lfs/objects/batch";

/// What GitLab's LFS token looks like in a batch answer (never a value of Aurora's).
const LFS_TOKEN: &str = "TEZTLVRPS0VOLUZST00tR0lUTEFC";

/// The batch answer as GitLab shapes it, credential included, with members GitLab does not
/// send. A repository named `notjson.git` answers something that is no JSON.
pub(super) fn batch_answer(path: &str, body: &[u8]) -> Response<Full<Bytes>> {
    if path.contains("/notjson.git/") {
        return Response::new(Full::new(Bytes::from(format!(
            "<html>Authorization: Basic {LFS_TOKEN}</html>"
        ))));
    }
    let auth = format!("Basic {LFS_TOKEN}");
    let upload = serde_json::from_slice::<Value>(body).is_ok_and(|v| v["operation"] == "upload");
    let base = "https://gitlab.example.org/group/sub/demo.git/gitlab-lfs/objects";
    let actions = if upload {
        json!({"upload": {"href": format!("{base}/{OID}/5"), "header": {
            "Authorization": auth, "Content-Type": "application/octet-stream",
            "Transfer-Encoding": "chunked", "X-Extra": LFS_TOKEN}}})
    } else {
        json!({"download": {"href": format!("{base}/{OID}"), "header": {"Authorization": auth}}})
    };
    let answer = json!({
        "objects": [{"oid": OID, "size": 5, "authenticated": true, "actions": actions,
                     "extra": {"Authorization": auth}}],
        "header": {"Authorization": auth}
    });
    let mut r = Response::new(Full::new(Bytes::from(answer.to_string())));
    for (name, value) in [
        ("content-type", "application/vnd.git-lfs+json".to_owned()),
        ("cache-control", "no-store".to_owned()),
        ("x-request-id", "req-1".to_owned()),
        ("set-cookie", format!("_gitlab_session={LFS_TOKEN}; path=/")),
        ("lfs-authenticate", auth.clone()),
        ("x-gitlab-meta", LFS_TOKEN.to_owned()),
    ] {
        r.headers_mut().insert(name, value.parse().unwrap());
    }
    r
}

/// A reduced answer keeps only the headers a client reads the body by: no cookie and nothing
/// else the server sets, any of which could carry what the body no longer does.
#[tokio::test]
async fn gitlab_lfs_a_reduced_answer_keeps_only_the_headers_it_needs() {
    let env = shipped_gitlab().await;
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, DOWNLOAD).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let head = r.head.to_ascii_lowercase();
    for kept in [
        "content-type: application/vnd.git-lfs+json",
        "cache-control: no-store",
        "x-request-id: req-1",
        "date: ",
    ] {
        assert!(head.contains(kept), "{kept}: {}", r.head);
    }
    for gone in [
        "set-cookie",
        "lfs-authenticate",
        "x-gitlab-meta",
        "_gitlab_session",
    ] {
        assert!(!head.contains(gone), "{gone}: {}", r.head);
    }
    assert!(!r.head.contains(LFS_TOKEN), "{}", r.head);
}

/// The requests of one push and one fetch besides the batch, as `(write, method, path, body)`.
fn lfs_requests() -> Vec<(bool, &'static str, String, &'static str)> {
    let repo = "/group/sub/demo.git";
    vec![
        (false, "GET", format!("{repo}/gitlab-lfs/objects/{OID}"), ""),
        (
            false,
            "GET",
            format!("{repo}/gitlab-lfs/objects/{OID}/5"),
            "",
        ),
        (
            false,
            "GET",
            format!("{repo}/info/lfs/locks?path=a.bin&limit=100"),
            "",
        ),
        (
            true,
            "PUT",
            format!("{repo}/gitlab-lfs/objects/{OID}/5"),
            "bytes",
        ),
        (
            true,
            "POST",
            format!("{repo}/info/lfs/objects/verify"),
            r#"{"oid":"4d7a","size":5}"#,
        ),
        (
            true,
            "POST",
            format!("{repo}/info/lfs/locks"),
            r#"{"path":"a.bin","ref":{"name":"refs/heads/main"}}"#,
        ),
        // Asks which locks are whose, before a push: a read.
        (
            false,
            "POST",
            format!("{repo}/info/lfs/locks/verify"),
            r#"{"limit":100,"ref":{"name":"refs/heads/main"}}"#,
        ),
        (
            true,
            "POST",
            format!("{repo}/info/lfs/locks/17/unlock"),
            r#"{"force":false}"#,
        ),
    ]
}

fn headers_for(body: &str) -> &'static str {
    if body.starts_with('{') { LFS } else { "" }
}

fn basic() -> String {
    format!("authorization: Basic {}", STANDARD.encode("oauth2:GLTOKEN"))
}

fn reason(r: &Reply) -> String {
    serde_json::from_str::<Value>(&r.body).map_or(String::new(), |v| {
        v["error"]["details"]["reason"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    })
}

#[tokio::test]
async fn gitlab_lfs_a_read_grant_fetches_and_never_uploads() {
    let env = shipped_gitlab_granting(true).await;
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, DOWNLOAD).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, UPLOAD).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "blocked_by_policy", "{}", r.body);
    for (write, method, path, body) in lfs_requests() {
        let r = send_host_with(&env, method, "localhost", &path, headers_for(body), body).await;
        if write {
            assert_eq!(r.status, 403, "{method} {path}: {}", r.body);
            assert_eq!(r.code(), "blocked_by_policy", "{method} {path}");
        } else {
            assert_eq!(r.status, 200, "{method} {path}: {}", r.body);
            assert!(r.body.contains(&basic()), "{method} {path}: {}", r.body);
        }
    }
}

#[tokio::test]
async fn gitlab_lfs_a_full_grant_sends_every_lfs_request_with_the_connections_credential() {
    let env = shipped_gitlab().await;
    for (_, method, path, body) in lfs_requests() {
        let extra = format!("{}Authorization: Basic {LFS_TOKEN}\r\n", headers_for(body));
        let r = send_host_with(&env, method, "localhost", &path, &extra, body).await;
        assert_eq!(r.status, 200, "{method} {path}: {}", r.body);
        assert!(r.body.contains(&basic()), "{method} {path}: {}", r.body);
        assert!(!r.body.contains(LFS_TOKEN), "{method} {path}: {}", r.body);
    }
    // Nothing else under these paths is an operation.
    for (method, path) in [
        (
            "DELETE",
            format!("/group/demo.git/gitlab-lfs/objects/{OID}"),
        ),
        ("PUT", format!("/group/demo.git/gitlab-lfs/objects/{OID}")),
        (
            "PUT",
            format!("/group/demo.git/gitlab-lfs/objects/{OID}/5/authorize"),
        ),
        ("POST", "/group/demo.git/info/lfs/objects".to_owned()),
        ("DELETE", "/group/demo.git/info/lfs/locks/17".to_owned()),
        ("GET", "/group/demo/info/lfs/locks".to_owned()),
        // Under `/-/` are GitLab's own pages, whatever the path ends with.
        (
            "PUT",
            format!("/g/r/-/update/main/x.git/gitlab-lfs/objects/{OID}/1"),
        ),
        ("POST", "/g/r/-/x.git/info/lfs/locks".to_owned()),
        ("GET", format!("/g/r/%2D/x.git/gitlab-lfs/objects/{OID}")),
        ("GET", "/api/v4/projects/demo.git/info/lfs/locks".to_owned()),
    ] {
        let r = send_host(&env, method, "localhost", &path).await;
        assert_eq!(r.status, 403, "{method} {path}: {}", r.body);
        assert_eq!(
            reason(&r),
            "app_untooled_blocked",
            "{method} {path}: {}",
            r.body
        );
    }
}

#[tokio::test]
async fn gitlab_lfs_a_batch_without_exactly_one_known_operation_is_refused() {
    let bodies = [
        r#"{"objects":[]}"#,
        r#"{"operation":"download","operation":"upload","objects":[]}"#,
        r#"{"operation":"download","operation":"download","objects":[]}"#,
        r#"{"operation":"verify","objects":[]}"#,
        r#"{"operation":"Upload","objects":[]}"#,
        r#"{"operation":["upload"],"objects":[]}"#,
        r#"{"Operation":"download","objects":[]}"#,
        r#"{"operation":"download","Operation":"upload","objects":[]}"#,
        r#"{"operation":"download","objects":[{"oid":"a","oid":"b","size":1}]}"#,
        r#"[{"operation":"download"}]"#,
        "",
    ];
    for read_only in [true, false] {
        let env = shipped_gitlab_granting(read_only).await;
        for body in bodies {
            let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, body).await;
            assert_eq!(r.status, 403, "{read_only} {body}: {}", r.body);
            assert_eq!(
                reason(&r),
                "app_untooled_blocked",
                "{read_only} {body}: {}",
                r.body
            );
        }
        // A server that reads the body as a form, or the address before the body, could read
        // another operation than the one that picked the tool.
        let form = "Content-Type: application/x-www-form-urlencoded\r\n";
        let shadow = r#"{"operation":"download","x":"&operation=upload&"}"#;
        for extra in [form, "", "Content-Type: text/plain\r\n"] {
            let r = send_host_with(&env, "POST", "localhost", BATCH, extra, shadow).await;
            assert_eq!(r.status, 403, "{read_only} {extra}: {}", r.body);
            assert_eq!(
                r.code(),
                "tool_body_refused",
                "{read_only} {extra}: {}",
                r.body
            );
        }
        // A body that is no JSON, sent as Git LFS's JSON, is refused by the app's own check of
        // what it is never sent.
        for body in [
            r#"operation=upload"#,
            r#"{"operation":"download"} {"operation":"upload"}"#,
        ] {
            let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, body).await;
            assert_eq!(r.status, 403, "{read_only} {body}: {}", r.body);
            assert_eq!(
                r.code(),
                "request_input_refused",
                "{read_only} {body}: {}",
                r.body
            );
        }
        let path = format!("{BATCH}?operation=upload");
        let r = send_host_with(&env, "POST", "localhost", &path, LFS, DOWNLOAD).await;
        assert_eq!(r.status, 403, "{read_only}: {}", r.body);
        assert_eq!(r.code(), "tool_query_refused", "{read_only}: {}", r.body);
    }
}

/// A batch whose operation cannot be read could be either tool: refused whatever credential
/// wins, so that a rule naming one of the two is never stepped around.
#[tokio::test]
async fn gitlab_lfs_an_unreadable_batch_is_refused_under_a_secret_too() {
    let env = gitlab_with_a_secret().await;
    for body in [
        r#"{"operation":"download","operation":"upload","objects":[]}"#,
        r#"{"objects":[]}"#,
        r#"{"operation":"verify","objects":[]}"#,
    ] {
        let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, body).await;
        assert_eq!(r.status, 403, "{body}: {}", r.body);
        assert_eq!(reason(&r), "app_untooled_blocked", "{body}: {}", r.body);
    }
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, DOWNLOAD).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!r.body.contains(LFS_TOKEN), "{}", r.body);
}

/// The shipped GitLab package with no connection: a generic secret on the instance host.
async fn gitlab_with_a_secret() -> Env {
    let path = format!(
        "{}/../../plugins/builtin/gitlab/plugin.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut m = aurora_registry::Manifest::parse(&std::fs::read_to_string(&path).unwrap(), "9.9.9")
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
    let (env, ..) = start(snap, &[("s1", "sek")], |w| {
        let s = SecretMetaRow {
            id: Uuid::now_v7(),
            workspace_id: Some(w.ws),
            name: "gen".into(),
            kind: "generic".into(),
            llm_provider: None,
            llm_auth_mode: None,
            llm_endpoint_id: None,
            host_pattern: "localhost".into(),
            path_pattern: None,
            injection: json!({"kind": "bearer"}),
            value_ref: SecretRef::ext("mem", "s1", None, "1").unwrap().to_column(),
            value_version: 1,
            origin: None,
        };
        let mut r = Rows::default();
        r.ws.default_action = "block".into();
        r.ws.rules.push(rule(
            "g",
            "allow",
            json!([{"type":"secret","id":s.id}]),
            false,
        ));
        r.secrets.push(s);
        r.instances
            .push(instance_row_at(Uuid::now_v7(), "gitlab", "localhost", None));
        r
    })
    .await;
    env
}

#[tokio::test]
async fn gitlab_lfs_a_grant_without_the_lfs_tools_sends_none_of_it() {
    // (2.0.0) LFS is part of Read code (downloads) and Change code (uploads and locks): a grant
    // of Look up only sends none of it, and one of Read code sends no upload and no lock.
    let env = shipped_gitlab_with_tools(&["look_up"], false).await;
    let batches = [
        ("POST", BATCH.to_owned(), DOWNLOAD),
        ("POST", BATCH.to_owned(), UPLOAD),
    ];
    let others = lfs_requests().into_iter().map(|(_, m, p, b)| (m, p, b));
    for (method, path, body) in batches.into_iter().chain(others) {
        let r = send_host_with(&env, method, "localhost", &path, headers_for(body), body).await;
        assert_eq!(r.status, 403, "{method} {path}: {}", r.body);
        assert_eq!(r.code(), "blocked_by_policy", "{method} {path}");
    }
    let env = shipped_gitlab_with_tools(&["read_code"], false).await;
    let r = send_host(
        &env,
        "GET",
        "localhost",
        "/group/demo.git/info/refs?service=git-upload-pack",
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, DOWNLOAD).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, UPLOAD).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "blocked_by_policy", "{}", r.body);
}

#[tokio::test]
async fn gitlab_lfs_an_upload_follows_the_ask_setting_of_its_tool() {
    let env = shipped_gitlab_with_tools(&["change_code"], true).await;
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, UPLOAD).await;
    // No approval store in this harness: a request that must be asked about is not sent.
    assert_eq!(r.code(), "approval_store_unavailable", "{}", r.body);
    assert!(!r.body.contains(LFS_TOKEN), "{}", r.body);
}

const UNLOCK: &str = "/group/sub/demo.git/info/lfs/locks/17/unlock";
const FORCE: &str = r#"{"force":true,"ref":{"name":"refs/heads/main"}}"#;

/// Releasing a lock by force breaks another person's lock: it asks even under a full grant,
/// the push tool does not cover it, and only a grant that names it sends it unasked.
#[tokio::test]
async fn gitlab_lfs_a_release_by_force_asks_even_under_a_full_grant() {
    let env = shipped_gitlab().await;
    let r = send_host_with(&env, "POST", "localhost", UNLOCK, LFS, FORCE).await;
    // No approval store in this harness: a request that must be asked about is not sent.
    assert_eq!(r.code(), "approval_store_unavailable", "{}", r.body);
    for body in [r#"{"force":false}"#, "{}"] {
        let r = send_host_with(&env, "POST", "localhost", UNLOCK, LFS, body).await;
        assert_eq!(r.status, 200, "{body}: {}", r.body);
    }
    for body in [
        r#"{"force":"true"}"#,
        r#"{"force":null}"#,
        r#"{"force":false,"force":true}"#,
        r#"{"force":false,"Force":true}"#,
    ] {
        let r = send_host_with(&env, "POST", "localhost", UNLOCK, LFS, body).await;
        assert_eq!(r.status, 403, "{body}: {}", r.body);
        assert_eq!(reason(&r), "app_untooled_blocked", "{body}: {}", r.body);
    }
    let query = format!("{UNLOCK}?force=true");
    let r = send_host_with(&env, "POST", "localhost", &query, LFS, "{}").await;
    assert_eq!(r.code(), "tool_query_refused", "{}", r.body);

    for tools in [&["change_code"][..], &["read_code", "run_pipelines"][..]] {
        let env = shipped_gitlab_with_tools(tools, false).await;
        let r = send_host_with(&env, "POST", "localhost", UNLOCK, LFS, FORCE).await;
        assert_eq!(r.code(), "blocked_by_policy", "{tools:?}: {}", r.body);
    }
    // A grant that names Delete or overwrite sends it unasked.
    let env = shipped_gitlab_with_tools(&["delete_or_overwrite"], false).await;
    let r = send_host_with(&env, "POST", "localhost", UNLOCK, LFS, FORCE).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.contains(&basic()), "{}", r.body);
    let r = send_host_with(&env, "POST", "localhost", UNLOCK, LFS, r#"{"force":false}"#).await;
    assert_eq!(r.code(), "blocked_by_policy", "{}", r.body);
}

/// Under a `-` segment are GitLab's own routes: a path there that ends like a git operation is
/// no git tool, and is refused, under a grant of the whole connection and under a secret.
#[tokio::test]
async fn gitlab_lfs_a_git_path_under_a_dash_segment_is_refused() {
    for env in [shipped_gitlab().await, gitlab_with_a_secret().await] {
        for (method, path) in [
            ("POST", "/g/r/-/x.git/git-upload-pack"),
            ("POST", "/g/r/-/x.git/git-receive-pack"),
            ("GET", "/g/-/x.git/info/refs?service=git-upload-pack"),
        ] {
            let r = send_host(&env, method, "localhost", path).await;
            assert_eq!(r.status, 403, "{method} {path}: {}", r.body);
            assert_eq!(
                reason(&r),
                "app_untooled_blocked",
                "{method} {path}: {}",
                r.body
            );
        }
    }
}

/// A grant of the named tools of the connection (asked about when `ask`), the rest blocked.
async fn shipped_gitlab_with_tools(tools: &[&'static str], ask: bool) -> Env {
    let path = format!(
        "{}/../../plugins/builtin/gitlab/plugin.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut m = aurora_registry::Manifest::parse(&std::fs::read_to_string(&path).unwrap(), "9.9.9")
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
    let tools = tools.to_vec();
    let (env, ..) = start(snap, &[("gl", r#"{"access_token":"GLTOKEN"}"#)], move |w| {
        let mut c = conn(w, "gitlab", "gl", None);
        c.instance_id = Some(inst);
        let mut r = Rows::default();
        r.ws.rules.push(rule(
            "grant",
            "allow",
            json!([{"type": "connection", "id": c.id, "tools": tools}]),
            ask,
        ));
        r.ws.rules.push(rule(
            "rest",
            "block",
            json!([{"type": "connection", "id": c.id}]),
            false,
        ));
        r.conns.push(c);
        r.instances
            .push(instance_row_at(inst, "gitlab", "localhost", None));
        r
    })
    .await;
    env
}

/// GitLab's batch answer carries a credential for the object requests. The caller gets the
/// hrefs and the headers a transfer needs, and no credential, whoever asks.
#[tokio::test]
async fn gitlab_lfs_a_batch_answer_carries_no_credential() {
    for read_only in [true, false] {
        let env = shipped_gitlab_granting(read_only).await;
        let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, DOWNLOAD).await;
        assert_eq!(r.status, 200, "{}", r.body);
        assert!(!r.body.contains(LFS_TOKEN), "{}", r.body);
        assert!(!r.body.contains("Authorization"), "{}", r.body);
        let v: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(
            v,
            json!({"objects": [{"oid": OID, "size": 5, "authenticated": true, "actions": {
                "download": {
                    "href": format!("https://gitlab.example.org/group/sub/demo.git/gitlab-lfs/objects/{OID}")}}}]}),
        );
    }
    let env = shipped_gitlab().await;
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, UPLOAD).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!r.body.contains(LFS_TOKEN), "{}", r.body);
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(
        v["objects"][0]["actions"]["upload"]["header"],
        json!({"Content-Type": "application/octet-stream", "Transfer-Encoding": "chunked"}),
    );
    let r = send_host_with(
        &env,
        "POST",
        "localhost",
        "/group/notjson.git/info/lfs/objects/batch",
        LFS,
        DOWNLOAD,
    )
    .await;
    assert_eq!(r.status, 502, "{}", r.body);
    assert_eq!(r.code(), "tool_response_unprojectable", "{}", r.body);
    assert!(!r.body.contains(LFS_TOKEN), "{}", r.body);
}

// ---------------------------------------------------------------- real git and git-lfs

/// A plain TCP port that carries every connection into the gateway's TLS proxy listener, for
/// clients (`git`, `git-lfs`) that are pointed at an `http://` proxy.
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

struct Client {
    home: std::path::PathBuf,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

impl Client {
    async fn new(proxy: SocketAddr) -> Self {
        let home = std::env::temp_dir().join(format!("aurora-lfs-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("gitconfig"),
            format!(
                "[user]\n\tname = Test\n\temail = test@example.com\n[http]\n\tproxy = http://agent:{TOKEN}@{proxy}\n\tproxyAuthMethod = basic\n[init]\n\tdefaultBranch = main\n"
            ),
        )
        .unwrap();
        let c = Self { home };
        c.git(".", &["lfs", "install", "--skip-repo"]).await;
        c
    }

    /// Runs `git args` in `dir` (under the client's home); panics with its output on failure.
    async fn git(&self, dir: &str, args: &[&str]) -> String {
        let mut c = tokio::process::Command::new("git");
        c.args(args)
            .current_dir(self.home.join(dir))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.home.join("gitconfig"))
            .env("GIT_TERMINAL_PROMPT", "0")
            .kill_on_drop(true);
        let out = tokio::time::timeout(Duration::from_secs(60), c.output())
            .await
            .unwrap_or_else(|_| panic!("git {args:?} timed out"))
            .expect("git runs");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "git {args:?}: {said}");
        said
    }
}

/// The shipped GitLab package with a full grant of a connection whose token is `token`, and a
/// rule that names the release of a lock by force, on a registered instance `localhost`.
async fn gitlab_with_token(token: &str) -> Env {
    let path = format!(
        "{}/../../plugins/builtin/gitlab/plugin.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut m = aurora_registry::Manifest::parse(&std::fs::read_to_string(&path).unwrap(), "9.9.9")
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
    let creds = json!({ "access_token": token }).to_string();
    let (env, ..) = start(snap, &[("gl", creds.as_str())], move |w| {
        let mut c = conn(w, "gitlab", "gl", None);
        c.instance_id = Some(inst);
        let named = allow_conn(&c, Some(vec!["delete_or_overwrite"]));
        // Before the grant of the whole connection: the first rule that matches decides.
        let mut r = granted(c)(w);
        r.ws.rules.insert(0, named);
        r.instances
            .push(instance_row_at(inst, "gitlab", "localhost", None));
        r
    })
    .await;
    env
}

/// The real check against a **throwaway** GitLab CE whose external address is
/// `http://localhost.:<port>` (it creates a project). Not a CI job.
///
/// ```sh
/// AURORA_GITLAB_CE_URL=http://localhost.:4636 AURORA_GITLAB_CE_ADMIN_TOKEN=… \
///   scripts/dev/test.sh <lane> rust -p aurora-gateway -E 'test(/gitlab_lfs_ce/)' \
///   --run-ignored only --no-capture
/// ```
#[tokio::test]
#[ignore = "needs a throwaway GitLab CE (AURORA_GITLAB_CE_URL, AURORA_GITLAB_CE_ADMIN_TOKEN)"]
async fn gitlab_lfs_ce_a_clone_and_a_push_with_lfs_files_work_through_the_gateway() {
    let public = std::env::var("AURORA_GITLAB_CE_URL").expect("AURORA_GITLAB_CE_URL");
    let token = std::env::var("AURORA_GITLAB_CE_ADMIN_TOKEN").expect("admin token");
    let direct = public.replace("localhost.", "localhost");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let name = format!("lfs-{}", Uuid::now_v7().simple());
    let made = http
        .post(format!("{direct}/api/v4/projects"))
        .header("private-token", &token)
        .json(&json!({"name": name, "initialize_with_readme": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(made.status(), 201, "{}", made.text().await.unwrap());
    let project: Value = made.json().await.unwrap();
    let url = project["http_url_to_repo"].as_str().unwrap().to_owned();
    assert!(
        url.starts_with(&public),
        "{url}: set external_url to {public}"
    );

    let env = gitlab_with_token(&token).await;
    let proxy = plain_proxy(env.proxy).await;
    let client = Client::new(proxy).await;
    client.git(".", &["clone", "-q", &url, "one"]).await;
    let content = format!("one large file of {name}\n").into_bytes();
    std::fs::write(
        client.home.join("one/.gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();
    std::fs::write(client.home.join("one/big.bin"), &content).unwrap();
    client.git("one", &["add", "."]).await;
    client.git("one", &["commit", "-q", "-m", "lfs"]).await;
    client.git("one", &["push", "-q", "origin", "HEAD"]).await;
    client.git("one", &["lfs", "lock", "big.bin"]).await;
    let locks = client.git("one", &["lfs", "locks"]).await;
    assert!(locks.contains("big.bin"), "{locks}");
    client.git("one", &["lfs", "unlock", "big.bin"]).await;

    client.git(".", &["clone", "-q", &url, "two"]).await;
    assert_eq!(
        std::fs::read(client.home.join("two/big.bin")).unwrap(),
        content
    );

    // The same download batch, asked of GitLab and through the gateway.
    let oid = client.git("two", &["lfs", "ls-files", "--long"]).await;
    let oid = oid.split_whitespace().next().unwrap().to_owned();
    let batch = json!({"operation": "download", "transfers": ["basic"],
                       "objects": [{"oid": oid, "size": content.len()}]})
    .to_string();
    let address = format!("{url}/info/lfs/objects/batch");
    let ask = |http: reqwest::Client, address: String| {
        let batch = batch.clone();
        let token = token.clone();
        async move {
            let r = http
                .post(address)
                .basic_auth("oauth2", Some(token))
                .header("accept", "application/vnd.git-lfs+json")
                .header("content-type", "application/vnd.git-lfs+json")
                .body(batch)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            r.json::<Value>().await.unwrap()
        }
    };
    let raw = ask(http.clone(), address.replace("localhost.", "localhost")).await;
    let header = &raw["objects"][0]["actions"]["download"]["header"];
    let sent = header["Authorization"].as_str().unwrap_or_default();
    println!(
        "GitLab's own answer: download header names {:?}, Authorization is {}",
        header.as_object().map(|o| o.keys().collect::<Vec<_>>()),
        sent.split(' ').next().unwrap_or("absent")
    );
    assert!(
        sent.starts_with("Basic "),
        "GitLab put no Authorization header"
    );
    let echoed = sent == format!("Basic {}", STANDARD.encode(format!("oauth2:{token}")));
    println!("it repeats the request's own header: {echoed}");
    let through = reqwest::Client::builder()
        .proxy(
            reqwest::Proxy::http(format!("http://{proxy}"))
                .unwrap()
                .basic_auth("agent", TOKEN),
        )
        .build()
        .unwrap();
    let reduced = ask(through, address.clone()).await;
    let text = reduced.to_string();
    assert!(!text.contains("Authorization"), "{text}");
    assert!(
        !text.contains(sent.trim_start_matches("Basic ")),
        "a credential passed"
    );
    assert!(
        reduced["objects"][0]["actions"]["download"]["href"].is_string(),
        "{text}"
    );

    // Why the answer is reduced: the credential GitLab puts in a download answer to a token
    // that may only read can upload, which the token itself cannot.
    let me: Value = http
        .get(format!("{direct}/api/v4/user"))
        .header("private-token", &token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let made = http
        .post(format!(
            "{direct}/api/v4/users/{}/personal_access_tokens",
            me["id"]
        ))
        .header("private-token", &token)
        .json(&json!({"name": name, "scopes": ["read_repository"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(made.status(), 201, "{}", made.text().await.unwrap());
    let made: Value = made.json().await.unwrap();
    let reader = made["token"].as_str().unwrap().to_owned();
    let new = format!("an object nobody pushed, {name}");
    let new_oid = lfs_oid(new.as_bytes());
    let upload = json!({"operation": "upload",
                        "objects": [{"oid": new_oid, "size": new.len()}]})
    .to_string();
    let batch_as = |authorization: String, body: String| {
        http.post(address.replace("localhost.", "localhost"))
            .header("authorization", authorization)
            .header("accept", "application/vnd.git-lfs+json")
            .header("content-type", "application/vnd.git-lfs+json")
            .body(body)
            .send()
    };
    let basic = format!("Basic {}", STANDARD.encode(format!("oauth2:{reader}")));
    let download: Value = batch_as(basic.clone(), batch.clone())
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let answered = download["objects"][0]["actions"]["download"]["header"]["Authorization"]
        .as_str()
        .expect("a credential in the download answer")
        .to_owned();
    let refused = batch_as(basic, upload.clone()).await.unwrap();
    assert_eq!(
        refused.status(),
        403,
        "the read token itself uploads nothing"
    );
    let granted = batch_as(answered, upload).await.unwrap();
    assert_eq!(
        granted.status(),
        200,
        "the answer's credential asks to upload"
    );
    let granted: Value = granted.json().await.unwrap();
    let action = &granted["objects"][0]["actions"]["upload"];
    let put = http
        .put(
            action["href"]
                .as_str()
                .unwrap()
                .replace("localhost.", "localhost"),
        )
        .header(
            "authorization",
            action["header"]["Authorization"].as_str().unwrap(),
        )
        .header("content-type", "application/octet-stream")
        .body(new)
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), 200, "the answer's credential uploads");
    println!("a read_repository token: upload 403; with its download answer's credential: 200");

    // The same read token behind the gateway: its download answer carries no credential.
    let env = gitlab_with_token(&reader).await;
    let proxy = plain_proxy(env.proxy).await;
    let through = reqwest::Client::builder()
        .proxy(
            reqwest::Proxy::http(format!("http://{proxy}"))
                .unwrap()
                .basic_auth("agent", TOKEN),
        )
        .build()
        .unwrap();
    let r = through
        .post(address)
        .header("accept", "application/vnd.git-lfs+json")
        .header("content-type", "application/vnd.git-lfs+json")
        .body(batch.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers().get("set-cookie").is_none(), "{:?}", r.headers());
    let text = r.text().await.unwrap();
    assert!(!text.contains("Authorization"), "{text}");
    assert!(text.contains("\"href\""), "{text}");
}

/// The object id of `content`.
fn lfs_oid(content: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(content)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `git` and `git-lfs` themselves, through the gateway, against a git server that puts a
/// credential in its batch answers and wants the connection's on every request: a clone
/// downloads the LFS file and a push uploads one, with no credential from the answer.
#[tokio::test]
async fn gitlab_lfs_git_clones_and_pushes_through_the_gateway() {
    assert!(
        std::process::Command::new("git-lfs")
            .arg("version")
            .output()
            .is_ok_and(|o| o.status.success()),
        "this test runs the real `git-lfs`; install it"
    );
    let server = aurora_testkit::git_server::GitServer::start().await;
    server.add_repo("group/demo.git");
    // `localhost.` is the instance's host to the gateway, and not a name git-lfs keeps from
    // its proxy.
    let port = server.base().rsplit(':').next().unwrap().to_owned();
    let public = format!("http://localhost.:{port}");
    server.serve_lfs(&public);
    server.require_token("oauth2", "GLTOKEN");
    let content = b"the content of a large file\n";
    let pointer = server.add_lfs_object(content);
    server.commit(
        "group/demo.git",
        "main",
        &[
            aurora_testkit::git_server::Change::Put(
                ".gitattributes".into(),
                b"*.bin filter=lfs diff=lfs merge=lfs -text\n".to_vec(),
            ),
            aurora_testkit::git_server::Change::Put("big.bin".into(), pointer.into_bytes()),
        ],
    );
    let env = gitlab_with_token("GLTOKEN").await;
    let client = Client::new(plain_proxy(env.proxy).await).await;
    let url = format!("{public}/group/demo.git");
    client.git(".", &["clone", "-q", &url, "demo"]).await;
    assert_eq!(
        std::fs::read(client.home.join("demo/big.bin")).unwrap(),
        content
    );

    let added = b"another large file, pushed\n";
    std::fs::write(client.home.join("demo/new.bin"), added).unwrap();
    client.git("demo", &["add", "new.bin"]).await;
    client.git("demo", &["commit", "-q", "-m", "add"]).await;
    client.git("demo", &["push", "-q", "origin", "main"]).await;
    assert!(server.has_lfs_object(added), "the object was uploaded");
    // The lock requests as `git-lfs` itself writes them pass the tools' checks.
    client.git("demo", &["lfs", "lock", "new.bin"]).await;
    let locks = client.git("demo", &["lfs", "locks"]).await;
    assert!(locks.contains("new.bin"), "{locks}");
    client.git("demo", &["lfs", "unlock", "new.bin"]).await;
    // And a release by force, under a grant that names its tool.
    client.git("demo", &["lfs", "lock", "new.bin"]).await;
    client
        .git("demo", &["lfs", "unlock", "--force", "new.bin"])
        .await;

    let sent = format!("Basic {}", STANDARD.encode("oauth2:GLTOKEN"));
    let requests = server.requests();
    let released: Vec<bool> = requests
        .iter()
        .filter(|r| r.target.ends_with("/unlock"))
        .map(|r| serde_json::from_slice::<Value>(&r.body).unwrap()["force"] == true)
        .collect();
    assert_eq!(released, [false, true], "both releases reached the server");
    let transfers: Vec<_> = requests
        .iter()
        .filter(|r| r.target.contains("/gitlab-lfs/objects/"))
        .collect();
    assert!(transfers.iter().any(|r| r.method == "GET"), "{transfers:?}");
    assert!(transfers.iter().any(|r| r.method == "PUT"), "{transfers:?}");
    // Every git and LFS request, whatever the answer before it offered (`/api/` is the
    // gateway's own read of the token's scopes).
    for r in requests.iter().filter(|r| !r.target.starts_with("/api/")) {
        assert_eq!(r.authorization.as_deref(), Some(sent.as_str()), "{r:?}");
    }
}
