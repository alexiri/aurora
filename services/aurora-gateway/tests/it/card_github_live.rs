#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! (P6-GL2-6) The checks of `docs/28-github-app.md` §To check that need a real GitHub account:
//! what github.com answers to the requests the package's routes send. Opt-in, never a CI job:
//! they need a throwaway repository and a fine-grained token limited to it (contents, issues,
//! pull requests and actions: read and write), supplied by the owner.
//!
//! ```sh
//! AURORA_GITHUB_TEST_TOKEN=… AURORA_GITHUB_TEST_REPO=owner/throwaway \
//!   scripts/dev/test.sh <lane> rust -p aurora-gateway github_live --run-ignored only --no-capture
//! ```
//!
//! These talk to GitHub directly with the token: they record what GitHub does with the bodies the
//! routes allow (§To check 1, 3 and 5). Items 4 and 6 (every one of the forty-one mutation fields
//! through `gh`, pushes of every kind) and 7 and 8 (installation tokens) go through a gateway
//! with the shipped package and still need a GitHub-shaped version of `gateway_with` (the helper of
//! `card_gitlab_live` builds a GitLab connection); until then run them by hand with the `gh`
//! table of the P6-GL2-6 report. Nothing here reads the machine's own GitHub login.

use reqwest::Method;
use serde_json::{Value, json};

struct Hub {
    client: reqwest::Client,
    token: String,
    repo: String,
}

fn hub() -> Hub {
    Hub {
        client: reqwest::Client::new(),
        token: std::env::var("AURORA_GITHUB_TEST_TOKEN")
            .expect("AURORA_GITHUB_TEST_TOKEN is the throwaway account's token"),
        repo: std::env::var("AURORA_GITHUB_TEST_REPO")
            .expect("AURORA_GITHUB_TEST_REPO is owner/name of the throwaway repository"),
    }
}

impl Hub {
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut r = self
            .client
            .request(method.clone(), format!("https://api.github.com{path}"))
            .bearer_auth(&self.token)
            .header("user-agent", "aurora-live-check")
            .header("accept", "application/vnd.github+json");
        if let Some(b) = body {
            r = r.json(&b);
        }
        let res = r.send().await.unwrap();
        let status = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        eprintln!("---- {method} {path} -> {status}");
        (status, v)
    }

    fn r(&self, rest: &str) -> String {
        format!("/repos/{}{rest}", self.repo)
    }
}

fn has_member(v: &Value, name: &str) -> bool {
    match v {
        Value::Object(m) => m.contains_key(name) || m.values().any(|x| has_member(x, name)),
        Value::Array(a) => a.iter().any(|x| has_member(x, name)),
        _ => false,
    }
}

/// (1) Whether `temp_clone_token` is filled on the repository entity, for the token's own user:
/// the package drops it either way, this records what GitHub does.
#[tokio::test]
#[ignore = "needs AURORA_GITHUB_TEST_TOKEN and AURORA_GITHUB_TEST_REPO"]
async fn github_live_1_temp_clone_token_on_repository_answers() {
    let h = hub();
    for path in [h.r(""), "/user/repos?per_page=5".to_owned()] {
        let (s, v) = h.call(Method::GET, &path, None).await;
        assert_eq!(s, 200, "{path}: {v}");
        eprintln!(
            "{path}: temp_clone_token member present: {}",
            has_member(&v, "temp_clone_token")
        );
    }
}

/// (3) One GET per family on the test repository, and no member that holds a credential in any
/// answer of a named family.
#[tokio::test]
#[ignore = "needs AURORA_GITHUB_TEST_TOKEN and AURORA_GITHUB_TEST_REPO"]
async fn github_live_3_family_reads_carry_no_credential_member() {
    let h = hub();
    for rest in [
        "",
        "/issues",
        "/pulls",
        "/branches",
        "/tags",
        "/commits",
        "/releases",
        "/labels",
        "/milestones",
        "/actions/workflows",
        "/actions/runs",
        "/readme",
        "/git/ref/heads/main",
    ] {
        let (s, v) = h.call(Method::GET, &h.r(rest), None).await;
        assert!(s == 200 || s == 404, "{rest}: {s} {v}");
        for secret in [
            "token",
            "secret",
            "password",
            "private_key",
            "runners_token",
        ] {
            assert!(!has_member(&v, secret), "{rest}: member {secret}");
        }
    }
}

/// (5) `update_ref` and `update_ref_force` bodies, and the null that clears `milestone` and
/// `type` of an issue (the package's body check refuses null for both: record what GitHub does).
#[tokio::test]
#[ignore = "needs AURORA_GITHUB_TEST_TOKEN and AURORA_GITHUB_TEST_REPO; writes to the repository"]
async fn github_live_5_ref_moves_and_issue_nulls() {
    let h = hub();
    let (s, main) = h.call(Method::GET, &h.r("/git/ref/heads/main"), None).await;
    assert_eq!(s, 200, "{main}");
    let sha = main["object"]["sha"].as_str().unwrap().to_owned();
    let name = format!("aurora-live-{}", std::process::id());
    let (s, v) = h
        .call(
            Method::POST,
            &h.r("/git/refs"),
            Some(json!({"ref": format!("refs/heads/{name}"), "sha": sha})),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    // A move without force, then with force true and false (the body the routes allow).
    for body in [
        json!({"sha": sha}),
        json!({"sha": sha, "force": false}),
        json!({"sha": sha, "force": true}),
    ] {
        let (s, v) = h
            .call(
                Method::PATCH,
                &h.r(&format!("/git/refs/heads/{name}")),
                Some(body.clone()),
            )
            .await;
        eprintln!("update_ref {body}: {s} {v}");
        assert_eq!(s, 200, "{body}: {v}");
    }
    let (s, _) = h
        .call(
            Method::DELETE,
            &h.r(&format!("/git/refs/heads/{name}")),
            None,
        )
        .await;
    assert_eq!(s, 204);
    // Issue: milestone and type as null clear them.
    let (s, issue) = h
        .call(
            Method::POST,
            &h.r("/issues"),
            Some(json!({"title": "aurora live check"})),
        )
        .await;
    assert_eq!(s, 201, "{issue}");
    let n = issue["number"].as_u64().unwrap();
    let (s, v) = h
        .call(
            Method::PATCH,
            &h.r(&format!("/issues/{n}")),
            Some(json!({"milestone": null, "type": null, "state": "closed"})),
        )
        .await;
    eprintln!("update_issue with null milestone and type: {s}");
    assert_eq!(s, 200, "{v}");
}
