//! docs/18 §GitLab connector: notes and posting (SEC-177 `reply_to`), history, reactions,
//! files, lookups and error mapping.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

mod support;

use aurora_connector_gitlab::refs::ThreadRef;
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use support::*;

const THREAD: &str = "Issue:501";

/// A person's comment and its message ref.
fn comment(t: &T, item: u64, body: &str) -> (u64, String) {
    let (note, discussion) = t.gl.state().comment(item, ANN, body);
    (note, format!("Issue:{item}:note:{note}:{discussion}"))
}

#[tokio::test]
async fn an_answer_replies_in_the_discussion_of_the_tag() {
    let t = start(Options::default(), |_| {}).await;
    let (note, tag) = comment(&t, ISSUE, "@nm help");
    t.settle().await;
    let r = t
        .op(
            "message.post",
            t.post(
                THREAD,
                json!({"reply_to": tag, "mention_speaker": {"handle": "@ann"}}),
            ),
        )
        .await;
    let sent = data(&r);
    let discussion = tag.rsplit(':').next().unwrap();
    assert_eq!(sent["thread_ref"], THREAD);
    let notes = t.notes(ISSUE);
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[1].0, discussion, "the same discussion");
    assert_eq!(notes[1].1, NM);
    // A reply names nobody first; the invisible marker ends it.
    assert!(
        notes[1].2.starts_with("the answer\n\n<!-- aurora-op:"),
        "{}",
        notes[1].2
    );
    let reference = sent["message_ref"].as_str().unwrap();
    assert!(reference.ends_with(discussion));
    assert!(
        !reference.contains(&format!(":note:{note}:")),
        "the reply's own note"
    );
    assert_eq!(notes[0].2, "@nm help", "the tag is untouched");
    t.finish().await;
}

#[tokio::test]
async fn a_post_without_a_discussion_is_a_new_comment_that_names_the_speaker() {
    let t = start(Options::default(), |_| {}).await;
    for extra in [
        // A tag in the description, and an `item.addressed` (reply_to is the item).
        json!({"reply_to": THREAD, "mention_speaker": {"handle": "@ann"}}),
        // A doorless post.
        json!({"mention_speaker": {"handle": "@ann"}}),
    ] {
        let r = t.op("message.post", t.post(THREAD, extra)).await;
        let reference = data(&r)["message_ref"].as_str().unwrap().to_owned();
        let notes = t.notes(ISSUE);
        let (discussion, author, body) = notes.last().unwrap().clone();
        assert_eq!(author, NM);
        assert!(body.starts_with("@ann\n\nthe answer"), "{body}");
        assert!(reference.starts_with("Issue:501:note:") && reference.ends_with(&discussion));
    }
    // A speaker handle that is no user's name is not written.
    for handle in [
        "@all",
        "@here",
        "@acme/sub",
        "ann",
        "@ann @bob",
        "@ann\n/close",
    ] {
        let r = t
            .op(
                "message.post",
                t.post(THREAD, json!({"mention_speaker": {"handle": handle}})),
            )
            .await;
        data(&r);
        assert!(
            t.notes(ISSUE).last().unwrap().2.starts_with("the answer"),
            "{handle}"
        );
    }
    t.finish().await;
}

#[tokio::test]
async fn a_reply_can_never_land_in_another_item() {
    let t = start(Options::default(), |_| {}).await;
    let (_, mine) = comment(&t, ISSUE, "here");
    let (_, other) = comment(&t, OTHER, "there");
    let other_discussion = other.rsplit(':').next().unwrap().to_owned();
    let (note, _) = comment(&t, ISSUE, "again");
    let gone = {
        let (n, reference) = comment(&t, ISSUE, "will be deleted");
        t.gl.state()
            .discussions
            .retain(|d| d.notes.iter().all(|x| x.id != n));
        reference
    };
    let before = (t.notes(ISSUE), t.notes(OTHER));
    for reply_to in [
        // Another item's message, and the item itself of another thread.
        other.clone(),
        "Issue:502".to_owned(),
        // This thread's name with the other item's discussion, or a note of another discussion.
        format!("{THREAD}:note:{note}:{other_discussion}"),
        format!("{THREAD}:note:1:{}", mine.rsplit(':').next().unwrap()),
        // A deleted comment, and nonsense.
        gone,
        format!("{THREAD}:note:1:../../9/notes"),
    ] {
        let r = t
            .op(
                "message.post",
                t.post(THREAD, json!({"reply_to": reply_to})),
            )
            .await;
        assert_eq!(failed(&r), ErrorCode::Invalid, "{reply_to}");
    }
    assert_eq!(
        (t.notes(ISSUE), t.notes(OTHER)),
        before,
        "nothing was posted"
    );
    // A space that is not the item's project is refused too.
    let mut elsewhere = t.post(THREAD, json!({}));
    elsewhere["target"]["space_ref"] = json!("7999");
    assert_eq!(
        failed(&t.op("message.post", elsewhere).await),
        ErrorCode::Invalid
    );
    // Nobody but the agent's own account posts.
    let mut shared = t.post(THREAD, json!({}));
    shared["sender"] = json!("shared");
    assert_eq!(
        failed(&t.op("message.post", shared).await),
        ErrorCode::Invalid
    );
    let private = t.post(THREAD, json!({"ephemeral_to": ANN.to_string()}));
    assert_eq!(
        failed(&t.op("message.post", private).await),
        ErrorCode::Invalid
    );
    assert_eq!(t.notes(ISSUE), before.0);
    t.finish().await;
}

#[tokio::test]
async fn a_reclaimed_post_finds_its_marker_and_is_not_posted_twice() {
    let t = start(Options::default(), |_| {}).await;
    let mut payload = t.post(THREAD, json!({}));
    payload["op_marker"] = json!("018f-marker");
    let first = data(&t.op("message.post", payload.clone()).await);
    // A person's copy of the marker is not the agent's post.
    t.gl.state()
        .comment(ISSUE, ANN, "<!-- aurora-op:018f-other -->");
    let again = data(
        &t.op_with("message.post", payload.clone(), |o| {
            o.maybe_sent = true;
            o.attempt = 2;
        })
        .await,
    );
    assert_eq!(first, again);
    assert_eq!(t.notes(ISSUE).len(), 2);
    let mut other = payload;
    other["op_marker"] = json!("018f-other");
    data(
        &t.op_with("message.post", other, |o| o.maybe_sent = true)
            .await,
    );
    assert_eq!(t.notes(ISSUE).len(), 3);
    t.finish().await;
}

#[tokio::test]
async fn an_agents_comment_can_neither_act_nor_ping_a_crowd() {
    let t = start(Options::default(), |_| {}).await;
    let content = "/merge\n@all @acme @acme/sub @nobody @bob hi @ann\n\n```\n/close @all\n```";
    let posting = |t: &T| {
        t.post(
            THREAD,
            json!({"content": {"text": content}, "mention_speaker": {"handle": "@ann"}}),
        )
    };
    data(&t.op("message.post", posting(&t)).await);
    let body = t.notes(ISSUE).pop().unwrap().2;
    assert!(
        body.starts_with(
            "@ann\n\n\u{200B}/merge\n`@all` `@acme` `@acme/sub` `@nobody` @bob hi @ann\n\n\
             ```\n/close @all\n```"
        ),
        "{body}"
    );
    // The lookup fails: only the speaker stays live.
    t.gl.state().lookup_broken = true;
    let content = "ping @ci and @ann";
    let r = t
        .op(
            "message.post",
            t.post(
                THREAD,
                json!({"content": {"text": content}, "mention_speaker": {"handle": "@ann"}}),
            ),
        )
        .await;
    data(&r);
    assert!(
        t.notes(ISSUE)
            .pop()
            .unwrap()
            .2
            .contains("ping `@ci` and @ann")
    );
    // An edit is rendered the same way.
    let reference = data(&r)["message_ref"].clone();
    data(
        &t.op(
            "message.update",
            json!({"space_ref": PROJECT.to_string(), "message_ref": reference,
                   "sender": {"presence_id": t.presence},
                   "content": {"text": "/close @all"}}),
        )
        .await,
    );
    assert_eq!(t.notes(ISSUE).pop().unwrap().2, "\u{200B}/close `@all`");
    data(
        &t.op(
            "message.delete",
            json!({"space_ref": PROJECT.to_string(), "message_ref": reference,
                   "sender": {"presence_id": t.presence}}),
        )
        .await,
    );
    assert_eq!(t.notes(ISSUE).len(), 1);
    // The item's description is not the agent's to change.
    let r = t
        .op(
            "message.update",
            json!({"space_ref": PROJECT.to_string(), "message_ref": THREAD,
                   "sender": {"presence_id": t.presence}, "content": {"text": "x"}}),
        )
        .await;
    assert_eq!(failed(&r), ErrorCode::Invalid);
    t.finish().await;
}

#[tokio::test]
async fn reactions_go_on_the_note_or_the_item() {
    let t = start(Options::default(), |_| {}).await;
    let (note, tag) = comment(&t, ISSUE, "look");
    let react = |kind: &'static str, message: &str, emoji: &str| {
        let payload = json!({"space_ref": PROJECT.to_string(), "message_ref": message,
                             "sender": {"presence_id": t.presence}, "emoji": emoji});
        t.op(kind, payload)
    };
    let awards = || -> (Vec<String>, Vec<String>) {
        let st = t.gl.state();
        let on_note = st
            .notes_of(ISSUE)
            .into_iter()
            .filter(|(_, n)| n.id == note)
            .flat_map(|(_, n)| n.awards.into_iter().map(|a| a.1))
            .collect();
        let on_item = st
            .item(ISSUE)
            .map(|i| i.awards.iter().map(|a| a.1.clone()).collect())
            .unwrap_or_default();
        (on_note, on_item)
    };
    data(&react("reaction.add", &tag, "eyes").await);
    // Awarding twice is the reaction being there.
    data(&react("reaction.add", &tag, "eyes").await);
    data(&react("reaction.add", &tag, "speak_no_evil").await);
    data(&react("reaction.add", THREAD, "eyes").await);
    assert_eq!(awards().0, ["eyes", "speak_no_evil"]);
    assert_eq!(awards().1, ["eyes"]);
    data(&react("reaction.remove", &tag, "eyes").await);
    data(&react("reaction.remove", THREAD, "eyes").await);
    data(&react("reaction.remove", THREAD, "eyes").await);
    assert_eq!(awards(), (vec!["speak_no_evil".into()], vec![]));
    assert_eq!(
        failed(&react("reaction.add", &tag, "thumbsup").await),
        ErrorCode::Invalid
    );
    t.finish().await;
}

#[tokio::test]
async fn history_starts_with_the_description_and_goes_on_after_a_message() {
    let t = start(Options::default(), |_| {}).await;
    let mut refs = Vec::new();
    for n in 0..30 {
        refs.push(comment(&t, ISSUE, &format!("comment {n}")).1);
    }
    {
        let mut st = t.gl.state();
        let system = st.discussions[3].notes[0].id;
        for d in &mut st.discussions {
            for n in &mut d.notes {
                n.system = n.id == system;
            }
        }
        st.comment(OTHER, ANN, "another item");
    }
    let read = |extra: Value| {
        let mut payload =
            json!({"space_ref": PROJECT.to_string(), "thread_ref": THREAD, "limit": 50});
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            payload[k] = v;
        }
        let t = &t;
        async move {
            let r = t.op("history.read", payload).await;
            serde_json::from_value::<HistoryResult>(data(&r))
                .unwrap()
                .messages
        }
    };
    let all = read(json!({})).await;
    assert_eq!(all.len(), 20, "the core's cap");
    assert_eq!(all[0].message_ref, THREAD);
    assert_eq!(
        all[0].text,
        "Issue #1: Disk full on node 12\n\nplain description"
    );
    assert_eq!(all[0].author.handle.as_deref(), Some("@ann"));
    let texts: Vec<_> = all[1..].iter().map(|m| m.text.clone()).collect();
    assert_eq!(texts.first().map(String::as_str), Some("comment 11"));
    assert_eq!(texts.last().map(String::as_str), Some("comment 29"));
    assert!(all.windows(2).all(|w| w[0].at <= w[1].at), "oldest first");
    // After: no description, only what follows, the newest 20.
    let after = read(json!({"after": refs[25]})).await;
    assert_eq!(
        after
            .iter()
            .map(|m| m.message_ref.clone())
            .collect::<Vec<_>>(),
        refs[26..].to_vec()
    );
    // The system note (comment 3) is never read.
    let early = read(json!({"after": refs[1], "before": refs[6]})).await;
    let texts: Vec<_> = early.iter().map(|m| m.text.clone()).collect();
    assert_eq!(texts, ["comment 2", "comment 4", "comment 5"]);
    // After the item itself: every comment, no description.
    assert_eq!(read(json!({"after": THREAD})).await.len(), 20);
    // An unknown `after`: the newest, without the description.
    let unknown = read(json!({"after": "Issue:501:note:5:abc"})).await;
    assert_eq!(unknown.len(), 20);
    assert!(unknown.iter().all(|m| m.message_ref != THREAD));
    // A tag in the description has nothing before it.
    assert_eq!(read(json!({"before": THREAD})).await.len(), 1);
    // The refs are those of the events.
    assert!(all.iter().skip(1).all(|m| refs.contains(&m.message_ref)));
    t.finish().await;
}

#[tokio::test]
async fn a_thread_it_has_not_seen_is_found_through_graphql() {
    let t = start(Options::default(), |_| {}).await;
    for thread in [THREAD, "MergeRequest:601", "WorkItem:501"] {
        assert!(ThreadRef::parse(thread).is_some());
        let r = t.op("message.post", t.post(thread, json!({}))).await;
        data(&r);
    }
    assert_eq!(t.notes(ISSUE).len(), 2);
    assert_eq!(t.notes(MR).len(), 1);
    let graphql =
        t.gl.state()
            .requests
            .iter()
            .filter(|(_, p, _)| p == "/api/graphql")
            .count();
    assert_eq!(graphql, 3);
    // An item GitLab does not know.
    let r = t.op("message.post", t.post("Issue:999", json!({}))).await;
    assert_eq!(failed(&r), ErrorCode::NotFound);
    t.finish().await;
}

#[tokio::test]
async fn files_go_up_to_the_project_and_come_down_from_it() {
    let t = start(Options::default(), |_| {}).await;
    let attachment = t.h.core.add_attachment("a b.txt", "text/plain", b"hello");
    let r = t
        .queued(
            "message.post",
            t.post(
                THREAD,
                json!({"files": [{"attachment_id": attachment, "name": "a b @all.txt",
                                   "download_url": "x"}]}),
            ),
        )
        .await;
    data(&r);
    let body = t.notes(ISSUE).pop().unwrap().2;
    assert!(body.contains("](/uploads/"), "{body}");
    assert!(!body.contains("[a b @all.txt]"), "{body}");
    let (secret, name) = {
        let st = t.gl.state();
        let ((project, secret, name), bytes) = st.uploads.iter().next().unwrap();
        assert_eq!((*project, bytes.as_slice()), (PROJECT, &b"hello"[..]));
        (secret.clone(), name.clone())
    };
    // An inbound note's upload is a file of the event, fetched through the project route.
    t.gl.state().comment(
        ISSUE,
        ANN,
        &format!("@nm see [log](/uploads/{secret}/{name})"),
    );
    t.settle().await;
    let file = message(t.events().last().unwrap()).files[0].clone();
    assert_eq!(file.reference, format!("upload:7001:{secret}:{name}"));
    let r = t
        .queued(
            "file.fetch",
            json!({"file_ref": file.reference, "max_bytes": 100}),
        )
        .await;
    assert!(data(&r)["attachment_id"].is_string());
    assert_eq!(
        t.h.core.uploads().last().map(|u| u.bytes.clone()),
        Some(b"hello".to_vec())
    );
    let r = t
        .op(
            "file.fetch",
            json!({"file_ref": file.reference, "max_bytes": 3}),
        )
        .await;
    assert_eq!(failed(&r), ErrorCode::TooLarge);
    let r = t
        .op(
            "file.fetch",
            json!({"file_ref": "upload:7001:zz:x", "max_bytes": 3}),
        )
        .await;
    assert_eq!(failed(&r), ErrorCode::Invalid);
    t.finish().await;
}

/// An operation that names no presence is no one's to answer: no other account reads for it.
#[tokio::test]
async fn a_read_without_a_presence_is_refused() {
    let t = start(Options::default(), |_| {}).await;
    let before = t.gl.state().requests.len();
    for (kind, payload) in [
        (
            "history.read",
            json!({"space_ref": PROJECT.to_string(), "thread_ref": THREAD, "limit": 5}),
        ),
        ("user.lookup", json!({"query": "@ci"})),
        (
            "file.fetch",
            json!({"file_ref": "upload:7001:0123456789abcdef:a.txt", "max_bytes": 10}),
        ),
    ] {
        let r = t.op_with(kind, payload, |o| o.presence_id = None).await;
        assert_eq!(failed(&r), ErrorCode::Invalid, "{kind}");
    }
    assert_eq!(t.gl.state().requests.len(), before, "nothing was read");
    t.finish().await;
}

/// A paused account (the core serves it no token: a disabled presence) does nothing.
#[tokio::test]
async fn a_paused_account_runs_no_operation() {
    let t = start(Options::default(), |_| {}).await;
    t.account().unwrap().state.lock().unwrap().paused = true;
    let before = t.gl.state().requests.len();
    for (kind, payload) in [
        ("message.post", t.post(THREAD, json!({}))),
        ("user.lookup", json!({"query": "@ci"})),
        (
            "history.read",
            json!({"space_ref": PROJECT.to_string(), "thread_ref": THREAD, "limit": 5}),
        ),
    ] {
        let r = t.op(kind, payload).await;
        assert_eq!(failed(&r), ErrorCode::Unavailable, "{kind}");
    }
    assert_eq!(t.gl.state().requests.len(), before, "nothing was asked");
    t.finish().await;
}

/// The account may be allowed to change other people's notes; the connector changes only its
/// own.
#[tokio::test]
async fn only_the_agents_own_note_is_edited_or_deleted() {
    let t = start(Options::default(), |_| {}).await;
    let (_, theirs) = comment(&t, ISSUE, "mine, says ann");
    for (kind, payload) in [
        (
            "message.update",
            json!({"space_ref": PROJECT.to_string(), "message_ref": theirs,
                   "sender": {"presence_id": t.presence}, "content": {"text": "changed"}}),
        ),
        (
            "message.delete",
            json!({"space_ref": PROJECT.to_string(), "message_ref": theirs,
                   "sender": {"presence_id": t.presence}}),
        ),
    ] {
        assert_eq!(
            failed(&t.op(kind, payload).await),
            ErrorCode::Forbidden,
            "{kind}"
        );
    }
    assert_eq!(t.notes(ISSUE)[0].2, "mine, says ann");
    t.finish().await;
}

#[tokio::test]
async fn lookups_unsupported_operations_and_deprovision() {
    let t = start(Options::default(), |_| {}).await;
    for payload in [json!({"user_ref": CI.to_string()}), json!({"query": "@ci"})] {
        let r = t.op("user.lookup", payload).await;
        let users: UsersResult = serde_json::from_value(data(&r)).unwrap();
        assert_eq!(users.users.len(), 1);
        assert_eq!(users.users[0].handle, "@ci");
        assert!(users.users[0].is_bot);
        assert!(users.users[0].email.is_none() && !users.users[0].email_verified);
    }
    // A group is no user.
    let r = t.op("user.lookup", json!({"query": "acme"})).await;
    assert_eq!(data(&r)["users"], json!([]));
    for (kind, payload) in [
        ("spaces.list", json!({"limit": 5})),
        ("space.members", json!({"space_ref": "7001"})),
        (
            "presence.provision",
            json!({"agent": {"handle": "a", "name": "A"}}),
        ),
        (
            "status.set",
            json!({"space_ref": "7001", "sender": {"presence_id": t.presence}}),
        ),
    ] {
        assert_eq!(
            failed(&t.op(kind, payload).await),
            ErrorCode::Unsupported,
            "{kind}"
        );
    }
    // Deprovision touches nothing on GitLab.
    let before = t.gl.state().requests.len();
    let r = t
        .op_with("presence.deprovision", json!({}), |o| {
            o.integration_id = None
        })
        .await;
    data(&r);
    assert_eq!(t.gl.state().requests.len(), before);
    t.finish().await;
}

/// The issue's internal conversation.
const INTERNAL: &str = "Issue:501#internal";

/// The texts `history.read` gives for the issue.
async fn history_texts(t: &T, extra: Value) -> Vec<String> {
    let mut payload = json!({"space_ref": PROJECT.to_string(), "thread_ref": THREAD, "limit": 20});
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        payload[k] = v;
    }
    let r = t.op("history.read", payload).await;
    serde_json::from_value::<HistoryResult>(data(&r))
        .unwrap()
        .messages
        .into_iter()
        .map(|m| m.text)
        .collect()
}

/// An internal note is read only for a tag that is itself internal: what a public tag gets as
/// context is answered in public.
#[tokio::test]
async fn internal_notes_are_context_only_for_an_internal_tag() {
    let t = start(Options::default(), |_| {}).await;
    let (_, public) = comment(&t, ISSUE, "public question");
    let internal_tag = {
        let mut st = t.gl.state();
        st.comment_internal(ISSUE, ANN, "the password is swordfish");
        let (note, discussion) = st.comment_internal(ISSUE, ANN, "and privately?");
        format!("{INTERNAL}:note:{note}:{discussion}")
    };
    let (_, later) = comment(&t, ISSUE, "any news?");
    for extra in [
        json!({"before": later}),
        json!({}),
        json!({"after": public}),
        json!({"after": public, "before": later}),
        // A tag that cannot be found proves nothing about who may read the answer.
        json!({"before": "Issue:501:note:5:abc"}),
        json!({"before": THREAD}),
        json!({"before": internal_tag}),
        // In the internal conversation too, only an internal tag brings internal notes.
        json!({"thread_ref": INTERNAL}),
    ] {
        let texts = history_texts(&t, extra.clone()).await;
        assert!(
            !texts
                .iter()
                .any(|x| x.contains("swordfish") || x.contains("privately")),
            "{extra}: {texts:?}"
        );
    }
    // The internal tag's own context includes what is internal.
    let extra = json!({"thread_ref": INTERNAL, "before": internal_tag});
    let texts = history_texts(&t, extra).await;
    assert!(texts.iter().any(|x| x.contains("swordfish")), "{texts:?}");
    assert!(texts.iter().any(|x| x == "public question"), "{texts:?}");
    t.finish().await;
}

/// A reply to an internal tag asks to be internal; it does not count on GitLab giving it the
/// discussion's visibility.
#[tokio::test]
async fn a_reply_to_an_internal_tag_asks_to_be_internal() {
    let t = start(Options::default(), |_| {}).await;
    let (_, public) = comment(&t, ISSUE, "public");
    let (secret, discussion) = t.gl.state().comment_internal(ISSUE, ANN, "internal");
    let internal = format!("{INTERNAL}:note:{secret}:{discussion}");
    for (thread, reply_to, wanted) in [(INTERNAL, internal, Some(true)), (THREAD, public, None)] {
        data(
            &t.op(
                "message.post",
                t.post(thread, json!({"reply_to": reply_to})),
            )
            .await,
        );
        let st = t.gl.state();
        let newest = st.notes_of(ISSUE).pop().unwrap().1;
        assert_eq!(newest.author, NM);
        assert_eq!(newest.asked_internal, wanted, "{reply_to}");
        assert_eq!(newest.internal, wanted == Some(true));
    }
    t.finish().await;
}

/// The connector does not take it on trust: a note that was to be internal and is not is taken
/// back, and the post fails. This is every post of an internal conversation, the "working"
/// placeholder, the failure line and the frozen line among them.
#[tokio::test]
async fn a_note_gitlab_did_not_keep_internal_is_deleted() {
    let t = start(Options::default(), |_| {}).await;
    let (secret, discussion) = t.gl.state().comment_internal(ISSUE, ANN, "internal");
    let tag = format!("{INTERNAL}:note:{secret}:{discussion}");
    t.gl.state().ignores_internal = true;
    let before = t.notes(ISSUE);
    for extra in [json!({"reply_to": tag}), json!({})] {
        let r = t.op("message.post", t.post(INTERNAL, extra.clone())).await;
        assert_eq!(failed(&r), ErrorCode::Forbidden, "{extra}");
        assert_eq!(t.notes(ISSUE), before, "{extra}: nothing is left");
    }
    t.finish().await;
}

/// An edit through the internal conversation changes only an internal note: the new text (the
/// answer or the failure line over the placeholder) is for those readers alone.
#[tokio::test]
async fn a_public_note_is_not_edited_through_the_internal_thread() {
    let t = start(Options::default(), |_| {}).await;
    let posted = data(&t.op("message.post", t.post(THREAD, json!({}))).await);
    let public = posted["message_ref"].as_str().unwrap().to_owned();
    let through = public.replacen(THREAD, INTERNAL, 1);
    let before = t.notes(ISSUE);
    for (kind, payload) in [
        (
            "message.update",
            json!({"space_ref": PROJECT.to_string(), "message_ref": through,
                   "sender": {"presence_id": t.presence}, "content": {"text": "internal text"}}),
        ),
        (
            "message.delete",
            json!({"space_ref": PROJECT.to_string(), "message_ref": through,
                   "sender": {"presence_id": t.presence}}),
        ),
    ] {
        assert_eq!(
            failed(&t.op(kind, payload).await),
            ErrorCode::Forbidden,
            "{kind}"
        );
    }
    assert_eq!(t.notes(ISSUE), before);
    // The internal conversation's own note is edited as ever.
    let posted = data(&t.op("message.post", t.post(INTERNAL, json!({}))).await);
    let r = t
        .op(
            "message.update",
            json!({"space_ref": PROJECT.to_string(), "message_ref": posted["message_ref"],
                   "sender": {"presence_id": t.presence}, "content": {"text": "done"}}),
        )
        .await;
    data(&r);
    let newest = t.gl.state().notes_of(ISSUE).pop().unwrap().1;
    assert!(newest.internal && newest.body.starts_with("done"));
    t.finish().await;
}

/// A tag whose discussion was not found: the reply to an internal one is a new internal note,
/// and nothing else is ever posted as a reply to such a reference.
#[tokio::test]
async fn a_reply_without_a_known_discussion_is_internal_or_refused() {
    let t = start(Options::default(), |_| {}).await;
    let (secret, hidden) = {
        let mut st = t.gl.state();
        let (note, discussion) = st.comment_internal(ISSUE, ANN, "@nm quietly?");
        st.hidden_discussions.insert(discussion.clone());
        (note, discussion)
    };
    t.settle().await;
    let tag = message(&t.events()[0]).message_ref;
    assert_eq!(
        tag,
        format!("{INTERNAL}:note:{secret}:unknown"),
        "not the item"
    );
    let r = t
        .op(
            "message.post",
            t.post(
                INTERNAL,
                json!({"reply_to": tag, "mention_speaker": {"handle": "@ann"}}),
            ),
        )
        .await;
    data(&r);
    let (discussion, newest) = t.gl.state().notes_of(ISSUE).pop().unwrap();
    assert_ne!(discussion, hidden);
    assert!(newest.internal && newest.asked_internal == Some(true));
    assert!(newest.body.starts_with("@ann\n\n"), "{}", newest.body);
    // A public note, or one that cannot be read, behind such a reference: refused.
    let (public, _) = t.gl.state().comment(ISSUE, ANN, "public");
    let before = t.notes(ISSUE);
    for note in [public, 999_999] {
        let reply_to = format!("{THREAD}:note:{note}:unknown");
        let r = t
            .op(
                "message.post",
                t.post(THREAD, json!({"reply_to": reply_to})),
            )
            .await;
        assert_eq!(failed(&r), ErrorCode::Invalid, "{reply_to}");
    }
    assert_eq!(t.notes(ISSUE), before);
    t.finish().await;
}

#[tokio::test]
async fn gitlabs_answers_become_the_neutral_errors() {
    let t = start(Options::default(), |_| {}).await;
    for (status, code) in [
        (403, ErrorCode::Forbidden),
        (404, ErrorCode::NotFound),
        (413, ErrorCode::TooLarge),
        (429, ErrorCode::RateLimited),
        (500, ErrorCode::Unavailable),
    ] {
        t.gl.state()
            .failures
            .push(("POST".into(), "/notes".into(), status, 1));
        let r = t.op("message.post", t.post(THREAD, json!({}))).await;
        let e = r.error.clone().unwrap();
        assert_eq!(e.code, code, "{status}");
        assert!(
            !e.message.contains("injected"),
            "GitLab's text is not echoed"
        );
        assert!(!e.message.contains(&t.token));
    }
    for v in t.gl.state().tokens.values_mut() {
        v.active = false;
    }
    let r = t.op("message.post", t.post(THREAD, json!({}))).await;
    assert_eq!(failed(&r), ErrorCode::CredentialDead);
    t.finish().await;
}
