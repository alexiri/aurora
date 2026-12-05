#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! FIX-159 (D-329, C-930): the shared winner rule and scope check the gateway and the simulator
//! both call. The simulate == gateway table tests (`aurora-api` `simulate_apps.rs`, `aurora-gateway`
//! `apps.rs::read_only_custom_grant_decides_the_simulate_table`) cover the end-to-end decisions.
use aurora_registry::Manifest;
use aurora_registry::identify::{
    Rank, identify_app, identify_instance_app, identify_tool, narrow, scope_missing,
};
use aurora_registry::index::Snapshot;
use aurora_registry::snapshot::{ActivePackage, compile};

fn r(is_app: bool, path_limited: bool, workspace: bool) -> Rank {
    Rank {
        is_app,
        path_limited,
        workspace,
    }
}

#[test]
fn the_winner_rule_prefers_app_then_path_then_workspace() {
    // (candidates, indices that survive)
    let table: Vec<(Vec<Rank>, Vec<usize>)> = vec![
        (vec![], vec![]),
        (vec![r(false, false, false)], vec![0]),
        // An app connection beats a generic secret, whatever the scope.
        (vec![r(false, false, true), r(true, false, false)], vec![1]),
        // A path-limited secret beats a whole-host one; workspace beats organization after that.
        (vec![r(false, false, true), r(false, true, false)], vec![1]),
        (vec![r(true, false, false), r(true, false, true)], vec![1]),
        // Two of the same rank stay ambiguous.
        (vec![r(true, false, true), r(true, false, true)], vec![0, 1]),
        (
            vec![r(true, false, false), r(true, false, false)],
            vec![0, 1],
        ),
    ];
    for (cands, want) in table {
        assert_eq!(narrow(&cands), want, "{cands:?}");
    }
}

#[test]
fn a_tool_scope_is_missing_only_when_both_sides_are_known() {
    let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    assert!(scope_missing(&s(&["read:b"]), &s(&["read:a"])));
    assert!(!scope_missing(&s(&["read:a", "read:b"]), &s(&["read:a"])));
    // Unknown scopes never refuse; a tool with no requirement is never missing one.
    assert!(!scope_missing(&s(&["read:b"]), &[]));
    assert!(!scope_missing(&[], &s(&["read:a"])));
}

/// The tool a request of a built-in package's app selects, on a registered instance when the
/// host is not one the package names.
fn built_in_tool(
    package: &str,
    app: &str,
    host: &str,
    path: &str,
    query: Option<&str>,
    method: &str,
) -> Option<String> {
    let file = format!(
        "{}/../../plugins/builtin/{package}/plugin.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut m = Manifest::parse(&std::fs::read_to_string(&file).unwrap(), "9.9.9").unwrap();
    for a in &mut m.apps {
        a.agent = None;
    }
    let p = ActivePackage {
        manifest: m,
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    let snap = Snapshot::from_slice(&compile(&[p], &[], &[], 1).unwrap().json).unwrap();
    let found = identify_app(&snap, host, 443, path)
        .or_else(|| identify_instance_app(&snap, app, path))
        .unwrap_or_else(|| panic!("no app for {host}{path}"));
    assert_eq!(found.app.app_id, app, "{host}{path}");
    let body = br#"{"branch":"b","commit_message":"m"}"#;
    identify_tool(
        &found,
        host,
        443,
        path,
        query,
        method,
        body,
        false,
        &[],
        None,
    )
    .map(|t| t.id.clone())
}

/// A request that a git tool and another tool both reach is neither: a file named like a git
/// service is no fetch that a read grant allows, and nothing under the REST prefix is git.
#[test]
fn a_rest_path_that_ends_like_a_git_service_selects_no_tool() {
    let gl = |path: &str, query: Option<&str>, method: &str| {
        built_in_tool("gitlab", "gitlab", "gitlab.com", path, query, method)
    };
    let files = "/api/v4/projects/42/repository/files";
    for (path, query, method) in [
        (format!("{files}/git-upload-pack"), None, "POST"),
        (format!("{files}/git-upload-pack"), None, "GET"),
        (format!("{files}/git-receive-pack"), None, "POST"),
        // No other tool reaches these: the git tools never match under the API.
        (
            "/api/v4/projects/42/info/refs".to_owned(),
            Some("service=git-upload-pack"),
            "GET",
        ),
        (
            "/api/v4/projects/42/info/refs".to_owned(),
            Some("service=git-receive-pack"),
            "GET",
        ),
        ("/api/v4/users/5/git-upload-pack".to_owned(), None, "POST"),
        ("/api/v4/users/5/git-receive-pack".to_owned(), None, "POST"),
        ("/api/graphql/git-upload-pack".to_owned(), None, "POST"),
    ] {
        assert_eq!(gl(&path, query, method), None, "{method} {path} {query:?}");
    }
    // The same on a server whose git and REST paths share a host.
    assert_eq!(
        built_in_tool(
            "github",
            "github-ghes",
            "ghes.example.org",
            "/api/v3/repos/o/r/contents/git-upload-pack",
            None,
            "GET"
        ),
        None
    );
    // Under the Enterprise API too, where no other tool reaches.
    for (path, query, method) in [
        ("/api/v3/users/x/git-upload-pack", None, "POST"),
        (
            "/api/v3/repos/o/r/info/refs",
            Some("service=git-receive-pack"),
            "GET",
        ),
    ] {
        assert_eq!(
            built_in_tool(
                "github",
                "github-ghes",
                "ghes.example.org",
                path,
                query,
                method
            ),
            None,
            "{method} {path}"
        );
    }
    // The file itself is still read, and an ordinary file still written.
    assert_eq!(
        gl(&format!("{files}/setup.md"), None, "POST").as_deref(),
        Some("write_repository_file")
    );
}

#[test]
fn git_over_https_still_selects_the_git_tools() {
    for (package, app, host) in [
        ("gitlab", "gitlab", "gitlab.com"),
        ("gitlab", "gitlab", "gitlab.example.org"),
        ("github", "github", "github.com"),
        ("github", "github-ghes", "ghes.example.org"),
    ] {
        for repo in ["/group/demo.git", "/group/demo", "/api-team/api.git"] {
            for (suffix, query, method, tool) in [
                (
                    "/info/refs",
                    Some("service=git-upload-pack"),
                    "GET",
                    "git_fetch",
                ),
                ("/git-upload-pack", None, "POST", "git_fetch"),
                (
                    "/info/refs",
                    Some("service=git-receive-pack"),
                    "GET",
                    "git_push",
                ),
                ("/git-receive-pack", None, "POST", "git_push"),
            ] {
                let path = format!("{repo}{suffix}");
                assert_eq!(
                    built_in_tool(package, app, host, &path, query, method).as_deref(),
                    Some(tool),
                    "{app} {method} {path} {query:?}"
                );
            }
        }
    }
    // A GitLab project in subgroups.
    assert_eq!(
        built_in_tool(
            "gitlab",
            "gitlab",
            "gitlab.com",
            "/a/b/c/demo.git/git-upload-pack",
            None,
            "POST"
        )
        .as_deref(),
        Some("git_fetch")
    );
}

/// (FIX-215, SEC-04/SEC-59) The shipped atlassian package: a host entry's `path_prefix` covers
/// whole path segments, so no credential is selected on a sibling path of the same host.
#[test]
fn atlassian_path_prefixes_cover_whole_segments_only() {
    let path = format!(
        "{}/../../plugins/builtin/atlassian/plugin.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut m = Manifest::parse(&std::fs::read_to_string(&path).unwrap(), "9.9.9").unwrap();
    // The agent files are digested from the stored archive; identification never reads them.
    for a in &mut m.apps {
        a.agent = None;
    }
    let p = ActivePackage {
        manifest: m,
        digest: "d".into(),
        publisher: "aurora".into(),
        hooks_digest: None,
    };
    let snap = Snapshot::from_slice(&compile(&[p], &[], &[], 1).unwrap().json).unwrap();
    let app_at = |path: &str| {
        identify_app(&snap, "api.atlassian.com", 443, path).map(|m| m.app.app_id.clone())
    };
    assert_eq!(
        app_at("/ex/jira/c1/rest/api/3/myself").as_deref(),
        Some("jira")
    );
    assert_eq!(app_at("/ex/jira").as_deref(), Some("jira"));
    assert_eq!(app_at("/ex/jiraxyz/c1"), None);
    assert_eq!(
        app_at("/ex/confluence/c1/wiki/api/v2/pages").as_deref(),
        Some("confluence")
    );
    assert_eq!(app_at("/ex/confluencex"), None);
    assert_eq!(app_at("/oauth/tokenx"), None);
    // A registered Jira Data Center instance: `/rest` covers the REST API, not `/restricted`.
    let inst = |path: &str| {
        identify_instance_app(&snap, "jira-dc", path).map(|m| m.entry.path_prefix.clone())
    };
    assert_eq!(inst("/rest/api/2/issue"), Some(Some("/rest".to_owned())));
    assert_eq!(inst("/rest"), Some(Some("/rest".to_owned())));
    assert_eq!(inst("/restricted"), None);
    assert_eq!(inst("/restricted/api/2/issue"), None);
}
