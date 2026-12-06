//! The built-in GitLab and GitHub file-writing cards say first when a change touches a file
//! that runs CI or says who must review. The cards are rendered from the packages' own manifests.
#![allow(clippy::panic)]
use aurora_registry::manifest::Manifest;
use aurora_summary::ApprovalSummary;
use aurora_summary::template::{
    Found, Input, LookupResult, LookupResults, Unshown, summarize, unshown,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const CI: &str = "Changes CI configuration: this can run code with the project's CI secrets.";
const REVIEW: &str = "Changes who must review.";

struct Request<'a> {
    package: &'a str,
    app: &'a str,
    tool: &'a str,
    method: &'a str,
    path: &'a str,
    /// The path as the gateway redacts it for logs and cards, where it differs.
    redacted: Option<&'a str>,
    body: Value,
    lookups: LookupResults,
}

fn render(r: &Request<'_>) -> (ApprovalSummary, Option<Unshown>) {
    let file = format!(
        "{}/../../plugins/builtin/{}/plugin.yaml",
        env!("CARGO_MANIFEST_DIR"),
        r.package
    );
    let m = Manifest::parse(&std::fs::read_to_string(file).unwrap(), "9.9.9").unwrap();
    let app = m.apps.iter().find(|a| a.about.id == r.app).unwrap();
    let approval = app.approvals.get(r.tool).unwrap();
    let body = serde_json::to_vec(&r.body).unwrap();
    let header = |n: &str| {
        n.eq_ignore_ascii_case("content-type")
            .then(|| "application/json".to_owned())
    };
    let inp = Input {
        method: r.method,
        host: "git.example.org",
        base_path: None,
        path: r.redacted.unwrap_or(r.path),
        query: None,
        header: &header,
        body_prefix: &body,
        truncated: false,
        declared_hosts: &[],
        web_hosts: &[],
        injected_headers: &[],
        raw_path: r.path,
        lookups: &r.lookups,
        hints: aurora_summary::template::no_hints(),
        push: None,
    };
    (summarize(approval, &inp), unshown(approval, &inp))
}

fn commit(actions: Value) -> (ApprovalSummary, Option<Unshown>) {
    render(&Request {
        package: "gitlab",
        app: "gitlab",
        tool: "create_commit",
        method: "POST",
        path: "/api/v4/projects/42/repository/commits",
        redacted: None,
        body: json!({ "branch": "b", "commit_message": "m", "actions": actions }),
        lookups: LookupResults::new(),
    })
}

fn file_write(method: &str, file: &str) -> (ApprovalSummary, Option<Unshown>) {
    render(&Request {
        package: "gitlab",
        app: "gitlab",
        tool: "write_repository_file",
        method,
        path: &format!("/api/v4/projects/42/repository/files/{file}"),
        redacted: None,
        body: json!({ "branch": "b", "commit_message": "m" }),
        lookups: LookupResults::new(),
    })
}

fn github(app: &str, method: &str, file: &str) -> (ApprovalSummary, Option<Unshown>) {
    let prefix = if app == "github" { "" } else { "/api/v3" };
    render(&Request {
        package: "github",
        app,
        tool: "write_contents",
        method,
        path: &format!("{prefix}/repos/o/r/contents/{file}"),
        redacted: None,
        body: json!({ "branch": "b", "message": "m", "content": "aGk=" }),
        lookups: LookupResults::new(),
    })
}

/// The file warnings of a card, which stand before every other row.
fn marks(s: &ApprovalSummary) -> Vec<&str> {
    let is_mark = |v: &str| v.starts_with(CI) || v.starts_with(REVIEW);
    let leading: Vec<&str> = s
        .fields
        .iter()
        .take_while(|f| f.label == "Warning" && is_mark(&f.value))
        .map(|f| f.value.as_str())
        .collect();
    let all = s.fields.iter().filter(|f| is_mark(&f.value)).count();
    assert_eq!(leading.len(), all, "file warnings are not first: {s:?}");
    leading
}

fn ci(file: &str) -> String {
    format!("{CI} File: \"{file}\"")
}

fn review(file: &str) -> String {
    format!("{REVIEW} File: \"{file}\"")
}

#[test]
fn a_commit_that_updates_the_ci_file_says_so() {
    let (s, why) = commit(json!([
        { "action": "update", "file_path": "src/a.rs", "content": "x" },
        { "action": "update", "file_path": ".gitlab-ci.yml", "content": "x" },
    ]));
    assert_eq!(why, None, "{s:?}");
    assert_eq!(marks(&s), [ci(".gitlab-ci.yml")]);
}

#[test]
fn a_move_into_or_out_of_the_gitlab_folder_says_so() {
    let (s, _) = commit(json!([
        { "action": "move", "file_path": ".gitlab/ci/a.yml", "previous_path": "a.yml" },
    ]));
    assert_eq!(marks(&s), [ci(".gitlab/ci/a.yml")]);
    let (s, _) = commit(json!([
        { "action": "move", "file_path": "b.yml", "previous_path": ".gitlab/ci/b.yml" },
    ]));
    assert_eq!(marks(&s), [ci(".gitlab/ci/b.yml")]);
}

#[test]
fn a_delete_of_codeowners_says_who_must_review_changes() {
    for file in ["CODEOWNERS", "docs/CODEOWNERS"] {
        let (s, why) = commit(json!([{ "action": "delete", "file_path": file }]));
        assert_eq!(why, None, "{s:?}");
        assert_eq!(marks(&s), [review(file)], "{file}");
    }
    // The one in the `.gitlab` folder is both.
    let (s, _) = commit(json!([{ "action": "delete", "file_path": ".gitlab/CODEOWNERS" }]));
    assert_eq!(
        marks(&s),
        [ci(".gitlab/CODEOWNERS"), review(".gitlab/CODEOWNERS")]
    );
}

#[test]
fn a_file_outside_the_list_says_neither() {
    let (s, _) = commit(json!([
        { "action": "create", "file_path": ".GitLab-ci.yml" },
        { "action": "create", "file_path": "sub/.gitlab-ci.yml" },
        { "action": "create", "file_path": ".gitlab-ci.yml.bak" },
        { "action": "create", "file_path": ".gitlab" },
        { "action": "create", "file_path": "x/.gitlab/y.yml" },
        { "action": "create", "file_path": "src/CODEOWNERS" },
        { "action": "create", "file_path": "codeowners" },
        { "action": "move", "file_path": "b", "previous_path": "a" },
    ]));
    assert!(marks(&s).is_empty(), "{s:?}");
    let (s, _) = file_write("PUT", "setup.md");
    assert!(marks(&s).is_empty(), "{s:?}");
    let (s, _) = github("github", "PUT", "src/.github/workflows/x.yml");
    assert!(marks(&s).is_empty(), "{s:?}");
}

/// A spelling the server would take for the same file is the same file.
#[test]
fn another_spelling_of_a_marked_path_is_marked() {
    for file in [
        "./.gitlab-ci.yml",
        "/.gitlab-ci.yml",
        "a/../.gitlab-ci.yml",
        ".//.gitlab-ci.yml",
    ] {
        let (s, _) = commit(json!([{ "action": "update", "file_path": file }]));
        assert_eq!(marks(&s), [ci(".gitlab-ci.yml")], "{file}");
    }
    for file in ["%2Egitlab-ci.yml", ".gitlab%2Dci.yml"] {
        let (s, _) = file_write("PUT", file);
        assert_eq!(marks(&s), [ci(".gitlab-ci.yml")], "{file}");
    }
}

#[test]
fn a_file_write_of_a_marked_file_says_so() {
    for method in ["POST", "PUT", "DELETE"] {
        let (s, why) = file_write(method, ".gitlab-ci.yml");
        assert_eq!(why, None, "{s:?}");
        assert_eq!(marks(&s), [ci(".gitlab-ci.yml")], "{method}");
        let (s, _) = file_write(method, "CODEOWNERS");
        assert_eq!(marks(&s), [review("CODEOWNERS")], "{method}");
    }
}

#[test]
fn a_github_workflow_action_or_codeowners_write_says_so() {
    for app in ["github", "github-ghes"] {
        for file in [
            ".github/workflows/x.yml",
            ".github/actions/setup/action.yml",
        ] {
            for method in ["PUT", "DELETE"] {
                let (s, why) = github(app, method, file);
                assert_eq!(why, None, "{s:?}");
                assert_eq!(marks(&s), [ci(file)], "{app} {method} {file}");
            }
        }
        for file in ["CODEOWNERS", "docs/CODEOWNERS", ".github/CODEOWNERS"] {
            let (s, _) = github(app, "PUT", file);
            assert_eq!(marks(&s), [review(file)], "{app} {file}");
        }
        for file in ["README.md", ".github/dependabot.yml", ".github/workflows"] {
            let (s, _) = github(app, "PUT", file);
            assert!(marks(&s).is_empty(), "{app} {file}: {s:?}");
        }
    }
}

/// A suggestion's file is what the card read for it.
fn suggestions(tool: &str, files: &[&str]) -> (ApprovalSummary, Option<Unshown>) {
    let take = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    let mut lookups = LookupResults::new();
    lookups.insert(
        "merge_request".to_owned(),
        LookupResult::Verified(take(&[
            ("reference", "g/p!3"),
            ("title", "T"),
            ("branch", "b"),
            ("branch_project", "42"),
        ])),
    );
    lookups.insert(
        "suggestion".to_owned(),
        LookupResult::Each(
            files
                .iter()
                .enumerate()
                .map(|(i, file)| Found {
                    wanted: (i + 1).to_string(),
                    result: Ok(take(&[
                        ("file", file),
                        ("first_line", "1"),
                        ("last_line", "1"),
                        ("open", "true"),
                        ("text", "x"),
                    ])),
                })
                .collect(),
        ),
    );
    let (path, body) = if tool == "apply_suggestion" {
        ("/api/v4/suggestions/1/apply", json!({}))
    } else {
        (
            "/api/v4/suggestions/batch_apply",
            json!({ "ids": (1..=files.len()).collect::<Vec<_>>() }),
        )
    };
    render(&Request {
        package: "gitlab",
        app: "gitlab",
        tool,
        method: "PUT",
        path,
        redacted: None,
        body,
        lookups,
    })
}

fn file_row(s: &ApprovalSummary) -> &str {
    let row = s.fields.iter().find(|f| f.label == "File");
    row.map_or_else(|| panic!("no File row: {s:?}"), |f| f.value.as_str())
}

#[test]
fn a_github_file_change_names_the_whole_path() {
    for app in ["github", "github-ghes"] {
        for (sent, shown) in [
            (
                ".github/workflows/deploy.yml",
                ".github/workflows/deploy.yml",
            ),
            ("docs/a%20b/%5Bx%5D.md", "docs/a b/[x].md"),
            ("README.md", "README.md"),
        ] {
            let (s, why) = github(app, "PUT", sent);
            assert_eq!(why, None, "{s:?}");
            assert_eq!(file_row(&s), shown, "{app}");
        }
        // Longer than a card line: a block, still to the end.
        let long = format!("src/{}/end.rs", "d/".repeat(300));
        let (s, why) = github(app, "DELETE", &long);
        assert_eq!(why, None, "{s:?}");
        assert_eq!(file_row(&s), long, "{app}");
    }
}

/// A long name with a digit looks like a secret to the redaction of logged paths: the card
/// still names the file that changes.
#[test]
fn a_github_file_name_is_not_redacted_off_its_card() {
    let (s, why) = render(&Request {
        package: "github",
        app: "github",
        tool: "write_contents",
        method: "PUT",
        path: "/repos/o/r/contents/ci/deploy-production-v2.config.yml",
        redacted: Some("/repos/o/r/contents/ci/[redacted]"),
        body: json!({ "branch": "b", "message": "m", "content": "aGk=" }),
        lookups: LookupResults::new(),
    });
    assert_eq!(why, None, "{s:?}");
    assert_eq!(file_row(&s), "ci/deploy-production-v2.config.yml");
}

#[test]
fn a_github_path_too_long_to_show_whole_is_not_asked_about() {
    for app in ["github", "github-ghes"] {
        let (s, why) = github(app, "PUT", &format!("a/{}", "x".repeat(17 * 1024)));
        assert_eq!(why, Some(Unshown::TooLong("File".into())), "{app}");
        assert_eq!(file_row(&s), "not verified: too large", "{app}");
    }
}

#[test]
fn applying_a_suggestion_to_a_marked_file_says_so() {
    let (s, why) = suggestions("apply_suggestion", &[".gitlab-ci.yml"]);
    assert_eq!(why, None, "{s:?}");
    assert_eq!(marks(&s), [ci(".gitlab-ci.yml")]);
    let (s, why) = suggestions(
        "apply_suggestions",
        &["src/a.rs", "CODEOWNERS", ".gitlab/a.yml", "CODEOWNERS"],
    );
    assert_eq!(why, None, "{s:?}");
    assert_eq!(marks(&s), [ci(".gitlab/a.yml"), review("CODEOWNERS")]);
    let (s, _) = suggestions("apply_suggestion", &["src/a.rs"]);
    assert!(marks(&s).is_empty(), "{s:?}");
}

/// More marked files than a card has rows for: each kind still warns, and nothing of the card
/// is pushed off it or refused for the warnings.
#[test]
fn many_marked_files_still_warn_and_refuse_nothing() {
    let mut actions: Vec<Value> = (0..60)
        .map(|i| json!({ "action": "delete", "file_path": format!(".gitlab/{i}.yml") }))
        .collect();
    actions.push(json!({ "action": "delete", "file_path": "CODEOWNERS" }));
    let (s, why) = commit(Value::Array(actions));
    assert_eq!(why, None, "{s:?}");
    assert_eq!(
        marks(&s),
        [
            format!("{CI} 60 files, the first is \".gitlab/0.yml\""),
            review("CODEOWNERS"),
        ]
    );
    assert!(s.fields.iter().any(|f| f.label == "Message"), "{s:?}");
    assert!(s.fields.iter().any(|f| f.label == "Files"), "{s:?}");
}

/// A name cannot draw a second warning line or hide a character.
#[test]
fn a_marked_name_is_written_out() {
    let (s, _) = commit(json!([
        { "action": "delete", "file_path": ".gitlab/a\"\n\u{202e}b" },
    ]));
    assert_eq!(marks(&s), [ci(".gitlab/a\\\"\\n\\u{202E}b")]);
}
