//! The built-in GitHub apps' tools (D-564, D-565): Git LFS, and the reads and writes that keep
//! working now that a request no tool names is refused.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::identify::{built_in_tool_of, unmatched_is_refused};
use aurora_registry::Manifest;

const APPS: [(&str, &str, &str); 2] = [
    // (app, REST host, REST prefix)
    ("github", "api.github.com", ""),
    ("github-ghes", "ghes.example.org", "/api/v3"),
];

/// The host git and Git LFS are spoken to.
fn git_host(app: &str) -> &'static str {
    if app == "github" {
        "github.com"
    } else {
        "ghes.example.org"
    }
}

fn tool(app: &str, host: &str, path: &str, method: &str, body: &str) -> Option<String> {
    built_in_tool_of(PACKAGE, app, host, path, None, method, body.as_bytes())
}

/// (P6-GL2-6) These tests prove the 2.x per-endpoint tools (D-564, D-565) on the package that
/// carried them: the kept 2.9.0 manifest. 3.0.0 has fifteen tools, proved by the package's own
/// fixtures and `github_3_0_0_tools.rs`.
const PACKAGE: &str = "github-2.9.0";

fn manifest() -> Manifest {
    let path = format!(
        "{}/tests/fixtures/previous/github-2.9.0.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    Manifest::parse(&std::fs::read_to_string(path).unwrap(), "9.9.9").unwrap()
}

#[test]
fn both_github_apps_refuse_requests_no_tool_covers() {
    let m = manifest();
    assert_eq!(m.apps.len(), 2);
    for a in &m.apps {
        assert!(a.grants.block_untooled.blocks_all(), "{}", a.about.id);
    }
}

#[test]
fn github_lfs_requests_select_the_lfs_tools() {
    for (app, ..) in APPS {
        let host = git_host(app);
        let batch = "/o/demo.git/info/lfs/objects/batch";
        for (body, want) in [
            (
                r#"{"operation":"download","objects":[]}"#,
                Some("git_lfs_fetch"),
            ),
            (
                r#"{"operation":"upload","objects":[]}"#,
                Some("git_lfs_push"),
            ),
            (r#"{"objects":[]}"#, None),
            (r#"{"operation":"upload","operation":"upload"}"#, None),
            (r#"{"operation":"download","operation":"upload"}"#, None),
            (r#"{"operation":"delete"}"#, None),
            (r#"{"operation":"download","OPERATION":"upload"}"#, None),
            (r#"{"operation":["download"]}"#, None),
            ("operation=download", None),
        ] {
            assert_eq!(
                tool(app, host, batch, "POST", body).as_deref(),
                want,
                "{app} {body}"
            );
            if want.is_none() {
                assert!(
                    unmatched_is_refused(PACKAGE, app, host, batch, None, "POST"),
                    "{app} {body}"
                );
            }
        }
        for (method, rest, body, want) in [
            ("GET", "/info/lfs/locks", "", Some("git_lfs_fetch")),
            (
                "POST",
                "/info/lfs/locks/verify",
                "{}",
                Some("git_lfs_fetch"),
            ),
            (
                "POST",
                "/info/lfs/locks",
                r#"{"path":"a"}"#,
                Some("git_lfs_push"),
            ),
            (
                "POST",
                "/info/lfs/objects/verify",
                "{}",
                Some("git_lfs_push"),
            ),
            (
                "POST",
                "/info/lfs/locks/7/unlock",
                "{}",
                Some("git_lfs_push"),
            ),
            (
                "POST",
                "/info/lfs/locks/7/unlock",
                r#"{"force":false}"#,
                Some("git_lfs_push"),
            ),
            (
                "POST",
                "/info/lfs/locks/7/unlock",
                r#"{"force":true}"#,
                Some("git_lfs_force_unlock"),
            ),
            (
                "POST",
                "/info/lfs/locks/7/unlock",
                r#"{"force":"true"}"#,
                None,
            ),
            (
                "POST",
                "/info/lfs/locks/7/unlock",
                r#"{"force":true,"force":false}"#,
                None,
            ),
            ("DELETE", "/info/lfs/locks/7", "", None),
        ] {
            let path = format!("/o/demo.git{rest}");
            assert_eq!(
                tool(app, host, &path, method, body).as_deref(),
                want,
                "{app} {method} {path} {body}"
            );
        }
    }
    // Objects an Enterprise Server keeps itself; github.com keeps them on other hosts, which
    // no tool of this app covers.
    let object = "/storage/lfs/16/objects/5c4b55";
    for (method, want) in [("GET", "git_lfs_fetch"), ("PUT", "git_lfs_push")] {
        assert_eq!(
            tool("github-ghes", "ghes.example.org", object, method, "").as_deref(),
            Some(want),
            "{method}"
        );
        assert_eq!(
            tool("github", "github.com", object, method, ""),
            None,
            "{method}"
        );
    }
    // Under the Enterprise API nothing is Git LFS.
    assert_eq!(
        tool(
            "github-ghes",
            "ghes.example.org",
            "/api/x.git/info/lfs/locks",
            "GET",
            ""
        ),
        None
    );
}

/// Every read added so that agents keep what they read, as `(path below the REST root, tool)`.
const READS: &[(&str, &str)] = &[
    ("/search/repositories", "search_repositories"),
    ("/search/commits", "search_commits"),
    ("/search/users", "search_users"),
    ("/users/octo", "get_user"),
    ("/users/octo/repos", "list_user_public_repos"),
    ("/orgs/acme", "get_org"),
    ("/orgs/acme/repos", "list_org_repos"),
    ("/rate_limit", "get_rate_limit"),
    ("/repos/o/r/branches", "list_branches"),
    ("/repos/o/r/branches/main", "list_branches"),
    ("/repos/o/r/tags", "list_tags"),
    ("/repos/o/r/commits/main", "get_commit"),
    ("/repos/o/r/commits/abc123/check-runs", "get_commit"),
    ("/repos/o/r/commits/abc123/status", "get_commit"),
    ("/repos/o/r/compare/main...topic", "compare_commits"),
    ("/repos/o/r/git/ref/heads/main", "get_git_objects"),
    ("/repos/o/r/git/trees/abc123", "get_git_objects"),
    ("/repos/o/r/git/refs", "get_git_objects"),
    ("/repos/o/r/check-runs/5", "get_check_runs"),
    ("/repos/o/r/check-runs/5/annotations", "get_check_runs"),
    ("/repos/o/r/check-suites/5", "get_check_suites"),
    ("/repos/o/r/readme", "get_readme"),
    ("/repos/o/r/labels", "list_labels"),
    ("/repos/o/r/milestones/3", "list_milestones"),
    ("/repos/o/r/releases", "list_releases"),
    ("/repos/o/r/releases/latest", "list_releases"),
    ("/repos/o/r/releases/assets/9", "list_releases"),
    ("/repos/o/r/issues/7/events", "list_issue_events"),
    ("/repos/o/r/issues/7/timeline", "get_issue_timeline"),
    ("/repos/o/r/issues/7/labels", "list_issue_labels"),
    // The lists of all comments of a repository (`…/issues/comments`, `…/pulls/comments`)
    // are read as one issue and one pull request, as before.
    ("/repos/o/r/issues/comments", "get_issue"),
    ("/repos/o/r/pulls/comments", "get_pull"),
    ("/repos/o/r/issues/comments/55", "list_repo_issue_comments"),
    ("/repos/o/r/pulls/12/reviews", "list_pull_reviews"),
    (
        "/repos/o/r/pulls/12/reviews/3/comments",
        "list_pull_reviews",
    ),
    ("/repos/o/r/pulls/12/comments", "list_pull_review_comments"),
    ("/repos/o/r/pulls/comments/55", "list_repo_review_comments"),
    ("/repos/o/r/pulls/12/commits", "list_pull_commits"),
    (
        "/repos/o/r/pulls/12/requested_reviewers",
        "list_requested_reviewers",
    ),
    ("/repos/o/r/pulls/12/merge", "get_pull_merge_status"),
    ("/repos/o/r/actions/workflows", "list_workflows"),
    ("/repos/o/r/actions/workflows/ci.yml/runs", "list_workflows"),
    ("/repos/o/r/actions/runs", "list_workflow_runs"),
    ("/repos/o/r/actions/runs/8/jobs", "list_workflow_runs"),
    ("/repos/o/r/actions/runs/8/logs", "list_workflow_runs"),
    ("/repos/o/r/actions/jobs/9/logs", "get_workflow_job"),
    ("/repos/o/r/actions/artifacts/9/zip", "list_artifacts"),
];

#[test]
fn github_reads_agents_use_have_read_tools() {
    let m = manifest();
    for (app, host, prefix) in APPS {
        let section = m.apps.iter().find(|a| a.about.id == app).unwrap();
        let reads = &section.tools.as_ref().unwrap().read.as_ref().unwrap().items;
        for (path, want) in READS {
            let path = format!("{prefix}{path}");
            assert_eq!(
                tool(app, host, &path, "GET", "").as_deref(),
                Some(*want),
                "{app} {path}"
            );
            assert!(
                reads.iter().any(|t| t.id == *want),
                "{app} {want} is a read"
            );
        }
    }
}

/// The writes added, as `(method, path below the REST root, tool)`.
const WRITES: &[(&str, &str, &str)] = &[
    ("PATCH", "/repos/o/r/pulls/12", "update_pull"),
    ("POST", "/repos/o/r/pulls/12/reviews", "create_pull_review"),
    (
        "POST",
        "/repos/o/r/pulls/12/reviews/3/events",
        "submit_pull_review",
    ),
    (
        "POST",
        "/repos/o/r/pulls/12/comments",
        "create_pull_review_comment",
    ),
    (
        "POST",
        "/repos/o/r/pulls/12/comments/55/replies",
        "reply_pull_review_comment",
    ),
    ("POST", "/repos/o/r/issues/7/labels", "add_issue_labels"),
    (
        "DELETE",
        "/repos/o/r/issues/7/labels/bug",
        "remove_issue_label",
    ),
    (
        "POST",
        "/repos/o/r/pulls/12/requested_reviewers",
        "request_reviewers",
    ),
    (
        "POST",
        "/repos/o/r/actions/runs/8/rerun",
        "rerun_workflow_run",
    ),
    (
        "POST",
        "/repos/o/r/actions/runs/8/rerun-failed-jobs",
        "rerun_failed_jobs",
    ),
    (
        "POST",
        "/repos/o/r/actions/runs/8/cancel",
        "cancel_workflow_run",
    ),
    (
        "POST",
        "/repos/o/r/actions/workflows/ci.yml/dispatches",
        "dispatch_workflow",
    ),
    ("POST", "/repos/o/r/releases", "create_release"),
    ("POST", "/repos/o/r/statuses/abc123", "create_commit_status"),
];

#[test]
fn github_writes_agents_use_have_write_tools() {
    let m = manifest();
    for (app, host, prefix) in APPS {
        let section = m.apps.iter().find(|a| a.about.id == app).unwrap();
        let writes = &section
            .tools
            .as_ref()
            .unwrap()
            .write
            .as_ref()
            .unwrap()
            .items;
        for (method, path, want) in WRITES {
            let path = format!("{prefix}{path}");
            assert_eq!(
                tool(app, host, &path, method, "{}").as_deref(),
                Some(*want),
                "{app} {method} {path}"
            );
            assert!(
                writes.iter().any(|t| t.id == *want),
                "{app} {want} is a write"
            );
        }
    }
}

/// What no tool names stays without one: refused now that the apps block untooled requests.
#[test]
fn github_requests_left_without_a_tool() {
    for (app, host, prefix) in APPS {
        for (method, path) in [
            ("DELETE", "/repos/o/r"),
            ("GET", "/repos/o/r/actions/secrets"),
            ("GET", "/repos/o/r/actions/variables"),
            ("GET", "/repos/o/r/hooks"),
            ("GET", "/repos/o/r/tarball/main"),
            ("GET", "/repos/o/r/zipball/main"),
            ("PATCH", "/repos/o/r/releases/1"),
            ("DELETE", "/repos/o/r/releases/1"),
            ("GET", "/repos/o/r/statuses/abc123"),
            ("POST", "/repos/o/r/issues/7/assignees"),
            ("DELETE", "/repos/o/r/issues/comments/55"),
            ("POST", "/repos/o/r/forks"),
            ("POST", "/user/repos"),
            ("PATCH", "/repos/o/r/issues/comments/55"),
            ("DELETE", "/repos/o/r/git/refs/heads/x"),
            ("PATCH", "/repos/o/r/git/refs/heads/x"),
            ("PUT", "/repos/o/r/issues/7/labels"),
            ("HEAD", "/repos/o/r"),
        ] {
            let path = format!("{prefix}{path}");
            assert_eq!(
                tool(app, host, &path, method, "{}"),
                None,
                "{app} {method} {path}"
            );
        }
    }
}

/// GitHub reads the leading digits of a number and drops what follows (`pulls/1abc`,
/// `issues/1.json`, `issues/001` are 1), so where a write's path holds one only plain digits
/// select it, and anything else after the digits is refused whatever credential wins.
#[test]
fn github_numbers_of_writes_are_plain_digits() {
    for (app, host, prefix) in APPS {
        for (method, path) in [
            ("PATCH", "/repos/o/r/issues/1abc"),
            ("POST", "/repos/o/r/issues/001/comments"),
            ("PUT", "/repos/o/r/pulls/1.json/merge"),
            ("PATCH", "/repos/o/r/pulls/1.diff"),
            ("POST", "/repos/o/r/pulls/1x/reviews"),
            ("POST", "/repos/o/r/pulls/1/comments/5x/replies"),
            ("POST", "/repos/o/r/actions/runs/8.json/cancel"),
        ] {
            let path = format!("{prefix}{path}");
            assert_eq!(
                tool(app, host, &path, method, "{}"),
                None,
                "{app} {method} {path}"
            );
            assert!(
                unmatched_is_refused(PACKAGE, app, host, &path, None, method),
                "{app} {method} {path}"
            );
        }
        // After a literal last segment GitHub drops nothing (`…/merge.json` is not found), so
        // such an address is an ordinary untooled one.
        let path = format!("{prefix}/repos/o/r/pulls/1/merge.json");
        assert_eq!(tool(app, host, &path, "PUT", "{}"), None, "{app}");
        assert!(
            !unmatched_is_refused(PACKAGE, app, host, &path, None, "PUT"),
            "{app}"
        );
    }
}
