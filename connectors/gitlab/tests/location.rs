//! docs/26 §Receiving and §History (FIX-322, C-1235): every tag says where it was made, a
//! comment on a line of code which file, line and side, and the history leads with the item's
//! number and title and tells replies and line discussions apart. The `position` shapes are
//! those recorded from CE 19.5.9.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

mod support;

use aurora_conformance_connector::gitlab_platform::mr_head;
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use support::*;

const PATH: &str = "src/[id]/a file.txt";
const EMPTY_MR: u64 = 603;

fn position(extra: Value) -> Value {
    let mut v = json!({"base_sha": "a".repeat(40), "start_sha": "b".repeat(40),
        "head_sha": mr_head(MR), "old_path": PATH, "new_path": PATH, "position_type": "text",
        "old_line": null, "new_line": null, "line_range": null});
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

fn location(e: &InboundEvent) -> Location {
    message(e).location.expect("a location")
}

fn ids(l: &Location) -> Vec<(String, String)> {
    l.ids
        .iter()
        .map(|i| (i.name.clone(), i.value.clone()))
        .collect()
}

fn pair(name: &str, value: impl ToString) -> (String, String) {
    (name.to_owned(), value.to_string())
}

/// The owner's case: a mention in a comment on a merge request with an empty description.
#[tokio::test]
async fn a_mention_on_a_merge_request_says_which_one_and_where() {
    let t = start(Options::default(), |_| {}).await;
    let (note, discussion) = {
        let mut st = t.gl.state();
        st.add_item(
            "MergeRequest",
            PROJECT,
            EMPTY_MR,
            12,
            "Bump kernel",
            "",
            ANN,
        );
        st.comment(EMPTY_MR, ANN, "@nm review this, please")
    };
    t.settle().await;
    let l = location(&t.events()[0]);
    let item = l.item.clone().unwrap();
    assert_eq!(item.kind, Some(ItemKind::MergeRequest));
    assert_eq!(item.label.as_deref(), Some("!12"));
    assert_eq!(item.title.as_deref(), Some("Bump kernel"));
    let page = "https://tracker.test/acme/widgets/-/merge_requests/12";
    assert_eq!(item.url.as_deref(), Some(page));
    assert_eq!(l.url.as_deref(), Some(&*format!("{page}#note_{note}")));
    assert_eq!(item.state.as_deref(), Some("opened"));
    assert_eq!(item.draft, Some(false));
    assert_eq!(item.source_branch.as_deref(), Some("feature"));
    assert_eq!(item.target_branch.as_deref(), Some("main"));
    assert_eq!(item.head_sha.as_deref(), Some(&*mr_head(EMPTY_MR)));
    let container = l.container.clone().unwrap();
    assert_eq!(container.key.as_deref(), Some("acme/widgets"));
    assert_eq!(container.name.as_deref(), Some("widgets"));
    assert_eq!(
        ids(&l),
        [
            pair("project", PROJECT),
            pair("iid", 12),
            pair("discussion_id", &discussion),
            pair("note_id", note),
        ]
    );
    assert_eq!((l.reply, l.audience, l.code), (Some(false), None, None));
    assert_eq!(l.discussion_ref.as_deref(), Some(discussion.as_str()));

    // The history leads with the number and title although there is no description.
    let read = json!({"space_ref": PROJECT.to_string(),
        "thread_ref": format!("MergeRequest:{EMPTY_MR}"), "limit": 20});
    let h: HistoryResult = serde_json::from_value(data(&t.op("history.read", read).await)).unwrap();
    assert_eq!(h.messages[0].text, "Merge request !12: Bump kernel");
    // A lone comment is told apart from nothing.
    assert_eq!(h.messages[1].discussion_ref, None);
    t.finish().await;
}

/// Each side of the diff, a range, a whole file, an older diff, and a reply that carries no
/// position of its own.
#[tokio::test]
async fn a_comment_on_a_line_says_the_file_the_line_and_the_side() {
    let t = start(Options::default(), |_| {}).await;
    let at =
        |extra: Value, body: &str| t.gl.state().comment_on_line(MR, ANN, body, position(extra));
    at(json!({"new_line": 5}), "@nm added");
    at(json!({"old_line": 5}), "@nm removed");
    at(json!({"old_line": 7, "new_line": 8}), "@nm unchanged");
    let (_, range) = at(
        json!({"new_line": 23, "line_range": {
            "start": {"line_code": "6d42_21_21", "type": "new"},
            "end": {"line_code": "6d42_21_23", "type": "new"}}}),
        "@nm range",
    );
    at(
        json!({"new_line": 2, "head_sha": "c".repeat(40)}),
        "@nm older",
    );
    t.settle().await;
    // A reply whose own note carries no position still says its discussion's.
    {
        let mut st = t.gl.state();
        let note = st.reply(&range, BOB, "@nm and this reply");
        st.note_mut(note).unwrap().position = None;
    }
    t.settle().await;
    let events = t.events();
    let code = |words: &str| {
        let m = events
            .iter()
            .map(message)
            .find(|m| m.text.ends_with(words))
            .unwrap_or_else(|| panic!("{words}"));
        m.location.unwrap()
    };
    let line = |old, new| Some(LinePoint { old, new });
    let added = code("added").code.unwrap();
    assert_eq!(added.line, line(None, Some(5)));
    assert_eq!(added.new_path.as_deref(), Some(PATH));
    assert_eq!(added.content, Some(PositionKind::Text));
    assert_eq!(added.head_sha.as_deref(), Some(&*mr_head(MR)));
    assert_eq!(added.base_sha, Some("a".repeat(40)));
    assert_eq!(added.start_sha, Some("b".repeat(40)));
    assert_eq!(added.outdated, Some(false));
    assert_eq!(code("removed").code.unwrap().line, line(Some(5), None));
    assert_eq!(code("unchanged").code.unwrap().line, line(Some(7), Some(8)));
    let l = code("range").code.unwrap();
    assert_eq!(l.first_line, line(None, Some(21)));
    assert_eq!(l.line, line(None, Some(23)));
    assert_eq!(code("older").code.unwrap().outdated, Some(true));
    let reply = code("and this reply");
    assert_eq!(reply.reply, Some(true));
    assert_eq!(reply.discussion_ref.as_deref(), Some(range.as_str()));
    assert_eq!(reply.code.unwrap().line, line(None, Some(23)));

    // The history says which lines belong to a line discussion, and what answers what.
    let read = json!({"space_ref": PROJECT.to_string(),
        "thread_ref": format!("MergeRequest:{MR}"), "limit": 20});
    let h: HistoryResult = serde_json::from_value(data(&t.op("history.read", read).await)).unwrap();
    assert_eq!(h.messages[0].text, "Merge request !1: Add a\n\nan mr");
    let of = |words: &str| {
        h.messages
            .iter()
            .find(|m| m.text.ends_with(words))
            .unwrap_or_else(|| panic!("{words}"))
    };
    assert_eq!(of("added").code.as_ref().unwrap().line, line(None, Some(5)));
    assert_eq!(of("added").reply, Some(false));
    assert_eq!(of("range").discussion_ref.as_deref(), Some(range.as_str()));
    assert_eq!(of("range").reply, Some(false));
    let answer = of("and this reply");
    assert_eq!(answer.reply, Some(true));
    assert_eq!(answer.discussion_ref.as_deref(), Some(range.as_str()));
    assert_eq!(
        answer.code.as_ref().unwrap().new_path.as_deref(),
        Some(PATH)
    );
    t.finish().await;
}

/// A commit's diff comments: one with a position, and one made through the commit comments
/// route, whose line only that route tells.
#[tokio::test]
async fn a_comment_on_a_line_of_a_commit_says_where() {
    let t = start(Options::default(), |_| {}).await;
    let sha = format!("{:040x}", 900);
    {
        let mut st = t.gl.state();
        st.add_item(
            "Commit",
            PROJECT,
            900,
            0,
            "Initial commit",
            "Initial commit",
            ANN,
        );
        st.comment_on_line(
            900,
            ANN,
            "@nm with a position",
            json!({"new_path": PATH, "old_path": PATH, "position_type": "text",
                   "new_line": 21, "head_sha": sha}),
        );
    }
    t.settle().await;
    {
        let mut st = t.gl.state();
        let (note, _) = st.comment(900, ANN, "nothing yet");
        let n = st.note_mut(note).unwrap();
        n.body = "@nm the old way".into();
        n.legacy_line = Some((PATH.into(), 5, "old".into()));
        st.push_todo(NM, "mentioned", ANN, 900, Some(note));
    }
    t.settle().await;
    let events = t.events();
    assert_eq!(events.len(), 2, "{events:?}");
    let first = location(&events[0]);
    assert_eq!(
        first.code.clone().unwrap().line,
        Some(LinePoint {
            old: None,
            new: Some(21)
        })
    );
    assert!(ids(&first).contains(&pair("sha", &sha)));
    assert_eq!(first.item.unwrap().label.as_deref(), Some(&sha[..8]));
    let legacy = location(&events[1]).code.unwrap();
    assert_eq!(
        legacy.line,
        Some(LinePoint {
            old: Some(5),
            new: None
        })
    );
    assert_eq!(legacy.new_path.as_deref(), Some(PATH));
    assert_eq!(legacy.head_sha.as_deref(), Some(sha.as_str()));
    t.finish().await;
}

/// An internal note on a line belongs to the internal conversation, with its place; the public
/// history has neither.
#[tokio::test]
async fn an_internal_line_comment_stays_internal() {
    let t = start(Options::default(), |_| {}).await;
    let hidden = "src/hidden-canary.rs";
    {
        let mut st = t.gl.state();
        let (note, _) = st.comment_on_line(
            MR,
            ANN,
            "@nm quietly",
            position(json!({"new_line": 3, "old_path": hidden, "new_path": hidden})),
        );
        st.note_mut(note).unwrap().internal = true;
    }
    t.settle().await;
    let m = message(&t.events()[0]);
    assert_eq!(
        m.thread_ref.as_deref(),
        Some(&*format!("MergeRequest:{MR}#internal"))
    );
    let l = m.location.unwrap();
    assert_eq!(l.audience.as_deref(), Some("internal note"));
    assert_eq!(l.code.unwrap().new_path.as_deref(), Some(hidden));
    for extra in [json!({}), json!({"before": m.message_ref})] {
        let mut read = json!({"space_ref": PROJECT.to_string(),
            "thread_ref": format!("MergeRequest:{MR}"), "limit": 20});
        for (k, v) in extra.as_object().unwrap() {
            read[k] = v.clone();
        }
        let history = data(&t.op("history.read", read).await).to_string();
        assert!(!history.contains("canary"), "{history}");
    }
    t.finish().await;
}

/// A description mention and an assignment name the item, with no comment.
#[tokio::test]
async fn a_tag_with_no_comment_names_the_item() {
    let t = start(Options::default(), |_| {}).await;
    {
        let mut st = t.gl.state();
        st.add_item("Issue", PROJECT, 503, 3, "Described", "For @nm to do", ANN);
        st.push_todo(NM, "assigned", ANN, ISSUE, None);
    }
    t.settle().await;
    let events = t.events();
    let described = location(
        events
            .iter()
            .find(|e| e.kind == EventKind::MessagePosted)
            .unwrap(),
    );
    assert_eq!(described.item.unwrap().label.as_deref(), Some("#3"));
    assert_eq!(described.discussion_ref, None);
    assert_eq!(
        described.url.as_deref(),
        Some("https://tracker.test/acme/widgets/-/work_items/3")
    );
    let assigned = addressed(
        events
            .iter()
            .find(|e| e.kind == EventKind::ItemAddressed)
            .unwrap(),
    );
    let l = assigned.location.unwrap();
    assert_eq!(ids(&l), [pair("project", PROJECT), pair("iid", 1)]);
    assert_eq!(l.item.unwrap().label.as_deref(), Some("#1"));
    t.finish().await;
}
