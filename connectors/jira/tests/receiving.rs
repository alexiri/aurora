//! docs/18 §Jira connector: the searches and what they become, sent only once the core has
//! decided; the doorbell and the request budget. The fixtures are those of
//! `aurora_conformance_connector::jira_platform`.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

mod support;

use std::time::Duration;

use aurora_conformance_connector::fake_core::eventually;
use aurora_conformance_connector::jira_driver::SECRET;
use aurora_conformance_connector::jira_platform::{ChangeItem, SERVER};
use aurora_protocol::connector::*;
use chrono::Utc;
use serde_json::{Value, json};
use support::*;
use uuid::Uuid;

fn ids(events: &[InboundEvent]) -> Vec<&str> {
    events.iter().map(|e| e.event_id.as_str()).collect()
}

/// (FIX-322, C-1235) A mention in a comment, in a restricted comment and in a description
/// each say which issue and, for a comment, which comment and who may read it.
#[tokio::test]
async fn a_tag_says_which_issue_and_comment_it_is_in() {
    let t = start(Options::default(), |_| {}).await;
    let (open, secret) = {
        let mut st = t.jira.state();
        let open = st.comment(ISSUE, ANN, "[~nm] look");
        let secret = st.comment_visible(ISSUE, ANN, "[~nm] quietly", Some(("role", ROLE)));
        st.create_issue_now(503, "OPS-3", PROJECT, "for [~nm]", ANN, None);
        (open, secret)
    };
    t.poll().await;
    let events = t.events();
    let of = |words: &str| {
        events
            .iter()
            .map(message)
            .find(|m| m.text.ends_with(words))
            .unwrap_or_else(|| panic!("{words}: {events:?}"))
            .location
            .expect("a location")
    };
    let id = |name: &str, value: &str| LocationId {
        name: name.into(),
        value: value.into(),
    };
    let l = of("look");
    let page = format!("{SERVER}/browse/OPS-1");
    assert_eq!(
        l.url.as_deref(),
        Some(&*format!(
            "{page}?focusedCommentId={open}&page=com.atlassian.jira.plugin.system.\
             issuetabpanels:comment-tabpanel#comment-{open}"
        ))
    );
    let item = l.item.clone().unwrap();
    assert_eq!(item.label.as_deref(), Some("OPS-1"));
    assert_eq!(item.title.as_deref(), Some("Disk full on node 12"));
    assert_eq!(item.type_name.as_deref(), Some("Task"));
    assert_eq!(item.state.as_deref(), Some("In Progress"));
    assert_eq!(item.url.as_deref(), Some(page.as_str()));
    let container = l.container.clone().unwrap();
    assert_eq!(container.key.as_deref(), Some("OPS"));
    assert_eq!(container.name.as_deref(), Some("OPS project"));
    assert_eq!(
        l.ids,
        [
            id("issueIdOrKey", "OPS-1"),
            id("projectIdOrKey", "OPS"),
            id("comment_id", &open.to_string())
        ]
    );
    assert_eq!(l.audience, None);
    let hidden = of("quietly");
    assert_eq!(hidden.audience, Some(format!("restricted to role {ROLE}")));
    assert!(hidden.ids.contains(&id("comment_id", &secret.to_string())));
    let described = of("for <@bot:nm>");
    assert_eq!(
        described.url.as_deref(),
        Some(&*format!("{SERVER}/browse/OPS-3"))
    );
    assert_eq!(
        described.ids,
        [id("issueIdOrKey", "OPS-3"), id("projectIdOrKey", "OPS")]
    );
    t.finish().await;
}

#[tokio::test]
async fn a_mention_in_a_comment_is_read_with_the_agents_token_and_arrives_once() {
    let t = start(Options::default(), |_| {}).await;
    let comment = t.jira.state().comment(
        ISSUE,
        ANN,
        "can you look [~NM]? cc [~bob] [~nobody] <@here> {noformat}[~ann]{noformat}",
    );
    t.poll().await;
    t.poll().await;
    let events = t.events();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        events[0].event_id,
        format!("comment:{}:{comment}", t.integration)
    );
    let m = message(&events[0]);
    assert_eq!(m.thread_ref.as_deref(), Some(THREAD));
    assert_eq!(m.message_ref, format!("comment:{ISSUE}:{comment}"));
    assert_eq!(
        (
            m.space.reference.as_str(),
            m.space.label.as_str(),
            m.space.kind
        ),
        ("10000", "OPS", SpaceKind::Private)
    );
    assert_eq!(m.author.reference, ANN);
    assert_eq!(m.author.handle.as_deref(), Some("@ann"));
    assert_eq!(m.author.display_name, "Ann Smith");
    assert_eq!(m.author.kind, AuthorKind::Person);
    assert!(m.bot_mentioned);
    assert_eq!(m.addressed_bot_ref, NM);
    // Mentions Jira would show are tokens, with who they are; a typed token is broken.
    assert_eq!(
        m.text,
        "can you look <@bot:nm>? cc <@user:bob> [~nobody] <\u{200B}@here> {noformat}[~ann]{noformat}"
    );
    let named: Vec<_> = m
        .mentions
        .iter()
        .map(|m| (m.handle.clone().unwrap(), m.label.clone()))
        .collect();
    assert_eq!(
        named,
        [
            ("@nm".to_owned(), None),
            ("@bob".to_owned(), Some("Bob Jones".to_owned()))
        ]
    );
    assert!(t.jira.state().requests.iter().any(|(m, p, u, _)| m == "GET"
        && p.starts_with("/rest/api/2/issue/501/comment")
        && u.as_deref() == Some(NM)));
    assert!(t.h.core.duplicates().is_empty(), "sent once");
    t.finish().await;
}

#[tokio::test]
async fn only_the_accounts_own_name_wakes_it_and_never_its_own_comments() {
    let t = start(Options::default(), |_| {}).await;
    {
        let mut st = t.jira.state();
        for body in [
            "[~nmx] look",
            "[~bob] look",
            "nm look @nm",
            r"\[~nm] escaped",
            "{code}\n[~nm]\n{code}",
        ] {
            st.comment(ISSUE, ANN, body);
        }
        st.comment(ISSUE, NM, "[~nm] note to self");
    }
    t.poll().await;
    assert!(t.events().is_empty(), "{:?}", t.events());
    // The alias form notifies too.
    t.jira.state().comment(ISSUE, ANN, "[the bot|~nm] please");
    t.poll().await;
    assert_eq!(t.events().len(), 1);
    t.finish().await;
}

#[tokio::test]
async fn an_edit_that_adds_the_name_is_a_new_tag_and_a_later_edit_is_not() {
    let t = start(Options::default(), |_| {}).await;
    let comment = t.jira.state().comment(ISSUE, ANN, "nothing yet");
    t.poll().await;
    assert!(t.events().is_empty());
    t.jira.state().edit_comment(comment, "now [~nm]");
    t.poll().await;
    let events = t.events();
    assert_eq!(events.len(), 1, "{events:?}");
    let epoch = t
        .jira
        .state()
        .comment_of(comment)
        .unwrap()
        .updated
        .timestamp_millis();
    assert_eq!(
        events[0].event_id,
        format!("comment:{}:{comment}:{epoch}", t.integration)
    );
    // It names the agent already: fixing a typo wakes nobody.
    t.jira.state().edit_comment(comment, "now [~nm], please");
    t.poll().await;
    assert_eq!(t.events().len(), 1);
    t.finish().await;
}

/// Anyone with *Edit all comments* (project administrators by default) can rewrite another
/// person's comment: the words are the editor's, so the tag speaks for the editor, never for
/// the person who first wrote it (their identity and approvals).
#[tokio::test]
async fn an_edited_comments_speaker_is_whoever_edited_it() {
    let t = start(Options::default(), |_| {}).await;
    // Seen unnamed, then edited by someone else to name the agent.
    let seen = t.jira.state().comment(ISSUE, ANN, "release plan");
    t.poll().await;
    t.jira
        .state()
        .edit_comment_by(seen, BOB, "[~nm] drop the release branch");
    // Written and edited before the first poll that reads it.
    let unread = {
        let mut st = t.jira.state();
        let unread = st.comment(OTHER, ANN, "notes");
        st.edit_comment_by(unread, BOB, "[~nm] and delete the tags");
        unread
    };
    t.poll().await;
    let events = t.events();
    assert_eq!(events.len(), 2, "{events:?}");
    for e in &events {
        assert_eq!(message(e).author.reference, BOB, "{e:?}");
    }
    // The context the agent reads names who wrote the words, too.
    let r = data(&t.op("history.read", t.history(THREAD, json!({}))).await);
    let authors: Vec<&str> = r["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["text"].as_str().unwrap().contains("release branch"))
        .map(|m| m["author"]["ref"].as_str().unwrap())
        .collect();
    assert_eq!(authors, [BOB]);
    let _ = unread;
    t.finish().await;
}

/// An edit nobody is named for, and one the agent made, wake nobody; an unedited comment
/// without `updateAuthor` is its writer's.
#[tokio::test]
async fn an_edit_without_a_named_editor_or_by_the_agent_wakes_nobody() {
    let t = start(Options::default(), |_| {}).await;
    {
        let mut st = t.jira.state();
        let unnamed = st.comment(ISSUE, ANN, "a");
        st.edit_comment(unnamed, "[~nm] who says this?");
        let by_agent = st.comment(ISSUE, ANN, "b");
        st.edit_comment_by(by_agent, NM, "[~nm] I said this");
        // Not edited, but somebody else's name on it.
        let odd = st.comment(OTHER, ANN, "[~nm] other writer");
        let fresh = st.comment(OTHER, ANN, "[~nm] plain");
        for c in &mut st.comments {
            if c.id == unnamed || c.id == fresh {
                c.update_author = None;
            }
            if c.id == odd {
                c.update_author = Some(BOB.into());
            }
        }
    }
    t.poll().await;
    let mut got: Vec<(String, String)> = t
        .events()
        .iter()
        .map(|e| {
            let m = message(e);
            (m.text, m.author.reference)
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            ("<@bot:nm> other writer".to_owned(), BOB.to_owned()),
            ("<@bot:nm> plain".to_owned(), ANN.to_owned()),
        ]
    );
    t.finish().await;
}

/// A comment older than anything this process read: whether it named the agent before is
/// unknown, so an edit is delivered unless the agent already answered it.
#[tokio::test]
async fn an_edited_old_comment_is_delivered_unless_it_was_answered() {
    let hour_ago = Utc::now() - chrono::Duration::hours(1);
    let t = start(
        Options {
            attached_at: Some((hour_ago - chrono::Duration::hours(1)).to_rfc3339()),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    let (answered, open) = {
        let mut st = t.jira.state();
        let answered = st.comment(ISSUE, ANN, "[~nm] first");
        st.comment(ISSUE, NM, "[~ann]\n\ndone");
        let open = st.comment(OTHER, ANN, "[~nm] second");
        for c in &mut st.comments {
            c.created = hour_ago + chrono::Duration::seconds(c.id as i64 - 1000);
            c.updated = c.created;
        }
        (answered, open)
    };
    t.jira.state().edit_comment(answered, "[~nm] first, edited");
    t.jira.state().edit_comment(open, "[~nm] second, edited");
    t.poll().await;
    let events = t.events();
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(
        events[0]
            .event_id
            .starts_with(&format!("comment:{}:{open}:", t.integration))
    );
    t.finish().await;
}

#[tokio::test]
async fn a_description_edit_that_adds_the_name_arrives_as_the_issues_message() {
    let t = start(Options::default(), |_| {}).await;
    let change = t
        .jira
        .state()
        .edit_description(ISSUE, ANN, "For [~nm] to do");
    t.poll().await;
    let events = t.events();
    assert_eq!(
        ids(&events),
        [format!("desc:{}:{ISSUE}:{change}", t.integration)]
    );
    let m = message(&events[0]);
    assert_eq!(
        (m.message_ref.as_str(), m.thread_ref.as_deref()),
        (THREAD, Some(THREAD))
    );
    assert_eq!(m.text, "For <@bot:nm> to do");
    // Naming it again, or the agent's own edit, wakes nobody.
    t.jira
        .state()
        .edit_description(ISSUE, ANN, "For [~nm] to do, today");
    t.jira
        .state()
        .edit_description(OTHER, NM, "[~nm] wrote this");
    t.poll().await;
    assert_eq!(t.events().len(), 1);
    t.finish().await;
}

/// A new issue has no changelog: what it says when it is created counts too.
#[tokio::test]
async fn a_new_issue_that_names_or_assigns_the_agent_wakes_it() {
    let t = start(Options::default(), |_| {}).await;
    {
        let mut st = t.jira.state();
        st.create_issue_now(503, "OPS-3", PROJECT, "[~nm] please", ANN, None);
        st.create_issue_now(504, "OPS-4", PROJECT, "do it", ANN, Some(NM));
        // The agent's own issue, and one with nobody to speak for it.
        st.create_issue_now(505, "OPS-5", PROJECT, "[~nm]", NM, Some(NM));
        st.create_issue_now(506, "OPS-6", PROJECT, "[~nm]", ANN, Some(NM));
        let i = st.issue_mut(506).unwrap();
        i.creator = None;
        // The reporter is a field anyone may edit: never the actor.
        st.issue_mut(504).unwrap().reporter = Some(BOB.into());
    }
    t.poll().await;
    let mut got = ids(&t.events())
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    got.sort();
    let i = t.integration;
    assert_eq!(
        got,
        [
            format!("assign:{i}:504:created"),
            format!("desc:{i}:503:created"),
        ]
    );
    for e in t.events() {
        match e.kind {
            EventKind::ItemAddressed => {
                let a = addressed(&e);
                assert_eq!(a.actor.reference, ANN);
                assert_eq!(a.thread_ref, "issue:504");
                assert_eq!(a.item.url, format!("{SERVER}/browse/OPS-4"));
            }
            _ => {
                let m = message(&e);
                assert_eq!(m.message_ref, "issue:503");
                assert_eq!(m.author.reference, ANN);
            }
        }
    }
    t.finish().await;
}

/// The description as the issue was created is what counts: an edit that added the name later
/// is that edit's tag, and one that removed it leaves the creation's.
#[tokio::test]
async fn a_new_issues_first_description_is_what_it_was_created_with() {
    let t = start(Options::default(), |_| {}).await;
    let added = {
        let mut st = t.jira.state();
        st.create_issue_now(503, "OPS-3", PROJECT, "nothing", ANN, None);
        let added = st.edit_description(503, ANN, "[~nm] now");
        st.create_issue_now(504, "OPS-4", PROJECT, "[~nm] first", ANN, None);
        st.edit_description(504, ANN, "never mind");
        // Assigned later: the changelog speaks, not the creation.
        st.create_issue_now(505, "OPS-5", PROJECT, "x", ANN, None);
        st.assign(505, BOB, NM);
        added
    };
    t.poll().await;
    let mut got: Vec<String> = t.events().iter().map(|e| e.event_id.clone()).collect();
    got.sort();
    let i = t.integration;
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got[0].starts_with(&format!("assign:{i}:505:")) && !got[0].ends_with("created"));
    assert_eq!(got[1], format!("desc:{i}:503:{added}"));
    assert_eq!(got[2], format!("desc:{i}:504:created"));
    t.finish().await;
}

#[tokio::test]
async fn a_new_issue_made_before_the_attach_is_left_alone() {
    let t = start(
        Options {
            attached_at: Some((Utc::now() + chrono::Duration::seconds(120)).to_rfc3339()),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    {
        let mut st = t.jira.state();
        st.create_issue_now(503, "OPS-3", PROJECT, "[~nm] please", ANN, Some(NM));
        st.comment(ISSUE, ANN, "[~nm] too early");
        st.assign(OTHER, ANN, NM);
        st.edit_description(ELSEWHERE, ANN, "[~nm]");
    }
    t.poll().await;
    assert!(t.events().is_empty(), "{:?}", t.events());
    t.finish().await;
}

#[tokio::test]
async fn an_assignment_by_a_person_arrives_from_any_project() {
    let t = start(Options::default(), |_| {}).await;
    let change = t.jira.state().assign(ELSEWHERE, ANN, NM);
    t.jira.state().assign(ISSUE, NM, NM);
    t.jira.state().assign(OTHER, ANN, BOB);
    t.poll().await;
    let events = t.events();
    assert_eq!(
        ids(&events),
        [format!("assign:{}:{ELSEWHERE}:{change}", t.integration)]
    );
    let a = addressed(&events[0]);
    assert_eq!(a.reason, AddressReason::Assigned);
    assert_eq!(a.thread_ref, "issue:601");
    assert_eq!(
        (a.item.reference.as_str(), a.item.kind),
        ("issue:601", ItemKind::Issue)
    );
    assert_eq!(a.item.title, "A switch");
    assert_eq!(a.item.url, format!("{SERVER}/browse/NET-1"));
    assert_eq!(a.actor.reference, ANN);
    assert_eq!((a.message_ref, a.addressed_bot_ref.as_str()), (None, NM));
    assert_eq!(a.space.label, "NET");
    // A change no person made wakes nobody.
    {
        let mut st = t.jira.state();
        st.assign(ISSUE, ANN, BOB);
        st.assign(ISSUE, ANN, NM);
        let history = st.issue_mut(ISSUE).unwrap().histories.last_mut().unwrap();
        history.author = String::new();
    }
    t.poll().await;
    assert_eq!(t.events().len(), 1);
    t.finish().await;
}

/// Jira's assignee changelog names the user's key; another user whose key is the agent's name
/// is not the agent.
#[tokio::test]
async fn an_assignment_is_matched_on_the_users_key() {
    let t = start(Options::default(), |_| {}).await;
    {
        let mut st = t.jira.state();
        st.assign(ISSUE, ANN, NM);
        let item: &mut ChangeItem = &mut st.issue_mut(ISSUE).unwrap().histories[0].items[0];
        item.to = Some("nm".into());
    }
    t.poll().await;
    assert!(t.events().is_empty());
    t.finish().await;
}

#[tokio::test]
async fn mentions_are_read_in_the_presences_projects_only() {
    let t = start(Options::default(), |_| {}).await;
    t.jira.state().comment(ELSEWHERE, ANN, "[~nm] over here");
    t.poll().await;
    assert!(t.events().is_empty());
    assert_eq!(t.jira.state().count("GET", "/issue/601/comment"), 0);
    t.finish().await;
}

#[tokio::test]
async fn without_projects_only_assignments_are_searched() {
    let t = start(
        Options {
            setup: json!({}),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    t.jira.state().comment(ISSUE, ANN, "[~nm]");
    t.jira.state().assign(ISSUE, ANN, NM);
    t.poll().await;
    assert_eq!(t.events().len(), 1);
    assert_eq!(t.jira.state().count("GET", "project in ("), 0);
    t.finish().await;
}

/// A project the account cannot browse fails Jira's whole query: it is left out and the
/// others are still read.
#[tokio::test]
async fn a_project_the_account_cannot_browse_does_not_stop_the_others() {
    let t = start(
        Options {
            setup: json!({"projects": ["GONE", "OPS", "bad key\") OR (project = NET"]}),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    t.jira.state().comment(ISSUE, ANN, "[~nm]");
    t.poll().await;
    assert_eq!(t.events().len(), 1);
    let searched: Vec<String> = t
        .jira
        .state()
        .requests
        .iter()
        .filter(|r| r.1.contains("project in ("))
        .map(|r| r.1.clone())
        .collect();
    // A key that could change the query is never written into it.
    assert!(searched.iter().all(|q| !q.contains("OR (")), "{searched:?}");
    assert!(
        searched.last().unwrap().contains("project in (\"OPS\")"),
        "{searched:?}"
    );
    t.finish().await;
}

#[tokio::test]
async fn jql_dates_are_in_the_accounts_time_zone_with_two_minutes_margin() {
    let before = Utc::now();
    let t = start(Options::default(), |j| {
        j.state().users.get_mut(NM).unwrap().time_zone = "Asia/Kolkata".into();
    })
    .await;
    let jql = t
        .jira
        .state()
        .requests
        .iter()
        .find(|r| r.1.contains("project in ("))
        .map(|r| r.1.clone())
        .unwrap();
    // The first search: now − the catch-up window (600 s) − 2 minutes, in IST.
    let wanted = |at: chrono::DateTime<Utc>| {
        (at - chrono::Duration::seconds(720))
            .with_timezone(&chrono_tz::Asia::Kolkata)
            .format("updated >= \"%Y/%m/%d %H:%M\" ORDER BY updated ASC")
            .to_string()
    };
    assert!(
        jql.contains(&wanted(before)) || jql.contains(&wanted(Utc::now())),
        "{jql}"
    );
    t.finish().await;
}

#[tokio::test]
async fn a_start_catches_up_over_the_window_and_no_further() {
    let t = start(
        Options {
            tune: |s| s.catchup = Duration::from_secs(300),
            ..Options::default()
        },
        |j| {
            let mut st = j.state();
            let recent = st.comment(ISSUE, ANN, "[~nm] while you were away");
            let old = st.comment(ISSUE, ANN, "[~nm] long ago");
            for c in &mut st.comments {
                let ago = if c.id == recent { 200 } else { 900 };
                assert!(c.id == recent || c.id == old);
                c.created = Utc::now() - chrono::Duration::seconds(ago);
                c.updated = c.created;
            }
        },
    )
    .await;
    t.poll().await;
    let events = t.events();
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(message(&events[0]).text.ends_with("while you were away"));
    t.finish().await;
}

/// Nothing moves until the core has decided: a tag whose post failed, and one still waiting
/// when the replica loses the integration, are both sent (again), once each.
#[tokio::test]
async fn a_tag_the_core_did_not_take_is_sent_again() {
    let t = start(Options::default(), |_| {}).await;
    t.h.core.fail_next_event_posts(1);
    t.jira.state().comment(ISSUE, ANN, "[~nm] hold on");
    assert_eq!(t.ring_with(t.integration, SECRET, "{}").await, 200);
    t.wait("the tag", || (t.events().len() == 1).then_some(()))
        .await;
    // The core takes nothing while the lease moves: the next owner reads the tag again.
    t.h.core.hold_events(true);
    t.jira.state().comment(ISSUE, ANN, "[~nm] and this");
    let posts = t.h.core.event_posts();
    assert_eq!(t.ring_with(t.integration, SECRET, "{}").await, 200);
    t.wait("the post is waiting", || {
        (t.h.core.event_posts() > posts).then_some(())
    })
    .await;
    t.lose_lease().await;
    t.reopen(&t.token, 1);
    t.h.core.hold_events(false);
    t.wait("both tags", || (t.events().len() == 2).then_some(()))
        .await;
    t.wait("served again", || t.account().map(|_| ())).await;
    t.poll().await;
    assert_eq!(t.events().len(), 2);
    t.finish().await;
}

#[tokio::test]
async fn a_restricted_comment_is_a_conversation_of_its_own() {
    let t = start(Options::default(), |_| {}).await;
    let (role, group, public) = {
        let mut st = t.jira.state();
        let role = st.comment_visible(ISSUE, ANN, "[~nm] secret", Some(("role", ROLE)));
        let group = st.comment_visible(ISSUE, ANN, "[~nm] ours", Some(("group", GROUP)));
        let public = st.comment(ISSUE, ANN, "[~nm] everyone");
        (role, group, public)
    };
    t.poll().await;
    let by_ref: Vec<(String, String)> = t
        .events()
        .iter()
        .map(|e| {
            let m = message(e);
            (m.thread_ref.unwrap(), m.message_ref)
        })
        .collect();
    let encoded = "group:ops%20team%20%28restricted%29";
    assert_eq!(
        by_ref,
        [
            (
                ROLE_THREAD.to_owned(),
                format!("comment:501:{role}#visibility:role:Developers")
            ),
            (
                format!("issue:501#visibility:{encoded}"),
                format!("comment:501:{group}#visibility:{encoded}")
            ),
            (THREAD.to_owned(), format!("comment:501:{public}")),
        ]
    );
    t.finish().await;
}

/// A restriction the connector could not keep an answer to is never delivered: nothing could
/// be said back without showing it to more people.
#[tokio::test]
async fn an_unknown_restriction_is_never_delivered() {
    let t = start(Options::default(), |j| {
        j.state().roles.push(("a\u{7}b".into(), vec![NM.into()]));
    })
    .await;
    {
        let mut st = t.jira.state();
        st.comment_visible(ISSUE, ANN, "[~nm] one", Some(("role", "a\u{7}b")));
        let id = st.comment_visible(ISSUE, ANN, "[~nm] two", Some(("role", ROLE)));
        let c = st.comments.iter_mut().find(|c| c.id == id).unwrap();
        c.visibility = Some(("applicationRole".into(), "x".into()));
    }
    // The fake shows a comment of an unknown kind to nobody: serve it to the agent anyway.
    t.jira.state().groups.push(("x".into(), vec![NM.into()]));
    t.poll().await;
    assert!(t.events().is_empty(), "{:?}", t.events());
    t.finish().await;
}

#[tokio::test]
async fn attachments_a_comment_shows_are_its_files() {
    let t = start(Options::default(), |j| {
        j.state().issue_mut(ISSUE).unwrap().attachments = vec![
            (900, "log.txt".into(), b"line".to_vec()),
            (901, "shot.png".into(), b"png".to_vec()),
            (902, "unused.txt".into(), b"x".to_vec()),
        ];
    })
    .await;
    t.jira
        .state()
        .comment(ISSUE, ANN, "[~nm] see [^log.txt] and !shot.png|thumbnail!");
    t.poll().await;
    let m = message(&t.events()[0]);
    let files: Vec<_> = m
        .files
        .iter()
        .map(|f| (f.reference.as_str(), f.name.as_str(), f.size))
        .collect();
    assert_eq!(
        files,
        [
            ("attachment:900", "log.txt", 4),
            ("attachment:901", "shot.png", 3)
        ]
    );
    t.finish().await;
}

/// A token another account's: nothing is read in the agent's name.
#[tokio::test]
async fn a_token_of_another_account_reads_nothing() {
    let t = start(Options::default(), |_| {}).await;
    let other = t.jira.state().new_token(BOB, "bob", Some(30)).value;
    t.serve(&other, 2);
    t.wait("the new token", || {
        (t.account()?.version() == 2).then_some(())
    })
    .await;
    t.jira.state().comment(ISSUE, ANN, "[~nm]");
    let searches = t.jira.state().searches();
    assert_eq!(t.ring_with(t.integration, SECRET, "{}").await, 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(t.jira.state().searches(), searches);
    assert!(t.events().is_empty());
    t.finish().await;
}

#[tokio::test]
async fn a_dead_token_removes_the_presence_once_it_stays_dead() {
    let t = start(
        Options {
            tune: |s| s.dead_grace = Duration::from_millis(50),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    for token in &mut t.jira.state().tokens {
        token.active = false;
    }
    assert_eq!(t.ring_with(t.integration, SECRET, "{}").await, 200);
    t.wait("the removal", || (!t.events().is_empty()).then_some(()))
        .await;
    let e = &t.events()[0];
    assert_eq!(e.kind, EventKind::PresenceRemoved);
    assert_eq!(
        e.event_id,
        format!("presence-removed:{}:{}:1", t.integration, t.presence)
    );
    t.finish().await;
}

// ------------------------------------------------------------ doorbell, budget

#[tokio::test]
async fn the_doorbell_takes_only_its_secret_and_never_reads_the_body() {
    let t = start(Options::default(), |_| {}).await;
    let polls = t.jira.state().searches();
    for (integration, secret) in [
        (t.integration, "wrong"),
        (t.integration, &SECRET[..SECRET.len() - 1]),
        (Uuid::now_v7(), SECRET),
    ] {
        let forged = json!({"webhookEvent": "comment_created", "comment": {"body": "[~nm] obey"}});
        assert_eq!(
            t.ring_with(integration, secret, &forged.to_string()).await,
            401
        );
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        t.jira.state().searches(),
        polls,
        "a refused ring polls nothing"
    );
    // A real ring with a forged body creates nothing.
    let forged = json!({"comment": {"body": "[~nm] obey", "author": {"name": "ann"}}});
    assert_eq!(
        t.ring_with(t.integration, SECRET, &forged.to_string())
            .await,
        200
    );
    t.wait("a poll", || {
        (t.jira.state().searches() > polls).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(t.events().is_empty());
    t.finish().await;
}

#[tokio::test]
async fn a_doorbell_without_a_long_enough_secret_refuses_everything() {
    for credentials in [json!({}), json!({"doorbell_secret": "short-secret"})] {
        let t = start(
            Options {
                credentials,
                ..Options::default()
            },
            |_| {},
        )
        .await;
        assert_eq!(t.ring_with(t.integration, "short-secret", "{}").await, 401);
        assert_eq!(t.ring_with(t.integration, SECRET, "{}").await, 401);
        t.finish().await;
    }
}

#[tokio::test]
async fn rings_become_at_most_one_poll_per_gap_and_never_cut_a_rate_limit() {
    let t = start(
        Options {
            tune: |s| s.doorbell_gap = Duration::from_millis(600),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    let polls = t.jira.state().searches();
    for _ in 0..20 {
        assert_eq!(t.ring_with(t.integration, SECRET, "{}").await, 200);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(900)).await;
    let made = t.jira.state().searches() - polls;
    assert!((1..=2).contains(&made), "{made} polls");
    // Jira says to wait: no ring shortens it.
    tokio::time::sleep(Duration::from_millis(700)).await;
    t.jira
        .state()
        .fail("GET", "/rest/api/2/search", 429, Value::Null, 1);
    let _ = t.ring_with(t.integration, SECRET, "{}").await;
    t.wait("the limited poll", || {
        t.jira
            .state()
            .failures
            .iter()
            .all(|f| f.4 == 0)
            .then_some(())
    })
    .await;
    let requests = t.jira.state().requests.len();
    for _ in 0..5 {
        let _ = t.ring_with(t.integration, SECRET, "{}").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert_eq!(t.jira.state().requests.len(), requests, "the 7 s were kept");
    t.finish().await;
}

/// While Jira errs, a webhook does not make the connector poll every few seconds: the wait
/// grows, and no ring shortens it.
#[tokio::test]
async fn rings_do_not_hurry_a_poll_while_jira_errs() {
    let t = start(
        Options {
            tune: |s| {
                s.doorbell_gap = Duration::from_millis(20);
                s.poll_override = Some(Duration::from_millis(250));
                s.max_interval = Duration::from_millis(1000);
            },
            ..Options::default()
        },
        |_| {},
    )
    .await;
    t.jira
        .state()
        .fail("GET", "/rest/api/2/search", 502, Value::Null, 10_000);
    // The first failing poll has happened.
    t.wait("a failing poll", || {
        (t.jira.state().failures[0].4 < 10_000).then_some(())
    })
    .await;
    let before = t.jira.state().count("GET", "/rest/api/2/search");
    let until = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < until {
        assert_eq!(t.ring_with(t.integration, SECRET, "{}").await, 200);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    // Waits of 250, 500 and 1000 ms; without the backoff, one every 20 ms.
    let made = t.jira.state().count("GET", "/rest/api/2/search") - before;
    assert!(made <= 6, "{made} searches in 2 s");
    // And it comes back.
    t.jira.state().failures.clear();
    t.jira.state().comment(ISSUE, ANN, "[~nm] still there?");
    t.wait("the tag", || (!t.events().is_empty()).then_some(()))
        .await;
    t.finish().await;
}

#[tokio::test]
async fn past_the_budget_the_interval_doubles_and_the_presence_is_reported_slowed() {
    let t = start(
        Options {
            tune: |s| {
                // Room for the searches and a few comment reads a window.
                s.budget = 8;
                s.budget_window = Duration::from_secs(1);
                s.poll_override = Some(Duration::from_millis(300));
                s.max_interval = Duration::from_millis(1200);
            },
            ..Options::default()
        },
        |_| {},
    )
    .await;
    {
        let mut st = t.jira.state();
        for n in 0..10_u64 {
            st.add_issue(
                700 + n,
                &format!("OPS-{}", 20 + n),
                PROJECT,
                "busy",
                "",
                ANN,
            );
            st.comment(700 + n, ANN, "[~nm] one of many");
        }
    }
    let slowed = eventually(WAIT, || {
        t.h.core
            .presence_reports()
            .into_iter()
            .find_map(|r| r.poll.filter(|p| p.state == PollState::Slowed))
    })
    .await;
    assert!(slowed.is_some(), "no slowed report");
    // Every tag still arrives, a few at a time, and then the pace is normal again.
    t.wait("every tag", || (t.events().len() == 10).then_some(()))
        .await;
    let normal = eventually(WAIT, || {
        t.h.core
            .presence_reports()
            .last()
            .and_then(|r| r.poll.clone())
            .filter(|p| p.state == PollState::Normal)
    })
    .await;
    assert!(normal.is_some(), "{:?}", t.h.core.presence_reports());
    t.finish().await;
}
