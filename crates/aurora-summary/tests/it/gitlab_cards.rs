//! The built-in GitLab write cards, rendered from the package's own manifest: every value a
//! write sends is on the card, whole, or nobody is asked.
#![allow(clippy::panic)]
use aurora_registry::manifest::Manifest;
use aurora_summary::ApprovalSummary;
use aurora_summary::template::{Input, Unshown, summarize, unshown};
use serde_json::{Value, json};

fn manifest() -> Manifest {
    let path = format!(
        "{}/../../plugins/builtin/gitlab/plugin.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    Manifest::parse(&std::fs::read_to_string(path).unwrap(), "9.9.9").unwrap()
}

fn card(tool: &str, body: &Value) -> (ApprovalSummary, Option<Unshown>) {
    let m = manifest();
    let approval = m.apps[0].approvals.get(tool).unwrap();
    let body = serde_json::to_vec(body).unwrap();
    let header = |n: &str| {
        n.eq_ignore_ascii_case("content-type")
            .then(|| "application/json".to_owned())
    };
    let inp = Input {
        host: "gitlab.com",
        base_path: None,
        path: "/api/v4/projects/42/pipeline",
        query: None,
        header: &header,
        body_prefix: &body,
        truncated: false,
        declared_hosts: &[],
        web_hosts: &[],
        injected_headers: &[],
        raw_path: "/api/v4/projects/42/pipeline",
        lookups: aurora_summary::template::no_lookups(),
        hints: aurora_summary::template::no_hints(),
    };
    (summarize(approval, &inp), unshown(approval, &inp))
}

fn value(s: &ApprovalSummary, label: &str) -> String {
    s.fields
        .iter()
        .find(|f| f.label == label)
        .unwrap_or_else(|| panic!("no `{label}` row: {s:?}"))
        .value
        .clone()
}

fn pipeline(variables: Value) -> (ApprovalSummary, Option<Unshown>) {
    card(
        "create_pipeline",
        &json!({ "ref": "main", "variables": variables }),
    )
}

/// A variable's value is never cut: the end of it is where something could hide.
#[test]
fn a_long_variable_value_is_whole_or_refused_never_cut() {
    let long = format!("{}TAIL", "k".repeat(5_000));
    let (s, why) = pipeline(json!([
        { "key": "TOKEN", "value": long },
        { "key": "AFTER", "value": "x" },
    ]));
    assert_eq!(why, None);
    assert_eq!(
        value(&s, "Variables"),
        format!("\"TOKEN\" = \"{long}\"\n\"AFTER\" = \"x\"")
    );
    // Past the room a card has, nobody is asked.
    let (s, why) = pipeline(json!([{ "key": "A", "value": "k".repeat(17 * 1024) }]));
    assert_eq!(why, Some(Unshown::TooLong("Variables".into())));
    assert_eq!(value(&s, "Variables"), "not verified: too large");
}

/// `/tag` is a quick action of a commit comment.
#[test]
fn a_quick_action_after_a_long_start_is_on_a_commit_comments_card() {
    let note = format!("{}\n/tag v9", "x".repeat(200));
    let (s, why) = card("create_commit_comment", &json!({ "note": note }));
    assert_eq!(why, None);
    assert_eq!(value(&s, "Comment"), note);
    let (_, why) = card(
        "create_commit_comment",
        &json!({ "note": "x\n".repeat(201) }),
    );
    assert_eq!(why, Some(Unshown::TooLong("Comment".into())));
}

/// GitLab runs a quick action on a line of its own in a comment, a reply included: what
/// follows a long harmless start is on the card too, or nobody is asked.
#[test]
fn a_quick_action_after_a_long_start_is_on_the_card() {
    let body = format!("{}\n/merge", "x".repeat(200));
    for tool in [
        "reply_merge_request_discussion",
        "reply_issue_discussion",
        "create_merge_request_discussion",
        "create_merge_request_note",
        "create_issue_note",
    ] {
        let (s, why) = card(tool, &json!({ "body": body }));
        assert_eq!(why, None, "{tool}");
        assert_eq!(value(&s, "Comment"), body, "{tool}");
        let (_, why) = card(tool, &json!({ "body": "x\n".repeat(201) }));
        assert_eq!(why, Some(Unshown::TooLong("Comment".into())), "{tool}");
    }
}

/// A value cannot draw a second variable, close its quotes or hide a character.
#[test]
fn a_variable_cannot_pass_for_another() {
    let (s, why) = pipeline(json!([
        { "key": "A", "value": "1\"\n\"DEPLOY\" = \"no\u{202e}" },
    ]));
    assert_eq!(why, None);
    assert_eq!(
        value(&s, "Variables"),
        "\"A\" = \"1\\\"\\n\\\"DEPLOY\\\" = \\\"no\\u{202E}\""
    );
    assert_eq!(s.fields[0].label, "Warning", "{s:?}");
}

#[test]
fn variables_that_do_not_fit_or_cannot_be_read_are_not_asked_about() {
    let many: Vec<Value> = (0..201)
        .map(|i| json!({ "key": format!("K{i}"), "value": "v" }))
        .collect();
    assert_eq!(
        pipeline(Value::Array(many)).1,
        Some(Unshown::TooLong("Variables".into()))
    );
    for bad in [
        json!([{ "key": "A", "value": 1 }]),
        json!([{ "key": "A" }]),
        json!([{ "value": "x" }]),
        json!([{ "key": "A", "value": "1", "raw": true }]),
        json!([{ "key": "A", "value": "1", "variable_type": "other" }]),
        json!([{ "key": "A", "value": "1" }, "B"]),
        json!({ "A": "1" }),
        json!("A=1"),
    ] {
        assert_eq!(
            pipeline(bad.clone()).1,
            Some(Unshown::Unread("Variables".into())),
            "{bad}"
        );
    }
    let (s, why) = pipeline(json!([]));
    assert_eq!(why, None);
    assert_eq!(value(&s, "Variables"), "(empty list)");
}

#[test]
fn a_text_too_long_for_a_card_is_not_asked_about() {
    for (tool, member, label) in [
        ("create_issue", "description", "Description"),
        ("update_issue", "description", "Description"),
        ("create_merge_request", "description", "Description"),
        ("update_merge_request", "description", "Description"),
        ("create_issue_note", "body", "Comment"),
        ("create_merge_request_note", "body", "Comment"),
        (
            "merge_merge_request",
            "squash_commit_message",
            "Squash commit message",
        ),
        ("create_merge_request", "labels", "Labels"),
    ] {
        for text in ["x\n".repeat(201), "x".repeat(17 * 1024)] {
            let (_, why) = card(tool, &json!({ member: text }));
            assert_eq!(why, Some(Unshown::TooLong(label.into())), "{tool} {member}");
        }
    }
}

/// A list shows every item or nobody is asked: an item that is no id never just drops out.
#[test]
fn a_list_shows_every_item() {
    let many: Vec<u64> = (1_000_000..1_000_100).collect();
    let (s, why) = card("update_merge_request", &json!({ "reviewer_ids": many }));
    assert_eq!(why, None);
    let shown = value(&s, "Reviewer ids");
    assert!(shown.ends_with(", 1000099"), "{shown}");
    for bad in [
        json!([5, { "id": 6 }]),
        json!([5, [6]]),
        json!([null]),
        json!("5,6"),
    ] {
        let (_, why) = card("update_merge_request", &json!({ "assignee_ids": bad }));
        assert_eq!(why, Some(Unshown::Unread("Assignee ids".into())), "{bad}");
    }
}

/// A one-line value the card's text cleaning would change is shown as it is sent.
#[test]
fn a_value_the_card_would_clean_is_shown_as_sent() {
    let (s, why) = card(
        "create_merge_request",
        &json!({ "title": "Fix  login", "target_branch": "ma\u{200b}in" }),
    );
    assert_eq!(why, None);
    assert_eq!(value(&s, "Title"), "Fix  login");
    assert_eq!(value(&s, "Into"), "ma\\u{200B}in");
    assert_eq!(s.fields[0].label, "Warning", "{s:?}");
}
