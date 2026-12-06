//! (P6-GL2-6) The shipped GitHub package, 3.0.0 (the Enterprise app on the instance `localhost`),
//! through the real pipeline: a GraphQL mutation lands in the tool of what it does and in no
//! other, whatever is not exactly one mapped field is Other changes (which always asks and is
//! never sent without an approval), another case of a named route is refused, and a refused
//! path is refused in every spelling.

use super::*;

const JSON: &str = "Content-Type: application/json\r\n";
const GRAPHQL: &str = "/api/graphql";

/// `(field, tool)` of the 41 mapped mutations.
const FIELDS: &[(&str, &str)] = &[
    ("addComment", "comment"),
    ("updateIssueComment", "comment"),
    ("addDiscussionComment", "comment"),
    ("updateDiscussionComment", "comment"),
    ("createIssue", "change_issues"),
    ("updateIssue", "change_issues"),
    ("closeIssue", "change_issues"),
    ("reopenIssue", "change_issues"),
    ("addLabelsToLabelable", "change_issues"),
    ("removeLabelsFromLabelable", "change_issues"),
    ("replaceActorsForAssignable", "change_issues"),
    ("updateIssueIssueType", "change_issues"),
    ("pinIssue", "change_issues"),
    ("unpinIssue", "change_issues"),
    ("lockLockable", "change_issues"),
    ("unlockLockable", "change_issues"),
    ("addSubIssue", "change_issues"),
    ("removeSubIssue", "change_issues"),
    ("addBlockedBy", "change_issues"),
    ("removeBlockedBy", "change_issues"),
    ("createDiscussion", "change_issues"),
    ("updateDiscussion", "change_issues"),
    ("createPullRequest", "change_pull_requests"),
    ("updatePullRequest", "change_pull_requests"),
    ("closePullRequest", "change_pull_requests"),
    ("reopenPullRequest", "change_pull_requests"),
    ("markPullRequestReadyForReview", "change_pull_requests"),
    ("convertPullRequestToDraft", "change_pull_requests"),
    ("requestReviews", "change_pull_requests"),
    ("requestReviewsByLogin", "change_pull_requests"),
    ("revertPullRequest", "change_pull_requests"),
    ("disablePullRequestAutoMerge", "change_pull_requests"),
    ("addPullRequestReview", "review"),
    ("submitPullRequestReview", "review"),
    ("createLinkedBranch", "change_code"),
    ("updatePullRequestBranch", "change_code"),
    ("mergePullRequest", "merge"),
    ("enablePullRequestAutoMerge", "merge"),
    ("deleteIssue", "delete_or_overwrite"),
    ("deleteIssueComment", "delete_or_overwrite"),
    ("deleteDiscussionComment", "delete_or_overwrite"),
];

const TOOLS: &[&str] = &[
    "comment",
    "change_issues",
    "change_pull_requests",
    "review",
    "change_code",
    "merge",
    "delete_or_overwrite",
];

/// `addLabelsToLabelable` as `gql_add_labels_to_labelable`.
fn route_of(field: &str) -> String {
    let mut out = String::from("gql_");
    for (i, c) in field.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn mutation(field: &str) -> String {
    json!({"query": format!("mutation($i:I!){{{field}(input:$i){{clientMutationId}}}}"),
           "variables": {"i": {"id": "N1"}}})
    .to_string()
}

/// The shipped package; `tools` names the tools the connection is granted (`None`: all of it).
async fn shipped(tools: Option<&'static [&'static str]>) -> Env {
    let path = format!(
        "{}/../../plugins/builtin/github/plugin.yaml",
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
    let snap: Value = serde_json::from_slice(&compiled.json).unwrap();
    let inst = Uuid::now_v7();
    let (env, ..) = start(snap, &[("gh", r#"{"access_token":"GHTOKEN"}"#)], move |w| {
        let mut c = conn(w, "github-ghes", "gh", None);
        c.instance_id = Some(inst);
        let mut r = Rows::default();
        r.ws.rules.push(allow_conn(&c, tools.map(|t| t.to_vec())));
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

async fn decisions(env: &Env) -> Vec<(String, Option<String>, Option<String>)> {
    env.log.flush().await;
    env.rows
        .lock()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.decision.to_string(),
                r.tool_id.clone(),
                r.route_id.clone(),
            )
        })
        .collect()
}

/// A grant of one tool lets through the mutations of that tool and no other: a mutation lands
/// in the tool of what it does, so granting Comment never lets a merge through, and the other
/// way round.
#[tokio::test]
async fn a_granted_tool_takes_the_mutations_of_what_it_does_and_no_other() {
    for tool in TOOLS {
        let granted: &'static [&'static str] = Box::leak(vec![*tool].into_boxed_slice());
        let env = shipped(Some(granted)).await;
        for (field, of) in FIELDS {
            let r =
                send_host_with(&env, "POST", "localhost", GRAPHQL, JSON, &mutation(field)).await;
            if of == tool {
                assert_ne!(r.status, 403, "{tool} {field}: {}", r.body);
            } else {
                assert_eq!(r.status, 403, "{tool} {field}: {}", r.body);
                assert_eq!(r.code(), "blocked_by_policy", "{tool} {field}: {}", r.body);
            }
        }
        let d = decisions(&env).await;
        for (field, of) in FIELDS.iter().filter(|(_, of)| of == tool) {
            let route = route_of(field);
            assert!(
                d.iter()
                    .any(|(_, t, r)| t.as_deref() == Some(of) && r.as_deref() == Some(&route)),
                "{field}: {d:?}"
            );
        }
    }
}

/// Whatever is not exactly one mapped field is Other changes, which is not part of a grant that
/// names tools and always asks under a whole one: with no approval store the request is never
/// sent. A merge hidden beside a comment is no comment.
#[tokio::test]
async fn a_document_that_is_not_one_mapped_field_is_never_sent_without_an_approval() {
    let two = json!({"query": "mutation($a:A!,$b:B!){addComment(input:$a){clientMutationId} mergePullRequest(input:$b){clientMutationId}}",
        "variables": {}})
    .to_string();
    let hidden = json!({"query": "mutation{__typename addComment(input:{subjectId:\"P\",body:\"x\"}){clientMutationId}}"})
        .to_string();
    let project = mutation("createProjectV2");
    let batch = format!("[{}]", mutation("addComment"));
    let unreadable = r#"{"query":"mutation { addComment(input: {"}"#.to_owned();
    // Every tool but Other changes granted: nothing here is let through.
    let env = shipped(Some(Box::leak(TOOLS.to_vec().into_boxed_slice()))).await;
    for (what, body) in [
        ("two fields", &two),
        ("__typename", &hidden),
        ("unmapped field", &project),
        ("batch", &batch),
        ("unreadable", &unreadable),
    ] {
        let r = send_host_with(&env, "POST", "localhost", GRAPHQL, JSON, body).await;
        assert_eq!(r.status, 403, "{what}: {}", r.body);
        assert_eq!(r.code(), "blocked_by_policy", "{what}: {}", r.body);
    }
    // The whole connection: Other changes always asks; no store here, so nothing is sent.
    let env = shipped(None).await;
    for (what, body) in [
        ("two fields", &two),
        ("__typename", &hidden),
        ("unmapped field", &project),
        ("batch", &batch),
        ("unreadable", &unreadable),
    ] {
        let r = send_host_with(&env, "POST", "localhost", GRAPHQL, JSON, body).await;
        assert_eq!(r.code(), "approval_store_unavailable", "{what}: {}", r.body);
    }
    let d = decisions(&env).await;
    assert!(
        d.iter()
            .all(|(_, tool, route)| tool.as_deref() == Some("other_changes")
                && route.as_deref() == Some("other_changes_graphql")),
        "{d:?}"
    );
}

/// Another case of a named route is refused, never offered through Other changes; a refused
/// path is refused in every spelling, under the whole connection.
#[tokio::test]
async fn another_case_of_a_named_route_and_of_a_refused_path_is_refused() {
    let env = shipped(None).await;
    for (method, path) in [
        ("PUT", "/api/v3/repos/o/r/PULLS/1/MERGE"),
        ("PUT", "/api/v3/repos/o/r/Pulls/1/merge"),
        ("GET", "/api/v3/repos/o/r/Pulls/1/Reviews"),
    ] {
        let r = send_host_with(&env, method, "localhost", path, JSON, "{}").await;
        assert_eq!(r.status, 403, "{method} {path}: {}", r.body);
        assert_eq!(reason(&r), "app_untooled_blocked", "{method} {path}");
    }
    for (method, path) in [
        ("GET", "/api/v3/repos/o/r/HOOKS"),
        ("POST", "/api/v3/repos/o/r/HoOkS/1/tests"),
        ("GET", "/api/v3/repos/o/r/hooks/"),
        ("DELETE", "/api/v3/ORGS/acme/Members/octo"),
    ] {
        let r = send_host_with(&env, method, "localhost", path, JSON, "{}").await;
        assert_eq!(r.status, 403, "{method} {path}: {}", r.body);
        assert_eq!(reason(&r), "app_path_refused", "{method} {path}");
    }
}
