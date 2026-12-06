//! The cards of the built-in GitHub package's Git LFS tools and of the writes added with them
//! (D-564, D-565), rendered from the package's own manifest.
#![allow(clippy::panic)]
use aurora_registry::manifest::Manifest;
use aurora_summary::ApprovalSummary;
use aurora_summary::template::{Input, Unshown, summarize, unshown};
use serde_json::{Value, json};

/// The cards of the 2.x per-endpoint tools are proved on the kept 2.9.0 manifest; the cards of
/// 3.0.0 are in [`manifest_3`] and the tests at the end.
fn manifest() -> Manifest {
    let path = format!(
        "{}/../aurora-registry/tests/fixtures/previous/github-2.9.0.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    Manifest::parse(&std::fs::read_to_string(path).unwrap(), "9.9.9").unwrap()
}

/// The shipped package (3.0.0).
fn manifest_3() -> Manifest {
    let path = format!(
        "{}/../../plugins/builtin/github/plugin.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    Manifest::parse(&std::fs::read_to_string(path).unwrap(), "9.9.9").unwrap()
}

/// The card of `tool` of `app` for a request on `path`, as `(card, what it cannot show)`.
fn card(
    app: &str,
    tool: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> (ApprovalSummary, Option<Unshown>) {
    card_logged(app, tool, method, path, path, body)
}

/// [`card`] of a request whose logged (redacted) path is `path` and whose path as received is
/// `raw_path`.
fn card_logged(
    app: &str,
    tool: &str,
    method: &str,
    path: &str,
    raw_path: &str,
    body: &[u8],
) -> (ApprovalSummary, Option<Unshown>) {
    card_in(&manifest(), app, tool, method, path, raw_path, body)
}

fn card_in(
    m: &Manifest,
    app: &str,
    tool: &str,
    method: &str,
    path: &str,
    raw_path: &str,
    body: &[u8],
) -> (ApprovalSummary, Option<Unshown>) {
    let section = m.apps.iter().find(|a| a.about.id == app).unwrap();
    let approval = section
        .approvals
        .get(tool)
        .unwrap_or_else(|| panic!("no card for {tool}"));
    let length = body.len().to_string();
    let header = |n: &str| {
        if n.eq_ignore_ascii_case("content-type") {
            Some("application/json".to_owned())
        } else if n.eq_ignore_ascii_case("content-length") {
            Some(length.clone())
        } else {
            None
        }
    };
    let inp = Input {
        method,
        host: if app == "github" {
            "github.com"
        } else {
            "ghes.example.org"
        },
        base_path: None,
        path,
        query: None,
        header: &header,
        body_prefix: body,
        truncated: false,
        declared_hosts: &[],
        web_hosts: &[],
        injected_headers: &[],
        raw_path,
        lookups: aurora_summary::template::no_lookups(),
        hints: aurora_summary::template::no_hints(),
        push: None,
    };
    (summarize(approval, &inp), unshown(approval, &inp))
}

fn rows(s: &ApprovalSummary) -> Vec<(&str, &str)> {
    s.fields
        .iter()
        .map(|f| (f.label.as_str(), f.value.as_str()))
        .collect()
}

#[test]
fn a_github_lfs_upload_names_the_repository_counts_its_objects_and_says_what_will_not_upload() {
    let body = serde_json::to_vec(&json!({ "operation": "upload", "transfers": ["basic"],
        "ref": { "name": "refs/heads/main" }, "hash_algo": "sha256",
        "objects": [{ "oid": "a", "size": 1000 }, { "oid": "b", "size": 24 }] }))
    .unwrap();
    let path = "/acme/assets.git/info/lfs/objects/batch";
    let (s, why) = card("github", "git_lfs_push", "POST", path, &body);
    assert_eq!(why, None, "{s:?}");
    assert_eq!(
        rows(&s),
        [
            ("Repository", "acme/assets.git"),
            ("Request", "uploads Git LFS objects"),
            (
                "Note",
                "A new object will not upload: GitHub needs a credential the agent never gets."
            ),
            ("Objects", "2 objects, 1024 bytes in total"),
            ("Ref", "refs/heads/main"),
        ]
    );
    // An Enterprise Server's own storage is reached with the connection's credential.
    let (s, why) = card("github-ghes", "git_lfs_push", "POST", path, &body);
    assert_eq!(why, None, "{s:?}");
    assert!(rows(&s).iter().all(|r| r.0 != "Note"), "{s:?}");
}

#[test]
fn a_github_lfs_lock_card_names_the_file_and_a_release_by_force_says_what_it_breaks() {
    for app in ["github", "github-ghes"] {
        let (s, why) = card(
            app,
            "git_lfs_push",
            "POST",
            "/acme/assets.git/info/lfs/locks",
            br#"{"path":"art/hero.psd","ref":{"name":"refs/heads/main"}}"#,
        );
        assert_eq!(why, None, "{s:?}");
        assert_eq!(
            rows(&s),
            [
                ("Repository", "acme/assets.git"),
                ("Request", "locks a file"),
                ("File to lock", "art/hero.psd"),
                ("Ref", "refs/heads/main"),
            ],
            "{app}"
        );
        let (s, why) = card(
            app,
            "git_lfs_force_unlock",
            "POST",
            "/acme/assets.git/info/lfs/locks/17/unlock",
            br#"{"force":true}"#,
        );
        assert_eq!(why, None, "{s:?}");
        assert_eq!(s.title, "release a file lock by force");
        assert_eq!(
            rows(&s),
            [
                ("Repository", "acme/assets.git"),
                ("Lock", "17"),
                ("Breaks another person's lock", "true"),
            ],
            "{app}"
        );
    }
}

#[test]
fn an_enterprise_lfs_object_upload_names_the_object_and_its_size() {
    let (s, why) = card(
        "github-ghes",
        "git_lfs_push",
        "PUT",
        "/storage/lfs/16/objects/5c4b5505a4547ab91f0f5cf1c26a6621f4a2e8f153951ddd84f39f847e6a5985",
        &[0xff, 0x00, b'{'],
    );
    assert_eq!(why, None, "{s:?}");
    assert_eq!(
        rows(&s),
        [
            (
                "Request",
                "uploads one Git LFS object (its content is not shown)"
            ),
            ("Storage area", "16"),
            (
                "Object",
                "5c4b5505a4547ab91f0f5cf1c26a6621f4a2e8f153951ddd84f39f847e6a5985"
            ),
            ("Size in bytes", "3"),
        ]
    );
}

/// `(tool, method, path below the repository, body, rows after Owner and Repository)`.
type Case = (
    &'static str,
    &'static str,
    &'static str,
    Value,
    &'static [(&'static str, &'static str)],
);

fn cases() -> Vec<Case> {
    vec![
        (
            "update_pull",
            "PATCH",
            "pulls/12",
            json!({"title": "New", "state": "closed", "base": "main", "body": "Why",
                   "maintainer_can_modify": false}),
            &[
                ("Pull request", "12"),
                ("Title", "New"),
                ("State", "closed"),
                ("Into", "main"),
                ("Body", "Why"),
                ("Maintainers can push to it", "false"),
            ],
        ),
        (
            "create_pull_review",
            "POST",
            "pulls/12/reviews",
            json!({"event": "APPROVE", "body": "Looks right", "commit_id": "abc"}),
            &[
                ("Pull request", "12"),
                ("Verdict", "APPROVE"),
                ("Review", "Looks right"),
                ("Commit", "abc"),
            ],
        ),
        (
            "submit_pull_review",
            "POST",
            "pulls/12/reviews/3/events",
            json!({"event": "REQUEST_CHANGES", "body": "Not yet"}),
            &[
                ("Pull request", "12"),
                ("Review number", "3"),
                ("Verdict", "REQUEST_CHANGES"),
                ("Review", "Not yet"),
            ],
        ),
        (
            "create_pull_review_comment",
            "POST",
            "pulls/12/comments",
            json!({"path": "src/a.rs", "line": 9, "side": "RIGHT", "start_line": 7,
                   "start_side": "RIGHT", "commit_id": "abc", "body": "Here"}),
            &[
                ("Pull request", "12"),
                ("File", "src/a.rs"),
                ("Line", "9"),
                ("Side", "RIGHT"),
                ("Start line", "7"),
                ("Start side", "RIGHT"),
                ("Commit", "abc"),
                ("Comment", "Here"),
            ],
        ),
        (
            "reply_pull_review_comment",
            "POST",
            "pulls/12/comments/55/replies",
            json!({"body": "Done"}),
            &[
                ("Pull request", "12"),
                ("Reply to comment", "55"),
                ("Reply", "Done"),
            ],
        ),
        (
            "add_issue_labels",
            "POST",
            "issues/7/labels",
            json!({"labels": ["bug", "urgent"]}),
            &[("Issue", "7"), ("Labels added", "\"bug\", \"urgent\"")],
        ),
        (
            "remove_issue_label",
            "DELETE",
            "issues/7/labels/do-not-merge-before-release-2026",
            Value::Null,
            &[
                ("Issue", "7"),
                ("Label removed", "do-not-merge-before-release-2026"),
            ],
        ),
        (
            "request_reviewers",
            "POST",
            "pulls/12/requested_reviewers",
            json!({"reviewers": ["octo", "mona"], "team_reviewers": ["core"]}),
            &[
                ("Pull request", "12"),
                ("Reviewers", "\"octo\", \"mona\""),
                ("Teams", "\"core\""),
            ],
        ),
        (
            "rerun_workflow_run",
            "POST",
            "actions/runs/8/rerun",
            json!({"enable_debug_logging": true}),
            &[("Run", "8"), ("Debug logging", "true")],
        ),
        (
            "rerun_failed_jobs",
            "POST",
            "actions/runs/8/rerun-failed-jobs",
            Value::Null,
            &[("Run", "8")],
        ),
        (
            "cancel_workflow_run",
            "POST",
            "actions/runs/8/cancel",
            Value::Null,
            &[("Run", "8")],
        ),
        (
            "dispatch_workflow",
            "POST",
            "actions/workflows/ci.yml/dispatches",
            json!({"ref": "main", "inputs": {"target": "staging", "dry_run": false}}),
            &[
                ("Workflow", "ci.yml"),
                ("Ref", "main"),
                ("Inputs", "\"target\" = \"staging\"\n\"dry_run\" = false"),
            ],
        ),
        (
            "create_release",
            "POST",
            "releases",
            json!({"tag_name": "v1.2.0", "target_commitish": "main", "name": "One two",
                   "body": "Notes", "draft": false, "prerelease": true, "make_latest": "true",
                   "generate_release_notes": false, "discussion_category_name": "News"}),
            &[
                ("Tag", "v1.2.0"),
                ("Tag made from", "main"),
                ("Name", "One two"),
                ("Notes", "Notes"),
                ("Draft", "false"),
                ("Pre-release", "true"),
                ("Mark as latest", "true"),
                ("Add generated notes", "false"),
                ("Discussion in", "News"),
            ],
        ),
        (
            "create_commit_status",
            "POST",
            "statuses/6dcb09b5b57875f334f61aebed695e2e4193db5e",
            json!({"state": "success", "context": "ci/build", "description": "Passed",
                   "target_url": "https://ci.example.org/runs/8"}),
            &[
                ("Commit", "6dcb09b5b57875f334f61aebed695e2e4193db5e"),
                ("State", "success"),
                ("Check", "ci/build"),
                ("Description", "Passed"),
                ("Links to", "https://ci.example.org/runs/8"),
            ],
        ),
    ]
}

/// The writes added to the GitHub apps: each card shows whatever the write sends, whole, or
/// nobody is asked.
#[test]
fn every_member_an_added_github_write_may_send_is_a_whole_row_of_its_card() {
    let m = manifest();
    for section in &m.apps {
        let app = &section.about.id;
        for (tool, ..) in cases() {
            let item = section
                .tools
                .iter()
                .filter_map(|t| t.write.as_ref())
                .flat_map(|g| &g.items)
                .find(|t| t.id == tool)
                .unwrap_or_else(|| panic!("{app} has no {tool}"));
            assert!(item.refuse_query, "{app} {tool}");
            let check = item
                .body_check
                .as_ref()
                .unwrap_or_else(|| panic!("{app} {tool} sends any body"));
            let approval = &section.approvals[tool];
            for f in &approval.fields {
                // A number in the address is digits; every other value is whole.
                let number = f.label.ends_with("number")
                    || matches!(
                        f.label.as_str(),
                        "Pull request" | "Issue" | "Run" | "Reply to comment"
                    ) && !format!("{:?}", f.source).starts_with("Body");
                assert!(f.whole || number, "{app} {tool}: `{}` can be cut", f.label);
            }
            if check.refuse_body {
                continue;
            }
            assert!(
                check.json_only && !check.allow_keys.is_empty(),
                "{app} {tool}"
            );
            for key in &check.allow_keys {
                let read = approval
                    .fields
                    .iter()
                    .any(|f| format!("{:?}", f.source).contains(&format!("\"/{key}")));
                assert!(read, "{app} {tool}: `{key}` is sent and not shown");
            }
        }
    }
}

/// A repository named like a token is still named: the logged path would redact it.
#[test]
fn an_added_github_write_names_the_repository_as_sent() {
    let name = "billing-service-deployment-2026-production";
    for (app, prefix) in [("github", ""), ("github-ghes", "/api/v3")] {
        for (tool, method, rest, body, _) in cases() {
            let bytes = if body.is_null() {
                Vec::new()
            } else {
                serde_json::to_vec(&body).unwrap()
            };
            let raw = format!("{prefix}/repos/{name}/{name}/{rest}");
            let logged = format!("{prefix}/repos/[redacted]/[redacted]/{rest}");
            let (s, why) = card_logged(app, tool, method, &logged, &raw, &bytes);
            assert_eq!(why, None, "{app} {tool}: {s:?}");
            assert_eq!(
                rows(&s)[..2],
                [("Owner", name), ("Repository", name)],
                "{app} {tool}"
            );
        }
    }
}

/// GitHub reads a workflow's address by its leading digits (`123-lint.yml`, `+123` and `%31`
/// are workflow 123), so a card never shows a name GitHub would read as another workflow:
/// plain digits, or a name that starts with a letter, `_` or `.`, or nobody is asked.
#[test]
fn a_workflow_name_github_would_read_as_a_number_is_not_asked_about() {
    for (app, prefix) in [("github", ""), ("github-ghes", "/api/v3")] {
        let asked = |workflow: &str| {
            let path = format!("{prefix}/repos/acme/web/actions/workflows/{workflow}/dispatches");
            card(
                app,
                "dispatch_workflow",
                "POST",
                &path,
                br#"{"ref":"main"}"#,
            )
            .1
        };
        for ok in [
            "12079550",
            "ci.yml",
            "_nightly.yml",
            ".hidden.yml",
            "Deploy",
        ] {
            assert_eq!(asked(ok), None, "{app} {ok}");
        }
        for bad in [
            "12079550-lint.yml",
            "12079550.yml",
            "12079550abc",
            "012079550",
            "+12079550",
            "%2012079550",
            "%31%32",
            "12_079550",
            "-1",
        ] {
            assert_eq!(
                asked(bad),
                Some(Unshown::Unread("Workflow".into())),
                "{app} {bad}"
            );
        }
    }
}

/// Inputs are shown one by one, each value whole; anything a line cannot say is not asked about.
#[test]
fn workflow_inputs_are_shown_whole_or_nobody_is_asked() {
    let path = "/repos/acme/web/actions/workflows/ci.yml/dispatches";
    let asked = |body: Value| {
        let body = serde_json::to_vec(&body).unwrap();
        card("github", "dispatch_workflow", "POST", path, &body)
    };
    let long = "x".repeat(600);
    let (s, why) = asked(json!({"ref": "main", "inputs": {"notes": long}}));
    assert_eq!(why, None, "{s:?}");
    assert!(rows(&s).iter().any(|r| r.1.contains(&long)), "{s:?}");
    // A value that would pass for another line stays inside its quotes.
    let (s, why) = asked(json!({"ref": "main", "inputs": {"a": "1\"\n\"b\" = \"2"}}));
    assert_eq!(why, None, "{s:?}");
    assert!(
        rows(&s)
            .iter()
            .any(|r| r.1.contains(r#""a" = "1\"\n\"b\" = \"2""#)),
        "{s:?}"
    );
    let (s, why) = asked(json!({"ref": "main", "inputs": {}}));
    assert_eq!(why, None, "{s:?}");
    for bad in [
        json!({"ref": "main", "inputs": {"a": {"b": "c"}}}),
        json!({"ref": "main", "inputs": {"a": ["c"]}}),
        json!({"ref": "main", "inputs": {"a": null}}),
        json!({"ref": "main", "inputs": ["a"]}),
        json!({"ref": "main", "inputs": "a=b"}),
    ] {
        let (_, why) = asked(bad.clone());
        assert_eq!(why, Some(Unshown::Unread("Inputs".into())), "{bad}");
    }
    let many = |n: usize| -> serde_json::Map<String, Value> {
        (0..n).map(|i| (format!("k{i}"), json!("v"))).collect()
    };
    let (s, why) = asked(json!({"ref": "main", "inputs": many(25)}));
    assert_eq!(why, None, "{s:?}");
    let (_, why) = asked(json!({"ref": "main", "inputs": many(26)}));
    assert_eq!(why, Some(Unshown::TooLong("Inputs".into())));
}

/// A name with a comma in it, which GitHub allows in a label, stays one name on the card: each
/// entry of a list is quoted.
#[test]
fn every_name_of_a_list_is_one_name_on_the_card() {
    let list = |tool: &str, rest: &str, body: Value, label: &str| {
        let path = format!("/repos/acme/web/{rest}");
        let body = serde_json::to_vec(&body).unwrap();
        let (s, why) = card("github", tool, "POST", &path, &body);
        assert_eq!(why, None, "{s:?}");
        rows(&s)
            .iter()
            .find(|r| r.0 == label)
            .map(|r| r.1.to_owned())
    };
    let labels = |names: Value| {
        list(
            "add_issue_labels",
            "issues/7/labels",
            json!({ "labels": names }),
            "Labels added",
        )
    };
    assert_eq!(labels(json!(["bug, ui"])).as_deref(), Some(r#""bug, ui""#));
    assert_eq!(
        labels(json!(["bug", "ui"])).as_deref(),
        Some(r#""bug", "ui""#)
    );
    assert_eq!(
        labels(json!(["a\", \"b"])).as_deref(),
        Some(r#""a\", \"b""#)
    );
    assert_eq!(labels(json!([""])).as_deref(), Some(r#""""#));
    assert_eq!(labels(json!([])).as_deref(), Some("(empty list)"));
    for (key, row) in [("reviewers", "Reviewers"), ("team_reviewers", "Teams")] {
        let said = list(
            "request_reviewers",
            "pulls/12/requested_reviewers",
            json!({ key: ["octo, mona"] }),
            row,
        );
        assert_eq!(said.as_deref(), Some(r#""octo, mona""#), "{key}");
    }
}

#[test]
fn the_added_github_write_cards_show_what_each_request_does() {
    for (app, prefix) in [("github", ""), ("github-ghes", "/api/v3")] {
        for (tool, method, rest, body, want) in cases() {
            let bytes = if body.is_null() {
                Vec::new()
            } else {
                serde_json::to_vec(&body).unwrap()
            };
            let path = format!("{prefix}/repos/acme/web/{rest}");
            let (s, why) = card(app, tool, method, &path, &bytes);
            assert_eq!(why, None, "{app} {tool}: {s:?}");
            let mut all = vec![("Owner", "acme"), ("Repository", "web")];
            all.extend_from_slice(want);
            assert_eq!(rows(&s), all, "{app} {tool}");
        }
    }
}

/// (P6-GL2-6) Every one of the 41 GraphQL routes of 3.0.0, on both apps: the card says what the
/// field does and shows the document and the variables whole, so nobody is asked about a
/// mutation without seeing it.
#[test]
fn every_graphql_route_card_shows_the_change_the_document_and_the_variables_whole() {
    let m = manifest_3();
    let doc = "mutation($i:I!){FIELD(input:$i){clientMutationId}}";
    let mut seen = 0;
    for (app, path) in [("github", "/graphql"), ("github-ghes", "/api/graphql")] {
        let section = m.apps.iter().find(|a| a.about.id == app).unwrap();
        let routes: Vec<(&str, &str)> = section
            .tools
            .iter()
            .flat_map(|t| [&t.read, &t.write])
            .flatten()
            .flat_map(|g| &g.items)
            .flat_map(|t| &t.routes)
            .filter_map(|r| {
                Some((
                    r.id.as_deref()?,
                    r.graphql_fields.as_ref()?.first()?.as_str(),
                ))
            })
            .collect();
        assert_eq!(routes.len(), 41, "{app}");
        for (id, field) in routes {
            let query = doc.replace("FIELD", field);
            let body = serde_json::to_vec(&json!({
                "query": query, "variables": { "i": { "id": "N1", "body": "x" } }
            }))
            .unwrap();
            let (s, why) = card_in(&m, app, id, "POST", path, path, &body);
            assert_eq!(why, None, "{app} {id}: {s:?}");
            let got = rows(&s);
            assert_eq!(got.len(), 3, "{app} {id}: {got:?}");
            assert_eq!(got[0].0, "Change", "{app} {id}");
            assert!(!got[0].1.is_empty(), "{app} {id}");
            assert_eq!(got[1], ("Document", query.as_str()), "{app} {id}");
            assert_eq!(
                got[2],
                ("Variables", r#"{"i":{"id":"N1","body":"x"}}"#),
                "{app} {id}"
            );
            seen += 1;
        }
    }
    assert_eq!(seen, 82);
}

/// The raw card of Other changes shows the document of a GraphQL change that no route names,
/// whole, or says it cannot.
#[test]
fn the_raw_card_of_other_changes_graphql_shows_the_document_whole() {
    let m = manifest_3();
    for (app, path) in [("github", "/graphql"), ("github-ghes", "/api/graphql")] {
        let query =
            "mutation{createProjectV2(input:{ownerId:\"O\",title:\"t\"}){clientMutationId}}";
        let body = serde_json::to_vec(&json!({ "query": query })).unwrap();
        let (s, why) = card_in(&m, app, "other_changes_graphql", "POST", path, path, &body);
        assert_eq!(why, None, "{app}: {s:?}");
        assert_eq!(
            s.title,
            "send a GraphQL change Aurora has no description for"
        );
        let text = format!("{s:?}");
        assert!(text.contains("createProjectV2"), "{app}: {text}");
    }
}
