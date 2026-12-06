//! The shipped GitHub Enterprise app on a registered server: Git LFS as its tools, the batch
//! answer without any credential GitHub puts in it, requests no tool names refused under a
//! full grant, and the reads and writes added so that agents keep working (D-564, D-565).

use super::*;
use aurora_testkit::git_server::GitServer;
use base64::engine::general_purpose::STANDARD;

const LFS: &str = "Content-Type: application/vnd.git-lfs+json; charset=utf-8\r\n";
const JSON: &str = "Content-Type: application/json\r\n";
const OID: &str = "4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393";
const DOWNLOAD: &str = r#"{"operation":"download","transfers":["basic"],"ref":{"name":"refs/heads/main"},"objects":[{"oid":"4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393","size":5}],"hash_algo":"sha256"}"#;
const UPLOAD: &str = r#"{"operation":"upload","transfers":["basic"],"ref":{"name":"refs/heads/main"},"objects":[{"oid":"4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393","size":5}],"hash_algo":"sha256"}"#;
const BATCH: &str = "/gh/demo.git/info/lfs/objects/batch";
const UNLOCK: &str = "/gh/demo.git/info/lfs/locks/17/unlock";

/// What the credentials in a GitHub batch answer look like (never values of Aurora's).
const REMOTE_AUTH: &str = "GHREMOTEAUTHTOKEN";
const SIGNATURE: &str = "GHAWSSIGNATURE";

/// The batch answer as GitHub shapes it: a signed address for a download, headers that hold a
/// signature and a token for an upload and its confirmation, and a second object of an upload
/// that the server already holds. The download answer also carries what GitHub does not put
/// there (a header, upload actions), which must not pass either. For `own.git` the upload is on
/// the server asked (`host`, as the request names it), as an Enterprise Server keeps objects.
pub(super) fn batch_answer(host: &str, path: &str, body: &[u8]) -> Response<Full<Bytes>> {
    let upload = serde_json::from_slice::<Value>(body).is_ok_and(|v| v["operation"] == "upload");
    let own = path.contains("/own.git/");
    let upload_at = if own {
        format!("http://{host}/storage/lfs/16/objects/{OID}")
    } else {
        format!("https://github-cloud.s3.amazonaws.com/alambic/media/1/{OID}?actor_id=1")
    };
    let verify_at = if own {
        format!("http://{host}/gh/own.git/info/lfs/objects/verify")
    } else {
        format!("https://lfs.github.com/gh/demo/objects/{OID}/verify")
    };
    let remote = format!("RemoteAuth {REMOTE_AUTH}");
    if upload && path.contains("/signed.git/") {
        // No header at all: the address on the other server is itself the credential.
        let href = format!("{upload_at}&X-Amz-Signature={SIGNATURE}");
        let answer = json!({"objects": [{"oid": OID, "size": 5,
                                         "actions": {"upload": {"href": href}}}]});
        return Response::new(Full::new(Bytes::from(answer.to_string())));
    }
    let upload_actions = json!({
        "href": upload_at,
        "expires_in": 3600,
        "header": {
            "Authorization": format!("AWS4-HMAC-SHA256 Credential=AKIAFAKE,Signature={SIGNATURE}"),
            "x-amz-content-sha256": OID,
            "x-amz-date": "20300101T000000Z"
        }
    });
    let verify = json!({
        "href": verify_at,
        "header": {"Authorization": remote, "Accept": "application/vnd.git-lfs+json"}
    });
    let actions = if upload {
        json!({"upload": upload_actions, "verify": verify})
    } else {
        json!({
            "download": {
                "href": format!("https://github-cloud.githubusercontent.com/alambic/{OID}?X-Amz-Signature=DL"),
                "expires_in": 3600,
                "header": {"Authorization": remote}
            },
            "upload": upload_actions,
            "verify": verify
        })
    };
    let mut objects = vec![json!({"oid": OID, "size": 5, "actions": actions})];
    if upload {
        objects.push(json!({"oid": "held", "size": 1}));
    }
    let answer = json!({ "objects": objects });
    let mut r = Response::new(Full::new(Bytes::from(answer.to_string())));
    for (name, value) in [
        ("content-type", "application/vnd.git-lfs+json".to_owned()),
        ("lfs-authenticate", remote),
    ] {
        r.headers_mut().insert(name, value.parse().unwrap());
    }
    r
}

#[derive(Clone, Copy, PartialEq)]
enum Grant {
    /// Every read tool, the rest of the connection blocked.
    Read,
    /// The whole connection.
    Full,
    /// The named tools, asked about when the second part says so; the rest blocked.
    Tools(&'static [&'static str], bool),
}

/// The shipped GitHub package, a connection of the Enterprise app on the instance `localhost`.
async fn shipped_github(grant: Grant) -> Env {
    let path = format!(
        // (P6-GL2-6) The 2.x per-endpoint tools these tests grant are proved on the kept 2.9.0
        // manifest; the 3.0.0 package has its own tests in `github_capabilities.rs`.
        "{}/../../crates/aurora-registry/tests/fixtures/previous/github-2.9.0.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut m = aurora_registry::Manifest::parse(&std::fs::read_to_string(&path).unwrap(), "9.9.9")
        .unwrap();
    for a in &mut m.apps {
        a.agent = None;
    }
    let reads: Vec<String> = m
        .apps
        .iter()
        .find(|a| a.about.id == "github-ghes")
        .unwrap()
        .tools
        .iter()
        .filter_map(|t| t.read.as_ref())
        .flat_map(|g| g.items.iter().map(|i| i.id.clone()))
        .collect();
    let p = aurora_registry::snapshot::ActivePackage {
        manifest: m,
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    let compiled = aurora_registry::snapshot::compile(&[p], &[], &[], 1).unwrap();
    let snap: Value = serde_json::from_slice(&compiled.json).unwrap();
    let inst = Uuid::now_v7();
    let (env, ..) = start(snap, &[("gh", r#"{"access_token":"GHTOKEN"}"#)], move |w| {
        let mut c = conn(w, "github-ghes", "gh", None);
        c.instance_id = Some(inst);
        let mut r = Rows::default();
        match grant {
            Grant::Full => r.ws.rules.push(allow_conn(&c, None)),
            Grant::Read => r.ws.rules.push(allow_conn(
                &c,
                Some(reads.iter().map(String::as_str).collect()),
            )),
            Grant::Tools(tools, ask) => r.ws.rules.push(rule(
                "grant",
                "allow",
                json!([{"type": "connection", "id": c.id, "tools": tools}]),
                ask,
            )),
        }
        r.ws.rules.push(rule(
            "rest",
            "block",
            json!([{"type": "connection", "id": c.id}]),
            false,
        ));
        r.conns.push(c);
        r.instances
            .push(instance_row_at(inst, "github-ghes", "localhost", None));
        r
    })
    .await;
    env
}

fn reason(r: &Reply) -> String {
    serde_json::from_str::<Value>(&r.body).map_or(String::new(), |v| {
        v["error"]["details"]["reason"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    })
}

fn no_credential(r: &Reply) {
    for needle in [REMOTE_AUTH, SIGNATURE, "Authorization", "x-amz-"] {
        assert!(!r.body.contains(needle), "{needle}: {}", r.body);
        assert!(!r.head.contains(needle), "{needle}: {}", r.head);
    }
}

#[tokio::test]
async fn github_lfs_a_download_under_a_read_grant_is_answered_without_any_credential() {
    let env = shipped_github(Grant::Read).await;
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, DOWNLOAD).await;
    assert_eq!(r.status, 200, "{}", r.body);
    no_credential(&r);
    // The signed address of the download, and nothing that would upload.
    assert_eq!(
        serde_json::from_str::<Value>(&r.body).unwrap(),
        json!({"objects": [{"oid": OID, "size": 5, "actions": {"download": {
            "href": format!("https://github-cloud.githubusercontent.com/alambic/{OID}?X-Amz-Signature=DL"),
            "expires_in": 3600}}}]})
    );
}

#[tokio::test]
async fn github_lfs_an_upload_is_refused_to_a_read_grant_and_asked_of_an_asking_one() {
    let env = shipped_github(Grant::Read).await;
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, UPLOAD).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "blocked_by_policy", "{}", r.body);
    no_credential(&r);
    let env = shipped_github(Grant::Tools(&["git_lfs_push"], true)).await;
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, UPLOAD).await;
    // No approval store in this harness: a request that must be asked about is not sent.
    assert_eq!(r.code(), "approval_store_unavailable", "{}", r.body);
    no_credential(&r);
}

/// An object that could only be uploaded with a header the answer is passed on without is
/// answered as an error of that object, once: a client does not try it again, so it asks for
/// no further approval. An object the server already holds is answered as sent.
#[tokio::test]
async fn github_lfs_an_upload_that_needs_a_withheld_credential_is_answered_as_an_error() {
    let env = shipped_github(Grant::Full).await;
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, UPLOAD).await;
    assert_eq!(r.status, 200, "{}", r.body);
    no_credential(&r);
    assert!(!r.body.contains("github-cloud"), "{}", r.body);
    assert!(!r.body.contains("lfs.github.com"), "{}", r.body);
    let v: Value = serde_json::from_str(&r.body).unwrap();
    let objects = v["objects"].as_array().unwrap();
    assert_eq!(objects[0]["oid"], OID);
    assert!(objects[0].get("actions").is_none(), "{}", r.body);
    assert_eq!(objects[0]["error"]["code"], 403, "{}", r.body);
    let said = objects[0]["error"]["message"].as_str().unwrap();
    assert!(
        said.contains("cannot be uploaded") && said.contains("Do not retry"),
        "{said}"
    );
    assert_eq!(objects[1], json!({"oid": "held", "size": 1}));

    // An object the request's own server takes is left to be sent: the gateway adds the
    // connection's credential there.
    let own = "/gh/own.git/info/lfs/objects/batch";
    let r = send_host_with(&env, "POST", "localhost", own, LFS, UPLOAD).await;
    assert_eq!(r.status, 200, "{}", r.body);
    no_credential(&r);
    let v: Value = serde_json::from_str(&r.body).unwrap();
    let upload = &v["objects"][0]["actions"]["upload"];
    assert!(
        upload["href"]
            .as_str()
            .unwrap()
            .contains("/storage/lfs/16/objects/"),
        "{}",
        r.body
    );
    assert_eq!(upload["header"], json!({}), "{}", r.body);
    assert!(v["objects"][0].get("error").is_none(), "{}", r.body);
}

/// An upload address on another server that is itself the credential (a signed address, no
/// header) is no more passed on than a header would be.
#[tokio::test]
async fn github_lfs_a_signed_upload_address_on_another_server_never_reaches_a_caller() {
    let env = shipped_github(Grant::Full).await;
    let signed = "/gh/signed.git/info/lfs/objects/batch";
    let r = send_host_with(&env, "POST", "localhost", signed, LFS, UPLOAD).await;
    assert_eq!(r.status, 200, "{}", r.body);
    for needle in [SIGNATURE, "X-Amz", "github-cloud"] {
        assert!(!r.body.contains(needle), "{needle}: {}", r.body);
    }
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["objects"][0]["error"]["code"], 403, "{}", r.body);
    assert!(v["objects"][0].get("actions").is_none(), "{}", r.body);
}

/// The github.com app over TLS: git on `github.com`, objects on other hosts. An upload batch
/// for a new object comes back as its error, whether GitHub offers a header or a signed address;
/// an object it holds is answered as sent, and a download keeps its signed address.
#[tokio::test]
async fn github_com_lfs_uploads_to_another_host_are_errors_and_downloads_keep_their_address() {
    use aurora_testkit::git_server::{GITHUB_ANSWER_REMOTE_AUTH, GITHUB_ANSWER_SIGNATURE};
    let server = GitServer::start().await;
    server.serve_lfs_as_github("https://github-cloud.githubusercontent.com");
    server.require_token("x-access-token", "GHTOKEN");
    let held = b"a large file GitHub holds";
    server.add_lfs_object(held);
    let plain: SocketAddr = server.base().rsplit('/').next().unwrap().parse().unwrap();
    let (egress, server_ca) = super::sandbox_lfs::tls_front(plain, &["github.com"]).await;
    let w = World {
        org: Uuid::now_v7(),
        ws: Uuid::now_v7(),
        agent: Uuid::now_v7(),
    };
    let c = conn(&w, "github", "gh", None);
    let (env, ..) = start_via(
        w,
        shipped_github_snapshot(),
        &[("gh", r#"{"access_token":"GHTOKEN"}"#)],
        granted(c),
        Some(server_ca),
        None,
        None,
        false,
        Some(egress.to_string()),
    )
    .await;
    let oid = {
        use sha2::{Digest as _, Sha256};
        |b: &[u8]| -> String {
            Sha256::digest(b)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        }
    };
    let (new, old) = (oid(b"a new large file"), oid(held));
    let batch = |operation: &str| {
        json!({"operation": operation, "objects": [
            {"oid": new, "size": 16}, {"oid": old, "size": held.len()}]})
        .to_string()
    };
    let path = "/group/demo.git/info/lfs/objects/batch";

    let (status, body) = over_tls(env.proxy, "github.com", path, &batch("upload")).await;
    assert_eq!(status, 200, "{body}");
    for needle in [
        GITHUB_ANSWER_SIGNATURE,
        GITHUB_ANSWER_REMOTE_AUTH,
        "github-cloud.s3",
        "lfs.github.com",
        "GHTOKEN",
    ] {
        assert!(!body.contains(needle), "{needle}: {body}");
    }
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["objects"][0]["error"]["code"], 403, "{body}");
    assert!(v["objects"][0].get("actions").is_none(), "{body}");
    assert_eq!(v["objects"][1], json!({"oid": old, "size": held.len()}));

    let (status, body) = over_tls(env.proxy, "github.com", path, &batch("download")).await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(GITHUB_ANSWER_REMOTE_AUTH), "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let href = v["objects"][1]["actions"]["download"]["href"]
        .as_str()
        .unwrap_or_default();
    assert!(
        href.starts_with("https://github-cloud.githubusercontent.com/alambic/")
            && href.contains("X-Amz-Signature="),
        "{body}"
    );
    // GitHub got the connection's credential, which the gateway added.
    let sent = format!("Basic {}", STANDARD.encode("x-access-token:GHTOKEN"));
    assert!(
        server
            .requests()
            .iter()
            .all(|r| r.authorization.as_deref() == Some(sent.as_str())),
        "{:?}",
        server.requests()
    );
}

/// The shipped GitHub package, compiled.
fn shipped_github_snapshot() -> Value {
    let path = format!(
        // (P6-GL2-6) The 2.x per-endpoint tools these tests grant are proved on the kept 2.9.0
        // manifest; the 3.0.0 package has its own tests in `github_capabilities.rs`.
        "{}/../../crates/aurora-registry/tests/fixtures/previous/github-2.9.0.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut m = aurora_registry::Manifest::parse(&std::fs::read_to_string(&path).unwrap(), "9.9.9")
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
    serde_json::from_slice(&compiled.json).unwrap()
}

/// A Git LFS `POST` to `https://<host><path>` through the proxy, inside a `CONNECT` tunnel
/// whose certificate is the gateway's, as `git-lfs` sends it: `(status, body)`.
async fn over_tls(proxy: SocketAddr, host: &str, path: &str, body: &str) -> (u16, String) {
    let mut s = crate::common::connect(proxy).await;
    let auth = STANDARD.encode(format!("agent:{TOKEN}"));
    s.write_all(
        format!("CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\nProxy-Authorization: Basic {auth}\r\n\r\n")
            .as_bytes(),
    )
    .await
    .unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(s.read_u8().await.unwrap());
    }
    assert!(head.starts_with(b"HTTP/1.1 200"), "{head:?}");
    let tls = tokio_rustls::TlsConnector::from(crate::common::client_config(
        &crate::common::trust_pem(proxy),
        &[b"http/1.1"],
    ));
    let mut s = tls
        .connect(host.to_owned().try_into().unwrap(), s)
        .await
        .unwrap();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\n{LFS}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    s.flush().await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut out)).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, dechunk(body))
}

#[tokio::test]
async fn github_lfs_a_release_by_force_asks_where_a_push_does_not() {
    let env = shipped_github(Grant::Full).await;
    let force = r#"{"force":true}"#;
    let r = send_host_with(&env, "POST", "localhost", UNLOCK, LFS, force).await;
    assert_eq!(r.code(), "approval_store_unavailable", "{}", r.body);
    let r = send_host_with(&env, "POST", "localhost", UNLOCK, LFS, r#"{"force":false}"#).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let env = shipped_github(Grant::Tools(&["git_lfs_push"], false)).await;
    let r = send_host_with(&env, "POST", "localhost", UNLOCK, LFS, force).await;
    assert_eq!(r.code(), "blocked_by_policy", "{}", r.body);
}

/// An object an Enterprise Server keeps itself, and the other Git LFS requests, carry the
/// connection's credential whatever the caller sends.
#[tokio::test]
async fn github_lfs_enterprise_objects_follow_the_lfs_tools_and_carry_the_connections_credential() {
    let object = format!("/storage/lfs/16/objects/{OID}");
    let read = shipped_github(Grant::Read).await;
    let r = send_host_with(&read, "PUT", "localhost", &object, "", "bytes").await;
    assert_eq!(r.status, 403, "{}", r.body);
    let full = shipped_github(Grant::Full).await;
    let basic = format!(
        "authorization: Basic {}",
        STANDARD.encode("x-access-token:GHTOKEN")
    );
    for (env, method) in [(&read, "GET"), (&full, "PUT")] {
        let extra = format!("Authorization: RemoteAuth {REMOTE_AUTH}\r\n");
        let r = send_host_with(env, method, "localhost", &object, &extra, "").await;
        assert_eq!(r.status, 200, "{method}: {}", r.body);
        assert!(r.body.contains(&basic), "{method}: {}", r.body);
        assert!(!r.body.contains(REMOTE_AUTH), "{method}: {}", r.body);
    }
}

#[tokio::test]
async fn github_untooled_requests_are_refused_under_a_full_grant() {
    let env = shipped_github(Grant::Full).await;
    for (method, path, extra, body) in [
        ("GET", "/api/v3/repos/o/r/actions/secrets", "", ""),
        ("GET", "/api/v3/repos/o/r/hooks", "", ""),
        ("GET", "/api/v3/repos/o/r/tarball/main", "", ""),
        ("GET", "/api/v3/meta", "", ""),
        ("DELETE", "/api/v3/repos/o/r", "", ""),
        ("PATCH", "/api/v3/repos/o/r/releases/1", JSON, "{}"),
        ("DELETE", "/api/v3/repos/o/r/releases/1", "", ""),
        ("POST", "/api/v3/repos/o/r/issues/7/assignees", JSON, "{}"),
        ("PATCH", "/api/v3/repos/o/r/issues/comments/55", JSON, "{}"),
        ("DELETE", "/api/v3/repos/o/r/issues/comments/55", "", ""),
        ("POST", "/api/v3/user/repos", JSON, "{}"),
        ("POST", "/api/v3/repos/o/r/forks", JSON, "{}"),
        ("GET", "/o/r/releases/download/v1/tool.tar.gz", "", ""),
        // A batch whose operation cannot be read is neither tool.
        ("POST", BATCH, LFS, r#"{"objects":[]}"#),
    ] {
        let r = send_host_with(&env, method, "localhost", path, extra, body).await;
        assert_eq!(r.status, 403, "{method} {path}: {}", r.body);
        assert_eq!(
            reason(&r),
            "app_untooled_blocked",
            "{method} {path}: {}",
            r.body
        );
        assert!(!r.body.contains("GHTOKEN"), "{path}: {}", r.body);
    }
}

#[tokio::test]
async fn github_new_reads_pass_a_read_grant_and_new_writes_do_not() {
    let env = shipped_github(Grant::Read).await;
    for path in [
        "/api/v3/search/repositories?q=x",
        "/api/v3/search/commits?q=x",
        "/api/v3/search/users?q=x",
        "/api/v3/users/octo",
        "/api/v3/users/octo/repos",
        "/api/v3/orgs/acme",
        "/api/v3/orgs/acme/repos",
        "/api/v3/rate_limit",
        "/api/v3/repos/o/r/branches",
        "/api/v3/repos/o/r/tags",
        "/api/v3/repos/o/r/commits/main/check-runs",
        "/api/v3/repos/o/r/compare/main...topic",
        "/api/v3/repos/o/r/git/ref/heads/main",
        "/api/v3/repos/o/r/check-runs/5/annotations",
        "/api/v3/repos/o/r/check-suites/5",
        "/api/v3/repos/o/r/readme",
        "/api/v3/repos/o/r/labels",
        "/api/v3/repos/o/r/milestones",
        "/api/v3/repos/o/r/releases/latest",
        "/api/v3/repos/o/r/issues/7/events",
        "/api/v3/repos/o/r/issues/7/timeline",
        "/api/v3/repos/o/r/issues/7/labels",
        "/api/v3/repos/o/r/issues/comments/55",
        "/api/v3/repos/o/r/pulls/12/reviews",
        "/api/v3/repos/o/r/pulls/12/comments",
        "/api/v3/repos/o/r/pulls/comments/55",
        "/api/v3/repos/o/r/pulls/12/commits",
        "/api/v3/repos/o/r/pulls/12/requested_reviewers",
        "/api/v3/repos/o/r/pulls/12/merge",
        "/api/v3/repos/o/r/actions/workflows",
        "/api/v3/repos/o/r/actions/runs/8/jobs",
        "/api/v3/repos/o/r/actions/jobs/9/logs",
        "/api/v3/repos/o/r/actions/artifacts",
        "/gh/demo.git/info/lfs/locks",
    ] {
        let r = send_host(&env, "GET", "localhost", path).await;
        assert_eq!(r.status, 200, "{path}: {}", r.body);
    }
    for (method, path, body) in [
        ("PATCH", "/api/v3/repos/o/r/pulls/12", r#"{"title":"x"}"#),
        (
            "POST",
            "/api/v3/repos/o/r/pulls/12/reviews",
            r#"{"event":"APPROVE"}"#,
        ),
        (
            "POST",
            "/api/v3/repos/o/r/issues/7/labels",
            r#"{"labels":["a"]}"#,
        ),
        ("DELETE", "/api/v3/repos/o/r/issues/7/labels/a", ""),
        ("POST", "/api/v3/repos/o/r/actions/runs/8/cancel", ""),
        (
            "POST",
            "/api/v3/repos/o/r/actions/workflows/ci.yml/dispatches",
            r#"{"ref":"main"}"#,
        ),
        ("POST", "/api/v3/repos/o/r/releases", r#"{"tag_name":"v1"}"#),
        (
            "POST",
            "/api/v3/repos/o/r/statuses/abc123",
            r#"{"state":"success"}"#,
        ),
    ] {
        let extra = if body.is_empty() { "" } else { JSON };
        let r = send_host_with(&env, method, "localhost", path, extra, body).await;
        assert_eq!(r.status, 403, "{method} {path}: {}", r.body);
        assert_eq!(r.code(), "blocked_by_policy", "{method} {path}: {}", r.body);
    }
}

/// The added writes send only what their cards show.
#[tokio::test]
async fn github_added_writes_send_only_what_their_cards_show() {
    let env = shipped_github(Grant::Full).await;
    for (method, path, body) in [
        ("PATCH", "/api/v3/repos/o/r/pulls/12", r#"{"title":"x"}"#),
        (
            "POST",
            "/api/v3/repos/o/r/pulls/12/reviews",
            r#"{"event":"COMMENT","body":"b"}"#,
        ),
        ("POST", "/api/v3/repos/o/r/actions/runs/8/rerun", ""),
        ("POST", "/api/v3/repos/o/r/actions/runs/8/cancel", ""),
        ("DELETE", "/api/v3/repos/o/r/issues/7/labels/a", ""),
        (
            "POST",
            "/api/v3/repos/o/r/actions/workflows/ci.yml/dispatches",
            r#"{"ref":"main","inputs":{"target":"staging"}}"#,
        ),
        (
            "POST",
            "/api/v3/repos/o/r/releases",
            r#"{"tag_name":"v1","name":"One","draft":true}"#,
        ),
        (
            "POST",
            "/api/v3/repos/o/r/statuses/abc123",
            r#"{"state":"success","context":"ci"}"#,
        ),
    ] {
        let extra = if body.is_empty() { "" } else { JSON };
        let r = send_host_with(&env, method, "localhost", path, extra, body).await;
        assert_eq!(r.status, 200, "{method} {path}: {}", r.body);
    }
    for (path, extra, body, code) in [
        (
            "/api/v3/repos/o/r/pulls/12/reviews",
            JSON,
            r#"{"event":"APPROVE","comments":[{"path":"a","line":1,"body":"c"}]}"#,
            "tool_body_refused",
        ),
        (
            "/api/v3/repos/o/r/issues/7/labels",
            JSON,
            r#"{"labels":["a",{"name":"b"}]}"#,
            "tool_body_refused",
        ),
        (
            "/api/v3/repos/o/r/issues/7/labels?labels=x",
            JSON,
            r#"{"labels":["a"]}"#,
            "tool_query_refused",
        ),
        (
            "/api/v3/repos/o/r/pulls/12/requested_reviewers",
            "Content-Type: text/plain\r\n",
            r#"{"reviewers":["a"]}"#,
            "tool_body_refused",
        ),
        (
            "/api/v3/repos/o/r/actions/runs/8/rerun",
            JSON,
            r#"{"enable_debug_logging":"yes"}"#,
            "tool_body_refused",
        ),
        // A cancel shows no body, so none is sent.
        (
            "/api/v3/repos/o/r/actions/runs/8/cancel",
            JSON,
            "{}",
            "tool_body_refused",
        ),
        (
            "/api/v3/repos/o/r/actions/workflows/ci.yml/dispatches",
            JSON,
            r#"{"ref":"main","return_run_details":true}"#,
            "tool_body_refused",
        ),
        (
            "/api/v3/repos/o/r/releases?draft=false",
            JSON,
            r#"{"tag_name":"v1","draft":true}"#,
            "tool_query_refused",
        ),
        (
            "/api/v3/repos/o/r/releases",
            JSON,
            r#"{"tag_name":"v1","assets":[]}"#,
            "tool_body_refused",
        ),
        (
            "/api/v3/repos/o/r/statuses/abc123",
            "Content-Type: application/x-www-form-urlencoded\r\n",
            r#"{"state":"success"}"#,
            "tool_body_refused",
        ),
    ] {
        let r = send_host_with(&env, "POST", "localhost", path, extra, body).await;
        assert_eq!(r.status, 403, "{path}: {}", r.body);
        assert_eq!(r.code(), code, "{path}: {}", r.body);
    }
    // Nor does the removal of a label.
    let path = "/api/v3/repos/o/r/issues/7/labels/a";
    let r = send_host_with(
        &env,
        "DELETE",
        "localhost",
        path,
        JSON,
        r#"{"labels":["b"]}"#,
    )
    .await;
    assert_eq!(r.code(), "tool_body_refused", "{}", r.body);
}

/// A path under the Enterprise API that ends like a git operation could be the git tool or an
/// added write: it is neither, whatever the grant.
#[tokio::test]
async fn github_an_added_write_that_ends_like_git_is_refused() {
    let env = shipped_github(Grant::Full).await;
    for path in [
        "/api/v3/repos/o/r/statuses/git-receive-pack",
        "/api/v3/repos/o/r/actions/workflows/git-upload-pack",
    ] {
        let r = send_host_with(
            &env,
            "POST",
            "localhost",
            path,
            JSON,
            r#"{"state":"success"}"#,
        )
        .await;
        assert_eq!(r.status, 403, "{path}: {}", r.body);
        assert_eq!(reason(&r), "app_untooled_blocked", "{path}: {}", r.body);
    }
}
