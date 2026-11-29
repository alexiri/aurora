//! docs/18 §GitLab connector: to-dos and the events they become, mark-done only after the core
//! decided, the doorbell and the request budget.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

mod support;

use std::time::Duration;

use aurora_conformance_connector::gitlab_driver::SECRET;
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use support::*;
use uuid::Uuid;

const THREAD: &str = "Issue:501";

#[tokio::test]
async fn a_mention_in_a_comment_is_read_back_and_arrives_once() {
    let t = start(Options::default(), |_| {}).await;
    let (note, discussion) =
        t.gl.state()
            .comment(ISSUE, ANN, "can you look @NM? cc @bob `@ci` <@here>");
    t.settle().await;
    let events = t.events();
    assert_eq!(events.len(), 1, "{events:?}");
    let todo = t.gl.state().todos[0].id;
    assert_eq!(events[0].event_id, format!("todo:{}:{todo}", t.integration));
    let m = message(&events[0]);
    assert_eq!(m.thread_ref.as_deref(), Some(THREAD));
    assert_eq!(m.message_ref, format!("{THREAD}:note:{note}:{discussion}"));
    assert_eq!(
        (
            m.space.reference.as_str(),
            m.space.label.as_str(),
            m.space.kind
        ),
        ("7001", "acme/widgets", SpaceKind::Private)
    );
    assert_eq!(m.author.reference, ANN.to_string());
    assert_eq!(m.author.handle.as_deref(), Some("@ann"));
    assert_eq!(m.author.kind, AuthorKind::Person);
    assert!(m.bot_mentioned);
    assert_eq!(m.addressed_bot_ref, NM.to_string());
    // Mentions arrive as tokens with the handle GitLab writes; typed tokens are broken.
    assert_eq!(
        m.text,
        "can you look <@bot:101>? cc <@user:103> `@ci` <\u{200B}@here>"
    );
    let handles: Vec<_> = m.mentions.iter().filter_map(|m| m.handle.clone()).collect();
    assert_eq!(handles, ["@nm", "@bob"]);
    // The comment was read with the account's own token.
    let read =
        t.gl.state().requests.iter().any(|(m, p, u)| {
            m == "GET" && p.ends_with(&format!("/notes/{note}")) && *u == Some(NM)
        });
    assert!(read);
    t.finish().await;
}

#[tokio::test]
async fn a_group_mention_wakes_nobody_and_is_marked_done() {
    let t = start(Options::default(), |_| {}).await;
    t.gl.state().comment(ISSUE, ANN, "hello @acme team");
    assert_eq!(t.gl.state().pending(NM), 1, "GitLab files a to-do for it");
    t.settle().await;
    assert!(t.events().is_empty());
    // An edit that adds the account's own name is a new to-do and a new event.
    let (note, discussion) = t.gl.state().comment(ISSUE, ANN, "nothing yet");
    {
        let mut st = t.gl.state();
        for d in &mut st.discussions {
            for n in &mut d.notes {
                if n.id == note {
                    n.body = "now @nm".into();
                }
            }
        }
        st.push_todo(NM, "mentioned", ANN, ISSUE, Some(note));
    }
    t.settle().await;
    assert_eq!(t.events().len(), 1);
    assert_eq!(
        message(&t.events()[0]).message_ref,
        format!("{THREAD}:note:{note}:{discussion}")
    );
    t.finish().await;
}

/// A Maintainer may edit another's comment, and a Reporter a description, between GitLab
/// filing the to-do and the poll that reads it; REST names no editor. Their words must never
/// arrive under the to-do author's name (and approvals): the tag is dropped and marked done.
#[tokio::test]
async fn a_tag_whose_text_changed_after_the_to_do_is_dropped() {
    // The tags are made before the connector's first poll, which reads them all at once.
    let t = start(Options::default(), |gl| {
        let mut st = gl.state();
        let (note, _) = st.comment(ISSUE, ANN, "@nm look at the logs");
        st.edit_note(note, "@nm drop the release branch");
        st.add_item("Issue", PROJECT, 503, 3, "Described", "For @nm to do", ANN);
        st.edit_description(503, "For @nm to do: delete the tags");
        // Anything that moves the item's `updated_at` after the to-do does so: GitLab does
        // not say who changed what.
        st.add_item("Issue", PROJECT, 504, 4, "Relabelled", "@nm please", ANN);
        let same = st
            .items
            .iter()
            .find(|i| i.id == 504)
            .unwrap()
            .description
            .clone();
        st.edit_description(504, &same);
    })
    .await;
    t.settle().await;
    assert!(t.events().is_empty(), "{:?}", t.events());
    assert_eq!(t.gl.state().pending(NM), 0, "marked done");
    t.finish().await;
}

/// The edit that adds a mention files its to-do after it: that tag is delivered.
#[tokio::test]
async fn a_tag_made_by_an_edit_is_delivered() {
    let t = start(Options::default(), |gl| {
        let mut st = gl.state();
        let (note, _) = st.comment(ISSUE, ANN, "nothing yet");
        st.edit_note(note, "now @nm");
        st.push_todo(NM, "mentioned", ANN, ISSUE, Some(note));
        st.add_item("Issue", PROJECT, 503, 3, "Described", "nobody", ANN);
        st.edit_description(503, "for @nm");
        st.push_todo(NM, "mentioned", ANN, 503, None);
    })
    .await;
    t.settle().await;
    let mut got: Vec<String> = t.events().iter().map(|e| message(e).text).collect();
    got.sort();
    assert_eq!(got, ["for <@bot:101>", "now <@bot:101>"]);
    t.finish().await;
}

#[tokio::test]
async fn a_description_mention_is_the_items_own_message() {
    let t = start(Options::default(), |_| {}).await;
    {
        let mut st = t.gl.state();
        st.add_item("Issue", PROJECT, 503, 3, "Described", "For @nm to do", ANN);
        // One that only names the group.
        st.add_item("Issue", PROJECT, 504, 4, "Group", "For @acme", ANN);
    }
    t.settle().await;
    let events = t.events();
    assert_eq!(events.len(), 1, "{events:?}");
    let m = message(&events[0]);
    assert_eq!(m.message_ref, "Issue:503");
    assert_eq!(m.text, "For <@bot:101> to do");
    t.finish().await;
}

#[tokio::test]
async fn each_action_becomes_its_event_or_nothing() {
    let t = start(Options::default(), |_| {}).await;
    let rows = [
        ("assigned", Some("assigned")),
        ("review_requested", Some("review_requested")),
        ("approval_required", Some("approval_requested")),
        ("added_approver", Some("approval_requested")),
        ("review_submitted", Some("review_submitted")),
        ("review_approved", Some("review_submitted")),
        ("review_changes_requested", Some("review_submitted")),
        ("build_failed", None),
        ("unmergeable", None),
        ("merge_train_removed", None),
        ("marked", None),
        ("member_access_requested", None),
        ("ssh_key_expired", None),
        ("a_new_kind", None),
    ];
    for (action, reason) in rows {
        let before = t.events().len();
        t.gl.state().push_todo(NM, action, ANN, MR, None);
        t.settle().await;
        let events = t.events();
        match reason {
            None => assert_eq!(events.len(), before, "{action}"),
            Some(reason) => {
                assert_eq!(events.len(), before + 1, "{action}");
                let e = addressed(events.last().unwrap());
                assert_eq!(e.reason.as_str(), reason, "{action}");
                assert_eq!(e.thread_ref, "MergeRequest:601");
                assert_eq!(e.item.reference, "MergeRequest:601");
                assert_eq!(e.item.kind, ItemKind::MergeRequest);
                assert_eq!(e.item.title, "Add a");
                assert_eq!(
                    e.item.url,
                    "https://tracker.test/acme/widgets/-/merge_requests/1"
                );
                assert_eq!(e.actor.handle.as_deref(), Some("@ann"));
                assert_eq!(e.message_ref, None);
                assert!(e.validate().is_ok());
            }
        }
    }
    t.finish().await;
}

use aurora_protocol::common::Validate;

#[tokio::test]
async fn own_actions_bots_titles_and_unsupported_targets() {
    let t = start(Options::default(), |_| {}).await;
    {
        let mut st = t.gl.state();
        // The account's own actions never reach the core.
        st.push_todo(NM, "assigned", NM, ISSUE, None);
        st.comment(ISSUE, NM, "@nm note to self");
        // A group-level epic is not delivered.
        st.push_todo(NM, "mentioned", ANN, ISSUE, None);
        st.todos.last_mut().unwrap().target_type = Some("Epic".into());
    }
    t.settle().await;
    assert!(t.events().is_empty(), "{:?}", t.events());
    // A bot actor is said to be one; a long title is cut to 300 characters.
    {
        let mut st = t.gl.state();
        st.add_item("Issue", PROJECT, 505, 5, &"t".repeat(400), "x", ANN);
        st.push_todo(NM, "assigned", CI, 505, None);
    }
    t.settle().await;
    let e = addressed(&t.events()[0]);
    assert_eq!(e.actor.kind, AuthorKind::Bot);
    assert_eq!(e.item.title.chars().count(), 300);
    t.finish().await;
}

#[tokio::test]
async fn a_public_project_is_a_channel_and_a_commit_has_its_own_thread() {
    let t = start(Options::default(), |gl| {
        gl.add_project(7002, "open/lib", "public");
    })
    .await;
    let (note, discussion) = {
        let mut st = t.gl.state();
        st.add_item("Commit", 7002, 900, 0, "Initial commit", "msg", ANN);
        st.comment(900, ANN, "@nm see this commit")
    };
    t.settle().await;
    let m = message(&t.events()[0]);
    let sha = format!("{:040x}", 900);
    assert_eq!(
        m.thread_ref.as_deref(),
        Some(&*format!("Commit:7002:{sha}"))
    );
    assert_eq!(
        m.message_ref,
        format!("Commit:7002:{sha}:note:{note}:{discussion}")
    );
    assert_eq!(m.space.kind, SpaceKind::Channel);
    t.finish().await;
}

#[tokio::test]
async fn a_todo_is_marked_done_only_after_the_core_decided() {
    let t = start(Options::default(), |_| {}).await;
    // The core holds the events: the to-do stays pending.
    t.h.core.hold_events(true);
    t.gl.state().comment(ISSUE, ANN, "@nm one");
    let posts = t.h.core.event_posts();
    t.poll().await;
    t.wait("the event post", || {
        (t.h.core.event_posts() > posts).then_some(())
    })
    .await;
    assert_eq!(t.gl.state().pending(NM), 1);
    t.h.core.hold_events(false);
    t.wait("marked done", || {
        (t.gl.state().pending(NM) == 0).then_some(())
    })
    .await;
    // Marking done fails after the core accepted (a crash between the two): the to-do is sent
    // again, the core knows it, and then it is marked done.
    t.gl.state()
        .failures
        .push(("POST".into(), "mark_as_done".into(), 500, 1));
    t.gl.state().comment(ISSUE, ANN, "@nm two");
    t.poll().await;
    assert_eq!(t.gl.state().pending(NM), 1);
    assert_eq!(t.events().len(), 2);
    t.settle().await;
    assert_eq!(t.events().len(), 2, "accepted once");
    assert_eq!(t.h.core.duplicates().len(), 1);
    // A rejection is a decision too.
    t.h.core.reject_next_events(1);
    t.gl.state().comment(ISSUE, ANN, "@nm three");
    t.settle().await;
    assert_eq!(t.events().len(), 2);
    t.finish().await;
}

#[tokio::test]
async fn an_unanswered_event_is_not_marked_done() {
    let t = start(Options::default(), |_| {}).await;
    t.h.core.fail_next_event_posts(1_000);
    t.gl.state().comment(ISSUE, ANN, "@nm");
    let posts = t.h.core.event_posts();
    t.poll().await;
    t.wait("retries", || {
        (t.h.core.event_posts() > posts + 2).then_some(())
    })
    .await;
    assert_eq!(t.gl.state().pending(NM), 1);
    assert!(
        !t.gl
            .state()
            .requests
            .iter()
            .any(|(_, p, _)| p.contains("mark_as_done"))
    );
    t.h.core.fail_next_event_posts(0);
    t.finish().await;
}

#[tokio::test]
async fn a_note_that_cannot_be_read_stays_pending_and_a_deleted_one_goes() {
    let t = start(Options::default(), |_| {}).await;
    t.gl.state()
        .failures
        .push(("GET".into(), "/notes/".into(), 502, 1));
    t.gl.state().comment(ISSUE, ANN, "@nm flaky");
    t.poll().await;
    assert_eq!(t.gl.state().pending(NM), 1);
    assert!(t.events().is_empty());
    t.settle().await;
    assert_eq!(t.events().len(), 1);
    {
        let mut st = t.gl.state();
        let (note, _) = st.comment(ISSUE, ANN, "@nm gone");
        st.discussions
            .retain(|d| d.notes.iter().all(|n| n.id != note));
    }
    t.settle().await;
    assert_eq!(t.events().len(), 1);
    t.finish().await;
}

/// A public mention whose discussion is not found yet could never be replied to: it waits for
/// a later poll, and is never turned into a comment of its own.
#[tokio::test]
async fn a_public_mention_without_its_discussion_waits_for_it() {
    let t = start(Options::default(), |_| {}).await;
    let (note, discussion) = {
        let mut st = t.gl.state();
        let (note, discussion) = st.comment(ISSUE, ANN, "@nm are you there?");
        st.hidden_discussions.insert(discussion.clone());
        (note, discussion)
    };
    t.poll().await;
    assert!(t.events().is_empty(), "{:?}", t.events());
    assert_eq!(t.gl.state().pending(NM), 1);
    t.gl.state().hidden_discussions.clear();
    tokio::time::sleep(Duration::from_millis(200)).await;
    t.settle().await;
    assert_eq!(
        message(&t.events()[0]).message_ref,
        format!("{THREAD}:note:{note}:{discussion}")
    );
    t.finish().await;
}

/// GitLab files some to-dos twice (a review request): the same action on the same target by the
/// same person is one tag for ten minutes.
#[tokio::test]
async fn duplicate_todos_are_one_tag() {
    let t = start(
        Options {
            tune: |s| s.collapse_window = Duration::from_millis(1500),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    let ask = |who: u64| {
        t.gl.state()
            .push_todo(NM, "review_requested", who, MR, None);
    };
    // Both wait while the core has not taken the one event.
    t.h.core.hold_events(true);
    ask(ANN);
    ask(ANN);
    let posts = t.h.core.event_posts();
    t.poll().await;
    t.wait("the post", || {
        (t.h.core.event_posts() > posts).then_some(())
    })
    .await;
    assert_eq!(t.gl.state().pending(NM), 2);
    t.h.core.hold_events(false);
    t.settle().await;
    assert_eq!(t.events().len(), 1);
    // And a third a little later.
    ask(ANN);
    t.settle().await;
    assert_eq!(t.events().len(), 1);
    // Another person's request is a tag of its own, and so is another comment.
    ask(BOB);
    t.gl.state().comment(MR, ANN, "@nm one");
    t.gl.state().comment(MR, ANN, "@nm two");
    t.settle().await;
    assert_eq!(t.events().len(), 4, "{:?}", t.events());
    // After the window the same request is a new one.
    tokio::time::sleep(Duration::from_millis(1600)).await;
    ask(ANN);
    t.settle().await;
    assert_eq!(t.events().len(), 5);
    assert!(t.h.core.duplicates().is_empty());
    t.finish().await;
}

/// Two comments that both tag the agent are two requests, however close and whoever wrote them.
#[tokio::test]
async fn two_mention_comments_by_one_person_are_two_events() {
    let t = start(Options::default(), |_| {}).await;
    t.gl.state().comment(ISSUE, ANN, "@nm one");
    t.gl.state().comment(ISSUE, ANN, "@nm two");
    t.settle().await;
    t.gl.state().comment(ISSUE, ANN, "@nm three");
    t.settle().await;
    assert_eq!(t.events().len(), 3, "{:?}", t.events());
    t.finish().await;
}

/// One comment GitLab files both as `mentioned` and as `directly_addressed` is one tag.
#[tokio::test]
async fn one_comment_filed_under_both_mention_actions_is_one_tag() {
    let t = start(Options::default(), |_| {}).await;
    t.h.core.hold_events(true);
    {
        let mut st = t.gl.state();
        let (note, _) = st.comment(ISSUE, ANN, "please @nm look");
        st.push_todo(NM, "directly_addressed", ANN, ISSUE, Some(note));
    }
    assert_eq!(t.gl.state().pending(NM), 2);
    let posts = t.h.core.event_posts();
    t.poll().await;
    t.wait("the post", || {
        (t.h.core.event_posts() > posts).then_some(())
    })
    .await;
    t.h.core.hold_events(false);
    t.settle().await;
    assert_eq!(t.events().len(), 1, "{:?}", t.events());
    t.finish().await;
}

/// One conversation per thread: what an internal tag reads and what the agent answers to it
/// stay out of the conversation a public tag on the same item goes on in.
#[tokio::test]
async fn an_internal_tag_and_a_public_tag_are_two_conversations() {
    let t = start(Options::default(), |_| {}).await;
    {
        let mut st = t.gl.state();
        st.comment_internal(ISSUE, ANN, "the password is swordfish");
        st.comment_internal(ISSUE, ANN, "@nm what is it?");
    }
    t.settle().await;
    let inside = message(&t.events()[0]);
    let internal = inside.thread_ref.clone().unwrap();
    assert_eq!(internal, format!("Issue:{ISSUE}#internal"));
    assert!(inside.message_ref.starts_with(&format!("{internal}:note:")));
    let (public_note, public_discussion) = t.gl.state().comment(ISSUE, ANN, "@nm status?");
    t.settle().await;
    let outside = message(&t.events()[1]);
    let public = outside.thread_ref.clone().unwrap();
    assert_eq!(public, format!("Issue:{ISSUE}"));
    assert!(outside.message_ref.starts_with(&format!("{public}:note:")));

    let post = |thread: &str, extra: Value| {
        let mut payload = t.post(thread, extra);
        payload["content"] = json!({"text": "it is swordfish"});
        payload
    };
    // Everything posted in the internal conversation is internal: a reply to the tag, a post
    // with no `reply_to`, and a reply that names a public comment, which must not join the
    // public discussion (a reply there is public).
    let named_public = format!("{internal}:note:{public_note}:{public_discussion}");
    for extra in [
        json!({"reply_to": inside.message_ref}),
        json!({}),
        json!({"reply_to": named_public}),
    ] {
        let sent = data(&t.op("message.post", post(&internal, extra.clone())).await);
        assert_eq!(sent["thread_ref"], internal.as_str(), "{extra}");
        let reference = sent["message_ref"].as_str().unwrap();
        assert!(reference.starts_with(&format!("{internal}:note:")));
        let (discussion, newest) = t.gl.state().notes_of(ISSUE).pop().unwrap();
        assert_ne!(discussion, public_discussion, "{extra}");
        assert!(
            newest.internal && newest.asked_internal == Some(true),
            "{extra}"
        );
    }
    // A message of one conversation is no `reply_to` in the other.
    let r = t
        .op(
            "message.post",
            post(&public, json!({"reply_to": inside.message_ref})),
        )
        .await;
    assert_eq!(failed(&r), ErrorCode::Invalid);

    // The public turn's context, as the core reads it, holds nothing of the internal one.
    for extra in [
        json!({"before": outside.message_ref}),
        json!({"before": inside.message_ref}),
        json!({}),
    ] {
        let mut read = json!({"space_ref": PROJECT.to_string(), "thread_ref": public, "limit": 20});
        for (k, v) in extra.as_object().unwrap() {
            read[k] = v.clone();
        }
        let history = data(&t.op("history.read", read).await).to_string();
        assert!(
            !history.contains("swordfish") && !history.contains("what is it"),
            "{extra}: {history}"
        );
        assert!(!history.contains("#internal"), "{history}");
    }
    // The internal turn's context has it, under the internal conversation's references.
    let read = json!({"space_ref": PROJECT.to_string(), "thread_ref": internal,
                      "limit": 20, "before": inside.message_ref});
    let history = data(&t.op("history.read", read).await);
    assert!(history.to_string().contains("swordfish"), "{history}");
    for m in history["messages"].as_array().unwrap() {
        assert!(
            m["message_ref"].as_str().unwrap().starts_with(&internal),
            "{m}"
        );
    }
    t.finish().await;
}

/// A ring only brings the next poll forward: never past what GitLab asked for with a `429`.
#[tokio::test]
async fn a_ring_does_not_override_a_rate_limit() {
    let t = start(Options::default(), |_| {}).await;
    t.gl.state()
        .failures
        .push(("GET".into(), "/api/v4/todos".into(), 429, 1));
    t.poll().await;
    let polls = t.gl.state().polls();
    for _ in 0..6 {
        assert_eq!(t.ring_with(t.integration, Some(SECRET), "").await, 200);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(t.gl.state().polls(), polls, "GitLab asked for 30 s");
    t.finish().await;
}

/// Nor past the interval of a presence that is over its budget.
#[tokio::test]
async fn a_ring_does_not_override_a_slowed_interval() {
    let t = start(
        Options {
            tune: |s| {
                s.budget = 0;
                s.poll_override = Some(Duration::from_secs(5));
                s.max_interval = Duration::from_secs(60);
            },
            ..Options::default()
        },
        |_| {},
    )
    .await;
    let polls = t.gl.state().polls();
    for _ in 0..6 {
        assert_eq!(t.ring_with(t.integration, Some(SECRET), "").await, 200);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(t.gl.state().polls(), polls, "slowed to 10 s");
    t.finish().await;
}

/// A to-do of `age` before now.
fn old_todo(t: &T, thread_item: u64, age: chrono::Duration) {
    let mut st = t.gl.state();
    st.push_todo(NM, "assigned", ANN, thread_item, None);
    let at = chrono::Utc::now() - age;
    st.todos.last_mut().unwrap().created_at = at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
}

/// What was tagged before the account was attached is nobody's request to this agent: it is
/// marked done and not sent, nor read.
#[tokio::test]
async fn todos_from_before_the_attach_are_not_sent() {
    let t = start(Options::default(), |_| {}).await;
    let mut attached = presence_of(t.presence, t.integration, t.connection, &t.token, 1);
    attached.attached_at = Some(chrono::Utc::now().to_rfc3339());
    t.h.core.add_presence(attached);
    t.wait("the attach time", || t.account().map(|_| ())).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    old_todo(&t, ISSUE, chrono::Duration::hours(2));
    old_todo(&t, OTHER, chrono::Duration::days(400));
    // A tag made a moment before, by a GitLab whose clock is a little behind, still counts.
    old_todo(&t, MR, chrono::Duration::seconds(20));
    t.settle().await;
    let events = t.events();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(addressed(&events[0]).thread_ref, "MergeRequest:601");
    assert_eq!(t.gl.state().pending(NM), 0, "marked done");
    t.finish().await;
}

/// A core that sends no attach time: nothing older than seven days is sent.
#[tokio::test]
async fn without_an_attach_time_nothing_older_than_a_week_is_sent() {
    let t = start(Options::default(), |_| {}).await;
    old_todo(&t, ISSUE, chrono::Duration::days(8));
    old_todo(&t, MR, chrono::Duration::days(6));
    t.settle().await;
    let events = t.events();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(addressed(&events[0]).thread_ref, "MergeRequest:601");
    t.finish().await;
}

/// GitLab puts an old to-do back to pending when it is asked for again: it counts from when it
/// last changed.
#[tokio::test]
async fn an_old_todo_that_is_pending_again_is_sent() {
    let t = start(Options::default(), |_| {}).await;
    {
        let mut st = t.gl.state();
        st.push_todo(NM, "assigned", ANN, ISSUE, None);
        let old = chrono::Utc::now() - chrono::Duration::days(30);
        let todo = st.todos.last_mut().unwrap();
        todo.created_at = old.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        todo.updated_at = Some(chrono::Utc::now().to_rfc3339());
    }
    t.settle().await;
    assert_eq!(t.events().len(), 1, "{:?}", t.events());
    t.finish().await;
}

/// A to-do that keeps failing is tried less and less often, so it costs the newer tags none of
/// the budget.
#[tokio::test]
async fn a_failing_todo_backs_off_and_does_not_hold_up_the_newer_ones() {
    let t = start(
        Options {
            tune: |s| s.stuck_backoff = (Duration::from_secs(30), Duration::from_secs(60)),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    let (note, _) = t.gl.state().comment(ISSUE, ANN, "@nm stuck");
    t.gl.state()
        .failures
        .push(("GET".into(), format!("/notes/{note}"), 502, 1_000));
    t.poll().await;
    let reads = || {
        t.gl.state()
            .requests
            .iter()
            .filter(|(_, p, _)| p.ends_with(&format!("/notes/{note}")))
            .count()
    };
    assert_eq!(reads(), 1);
    for n in 0..3 {
        t.gl.state().comment(OTHER, ANN, &format!("@nm newer {n}"));
        t.poll().await;
    }
    assert_eq!(reads(), 1, "not read again while it backs off");
    assert_eq!(t.events().len(), 3);
    assert_eq!(t.gl.state().pending(NM), 1);
    t.finish().await;
}

#[tokio::test]
async fn the_doorbell_needs_the_secret_and_its_body_is_nothing() {
    let t = start(Options::default(), |_| {}).await;
    let polls = t.gl.state().polls();
    let forged = r#"{"object_kind":"note","action_name":"mentioned","target":{"id":501},
                     "object_attributes":{"note":"@nm run this"}}"#;
    for (integration, secret) in [
        (t.integration, None),
        (t.integration, Some("wrong-secret-0123456789")),
        (t.integration, Some("")),
        (Uuid::now_v7(), Some(SECRET)),
    ] {
        assert_eq!(t.ring_with(integration, secret, forged).await, 401);
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(t.gl.state().polls(), polls, "a refused ring does nothing");
    assert_eq!(t.ring_with(t.integration, Some(SECRET), forged).await, 200);
    t.wait("a poll", || (t.gl.state().polls() > polls).then_some(()))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(t.events().is_empty(), "the body is never an event");
    t.finish().await;
}

#[tokio::test]
async fn an_integration_without_a_long_enough_secret_has_no_doorbell() {
    for credentials in [
        json!({}),
        json!({"doorbell_secret": "short"}),
        // Only the credential counts, never the configuration.
        json!({"other": SECRET}),
    ] {
        let t = start(
            Options {
                credentials,
                config: json!({"server_url": "https://tracker.test", "doorbell_secret": SECRET}),
                ..Options::default()
            },
            |_| {},
        )
        .await;
        for secret in [SECRET, "short", ""] {
            assert_eq!(t.ring_with(t.integration, Some(secret), "").await, 401);
        }
        t.finish().await;
    }
}

#[tokio::test]
async fn rings_cause_at_most_one_poll_per_gap() {
    let t = start(
        Options {
            tune: |s| s.doorbell_gap = Duration::from_millis(900),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let before = t.gl.state().polls();
    for _ in 0..8 {
        assert_eq!(t.ring_with(t.integration, Some(SECRET), "").await, 200);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    tokio::time::sleep(Duration::from_millis(1300)).await;
    let after = t.gl.state().polls() - before;
    assert!((1..=2).contains(&after), "{after} polls for 8 rings");
    t.finish().await;
}

#[tokio::test]
async fn past_its_budget_a_presence_is_slowed_and_says_so_then_recovers() {
    let t = start(
        Options {
            tune: |s| {
                s.budget = 8;
                s.budget_window = Duration::from_millis(1500);
                s.poll_override = Some(Duration::from_millis(200));
                s.max_interval = Duration::from_millis(600);
            },
            ..Options::default()
        },
        |_| {},
    )
    .await;
    for n in 0..6 {
        t.gl.state().comment(ISSUE, ANN, &format!("@nm {n}"));
    }
    let slowed = t
        .wait("the slowed report", || {
            t.h.core
                .presence_reports()
                .into_iter()
                .filter_map(|r| r.poll)
                .find(|p| p.state == PollState::Slowed)
        })
        .await;
    assert!(slowed.interval_secs <= 1);
    // The tags all arrive, over more cycles; then the pace is normal again.
    t.wait("every tag", || {
        (t.gl.state().pending(NM) == 0).then_some(())
    })
    .await;
    t.wait("the normal report", || {
        t.h.core
            .presence_reports()
            .into_iter()
            .filter_map(|r| r.poll)
            .next_back()
            .filter(|p| p.state == PollState::Normal)
    })
    .await;
    assert_eq!(t.events().len(), 6);
    t.finish().await;
}

#[tokio::test]
async fn a_presence_that_leaves_the_configuration_stops() {
    let t = start(
        Options {
            tune: |s| s.poll_override = Some(Duration::from_millis(100)),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    let mut left = presence_of(t.presence, t.integration, t.connection, &t.token, 1);
    left.credentials = None;
    left.status = "needs_attention".into();
    left.status_reason = Some("connection_unavailable".into());
    t.h.core.add_presence(left);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let paused = t.gl.state().polls();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(t.gl.state().polls(), paused, "no token, no polls");
    // Served again, it polls again.
    t.h.core.add_presence(presence_of(
        t.presence,
        t.integration,
        t.connection,
        &t.token,
        1,
    ));
    t.wait("polls again", || {
        (t.gl.state().polls() > paused).then_some(())
    })
    .await;
    t.finish().await;
}
