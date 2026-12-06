#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! FIX-159 (D-329, C-930): the shared winner rule and scope check the gateway and the simulator
//! both call. The simulate == gateway table tests (`aurora-api` `simulate_apps.rs`, `aurora-gateway`
//! `apps.rs::read_only_custom_grant_decides_the_simulate_table`) cover the end-to-end decisions.
use aurora_registry::Manifest;
use aurora_registry::identify::{
    AppMatch, Rank, identify_app, identify_instance_app, identify_tool, narrow, scope_missing,
    unmatched_tags,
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

/// The snapshot of one built-in package.
fn built_in(package: &str) -> Snapshot {
    // A kept earlier version (`gitlab-1.20.0`) is read from the fixtures: the older mechanisms
    // (FIX-341, FIX-343) are proved on the package that carried them.
    let file = match package.split_once('-').filter(|(_, v)| v.contains('.')) {
        Some((id, version)) => format!(
            "{}/tests/fixtures/previous/{id}-{version}.yaml",
            env!("CARGO_MANIFEST_DIR")
        ),
        None => format!(
            "{}/../../plugins/builtin/{package}/plugin.yaml",
            env!("CARGO_MANIFEST_DIR")
        ),
    };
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
    Snapshot::from_slice(&compile(&[p], &[], &[], 1).unwrap().json).unwrap()
}

/// The app serving `host path`, on a registered instance when the host is not one the package
/// names.
fn built_in_app<'a>(snap: &'a Snapshot, app: &str, host: &str, path: &str) -> AppMatch<'a> {
    let found = identify_app(snap, host, 443, path)
        .or_else(|| identify_instance_app(snap, app, path))
        .unwrap_or_else(|| panic!("no app for {host}{path}"));
    assert_eq!(found.app.app_id, app, "{host}{path}");
    found
}

/// Whether the request, having selected no tool, is refused under every grant.
pub(crate) fn unmatched_is_refused(
    package: &str,
    app: &str,
    host: &str,
    path: &str,
    query: Option<&str>,
    method: &str,
) -> bool {
    let snap = built_in(package);
    let found = built_in_app(&snap, app, host, path);
    unmatched_tags(
        &found,
        host,
        443,
        path,
        query,
        method,
        b"",
        false,
        &[],
        None,
    )
    .tags
    .ambiguous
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
    let body = br#"{"branch":"b","commit_message":"m"}"#;
    built_in_tool_of(package, app, host, path, query, method, body)
}

/// [`built_in_tool`] of a request with this body.
pub(crate) fn built_in_tool_of(
    package: &str,
    app: &str,
    host: &str,
    path: &str,
    query: Option<&str>,
    method: &str,
    body: &[u8],
) -> Option<String> {
    let snap = built_in(package);
    let found = built_in_app(&snap, app, host, path);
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

/// An address that would be a tool but for what follows the digits of a number is no tool and
/// is refused whatever credential wins: the server reads it as the number, so sent as an
/// untooled one it would step around the rules that name the tool.
#[test]
fn a_suffixed_number_selects_no_tool_and_is_refused_whoever_wins() {
    let mr = "/api/v4/projects/42/merge_requests";
    for (path, method) in [
        ("/api/v4/projects/42/issues/1.json".to_owned(), "PUT"),
        ("/api/v4/projects/42/issues/1.txt".to_owned(), "GET"),
        ("/api/v4/projects/42/issues/1.json/notes".to_owned(), "POST"),
        (format!("{mr}/1.json"), "PUT"),
        (format!("{mr}/1.json/merge"), "PUT"),
        ("/api/v4/suggestions/5.json/apply".to_owned(), "PUT"),
    ] {
        assert_eq!(
            built_in_tool("gitlab-1.20.0", "gitlab", "gitlab.com", &path, None, method),
            None,
            "{method} {path}"
        );
        assert!(
            unmatched_is_refused("gitlab-1.20.0", "gitlab", "gitlab.com", &path, None, method),
            "{method} {path}"
        );
    }
    // A request no tool is near stays an ordinary untooled one.
    for (path, method) in [
        ("/api/v4/projects/42/variables", "GET"),
        ("/api/v4/projects/42/issues/1.json", "PATCH"),
    ] {
        assert!(
            !unmatched_is_refused("gitlab-1.20.0", "gitlab", "gitlab.com", path, None, method),
            "{method} {path}"
        );
    }
}

/// A server that drops a format suffix from the end of an address acts on `…/merge.json` as on
/// `…/merge`: such an address is no tool and is refused whatever credential wins.
#[test]
fn a_format_suffix_on_a_tool_address_is_refused_whoever_wins() {
    let p = "/api/v4/projects/42";
    for (rest, method) in [
        ("issues/1/notes.json", "POST"),
        ("issues/1/notes.JSON", "POST"),
        ("issues/1/notes.txt", "POST"),
        ("issues/1/notes%2Ejson", "POST"),
        ("issues/1/notes%2ejson", "POST"),
        ("issues/1/notes.json/", "POST"),
        ("issues/1/notes.a.json", "POST"),
        ("issues/1.json/notes.json", "POST"),
        ("merge_requests/1/merge.json", "PUT"),
        ("pipeline.json", "POST"),
        ("repository/branches.json", "POST"),
        ("repository/commits.json", "POST"),
    ] {
        let path = format!("{p}/{rest}");
        assert_eq!(
            built_in_tool("gitlab-1.20.0", "gitlab", "gitlab.com", &path, None, method),
            None,
            "{method} {path}"
        );
        assert!(
            unmatched_is_refused("gitlab-1.20.0", "gitlab", "gitlab.com", &path, None, method),
            "{method} {path}"
        );
    }
    // Git's own addresses and Git LFS's too.
    for (path, query, method) in [
        ("/api/v4/suggestions/27/apply.json", None, "PUT"),
        ("/group/demo.git/info/lfs/locks.json", None, "POST"),
        ("/group/demo.git/git-receive-pack.json", None, "POST"),
    ] {
        assert!(
            unmatched_is_refused("gitlab-1.20.0", "gitlab", "gitlab.com", path, query, method),
            "{method} {path}"
        );
    }
    // A branch or file name keeps its suffix: the request is its tool's. Without the suffix no
    // tool would take the others either.
    assert_eq!(
        built_in_tool(
            "gitlab-1.20.0",
            "gitlab",
            "gitlab.com",
            "/api/v4/projects/42/repository/branches/main.json",
            None,
            "DELETE"
        )
        .as_deref(),
        Some("delete_branch")
    );
    for (rest, method) in [
        ("repository/branches/main.json", "PATCH"),
        ("variables.json", "GET"),
        ("issues/1/notes.json", "PATCH"),
    ] {
        let path = format!("{p}/{rest}");
        assert!(
            !unmatched_is_refused("gitlab-1.20.0", "gitlab", "gitlab.com", &path, None, method),
            "{method} {path}"
        );
    }
    // An app that does not say its server drops suffixes keeps such a name as any other.
    assert!(!unmatched_is_refused(
        "github",
        "github",
        "api.github.com",
        "/repos/o/r/pulls/1/merge.json",
        None,
        "PUT"
    ));
}

/// A request that a git tool and another tool both reach is neither: a file named like a git
/// service is no fetch that a read grant allows, and nothing under the REST prefix is git.
#[test]
fn a_rest_path_that_ends_like_a_git_service_selects_no_tool() {
    let gl = |path: &str, query: Option<&str>, method: &str| {
        built_in_tool("gitlab-1.20.0", "gitlab", "gitlab.com", path, query, method)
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
        ("gitlab-1.20.0", "gitlab", "gitlab.com"),
        ("gitlab-1.20.0", "gitlab", "gitlab.example.org"),
        ("github-2.9.0", "github", "github.com"),
        ("github-2.9.0", "github-ghes", "ghes.example.org"),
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
            "gitlab-1.20.0",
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

/// Git LFS on the shipped GitLab package: the batch body's `operation` picks the tool, the
/// object and lock paths go by method, and a name like a git service on one of them selects
/// neither.
#[test]
fn gitlab_lfs_requests_select_the_lfs_tools() {
    let gl = |path: &str, method: &str, body: &str| {
        built_in_tool_of(
            "gitlab-1.20.0",
            "gitlab",
            "gitlab.com",
            path,
            None,
            method,
            body.as_bytes(),
        )
    };
    let batch = "/g/sub/demo.git/info/lfs/objects/batch";
    for (body, tool) in [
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
        (r#"{"nested":{"operation":"upload"}}"#, None),
        ("operation=download", None),
    ] {
        assert_eq!(gl(batch, "POST", body).as_deref(), tool, "{body}");
    }
    let repo = "/g/demo.git";
    for (method, path, tool) in [
        ("GET", "/gitlab-lfs/objects/ab12", "git_lfs_fetch"),
        ("GET", "/gitlab-lfs/objects/ab12/5", "git_lfs_fetch"),
        ("PUT", "/gitlab-lfs/objects/ab12/5", "git_lfs_push"),
        ("POST", "/info/lfs/objects/verify", "git_lfs_push"),
        ("GET", "/info/lfs/locks", "git_lfs_fetch"),
        ("POST", "/info/lfs/locks", "git_lfs_push"),
        // Asks which locks are whose: a read.
        ("POST", "/info/lfs/locks/verify", "git_lfs_fetch"),
        ("POST", "/info/lfs/locks/7/unlock", "git_lfs_push"),
    ] {
        let path = format!("{repo}{path}");
        assert_eq!(
            gl(&path, method, "{}").as_deref(),
            Some(tool),
            "{method} {path}"
        );
    }
    for (method, path) in [
        ("POST", "/g/demo.git/gitlab-lfs/objects/ab12"),
        ("GET", "/g/demo/gitlab-lfs/objects/ab12"),
        ("GET", "/g/.git/info/lfs/locks"),
        ("GET", "/api/v4/projects/demo.git/info/lfs/locks"),
        ("PUT", "/api/x.git/gitlab-lfs/objects/ab12/5"),
        ("DELETE", "/g/demo.git/info/lfs/locks/7"),
        ("PUT", "/g/r/-/update/main/x.git/gitlab-lfs/objects/a/1"),
        // Could be a git fetch or an LFS download.
        ("GET", "/g/demo.git/gitlab-lfs/objects/git-upload-pack"),
    ] {
        assert_eq!(gl(path, method, "{}"), None, "{method} {path}");
    }
}

/// Releasing a lock by force is its own tool: the body's `force` picks it, only as `true`;
/// a plain release only without it or as `false`; anything else is neither.
#[test]
fn gitlab_lfs_a_release_by_force_is_its_own_tool() {
    let unlock = |body: &str| {
        built_in_tool_of(
            "gitlab-1.20.0",
            "gitlab",
            "gitlab.com",
            "/g/demo.git/info/lfs/locks/7/unlock",
            None,
            "POST",
            body.as_bytes(),
        )
    };
    for (body, tool) in [
        (r#"{"force":true}"#, Some("git_lfs_force_unlock")),
        (
            r#"{"force":true,"ref":{"name":"refs/heads/main"}}"#,
            Some("git_lfs_force_unlock"),
        ),
        (r#"{"force":false}"#, Some("git_lfs_push")),
        (
            r#"{"ref":{"name":"refs/heads/main"}}"#,
            Some("git_lfs_push"),
        ),
        ("{}", Some("git_lfs_push")),
        (r#"{"force":"true"}"#, None),
        (r#"{"force":"false"}"#, None),
        (r#"{"force":1}"#, None),
        (r#"{"force":null}"#, None),
        (r#"{"Force":true}"#, None),
        (r#"{"force":false,"FORCE":true}"#, None),
        (r#"{"force":false,"force":true}"#, None),
        (r#"{"force":true,"force":false}"#, None),
        ("force=true", None),
        ("", None),
    ] {
        assert_eq!(unlock(body).as_deref(), tool, "{body}");
    }
}

/// Under a `-` segment are a server's own routes: a path there that ends like a git operation
/// is no git tool, and is refused whoever sends it.
#[test]
fn a_path_under_a_dash_segment_is_no_git_tool() {
    for (package, app, host) in [
        ("gitlab-1.20.0", "gitlab", "gitlab.com"),
        ("github-2.9.0", "github", "github.com"),
    ] {
        for (path, query, method) in [
            ("/g/r/-/x.git/git-upload-pack", None, "POST"),
            ("/g/r/-/x.git/git-receive-pack", None, "POST"),
            ("/-/x/git-upload-pack", None, "POST"),
            (
                "/g/-/x.git/info/refs",
                Some("service=git-upload-pack"),
                "GET",
            ),
            ("/g/r/-/info/refs", Some("service=git-receive-pack"), "GET"),
        ] {
            assert_eq!(
                built_in_tool(package, app, host, path, query, method),
                None,
                "{app} {method} {path}"
            );
            assert!(
                unmatched_is_refused(package, app, host, path, query, method),
                "{app} {method} {path}"
            );
        }
        // A name that only holds a `-` is a name.
        assert_eq!(
            built_in_tool(
                package,
                app,
                host,
                "/g-/-r/x-.git/git-upload-pack",
                None,
                "POST"
            )
            .as_deref(),
            Some("git_fetch"),
            "{app}"
        );
    }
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
