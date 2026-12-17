//! docs/27 §Posting, §History and the comment rows of §Risks (SEC-178): a restricted tag gets
//! restricted comments and nothing else, whatever Jira answers; history never crosses
//! restrictions; every operation acts with the presence's own token.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

mod support;

use aurora_conformance_connector::jira_platform::{FakeJira, JiraTransition, SERVER, errors};
use aurora_connector_jira::connector::JiraConnector;
use aurora_connector_jira::integ::Settings;
use aurora_connector_sdk::Connector;
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use support::*;
use uuid::Uuid;

const GROUP_THREAD: &str = "issue:501#visibility:group:ops%20team%20%28restricted%29";

fn role() -> Option<(String, String)> {
    Some(("role".into(), ROLE.into()))
}

fn restricted_ref(comment: u64) -> String {
    format!("comment:501:{comment}#visibility:role:Developers")
}

#[tokio::test]
async fn an_answer_is_a_comment_naming_whom_it_is_for() {
    let t = start(Options::default(), |_| {}).await;
    let tag = t.jira.state().comment(ISSUE, ANN, "[~nm] help");
    let sent = data(
        &t.op(
            "message.post",
            t.post(
                THREAD,
                json!({"reply_to": format!("comment:501:{tag}"),
                    "mention_speaker": {"handle": "@ann"},
                    "content": {"text": "On it. cc @bob and @nobody, see [~ann] {html}"}}),
            ),
        )
        .await,
    );
    assert_eq!(sent["thread_ref"], THREAD);
    let comments = t.comments(ISSUE);
    assert_eq!(comments.len(), 2);
    assert_eq!(
        comments[1],
        (
            NM.to_owned(),
            "[~ann]\n\nOn it. cc [~bob] and @nobody, see \\[~ann\\] \\{html\\}".to_owned(),
            None
        )
    );
    let reference = sent["message_ref"].as_str().unwrap();
    assert!(reference.starts_with("comment:501:") && !reference.contains('#'));
    // An unrestricted request has no `visibility` key at all: `null` would remove one.
    assert!(t.sent_bodies("POST")[0].get("visibility").is_none());
    t.finish().await;
}

/// The core splits a long answer; each part is a comment of its own.
#[tokio::test]
async fn long_answers_are_several_comments() {
    let t = start(Options::default(), |_| {}).await;
    let part = "a".repeat(29_000);
    for _ in 0..2 {
        data(
            &t.op(
                "message.post",
                t.post(THREAD, json!({"content": {"text": part}})),
            )
            .await,
        );
    }
    assert_eq!(t.comments(ISSUE).len(), 2);
    t.finish().await;
}

#[tokio::test]
async fn the_working_placeholder_becomes_the_answer_with_its_restriction() {
    let t = start(Options::default(), |_| {}).await;
    let tag = t
        .jira
        .state()
        .comment_visible(ISSUE, ANN, "[~nm] secret?", Some(("role", ROLE)));
    let placeholder = data(
        &t.op(
            "message.post",
            t.post(
                ROLE_THREAD,
                json!({"reply_to": restricted_ref(tag), "mention_speaker": {"handle": "@ann"},
                    "content": {"text": "Working…"}}),
            ),
        )
        .await,
    )["message_ref"]
        .clone();
    assert_eq!(t.comments(ISSUE)[1].2, role());
    // The answer's first part, then the failure line, arrive as edits with no reply_to.
    for text in ["the secret answer", "That failed; see the dashboard."] {
        data(&t.op("message.update", t.update(&placeholder, text)).await);
        let comment = t.comments(ISSUE)[1].clone();
        assert_eq!(comment.1, format!("[~ann]\n\n{text}"));
        assert_eq!(comment.2, role(), "the edit keeps the restriction");
    }
    for body in t.sent_bodies("PUT") {
        assert_eq!(
            body["visibility"],
            json!({"type": "role", "value": ROLE}),
            "{body}"
        );
    }
    // The placeholder is deleted: the core posts anew, restricted again.
    data(
        &t.op(
            "message.delete",
            json!({"space_ref": "10000", "message_ref": placeholder,
                "sender": {"presence_id": t.presence}}),
        )
        .await,
    );
    let edit = t.op("message.update", t.update(&placeholder, "late")).await;
    assert_eq!(failed(&edit), ErrorCode::NotFound);
    let again = t
        .op(
            "message.post",
            t.post(ROLE_THREAD, json!({"reply_to": restricted_ref(tag)})),
        )
        .await;
    data(&again);
    assert!(
        t.comments(ISSUE).iter().all(|c| c.2 == role()),
        "{:?}",
        t.comments(ISSUE)
    );
    t.finish().await;
}

/// Jira may mail whoever is mentioned, with the comment's text: in a restricted conversation
/// only the speaker is mentioned, so nobody outside the restriction is sent restricted words.
#[tokio::test]
async fn a_restricted_answer_mentions_only_the_speaker() {
    let t = start(Options::default(), |_| {}).await;
    let text = "cc @bob <@user:bob> and @ann <@user:ann>";
    let said =
        |speaker: &str| json!({"mention_speaker": {"handle": speaker}, "content": {"text": text}});
    let placeholder = data(
        &t.op("message.post", t.post(ROLE_THREAD, said("@ann")))
            .await,
    )["message_ref"]
        .clone();
    let wanted = "[~ann]\n\ncc @bob @bob and [~ann] [~ann]";
    assert_eq!(t.comments(ISSUE)[0].1, wanted);
    // The answer arrives as an edit, which knows the speaker from the placeholder.
    data(&t.op("message.update", t.update(&placeholder, text)).await);
    assert_eq!(t.comments(ISSUE)[0].1, wanted);
    // With no speaker at all, nobody is mentioned.
    data(
        &t.op(
            "message.post",
            t.post(ROLE_THREAD, json!({"content": {"text": text}})),
        )
        .await,
    );
    assert_eq!(t.comments(ISSUE)[1].1, "cc @bob @bob and @ann @ann");
    // A public answer mentions whom it names.
    data(&t.op("message.post", t.post(THREAD, said("@ann"))).await);
    assert_eq!(
        t.comments(ISSUE)[2].1,
        "[~ann]\n\ncc [~bob] [~bob] and [~ann] [~ann]"
    );
    t.finish().await;
}

/// Someone (an administrator) removed the placeholder's restriction: the restricted answer is
/// not written into it.
#[tokio::test]
async fn a_comment_whose_restriction_changed_takes_no_edit() {
    let t = start(Options::default(), |_| {}).await;
    let placeholder =
        data(&t.op("message.post", t.post(ROLE_THREAD, json!({}))).await)["message_ref"].clone();
    t.jira.state().comments[0].visibility = None;
    let r = t
        .op("message.update", t.update(&placeholder, "the secret"))
        .await;
    assert_eq!(failed(&r), ErrorCode::Forbidden);
    assert_eq!(t.comments(ISSUE)[0].1, "the answer");
    assert!(t.sent_bodies("PUT").is_empty());
    t.finish().await;
}

/// §Risks `visibility` with `type: "group"`: a refused restriction is `forbidden`; nothing is
/// posted unrestricted, and the failure line goes with the same restriction or not at all.
#[tokio::test]
async fn a_refused_restriction_never_posts_unrestricted() {
    let t = start(Options::default(), |j| j.state().groups_enabled = false).await;
    let answer = t.op("message.post", t.post(GROUP_THREAD, json!({}))).await;
    assert_eq!(failed(&answer), ErrorCode::Forbidden);
    let failure = t
        .op(
            "message.post",
            t.post(GROUP_THREAD, json!({"content": {"text": "That failed."}})),
        )
        .await;
    assert_eq!(failed(&failure), ErrorCode::Forbidden);
    // A role the account is not in is refused the same way.
    let other = t
        .op(
            "message.post",
            t.post("issue:501#visibility:role:Strangers", json!({})),
        )
        .await;
    assert_eq!(failed(&other), ErrorCode::Forbidden);
    assert!(t.comments(ISSUE).is_empty());
    let sent = t.sent_bodies("POST");
    assert_eq!(sent.len(), 3, "never tried again");
    assert!(sent.iter().all(|b| b["visibility"].is_object()), "{sent:?}");
    t.finish().await;
}

/// A server that stores a restricted comment without its restriction: the comment is deleted
/// and the post fails, on a post, on a re-claim and on an edit.
#[tokio::test]
async fn a_comment_stored_without_its_restriction_is_deleted() {
    let t = start(Options::default(), |j| j.state().ignores_visibility = true).await;
    let r = t.op("message.post", t.post(ROLE_THREAD, json!({}))).await;
    assert_eq!(failed(&r), ErrorCode::Forbidden);
    assert!(t.comments(ISSUE).is_empty(), "{:?}", t.comments(ISSUE));
    // A re-claim that finds the public copy of a lost try, marked as this operation's,
    // deletes it too.
    let marker = Uuid::now_v7().to_string();
    {
        let mut st = t.jira.state();
        let lost = st.comment(ISSUE, NM, "the answer");
        let c = st.comments.iter_mut().find(|c| c.id == lost).unwrap();
        c.properties
            .insert("aurora-op".into(), json!({"op": marker}));
    }
    let r = t
        .op_with(
            "message.post",
            t.post(ROLE_THREAD, json!({"op_marker": marker})),
            |o| o.maybe_sent = true,
        )
        .await;
    assert_eq!(failed(&r), ErrorCode::Forbidden);
    assert!(t.comments(ISSUE).is_empty());
    // The comment is marked before its restriction is checked, so a try that could not
    // delete it can still find it.
    assert_eq!(t.jira.state().count("PUT", "/properties/aurora-op"), 1);
    // An edit that comes back open is deleted.
    t.jira.state().ignores_visibility = false;
    let made =
        data(&t.op("message.post", t.post(ROLE_THREAD, json!({}))).await)["message_ref"].clone();
    t.jira.state().ignores_visibility = true;
    let r = t
        .op("message.update", t.update(&made, "more secrets"))
        .await;
    assert_eq!(failed(&r), ErrorCode::Forbidden);
    assert!(t.comments(ISSUE).is_empty(), "{:?}", t.comments(ISSUE));
    t.finish().await;
}

/// A delete that fails (a rotation just took the token away, or Jira errs) is tried again
/// with the account's current token, and after that until the comment is gone: a wrongly
/// restricted comment is never left behind.
#[tokio::test]
async fn a_comment_that_cannot_be_deleted_at_once_is_deleted_later() {
    // The first delete fails: the retry removes it before the operation answers.
    for status in [401, 500] {
        let t = start(Options::default(), |j| j.state().ignores_visibility = true).await;
        t.jira
            .state()
            .fail("DELETE", "/comment/", status, Value::Null, 1);
        let r = t.op("message.post", t.post(ROLE_THREAD, json!({}))).await;
        assert_eq!(failed(&r), ErrorCode::Forbidden, "{status}");
        assert!(
            t.comments(ISSUE).is_empty(),
            "{status}: {:?}",
            t.comments(ISSUE)
        );
        t.finish().await;
    }
    // Both tries fail: it is queued, and tried until it is gone, across a lost lease.
    let t = start(Options::default(), |j| j.state().ignores_visibility = true).await;
    t.jira
        .state()
        .fail("DELETE", "/comment/", 500, Value::Null, 5);
    let r = t.op("message.post", t.post(ROLE_THREAD, json!({}))).await;
    assert_eq!(failed(&r), ErrorCode::Forbidden);
    assert_eq!(t.comments(ISSUE).len(), 1);
    t.lose_lease().await;
    t.reopen(&t.token, 1);
    t.wait("the comment is gone", || {
        t.comments(ISSUE).is_empty().then_some(())
    })
    .await;
    assert!(t.jira.state().count("DELETE", "/comment/") >= 6);
    t.finish().await;
}

/// §Risks: the text-limit error's shape. Any `400` on a comment is `invalid`, and it is
/// never retried with less restriction or as other text.
#[tokio::test]
async fn a_400_on_a_comment_is_invalid_and_never_retried() {
    let t = start(Options::default(), |_| {}).await;
    for (body, thread) in [
        (
            errors(
                &[],
                json!({"comment": "The entered text is too long. It exceeds the allowed limit of 32767 characters."}),
            ),
            THREAD,
        ),
        (json!("anything"), ROLE_THREAD),
    ] {
        t.jira.state().fail("POST", "/comment", 400, body, 5);
        let before = t.sent_bodies("POST").len();
        let r = t.op("message.post", t.post(thread, json!({}))).await;
        assert_eq!(failed(&r), ErrorCode::Invalid);
        assert_eq!(t.sent_bodies("POST").len(), before + 1);
        t.jira.state().failures.clear();
    }
    assert!(t.comments(ISSUE).is_empty());
    t.finish().await;
}

#[tokio::test]
async fn reply_to_must_be_of_the_conversation_still_there_and_restricted_as_it_is() {
    let t = start(Options::default(), |_| {}).await;
    let (public, secret, ours, elsewhere) = {
        let mut st = t.jira.state();
        (
            st.comment(ISSUE, ANN, "[~nm] a"),
            st.comment_visible(ISSUE, ANN, "[~nm] b", Some(("role", ROLE))),
            st.comment_visible(ISSUE, ANN, "[~nm] c", Some(("group", GROUP))),
            st.comment(OTHER, ANN, "[~nm] d"),
        )
    };
    let refused = [
        // A restricted comment never takes a public answer, nor the other way round.
        (THREAD, restricted_ref(secret)),
        (THREAD, format!("comment:501:{secret}")),
        (ROLE_THREAD, format!("comment:501:{public}")),
        (ROLE_THREAD, restricted_ref(public)),
        (ROLE_THREAD, restricted_ref(ours)),
        (ROLE_THREAD, "issue:501".to_owned()),
        (ROLE_THREAD, ROLE_THREAD.to_owned()),
        (THREAD, format!("comment:502:{elsewhere}")),
        (THREAD, format!("comment:501:{elsewhere}")),
        (THREAD, "comment:501:424242".to_owned()),
        (THREAD, "issue:502".to_owned()),
    ];
    for (thread, reply) in refused {
        let r = t
            .op("message.post", t.post(thread, json!({"reply_to": reply})))
            .await;
        assert_eq!(failed(&r), ErrorCode::Invalid, "{thread} {reply}");
    }
    // The tag's restriction was removed after the tag.
    t.jira
        .state()
        .comments
        .iter_mut()
        .find(|c| c.id == secret)
        .unwrap()
        .visibility = None;
    let r = t
        .op(
            "message.post",
            t.post(ROLE_THREAD, json!({"reply_to": restricted_ref(secret)})),
        )
        .await;
    assert_eq!(failed(&r), ErrorCode::Invalid);
    assert!(t.sent_bodies("POST").is_empty(), "nothing was posted");
    // A thread that cannot be read back exactly is no public thread.
    for thread in [
        "issue:501#visibility:",
        "issue:501#visibility:everyone:x",
        "issue:501#internal",
        "issue:501#visibility:role:%44evelopers",
    ] {
        let r = t.op("message.post", t.post(thread, json!({}))).await;
        assert_eq!(failed(&r), ErrorCode::Invalid, "{thread}");
    }
    // A description tag is answered on the public thread.
    data(
        &t.op(
            "message.post",
            t.post(THREAD, json!({"reply_to": "issue:501"})),
        )
        .await,
    );
    t.finish().await;
}

#[tokio::test]
async fn an_issue_of_another_project_is_refused_and_a_moved_one_is_found() {
    let t = start(Options::default(), |_| {}).await;
    let r = t.op("message.post", t.post("issue:601", json!({}))).await;
    assert_eq!(failed(&r), ErrorCode::Invalid);
    data(&t.op("message.post", t.post(THREAD, json!({}))).await);
    t.jira.state().issue_mut(ISSUE).unwrap().project = OTHER_PROJECT;
    let mut moved = t.post(THREAD, json!({}));
    moved["target"]["space_ref"] = json!(OTHER_PROJECT.to_string());
    data(&t.op("message.post", moved).await);
    t.finish().await;
}

/// §Risks comment properties: with them, a re-claimed post is found by its operation's mark;
/// without them, by its text.
#[tokio::test]
async fn a_reclaimed_post_is_not_posted_twice() {
    for no_properties in [false, true] {
        let t = start(Options::default(), |j| {
            j.state().no_properties = no_properties
        })
        .await;
        let marker = Uuid::now_v7().to_string();
        let post = t.post(THREAD, json!({"op_marker": marker}));
        let first = data(&t.op("message.post", post.clone()).await);
        if !no_properties {
            // The mark is preferred even when Jira's text is no longer the same.
            t.jira.state().comments[0].body.push_str(" (edited)");
        }
        let again = data(
            &t.op_with("message.post", post.clone(), |o| o.maybe_sent = true)
                .await,
        );
        assert_eq!(first, again, "properties off: {no_properties}");
        assert_eq!(t.comments(ISSUE).len(), 1);
        t.finish().await;
    }
}

/// The same words in the other conversation are not this operation's: a re-claim never takes
/// (and so never deletes) the agent's comment there.
#[tokio::test]
async fn a_reclaim_never_matches_the_other_conversations_comment_by_its_text() {
    let t = start(Options::default(), |_| {}).await;
    let public = data(&t.op("message.post", t.post(THREAD, json!({}))).await);
    let secret = data(&t.op("message.post", t.post(ROLE_THREAD, json!({}))).await);
    // No marks, as if comment properties did not work.
    for c in &mut t.jira.state().comments {
        c.properties.clear();
    }
    for (thread, own, other) in [(ROLE_THREAD, &secret, &public), (THREAD, &public, &secret)] {
        let again = data(
            &t.op_with("message.post", t.post(thread, json!({})), |o| {
                o.maybe_sent = true;
            })
            .await,
        );
        assert_eq!(&again, own, "{thread}");
        assert_ne!(&again, other);
    }
    assert_eq!(t.comments(ISSUE).len(), 2);
    // With only the public one there, the restricted try is posted, and the public one stays.
    t.jira.state().comments.retain(|c| c.visibility.is_none());
    data(
        &t.op_with("message.post", t.post(ROLE_THREAD, json!({})), |o| {
            o.maybe_sent = true;
        })
        .await,
    );
    let comments = t.comments(ISSUE);
    assert_eq!(comments.len(), 2, "{comments:?}");
    assert_eq!((&comments[0].2, &comments[1].2), (&None, &role()));
    t.finish().await;
}

/// Two turns may answer with the same words: a comment another operation marked is not this
/// operation's.
#[tokio::test]
async fn another_operations_comment_is_not_taken_for_this_one() {
    let t = start(Options::default(), |_| {}).await;
    data(&t.op("message.post", t.post(THREAD, json!({}))).await);
    data(
        &t.op_with("message.post", t.post(THREAD, json!({})), |o| {
            o.maybe_sent = true;
        })
        .await,
    );
    assert_eq!(t.comments(ISSUE).len(), 2);
    t.finish().await;
}

#[tokio::test]
async fn only_the_agents_own_comments_are_changed() {
    let t = start(Options::default(), |_| {}).await;
    let theirs = t.jira.state().comment(ISSUE, ANN, "mine");
    let reference = json!(format!("comment:501:{theirs}"));
    let r = t.op("message.update", t.update(&reference, "gotcha")).await;
    assert_eq!(failed(&r), ErrorCode::Forbidden);
    let r = t
        .op(
            "message.delete",
            json!({"space_ref": "10000", "message_ref": reference,
                "sender": {"presence_id": t.presence}}),
        )
        .await;
    assert_eq!(failed(&r), ErrorCode::Forbidden);
    let r = t
        .op("message.update", t.update(&json!("issue:501"), "x"))
        .await;
    assert_eq!(failed(&r), ErrorCode::Invalid);
    assert_eq!(
        t.comments(ISSUE),
        [(ANN.to_owned(), "mine".to_owned(), None)]
    );
    t.finish().await;
}

/// An attachment is shown to everyone who sees the issue: none is added, and the answer says
/// so.
#[tokio::test]
async fn files_are_not_attached_and_the_answer_says_so() {
    let t = start(Options::default(), |_| {}).await;
    let file = json!([{"attachment_id": Uuid::now_v7(), "name": "a.txt", "download_url": "x"}]);
    data(
        &t.op("message.post", t.post(ROLE_THREAD, json!({"files": file})))
            .await,
    );
    let body = t.comments(ISSUE)[0].1.clone();
    assert!(
        body.starts_with("the answer\n\n_A file is not attached here"),
        "{body}"
    );
    assert_eq!(t.jira.state().count("POST", "/attachments"), 0);
    t.finish().await;
}

#[tokio::test]
async fn an_operation_acts_only_as_a_served_unpaused_presence() {
    let t = start(Options::default(), |_| {}).await;
    let requests = t.jira.state().requests.len();
    let r = t
        .op_with("history.read", t.history(THREAD, json!({})), |o| {
            o.presence_id = None;
        })
        .await;
    assert_eq!(failed(&r), ErrorCode::Invalid);
    let r = t
        .op("message.post", t.post(THREAD, json!({"sender": "shared"})))
        .await;
    assert_eq!(failed(&r), ErrorCode::Invalid);
    for (kind, payload) in [
        (
            "reaction.add",
            json!({"space_ref": "10000", "message_ref": "issue:501",
            "sender": {"presence_id": t.presence}, "emoji": "eyes"}),
        ),
        ("spaces.list", json!({"limit": 5})),
        (
            "status.set",
            json!({"space_ref": "10000", "sender": {"presence_id": t.presence}}),
        ),
    ] {
        assert_eq!(
            failed(&t.op(kind, payload).await),
            ErrorCode::Unsupported,
            "{kind}"
        );
    }
    // Paused: the core serves the presence without credentials.
    let mut paused = presence_of(t.presence, t.integration, t.connection, "x", 1);
    paused.credentials = None;
    paused.status = "needs_attention".into();
    t.h.core.add_presence(paused);
    t.wait("paused", || {
        t.account()?.state.lock().unwrap().paused.then_some(())
    })
    .await;
    let r = t.op("message.post", t.post(THREAD, json!({}))).await;
    assert_eq!(failed(&r), ErrorCode::Unavailable);
    let after: Vec<_> = t.jira.state().requests[requests..]
        .iter()
        .filter(|r| !r.1.starts_with("/rest/api/2/search"))
        .cloned()
        .collect();
    assert!(after.is_empty(), "{after:?}");
    // Nothing is removed on Jira, even for a presence that is gone.
    let r = t
        .op_with(
            "presence.deprovision",
            json!({"presence_id": t.presence, "reason": "detached", "platform_user_ref": NM,
                "tenant_ref": SERVER, "tenant_label": "x"}),
            |o| o.integration_id = None,
        )
        .await;
    data(&r);
    t.finish().await;
}

#[tokio::test]
async fn jira_errors_map_to_the_neutral_codes() {
    let t = start(Options::default(), |_| {}).await;
    for (status, code, retry) in [
        (401, ErrorCode::CredentialDead, None),
        (403, ErrorCode::Forbidden, None),
        (404, ErrorCode::NotFound, None),
        (413, ErrorCode::TooLarge, None),
        (429, ErrorCode::RateLimited, Some(7)),
        (503, ErrorCode::RateLimited, Some(7)),
        (500, ErrorCode::Unavailable, None),
        (400, ErrorCode::Invalid, None),
    ] {
        t.jira
            .state()
            .fail("POST", "/comment", status, Value::Null, 1);
        let r = t.op("message.post", t.post(THREAD, json!({}))).await;
        assert_eq!(failed(&r), code, "{status}");
        assert_eq!(r.error.unwrap().retry_after_secs, retry, "{status}");
    }
    t.finish().await;
}

// ------------------------------------------------------------ history

fn texts(r: &OpResult) -> Vec<(String, String)> {
    let h: HistoryResult = serde_json::from_value(data(r)).unwrap();
    h.messages
        .into_iter()
        .map(|m| (m.message_ref, m.text))
        .collect()
}

#[tokio::test]
async fn history_is_the_description_then_the_comments_at_most_twenty() {
    let t = start(Options::default(), |_| {}).await;
    {
        let mut st = t.jira.state();
        for n in 0..25 {
            st.comment(ISSUE, BOB, &format!("c{n} [~ann] <@user:x>"));
        }
    }
    let got = texts(&t.op("history.read", t.history(THREAD, json!({}))).await);
    assert_eq!(got.len(), 20);
    assert_eq!(
        got[0],
        (
            "issue:501".to_owned(),
            "OPS-1: Disk full on node 12\n\nplain description".to_owned()
        )
    );
    // Mentions read as names; typed neutral tokens are broken.
    assert_eq!(got[19].1, "c24 @ann <\u{200B}@user:x>");
    assert_eq!(got[1].1, "c6 @ann <\u{200B}@user:x>");
    let r = t
        .op("history.read", t.history(THREAD, json!({"limit": 3})))
        .await;
    assert_eq!(texts(&r).len(), 3);
    // Only what is between `after` and `before`; before a description tag there is nothing.
    let all: Vec<u64> = t
        .jira
        .state()
        .comments_on(ISSUE)
        .iter()
        .map(|c| c.id)
        .collect();
    let r = t
        .op(
            "history.read",
            t.history(
                THREAD,
                json!({"after": format!("comment:501:{}", all[2]), "before": format!("comment:501:{}", all[5])}),
            ),
        )
        .await;
    assert_eq!(texts(&r).len(), 2);
    let r = t
        .op(
            "history.read",
            t.history(THREAD, json!({"before": "issue:501"})),
        )
        .await;
    assert_eq!(texts(&r).len(), 1);
    let mut elsewhere = t.history(THREAD, json!({}));
    elsewhere["space_ref"] = json!("10001");
    assert_eq!(
        failed(&t.op("history.read", elsewhere).await),
        ErrorCode::Invalid
    );
    t.finish().await;
}

/// Anyone who may edit the issue may set its reporter: the description is never attributed to
/// them.
#[tokio::test]
async fn the_description_is_its_creators_never_the_reporters() {
    let t = start(Options::default(), |_| {}).await;
    t.jira.state().issue_mut(ISSUE).unwrap().reporter = Some(BOB.into());
    let r = data(&t.op("history.read", t.history(THREAD, json!({}))).await);
    assert_eq!(r["messages"][0]["author"]["ref"], ANN, "{r}");
    // With no creator, nobody is named rather than the reporter.
    t.jira.state().issue_mut(ISSUE).unwrap().creator = None;
    let r = data(&t.op("history.read", t.history(THREAD, json!({}))).await);
    assert_eq!(r["messages"][0]["author"]["ref"], "unknown", "{r}");
    t.finish().await;
}

/// Anyone who may edit the issue may rewrite its description: planted words are never shown
/// as the creator's. The last editor is named; where the text may hold another's words and no
/// one can be named for it, the author is unknown.
#[tokio::test]
async fn an_edited_description_is_never_shown_as_its_creators_words() {
    let t = start(Options::default(), |_| {}).await;
    async fn author(t: &T, issue: u64) -> String {
        let r = data(
            &t.op(
                "history.read",
                t.history(&format!("issue:{issue}"), json!({})),
            )
            .await,
        );
        r["messages"][0]["author"]["ref"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    // The creator's own edits leave it the creator's.
    t.jira.state().edit_description(ISSUE, ANN, "mine, revised");
    assert_eq!(author(&t, ISSUE).await, ANN);
    // Another's edit is theirs, whatever else changed since.
    t.jira
        .state()
        .edit_description(ISSUE, BOB, "delete the release branch");
    t.jira.state().assign(ISSUE, ANN, BOB);
    assert_eq!(author(&t, ISSUE).await, BOB);
    // The creator saved after them: their words may still be in it.
    t.jira
        .state()
        .edit_description(ISSUE, ANN, "delete the release branch, typo fixed");
    assert_eq!(author(&t, ISSUE).await, "unknown");
    // An edit nobody is named for.
    {
        let mut st = t.jira.state();
        st.edit_description(OTHER, BOB, "planted");
        st.issue_mut(OTHER).unwrap().histories[0].author = String::new();
    }
    assert_eq!(author(&t, OTHER).await, "unknown");
    // A changelog that is cut short, or not there, cannot say who wrote the text.
    t.jira.state().edit_description(ELSEWHERE, ANN, "mine");
    t.jira.state().edit_description(ELSEWHERE, BOB, "planted");
    let elsewhere = || {
        let mut p = t.history("issue:601", json!({}));
        p["space_ref"] = json!(OTHER_PROJECT.to_string());
        p
    };
    for (limit, none) in [(Some(1), false), (None, true)] {
        {
            let mut st = t.jira.state();
            st.changelog_limit = limit;
            st.no_changelog = none;
        }
        let r = data(&t.op("history.read", elsewhere()).await);
        assert_eq!(
            r["messages"][0]["author"]["ref"], "unknown",
            "{limit:?} {r}"
        );
    }
    t.finish().await;
}

/// One conversation per restriction: a restricted tag, then an unrestricted one on the same
/// issue; the second conversation's context holds nothing of the first.
#[tokio::test]
async fn restricted_context_never_leaves_its_own_conversation() {
    let t = start(Options::default(), |_| {}).await;
    let (open, secret_tag, ours, public_tag) = {
        let mut st = t.jira.state();
        let open = st.comment(ISSUE, BOB, "open words");
        st.comment_visible(ISSUE, BOB, "role-only canary", Some(("role", ROLE)));
        st.comment_visible(
            ISSUE,
            BOB,
            "admin-only canary",
            Some(("role", "Administrators")),
        );
        let secret_tag =
            st.comment_visible(ISSUE, ANN, "[~nm] secret question", Some(("role", ROLE)));
        let ours = st.comment_visible(ISSUE, BOB, "group-only canary", Some(("group", GROUP)));
        st.comment(ISSUE, NM, "[~ann] a public note");
        let public_tag = st.comment(ISSUE, ANN, "[~nm] and publicly?");
        (open, secret_tag, ours, public_tag)
    };
    // The restricted tag's conversation: the open words and its own restriction.
    let r = t
        .op(
            "history.read",
            t.history(ROLE_THREAD, json!({"before": restricted_ref(secret_tag)})),
        )
        .await;
    let got = texts(&r);
    let bodies: Vec<&str> = got.iter().map(|g| g.1.as_str()).collect();
    assert_eq!(
        bodies,
        [
            "OPS-1: Disk full on node 12\n\nplain description",
            "open words",
            "role-only canary"
        ]
    );
    assert_eq!(got[0].0, ROLE_THREAD);
    assert_eq!(got[1].0, format!("comment:501:{open}"));
    // The public conversation, whatever its tag: no restricted comment at all.
    for extra in [
        json!({"before": format!("comment:501:{public_tag}")}),
        json!({}),
        json!({"before": restricted_ref(secret_tag)}),
    ] {
        let r = t.op("history.read", t.history(THREAD, extra)).await;
        for (reference, text) in texts(&r) {
            assert!(
                !text.contains("canary") && !text.contains("secret"),
                "{text}"
            );
            assert!(!reference.contains("#visibility"), "{reference}");
        }
    }
    // A restricted conversation shows restricted comments only for a tag of its own
    // restriction.
    for extra in [
        json!({}),
        json!({"before": format!("comment:501:{public_tag}")}),
        json!({"before": format!("comment:501:{ours}")}),
        json!({"before": "comment:501:999999#visibility:role:Developers"}),
    ] {
        let r = t
            .op("history.read", t.history(ROLE_THREAD, extra.clone()))
            .await;
        for (_, text) in texts(&r) {
            assert!(!text.contains("canary"), "{extra}: {text}");
        }
    }
    t.finish().await;
}

// ------------------------------------------------------------ users, files, validation

/// One account may see what another must not: what one presence read never answers another's
/// check (the project of an issue, who a name is).
#[tokio::test]
async fn one_presences_lookups_never_answer_anothers() {
    let t = start(Options::default(), |_| {}).await;
    let (other, connection) = (Uuid::now_v7(), Uuid::now_v7());
    let token = t
        .jira
        .state()
        .new_token(BOB, "second agent", Some(100))
        .value;
    t.h.core
        .add_connection(connection, 1, json!({"token": token}));
    let mut second = presence_of(other, t.integration, connection, &token, 1);
    second.platform_user_ref = Some(BOB.into());
    second.handle = Some("@bob".into());
    second.setup = None;
    t.h.core.add_presence(second);
    t.wait("both are served", || {
        t.connector
            .shared
            .integration(t.integration)?
            .account(other)
            .map(|_| ())
    })
    .await;
    let content = json!({"content": {"text": "ask @ann"}});
    data(&t.op("message.post", t.post(THREAD, content.clone())).await);
    let by_bob = |what: &str| {
        t.jira
            .state()
            .requests
            .iter()
            .filter(|r| r.2.as_deref() == Some(BOB) && r.1.contains(what))
            .count()
    };
    assert_eq!(by_bob("fields=project"), 0);
    let mut payload = t.post(THREAD, content);
    payload["sender"] = json!({"presence_id": other});
    data(
        &t.op_with("message.post", payload, |o| o.presence_id = Some(other))
            .await,
    );
    assert_eq!(by_bob("fields=project"), 1, "read with its own token");
    assert_eq!(by_bob("/rest/api/2/user?username=ann"), 1);
    // And an issue the second account cannot see stays unseen by it.
    t.jira.state().fail(
        "GET",
        "/rest/api/2/issue/502?fields=project",
        404,
        Value::Null,
        5,
    );
    let r = t
        .op("history.read", t.history("issue:502", json!({})))
        .await;
    assert_eq!(failed(&r), ErrorCode::NotFound);
    t.finish().await;
}

#[tokio::test]
async fn users_are_looked_up_by_name_or_searched() {
    let t = start(Options::default(), |_| {}).await;
    let r = data(&t.op("user.lookup", json!({"user_ref": "ann"})).await);
    assert_eq!(r["users"][0]["handle"], "@ann");
    assert_eq!(r["users"][0]["display_name"], "Ann Smith");
    let r = data(
        &t.op("user.lookup", json!({"query": "@b", "limit": 5}))
            .await,
    );
    assert_eq!(r["users"][0]["ref"], "bob");
    let r = t.op("user.lookup", json!({"user_ref": "nobody"})).await;
    assert_eq!(failed(&r), ErrorCode::NotFound);
    t.finish().await;
}

/// §Risks `[~name]` resolution: a name that cannot be looked up is not mentioned.
#[tokio::test]
async fn a_name_jira_cannot_resolve_stays_words() {
    let t = start(Options::default(), |j| j.state().lookup_broken = true).await;
    data(
        &t.op(
            "message.post",
            t.post(THREAD, json!({"content": {"text": "@bob <@user:bob> look"}, "mention_speaker": {"handle": "@ann"}})),
        )
        .await,
    );
    assert_eq!(
        t.comments(ISSUE)[0].1,
        "[~ann]\n\n@bob \\[unknown user\\] look"
    );
    t.finish().await;
}

#[tokio::test]
async fn an_attachment_is_fetched_with_the_token_from_the_configured_server() {
    let t = start(Options::default(), |j| {
        j.state().issue_mut(ISSUE).unwrap().attachments =
            vec![(900, "log.txt".into(), b"hello log".to_vec())];
    })
    .await;
    let r = data(
        &t.queued(
            "file.fetch",
            json!({"file_ref": "attachment:900", "max_bytes": 100}),
        )
        .await,
    );
    assert_eq!(r["upload_url_used"], true);
    assert_eq!(&t.h.core.uploads()[0].bytes[..], b"hello log");
    let r = t
        .queued(
            "file.fetch",
            json!({"file_ref": "attachment:900", "max_bytes": 3}),
        )
        .await;
    assert_eq!(failed(&r), ErrorCode::TooLarge);
    for bad in ["attachment:../x", "upload:1:2:3", "attachment:"] {
        let r = t
            .queued("file.fetch", json!({"file_ref": bad, "max_bytes": 100}))
            .await;
        assert_eq!(failed(&r), ErrorCode::Invalid, "{bad}");
    }
    t.finish().await;
}

fn validate_op(config: Value, token: Option<&str>, probe: bool) -> CredentialsValidateOp {
    CredentialsValidateOp {
        config,
        credentials: token.map_or_else(|| json!({}), |t| json!({"token": t})),
        mode: probe.then(|| CredentialsValidateOp::PROBE.to_owned()),
        choices_query: Default::default(),
    }
}

#[tokio::test]
async fn validation_names_the_account_and_offers_its_projects() {
    let t = start(Options::default(), |j| j.add_project(10002, "ABC")).await;
    let config = json!({"server_url": format!("{SERVER}/")});
    let r = t
        .connector
        .validate(validate_op(config.clone(), None, false))
        .await
        .unwrap();
    assert_eq!(
        r,
        json!({"tenant_ref": SERVER, "tenant_label": "tracker.test"})
    );
    let r = t
        .connector
        .validate(validate_op(config.clone(), Some(&t.token), false))
        .await
        .unwrap();
    assert_eq!(r["presence"]["platform_user_ref"], NM);
    assert_eq!(r["presence"]["handle"], "@nm");
    assert_eq!(r["presence"]["display_name"], "Night Manager");
    assert!(
        r["presence"]["token_expires_at"]
            .as_str()
            .unwrap()
            .starts_with("2027-06-1")
    );
    assert!(r.get("choices").is_none());
    let r = t
        .connector
        .validate(validate_op(config.clone(), Some(&t.token), true))
        .await
        .unwrap();
    let keys: Vec<&str> = r["choices"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["value"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["ABC", "NET", "OPS"]);
    assert_eq!(r["choices"]["projects"][0]["label"], "Project ABC");
    let r = t
        .connector
        .validate(validate_op(config.clone(), Some("wrong"), false))
        .await;
    assert_eq!(r.unwrap_err().code, ErrorCode::CredentialDead);
    for (kind, message) in [
        (
            "Cloud",
            "This is Jira Cloud. Only Jira Data Center is supported for now.",
        ),
        ("Other", "This address does not answer as Jira Data Center."),
    ] {
        t.jira.state().deployment_type = Some(kind.into());
        let e = t
            .connector
            .validate(validate_op(config.clone(), Some(&t.token), false))
            .await
            .unwrap_err();
        assert_eq!((e.code, e.message.as_str()), (ErrorCode::Invalid, message));
    }
    // A public serverInfo that says Cloud is refused without a token too.
    t.jira.state().fail(
        "GET",
        "/serverInfo",
        200,
        json!({"deploymentType": "Cloud"}),
        1,
    );
    let e = t
        .connector
        .validate(validate_op(config, None, false))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
    t.finish().await;
}

/// The project keys a probe offers, and whether it says the list was cut.
async fn offered(t: &T, search: Option<&str>) -> (Vec<String>, bool) {
    let mut op = validate_op(json!({"server_url": SERVER}), Some(&t.token), true);
    if let Some(text) = search {
        op.choices_query.insert("projects".into(), text.into());
    }
    let r = t.connector.validate(op).await.unwrap();
    let keys = r["choices"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["value"].as_str().unwrap().to_owned())
        .collect();
    (
        keys,
        r["choices_truncated"]["projects"]
            .as_bool()
            .unwrap_or(false),
    )
}

/// `count` further projects `K0001`…, beside the two the fake starts with (`NET`, `OPS`).
fn many(count: u64) -> impl FnOnce(&aurora_conformance_connector::jira_platform::FakeJira) {
    move |j| {
        for n in 1..=count {
            j.add_project(20_000 + n, &format!("K{n:04}"));
        }
    }
}

#[tokio::test]
async fn every_project_is_offered_up_to_the_ceiling() {
    // 5 000 in all: complete, and nothing says otherwise.
    let t = start(Options::default(), many(4_998)).await;
    let (keys, truncated) = offered(&t, None).await;
    assert_eq!(keys.len(), 5_000);
    assert!(!truncated);
    assert_eq!(keys.last().map(String::as_str), Some("OPS"));
    t.finish().await;
}

#[tokio::test]
async fn past_the_ceiling_the_list_says_it_was_cut_and_a_search_finds_the_rest() {
    // 5 001 in all.
    let t = start(Options::default(), many(4_999)).await;
    let (keys, truncated) = offered(&t, None).await;
    assert_eq!(keys.len(), 5_000);
    assert!(truncated);
    assert_eq!(keys[0], "K0001");
    // The last by key is the one left out; a search over the whole list finds it, by key
    // or by name, whatever the case.
    assert!(!keys.contains(&"OPS".to_owned()));
    for search in ["ops", "  Project OPS "] {
        assert_eq!(
            offered(&t, Some(search)).await,
            (vec!["OPS".to_owned()], false),
            "{search}"
        );
    }
    assert_eq!(
        offered(&t, Some("k001")).await.0,
        (10..20).map(|n| format!("K{n:04}")).collect::<Vec<_>>()
    );
    assert_eq!(offered(&t, Some("nothing like it")).await, (vec![], false));
    // A search that matches more than the ceiling says it was cut too.
    let (keys, truncated) = offered(&t, Some("project")).await;
    assert_eq!((keys.len(), truncated), (5_000, true));
    // An empty search is none.
    let (keys, truncated) = offered(&t, Some("  ")).await;
    assert_eq!((keys.len(), truncated), (5_000, true));
    t.finish().await;
}

#[tokio::test]
async fn keys_that_could_change_a_query_are_never_offered() {
    let t = start(Options::default(), |j| {
        j.add_project(30_001, "BAD\") OR project is not EMPTY");
        j.add_project(30_002, "BAD-KEY");
    })
    .await;
    assert_eq!(offered(&t, None).await.0, ["NET", "OPS"]);
    assert_eq!(offered(&t, Some("bad")).await.0, Vec::<String>::new());
    t.finish().await;
}

/// A Jira below a base path: every address keeps it.
#[tokio::test]
async fn the_base_path_is_kept() {
    let jira = aurora_conformance_connector::jira_platform::FakeJira::start().await;
    jira.add_user(NM, "JIRAUSER10100", "Night Manager");
    let token = jira.state().new_token(NM, "t", Some(100)).value;
    let mut settings: Settings =
        aurora_conformance_connector::jira_driver::settings(&format!("{}/jira", jira.uri()));
    settings.check_on_start = false;
    let connector = JiraConnector::new(settings);
    let r = connector
        .validate(validate_op(
            json!({"server_url": "https://tracker.test/jira/"}),
            Some(&token),
            false,
        ))
        .await
        .unwrap();
    assert_eq!(r["tenant_ref"], "https://tracker.test/jira");
    assert_eq!(r["tenant_label"], "tracker.test/jira");
    let paths = jira.paths().await;
    assert!(!paths.is_empty());
    assert!(
        paths.iter().all(|p| p.starts_with("/jira/rest/")),
        "{paths:?}"
    );
}

/// docs/27 §Manifest, as the core reads it.
#[test]
fn the_manifest_declares_a_tracker_with_flat_comments() {
    let m = JiraConnector::new(Settings::default()).managed().manifest();
    assert_eq!(m.package.id, "jira");
    let on = ["edits", "history", "open_spaces", "presence_dedicated"];
    let mut enabled = m.enabled_capabilities();
    enabled.retain(|c| *c != "files");
    enabled.retain(|c| *c != "addressed");
    assert_eq!(enabled, on);
    assert!(!m.has_dm());
    assert_eq!(m.addressed_reasons(), ["assigned"]);
    assert_eq!(m.limits.message_max_chars, Some(30_000));
    let doorbell = m.doorbell.clone().unwrap();
    assert_eq!(doorbell.path, "/jira/doorbell/{integration_id}/{secret}");
    assert_eq!(doorbell.secret_in, DoorbellSecretIn::Path);
    let connection = m.presence_connection().unwrap().unwrap();
    assert_eq!(
        (connection.app_id.as_str(), connection.method_id.as_str()),
        ("jira-dc", "token")
    );
    assert_eq!(connection.account_metadata, "account");
    // The core reads the presence fields strictly: one unknown key loses all of them, and
    // then `projects` could not be set.
    let fields: Vec<aurora_registry::manifest::FormField> = serde_json::from_value(
        m.presence_setup
            .pointer("/dedicated/fields")
            .unwrap()
            .clone(),
    )
    .expect("the core reads the presence fields");
    assert!(fields.iter().any(|f| f.name == "projects"));
    assert!(!m.about.setup_guide_md.unwrap().contains('§'));
}

// ------------------------------------------------------------ the receipt as a status change

fn step(id: &str, name: &str, to: &str, category: &str, fields: Value) -> JiraTransition {
    JiraTransition {
        id: id.into(),
        name: name.into(),
        to_name: to.into(),
        to_category: category.into(),
        fields,
    }
}

fn start_progress() -> JiraTransition {
    step(
        "21",
        "Start Progress",
        "In Progress",
        "indeterminate",
        json!({}),
    )
}

/// The issue as a workflow holds it: assigned, in a status of `category`, offering `steps`.
fn workflow(
    assignee: Option<&'static str>,
    status: &'static str,
    category: &'static str,
    steps: Vec<JiraTransition>,
) -> impl FnOnce(&FakeJira) {
    move |j| {
        let mut st = j.state();
        if let Some(i) = st.issue_mut(ISSUE) {
            i.assignee = assignee.map(str::to_owned);
        }
        st.workflow(ISSUE, status, category, steps);
    }
}

fn receipt(t: &T, thread: &str) -> Value {
    t.post(
        thread,
        json!({"receipt": true, "mention_speaker": {"handle": "@ann"},
            "content": {"text": "Working…"}}),
    )
}

/// The bodies of every transition request made, and how many were made.
fn moves(t: &T) -> Vec<Value> {
    t.jira
        .state()
        .requests
        .iter()
        .filter(|(m, p, _, _)| m == "POST" && p.ends_with("/transitions"))
        .map(|(_, _, _, b)| serde_json::from_str(b).unwrap_or(Value::Null))
        .collect()
}

fn status_of(t: &T) -> (String, String) {
    let st = t.jira.state();
    let i = st.issue(ISSUE).unwrap();
    (i.status.clone(), i.status_category.clone())
}

/// The receipt was a comment, as before, and nothing was moved.
async fn assert_comment(t: &T, thread: &str) {
    let r = data(&t.op("message.post", receipt(t, thread)).await);
    assert!(!r["message_ref"].as_str().unwrap().is_empty(), "{r}");
    assert!(r.get("shown_as").is_none(), "{r}");
    assert_eq!(t.comments(ISSUE).len(), 1);
    assert!(t.comments(ISSUE)[0].1.ends_with("Working…"));
}

#[tokio::test]
async fn an_assigned_issue_that_has_not_started_is_moved_to_in_progress() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    let r = data(&t.op("message.post", receipt(&t, THREAD)).await);
    assert_eq!(r["message_ref"], "");
    assert_eq!(r["shown_as"], "status");
    assert_eq!(r["thread_ref"], THREAD);
    // Exactly the transition Jira offered, nothing else, and no comment.
    assert_eq!(moves(&t), vec![json!({"transition": {"id": "21"}})]);
    assert_eq!(
        status_of(&t),
        ("In Progress".into(), "indeterminate".into())
    );
    assert!(t.comments(ISSUE).is_empty());
    t.finish().await;
}

#[tokio::test]
async fn an_issue_of_someone_else_or_nobody_gets_the_working_comment() {
    for assignee in [Some(ANN), None] {
        let t = start(
            Options::default(),
            workflow(assignee, "To Do", "new", vec![start_progress()]),
        )
        .await;
        assert_comment(&t, THREAD).await;
        assert!(moves(&t).is_empty());
        assert_eq!(status_of(&t).1, "new");
        t.finish().await;
    }
}

#[tokio::test]
async fn an_issue_already_started_or_done_is_never_moved() {
    for (status, category) in [("In Review", "indeterminate"), ("Done", "done")] {
        let t = start(
            Options::default(),
            workflow(Some(NM), status, category, vec![start_progress()]),
        )
        .await;
        assert_comment(&t, THREAD).await;
        assert!(moves(&t).is_empty());
        assert_eq!(status_of(&t).1, category);
        t.finish().await;
    }
}

#[tokio::test]
async fn no_usable_step_gets_the_working_comment() {
    let asks = step(
        "31",
        "Start Progress",
        "In Progress",
        "indeterminate",
        json!({"resolution": {"required": true, "hasDefaultValue": false}}),
    );
    for steps in [
        Vec::new(),
        vec![step("41", "Close", "Done", "done", json!({}))],
        vec![asks],
    ] {
        let t = start(
            Options::default(),
            workflow(Some(NM), "To Do", "new", steps),
        )
        .await;
        assert_comment(&t, THREAD).await;
        assert!(moves(&t).is_empty());
        t.finish().await;
    }
}

#[tokio::test]
async fn a_refused_move_gets_the_working_comment() {
    for status in [400, 403, 500] {
        let t = start(
            Options::default(),
            workflow(Some(NM), "To Do", "new", vec![start_progress()]),
        )
        .await;
        t.jira.state().fail(
            "POST",
            "/transitions",
            status,
            errors(&["no"], json!({})),
            1,
        );
        assert_comment(&t, THREAD).await;
        assert_eq!(moves(&t).len(), 1, "the move was tried once");
        assert_eq!(status_of(&t).1, "new");
        t.finish().await;
    }
}

#[tokio::test]
async fn the_step_into_in_progress_is_chosen_among_several() {
    let steps = vec![
        step("11", "Review", "In Review", "indeterminate", json!({})),
        step(
            "12",
            "Blocked",
            "Blocked",
            "indeterminate",
            json!({"x": {"required": true}}),
        ),
        step("13", "Go", "in progress", "indeterminate", json!({})),
        step(
            "21",
            "Start Progress",
            "Working",
            "indeterminate",
            json!({}),
        ),
    ];
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", steps),
    )
    .await;
    data(&t.op("message.post", receipt(&t, THREAD)).await);
    assert_eq!(moves(&t), vec![json!({"transition": {"id": "13"}})]);
    t.finish().await;

    // Without a status of that name, "Start Progress" wins; then Jira's first.
    let steps = vec![
        step("11", "Review", "In Review", "indeterminate", json!({})),
        step(
            "21",
            "start progress",
            "Working",
            "indeterminate",
            json!({}),
        ),
    ];
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", steps),
    )
    .await;
    data(&t.op("message.post", receipt(&t, THREAD)).await);
    assert_eq!(moves(&t), vec![json!({"transition": {"id": "21"}})]);
    t.finish().await;

    let steps = vec![
        step("11", "Review", "In Review", "indeterminate", json!({})),
        step("21", "Work", "Working", "indeterminate", json!({})),
    ];
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", steps),
    )
    .await;
    data(&t.op("message.post", receipt(&t, THREAD)).await);
    assert_eq!(moves(&t), vec![json!({"transition": {"id": "11"}})]);
    t.finish().await;
}

#[tokio::test]
async fn a_restricted_thread_moves_the_issue_or_keeps_its_restriction() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    let r = data(&t.op("message.post", receipt(&t, ROLE_THREAD)).await);
    assert_eq!(r["shown_as"], "status");
    assert_eq!(r["message_ref"], "");
    assert_eq!(r["thread_ref"], ROLE_THREAD);
    assert!(t.comments(ISSUE).is_empty());
    t.finish().await;

    let t = start(
        Options::default(),
        workflow(Some(ANN), "To Do", "new", vec![start_progress()]),
    )
    .await;
    let r = data(&t.op("message.post", receipt(&t, ROLE_THREAD)).await);
    assert!(r.get("shown_as").is_none());
    assert!(moves(&t).is_empty());
    assert_eq!(t.comments(ISSUE)[0].2, role());
    t.finish().await;
}

#[tokio::test]
async fn a_reclaimed_receipt_does_not_move_the_issue_twice() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    let post = receipt(&t, THREAD);
    data(&t.op("message.post", post.clone()).await);
    let again = data(
        &t.op_with("message.post", post, |o| o.maybe_sent = true)
            .await,
    );
    assert_eq!(again["shown_as"], "status");
    assert_eq!(moves(&t).len(), 1);
    assert!(t.comments(ISSUE).is_empty());
    t.finish().await;
}

#[tokio::test]
async fn a_status_change_of_another_account_is_not_taken_for_ours() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    // Ann started it herself: the change in the history is not the agent's.
    t.jira.state().transition(ISSUE, ANN, "21");
    let post = receipt(&t, THREAD);
    let r = data(
        &t.op_with("message.post", post, |o| o.maybe_sent = true)
            .await,
    );
    assert!(r.get("shown_as").is_none(), "{r}");
    assert!(moves(&t).is_empty());
    assert_eq!(t.comments(ISSUE).len(), 1);
    t.finish().await;
}

#[tokio::test]
async fn a_post_that_is_not_a_receipt_never_moves_anything() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    let r = data(&t.op("message.post", t.post(THREAD, json!({}))).await);
    assert!(r.get("shown_as").is_none());
    assert!(moves(&t).is_empty());
    assert_eq!(status_of(&t).1, "new");
    assert_eq!(t.comments(ISSUE).len(), 1);
    t.finish().await;
}

// ------------------------------------------------------------ the receipt, round 2 (SEC-209)

/// A fallback comment whose answer was lost is found again by its mark: the redelivery answers
/// that comment and never also moves the issue, whatever Jira allows by then.
#[tokio::test]
async fn a_redelivered_receipt_that_commented_is_answered_by_its_comment_and_not_moved() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    // The issue could not be read, so the first try commented.
    t.jira.state().fail(
        "GET",
        "fields=assignee,status",
        500,
        errors(&["no"], json!({})),
        1,
    );
    let marker = Uuid::now_v7().to_string();
    let mut post = receipt(&t, THREAD);
    post["op_marker"] = json!(marker);
    let first = data(&t.op("message.post", post.clone()).await);
    assert!(first.get("shown_as").is_none(), "{first}");
    assert_eq!(t.comments(ISSUE).len(), 1);
    // Delivered again, the issue now readable and movable.
    let again = data(
        &t.op_with("message.post", post, |o| o.maybe_sent = true)
            .await,
    );
    assert_eq!(again, first);
    assert!(moves(&t).is_empty());
    assert_eq!(status_of(&t).1, "new");
    assert_eq!(t.comments(ISSUE).len(), 1);
    t.finish().await;
}

/// The move was made and its answer lost (longer than Jira's timeout): the receipt is shown,
/// not commented as well.
#[tokio::test]
async fn a_move_whose_answer_was_lost_is_found_and_not_commented() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    t.jira.state().delays.push((
        "POST".into(),
        "/transitions".into(),
        std::time::Duration::from_secs(33),
    ));
    let r = data(&t.op("message.post", receipt(&t, THREAD)).await);
    assert_eq!(r["shown_as"], "status");
    assert_eq!(moves(&t).len(), 1);
    assert!(t.comments(ISSUE).is_empty());
    t.finish().await;
}

/// When it cannot be told either, the operation is tried again, not commented: the retry decides.
#[tokio::test]
async fn a_move_that_may_have_been_made_is_retried_not_commented() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    {
        let mut st = t.jira.state();
        st.delays.push((
            "POST".into(),
            "/transitions".into(),
            std::time::Duration::from_secs(33),
        ));
        st.fail(
            "GET",
            "expand=changelog",
            500,
            errors(&["no"], json!({})),
            1,
        );
    }
    // The core retries the same operation (same id, so the same creation time) with a higher
    // attempt; a fresh id made about 30 s later would put the move outside its time window.
    let id = Uuid::now_v7();
    let mut post = receipt(&t, THREAD);
    post["op_marker"] = json!(id.to_string());
    let r = t
        .op_with("message.post", post.clone(), |o| o.op_id = id)
        .await;
    assert_eq!(failed(&r), ErrorCode::Unavailable);
    assert!(t.comments(ISSUE).is_empty());
    let again = data(
        &t.op_with("message.post", post, |o| {
            o.op_id = id;
            o.attempt = 2;
        })
        .await,
    );
    assert_eq!(again["shown_as"], "status");
    assert_eq!(moves(&t).len(), 1);
    assert!(t.comments(ISSUE).is_empty());
    t.finish().await;
}

/// The core reschedules an `unavailable` op with a higher `attempt` and no `maybe_sent`: a
/// fallback comment whose POST timed out is found again and the issue is not moved after it.
#[tokio::test]
async fn a_timed_out_fallback_comment_is_not_followed_by_a_move_on_the_retry() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    {
        let mut st = t.jira.state();
        // The issue cannot be read, so the first try comments; that POST then times out.
        st.fail(
            "GET",
            "fields=assignee,status",
            500,
            errors(&["no"], json!({})),
            1,
        );
        st.delays.push((
            "POST".into(),
            "/comment".into(),
            std::time::Duration::from_secs(33),
        ));
    }
    let marker = Uuid::now_v7().to_string();
    let mut post = receipt(&t, THREAD);
    post["op_marker"] = json!(marker);
    let r = t.op("message.post", post.clone()).await;
    assert_eq!(failed(&r), ErrorCode::Unavailable);
    assert_eq!(t.comments(ISSUE).len(), 1, "Jira made the comment");
    let again = data(&t.op_with("message.post", post, |o| o.attempt = 2).await);
    assert!(again.get("shown_as").is_none(), "{again}");
    assert!(moves(&t).is_empty());
    assert_eq!(status_of(&t).1, "new");
    assert_eq!(t.comments(ISSUE).len(), 1);
    t.finish().await;
}

/// Any success status is a move, not only `204`.
#[tokio::test]
async fn a_200_answer_to_the_move_is_a_move() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    t.jira.state().transition_ok = Some(200);
    let r = data(&t.op("message.post", receipt(&t, THREAD)).await);
    assert_eq!(r["shown_as"], "status");
    assert!(t.comments(ISSUE).is_empty());
    t.finish().await;
}

/// A move an earlier turn made is not this operation's: the redelivery posts the comment.
#[tokio::test]
async fn an_earlier_turns_move_is_not_taken_for_this_ones() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    {
        let mut st = t.jira.state();
        st.transition(ISSUE, NM, "21");
        st.issue_mut(ISSUE).unwrap().histories[0].created -= chrono::Duration::minutes(10);
    }
    let r = data(
        &t.op_with("message.post", receipt(&t, THREAD), |o| o.maybe_sent = true)
            .await,
    );
    assert!(r.get("shown_as").is_none(), "{r}");
    assert!(moves(&t).is_empty());
    assert_eq!(t.comments(ISSUE).len(), 1);
    t.finish().await;
}

/// Another change of status after ours (an automation) does not make a retry comment as well.
#[tokio::test]
async fn a_later_status_change_does_not_hide_our_move() {
    let t = start(
        Options::default(),
        workflow(Some(NM), "To Do", "new", vec![start_progress()]),
    )
    .await;
    let post = receipt(&t, THREAD);
    data(&t.op("message.post", post.clone()).await);
    {
        let mut st = t.jira.state();
        st.workflow(
            ISSUE,
            "In Progress",
            "indeterminate",
            vec![step("99", "Finish", "Done", "done", json!({}))],
        );
        st.transition(ISSUE, ANN, "99");
    }
    let again = data(
        &t.op_with("message.post", post, |o| o.maybe_sent = true)
            .await,
    );
    assert_eq!(again["shown_as"], "status");
    assert_eq!(moves(&t).len(), 1);
    assert!(t.comments(ISSUE).is_empty());
    t.finish().await;
}
