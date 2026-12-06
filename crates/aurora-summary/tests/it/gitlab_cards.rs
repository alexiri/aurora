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
    card_of("POST", tool, body)
}

fn card_of(method: &str, tool: &str, body: &Value) -> (ApprovalSummary, Option<Unshown>) {
    card_at(method, tool, "/api/v4/projects/42/pipeline", body)
}

fn card_at(
    method: &str,
    tool: &str,
    path: &str,
    body: &Value,
) -> (ApprovalSummary, Option<Unshown>) {
    card_logged_as(method, tool, path, path, body)
}

/// A card whose logged (redacted) path is `path` and whose path as received is `raw_path`.
fn card_logged_as(
    method: &str,
    tool: &str,
    path: &str,
    raw_path: &str,
    body: &Value,
) -> (ApprovalSummary, Option<Unshown>) {
    let m = manifest();
    let approval = m.apps[0].approvals.get(tool).unwrap();
    let body = serde_json::to_vec(body).unwrap();
    let header = |n: &str| {
        n.eq_ignore_ascii_case("content-type")
            .then(|| "application/json".to_owned())
    };
    let inp = Input {
        method,
        host: "gitlab.com",
        base_path: None,
        path,
        query: None,
        header: &header,
        body_prefix: &body,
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
        (
            "approve_merge_request",
            "sha",
            "Only if the branch is at (sha)",
        ),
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

/// (FIX-352) An approval's card names the merge request and shows the head commit it is for.
#[test]
fn an_approval_shows_the_merge_request_and_the_commit_it_is_for() {
    let path = "/api/v4/projects/42/merge_requests/3/approve";
    let (s, why) = card_at(
        "POST",
        "approve_merge_request",
        path,
        &json!({ "sha": "3f2a9c1d" }),
    );
    assert_eq!(why, None);
    assert_eq!(s.title, "approve a merge request");
    assert_eq!(value(&s, "Project"), "42");
    assert_eq!(value(&s, "Merge request"), "3");
    assert_eq!(value(&s, "Only if the branch is at (sha)"), "3f2a9c1d");
}

/// (FIX-353) Withdrawing an approval names the merge request and has nothing else to show.
#[test]
fn withdrawing_an_approval_shows_the_merge_request() {
    let path = "/api/v4/projects/42/merge_requests/3/unapprove";
    let (s, why) = card_at("POST", "unapprove_merge_request", path, &json!({}));
    assert_eq!(why, None);
    assert_eq!(s.title, "withdraw an approval of a merge request");
    assert_eq!(value(&s, "Project"), "42");
    assert_eq!(value(&s, "Merge request"), "3");
    assert_eq!(s.fields.len(), 2);
}

fn b64(s: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(s)
}

fn commit(actions: Value) -> (ApprovalSummary, Option<Unshown>) {
    card(
        "create_commit",
        &json!({ "branch": "feature-x", "commit_message": "Change files", "actions": actions }),
    )
}

/// No row of a card carries any of these.
fn assert_nowhere(s: &ApprovalSummary, secret: &str) {
    let all = serde_json::to_string(s).unwrap();
    assert!(!all.contains(secret), "{all}");
}

/// A commit's card names every file and what happens to it, with the size of the new content
/// and never the content.
#[test]
fn a_commit_lists_each_file_with_its_size_and_no_content() {
    let (s, why) = commit(json!([
        { "action": "create", "file_path": "src/new.rs", "content": "SECRET-A\nSECRET-B\n" },
        { "action": "update", "file_path": "logo.png", "encoding": "base64",
          "content": b64(b"SECRET-C") },
        { "action": "move", "file_path": "docs/new.md", "previous_path": "docs/old.md" },
        { "action": "delete", "file_path": "old.txt" },
        { "action": "chmod", "file_path": "run.sh", "execute_filemode": true },
        { "action": "update", "file_path": "a b", "content": "", "last_commit_id": "abc123",
          "execute_filemode": false },
    ]));
    assert_eq!(why, None, "{s:?}");
    assert_eq!(
        value(&s, "Files"),
        "create \"src/new.rs\": 2 lines, 18 bytes\n\
         update \"logo.png\": 1 line, 8 bytes, sent as base64\n\
         move \"docs/new.md\" from \"docs/old.md\": content unchanged\n\
         delete \"old.txt\"\n\
         chmod \"run.sh\": executable bit on\n\
         update \"a b\": 0 lines, 0 bytes, executable bit off, only if its last commit is \"abc123\""
    );
    assert_nowhere(&s, "SECRET");
    assert_nowhere(&s, &b64(b"SECRET-C"));
}

/// GitLab writes an empty file for a create that sends no content, and for a create or an
/// update that sends `null`: the card says so, and never that the file stays as it is.
#[test]
fn a_create_without_content_or_with_null_empties_the_file() {
    let (s, why) = commit(json!([
        { "action": "create", "file_path": "a" },
        { "action": "create", "file_path": "b", "content": null },
        { "action": "update", "file_path": "c", "content": null },
        { "action": "move", "file_path": "e", "previous_path": "d", "content": null },
    ]));
    assert_eq!(why, None, "{s:?}");
    assert_eq!(
        value(&s, "Files"),
        "create \"a\": empty file (no content sent)\n\
         create \"b\": empty file (no content sent)\n\
         update \"c\": empty file (no content sent)\n\
         move \"e\" from \"d\": content unchanged"
    );
}

/// GitLab refuses an update that names no content, so nobody is asked to approve one.
#[test]
fn an_update_without_a_content_member_is_not_asked_about() {
    for update in [
        json!({ "action": "update", "file_path": "b" }),
        json!({ "action": "update", "file_path": "b", "last_commit_id": "abc" }),
    ] {
        let (s, why) = commit(json!([{ "action": "create", "file_path": "a" }, update]));
        assert_eq!(why, Some(Unshown::Unread("Files".into())), "{s:?}");
        assert_nowhere(&s, "empty file");
    }
}

/// The redaction of logged paths takes a long name with a digit for a secret. A file's name
/// is none: the card names the file that changes.
#[test]
fn a_file_write_names_the_file_even_when_its_logged_path_is_redacted() {
    for (name, sent) in [
        (
            "deploy-production-2026-v2.config.yml",
            "deploy-production-2026-v2.config.yml",
        ),
        (
            "release notes 2026-12-05 final.md",
            "release%20notes%202026-12-05%20final.md",
        ),
    ] {
        let logged = "/api/v4/projects/42/repository/files/[redacted]";
        let received = format!("/api/v4/projects/42/repository/files/{sent}");
        let (s, why) = card_logged_as(
            "PUT",
            "write_repository_file",
            logged,
            &received,
            &json!({ "branch": "b", "commit_message": "m", "content": "x" }),
        );
        assert_eq!(why, None, "{s:?}");
        assert_eq!(value(&s, "File"), name);
    }
}

/// A file's name is on its card to the end: a long one is not cut.
#[test]
fn a_long_file_name_is_whole_on_a_file_write() {
    let name = format!("{}.sh", "a".repeat(400));
    let path = format!("/api/v4/projects/42/repository/files/{name}");
    let (s, why) = card_at(
        "PUT",
        "write_repository_file",
        &path,
        &json!({ "branch": "b", "commit_message": "m", "content": "x" }),
    );
    assert_eq!(why, None, "{s:?}");
    assert_eq!(value(&s, "File"), name);
}

/// A name decoded from the address can hold what nobody would see, or what would pass for
/// another line or turn the text around: the card writes it out.
#[test]
fn a_file_name_with_unseen_characters_is_written_out() {
    for (sent, shown) in [
        ("a%0Ab.sh", "a\\u{A}b.sh"),
        ("a%0Db%09c", "a\\u{D}b\\u{9}c"),
        ("gpj%E2%80%AE.exe", "gpj\\u{202E}.exe"),
        ("x%1B%5B2Ky", "x\\u{1B}[2Ky"),
        ("a%C2%A0b%E2%80%8B", "a\\u{A0}b\\u{200B}"),
        ("caf%C3%A9%20menu.md", "caf\u{e9} menu.md"),
    ] {
        let path = format!("/api/v4/projects/42/repository/files/{sent}");
        let (s, why) = card_at(
            "PUT",
            "write_repository_file",
            &path,
            &json!({ "branch": "b", "commit_message": "m", "content": "x" }),
        );
        assert_eq!(why, None, "{sent}: {s:?}");
        assert_eq!(value(&s, "File"), shown, "{sent}");
    }
}

/// What changes what a commit is: the branch it starts from, a forced update and the author.
#[test]
fn a_commit_says_where_it_starts_whether_it_overwrites_and_who_it_names() {
    let (s, why) = card(
        "create_commit",
        &json!({ "branch": "feature-x", "commit_message": "m", "start_branch": "main",
                 "start_sha": "deadbeef", "force": true, "author_name": "Alex",
                 "author_email": "alex@example.org",
                 "actions": [{ "action": "delete", "file_path": "a" }] }),
    );
    assert_eq!(why, None, "{s:?}");
    for (label, want) in [
        ("Branch", "feature-x"),
        ("Starts from branch", "main"),
        ("Starts from commit", "deadbeef"),
        ("Overwrites the branch's history", "true"),
        ("Author name", "Alex"),
        ("Author e-mail", "alex@example.org"),
        ("Message", "m"),
    ] {
        assert_eq!(value(&s, label), want, "{label}");
    }
}

#[test]
fn a_commit_with_more_files_than_a_card_lists_is_not_asked_about() {
    let max = aurora_core::limits::CARD_COMMIT_ACTIONS_MAX as usize;
    let files = |n: usize| {
        Value::Array(
            (0..n)
                .map(|i| json!({ "action": "delete", "file_path": format!("f{i}") }))
                .collect(),
        )
    };
    let (s, why) = commit(files(max));
    assert_eq!(why, None, "{s:?}");
    assert!(value(&s, "Files").ends_with(&format!("delete \"f{}\"", max - 1)));
    let (s, why) = commit(files(max + 1));
    assert_eq!(why, Some(Unshown::TooLong("Files".into())));
    assert_eq!(value(&s, "Files"), "not verified: too large");
}

/// An action the card cannot describe in full is not asked about.
#[test]
fn a_commit_action_the_card_cannot_read_is_not_asked_about() {
    for bad in [
        json!([{ "action": "create", "file_path": "a", "content": "x", "sneaky": 1 }]),
        json!([{ "action": "other", "file_path": "a" }]),
        json!([{ "file_path": "a" }]),
        json!([{ "action": "create" }]),
        json!([{ "action": "create", "file_path": 1 }]),
        json!([{ "action": "create", "file_path": "a", "content": 1 }]),
        json!([{ "action": "create", "file_path": "a", "encoding": "hex", "content": "00" }]),
        json!([{ "action": "create", "file_path": "a", "encoding": "base64", "content": "!!" }]),
        json!([{ "action": "chmod", "file_path": "a", "execute_filemode": "true" }]),
        json!([{ "action": "move", "file_path": "a", "previous_path": ["b"] }]),
        json!([{ "action": "delete", "file_path": "a", "last_commit_id": 5 }]),
        json!([{ "action": "delete", "file_path": "a" }, "b"]),
        json!({ "action": "delete" }),
    ] {
        assert_eq!(
            commit(bad.clone()).1,
            Some(Unshown::Unread("Files".into())),
            "{bad}"
        );
    }
    let (s, why) = commit(json!([]));
    assert_eq!(why, None);
    assert_eq!(value(&s, "Files"), "(empty list)");
}

/// A path cannot draw a second action.
#[test]
fn a_path_cannot_pass_for_another_action() {
    let (s, why) = commit(json!([
        { "action": "delete", "file_path": "a\"\ncreate \"b" },
    ]));
    assert_eq!(why, None);
    assert_eq!(value(&s, "Files"), "delete \"a\\\"\\ncreate \\\"b\"");
}

fn file_write(method: &str, body: &Value) -> (ApprovalSummary, Option<Unshown>) {
    card_of(method, "write_repository_file", body)
}

/// A file write's card says what happens to the file, how big the new content is and who is
/// named, and never shows the content.
#[test]
fn a_file_write_shows_its_fields_and_no_content() {
    let (s, why) = file_write(
        "PUT",
        &json!({ "branch": "feature-x", "commit_message": "Update", "content": b64(b"SECRET\n"),
                 "encoding": "base64", "start_branch": "main", "last_commit_id": "abc",
                 "author_name": "Alex", "author_email": "alex@example.org",
                 "execute_filemode": true }),
    );
    assert_eq!(why, None, "{s:?}");
    for (label, want) in [
        ("Request", "changes the file"),
        ("Branch", "feature-x"),
        ("Starts from branch", "main"),
        ("New content", "1 line, 7 bytes, sent as base64"),
        ("Encoding", "base64"),
        ("Executable", "true"),
        ("Only if the file's last commit is", "abc"),
        ("Author name", "Alex"),
        ("Author e-mail", "alex@example.org"),
        ("Message", "Update"),
    ] {
        assert_eq!(value(&s, label), want, "{label}");
    }
    assert_nowhere(&s, "SECRET");
    assert_nowhere(&s, &b64(b"SECRET\n"));
    for (method, want) in [("POST", "creates the file"), ("DELETE", "deletes the file")] {
        let (s, why) = file_write(method, &json!({ "branch": "b", "commit_message": "m" }));
        assert_eq!(why, None, "{s:?}");
        assert_eq!(value(&s, "Request"), want);
    }
    for bad in [
        json!({ "branch": "b", "commit_message": "m", "content": 5 }),
        json!({ "branch": "b", "commit_message": "m", "content": "x", "encoding": "hex" }),
        json!({ "branch": "b", "commit_message": "m", "content": "!!", "encoding": "base64" }),
    ] {
        assert_eq!(
            file_write("PUT", &bad).1,
            Some(Unshown::Unread("New content".into())),
            "{bad}"
        );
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

/// The card of a Git LFS write, from its method, path and body bytes: in 2.0.0 each request shape
/// is a route of Change code with a card of its own, named by the route.
fn lfs_card(method: &str, path: &str, body: &[u8]) -> (ApprovalSummary, Option<Unshown>) {
    let route = if path.ends_with("/info/lfs/objects/batch") {
        "git_lfs_push_batch"
    } else if path.contains("/gitlab-lfs/objects/") {
        "git_lfs_push_object"
    } else if path.ends_with("/info/lfs/objects/verify") {
        "git_lfs_push_verify"
    } else if path.ends_with("/unlock") {
        "git_lfs_push_unlock"
    } else {
        "git_lfs_push_lock"
    };
    card_of_lfs(route, method, path, body)
}

/// The card of a Git LFS request under `tool`.
fn card_of_lfs(
    tool: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> (ApprovalSummary, Option<Unshown>) {
    let m = manifest();
    let approval = m.apps[0].approvals.get(tool).unwrap();
    let header = |n: &str| {
        n.eq_ignore_ascii_case("content-type")
            .then(|| "application/vnd.git-lfs+json; charset=utf-8".to_owned())
    };
    let inp = Input {
        method,
        host: "gitlab.com",
        base_path: None,
        path,
        query: None,
        header: &header,
        body_prefix: body,
        truncated: false,
        declared_hosts: &[],
        web_hosts: &[],
        injected_headers: &[],
        raw_path: path,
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
fn an_lfs_upload_names_the_repository_and_counts_its_objects() {
    let objects: Vec<Value> = (0..300)
        .map(|i| json!({ "oid": format!("{i:064}"), "size": 1000 }))
        .collect();
    let body = serde_json::to_vec(&json!({ "operation": "upload", "transfers": ["basic"],
        "ref": { "name": "refs/heads/main" }, "objects": objects, "hash_algo": "sha256" }))
    .unwrap();
    let (s, why) = lfs_card(
        "POST",
        "/grp/sub/demo-assets-2024.git/info/lfs/objects/batch",
        &body,
    );
    assert_eq!(why, None, "{s:?}");
    assert_eq!(
        rows(&s),
        [
            ("Repository", "grp/sub/demo-assets-2024.git"),
            ("Request", "uploads Git LFS objects"),
            ("Objects", "300 objects, 300000 bytes in total"),
            ("Ref", "refs/heads/main"),
        ]
    );
    for bad in [
        json!({ "operation": "upload", "objects": [{ "oid": "a" }] }),
        json!({ "operation": "upload", "objects": [{ "oid": "a", "size": -1 }] }),
        json!({ "operation": "upload", "objects": [{ "oid": "a", "size": "5" }] }),
        json!({ "operation": "upload", "objects": [{ "size": 5 }] }),
        json!({ "operation": "upload", "objects": ["a"] }),
        json!({ "operation": "upload", "objects": {} }),
        json!({ "operation": "upload", "objects": [
            { "oid": "a", "size": u64::MAX }, { "oid": "b", "size": 1 }] }),
    ] {
        let body = serde_json::to_vec(&bad).unwrap();
        let (_, why) = lfs_card("POST", "/g/demo.git/info/lfs/objects/batch", &body);
        assert_eq!(why, Some(Unshown::Unread("Objects".into())), "{bad}");
    }
}

#[test]
fn an_lfs_object_upload_and_its_confirmation_name_the_object() {
    let oid = "4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393";
    let path = format!("/g/demo.git/gitlab-lfs/objects/{oid}/1234");
    // The file itself: bytes no card reads.
    let (s, why) = lfs_card("PUT", &path, &[0xff, 0x00, b'{']);
    assert_eq!(why, None, "{s:?}");
    assert_eq!(
        rows(&s),
        [
            ("Repository", "g/demo.git"),
            (
                "Request",
                "uploads one Git LFS object (its content is not shown)"
            ),
            ("Object", oid),
            ("Size in bytes", "1234"),
        ]
    );
    let body = serde_json::to_vec(&json!({ "oid": oid, "size": 1234 })).unwrap();
    let (s, why) = lfs_card("POST", "/g/demo.git/info/lfs/objects/verify", &body);
    assert_eq!(why, None, "{s:?}");
    assert_eq!(
        rows(&s),
        [
            ("Repository", "g/demo.git"),
            ("Request", "confirms an uploaded Git LFS object"),
            ("Object", oid),
            ("Size in bytes", "1234"),
        ]
    );
}

#[test]
fn an_lfs_lock_card_names_the_file_and_the_lock() {
    let long = format!("assets/{}.psd", "n".repeat(500));
    let body =
        serde_json::to_vec(&json!({ "path": long, "ref": { "name": "refs/heads/main" } })).unwrap();
    let (s, why) = lfs_card("POST", "/g/demo.git/info/lfs/locks", &body);
    assert_eq!(why, None, "{s:?}");
    assert_eq!(value(&s, "Request"), "locks a file");
    assert_eq!(value(&s, "File to lock"), long);
    assert_eq!(value(&s, "Ref"), "refs/heads/main");

    let (s, why) = lfs_card(
        "POST",
        "/g/demo.git/info/lfs/locks/17/unlock",
        br#"{"force":false,"ref":{"name":"refs/heads/main"}}"#,
    );
    assert_eq!(why, None, "{s:?}");
    assert_eq!(
        rows(&s),
        [
            ("Repository", "g/demo.git"),
            ("Request", "releases a file lock of this account"),
            ("Lock", "17"),
            ("Ref", "refs/heads/main"),
        ]
    );
}

#[test]
fn a_release_by_force_says_it_breaks_another_persons_lock() {
    let (s, why) = card_of_lfs(
        "git_lfs_force_unlock",
        "POST",
        "/g/sub/demo.git/info/lfs/locks/17/unlock",
        br#"{"force":true,"ref":{"name":"refs/heads/main"}}"#,
    );
    assert_eq!(why, None, "{s:?}");
    assert_eq!(s.title, "release a file lock by force");
    assert_eq!(
        rows(&s),
        [
            ("Repository", "g/sub/demo.git"),
            ("Lock", "17"),
            ("Breaks another person's lock", "true"),
            ("Ref", "refs/heads/main"),
        ]
    );
}
