//! The shipped GitHub Enterprise app on a registered server: Git LFS as its tools, the batch
//! answer without any credential GitHub puts in it, requests no tool names refused under a
//! full grant, and the reads and writes added so that agents keep working (D-564, D-565).

use super::*;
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
/// signature and a token for an upload and its confirmation. The download answer also carries
/// what GitHub does not put there (a header, upload actions), which must not pass either.
pub(super) fn batch_answer(body: &[u8]) -> Response<Full<Bytes>> {
    let upload = serde_json::from_slice::<Value>(body).is_ok_and(|v| v["operation"] == "upload");
    let storage = "https://github-cloud.s3.amazonaws.com/alambic/media/1";
    let remote = format!("RemoteAuth {REMOTE_AUTH}");
    let upload_actions = json!({
        "href": format!("{storage}/{OID}?actor_id=1"),
        "expires_in": 3600,
        "header": {
            "Authorization": format!("AWS4-HMAC-SHA256 Credential=AKIAFAKE,Signature={SIGNATURE}"),
            "x-amz-content-sha256": OID,
            "x-amz-date": "20300101T000000Z"
        }
    });
    let verify = json!({
        "href": format!("https://lfs.github.com/gh/demo/objects/{OID}/verify"),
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
    let answer = json!({"objects": [{"oid": OID, "size": 5, "actions": actions}]});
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
        "{}/../../plugins/builtin/github/plugin.yaml",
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
    // Once allowed, the answer still carries no header that holds a credential.
    let env = shipped_github(Grant::Full).await;
    let r = send_host_with(&env, "POST", "localhost", BATCH, LFS, UPLOAD).await;
    assert_eq!(r.status, 200, "{}", r.body);
    no_credential(&r);
    assert_eq!(
        serde_json::from_str::<Value>(&r.body).unwrap(),
        json!({"objects": [{"oid": OID, "size": 5, "actions": {
            "upload": {"href": format!("https://github-cloud.s3.amazonaws.com/alambic/media/1/{OID}?actor_id=1"),
                       "expires_in": 3600, "header": {}},
            "verify": {"href": format!("https://lfs.github.com/gh/demo/objects/{OID}/verify")}}}]})
    );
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
        ("POST", "/api/v3/repos/o/r/releases", JSON, "{}"),
        (
            "POST",
            "/api/v3/repos/o/r/actions/workflows/ci.yml/dispatches",
            JSON,
            "{}",
        ),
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
    ] {
        let r = send_host_with(&env, "POST", "localhost", path, extra, body).await;
        assert_eq!(r.status, 403, "{path}: {}", r.body);
        assert_eq!(r.code(), code, "{path}: {}", r.body);
    }
}
